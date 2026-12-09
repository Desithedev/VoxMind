//! Session lifecycle state machine, audio/STT/storage/LLM orchestration, and settings persistence.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use audio_capture::{AudioCaptureBackend, AudioCaptureEngine, CaptureSessionHandle, DspConfig};
use chrono::Utc;
use core_types::{
    AskAiTurnState, CoachingCard, CoachingCardKind, LanguageMode, McpInvocationRecord,
    McpInvocationStatus, McpToolProposal, MeetingMetrics, SessionState, SpeakerChannel, SttMode,
    SummaryDocument, TranscriptEvent, VietnameseLocalPipeline,
};
use futures_util::StreamExt;
use live_agent::{
    ChatMessage, HybridLlmClient, LlmCompletionRequest, PostCallSummarizer, SummarizerConfig,
};
use sha2::{Digest, Sha256};
use storage_export::{
    export_meeting_markdown, MeetingRepository, NewMeeting, SecretStore, WebhookDispatcher,
    WebhookEndpoint,
};
use stt_engine::{
    default_model_manifest, find_manifest_entry, validate_model_dir, LocalSttProvider, SttError,
    SttSessionConfig, TranscriptionProvider,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::dto::{
    AppSettingsDto, AudioDevicesDto, BootstrapStateDto, ExportMarkdownResultDto, LlmProfileDto,
    LlmProviderKindDto, MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto, ModelStatusDto,
    SaveAppSettingsInput, SessionSnapshotDto, StartMeetingRequest, UpsertWebhookInput,
    WebhookEndpointDto, WebhookOutboxDto,
};
use crate::error::AppError;
use crate::events::{
    AskAiTurnStateEvent, AudioMeterEvent, CoachingCardEvent, McpResultEvent, MetricsEvent,
    ModelDownloadProgressEvent, SessionEventSink, SessionRuntimeEvent, SessionStateEvent,
    TranscriptStreamEvent,
};

const MODEL_DOWNLOAD_TIMEOUT_SECS: u64 = 600;
const MONOLOGUE_THRESHOLD_MS: u64 = 90_000;
const MONOLOGUE_RESET_SILENCE_MS: u64 = 2_000;
const OVERLAP_THRESHOLD_MS: u64 = 400;
const WPM_WINDOW_MS: u64 = 60_000;
const METER_SPEECH_RMS_THRESHOLD: f32 = 0.015;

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
    capture: Option<CaptureSessionHandle>,
    stt_provider: Arc<AsyncMutex<Box<dyn TranscriptionProvider>>>,
    audio_task: Option<JoinHandle<()>>,
    meter_task: Option<JoinHandle<()>>,
    transcript_task: Option<JoinHandle<()>>,
    transcript_cache: Arc<Mutex<Vec<TranscriptEvent>>>,
    metrics_tracker: Arc<Mutex<MetricsTracker>>,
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
    fallback_notice: Option<String>,
    recovered_meetings: Vec<MeetingRecordDto>,
    metrics: MeetingMetrics,
    active: Option<ActiveCallState>,
    preview: Option<PreviewCaptureState>,
    last_completed_meeting_id: Option<String>,
    pending_proposals: HashMap<String, McpToolProposal>,
}

/// Composition root coordinating audio capture, STT, SQLite/FTS5 storage, LLM summaries, and webhooks.
pub struct SessionManager {
    paths: AppPaths,
    repo: MeetingRepository,
    secrets: Arc<dyn SecretStore>,
    audio_backend: Arc<dyn AudioCaptureBackend>,
    stt_factory: Arc<dyn SttProviderFactory>,
    llm_client: HybridLlmClient,
    webhook_dispatcher: WebhookDispatcher,
    event_sink: Arc<dyn SessionEventSink>,
    settings: Mutex<AppSettingsDto>,
    inner: Mutex<SessionInner>,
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
    /// Initializes storage, loads settings, and runs startup crash recovery (`recording` -> `recovered`).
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
        let webhook_dispatcher = WebhookDispatcher::new(repo.clone(), Arc::clone(&secrets))?;
        let mut settings = load_or_default_settings(&paths).await;
        refresh_secret_flags(&mut settings, secrets.as_ref());

