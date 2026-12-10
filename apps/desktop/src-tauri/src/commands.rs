//! Tauri IPC command handlers wired into `tauri_specta::collect_commands!`.

use std::sync::Arc;

use core_types::{LanguageMode, McpInvocationRecord, SummaryDocument};
use tauri::{LogicalSize, Size, State, WebviewWindow};

use crate::dto::{
    AppSettingsDto, AskAiTurnResponseDto, AudioDevicesDto, BootstrapStateDto,
    ExportMarkdownResultDto, McpProposalResolutionDto, McpServerDto, McpServerTestResultDto,
    MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto, ModelStatusDto,
    RunPreCallMcpToolInput, SaveAppSettingsInput, SessionSnapshotDto, SetMcpToolPolicyInput,
    StartMeetingRequest, UpsertMcpServerInput, UpsertWebhookInput, WebhookEndpointDto,
    WebhookOutboxDto,
};
use crate::error::AppError;
use crate::session::SessionManager;

/// Shared Tauri managed state wrapper around [`SessionManager`].
pub type SharedSessionManager = Arc<SessionManager>;

/// Returns the initial desktop state snapshot including crash recovery, settings, devices, and history.
///
/// # Errors
///
/// Propagates [`AppError`] if loading initial devices, webhooks, or meetings fails.
#[tauri::command]
#[specta::specta]
pub async fn bootstrap_state(
    manager: State<'_, SharedSessionManager>,
) -> Result<BootstrapStateDto, AppError> {
    manager.bootstrap_state().await
}

/// Transitions the session lifecycle into `PreCallReady`.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if a call is currently recording or finalizing.
#[tauri::command]
#[specta::specta]
pub async fn enter_pre_call(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.enter_pre_call().await
}

/// Dismisses startup crash recovery notice and resets idle state.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if a recording session is currently active.
#[tauri::command]
#[specta::specta]
pub async fn dismiss_recovery(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.dismiss_recovery().await
}

/// Lists available audio input (microphone) and output (loopback) devices.
///
/// # Errors
///
/// Returns [`AppError::Audio`] if OS device enumeration fails.
#[tauri::command]
#[specta::specta]
pub fn list_audio_devices(
    manager: State<'_, SharedSessionManager>,
) -> Result<AudioDevicesDto, AppError> {
    manager.list_audio_devices()
}

/// Starts pre-call dual-channel RMS audio meter testing without writing files or invoking STT.
///
/// # Errors
///
/// Returns [`AppError::SessionAlreadyActive`] or [`AppError::Audio`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn start_audio_preview(
    manager: State<'_, SharedSessionManager>,
    input_device_id: Option<String>,
    output_device_id: Option<String>,
) -> Result<(), AppError> {
    manager
        .start_audio_preview(input_device_id, output_device_id)
        .await
}

/// Stops any active pre-call audio meter preview.
///
/// # Errors
///
/// Currently infallible; returns `Ok(())`.
#[tauri::command]
#[specta::specta]
pub async fn stop_audio_preview(manager: State<'_, SharedSessionManager>) -> Result<(), AppError> {
    manager.stop_audio_preview().await;
    Ok(())
}

/// Starts dual-channel audio capture, STT, and SQLite persistence for a new meeting.
///
/// # Errors
///
/// Propagates [`AppError`] if a session is already active or audio/STT startup fails.
#[tauri::command]
#[specta::specta]
pub async fn start_meeting(
    manager: State<'_, SharedSessionManager>,
    request: StartMeetingRequest,
) -> Result<SessionSnapshotDto, AppError> {
    manager.start_meeting(request).await
}

/// Pauses pushing audio to STT while keeping the SQLite session open.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if not currently recording.
#[tauri::command]
#[specta::specta]
pub async fn pause_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.pause_meeting().await
}

/// Resumes a paused recording session.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if not currently paused.
#[tauri::command]
#[specta::specta]
pub async fn resume_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.resume_meeting().await
}

/// Stops the active recording, flushes STT, generates 3-part summary, and queues webhooks.
///
/// # Errors
///
/// Propagates [`AppError`] if no session is active or finalization fails.
#[tauri::command]
#[specta::specta]
pub async fn stop_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<MeetingDetailDto, AppError> {
    manager.stop_meeting().await
}

/// Switches spoken language mode (hot-switching live STT if a session is active).
///
/// # Errors
///
/// Propagates [`AppError::Stt`] if switching language models fails.
#[tauri::command]
#[specta::specta]
pub async fn switch_language(
    manager: State<'_, SharedSessionManager>,
    language: LanguageMode,
) -> Result<SessionSnapshotDto, AppError> {
    manager.switch_language(language).await
}

