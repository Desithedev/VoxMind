//! Reusable local STT model manager supporting manifest inspection, SHA-256 verification,
//! resumable/cancellable streaming downloads, license gating, and path-safe deletion.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use url::{Host, Url};

use crate::error::SttError;
use crate::manifest::{
    compute_file_sha256, default_model_manifest, validate_manifest_id,
    validate_relative_model_path, ModelManifestEntry,
};

const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(50);
const PROGRESS_THROTTLE_BYTES: u64 = 64 * 1024;

/// Installation and integrity verification report for a single manifest model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInstallReport {
    /// Manifest identifier (`<models_dir>/<model_id>/`).
    pub model_id: String,
    /// `true` when all required model files are present, non-empty, and valid.
    pub installed: bool,
    /// Relative paths of any missing or zero-byte files.
    pub missing_files: Vec<String>,
    /// Total on-disk size in bytes of present required files.
    pub installed_bytes: u64,
    /// `true` when SHA-256 digests were computed and verified for all required files.
    pub verified_sha256: bool,
    /// Lowercase hexadecimal SHA-256 digests keyed by file `relative_path`.
    pub file_hashes: BTreeMap<String, String>,
}

/// Incremental progress update emitted during [`ModelManager::download_model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloadProgress {
    /// Manifest identifier of the model being downloaded.
    pub model_id: String,
    /// Relative file path currently being downloaded.
    pub file_name: String,
    /// 1-based index of the current file within the model package.
    pub file_index: u32,
    /// Total number of files in the model package.
    pub file_count: u32,
    /// Bytes downloaded so far for the current file.
    pub downloaded_bytes: u64,
    /// Content-Length of the current file if reported by the server.
    pub total_bytes: Option<u64>,
    /// Cumulative bytes downloaded across all files of this model so far.
    pub overall_downloaded_bytes: u64,
    /// Cumulative expected bytes across the model package if known.
    pub overall_total_bytes: Option<u64>,
    /// `true` only on the final progress event after the last file is committed to disk.
    pub completed: bool,
}

/// Callback receiving throttled [`ModelDownloadProgress`] updates.
pub type ModelDownloadProgressFn = Arc<dyn Fn(ModelDownloadProgress) + Send + Sync>;

/// Cooperative cancellation handle passed to [`ModelManager::download_model`].
#[derive(Debug, Clone, Default)]
pub struct CancelDownloadToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelDownloadToken {
    /// Creates a fresh uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals cancellation and wakes any in-flight download task immediately.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Resolves once [`Self::cancel`] has been invoked.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

struct TempDownloadGuard {
    path: Option<PathBuf>,
}

impl TempDownloadGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempDownloadGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Manager for listing, verifying, downloading, and safely deleting local STT models.
#[derive(Debug, Clone)]
pub struct ModelManager {
    manifest: Vec<ModelManifestEntry>,
    base_url_override: Option<String>,
    http: reqwest::Client,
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

