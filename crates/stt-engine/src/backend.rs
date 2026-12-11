//! Local ASR backend abstraction and `sherpa-onnx` engine wrappers.

use std::fmt;
use std::path::Path;

use sherpa_onnx::{
    OfflineMoonshineModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineWhisperModelConfig, OnlineRecognizer, OnlineRecognizerConfig,
    OnlineTransducerModelConfig,
};

use crate::error::SttError;

/// Shared, thread-safe local ASR inference backend.
///
/// One backend instance is wrapped in `Arc` and shared across both `You` and `Them`
/// speaker channels to halve model RAM footprint.
pub trait LocalAsrBackend: Send + Sync {
    /// Returns the short engine identifier stamped on emitted [`core_types::TranscriptEvent`]s.
    fn engine_name(&self) -> &'static str;

    /// Runs local ASR inference on 16 kHz mono `f32` audio samples.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::DecodeFailed`] if the underlying recognizer fails to produce a result.
    fn transcribe(
        &self,
        samples_16khz: &[f32],
        language_hint: Option<&str>,
    ) -> Result<String, SttError>;
}

/// Moonshine v2 offline/windowed ASR backend powered by `sherpa-onnx`.
pub struct SherpaMoonshineV2Backend {
    recognizer: OfflineRecognizer,
    engine_name: &'static str,
}

impl fmt::Debug for SherpaMoonshineV2Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaMoonshineV2Backend")
            .field("engine_name", &self.engine_name)
            .finish_non_exhaustive()
    }
}

impl SherpaMoonshineV2Backend {
    /// Creates a Moonshine v2 recognizer from explicit ONNX and token artifact paths.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::ModelFileMissing`] if any artifact path is missing
    /// - [`SttError::EngineInitFailed`] if `sherpa-onnx` fails to initialize the recognizer
    pub fn new(
        encoder_path: &Path,
        merged_decoder_path: &Path,
        tokens_path: &Path,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        let encoder = require_file_string(encoder_path)?;
        let merged_decoder = require_file_string(merged_decoder_path)?;
        let tokens = validate_sherpa_tokens_file(tokens_path)?;

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.moonshine = OfflineMoonshineModelConfig {
            encoder: Some(encoder),
            merged_decoder: Some(merged_decoder),
            ..Default::default()
        };
        config.model_config.tokens = Some(tokens);
        config.model_config.num_threads = num_threads.max(1);
        config.model_config.provider = Some("cpu".to_string());
        config.decoding_method = Some("greedy_search".to_string());

        let recognizer = OfflineRecognizer::create(&config).ok_or_else(|| {
            SttError::EngineInitFailed(format!(
                "failed to create Moonshine v2 recognizer ({engine_name}) from {}",
                encoder_path.display()
            ))
        })?;

        Ok(Self {
            recognizer,
            engine_name,
        })
    }

    /// Creates a Moonshine v2 recognizer from a directory containing
    /// `encoder_model.onnx` / `decoder_model_merged.onnx` (or `.ort` flatbuffer equivalents)
    /// and `tokens.txt`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::ModelFileMissing`] or [`SttError::EngineInitFailed`] on failure.
    pub fn from_model_dir(
        model_dir: &Path,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        let encoder_path = resolve_moonshine_artifact(model_dir, "encoder_model");
        let decoder_path = resolve_moonshine_artifact(model_dir, "decoder_model_merged");
        Self::new(
            &encoder_path,
            &decoder_path,
            &model_dir.join("tokens.txt"),
            engine_name,
            num_threads,
        )
    }
}

fn resolve_moonshine_artifact(model_dir: &Path, stem: &str) -> std::path::PathBuf {
    let onnx = model_dir.join(format!("{stem}.onnx"));
    if onnx.is_file() {
        return onnx;
    }
    let ort = model_dir.join(format!("{stem}.ort"));
    if ort.is_file() {
        return ort;
    }
    onnx
}

impl LocalAsrBackend for SherpaMoonshineV2Backend {
    fn engine_name(&self) -> &'static str {
        self.engine_name
    }

    fn transcribe(
        &self,
        samples_16khz: &[f32],
        _language_hint: Option<&str>,
    ) -> Result<String, SttError> {
        decode_offline_recognizer(&self.recognizer, samples_16khz)
    }
}

/// Whisper ONNX offline ASR backend powered by `sherpa-onnx`.
pub struct SherpaWhisperBackend {
    recognizer: OfflineRecognizer,
    engine_name: &'static str,
}

impl fmt::Debug for SherpaWhisperBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaWhisperBackend")
            .field("engine_name", &self.engine_name)
            .finish_non_exhaustive()
    }
}

