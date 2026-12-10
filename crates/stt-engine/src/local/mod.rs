//! Local speech-to-text provider orchestrating dual-channel Silero VAD and shared ASR weights.

mod loader;
mod pipeline;

use std::fmt;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent, VietnameseLocalPipeline};
use tokio::sync::{mpsc, Semaphore};

use crate::backend::LocalAsrBackend;
use crate::error::SttError;
use crate::provider::{SttSessionConfig, TranscriptionProvider};
use crate::vad::{SherpaSileroVad, VadSegmenter};

use self::loader::{check_license_gate, load_backends_from_config, validate_manifest_model};
use self::pipeline::{
    flush_channel_state, process_channel_audio, run_pending_decodes, BackendPair, ChannelState,
    PendingDecode, SAMPLE_RATE_HZ,
};

const TRANSCRIPT_CHANNEL_CAPACITY: usize = 256;
const MAX_CONCURRENT_INFERENCE: usize = 2;

struct ActiveSession {
    session_id: String,
    language: LanguageMode,
    event_tx: mpsc::Sender<TranscriptEvent>,
}

/// Offline-capable local STT provider coordinating two independent [`VadSegmenter`]s
/// (`You` and `Them`) over a single shared [`LocalAsrBackend`] (`Arc`).
pub struct LocalSttProvider {
    cfg: SttSessionConfig,
    owns_manifest_backends: bool,
    backends: Mutex<BackendPair>,
    you_state: Mutex<ChannelState>,
    them_state: Mutex<ChannelState>,
    you_order: Semaphore,
    them_order: Semaphore,
    session: Mutex<Option<ActiveSession>>,
    next_segment_id: AtomicU64,
    inference_semaphore: Arc<Semaphore>,
}

impl fmt::Debug for LocalSttProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSttProvider")
            .field("cfg", &self.cfg)
            .field("owns_manifest_backends", &self.owns_manifest_backends)
            .finish_non_exhaustive()
    }
}

