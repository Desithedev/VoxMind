//! MCP server, tool policy, Ask AI turn, and proposal resolution IPC DTOs.

use std::collections::BTreeMap;

use core_types::{AskAiTurnState, CoachingCard, McpInvocationRecord, McpToolProposal};
use mcp_host::{
    McpServerConfig, McpServerState, McpServerStatus, McpToolDescriptor, McpTransportConfig,
    ToolPolicy,
};
use serde::{Deserialize, Serialize};
use specta::Type;

/// Execution policy selectable for an MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicyDto {
    /// Runs automatically without prompting (read-only tools only).
    AutoReadOnly,
    /// Prompts for one-tap user confirmation before execution (safe default).
    #[default]
    RequireApproval,
    /// Hidden from the LLM catalog and blocked from execution.
    Disabled,
}

impl From<ToolPolicy> for ToolPolicyDto {
    fn from(policy: ToolPolicy) -> Self {
        match policy {
            ToolPolicy::AutoReadOnly => Self::AutoReadOnly,
            ToolPolicy::RequireApproval => Self::RequireApproval,
            ToolPolicy::Disabled => Self::Disabled,
        }
    }
}

impl From<ToolPolicyDto> for ToolPolicy {
    fn from(policy: ToolPolicyDto) -> Self {
        match policy {
            ToolPolicyDto::AutoReadOnly => Self::AutoReadOnly,
            ToolPolicyDto::RequireApproval => Self::RequireApproval,
            ToolPolicyDto::Disabled => Self::Disabled,
        }
    }
}

/// Runtime connection status of a configured MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum McpServerStateDto {
    /// Configured on disk but not currently connected in the pool.
    #[default]
    Disconnected,
    /// Connected and serving MCP requests.
    Connected,
    /// Transport dropped; next request will attempt an automatic restart within budget.
    Crashed,
    /// Handshake failed or automatic restart budget was exhausted.
    Failed,
}

impl From<McpServerState> for McpServerStateDto {
    fn from(state: McpServerState) -> Self {
        match state {
            McpServerState::Connected => Self::Connected,
            McpServerState::Crashed => Self::Crashed,
            McpServerState::Failed => Self::Failed,
        }
    }
}

/// Sanitized MCP transport descriptor returned to the UI (never includes raw Bearer tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportDto {
    /// Local child process spawned directly without a shell over stdio.
    Stdio {
        /// Executable path or program name resolved via `PATH`.
        command: String,
        /// Verbatim command-line arguments passed to the child process.
        args: Vec<String>,
        /// Extra environment variables supplied to the child process.
        env: BTreeMap<String, String>,
    },
    /// Remote MCP server accessed via Streamable HTTP.
    StreamableHttp {
        /// Validated `http` or `https` endpoint URL without embedded credentials.
        url: String,
        /// Opaque OS keyring reference for the optional Bearer token.
        auth_secret_ref: Option<String>,
        /// Whether a Bearer token is currently stored in OS credential storage.
        has_auth_token: bool,
    },
}

/// Write-only MCP transport configuration accepted by `upsert_mcp_server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportInput {
    /// Local stdio child process settings.
    Stdio {
        /// Executable path or program name.
        command: String,
        /// Verbatim command-line arguments.
        args: Vec<String>,
        /// Extra environment variables.
        env: BTreeMap<String, String>,
    },
    /// Remote Streamable HTTP settings.
    StreamableHttp {
        /// Endpoint URL (`http` or `https` without userinfo credentials).
        url: String,
        /// Optional keyring reference key (defaults automatically when `auth_token` is provided).
        auth_secret_ref: Option<String>,
    },
}

/// Sanitized MCP tool descriptor with resolved effective policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpToolDescriptorDto {
    /// Owning MCP server identifier.
    pub server_id: String,
    /// Tool name advertised by the MCP server.
    pub tool_name: String,
    /// Optional human-readable description.
    pub description: Option<String>,
    /// JSON Schema of tool arguments serialized as JSON text.
    pub input_schema_json: String,
    /// Server-provided `readOnlyHint` annotation, if declared.
    pub read_only_hint: Option<bool>,
    /// Effective execution policy after applying default-deny rules and user overrides.
    pub effective_policy: ToolPolicyDto,
}

impl From<McpToolDescriptor> for McpToolDescriptorDto {
    fn from(tool: McpToolDescriptor) -> Self {
        Self {
            server_id: tool.server_id,
            tool_name: tool.tool_name,
            description: tool.description,
            input_schema_json: tool.input_schema_json,
            read_only_hint: tool.read_only_hint,
            effective_policy: tool.effective_policy.into(),
        }
    }
}