    /// Downloads all artifacts for `model_id` into `<models_dir>/<model_id>/`, verifying
    /// non-commercial license acceptance, HTTPS/loopback URL rules, SHA-256 digests, and
    /// atomic Windows-safe replacement with cooperative cancellation and progress callbacks.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`SttError::InvalidModelPath`] if `model_id` or a manifest path attempts traversal
    /// - [`SttError::LicenseNotAccepted`] before touching disk or network for non-commercial models
    /// - [`SttError::DownloadCancelled`] if cancelled via `cancel_token`
    /// - [`SttError::DownloadFailed`] if network transport or URL validation fails
    /// - [`SttError::ModelFileEmpty`] or [`SttError::ModelChecksumMismatch`] if payload validation fails
    pub async fn download_model(
        &self,
        model_id: &str,
        models_dir: &Path,
        non_commercial_accepted: bool,
        cancel_token: Option<CancelDownloadToken>,
        progress_cb: Option<ModelDownloadProgressFn>,
    ) -> Result<ModelInstallReport, SttError> {
        validate_manifest_id(model_id)?;
        let entry = self.find_entry(model_id)?.clone();

        if (entry.is_opt_in_non_commercial || entry.license.is_non_commercial())
            && !non_commercial_accepted
        {
            return Err(SttError::LicenseNotAccepted {
                model_id: entry.id.clone(),
            });
        }

        for spec in &entry.files {
            validate_relative_model_path(&spec.relative_path)?;
            let url = self.resolve_file_url(&entry.id, &spec.relative_path, &spec.download_url);
            let _ = validate_download_url(&url)?;
        }

        if cancel_token
            .as_ref()
            .is_some_and(CancelDownloadToken::is_cancelled)
        {
            return Err(SttError::DownloadCancelled { model_id: entry.id });
        }

        tokio::fs::create_dir_all(models_dir).await.map_err(|err| {
            SttError::DownloadFailed(format!(
                "failed to create models directory {}: {err}",
                models_dir.display()
            ))
        })?;
        let canon_models_dir = tokio::fs::canonicalize(models_dir).await.map_err(|err| {
            SttError::DownloadFailed(format!(
                "failed to canonicalize models directory {}: {err}",
                models_dir.display()
            ))
        })?;

        let target_dir = models_dir.join(&entry.id);
        if let Ok(existing_canon) = tokio::fs::canonicalize(&target_dir).await {
            if !existing_canon.starts_with(&canon_models_dir) {
                return Err(SttError::InvalidModelPath {
                    path: target_dir,
                    reason: "model directory resolves outside models root".to_owned(),
                });
            }
        }
        tokio::fs::create_dir_all(&target_dir)
            .await
            .map_err(|err| {
                SttError::DownloadFailed(format!(
                    "failed to create model directory {}: {err}",
                    target_dir.display()
                ))
            })?;

        let file_count = u32::try_from(entry.files.len()).unwrap_or(u32::MAX);
        let mut prior_downloaded_bytes: u64 = 0;

        for (idx, spec) in entry.files.iter().enumerate() {
            if cancel_token
                .as_ref()
                .is_some_and(CancelDownloadToken::is_cancelled)
            {
                return Err(SttError::DownloadCancelled { model_id: entry.id });
            }

            let file_index = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            let dest_path = target_dir.join(&spec.relative_path);
            if let Some(parent) = dest_path.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "failed to create parent dir for {}: {err}",
                        dest_path.display()
                    ))
                })?;
                let parent_canon = tokio::fs::canonicalize(parent).await.map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "failed to canonicalize {}: {err}",
                        parent.display()
                    ))
                })?;
                if !parent_canon.starts_with(&canon_models_dir) {
                    return Err(SttError::InvalidModelPath {
                        path: dest_path,
                        reason: "destination parent resolves outside models root".to_owned(),
                    });
                }
            }

            let url = self.resolve_file_url(&entry.id, &spec.relative_path, &spec.download_url);
            let _ = validate_download_url(&url)?;

            let tmp_path = temp_download_path(&dest_path);
            let mut tmp_guard = TempDownloadGuard::new(tmp_path.clone());

            let resp = send_with_cancel(&self.http, &url, cancel_token.as_ref(), &entry.id).await?;
            if !resp.status().is_success() {
                return Err(SttError::DownloadFailed(format!(
                    "HTTP {} downloading {}",
                    resp.status(),
                    spec.relative_path
                )));
            }

            let total_bytes = resp.content_length();
            let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|err| {
                SttError::DownloadFailed(format!(
                    "failed to create temp file {}: {err}",
                    tmp_path.display()
                ))
            })?;

            let mut hasher = Sha256::new();
            let mut downloaded_bytes: u64 = 0;
            let mut last_reported_bytes: u64 = 0;
            let mut last_reported_at = Instant::now();
            let mut reported_initial = false;
            let mut stream = resp.bytes_stream();

            loop {
                let next_chunk = if let Some(ref token) = cancel_token {
                    tokio::select! {
                        () = token.cancelled() => {
                            drop(file);
                            return Err(SttError::DownloadCancelled {
                                model_id: entry.id,
                            });
                        }
                        chunk = stream.next() => chunk,
                    }
                } else {
                    stream.next().await
                };

                let Some(chunk_res) = next_chunk else {
                    break;
                };

                let chunk = chunk_res.map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "download stream error for {}: {err}",
                        spec.relative_path
                    ))
                })?;

                hasher.update(&chunk);
                file.write_all(&chunk).await.map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "failed writing temp file {}: {err}",
                        tmp_path.display()
                    ))
                })?;

                downloaded_bytes = downloaded_bytes.saturating_add(chunk.len() as u64);
                let overall_downloaded = prior_downloaded_bytes.saturating_add(downloaded_bytes);
                let overall_total = compute_overall_total(
                    entry.files.len(),
                    entry.approx_size_bytes,
                    total_bytes,
                    overall_downloaded,
                );

                let now = Instant::now();
                let should_emit = !reported_initial
                    || downloaded_bytes.saturating_sub(last_reported_bytes)
                        >= PROGRESS_THROTTLE_BYTES
                    || now.saturating_duration_since(last_reported_at)
                        >= PROGRESS_THROTTLE_INTERVAL;

                if should_emit {
                    reported_initial = true;
                    last_reported_bytes = downloaded_bytes;
                    last_reported_at = now;
                    emit_progress(
                        &progress_cb,
                        ModelDownloadProgress {
                            model_id: entry.id.clone(),
                            file_name: spec.relative_path.clone(),
                            file_index,
                            file_count,
                            downloaded_bytes,
                            total_bytes,
                            overall_downloaded_bytes: overall_downloaded,
                            overall_total_bytes: overall_total,
                            completed: false,
                        },
                    );
                }
            }

            file.flush().await.map_err(|err| {
                SttError::DownloadFailed(format!(
                    "failed flushing temp file {}: {err}",
                    tmp_path.display()
                ))
            })?;
            drop(file);

            if cancel_token
                .as_ref()
                .is_some_and(CancelDownloadToken::is_cancelled)
            {
                return Err(SttError::DownloadCancelled { model_id: entry.id });
            }

            if downloaded_bytes == 0 {
                return Err(SttError::ModelFileEmpty { path: dest_path });
            }

            if let Some(expected) = &spec.sha256 {
                let actual = format_sha256_hex(&hasher.finalize());
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(SttError::ModelChecksumMismatch {
                        path: dest_path,
                        expected: expected.clone(),
                        actual,
                    });
                }
            }

            // Windows `rename` fails if the destination file already exists; remove prior copy first.
            if tokio::fs::try_exists(&dest_path).await.unwrap_or(false) {
                tokio::fs::remove_file(&dest_path).await.map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "failed replacing existing model file {}: {err}",
                        dest_path.display()
                    ))
                })?;
            }

            tokio::fs::rename(&tmp_path, &dest_path)
                .await
                .map_err(|err| {
                    SttError::DownloadFailed(format!(
                        "failed moving temp download to {}: {err}",
                        dest_path.display()
                    ))
                })?;
            tmp_guard.disarm();

            prior_downloaded_bytes = prior_downloaded_bytes.saturating_add(downloaded_bytes);
            let is_last = idx + 1 == entry.files.len();
            let overall_total = if is_last {
                Some(prior_downloaded_bytes)
            } else {
                compute_overall_total(
                    entry.files.len(),
                    entry.approx_size_bytes,
                    total_bytes,
                    prior_downloaded_bytes,
                )
            };

            emit_progress(
                &progress_cb,
                ModelDownloadProgress {
                    model_id: entry.id.clone(),
                    file_name: spec.relative_path.clone(),
                    file_index,
                    file_count,
                    downloaded_bytes,
                    total_bytes,
                    overall_downloaded_bytes: prior_downloaded_bytes,
                    overall_total_bytes: overall_total,
                    completed: is_last,
                },
            );
        }

        self.verify_model(&entry.id, models_dir)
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

    fn find_entry(&self, model_id: &str) -> Result<&ModelManifestEntry, SttError> {
        self.manifest
            .iter()
            .find(|e| e.id == model_id)
            .ok_or_else(|| SttError::DownloadFailed(format!("unknown model id '{model_id}'")))
    }

    fn resolve_file_url(&self, model_id: &str, relative_path: &str, default_url: &str) -> String {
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

fn validate_download_url(raw: &str) -> Result<Url, SttError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SttError::DownloadFailed(
            "model download URL must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed)
        .map_err(|err| SttError::DownloadFailed(format!("invalid model download URL: {err}")))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SttError::DownloadFailed(
            "model download URL must not embed credentials".to_owned(),
        ));
    }

    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err(SttError::DownloadFailed(
            "model download URL must include a host".to_owned(),
        ));
    }

    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let loopback = match parsed.host() {
                Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            };
            if loopback {
                Ok(parsed)
            } else {
                Err(SttError::DownloadFailed(
                    "remote model downloads must use HTTPS; plain HTTP is permitted only on loopback hosts for tests".to_owned(),
                ))
            }
        }
        other => Err(SttError::DownloadFailed(format!(
            "unsupported model download URL scheme `{other}`"
        ))),
    }
}

