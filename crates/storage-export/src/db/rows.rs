//! Internal `sqlx::FromRow` row structs and domain mappers for [`super::MeetingRepository`].

use core_types::{CoachingCard, McpInvocationRecord, TranscriptEvent};
use sqlx::FromRow;

use crate::error::StorageError;

use super::codec::{
    i64_to_u32, i64_to_u64, parse_coaching_kind, parse_language_mode, parse_mcp_origin,
    parse_mcp_status, parse_session_state, parse_speaker_channel, parse_stt_mode,
    parse_webhook_status,
};
use super::models::{MeetingRecord, MeetingSearchHit, WebhookEndpoint, WebhookOutboxItem};

#[derive(Debug, FromRow)]
pub(super) struct MeetingRow {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) started_at: i64,
    pub(super) ended_at: Option<i64>,
    pub(super) duration_ms: i64,
    pub(super) status: String,
    pub(super) stt_mode: String,
    pub(super) language_mode: String,
    pub(super) audio_path: Option<String>,
    pub(super) pre_call_brief: String,
    pub(super) metrics_json: Option<String>,
}

#[derive(Debug, FromRow)]
pub(super) struct SearchHitRow {
    id: String,
    title: String,
    started_at: i64,
    ended_at: Option<i64>,
    duration_ms: i64,
    status: String,
    stt_mode: String,
    language_mode: String,
    audio_path: Option<String>,
    pre_call_brief: String,
    metrics_json: Option<String>,
    snippet: String,
    rank: f64,
}

#[derive(Debug, FromRow)]
pub(super) struct TranscriptRow {
    meeting_id: String,
    segment_id: i64,
    channel: String,
    text: String,
    start_ms: i64,
    end_ms: i64,
    language: String,
    engine: String,
}

#[derive(Debug, FromRow)]
pub(super) struct LiveInsightRow {
    id: String,
    kind: String,
    title: String,
    content: String,
    triggered_by_segment_id: Option<i64>,
    source_mcp_invocation_ids_json: String,
    created_at: i64,
}

#[derive(Debug, FromRow)]
pub(super) struct McpInvocationRow {
    id: String,
    origin: String,
    parent_ask_id: Option<String>,
    server_id: String,
    tool_name: String,
    arguments_json: String,
    status: String,
    result_summary: Option<String>,
    raw_result_json: Option<String>,
    duration_ms: i64,
    created_at: i64,
}

#[derive(Debug, FromRow)]
pub(super) struct MeetingSummaryRow {
    pub(super) narrative_overview: String,
    pub(super) key_points_json: String,
    pub(super) action_items_json: String,
    pub(super) model_used: String,
    pub(super) updated_at: i64,
}

#[derive(Debug, FromRow)]
pub(super) struct WebhookEndpointRow {
    id: String,
    name: String,
    platform: String,
    url: String,
    secret_ref: String,
    enabled: i64,
    auto_send_on_complete: i64,
}

#[derive(Debug, FromRow)]
pub(super) struct WebhookOutboxRow {
    id: String,
    meeting_id: String,
    endpoint_id: String,
    payload_json: String,
    status: String,
    attempt_count: i64,
    next_retry_at: i64,
    last_error: Option<String>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Debug, FromRow)]
pub(super) struct DueOutboxJoinedRow {
    outbox_id: String,
    meeting_id: String,
    endpoint_id: String,
    payload_json: String,
    outbox_status: String,
    attempt_count: i64,
    next_retry_at: i64,
    last_error: Option<String>,
    created_at: i64,
    updated_at: i64,
    ep_name: String,
    ep_platform: String,
    ep_url: String,
    ep_secret_ref: String,
    ep_enabled: i64,
    ep_auto_send_on_complete: i64,
}

impl MeetingRow {
    pub(super) fn into_record(self) -> Result<MeetingRecord, StorageError> {
        let metrics = self
            .metrics_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        Ok(MeetingRecord {
            id: self.id,
            title: self.title,
            started_at: self.started_at,
            ended_at: self.ended_at,
            duration_ms: i64_to_u64(self.duration_ms, "duration_ms")?,
            status: parse_session_state(&self.status)?,
            stt_mode: parse_stt_mode(&self.stt_mode)?,
            language_mode: parse_language_mode(&self.language_mode)?,
            audio_path: self.audio_path,
            pre_call_brief: self.pre_call_brief,
            metrics,
        })
    }
}

