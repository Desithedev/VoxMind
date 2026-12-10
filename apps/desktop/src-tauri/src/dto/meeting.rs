//! Meeting record, detail, FTS5 search hit, and Markdown export IPC DTOs.

use core_types::{
    CoachingCard, LanguageMode, McpInvocationRecord, MeetingMetrics, SessionState, SttMode,
    SummaryDocument, TranscriptEvent,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use storage_export::{MeetingDetail, MeetingRecord, MeetingSearchHit, WebhookOutboxItem};

use super::webhook::WebhookOutboxDto;

/// Meeting metadata record exposed over IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingRecordDto {
    /// Unique meeting identifier.
    pub id: String,
    /// Meeting title.
    pub title: String,
    /// Start timestamp in Unix epoch milliseconds.
    pub started_at: i64,
    /// End timestamp in Unix epoch milliseconds, if finalized.
    pub ended_at: Option<i64>,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Current lifecycle state.
    pub status: SessionState,
    /// STT mode used for this meeting.
    pub stt_mode: SttMode,
    /// Spoken language mode used for this meeting.
    pub language_mode: LanguageMode,
    /// Optional recorded stereo WAV file path.
    pub audio_path: Option<String>,
    /// Pre-call preparation notes.
    pub pre_call_brief: String,
    /// Deterministic conversation metrics.
    pub metrics: Option<MeetingMetrics>,
}

impl From<MeetingRecord> for MeetingRecordDto {
    fn from(record: MeetingRecord) -> Self {
        Self {
            id: record.id,
            title: record.title,
            started_at: record.started_at,
            ended_at: record.ended_at,
            duration_ms: record.duration_ms,
            status: record.status,
            stt_mode: record.stt_mode,
            language_mode: record.language_mode,
            audio_path: record.audio_path,
            pre_call_brief: record.pre_call_brief,
            metrics: record.metrics,
        }
    }
}

/// Complete post-call or historical meeting snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingDetailDto {
    /// Meeting header record.
    pub meeting: MeetingRecordDto,
    /// Chronological finalized transcript segments.
    pub transcript: Vec<TranscriptEvent>,
    /// Live coaching and Ask AI cards recorded during the session.
    pub live_insights: Vec<CoachingCard>,
    /// Audited MCP invocations executed or proposed during the session.
    pub mcp_invocations: Vec<McpInvocationRecord>,
    /// Three-part post-call summary document, if generated.
    pub summary: Option<SummaryDocument>,
    /// Model identifier used to generate the summary, if available.
    pub summary_model_used: Option<String>,
    /// Summary update timestamp in Unix epoch milliseconds.
    pub summary_updated_at: Option<i64>,
    /// Webhook outbox deliveries associated with this meeting.
    pub outbox_items: Vec<WebhookOutboxDto>,
}

impl MeetingDetailDto {
    /// Converts a [`storage_export::MeetingDetail`] and outbox list into [`MeetingDetailDto`].
    #[must_use]
    pub fn from_storage(detail: MeetingDetail, outbox: Vec<WebhookOutboxItem>) -> Self {
        Self {
            meeting: detail.meeting.into(),
            transcript: detail.transcript,
            live_insights: detail.live_insights,
            mcp_invocations: detail.mcp_invocations,
            summary: detail.summary,
            summary_model_used: detail.summary_model_used,
            summary_updated_at: detail.summary_updated_at,
            outbox_items: outbox.into_iter().map(Into::into).collect(),
        }
    }
}

/// FTS5 search hit returned by `search_meetings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingSearchHitDto {
    /// Matched meeting header record.
    pub meeting: MeetingRecordDto,
    /// Highlighted snippet matching the search query.
    pub snippet: String,
    /// SQLite BM25 relevance rank.
    pub rank: f64,
}

impl From<MeetingSearchHit> for MeetingSearchHitDto {
    fn from(hit: MeetingSearchHit) -> Self {
        Self {
            meeting: hit.meeting.into(),
            snippet: hit.snippet,
            rank: hit.rank,
        }
    }
}

/// Result returned after exporting a meeting to Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ExportMarkdownResultDto {
    /// Canonical filesystem path of the exported `.md` file.
    pub path: String,
    /// Rendered Markdown contents written to disk.
    pub markdown: String,
}
