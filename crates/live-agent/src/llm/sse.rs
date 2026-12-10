//! Incremental UTF-8-safe Server-Sent Events (SSE) stream driver and HTTP error helpers.

use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc;

use crate::error::{redact_secret, AgentError};

use super::adapter::{LlmProtocolAdapter, StreamAction};

const MAX_ERROR_BODY_BYTES: usize = 2048;
const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn read_error_body_snippet(
    response: reqwest::Response,
    timeout: Duration,
) -> String {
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

pub(super) fn format_status_message(body: &str, api_key: &str) -> String {
    if body.is_empty() {
        "empty error response body".to_owned()
    } else {
        redact_secret(body, api_key)
    }
}

pub(super) fn map_reqwest_err(
    err: &reqwest::Error,
    api_key: &str,
    timeout: Duration,
) -> AgentError {
    if err.is_timeout() {
        return AgentError::Timeout(duration_secs_ceil(timeout));
    }
    AgentError::Http(redact_secret(&err.to_string(), api_key))
}

pub(super) fn duration_secs_ceil(duration: Duration) -> u64 {
    let secs = duration.as_secs();
    if duration.subsec_nanos() > 0 {
        secs.saturating_add(1)
    } else {
        secs.max(1)
    }
}

pub(super) async fn drive_sse_stream(
    response: reqwest::Response,
    adapter: &'static dyn LlmProtocolAdapter,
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
                match decoder.finish(adapter, api_key) {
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
            Ok(Some(Ok(chunk))) => match decoder.push_bytes(&chunk, adapter, api_key) {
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

pub(super) struct SseLineDecoder {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseLineDecoder {
    pub(super) fn new() -> Self {
        Self {
            line_buf: Vec::with_capacity(1024),
            event_name: None,
            data_lines: Vec::new(),
        }
    }

    pub(super) fn push_bytes(
        &mut self,
        chunk: &[u8],
        adapter: &dyn LlmProtocolAdapter,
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

            if let Some(action) = self.process_line(line_str, adapter, api_key)? {
                let is_done = matches!(action, StreamAction::Done);
                actions.push(action);
                if is_done {
                    return Ok(actions);
                }
            }
        }

        Ok(actions)
    }

    pub(super) fn finish(
        &mut self,
        adapter: &dyn LlmProtocolAdapter,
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
            if let Some(action) = self.process_line(line_str, adapter, api_key)? {
                actions.push(action);
            }
        }

        if let Some(action) = self.flush_event(adapter, api_key)? {
            actions.push(action);
        }
        Ok(actions)
    }

    fn process_line(
        &mut self,
        line: &str,
        adapter: &dyn LlmProtocolAdapter,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
        if line.is_empty() {
            return self.flush_event(adapter, api_key);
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
        adapter: &dyn LlmProtocolAdapter,
        api_key: &str,
    ) -> Result<Option<StreamAction>, AgentError> {
        let event_name = self.event_name.take();
        if self.data_lines.is_empty() {
            return Ok(None);
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();

        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        adapter.parse_sse_event(event_name.as_deref(), trimmed, api_key)
    }
}
