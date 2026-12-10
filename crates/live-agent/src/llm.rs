//! Hybrid LLM HTTP client supporting OpenAI-compatible endpoints and native Anthropic Messages
//! over both non-streaming JSON and fragmented TCP Server-Sent Events (SSE).

use std::fmt;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use url::Url;

use crate::error::{redact_secret, AgentError};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const HEADER_ANTHROPIC_API_KEY: &str = "x-api-key";
const HEADER_ANTHROPIC_VERSION: &str = "anthropic-version";

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 90;
const DEFAULT_STREAM_IDLE_TIMEOUT_SECS: u64 = 60;
const STREAM_CHANNEL_CAPACITY: usize = 64;
const MAX_ERROR_BODY_BYTES: usize = 2048;
const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;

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

/// Schema definition of a callable tool passed to [`HybridLlmClient::complete_with_tools`].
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

/// Response returned by [`HybridLlmClient::complete_with_tools`].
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

/// Timeout configuration for [`HybridLlmClient`].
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

/// Validates that `raw_url` uses `http` or `https`, contains a host, and embeds no credentials.
///
/// # Errors
///
/// Returns [`AgentError::InvalidUrl`] if `raw_url` is empty, malformed, uses a disallowed scheme,
/// lacks a host, or embeds a username or password.
pub fn validate_base_url(raw_url: &str) -> Result<Url, AgentError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidUrl(
            "LLM base URL must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed)
        .map_err(|err| AgentError::InvalidUrl(format!("malformed LLM base URL: {err}")))?;

    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(AgentError::InvalidUrl(format!(
                "unsupported URL scheme `{scheme}`, expected http or https"
            )));
        }
    }

    if !parsed.has_host() || parsed.host_str().is_none() {
        return Err(AgentError::InvalidUrl(
            "LLM base URL must include a host".to_owned(),
        ));
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AgentError::InvalidUrl(
            "LLM base URL must not embed credentials".to_owned(),
        ));
    }

    Ok(parsed)
}

/// Strips markdown ```` ```json ... ``` ```` or ```` ``` ... ``` ```` code fences and optional
/// `<think>...</think>` preambles commonly emitted by local Ollama models.
#[must_use]
pub fn strip_json_code_fence(raw: &str) -> &str {
    let mut text = raw.trim().trim_start_matches('\u{FEFF}').trim();

    if text.starts_with("<think>") {
        if let Some(end_idx) = text.find("</think>") {
            text = text[end_idx + "</think>".len()..].trim();
        }
    }

    if let Some(fenced) = extract_fenced_block(text) {
        return fenced;
    }

    text
}

fn extract_fenced_block(text: &str) -> Option<&str> {
    if text.starts_with("```") {
        let after_open = text.find('\n').map(|idx| &text[idx + 1..])?;
        return Some(slice_before_closing_fence(after_open));
    }

    // Only search for an embedded fence when text does not already begin with JSON.
    if text.starts_with('{') || text.starts_with('[') {
        return None;
    }

    let fence_start = text.find("```")?;
    let after_open = text[fence_start..]
        .find('\n')
        .map(|idx| &text[fence_start + idx + 1..])?;
    Some(slice_before_closing_fence(after_open))
}

fn slice_before_closing_fence(body: &str) -> &str {
    let mut line_start = 0usize;
    for segment in body.split_inclusive('\n') {
        let trimmed = segment.trim();
        if trimmed.starts_with("```") {
            return body[..line_start].trim();
        }
        line_start += segment.len();
    }

    let trimmed = body.trim();
    if let Some(stripped) = trimmed.strip_suffix("```") {
        return stripped.trim();
    }
    trimmed
}

fn parse_json_with_fence_strip(raw: &str, api_key: &str) -> Result<serde_json::Value, AgentError> {
    let cleaned = strip_json_code_fence(raw);

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(cleaned) {
        return Ok(value);
    }

    if let Some(slice) = extract_balanced_json(cleaned) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(slice) {
            return Ok(value);
        }
    }

    let err = serde_json::from_str::<serde_json::Value>(cleaned)
        .err()
        .map(|e| redact_secret(&e.to_string(), api_key))
        .unwrap_or_else(|| "response content is not valid JSON".to_owned());
    Err(AgentError::InvalidJson(format!(
        "model output is not valid JSON: {err}"
    )))
}

fn extract_balanced_json(text: &str) -> Option<&str> {
    let (start_idx, open_ch, close_ch) = text.char_indices().find_map(|(idx, ch)| match ch {
        '{' => Some((idx, '{', '}')),
        '[' => Some((idx, '[', ']')),
        _ => None,
    })?;

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (rel_idx, ch) in text[start_idx..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
        } else if ch == open_ch {
            depth += 1;
        } else if ch == close_ch {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let end = start_idx + rel_idx + ch.len_utf8();
                return Some(text[start_idx..end].trim());
            }
        }
    }

    None
}

