//! Strategy trait abstracting provider-specific LLM HTTP/SSE wire protocols.

use reqwest::header::HeaderMap;
use url::Url;

use crate::error::{redact_secret, AgentError};

use super::anthropic::AnthropicNativeAdapter;
use super::openai::OpenAiCompatibleAdapter;
use super::types::{
    LlmCompletionRequest, LlmProfile, LlmProviderKind, LlmToolResponse, ToolDefinition,
};

/// Action emitted by an [`LlmProtocolAdapter`] when decoding a single SSE event payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamAction {
    /// Incremental assistant text delta.
    Delta(String),
    /// Terminal stream completion signal (`[DONE]` or `message_stop`).
    Done,
}

/// Strategy trait encapsulating provider-specific URL routing, authentication headers,
/// request body serialization, completion/tool response parsing, and SSE event decoding.
///
/// New LLM wire protocols can be plugged in by implementing this trait without modifying
/// [`crate::llm::HybridLlmClient`].
pub trait LlmProtocolAdapter: Send + Sync {
    /// Resolves the completion endpoint URL from a validated base URL.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidUrl`] if `base_url` is malformed or disallowed.
    fn resolve_endpoint_url(&self, base_url: &str) -> Result<Url, AgentError>;

    /// Builds provider-specific HTTP request headers (including auth and protocol version).
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidConfig`] if required credentials are missing or invalid.
    fn build_headers(&self, api_key: &str) -> Result<HeaderMap, AgentError>;

    /// Serializes the JSON request payload for this wire protocol.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidConfig`] if the message sequence violates provider constraints.
    #[allow(clippy::too_many_arguments)]
    fn build_payload(
        &self,
        profile: &LlmProfile,
        request: &LlmCompletionRequest,
        temperature: f32,
        max_tokens: u32,
        stream: bool,
        json_mode: bool,
        tools: &[ToolDefinition],
    ) -> Result<serde_json::Value, AgentError>;

    /// Extracts plain assistant text from a non-streaming response JSON envelope.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidJson`] if the envelope reports an error or lacks text content.
    fn extract_completion_text(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<String, AgentError>;

    /// Extracts assistant text and/or tool calls from a tool-enabled response JSON envelope.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidJson`] if the envelope reports an error or malformed tool calls.
    fn extract_tool_response(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<LlmToolResponse, AgentError>;

    /// Parses a single SSE event's `data` field into an optional [`StreamAction`].
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::StreamParse`] if the SSE chunk is malformed or reports a stream error.
    fn parse_sse_event(
        &self,
        event_name: Option<&str>,
        data: &str,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError>;
}

static OPENAI_ADAPTER: OpenAiCompatibleAdapter = OpenAiCompatibleAdapter;
static ANTHROPIC_ADAPTER: AnthropicNativeAdapter = AnthropicNativeAdapter;

/// Returns the built-in [`LlmProtocolAdapter`] corresponding to `provider`.
#[must_use]
pub fn adapter_for_provider(provider: LlmProviderKind) -> &'static dyn LlmProtocolAdapter {
    match provider {
        LlmProviderKind::OpenAiCompatible => &OPENAI_ADAPTER,
        LlmProviderKind::AnthropicNative => &ANTHROPIC_ADAPTER,
    }
}

pub(super) fn check_error_envelope(
    envelope: &serde_json::Value,
    api_key: &str,
) -> Result<(), AgentError> {
    if let Some(err_obj) = envelope.get("error").filter(|v| !v.is_null()) {
        let msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| err_obj.to_string());
        return Err(AgentError::InvalidJson(redact_secret(
            &format!("provider returned error payload: {msg}"),
            api_key,
        )));
    }
    Ok(())
}
