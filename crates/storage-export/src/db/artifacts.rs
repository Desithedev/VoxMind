//! Persistence methods for transcript segments, live insights, MCP invocations, and post-call summaries.

use core_types::{CoachingCard, McpInvocationRecord, SummaryDocument, TranscriptEvent};

use crate::error::StorageError;

use super::codec::{
    coaching_kind_to_str, mcp_origin_to_str, mcp_status_to_str, speaker_channel_to_str, u64_to_i64,
};
use super::MeetingRepository;

impl MeetingRepository {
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
}