/// Asynchronous HTTP client unifying OpenAI-compatible and Anthropic native LLM calls.
#[derive(Clone)]
pub struct HybridLlmClient {
    http: reqwest::Client,
    config: LlmClientConfig,
}

impl fmt::Debug for HybridLlmClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridLlmClient")
            .field("connect_timeout", &self.config.connect_timeout)
            .field("request_timeout", &self.config.request_timeout)
            .field("stream_idle_timeout", &self.config.stream_idle_timeout)
            .finish_non_exhaustive()
    }
}

impl HybridLlmClient {
    /// Creates a [`HybridLlmClient`] using [`LlmClientConfig::default`].
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::Http`] if the underlying `reqwest` TLS client fails to initialize.
    pub fn new() -> Result<Self, AgentError> {
        Self::with_config(LlmClientConfig::default())
    }

    /// Creates a [`HybridLlmClient`] with explicit connect, request, and stream idle timeouts.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidConfig`] if any configured timeout duration is zero
    /// - [`AgentError::Http`] if the underlying `reqwest` client fails to initialize
    pub fn with_config(config: LlmClientConfig) -> Result<Self, AgentError> {
        if config.connect_timeout.is_zero()
            || config.request_timeout.is_zero()
            || config.stream_idle_timeout.is_zero()
        {
            return Err(AgentError::InvalidConfig(
                "client timeouts must be greater than zero".to_owned(),
            ));
        }

        let http = reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|err| AgentError::Http(format!("failed to build HTTP client: {err}")))?;

        Ok(Self { http, config })
    }

    /// Executes a non-streaming completion call and parses the model output as JSON.
    ///
    /// Strips markdown ```` ```json ... ``` ```` code fences emitted by Ollama or local models
    /// before deserializing into [`serde_json::Value`].
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidUrl`] if `profile.base_url` is invalid or uses an unsupported scheme
    /// - [`AgentError::InvalidConfig`] if profile or request parameters are invalid
    /// - [`AgentError::Timeout`] if the request exceeds [`LlmClientConfig::request_timeout`]
    /// - [`AgentError::Http`] or [`AgentError::HttpStatus`] (with `api_key` redacted) on network or HTTP errors
    /// - [`AgentError::InvalidJson`] if the provider response or model content is not valid JSON
    pub async fn complete_json(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
    ) -> Result<serde_json::Value, AgentError> {
        let raw_text = self
            .complete_internal(profile, api_key, request, true)
            .await?;
        parse_json_with_fence_strip(&raw_text, api_key)
    }

    /// Parses raw model text into JSON after stripping optional markdown code fences.
    pub(crate) fn parse_json_payload(
        raw: &str,
        api_key: &str,
    ) -> Result<serde_json::Value, AgentError> {
        parse_json_with_fence_strip(raw, api_key)
    }

    /// Executes a non-streaming completion call and returns the raw assistant text response.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidUrl`] if `profile.base_url` is invalid
    /// - [`AgentError::InvalidConfig`] if profile or request parameters are invalid
    /// - [`AgentError::Timeout`] if the request exceeds [`LlmClientConfig::request_timeout`]
    /// - [`AgentError::Http`] or [`AgentError::HttpStatus`] (with `api_key` redacted) on network or HTTP errors
    /// - [`AgentError::InvalidJson`] if the provider response envelope is malformed
    pub async fn complete_text(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
    ) -> Result<String, AgentError> {
        self.complete_internal(profile, api_key, request, false)
            .await
    }

    /// Executes a non-streaming completion with optional function/tool definitions, returning
    /// assistant text and/or parsed tool calls for both [`LlmProviderKind::OpenAiCompatible`]
    /// (`tools` / `tool_calls`) and [`LlmProviderKind::AnthropicNative`] (`tools` / `tool_use`).
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidUrl`] if `profile.base_url` is invalid or embeds credentials
    /// - [`AgentError::InvalidConfig`] if profile, request, or tool definitions are invalid
    /// - [`AgentError::Timeout`] if the request exceeds [`LlmClientConfig::request_timeout`]
    /// - [`AgentError::Http`] or [`AgentError::HttpStatus`] (with `api_key` redacted) on network or HTTP errors
    /// - [`AgentError::InvalidJson`] if the provider response envelope or tool arguments are malformed
    pub async fn complete_with_tools(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
        tools: &[ToolDefinition],
    ) -> Result<LlmToolResponse, AgentError> {
        let envelope = self
            .send_json_request(profile, api_key, request, false, tools)
            .await?;
        extract_tool_response(profile.provider, &envelope, api_key)
    }

    /// Starts an SSE streaming chat completion and returns a bounded receiver yielding delta text chunks.
    ///
    /// Handles TCP reads split across SSE line boundaries or multi-byte UTF-8 sequences cleanly.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidUrl`] if `profile.base_url` is invalid
    /// - [`AgentError::InvalidConfig`] if profile or request parameters are invalid
    /// - [`AgentError::Timeout`] if opening the stream exceeds [`LlmClientConfig::stream_idle_timeout`]
    /// - [`AgentError::Http`] or [`AgentError::HttpStatus`] (with `api_key` redacted) if the initial HTTP handshake fails
    pub async fn stream_chat(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
    ) -> Result<mpsc::Receiver<Result<String, AgentError>>, AgentError> {
        let (url, headers, payload) = prepare_request(profile, api_key, request, true, false, &[])?;

        let send_fut = self.http.post(url).headers(headers).json(&payload).send();
        let response = tokio::time::timeout(self.config.stream_idle_timeout, send_fut)
            .await
            .map_err(|_| AgentError::Timeout(duration_secs_ceil(self.config.stream_idle_timeout)))?
            .map_err(|err| map_reqwest_err(&err, api_key, self.config.stream_idle_timeout))?;

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body_snippet(response, self.config.stream_idle_timeout).await;
            return Err(AgentError::HttpStatus {
                status: status.as_u16(),
                message: format_status_message(&body, api_key),
            });
        }

        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let provider = profile.provider;
        let idle_timeout = self.config.stream_idle_timeout;
        let secret_owned = api_key.to_owned();

        tokio::spawn(async move {
            drive_sse_stream(response, provider, idle_timeout, &secret_owned, tx).await;
        });

        Ok(rx)
    }

    async fn complete_internal(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
        json_mode: bool,
    ) -> Result<String, AgentError> {
        let envelope = self
            .send_json_request(profile, api_key, request, json_mode, &[])
            .await?;
        extract_completion_text(profile.provider, &envelope, api_key)
    }

    async fn send_json_request(
        &self,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
        json_mode: bool,
        tools: &[ToolDefinition],
    ) -> Result<serde_json::Value, AgentError> {
        let (url, headers, payload) =
            prepare_request(profile, api_key, request, false, json_mode, tools)?;

        let send_fut = self
            .http
            .post(url)
            .headers(headers)
            .timeout(self.config.request_timeout)
            .json(&payload)
            .send();

        let response = tokio::time::timeout(self.config.request_timeout, send_fut)
            .await
            .map_err(|_| AgentError::Timeout(duration_secs_ceil(self.config.request_timeout)))?
            .map_err(|err| map_reqwest_err(&err, api_key, self.config.request_timeout))?;

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body_snippet(response, self.config.request_timeout).await;
            return Err(AgentError::HttpStatus {
                status: status.as_u16(),
                message: format_status_message(&body, api_key),
            });
        }

        let bytes = tokio::time::timeout(self.config.request_timeout, response.bytes())
            .await
            .map_err(|_| AgentError::Timeout(duration_secs_ceil(self.config.request_timeout)))?
            .map_err(|err| map_reqwest_err(&err, api_key, self.config.request_timeout))?;

        serde_json::from_slice(&bytes).map_err(|err| {
            AgentError::InvalidJson(redact_secret(
                &format!("failed to decode LLM JSON response: {err}"),
                api_key,
            ))
        })
    }
}

