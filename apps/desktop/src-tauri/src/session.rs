//! Session lifecycle state machine, audio/STT/storage/LLM orchestration, and settings persistence.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use audio_capture::{AudioCaptureBackend, AudioCaptureEngine, CaptureSessionHandle, DspConfig};
use chrono::Utc;
use core_types::{
    AskAiTurnState, CoachingCard, CoachingCardKind, LanguageMode, McpInvocationOrigin,
    McpInvocationRecord, McpToolProposal, MeetingMetrics, SessionState, SpeakerChannel, SttMode,
    SummaryDocument, TranscriptEvent, VietnameseLocalPipeline,
};
use live_agent::{
    canonicalize_json, AskAiTurnOutcome, ChatMessage, HybridLlmClient, LiveAgentEvent,
    LiveOrchestrator, LiveOrchestratorConfig, LlmCompletionRequest, PostCallSummarizer,
    ProposalResolution, SummarizerConfig, DEFAULT_MCP_ENTRY_MAX_CHARS,
};
use mcp_host::{
    redact_secret as redact_mcp_secret, McpConfigFile, McpConnector, McpPoolConfig,
    McpServerConfig, McpServerPool, McpTransportConfig, RmcpConnector, MCP_CONFIG_FILE_NAME,
};
use storage_export::{
    export_meeting_markdown, MeetingRepository, NewMeeting, SecretStore, WebhookDispatcher,
    WebhookEndpoint,
};
use stt_engine::{
    default_model_manifest, redact_secret as redact_stt_secret, validate_cloud_ws_url,
    AutoFallbackSttProvider, CancelDownloadToken, CloudSttConfig, CloudWsSttProvider,
    FallbackNoticeCallback, LocalSttBuilder, LocalSttProvider, ModelDownloadProgress,
    ModelDownloadProgressFn, ModelManager, SttError, SttFallbackNotice, SttSessionConfig,
    TranscriptionProvider,
};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::dto::{
    AppSettingsDto, AskAiTurnResponseDto, AudioDevicesDto, BootstrapStateDto,
    ExportMarkdownResultDto, LlmProfileDto, LlmProviderKindDto, McpProposalResolutionDto,
    McpServerDto, McpServerStateDto, McpServerTestResultDto, McpTransportInput, MeetingDetailDto,
    MeetingRecordDto, MeetingSearchHitDto, ModelStatusDto, RunPreCallMcpToolInput,
    SaveAppSettingsInput, SessionSnapshotDto, SetMcpToolPolicyInput, StartMeetingRequest,
    UpsertMcpServerInput, UpsertWebhookInput, WebhookEndpointDto, WebhookOutboxDto,
};
use crate::error::AppError;
use crate::events::{
    AskAiTurnStateEvent, AudioMeterEvent, CoachingCardEvent, McpProposalEvent, McpResultEvent,
    MetricsEvent, ModelDownloadProgressEvent, SessionEventSink, SessionRuntimeEvent,
    SessionStateEvent, TranscriptStreamEvent,
};

const DEFAULT_CLOUD_FALLBACK_THRESHOLD: Duration = Duration::from_secs(5);
const METER_SPEECH_RMS_THRESHOLD: f32 = 0.015;
const LIVE_INGEST_CHANNEL_CAPACITY: usize = 64;
const LIVE_EVENT_FLUSH_CHANNEL_CAPACITY: usize = 16;

/// Filesystem root paths used by the desktop application for SQLite, models, WAVs, exports, and settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// Root directory (`%LOCALAPPDATA%\call-agent` in production, tempdir in tests).
    pub root_dir: PathBuf,
    /// SQLite database directory (`<root>/data`).
    pub data_dir: PathBuf,
    /// Local STT model cache directory (`<root>/models`).
    pub models_dir: PathBuf,
    /// Local stereo WAV recording directory (`<root>/recordings`).
    pub recordings_dir: PathBuf,
    /// Default Markdown export directory (`<root>/exports`).
    pub export_dir: PathBuf,
    /// Non-secret JSON settings directory (`<root>/config`).
    pub config_dir: PathBuf,
}

impl AppPaths {
    /// Constructs [`AppPaths`] rooted under `root_dir`.
    #[must_use]
    pub fn from_root(root_dir: impl AsRef<Path>) -> Self {
        let root = root_dir.as_ref().to_path_buf();
        Self {
            data_dir: root.join("data"),
            models_dir: root.join("models"),
            recordings_dir: root.join("recordings"),
            export_dir: root.join("exports"),
            config_dir: root.join("config"),
            root_dir: root,
        }
    }

    /// Resolves the standard per-user local data directory (`%LOCALAPPDATA%\call-agent`).
    #[must_use]
    pub fn default_local() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share"))
            })
            .unwrap_or_else(|| std::env::temp_dir().join("call-agent-data"));
        Self::from_root(base.join("call-agent"))
    }

    /// Returns the SQLite database file path (`<data_dir>/meetings.db`).
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("meetings.db")
    }

    /// Returns the JSON settings file path (`<config_dir>/settings.json`).
    #[must_use]
    pub fn settings_path(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    /// Returns the MCP servers JSON configuration path (`<config_dir>/mcp_servers.json`).
    #[must_use]
    pub fn mcp_servers_path(&self) -> PathBuf {
        self.config_dir.join(MCP_CONFIG_FILE_NAME)
    }
}

/// Factory abstraction creating [`TranscriptionProvider`] instances so tests can inject fakes.
pub trait SttProviderFactory: Send + Sync {
    /// Creates a [`TranscriptionProvider`] configured from `cfg`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError`] if license acceptance or local model validation fails.
    fn create(&self, cfg: &SttSessionConfig) -> Result<Box<dyn TranscriptionProvider>, SttError>;
}

/// Production [`SttProviderFactory`] constructing [`LocalSttProvider`] from validated ONNX artifacts.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalSttFactory;

impl SttProviderFactory for LocalSttFactory {
    fn create(&self, cfg: &SttSessionConfig) -> Result<Box<dyn TranscriptionProvider>, SttError> {
        let provider = LocalSttProvider::from_config(cfg)?;
        Ok(Box::new(provider))
    }
}

struct ActiveCallState {
    meeting_id: String,
    title: String,
    started_at_ms: i64,
    paused: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    intel_stop_tx: watch::Sender<bool>,
    capture: Option<CaptureSessionHandle>,
    stt_provider: Arc<AsyncMutex<Box<dyn TranscriptionProvider>>>,
    orchestrator: Arc<LiveOrchestrator>,
    live_event_flush_tx: mpsc::Sender<oneshot::Sender<()>>,
    audio_task: Option<JoinHandle<()>>,
    meter_task: Option<JoinHandle<()>>,
    metrics_task: Option<JoinHandle<()>>,
    transcript_task: Option<JoinHandle<()>>,
    intelligence_task: Option<JoinHandle<()>>,
    live_event_task: Option<JoinHandle<()>>,
}

struct PreviewCaptureState {
    stop_tx: watch::Sender<bool>,
    capture: Option<CaptureSessionHandle>,
    meter_task: Option<JoinHandle<()>>,
}

struct SessionInner {
    state: SessionState,
    stt_mode: SttMode,
    language_mode: LanguageMode,
    compact_mode: bool,
    fallback_notice: Option<String>,
    recovered_meetings: Vec<MeetingRecordDto>,
    metrics: MeetingMetrics,
    active: Option<ActiveCallState>,
    preview: Option<PreviewCaptureState>,
    last_completed_meeting_id: Option<String>,
    staged_pre_call_invocations: Vec<McpInvocationRecord>,
}

/// Composition root coordinating audio capture, STT, SQLite/FTS5 storage, MCP host, live orchestrator, and webhooks.
pub struct SessionManager {
    paths: AppPaths,
    repo: MeetingRepository,
    secrets: Arc<dyn SecretStore>,
    audio_backend: Arc<dyn AudioCaptureBackend>,
    stt_factory: Arc<dyn SttProviderFactory>,
    model_manager: Mutex<ModelManager>,
    active_downloads: Arc<Mutex<HashMap<String, CancelDownloadToken>>>,
    cloud_fallback_threshold: Mutex<Duration>,
    llm_client: HybridLlmClient,
    mcp_pool: Arc<McpServerPool>,
    mcp_config: Mutex<McpConfigFile>,
    webhook_dispatcher: WebhookDispatcher,
    event_sink: Arc<dyn SessionEventSink>,
    settings: Mutex<AppSettingsDto>,
    inner: Arc<Mutex<SessionInner>>,
    transition_gate: AsyncMutex<()>,
}

impl std::fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionManager")
            .field("paths", &self.paths)
            .field("snapshot", &self.session_snapshot())
            .finish_non_exhaustive()
    }
}

