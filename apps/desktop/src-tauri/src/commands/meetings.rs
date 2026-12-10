//! Meeting history, FTS5 search, summary editing/regeneration, and Markdown export IPC commands.

use core_types::SummaryDocument;
use tauri::State;

use crate::dto::{
    ExportMarkdownResultDto, MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto,
};
use crate::error::AppError;

use super::SharedSessionManager;

/// Fetches full meeting details, summary, transcript, and webhook outbox state.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if `meeting_id` is missing or unreadable.
#[tauri::command]
#[specta::specta]
pub async fn get_meeting_detail(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.get_meeting_detail(&meeting_id).await
}

/// Lists historical meetings ordered newest-first.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on query failure.
#[tauri::command]
#[specta::specta]
pub async fn list_meetings(
    manager: State<'_, SharedSessionManager>,
    limit: u32,
    offset: u32,
) -> Result<Vec<MeetingRecordDto>, AppError> {
    manager.list_meetings(limit, offset).await
}

/// Performs sanitized FTS5 full-text search across meetings, transcripts, and summaries.
///
/// # Errors
///
/// Returns [`AppError::Storage`] on query failure.
#[tauri::command]
#[specta::specta]
pub async fn search_meetings(
    manager: State<'_, SharedSessionManager>,
    query: String,
    limit: u32,
) -> Result<Vec<MeetingSearchHitDto>, AppError> {
    manager.search_meetings(&query, limit).await
}

/// Saves inline edits to the three-part summary document of a meeting.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if saving fails.
#[tauri::command]
#[specta::specta]
pub async fn update_meeting_summary(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
    summary: SummaryDocument,
) -> Result<MeetingDetailDto, AppError> {
    manager.update_meeting_summary(&meeting_id, summary).await
}

/// Regenerates the post-call three-part summary for `meeting_id` using `strong_llm`.
///
/// # Errors
///
/// Propagates [`AppError::Storage`] or [`AppError::Agent`].
#[tauri::command]
#[specta::specta]
pub async fn regenerate_summary(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.regenerate_summary(&meeting_id).await
}

/// Exports a meeting as an Obsidian/Notion-ready Markdown `.md` file.
///
/// # Errors
///
/// Returns [`AppError::Storage`] if path validation or file writing fails.
#[tauri::command]
#[specta::specta]
pub async fn export_markdown(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
    output_dir: Option<String>,
) -> Result<ExportMarkdownResultDto, AppError> {
    manager
        .export_markdown(&meeting_id, output_dir.as_deref())
        .await
}
