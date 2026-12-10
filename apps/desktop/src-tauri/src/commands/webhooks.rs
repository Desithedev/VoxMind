//! Webhook endpoint CRUD and outbox retry/dispatch IPC commands.

use tauri::State;

use crate::dto::{UpsertWebhookInput, WebhookEndpointDto, WebhookOutboxDto};
use crate::error::AppError;

use super::SharedSessionManager;

/// Creates or updates a webhook endpoint, storing its secret in OS credential storage.
///
/// # Errors
///
/// Returns [`AppError::Storage`] or [`AppError::SecretStore`] on validation/save error.
#[tauri::command]
#[specta::specta]
pub async fn upsert_webhook_endpoint(
    manager: State<'_, SharedSessionManager>,
    input: UpsertWebhookInput,
) -> Result<Vec<WebhookEndpointDto>, AppError> {
    manager.upsert_webhook_endpoint(input).await
}

/// Deletes a configured webhook endpoint.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on deletion failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_webhook_endpoint(
    manager: State<'_, SharedSessionManager>,
    endpoint_id: String,
) -> Result<Vec<WebhookEndpointDto>, AppError> {
    manager.delete_webhook_endpoint(&endpoint_id).await
}

/// Manually retries a failed or pending webhook outbox delivery immediately.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if `outbox_id` is missing or update fails.
#[tauri::command]
#[specta::specta]
pub async fn retry_webhook(
    manager: State<'_, SharedSessionManager>,
    outbox_id: String,
) -> Result<WebhookOutboxDto, AppError> {
    manager.retry_webhook(&outbox_id).await
}

/// Dispatches all due webhook outbox items and returns the delivered count.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on database error.
#[tauri::command]
#[specta::specta]
pub async fn dispatch_pending_webhooks(
    manager: State<'_, SharedSessionManager>,
) -> Result<u32, AppError> {
    manager.dispatch_pending_webhooks().await
}