impl SessionManager {
    /// Initializes storage, loads settings and MCP servers, and runs startup crash recovery (`recording` -> `recovered`).
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::Io`] if required local directories cannot be created
    /// - [`AppError::Storage`] if SQLite connection, migrations, or crash recovery fail
    /// - [`AppError::Agent`] if the HTTP LLM client cannot be built
    pub async fn initialize(
        paths: AppPaths,
        secrets: Arc<dyn SecretStore>,
        audio_backend: Arc<dyn AudioCaptureBackend>,
        stt_factory: Arc<dyn SttProviderFactory>,
        event_sink: Arc<dyn SessionEventSink>,
    ) -> Result<Self, AppError> {
        Self::initialize_with_mcp_connector(
            paths,
            secrets,
            audio_backend,
            stt_factory,
            event_sink,
            Arc::new(RmcpConnector),
        )
        .await
    }

    /// Initializes [`SessionManager`] with an explicit [`McpConnector`] (used for testing with mock MCP servers).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Io`], [`AppError::Storage`], or [`AppError::Agent`] on initialization failure.
    pub async fn initialize_with_mcp_connector(
        paths: AppPaths,
        secrets: Arc<dyn SecretStore>,
        audio_backend: Arc<dyn AudioCaptureBackend>,
        stt_factory: Arc<dyn SttProviderFactory>,
        event_sink: Arc<dyn SessionEventSink>,
        mcp_connector: Arc<dyn McpConnector>,
    ) -> Result<Self, AppError> {
        tokio::fs::create_dir_all(&paths.data_dir).await?;
        tokio::fs::create_dir_all(&paths.models_dir).await?;
        tokio::fs::create_dir_all(&paths.recordings_dir).await?;
        tokio::fs::create_dir_all(&paths.export_dir).await?;
        tokio::fs::create_dir_all(&paths.config_dir).await?;

        let repo = MeetingRepository::connect(&paths.db_path()).await?;
        let recovered_records = repo.recover_crashed_meetings().await?;
        let recovered_meetings: Vec<MeetingRecordDto> =
            recovered_records.into_iter().map(Into::into).collect();

        let llm_client = HybridLlmClient::new()?;
        let model_manager = ModelManager::new()?;
        let webhook_dispatcher = WebhookDispatcher::new(repo.clone(), Arc::clone(&secrets))?;
        let mut settings = load_or_default_settings(&paths).await;
        refresh_secret_flags(&mut settings, secrets.as_ref());

        let mcp_path = paths.mcp_servers_path();
        let mcp_config = tokio::task::spawn_blocking(move || McpConfigFile::load(&mcp_path))
            .await
            .map_err(|err| AppError::Internal(format!("load mcp config task failed: {err}")))?
            .unwrap_or_default();
        let mcp_pool = Arc::new(McpServerPool::with_connector(
            McpPoolConfig::default(),
            mcp_connector,
        ));

        let initial_state = if recovered_meetings.is_empty() {
            SessionState::Idle
        } else {
            SessionState::Recovered
        };

        let inner = SessionInner {
            state: initial_state,
            stt_mode: settings.stt_mode,
            language_mode: settings.language_mode,
            compact_mode: false,
            fallback_notice: None,
            recovered_meetings,
            metrics: MeetingMetrics::default(),
            active: None,
            preview: None,
            last_completed_meeting_id: None,
            staged_pre_call_invocations: Vec::new(),
        };

        Ok(Self {
            paths,
            repo,
            secrets,
            audio_backend,
            stt_factory,
            model_manager: Mutex::new(model_manager),
            active_downloads: Arc::new(Mutex::new(HashMap::new())),
            cloud_fallback_threshold: Mutex::new(DEFAULT_CLOUD_FALLBACK_THRESHOLD),
            llm_client,
            mcp_pool,
            mcp_config: Mutex::new(mcp_config),
            webhook_dispatcher,
            event_sink,
            settings: Mutex::new(settings),
            inner: Arc::new(Mutex::new(inner)),
            transition_gate: AsyncMutex::new(()),
        })
    }

    /// Overrides the Cloud STT disconnect threshold before automatic failover to Local STT
    /// (intended for fast deterministic integration tests).
    pub fn set_cloud_fallback_threshold_for_test(&self, threshold: Duration) {
        let mut guard = self
            .cloud_fallback_threshold
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = threshold;
    }

    /// Overrides the HTTP/HTTPS base URL used by [`ModelManager`] downloads
    /// (intended for deterministic offline loopback tests).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Stt`] if `base_url` fails URL safety validation or HTTP client initialization.
    pub fn set_model_download_base_url_for_test(
        &self,
        base_url: Option<String>,
    ) -> Result<(), AppError> {
        let next = ModelManager::with_manifest_and_base_url(default_model_manifest(), base_url)?;
        let mut guard = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = next;
        Ok(())
    }

    /// Returns a synchronous snapshot of the current session state machine.
    #[must_use]
    pub fn session_snapshot(&self) -> SessionSnapshotDto {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let (active_meeting_id, active_title) = match &guard.active {
            Some(active) => (Some(active.meeting_id.clone()), Some(active.title.clone())),
            None => (None, None),
        };
        let metrics = match &guard.active {
            Some(active) => active.orchestrator.metrics_snapshot(),
            None => guard.metrics.clone(),
        };
        SessionSnapshotDto {
            state: guard.state,
            active_meeting_id,
            active_title,
            stt_mode: guard.stt_mode,
            language_mode: guard.language_mode,
            compact_mode: guard.compact_mode,
            fallback_notice: guard.fallback_notice.clone(),
            recovered_meetings: guard.recovered_meetings.clone(),
            metrics,
        }
    }

    /// Updates compact always-on-top mode state tracked inside [`SessionSnapshotDto`].
    #[must_use]
    pub fn set_compact_mode(&self, compact: bool) -> SessionSnapshotDto {
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.compact_mode = compact;
        }
        self.session_snapshot()
    }

    /// Returns full startup state for the frontend including recovered sessions, devices, models, MCP servers, and history.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] or [`AppError::Audio`] if database or device queries fail.
    pub async fn bootstrap_state(&self) -> Result<BootstrapStateDto, AppError> {
        let session = self.session_snapshot();
        let settings = self.get_settings();
        let audio_devices = self.list_audio_devices()?;
        let models = self.list_models();
        let webhooks = self.list_webhooks().await?;
        let mcp_servers = self.list_mcp_servers().await?;
        let recent_meetings = self.list_meetings(50, 0).await?;

        Ok(BootstrapStateDto {
            session,
            settings,
            audio_devices,
            models,
            webhooks,
            mcp_servers,
            recent_meetings,
        })
    }

    /// Transitions [`SessionState`] to [`SessionState::PreCallReady`] when no live call is active.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if a session is currently recording, paused, or finalizing.
    pub async fn enter_pre_call(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.state {
                SessionState::Idle
                | SessionState::PreCallReady
                | SessionState::Completed
                | SessionState::Recovered
                | SessionState::Error => {
                    guard.state = SessionState::PreCallReady;
                    guard.fallback_notice = None;
                }
                state => {
                    return Err(AppError::InvalidState {
                        from: state,
                        action: "enter_pre_call".to_owned(),
                    });
                }
            }
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Dismisses the startup crash recovery banner and moves back to [`SessionState::Idle`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if a recording session is currently active.
    pub async fn dismiss_recovery(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(
                guard.state,
                SessionState::Recording | SessionState::Paused | SessionState::Finalizing
            ) {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "dismiss_recovery".to_owned(),
                });
            }
            guard.recovered_meetings.clear();
            if guard.state == SessionState::Recovered {
                guard.state = SessionState::Idle;
            }
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Enumerates available audio microphone and system loopback devices.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Audio`] if OS audio device enumeration fails.
    pub fn list_audio_devices(&self) -> Result<AudioDevicesDto, AppError> {
        let inputs = self.audio_backend.list_input_devices()?;
        let outputs = self.audio_backend.list_output_devices()?;
        Ok(AudioDevicesDto { inputs, outputs })
    }

    /// Starts pre-call dual-channel RMS metering preview without writing audio to disk or STT.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::SessionAlreadyActive`] if a live call is active, or
    /// [`AppError::Audio`] if opening audio preview devices fails.
    pub async fn start_audio_preview(
        &self,
        input_device_id: Option<String>,
        output_device_id: Option<String>,
    ) -> Result<(), AppError> {
        let _gate = self.transition_gate.lock().await;
        self.stop_preview_internal().await;

        let (dsp_cfg, fallback_in, fallback_out, state) = {
            let s = self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (
                DspConfig {
                    aec_enabled: s.aec_enabled,
                    headphone_mode: s.headphone_mode,
                    noise_suppression: s.noise_suppression,
                    agc_enabled: s.agc_enabled,
                },
                s.selected_input_device_id,
                s.selected_output_device_id,
                g.state,
            )
        };

        if matches!(
            state,
            SessionState::Recording | SessionState::Paused | SessionState::Finalizing
        ) {
            return Err(AppError::SessionAlreadyActive);
        }

        let input = input_device_id.or(fallback_in);
        let output = output_device_id.or(fallback_out);
        let mut capture = AudioCaptureEngine::start(
            Arc::clone(&self.audio_backend),
            input.as_deref(),
            output.as_deref(),
            dsp_cfg,
            None,
        )?;

        let Some(mut audio_rx) = take_audio_rx(&mut capture) else {
            return Err(AppError::Internal(
                "preview audio receiver unavailable".to_owned(),
            ));
        };
        let Some(mut meter_rx) = take_meter_rx(&mut capture) else {
            return Err(AppError::Internal(
                "preview meter receiver unavailable".to_owned(),
            ));
        };

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let sink = Arc::clone(&self.event_sink);
        let meter_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    maybe_meter = meter_rx.recv() => {
                        match maybe_meter {
                            Some(reading) => sink.emit(SessionRuntimeEvent::AudioMeter(AudioMeterEvent { reading })),
                            None => break,
                        }
                    }
                    maybe_audio = audio_rx.recv() => {
                        if maybe_audio.is_none() {
                            break;
                        }
                    }
                }
            }
        });

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.preview = Some(PreviewCaptureState {
            stop_tx,
            capture: Some(capture),
            meter_task: Some(meter_task),
        });
        Ok(())
    }

    /// Stops any active pre-call audio meter preview.
    pub async fn stop_audio_preview(&self) {
        let _gate = self.transition_gate.lock().await;
        self.stop_preview_internal().await;
    }

    async fn stop_preview_internal(&self) {
        let preview = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.preview.take()
        };
        if let Some(mut p) = preview {
            let _ = p.stop_tx.send(true);
            if let Some(capture) = p.capture.take() {
                let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
            }
            if let Some(task) = p.meter_task.take() {
                let _ = task.await;
            }
        }
    }

    /// Starts a live dual-channel meeting recording and transcription session.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::SessionAlreadyActive`] if a session is already `Recording`, `Paused`, or `Finalizing`
    /// - [`AppError::Stt`] if license acceptance or model validation fails
    /// - [`AppError::Audio`] if audio device initialization fails
    /// - [`AppError::Storage`] if creating the SQLite meeting record fails
    pub async fn start_meeting(
        &self,
        req: StartMeetingRequest,
    ) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        self.stop_preview_internal().await;

        let current_state = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state
        };
        if matches!(
            current_state,
            SessionState::Recording | SessionState::Paused | SessionState::Finalizing
        ) {
            return Err(AppError::SessionAlreadyActive);
        }

        let settings_snapshot = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        let requested_stt = req.stt_mode.unwrap_or(settings_snapshot.stt_mode);
        let language = req.language_mode.unwrap_or(settings_snapshot.language_mode);
        let vi_pipeline = req.vi_pipeline.unwrap_or(settings_snapshot.vi_pipeline);
        let non_commercial_accepted = req
            .non_commercial_license_accepted
            .unwrap_or(settings_snapshot.non_commercial_license_accepted);

        let stt_cfg = SttSessionConfig {
            language,
            vi_pipeline,
            models_dir: PathBuf::from(&settings_snapshot.models_dir),
            non_commercial_license_accepted: non_commercial_accepted,
            partial_interval_ms: 500,
            max_speech_duration_secs: 30,
        };

        let meeting_id = Uuid::new_v4().to_string();
        let title = if req.title.trim().is_empty() {
            format!("Cuoc hop {}", Utc::now().format("%d/%m %H:%M"))
        } else {
            req.title.trim().to_owned()
        };
        let started_at_ms = Utc::now().timestamp_millis();

        let startup_fallback_notice: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let startup_fell_back_to_local = Arc::new(AtomicBool::new(false));

        let (mut stt_provider, transcript_rx, initial_effective_stt): (
            Box<dyn TranscriptionProvider>,
            mpsc::Receiver<TranscriptEvent>,
            SttMode,
        ) = if requested_stt == SttMode::CloudWs {
            let cloud_api_key = self
                .secrets
                .get_secret(&settings_snapshot.cloud_stt_secret_ref)?
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .ok_or_else(|| {
                    AppError::InvalidInput(
                        "Cloud WebSocket STT yêu cầu cấu hình Cloud STT API Key trong Cài đặt."
                            .to_owned(),
                    )
                })?;

            let endpoint_override = settings_snapshot
                .cloud_stt_endpoint_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let Some(ref endpoint) = endpoint_override {
                validate_cloud_ws_url(endpoint)
                    .map_err(|err| AppError::InvalidInput(err.to_string()))?;
            }

            let threshold = *self
                .cloud_fallback_threshold
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut cloud_cfg = CloudSttConfig {
                provider: settings_snapshot.cloud_stt_provider,
                api_key: cloud_api_key.clone(),
                endpoint_override,
                fallback_disconnect_threshold: threshold,
                ..CloudSttConfig::default()
            };
            if threshold < cloud_cfg.reconnect_backoff_initial {
                let fast_backoff = (threshold / 3).max(Duration::from_millis(15));
                cloud_cfg.reconnect_backoff_initial = fast_backoff;
                cloud_cfg.reconnect_backoff_max = threshold.max(fast_backoff);
            }

            let cloud_provider = CloudWsSttProvider::new(cloud_cfg)?;
            let factory_for_fallback = Arc::clone(&self.stt_factory);
            let local_builder: LocalSttBuilder =
                Arc::new(move |cfg: &SttSessionConfig| factory_for_fallback.create(cfg));

            let cb_inner = Arc::clone(&self.inner);
            let cb_sink = Arc::clone(&self.event_sink);
            let cb_meeting_id = meeting_id.clone();
            let cb_startup_notice = Arc::clone(&startup_fallback_notice);
            let cb_startup_local = Arc::clone(&startup_fell_back_to_local);
            let cb_api_key = cloud_api_key;
            let on_fallback: FallbackNoticeCallback = Arc::new(move |notice: SttFallbackNotice| {
                let message = format_fallback_notice(&notice, &cb_api_key);
                let emit_event = {
                    let mut guard = cb_inner.lock().unwrap_or_else(PoisonError::into_inner);
                    let is_active_meeting = guard
                        .active
                        .as_ref()
                        .is_some_and(|active| active.meeting_id == cb_meeting_id);
                    if is_active_meeting {
                        if notice.local_active {
                            guard.stt_mode = SttMode::Local;
                        }
                        guard.fallback_notice = Some(message);
                        Some(SessionStateEvent {
                            state: guard.state,
                            meeting_id: Some(cb_meeting_id.clone()),
                            stt_mode: guard.stt_mode,
                            fallback_notice: guard.fallback_notice.clone(),
                            error_message: None,
                        })
                    } else {
                        if notice.local_active {
                            cb_startup_local.store(true, Ordering::Release);
                        }
                        let mut startup = cb_startup_notice
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        *startup = Some(message);
                        None
                    }
                };
                if let Some(ev) = emit_event {
                    cb_sink.emit(SessionRuntimeEvent::SessionState(ev));
                }
            });

            let mut auto_provider =
                AutoFallbackSttProvider::new(cloud_provider, local_builder, Some(on_fallback));
            let rx = auto_provider.start(&meeting_id, stt_cfg).await?;
            let effective = if auto_provider.is_local_active() {
                SttMode::Local
            } else {
                SttMode::CloudWs
            };
            (Box::new(auto_provider), rx, effective)
        } else {
            let stt_factory = Arc::clone(&self.stt_factory);
            let cfg_for_build = stt_cfg.clone();
            let mut provider =
                tokio::task::spawn_blocking(move || stt_factory.create(&cfg_for_build))
                    .await
                    .map_err(|err| AppError::Internal(format!("STT init task failed: {err}")))??;
            let rx = provider.start(&meeting_id, stt_cfg).await?;
            (provider, rx, SttMode::Local)
        };

        let wav_path = if settings_snapshot.record_audio_wav {
            Some(self.paths.recordings_dir.join(format!("{meeting_id}.wav")))
        } else {
            None
        };

        let dsp_cfg = DspConfig {
            aec_enabled: settings_snapshot.aec_enabled,
            headphone_mode: settings_snapshot.headphone_mode,
            noise_suppression: settings_snapshot.noise_suppression,
            agc_enabled: settings_snapshot.agc_enabled,
        };
        let input_id = req
            .input_device_id
            .or(settings_snapshot.selected_input_device_id);
        let output_id = req
            .output_device_id
            .or(settings_snapshot.selected_output_device_id);

        let mut capture = match AudioCaptureEngine::start(
            Arc::clone(&self.audio_backend),
            input_id.as_deref(),
            output_id.as_deref(),
            dsp_cfg,
            wav_path.clone(),
        ) {
            Ok(cap) => cap,
            Err(err) => {
                let _ = stt_provider.stop().await;
                return Err(AppError::from(err));
            }
        };

        let effective_stt_for_db = if startup_fell_back_to_local.load(Ordering::Acquire) {
            SttMode::Local
        } else {
            initial_effective_stt
        };

        let audio_path_str = wav_path.as_ref().map(|p| p.display().to_string());
        if let Err(err) = self
            .repo
            .create_meeting(NewMeeting {
                id: meeting_id.clone(),
                title: title.clone(),
                started_at: started_at_ms,
                stt_mode: effective_stt_for_db,
                language_mode: language,
                audio_path: audio_path_str,
                pre_call_brief: req.pre_call_brief.clone(),
            })
            .await
        {
            let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
            let _ = stt_provider.stop().await;
            return Err(AppError::from(err));
        }

        let Some(audio_rx) = take_audio_rx(&mut capture) else {
            return Err(AppError::Internal(
                "audio pipeline receiver unavailable".to_owned(),
            ));
        };
        let Some(meter_rx) = take_meter_rx(&mut capture) else {
            return Err(AppError::Internal(
                "meter pipeline receiver unavailable".to_owned(),
            ));
        };

        // Best-effort hot-connect of enabled MCP servers before live routing starts.
        self.connect_enabled_mcp_servers().await;

        let staged_pre_call = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut guard.staged_pre_call_invocations)
        };
        for record in &staged_pre_call {
            if let Err(err) = self.repo.save_mcp_invocation(&meeting_id, record).await {
                eprintln!("failed to persist staged pre-call MCP invocation: {err}");
            }
        }

        let fast_profile = settings_snapshot.fast_llm.to_live_profile();
        let fast_api_key = self
            .secrets
            .get_secret(&fast_profile.secret_ref)?
            .unwrap_or_default();
        let mut orch_cfg = LiveOrchestratorConfig::new(fast_profile);
        orch_cfg.pre_call_brief = req.pre_call_brief.clone();
        let (orchestrator_raw, live_event_rx) = LiveOrchestrator::with_channel(
            orch_cfg,
            self.llm_client.clone(),
            fast_api_key,
            Arc::clone(&self.mcp_pool),
        );
        let orchestrator = Arc::new(orchestrator_raw);

        let paused = Arc::new(AtomicBool::new(false));
        let (stop_tx, stop_rx) = watch::channel(false);
        let (intel_stop_tx, intel_stop_rx) = watch::channel(false);
        let (live_ingest_tx, live_ingest_rx) = mpsc::channel(LIVE_INGEST_CHANNEL_CAPACITY);
        let (live_event_flush_tx, live_event_flush_rx) =
            mpsc::channel(LIVE_EVENT_FLUSH_CHANNEL_CAPACITY);
        let stt_shared = Arc::new(AsyncMutex::new(stt_provider));

        let live_event_task = spawn_live_event_consumer(
            meeting_id.clone(),
            live_event_rx,
            live_event_flush_rx,
            self.repo.clone(),
            Arc::clone(&self.event_sink),
        );
        let audio_task = spawn_audio_forwarder(
            audio_rx,
            Arc::clone(&paused),
            stop_rx.clone(),
            Arc::clone(&stt_shared),
            Arc::clone(&orchestrator),
        );
        let metrics_task = spawn_metrics_ticker(
            Arc::clone(&orchestrator),
            stop_rx.clone(),
            Arc::clone(&self.event_sink),
        );
        let meter_task = spawn_meter_forwarder(meter_rx, stop_rx, Arc::clone(&self.event_sink));
        let transcript_task = spawn_transcript_collector(
            transcript_rx,
            self.repo.clone(),
            live_ingest_tx,
            Arc::clone(&self.event_sink),
        );
        let intelligence_task = spawn_intelligence_worker(
            live_ingest_rx,
            intel_stop_rx,
            Arc::clone(&orchestrator),
            live_event_flush_tx.clone(),
            Arc::clone(&self.event_sink),
        );

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let final_effective_stt = if startup_fell_back_to_local.load(Ordering::Acquire) {
                SttMode::Local
            } else {
                initial_effective_stt
            };
            let initial_notice = startup_fallback_notice
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            guard.state = SessionState::Recording;
            guard.stt_mode = final_effective_stt;
            guard.language_mode = language;
            guard.fallback_notice = initial_notice;
            guard.metrics = MeetingMetrics::default();
            guard.active = Some(ActiveCallState {
                meeting_id,
                title,
                started_at_ms,
                paused,
                stop_tx,
                intel_stop_tx,
                capture: Some(capture),
                stt_provider: stt_shared,
                orchestrator,
                live_event_flush_tx,
                audio_task: Some(audio_task),
                meter_task: Some(meter_task),
                metrics_task: Some(metrics_task),
                transcript_task: Some(transcript_task),
                intelligence_task: Some(intelligence_task),
                live_event_task: Some(live_event_task),
            });
        }

        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Pauses audio forwarding to STT while keeping the SQLite meeting record open.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if the session is not currently [`SessionState::Recording`].
    pub async fn pause_meeting(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let meeting_id = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.state != SessionState::Recording {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "pause_meeting".to_owned(),
                });
            }
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            active.paused.store(true, Ordering::Release);
            active.meeting_id.clone()
        };

        self.repo
            .update_meeting_status(&meeting_id, SessionState::Paused)
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = SessionState::Paused;
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Resumes a paused meeting session back to [`SessionState::Recording`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if the session is not currently [`SessionState::Paused`].
    pub async fn resume_meeting(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let meeting_id = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.state != SessionState::Paused {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "resume_meeting".to_owned(),
                });
            }
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            active.paused.store(false, Ordering::Release);
            active.meeting_id.clone()
        };

        self.repo
            .update_meeting_status(&meeting_id, SessionState::Recording)
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = SessionState::Recording;
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Switches the spoken language profile (hot-switching an active STT session if recording).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Stt`] if reloading language models fails.
    pub async fn switch_language(
        &self,
        language: LanguageMode,
    ) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let stt_opt = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|a| Arc::clone(&a.stt_provider))
        };

        if let Some(stt_arc) = stt_opt {
            let mut stt = stt_arc.lock().await;
            stt.switch_language(language).await?;
        }

        {
            let mut s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            s.language_mode = language;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.language_mode = language;
        }
        let settings_copy = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let _ = persist_settings(&self.paths, &settings_copy).await;

        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Stops the active recording, flushes STT, runs 3-part summarization, and queues webhooks.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidState`] if no session is `Recording` or `Paused`
    /// - [`AppError::Stt`] if flushing trailing STT fails
    /// - [`AppError::Storage`] if updating SQLite fails
    pub async fn stop_meeting(&self) -> Result<MeetingDetailDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let mut active = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(guard.state, SessionState::Recording | SessionState::Paused) {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "stop_meeting".to_owned(),
                });
            }
            guard.state = SessionState::Finalizing;
            guard.active.take().ok_or(AppError::NoActiveSession)?
        };

        self.repo
            .update_meeting_status(&active.meeting_id, SessionState::Finalizing)
            .await?;
        self.emit_session_state(&self.session_snapshot(), None);

        let _ = active.stop_tx.send(true);
        if let Some(capture) = active.capture.take() {
            let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
        }
        if let Some(task) = active.audio_task.take() {
            let _ = task.await;
        }
        if let Some(task) = active.meter_task.take() {
            let _ = task.await;
        }
        if let Some(task) = active.metrics_task.take() {
            let _ = task.await;
        }

        {
            let mut stt = active.stt_provider.lock().await;
            stt.stop().await?;
        }
        if let Some(task) = active.transcript_task.take() {
            let _ = task.await;
        }
        let _ = active.intel_stop_tx.send(true);
        if let Some(task) = active.intelligence_task.take() {
            let _ = task.await;
        }

        let metrics = active.orchestrator.metrics_snapshot();
        flush_live_events(&active.live_event_flush_tx).await;
        let meeting_id = active.meeting_id.clone();
        let started_at_ms = active.started_at_ms;
        let live_event_task = active.live_event_task.take();
        // Drop orchestrator & flush channel so live_event_task exits after draining all queued events.
        drop(active);
        if let Some(task) = live_event_task {
            let _ = task.await;
        }

        let ended_at = Utc::now().timestamp_millis();
        let duration_ms = u64::try_from(ended_at.saturating_sub(started_at_ms).max(0)).unwrap_or(0);

        self.repo
            .finalize_meeting(
                &meeting_id,
                SessionState::Finalizing,
                ended_at,
                duration_ms,
                Some(&metrics),
            )
            .await?;

        let summary_notice = self.try_summarize_and_save(&meeting_id).await;

        self.repo
            .finalize_meeting(
                &meeting_id,
                SessionState::Completed,
                ended_at,
                duration_ms,
                Some(&metrics),
            )
            .await?;

        let detail_for_hooks = self.repo.get_meeting_detail(&meeting_id).await?;
        let now_ms = Utc::now().timestamp_millis();
        let queued = self
            .repo
            .enqueue_webhooks_for_completed_meeting(&detail_for_hooks, now_ms)
            .await?;
        if !queued.is_empty() {
            let _ = self.webhook_dispatcher.dispatch_due_once(now_ms).await;
        }

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = SessionState::Completed;
            guard.metrics = metrics;
            guard.last_completed_meeting_id = Some(meeting_id.clone());
            if summary_notice.is_some() {
                guard.fallback_notice = summary_notice;
            }
        }
        self.emit_session_state(&self.session_snapshot(), None);

        self.get_meeting_detail(&meeting_id).await
    }

    /// Summarizes and completes a meeting that was recovered after an unexpected crash.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if the meeting is missing or DB update fails, or
    /// [`AppError::Agent`] if summarization fails on a non-empty transcript.
    pub async fn finalize_recovered_meeting(
        &self,
        meeting_id: &str,
    ) -> Result<MeetingDetailDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        if !detail.transcript.is_empty() {
            self.summarize_and_persist_strict(meeting_id).await?;
        }

        let ended_at = detail
            .meeting
            .ended_at
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let duration_ms = if detail.meeting.duration_ms > 0 {
            detail.meeting.duration_ms
        } else {
            detail
                .transcript
                .iter()
                .map(|s| s.end_ms)
                .max()
                .unwrap_or(0)
        };

        self.repo
            .finalize_meeting(
                meeting_id,
                SessionState::Completed,
                ended_at,
                duration_ms,
                detail.meeting.metrics.as_ref(),
            )
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.recovered_meetings.retain(|m| m.id != meeting_id);
            if guard.state == SessionState::Recovered && guard.recovered_meetings.is_empty() {
                guard.state = SessionState::Completed;
            }
            guard.last_completed_meeting_id = Some(meeting_id.to_owned());
        }
        self.emit_session_state(&self.session_snapshot(), None);
        self.get_meeting_detail(meeting_id).await
    }

    /// Runs an interactive Ask AI turn with full MCP tool calling (and approval suspend/resume when live).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `question` is blank, or [`AppError::Agent`] / [`AppError::Mcp`]
    /// if the LLM or MCP request fails.
    pub async fn ask_ai_now(&self, question: &str) -> Result<AskAiTurnResponseDto, AppError> {
        let trimmed = question.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "Ask AI question must not be empty".to_owned(),
            ));
        }

        let active_ctx = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|active| {
                (
                    active.meeting_id.clone(),
                    active.started_at_ms,
                    Arc::clone(&active.orchestrator),
                    active.live_event_flush_tx.clone(),
                )
            })
        };

        if let Some((meeting_id, started_at_ms, orchestrator, flush_tx)) = active_ctx {
            let now_ms = relative_now_ms(started_at_ms);
            let outcome = orchestrator.ask_ai(trimmed, now_ms).await?;
            flush_live_events(&flush_tx).await;
            return Ok(scope_ask_ai_outcome(&meeting_id, outcome));
        }

        // Post-call / idle fallback over the latest completed meeting transcript.
        let meeting_id_opt = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.last_completed_meeting_id.clone()
        };
        let transcript = if let Some(id) = &meeting_id_opt {
            self.repo
                .get_meeting_detail(id)
                .await
                .map(|d| d.transcript)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let ask_id = Uuid::new_v4().to_string();
        let meeting_label = meeting_id_opt.clone().unwrap_or_default();
        self.event_sink
            .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_label.clone(),
                ask_id: ask_id.clone(),
                state: AskAiTurnState::Streaming,
            }));

        let fast_profile = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fast_llm
            .to_live_profile();
        let api_key = self
            .secrets
            .get_secret(&fast_profile.secret_ref)?
            .unwrap_or_default();

        let prompt = build_ask_ai_prompt(trimmed, &transcript);
        let request = LlmCompletionRequest::new(vec![
            ChatMessage::system(
                "You are a concise, helpful live meeting assistant. Answer directly in the language of the question using only facts from the transcript when available.",
            ),
            ChatMessage::user(prompt),
        ]);

        let mut rx = match self
            .llm_client
            .stream_chat(&fast_profile, &api_key, &request)
            .await
        {
            Ok(rx) => rx,
            Err(err) => {
                self.event_sink
                    .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                        meeting_id: meeting_label,
                        ask_id,
                        state: AskAiTurnState::Failed,
                    }));
                return Err(AppError::from(err));
            }
        };

        let mut answer = String::new();
        while let Some(chunk_res) = rx.recv().await {
            match chunk_res {
                Ok(chunk) => answer.push_str(&chunk),
                Err(err) => {
                    self.event_sink.emit(SessionRuntimeEvent::AskAiTurnState(
                        AskAiTurnStateEvent {
                            meeting_id: meeting_label,
                            ask_id,
                            state: AskAiTurnState::Failed,
                        },
                    ));
                    return Err(AppError::from(err));
                }
            }
        }

        let card = CoachingCard {
            id: ask_id.clone(),
            kind: CoachingCardKind::ManualAnswer,
            title: trimmed.chars().take(72).collect(),
            content: answer.trim().to_owned(),
            source_mcp_invocation_ids: Vec::new(),
            created_at_ms: u64::try_from(Utc::now().timestamp_millis().max(0)).unwrap_or(0),
            triggered_by_segment_id: transcript.last().map(|s| s.segment_id),
        };

        if let Some(id) = &meeting_id_opt {
            let _ = self.repo.save_live_insight(id, &card).await;
        }

        self.event_sink
            .emit(SessionRuntimeEvent::CoachingCard(CoachingCardEvent {
                card: card.clone(),
            }));
        self.event_sink
            .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_label,
                ask_id: ask_id.clone(),
                state: AskAiTurnState::Completed,
            }));

        Ok(AskAiTurnResponseDto {
            ask_id,
            state: AskAiTurnState::Completed,
            card: Some(card),
            pending_proposal: None,
            mcp_records: Vec::new(),
        })
    }

    /// Approves a pending MCP tool proposal, executes the tool, persists the audit record, and resumes any paused Ask AI turn.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
    pub async fn approve_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpProposalResolutionDto, AppError> {
        self.resolve_mcp_proposal(proposal_id, true).await
    }

    /// Rejects a pending MCP tool proposal, persists the rejection record, and resumes any paused Ask AI turn without running the tool.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], or [`AppError::Agent`] on failure.
    pub async fn reject_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpProposalResolutionDto, AppError> {
        self.resolve_mcp_proposal(proposal_id, false).await
    }

    async fn resolve_mcp_proposal(
        &self,
        proposal_id: &str,
        approve: bool,
    ) -> Result<McpProposalResolutionDto, AppError> {
        let (meeting_id, started_at_ms, orchestrator, flush_tx) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            (
                active.meeting_id.clone(),
                active.started_at_ms,
                Arc::clone(&active.orchestrator),
                active.live_event_flush_tx.clone(),
            )
        };

        let local_proposal_id = unscope_id(&meeting_id, proposal_id);
        let now_ms = relative_now_ms(started_at_ms);
        let resolution = orchestrator
            .resolve_proposal(local_proposal_id, approve, now_ms)
            .await?;
        flush_live_events(&flush_tx).await;
        Ok(scope_proposal_resolution(&meeting_id, resolution))
    }

    /// Lists configured MCP servers merged with live pool status, discovered tools, and `has_auth_token` flags.
    ///
    /// # Errors
    ///
    /// Currently infallible; returns [`AppError`] only on unexpected runtime errors.
    pub async fn list_mcp_servers(&self) -> Result<Vec<McpServerDto>, AppError> {
        let configs = self
            .mcp_config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .servers
            .clone();
        let mut out = Vec::with_capacity(configs.len());
        for cfg in &configs {
            out.push(self.build_mcp_server_dto(cfg).await);
        }
        Ok(out)
    }

    /// Creates or updates an MCP server in `mcp_servers.json` and stores any Bearer token exclusively in [`SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Mcp`] on validation or persistence failure.
    pub async fn upsert_mcp_server(
        &self,
        input: UpsertMcpServerInput,
    ) -> Result<Vec<McpServerDto>, AppError> {
        let server_id = input.id.trim().to_owned();
        if server_id.is_empty() {
            return Err(AppError::InvalidInput(
                "MCP server id must not be empty".to_owned(),
            ));
        }

        let prev_ref = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file
                .server(&server_id)
                .and_then(|s| s.auth_secret_ref().map(ToOwned::to_owned))
        };

        let raw_token_ref = input.auth_token.as_deref();
        let transport = match input.transport {
            McpTransportInput::Stdio { command, args, env } => {
                McpTransportConfig::Stdio { command, args, env }
            }
            McpTransportInput::StreamableHttp {
                url,
                auth_secret_ref,
            } => {
                let trimmed_url = url.trim().to_owned();
                mcp_host::validate_server_url(&trimmed_url)?;

                let requested_ref = auth_secret_ref
                    .map(|r| r.trim().to_owned())
                    .filter(|r| !r.is_empty());

                let final_ref = match raw_token_ref {
                    Some(raw) if !raw.trim().is_empty() => {
                        let key = requested_ref
                            .or(prev_ref)
                            .unwrap_or_else(|| format!("mcp-server-{server_id}-bearer"));
                        self.secrets.set_secret(&key, raw.trim())?;
                        Some(key)
                    }
                    Some(_) => {
                        if let Some(key) = requested_ref.or(prev_ref) {
                            self.secrets.delete_secret(&key)?;
                        }
                        None
                    }
                    None => {
                        let candidate = requested_ref.or(prev_ref);
                        match candidate {
                            Some(key) if self.secrets.has_secret(&key).unwrap_or(false) => {
                                Some(key)
                            }
                            _ => None,
                        }
                    }
                };

                McpTransportConfig::StreamableHttp {
                    url: trimmed_url,
                    auth_secret_ref: final_ref,
                }
            }
        };

        let new_cfg = McpServerConfig {
            id: server_id.clone(),
            name: input.name.trim().to_owned(),
            enabled: input.enabled,
            default_tool_policy: input.default_tool_policy.map(Into::into),
            tool_policies: input
                .tool_policies
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            transport,
        };
        new_cfg.validate().map_err(|err| {
            AppError::InvalidInput(redact_mcp_secret(&err.to_string(), raw_token_ref))
        })?;

        let updated_file = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(existing) = cfg_file.servers.iter_mut().find(|s| s.id == server_id) {
                *existing = new_cfg.clone();
            } else {
                cfg_file.servers.push(new_cfg.clone());
            }
            cfg_file.validate().map_err(|err| {
                AppError::InvalidInput(redact_mcp_secret(&err.to_string(), raw_token_ref))
            })?;
            cfg_file
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }

        if !new_cfg.enabled {
            let _ = self.mcp_pool.disconnect_server(&server_id).await;
        } else if self.mcp_pool.server_status(&server_id).await.is_some() {
            let bearer = self.resolve_mcp_bearer(&new_cfg)?;
            let _ = self.mcp_pool.connect_server(new_cfg, bearer).await;
        }

        self.list_mcp_servers().await
    }

    /// Deletes a configured MCP server, disconnects it from the pool, and clears any unused Bearer token.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Mcp`] or [`AppError::SecretStore`] on persistence or cleanup failure.
    pub async fn delete_mcp_server(&self, server_id: &str) -> Result<Vec<McpServerDto>, AppError> {
        let (updated_file, removed_ref, still_referenced) = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let removed_ref = cfg_file
                .server(server_id)
                .and_then(|s| s.auth_secret_ref().map(ToOwned::to_owned));
            cfg_file.servers.retain(|s| s.id != server_id);
            let still_referenced = removed_ref.as_deref().is_some_and(|key| {
                cfg_file
                    .servers
                    .iter()
                    .any(|s| s.auth_secret_ref() == Some(key))
            });
            (cfg_file, removed_ref, still_referenced)
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }
        let _ = self.mcp_pool.disconnect_server(server_id).await;
        if let Some(ref_key) = removed_ref {
            if !still_referenced {
                let _ = self.secrets.delete_secret(&ref_key);
            }
        }
        self.list_mcp_servers().await
    }

    /// Tests connectivity to a configured MCP server, discovers tools, and returns a redacted test summary.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `server_id` is unknown, or [`AppError::SecretStore`] if keyring access fails.
    pub async fn test_mcp_server(
        &self,
        server_id: &str,
    ) -> Result<McpServerTestResultDto, AppError> {
        let cfg = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file.server(server_id).cloned().ok_or_else(|| {
                AppError::InvalidInput(format!("unknown MCP server `{server_id}`"))
            })?
        };
        let bearer = self.resolve_mcp_bearer(&cfg)?;
        let bearer_for_redact = bearer.clone();

        match self.mcp_pool.connect_server(cfg, bearer).await {
            Ok(tools) => {
                let tool_count = u32::try_from(tools.len()).unwrap_or(u32::MAX);
                Ok(McpServerTestResultDto {
                    server_id: server_id.to_owned(),
                    ok: true,
                    state: McpServerStateDto::Connected,
                    tool_count,
                    tools: tools.into_iter().map(Into::into).collect(),
                    error: None,
                })
            }
            Err(err) => {
                let redacted = redact_mcp_secret(&err.to_string(), bearer_for_redact.as_deref());
                let state = self
                    .mcp_pool
                    .server_status(server_id)
                    .await
                    .map(|s| s.state.into())
                    .unwrap_or(McpServerStateDto::Failed);
                Ok(McpServerTestResultDto {
                    server_id: server_id.to_owned(),
                    ok: false,
                    state,
                    tool_count: 0,
                    tools: Vec::new(),
                    error: Some(redacted),
                })
            }
        }
    }

    /// Updates a single MCP tool's execution policy in `mcp_servers.json` and live inside [`McpServerPool`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if the server or tool name is invalid, or [`AppError::Mcp`] on save error.
    pub async fn set_mcp_tool_policy(
        &self,
        input: SetMcpToolPolicyInput,
    ) -> Result<McpServerDto, AppError> {
        let tool_name = input.tool_name.trim().to_owned();
        if tool_name.is_empty() {
            return Err(AppError::InvalidInput(
                "MCP tool name must not be empty".to_owned(),
            ));
        }

        let (updated_file, updated_server) = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let server = cfg_file
                .servers
                .iter_mut()
                .find(|s| s.id == input.server_id)
                .ok_or_else(|| {
                    AppError::InvalidInput(format!("unknown MCP server `{}`", input.server_id))
                })?;
            server.tool_policies.insert(tool_name, input.policy.into());
            let server_clone = server.clone();
            (cfg_file, server_clone)
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }

        if self
            .mcp_pool
            .server_status(&updated_server.id)
            .await
            .is_some()
        {
            let _ = self
                .mcp_pool
                .set_tool_policies(
                    &updated_server.id,
                    updated_server.default_tool_policy,
                    updated_server.tool_policies.clone(),
                )
                .await;
        }

        Ok(self.build_mcp_server_dto(&updated_server).await)
    }

    /// Executes an MCP tool manually during pre-call preparation (or live) and emits [`McpResultEvent`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] for invalid JSON arguments or unknown server, or
    /// [`AppError::Mcp`] / [`AppError::Agent`] if connecting or invoking the tool fails.
    pub async fn run_pre_call_mcp_tool(
        &self,
        input: RunPreCallMcpToolInput,
    ) -> Result<McpInvocationRecord, AppError> {
        let trimmed_args = input.arguments_json.trim();
        let arguments: serde_json::Value = if trimmed_args.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(trimmed_args).map_err(|err| {
                AppError::InvalidInput(format!("arguments_json must be valid JSON: {err}"))
            })?
        };
        if !arguments.is_object() {
            return Err(AppError::InvalidInput(
                "arguments_json must be a JSON object".to_owned(),
            ));
        }

        self.ensure_mcp_server_connected(&input.server_id).await?;

        let active_ctx = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|active| {
                (
                    active.meeting_id.clone(),
                    active.started_at_ms,
                    Arc::clone(&active.orchestrator),
                    active.live_event_flush_tx.clone(),
                )
            })
        };

        if let Some((meeting_id, started_at_ms, orchestrator, flush_tx)) = active_ctx {
            let now_ms = relative_now_ms(started_at_ms);
            let record = orchestrator
                .run_pre_call_mcp_tool(&input.server_id, &input.tool_name, arguments, now_ms)
                .await?;
            flush_live_events(&flush_tx).await;
            return Ok(scope_mcp_record(&meeting_id, record));
        }

        let canonical_args = canonicalize_json(&arguments);
        let call_res = self
            .mcp_pool
            .call_tool(&input.server_id, &input.tool_name, arguments)
            .await?;
        let now_ms = u64::try_from(Utc::now().timestamp_millis().max(0)).unwrap_or(0);
        let summary = truncate_utf8_chars(&call_res.summary_text, DEFAULT_MCP_ENTRY_MAX_CHARS);
        let record = McpInvocationRecord {
            id: format!("precall-{}", Uuid::new_v4()),
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: input.server_id,
            tool_name: input.tool_name,
            arguments_json: canonical_args,
            status: call_res.final_invocation_status(),
            result_summary: Some(summary),
            raw_result_json: Some(call_res.raw_json),
            duration_ms: call_res.duration_ms,
            created_at_ms: now_ms,
        };

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.staged_pre_call_invocations.len() >= 32 {
                guard.staged_pre_call_invocations.remove(0);
            }
            guard.staged_pre_call_invocations.push(record.clone());
        }

        self.event_sink
            .emit(SessionRuntimeEvent::McpResult(McpResultEvent {
                record: record.clone(),
            }));

        Ok(record)
    }

    async fn connect_enabled_mcp_servers(&self) {
        let enabled_servers: Vec<McpServerConfig> = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file
                .servers
                .iter()
                .filter(|s| s.enabled)
                .cloned()
                .collect()
        };

        for cfg in enabled_servers {
            let already_connected = self
                .mcp_pool
                .server_status(&cfg.id)
                .await
                .is_some_and(|st| st.state == mcp_host::McpServerState::Connected);
            if already_connected {
                continue;
            }
            let bearer = match self.resolve_mcp_bearer(&cfg) {
                Ok(token) => token,
                Err(err) => {
                    eprintln!("MCP secret lookup failed for {}: {err}", cfg.id);
                    continue;
                }
            };
            if let Err(err) = self.mcp_pool.connect_server(cfg, bearer).await {
                eprintln!("MCP server connect failed during startup: {err}");
            }
        }
    }

    async fn ensure_mcp_server_connected(&self, server_id: &str) -> Result<(), AppError> {
        let cfg = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file.server(server_id).cloned().ok_or_else(|| {
                AppError::InvalidInput(format!("unknown MCP server `{server_id}`"))
            })?
        };
        if !cfg.enabled {
            return Err(AppError::InvalidInput(format!(
                "MCP server `{server_id}` is disabled"
            )));
        }
        let connected = self
            .mcp_pool
            .server_status(server_id)
            .await
            .is_some_and(|s| s.state == mcp_host::McpServerState::Connected);
        if !connected {
            let bearer = self.resolve_mcp_bearer(&cfg)?;
            self.mcp_pool.connect_server(cfg, bearer).await?;
        }
        Ok(())
    }

    fn resolve_mcp_bearer(&self, cfg: &McpServerConfig) -> Result<Option<String>, AppError> {
        match cfg.auth_secret_ref() {
            Some(ref_key) => Ok(self.secrets.get_secret(ref_key)?),
            None => Ok(None),
        }
    }

    async fn persist_mcp_config(&self, cfg_file: &McpConfigFile) -> Result<(), AppError> {
        let path = self.paths.mcp_servers_path();
        let cloned = cfg_file.clone();
        tokio::task::spawn_blocking(move || cloned.save(&path))
            .await
            .map_err(|err| AppError::Internal(format!("save mcp config task failed: {err}")))??;
        Ok(())
    }

    async fn build_mcp_server_dto(&self, cfg: &McpServerConfig) -> McpServerDto {
        let has_auth_token = cfg
            .auth_secret_ref()
            .map(|r| self.secrets.has_secret(r).unwrap_or(false))
            .unwrap_or(false);
        let status = self.mcp_pool.server_status(&cfg.id).await;
        let tools = self
            .mcp_pool
            .list_tools(Some(&cfg.id))
            .await
            .unwrap_or_default();
        McpServerDto::from_config_and_runtime(cfg, has_auth_token, status.as_ref(), tools)
    }

    /// Loads full detail (transcript, insights, MCP records, summary, webhook outbox) for a meeting.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if `meeting_id` does not exist or decoding fails.
    pub async fn get_meeting_detail(&self, meeting_id: &str) -> Result<MeetingDetailDto, AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let outbox = self.repo.list_outbox_for_meeting(meeting_id).await?;
        Ok(MeetingDetailDto::from_storage(detail, outbox))
    }

    /// Lists recent meetings ordered newest-first.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if SQLite querying fails.
    pub async fn list_meetings(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<MeetingRecordDto>, AppError> {
        let records = self.repo.list_meetings(limit, offset).await?;
        Ok(records.into_iter().map(Into::into).collect())
    }

    /// Performs sanitized FTS5 full-text search across titles, transcripts, and summaries.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if querying fails.
    pub async fn search_meetings(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MeetingSearchHitDto>, AppError> {
        let hits = self.repo.search_meetings_fts(query, limit).await?;
        Ok(hits.into_iter().map(Into::into).collect())
    }

    /// Saves manual user edits to the three-part [`SummaryDocument`] of a completed/recovered meeting.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if saving fails or `meeting_id` does not exist.
    pub async fn update_meeting_summary(
        &self,
        meeting_id: &str,
        summary: SummaryDocument,
    ) -> Result<MeetingDetailDto, AppError> {
        let _ = self.repo.get_meeting_detail(meeting_id).await?;
        self.repo
            .save_summary(
                meeting_id,
                &summary,
                "manual-edit",
                Utc::now().timestamp_millis(),
            )
            .await?;
        self.get_meeting_detail(meeting_id).await
    }

    /// Re-runs [`PostCallSummarizer`] using the configured `strong_llm` profile for `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] or [`AppError::Agent`] if loading or summarization fails.
    pub async fn regenerate_summary(&self, meeting_id: &str) -> Result<MeetingDetailDto, AppError> {
        self.summarize_and_persist_strict(meeting_id).await?;
        self.get_meeting_detail(meeting_id).await
    }

    /// Exports `meeting_id` to an Obsidian/Notion-ready Markdown `.md` file.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if the meeting is missing or path traversal validation rejects `output_dir`.
    pub async fn export_markdown(
        &self,
        meeting_id: &str,
        output_dir: Option<&str>,
    ) -> Result<ExportMarkdownResultDto, AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let dir = match output_dir.map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => PathBuf::from(custom),
            None => PathBuf::from(
                &self
                    .settings
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .export_dir,
            ),
        };
        let path = export_meeting_markdown(&detail, &dir)?;
        let markdown = tokio::fs::read_to_string(&path).await?;
        Ok(ExportMarkdownResultDto {
            path: path.display().to_string(),
            markdown,
        })
    }

    /// Creates or updates a webhook endpoint, storing any provided HMAC secret in the keyring.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] or [`AppError::SecretStore`] if URL validation or persistence fails.
    pub async fn upsert_webhook_endpoint(
        &self,
        input: UpsertWebhookInput,
    ) -> Result<Vec<WebhookEndpointDto>, AppError> {
        storage_export::validate_webhook_url(&input.url)?;

        if let Some(raw_secret) = input.secret {
            let trimmed = raw_secret.trim();
            if trimmed.is_empty() {
                self.secrets.delete_secret(&input.secret_ref)?;
            } else {
                self.secrets.set_secret(&input.secret_ref, trimmed)?;
            }
        }

        let endpoint = WebhookEndpoint {
            id: input.id,
            name: input.name,
            platform: input.platform,
            url: input.url,
            secret_ref: input.secret_ref,
            enabled: input.enabled,
            auto_send_on_complete: input.auto_send_on_complete,
        };
        self.repo.upsert_webhook_endpoint(&endpoint).await?;
        self.list_webhooks().await
    }

    /// Deletes a configured webhook endpoint and returns the remaining endpoints.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] on database failure.
    pub async fn delete_webhook_endpoint(
        &self,
        endpoint_id: &str,
    ) -> Result<Vec<WebhookEndpointDto>, AppError> {
        self.repo.delete_webhook_endpoint(endpoint_id).await?;
        self.list_webhooks().await
    }

    /// Lists configured webhook endpoints with `has_secret` resolved from [`SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if loading endpoints fails.
    pub async fn list_webhooks(&self) -> Result<Vec<WebhookEndpointDto>, AppError> {
        let endpoints = self.repo.list_webhook_endpoints().await?;
        Ok(endpoints
            .into_iter()
            .map(|ep| {
                let has_secret = self.secrets.has_secret(&ep.secret_ref).unwrap_or(false);
                WebhookEndpointDto::from_record(ep, has_secret)
            })
            .collect())
    }

    /// Manually retries a queued or failed webhook outbox delivery immediately.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if `outbox_id` does not exist or database state update fails.
    pub async fn retry_webhook(&self, outbox_id: &str) -> Result<WebhookOutboxDto, AppError> {
        let now_ms = Utc::now().timestamp_millis();
        let item = self
            .webhook_dispatcher
            .retry_outbox_item(outbox_id, now_ms)
            .await?;
        Ok(item.into())
    }

    /// Dispatches all due pending outbox webhooks once and returns delivered count.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if database access fails.
    pub async fn dispatch_pending_webhooks(&self) -> Result<u32, AppError> {
        let now_ms = Utc::now().timestamp_millis();
        let summary = self.webhook_dispatcher.dispatch_due_once(now_ms).await?;
        Ok(u32::try_from(summary.delivered).unwrap_or(u32::MAX))
    }

    /// Returns sanitized application settings (with `has_api_key` flags refreshed from [`SecretStore`]).
    #[must_use]
    pub fn get_settings(&self) -> AppSettingsDto {
        let mut settings = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        refresh_secret_flags(&mut settings, self.secrets.as_ref());
        settings
    }

    /// Persists settings to disk and stores any supplied API keys exclusively in [`SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Io`] on validation or write failure.
    pub async fn save_settings(
        &self,
        input: SaveAppSettingsInput,
    ) -> Result<AppSettingsDto, AppError> {
        let mut next = input.settings;
        if next.models_dir.trim().is_empty() {
            next.models_dir = self.paths.models_dir.display().to_string();
        }
        if next.export_dir.trim().is_empty() {
            next.export_dir = self.paths.export_dir.display().to_string();
        }

        live_agent::validate_base_url(&next.fast_llm.base_url)?;
        live_agent::validate_base_url(&next.strong_llm.base_url)?;

        next.cloud_stt_endpoint_override = next
            .cloud_stt_endpoint_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref endpoint) = next.cloud_stt_endpoint_override {
            validate_cloud_ws_url(endpoint)
                .map_err(|err| AppError::InvalidInput(err.to_string()))?;
        }

        apply_optional_secret(
            self.secrets.as_ref(),
            &next.fast_llm.secret_ref,
            input.fast_llm_api_key.as_deref(),
        )?;
        apply_optional_secret(
            self.secrets.as_ref(),
            &next.strong_llm.secret_ref,
            input.strong_llm_api_key.as_deref(),
        )?;
        apply_optional_secret(
            self.secrets.as_ref(),
            &next.cloud_stt_secret_ref,
            input.cloud_stt_api_key.as_deref(),
        )?;

        refresh_secret_flags(&mut next, self.secrets.as_ref());
        persist_settings(&self.paths, &next).await?;

        {
            let mut guard = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = next.clone();
        }
        let fast_api_key = self
            .secrets
            .get_secret(&next.fast_llm.secret_ref)?
            .unwrap_or_default();
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(active) = &guard.active {
                active
                    .orchestrator
                    .update_fast_profile(next.fast_llm.to_live_profile(), fast_api_key);
            }
            if !matches!(
                guard.state,
                SessionState::Recording | SessionState::Paused | SessionState::Finalizing
            ) {
                guard.stt_mode = next.stt_mode;
                guard.language_mode = next.language_mode;
            }
        }
        Ok(next)
    }

    /// Lists all local STT manifest entries with installation status inside `models_dir`.
    #[must_use]
    pub fn list_models(&self) -> Vec<ModelStatusDto> {
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let reports = manager.list_models(&models_dir);
        manager
            .manifest()
            .iter()
            .cloned()
            .zip(reports)
            .map(|(entry, report)| ModelStatusDto::from_manifest_and_report(entry, report))
            .collect()
    }

    /// Verifies file presence, non-empty sizes, and SHA-256 checksums for `model_id` inside `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown in the manifest
    /// - [`AppError::Stt`] if any file is missing, empty, traverses outside `models_dir`, or fails SHA-256 verification
    /// - [`AppError::Internal`] if the blocking verification worker task fails
    pub async fn verify_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let id_owned = entry.id.clone();
        let report =
            tokio::task::spawn_blocking(move || manager.verify_model(&id_owned, &models_dir))
                .await
                .map_err(|err| AppError::Internal(format!("verify model task failed: {err}")))??;
        Ok(ModelStatusDto::from_manifest_and_report(entry, report))
    }

    /// Downloads and validates a local STT model from its manifest repository into `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown or already downloading
    /// - [`AppError::Stt`] if downloading a non-commercial model without license acceptance, cancelled, or checksum/network fails
    /// - [`AppError::Internal`] on unexpected runtime error
    pub async fn download_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;

        let (models_dir, license_accepted) = {
            let s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            (
                PathBuf::from(&s.models_dir),
                s.non_commercial_license_accepted,
            )
        };

        let cancel_token = CancelDownloadToken::new();
        {
            let mut active = self
                .active_downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if active.contains_key(&entry.id) {
                return Err(AppError::InvalidInput(format!(
                    "model `{}` download is already in progress",
                    entry.id
                )));
            }
            active.insert(entry.id.clone(), cancel_token.clone());
        }
        let _active_guard = ActiveDownloadGuard {
            map: Arc::clone(&self.active_downloads),
            model_id: entry.id.clone(),
        };

        let sink = Arc::clone(&self.event_sink);
        let progress_cb: ModelDownloadProgressFn = Arc::new(move |p: ModelDownloadProgress| {
            sink.emit(SessionRuntimeEvent::ModelDownloadProgress(
                ModelDownloadProgressEvent {
                    model_id: p.model_id,
                    file_name: p.file_name,
                    file_index: p.file_index,
                    file_count: p.file_count,
                    downloaded_bytes: p.downloaded_bytes,
                    total_bytes: p.total_bytes,
                    overall_downloaded_bytes: p.overall_downloaded_bytes,
                    overall_total_bytes: p.overall_total_bytes,
                    completed: p.completed,
                    error: None,
                },
            ));
        });

        let file_count = u32::try_from(entry.files.len()).unwrap_or(u32::MAX);
        match manager
            .download_model(
                &entry.id,
                &models_dir,
                license_accepted,
                Some(cancel_token),
                Some(progress_cb),
            )
            .await
        {
            Ok(report) => Ok(ModelStatusDto::from_manifest_and_report(entry, report)),
            Err(err) => {
                let err_msg = err.to_string();
                self.emit_download_error(&entry.id, "", file_count, &err_msg);
                Err(AppError::from(err))
            }
        }
    }

    /// Requests cooperative cancellation of an in-flight download for `model_id`.
    ///
    /// Returns `true` if a running download token was found and signalled.
    #[must_use]
    pub fn cancel_model_download(&self, model_id: &str) -> bool {
        let token = {
            let active = self
                .active_downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            active.get(model_id).cloned()
        };
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    /// Safely deletes `<models_dir>/<model_id>/` and returns its refreshed [`ModelStatusDto`].
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown in the manifest
    /// - [`AppError::Stt`] if path containment or directory removal fails
    /// - [`AppError::Internal`] if the blocking deletion task fails
    pub async fn delete_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let _ = self.cancel_model_download(model_id);
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let id_owned = entry.id.clone();
        let manager_for_del = manager.clone();
        let dir_for_del = models_dir.clone();
        tokio::task::spawn_blocking(move || manager_for_del.delete_model(&id_owned, &dir_for_del))
            .await
            .map_err(|err| AppError::Internal(format!("delete model task failed: {err}")))??;

        let report = manager
            .list_models(&models_dir)
            .into_iter()
            .find(|r| r.model_id == entry.id)
            .unwrap_or_else(|| stt_engine::ModelInstallReport {
                model_id: entry.id.clone(),
                installed: false,
                missing_files: entry
                    .files
                    .iter()
                    .map(|f| f.relative_path.clone())
                    .collect(),
                installed_bytes: 0,
                verified_sha256: false,
                file_hashes: std::collections::BTreeMap::new(),
            });
        Ok(ModelStatusDto::from_manifest_and_report(entry, report))
    }

    async fn try_summarize_and_save(&self, meeting_id: &str) -> Option<String> {
        match self.summarize_and_persist_strict(meeting_id).await {
            Ok(()) => None,
            Err(AppError::Agent(msg)) if msg.contains("no finalized segments") => None,
            Err(err) => Some(format!(
                "Chua the tao tom tat tu dong ({err}). Ban co the tao lai o man hinh Post-Call."
            )),
        }
    }

    async fn summarize_and_persist_strict(&self, meeting_id: &str) -> Result<(), AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let strong_profile = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .strong_llm
            .to_live_profile();
        let api_key = self
            .secrets
            .get_secret(&strong_profile.secret_ref)?
            .unwrap_or_default();

        let doc = PostCallSummarizer::summarize(
            &self.llm_client,
            &strong_profile,
            &api_key,
            &detail.meeting.title,
            detail.meeting.metrics.as_ref(),
            &detail.transcript,
            &detail.mcp_invocations,
            SummarizerConfig::default(),
        )
        .await?;

        self.repo
            .save_summary(
                meeting_id,
                &doc,
                &strong_profile.model,
                Utc::now().timestamp_millis(),
            )
            .await?;
        Ok(())
    }

    fn emit_session_state(&self, snap: &SessionSnapshotDto, error_message: Option<String>) {
        self.event_sink
            .emit(SessionRuntimeEvent::SessionState(SessionStateEvent {
                state: snap.state,
                meeting_id: snap.active_meeting_id.clone(),
                stt_mode: snap.stt_mode,
                fallback_notice: snap.fallback_notice.clone(),
                error_message,
            }));
    }

    fn emit_download_error(&self, model_id: &str, file_name: &str, file_count: u32, error: &str) {
        self.event_sink
            .emit(SessionRuntimeEvent::ModelDownloadProgress(
                ModelDownloadProgressEvent {
                    model_id: model_id.to_owned(),
                    file_name: file_name.to_owned(),
                    file_index: 0,
                    file_count,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    overall_downloaded_bytes: 0,
                    overall_total_bytes: None,
                    completed: false,
                    error: Some(error.to_owned()),
                },
            ));
    }
}

