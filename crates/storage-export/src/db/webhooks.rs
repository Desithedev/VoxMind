//! Webhook endpoint CRUD and persistent transactional outbox state transitions.

use uuid::Uuid;

use crate::error::StorageError;
use crate::webhook::{
    validate_webhook_url, WebhookPayload, MAX_WEBHOOK_ATTEMPTS, WEBHOOK_BACKOFF_SECS,
};

use super::codec::webhook_status_to_str;
use super::models::{MeetingDetail, WebhookDeliveryStatus, WebhookEndpoint, WebhookOutboxItem};
use super::rows::{DueOutboxJoinedRow, WebhookEndpointRow, WebhookOutboxRow};
use super::MeetingRepository;

impl MeetingRepository {
    /// Creates or updates a [`WebhookEndpoint`], validating its `http`/`https` URL and `secret_ref`.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`StorageError::InvalidPath`] if `endpoint.id` is empty
    /// - [`StorageError::InvalidUrl`] if `endpoint.url` is not a valid `http`/`https` URL
    /// - [`StorageError::SecretStore`] if `endpoint.secret_ref` is empty
    /// - [`StorageError::Database`] on SQLite failure
    pub async fn upsert_webhook_endpoint(
        &self,
        endpoint: &WebhookEndpoint,
    ) -> Result<(), StorageError> {
        if endpoint.id.trim().is_empty() {
            return Err(StorageError::InvalidPath(
                "webhook endpoint id must not be empty".to_owned(),
            ));
        }
        validate_webhook_url(&endpoint.url)?;
        if endpoint.secret_ref.trim().is_empty() {
            return Err(StorageError::SecretStore(
                "webhook secret_ref must not be empty".to_owned(),
            ));
        }

        sqlx::query(
            "INSERT INTO webhook_endpoints (
                id, name, platform, url, secret_ref, enabled, auto_send_on_complete
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                platform = excluded.platform,
                url = excluded.url,
                secret_ref = excluded.secret_ref,
                enabled = excluded.enabled,
                auto_send_on_complete = excluded.auto_send_on_complete",
        )
        .bind(&endpoint.id)
        .bind(&endpoint.name)
        .bind(&endpoint.platform)
        .bind(&endpoint.url)
        .bind(&endpoint.secret_ref)
        .bind(i64::from(endpoint.enabled))
        .bind(i64::from(endpoint.auto_send_on_complete))
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Lists all configured [`WebhookEndpoint`] entries ordered by `name`, `id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if querying fails.
    pub async fn list_webhook_endpoints(&self) -> Result<Vec<WebhookEndpoint>, StorageError> {
        let rows: Vec<WebhookEndpointRow> = sqlx::query_as(
            "SELECT id, name, platform, url, secret_ref, enabled, auto_send_on_complete
             FROM webhook_endpoints
             ORDER BY name ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(WebhookEndpointRow::into_endpoint)
            .collect())
    }

    /// Deletes a configured [`WebhookEndpoint`] and any cascading outbox rows.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if deletion fails.
    pub async fn delete_webhook_endpoint(&self, endpoint_id: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM webhook_endpoints WHERE id = ?")
            .bind(endpoint_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Enqueues a serialized [`WebhookPayload`] into `webhook_outbox` for immediate dispatch.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Serialization`] if payload serialization fails, or
    /// [`StorageError::Database`] if the meeting/endpoint FK is missing or insertion fails.
    pub async fn enqueue_webhook(
        &self,
        meeting_id: &str,
        endpoint_id: &str,
        payload: &WebhookPayload,
        now_ms: i64,
    ) -> Result<String, StorageError> {
        let outbox_id = Uuid::new_v4().to_string();
        let payload_json = serde_json::to_string(payload)?;

        sqlx::query(
            "INSERT INTO webhook_outbox (
                id, meeting_id, endpoint_id, payload_json, status,
                attempt_count, next_retry_at, last_error, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'pending', 0, ?, NULL, ?, ?)",
        )
        .bind(&outbox_id)
        .bind(meeting_id)
        .bind(endpoint_id)
        .bind(payload_json)
        .bind(now_ms)
        .bind(now_ms)
        .bind(now_ms)
        .execute(&self.pool)
        .await?;

