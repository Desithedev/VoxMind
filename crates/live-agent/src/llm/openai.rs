//! OpenAI-compatible `/v1/chat/completions` wire protocol adapter.

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use url::Url;

use crate::error::{redact_secret, AgentError};

use super::adapter::{check_error_envelope, LlmProtocolAdapter, StreamAction};
use super::json_utils::{normalize_tool_schema, parse_tool_arguments, validate_base_url};
use super::types::{
    ChatRole, LlmCompletionRequest, LlmProfile, LlmToolResponse, ToolCallRequest, ToolDefinition,
};

/// Wire-protocol adapter for OpenAI-compatible chat completion APIs
/// (OpenAI, Gemini OpenAI endpoint, OpenRouter, Ollama, LM Studio).
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiCompatibleAdapter;

impl LlmProtocolAdapter for OpenAiCompatibleAdapter {
    fn resolve_endpoint_url(&self, base_url: &str) -> Result<Url, AgentError> {
        let mut url = validate_base_url(base_url)?;
        let trimmed_path = url.path().trim_end_matches('/');

        let resolved_path = if trimmed_path.ends_with("/chat/completions") {
            trimmed_path.to_owned()
        } else if trimmed_path.is_empty() {
            "/v1/chat/completions".to_owned()
        } else {
            format!("{trimmed_path}/chat/completions")
        };

        url.set_path(&resolved_path);
        Ok(url)
    }

    fn build_headers(&self, api_key: &str) -> Result<HeaderMap, AgentError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let trimmed_key = api_key.trim();
        if !trimmed_key.is_empty() {
            let bearer = format!("Bearer {trimmed_key}");
            let value = HeaderValue::from_str(&bearer).map_err(|_| {
                AgentError::InvalidConfig(
                    "API key contains characters disallowed in HTTP headers".to_owned(),
                )
            })?;
            headers.insert(AUTHORIZATION, value);
        }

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

    fn extract_completion_text(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<String, AgentError> {
        check_error_envelope(envelope, api_key)?;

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

    fn extract_tool_response(
        &self,
        envelope: &serde_json::Value,
        api_key: &str,
    ) -> Result<LlmToolResponse, AgentError> {
        check_error_envelope(envelope, api_key)?;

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
                        AgentError::InvalidJson("OpenAI tool_call missing function.name".to_owned())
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

    fn parse_sse_event(
        &self,
        _event_name: Option<&str>,
        data: &str,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
        if data == "[DONE]" {
            return Ok(Some(StreamAction::Done));
        }
        let payload: serde_json::Value = serde_json::from_str(data).map_err(|err| {
            AgentError::StreamParse(redact_secret(
                &format!("invalid OpenAI SSE JSON chunk: {err}"),
                api_key,
            ))
        })?;

        if let Some(err_obj) = payload.get("error").filter(|v| !v.is_null()) {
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