struct ActiveDownloadGuard {
    map: Arc<Mutex<HashMap<String, CancelDownloadToken>>>,
    model_id: String,
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(&self.model_id);
    }
}

fn format_fallback_notice(notice: &SttFallbackNotice, secret_for_redaction: &str) -> String {
    let safe_reason = redact_stt_secret(&notice.reason, secret_for_redaction);
    if notice.local_active {
        format!(
            "Kết nối Cloud STT bị gián đoạn ({safe_reason}); đã tự động chuyển sang Local STT mà không gián đoạn ghi âm."
        )
    } else {
        format!(
            "Kết nối Cloud STT bị gián đoạn và chưa sẵn sàng Local STT dự phòng ({safe_reason}); hệ thống tiếp tục thử kết nối lại Cloud STT."
        )
    }
}

fn spawn_audio_forwarder(
    mut audio_rx: tokio::sync::mpsc::Receiver<audio_capture::AudioPipelineFrame>,
    paused: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
    stt_provider: Arc<AsyncMutex<Box<dyn TranscriptionProvider>>>,
    orchestrator: Arc<LiveOrchestrator>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let frame_opt = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                maybe_frame = audio_rx.recv() => maybe_frame,
            };
            let Some(frame) = frame_opt else {
                break;
            };
            if paused.load(Ordering::Acquire) {
                continue;
            }

            let you_active = frame_rms(&frame.you_16khz) >= METER_SPEECH_RMS_THRESHOLD;
            let them_active = frame_rms(&frame.them_16khz) >= METER_SPEECH_RMS_THRESHOLD;
            let _ = orchestrator.record_vad_frame(frame.timestamp_ms, 10, you_active, them_active);

            {
                let provider = stt_provider.lock().await;
                if let Err(err) = provider
                    .push_audio(SpeakerChannel::You, frame.timestamp_ms, &frame.you_16khz)
                    .await
                {
                    eprintln!("push_audio(You) error: {err}");
                }
                if let Err(err) = provider
                    .push_audio(SpeakerChannel::Them, frame.timestamp_ms, &frame.them_16khz)
                    .await
                {
                    eprintln!("push_audio(Them) error: {err}");
                }
            }
        }
    })
}

