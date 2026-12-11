//! Tauri v2 desktop composition root wiring audio capture, STT, SQLite/FTS5 storage, and hybrid LLM.

#![warn(missing_docs)]

pub mod commands;
pub mod dto;
pub mod error;
pub mod events;
pub mod session;

use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use audio_capture::{AudioCaptureBackend, WindowsWasapiBackend};
use specta_typescript::Typescript;
use storage_export::{KeyringSecretStore, SecretStore};
use tauri::Manager;
use tauri_specta::{collect_commands, collect_events, Builder};

#[doc(inline)]
pub use dto::{
    AppSettingsDto, AskAiTurnResponseDto, AudioDevicesDto, BootstrapStateDto,
    ExportMarkdownResultDto, LlmProfileDto, LlmProviderKindDto, McpProposalResolutionDto,
    McpServerDto, McpServerStateDto, McpServerTestResultDto, McpToolDescriptorDto, McpTransportDto,
    McpTransportInput, MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto, ModelLicenseDto,
    ModelStatusDto, RunPreCallMcpToolInput, SaveAppSettingsInput, SessionSnapshotDto,
    SetMcpToolPolicyInput, StartMeetingRequest, ToolPolicyDto, UpsertMcpServerInput,
    UpsertWebhookInput, WebhookDeliveryStatusDto, WebhookEndpointDto, WebhookOutboxDto,
};
#[doc(inline)]
pub use error::AppError;
#[doc(inline)]
pub use events::{
    AskAiTurnStateEvent, AudioMeterEvent, CoachingCardEvent, McpProposalEvent, McpResultEvent,
    MetricsEvent, ModelDownloadProgressEvent, SessionEventSink, SessionRuntimeEvent,
    SessionStateEvent, TauriEventSink, TranscriptStreamEvent,
};
#[doc(inline)]
pub use session::{AppPaths, LocalSttFactory, SessionManager, SttProviderFactory};

/// Builds the `tauri_specta::Builder` registering all typed commands and events.
#[must_use]
pub fn build_specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            commands::bootstrap_state,
            commands::enter_pre_call,
            commands::dismiss_recovery,
            commands::list_audio_devices,
            commands::start_audio_preview,
            commands::stop_audio_preview,
            commands::start_meeting,
            commands::pause_meeting,
            commands::resume_meeting,
            commands::stop_meeting,
            commands::switch_language,
            commands::finalize_recovered_meeting,
            commands::ask_ai_now,
            commands::approve_mcp_tool,
            commands::reject_mcp_tool,
            commands::list_mcp_servers,
            commands::upsert_mcp_server,
            commands::delete_mcp_server,
            commands::test_mcp_server,
            commands::set_mcp_tool_policy,
            commands::run_pre_call_mcp_tool,
            commands::get_meeting_detail,
            commands::list_meetings,
            commands::search_meetings,
            commands::update_meeting_summary,
            commands::regenerate_summary,
            commands::export_markdown,
            commands::upsert_webhook_endpoint,
            commands::delete_webhook_endpoint,
            commands::retry_webhook,
            commands::dispatch_pending_webhooks,
            commands::get_settings,
            commands::save_settings,
            commands::list_models,
            commands::download_model,
            commands::verify_model,
            commands::delete_model,
            commands::cancel_model_download,
            commands::set_compact_mode,
        ])
        .events(collect_events![
            AudioMeterEvent,
            TranscriptStreamEvent,
            MetricsEvent,
            CoachingCardEvent,
            AskAiTurnStateEvent,
            McpProposalEvent,
            McpResultEvent,
            SessionStateEvent,
            ModelDownloadProgressEvent,
        ])
        .disable_serde_phases()
        .dangerously_cast_bigints_to_number()
}

/// Exports generated `tauri-specta` TypeScript commands, events, and DTO types to `output_path`.
///
/// # Errors
///
/// Returns [`AppError::Io`] or [`AppError::Internal`] if creating directories or exporting TypeScript fails.
pub fn export_typescript_bindings(output_path: impl AsRef<Path>) -> Result<(), AppError> {
    let path = output_path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    build_specta_builder()
        .export(Typescript::default(), path)
        .map_err(|err| AppError::Internal(format!("specta TypeScript export failed: {err}")))?;
    Ok(())
}

/// Starts the Tauri v2 desktop application, exporting TypeScript bindings in debug builds.
///
/// # Errors
///
/// Returns [`AppError`] if initializing `SessionManager` or running the Tauri runtime fails.
pub fn run() -> Result<(), AppError> {
    let builder = build_specta_builder();

    #[cfg(debug_assertions)]
    {
        let bindings_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("src")
            .join("bindings.ts");
        builder
            .export(Typescript::default(), bindings_path)
            .map_err(|err| AppError::Internal(format!("specta TypeScript export failed: {err}")))?;
    }

    let invoke_handler = builder.invoke_handler();
    let app =
        tauri::Builder::default()
            .invoke_handler(invoke_handler)
            .setup(move |app| {
                builder.mount_events(app);
                let sink: Arc<dyn SessionEventSink> =
                    Arc::new(TauriEventSink::new(app.handle().clone()));
                let paths = AppPaths::default_local();
                let secrets: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::default());
                let audio_backend: Arc<dyn AudioCaptureBackend> =
                    Arc::new(WindowsWasapiBackend::new());
                let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(LocalSttFactory);

                let manager = Arc::new(tauri::async_runtime::block_on(
                    SessionManager::initialize(paths, secrets, audio_backend, stt_factory, sink),
                )?);
                let weak_manager = Arc::downgrade(&manager);
                tauri::async_runtime::spawn(run_webhook_outbox_loop(
                    weak_manager,
                    Duration::from_secs(5),
                ));
                app.manage(manager);
                Ok(())
            })
            .build(tauri::generate_context!())
            .map_err(|err| AppError::Internal(format!("Tauri application build failed: {err}")))?;

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(manager) = app_handle.try_state::<Arc<SessionManager>>() {
                let manager_arc = Arc::clone(manager.inner());
                tauri::async_runtime::block_on(async move {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(5), manager_arc.shutdown()).await;
                });
            }
        }
    });
    Ok(())
}

async fn run_webhook_outbox_loop(weak_manager: Weak<SessionManager>, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip the immediate startup tick so outbound HTTP retries do not block launch.
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let Some(manager) = weak_manager.upgrade() else {
            break;
        };
        let _ = manager.dispatch_pending_webhooks().await;
    }
}
