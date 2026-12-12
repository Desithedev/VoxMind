//! Artifact resolution, waveform sanitization, and pre-FFI safety validators for `sherpa-onnx`.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::SttError;

const ONNX_METADATA_TAIL_BYTES: u64 = 65_536;

pub(crate) fn resolve_moonshine_artifact(model_dir: &Path, stem: &str) -> PathBuf {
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

pub(crate) fn resolve_quantized_onnx_artifact(model_dir: &Path, stem: &str) -> PathBuf {
    let int8 = model_dir.join(format!("{stem}.int8.onnx"));
    if int8.is_file() {
        return int8;
    }
    model_dir.join(format!("{stem}.onnx"))
}

/// Checks whether a Zipformer ONNX encoder contains streaming `encoder_dims` metadata.
///
/// Online streaming Zipformer2 encoders store `encoder_dims` in ONNX `metadata_props`
/// (serialized near the end of the protobuf). Offline Zipformer transducers omit it and
/// must be loaded via `OfflineRecognizer` (`OfflineTransducerModelConfig`) instead of
/// `OnlineRecognizer`, which otherwise terminates in C++ `InitEncoder`.
pub(crate) fn encoder_has_streaming_metadata(encoder_path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(encoder_path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let len = meta.len();
    let offset = len.saturating_sub(ONNX_METADATA_TAIL_BYTES);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return false;
    }
    let mut tail = Vec::new();
    if file.read_to_end(&mut tail).is_err() {
        return false;
    }
    tail.windows(b"encoder_dims".len())
        .any(|win| win == b"encoder_dims")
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
