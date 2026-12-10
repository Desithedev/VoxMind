//! Application error definitions serialized across Tauri IPC commands.

use core_types::SessionState;
use serde::Serialize;
use specta::Type;
use thiserror::Error;

/// Typed desktop application error returned by [`crate::SessionManager`] and Tauri commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type, Error)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum AppError {
    /// Invalid session lifecycle transition for the requested action.
    #[error("invalid session state `{from:?}` for action `{action}`")]
    InvalidState {
        /// Current lifecycle state that rejected the action.
        from: SessionState,
        /// Requested action name.
        action: String,
    },

    /// Attempted to start a meeting while an active session is already running or paused.
    #[error("a meeting session is already active")]
    SessionAlreadyActive,

    /// Attempted a session-scoped action while no active meeting exists.
    #[error("no active meeting session")]
    NoActiveSession,

    /// Audio capture, device enumeration, or DSP pipeline error.
    #[error("audio capture error: {0}")]
    Audio(String),

    /// Speech-to-text initialization, model validation, license gate, or decode error.
    #[error("speech-to-text error: {0}")]
    Stt(String),

    /// SQLite repository, FTS5 search, webhook outbox, or Markdown export error.
    #[error("storage error: {0}")]
    Storage(String),

    /// Hybrid LLM or post-call summarization error (API keys are redacted).
    #[error("live agent error: {0}")]
    Agent(String),

    /// MCP host configuration, connection, policy, or tool execution error (tokens redacted).
    #[error("mcp host error: {0}")]
    Mcp(String),

    /// OS credential manager (`SecretStore`) read/write error.
    #[error("secret store error: {0}")]
    SecretStore(String),

    /// Invalid user input or configuration value.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(String),

    /// Unexpected internal synchronization or runtime error.
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<audio_capture::AudioError> for AppError {
    fn from(err: audio_capture::AudioError) -> Self {
        Self::Audio(err.to_string())
    }
}

impl From<stt_engine::SttError> for AppError {
    fn from(err: stt_engine::SttError) -> Self {
        Self::Stt(err.to_string())
    }
}

impl From<storage_export::StorageError> for AppError {
    fn from(err: storage_export::StorageError) -> Self {
        match err {
            storage_export::StorageError::SecretStore(msg) => Self::SecretStore(msg),
            other => Self::Storage(other.to_string()),
        }
    }
}

impl From<live_agent::AgentError> for AppError {
    fn from(err: live_agent::AgentError) -> Self {
        match err {
            live_agent::AgentError::ProposalNotFound(id) => {
                Self::InvalidInput(format!("unknown proposal `{id}`"))
            }
            live_agent::AgentError::Mcp(msg) => Self::Mcp(msg),
            other => Self::Agent(other.to_string()),
        }
    }
}

impl From<mcp_host::McpError> for AppError {
    fn from(err: mcp_host::McpError) -> Self {
        match err {
            mcp_host::McpError::InvalidConfig(msg) | mcp_host::McpError::InvalidUrl(msg) => {
                Self::InvalidInput(msg)
            }
            other => Self::Mcp(other.to_string()),
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
