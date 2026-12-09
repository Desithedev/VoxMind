//! SQLite WAL/FTS5 repository for meetings, transcripts, insights, MCP invocations, summaries, and webhook outbox.

use std::path::Path;
use std::time::Duration;

use core_types::{
    ActionItem, CoachingCard, CoachingCardKind, KeyPointItem, LanguageMode, McpInvocationOrigin,
    McpInvocationRecord, McpInvocationStatus, MeetingMetrics, SessionState, SpeakerChannel,
    SttMode, SummaryDocument, TranscriptEvent,
};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

use crate::error::StorageError;
use crate::webhook::{
    validate_webhook_url, WebhookPayload, MAX_WEBHOOK_ATTEMPTS, WEBHOOK_BACKOFF_SECS,
};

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
    /// JSON-serialized [`WebhookPayload`].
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

#[derive(Debug, FromRow)]
struct MeetingRow {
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
}

#[derive(Debug, FromRow)]
struct SearchHitRow {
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
struct TranscriptRow {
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
struct LiveInsightRow {
    id: String,
    kind: String,
    title: String,
    content: String,
    triggered_by_segment_id: Option<i64>,
    source_mcp_invocation_ids_json: String,
    created_at: i64,
}

#[derive(Debug, FromRow)]
struct McpInvocationRow {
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
struct MeetingSummaryRow {
    narrative_overview: String,
    key_points_json: String,
    action_items_json: String,
    model_used: String,
    updated_at: i64,
}

#[derive(Debug, FromRow)]
struct WebhookEndpointRow {
    id: String,
    name: String,
    platform: String,
    url: String,
    secret_ref: String,
    enabled: i64,
    auto_send_on_complete: i64,
}

#[derive(Debug, FromRow)]
struct WebhookOutboxRow {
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
struct DueOutboxJoinedRow {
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

/// Async SQLite repository managing meeting records, FTS5 search, crash recovery, and webhook outbox state.
#[derive(Debug, Clone)]
pub struct MeetingRepository {
    pool: SqlitePool,
}

impl MeetingRepository {
    /// Opens or creates a SQLite database at `db_path`, applies WAL/NORMAL/FK pragmas,
    /// and executes embedded migrations.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`StorageError::InvalidPath`] if `db_path` is empty
    /// - [`StorageError::Io`] if the parent directory cannot be created
    /// - [`StorageError::Database`] if connecting fails
    /// - [`StorageError::Migration`] if embedded SQL migrations fail
    pub async fn connect(db_path: &Path) -> Result<Self, StorageError> {
        if db_path.as_os_str().is_empty() {
            return Err(StorageError::InvalidPath(
                "database path must not be empty".to_owned(),
            ));
        }
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Creates an isolated in-memory SQLite database with migrations applied (intended for tests).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] or [`StorageError::Migration`] if setup fails.
    pub async fn connect_in_memory() -> Result<Self, StorageError> {
        let options = SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options)
            .await?;

        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Returns a reference to the underlying [`SqlitePool`].
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Creates a new meeting row with initial status [`SessionState::Recording`].
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidPath`] if `input.id` is empty, or [`StorageError::Database`]
    /// if insertion fails (for example duplicate primary key).
    pub async fn create_meeting(&self, input: NewMeeting) -> Result<MeetingRecord, StorageError> {
        if input.id.trim().is_empty() {
            return Err(StorageError::InvalidPath(
                "meeting id must not be empty".to_owned(),
            ));
        }

        let status = SessionState::Recording;
        sqlx::query(
            "INSERT INTO meetings (
                id, title, started_at, ended_at, duration_ms,
                status, stt_mode, language_mode, audio_path, pre_call_brief, metrics_json
            ) VALUES (?, ?, ?, NULL, 0, ?, ?, ?, ?, ?, NULL)",
        )
        .bind(&input.id)
        .bind(&input.title)
        .bind(input.started_at)
        .bind(session_state_to_str(status))
        .bind(stt_mode_to_str(input.stt_mode))
        .bind(language_mode_to_str(input.language_mode))
        .bind(&input.audio_path)
        .bind(&input.pre_call_brief)
        .execute(&self.pool)
        .await?;

        Ok(MeetingRecord {
            id: input.id,
            title: input.title,
            started_at: input.started_at,
            ended_at: None,
            duration_ms: 0,
            status,
            stt_mode: input.stt_mode,
            language_mode: input.language_mode,
            audio_path: input.audio_path,
            pre_call_brief: input.pre_call_brief,
            metrics: None,
        })
    }

    /// Persists a finalized [`TranscriptEvent`] (`is_final == true`).
    ///
    /// Interim hypotheses (`is_final == false`) are ignored without error.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] on FK violation, integer overflow, or SQLite failure.
    pub async fn append_final_segment(
        &self,
        segment: &TranscriptEvent,
    ) -> Result<(), StorageError> {
        if !segment.is_final {
            return Ok(());
        }

        let segment_id = u64_to_i64(segment.segment_id, "segment_id")?;
        let start_ms = u64_to_i64(segment.start_ms, "start_ms")?;
        let end_ms = u64_to_i64(segment.end_ms, "end_ms")?;
        let created_at = chrono::Utc::now().timestamp_millis();

        sqlx::query(
            "INSERT INTO transcript_segments (
                meeting_id, segment_id, channel, text, start_ms, end_ms, language, engine, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&segment.session_id)
        .bind(segment_id)
        .bind(speaker_channel_to_str(segment.channel))
        .bind(&segment.text)
        .bind(start_ms)
        .bind(end_ms)
        .bind(&segment.language)
        .bind(&segment.engine)
        .bind(created_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Persists or updates a [`CoachingCard`] linked to `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Serialization`] if `source_mcp_invocation_ids` fails to serialize,
    /// or [`StorageError::Database`] if insertion fails.
    pub async fn save_live_insight(
        &self,
        meeting_id: &str,
        card: &CoachingCard,
    ) -> Result<(), StorageError> {
        let triggered_by = card
            .triggered_by_segment_id
            .map(|id| u64_to_i64(id, "triggered_by_segment_id"))
            .transpose()?;
        let source_ids_json = serde_json::to_string(&card.source_mcp_invocation_ids)?;
        let created_at = u64_to_i64(card.created_at_ms, "created_at_ms")?;

        sqlx::query(
            "INSERT INTO live_insights (
                id, meeting_id, kind, title, content,
                triggered_by_segment_id, source_mcp_invocation_ids_json, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                title = excluded.title,
                content = excluded.content,
                triggered_by_segment_id = excluded.triggered_by_segment_id,
                source_mcp_invocation_ids_json = excluded.source_mcp_invocation_ids_json",
        )
        .bind(&card.id)
        .bind(meeting_id)
        .bind(coaching_kind_to_str(card.kind))
        .bind(&card.title)
        .bind(&card.content)
        .bind(triggered_by)
        .bind(source_ids_json)
        .bind(created_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Persists or updates an [`McpInvocationRecord`] linked to `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] on FK violation, integer overflow, or SQLite failure.
    pub async fn save_mcp_invocation(
        &self,
        meeting_id: &str,
        record: &McpInvocationRecord,
    ) -> Result<(), StorageError> {
        let duration_ms = u64_to_i64(record.duration_ms, "duration_ms")?;
        let created_at = u64_to_i64(record.created_at_ms, "created_at_ms")?;

        sqlx::query(
            "INSERT INTO mcp_invocations (
                id, meeting_id, origin, parent_ask_id, server_id, tool_name,
                arguments_json, status, result_summary, raw_result_json, duration_ms, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                result_summary = excluded.result_summary,
                raw_result_json = excluded.raw_result_json,
                duration_ms = excluded.duration_ms",
        )
        .bind(&record.id)
        .bind(meeting_id)
        .bind(mcp_origin_to_str(record.origin))
        .bind(&record.parent_ask_id)
        .bind(&record.server_id)
        .bind(&record.tool_name)
        .bind(&record.arguments_json)
        .bind(mcp_status_to_str(record.status))
        .bind(&record.result_summary)
        .bind(&record.raw_result_json)
        .bind(duration_ms)
        .bind(created_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Updates a meeting's lifecycle status without altering timestamps or metrics.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `meeting_id` does not exist, or
    /// [`StorageError::Database`] on SQLite failure.
    pub async fn update_meeting_status(
        &self,
        meeting_id: &str,
        status: SessionState,
    ) -> Result<(), StorageError> {
        let result = sqlx::query("UPDATE meetings SET status = ? WHERE id = ?")
            .bind(session_state_to_str(status))
            .bind(meeting_id)
            .execute(&self.pool)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound(format!("meeting `{meeting_id}`")));
        }
        Ok(())
    }

