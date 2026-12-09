//! Error types for speech-to-text providers, manifest validation, and local inference.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned by [`crate::TranscriptionProvider`], model validation, and local ASR backends.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SttError {
    /// Selected an opt-in non-commercial model without explicit license acceptance.
    #[error("non-commercial license not accepted for model '{model_id}'")]
    LicenseNotAccepted {
        /// Manifest identifier of the model requiring explicit license acceptance.
        model_id: String,
    },

    /// Required model artifact was not found at the expected path.
    #[error("required model file missing: {}", path.display())]
    ModelFileMissing {
        /// Path of the missing model artifact.
        path: PathBuf,
    },

    /// Manifest identifier or relative model path attempted directory traversal or used an invalid path.
    #[error("invalid model path {}: {reason}", path.display())]
    InvalidModelPath {
        /// Offending model path or identifier.
        path: PathBuf,
        /// Explanation of why the path was rejected.
        reason: String,
    },

    /// Required model artifact exists on disk but is empty (0 bytes).
    #[error("model file is empty (0 bytes): {}", path.display())]
    ModelFileEmpty {
        /// Path of the empty model artifact.
        path: PathBuf,
    },

    /// Model artifact SHA-256 checksum did not match the manifest value.
    #[error(
        "model checksum mismatch at {}: expected {expected}, got {actual}",
        path.display()
    )]
    ModelChecksumMismatch {
        /// Path of the corrupted or mismatched model artifact.
        path: PathBuf,
        /// Expected SHA-256 hexadecimal digest.
        expected: String,
        /// Actual SHA-256 hexadecimal digest found on disk.
        actual: String,
    },

    /// Failed to initialize a VAD segmenter or ASR recognizer handle.
    #[error("failed to initialize STT engine: {0}")]
    EngineInitFailed(String),

    /// Failed to decode audio samples into transcript text.
    #[error("STT decoding failed: {0}")]
    DecodeFailed(String),

    /// Session-scoped operation was called before [`crate::TranscriptionProvider::start`].
    #[error("STT session has not been started")]
    SessionNotStarted,
}