fn spawn_metrics_ticker(
    orchestrator: Arc<LiveOrchestrator>,
    mut stop_rx: watch::Receiver<bool>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip immediate t=0 tick so first emission reflects real elapsed metrics.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let metrics = orchestrator.metrics_snapshot();
                    event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent { metrics }));
                }
            }
        }
    })
}

fn spawn_meter_forwarder(
    mut meter_rx: tokio::sync::mpsc::Receiver<core_types::AudioMeterReading>,
    mut stop_rx: watch::Receiver<bool>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                maybe_reading = meter_rx.recv() => {
                    match maybe_reading {
                        Some(reading) => {
                            event_sink.emit(SessionRuntimeEvent::AudioMeter(AudioMeterEvent { reading }));
                        }
                        None => break,
                    }
                }
            }
        }
    })
}

fn spawn_transcript_collector(
    mut transcript_rx: tokio::sync::mpsc::Receiver<TranscriptEvent>,
    repo: MeetingRepository,
    live_ingest_tx: mpsc::Sender<TranscriptEvent>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(segment) = transcript_rx.recv().await {
            if segment.is_final {
                if let Err(err) = repo.append_final_segment(&segment).await {
                    eprintln!("failed to persist finalized transcript segment: {err}");
                }
                // Bounded backpressure: drop live intelligence trigger only if overloaded or stopped.
                let _ = live_ingest_tx.try_send(segment.clone());
            }
            event_sink.emit(SessionRuntimeEvent::Transcript(TranscriptStreamEvent {
                segment,
            }));
        }
    })
}

