//! Unified async [`TranscriptionProvider`] trait and session configuration.

use std::path::PathBuf;

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent, VietnameseLocalPipeline};
use tokio::sync::mpsc;

use crate::error::SttError;

/// Runtime configuration for a speech-to-text transcription session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttSessionConfig {
    /// Active spoken language mode (`Vietnamese`, `English`, or `Bilingual`).
    pub language: LanguageMode,
    /// Vietnamese local ASR pipeline selection (MIT default or opt-in non-commercial).
    pub vi_pipeline: VietnameseLocalPipeline,
    /// Root directory containing `<model_id>/` subdirectories.
    pub models_dir: PathBuf,
    /// Explicit user confirmation allowing opt-in non-commercial models.
    pub non_commercial_license_accepted: bool,
    /// Minimum audio duration between interim (`is_final: false`) updates in milliseconds.
    pub partial_interval_ms: u64,
    /// Maximum continuous speech duration per utterance before force-flushing in seconds.
    pub max_speech_duration_secs: u32,
}

impl Default for SttSessionConfig {
    fn default() -> Self {
        Self {
            language: LanguageMode::default(),
            vi_pipeline: VietnameseLocalPipeline::default(),
            models_dir: PathBuf::from("models"),
            non_commercial_license_accepted: false,
            partial_interval_ms: 500,
            max_speech_duration_secs: 30,
        }
    }
}

/// Unified asynchronous interface implemented by local and cloud STT providers.
#[async_trait]
pub trait TranscriptionProvider: Send + Sync {
    /// Starts a transcription session and returns a bounded receiver of transcript events.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::LicenseNotAccepted`] if an opt-in non-commercial pipeline is configured
    ///   without `non_commercial_license_accepted == true`
    /// - [`SttError::ModelFileMissing`] or [`SttError::ModelChecksumMismatch`] if required
    ///   local model files are missing or corrupted
    /// - [`SttError::EngineInitFailed`] if the underlying ASR engine fails to initialize
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError>;

    /// Pushes a 16 kHz mono `f32` audio frame chunk for the specified speaker channel.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::SessionNotStarted`] if [`Self::start`] has not been called or has stopped
    /// - [`SttError::DecodeFailed`] if ASR inference fails on an utterance or partial window
    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError>;

    /// Switches the active transcription language mode on a running session, flushing any
    /// in-progress speech segments first.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::SessionNotStarted`] if no session is active
    /// - [`SttError::ModelFileMissing`], [`SttError::ModelChecksumMismatch`], or
    ///   [`SttError::EngineInitFailed`] if switching requires loading an unavailable model
    /// - [`SttError::DecodeFailed`] if flushing an active segment fails
    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError>;

    /// Flushes any trailing speech segments and closes the session event stream.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::SessionNotStarted`] if no session is active
    /// - [`SttError::DecodeFailed`] if decoding flushed trailing speech fails
    async fn stop(&mut self) -> Result<(), SttError>;
}
