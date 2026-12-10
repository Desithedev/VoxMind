//! Built-in local STT model manifest, commercial license metadata, and artifact validation.

use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};

use core_types::{LanguageMode, VietnameseLocalPipeline};
use sha2::{Digest, Sha256};

use crate::error::SttError;

/// License classification for local speech models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelLicense {
    /// Permissive MIT license suitable for commercial distribution.
    Mit,
    /// Creative Commons Attribution-NonCommercial-NoDerivatives 4.0 license.
    CcByNcNd40,
    /// Moonshine Community License (non-commercial or below $1M annual revenue threshold).
    MoonshineCommunityLicense,
}

impl ModelLicense {
    /// Returns a human-readable license label suitable for tables and license prompts.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Mit => "MIT",
            Self::CcByNcNd40 => "CC-BY-NC-ND-4.0 (NON-COMMERCIAL)",
            Self::MoonshineCommunityLicense => "Moonshine Community License (NON-COMMERCIAL)",
        }
    }

    /// Returns `true` when explicit user acceptance is required before loading the model.
    #[must_use]
    pub const fn is_non_commercial(&self) -> bool {
        !matches!(self, Self::Mit)
    }
}

impl fmt::Display for ModelLicense {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Required file artifact inside a model directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFileSpec {
    /// Relative path inside `<models_dir>/<model_id>/`.
    pub relative_path: String,
    /// Upstream HTTPS download URL for this file artifact.
    pub download_url: String,
    /// Optional expected lowercase SHA-256 hex digest.
    pub sha256: Option<String>,
}

/// Metadata describing a supported local VAD or ASR model package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelManifestEntry {
    /// Directory name and stable manifest identifier (`<models_dir>/<id>/`).
    pub id: String,
    /// Human-readable model title.
    pub display_name: String,
    /// License classification.
    pub license: ModelLicense,
    /// Whether this model belongs to the opt-in non-commercial tab (disabled by default).
    pub is_opt_in_non_commercial: bool,
    /// Short description of the model role and language coverage.
    pub description: String,
    /// Approximate total download size on disk in bytes.
    pub approx_size_bytes: u64,
    /// Upstream Hugging Face or GitHub repository identifier.
    pub source_repo: String,
    /// Required files inside the model directory.
    pub files: Vec<ModelFileSpec>,
}

