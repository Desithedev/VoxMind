//! Webhook endpoint configuration and outbox dispatch/retry operations.

use chrono::Utc;
use storage_export::WebhookEndpoint;

use crate::dto::{UpsertWebhookInput, WebhookEndpointDto, WebhookOutboxDto};
use crate::error::AppError;

use super::SessionManager;

impl SessionManager {
    /// Creates or updates a webhook endpoint, storing any provided HMAC secret in the keyring.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] or [`AppError::SecretStore`] if URL validation or persistence fails.
    pub async fn upsert_webhook_endpoint(
        &self,
        input: UpsertWebhookInput,
    ) -> Result<Vec<WebhookEndpointDto>, AppError> {
        storage_export::validate_webhook_url(&input.url)?;

        if let Some(raw_secret) = input.secret {
            let trimmed = raw_secret.trim();
            if trimmed.is_empty() {
                self.secrets.delete_secret(&input.secret_ref)?;
            } else {
                self.secrets.set_secret(&input.secret_ref, trimmed)?;
            }
        }

        let endpoint = WebhookEndpoint {
            id: input.id,
            name: input.name,
            platform: input.platform,
            url: input.url,
            secret_ref: input.secret_ref,
            enabled: input.enabled,
            auto_send_on_complete: input.auto_send_on_complete,
        };
        self.repo.upsert_webhook_endpoint(&endpoint).await?;
        self.list_webhooks().await
    }

    /// Deletes a configured webhook endpoint and returns the remaining endpoints.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] on database failure.
    pub async fn delete_webhook_endpoint(
        &self,
        endpoint_id: &str,
    ) -> Result<Vec<WebhookEndpointDto>, AppError> {
        self.repo.delete_webhook_endpoint(endpoint_id).await?;
        self.list_webhooks().await
    }

    /// Lists configured webhook endpoints with `has_secret` resolved from [`storage_export::SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if loading endpoints fails.
    pub async fn list_webhooks(&self) -> Result<Vec<WebhookEndpointDto>, AppError> {
        let endpoints = self.repo.list_webhook_endpoints().await?;
        Ok(endpoints
            .into_iter()
            .map(|ep| {
                let has_secret = self.secrets.has_secret(&ep.secret_ref).unwrap_or(false);
                WebhookEndpointDto::from_record(ep, has_secret)
            })
            .collect())
    }

    /// Manually retries a queued or failed webhook outbox delivery immediately.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if `outbox_id` does not exist or database state update fails.
    pub async fn retry_webhook(&self, outbox_id: &str) -> Result<WebhookOutboxDto, AppError> {
        let now_ms = Utc::now().timestamp_millis();
        let item = self
            .webhook_dispatcher
            .retry_outbox_item(outbox_id, now_ms)
            .await?;
        Ok(item.into())
    }

    /// Dispatches all due pending outbox webhooks once and returns delivered count.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if database access fails.
    pub async fn dispatch_pending_webhooks(&self) -> Result<u32, AppError> {
        let now_ms = Utc::now().timestamp_millis();
        let summary = self.webhook_dispatcher.dispatch_due_once(now_ms).await?;
        Ok(u32::try_from(summary.delivered).unwrap_or(u32::MAX))
    }
}
