//! Error type for the MCP host and secret redaction helpers.

use std::fmt;

/// Placeholder written in place of any redacted secret.
pub const REDACTED: &str = "[REDACTED]";

/// Errors produced by MCP configuration, transports, and the server pool.
///
/// Every message field is passed through [`redact_bearer_tokens`] when the
/// error is rendered with `Display` or `Debug`, and the pool additionally
/// strips the exact Bearer token of the server before constructing errors, so
/// secrets never reach logs, the UI, or SQLite.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum McpError {
    /// The server configuration or config file is invalid.
    #[error("invalid mcp config: {}", redact_bearer_tokens(.0))]
    InvalidConfig(String),
    /// The remote server URL is malformed, not `http`/`https`, or carries credentials.
    #[error("invalid mcp server url: {}", redact_bearer_tokens(.0))]
    InvalidUrl(String),
    /// The server requires a Bearer token (`auth_secret_ref` is set) but none was supplied.
    #[error("bearer token for mcp server {server_id} is missing from the secret store")]
    SecretMissing {
        /// Identifier of the server whose secret is missing.
        server_id: String,
    },
    /// Spawning, connecting to, or talking to the server transport failed.
    #[error("mcp connection to {server_id} failed: {}", redact_bearer_tokens(.message))]
    ConnectionFailed {
        /// Identifier of the affected server.
        server_id: String,
        /// Redacted failure description.
        message: String,
    },
    /// The tool is not advertised by the server.
    #[error("mcp tool {tool_name} not found on server {server_id}")]
    ToolNotFound {
        /// Identifier of the server.
        server_id: String,
        /// Requested tool name.
        tool_name: String,
    },
    /// The tool resolved to [`crate::ToolPolicy::Disabled`].
    #[error("mcp tool {tool_name} on server {server_id} is disabled")]
    ToolDisabled {
        /// Identifier of the server.
        server_id: String,
        /// Requested tool name.
        tool_name: String,
    },
    /// The operation did not finish within the configured timeout.
    #[error("mcp call to {server_id} timed out after {timeout_ms}ms")]
    Timeout {
        /// Identifier of the server.
        server_id: String,
        /// Timeout that elapsed, in milliseconds.
        timeout_ms: u64,
    },
    /// The server answered with a JSON-RPC error or an unexpected payload.
    #[error("mcp protocol error from {server_id}: {}", redact_bearer_tokens(.message))]
    Protocol {
        /// Identifier of the server.
        server_id: String,
        /// Redacted protocol error description.
        message: String,
    },
    /// The server crashed more often than the automatic restart budget allows.
    #[error("mcp server {server_id} crashed and exceeded the restart limit of {max_restarts}")]
    RestartLimitExceeded {
        /// Identifier of the server.
        server_id: String,
        /// Maximum number of automatic restarts that were allowed.
        max_restarts: u32,
    },
}

impl McpError {
    fn variant_name(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "InvalidConfig",
            Self::InvalidUrl(_) => "InvalidUrl",
            Self::SecretMissing { .. } => "SecretMissing",
            Self::ConnectionFailed { .. } => "ConnectionFailed",
            Self::ToolNotFound { .. } => "ToolNotFound",
            Self::ToolDisabled { .. } => "ToolDisabled",
            Self::Timeout { .. } => "Timeout",
            Self::Protocol { .. } => "Protocol",
            Self::RestartLimitExceeded { .. } => "RestartLimitExceeded",
        }
    }

    /// Returns a copy of this error with every occurrence of `secret` removed
    /// from its message fields.
    #[must_use]
    pub fn redacted(self, secret: Option<&str>) -> Self {
        match self {
            Self::InvalidConfig(message) => Self::InvalidConfig(redact_secret(&message, secret)),
            Self::InvalidUrl(message) => Self::InvalidUrl(redact_secret(&message, secret)),
            Self::ConnectionFailed { server_id, message } => Self::ConnectionFailed {
                server_id,
                message: redact_secret(&message, secret),
            },
            Self::Protocol { server_id, message } => Self::Protocol {
                server_id,
                message: redact_secret(&message, secret),
            },
            other => other,
        }
    }
}

impl fmt::Debug for McpError {
    /// Debug output reuses the redacted `Display` text so derived field dumps
    /// can never bypass redaction.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "McpError::{}({})", self.variant_name(), self)
    }
}

/// Removes `secret` (when non-empty) and any `Bearer <token>` credential from `text`.
///
/// # Examples
///
/// ```
/// use mcp_host::redact_secret;
///
/// let text = redact_secret("Authorization: Bearer abc123 key=s3cr3t", Some("s3cr3t"));
/// assert_eq!(text, "Authorization: Bearer [REDACTED] key=[REDACTED]");
/// ```
#[must_use]
pub fn redact_secret(text: &str, secret: Option<&str>) -> String {
    let replaced = match secret.map(str::trim) {
        Some(secret) if !secret.is_empty() => text.replace(secret, REDACTED),
        _ => text.to_owned(),
    };
    redact_bearer_tokens(&replaced)
}

/// Replaces the credential following every case-insensitive `Bearer` keyword in `text`.
#[must_use]
pub fn redact_bearer_tokens(text: &str) -> String {
    const KEYWORD: &str = "bearer";
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(found) = lower[cursor..].find(KEYWORD) {
        let keyword_end = cursor + found + KEYWORD.len();
        let rest = &text[keyword_end..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let token_start = keyword_end + spaces;
        let token_len = text[token_start..]
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | '}' | ']')
            })
            .unwrap_or(text.len() - token_start);
        let is_credential =
            spaces > 0 && token_len > 0 && !text[token_start..].starts_with(REDACTED);
        if is_credential {
            out.push_str(&text[cursor..token_start]);
            out.push_str(REDACTED);
            cursor = token_start + token_len;
        } else {
            out.push_str(&text[cursor..keyword_end]);
            cursor = keyword_end;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_tokens_case_insensitively() {
        assert_eq!(
            redact_bearer_tokens("bearer abc, BEARER xyz\"tail"),
            "bearer [REDACTED], BEARER [REDACTED]\"tail"
        );
        assert_eq!(redact_bearer_tokens("Bearer"), "Bearer");
        assert_eq!(redact_bearer_tokens("Bearer realm"), "Bearer [REDACTED]");
        assert_eq!(
            redact_bearer_tokens("Bearer [REDACTED]"),
            "Bearer [REDACTED]"
        );
        assert_eq!(redact_bearer_tokens("bearerless"), "bearerless");
        assert_eq!(
            redact_bearer_tokens("Tiếng Việt Bearer tok"),
            "Tiếng Việt Bearer [REDACTED]"
        );
    }

    #[test]
    fn empty_secret_is_ignored() {
        assert_eq!(redact_secret("abc", Some("")), "abc");
        assert_eq!(redact_secret("abc", Some("  ")), "abc");
    }
}