        let initial_state = if recovered_meetings.is_empty() {
            SessionState::Idle
        } else {
            SessionState::Recovered
        };

        let inner = SessionInner {
            state: initial_state,
            stt_mode: settings.stt_mode,
            language_mode: settings.language_mode,
            fallback_notice: None,
            recovered_meetings,
            metrics: MeetingMetrics::default(),
            active: None,
            preview: None,
            last_completed_meeting_id: None,
            pending_proposals: HashMap::new(),
        };

        Ok(Self {
            paths,
            repo,
            secrets,
            audio_backend,
            stt_factory,
            llm_client,
            webhook_dispatcher,
            event_sink,
            settings: Mutex::new(settings),
            inner: Mutex::new(inner),
            transition_gate: AsyncMutex::new(()),
        })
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
            Some(active) => active
                .metrics_tracker
                .lock()
                .map(|t| t.snapshot())
                .unwrap_or_else(|_| guard.metrics.clone()),
            None => guard.metrics.clone(),
        };
        SessionSnapshotDto {
            state: guard.state,
            active_meeting_id,
            active_title,
            stt_mode: guard.stt_mode,
            language_mode: guard.language_mode,
            fallback_notice: guard.fallback_notice.clone(),
            recovered_meetings: guard.recovered_meetings.clone(),
            metrics,
        }
    }

    /// Returns full startup state for the frontend including recovered sessions, devices, models, and history.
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
        let recent_meetings = self.list_meetings(50, 0).await?;

        Ok(BootstrapStateDto {
            session,
            settings,
            audio_devices,
            models,
            webhooks,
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

        let fallback_notice = if requested_stt == SttMode::CloudWs {
            Some(
                "Cloud WebSocket STT se kha dung o Phase 4; phien nay dang dung Local STT."
                    .to_owned(),
            )
        } else {
            None
        };
        let effective_stt = SttMode::Local;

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

        let stt_factory = Arc::clone(&self.stt_factory);
        let cfg_for_build = stt_cfg.clone();
        let mut stt_provider =
            tokio::task::spawn_blocking(move || stt_factory.create(&cfg_for_build))
                .await
                .map_err(|err| AppError::Internal(format!("STT init task failed: {err}")))??;

        let transcript_rx = stt_provider.start(&meeting_id, stt_cfg).await?;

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

        let audio_path_str = wav_path.as_ref().map(|p| p.display().to_string());
        if let Err(err) = self
            .repo
            .create_meeting(NewMeeting {
                id: meeting_id.clone(),
                title: title.clone(),
                started_at: started_at_ms,
                stt_mode: effective_stt,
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

        let paused = Arc::new(AtomicBool::new(false));
        let (stop_tx, stop_rx) = watch::channel(false);
        let stt_shared = Arc::new(AsyncMutex::new(stt_provider));
        let transcript_cache = Arc::new(Mutex::new(Vec::new()));
        let metrics_tracker = Arc::new(Mutex::new(MetricsTracker::default()));

        let audio_task = spawn_audio_forwarder(
            audio_rx,
            Arc::clone(&paused),
            stop_rx.clone(),
            Arc::clone(&stt_shared),
            Arc::clone(&metrics_tracker),
            Arc::clone(&self.event_sink),
        );
        let meter_task = spawn_meter_forwarder(meter_rx, stop_rx, Arc::clone(&self.event_sink));
        let transcript_task = spawn_transcript_collector(
            transcript_rx,
            self.repo.clone(),
            Arc::clone(&transcript_cache),
            Arc::clone(&metrics_tracker),
            Arc::clone(&self.event_sink),
        );

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = SessionState::Recording;
            guard.stt_mode = effective_stt;
            guard.language_mode = language;
            guard.fallback_notice = fallback_notice;
            guard.metrics = MeetingMetrics::default();
            guard.pending_proposals.clear();
            guard.active = Some(ActiveCallState {
                meeting_id,
                title,
                started_at_ms,
                paused,
                stop_tx,
                capture: Some(capture),
                stt_provider: stt_shared,
                audio_task: Some(audio_task),
                meter_task: Some(meter_task),
                transcript_task: Some(transcript_task),
                transcript_cache,
                metrics_tracker,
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

        {
            let mut stt = active.stt_provider.lock().await;
            stt.stop().await?;
        }
        if let Some(task) = active.transcript_task.take() {
            let _ = task.await;
        }

        let metrics = active
            .metrics_tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot();
        let ended_at = Utc::now().timestamp_millis();
        let duration_ms =
            u64::try_from(ended_at.saturating_sub(active.started_at_ms).max(0)).unwrap_or(0);

        self.repo
            .finalize_meeting(
                &active.meeting_id,
                SessionState::Finalizing,
                ended_at,
                duration_ms,
                Some(&metrics),
            )
            .await?;

        let summary_notice = self.try_summarize_and_save(&active.meeting_id).await;

        self.repo
            .finalize_meeting(
                &active.meeting_id,
                SessionState::Completed,
                ended_at,
                duration_ms,
                Some(&metrics),
            )
            .await?;

        let detail_for_hooks = self.repo.get_meeting_detail(&active.meeting_id).await?;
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
            guard.last_completed_meeting_id = Some(active.meeting_id.clone());
            if summary_notice.is_some() {
                guard.fallback_notice = summary_notice;
            }
        }
        self.emit_session_state(&self.session_snapshot(), None);

        self.get_meeting_detail(&active.meeting_id).await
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

    /// Answers an ad-hoc question over the current or latest meeting transcript via the fast LLM profile.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `question` is blank, or [`AppError::Agent`] if LLM streaming fails.
    pub async fn ask_ai_now(&self, question: &str) -> Result<CoachingCard, AppError> {
        let trimmed = question.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "Ask AI question must not be empty".to_owned(),
            ));
        }

        let (meeting_id_opt, active_transcript) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match &guard.active {
                Some(active) => {
                    let cache = active
                        .transcript_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    (Some(active.meeting_id.clone()), cache)
                }
                None => (guard.last_completed_meeting_id.clone(), Vec::new()),
            }
        };

        let transcript = if active_transcript.is_empty() {
            if let Some(id) = &meeting_id_opt {
                self.repo
                    .get_meeting_detail(id)
                    .await
                    .map(|d| d.transcript)
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            active_transcript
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
                ask_id,
                state: AskAiTurnState::Completed,
            }));

        Ok(card)
    }

    /// Approves a pending MCP tool proposal and updates its persisted invocation audit record.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `proposal_id` is unknown, or [`AppError::Storage`] on DB error.
    pub async fn approve_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpInvocationRecord, AppError> {
        self.resolve_mcp_proposal(proposal_id, McpInvocationStatus::Completed)
            .await
    }

    /// Rejects a pending MCP tool proposal and updates its persisted invocation audit record.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `proposal_id` is unknown, or [`AppError::Storage`] on DB error.
    pub async fn reject_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpInvocationRecord, AppError> {
        self.resolve_mcp_proposal(proposal_id, McpInvocationStatus::Rejected)
            .await
    }

    async fn resolve_mcp_proposal(
        &self,
        proposal_id: &str,
        status: McpInvocationStatus,
    ) -> Result<McpInvocationRecord, AppError> {
        let (proposal, meeting_id) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let prop = guard.pending_proposals.remove(proposal_id).ok_or_else(|| {
                AppError::InvalidInput(format!("unknown proposal `{proposal_id}`"))
            })?;
            let meeting_id = guard
                .active
                .as_ref()
                .map(|a| a.meeting_id.clone())
                .or_else(|| guard.last_completed_meeting_id.clone());
            (prop, meeting_id)
        };

        let summary_text = match status {
            McpInvocationStatus::Completed => Some(
                "Da phe duyet; cong cu MCP thuc thi day du duoc kich hoat o Phase 3.".to_owned(),
            ),
            McpInvocationStatus::Rejected => Some("Nguoi dung da bo qua de xuat MCP.".to_owned()),
            _ => None,
        };

        let record = McpInvocationRecord {
            id: proposal.id,
            origin: proposal.origin,
            parent_ask_id: proposal.parent_ask_id,
            server_id: proposal.server_id,
            tool_name: proposal.tool_name,
            arguments_json: proposal.arguments_json,
            status,
            result_summary: summary_text,
            raw_result_json: None,
            duration_ms: 0,
            created_at_ms: proposal.created_at_ms,
        };

        if let Some(id) = meeting_id {
            self.repo.save_mcp_invocation(&id, &record).await?;
        }
        self.event_sink
            .emit(SessionRuntimeEvent::McpResult(McpResultEvent {
                record: record.clone(),
            }));
        Ok(record)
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
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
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
        default_model_manifest()
            .into_iter()
            .map(|entry| {
                let mut missing = Vec::new();
                let installed = match validate_model_dir(&entry, &models_dir, true) {
                    Ok(_) => true,
                    Err(_) => {
                        let dir = models_dir.join(&entry.id);
                        for f in &entry.files {
                            let path = dir.join(&f.relative_path);
                            let valid = path
                                .metadata()
                                .map(|m| m.is_file() && m.len() > 0)
                                .unwrap_or(false);
                            if !valid {
                                missing.push(f.relative_path.clone());
                            }
                        }
                        false
                    }
                };
                ModelStatusDto::from_manifest(entry, installed, missing)
            })
            .collect()
    }

    /// Downloads and validates a local STT model from its manifest repository into `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown or contains unsafe path components
    /// - [`AppError::Stt`] if downloading a non-commercial model without license acceptance or checksum fails
    /// - [`AppError::Io`] or [`AppError::Internal`] if network or filesystem operations fail
    pub async fn download_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let entry = find_manifest_entry(model_id)
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;

        let (models_dir, license_accepted) = {
            let s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            (
                PathBuf::from(&s.models_dir),
                s.non_commercial_license_accepted,
            )
        };

        if entry.is_opt_in_non_commercial && !license_accepted {
            return Err(AppError::from(SttError::LicenseNotAccepted {
                model_id: entry.id,
            }));
        }

        let target_dir = models_dir.join(&entry.id);
        tokio::fs::create_dir_all(&target_dir).await?;

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(MODEL_DOWNLOAD_TIMEOUT_SECS))
            .build()
            .map_err(|err| AppError::Internal(format!("HTTP client init failed: {err}")))?;

        let file_count = entry.files.len();
        for (idx, spec) in entry.files.iter().enumerate() {
            validate_safe_rel_path(&spec.relative_path)?;
            let dest_path = target_dir.join(&spec.relative_path);
            if let Some(parent) = dest_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let tmp_path = dest_path.with_extension("download.tmp");
            let url = format!(
                "https://huggingface.co/{}/resolve/main/{}",
                entry.source_repo, spec.relative_path
            );

            let resp = client.get(&url).send().await.map_err(|err| {
                self.emit_download_error(&entry.id, &spec.relative_path, &err.to_string());
                AppError::Internal(format!("download failed for {}: {err}", spec.relative_path))
            })?;

            if !resp.status().is_success() {
                let status = resp.status();
                let msg = format!("HTTP {status} downloading {}", spec.relative_path);
                self.emit_download_error(&entry.id, &spec.relative_path, &msg);
                return Err(AppError::Internal(msg));
            }

            let total_bytes = resp.content_length();
            let mut file = tokio::fs::File::create(&tmp_path).await?;
            let mut hasher = Sha256::new();
            let mut downloaded: u64 = 0;
            let mut stream = resp.bytes_stream();

            while let Some(chunk_res) = stream.next().await {
                let chunk = chunk_res
                    .map_err(|err| AppError::Internal(format!("download stream error: {err}")))?;
                hasher.update(&chunk);
                file.write_all(&chunk).await?;
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                self.event_sink
                    .emit(SessionRuntimeEvent::ModelDownloadProgress(
                        ModelDownloadProgressEvent {
                            model_id: entry.id.clone(),
                            file_name: spec.relative_path.clone(),
                            downloaded_bytes: downloaded,
                            total_bytes,
                            completed: false,
                            error: None,
                        },
                    ));
            }
            file.flush().await?;
            drop(file);

            if downloaded == 0 {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(AppError::from(SttError::ModelFileEmpty { path: dest_path }));
            }

            if let Some(expected) = &spec.sha256 {
                let actual = format_sha256_hex(&hasher.finalize());
                if !actual.eq_ignore_ascii_case(expected) {
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    return Err(AppError::from(SttError::ModelChecksumMismatch {
                        path: dest_path,
                        expected: expected.clone(),
                        actual,
                    }));
                }
            }

            tokio::fs::rename(&tmp_path, &dest_path).await?;

            self.event_sink
                .emit(SessionRuntimeEvent::ModelDownloadProgress(
                    ModelDownloadProgressEvent {
                        model_id: entry.id.clone(),
                        file_name: spec.relative_path.clone(),
                        downloaded_bytes: downloaded,
                        total_bytes,
                        completed: idx + 1 == file_count,
                        error: None,
                    },
                ));
        }

        let _ = validate_model_dir(&entry, &models_dir, true)?;
        Ok(ModelStatusDto::from_manifest(entry, true, Vec::new()))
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
                fallback_notice: snap.fallback_notice.clone(),
                error_message,
            }));
    }

    fn emit_download_error(&self, model_id: &str, file_name: &str, error: &str) {
        self.event_sink
            .emit(SessionRuntimeEvent::ModelDownloadProgress(
                ModelDownloadProgressEvent {
                    model_id: model_id.to_owned(),
                    file_name: file_name.to_owned(),
                    downloaded_bytes: 0,
                    total_bytes: None,
                    completed: false,
                    error: Some(error.to_owned()),
                },
            ));
    }
}