fn prepare_request(
    profile: &LlmProfile,
    api_key: &str,
    request: &LlmCompletionRequest,
    stream: bool,
    json_mode: bool,
    tools: &[ToolDefinition],
) -> Result<(Url, HeaderMap, serde_json::Value), AgentError> {
    if profile.model.trim().is_empty() {
        return Err(AgentError::InvalidConfig(
            "LLM model name must not be empty".to_owned(),
        ));
    }
    if request.messages.is_empty() {
        return Err(AgentError::InvalidConfig(
            "completion request must contain at least one message".to_owned(),
        ));
    }
    for tool in tools {
        if tool.name.trim().is_empty() {
            return Err(AgentError::InvalidConfig(
                "tool definition name must not be empty".to_owned(),
            ));
        }
    }

    let temperature = request.temperature.unwrap_or(profile.temperature);
    if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
        return Err(AgentError::InvalidConfig(
            "temperature must be a finite value between 0.0 and 2.0".to_owned(),
        ));
    }

    let max_tokens = request.max_tokens.unwrap_or(profile.max_tokens);
    if max_tokens == 0 {
        return Err(AgentError::InvalidConfig(
            "max_tokens must be greater than zero".to_owned(),
        ));
    }

    let url = resolve_endpoint_url(&profile.base_url, profile.provider)?;
    let headers = build_headers(profile.provider, api_key)?;
    let payload = build_payload(
        profile,
        request,
        temperature,
        max_tokens,
        stream,
        json_mode,
        tools,
    )?;

    Ok((url, headers, payload))
}

