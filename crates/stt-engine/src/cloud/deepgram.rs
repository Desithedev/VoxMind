//! Deepgram Nova Streaming WebSocket dialect implementation.

use std::sync::atomic::AtomicU64;

use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::client::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::cloud::config::{non_empty_override, validate_cloud_ws_url, CloudSttConfig};
use crate::cloud::dialect::{
    allocate_or_reuse_segment_id, build_ws_request_with_auth, language_tag, secs_to_ms,
    CloudSttDialect, DialectParseState,
};
use crate::error::SttError;

/// Deepgram Nova Streaming WebSocket dialect (`wss://api.deepgram.com/v1/listen`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DeepgramNovaDialect;

impl CloudSttDialect for DeepgramNovaDialect {
    fn engine_name(&self) -> &'static str {
        "deepgram-nova"
    }

    fn build_request(
        &self,
        cfg: &CloudSttConfig,
        language: LanguageMode,
    ) -> Result<WsRequest, SttError> {
        let mut url = match non_empty_override(cfg) {
            Some(raw) => validate_cloud_ws_url(raw)?,
            None => validate_cloud_ws_url("wss://api.deepgram.com/v1/listen")?,
        };

        let model = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("nova-2");
        let lang_param = match language {
            LanguageMode::Vietnamese => "vi",
            LanguageMode::English => "en",
            LanguageMode::Bilingual => "multi",
        };

        let existing_extra: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| {
                !matches!(
                    k.as_ref(),
                    "model"
                        | "encoding"
                        | "sample_rate"
                        | "channels"
                        | "interim_results"
                        | "punctuate"
                        | "smart_format"
                        | "endpointing"
                        | "language"
                )
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        {
            let mut pairs = url.query_pairs_mut();
            pairs.clear();
            for (k, v) in existing_extra {
                pairs.append_pair(&k, &v);
            }
            pairs
                .append_pair("model", model)
                .append_pair("encoding", "linear16")
                .append_pair("sample_rate", "16000")
                .append_pair("channels", "1")
                .append_pair("interim_results", "true")
                .append_pair("punctuate", "true")
                .append_pair("smart_format", "true")
                .append_pair("endpointing", "300")
                .append_pair("language", lang_param);
        }

        build_ws_request_with_auth(&url, &format!("Token {}", cfg.api_key.trim()), &cfg.api_key)
    }

    fn initial_message(&self, _cfg: &CloudSttConfig, _language: LanguageMode) -> Option<Message> {
        None
    }

    fn encode_audio(&self, pcm16_le: Vec<u8>) -> Message {
        Message::binary(pcm16_le)
    }

    fn stop_message(&self, _sent_frames: u64) -> Option<Message> {
        Some(Message::text(r#"{"type":"CloseStream"}"#))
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
        let msg_type = val.get("type").and_then(Value::as_str).unwrap_or("");

        if msg_type.eq_ignore_ascii_case("error") {
            let reason = val
                .get("message")
                .or_else(|| val.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("Deepgram error frame");
            return Err(reason.to_owned());
        }

        if msg_type != "Results" {
            return Ok(Vec::new());
        }

        let is_final = val
            .get("is_final")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let transcript = val
            .pointer("/channel/alternatives/0/transcript")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        if transcript.is_empty() && !(is_final && state.had_partial) {
            if is_final {
                state.reset_active_utterance();
            }
            return Ok(Vec::new());
        }

        let start_ms = val
            .get("start")
            .and_then(Value::as_f64)
            .map(secs_to_ms)
            .unwrap_or_else(|| {
                state
                    .utterance_start_ms
                    .unwrap_or(state.last_audio_timestamp_ms)
            });
        let end_ms = match (
            val.get("start").and_then(Value::as_f64),
            val.get("duration").and_then(Value::as_f64),
        ) {
            (Some(s), Some(d)) => secs_to_ms(s + d.max(0.0)).max(start_ms),
            _ => state.last_audio_timestamp_ms.max(start_ms),
        };

        let seg_id = allocate_or_reuse_segment_id(state, next_segment_id, is_final, start_ms);
        let detected_lang = val
            .pointer("/channel/alternatives/0/languages/0")
            .and_then(Value::as_str)
            .unwrap_or_else(|| language_tag(language));

        Ok(vec![TranscriptEvent {
            session_id: session_id.to_owned(),
            segment_id: seg_id,
            channel,
            text: transcript.to_owned(),
            is_final,
            start_ms,
            end_ms,
            language: detected_lang.to_owned(),
            engine: self.engine_name().to_owned(),
        }])
    }
}
