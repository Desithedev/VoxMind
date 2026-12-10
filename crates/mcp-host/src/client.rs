//! Transport-agnostic MCP client abstraction and the official `rmcp` adapter.

use std::collections::BTreeMap;
use std::fmt;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use core_types::McpInvocationStatus;
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{Peer, RoleClient, ServiceError, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{validate_server_url, McpServerConfig, McpTransportConfig, ToolPolicy};
use crate::error::{redact_secret, McpError};
use crate::policy::resolve_tool_policy;

/// Windows `CREATE_NO_WINDOW` process creation flag (no console pops up).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A tool advertised by an MCP server together with its effective policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolDescriptor {
    /// Identifier of the server exposing the tool.
    pub server_id: String,
    /// Tool name as advertised by the server.
    pub tool_name: String,
    /// Optional human readable description.
    pub description: Option<String>,
    /// JSON Schema of the tool arguments, serialized as JSON text.
    pub input_schema_json: String,
    /// `readOnlyHint` annotation reported by the server, if any.
    pub read_only_hint: Option<bool>,
    /// Policy after applying user overrides (see [`resolve_tool_policy`]).
    pub effective_policy: ToolPolicy,
}

/// Outcome of a completed MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolCallResult {
    /// Concatenated text content (or structured content JSON when no text is present).
    pub summary_text: String,
    /// Full `CallToolResult` as JSON text.
    pub raw_json: String,
    /// Whether the tool reported a tool-level error.
    pub is_error: bool,
    /// Wall-clock duration of the call in milliseconds.
    pub duration_ms: u64,
}

impl McpToolCallResult {
    /// Final invocation status for persistence: `Failed` for tool errors, `Completed` otherwise.
    #[must_use]
    pub fn final_invocation_status(&self) -> McpInvocationStatus {
        if self.is_error {
            McpInvocationStatus::Failed
        } else {
            McpInvocationStatus::Completed
        }
    }
}

/// A live connection to one MCP server.
///
/// Implemented by [`RmcpClientAdapter`] in production and by mocks in tests.
#[async_trait]
pub trait McpTransportClient: Send + Sync {
    /// Lists every tool of the server. `effective_policy` is resolved from the
    /// server hints only; [`crate::McpServerPool`] re-applies user overrides.
    async fn list_tools(&self) -> Result<Vec<McpToolDescriptor>, McpError>;

    /// Calls `tool_name` with `arguments` (a JSON object, or `null` for none).
    ///
    /// Transport failures must be reported as [`McpError::ConnectionFailed`]
    /// so the pool can detect crashes; JSON-RPC errors as [`McpError::Protocol`].
    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, McpError>;

    /// Whether the underlying transport has terminated.
    fn is_closed(&self) -> bool;

    /// Gracefully closes the connection (and terminates a stdio child process).
    async fn shutdown(&self) -> Result<(), McpError>;
}

/// Creates [`McpTransportClient`] connections for server configs.
///
/// The pool uses it for the initial connection and for automatic restarts,
/// which makes the pool testable with mock connectors.
#[async_trait]
pub trait McpConnector: Send + Sync {
    /// Connects to `config`, using `bearer_token` for remote servers that need auth.
    async fn connect(
        &self,
        config: &McpServerConfig,
        bearer_token: Option<&str>,
    ) -> Result<Arc<dyn McpTransportClient>, McpError>;
}

/// Default [`McpConnector`] backed by [`RmcpClientAdapter`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RmcpConnector;

#[async_trait]
impl McpConnector for RmcpConnector {
    async fn connect(
        &self,
        config: &McpServerConfig,
        bearer_token: Option<&str>,
    ) -> Result<Arc<dyn McpTransportClient>, McpError> {
        let adapter =
            RmcpClientAdapter::connect(&config.id, &config.transport, bearer_token).await?;
        Ok(Arc::new(adapter))
    }
}

/// Bearer token wrapper whose `Debug` output never reveals the value.
#[derive(Clone)]
pub(crate) struct SecretToken(String);

