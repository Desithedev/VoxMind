//! HMAC-SHA256 webhook signing and backoff retry outbox dispatcher.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use core_types::{McpInvocationRecord, MeetingMetrics, SummaryDocument, TranscriptEvent};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::db::{MeetingDetail, MeetingRepository, WebhookEndpoint, WebhookOutboxItem};
use crate::error::StorageError;
use crate::secrets::{redact_secret, SecretStore};

/// Exponential backoff delays in seconds: 5s, 30s, 2m, 10m, 1h.
pub const WEBHOOK_BACKOFF_SECS: [i64; 5] = [5, 30, 120, 600, 3600];

/// Maximum delivery attempts before an outbox entry is marked [`crate::WebhookDeliveryStatus::Failed`].
pub const MAX_WEBHOOK_ATTEMPTS: u32 = 5;

/// HTTP header carrying the HMAC-SHA256 signature (`sha256=<hex>`).
pub const HEADER_SIGNATURE: &str = "X-CallAgent-Signature";

/// HTTP header identifying the webhook event type.
pub const HEADER_EVENT: &str = "X-CallAgent-Event";

/// HTTP header carrying the unique outbox delivery identifier.
pub const HEADER_DELIVERY: &str = "X-CallAgent-Delivery";

/// Event name emitted on completed meetings.
pub const EVENT_MEETING_COMPLETED: &str = "meeting.completed";

const HTTP_TIMEOUT_SECS: u64 = 15;
const MAX_ERROR_BODY_BYTES: usize = 512;

/// Unified JSON payload delivered to configured n8n, Zapier, CRM, or custom webhooks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebhookPayload {
    /// Event identifier (`"meeting.completed"`).
    pub event: String,
    /// Meeting unique identifier.
    pub meeting_id: String,
    /// Meeting title.
    pub title: String,
    /// Start timestamp in Unix epoch milliseconds.
    pub started_at: i64,
    /// End timestamp in Unix epoch milliseconds, if finalized.
    pub ended_at: Option<i64>,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Deterministic speaking metrics.
    pub metrics: Option<MeetingMetrics>,
    /// Three-part post-call summary document.
    pub summary: Option<SummaryDocument>,
    /// Audited MCP tool invocations executed during the call.
    pub mcp_invocations: Vec<McpInvocationRecord>,
    /// Chronological finalized transcript segments.
    pub transcript: Vec<TranscriptEvent>,
}

impl WebhookPayload {
    /// Builds a [`WebhookPayload`] from a loaded [`MeetingDetail`].
    #[must_use]
    pub fn from_detail(detail: &MeetingDetail) -> Self {
        let mut transcript = detail.transcript.clone();
        transcript.sort_by_key(|seg| (seg.start_ms, seg.segment_id));

        Self {
            event: EVENT_MEETING_COMPLETED.to_owned(),
            meeting_id: detail.meeting.id.clone(),
            title: detail.meeting.title.clone(),
            started_at: detail.meeting.started_at,
            ended_at: detail.meeting.ended_at,
            duration_ms: detail.meeting.duration_ms,
            metrics: detail.meeting.metrics.clone(),
            summary: detail.summary.clone(),
            mcp_invocations: detail.mcp_invocations.clone(),
            transcript,
        }
    }
}

/// Summary counters returned by [`WebhookDispatcher::dispatch_due_once`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DispatchSummary {
    /// Total due outbox items attempted during this pass.
    pub attempted: usize,
    /// Items acknowledged with HTTP 2xx.
    pub delivered: usize,
    /// Items rescheduled with exponential backoff.
    pub rescheduled: usize,
    /// Items marked permanently failed after exhausting max attempts.
    pub failed: usize,
}

