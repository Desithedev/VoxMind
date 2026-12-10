//! Public DTOs, request/response models, and client timeout configuration for [`crate::llm::HybridLlmClient`].

use std::time::Duration;

use serde::{Deserialize, Serialize};

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 90;
const DEFAULT_STREAM_IDLE_TIMEOUT_SECS: u64 = 60;

/// Wire protocol dialect spoken by an [`LlmProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderKind {
    /// OpenAI `/v1/chat/completions` compatible API (OpenAI, Gemini OpenAI endpoint, OpenRouter, Ollama, LM Studio).
    #[default]
    OpenAiCompatible,
    /// Anthropic native `/v1/messages` API (`x-api-key` and `anthropic-version: 2023-06-01`).
    AnthropicNative,
}

/// Configuration profile for a fast (live) or strong (post-call) LLM endpoint.
///
/// Raw API keys are never stored on [`LlmProfile`]; only an opaque [`Self::secret_ref`]
/// referencing the OS credential store is persisted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmProfile {
    /// Unique profile identifier (for example `"fast"` or `"strong"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Wire protocol dialect for this endpoint.
    pub provider: LlmProviderKind,
    /// Base HTTP or HTTPS endpoint URL without embedded credentials.
    pub base_url: String,
    /// Target model name requested from the provider.
    pub model: String,
    /// Opaque key reference in the OS credential store (never a raw API key).
    pub secret_ref: String,
    /// Sampling temperature (`0.0..=2.0`).
    pub temperature: f32,
    /// Maximum generated tokens per completion.
    pub max_tokens: u32,
}

impl Default for LlmProfile {
    fn default() -> Self {
        Self {
            id: "default".to_owned(),
            name: "Local Ollama".to_owned(),
            provider: LlmProviderKind::OpenAiCompatible,
            base_url: "http://localhost:11434/v1".to_owned(),
            model: "qwen2.5:7b".to_owned(),
            secret_ref: String::new(),
            temperature: 0.2,
            max_tokens: 2048,
        }
    }
}

/// Conversation role for a [`ChatMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    /// System instruction framing model behavior.
    System,
    /// User or pipeline input message.
    User,
    /// Prior assistant output message (plain text and/or tool calls).
    Assistant,
    /// Output returned by an invoked tool in a multi-turn tool-calling loop.
    Tool,
}

impl ChatRole {
    /// Returns the wire-format lowercase role identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

/// Schema definition of a callable tool passed to [`crate::llm::HybridLlmClient::complete_with_tools`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Tool name exposed to the model (must be non-empty).
    pub name: String,
    /// Concise human-readable description explaining when to call this tool.
    pub description: String,
    /// JSON Schema object describing the tool's input parameters.
    pub input_schema: serde_json::Value,
}

/// Single tool invocation requested by an LLM during a tool-enabled completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRequest {
    /// Provider-assigned identifier used to pair tool results back to this call.
    pub id: String,
    /// Name of the requested tool matching a [`ToolDefinition::name`].
    pub name: String,
    /// Parsed JSON arguments payload for the tool invocation.
    pub arguments: serde_json::Value,
}

/// Response returned by [`crate::llm::HybridLlmClient::complete_with_tools`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LlmToolResponse {
    /// Assistant text content, if any was emitted.
    pub content: Option<String>,
    /// Tool calls requested by the model (empty when the model returned a final answer).
    pub tool_calls: Vec<ToolCallRequest>,
    /// Provider stop or finish reason if reported (e.g. `"stop"`, `"tool_calls"`, `"tool_use"`).
    pub stop_reason: Option<String>,
}

impl LlmToolResponse {
    /// Returns `true` when the model requested at least one tool invocation.
    #[must_use]
    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }

    /// Returns the assistant text content, or an empty slice if none was present.
    #[must_use]
    pub fn text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

/// Single chat message in an [`LlmCompletionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Speaker role for this message.
    pub role: ChatRole,
    /// Plain-text content of the message.
    pub content: String,
    /// Provider tool call identifier when [`Self::role`] is [`ChatRole::Tool`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Tool calls emitted by the assistant when [`Self::role`] is [`ChatRole::Assistant`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRequest>,
}

impl ChatMessage {
    /// Constructs a [`ChatRole::System`] message.
    #[must_use]
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// Constructs a [`ChatRole::User`] message.
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// Constructs a [`ChatRole::Assistant`] text message.
    #[must_use]
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// Constructs a [`ChatRole::Assistant`] message that carries tool call requests.
    #[must_use]
    pub fn assistant_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<ToolCallRequest>,
    ) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            tool_call_id: None,
            tool_calls,
        }
    }

    /// Constructs a [`ChatRole::Tool`] result message paired with `tool_call_id`.
    #[must_use]
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.into(),
            tool_call_id: Some(tool_call_id.into()),
            tool_calls: Vec::new(),
        }
    }
}

/// Parameters for a single non-streaming or streaming LLM completion call.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LlmCompletionRequest {
    /// Ordered conversation messages sent to the model.
    pub messages: Vec<ChatMessage>,
    /// Optional JSON Schema enforcing structured JSON output in completion calls.
    pub json_schema: Option<serde_json::Value>,
    /// Optional schema name passed in OpenAI `response_format`.
    pub schema_name: Option<String>,
    /// Optional per-request temperature override.
    pub temperature: Option<f32>,
    /// Optional per-request max tokens override.
    pub max_tokens: Option<u32>,
}

impl LlmCompletionRequest {
    /// Creates a completion request with the given conversation messages.
    #[must_use]
    pub fn new(messages: Vec<ChatMessage>) -> Self {
        Self {
            messages,
            ..Self::default()
        }
    }

    /// Attaches a named JSON Schema for structured JSON output.
    #[must_use]
    pub fn with_json_schema(mut self, name: impl Into<String>, schema: serde_json::Value) -> Self {
        self.schema_name = Some(name.into());
        self.json_schema = Some(schema);
        self
    }

    /// Overrides the profile temperature for this request.
    #[must_use]
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Overrides the profile max token budget for this request.
    #[must_use]
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }
}

/// Timeout configuration for [`crate::llm::HybridLlmClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmClientConfig {
    /// TCP/TLS connection establishment timeout (default: 10 seconds).
    pub connect_timeout: Duration,
    /// Total timeout for non-streaming JSON or text completion requests (default: 90 seconds).
    pub request_timeout: Duration,
    /// Timeout waiting for initial response headers and between consecutive SSE stream chunks (default: 60 seconds).
    pub stream_idle_timeout: Duration,
}

impl Default for LlmClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            stream_idle_timeout: Duration::from_secs(DEFAULT_STREAM_IDLE_TIMEOUT_SECS),
        }
    }
}