/// Returns the built-in catalog separating commercial-safe MIT defaults from opt-in
/// non-commercial community models.
#[must_use]
pub fn default_model_manifest() -> Vec<ModelManifestEntry> {
    vec![
        ModelManifestEntry {
            id: "silero-vad".to_string(),
            display_name: "Silero VAD v4/v5 ONNX".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "16 kHz voice activity detector shared across You and Them channels"
                .to_string(),
            approx_size_bytes: 2_300_000,
            source_repo: "k2-fsa/sherpa-onnx".to_string(),
            files: vec![ModelFileSpec {
                relative_path: "silero_vad.onnx".to_string(),
                download_url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx".to_string(),
                sha256: None,
            }],
        },
        ModelManifestEntry {
            id: "moonshine-streaming-tiny-vi".to_string(),
            display_name: "Moonshine Streaming Tiny Vietnamese".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            // Note: Upstream `moonshine-ai/moonshine-streaming-tiny-vi` (MIT) does not yet have
            // an official 2-graph `csukuangfj/sherpa-onnx` export; the community ONNX mirror ships
            // a 5-graph incremental export (`frontend/encoder/adapter/cross_kv/decoder_kv` +
            // `tokenizer.json`). Keep the 2-graph `sherpa-onnx` filenames here so manually
            // exported 2-graph packages drop in cleanly, while MIT `whisper-large-v3-turbo-int8`
            // and opt-in `moonshine-base-vi` (`csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized`)
            // remain directly loadable by `sherpa-onnx`.
            description: "Default commercial-safe MIT Vietnamese streaming/draft ASR (~34M params)"
                .to_string(),
            approx_size_bytes: 68_000_000,
            source_repo: "moonshine-ai/moonshine-streaming-tiny-vi".to_string(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder_model.onnx".to_string(),
                    download_url: "https://huggingface.co/Masterx/moonshine-streaming-tiny-vi-ONNX/resolve/main/encoder_int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "decoder_model_merged.onnx".to_string(),
                    download_url: "https://huggingface.co/Masterx/moonshine-streaming-tiny-vi-ONNX/resolve/main/decoder_kv_int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_string(),
                    download_url: "https://huggingface.co/Masterx/moonshine-streaming-tiny-vi-ONNX/resolve/main/tokenizer.json".to_string(),
                    sha256: None,
                },
            ],
        },
        ModelManifestEntry {
            id: "whisper-small-en".to_string(),
            display_name: "Whisper Small English (int8 ONNX)".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "Commercial-safe MIT English offline ASR via sherpa-onnx".to_string(),
            approx_size_bytes: 265_000_000,
            source_repo: "csukuangfj/sherpa-onnx-whisper-small.en".to_string(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder.int8.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small.en/resolve/main/small.en-encoder.int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "decoder.int8.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small.en/resolve/main/small.en-decoder.int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small.en/resolve/main/small.en-tokens.txt".to_string(),
                    sha256: None,
                },
            ],
        },
        ModelManifestEntry {
            id: "whisper-large-v3-turbo-int8".to_string(),
            display_name: "Whisper Large-v3 Turbo (int8 ONNX)".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description:
                "Commercial-safe MIT Pass-2 finalization and bilingual Vietnamese/English ASR"
                    .to_string(),
            approx_size_bytes: 820_000_000,
            source_repo: "csukuangfj/sherpa-onnx-whisper-turbo".to_string(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder.int8.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-turbo/resolve/main/turbo-encoder.int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "decoder.int8.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-turbo/resolve/main/turbo-decoder.int8.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_string(),
                    download_url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-turbo/resolve/main/turbo-tokens.txt".to_string(),
                    sha256: None,
                },
            ],
        },
        ModelManifestEntry {
            id: "zipformer-30m-rnnt-streaming-6000h".to_string(),
            display_name: "Zipformer 30M RNNT Streaming Vietnamese (6000h)".to_string(),
            license: ModelLicense::CcByNcNd40,
            is_opt_in_non_commercial: true,
            description:
                "Opt-in personal/non-commercial Vietnamese streaming transducer (CC-BY-NC-ND-4.0)"
                    .to_string(),
            approx_size_bytes: 120_000_000,
            source_repo: "hynt/Zipformer-30M-RNNT-Streaming-6000h".to_string(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-zipformer-vi-30M-2026-02-09/resolve/main/encoder.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "decoder.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-zipformer-vi-30M-2026-02-09/resolve/main/decoder.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "joiner.onnx".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-zipformer-vi-30M-2026-02-09/resolve/main/joiner.onnx".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-zipformer-vi-30M-2026-02-09/resolve/main/tokens.txt".to_string(),
                    sha256: None,
                },
            ],
        },
        ModelManifestEntry {
            id: "moonshine-base-vi".to_string(),
            display_name: "Moonshine Base Vietnamese".to_string(),
            license: ModelLicense::MoonshineCommunityLicense,
            is_opt_in_non_commercial: true,
            description:
                "Opt-in Vietnamese model under Moonshine Community License (non-commercial / <$1M)"
                    .to_string(),
            approx_size_bytes: 190_000_000,
            source_repo: "moonshine-ai/moonshine-base-vi".to_string(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder_model.ort".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized-2026-02-27/resolve/main/encoder_model.ort".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "decoder_model_merged.ort".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized-2026-02-27/resolve/main/decoder_model_merged.ort".to_string(),
                    sha256: None,
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_string(),
                    download_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized-2026-02-27/resolve/main/tokens.txt".to_string(),
                    sha256: None,
                },
            ],
        },
    ]
}

/// Returns the ordered list of manifest model IDs required to run local STT for the given
/// `(language, vi_pipeline)` configuration.
#[must_use]
pub fn required_model_ids_for_config(
    language: LanguageMode,
    vi_pipeline: VietnameseLocalPipeline,
) -> Vec<&'static str> {
    match language {
        LanguageMode::Vietnamese => match vi_pipeline {
            VietnameseLocalPipeline::MitMoonshineStreaming => {
                vec!["silero-vad", "moonshine-streaming-tiny-vi"]
            }
            VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo => vec![
                "silero-vad",
                "moonshine-streaming-tiny-vi",
                "whisper-large-v3-turbo-int8",
            ],
            VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine => vec![
                "silero-vad",
                "zipformer-30m-rnnt-streaming-6000h",
                "moonshine-base-vi",
            ],
        },
        LanguageMode::English => vec!["silero-vad", "whisper-small-en"],
        LanguageMode::Bilingual => vec!["silero-vad", "whisper-large-v3-turbo-int8"],
    }
}

