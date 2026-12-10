//! Hot connection pool for MCP servers with timeouts and bounded auto-restart.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

use crate::client::{
    McpConnector, McpToolCallResult, McpToolDescriptor, McpTransportClient, RmcpConnector,
    SecretToken,
};
use crate::config::{McpServerConfig, ToolPolicy};
use crate::error::McpError;

/// Default timeout of a single tool call or tool listing.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Default timeout for spawning or connecting to a server and completing the handshake.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default number of automatic restarts after a server crash.
pub const DEFAULT_MAX_RESTARTS: u32 = 3;

/// Upper bound for a graceful shutdown before the connection is simply dropped.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Tunables of [`McpServerPool`].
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

struct ServerEntry {
    config: McpServerConfig,
    bearer: Option<SecretToken>,
    client: Option<Arc<dyn McpTransportClient>>,
    tools: Vec<McpToolDescriptor>,
    state: McpServerState,
    restart_count: u32,
    last_error: Option<String>,
}

impl ServerEntry {
    fn status(&self) -> McpServerStatus {
        McpServerStatus {
            server_id: self.config.id.clone(),
            name: self.config.name.clone(),
            state: self.state,
            restart_count: self.restart_count,
            tool_count: self.tools.len(),
            last_error: self.last_error.clone(),
        }
    }

    fn secret(&self) -> Option<&str> {
        self.bearer.as_ref().map(SecretToken::expose)
    }

    fn find_tool(&self, tool_name: &str) -> Option<&McpToolDescriptor> {
        self.tools.iter().find(|t| t.tool_name == tool_name)
    }
}

type SharedEntry = Arc<Mutex<ServerEntry>>;

/// Pool of hot MCP connections (stdio child processes and Streamable HTTP).
///
/// - Applies the user's tool policies on top of server hints
///   (see [`crate::resolve_tool_policy`]) and refuses
///   [`ToolPolicy::Disabled`] tools. Approval of
///   [`ToolPolicy::RequireApproval`] tools is the caller's responsibility.
/// - Bounds every call by [`McpPoolConfig::call_timeout`].
/// - Restarts crashed servers transparently on the next request, at most
///   [`McpPoolConfig::max_restarts`] times, then fails with
///   [`McpError::RestartLimitExceeded`] until reconnected explicitly.
///
/// Drop the pool inside a Tokio runtime so child processes are reaped.
pub struct McpServerPool {
    config: McpPoolConfig,
    connector: Arc<dyn McpConnector>,
    servers: RwLock<HashMap<String, SharedEntry>>,
}

impl std::fmt::Debug for McpServerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerPool")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Default for McpServerPool {
    fn default() -> Self {
        Self::new(McpPoolConfig::default())
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn not_connected(server_id: &str) -> McpError {
    McpError::ConnectionFailed {
        server_id: server_id.to_owned(),
        message: "server is not connected".to_owned(),
    }
}

fn apply_policies(config: &McpServerConfig, tools: &mut [McpToolDescriptor]) {
    for tool in tools {
        tool.server_id.clone_from(&config.id);
        tool.effective_policy = config.effective_tool_policy(&tool.tool_name, tool.read_only_hint);
    }
}

async fn shutdown_quietly(client: &Arc<dyn McpTransportClient>) {
    // The connection is being discarded; a failed or slow graceful shutdown is
    // not actionable because dropping the client kills the child process anyway.
    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()).await;
}

impl McpServerPool {
    /// Creates a pool that connects through the official `rmcp` SDK.
    #[must_use]
    pub fn new(config: McpPoolConfig) -> Self {
        Self::with_connector(config, Arc::new(RmcpConnector))
    }

    /// Creates a pool with a custom connector (for example a mock in tests).
    #[must_use]
    pub fn with_connector(config: McpPoolConfig, connector: Arc<dyn McpConnector>) -> Self {
        Self {
            config,
            connector,
            servers: RwLock::new(HashMap::new()),
        }
    }

    /// Pool tunables.
    #[must_use]
    pub fn config(&self) -> McpPoolConfig {
        self.config
    }

