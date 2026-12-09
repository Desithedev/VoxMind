//! Local speech-to-text provider orchestrating dual-channel Silero VAD and shared ASR weights.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent, VietnameseLocalPipeline};
use tokio::sync::{mpsc, Semaphore};

use crate::backend::{
    LocalAsrBackend, SherpaMoonshineV2Backend, SherpaWhisperBackend,
    SherpaZipformerStreamingBackend,
};
use crate::error::SttError;
use crate::manifest::{find_manifest_entry, validate_model_dir};
use crate::provider::{SttSessionConfig, TranscriptionProvider};
use crate::vad::{SherpaSileroVad, VadSegment, VadSegmenter};

const SAMPLE_RATE_HZ: usize = 16_000;
const TRANSCRIPT_CHANNEL_CAPACITY: usize = 256;
const MAX_CONCURRENT_INFERENCE: usize = 2;
const DEFAULT_NUM_THREADS: i32 = 2;

#[derive(Clone)]
struct BackendPair {
    pass1: Arc<dyn LocalAsrBackend>,
    pass2: Option<Arc<dyn LocalAsrBackend>>,
}

struct ActiveSession {
    session_id: String,
    language: LanguageMode,
    event_tx: mpsc::Sender<TranscriptEvent>,
}

struct ChannelState {
    vad: Box<dyn VadSegmenter>,
    active_segment_id: Option<u64>,
    speech_buffer: Vec<f32>,
    segment_start_ms: u64,
    last_partial_at_ms: u64,
    had_partial: bool,
}

impl ChannelState {
    fn new(vad: Box<dyn VadSegmenter>) -> Self {
        Self {
            vad,
            active_segment_id: None,
            speech_buffer: Vec::new(),
            segment_start_ms: 0,
            last_partial_at_ms: 0,
            had_partial: false,
        }
    }

    fn reset(&mut self) {
        while self.vad.pop_completed_segment().is_some() {}
        let _ = self.vad.flush();
        while self.vad.pop_completed_segment().is_some() {}
        self.active_segment_id = None;
        self.speech_buffer.clear();
        self.segment_start_ms = 0;
        self.last_partial_at_ms = 0;
        self.had_partial = false;
    }
}

