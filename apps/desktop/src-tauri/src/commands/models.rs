//! Local STT model catalog, download, SHA-256 verification, deletion, and cancellation IPC commands.

use tauri::State;

use crate::dto::ModelStatusDto;
use crate::error::AppError;

use super::SharedSessionManager;

/// Lists all local STT model manifest entries and their installation status.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn list_models(
    manager: State<'_, SharedSessionManager>,
) -> Result<Vec<ModelStatusDto>, AppError> {
    Ok(manager.list_models())
}

/// Downloads and validates a local STT model from its manifest repository.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn download_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.download_model(&model_id).await
}

/// Verifies on-disk presence, non-zero size, and SHA-256 digests for a local STT model.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn verify_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.verify_model(&model_id).await
}

/// Safely deletes an installed local STT model directory inside `models_dir`.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Stt`], or [`AppError::Internal`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_model(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<ModelStatusDto, AppError> {
    manager.delete_model(&model_id).await
}

/// Requests cooperative cancellation of an in-flight local STT model download.
///
/// Returns `true` if an active download for `model_id` was signalled to cancel.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn cancel_model_download(
    manager: State<'_, SharedSessionManager>,
    model_id: String,
) -> Result<bool, AppError> {
    Ok(manager.cancel_model_download(&model_id))
}