/// Looks up a manifest entry by `model_id` in [`default_model_manifest`].
#[must_use]
pub fn find_manifest_entry(model_id: &str) -> Option<ModelManifestEntry> {
    default_model_manifest()
        .into_iter()
        .find(|entry| entry.id == model_id)
}

/// Validates that every required file for `entry` exists under `<models_dir>/<entry.id>/`,
/// is non-empty, stays strictly inside `models_dir` without path traversal, and optionally checks
/// SHA-256 digests when `verify_checksum` is `true` and a digest is pinned.
///
/// # Errors
///
/// Returns:
/// - [`SttError::InvalidModelPath`] if `entry.id`, any `relative_path`, or a symlink resolves outside `models_dir`
/// - [`SttError::ModelFileMissing`] if any required file does not exist or cannot be opened
/// - [`SttError::ModelFileEmpty`] if any required file has length 0 bytes
/// - [`SttError::ModelChecksumMismatch`] if `verify_checksum` is `true`, a file specifies an
///   expected SHA-256 digest, and the on-disk file digest differs
pub fn validate_model_dir(
    entry: &ModelManifestEntry,
    models_dir: &Path,
    verify_checksum: bool,
) -> Result<PathBuf, SttError> {
    validate_manifest_id(&entry.id)?;
    for file in &entry.files {
        validate_relative_model_path(&file.relative_path)?;
    }

    let model_dir = models_dir.join(&entry.id);
    let canon_models_dir = std::fs::canonicalize(models_dir).ok();
    if let (Some(base_canon), Ok(dir_canon)) =
        (&canon_models_dir, std::fs::canonicalize(&model_dir))
    {
        if !dir_canon.starts_with(base_canon) {
            return Err(SttError::InvalidModelPath {
                path: model_dir,
                reason: "model directory resolves outside models root".to_string(),
            });
        }
    }

    for file in &entry.files {
        let path = model_dir.join(&file.relative_path);
        if !path.is_file() {
            return Err(SttError::ModelFileMissing { path });
        }

        if let Some(base_canon) = &canon_models_dir {
            let file_canon = std::fs::canonicalize(&path)
                .map_err(|_| SttError::ModelFileMissing { path: path.clone() })?;
            if !file_canon.starts_with(base_canon) {
                return Err(SttError::InvalidModelPath {
                    path,
                    reason: "model file resolves outside models root".to_string(),
                });
            }
        }

        let metadata = std::fs::metadata(&path)
            .map_err(|_| SttError::ModelFileMissing { path: path.clone() })?;
        if metadata.len() == 0 {
            return Err(SttError::ModelFileEmpty { path });
        }

        if verify_checksum {
            if let Some(expected) = &file.sha256 {
                let actual = compute_file_sha256(&path)?;
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(SttError::ModelChecksumMismatch {
                        path,
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
        }
    }

    Ok(model_dir)
}

pub(crate) fn validate_manifest_id(id: &str) -> Result<(), SttError> {
    if id.is_empty() {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(id),
            reason: "model id must not be empty".to_string(),
        });
    }
    if id.contains('\0') || id.contains(':') || id.contains('/') || id.contains('\\') {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(id),
            reason: "model id contains forbidden path or separator characters".to_string(),
        });
    }
    let path = Path::new(id);
    if path.is_absolute() {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model id must be a single relative directory name".to_string(),
        });
    }
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {
            if is_windows_reserved_name(id) {
                return Err(SttError::InvalidModelPath {
                    path: path.to_path_buf(),
                    reason: "model id uses a reserved Windows device name".to_string(),
                });
            }
            Ok(())
        }
        _ => Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model id must be a single normal path component".to_string(),
        }),
    }
}