fn spawn_audio_forwarder(
    mut audio_rx: tokio::sync::mpsc::Receiver<audio_capture::AudioPipelineFrame>,
    paused: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
    stt_provider: Arc<AsyncMutex<Box<dyn TranscriptionProvider>>>,
    metrics_tracker: Arc<Mutex<MetricsTracker>>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_metrics_emit = Instant::now();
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

            let maybe_metrics = {
                let mut tracker = metrics_tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let snapshot = tracker.record_audio_frame(
                    frame.timestamp_ms,
                    &frame.you_16khz,
                    &frame.them_16khz,
                );
                if last_metrics_emit.elapsed() >= Duration::from_secs(1) {
                    last_metrics_emit = Instant::now();
                    Some(snapshot)
                } else {
                    None
                }
            };
            if let Some(metrics) = maybe_metrics {
                event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent { metrics }));
            }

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
    transcript_cache: Arc<Mutex<Vec<TranscriptEvent>>>,
    metrics_tracker: Arc<Mutex<MetricsTracker>>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(segment) = transcript_rx.recv().await {
            if segment.is_final {
                if let Err(err) = repo.append_final_segment(&segment).await {
                    eprintln!("failed to persist finalized transcript segment: {err}");
                }
                {
                    let mut cache = transcript_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    cache.push(segment.clone());
                }
                let metrics = {
                    let mut tracker = metrics_tracker
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    tracker.record_final_segment(&segment)
                };
                event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent { metrics }));
            }
            event_sink.emit(SessionRuntimeEvent::Transcript(TranscriptStreamEvent {
                segment,
            }));
        }
    })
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