async fn send_with_cancel(
    http: &reqwest::Client,
    url: &str,
    cancel_token: Option<&CancelDownloadToken>,
    model_id: &str,
) -> Result<reqwest::Response, SttError> {
    let send_fut = http.get(url).send();
    let res = if let Some(token) = cancel_token {
        tokio::select! {
            () = token.cancelled() => {
                return Err(SttError::DownloadCancelled {
                    model_id: model_id.to_owned(),
                });
            }
            res = send_fut => res,
        }
    } else {
        send_fut.await
    };

    res.map_err(|err| SttError::DownloadFailed(format!("HTTP request failed: {err}")))
}

fn temp_download_path(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_owned();
    os.push(".download.tmp");
    PathBuf::from(os)
}

fn compute_overall_total(
    file_count: usize,
    approx_size_bytes: u64,
    current_file_total: Option<u64>,
    overall_downloaded: u64,
) -> Option<u64> {
    if file_count == 1 {
        current_file_total.or_else(|| (approx_size_bytes > 0).then_some(approx_size_bytes))
    } else if approx_size_bytes > 0 {
        Some(approx_size_bytes.max(overall_downloaded))
    } else {
        None
    }
}

fn emit_progress(cb: &Option<ModelDownloadProgressFn>, progress: ModelDownloadProgress) {
    if let Some(func) = cb {
        func(progress);
    }
}

fn format_sha256_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
