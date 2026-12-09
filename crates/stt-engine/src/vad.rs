//! Voice activity segmentation traits and Silero VAD wrapper over `sherpa-onnx`.

use std::fmt;
use std::path::Path;

use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use crate::backend::{require_file_string, with_sanitized_waveform};
use crate::error::SttError;

/// Completed speech segment produced by a [`VadSegmenter`].
#[derive(Debug, Clone, PartialEq)]
pub struct VadSegment {
    /// 16 kHz mono `f32` audio samples belonging to the detected utterance.
    pub samples_16khz: Vec<f32>,
    /// Sample offset from the start of the channel stream where speech began.
    pub start_offset_samples: u64,
}

/// Stateful per-channel voice activity detector producing speech segments at 16 kHz.
pub trait VadSegmenter: Send {
    /// Feeds 16 kHz mono `f32` samples into the detector.
    fn accept_waveform(&mut self, samples_16khz: &[f32]);

    /// Returns `true` when speech is currently active inside an open utterance.
    fn is_speech_active(&self) -> bool;

    /// Pops the next completed speech segment if an endpoint was reached.
    fn pop_completed_segment(&mut self) -> Option<VadSegment>;

    /// Forces any buffered active speech to close and returns it if non-empty.
    fn flush(&mut self) -> Option<VadSegment>;
}

/// Silero VAD v4/v5 wrapper backed by `sherpa_onnx::VoiceActivityDetector`.
pub struct SherpaSileroVad {
    detector: VoiceActivityDetector,
}

impl fmt::Debug for SherpaSileroVad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaSileroVad").finish_non_exhaustive()
    }
}

impl SherpaSileroVad {
    /// Creates a 16 kHz Silero VAD detector from an explicit `silero_vad.onnx` path.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::InvalidModelPath`] if `model_path` is not valid UTF-8 or contains NUL
    /// - [`SttError::ModelFileMissing`] if `model_path` does not exist on disk
    /// - [`SttError::ModelFileEmpty`] if `model_path` is 0 bytes
    /// - [`SttError::EngineInitFailed`] if `sherpa-onnx` rejects the model or config
    pub fn new(model_path: &Path, max_speech_duration_secs: u32) -> Result<Self, SttError> {
        let model_str = require_file_string(model_path)?;

        let max_speech_secs =
            f32::from(u16::try_from(max_speech_duration_secs.max(1)).unwrap_or(u16::MAX));
        let buffer_secs = max_speech_secs.max(30.0);

        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(model_str),
                threshold: 0.5,
                min_silence_duration: 0.45,
                min_speech_duration: 0.25,
                window_size: 512,
                max_speech_duration: max_speech_secs,
            },
            sample_rate: 16_000,
            num_threads: 1,
            provider: Some("cpu".to_string()),
            debug: false,
            ..Default::default()
        };

        let detector = VoiceActivityDetector::create(&config, buffer_secs).ok_or_else(|| {
            SttError::EngineInitFailed(format!(
                "failed to create Silero VAD from {}",
                model_path.display()
            ))
        })?;

        Ok(Self { detector })
    }

    /// Creates a 16 kHz Silero VAD detector from `<model_dir>/silero_vad.onnx`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::ModelFileMissing`] or [`SttError::EngineInitFailed`] on failure.
    pub fn from_model_dir(
        model_dir: &Path,
        max_speech_duration_secs: u32,
    ) -> Result<Self, SttError> {
        Self::new(&model_dir.join("silero_vad.onnx"), max_speech_duration_secs)
    }
}

impl VadSegmenter for SherpaSileroVad {
    fn accept_waveform(&mut self, samples_16khz: &[f32]) {
        if samples_16khz.is_empty() {
            return;
        }
        with_sanitized_waveform(samples_16khz, |clean| {
            for chunk in clean.chunks(i32::MAX as usize) {
                self.detector.accept_waveform(chunk);
            }
        });
    }

    fn is_speech_active(&self) -> bool {
        self.detector.detected()
    }

    fn pop_completed_segment(&mut self) -> Option<VadSegment> {
        let seg = self.detector.front()?;
        let start_offset_samples = u64::try_from(seg.start()).unwrap_or(0);
        let samples_16khz = seg.samples().to_vec();
        self.detector.pop();
        Some(VadSegment {
            samples_16khz,
            start_offset_samples,
        })
    }

    fn flush(&mut self) -> Option<VadSegment> {
        self.detector.flush();
        self.pop_completed_segment()
    }
}