    /// Finalizes a meeting's status, end timestamp, duration, and deterministic metrics.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `meeting_id` does not exist,
    /// [`StorageError::Serialization`] if metrics serialization fails, or
    /// [`StorageError::Database`] on SQLite failure.
    pub async fn finalize_meeting(
        &self,
        meeting_id: &str,
        status: SessionState,
        ended_at: i64,
        duration_ms: u64,
        metrics: Option<&MeetingMetrics>,
    ) -> Result<(), StorageError> {
        let duration_i64 = u64_to_i64(duration_ms, "duration_ms")?;
        let metrics_json = metrics.map(serde_json::to_string).transpose()?;

        let result = sqlx::query(
            "UPDATE meetings
             SET status = ?, ended_at = ?, duration_ms = ?, metrics_json = ?
             WHERE id = ?",
        )
        .bind(session_state_to_str(status))
        .bind(ended_at)
        .bind(duration_i64)
        .bind(metrics_json)
        .bind(meeting_id)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound(format!("meeting `{meeting_id}`")));
        }
        Ok(())
    }

    /// Saves or updates the three-part [`SummaryDocument`] for `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Serialization`] on JSON errors or [`StorageError::Database`]
    /// on FK/SQLite failure.
    pub async fn save_summary(
        &self,
        meeting_id: &str,
        summary: &SummaryDocument,
        model_used: &str,
        updated_at: i64,
    ) -> Result<(), StorageError> {
        let key_points_json = serde_json::to_string(&summary.key_points)?;
        let action_items_json = serde_json::to_string(&summary.action_items)?;

        sqlx::query(
            "INSERT INTO meeting_summaries (
                meeting_id, narrative_overview, key_points_json, action_items_json, model_used, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(meeting_id) DO UPDATE SET
                narrative_overview = excluded.narrative_overview,
                key_points_json = excluded.key_points_json,
                action_items_json = excluded.action_items_json,
                model_used = excluded.model_used,
                updated_at = excluded.updated_at",
        )
        .bind(meeting_id)
        .bind(&summary.narrative_overview)
        .bind(key_points_json)
        .bind(action_items_json)
        .bind(model_used)
        .bind(updated_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Lists meeting summaries ordered newest-first (`started_at DESC`).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if querying or row decoding fails.
    pub async fn list_meetings(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<MeetingRecord>, StorageError> {
        let rows: Vec<MeetingRow> = sqlx::query_as(
            "SELECT id, title, started_at, ended_at, duration_ms,
                    status, stt_mode, language_mode, audio_path, pre_call_brief, metrics_json
             FROM meetings
             ORDER BY started_at DESC, id DESC
             LIMIT ? OFFSET ?",
        )
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(MeetingRow::into_record).collect()
    }

    /// Loads the complete [`MeetingDetail`] for `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `meeting_id` does not exist, or
    /// [`StorageError::Database`] / [`StorageError::Serialization`] if stored records cannot be decoded.
    pub async fn get_meeting_detail(
        &self,
        meeting_id: &str,
    ) -> Result<MeetingDetail, StorageError> {
        let meeting_row: Option<MeetingRow> = sqlx::query_as(
            "SELECT id, title, started_at, ended_at, duration_ms,
                    status, stt_mode, language_mode, audio_path, pre_call_brief, metrics_json
             FROM meetings
             WHERE id = ?",
        )
        .bind(meeting_id)
        .fetch_optional(&self.pool)
        .await?;

        let meeting = meeting_row
            .ok_or_else(|| StorageError::NotFound(format!("meeting `{meeting_id}`")))?
            .into_record()?;

        let seg_rows: Vec<TranscriptRow> = sqlx::query_as(
            "SELECT meeting_id, segment_id, channel, text, start_ms, end_ms, language, engine
             FROM transcript_segments
             WHERE meeting_id = ?
             ORDER BY start_ms ASC, segment_id ASC, id ASC",
        )
        .bind(meeting_id)
        .fetch_all(&self.pool)
        .await?;

        let transcript = seg_rows
            .into_iter()
            .map(TranscriptRow::into_event)
            .collect::<Result<Vec<_>, _>>()?;

        let insight_rows: Vec<LiveInsightRow> = sqlx::query_as(
            "SELECT id, kind, title, content, triggered_by_segment_id,
                    source_mcp_invocation_ids_json, created_at
             FROM live_insights
             WHERE meeting_id = ?
             ORDER BY created_at ASC, id ASC",
        )
        .bind(meeting_id)
        .fetch_all(&self.pool)
        .await?;

        let live_insights = insight_rows
            .into_iter()
            .map(LiveInsightRow::into_card)
            .collect::<Result<Vec<_>, _>>()?;

        let mcp_rows: Vec<McpInvocationRow> = sqlx::query_as(
            "SELECT id, origin, parent_ask_id, server_id, tool_name, arguments_json,
                    status, result_summary, raw_result_json, duration_ms, created_at
             FROM mcp_invocations
             WHERE meeting_id = ?
             ORDER BY created_at ASC, id ASC",
        )
        .bind(meeting_id)
        .fetch_all(&self.pool)
        .await?;

        let mcp_invocations = mcp_rows
            .into_iter()
            .map(McpInvocationRow::into_record)
            .collect::<Result<Vec<_>, _>>()?;

        let summary_row: Option<MeetingSummaryRow> = sqlx::query_as(
            "SELECT narrative_overview, key_points_json, action_items_json, model_used, updated_at
             FROM meeting_summaries
             WHERE meeting_id = ?",
        )
        .bind(meeting_id)
        .fetch_optional(&self.pool)
        .await?;

        let (summary, summary_model_used, summary_updated_at) = match summary_row {
            Some(row) => {
                let key_points: Vec<KeyPointItem> = serde_json::from_str(&row.key_points_json)?;
                let action_items: Vec<ActionItem> = serde_json::from_str(&row.action_items_json)?;
                (
                    Some(SummaryDocument {
                        narrative_overview: row.narrative_overview,
                        key_points,
                        action_items,
                    }),
                    Some(row.model_used),
                    Some(row.updated_at),
                )
            }
            None => (None, None, None),
        };

        Ok(MeetingDetail {
            meeting,
            transcript,
            live_insights,
            mcp_invocations,
            summary,
            summary_model_used,
            summary_updated_at,
        })
    }

    /// Executes sanitized FTS5 full-text search across meeting titles, transcripts, and summaries.
    ///
    /// Empty queries or queries consisting solely of operators/punctuation return `Ok(Vec::new())`.
    /// All FTS5 operators (`"`, `*`, `NEAR`, `OR`, `AND`, `NOT`, `-`, `:`, `^`) are neutralized
    /// by quoting individual alphanumeric-bearing tokens.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if SQLite query execution or row decoding fails.
    pub async fn search_meetings_fts(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MeetingSearchHit>, StorageError> {
        let Some(sanitized) = sanitize_fts5_query(query) else {
            return Ok(Vec::new());
        };

        let rows: Vec<SearchHitRow> = sqlx::query_as(
            "SELECT
                m.id,
                m.title,
                m.started_at,
                m.ended_at,
                m.duration_ms,
                m.status,
                m.stt_mode,
                m.language_mode,
                m.audio_path,
                m.pre_call_brief,
                m.metrics_json,
                snippet(meetings_fts, -1, '[', ']', '...', 16) AS snippet,
                bm25(meetings_fts, 0.0, 2.0, 1.0, 1.5) AS rank
             FROM meetings_fts
             JOIN meetings m ON m.id = meetings_fts.meeting_id
             WHERE meetings_fts MATCH ?
             ORDER BY rank ASC, m.started_at DESC
             LIMIT ?",
        )
        .bind(sanitized)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(SearchHitRow::into_hit).collect()
    }

    /// Marks any stale `'recording'` meetings left behind after an unexpected shutdown as
    /// [`SessionState::Recovered`] and returns the recovered records.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if the transaction or query fails.
    pub async fn recover_crashed_meetings(&self) -> Result<Vec<MeetingRecord>, StorageError> {
        let mut tx = self.pool.begin().await?;

        let rows: Vec<MeetingRow> = sqlx::query_as(
            "SELECT id, title, started_at, ended_at, duration_ms,
                    status, stt_mode, language_mode, audio_path, pre_call_brief, metrics_json
             FROM meetings
             WHERE status = 'recording'
             ORDER BY started_at DESC, id DESC",
        )
        .fetch_all(&mut *tx)
        .await?;

        if rows.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        sqlx::query("UPDATE meetings SET status = 'recovered' WHERE status = 'recording'")
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        rows.into_iter()
            .map(|mut row| {
                row.status = session_state_to_str(SessionState::Recovered).to_owned();
                row.into_record()
            })
            .collect()
    }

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

/// Sanitizes an arbitrary user search string into a safe SQLite FTS5 `MATCH` expression.
///
/// Splits whitespace-delimited tokens, discards tokens without alphanumeric characters
/// (such as lone `*`, `-`, `"`, or `()`), escapes internal `"` as `""`, and wraps each
/// token in double quotes so FTS5 treats operators like `NEAR`, `OR`, `AND`, `NOT`, `*`,
/// and `-` as literal search terms.
#[must_use]
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let cleaned = raw.replace('\0', " ");
    let mut quoted_tokens = Vec::new();
    for token in cleaned.split_whitespace() {
        if !token.chars().any(char::is_alphanumeric) {
            continue;
        }
        let escaped = token.replace('"', "\"\"");
        let mut wrapped = String::with_capacity(escaped.len() + 2);
        wrapped.push('"');
        wrapped.push_str(&escaped);
        wrapped.push('"');
        quoted_tokens.push(wrapped);
    }

    if quoted_tokens.is_empty() {
        None
    } else {
        Some(quoted_tokens.join(" "))
    }
}

impl MeetingRow {
    fn into_record(self) -> Result<MeetingRecord, StorageError> {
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
    fn into_hit(self) -> Result<MeetingSearchHit, StorageError> {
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
    fn into_event(self) -> Result<TranscriptEvent, StorageError> {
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
    fn into_card(self) -> Result<CoachingCard, StorageError> {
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
    fn into_record(self) -> Result<McpInvocationRecord, StorageError> {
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
    fn into_endpoint(self) -> WebhookEndpoint {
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
    fn into_item(self) -> Result<WebhookOutboxItem, StorageError> {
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
    fn into_pair(self) -> Result<(WebhookOutboxItem, WebhookEndpoint), StorageError> {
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

fn u64_to_i64(val: u64, field: &str) -> Result<i64, StorageError> {
    i64::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("integer overflow converting {field}={val} to i64").into(),
        ))
    })
}

fn i64_to_u64(val: i64, field: &str) -> Result<u64, StorageError> {
    u64::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("negative integer {val} in column {field}").into(),
        ))
    })
}

fn i64_to_u32(val: i64, field: &str) -> Result<u32, StorageError> {
    u32::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("invalid u32 value {val} in column {field}").into(),
        ))
    })
}

fn decode_enum_err(kind: &str, value: &str) -> StorageError {
    StorageError::Database(sqlx::Error::Decode(
        format!("unknown {kind} enum value `{value}`").into(),
    ))
}

fn session_state_to_str(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "idle",
        SessionState::PreCallReady => "pre_call_ready",
        SessionState::Recording => "recording",
        SessionState::Paused => "paused",
        SessionState::Finalizing => "finalizing",
        SessionState::Completed => "completed",
        SessionState::Recovered => "recovered",
        SessionState::Error => "error",
    }
}

fn parse_session_state(raw: &str) -> Result<SessionState, StorageError> {
    match raw {
        "idle" => Ok(SessionState::Idle),
        "pre_call_ready" => Ok(SessionState::PreCallReady),
        "recording" => Ok(SessionState::Recording),
        "paused" => Ok(SessionState::Paused),
        "finalizing" => Ok(SessionState::Finalizing),
        "completed" => Ok(SessionState::Completed),
        "recovered" => Ok(SessionState::Recovered),
        "error" => Ok(SessionState::Error),
        _ => Err(decode_enum_err("SessionState", raw)),
    }
}

fn stt_mode_to_str(mode: SttMode) -> &'static str {
    match mode {
        SttMode::Local => "local",
        SttMode::CloudWs => "cloud_ws",
    }
}

fn parse_stt_mode(raw: &str) -> Result<SttMode, StorageError> {
    match raw {
        "local" => Ok(SttMode::Local),
        "cloud_ws" => Ok(SttMode::CloudWs),
        _ => Err(decode_enum_err("SttMode", raw)),
    }
}

fn language_mode_to_str(mode: LanguageMode) -> &'static str {
    match mode {
        LanguageMode::Vietnamese => "vietnamese",
        LanguageMode::English => "english",
        LanguageMode::Bilingual => "bilingual",
    }
}