struct PendingDecode {
    channel: SpeakerChannel,
    segment_id: u64,
    samples_16khz: Vec<f32>,
    is_final: bool,
    start_ms: u64,
    end_ms: u64,
    had_partial: bool,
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

fn check_license_gate(cfg: &SttSessionConfig) -> Result<(), SttError> {
    if cfg.vi_pipeline == VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine
        && !cfg.non_commercial_license_accepted
    {
        return Err(SttError::LicenseNotAccepted {
            model_id: "zipformer-30m-rnnt-streaming-6000h".to_string(),
        });
    }
    Ok(())
}

fn validate_manifest_model(
    model_id: &str,
    models_dir: &Path,
    non_commercial_accepted: bool,
) -> Result<PathBuf, SttError> {
    let entry = find_manifest_entry(model_id).ok_or_else(|| {
        SttError::EngineInitFailed(format!("unknown manifest model id '{model_id}'"))
    })?;
    if (entry.is_opt_in_non_commercial || entry.license.is_non_commercial())
        && !non_commercial_accepted
    {
        return Err(SttError::LicenseNotAccepted { model_id: entry.id });
    }
    validate_model_dir(&entry, models_dir, true)
}

fn load_backends_from_config(cfg: &SttSessionConfig) -> Result<BackendPair, SttError> {
    check_license_gate(cfg)?;
    let accepted = cfg.non_commercial_license_accepted;

    match cfg.language {
        LanguageMode::Vietnamese => match cfg.vi_pipeline {
            VietnameseLocalPipeline::MitMoonshineStreaming => {
                let dir = validate_manifest_model(
                    "moonshine-streaming-tiny-vi",
                    &cfg.models_dir,
                    accepted,
                )?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaMoonshineV2Backend::from_model_dir(
                        &dir,
                        "moonshine-streaming-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair { pass1, pass2: None })
            }
            VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo => {
                let dir1 = validate_manifest_model(
                    "moonshine-streaming-tiny-vi",
                    &cfg.models_dir,
                    accepted,
                )?;
                let dir2 = validate_manifest_model(
                    "whisper-large-v3-turbo-int8",
                    &cfg.models_dir,
                    accepted,
                )?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaMoonshineV2Backend::from_model_dir(
                        &dir1,
                        "moonshine-streaming-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                let pass2: Arc<dyn LocalAsrBackend> = Arc::new(
                    SherpaWhisperBackend::from_model_dir(&dir2, "vi", "whisper-turbo", 2)?,
                );
                Ok(BackendPair {
                    pass1,
                    pass2: Some(pass2),
                })
            }
            VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine => {
                let dir1 = validate_manifest_model(
                    "zipformer-30m-rnnt-streaming-6000h",
                    &cfg.models_dir,
                    accepted,
                )?;
                let dir2 = validate_manifest_model("moonshine-base-vi", &cfg.models_dir, accepted)?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaZipformerStreamingBackend::from_model_dir(
                        &dir1,
                        "zipformer-30m-rnnt-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                let pass2: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaMoonshineV2Backend::from_model_dir(
                        &dir2,
                        "moonshine-base-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair {
                    pass1,
                    pass2: Some(pass2),
                })
            }
        },
        LanguageMode::English => {
            let dir = validate_manifest_model("whisper-small-en", &cfg.models_dir, accepted)?;
            let pass1: Arc<dyn LocalAsrBackend> = Arc::new(SherpaWhisperBackend::from_model_dir(
                &dir,
                "en",
                "whisper-small-en",
                DEFAULT_NUM_THREADS,
            )?);
            Ok(BackendPair { pass1, pass2: None })
        }
        LanguageMode::Bilingual => {
            let dir =
                validate_manifest_model("whisper-large-v3-turbo-int8", &cfg.models_dir, accepted)?;
            let pass1: Arc<dyn LocalAsrBackend> = Arc::new(SherpaWhisperBackend::from_model_dir(
                &dir,
                "",
                "whisper-turbo",
                DEFAULT_NUM_THREADS,
            )?);
            Ok(BackendPair { pass1, pass2: None })
        }
    }
}

fn samples_to_ms(samples: usize) -> u64 {
    (samples as u64).saturating_mul(1000) / (SAMPLE_RATE_HZ as u64)
}

fn language_tags(language: LanguageMode) -> (&'static str, Option<&'static str>) {
    match language {
        LanguageMode::Vietnamese => ("vi", Some("vi")),
        LanguageMode::English => ("en", Some("en")),
        LanguageMode::Bilingual => ("auto", None),
    }
}

fn push_capped_final_segment(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    segment: VadSegment,
    fallback_start_ms: u64,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
    jobs: &mut Vec<PendingDecode>,
) {
    if segment.samples_16khz.is_empty() {
        return;
    }

    let mut base_start_ms = if state.active_segment_id.is_some() {
        state.segment_start_ms
    } else {
        fallback_start_ms
    };
    let mut first_id = state.active_segment_id.take();
    let mut first_had_partial = std::mem::replace(&mut state.had_partial, false);
    state.speech_buffer.clear();

    for chunk in segment.samples_16khz.chunks(max_speech_samples.max(1)) {
        let seg_id = first_id
            .take()
            .unwrap_or_else(|| next_segment_id.fetch_add(1, Ordering::Relaxed));
        let had_partial = std::mem::take(&mut first_had_partial);
        let end_ms = base_start_ms.saturating_add(samples_to_ms(chunk.len()));
        jobs.push(PendingDecode {
            channel,
            segment_id: seg_id,
            samples_16khz: chunk.to_vec(),
            is_final: true,
            start_ms: base_start_ms,
            end_ms,
            had_partial,
        });
        base_start_ms = end_ms;
    }
}

fn process_channel_audio(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    timestamp_ms: u64,
    samples_16khz: &[f32],
    partial_interval_ms: u64,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
) -> Vec<PendingDecode> {
    let mut jobs = Vec::new();
    let cap = max_speech_samples.max(1);
    let mut offset = 0;

    while offset < samples_16khz.len() {
        let remaining_cap = cap.saturating_sub(state.speech_buffer.len()).max(1);
        let take = (samples_16khz.len() - offset).min(remaining_cap);
        let slice = &samples_16khz[offset..offset + take];
        let slice_start_ms = timestamp_ms.saturating_add(samples_to_ms(offset));
        let slice_end_ms = slice_start_ms.saturating_add(samples_to_ms(slice.len()));

        state.vad.accept_waveform(slice);

        while let Some(seg) = state.vad.pop_completed_segment() {
            push_capped_final_segment(
                channel,
                state,
                seg,
                slice_start_ms,
                cap,
                next_segment_id,
                &mut jobs,
            );
        }

        if state.vad.is_speech_active() {
            if state.active_segment_id.is_none() {
                state.active_segment_id = Some(next_segment_id.fetch_add(1, Ordering::Relaxed));
                state.segment_start_ms = slice_start_ms;
                state.last_partial_at_ms = slice_start_ms;
                state.had_partial = false;
            }

            let room = cap.saturating_sub(state.speech_buffer.len());
            if room > 0 {
                let to_append = slice.len().min(room);
                state.speech_buffer.extend_from_slice(&slice[..to_append]);
            }

            if state.speech_buffer.len() >= cap {
                if let Some(seg) = state.vad.flush() {
                    push_capped_final_segment(
                        channel,
                        state,
                        seg,
                        slice_start_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                } else {
                    let buffered = std::mem::take(&mut state.speech_buffer);
                    push_capped_final_segment(
                        channel,
                        state,
                        VadSegment {
                            samples_16khz: buffered,
                            start_offset_samples: 0,
                        },
                        slice_start_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                }
                while let Some(seg) = state.vad.pop_completed_segment() {
                    push_capped_final_segment(
                        channel,
                        state,
                        seg,
                        slice_end_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                }
            } else if partial_interval_ms > 0
                && slice_end_ms.saturating_sub(state.last_partial_at_ms) >= partial_interval_ms
                && !state.speech_buffer.is_empty()
            {
                let seg_id = match state.active_segment_id {
                    Some(id) => id,
                    None => {
                        let id = next_segment_id.fetch_add(1, Ordering::Relaxed);
                        state.active_segment_id = Some(id);
                        id
                    }
                };
                state.last_partial_at_ms = slice_end_ms;
                state.had_partial = true;
                jobs.push(PendingDecode {
                    channel,
                    segment_id: seg_id,
                    samples_16khz: state.speech_buffer.clone(),
                    is_final: false,
                    start_ms: state.segment_start_ms,
                    end_ms: slice_end_ms,
                    had_partial: false,
                });
            }
        }

        offset += take;
    }

    jobs
}

fn flush_channel_state(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
    jobs: &mut Vec<PendingDecode>,
) {
    let start_before = jobs.len();
    let fallback_start = state.segment_start_ms;

    while let Some(seg) = state.vad.pop_completed_segment() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    if let Some(seg) = state.vad.flush() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    while let Some(seg) = state.vad.pop_completed_segment() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    if jobs.len() == start_before && !state.speech_buffer.is_empty() {
        let buffered = std::mem::take(&mut state.speech_buffer);
        push_capped_final_segment(
            channel,
            state,
            VadSegment {
                samples_16khz: buffered,
                start_offset_samples: 0,
            },
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    state.speech_buffer.clear();
    state.active_segment_id = None;
    state.had_partial = false;
}

async fn run_pending_decodes(
    jobs: Vec<PendingDecode>,
    session_id: &str,
    language: LanguageMode,
    backends: &BackendPair,
    semaphore: &Arc<Semaphore>,
    event_tx: &mpsc::Sender<TranscriptEvent>,
) -> Result<(), SttError> {
    let (lang_tag, lang_hint) = language_tags(language);

    for job in jobs {
        let backend = if job.is_final {
            backends
                .pass2
                .as_ref()
                .map_or_else(|| Arc::clone(&backends.pass1), Arc::clone)
        } else {
            Arc::clone(&backends.pass1)
        };

        let engine_name = backend.engine_name().to_string();
        let samples = job.samples_16khz;
        let hint = lang_hint.map(str::to_string);

        let permit = Arc::clone(semaphore)
            .acquire_owned()
            .await
            .map_err(|_| SttError::SessionNotStarted)?;

        let text = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            backend.transcribe(&samples, hint.as_deref())
        })
        .await
        .map_err(|err| SttError::DecodeFailed(format!("inference task failed: {err}")))??;

        let trimmed = text.trim();
        if trimmed.is_empty() && !(job.is_final && job.had_partial) {
            continue;
        }

        let event = TranscriptEvent {
            session_id: session_id.to_string(),
            segment_id: job.segment_id,
            channel: job.channel,
            text: trimmed.to_string(),
            is_final: job.is_final,
            start_ms: job.start_ms,
            end_ms: job.end_ms,
            language: lang_tag.to_string(),
            engine: engine_name,
        };

        if event_tx.send(event).await.is_err() {
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn accepted_non_commercial_license_proceeds_to_model_file_validation() {
        let dir = tempdir().expect("tempdir");
        let cfg = SttSessionConfig {
            language: LanguageMode::Vietnamese,
            vi_pipeline: VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
            models_dir: dir.path().to_path_buf(),
            non_commercial_license_accepted: true,
            partial_interval_ms: 500,
            max_speech_duration_secs: 30,
        };
        let err = LocalSttProvider::from_config(&cfg).unwrap_err();
        assert!(matches!(err, SttError::ModelFileMissing { .. }));
    }
}