impl LocalSttProvider {
    /// Constructs a [`LocalSttProvider`] from explicit VAD and ASR backend components.
    ///
    /// Intended for deterministic offline testing and custom backend wiring where the caller
    /// injects `ScriptedVad`, `SpyAsrBackend`, or preloaded model instances.
    #[must_use]
    pub fn new_with_components(
        cfg: SttSessionConfig,
        you_vad: Box<dyn VadSegmenter>,
        them_vad: Box<dyn VadSegmenter>,
        pass1_backend: Arc<dyn LocalAsrBackend>,
        pass2_backend: Option<Arc<dyn LocalAsrBackend>>,
    ) -> Self {
        Self {
            cfg,
            owns_manifest_backends: false,
            backends: Mutex::new(BackendPair {
                pass1: pass1_backend,
                pass2: pass2_backend,
            }),
            you_state: Mutex::new(ChannelState::new(you_vad)),
            them_state: Mutex::new(ChannelState::new(them_vad)),
            you_order: Semaphore::new(1),
            them_order: Semaphore::new(1),
            session: Mutex::new(None),
            next_segment_id: AtomicU64::new(1),
            inference_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_INFERENCE)),
        }
    }

    /// Validates license gates and model files under `cfg.models_dir`, then loads
    /// dual Silero VAD instances and a single shared `sherpa-onnx` ASR model instance.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::LicenseNotAccepted`] before touching any files or FFI handles when an
    ///   opt-in non-commercial pipeline is selected without `non_commercial_license_accepted`
    /// - [`SttError::InvalidModelPath`], [`SttError::ModelFileMissing`], [`SttError::ModelFileEmpty`],
    ///   or [`SttError::ModelChecksumMismatch`] if required Silero VAD or ASR artifacts fail validation
    /// - [`SttError::EngineInitFailed`] if `sherpa-onnx` fails to create the VAD or recognizer
    pub fn from_config(cfg: &SttSessionConfig) -> Result<Self, SttError> {
        check_license_gate(cfg)?;
        let vad_dir = validate_manifest_model(
            "silero-vad",
            &cfg.models_dir,
            cfg.non_commercial_license_accepted,
        )?;
        let backends = load_backends_from_config(cfg)?;

        let you_vad = Box::new(SherpaSileroVad::from_model_dir(
            &vad_dir,
            cfg.max_speech_duration_secs,
        )?);
        let them_vad = Box::new(SherpaSileroVad::from_model_dir(
            &vad_dir,
            cfg.max_speech_duration_secs,
        )?);

        Ok(Self {
            cfg: cfg.clone(),
            owns_manifest_backends: true,
            backends: Mutex::new(backends),
            you_state: Mutex::new(ChannelState::new(you_vad)),
            them_state: Mutex::new(ChannelState::new(them_vad)),
            you_order: Semaphore::new(1),
            them_order: Semaphore::new(1),
            session: Mutex::new(None),
            next_segment_id: AtomicU64::new(1),
            inference_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_INFERENCE)),
        })
    }

    /// Switches the active Vietnamese local ASR pipeline mid-session, enforcing the non-commercial
    /// license gate before flushing any active speech segments.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::SessionNotStarted`] if no session is active
    /// - [`SttError::LicenseNotAccepted`] if selecting an opt-in non-commercial pipeline without acceptance
    /// - [`SttError::ModelFileMissing`], [`SttError::ModelFileEmpty`], [`SttError::ModelChecksumMismatch`],
    ///   or [`SttError::EngineInitFailed`] if switching requires loading unavailable or invalid model files
    /// - [`SttError::DecodeFailed`] if flushing an active speech segment fails
    pub async fn switch_vi_pipeline(
        &mut self,
        vi_pipeline: VietnameseLocalPipeline,
        non_commercial_license_accepted: bool,
    ) -> Result<(), SttError> {
        let (session_id, old_language, event_tx) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| SttError::DecodeFailed("session lock poisoned".to_string()))?;
            let active = guard.as_ref().ok_or(SttError::SessionNotStarted)?;
            (
                active.session_id.clone(),
                active.language,
                active.event_tx.clone(),
            )
        };

        let mut next_cfg = self.cfg.clone();
        next_cfg.vi_pipeline = vi_pipeline;
        next_cfg.non_commercial_license_accepted = non_commercial_license_accepted;
        check_license_gate(&next_cfg)?;

        if self.cfg.vi_pipeline == vi_pipeline
            && self.cfg.non_commercial_license_accepted == non_commercial_license_accepted
        {
            return Ok(());
        }

        let old_backends = {
            let guard = self
                .backends
                .lock()
                .map_err(|_| SttError::DecodeFailed("backend lock poisoned".to_string()))?;
            guard.clone()
        };

        let jobs = self.flush_all_channels()?;
        run_pending_decodes(
            jobs,
            &session_id,
            old_language,
            &old_backends,
            &self.inference_semaphore,
            &event_tx,
        )
        .await?;

        if self.owns_manifest_backends {
            let cfg_clone = next_cfg.clone();
            let backends =
                tokio::task::spawn_blocking(move || load_backends_from_config(&cfg_clone))
                    .await
                    .map_err(|err| {
                        SttError::EngineInitFailed(format!("pipeline switch task failed: {err}"))
                    })??;
            let mut guard = self
                .backends
                .lock()
                .map_err(|_| SttError::EngineInitFailed("backend lock poisoned".to_string()))?;
            *guard = backends;
        }

        self.cfg.vi_pipeline = vi_pipeline;
        self.cfg.non_commercial_license_accepted = non_commercial_license_accepted;
        Ok(())
    }

    fn channel_mutex(&self, channel: SpeakerChannel) -> &Mutex<ChannelState> {
        match channel {
            SpeakerChannel::You => &self.you_state,
            SpeakerChannel::Them => &self.them_state,
        }
    }

    fn channel_order_semaphore(&self, channel: SpeakerChannel) -> &Semaphore {
        match channel {
            SpeakerChannel::You => &self.you_order,
            SpeakerChannel::Them => &self.them_order,
        }
    }

    fn max_speech_samples(&self) -> usize {
        (self.cfg.max_speech_duration_secs.max(1) as usize).saturating_mul(SAMPLE_RATE_HZ)
    }

    fn flush_all_channels(&self) -> Result<Vec<PendingDecode>, SttError> {
        let max_speech_samples = self.max_speech_samples();
        let mut jobs = Vec::new();
        for channel in [SpeakerChannel::You, SpeakerChannel::Them] {
            let mut state = self
                .channel_mutex(channel)
                .lock()
                .map_err(|_| SttError::DecodeFailed("channel state lock poisoned".to_string()))?;
            flush_channel_state(
                channel,
                &mut state,
                max_speech_samples,
                &self.next_segment_id,
                &mut jobs,
            );
        }
        Ok(jobs)
    }
}

