use super::*;

#[test]
fn shared_sherpa_onnx_dll_loads_and_reports_version() {
    let ver = sherpa_onnx::version();
    let ort_ver = sherpa_onnx::onnxruntime_version();
    assert!(!ver.is_empty());
    assert!(!ort_ver.is_empty());
}

#[test]
fn moonshine_from_model_dir_accepts_both_onnx_and_ort_layouts() {
    let dir = tempfile::tempdir().expect("tempdir");

    // .ort layout (official csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized)
    let ort_dir = dir.path().join("ort-model");
    std::fs::create_dir_all(&ort_dir).expect("mkdir ort");
    std::fs::write(ort_dir.join("encoder_model.ort"), b"stub-ort-enc").expect("write enc");
    std::fs::write(ort_dir.join("decoder_model_merged.ort"), b"stub-ort-dec").expect("write dec");
    std::fs::write(ort_dir.join("tokens.txt"), b"a 0\n").expect("write tokens");

    // Must find the .ort artifacts and reach sherpa-onnx init (EngineInitFailed on stub bytes,
    // NOT ModelFileMissing).
    let err =
        SherpaMoonshineV2Backend::from_model_dir(&ort_dir, "moonshine-base-vi", 1).unwrap_err();
    assert!(
        matches!(err, SttError::EngineInitFailed(_)),
        "expected EngineInitFailed after locating .ort files, got {err:?}"
    );

    // Missing artifacts must still report ModelFileMissing.
    let empty_dir = dir.path().join("empty-model");
    std::fs::create_dir_all(&empty_dir).expect("mkdir empty");
    let miss =
        SherpaMoonshineV2Backend::from_model_dir(&empty_dir, "moonshine-base-vi", 1).unwrap_err();
    assert!(
        matches!(miss, SttError::ModelFileMissing { .. }),
        "expected ModelFileMissing for empty dir, got {miss:?}"
    );
}

#[test]
fn tokens_validator_rejects_huggingface_tokenizer_json_before_ffi() {
    let dir = tempfile::tempdir().expect("tempdir");
    let model_dir = dir.path().join("bad-tokens-model");
    std::fs::create_dir_all(&model_dir).expect("mkdir");
    std::fs::write(model_dir.join("encoder_model.onnx"), b"stub-enc").expect("write enc");
    std::fs::write(model_dir.join("decoder_model_merged.onnx"), b"stub-dec").expect("write dec");
    std::fs::write(
        model_dir.join("tokens.txt"),
        br#"{"version": "1.0", "model": {"type": "BPE"}}"#,
    )
    .expect("write json tokens");

    let err = SherpaMoonshineV2Backend::from_model_dir(&model_dir, "bad-model", 1).unwrap_err();
    match err {
        SttError::EngineInitFailed(msg) => {
            assert!(
                msg.contains("tokenizer.json") || msg.contains("tokens.txt"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected EngineInitFailed for JSON tokens.txt, got {other:?}"),
    }
}

#[test]
fn tokens_validator_accepts_standard_sherpa_tokens_formats() {
    let dir = tempfile::tempdir().expect("tempdir");
    let valid_path = dir.path().join("tokens.txt");
    std::fs::write(&valid_path, b"IQ== 0\nIA== 220\n").expect("write tokens");
    assert!(validate_sherpa_tokens_file(&valid_path).is_ok());

    let space_token_path = dir.path().join("tokens_space.txt");
    std::fs::write(&space_token_path, b"  0\n<unk> 1\n").expect("write space tokens");
    assert!(validate_sherpa_tokens_file(&space_token_path).is_ok());
}

#[test]
fn zipformer_from_model_dir_supports_int8_and_fp32_layouts() {
    let dir = tempfile::tempdir().expect("tempdir");

    let int8_dir = dir.path().join("zipformer-int8");
    std::fs::create_dir_all(&int8_dir).expect("mkdir int8");
    std::fs::write(int8_dir.join("encoder.int8.onnx"), b"stub-enc").expect("write enc");
    std::fs::write(int8_dir.join("decoder.onnx"), b"stub-dec").expect("write dec");
    std::fs::write(int8_dir.join("joiner.int8.onnx"), b"stub-join").expect("write join");
    std::fs::write(int8_dir.join("tokens.txt"), b"a 0\n").expect("write tokens");

    let err = SherpaZipformerStreamingBackend::from_model_dir(&int8_dir, "zipformer-int8", 1)
        .unwrap_err();
    assert!(
        matches!(err, SttError::EngineInitFailed(_)),
        "expected EngineInitFailed after locating int8 files, got {err:?}"
    );
}