pub(crate) fn validate_relative_model_path(relative_path: &str) -> Result<(), SttError> {
    if relative_path.is_empty() {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(relative_path),
            reason: "model file relative_path must not be empty".to_string(),
        });
    }
    if relative_path.contains('\0') || relative_path.contains(':') {
        return Err(SttError::InvalidModelPath {
            path: PathBuf::from(relative_path),
            reason: "model file relative_path contains forbidden characters".to_string(),
        });
    }
    let path = Path::new(relative_path);
    if path.is_absolute() {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model file relative_path must be relative".to_string(),
        });
    }
    let mut count = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if let Some(s) = part.to_str() {
                    if is_windows_reserved_name(s) {
                        return Err(SttError::InvalidModelPath {
                            path: path.to_path_buf(),
                            reason: "model file relative_path uses a reserved Windows device name"
                                .to_string(),
                        });
                    }
                }
            }
            _ => {
                return Err(SttError::InvalidModelPath {
                    path: path.to_path_buf(),
                    reason: "model file relative_path contains non-normal path component"
                        .to_string(),
                });
            }
        }
        count += 1;
    }
    if count == 0 {
        return Err(SttError::InvalidModelPath {
            path: path.to_path_buf(),
            reason: "model file relative_path has no components".to_string(),
        });
    }
    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .trim_end_matches([' ', '.'])
        .split('.')
        .next()
        .unwrap_or("");
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(crate) fn compute_file_sha256(path: &Path) -> Result<String, SttError> {
    let file = File::open(path).map_err(|_| SttError::ModelFileMissing {
        path: path.to_path_buf(),
    })?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    io::copy(&mut reader, &mut hasher).map_err(|err| {
        SttError::EngineInitFailed(format!("failed to hash {}: {err}", path.display()))
    })?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn default_manifest_separates_mit_and_opt_in_entries() {
        let manifest = default_model_manifest();
        let mit_ids: Vec<_> = manifest
            .iter()
            .filter(|m| !m.is_opt_in_non_commercial)
            .map(|m| m.id.as_str())
            .collect();
        let opt_in_ids: Vec<_> = manifest
            .iter()
            .filter(|m| m.is_opt_in_non_commercial)
            .map(|m| m.id.as_str())
            .collect();

        assert_eq!(
            mit_ids,
            vec![
                "silero-vad",
                "moonshine-streaming-tiny-vi",
                "whisper-small-en",
                "whisper-large-v3-turbo-int8"
            ]
        );
        assert_eq!(
            opt_in_ids,
            vec!["zipformer-30m-rnnt-streaming-6000h", "moonshine-base-vi"]
        );
    }

    #[test]
    fn validate_model_dir_verifies_presence_and_sha256_checksum() {
        let dir = tempdir().expect("tempdir");
        let payload = b"dummy-onnx-weights";
        let expected_hash = {
            let mut h = Sha256::new();
            h.update(payload);
            let bytes = h.finalize();
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };

        let entry = ModelManifestEntry {
            id: "test-model".to_string(),
            display_name: "Test".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "Test".to_string(),
            approx_size_bytes: payload.len() as u64,
            source_repo: "test/repo".to_string(),
            files: vec![ModelFileSpec {
                relative_path: "model.onnx".to_string(),
                download_url: "https://example.com/model.onnx".to_string(),
                sha256: Some(expected_hash),
            }],
        };

        let missing_err = validate_model_dir(&entry, dir.path(), true).unwrap_err();
        assert!(matches!(missing_err, SttError::ModelFileMissing { .. }));

        let model_dir = dir.path().join("test-model");
        fs::create_dir_all(&model_dir).expect("create model dir");
        fs::write(model_dir.join("model.onnx"), payload).expect("write valid payload");
        assert_eq!(
            validate_model_dir(&entry, dir.path(), true).expect("valid checksum"),
            model_dir
        );

        fs::write(model_dir.join("model.onnx"), b"corrupted").expect("overwrite payload");
        let mismatch_err = validate_model_dir(&entry, dir.path(), true).unwrap_err();
        assert!(matches!(
            mismatch_err,
            SttError::ModelChecksumMismatch { .. }
        ));
        assert!(validate_model_dir(&entry, dir.path(), false).is_ok());
    }

    #[test]
    fn manifest_urls_and_required_model_ids_match_pipelines() {
        let manifest = default_model_manifest();
        let silero = find_manifest_entry("silero-vad").expect("silero-vad");
        assert_eq!(
            silero.files[0].download_url,
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx"
        );

        for entry in &manifest {
            if entry.id != "silero-vad" {
                for file in &entry.files {
                    assert!(
                        file.download_url.starts_with("https://huggingface.co/")
                            && file.download_url.contains("/resolve/main/"),
                        "unexpected HF URL for {}/{}: {}",
                        entry.id,
                        file.relative_path,
                        file.download_url
                    );
                }
            }
        }

        assert_eq!(
            required_model_ids_for_config(
                LanguageMode::Vietnamese,
                VietnameseLocalPipeline::MitMoonshineStreaming
            ),
            vec!["silero-vad", "moonshine-streaming-tiny-vi"]
        );
        assert_eq!(
            required_model_ids_for_config(
                LanguageMode::Vietnamese,
                VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo
            ),
            vec![
                "silero-vad",
                "moonshine-streaming-tiny-vi",
                "whisper-large-v3-turbo-int8"
            ]
        );
        assert_eq!(
            required_model_ids_for_config(
                LanguageMode::Vietnamese,
                VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine
            ),
            vec![
                "silero-vad",
                "zipformer-30m-rnnt-streaming-6000h",
                "moonshine-base-vi"
            ]
        );
        assert_eq!(
            required_model_ids_for_config(
                LanguageMode::English,
                VietnameseLocalPipeline::MitMoonshineStreaming
            ),
            vec!["silero-vad", "whisper-small-en"]
        );
        assert_eq!(
            required_model_ids_for_config(
                LanguageMode::Bilingual,
                VietnameseLocalPipeline::MitMoonshineStreaming
            ),
            vec!["silero-vad", "whisper-large-v3-turbo-int8"]
        );
    }

    #[test]
    fn validate_model_dir_rejects_path_traversal_and_empty_files() {
        let dir = tempdir().expect("tempdir");
        let outside_file = dir.path().join("secret.onnx");
        fs::write(&outside_file, b"outside-secret").expect("write outside");

        let make_entry = |id: &str, rel: &str| ModelManifestEntry {
            id: id.to_string(),
            display_name: "Traversal".to_string(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "Traversal test".to_string(),
            approx_size_bytes: 16,
            source_repo: "test/repo".to_string(),
            files: vec![ModelFileSpec {
                relative_path: rel.to_string(),
                download_url: "https://example.com/model.onnx".to_string(),
                sha256: None,
            }],
        };

        let models_root = dir.path().join("models");
        fs::create_dir_all(&models_root).expect("mkdir models");

        for bad_id in [
            "",
            ".",
            "..",
            "../outside",
            "foo/../bar",
            "foo/bar",
            "foo\\bar",
            "/abs",
            "\\abs",
            "C:\\Windows",
            "C:relative",
            "\\\\server\\share",
            "bad:stream",
            "bad\0id",
        ] {
            let err = validate_model_dir(&make_entry(bad_id, "model.onnx"), &models_root, false)
                .unwrap_err();
            assert!(
                matches!(err, SttError::InvalidModelPath { .. }),
                "expected InvalidModelPath for id {bad_id:?}, got {err:?}"
            );
        }

        for bad_rel in [
            "",
            ".",
            "..",
            "../secret.onnx",
            "sub/../../secret.onnx",
            "./model.onnx",
            "/etc/passwd",
            "\\Windows\\System32",
            "C:\\secret.onnx",
            "C:secret.onnx",
            "\\\\server\\share\\model.onnx",
            "model.onnx:ads",
            "bad\0.onnx",
        ] {
            let err = validate_model_dir(&make_entry("valid-model", bad_rel), &models_root, false)
                .unwrap_err();
            assert!(
                matches!(err, SttError::InvalidModelPath { .. }),
                "expected InvalidModelPath for relative_path {bad_rel:?}, got {err:?}"
            );
        }

        let empty_dir = models_root.join("empty-model");
        fs::create_dir_all(&empty_dir).expect("mkdir empty-model");
        fs::write(empty_dir.join("model.onnx"), b"").expect("write 0-byte file");
        let empty_err = validate_model_dir(
            &make_entry("empty-model", "model.onnx"),
            &models_root,
            false,
        )
        .unwrap_err();
        assert!(
            matches!(empty_err, SttError::ModelFileEmpty { .. }),
            "expected ModelFileEmpty for 0-byte file, got {empty_err:?}"
        );
    }

    #[test]
    fn moonshine_base_vi_preserves_upstream_ort_extensions() {
        let entry = find_manifest_entry("moonshine-base-vi").expect("moonshine-base-vi");
        let rel_paths: Vec<&str> = entry
            .files
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect();
        assert_eq!(
            rel_paths,
            vec![
                "encoder_model.ort",
                "decoder_model_merged.ort",
                "tokens.txt"
            ]
        );
        for file in &entry.files {
            let rel_ext = Path::new(&file.relative_path)
                .extension()
                .and_then(|e| e.to_str());
            let url_ext = Path::new(&file.download_url)
                .extension()
                .and_then(|e| e.to_str());
            assert_eq!(
                rel_ext, url_ext,
                "moonshine-base-vi file extension mismatch for {} vs {}",
                file.relative_path, file.download_url
            );
        }
    }
}
