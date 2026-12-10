//! Asynchronous [`HybridLlmClient`] facade unifying OpenAI-compatible and Anthropic native LLM calls.

use std::fmt;

use reqwest::header::HeaderMap;
use tokio::sync::mpsc;
use url::Url;

use crate::error::{redact_secret, AgentError};

use super::adapter::{adapter_for_provider, LlmProtocolAdapter};
use super::json_utils::parse_json_with_fence_strip;
use super::sse::{
    drive_sse_stream, duration_secs_ceil, format_status_message, map_reqwest_err,
    read_error_body_snippet,
};
use super::types::{
    LlmClientConfig, LlmCompletionRequest, LlmProfile, LlmToolResponse, ToolDefinition,
};

const STREAM_CHANNEL_CAPACITY: usize = 64;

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
    /// assistant text and/or parsed tool calls for both [`super::LlmProviderKind::OpenAiCompatible`]
    /// (`tools` / `tool_calls`) and [`super::LlmProviderKind::AnthropicNative`] (`tools` / `tool_use`).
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
        let adapter = adapter_for_provider(profile.provider);
        let envelope = self
            .send_json_request(adapter, profile, api_key, request, false, tools)
            .await?;
        adapter.extract_tool_response(&envelope, api_key)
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
        let adapter = adapter_for_provider(profile.provider);
        let (url, headers, payload) =
            prepare_request(adapter, profile, api_key, request, true, false, &[])?;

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
        let idle_timeout = self.config.stream_idle_timeout;
        let secret_owned = api_key.to_owned();

        tokio::spawn(async move {
            drive_sse_stream(response, adapter, idle_timeout, &secret_owned, tx).await;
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
        let adapter = adapter_for_provider(profile.provider);
        let envelope = self
            .send_json_request(adapter, profile, api_key, request, json_mode, &[])
            .await?;
        adapter.extract_completion_text(&envelope, api_key)
    }

    async fn send_json_request(
        &self,
        adapter: &dyn LlmProtocolAdapter,
        profile: &LlmProfile,
        api_key: &str,
        request: &LlmCompletionRequest,
        json_mode: bool,
        tools: &[ToolDefinition],
    ) -> Result<serde_json::Value, AgentError> {
        let (url, headers, payload) =
            prepare_request(adapter, profile, api_key, request, false, json_mode, tools)?;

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
    adapter: &dyn LlmProtocolAdapter,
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

    let url = adapter.resolve_endpoint_url(&profile.base_url)?;
    let headers = adapter.build_headers(api_key)?;
    let payload = adapter.build_payload(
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
