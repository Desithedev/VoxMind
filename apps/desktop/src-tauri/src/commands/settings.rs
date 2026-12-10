//! Sanitized settings retrieval and persistence IPC commands.

use tauri::State;

use crate::dto::{AppSettingsDto, SaveAppSettingsInput};
use crate::error::AppError;

use super::SharedSessionManager;

/// Returns sanitized settings without raw secrets.
///
/// # Errors
///
/// Currently infallible.
#[tauri::command]
#[specta::specta]
pub fn get_settings(manager: State<'_, SharedSessionManager>) -> Result<AppSettingsDto, AppError> {
    Ok(manager.get_settings())
}

/// Persists updated settings and stores any provided API keys in OS credential storage.
///
/// # Errors
///
/// Propagates [`AppError`] on invalid URLs, secret store errors, or file write failures.
#[tauri::command]
#[specta::specta]
pub async fn save_settings(
    manager: State<'_, SharedSessionManager>,
    input: SaveAppSettingsInput,
) -> Result<AppSettingsDto, AppError> {
    manager.save_settings(input).await
}