/// Sanitized MCP server configuration and live connection state returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpServerDto {
    /// Stable unique server identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled for live and pre-call use.
    pub enabled: bool,
    /// Optional server-wide default policy override.
    pub default_tool_policy: Option<ToolPolicyDto>,
    /// User-configured per-tool policy overrides keyed by tool name.
    pub tool_policies: BTreeMap<String, ToolPolicyDto>,
    /// Sanitized transport settings.
    pub transport: McpTransportDto,
    /// Whether a Bearer token is stored in OS credential storage for this server.
    pub has_auth_token: bool,
    /// Current pool connection state.
    pub state: McpServerStateDto,
    /// Number of automatic restarts since the last explicit connect.
    pub restart_count: u32,
    /// Most recent secret-redacted error message, if any.
    pub last_error: Option<String>,
    /// Cached tools discovered from this server, if connected.
    pub tools: Vec<McpToolDescriptorDto>,
}

impl McpServerDto {
    /// Builds a sanitized [`McpServerDto`] combining config, keyring presence, pool status, and tools.
    #[must_use]
    pub fn from_config_and_runtime(
        cfg: &McpServerConfig,
        has_auth_token: bool,
        status: Option<&McpServerStatus>,
        tools: Vec<McpToolDescriptor>,
    ) -> Self {
        let transport = match &cfg.transport {
            McpTransportConfig::Stdio { command, args, env } => McpTransportDto::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: env.clone(),
            },
            McpTransportConfig::StreamableHttp {
                url,
                auth_secret_ref,
            } => McpTransportDto::StreamableHttp {
                url: url.clone(),
                auth_secret_ref: auth_secret_ref.clone(),
                has_auth_token,
            },
        };
        let tool_policies = cfg
            .tool_policies
            .iter()
            .map(|(k, v)| (k.clone(), (*v).into()))
            .collect();
        let (state, restart_count, last_error) = match status {
            Some(st) => (st.state.into(), st.restart_count, st.last_error.clone()),
            None => (McpServerStateDto::Disconnected, 0, None),
        };
        Self {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            enabled: cfg.enabled,
            default_tool_policy: cfg.default_tool_policy.map(Into::into),
            tool_policies,
            transport,
            has_auth_token,
            state,
            restart_count,
            last_error,
            tools: tools.into_iter().map(Into::into).collect(),
        }
    }
}

/// Write-only payload for creating or updating an MCP server configuration.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UpsertMcpServerInput {
    /// Stable unique server identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled.
    pub enabled: bool,
    /// Optional server-wide default policy override.
    pub default_tool_policy: Option<ToolPolicyDto>,
    /// Per-tool policy overrides keyed by tool name.
    pub tool_policies: BTreeMap<String, ToolPolicyDto>,
    /// Transport settings (`stdio` or `streamable_http`).
    pub transport: McpTransportInput,
    /// Write-only Bearer token (`None` keeps existing token, `""` clears it).
    pub auth_token: Option<String>,
}

impl std::fmt::Debug for UpsertMcpServerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpsertMcpServerInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("default_tool_policy", &self.default_tool_policy)
            .field("tool_policies", &self.tool_policies)
            .field("transport", &self.transport)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// Result returned by `test_mcp_server` after attempting handshake and tool discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpServerTestResultDto {
    /// Identifier of the tested server.
    pub server_id: String,
    /// Whether connecting and listing tools succeeded.
    pub ok: bool,
    /// Resulting pool connection state.
    pub state: McpServerStateDto,
    /// Number of tools discovered on success.
    pub tool_count: u32,
    /// Discovered tools with resolved effective policies.
    pub tools: Vec<McpToolDescriptorDto>,
    /// Secret-redacted error message on failure.
    pub error: Option<String>,
}

/// Input payload for updating a single MCP tool's execution policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SetMcpToolPolicyInput {
    /// Target MCP server identifier.
    pub server_id: String,
    /// Target MCP tool name.
    pub tool_name: String,
    /// New execution policy (`auto_read_only`, `require_approval`, or `disabled`).
    pub policy: ToolPolicyDto,
}

/// Input payload for running an MCP tool manually during pre-call preparation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RunPreCallMcpToolInput {
    /// Target MCP server identifier.
    pub server_id: String,
    /// Target tool name to execute.
    pub tool_name: String,
    /// JSON object string representing tool arguments (empty or `"{}"` for none).
    pub arguments_json: String,
}

/// Response returned by `ask_ai_now`, capturing either completion or a tool-approval pause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AskAiTurnResponseDto {
    /// Unique identifier of this Ask AI turn.
    pub ask_id: String,
    /// Current Ask AI state (`completed` or `awaiting_tool_approval`).
    pub state: AskAiTurnState,
    /// Completed `ManualAnswer` card when the turn finished immediately.
    pub card: Option<CoachingCard>,
    /// Pending MCP tool proposal when the turn paused for one-tap approval.
    pub pending_proposal: Option<McpToolProposal>,
    /// Any `AutoReadOnly` MCP invocations executed during this turn slice.
    pub mcp_records: Vec<McpInvocationRecord>,
}

/// Response returned by `approve_mcp_tool` and `reject_mcp_tool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpProposalResolutionDto {
    /// Final persisted MCP invocation audit record (`completed`, `failed`, or `rejected`).
    pub record: McpInvocationRecord,
    /// Resumed Ask AI turn outcome when the proposal had paused an Ask AI request.
    pub resumed_ask_ai: Option<AskAiTurnResponseDto>,
}