/// Summarizes and completes a meeting recovered from a prior crash.
///
/// # Errors
///
/// Propagates [`AppError`] if the meeting is missing or summarization fails.
#[tauri::command]
#[specta::specta]
pub async fn finalize_recovered_meeting(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.finalize_recovered_meeting(&meeting_id).await
}

/// Runs an interactive Ask AI query with full MCP tool calling and approval suspend/resume.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn ask_ai_now(
    manager: State<'_, SharedSessionManager>,
    question: String,
) -> Result<AskAiTurnResponseDto, AppError> {
    manager.ask_ai_now(&question).await
}

/// Approves a pending MCP tool invocation proposal, executes the tool, and resumes any paused Ask AI turn.
///
/// # Errors
///
/// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn approve_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    proposal_id: String,
) -> Result<McpProposalResolutionDto, AppError> {
    manager.approve_mcp_tool(&proposal_id).await
}

/// Rejects a pending MCP tool invocation proposal and resumes any paused Ask AI turn without executing the tool.
///
/// # Errors
///
/// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], or [`AppError::Agent`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn reject_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    proposal_id: String,
) -> Result<McpProposalResolutionDto, AppError> {
    manager.reject_mcp_tool(&proposal_id).await
}

/// Lists configured MCP servers with live connection status, discovered tools, and `has_auth_token` flags.
///
/// # Errors
///
/// Returns [`AppError`] on unexpected runtime failure.
#[tauri::command]
#[specta::specta]
pub async fn list_mcp_servers(
    manager: State<'_, SharedSessionManager>,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.list_mcp_servers().await
}

/// Creates or updates an MCP server (`stdio` or `streamable_http`), storing Bearer tokens only in OS credential storage.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn upsert_mcp_server(
    manager: State<'_, SharedSessionManager>,
    input: UpsertMcpServerInput,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.upsert_mcp_server(input).await
}

/// Deletes an MCP server configuration, disconnects it, and removes its stored Bearer token if unused.
///
/// # Errors
///
/// Returns [`AppError::Mcp`] or [`AppError::SecretStore`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_mcp_server(
    manager: State<'_, SharedSessionManager>,
    server_id: String,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.delete_mcp_server(&server_id).await
}

/// Tests connectivity to a configured MCP server and returns discovered tools or a redacted error.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] or [`AppError::SecretStore`] on lookup failure.
#[tauri::command]
#[specta::specta]
pub async fn test_mcp_server(
    manager: State<'_, SharedSessionManager>,
    server_id: String,
) -> Result<McpServerTestResultDto, AppError> {
    manager.test_mcp_server(&server_id).await
}

/// Updates the execution policy (`auto_read_only`, `require_approval`, or `disabled`) for a single MCP tool.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] or [`AppError::Mcp`] on validation or save failure.
#[tauri::command]
#[specta::specta]
pub async fn set_mcp_tool_policy(
    manager: State<'_, SharedSessionManager>,
    input: SetMcpToolPolicyInput,
) -> Result<McpServerDto, AppError> {
    manager.set_mcp_tool_policy(input).await
}

/// Executes an MCP tool manually during pre-call preparation to pull context into the pre-call brief.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Mcp`], or [`AppError::Agent`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn run_pre_call_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    input: RunPreCallMcpToolInput,
) -> Result<McpInvocationRecord, AppError> {
    manager.run_pre_call_mcp_tool(input).await
}

/// Fetches full meeting details, summary, transcript, and webhook outbox state.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if `meeting_id` is missing or unreadable.
#[tauri::command]
#[specta::specta]
pub async fn get_meeting_detail(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.get_meeting_detail(&meeting_id).await
}

/// Lists historical meetings ordered newest-first.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on query failure.
#[tauri::command]
#[specta::specta]
pub async fn list_meetings(
    manager: State<'_, SharedSessionManager>,
    limit: u32,
    offset: u32,
) -> Result<Vec<MeetingRecordDto>, AppError> {
    manager.list_meetings(limit, offset).await
}

/// Performs sanitized FTS5 full-text search across meetings, transcripts, and summaries.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on query failure.
#[tauri::command]
#[specta::specta]
pub async fn search_meetings(
    manager: State<'_, SharedSessionManager>,
    query: String,
    limit: u32,
) -> Result<Vec<MeetingSearchHitDto>, AppError> {
    manager.search_meetings(&query, limit).await
}

/// Saves inline edits to the three-part summary document of a meeting.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if saving fails.
#[tauri::command]
#[specta::specta]
pub async fn update_meeting_summary(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
    summary: SummaryDocument,
) -> Result<MeetingDetailDto, AppError> {
    manager.update_meeting_summary(&meeting_id, summary).await
}

/// Regenerates the post-call three-part summary for `meeting_id` using `strong_llm`.
///
/// # Errors
///
/// Propagates [`AppError::Storage`] or [`AppError::Agent`].
#[tauri::command]
#[specta::specta]
pub async fn regenerate_summary(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.regenerate_summary(&meeting_id).await
}