fn parse_language_mode(raw: &str) -> Result<LanguageMode, StorageError> {
    match raw {
        "vietnamese" => Ok(LanguageMode::Vietnamese),
        "english" => Ok(LanguageMode::English),
        "bilingual" => Ok(LanguageMode::Bilingual),
        _ => Err(decode_enum_err("LanguageMode", raw)),
    }
}

fn speaker_channel_to_str(ch: SpeakerChannel) -> &'static str {
    match ch {
        SpeakerChannel::You => "you",
        SpeakerChannel::Them => "them",
    }
}

fn parse_speaker_channel(raw: &str) -> Result<SpeakerChannel, StorageError> {
    match raw {
        "you" => Ok(SpeakerChannel::You),
        "them" => Ok(SpeakerChannel::Them),
        _ => Err(decode_enum_err("SpeakerChannel", raw)),
    }
}

fn coaching_kind_to_str(kind: CoachingCardKind) -> &'static str {
    match kind {
        CoachingCardKind::SuggestedReply => "suggested_reply",
        CoachingCardKind::CoachingWarning => "coaching_warning",
        CoachingCardKind::FollowUpQuestion => "follow_up_question",
        CoachingCardKind::ManualAnswer => "manual_answer",
    }
}

fn parse_coaching_kind(raw: &str) -> Result<CoachingCardKind, StorageError> {
    match raw {
        "suggested_reply" => Ok(CoachingCardKind::SuggestedReply),
        "coaching_warning" => Ok(CoachingCardKind::CoachingWarning),
        "follow_up_question" => Ok(CoachingCardKind::FollowUpQuestion),
        "manual_answer" => Ok(CoachingCardKind::ManualAnswer),
        _ => Err(decode_enum_err("CoachingCardKind", raw)),
    }
}

