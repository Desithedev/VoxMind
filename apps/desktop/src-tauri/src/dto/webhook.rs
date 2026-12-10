//! Webhook endpoint and outbox delivery IPC DTOs.

use serde::{Deserialize, Serialize};
use specta::Type;
use storage_export::{WebhookDeliveryStatus, WebhookEndpoint, WebhookOutboxItem};

/// Sanitized webhook endpoint descriptor returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WebhookEndpointDto {
    /// Unique endpoint identifier.
    pub id: String,
    /// Friendly display label.
    pub name: String,
    /// Target platform (`"n8n"`, `"zapier"`, `"crm"`, or `"custom"`).
    pub platform: String,
    /// HTTP/HTTPS destination URL.
    pub url: String,
    /// Opaque keyring reference used for HMAC-SHA256 signing.
    pub secret_ref: String,
    /// Whether the endpoint is enabled.
    pub enabled: bool,
    /// Whether completed meetings automatically enqueue delivery jobs to this endpoint.
    pub auto_send_on_complete: bool,
    /// Whether a signing secret exists in OS credential storage for `secret_ref`.
    pub has_secret: bool,
}

impl WebhookEndpointDto {
    /// Builds a [`WebhookEndpointDto`] with the resolved `has_secret` indicator.
    #[must_use]
    pub fn from_record(ep: WebhookEndpoint, has_secret: bool) -> Self {
        Self {
            id: ep.id,
            name: ep.name,
            platform: ep.platform,
            url: ep.url,
            secret_ref: ep.secret_ref,
            enabled: ep.enabled,
            auto_send_on_complete: ep.auto_send_on_complete,
            has_secret,
        }
    }
}

/// Write-only payload for creating or updating a webhook endpoint and optional HMAC secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UpsertWebhookInput {
    /// Endpoint identifier.
    pub id: String,
    /// Friendly display label.
    pub name: String,
    /// Platform label (`"n8n"`, `"zapier"`, `"crm"`, `"custom"`).
    pub platform: String,
    /// Target HTTP/HTTPS URL.
    pub url: String,
    /// Opaque credential reference key.
    pub secret_ref: String,
    /// Whether this endpoint is active.
    pub enabled: bool,
    /// Whether completed calls automatically enqueue delivery.
    pub auto_send_on_complete: bool,
    /// Optional HMAC secret (`None` preserves existing secret, `""` clears it).
    pub secret: Option<String>,
}

impl std::fmt::Debug for UpsertWebhookInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpsertWebhookInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("platform", &self.platform)
            .field("url", &self.url)
            .field("secret_ref", &self.secret_ref)
            .field("enabled", &self.enabled)
            .field("auto_send_on_complete", &self.auto_send_on_complete)
            .field("secret", &self.secret.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// Delivery status of a queued webhook outbox job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDeliveryStatusDto {
    /// Queued for initial attempt or scheduled backoff retry.
    Pending,
    /// Acknowledged with HTTP 2xx by the remote server.
    Delivered,
    /// Exhausted maximum retries and awaiting manual retry.
    Failed,
}

impl From<WebhookDeliveryStatus> for WebhookDeliveryStatusDto {
    fn from(status: WebhookDeliveryStatus) -> Self {
        match status {
            WebhookDeliveryStatus::Pending => Self::Pending,
            WebhookDeliveryStatus::Delivered => Self::Delivered,
            WebhookDeliveryStatus::Failed => Self::Failed,
        }
    }
}

/// Sanitized webhook delivery outbox entry for UI status inspection and manual retries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WebhookOutboxDto {
    /// Unique outbox delivery identifier.
    pub id: String,
    /// Associated meeting identifier.
    pub meeting_id: String,
    /// Target endpoint identifier.
    pub endpoint_id: String,
    /// Current delivery state.
    pub status: WebhookDeliveryStatusDto,
    /// Number of delivery attempts executed so far.
    pub attempt_count: u32,
    /// Next retry timestamp in Unix epoch milliseconds.
    pub next_retry_at: i64,
    /// Secret-redacted error message from the latest failed attempt.
    pub last_error: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl From<WebhookOutboxItem> for WebhookOutboxDto {
    fn from(item: WebhookOutboxItem) -> Self {
        Self {
            id: item.id,
            meeting_id: item.meeting_id,
            endpoint_id: item.endpoint_id,
            status: item.status.into(),
            attempt_count: item.attempt_count,
            next_retry_at: item.next_retry_at,
            last_error: item.last_error,
            created_at: item.created_at,
            updated_at: item.updated_at,
        }
    }
}