fn spawn_intelligence_worker(
    mut ingest_rx: mpsc::Receiver<TranscriptEvent>,
    mut stop_rx: watch::Receiver<bool>,
    orchestrator: Arc<LiveOrchestrator>,
    flush_tx: mpsc::Sender<oneshot::Sender<()>>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let segment_opt = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                maybe_seg = ingest_rx.recv() => maybe_seg,
            };
            let Some(segment) = segment_opt else {
                break;
            };

            let ingest_res = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = orchestrator.ingest_final_transcript(segment) => res,
            };

            match ingest_res {
                Ok(outcome) => {
                    flush_live_events(&flush_tx).await;
                    event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent {
                        metrics: outcome.metrics,
                    }));
                }
                Err(err) => {
                    eprintln!("live orchestrator ingest error: {err}");
                }
            }
        }
    })
}

fn spawn_live_event_consumer(
    meeting_id: String,
    mut event_rx: mpsc::Receiver<LiveAgentEvent>,
    mut flush_rx: mpsc::Receiver<oneshot::Sender<()>>,
    repo: MeetingRepository,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut active_ask_id = String::new();
        loop {
            tokio::select! {
                biased;
                maybe_event = event_rx.recv() => {
                    match maybe_event {
                        Some(ev) => {
                            process_live_agent_event(
                                &meeting_id,
                                ev,
                                &mut active_ask_id,
                                &repo,
                                event_sink.as_ref(),
                            )
                            .await;
                        }
                        None => break,
                    }
                }
                maybe_ack = flush_rx.recv() => {
                    let Some(ack) = maybe_ack else {
                        continue;
                    };
                    while let Ok(ev) = event_rx.try_recv() {
                        process_live_agent_event(
                            &meeting_id,
                            ev,
                            &mut active_ask_id,
                            &repo,
                            event_sink.as_ref(),
                        )
                        .await;
                    }
                    let _ = ack.send(());
                }
            }
        }
        // Drain any trailing flush waiters once event_rx closes.
        while let Ok(ack) = flush_rx.try_recv() {
            let _ = ack.send(());
        }
    })
}

