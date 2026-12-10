//! Anthropic native `/v1/messages` wire protocol adapter.

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use url::Url;

use crate::error::{redact_secret, AgentError};

use super::adapter::{check_error_envelope, LlmProtocolAdapter, StreamAction};
use super::json_utils::{normalize_tool_schema, parse_tool_arguments, validate_base_url};
use super::types::{
    ChatRole, LlmCompletionRequest, LlmProfile, LlmToolResponse, ToolCallRequest, ToolDefinition,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const HEADER_ANTHROPIC_API_KEY: &str = "x-api-key";
const HEADER_ANTHROPIC_VERSION: &str = "anthropic-version";

/// Wire-protocol adapter for the native Anthropic Messages API (`/v1/messages`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicNativeAdapter;

impl LlmProtocolAdapter for AnthropicNativeAdapter {
    fn resolve_endpoint_url(&self, base_url: &str) -> Result<Url, AgentError> {
        let mut url = validate_base_url(base_url)?;
        let trimmed_path = url.path().trim_end_matches('/');

        let resolved_path = if trimmed_path.ends_with("/messages") {
            trimmed_path.to_owned()
        } else if trimmed_path.is_empty() {
            "/v1/messages".to_owned()
        } else {
            format!("{trimmed_path}/messages")
        };

        url.set_path(&resolved_path);
        Ok(url)
    }

    fn build_headers(&self, api_key: &str) -> Result<HeaderMap, AgentError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let trimmed_key = api_key.trim();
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

        Ok(headers)
    }

    fn build_payload(
        &self,
        profile: &LlmProfile,
        request: &LlmCompletionRequest,
        temperature: f32,
        max_tokens: u32,
        stream: bool,
        json_mode: bool,
        tools: &[ToolDefinition],
    ) -> Result<serde_json::Value, AgentError> {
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

    fn extract_completion_text(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<String, AgentError> {
        check_error_envelope(envelope, api_key)?;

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

    fn extract_tool_response(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<LlmToolResponse, AgentError> {
        check_error_envelope(envelope, api_key)?;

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

    fn parse_sse_event(
        &self,
        event_name: Option<&str>,
        data: &str,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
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