/// Validates that a webhook endpoint URL uses `http` or `https`, contains a host,
/// and embeds no userinfo credentials (username or password).
///
/// # Errors
///
/// Returns [`StorageError::InvalidUrl`] if parsing fails, the scheme is unsupported,
/// the host is absent, or a username or password is embedded in the URL.
pub fn validate_webhook_url(raw_url: &str) -> Result<reqwest::Url, StorageError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidUrl(
            "webhook URL must not be empty".to_owned(),
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|err| StorageError::InvalidUrl(format!("invalid webhook URL: {err}")))?;

    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(StorageError::InvalidUrl(format!(
                "unsupported webhook URL scheme `{scheme}`"
            )));
        }
    }

    if !parsed.has_host() {
        return Err(StorageError::InvalidUrl(
            "webhook URL must include a host".to_owned(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(StorageError::InvalidUrl(
            "webhook URL must not embed credentials".to_owned(),
        ));
    }
    Ok(parsed)
}

/// Computes the `X-CallAgent-Signature` header value (`sha256=<64-char lowercase hex>`)
/// over raw `payload` bytes using `secret`.
///
/// # Errors
///
/// Returns [`StorageError::SecretStore`] if `secret` is empty or the MAC key cannot be initialized.
pub fn compute_hmac_signature(secret: &str, payload: &[u8]) -> Result<String, StorageError> {
    if secret.is_empty() {
        return Err(StorageError::SecretStore(
            "webhook signing secret must not be empty".to_owned(),
        ));
    }

    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| {
        StorageError::SecretStore("failed to initialize HMAC-SHA256 key".to_owned())
    })?;
    mac.update(payload);
    let digest = mac.finalize().into_bytes();

    let mut out = String::with_capacity(7 + digest.len() * 2);
    out.push_str("sha256=");
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

/// Dispatches due webhook outbox items with HMAC-SHA256 signatures and backoff tracking.
#[derive(Clone)]
pub struct WebhookDispatcher {
    repo: MeetingRepository,
    secrets: Arc<dyn SecretStore>,
    client: reqwest::Client,
}

impl std::fmt::Debug for WebhookDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookDispatcher")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl WebhookDispatcher {
    /// Creates a new [`WebhookDispatcher`] backed by `repo` and `secrets`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Http`] if the HTTP client cannot be constructed.
    pub fn new(
        repo: MeetingRepository,
        secrets: Arc<dyn SecretStore>,
    ) -> Result<Self, StorageError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
            .build()
            .map_err(|err| StorageError::Http(format!("failed to build HTTP client: {err}")))?;

        Ok(Self {
            repo,
            secrets,
            client,
        })
    }

    /// Dispatches all due `pending` outbox items (`next_retry_at <= now_ms`) for enabled endpoints.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if loading due items or updating delivery state fails.
    /// Individual HTTP/secret failures are captured in `webhook_outbox.last_error` (redacted)
    /// and scheduled according to [`WEBHOOK_BACKOFF_SECS`].
    pub async fn dispatch_due_once(&self, now_ms: i64) -> Result<DispatchSummary, StorageError> {
        let due_items = self.repo.list_due_outbox_with_endpoints(now_ms).await?;
        let mut summary = DispatchSummary::default();

        for (item, endpoint) in due_items {
            summary.attempted += 1;
            let updated = self.deliver_one(&item, &endpoint, now_ms).await?;
            match updated.status {
                crate::db::WebhookDeliveryStatus::Delivered => summary.delivered += 1,
                crate::db::WebhookDeliveryStatus::Pending => summary.rescheduled += 1,
                crate::db::WebhookDeliveryStatus::Failed => summary.failed += 1,
            }
        }

        Ok(summary)
    }

    /// Resets a manual/failed outbox item to `pending` (`attempt_count = 0`) and immediately
    /// attempts delivery.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `outbox_id` does not exist, or
    /// [`StorageError::Database`] if state updates fail.
    pub async fn retry_outbox_item(
        &self,
        outbox_id: &str,
        now_ms: i64,
    ) -> Result<WebhookOutboxItem, StorageError> {
        let (item, endpoint) = self
            .repo
            .reset_outbox_for_manual_retry(outbox_id, now_ms)
            .await?;
        if !endpoint.enabled {
            return self
                .repo
                .mark_outbox_retry(&item.id, now_ms, "webhook endpoint is disabled")
                .await;
        }
        self.deliver_one(&item, &endpoint, now_ms).await
    }

    async fn deliver_one(
        &self,
        item: &WebhookOutboxItem,
        endpoint: &WebhookEndpoint,
        now_ms: i64,
    ) -> Result<WebhookOutboxItem, StorageError> {
        let parsed_url = match validate_webhook_url(&endpoint.url) {
            Ok(url) => url,
            Err(err) => {
                return self
                    .repo
                    .mark_outbox_retry(&item.id, now_ms, &err.to_string())
                    .await;
            }
        };

        let secret = match self.secrets.get_secret(&endpoint.secret_ref) {
            Ok(Some(secret)) if !secret.is_empty() => secret,
            Ok(Some(_)) => {
                return self
                    .repo
                    .mark_outbox_retry(
                        &item.id,
                        now_ms,
                        "webhook secret in credential store is empty",
                    )
                    .await;
            }
            Ok(None) => {
                return self
                    .repo
                    .mark_outbox_retry(
                        &item.id,
                        now_ms,
                        &format!("missing webhook secret for ref `{}`", endpoint.secret_ref),
                    )
                    .await;
            }
            Err(err) => {
                return self
                    .repo
                    .mark_outbox_retry(&item.id, now_ms, &err.to_string())
                    .await;
            }
        };

        let signature = match compute_hmac_signature(&secret, item.payload_json.as_bytes()) {
            Ok(sig) => sig,
            Err(err) => {
                let redacted = redact_secret(&err.to_string(), &secret);
                return self
                    .repo
                    .mark_outbox_retry(&item.id, now_ms, &redacted)
                    .await;
            }
        };

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HEADER_EVENT,
            HeaderValue::from_static(EVENT_MEETING_COMPLETED),
        );

        let Ok(sig_val) = HeaderValue::from_str(&signature) else {
            return self
                .repo
                .mark_outbox_retry(&item.id, now_ms, "invalid HMAC signature header encoding")
                .await;
        };
        headers.insert(HEADER_SIGNATURE, sig_val);

        if let Ok(delivery_val) = HeaderValue::from_str(&item.id) {
            headers.insert(HEADER_DELIVERY, delivery_val);
        }

        let response = self
            .client
            .post(parsed_url)
            .headers(headers)
            .body(item.payload_json.clone())
            .send()
            .await;

        match response {
            Ok(resp) if resp.status().is_success() => {
                self.repo.mark_outbox_delivered(&item.id, now_ms).await
            }
            Ok(resp) => {
                let status = resp.status();
                let body_snippet = match resp.text().await {
                    Ok(body) => truncate_utf8(&body, MAX_ERROR_BODY_BYTES).to_owned(),
                    Err(_) => String::new(),
                };
                let raw_err = if body_snippet.is_empty() {
                    format!("HTTP status {status}")
                } else {
                    format!("HTTP status {status}: {body_snippet}")
                };
                let safe_err = redact_secret(&raw_err, &secret);
                self.repo
                    .mark_outbox_retry(&item.id, now_ms, &safe_err)
                    .await
            }
            Err(err) => {
                let safe_err = redact_secret(&format!("webhook request failed: {err}"), &secret);
                self.repo
                    .mark_outbox_retry(&item.id, now_ms, &safe_err)
                    .await
            }
        }
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_webhook_url_rejects_username_only_and_password_userinfo() {
        assert!(validate_webhook_url("https://hooks.example.com/meeting").is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:8080/hook").is_ok());

        for bad in [
            "https://secret_api_token@hooks.example.com/meeting",
            "https://user:pass@hooks.example.com/meeting",
            "http://token@localhost:9000/hook",
        ] {
            let err = validate_webhook_url(bad).unwrap_err();
            assert!(
                matches!(err, StorageError::InvalidUrl(_)),
                "expected InvalidUrl for {bad:?}, got {err:?}"
            );
        }
    }
}
