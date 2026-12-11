//! Hot connection pool for MCP servers with timeouts and bounded auto-restart.

mod lifecycle;
pub mod types;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

use crate::client::{
    McpConnector, McpToolCallResult, McpToolDescriptor, RmcpConnector, SecretToken,
};
use crate::config::{McpServerConfig, ToolPolicy};
use crate::error::McpError;

#[doc(inline)]
pub use types::{
    McpPoolConfig, McpServerState, McpServerStatus, DEFAULT_CALL_TIMEOUT, DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_MAX_RESTARTS,
};

use self::types::{apply_policies, duration_ms, not_connected, ServerEntry, SHUTDOWN_TIMEOUT};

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
    pub(super) config: McpPoolConfig,
    pub(super) connector: Arc<dyn McpConnector>,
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

    /// Gracefully disconnects every registered server in the pool concurrently so stdio child
    /// processes are reaped without one stalling server blocking the others.
    pub async fn disconnect_all(&self) {
        let entries: Vec<SharedEntry> = {
            let mut map = self.servers.write().await;
            map.drain().map(|(_, entry)| entry).collect()
        };
        let mut tasks = tokio::task::JoinSet::new();
        for entry in entries {
            tasks.spawn(async move {
                let client = entry.lock().await.client.take();
                if let Some(client) = client {
                    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()).await;
                }
            });
        }
        while tasks.join_next().await.is_some() {}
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