        Ok(outbox_id)
    }

    /// Enqueues webhook deliveries for every enabled endpoint with `auto_send_on_complete == true`.
    ///
    /// Returns the created `webhook_outbox` identifiers.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] or [`StorageError::Serialization`] if querying
    /// endpoints or inserting outbox entries fails.
    pub async fn enqueue_webhooks_for_completed_meeting(
        &self,
        detail: &MeetingDetail,
        now_ms: i64,
    ) -> Result<Vec<String>, StorageError> {
        let endpoints = self.list_webhook_endpoints().await?;
        let payload = WebhookPayload::from_detail(detail);
        let mut outbox_ids = Vec::new();
        for endpoint in endpoints {
            if endpoint.enabled && endpoint.auto_send_on_complete {
                let id = self
                    .enqueue_webhook(&detail.meeting.id, &endpoint.id, &payload, now_ms)
                    .await?;
                outbox_ids.push(id);
            }
        }
        Ok(outbox_ids)
    }

    /// Lists all [`WebhookOutboxItem`] rows queued for `meeting_id` ordered chronologically.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if querying or decoding fails.
    pub async fn list_outbox_for_meeting(
        &self,
        meeting_id: &str,
    ) -> Result<Vec<WebhookOutboxItem>, StorageError> {
        let rows: Vec<WebhookOutboxRow> = sqlx::query_as(
            "SELECT id, meeting_id, endpoint_id, payload_json, status,
                    attempt_count, next_retry_at, last_error, created_at, updated_at
             FROM webhook_outbox
             WHERE meeting_id = ?
             ORDER BY created_at ASC, id ASC",
        )
        .bind(meeting_id)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(WebhookOutboxRow::into_item).collect()
    }

    /// Records a failed webhook delivery attempt, applying exponential backoff
    /// `[5, 30, 120, 600, 3600]` seconds and transitioning to [`WebhookDeliveryStatus::Failed`]
    /// once `attempt_count` reaches `5`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `outbox_id` does not exist, or
    /// [`StorageError::Database`] on SQLite failure.
    pub async fn mark_outbox_retry(
        &self,
        outbox_id: &str,
        now_ms: i64,
        last_error: &str,
    ) -> Result<WebhookOutboxItem, StorageError> {
        let row: Option<WebhookOutboxRow> = sqlx::query_as(
            "SELECT id, meeting_id, endpoint_id, payload_json, status,
                    attempt_count, next_retry_at, last_error, created_at, updated_at
             FROM webhook_outbox
             WHERE id = ?",
        )
        .bind(outbox_id)
        .fetch_optional(&self.pool)
        .await?;

        let current = row
            .ok_or_else(|| StorageError::NotFound(format!("webhook outbox `{outbox_id}`")))?
            .into_item()?;

        let new_attempts = current.attempt_count.saturating_add(1);
        let backoff_idx = usize::try_from(new_attempts.saturating_sub(1))
            .unwrap_or(WEBHOOK_BACKOFF_SECS.len() - 1)
            .min(WEBHOOK_BACKOFF_SECS.len() - 1);
        let delay_secs = WEBHOOK_BACKOFF_SECS
            .get(backoff_idx)
            .copied()
            .unwrap_or(3600);
        let delay_ms = delay_secs.saturating_mul(1_000);
        let next_retry_at = now_ms.saturating_add(delay_ms);
        let new_status = if new_attempts >= MAX_WEBHOOK_ATTEMPTS {
            WebhookDeliveryStatus::Failed
        } else {
            WebhookDeliveryStatus::Pending
        };

        sqlx::query(
            "UPDATE webhook_outbox
             SET status = ?, attempt_count = ?, next_retry_at = ?, last_error = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(webhook_status_to_str(new_status))
        .bind(i64::from(new_attempts))
        .bind(next_retry_at)
        .bind(last_error)
        .bind(now_ms)
        .bind(outbox_id)
        .execute(&self.pool)
        .await?;

        Ok(WebhookOutboxItem {
            status: new_status,
            attempt_count: new_attempts,
            next_retry_at,
            last_error: Some(last_error.to_owned()),
            updated_at: now_ms,
            ..current
        })
    }

    pub(crate) async fn list_due_outbox_with_endpoints(
        &self,
        now_ms: i64,
    ) -> Result<Vec<(WebhookOutboxItem, WebhookEndpoint)>, StorageError> {
        let rows: Vec<DueOutboxJoinedRow> = sqlx::query_as(
            "SELECT
                o.id AS outbox_id,
                o.meeting_id,
                o.endpoint_id,
                o.payload_json,
                o.status AS outbox_status,
                o.attempt_count,
                o.next_retry_at,
                o.last_error,
                o.created_at,
                o.updated_at,
                e.name AS ep_name,
                e.platform AS ep_platform,
                e.url AS ep_url,
                e.secret_ref AS ep_secret_ref,
                e.enabled AS ep_enabled,
                e.auto_send_on_complete AS ep_auto_send_on_complete
             FROM webhook_outbox o
             JOIN webhook_endpoints e ON e.id = o.endpoint_id
             WHERE o.status = 'pending' AND o.next_retry_at <= ? AND e.enabled = 1
             ORDER BY o.next_retry_at ASC, o.created_at ASC, o.id ASC",
        )
        .bind(now_ms)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(DueOutboxJoinedRow::into_pair)
            .collect()
    }

    pub(crate) async fn mark_outbox_delivered(
        &self,
        outbox_id: &str,
        now_ms: i64,
    ) -> Result<WebhookOutboxItem, StorageError> {
        let row: Option<WebhookOutboxRow> = sqlx::query_as(
            "SELECT id, meeting_id, endpoint_id, payload_json, status,
                    attempt_count, next_retry_at, last_error, created_at, updated_at
             FROM webhook_outbox
             WHERE id = ?",
        )
        .bind(outbox_id)
        .fetch_optional(&self.pool)
        .await?;

        let current = row
            .ok_or_else(|| StorageError::NotFound(format!("webhook outbox `{outbox_id}`")))?
            .into_item()?;
        let new_attempts = current.attempt_count.saturating_add(1);

        sqlx::query(
            "UPDATE webhook_outbox
             SET status = 'delivered', attempt_count = ?, last_error = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(i64::from(new_attempts))
        .bind(now_ms)
        .bind(outbox_id)
        .execute(&self.pool)
        .await?;

        Ok(WebhookOutboxItem {
            status: WebhookDeliveryStatus::Delivered,
            attempt_count: new_attempts,
            last_error: None,
            updated_at: now_ms,
            ..current
        })
    }

    pub(crate) async fn reset_outbox_for_manual_retry(
        &self,
        outbox_id: &str,
        now_ms: i64,
    ) -> Result<(WebhookOutboxItem, WebhookEndpoint), StorageError> {
        let result = sqlx::query(
            "UPDATE webhook_outbox
             SET status = 'pending', attempt_count = 0, next_retry_at = ?, last_error = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(now_ms)
        .bind(now_ms)
        .bind(outbox_id)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound(format!(
                "webhook outbox `{outbox_id}`"
            )));
        }

        let row: Option<DueOutboxJoinedRow> = sqlx::query_as(
            "SELECT
                o.id AS outbox_id,
                o.meeting_id,
                o.endpoint_id,
                o.payload_json,
                o.status AS outbox_status,
                o.attempt_count,
                o.next_retry_at,
                o.last_error,
                o.created_at,
                o.updated_at,
                e.name AS ep_name,
                e.platform AS ep_platform,
                e.url AS ep_url,
                e.secret_ref AS ep_secret_ref,
                e.enabled AS ep_enabled,
                e.auto_send_on_complete AS ep_auto_send_on_complete
             FROM webhook_outbox o
             JOIN webhook_endpoints e ON e.id = o.endpoint_id
             WHERE o.id = ?",
        )
        .bind(outbox_id)
        .fetch_optional(&self.pool)
        .await?;

        row.ok_or_else(|| StorageError::NotFound(format!("webhook outbox `{outbox_id}`")))?
            .into_pair()
    }
}