/// Exports a meeting as an Obsidian/Notion-ready Markdown `.md` file.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if path validation or file writing fails.
#[tauri::command]
#[specta::specta]
pub async fn export_markdown(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
    output_dir: Option<String>,
) -> Result<ExportMarkdownResultDto, AppError> {
    manager
        .export_markdown(&meeting_id, output_dir.as_deref())
        .await
}

/// Creates or updates a webhook endpoint, storing its secret in OS credential storage.
///
/// # Errors
///
/// Returns [`AppError::Storage`] or [`AppError::SecretStore`] on validation/save error.
#[tauri::command]
#[specta::specta]
pub async fn upsert_webhook_endpoint(
    manager: State<'_, SharedSessionManager>,
    input: UpsertWebhookInput,
) -> Result<Vec<WebhookEndpointDto>, AppError> {
    manager.upsert_webhook_endpoint(input).await
}

/// Deletes a configured webhook endpoint.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on deletion failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_webhook_endpoint(
    manager: State<'_, SharedSessionManager>,
    endpoint_id: String,
) -> Result<Vec<WebhookEndpointDto>, AppError> {
    manager.delete_webhook_endpoint(&endpoint_id).await
}

/// Manually retries a failed or pending webhook outbox delivery immediately.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if `outbox_id` is missing or update fails.
#[tauri::command]
#[specta::specta]
pub async fn retry_webhook(
    manager: State<'_, SharedSessionManager>,
    outbox_id: String,
) -> Result<WebhookOutboxDto, AppError> {
    manager.retry_webhook(&outbox_id).await
}

/// Dispatches all due webhook outbox items and returns the delivered count.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on database error.
#[tauri::command]
#[specta::specta]
pub async fn dispatch_pending_webhooks(
    manager: State<'_, SharedSessionManager>,
) -> Result<u32, AppError> {
    manager.dispatch_pending_webhooks().await
}

/// Returns sanitized settings without raw secrets.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn get_settings(manager: State<'_, SharedSessionManager>) -> Result<AppSettingsDto, AppError> {
    Ok(manager.get_settings())
}

/// Persists updated settings and stores any provided API keys in OS credential storage.
///
/// # Errors
///
/// Propagates [`AppError`] on invalid URLs, secret store errors, or file write failures.
#[tauri::command]
#[specta::specta]
pub async fn save_settings(
    manager: State<'_, SharedSessionManager>,
    input: SaveAppSettingsInput,
) -> Result<AppSettingsDto, AppError> {
    manager.save_settings(input).await
}

/// Lists all local STT model manifest entries and their installation status.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn list_models(
    manager: State<'_, SharedSessionManager>,
) -> Result<Vec<ModelStatusDto>, AppError> {
    Ok(manager.list_models())
}

/// Downloads and validates a local STT model from its manifest repository.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn download_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.download_model(&model_id).await
}

/// Verifies on-disk presence, non-zero size, and SHA-256 digests for a local STT model.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn verify_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.verify_model(&model_id).await
}

/// Safely deletes an installed local STT model directory inside `models_dir`.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.delete_model(&model_id).await
}

/// Requests cooperative cancellation of an in-flight local STT model download.
///
/// Returns `true` if an active download for `model_id` was signalled to cancel.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn cancel_model_download(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<bool, AppError> {
    Ok(manager.cancel_model_download(&model_id))
}

/// Toggles compact always-on-top floating mode for the live call window and updates snapshot state.
///
/// # Errors
///
/// Returns [`AppError::Internal`] if window resizing or always-on-top fails.
#[tauri::command]
#[specta::specta]
pub fn set_compact_mode(
    window: WebviewWindow,
    manager: State<'_, SharedSessionManager>,
    compact: bool,
) -> Result<SessionSnapshotDto, AppError> {
    window
        .set_always_on_top(compact)
        .map_err(|err| AppError::Internal(format!("set always_on_top failed: {err}")))?;
    let (min_size, target_size) = if compact {
        (
            Size::Logical(LogicalSize::new(360.0, 480.0)),
            Size::Logical(LogicalSize::new(420.0, 640.0)),
        )
    } else {
        (
            Size::Logical(LogicalSize::new(960.0, 640.0)),
            Size::Logical(LogicalSize::new(1280.0, 840.0)),
        )
    };
    window
        .set_min_size(Some(min_size))
        .map_err(|err| AppError::Internal(format!("set window min_size failed: {err}")))?;
    window
        .set_size(target_size)
        .map_err(|err| AppError::Internal(format!("set window size failed: {err}")))?;
    Ok(manager.set_compact_mode(compact))
}
