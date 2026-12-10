//! OpenAI Realtime Transcription WebSocket dialect implementation.

use std::sync::atomic::AtomicU64;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use http::HeaderValue;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::handshake::client::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::cloud::config::{non_empty_override, validate_cloud_ws_url, CloudSttConfig};
use crate::cloud::dialect::{
    allocate_or_reuse_segment_id, build_ws_request_with_auth, language_tag, CloudSttDialect,
    DialectParseState,
};
use crate::error::SttError;

/// OpenAI Realtime Transcription WebSocket dialect (`wss://api.openai.com/v1/realtime?intent=transcription`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiRealtimeDialect;

impl CloudSttDialect for OpenAiRealtimeDialect {
    fn engine_name(&self) -> &'static str {
        "openai-realtime"
    }

    fn build_request(
        &self,
        cfg: &CloudSttConfig,
        _language: LanguageMode,
    ) -> Result<WsRequest, SttError> {
        let url = match non_empty_override(cfg) {
            Some(raw) => validate_cloud_ws_url(raw)?,
            None => validate_cloud_ws_url("wss://api.openai.com/v1/realtime?intent=transcription")?,
        };
        let mut req = build_ws_request_with_auth(
            &url,
            &format!("Bearer {}", cfg.api_key.trim()),
            &cfg.api_key,
        )?;
        req.headers_mut()
            .insert("OpenAI-Beta", HeaderValue::from_static("realtime=v1"));
        Ok(req)
    }

    fn initial_message(&self, cfg: &CloudSttConfig, language: LanguageMode) -> Option<Message> {
        let model = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("gpt-4o-mini-transcribe");

        let mut transcription_cfg = serde_json::Map::new();
        transcription_cfg.insert("model".to_owned(), Value::String(model.to_owned()));
        match language {
            LanguageMode::Vietnamese => {
                transcription_cfg.insert("language".to_owned(), Value::String("vi".to_owned()));
            }
            LanguageMode::English => {
                transcription_cfg.insert("language".to_owned(), Value::String("en".to_owned()));
            }
            LanguageMode::Bilingual => {}
        }

        let payload = json!({
            "type": "transcription_session.update",
            "session": {
                "input_audio_format": "pcm16",
                "input_audio_transcription": Value::Object(transcription_cfg),
                "turn_detection": {
                    "type": "server_vad"
                }
            }
        });
        Some(Message::text(payload.to_string()))
    }

    fn encode_audio(&self, pcm16_le: Vec<u8>) -> Message {
        let encoded = BASE64_STANDARD.encode(pcm16_le);
        let payload = json!({
            "type": "input_audio_buffer.append",
            "audio": encoded
        });
        Message::text(payload.to_string())
    }

    fn stop_message(&self, _sent_frames: u64) -> Option<Message> {
        Some(Message::text(r#"{"type":"input_audio_buffer.commit"}"#))
    }

    fn parse_server_text(
        &self,
        text: &str,
        state: &mut DialectParseState,
        channel: SpeakerChannel,
        session_id: &str,
        language: LanguageMode,
        next_segment_id: &AtomicU64,
    ) -> Result<Vec<TranscriptEvent>, String> {
        let Ok(val) = serde_json::from_str::<Value>(text) else {
            return Ok(Vec::new());
        };
        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");

        if event_type == "error" {
            let reason = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("OpenAI Realtime error frame");
            return Err(reason.to_owned());
        }

        let item_id = val.get("item_id").and_then(Value::as_str);

        if event_type.ends_with(".delta") {
            if let Some(id) = item_id {
                if state.active_item_id.as_deref() != Some(id) {
                    state.reset_active_utterance();
                    state.active_item_id = Some(id.to_owned());
                }
            }
            let delta = val.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return Ok(Vec::new());
            }
            state.delta_buffer.push_str(delta);
            let display_text = state.delta_buffer.trim().to_owned();
            if display_text.is_empty() {
                return Ok(Vec::new());
            }

            let start_ms = *state
                .utterance_start_ms
                .get_or_insert(state.last_audio_timestamp_ms);
            let end_ms = state.last_audio_timestamp_ms.max(start_ms);
            let seg_id = allocate_or_reuse_segment_id(state, next_segment_id, false, start_ms);

            return Ok(vec![TranscriptEvent {
                session_id: session_id.to_owned(),
                segment_id: seg_id,
                channel,
                text: display_text,
                is_final: false,
                start_ms,
                end_ms,
                language: language_tag(language).to_owned(),
                engine: self.engine_name().to_owned(),
            }]);
        }

        if event_type.ends_with(".completed") {
            if let Some(id) = item_id {
                if state.active_item_id.is_some() && state.active_item_id.as_deref() != Some(id) {
                    state.reset_active_utterance();
                }
            }
            let transcript = val
                .get("transcript")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();

            if transcript.is_empty() && !state.had_partial {
                state.reset_active_utterance();
                return Ok(Vec::new());
            }

            let start_ms = state
                .utterance_start_ms
                .unwrap_or(state.last_audio_timestamp_ms);
            let end_ms = state.last_audio_timestamp_ms.max(start_ms);
            let seg_id = allocate_or_reuse_segment_id(state, next_segment_id, true, start_ms);

            return Ok(vec![TranscriptEvent {
                session_id: session_id.to_owned(),
                segment_id: seg_id,
                channel,
                text: transcript,
                is_final: true,
                start_ms,
                end_ms,
                language: language_tag(language).to_owned(),
                engine: self.engine_name().to_owned(),
            }]);
        }

        Ok(Vec::new())
    }
}
