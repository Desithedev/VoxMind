//! Local STT model catalog listing, download orchestration, SHA-256 verification, cancellation, and deletion.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use stt_engine::{CancelDownloadToken, ModelDownloadProgress, ModelDownloadProgressFn};

use crate::dto::ModelStatusDto;
use crate::error::AppError;
use crate::events::{ModelDownloadProgressEvent, SessionRuntimeEvent};

use super::SessionManager;

impl SessionManager {
    /// Lists all local STT manifest entries with installation status inside `models_dir`.
    #[must_use]
    pub fn list_models(&self) -> Vec<ModelStatusDto> {
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let reports = manager.list_models(&models_dir);
        manager
            .manifest()
            .iter()
            .cloned()
            .zip(reports)
            .map(|(entry, report)| ModelStatusDto::from_manifest_and_report(entry, report))
            .collect()
    }

    /// Verifies file presence, non-empty sizes, and SHA-256 checksums for `model_id` inside `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown in the manifest
    /// - [`AppError::Stt`] if any file is missing, empty, traverses outside `models_dir`, or fails SHA-256 verification
    /// - [`AppError::Internal`] if the blocking verification worker task fails
    pub async fn verify_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let id_owned = entry.id.clone();
        let report =
            tokio::task::spawn_blocking(move || manager.verify_model(&id_owned, &models_dir))
                .await
                .map_err(|err| AppError::Internal(format!("verify model task failed: {err}")))??;
        Ok(ModelStatusDto::from_manifest_and_report(entry, report))
    }

    /// Downloads and validates a local STT model from its manifest repository into `models_dir`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown or already downloading
    /// - [`AppError::Stt`] if downloading a non-commercial model without license acceptance, cancelled, or checksum/network fails
    /// - [`AppError::Internal`] on unexpected runtime error
    pub async fn download_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;

        let (models_dir, license_accepted) = {
            let s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            (
                PathBuf::from(&s.models_dir),
                s.non_commercial_license_accepted,
            )
        };

        let cancel_token = CancelDownloadToken::new();
        {
            let mut active = self
                .active_downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if active.contains_key(&entry.id) {
                return Err(AppError::InvalidInput(format!(
                    "model `{}` download is already in progress",
                    entry.id
                )));
            }
            active.insert(entry.id.clone(), cancel_token.clone());
        }
        let _active_guard = ActiveDownloadGuard {
            map: Arc::clone(&self.active_downloads),
            model_id: entry.id.clone(),
        };

        let sink = Arc::clone(&self.event_sink);
        let progress_cb: ModelDownloadProgressFn = Arc::new(move |p: ModelDownloadProgress| {
            sink.emit(SessionRuntimeEvent::ModelDownloadProgress(
                ModelDownloadProgressEvent {
                    model_id: p.model_id,
                    file_name: p.file_name,
                    file_index: p.file_index,
                    file_count: p.file_count,
                    downloaded_bytes: p.downloaded_bytes,
                    total_bytes: p.total_bytes,
                    overall_downloaded_bytes: p.overall_downloaded_bytes,
                    overall_total_bytes: p.overall_total_bytes,
                    completed: p.completed,
                    error: None,
                },
            ));
        });

        let file_count = u32::try_from(entry.files.len()).unwrap_or(u32::MAX);
        match manager
            .download_model(
                &entry.id,
                &models_dir,
                license_accepted,
                Some(cancel_token),
                Some(progress_cb),
            )
            .await
        {
            Ok(report) => Ok(ModelStatusDto::from_manifest_and_report(entry, report)),
            Err(err) => {
                let err_msg = err.to_string();
                self.emit_download_error(&entry.id, "", file_count, &err_msg);
                Err(AppError::from(err))
            }
        }
    }

    /// Requests cooperative cancellation of an in-flight download for `model_id`.
    ///
    /// Returns `true` if a running download token was found and signalled.
    #[must_use]
    pub fn cancel_model_download(&self, model_id: &str) -> bool {
        let token = {
            let active = self
                .active_downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            active.get(model_id).cloned()
        };
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    /// Safely deletes `<models_dir>/<model_id>/` and returns its refreshed [`ModelStatusDto`].
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidInput`] if `model_id` is unknown in the manifest
    /// - [`AppError::Stt`] if path containment or directory removal fails
    /// - [`AppError::Internal`] if the blocking deletion task fails
    pub async fn delete_model(&self, model_id: &str) -> Result<ModelStatusDto, AppError> {
        let _ = self.cancel_model_download(model_id);
        let manager = self
            .model_manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let entry = manager
            .manifest()
            .iter()
            .find(|e| e.id == model_id)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("unknown model id `{model_id}`")))?;
        let models_dir = PathBuf::from(
            &self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .models_dir,
        );
        let id_owned = entry.id.clone();
        let manager_for_del = manager.clone();
        let dir_for_del = models_dir.clone();
        tokio::task::spawn_blocking(move || manager_for_del.delete_model(&id_owned, &dir_for_del))
            .await
            .map_err(|err| AppError::Internal(format!("delete model task failed: {err}")))??;

        let report = manager
            .list_models(&models_dir)
            .into_iter()
            .find(|r| r.model_id == entry.id)
            .unwrap_or_else(|| stt_engine::ModelInstallReport {
                model_id: entry.id.clone(),
                installed: false,
                missing_files: entry
                    .files
                    .iter()
                    .map(|f| f.relative_path.clone())
                    .collect(),
                installed_bytes: 0,
                verified_sha256: false,
                file_hashes: std::collections::BTreeMap::new(),
            });
        Ok(ModelStatusDto::from_manifest_and_report(entry, report))
    }

    fn emit_download_error(&self, model_id: &str, file_name: &str, file_count: u32, error: &str) {
        self.event_sink
            .emit(SessionRuntimeEvent::ModelDownloadProgress(
                ModelDownloadProgressEvent {
                    model_id: model_id.to_owned(),
                    file_name: file_name.to_owned(),
                    file_index: 0,
                    file_count,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    overall_downloaded_bytes: 0,
                    overall_total_bytes: None,
                    completed: false,
                    error: Some(error.to_owned()),
                },
            ));
    }
}

struct ActiveDownloadGuard {
    map: Arc<Mutex<HashMap<String, CancelDownloadToken>>>,
    model_id: String,
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(&self.model_id);
    }
}
