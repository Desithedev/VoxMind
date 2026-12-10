//! Public domain models persisted and returned by [`super::MeetingRepository`].

use core_types::{
    CoachingCard, LanguageMode, McpInvocationRecord, MeetingMetrics, SessionState, SttMode,
    SummaryDocument, TranscriptEvent,
};
use serde::{Deserialize, Serialize};

/// Input payload for creating a new meeting session record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMeeting {
    /// Unique meeting identifier.
    pub id: String,
    /// Human-readable meeting title.
    pub title: String,
    /// Session start timestamp in Unix epoch milliseconds.
    pub started_at: i64,
    /// Speech-to-text mode active for this session.
    pub stt_mode: SttMode,
    /// Language mode active for this session.
    pub language_mode: LanguageMode,
    /// Optional local stereo WAV recording file path.
    pub audio_path: Option<String>,
    /// Pre-call preparation notes and goals.
    pub pre_call_brief: String,
}

/// Stored metadata for a meeting session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingRecord {
    /// Unique meeting identifier.
    pub id: String,
    /// Meeting title.
    pub title: String,
    /// Start timestamp in Unix epoch milliseconds.
    pub started_at: i64,
    /// End timestamp in Unix epoch milliseconds, if finalized.
    pub ended_at: Option<i64>,
    /// Total session duration in milliseconds.
    pub duration_ms: u64,
    /// Lifecycle status of the meeting.
    pub status: SessionState,
    /// STT mode used during the session.
    pub stt_mode: SttMode,
    /// Language mode used during the session.
    pub language_mode: LanguageMode,
    /// Optional local WAV recording path.
    pub audio_path: Option<String>,
    /// Pre-call brief notes.
    pub pre_call_brief: String,
    /// Final or latest deterministic conversation metrics.
    pub metrics: Option<MeetingMetrics>,
}

/// Complete meeting snapshot including transcript, coaching insights, MCP records, and summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingDetail {
    /// Meeting header record.
    pub meeting: MeetingRecord,
    /// Chronological finalized transcript segments.
    pub transcript: Vec<TranscriptEvent>,
    /// Live coaching and manual AI cards generated during the call.
    pub live_insights: Vec<CoachingCard>,
    /// Audited MCP tool invocations executed or proposed during the call.
    pub mcp_invocations: Vec<McpInvocationRecord>,
    /// Three-part post-call summary document, if generated.
    pub summary: Option<SummaryDocument>,
    /// LLM model identifier that generated the summary, if available.
    pub summary_model_used: Option<String>,
    /// Summary update timestamp in Unix epoch milliseconds, if available.
    pub summary_updated_at: Option<i64>,
}

/// Search hit returned by FTS5 full-text search across meeting titles, transcripts, and summaries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingSearchHit {
    /// Matched meeting metadata.
    pub meeting: MeetingRecord,
    /// Highlighted FTS5 context snippet.
    pub snippet: String,
    /// BM25 relevance score (lower is better in SQLite FTS5).
    pub rank: f64,
}

/// Configured webhook delivery target (credentials are referenced via `secret_ref`, never stored raw).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookEndpoint {
    /// Unique endpoint identifier.
    pub id: String,
    /// User-friendly label (for example `"n8n Production"`).
    pub name: String,
    /// Target automation platform (`"n8n"`, `"zapier"`, `"crm"`, `"custom"`).
    pub platform: String,
    /// HTTP/HTTPS endpoint URL.
    pub url: String,
    /// Secret reference key in [`crate::SecretStore`] used for HMAC-SHA256 signing.
    pub secret_ref: String,
    /// Whether this endpoint is active.
    pub enabled: bool,
    /// Whether completed meetings are automatically queued to this endpoint.
    pub auto_send_on_complete: bool,
}

/// Delivery state of a queued webhook outbox job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDeliveryStatus {
    /// Waiting for initial delivery or scheduled backoff retry.
    Pending,
    /// Successfully acknowledged with HTTP 2xx by the remote endpoint.
    Delivered,
    /// Exhausted maximum retry attempts (`5`); requires manual retry.
    Failed,
}

/// Persistent webhook delivery item stored in `webhook_outbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookOutboxItem {
    /// Unique outbox delivery identifier.
    pub id: String,
    /// Associated meeting identifier.
    pub meeting_id: String,
    /// Target [`WebhookEndpoint`] identifier.
    pub endpoint_id: String,
    /// JSON-serialized [`crate::WebhookPayload`].
    pub payload_json: String,
    /// Current delivery state.
    pub status: WebhookDeliveryStatus,
    /// Number of delivery attempts executed so far.
    pub attempt_count: u32,
    /// Next eligible attempt timestamp in Unix epoch milliseconds.
    pub next_retry_at: i64,
    /// Redacted error description from the most recent failed attempt, if any.
    pub last_error: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}