fn resolve_endpoint_url(base_url: &str, provider: LlmProviderKind) -> Result<Url, AgentError> {
    let mut url = validate_base_url(base_url)?;
    let trimmed_path = url.path().trim_end_matches('/');

    let resolved_path = match provider {
        LlmProviderKind::OpenAiCompatible => {
            if trimmed_path.ends_with("/chat/completions") {
                trimmed_path.to_owned()
            } else if trimmed_path.is_empty() {
                "/v1/chat/completions".to_owned()
            } else {
                format!("{trimmed_path}/chat/completions")
            }
        }
        LlmProviderKind::AnthropicNative => {
            if trimmed_path.ends_with("/messages") {
                trimmed_path.to_owned()
            } else if trimmed_path.is_empty() {
                "/v1/messages".to_owned()
            } else {
                format!("{trimmed_path}/messages")
            }
        }
    };

    url.set_path(&resolved_path);
    Ok(url)
}

fn build_headers(provider: LlmProviderKind, api_key: &str) -> Result<HeaderMap, AgentError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    let trimmed_key = api_key.trim();
    match provider {
        LlmProviderKind::OpenAiCompatible => {
            if !trimmed_key.is_empty() {
                let bearer = format!("Bearer {trimmed_key}");
                let value = HeaderValue::from_str(&bearer).map_err(|_| {
                    AgentError::InvalidConfig(
                        "API key contains characters disallowed in HTTP headers".to_owned(),
                    )
                })?;
                headers.insert(AUTHORIZATION, value);
            }
        }
        LlmProviderKind::AnthropicNative => {
            if trimmed_key.is_empty() {
                return Err(AgentError::InvalidConfig(
                    "Anthropic provider requires a non-empty API key".to_owned(),
                ));
            }
            let key_value = HeaderValue::from_str(trimmed_key).map_err(|_| {
                AgentError::InvalidConfig(
                    "API key contains characters disallowed in HTTP headers".to_owned(),
                )
            })?;
            headers.insert(HEADER_ANTHROPIC_API_KEY, key_value);
            headers.insert(
                HEADER_ANTHROPIC_VERSION,
                HeaderValue::from_static(ANTHROPIC_VERSION),
            );
        }
    }

    Ok(headers)
}