#[async_trait]
impl TranscriptionProvider for LocalSttProvider {
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError> {
        check_license_gate(&cfg)?;

        if self.owns_manifest_backends
            && (cfg.language != self.cfg.language
                || cfg.vi_pipeline != self.cfg.vi_pipeline
                || cfg.models_dir != self.cfg.models_dir
                || cfg.non_commercial_license_accepted != self.cfg.non_commercial_license_accepted)
        {
            let cfg_clone = cfg.clone();
            let backends =
                tokio::task::spawn_blocking(move || load_backends_from_config(&cfg_clone))
                    .await
                    .map_err(|err| {
                        SttError::EngineInitFailed(format!("model load task failed: {err}"))
                    })??;
            let mut backends_guard = self
                .backends
                .lock()
                .map_err(|_| SttError::EngineInitFailed("backend lock poisoned".to_string()))?;
            *backends_guard = backends;
        }

        if self.owns_manifest_backends
            && (cfg.models_dir != self.cfg.models_dir
                || cfg.max_speech_duration_secs != self.cfg.max_speech_duration_secs)
        {
            let models_dir = cfg.models_dir.clone();
            let max_speech = cfg.max_speech_duration_secs;
            let accepted = cfg.non_commercial_license_accepted;
            let (you_vad, them_vad) = tokio::task::spawn_blocking(move || {
                let vad_dir = validate_manifest_model("silero-vad", &models_dir, accepted)?;
                let you_vad = SherpaSileroVad::from_model_dir(&vad_dir, max_speech)?;
                let them_vad = SherpaSileroVad::from_model_dir(&vad_dir, max_speech)?;
                Ok::<_, SttError>((Box::new(you_vad), Box::new(them_vad)))
            })
            .await
            .map_err(|err| {
                SttError::EngineInitFailed(format!("VAD reload task failed: {err}"))
            })??;

            *self.you_state.lock().map_err(|_| {
                SttError::EngineInitFailed("channel state lock poisoned".to_string())
            })? = ChannelState::new(you_vad);
            *self.them_state.lock().map_err(|_| {
                SttError::EngineInitFailed("channel state lock poisoned".to_string())
            })? = ChannelState::new(them_vad);
        } else {
            self.you_state
                .lock()
                .map_err(|_| SttError::EngineInitFailed("channel state lock poisoned".to_string()))?
                .reset();
            self.them_state
                .lock()
                .map_err(|_| SttError::EngineInitFailed("channel state lock poisoned".to_string()))?
                .reset();
        }

        self.cfg = cfg.clone();

        let (tx, rx) = mpsc::channel(TRANSCRIPT_CHANNEL_CAPACITY);
        let mut session_guard = self
            .session
            .lock()
            .map_err(|_| SttError::EngineInitFailed("session lock poisoned".to_string()))?;
        *session_guard = Some(ActiveSession {
            session_id: session_id.to_string(),
            language: cfg.language,
            event_tx: tx,
        });

        Ok(rx)
    }

    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError> {
        let _channel_permit = self
            .channel_order_semaphore(channel)
            .acquire()
            .await
            .map_err(|_| SttError::SessionNotStarted)?;

        let (session_id, language, event_tx) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| SttError::DecodeFailed("session lock poisoned".to_string()))?;
            let active = guard.as_ref().ok_or(SttError::SessionNotStarted)?;
            (
                active.session_id.clone(),
                active.language,
                active.event_tx.clone(),
            )
        };

        if samples_16khz.is_empty() {
            return Ok(());
        }

        let backends = {
            let guard = self
                .backends
                .lock()
                .map_err(|_| SttError::DecodeFailed("backend lock poisoned".to_string()))?;
            guard.clone()
        };

        let partial_interval_ms = self.cfg.partial_interval_ms;
        let max_speech_samples = self.max_speech_samples();

        let jobs = {
            let mut state = self
                .channel_mutex(channel)
                .lock()
                .map_err(|_| SttError::DecodeFailed("channel state lock poisoned".to_string()))?;
            process_channel_audio(
                channel,
                &mut state,
                timestamp_ms,
                samples_16khz,
                partial_interval_ms,
                max_speech_samples,
                &self.next_segment_id,
            )
        };

        run_pending_decodes(
            jobs,
            &session_id,
            language,
            &backends,
            &self.inference_semaphore,
            &event_tx,
        )
        .await
    }

    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError> {
        let (session_id, old_language, event_tx) = {
            let guard = self
                .session
                .lock()
                .map_err(|_| SttError::DecodeFailed("session lock poisoned".to_string()))?;
            let active = guard.as_ref().ok_or(SttError::SessionNotStarted)?;
            (
                active.session_id.clone(),
                active.language,
                active.event_tx.clone(),
            )
        };

        let mut next_cfg = self.cfg.clone();
        next_cfg.language = language;
        check_license_gate(&next_cfg)?;

        if old_language == language {
            return Ok(());
        }

        let old_backends = {
            let guard = self
                .backends
                .lock()
                .map_err(|_| SttError::DecodeFailed("backend lock poisoned".to_string()))?;
            guard.clone()
        };

        let jobs = self.flush_all_channels()?;
        run_pending_decodes(
            jobs,
            &session_id,
            old_language,
            &old_backends,
            &self.inference_semaphore,
            &event_tx,
        )
        .await?;

        if self.owns_manifest_backends {
            let cfg_clone = next_cfg.clone();
            let backends =
                tokio::task::spawn_blocking(move || load_backends_from_config(&cfg_clone))
                    .await
                    .map_err(|err| {
                        SttError::EngineInitFailed(format!("model switch task failed: {err}"))
                    })??;
            let mut guard = self
                .backends
                .lock()
                .map_err(|_| SttError::EngineInitFailed("backend lock poisoned".to_string()))?;
            *guard = backends;
        }

        self.cfg.language = language;
        let mut session_guard = self
            .session
            .lock()
            .map_err(|_| SttError::DecodeFailed("session lock poisoned".to_string()))?;
        if let Some(active) = session_guard.as_mut() {
            active.language = language;
        }

        Ok(())
    }

    async fn stop(&mut self) -> Result<(), SttError> {
        let active = {
            let mut guard = self
                .session
                .lock()
                .map_err(|_| SttError::DecodeFailed("session lock poisoned".to_string()))?;
            guard.take().ok_or(SttError::SessionNotStarted)?
        };

        let backends = {
            let guard = self
                .backends
                .lock()
                .map_err(|_| SttError::DecodeFailed("backend lock poisoned".to_string()))?;
            guard.clone()
        };

        let jobs = self.flush_all_channels()?;
        run_pending_decodes(
            jobs,
            &active.session_id,
            active.language,
            &backends,
            &self.inference_semaphore,
            &active.event_tx,
        )
        .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests;
