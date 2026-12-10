//! Data types, progress callbacks, cancellation token, and RAII temp file guard for [`super::ModelManager`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;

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

/// Incremental progress update emitted during [`super::ModelManager::download_model`].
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

/// Cooperative cancellation handle passed to [`super::ModelManager::download_model`].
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

pub(super) struct TempDownloadGuard {
    path: Option<PathBuf>,
}

impl TempDownloadGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(super) fn disarm(&mut self) {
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