#[derive(Debug, Default)]
struct MetricsTracker {
    you_talk_ms: u64,
    them_talk_ms: u64,
    overlap_streak_ms: u64,
    overlap_count: u32,
    monologue_speaker: Option<SpeakerChannel>,
    monologue_ms: u64,
    silence_gap_ms: u64,
    word_window: VecDeque<(SpeakerChannel, u64, u32)>,
}

impl MetricsTracker {
    fn record_audio_frame(
        &mut self,
        _timestamp_ms: u64,
        you_16khz: &[f32],
        them_16khz: &[f32],
    ) -> MeetingMetrics {
        let you_active = frame_rms(you_16khz) >= METER_SPEECH_RMS_THRESHOLD;
        let them_active = frame_rms(them_16khz) >= METER_SPEECH_RMS_THRESHOLD;

        if you_active {
            self.you_talk_ms = self.you_talk_ms.saturating_add(10);
        }
        if them_active {
            self.them_talk_ms = self.them_talk_ms.saturating_add(10);
        }

        if you_active && them_active {
            self.overlap_streak_ms = self.overlap_streak_ms.saturating_add(10);
            if self.overlap_streak_ms == OVERLAP_THRESHOLD_MS {
                self.overlap_count = self.overlap_count.saturating_add(1);
            }
        } else {
            self.overlap_streak_ms = 0;
        }

        match (you_active, them_active) {
            (true, false) => self.update_monologue(SpeakerChannel::You),
            (false, true) => self.update_monologue(SpeakerChannel::Them),
            (false, false) => {
                self.silence_gap_ms = self.silence_gap_ms.saturating_add(10);
                if self.silence_gap_ms >= MONOLOGUE_RESET_SILENCE_MS {
                    self.monologue_speaker = None;
                    self.monologue_ms = 0;
                }
            }
            (true, true) => {
                self.silence_gap_ms = 0;
            }
        }

        self.snapshot()
    }

