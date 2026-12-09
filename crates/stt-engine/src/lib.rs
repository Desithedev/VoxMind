//! Speech-to-text provider abstraction, model manifest/license guards, Silero VAD,
//! and local `sherpa-onnx` ASR inference.

#![warn(missing_docs)]

pub mod backend;
pub mod error;
pub mod local;
pub mod manifest;
pub mod provider;
pub mod vad;

#[doc(inline)]
pub use backend::{
    onnxruntime_version, sherpa_onnx_version, LocalAsrBackend, SherpaMoonshineV2Backend,
    SherpaWhisperBackend, SherpaZipformerStreamingBackend,
};
#[doc(inline)]
pub use error::SttError;
#[doc(inline)]
pub use local::LocalSttProvider;
#[doc(inline)]
pub use manifest::{
    default_model_manifest, find_manifest_entry, validate_model_dir, ModelFileSpec, ModelLicense,
    ModelManifestEntry,
};
#[doc(inline)]
pub use provider::{SttSessionConfig, TranscriptionProvider};
#[doc(inline)]
pub use vad::{SherpaSileroVad, VadSegment, VadSegmenter};
