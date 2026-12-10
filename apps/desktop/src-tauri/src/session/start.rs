//! Live meeting startup: STT initialization (Cloud auto-fallback or Local), audio capture, DB creation, and worker spawning.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use audio_capture::{AudioCaptureEngine, DspConfig};
use chrono::Utc;
use core_types::{MeetingMetrics, SessionState, SttMode, TranscriptEvent};
use live_agent::{LiveOrchestrator, LiveOrchestratorConfig};
use storage_export::NewMeeting;
use stt_engine::{
    redact_secret as redact_stt_secret, validate_cloud_ws_url, AutoFallbackSttProvider,
    CloudSttConfig, CloudWsSttProvider, FallbackNoticeCallback, LocalSttBuilder, SttFallbackNotice,
    SttSessionConfig, TranscriptionProvider,
};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use uuid::Uuid;

use crate::dto::{SessionSnapshotDto, StartMeetingRequest};
use crate::error::AppError;
use crate::events::{SessionRuntimeEvent, SessionStateEvent};

use super::pipeline::{
    spawn_audio_forwarder, spawn_intelligence_worker, spawn_live_event_consumer,
    spawn_meter_forwarder, spawn_metrics_ticker, spawn_transcript_collector, take_audio_rx,
    take_meter_rx, LIVE_EVENT_FLUSH_CHANNEL_CAPACITY, LIVE_INGEST_CHANNEL_CAPACITY,
};
use super::{ActiveCallState, SessionManager};

impl SessionManager {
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

        // Resolve LLM credentials before opening OS audio handles, STT streams, or DB rows.
        let fast_profile = settings_snapshot.fast_llm.to_live_profile();
        let fast_api_key = self
            .secrets
            .get_secret(&fast_profile.secret_ref)?
            .unwrap_or_default();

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
            let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
            let _ = stt_provider.stop().await;
            return Err(AppError::Internal(
                "audio pipeline receiver unavailable".to_owned(),
            ));
        };
        let Some(meter_rx) = take_meter_rx(&mut capture) else {
            let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
            let _ = stt_provider.stop().await;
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
