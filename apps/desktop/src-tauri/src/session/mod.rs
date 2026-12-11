//! Session lifecycle state machine, audio/STT/storage/LLM orchestration, and settings persistence.

mod audio_preview;
mod intelligence;
mod lifecycle;
mod mcp;
mod mcp_runtime;
mod meetings;
mod models;
mod pipeline;
mod scoping;
mod settings;
mod start;
mod webhooks;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use audio_capture::{AudioCaptureBackend, CaptureSessionHandle};
use core_types::{LanguageMode, McpInvocationRecord, MeetingMetrics, SessionState, SttMode};
use live_agent::{HybridLlmClient, LiveOrchestrator};
use mcp_host::{
    McpConfigFile, McpConnector, McpPoolConfig, McpServerPool, RmcpConnector, MCP_CONFIG_FILE_NAME,
};
use storage_export::{MeetingRepository, SecretStore, WebhookDispatcher};
use stt_engine::{
    default_model_manifest, CancelDownloadToken, LocalSttProvider, ModelManager, SttError,
    SttSessionConfig, TranscriptionProvider,
};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;

use crate::dto::{AppSettingsDto, BootstrapStateDto, MeetingRecordDto, SessionSnapshotDto};
use crate::error::AppError;
use crate::events::{SessionEventSink, SessionRuntimeEvent, SessionStateEvent};

use self::settings::{load_or_default_settings, refresh_secret_flags};

const DEFAULT_CLOUD_FALLBACK_THRESHOLD: Duration = Duration::from_secs(5);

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

    /// Releases all desktop resources on application exit: cancels in-flight model downloads,
    /// cleanly stops any active recording (finalizing the stereo WAV header and flushing trailing
    /// STT segments to SQLite while keeping the meeting recoverable on restart), stops audio
    /// preview, and disconnects all MCP server child processes.
    pub async fn shutdown(&self) {
        let tokens: Vec<CancelDownloadToken> = {
            let active = self
                .active_downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            active.values().cloned().collect()
        };
        for token in tokens {
            token.cancel();
        }
        self.teardown_active_for_shutdown().await;
        self.stop_preview_internal().await;
        self.mcp_pool.disconnect_all().await;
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
}