impl SecretToken {
    pub(crate) fn new(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| Self(trimmed.to_owned()))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

type ClientService = RunningService<RoleClient, ()>;

/// [`McpTransportClient`] built on the official `rmcp` SDK.
///
/// Uses `rmcp::transport::TokioChildProcess` for local stdio servers (spawned
/// directly with `Command::new(program).args(args)`, never through a shell) and
/// `rmcp::transport::StreamableHttpClientTransport` for remote servers.
pub struct RmcpClientAdapter {
    server_id: String,
    peer: Peer<RoleClient>,
    service: Mutex<Option<ClientService>>,
    secret: Option<SecretToken>,
}

impl fmt::Debug for RmcpClientAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RmcpClientAdapter")
            .field("server_id", &self.server_id)
            .field("closed", &self.is_closed())
            .field("secret", &self.secret)
            .finish()
    }
}

impl RmcpClientAdapter {
    /// Connects using a transport config. Stdio servers ignore `bearer_token`.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidConfig`]/[`McpError::InvalidUrl`] for invalid
    /// settings and [`McpError::ConnectionFailed`] if spawning, connecting, or
    /// the MCP handshake fails. Messages never contain the token.
    pub async fn connect(
        server_id: &str,
        transport: &McpTransportConfig,
        bearer_token: Option<&str>,
    ) -> Result<Self, McpError> {
        match transport {
            McpTransportConfig::Stdio { command, args, env } => {
                Self::connect_stdio(server_id, command, args, env).await
            }
            McpTransportConfig::StreamableHttp { url, .. } => {
                Self::connect_streamable_http(server_id, url, bearer_token).await
            }
        }
    }

    /// Spawns `program` with `args` and `env` as a stdio MCP server and performs the handshake.
    ///
    /// The program is executed directly via `tokio::process::Command`; no
    /// shell is involved, so arguments are never interpreted.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidConfig`] for an empty program and
    /// [`McpError::ConnectionFailed`] if spawning or the handshake fails.
    pub async fn connect_stdio(
        server_id: &str,
        program: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<Self, McpError> {
        if program.trim().is_empty() {
            return Err(McpError::InvalidConfig(format!(
                "server {server_id} has an empty stdio command"
            )));
        }
        let mut command = tokio::process::Command::new(program);
        command.args(args).envs(env).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let (transport, _stderr) = TokioChildProcess::builder(command)
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| McpError::ConnectionFailed {
                server_id: server_id.to_owned(),
                message: format!("failed to spawn stdio server: {e}"),
            })?;
        let service =
            ().serve(transport)
                .await
                .map_err(|e| McpError::ConnectionFailed {
                    server_id: server_id.to_owned(),
                    message: format!("mcp handshake failed: {e}"),
                })?;
        Ok(Self::from_service(server_id, service, None))
    }

    /// Connects to a remote Streamable HTTP MCP server, sending `bearer_token`
    /// as `Authorization: Bearer <token>` when provided.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidUrl`] for an invalid URL and
    /// [`McpError::ConnectionFailed`] (with the token redacted) if the
    /// connection or handshake fails.
    pub async fn connect_streamable_http(
        server_id: &str,
        url: &str,
        bearer_token: Option<&str>,
    ) -> Result<Self, McpError> {
        let parsed = validate_server_url(url)?;
        let secret = bearer_token.and_then(SecretToken::new);
        let mut config = StreamableHttpClientTransportConfig::with_uri(parsed.as_str());
        if let Some(token) = &secret {
            config = config.auth_header(token.expose());
        }
        let transport = StreamableHttpClientTransport::from_config(config);
        let service = ().serve(transport).await.map_err(|e| {
            McpError::ConnectionFailed {
                server_id: server_id.to_owned(),
                message: format!("mcp handshake failed: {e}"),
            }
            .redacted(secret.as_ref().map(SecretToken::expose))
        })?;
        Ok(Self::from_service(server_id, service, secret))
    }

