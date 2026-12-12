//! Manifest license gate and local `sherpa-onnx` ASR backend factory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_types::{LanguageMode, VietnameseLocalPipeline};

use crate::backend::{
    LocalAsrBackend, SherpaMoonshineV2Backend, SherpaWhisperBackend,
    SherpaZipformerStreamingBackend,
};
use crate::error::SttError;
use crate::manifest::{find_manifest_entry, validate_model_dir};
use crate::provider::SttSessionConfig;

use super::pipeline::BackendPair;

const DEFAULT_NUM_THREADS: i32 = 2;

pub(super) fn check_license_gate(cfg: &SttSessionConfig) -> Result<(), SttError> {
    if matches!(
        cfg.vi_pipeline,
        VietnameseLocalPipeline::ZipformerViStreaming
            | VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine
    ) && !cfg.non_commercial_license_accepted
    {
        return Err(SttError::LicenseNotAccepted {
            model_id: "zipformer-30m-rnnt-streaming-6000h".to_string(),
        });
    }
    Ok(())
}

pub(super) fn validate_manifest_model(
    model_id: &str,
    models_dir: &Path,
    non_commercial_accepted: bool,
) -> Result<PathBuf, SttError> {
    let entry = find_manifest_entry(model_id).ok_or_else(|| {
        SttError::EngineInitFailed(format!("unknown manifest model id '{model_id}'"))
    })?;
    if (entry.is_opt_in_non_commercial || entry.license.is_non_commercial())
        && !non_commercial_accepted
    {
        return Err(SttError::LicenseNotAccepted { model_id: entry.id });
    }
    validate_model_dir(&entry, models_dir, true)
}

pub(super) fn load_backends_from_config(cfg: &SttSessionConfig) -> Result<BackendPair, SttError> {
    check_license_gate(cfg)?;
    let accepted = cfg.non_commercial_license_accepted;

    match cfg.language {
        LanguageMode::Vietnamese => match cfg.vi_pipeline {
            VietnameseLocalPipeline::MoonshineBaseVi => {
                let dir = validate_manifest_model("moonshine-base-vi", &cfg.models_dir, accepted)?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaMoonshineV2Backend::from_model_dir(
                        &dir,
                        "moonshine-base-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair { pass1, pass2: None })
            }
            VietnameseLocalPipeline::ZipformerViStreaming => {
                let dir = validate_manifest_model(
                    "zipformer-30m-rnnt-streaming-6000h",
                    &cfg.models_dir,
                    accepted,
                )?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaZipformerStreamingBackend::from_model_dir(
                        &dir,
                        "zipformer-30m-rnnt-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair { pass1, pass2: None })
            }
            VietnameseLocalPipeline::MitMoonshineStreaming => {
                let dir = validate_manifest_model("whisper-small-vi", &cfg.models_dir, accepted)?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaWhisperBackend::from_model_dir(
                        &dir,
                        "vi",
                        "whisper-small-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair { pass1, pass2: None })
            }
            VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo => {
                let dir1 = validate_manifest_model("whisper-small-vi", &cfg.models_dir, accepted)?;
                let dir2 = validate_manifest_model(
                    "whisper-large-v3-turbo-int8",
                    &cfg.models_dir,
                    accepted,
                )?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaWhisperBackend::from_model_dir(
                        &dir1,
                        "vi",
                        "whisper-small-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                let pass2: Arc<dyn LocalAsrBackend> = Arc::new(
                    SherpaWhisperBackend::from_model_dir(&dir2, "vi", "whisper-turbo", 2)?,
                );
                Ok(BackendPair {
                    pass1,
                    pass2: Some(pass2),
                })
            }
            VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine => {
                let dir1 = validate_manifest_model(
                    "zipformer-30m-rnnt-streaming-6000h",
                    &cfg.models_dir,
                    accepted,
                )?;
                let dir2 = validate_manifest_model("moonshine-base-vi", &cfg.models_dir, accepted)?;
                let pass1: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaZipformerStreamingBackend::from_model_dir(
                        &dir1,
                        "zipformer-30m-rnnt-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                let pass2: Arc<dyn LocalAsrBackend> =
                    Arc::new(SherpaMoonshineV2Backend::from_model_dir(
                        &dir2,
                        "moonshine-base-vi",
                        DEFAULT_NUM_THREADS,
                    )?);
                Ok(BackendPair {
                    pass1,
                    pass2: Some(pass2),
                })
            }
        },
        LanguageMode::English => {
            let dir = validate_manifest_model("whisper-small-en", &cfg.models_dir, accepted)?;
            let pass1: Arc<dyn LocalAsrBackend> = Arc::new(SherpaWhisperBackend::from_model_dir(
                &dir,
                "en",
                "whisper-small-en",
                DEFAULT_NUM_THREADS,
            )?);
            Ok(BackendPair { pass1, pass2: None })
        }
        LanguageMode::Bilingual => {
            let dir =
                validate_manifest_model("whisper-large-v3-turbo-int8", &cfg.models_dir, accepted)?;
            let pass1: Arc<dyn LocalAsrBackend> = Arc::new(SherpaWhisperBackend::from_model_dir(
                &dir,
                "",
                "whisper-turbo",
                DEFAULT_NUM_THREADS,
            )?);
            Ok(BackendPair { pass1, pass2: None })
        }
    }
}