fn mcp_origin_to_str(origin: McpInvocationOrigin) -> &'static str {
    match origin {
        McpInvocationOrigin::AutoLive => "auto_live",
        McpInvocationOrigin::AskAi => "ask_ai",
        McpInvocationOrigin::PreCall => "pre_call",
    }
}

fn parse_mcp_origin(raw: &str) -> Result<McpInvocationOrigin, StorageError> {
    match raw {
        "auto_live" => Ok(McpInvocationOrigin::AutoLive),
        "ask_ai" => Ok(McpInvocationOrigin::AskAi),
        "pre_call" => Ok(McpInvocationOrigin::PreCall),
        _ => Err(decode_enum_err("McpInvocationOrigin", raw)),
    }
}

fn mcp_status_to_str(status: McpInvocationStatus) -> &'static str {
    match status {
        McpInvocationStatus::Proposed => "proposed",
        McpInvocationStatus::AutoRunning => "auto_running",
        McpInvocationStatus::ApprovedRunning => "approved_running",
        McpInvocationStatus::Completed => "completed",
        McpInvocationStatus::Rejected => "rejected",
        McpInvocationStatus::Failed => "failed",
    }
}

fn parse_mcp_status(raw: &str) -> Result<McpInvocationStatus, StorageError> {
    match raw {
        "proposed" => Ok(McpInvocationStatus::Proposed),
        "auto_running" => Ok(McpInvocationStatus::AutoRunning),
        "approved_running" => Ok(McpInvocationStatus::ApprovedRunning),
        "completed" => Ok(McpInvocationStatus::Completed),
        "rejected" => Ok(McpInvocationStatus::Rejected),
        "failed" => Ok(McpInvocationStatus::Failed),
        _ => Err(decode_enum_err("McpInvocationStatus", raw)),
    }
}

fn webhook_status_to_str(status: WebhookDeliveryStatus) -> &'static str {
    match status {
        WebhookDeliveryStatus::Pending => "pending",
        WebhookDeliveryStatus::Delivered => "delivered",
        WebhookDeliveryStatus::Failed => "failed",
    }
}

fn parse_webhook_status(raw: &str) -> Result<WebhookDeliveryStatus, StorageError> {
    match raw {
        "pending" => Ok(WebhookDeliveryStatus::Pending),
        "delivered" => Ok(WebhookDeliveryStatus::Delivered),
        "failed" => Ok(WebhookDeliveryStatus::Failed),
        _ => Err(decode_enum_err("WebhookDeliveryStatus", raw)),
    }
}