impl SherpaWhisperBackend {
    /// Creates a Whisper recognizer from explicit encoder, decoder, and tokens paths.
    ///
    /// Pass `""` as `language` to trigger Whisper automatic language detection in bilingual mode.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::ModelFileMissing`] if any artifact path is missing
    /// - [`SttError::EngineInitFailed`] if `sherpa-onnx` fails to initialize the recognizer
    pub fn new(
        encoder_path: &Path,
        decoder_path: &Path,
        tokens_path: &Path,
        language: &str,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        let encoder = require_file_string(encoder_path)?;
        let decoder = require_file_string(decoder_path)?;
        let tokens = validate_sherpa_tokens_file(tokens_path)?;

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.whisper = OfflineWhisperModelConfig {
            encoder: Some(encoder),
            decoder: Some(decoder),
            language: Some(language.to_string()),
            task: Some("transcribe".to_string()),
            ..Default::default()
        };
        config.model_config.tokens = Some(tokens);
        config.model_config.num_threads = num_threads.max(1);
        config.model_config.provider = Some("cpu".to_string());
        config.decoding_method = Some("greedy_search".to_string());

        let recognizer = OfflineRecognizer::create(&config).ok_or_else(|| {
            SttError::EngineInitFailed(format!(
                "failed to create Whisper recognizer ({engine_name}) from {}",
                encoder_path.display()
            ))
        })?;

        Ok(Self {
            recognizer,
            engine_name,
        })
    }

    /// Creates a Whisper recognizer from a directory containing
    /// `encoder.int8.onnx`, `decoder.int8.onnx`, and `tokens.txt`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::ModelFileMissing`] or [`SttError::EngineInitFailed`] on failure.
    pub fn from_model_dir(
        model_dir: &Path,
        language: &str,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        Self::new(
            &model_dir.join("encoder.int8.onnx"),
            &model_dir.join("decoder.int8.onnx"),
            &model_dir.join("tokens.txt"),
            language,
            engine_name,
            num_threads,
        )
    }
}

impl LocalAsrBackend for SherpaWhisperBackend {
    fn engine_name(&self) -> &'static str {
        self.engine_name
    }

    fn transcribe(
        &self,
        samples_16khz: &[f32],
        _language_hint: Option<&str>,
    ) -> Result<String, SttError> {
        decode_offline_recognizer(&self.recognizer, samples_16khz)
    }
}

/// Opt-in non-commercial Zipformer RNNT streaming transducer backend powered by `sherpa-onnx`.
pub struct SherpaZipformerStreamingBackend {
    recognizer: OnlineRecognizer,
    engine_name: &'static str,
}

impl fmt::Debug for SherpaZipformerStreamingBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaZipformerStreamingBackend")
            .field("engine_name", &self.engine_name)
            .finish_non_exhaustive()
    }
}

impl SherpaZipformerStreamingBackend {
    /// Creates an online Zipformer RNNT recognizer from explicit transducer paths.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::ModelFileMissing`] if any artifact path is missing
    /// - [`SttError::EngineInitFailed`] if `sherpa-onnx` fails to initialize the recognizer
    pub fn new(
        encoder_path: &Path,
        decoder_path: &Path,
        joiner_path: &Path,
        tokens_path: &Path,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        let encoder = require_file_string(encoder_path)?;
        let decoder = require_file_string(decoder_path)?;
        let joiner = require_file_string(joiner_path)?;
        let tokens = validate_sherpa_tokens_file(tokens_path)?;

        let mut config = OnlineRecognizerConfig::default();
        config.model_config.transducer = OnlineTransducerModelConfig {
            encoder: Some(encoder),
            decoder: Some(decoder),
            joiner: Some(joiner),
        };
        config.model_config.tokens = Some(tokens);
        config.model_config.num_threads = num_threads.max(1);
        config.model_config.provider = Some("cpu".to_string());
        config.decoding_method = Some("greedy_search".to_string());
        config.enable_endpoint = true;

        let recognizer = OnlineRecognizer::create(&config).ok_or_else(|| {
            SttError::EngineInitFailed(format!(
                "failed to create Zipformer streaming recognizer ({engine_name}) from {}",
                encoder_path.display()
            ))
        })?;

        Ok(Self {
            recognizer,
            engine_name,
        })
    }

    /// Creates an online Zipformer RNNT recognizer from a directory containing
    /// `encoder.onnx`, `decoder.onnx`, `joiner.onnx`, and `tokens.txt`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::ModelFileMissing`] or [`SttError::EngineInitFailed`] on failure.
    pub fn from_model_dir(
        model_dir: &Path,
        engine_name: &'static str,
        num_threads: i32,
    ) -> Result<Self, SttError> {
        Self::new(
            &model_dir.join("encoder.onnx"),
            &model_dir.join("decoder.onnx"),
            &model_dir.join("joiner.onnx"),
            &model_dir.join("tokens.txt"),
            engine_name,
            num_threads,
        )
    }
}

