//! URL validation, JSON code-fence stripping, balanced JSON extraction, and tool argument parsing.

use url::Url;

use crate::error::{redact_secret, AgentError};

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

pub(super) fn parse_json_with_fence_strip(
    raw: &str,
    api_key: &str,
) -> Result<serde_json::Value, AgentError> {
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

pub(super) fn normalize_tool_schema(schema: &serde_json::Value) -> serde_json::Value {
    match schema {
        serde_json::Value::Object(map) if !map.is_empty() => schema.clone(),
        _ => serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    }
}

pub(super) fn parse_tool_arguments(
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
