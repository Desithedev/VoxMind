//! Speech-to-text provider abstraction, model manifest/license guards, Silero VAD,
//! local `sherpa-onnx` ASR inference, Cloud WebSocket STT, 5s Auto-Fallback, and `ModelManager`.

#![warn(missing_docs)]

pub mod backend;
pub mod cloud;
pub mod error;
pub mod fallback;
pub mod local;
pub mod manifest;
pub mod model_manager;
pub mod provider;
pub mod vad;

#[doc(inline)]
pub use backend::{
    onnxruntime_version, sherpa_onnx_version, LocalAsrBackend, SherpaMoonshineV2Backend,
    SherpaWhisperBackend, SherpaZipformerStreamingBackend,
};
#[doc(inline)]
pub use cloud::{
    dialect_for_kind, f32_to_pcm16_le, validate_cloud_ws_url, CloudConnectionHealth,
    CloudSttConfig, CloudSttDialect, CloudWsSttProvider, DeepgramNovaDialect, DialectParseState,
    OpenAiRealtimeDialect, SpeechmaticsDialect,
};
#[doc(inline)]
pub use error::{redact_secret, SttError};
#[doc(inline)]
pub use fallback::{
    AutoFallbackSttProvider, FallbackNoticeCallback, LocalSttBuilder, SttFallbackNotice,
};
#[doc(inline)]
pub use local::LocalSttProvider;
#[doc(inline)]
pub use manifest::{
    default_model_manifest, find_manifest_entry, required_model_ids_for_config, validate_model_dir,
    ModelFileSpec, ModelLicense, ModelManifestEntry,
};
#[doc(inline)]
pub use model_manager::{
    CancelDownloadToken, ModelDownloadProgress, ModelDownloadProgressFn, ModelInstallReport,
    ModelManager,
};
#[doc(inline)]
pub use provider::{SttSessionConfig, TranscriptionProvider};
#[doc(inline)]
pub use vad::{SherpaSileroVad, VadSegment, VadSegmenter};
