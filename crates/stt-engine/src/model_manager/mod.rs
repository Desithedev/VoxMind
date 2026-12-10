//! Reusable local STT model manager supporting manifest inspection, SHA-256 verification,
//! resumable/cancellable streaming downloads, license gating, and path-safe deletion.

mod download;
pub mod types;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use crate::error::SttError;
use crate::manifest::{
    compute_file_sha256, default_model_manifest, validate_manifest_id,
    validate_relative_model_path, ModelManifestEntry,
};

#[doc(inline)]
pub use types::{
    CancelDownloadToken, ModelDownloadProgress, ModelDownloadProgressFn, ModelInstallReport,
};

use self::download::validate_download_url;

const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Manager for listing, verifying, downloading, and safely deleting local STT models.
#[derive(Debug, Clone)]
pub struct ModelManager {
    pub(super) manifest: Vec<ModelManifestEntry>,
    pub(super) base_url_override: Option<String>,
    pub(super) http: reqwest::Client,
}

impl ModelManager {
    /// Creates a [`ModelManager`] backed by [`default_model_manifest`] and upstream HTTPS URLs.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::DownloadFailed`] if the underlying `reqwest` TLS client cannot be initialized.
    pub fn new() -> Result<Self, SttError> {
        Self::with_manifest_and_base_url(default_model_manifest(), None)
    }

    /// Creates a [`ModelManager`] with a custom manifest and optional HTTP/HTTPS base URL override
    /// (intended for deterministic offline loopback tests).
    ///
    /// # Errors
    ///
    /// Returns [`SttError::DownloadFailed`] if `base_url_override` is unsafe/invalid or HTTP client setup fails.
    pub fn with_manifest_and_base_url(
        manifest: Vec<ModelManifestEntry>,
        base_url_override: Option<String>,
    ) -> Result<Self, SttError> {
        let normalized_override = match base_url_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let parsed = validate_download_url(raw)?;
                Some(parsed.to_string())
            }
            None => None,
        };

        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many HTTP redirects while downloading model");
            }
            if let Err(err) = validate_download_url(attempt.url().as_str()) {
                return attempt.error(err);
            }
            attempt.follow()
        });

        let http = reqwest::Client::builder()
            .timeout(DEFAULT_DOWNLOAD_TIMEOUT)
            .redirect(redirect_policy)
            .build()
            .map_err(|err| {
                SttError::DownloadFailed(format!("failed to initialize HTTP client: {err}"))
            })?;

        Ok(Self {
            manifest,
            base_url_override: normalized_override,
            http,
        })
    }

    /// Returns the manifest entries managed by this instance.
    #[must_use]
    pub fn manifest(&self) -> &[ModelManifestEntry] {
        &self.manifest
    }

    /// Lists installation status for every manifest entry under `models_dir` without hashing
    /// unpinned multi-hundred-megabyte weights on disk.
    #[must_use]
    pub fn list_models(&self, models_dir: &Path) -> Vec<ModelInstallReport> {
        self.manifest
            .iter()
            .map(|entry| inspect_model_fast(entry, models_dir))
            .collect()
    }

    /// Validates directory containment, file presence, non-zero sizes, and computes/verifies
    /// lowercase SHA-256 digests for every required file of `model_id` under `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::InvalidModelPath`] if `model_id` or any file path escapes `models_dir`
    /// - [`SttError::DownloadFailed`] if `model_id` is unknown in the manifest
    /// - [`SttError::ModelFileMissing`] if any required artifact is missing
    /// - [`SttError::ModelFileEmpty`] if any required artifact is 0 bytes
    /// - [`SttError::ModelChecksumMismatch`] if a pinned SHA-256 digest does not match disk contents
    pub fn verify_model(
        &self,
        model_id: &str,
        models_dir: &Path,
    ) -> Result<ModelInstallReport, SttError> {
        validate_manifest_id(model_id)?;
        let entry = self.find_entry(model_id)?;

        for spec in &entry.files {
            validate_relative_model_path(&spec.relative_path)?;
        }

        let model_dir = models_dir.join(&entry.id);
        let canon_models_dir = std::fs::canonicalize(models_dir).ok();
        if let (Some(base_canon), Ok(dir_canon)) =
            (&canon_models_dir, std::fs::canonicalize(&model_dir))
        {
            if !dir_canon.starts_with(base_canon) {
                return Err(SttError::InvalidModelPath {
                    path: model_dir,
                    reason: "model directory resolves outside models root".to_owned(),
                });
            }
        }

        let mut installed_bytes: u64 = 0;
        let mut file_hashes = BTreeMap::new();

        for spec in &entry.files {
            let file_path = model_dir.join(&spec.relative_path);
            if !file_path.is_file() {
                return Err(SttError::ModelFileMissing { path: file_path });
            }

            if let Some(base_canon) = &canon_models_dir {
                let file_canon =
                    std::fs::canonicalize(&file_path).map_err(|_| SttError::ModelFileMissing {
                        path: file_path.clone(),
                    })?;
                if !file_canon.starts_with(base_canon) {
                    return Err(SttError::InvalidModelPath {
                        path: file_path,
                        reason: "model file resolves outside models root".to_owned(),
                    });
                }
            }

            let meta = std::fs::metadata(&file_path).map_err(|_| SttError::ModelFileMissing {
                path: file_path.clone(),
            })?;
            if meta.len() == 0 {
                return Err(SttError::ModelFileEmpty { path: file_path });
            }
            installed_bytes = installed_bytes.saturating_add(meta.len());

            let actual = compute_file_sha256(&file_path)?;
            if let Some(expected) = &spec.sha256 {
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(SttError::ModelChecksumMismatch {
                        path: file_path,
                        expected: expected.clone(),
                        actual,
                    });
                }
            }
            file_hashes.insert(spec.relative_path.clone(), actual);
        }

        Ok(ModelInstallReport {
            model_id: entry.id.clone(),
            installed: true,
            missing_files: Vec::new(),
            installed_bytes,
            verified_sha256: true,
            file_hashes,
        })
    }

    /// Deletes `<models_dir>/<model_id>/` after verifying strict canonical path containment inside
    /// `models_dir` so path traversal or symlink escapes cannot delete anything outside `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::InvalidModelPath`] if `model_id` is unsafe or resolves outside `models_dir`,
    /// or [`SttError::DownloadFailed`] if filesystem deletion fails.
    pub fn delete_model(&self, model_id: &str, models_dir: &Path) -> Result<(), SttError> {
        validate_manifest_id(model_id)?;

        let target_dir = models_dir.join(model_id);
        let sym_meta = match std::fs::symlink_metadata(&target_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(SttError::DownloadFailed(format!(
                    "failed inspecting model directory {}: {err}",
                    target_dir.display()
                )));
            }
        };

        let canon_models_dir =
            std::fs::canonicalize(models_dir).map_err(|err| SttError::InvalidModelPath {
                path: models_dir.to_path_buf(),
                reason: format!("models root cannot be canonicalized: {err}"),
            })?;

        if sym_meta.file_type().is_symlink() {
            return Err(SttError::InvalidModelPath {
                path: target_dir,
                reason: "refusing to follow symlinked model directory during deletion".to_owned(),
            });
        }

        let canon_target =
            std::fs::canonicalize(&target_dir).map_err(|err| SttError::InvalidModelPath {
                path: target_dir.clone(),
                reason: format!("model directory cannot be canonicalized: {err}"),
            })?;

        if !canon_target.starts_with(&canon_models_dir) || canon_target == canon_models_dir {
            return Err(SttError::InvalidModelPath {
                path: target_dir,
                reason: "model directory resolves outside models root".to_owned(),
            });
        }

        std::fs::remove_dir_all(&canon_target).map_err(|err| {
            SttError::DownloadFailed(format!(
                "failed to remove model directory {}: {err}",
                canon_target.display()
            ))
        })
    }

    pub(super) fn find_entry(&self, model_id: &str) -> Result<&ModelManifestEntry, SttError> {
        self.manifest
            .iter()
            .find(|e| e.id == model_id)
            .ok_or_else(|| SttError::DownloadFailed(format!("unknown model id '{model_id}'")))
    }

    pub(super) fn resolve_file_url(
        &self,
        model_id: &str,
        relative_path: &str,
        default_url: &str,
    ) -> String {
        match &self.base_url_override {
            Some(base) => format!(
                "{}/{}/{}",
                base.trim_end_matches('/'),
                model_id,
                relative_path.trim_start_matches('/')
            ),
            None => default_url.to_owned(),
        }
    }
}

