use std::fs;
use std::path::Path;

use core_types::{LanguageMode, VietnameseLocalPipeline};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

use crate::error::SttError;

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
            "moonshine-base-vi",
            "whisper-small-vi",
            "whisper-small-en",
            "whisper-large-v3-turbo-int8"
        ]
    );
    assert_eq!(opt_in_ids, vec!["zipformer-30m-rnnt-streaming-6000h"]);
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
            VietnameseLocalPipeline::MoonshineBaseVi
        ),
        vec!["silero-vad", "moonshine-base-vi"]
    );
    assert_eq!(
        required_model_ids_for_config(
            LanguageMode::Vietnamese,
            VietnameseLocalPipeline::ZipformerViStreaming
        ),
        vec!["silero-vad", "zipformer-30m-rnnt-streaming-6000h"]
    );
    assert_eq!(
        required_model_ids_for_config(
            LanguageMode::Vietnamese,
            VietnameseLocalPipeline::MitMoonshineStreaming
        ),
        vec!["silero-vad", "whisper-small-vi"]
    );
    assert_eq!(
        required_model_ids_for_config(
            LanguageMode::Vietnamese,
            VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo
        ),
        vec![
            "silero-vad",
            "whisper-small-vi",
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
        let err =
            validate_model_dir(&make_entry(bad_id, "model.onnx"), &models_root, false).unwrap_err();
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