fn build_payload(
    profile: &LlmProfile,
    request: &LlmCompletionRequest,
    temperature: f32,
    max_tokens: u32,
    stream: bool,
    json_mode: bool,
    tools: &[ToolDefinition],
) -> Result<serde_json::Value, AgentError> {
    match profile.provider {
        LlmProviderKind::OpenAiCompatible => {
            let messages: Vec<serde_json::Value> = request
                .messages
                .iter()
                .map(|m| match m.role {
                    ChatRole::System | ChatRole::User => serde_json::json!({
                        "role": m.role.as_str(),
                        "content": m.content,
                    }),
                    ChatRole::Assistant => {
                        if m.tool_calls.is_empty() {
                            serde_json::json!({
                                "role": "assistant",
                                "content": m.content,
                            })
                        } else {
                            let wire_calls: Vec<serde_json::Value> = m
                                .tool_calls
                                .iter()
                                .map(|tc| {
                                    serde_json::json!({
                                        "id": tc.id,
                                        "type": "function",
                                        "function": {
                                            "name": tc.name,
                                            "arguments": tc.arguments.to_string(),
                                        }
                                    })
                                })
                                .collect();
                            let content_val = if m.content.is_empty() {
                                serde_json::Value::Null
                            } else {
                                serde_json::Value::String(m.content.clone())
                            };
                            serde_json::json!({
                                "role": "assistant",
                                "content": content_val,
                                "tool_calls": wire_calls,
                            })
                        }
                    }
                    ChatRole::Tool => serde_json::json!({
                        "role": "tool",
                        "tool_call_id": m.tool_call_id.as_deref().unwrap_or_default(),
                        "content": m.content,
                    }),
                })
                .collect();

            let mut body = serde_json::json!({
                "model": profile.model,
                "messages": messages,
                "temperature": temperature,
                "max_tokens": max_tokens,
                "stream": stream,
            });

            if !tools.is_empty() {
                let wire_tools: Vec<serde_json::Value> = tools
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": normalize_tool_schema(&t.input_schema),
                            }
                        })
                    })
                    .collect();
                body["tools"] = serde_json::Value::Array(wire_tools);
                body["tool_choice"] = serde_json::Value::String("auto".to_owned());
            }

            if let Some(schema) = &request.json_schema {
                let schema_name = request
                    .schema_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("structured_output");
                body["response_format"] = serde_json::json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": schema_name,
                        "strict": true,
                        "schema": schema,
                    }
                });
            } else if json_mode {
                body["response_format"] = serde_json::json!({
                    "type": "json_object"
                });
            }

            Ok(body)
        }
        LlmProviderKind::AnthropicNative => {
            let mut system_parts = Vec::new();
            let mut chat_messages: Vec<serde_json::Value> = Vec::new();
            let mut pending_tool_results: Vec<serde_json::Value> = Vec::new();

            let flush_tool_results =
                |pending: &mut Vec<serde_json::Value>, out: &mut Vec<serde_json::Value>| {
                    if !pending.is_empty() {
                        let blocks = std::mem::take(pending);
                        out.push(serde_json::json!({
                            "role": "user",
                            "content": blocks,
                        }));
                    }
                };

            for msg in &request.messages {
                match msg.role {
                    ChatRole::System => {
                        if !msg.content.trim().is_empty() {
                            system_parts.push(msg.content.trim().to_owned());
                        }
                    }
                    ChatRole::Tool => {
                        pending_tool_results.push(serde_json::json!({
                            "type": "tool_result",
                            "tool_use_id": msg.tool_call_id.as_deref().unwrap_or_default(),
                            "content": msg.content,
                        }));
                    }
                    ChatRole::User => {
                        flush_tool_results(&mut pending_tool_results, &mut chat_messages);
                        chat_messages.push(serde_json::json!({
                            "role": "user",
                            "content": msg.content,
                        }));
                    }
                    ChatRole::Assistant => {
                        flush_tool_results(&mut pending_tool_results, &mut chat_messages);
                        if msg.tool_calls.is_empty() {
                            chat_messages.push(serde_json::json!({
                                "role": "assistant",
                                "content": msg.content,
                            }));
                        } else {
                            let mut blocks = Vec::with_capacity(msg.tool_calls.len() + 1);
                            if !msg.content.trim().is_empty() {
                                blocks.push(serde_json::json!({
                                    "type": "text",
                                    "text": msg.content,
                                }));
                            }
                            for tc in &msg.tool_calls {
                                blocks.push(serde_json::json!({
                                    "type": "tool_use",
                                    "id": tc.id,
                                    "name": tc.name,
                                    "input": tc.arguments,
                                }));
                            }
                            chat_messages.push(serde_json::json!({
                                "role": "assistant",
                                "content": blocks,
                            }));
                        }
                    }
                }
            }
            flush_tool_results(&mut pending_tool_results, &mut chat_messages);

            if chat_messages.is_empty() {
                return Err(AgentError::InvalidConfig(
                    "Anthropic requests require at least one user or assistant message".to_owned(),
                ));
            }

            if json_mode {
                if let Some(schema) = &request.json_schema {
                    system_parts.push(format!(
                        "Respond with strictly valid JSON matching this schema and nothing else:\n{schema}"
                    ));
                } else {
                    system_parts.push(
                        "Respond with strictly valid JSON only and no surrounding commentary."
                            .to_owned(),
                    );
                }
            }

            let mut body = serde_json::json!({
                "model": profile.model,
                "max_tokens": max_tokens,
                "temperature": temperature,
                "stream": stream,
                "messages": chat_messages,
            });

            if !tools.is_empty() {
                let wire_tools: Vec<serde_json::Value> = tools
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": normalize_tool_schema(&t.input_schema),
                        })
                    })
                    .collect();
                body["tools"] = serde_json::Value::Array(wire_tools);
            }

            if !system_parts.is_empty() {
                body["system"] = serde_json::Value::String(system_parts.join("\n\n"));
            }

            Ok(body)
        }
    }
}

fn normalize_tool_schema(schema: &serde_json::Value) -> serde_json::Value {
    match schema {
        serde_json::Value::Object(map) if !map.is_empty() => schema.clone(),
        _ => serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

fn extract_tool_response(
    provider: LlmProviderKind,
    envelope: &serde_json::Value,
    api_key: &str,
) -> Result<LlmToolResponse, AgentError> {
    if let Some(err_obj) = envelope.get("error") {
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

    match provider {
        LlmProviderKind::OpenAiCompatible => {
            let choice = envelope
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .ok_or_else(|| {
                    AgentError::InvalidJson("missing choices[0] in OpenAI response".to_owned())
                })?;
            let message = choice.get("message").ok_or_else(|| {
                AgentError::InvalidJson("missing choices[0].message in OpenAI response".to_owned())
            })?;
            let stop_reason = choice
                .get("finish_reason")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);

            let content = extract_openai_message_text(&message["content"]);

            let mut tool_calls = Vec::new();
            if let Some(raw_calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
                for (idx, item) in raw_calls.iter().enumerate() {
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("call_{idx}"));
                    let func = item.get("function").unwrap_or(item);
                    let name = func
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AgentError::InvalidJson(
                                "OpenAI tool_call missing function.name".to_owned(),
                            )
                        })?
                        .to_owned();
                    let arguments = parse_tool_arguments(func.get("arguments"), api_key)?;
                    tool_calls.push(ToolCallRequest {
                        id,
                        name,
                        arguments,
                    });
                }
            }

            if content.is_none() && tool_calls.is_empty() {
                return Err(AgentError::InvalidJson(
                    "OpenAI tool response contained neither content nor tool_calls".to_owned(),
                ));
            }

            Ok(LlmToolResponse {
                content,
                tool_calls,
                stop_reason,
            })
        }
        LlmProviderKind::AnthropicNative => {
            let Some(blocks) = envelope.get("content").and_then(|c| c.as_array()) else {
                return Err(AgentError::InvalidJson(
                    "missing content array in Anthropic response".to_owned(),
                ));
            };
            let stop_reason = envelope
                .get("stop_reason")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);

            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
            for (idx, block) in blocks.iter().enumerate() {
                match block.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                            if !text.is_empty() {
                                text_parts.push(text);
                            }
                        }
                    }
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("toolu_{idx}"));
                        let name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                AgentError::InvalidJson(
                                    "Anthropic tool_use block missing name".to_owned(),
                                )
                            })?
                            .to_owned();
                        let arguments = parse_tool_arguments(block.get("input"), api_key)?;
                        tool_calls.push(ToolCallRequest {
                            id,
                            name,
                            arguments,
                        });
                    }
                    _ => {}
                }
            }

            let content = if text_parts.is_empty() {
                None
            } else {
                Some(text_parts.join(""))
            };

            if content.is_none() && tool_calls.is_empty() {
                return Err(AgentError::InvalidJson(
                    "Anthropic response contained neither text nor tool_use blocks".to_owned(),
                ));
            }

            Ok(LlmToolResponse {
                content,
                tool_calls,
                stop_reason,
            })
        }
    }
}

