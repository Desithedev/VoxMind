//! MCP server CRUD, connectivity test, tool policy, and pre-call tool invocation IPC commands.

use core_types::McpInvocationRecord;
use tauri::State;

use crate::dto::{
    McpServerDto, McpServerTestResultDto, RunPreCallMcpToolInput, SetMcpToolPolicyInput,
    UpsertMcpServerInput,
};
use crate::error::AppError;

use super::SharedSessionManager;

/// Lists configured MCP servers with live connection status, discovered tools, and `has_auth_token` flags.
///
/// # Errors
///
/// Returns [`AppError`] on unexpected runtime failure.
#[tauri::command]
#[specta::specta]
pub async fn list_mcp_servers(
    manager: State<'_, SharedSessionManager>,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.list_mcp_servers().await
}

/// Creates or updates an MCP server (`stdio` or `streamable_http`), storing Bearer tokens only in OS credential storage.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Mcp`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn upsert_mcp_server(
    manager: State<'_, SharedSessionManager>,
    input: UpsertMcpServerInput,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.upsert_mcp_server(input).await
}

/// Deletes an MCP server configuration, disconnects it, and removes its stored Bearer token if unused.
///
/// # Errors
///
/// Returns [`AppError::Mcp`] or [`AppError::SecretStore`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn delete_mcp_server(
    manager: State<'_, SharedSessionManager>,
    server_id: String,
) -> Result<Vec<McpServerDto>, AppError> {
    manager.delete_mcp_server(&server_id).await
}

/// Tests connectivity to a configured MCP server and returns discovered tools or a redacted error.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] or [`AppError::SecretStore`] on lookup failure.
#[tauri::command]
#[specta::specta]
pub async fn test_mcp_server(
    manager: State<'_, SharedSessionManager>,
    server_id: String,
) -> Result<McpServerTestResultDto, AppError> {
    manager.test_mcp_server(&server_id).await
}

/// Updates the execution policy (`auto_read_only`, `require_approval`, or `disabled`) for a single MCP tool.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] or [`AppError::Mcp`] on validation or save failure.
#[tauri::command]
#[specta::specta]
pub async fn set_mcp_tool_policy(
    manager: State<'_, SharedSessionManager>,
    input: SetMcpToolPolicyInput,
) -> Result<McpServerDto, AppError> {
    manager.set_mcp_tool_policy(input).await
}

/// Executes an MCP tool manually during pre-call preparation to pull context into the pre-call brief.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`], [`AppError::Mcp`], or [`AppError::Agent`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn run_pre_call_mcp_tool(
    manager: State<'_, SharedSessionManager>,
    input: RunPreCallMcpToolInput,
) -> Result<McpInvocationRecord, AppError> {
    manager.run_pre_call_mcp_tool(input).await
}
