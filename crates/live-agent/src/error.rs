//! Error types and API key redaction helpers for [`crate::HybridLlmClient`],
//! [`crate::LiveOrchestrator`], and [`crate::PostCallSummarizer`].

use thiserror::Error;

const REDACTED_MARKER: &str = "[redacted]";

/// Redacts all occurrences of `secret` (including trimmed and JSON-escaped forms) from
/// diagnostic text before constructing errors or log messages.
#[must_use]
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }

    let mut sanitized = text.replace(secret, REDACTED_MARKER);
    let trimmed = secret.trim();
    if !trimmed.is_empty() && trimmed != secret {
        sanitized = sanitized.replace(trimmed, REDACTED_MARKER);
    }

    if let Ok(json_quoted) = serde_json::to_string(secret) {
        if let Some(escaped) = json_quoted
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
        {
            if !escaped.is_empty() && escaped != secret && escaped != trimmed {
                sanitized = sanitized.replace(escaped, REDACTED_MARKER);
            }
        }
    }

    sanitized
}

/// Errors returned by [`crate::HybridLlmClient`], [`crate::PostCallSummarizer`], and URL/profile validation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AgentError {
    /// Invalid or unsupported LLM endpoint URL.
    #[error("invalid LLM URL: {0}")]
    InvalidUrl(String),

    /// Invalid LLM profile, completion request, or summarizer configuration.
    #[error("invalid LLM configuration: {0}")]
    InvalidConfig(String),

    /// HTTP transport or streaming connection failure (API keys redacted).
    #[error("HTTP request failed: {0}")]
    Http(String),

    /// Non-success HTTP status returned by the LLM provider (API keys redacted).
    #[error("LLM provider returned HTTP {status}: {message}")]
    HttpStatus {
        /// HTTP status code returned by the provider.
        status: u16,
        /// Truncated and redacted error response payload.
        message: String,
    },

    /// Request or SSE stream read exceeded its configured timeout.
    #[error("LLM request timed out after {0}s")]
    Timeout(u64),

    /// SSE framing, UTF-8 decoding, or provider stream event parsing failure.
    #[error("invalid SSE stream payload: {0}")]
    StreamParse(String),

    /// JSON serialization or structured output parsing failure.
    #[error("invalid JSON payload: {0}")]
    InvalidJson(String),

    /// Post-call summarization failed due to invalid inputs or missing summary content.
    #[error("summarization failed: {0}")]
    Summarization(String),

    /// Underlying MCP server or tool execution failed (Bearer tokens redacted).
    #[error("MCP invocation failed: {0}")]
    Mcp(String),

    /// Requested MCP tool proposal ID was not found or has already been resolved.
    #[error("unknown MCP proposal `{0}`")]
    ProposalNotFound(String),
}

impl From<mcp_host::McpError> for AgentError {
    fn from(err: mcp_host::McpError) -> Self {
        Self::Mcp(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secret_scrubs_raw_trimmed_and_json_escaped_values() {
        let raw = "auth failed for Bearer sk-secret\"123 and sk-secret\\\"123";
        let scrubbed = redact_secret(raw, "sk-secret\"123");
        assert!(!scrubbed.contains("sk-secret\"123"));
        assert!(!scrubbed.contains("sk-secret\\\"123"));
        assert!(scrubbed.contains(REDACTED_MARKER));
    }

    #[test]
    fn redact_secret_handles_empty_secret_without_mutation() {
        let input = "normal diagnostic message";
        assert_eq!(redact_secret(input, ""), input);
    }
}