async fn process_live_agent_event(
    meeting_id: &str,
    event: LiveAgentEvent,
    active_ask_id: &mut String,
    repo: &MeetingRepository,
    event_sink: &dyn SessionEventSink,
) {
    match event {
        LiveAgentEvent::CoachingCard(card) => {
            let scoped = scope_coaching_card(meeting_id, card);
            if let Err(err) = repo.save_live_insight(meeting_id, &scoped).await {
                eprintln!("failed to persist live coaching card: {err}");
            }
            event_sink.emit(SessionRuntimeEvent::CoachingCard(CoachingCardEvent {
                card: scoped,
            }));
        }
        LiveAgentEvent::McpProposal(proposal) => {
            let scoped = scope_mcp_proposal(meeting_id, proposal);
            if let Some(ask_id) = &scoped.parent_ask_id {
                active_ask_id.clone_from(ask_id);
            }
            event_sink.emit(SessionRuntimeEvent::McpProposal(McpProposalEvent {
                proposal: scoped,
            }));
        }
        LiveAgentEvent::McpResult(record) => {
            let scoped = scope_mcp_record(meeting_id, record);
            if let Some(ask_id) = &scoped.parent_ask_id {
                active_ask_id.clone_from(ask_id);
            }
            if let Err(err) = repo.save_mcp_invocation(meeting_id, &scoped).await {
                eprintln!("failed to persist MCP invocation record: {err}");
            }
            event_sink.emit(SessionRuntimeEvent::McpResult(McpResultEvent {
                record: scoped,
            }));
        }
        LiveAgentEvent::AskAiState(state) => {
            let scoped_state = scope_ask_ai_state(meeting_id, state);
            if let AskAiTurnState::AwaitingToolApproval { ask_id, .. } = &scoped_state {
                active_ask_id.clone_from(ask_id);
            }
            event_sink.emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_id.to_owned(),
                ask_id: active_ask_id.clone(),
                state: scoped_state,
            }));
        }
    }
}

