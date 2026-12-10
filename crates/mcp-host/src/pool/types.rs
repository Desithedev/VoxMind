//! Configuration, status types, and internal server entry state for [`super::McpServerPool`].

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{McpToolDescriptor, McpTransportClient, SecretToken};
use crate::config::McpServerConfig;
use crate::error::McpError;

/// Default timeout of a single tool call or tool listing.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Default timeout for spawning or connecting to a server and completing the handshake.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default number of automatic restarts after a server crash.
pub const DEFAULT_MAX_RESTARTS: u32 = 3;

/// Upper bound for a graceful shutdown before the connection is simply dropped.
pub(super) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Tunables of [`super::McpServerPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpPoolConfig {
    /// Timeout of each tool call and tool listing (default 10s).
    pub call_timeout: Duration,
    /// Timeout of connecting plus the MCP handshake (default 30s).
    pub connect_timeout: Duration,
    /// Automatic restarts allowed after crashes before giving up (default 3).
    pub max_restarts: u32,
}

impl Default for McpPoolConfig {
    fn default() -> Self {
        Self {
            call_timeout: DEFAULT_CALL_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_restarts: DEFAULT_MAX_RESTARTS,
        }
    }
}

/// Connection state of a server registered in the pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    /// Connected and serving requests.
    Connected,
    /// The transport died; the next request triggers an automatic restart.
    Crashed,
    /// Connecting failed or the restart budget is exhausted.
    Failed,
}

/// Snapshot of a server's health for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    /// Server identifier.
    pub server_id: String,
    /// Display name.
    pub name: String,
    /// Current connection state.
    pub state: McpServerState,
    /// Automatic restarts performed since the last explicit connect.
    pub restart_count: u32,
    /// Number of tools currently known.
    pub tool_count: usize,
    /// Last redacted error message, if any.
    pub last_error: Option<String>,
}

pub(super) struct ServerEntry {
    pub(super) config: McpServerConfig,
    pub(super) bearer: Option<SecretToken>,
    pub(super) client: Option<Arc<dyn McpTransportClient>>,
    pub(super) tools: Vec<McpToolDescriptor>,
    pub(super) state: McpServerState,
    pub(super) restart_count: u32,
    pub(super) last_error: Option<String>,
}

impl ServerEntry {
    pub(super) fn status(&self) -> McpServerStatus {
        McpServerStatus {
            server_id: self.config.id.clone(),
            name: self.config.name.clone(),
            state: self.state,
            restart_count: self.restart_count,
            tool_count: self.tools.len(),
            last_error: self.last_error.clone(),
        }
    }

    pub(super) fn secret(&self) -> Option<&str> {
        self.bearer.as_ref().map(SecretToken::expose)
    }

    pub(super) fn find_tool(&self, tool_name: &str) -> Option<&McpToolDescriptor> {
        self.tools.iter().find(|t| t.tool_name == tool_name)
    }
}

pub(super) fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn not_connected(server_id: &str) -> McpError {
    McpError::ConnectionFailed {
        server_id: server_id.to_owned(),
        message: "server is not connected".to_owned(),
    }
}

pub(super) fn apply_policies(config: &McpServerConfig, tools: &mut [McpToolDescriptor]) {
    for tool in tools {
        tool.server_id.clone_from(&config.id);
        tool.effective_policy = config.effective_tool_policy(&tool.tool_name, tool.read_only_hint);
    }
}