fn extract_openai_message_text(content: &serde_json::Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        if !text.is_empty() {
            return Some(text.to_owned());
        }
        return None;
    }
    if let Some(parts) = content.as_array() {
        let mut combined = String::new();
        for part in parts {
            if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                combined.push_str(text);
            }
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    None
}

fn parse_tool_arguments(
    raw: Option<&serde_json::Value>,
    api_key: &str,
) -> Result<serde_json::Value, AgentError> {
    match raw {
        None | Some(serde_json::Value::Null) => Ok(serde_json::json!({})),
        Some(serde_json::Value::Object(_)) => {
            Ok(raw.cloned().unwrap_or_else(|| serde_json::json!({})))
        }
        Some(serde_json::Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(serde_json::json!({}))
            } else {
                parse_json_with_fence_strip(s, api_key)
            }
        }
        Some(_) => Err(AgentError::InvalidJson(
            "tool call arguments must be a JSON object or JSON string".to_owned(),
        )),
    }
}

fn extract_completion_text(
    provider: LlmProviderKind,
    envelope: &serde_json::Value,
    api_key: &str,
) -> Result<String, AgentError> {
    if let Some(err_obj) = envelope.get("error") {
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

    match provider {
        LlmProviderKind::OpenAiCompatible => {
            let content = &envelope["choices"][0]["message"]["content"];
            if let Some(text) = content.as_str() {
                return Ok(text.to_owned());
            }
            if let Some(parts) = content.as_array() {
                let mut combined = String::new();
                for part in parts {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        combined.push_str(text);
                    }
                }
                if !combined.is_empty() {
                    return Ok(combined);
                }
            }
            Err(AgentError::InvalidJson(
                "missing choices[0].message.content in OpenAI response".to_owned(),
            ))
        }
        LlmProviderKind::AnthropicNative => {
            let Some(blocks) = envelope.get("content").and_then(|c| c.as_array()) else {
                return Err(AgentError::InvalidJson(
                    "missing content array in Anthropic response".to_owned(),
                ));
            };

            let mut combined = String::new();
            for block in blocks {
                if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        combined.push_str(text);
                    }
                }
            }

            if combined.is_empty() {
                return Err(AgentError::InvalidJson(
                    "Anthropic response contained no text content blocks".to_owned(),
                ));
            }
            Ok(combined)
        }
    }
}

async fn read_error_body_snippet(response: reqwest::Response, timeout: Duration) -> String {
    match tokio::time::timeout(timeout, response.bytes()).await {
        Ok(Ok(bytes)) => {
            let capped = if bytes.len() > MAX_ERROR_BODY_BYTES {
                &bytes[..MAX_ERROR_BODY_BYTES]
            } else {
                &bytes[..]
            };
            String::from_utf8_lossy(capped).trim().to_owned()
        }
        Ok(Err(_)) | Err(_) => String::new(),
    }
}

fn format_status_message(body: &str, api_key: &str) -> String {
    if body.is_empty() {
        "empty error response body".to_owned()
    } else {
        redact_secret(body, api_key)
    }
}

fn map_reqwest_err(err: &reqwest::Error, api_key: &str, timeout: Duration) -> AgentError {
    if err.is_timeout() {
        return AgentError::Timeout(duration_secs_ceil(timeout));
    }
    AgentError::Http(redact_secret(&err.to_string(), api_key))
}

fn duration_secs_ceil(duration: Duration) -> u64 {
    let secs = duration.as_secs();
    if duration.subsec_nanos() > 0 {
        secs.saturating_add(1)
    } else {
        secs.max(1)
    }
}