async fn flush_live_events(flush_tx: &mpsc::Sender<oneshot::Sender<()>>) {
    let (ack_tx, ack_rx) = oneshot::channel();
    if flush_tx.send(ack_tx).await.is_ok() {
        let _ = ack_rx.await;
    }
}

fn scope_id(meeting_id: &str, local_id: &str) -> String {
    let prefix = format!("{meeting_id}:");
    if local_id.starts_with(&prefix) {
        local_id.to_owned()
    } else {
        format!("{meeting_id}:{local_id}")
    }
}

fn unscope_id<'a>(meeting_id: &str, maybe_scoped: &'a str) -> &'a str {
    maybe_scoped
        .strip_prefix(meeting_id)
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(maybe_scoped)
}

fn scope_coaching_card(meeting_id: &str, mut card: CoachingCard) -> CoachingCard {
    card.id = scope_id(meeting_id, &card.id);
    card.source_mcp_invocation_ids = card
        .source_mcp_invocation_ids
        .into_iter()
        .map(|id| scope_id(meeting_id, &id))
        .collect();
    card
}

fn scope_mcp_proposal(meeting_id: &str, mut proposal: McpToolProposal) -> McpToolProposal {
    proposal.id = scope_id(meeting_id, &proposal.id);
    proposal.parent_ask_id = proposal.parent_ask_id.map(|id| scope_id(meeting_id, &id));
    proposal
}

