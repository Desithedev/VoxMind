//! Streaming HTTP model downloader with cancellation, SHA-256 hashing, and URL validation.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::{Host, Url};

use crate::error::SttError;
use crate::manifest::{validate_manifest_id, validate_relative_model_path};

use super::types::{
    CancelDownloadToken, ModelDownloadProgress, ModelDownloadProgressFn, ModelInstallReport,
    TempDownloadGuard,
};
use super::ModelManager;

const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(50);
const PROGRESS_THROTTLE_BYTES: u64 = 64 * 1024;

impl ModelManager {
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
}

pub(super) fn validate_download_url(raw: &str) -> Result<Url, SttError> {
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