async fn drive_sse_stream(
    response: reqwest::Response,
    provider: LlmProviderKind,
    idle_timeout: Duration,
    api_key: &str,
    tx: mpsc::Sender<Result<String, AgentError>>,
) {
    let mut byte_stream = response.bytes_stream();
    let mut decoder = SseLineDecoder::new();

    loop {
        let next_chunk = tokio::time::timeout(idle_timeout, byte_stream.next()).await;
        match next_chunk {
            Err(_) => {
                let _ = tx
                    .send(Err(AgentError::Timeout(duration_secs_ceil(idle_timeout))))
                    .await;
                return;
            }
            Ok(None) => {
                match decoder.finish(provider, api_key) {
                    Ok(events) => {
                        for action in events {
                            if !emit_stream_action(action, &tx).await {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                    }
                }
                return;
            }
            Ok(Some(Err(err))) => {
                let mapped = map_reqwest_err(&err, api_key, idle_timeout);
                let _ = tx.send(Err(mapped)).await;
                return;
            }
            Ok(Some(Ok(chunk))) => match decoder.push_bytes(&chunk, provider, api_key) {
                Ok(actions) => {
                    for action in actions {
                        if !emit_stream_action(action, &tx).await {
                            return;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            },
        }
    }
}

async fn emit_stream_action(
    action: StreamAction,
    tx: &mpsc::Sender<Result<String, AgentError>>,
) -> bool {
    match action {
        StreamAction::Delta(text) => tx.send(Ok(text)).await.is_ok(),
        StreamAction::Done => false,
    }
}

enum StreamAction {
    Delta(String),
    Done,
}

struct SseLineDecoder {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseLineDecoder {
    fn new() -> Self {
        Self {
            line_buf: Vec::with_capacity(1024),
            event_name: None,
            data_lines: Vec::new(),
        }
    }

    fn push_bytes(
        &mut self,
        chunk: &[u8],
        provider: LlmProviderKind,
        api_key: &str,
    ) -> Result<Vec<StreamAction>, AgentError> {
        self.line_buf.extend_from_slice(chunk);
        if self.line_buf.len() > MAX_SSE_LINE_BYTES {
            return Err(AgentError::StreamParse(
                "SSE line exceeded maximum buffer size".to_owned(),
            ));
        }

        let mut actions = Vec::new();
        while let Some(newline_pos) = self.line_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.line_buf.drain(..=newline_pos).collect();
            let raw_line = &line_bytes[..line_bytes.len().saturating_sub(1)];
            let stripped_cr = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);

            let line_str = std::str::from_utf8(stripped_cr).map_err(|err| {
                AgentError::StreamParse(format!("invalid UTF-8 sequence in SSE line: {err}"))
            })?;

            if let Some(action) = self.process_line(line_str, provider, api_key)? {
                let is_done = matches!(action, StreamAction::Done);
                actions.push(action);
                if is_done {
                    return Ok(actions);
                }
            }
        }

        Ok(actions)
    }

    fn finish(
        &mut self,
        provider: LlmProviderKind,
        api_key: &str,
    ) -> Result<Vec<StreamAction>, AgentError> {
        let mut actions = Vec::new();
        if !self.line_buf.is_empty() {
            let remaining = std::mem::take(&mut self.line_buf);
            let stripped_cr = remaining.strip_suffix(b"\r").unwrap_or(&remaining);
            let line_str = std::str::from_utf8(stripped_cr).map_err(|err| {
                AgentError::StreamParse(format!(
                    "invalid UTF-8 sequence in trailing SSE line: {err}"
                ))
            })?;
            if let Some(action) = self.process_line(line_str, provider, api_key)? {
                actions.push(action);
            }
        }

        if let Some(action) = self.flush_event(provider, api_key)? {
            actions.push(action);
        }
        Ok(actions)
    }

    fn process_line(
        &mut self,
        line: &str,
        provider: LlmProviderKind,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
        if line.is_empty() {
            return self.flush_event(provider, api_key);
        }

        // Ignore SSE comments (for example `: keepalive`).
        if line.starts_with(':') {
            return Ok(None);
        }

        if let Some(rest) = line.strip_prefix("event:") {
            let name = rest.strip_prefix(' ').unwrap_or(rest).trim();
            self.event_name = Some(name.to_owned());
            return Ok(None);
        }

        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_owned());
        }

        Ok(None)
    }

    fn flush_event(
        &mut self,
        provider: LlmProviderKind,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
        let event_name = self.event_name.take();
        if self.data_lines.is_empty() {
            return Ok(None);
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();

        parse_sse_event(provider, event_name.as_deref(), data.trim(), api_key)
    }
}

fn parse_sse_event(
    provider: LlmProviderKind,
    event_name: Option<&str>,
    data: &str,
    api_key: &str,
) -> Result<Option<StreamAction>, AgentError> {
    if data.is_empty() {
        return Ok(None);
    }

    match provider {
        LlmProviderKind::OpenAiCompatible => {
            if data == "[DONE]" {
                return Ok(Some(StreamAction::Done));
            }
            let payload: serde_json::Value = serde_json::from_str(data).map_err(|err| {
                AgentError::StreamParse(redact_secret(
                    &format!("invalid OpenAI SSE JSON chunk: {err}"),
                    api_key,
                ))
            })?;

            if let Some(err_obj) = payload.get("error") {
                let msg = err_obj
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| err_obj.to_string());
                return Err(AgentError::StreamParse(redact_secret(
                    &format!("provider stream error: {msg}"),
                    api_key,
                )));
            }

            if let Some(delta_text) = payload["choices"][0]["delta"]["content"].as_str() {
                if !delta_text.is_empty() {
                    return Ok(Some(StreamAction::Delta(delta_text.to_owned())));
                }
            }
            Ok(None)
        }
        LlmProviderKind::AnthropicNative => {
            let payload: serde_json::Value = serde_json::from_str(data).map_err(|err| {
                AgentError::StreamParse(redact_secret(
                    &format!("invalid Anthropic SSE JSON chunk: {err}"),
                    api_key,
                ))
            })?;

            let event_type = payload
                .get("type")
                .and_then(|v| v.as_str())
                .or(event_name)
                .unwrap_or_default();

            match event_type {
                "message_stop" => Ok(Some(StreamAction::Done)),
                "error" => {
                    let msg = payload["error"]["message"]
                        .as_str()
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| payload["error"].to_string());
                    Err(AgentError::StreamParse(redact_secret(
                        &format!("Anthropic stream error: {msg}"),
                        api_key,
                    )))
                }
                "content_block_delta" => {
                    if payload["delta"]["type"].as_str() == Some("text_delta") {
                        if let Some(text) = payload["delta"]["text"].as_str() {
                            if !text.is_empty() {
                                return Ok(Some(StreamAction::Delta(text.to_owned())));
                            }
                        }
                    }
                    Ok(None)
                }
                "content_block_start" => {
                    if payload["content_block"]["type"].as_str() == Some("text") {
                        if let Some(text) = payload["content_block"]["text"].as_str() {
                            if !text.is_empty() {
                                return Ok(Some(StreamAction::Delta(text.to_owned())));
                            }
                        }
                    }
                    Ok(None)
                }
                _ => Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_json_code_fence_handles_ollama_fences_and_think_tags() {
        let plain = "{\"ok\":true}";
        assert_eq!(strip_json_code_fence(plain), plain);

        let fenced = "```json\n{\"ok\":true}\n```";
        assert_eq!(strip_json_code_fence(fenced), plain);

        let with_think = "<think>reasoning step</think>\n```\n{\"ok\":true}\n```";
        assert_eq!(strip_json_code_fence(with_think), plain);

        let with_prose = "Sure!\n```json\n{\"ok\":true}\n```\nDone.";
        assert_eq!(strip_json_code_fence(with_prose), plain);
    }

    #[test]
    fn resolve_endpoint_url_normalizes_root_and_v1_paths() {
        let oa1 = resolve_endpoint_url("http://localhost:11434", LlmProviderKind::OpenAiCompatible)
            .expect("valid url");
        assert_eq!(oa1.as_str(), "http://localhost:11434/v1/chat/completions");

        let oa2 = resolve_endpoint_url(
            "http://localhost:11434/v1/",
            LlmProviderKind::OpenAiCompatible,
        )
        .expect("valid url");
        assert_eq!(oa2.as_str(), "http://localhost:11434/v1/chat/completions");

        let oa3 = resolve_endpoint_url(
            "https://generativelanguage.googleapis.com/v1beta/openai",
            LlmProviderKind::OpenAiCompatible,
        )
        .expect("valid url");
        assert_eq!(
            oa3.as_str(),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );

        let ant = resolve_endpoint_url(
            "https://api.anthropic.com",
            LlmProviderKind::AnthropicNative,
        )
        .expect("valid url");
        assert_eq!(ant.as_str(), "https://api.anthropic.com/v1/messages");
    }

    #[test]
    fn sse_decoder_preserves_split_utf8_across_chunks() {
        let mut decoder = SseLineDecoder::new();
        let part1 = b"data: {\"choices\":[{\"delta\":{\"content\":\"Ch\xC3";
        let part2 = b"\xA0o\"}}]}\n\n";

        let a1 = decoder
            .push_bytes(part1, LlmProviderKind::OpenAiCompatible, "")
            .expect("part1 ok");
        assert!(a1.is_empty());

        let a2 = decoder
            .push_bytes(part2, LlmProviderKind::OpenAiCompatible, "")
            .expect("part2 ok");
        assert_eq!(a2.len(), 1);
        match &a2[0] {
            StreamAction::Delta(text) => assert_eq!(text, "Chào"),
            StreamAction::Done => panic!("expected delta"),
        }
    }
}