fn scope_mcp_record(meeting_id: &str, mut record: McpInvocationRecord) -> McpInvocationRecord {
    record.id = scope_id(meeting_id, &record.id);
    record.parent_ask_id = record.parent_ask_id.map(|id| scope_id(meeting_id, &id));
    record
}

fn scope_ask_ai_state(meeting_id: &str, state: AskAiTurnState) -> AskAiTurnState {
    match state {
        AskAiTurnState::AwaitingToolApproval {
            ask_id,
            pending_proposal_id,
        } => AskAiTurnState::AwaitingToolApproval {
            ask_id: scope_id(meeting_id, &ask_id),
            pending_proposal_id: scope_id(meeting_id, &pending_proposal_id),
        },
        other => other,
    }
}

fn scope_ask_ai_outcome(meeting_id: &str, outcome: AskAiTurnOutcome) -> AskAiTurnResponseDto {
    AskAiTurnResponseDto {
        ask_id: scope_id(meeting_id, &outcome.ask_id),
        state: scope_ask_ai_state(meeting_id, outcome.state),
        card: outcome.card.map(|c| scope_coaching_card(meeting_id, c)),
        pending_proposal: outcome
            .pending_proposal
            .map(|p| scope_mcp_proposal(meeting_id, p)),
        mcp_records: outcome
            .mcp_records
            .into_iter()
            .map(|r| scope_mcp_record(meeting_id, r))
            .collect(),
    }
}

fn scope_proposal_resolution(
    meeting_id: &str,
    resolution: ProposalResolution,
) -> McpProposalResolutionDto {
    McpProposalResolutionDto {
        record: scope_mcp_record(meeting_id, resolution.record),
        resumed_ask_ai: resolution
            .resumed_ask_ai
            .map(|o| scope_ask_ai_outcome(meeting_id, o)),
    }
}

fn relative_now_ms(started_at_ms: i64) -> u64 {
    let elapsed = Utc::now()
        .timestamp_millis()
        .saturating_sub(started_at_ms)
        .max(0);
    u64::try_from(elapsed).unwrap_or(0)
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn take_audio_rx(
    capture: &mut CaptureSessionHandle,
) -> Option<tokio::sync::mpsc::Receiver<audio_capture::AudioPipelineFrame>> {
    let (_, dummy_rx) = tokio::sync::mpsc::channel(1);
    Some(std::mem::replace(&mut capture.audio_rx, dummy_rx))
}

fn take_meter_rx(
    capture: &mut CaptureSessionHandle,
) -> Option<tokio::sync::mpsc::Receiver<core_types::AudioMeterReading>> {
    let (_, dummy_rx) = tokio::sync::mpsc::channel(1);
    Some(std::mem::replace(&mut capture.meter_rx, dummy_rx))
}

fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

fn default_settings(paths: &AppPaths) -> AppSettingsDto {
    AppSettingsDto {
        stt_mode: SttMode::Local,
        cloud_stt_provider: core_types::CloudSttProviderKind::DeepgramNova,
        language_mode: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        non_commercial_license_accepted: false,
        selected_input_device_id: None,
        selected_output_device_id: None,
        aec_enabled: true,
        headphone_mode: false,
        noise_suppression: true,
        agc_enabled: true,
        record_audio_wav: true,
        models_dir: paths.models_dir.display().to_string(),
        export_dir: paths.export_dir.display().to_string(),
        fast_llm: LlmProfileDto {
            id: "fast".to_owned(),
            name: "Fast Live LLM (Ollama)".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: "http://localhost:11434/v1".to_owned(),
            model: "qwen2.5:7b".to_owned(),
            secret_ref: "llm-fast-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 1024,
            has_api_key: false,
        },
        strong_llm: LlmProfileDto {
            id: "strong".to_owned(),
            name: "Strong Post-Call LLM".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: "http://localhost:11434/v1".to_owned(),
            model: "qwen2.5:14b".to_owned(),
            secret_ref: "llm-strong-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 2048,
            has_api_key: false,
        },
        cloud_stt_secret_ref: "cloud-stt-api-key".to_owned(),
        cloud_stt_endpoint_override: None,
        has_cloud_stt_api_key: false,
    }
}

async fn load_or_default_settings(paths: &AppPaths) -> AppSettingsDto {
    let path = paths.settings_path();
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|_| default_settings(paths)),
        Err(_) => default_settings(paths),
    }
}

async fn persist_settings(paths: &AppPaths, settings: &AppSettingsDto) -> Result<(), AppError> {
    tokio::fs::create_dir_all(&paths.config_dir).await?;
    let mut sanitized = settings.clone();
    // Never serialize transient secret flags as truth on disk; keep flags clean.
    sanitized.fast_llm.has_api_key = false;
    sanitized.strong_llm.has_api_key = false;
    sanitized.has_cloud_stt_api_key = false;
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|err| AppError::Internal(format!("serialize settings: {err}")))?;
    tokio::fs::write(paths.settings_path(), json.as_bytes()).await?;
    Ok(())
}

fn refresh_secret_flags(settings: &mut AppSettingsDto, secrets: &dyn SecretStore) {
    settings.fast_llm.has_api_key = secrets
        .has_secret(&settings.fast_llm.secret_ref)
        .unwrap_or(false);
    settings.strong_llm.has_api_key = secrets
        .has_secret(&settings.strong_llm.secret_ref)
        .unwrap_or(false);
    settings.has_cloud_stt_api_key = secrets
        .has_secret(&settings.cloud_stt_secret_ref)
        .unwrap_or(false);
}

fn apply_optional_secret(
    secrets: &dyn SecretStore,
    secret_ref: &str,
    maybe_secret: Option<&str>,
) -> Result<(), AppError> {
    let Some(raw) = maybe_secret else {
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        secrets.delete_secret(secret_ref)?;
    } else {
        secrets.set_secret(secret_ref, trimmed)?;
    }
    Ok(())
}

fn build_ask_ai_prompt(question: &str, transcript: &[TranscriptEvent]) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("Recent call transcript:\n");
    let start_idx = transcript.len().saturating_sub(24);
    for seg in &transcript[start_idx..] {
        let who = match seg.channel {
            SpeakerChannel::You => "Ban",
            SpeakerChannel::Them => "Ho",
        };
        let _ = writeln!(out, "[{}ms] {who}: {}", seg.start_ms, seg.text.trim());
    }
    let _ = writeln!(out, "\nUser question: {question}");
    out
}
