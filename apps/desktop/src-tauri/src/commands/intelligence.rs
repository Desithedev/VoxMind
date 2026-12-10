//! Interactive Ask AI and MCP tool proposal approval/rejection IPC commands.

use tauri::State;

use crate::dto::{AskAiTurnResponseDto, McpProposalResolutionDto};
use crate::error::AppError;

use super::SharedSessionManager;

/// Runs an interactive Ask AI query with full MCP tool calling and approval suspend/resume.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn ask_ai_now(
    manager: State<'_, SharedSessionManager>,
    question: String,
) -> Result<AskAiTurnResponseDto, AppError> {
    manager.ask_ai_now(&question).await
}

/// Approves a pending MCP tool invocation proposal, executes the tool, and resumes any paused Ask AI turn.
///
/// # Errors
///
/// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn approve_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    proposal_id: String,
) -> Result<McpProposalResolutionDto, AppError> {
    manager.approve_mcp_tool(&proposal_id).await
}

/// Rejects a pending MCP tool invocation proposal and resumes any paused Ask AI turn without executing the tool.
///
/// # Errors
///
/// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], or [`AppError::Agent`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn reject_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    proposal_id: String,
) -> Result<McpProposalResolutionDto, AppError> {
    manager.reject_mcp_tool(&proposal_id).await
}
