//! Client open, bounded auto-restart, and quiet shutdown helpers for [`super::McpServerPool`].

use std::sync::Arc;

use crate::client::{McpToolDescriptor, McpTransportClient, SecretToken};
use crate::config::McpServerConfig;
use crate::error::McpError;

use super::types::{apply_policies, duration_ms, McpServerState, ServerEntry, SHUTDOWN_TIMEOUT};
use super::McpServerPool;

pub(super) async fn shutdown_quietly(client: &Arc<dyn McpTransportClient>) {
    // The connection is being discarded; a failed or slow graceful shutdown is
    // not actionable because dropping the client kills the child process anyway.
    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()).await;
}

impl McpServerPool {
    /// Returns a live client, restarting a crashed or failed server within the budget.
    pub(super) async fn ensure_running(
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
    pub(super) async fn open_client(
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