    fn update_monologue(&mut self, speaker: SpeakerChannel) {
        self.silence_gap_ms = 0;
        if self.monologue_speaker == Some(speaker) {
            self.monologue_ms = self.monologue_ms.saturating_add(10);
        } else {
            self.monologue_speaker = Some(speaker);
            self.monologue_ms = 10;
        }
    }

    fn record_final_segment(&mut self, segment: &TranscriptEvent) -> MeetingMetrics {
        let words = u32::try_from(segment.text.split_whitespace().count()).unwrap_or(u32::MAX);
        if words > 0 {
            self.word_window
                .push_back((segment.channel, segment.end_ms, words));
        }
        let cutoff = segment.end_ms.saturating_sub(WPM_WINDOW_MS);
        while let Some((_, ts, _)) = self.word_window.front() {
            if *ts < cutoff {
                self.word_window.pop_front();
            } else {
                break;
            }
        }
        self.snapshot()
    }

    fn snapshot(&self) -> MeetingMetrics {
        let total = self.you_talk_ms.saturating_add(self.them_talk_ms);
        let you_ratio = if total == 0 {
            0.0
        } else {
            (self.you_talk_ms as f64 / total as f64) as f32
        };

        let you_wpm: u32 = self
            .word_window
            .iter()
            .filter(|(ch, _, _)| *ch == SpeakerChannel::You)
            .map(|(_, _, w)| *w)
            .sum();
        let them_wpm: u32 = self
            .word_window
            .iter()
            .filter(|(ch, _, _)| *ch == SpeakerChannel::Them)
            .map(|(_, _, w)| *w)
            .sum();

        let current_monologue_secs = u32::try_from(self.monologue_ms / 1_000).unwrap_or(u32::MAX);
        MeetingMetrics {
            you_talk_ms: self.you_talk_ms,
            them_talk_ms: self.them_talk_ms,
            you_ratio,
            you_wpm,
            them_wpm,
            overlap_count: self.overlap_count,
            monologue_alert_active: self.monologue_ms >= MONOLOGUE_THRESHOLD_MS,
            current_monologue_secs,
        }
    }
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

fn validate_safe_rel_path(rel: &str) -> Result<(), AppError> {
    let p = Path::new(rel);
    if rel.is_empty() || p.is_absolute() || rel.contains(':') || rel.contains('\0') {
        return Err(AppError::InvalidInput(format!(
            "unsafe model relative path `{rel}`"
        )));
    }
    for comp in p.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(AppError::InvalidInput(format!(
                "unsafe path component in `{rel}`"
            )));
        }
    }
    Ok(())
}

fn format_sha256_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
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
