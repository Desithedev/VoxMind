//! Default-deny MCP tool execution policy.

use core_types::McpInvocationStatus;

use crate::config::ToolPolicy;

/// Resolves the effective execution policy of a tool.
///
/// Precedence, highest first:
/// 1. `tool_override`: a per-tool policy chosen by the user.
/// 2. `server_default`: a server-wide policy chosen by the user.
/// 3. `read_only_hint == Some(true)` from the server annotations yields
///    [`ToolPolicy::AutoReadOnly`].
/// 4. Everything else (`None` or `Some(false)`) yields
///    [`ToolPolicy::RequireApproval`], so unknown or mutating tools never run
///    in the background without the user opting in.
///
/// # Examples
///
/// ```
/// use mcp_host::{resolve_tool_policy, ToolPolicy};
///
/// assert_eq!(resolve_tool_policy(None, None, None), ToolPolicy::RequireApproval);
/// assert_eq!(resolve_tool_policy(Some(true), None, None), ToolPolicy::AutoReadOnly);
/// assert_eq!(
///     resolve_tool_policy(Some(true), None, Some(ToolPolicy::Disabled)),
///     ToolPolicy::Disabled
/// );
/// ```
#[must_use]
pub fn resolve_tool_policy(
    read_only_hint: Option<bool>,
    server_default: Option<ToolPolicy>,
    tool_override: Option<ToolPolicy>,
) -> ToolPolicy {
    if let Some(policy) = tool_override {
        return policy;
    }
    if let Some(policy) = server_default {
        return policy;
    }
    match read_only_hint {
        Some(true) => ToolPolicy::AutoReadOnly,
        Some(false) | None => ToolPolicy::RequireApproval,
    }
}

impl ToolPolicy {
    /// Status an invocation of a tool with this policy starts in, or `None`
    /// when the tool is [`ToolPolicy::Disabled`] and must not be invoked.
    #[must_use]
    pub fn initial_invocation_status(self) -> Option<McpInvocationStatus> {
        match self {
            Self::AutoReadOnly => Some(McpInvocationStatus::AutoRunning),
            Self::RequireApproval => Some(McpInvocationStatus::Proposed),
            Self::Disabled => None,
        }
    }

    /// Whether the tool may run without an explicit user approval.
    #[must_use]
    pub fn allows_auto_run(self) -> bool {
        matches!(self, Self::AutoReadOnly)
    }
}