impl LocalAsrBackend for SherpaZipformerStreamingBackend {
    fn engine_name(&self) -> &'static str {
        self.engine_name
    }

    fn transcribe(
        &self,
        samples_16khz: &[f32],
        _language_hint: Option<&str>,
    ) -> Result<String, SttError> {
        if samples_16khz.is_empty() {
            return Ok(String::new());
        }
        if samples_16khz.len() > i32::MAX as usize {
            return Err(SttError::DecodeFailed(
                "audio buffer exceeds sherpa-onnx FFI sample limit".to_string(),
            ));
        }
        let stream = self.recognizer.create_stream();
        with_sanitized_waveform(samples_16khz, |clean| {
            stream.accept_waveform(16_000, clean);
        });
        stream.input_finished();
        while self.recognizer.is_ready(&stream) {
            self.recognizer.decode(&stream);
        }
        let result = self.recognizer.get_result(&stream).ok_or_else(|| {
            SttError::DecodeFailed("online recognizer returned no result".to_string())
        })?;
        Ok(result.text.trim().to_string())
    }
}

fn decode_offline_recognizer(
    recognizer: &OfflineRecognizer,
    samples_16khz: &[f32],
) -> Result<String, SttError> {
    if samples_16khz.is_empty() {
        return Ok(String::new());
    }
    if samples_16khz.len() > i32::MAX as usize {
        return Err(SttError::DecodeFailed(
            "audio buffer exceeds sherpa-onnx FFI sample limit".to_string(),
        ));
    }
    let stream = recognizer.create_stream();
    with_sanitized_waveform(samples_16khz, |clean| {
        stream.accept_waveform(16_000, clean);
    });
    recognizer.decode(&stream);
    let result = stream.get_result().ok_or_else(|| {
        SttError::DecodeFailed("offline recognizer returned no result".to_string())
    })?;
    Ok(result.text.trim().to_string())
}

pub(crate) fn with_sanitized_waveform<R>(samples: &[f32], f: impl FnOnce(&[f32]) -> R) -> R {
    if samples.iter().all(|s| s.is_finite()) {
        f(samples)
    } else {
        let sanitized: Vec<f32> = samples
            .iter()
            .map(|&s| if s.is_finite() { s } else { 0.0 })
            .collect();
        f(&sanitized)
    }
}

pub(crate) fn require_file_string(path: &Path) -> Result<String, SttError> {
    let path_str = path.to_str().ok_or_else(|| SttError::InvalidModelPath {
        path: path.to_path_buf(),
        reason: "model path is not valid UTF-8".to_string(),
    })?;
    if path_str.contains('\0') {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model path contains interior NUL byte".to_string(),
        });
    }
    if !path.is_file() {
        return Err(SttError::ModelFileMissing {
            path: path.to_path_buf(),
        });
    }
    let metadata = std::fs::metadata(path).map_err(|_| SttError::ModelFileMissing {
        path: path.to_path_buf(),
    })?;
    if metadata.len() == 0 {
        return Err(SttError::ModelFileEmpty {
            path: path.to_path_buf(),
        });
    }
    Ok(path_str.to_owned())
}

/// Validates that `tokens.txt` is a `sherpa-onnx` line-oriented symbol table (`<symbol> <id>`)
/// before passing it to C++ FFI, preventing `sherpa-onnx` from calling `exit(-1)` on incompatible
/// formats such as HuggingFace `tokenizer.json`.
pub(crate) fn validate_sherpa_tokens_file(path: &Path) -> Result<String, SttError> {
    use std::io::Read as _;

    let path_str = require_file_string(path)?;
    let file = std::fs::File::open(path).map_err(|err| {
        SttError::EngineInitFailed(format!(
            "failed to open tokens file '{}': {err}",
            path.display()
        ))
    })?;
    let mut prefix = Vec::with_capacity(4096);
    file.take(4096).read_to_end(&mut prefix).map_err(|err| {
        SttError::EngineInitFailed(format!(
            "failed to read tokens file '{}': {err}",
            path.display()
        ))
    })?;

    let text = String::from_utf8_lossy(&prefix);
    let no_bom = text.trim_start_matches('\u{feff}');
    let trimmed_head = no_bom.trim_start();
    if trimmed_head.starts_with('{') || trimmed_head.starts_with('[') {
        return Err(SttError::EngineInitFailed(format!(
            "incompatible tokens file '{}': appears to be HuggingFace JSON (tokenizer.json) \
             instead of sherpa-onnx tokens.txt (<symbol> <id>)",
            path.display()
        )));
    }

    let first_line = no_bom
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| {
            SttError::EngineInitFailed(format!(
                "tokens file '{}' contains no token entries",
                path.display()
            ))
        })?;
    let valid_entry = first_line
        .rsplit_once(|ch: char| ch.is_ascii_whitespace())
        .is_some_and(|(_, id_str)| id_str.trim().parse::<u32>().is_ok());
    if !valid_entry {
        return Err(SttError::EngineInitFailed(format!(
            "incompatible sherpa-onnx tokens.txt format in '{}': expected '<symbol> <integer_id>'",
            path.display()
        )));
    }

    Ok(path_str)
}

/// Returns the native `sherpa-onnx` library version string loaded from the shared library.
#[must_use]
pub fn sherpa_onnx_version() -> &'static str {
    sherpa_onnx::version()
}

/// Returns the native ONNX Runtime version string loaded via `sherpa-onnx`.
#[must_use]
pub fn onnxruntime_version() -> &'static str {
    sherpa_onnx::onnxruntime_version()
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