impl SearchHitRow {
    pub(super) fn into_hit(self) -> Result<MeetingSearchHit, StorageError> {
        let meeting = MeetingRow {
            id: self.id,
            title: self.title,
            started_at: self.started_at,
            ended_at: self.ended_at,
            duration_ms: self.duration_ms,
            status: self.status,
            stt_mode: self.stt_mode,
            language_mode: self.language_mode,
            audio_path: self.audio_path,
            pre_call_brief: self.pre_call_brief,
            metrics_json: self.metrics_json,
        }
        .into_record()?;

        Ok(MeetingSearchHit {
            meeting,
            snippet: self.snippet,
            rank: self.rank,
        })
    }
}

impl TranscriptRow {
    pub(super) fn into_event(self) -> Result<TranscriptEvent, StorageError> {
        Ok(TranscriptEvent {
            session_id: self.meeting_id,
            segment_id: i64_to_u64(self.segment_id, "segment_id")?,
            channel: parse_speaker_channel(&self.channel)?,
            text: self.text,
            is_final: true,
            start_ms: i64_to_u64(self.start_ms, "start_ms")?,
            end_ms: i64_to_u64(self.end_ms, "end_ms")?,
            language: self.language,
            engine: self.engine,
        })
    }
}

impl LiveInsightRow {
    pub(super) fn into_card(self) -> Result<CoachingCard, StorageError> {
        let source_mcp_invocation_ids: Vec<String> =
            serde_json::from_str(&self.source_mcp_invocation_ids_json)?;
        let triggered_by_segment_id = self
            .triggered_by_segment_id
            .map(|id| i64_to_u64(id, "triggered_by_segment_id"))
            .transpose()?;
        Ok(CoachingCard {
            id: self.id,
            kind: parse_coaching_kind(&self.kind)?,
            title: self.title,
            content: self.content,
            source_mcp_invocation_ids,
            created_at_ms: i64_to_u64(self.created_at, "created_at")?,
            triggered_by_segment_id,
        })
    }
}

impl McpInvocationRow {
    pub(super) fn into_record(self) -> Result<McpInvocationRecord, StorageError> {
        Ok(McpInvocationRecord {
            id: self.id,
            origin: parse_mcp_origin(&self.origin)?,
            parent_ask_id: self.parent_ask_id,
            server_id: self.server_id,
            tool_name: self.tool_name,
            arguments_json: self.arguments_json,
            status: parse_mcp_status(&self.status)?,
            result_summary: self.result_summary,
            raw_result_json: self.raw_result_json,
            duration_ms: i64_to_u64(self.duration_ms, "duration_ms")?,
            created_at_ms: i64_to_u64(self.created_at, "created_at")?,
        })
    }
}

impl WebhookEndpointRow {
    pub(super) fn into_endpoint(self) -> WebhookEndpoint {
        WebhookEndpoint {
            id: self.id,
            name: self.name,
            platform: self.platform,
            url: self.url,
            secret_ref: self.secret_ref,
            enabled: self.enabled != 0,
            auto_send_on_complete: self.auto_send_on_complete != 0,
        }
    }
}

impl WebhookOutboxRow {
    pub(super) fn into_item(self) -> Result<WebhookOutboxItem, StorageError> {
        Ok(WebhookOutboxItem {
            id: self.id,
            meeting_id: self.meeting_id,
            endpoint_id: self.endpoint_id,
            payload_json: self.payload_json,
            status: parse_webhook_status(&self.status)?,
            attempt_count: i64_to_u32(self.attempt_count, "attempt_count")?,
            next_retry_at: self.next_retry_at,
            last_error: self.last_error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

impl DueOutboxJoinedRow {
    pub(super) fn into_pair(self) -> Result<(WebhookOutboxItem, WebhookEndpoint), StorageError> {
        let item = WebhookOutboxRow {
            id: self.outbox_id,
            meeting_id: self.meeting_id,
            endpoint_id: self.endpoint_id,
            payload_json: self.payload_json,
            status: self.outbox_status,
            attempt_count: self.attempt_count,
            next_retry_at: self.next_retry_at,
            last_error: self.last_error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
        .into_item()?;

        let endpoint = WebhookEndpointRow {
            id: item.endpoint_id.clone(),
            name: self.ep_name,
            platform: self.ep_platform,
            url: self.ep_url,
            secret_ref: self.ep_secret_ref,
            enabled: self.ep_enabled,
            auto_send_on_complete: self.ep_auto_send_on_complete,
        }
        .into_endpoint();

        Ok((item, endpoint))
    }
}
