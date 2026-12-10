//! Meeting history queries, FTS5 search, post-call summarization, and Markdown export.

use std::path::PathBuf;
use std::sync::PoisonError;

use chrono::Utc;
use core_types::SummaryDocument;
use live_agent::{PostCallSummarizer, SummarizerConfig};
use storage_export::export_meeting_markdown;

use crate::dto::{
    ExportMarkdownResultDto, MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto,
};
use crate::error::AppError;

use super::SessionManager;

impl SessionManager {
    /// Loads full detail (transcript, insights, MCP records, summary, webhook outbox) for a meeting.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if `meeting_id` does not exist or decoding fails.
    pub async fn get_meeting_detail(&self, meeting_id: &str) -> Result<MeetingDetailDto, AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let outbox = self.repo.list_outbox_for_meeting(meeting_id).await?;
        Ok(MeetingDetailDto::from_storage(detail, outbox))
    }

    /// Lists recent meetings ordered newest-first.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if SQLite querying fails.
    pub async fn list_meetings(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<MeetingRecordDto>, AppError> {
        let records = self.repo.list_meetings(limit, offset).await?;
        Ok(records.into_iter().map(Into::into).collect())
    }

    /// Performs sanitized FTS5 full-text search across titles, transcripts, and summaries.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if querying fails.
    pub async fn search_meetings(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MeetingSearchHitDto>, AppError> {
        let hits = self.repo.search_meetings_fts(query, limit).await?;
        Ok(hits.into_iter().map(Into::into).collect())
    }

    /// Saves manual user edits to the three-part [`SummaryDocument`] of a completed/recovered meeting.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if saving fails or `meeting_id` does not exist.
    pub async fn update_meeting_summary(
        &self,
        meeting_id: &str,
        summary: SummaryDocument,
    ) -> Result<MeetingDetailDto, AppError> {
        let _ = self.repo.get_meeting_detail(meeting_id).await?;
        self.repo
            .save_summary(
                meeting_id,
                &summary,
                "manual-edit",
                Utc::now().timestamp_millis(),
            )
            .await?;
        self.get_meeting_detail(meeting_id).await
    }

    /// Re-runs [`PostCallSummarizer`] using the configured `strong_llm` profile for `meeting_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] or [`AppError::Agent`] if loading or summarization fails.
    pub async fn regenerate_summary(&self, meeting_id: &str) -> Result<MeetingDetailDto, AppError> {
        self.summarize_and_persist_strict(meeting_id).await?;
        self.get_meeting_detail(meeting_id).await
    }

    /// Exports `meeting_id` to an Obsidian/Notion-ready Markdown `.md` file.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if the meeting is missing or path traversal validation rejects `output_dir`.
    pub async fn export_markdown(
        &self,
        meeting_id: &str,
        output_dir: Option<&str>,
    ) -> Result<ExportMarkdownResultDto, AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let dir = match output_dir.map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => PathBuf::from(custom),
            None => PathBuf::from(
                &self
                    .settings
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .export_dir,
            ),
        };
        let path = export_meeting_markdown(&detail, &dir)?;
        let markdown = tokio::fs::read_to_string(&path).await?;
        Ok(ExportMarkdownResultDto {
            path: path.display().to_string(),
            markdown,
        })
    }

    pub(super) async fn try_summarize_and_save(&self, meeting_id: &str) -> Option<String> {
        match self.summarize_and_persist_strict(meeting_id).await {
            Ok(()) => None,
            Err(AppError::Agent(msg)) if msg.contains("no finalized segments") => None,
            Err(err) => Some(format!(
                "Chua the tao tom tat tu dong ({err}). Ban co the tao lai o man hinh Post-Call."
            )),
        }
    }

    pub(super) async fn summarize_and_persist_strict(
        &self,
        meeting_id: &str,
    ) -> Result<(), AppError> {
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        let strong_profile = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .strong_llm
            .to_live_profile();
        let api_key = self
            .secrets
            .get_secret(&strong_profile.secret_ref)?
            .unwrap_or_default();

        let doc = PostCallSummarizer::summarize(
            &self.llm_client,
            &strong_profile,
            &api_key,
            &detail.meeting.title,
            detail.meeting.metrics.as_ref(),
            &detail.transcript,
            &detail.mcp_invocations,
            SummarizerConfig::default(),
        )
        .await?;

        self.repo
            .save_summary(
                meeting_id,
                &doc,
                &strong_profile.model,
                Utc::now().timestamp_millis(),
            )
            .await?;
        Ok(())
    }
}