fn inspect_model_fast(entry: &ModelManifestEntry, models_dir: &Path) -> ModelInstallReport {
    if validate_manifest_id(&entry.id).is_err() {
        return ModelInstallReport {
            model_id: entry.id.clone(),
            installed: false,
            missing_files: entry
                .files
                .iter()
                .map(|f| f.relative_path.clone())
                .collect(),
            installed_bytes: 0,
            verified_sha256: false,
            file_hashes: BTreeMap::new(),
        };
    }

    let model_dir = models_dir.join(&entry.id);
    let canon_models_dir = std::fs::canonicalize(models_dir).ok();
    let dir_escaped = match (&canon_models_dir, std::fs::canonicalize(&model_dir)) {
        (Some(base), Ok(dir)) => !dir.starts_with(base),
        _ => false,
    };

    if dir_escaped {
        return ModelInstallReport {
            model_id: entry.id.clone(),
            installed: false,
            missing_files: entry
                .files
                .iter()
                .map(|f| f.relative_path.clone())
                .collect(),
            installed_bytes: 0,
            verified_sha256: false,
            file_hashes: BTreeMap::new(),
        };
    }

    let mut missing_files = Vec::new();
    let mut installed_bytes: u64 = 0;
    let mut all_pinned_verified = !entry.files.is_empty();
    let mut file_hashes = BTreeMap::new();

    for spec in &entry.files {
        if validate_relative_model_path(&spec.relative_path).is_err() {
            missing_files.push(spec.relative_path.clone());
            all_pinned_verified = false;
            continue;
        }
        let path = model_dir.join(&spec.relative_path);
        let file_escaped = match &canon_models_dir {
            Some(base) => match std::fs::canonicalize(&path) {
                Ok(p) => !p.starts_with(base),
                Err(_) => true,
            },
            None => false,
        };
        if file_escaped {
            missing_files.push(spec.relative_path.clone());
            all_pinned_verified = false;
            continue;
        }

        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                installed_bytes = installed_bytes.saturating_add(meta.len());
                if let Some(expected) = &spec.sha256 {
                    match compute_file_sha256(&path) {
                        Ok(actual) if actual.eq_ignore_ascii_case(expected) => {
                            file_hashes.insert(spec.relative_path.clone(), actual);
                        }
                        _ => {
                            missing_files.push(spec.relative_path.clone());
                            all_pinned_verified = false;
                        }
                    }
                } else {
                    all_pinned_verified = false;
                }
            }
            _ => {
                missing_files.push(spec.relative_path.clone());
                all_pinned_verified = false;
            }
        }
    }

    let installed = missing_files.is_empty();
    ModelInstallReport {
        model_id: entry.id.clone(),
        installed,
        missing_files,
        installed_bytes,
        verified_sha256: installed && all_pinned_verified,
        file_hashes,
    }
}