    async fn entry(&self, server_id: &str) -> Option<SharedEntry> {
        self.servers.read().await.get(server_id).cloned()
    }

    /// Connects (or reconnects) a server, lists its tools, and returns them
    /// with effective policies. Reconnecting resets the restart budget.
    ///
    /// `bearer_token` must be resolved by the caller from the secret store
    /// using [`McpServerConfig::auth_secret_ref`]; it is kept only in memory.
    /// A server that fails to connect stays registered as
    /// [`McpServerState::Failed`] so its status can be shown.
    ///
    /// # Errors
    ///
    /// - [`McpError::InvalidConfig`] / [`McpError::InvalidUrl`] for invalid or disabled configs.
    /// - [`McpError::SecretMissing`] when `auth_secret_ref` is set but no token was given.
    /// - [`McpError::ConnectionFailed`], [`McpError::Protocol`] or
    ///   [`McpError::Timeout`] when connecting or listing tools fails.
    pub async fn connect_server(
        &self,
        config: McpServerConfig,
        bearer_token: Option<String>,
    ) -> Result<Vec<McpToolDescriptor>, McpError> {
        config.validate()?;
        if !config.enabled {
            return Err(McpError::InvalidConfig(format!(
                "server {} is disabled",
                config.id
            )));
        }
        let bearer = bearer_token.as_deref().and_then(SecretToken::new);
        if config.auth_secret_ref().is_some() && bearer.is_none() {
            return Err(McpError::SecretMissing {
                server_id: config.id.clone(),
            });
        }

        self.disconnect_server(&config.id).await?;

        let opened = self.open_client(&config, bearer.as_ref()).await;
        let (entry, result) = match opened {
            Ok((client, tools)) => (
                ServerEntry {
                    config,
                    bearer,
                    client: Some(client),
                    tools: tools.clone(),
                    state: McpServerState::Connected,
                    restart_count: 0,
                    last_error: None,
                },
                Ok(tools),
            ),
            Err(error) => (
                ServerEntry {
                    config,
                    bearer,
                    client: None,
                    tools: Vec::new(),
                    state: McpServerState::Failed,
                    restart_count: 0,
                    last_error: Some(error.to_string()),
                },
                Err(error),
            ),
        };
        let server_id = entry.config.id.clone();
        self.servers
            .write()
            .await
            .insert(server_id, Arc::new(Mutex::new(entry)));
        result
    }

