//! Built-in local STT model manifest, commercial license metadata, and artifact validation.

mod validation;

#[cfg(test)]
mod tests;

use std::fmt;

use core_types::{LanguageMode, VietnameseLocalPipeline};

#[doc(inline)]
pub use validation::validate_model_dir;
pub(crate) use validation::{
    compute_file_sha256, validate_manifest_id, validate_relative_model_path,
};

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
            description: "MIT Vietnamese streaming/draft ASR (~34M params; requires 2-graph sherpa-onnx export — use Whisper Large-v3 Turbo or Opt-In Moonshine Base VI for ready-to-run local Vietnamese)"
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