    fn from_service(server_id: &str, service: ClientService, secret: Option<SecretToken>) -> Self {
        Self {
            server_id: server_id.to_owned(),
            peer: service.peer().clone(),
            service: Mutex::new(Some(service)),
            secret,
        }
    }

    /// Identifier of the connected server.
    #[must_use]
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    fn map_service_error(&self, error: &ServiceError) -> McpError {
        let server_id = self.server_id.clone();
        let message = error.to_string();
        let mapped = match error {
            ServiceError::McpError(data) => McpError::Protocol {
                server_id,
                message: format!("json-rpc error {}: {}", data.code.0, data.message),
            },
            ServiceError::TransportSend(_)
            | ServiceError::TransportClosed
            | ServiceError::Cancelled { .. } => McpError::ConnectionFailed { server_id, message },
            ServiceError::Timeout { timeout } => McpError::Timeout {
                server_id,
                timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            },
            _ => McpError::Protocol { server_id, message },
        };
        mapped.redacted(self.secret.as_ref().map(SecretToken::expose))
    }
}

fn descriptor_from_tool(server_id: &str, tool: &Tool) -> McpToolDescriptor {
    let read_only_hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
    McpToolDescriptor {
        server_id: server_id.to_owned(),
        tool_name: tool.name.to_string(),
        description: tool.description.as_ref().map(ToString::to_string),
        input_schema_json: Value::Object(tool.input_schema.as_ref().clone()).to_string(),
        read_only_hint,
        effective_policy: resolve_tool_policy(read_only_hint, None, None),
    }
}

fn summarize_result(result: &CallToolResult) -> String {
    let texts: Vec<&str> = result
        .content
        .iter()
        .filter_map(|block| block.as_text().map(|t| t.text.as_str()))
        .collect();
    if !texts.is_empty() {
        return texts.join("\n");
    }
    match &result.structured_content {
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

#[async_trait]
impl McpTransportClient for RmcpClientAdapter {
    async fn list_tools(&self) -> Result<Vec<McpToolDescriptor>, McpError> {
        let tools = self
            .peer
            .list_all_tools()
            .await
            .map_err(|e| self.map_service_error(&e))?;
        Ok(tools
            .iter()
            .map(|tool| descriptor_from_tool(&self.server_id, tool))
            .collect())
    }

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, McpError> {
        let mut params = CallToolRequestParams::new(tool_name.to_owned());
        match arguments {
            Value::Null => {}
            Value::Object(map) => params = params.with_arguments(map),
            _ => {
                return Err(McpError::Protocol {
                    server_id: self.server_id.clone(),
                    message: format!("arguments for tool {tool_name} must be a json object"),
                })
            }
        }
        let started = Instant::now();
        let result = self
            .peer
            .call_tool(params)
            .await
            .map_err(|e| self.map_service_error(&e))?;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let raw_json = serde_json::to_string(&result).map_err(|e| McpError::Protocol {
            server_id: self.server_id.clone(),
            message: format!("failed to serialize tool result: {e}"),
        })?;
        let secret = self.secret.as_ref().map(SecretToken::expose);
        Ok(McpToolCallResult {
            summary_text: redact_secret(&summarize_result(&result), secret),
            raw_json: redact_secret(&raw_json, secret),
            is_error: result.is_error.unwrap_or(false),
            duration_ms,
        })
    }

    fn is_closed(&self) -> bool {
        let guard = self.service.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_ref() {
            Some(service) => service.is_closed() || self.peer.is_transport_closed(),
            None => true,
        }
    }

    async fn shutdown(&self) -> Result<(), McpError> {
        // Take the service out under the lock, then await without holding it.
        let service = self
            .service
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(service) = service {
            service
                .cancel()
                .await
                .map_err(|e| McpError::ConnectionFailed {
                    server_id: self.server_id.clone(),
                    message: format!("failed to stop mcp client task: {e}"),
                })?;
        }
        Ok(())
    }
}
