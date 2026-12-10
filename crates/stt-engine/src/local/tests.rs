use tempfile::tempdir;

use super::*;

#[test]
fn accepted_non_commercial_license_proceeds_to_model_file_validation() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: true,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let err = LocalSttProvider::from_config(&cfg).unwrap_err();
    assert!(matches!(err, SttError::ModelFileMissing { .. }));
}
