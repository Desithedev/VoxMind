//! Meeting lifecycle CRUD, crash recovery, and aggregate [`MeetingDetail`] reads.

use core_types::{ActionItem, KeyPointItem, MeetingMetrics, SessionState, SummaryDocument};

use crate::error::StorageError;

use super::codec::{language_mode_to_str, session_state_to_str, stt_mode_to_str, u64_to_i64};
use super::models::{MeetingDetail, MeetingRecord, NewMeeting};
use super::rows::{LiveInsightRow, McpInvocationRow, MeetingRow, MeetingSummaryRow, TranscriptRow};
use super::MeetingRepository;

impl MeetingRepository {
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

    /// Marks any stale `'recording'`, `'paused'`, or `'finalizing'` meetings left behind after an
    /// unexpected shutdown as [`SessionState::Recovered`] and returns the recovered records.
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
             WHERE status IN ('recording', 'paused', 'finalizing')
             ORDER BY started_at DESC, id DESC",
        )
        .fetch_all(&mut *tx)
        .await?;

        if rows.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        sqlx::query(
            "UPDATE meetings
             SET status = 'recovered'
             WHERE status IN ('recording', 'paused', 'finalizing')",
        )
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
}
