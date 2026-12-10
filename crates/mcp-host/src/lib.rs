//! MCP host built on the official Rust SDK `rmcp`.
//!
//! - [`config`]: `mcp_servers.json` model ([`McpServerConfig`], [`McpConfigFile`]);
//!   remote tokens are referenced by `auth_secret_ref` and never stored.
//! - [`policy`]: default-deny [`resolve_tool_policy`]; only tools with
//!   `read_only_hint == Some(true)` or an explicit user override auto-run.
//! - [`client`]: [`McpTransportClient`] abstraction and [`RmcpClientAdapter`]
//!   (stdio child processes spawned without a shell, Streamable HTTP with Bearer auth).
//! - [`pool`]: [`McpServerPool`] with a 10s call timeout and at most 3 automatic restarts.

#![warn(missing_docs)]

pub mod client;
pub mod config;
pub mod error;
pub mod policy;
pub mod pool;

#[doc(inline)]
pub use client::{
    McpConnector, McpToolCallResult, McpToolDescriptor, McpTransportClient, RmcpClientAdapter,
    RmcpConnector,
};
#[doc(inline)]
pub use config::{
    validate_server_url, McpConfigFile, McpServerConfig, McpTransportConfig, ToolPolicy,
    MCP_CONFIG_FILE_NAME, MCP_CONFIG_VERSION,
};
#[doc(inline)]
pub use error::{redact_bearer_tokens, redact_secret, McpError, REDACTED};
#[doc(inline)]
pub use policy::resolve_tool_policy;
#[doc(inline)]
pub use pool::{
    McpPoolConfig, McpServerPool, McpServerState, McpServerStatus, DEFAULT_CALL_TIMEOUT,
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_RESTARTS,
};
