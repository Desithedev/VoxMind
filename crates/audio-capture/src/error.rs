//! Error types for dual-channel audio capture, DSP processing, and WAV recording.

use thiserror::Error;

/// Errors returned by [`crate::AudioCaptureBackend`], DSP pipeline, and WAV recorder operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioError {
    /// Requested input or output audio device could not be found.
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),

    /// Failed to open or start an audio capture stream.
    #[error("failed to initialize audio stream: {0}")]
    StreamInitFailed(String),

    /// Failed to initialize or run audio resampling.
    #[error("audio resampling failed: {0}")]
    ResampleFailed(String),

    /// Failed to initialize or execute the DSP pipeline.
    #[error("DSP processing failed: {0}")]
    DspFailed(String),

    /// Failed to create, write, or finalize the local stereo WAV recording.
    #[error("WAV recorder failed: {0}")]
    RecorderFailed(String),

    /// Attempted to start capture while a capture session is already active.
    #[error("audio capture is already running")]
    AlreadyRunning,
}