    /// Disconnects and forgets a server. Unknown ids are ignored.
    ///
    /// # Errors
    ///
    /// Returns the client's shutdown error, if the graceful shutdown failed.
    pub async fn disconnect_server(&self, server_id: &str) -> Result<(), McpError> {
        let removed = self.servers.write().await.remove(server_id);
        let Some(entry) = removed else {
            return Ok(());
        };
        let client = entry.lock().await.client.take();
        match client {
            Some(client) => {
                match tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()).await {
                    Ok(result) => result,
                    // Dropping the client below kills the process if it is still alive.
                    Err(_elapsed) => Ok(()),
                }
            }
            None => Ok(()),
        }
    }

    /// Returns cached tools of one server, or of every server when `server_id` is `None`.
    ///
    /// The result includes [`ToolPolicy::Disabled`] tools so settings can show
    /// them; filter them out before building an LLM tool catalog.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::ConnectionFailed`] for an unknown `server_id`.
    pub async fn list_tools(
        &self,
        server_id: Option<&str>,
    ) -> Result<Vec<McpToolDescriptor>, McpError> {
        if let Some(id) = server_id {
            let entry = self.entry(id).await.ok_or_else(|| not_connected(id))?;
            let tools = entry.lock().await.tools.clone();
            return Ok(tools);
        }
        let entries: Vec<SharedEntry> = self.servers.read().await.values().cloned().collect();
        let mut tools = Vec::new();
        for entry in entries {
            tools.extend(entry.lock().await.tools.iter().cloned());
        }
        tools.sort_by(|a, b| {
            (a.server_id.as_str(), a.tool_name.as_str())
                .cmp(&(b.server_id.as_str(), b.tool_name.as_str()))
        });
        Ok(tools)
    }

    /// Replaces the user's policy overrides of a server and returns the re-resolved tools.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::ConnectionFailed`] for an unknown `server_id`.
    pub async fn set_tool_policies(
        &self,
        server_id: &str,
        default_tool_policy: Option<ToolPolicy>,
        tool_policies: BTreeMap<String, ToolPolicy>,
    ) -> Result<Vec<McpToolDescriptor>, McpError> {
        let entry = self
            .entry(server_id)
            .await
            .ok_or_else(|| not_connected(server_id))?;
        let mut guard = entry.lock().await;
        guard.config.default_tool_policy = default_tool_policy;
        guard.config.tool_policies = tool_policies;
        let ServerEntry { config, tools, .. } = &mut *guard;
        apply_policies(config, tools);
        Ok(guard.tools.clone())
    }

    /// Calls a tool, restarting a crashed server first if the budget allows.
    ///
    /// Policy enforcement here only blocks [`ToolPolicy::Disabled`]; callers
    /// must obtain user approval for [`ToolPolicy::RequireApproval`] tools
    /// before calling. A failed call is never retried automatically, because
    /// tools may have side effects.
    ///
    /// # Errors
    ///
    /// - [`McpError::ConnectionFailed`] for unknown servers or transport failures.
    /// - [`McpError::ToolNotFound`] / [`McpError::ToolDisabled`].
    /// - [`McpError::Timeout`] after [`McpPoolConfig::call_timeout`].
    /// - [`McpError::RestartLimitExceeded`] once the restart budget is spent.
    /// - [`McpError::Protocol`] for JSON-RPC errors or non-object arguments.
    pub async fn call_tool(
        &self,
        server_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, McpError> {
        let entry = self
            .entry(server_id)
            .await
            .ok_or_else(|| not_connected(server_id))?;
        let (client, secret) = {
            let mut guard = entry.lock().await;
            if guard
                .find_tool(tool_name)
                .is_some_and(|t| t.effective_policy == ToolPolicy::Disabled)
            {
                return Err(McpError::ToolDisabled {
                    server_id: server_id.to_owned(),
                    tool_name: tool_name.to_owned(),
                });
            }
            let client = self.ensure_running(&mut guard).await?;
            match guard.find_tool(tool_name).map(|t| t.effective_policy) {
                None => {
                    return Err(McpError::ToolNotFound {
                        server_id: server_id.to_owned(),
                        tool_name: tool_name.to_owned(),
                    })
                }
                Some(ToolPolicy::Disabled) => {
                    return Err(McpError::ToolDisabled {
                        server_id: server_id.to_owned(),
                        tool_name: tool_name.to_owned(),
                    })
                }
                Some(ToolPolicy::AutoReadOnly | ToolPolicy::RequireApproval) => {}
            }
            (client, guard.bearer.clone())
        };

        let call = client.call_tool(tool_name, arguments);
        match tokio::time::timeout(self.config.call_timeout, call).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => {
                let error = error.redacted(secret.as_ref().map(SecretToken::expose));
                if matches!(error, McpError::ConnectionFailed { .. }) || client.is_closed() {
                    let mut guard = entry.lock().await;
                    if guard
                        .client
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &client))
                    {
                        guard.state = McpServerState::Crashed;
                        guard.last_error = Some(error.to_string());
                    }
                }
                Err(error)
            }
            Err(_elapsed) => Err(McpError::Timeout {
                server_id: server_id.to_owned(),
                timeout_ms: duration_ms(self.config.call_timeout),
            }),
        }
    }

    /// Verifies a server by re-listing its tools (restarting it if crashed and
    /// the budget allows) and returns its refreshed status.
    ///
    /// # Errors
    ///
    /// Same failure modes as [`Self::call_tool`] minus the tool lookups.
    pub async fn healthcheck(&self, server_id: &str) -> Result<McpServerStatus, McpError> {
        let entry = self
            .entry(server_id)
            .await
            .ok_or_else(|| not_connected(server_id))?;
        let mut guard = entry.lock().await;
        let client = self.ensure_running(&mut guard).await?;
        match tokio::time::timeout(self.config.call_timeout, client.list_tools()).await {
            Ok(Ok(mut tools)) => {
                apply_policies(&guard.config, &mut tools);
                guard.tools = tools;
                guard.state = McpServerState::Connected;
                Ok(guard.status())
            }
            Ok(Err(error)) => {
                let error = error.redacted(guard.secret());
                if matches!(error, McpError::ConnectionFailed { .. }) || client.is_closed() {
                    guard.state = McpServerState::Crashed;
                }
                guard.last_error = Some(error.to_string());
                Err(error)
            }
            Err(_elapsed) => Err(McpError::Timeout {
                server_id: server_id.to_owned(),
                timeout_ms: duration_ms(self.config.call_timeout),
            }),
        }
    }

    /// Status of one server, or `None` if it is not registered.
    pub async fn server_status(&self, server_id: &str) -> Option<McpServerStatus> {
        let entry = self.entry(server_id).await?;
        let status = entry.lock().await.status();
        Some(status)
    }

    /// Statuses of every registered server, sorted by id.
    pub async fn server_statuses(&self) -> Vec<McpServerStatus> {
        let entries: Vec<SharedEntry> = self.servers.read().await.values().cloned().collect();
        let mut statuses = Vec::with_capacity(entries.len());
        for entry in entries {
            statuses.push(entry.lock().await.status());
        }
        statuses.sort_by(|a, b| a.server_id.cmp(&b.server_id));
        statuses
    }

    /// Returns a live client, restarting a crashed or failed server within the budget.
    async fn ensure_running(
        &self,
        entry: &mut ServerEntry,
    ) -> Result<Arc<dyn McpTransportClient>, McpError> {
        if entry.state == McpServerState::Connected {
            if let Some(client) = entry.client.as_ref().filter(|c| !c.is_closed()) {
                return Ok(Arc::clone(client));
            }
        }
        if entry.restart_count >= self.config.max_restarts {
            let error = McpError::RestartLimitExceeded {
                server_id: entry.config.id.clone(),
                max_restarts: self.config.max_restarts,
            };
            entry.state = McpServerState::Failed;
            entry.last_error = Some(error.to_string());
            return Err(error);
        }
        entry.restart_count = entry.restart_count.saturating_add(1);
        if let Some(old) = entry.client.take() {
            shutdown_quietly(&old).await;
        }
        match self.open_client(&entry.config, entry.bearer.as_ref()).await {
            Ok((client, tools)) => {
                entry.client = Some(Arc::clone(&client));
                entry.tools = tools;
                entry.state = McpServerState::Connected;
                entry.last_error = None;
                Ok(client)
            }
            Err(error) => {
                entry.state = McpServerState::Crashed;
                entry.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Connects via the connector and lists tools, both bounded by timeouts.
    async fn open_client(
        &self,
        config: &McpServerConfig,
        bearer: Option<&SecretToken>,
    ) -> Result<(Arc<dyn McpTransportClient>, Vec<McpToolDescriptor>), McpError> {
        let token = bearer.map(SecretToken::expose);
        let connect = self.connector.connect(config, token);
        let client = match tokio::time::timeout(self.config.connect_timeout, connect).await {
            Ok(Ok(client)) => client,
            Ok(Err(error)) => return Err(error.redacted(token)),
            Err(_elapsed) => {
                return Err(McpError::Timeout {
                    server_id: config.id.clone(),
                    timeout_ms: duration_ms(self.config.connect_timeout),
                })
            }
        };
        match tokio::time::timeout(self.config.call_timeout, client.list_tools()).await {
            Ok(Ok(mut tools)) => {
                apply_policies(config, &mut tools);
                Ok((client, tools))
            }
            Ok(Err(error)) => {
                shutdown_quietly(&client).await;
                Err(error.redacted(token))
            }
            Err(_elapsed) => {
                shutdown_quietly(&client).await;
                Err(McpError::Timeout {
                    server_id: config.id.clone(),
                    timeout_ms: duration_ms(self.config.call_timeout),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn public_types_are_send_and_sync() {
        assert_send_sync::<McpServerPool>();
        assert_send_sync::<crate::RmcpClientAdapter>();
        assert_send_sync::<McpError>();
    }
}
