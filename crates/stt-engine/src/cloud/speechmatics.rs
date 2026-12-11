//! Speechmatics Real-Time WebSocket dialect implementation.

use std::sync::atomic::AtomicU64;

use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::handshake::client::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::cloud::config::{non_empty_override, validate_cloud_ws_url, CloudSttConfig};
use crate::cloud::dialect::{
    allocate_or_reuse_segment_id, build_ws_request_with_auth, language_tag, secs_to_ms,
    CloudSttDialect, DialectParseState,
};
use crate::error::SttError;

/// Speechmatics Real-Time WebSocket dialect (`wss://eu2.rt.speechmatics.com/v2`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SpeechmaticsDialect;

const fn speechmatics_language(language: LanguageMode) -> &'static str {
    match language {
        LanguageMode::Vietnamese => "vi",
        LanguageMode::English | LanguageMode::Bilingual => "en",
    }
}

impl CloudSttDialect for SpeechmaticsDialect {
    fn engine_name(&self) -> &'static str {
        "speechmatics"
    }

    fn build_request(
        &self,
        cfg: &CloudSttConfig,
        _language: LanguageMode,
    ) -> Result<WsRequest, SttError> {
        let url = match non_empty_override(cfg) {
            Some(raw) => validate_cloud_ws_url(raw)?,
            None => validate_cloud_ws_url("wss://eu2.rt.speechmatics.com/v2")?,
        };
        build_ws_request_with_auth(
            &url,
            &format!("Bearer {}", cfg.api_key.trim()),
            &cfg.api_key,
        )
    }

    fn initial_message(&self, cfg: &CloudSttConfig, language: LanguageMode) -> Option<Message> {
        let operating_point = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("enhanced");
        let lang = speechmatics_language(language);
        let payload = json!({
            "message": "StartRecognition",
            "audio_format": {
                "type": "raw",
                "encoding": "pcm_s16le",
                "sample_rate": 16000
            },
            "transcription_config": {
                "language": lang,
                "enable_partials": true,
                "operating_point": operating_point
            }
        });
        Some(Message::text(payload.to_string()))
    }

    fn encode_audio(&self, pcm16_le: Vec<u8>) -> Message {
        Message::binary(pcm16_le)
    }

    fn stop_message(&self, sent_frames: u64) -> Option<Message> {
        let payload = json!({
            "message": "EndOfStream",
            "last_seq_no": sent_frames
        });
        Some(Message::text(payload.to_string()))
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
        let msg = val.get("message").and_then(Value::as_str).unwrap_or("");

        if msg == "Error" {
            let reason = val
                .get("reason")
                .or_else(|| val.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("Speechmatics error frame");
            return Err(reason.to_owned());
        }

        let is_final = match msg {
            "AddPartialTranscript" => false,
            "AddTranscript" => true,
            _ => return Ok(Vec::new()),
        };

        let transcript = extract_speechmatics_transcript(&val);
        if transcript.is_empty() && !(is_final && state.had_partial) {
            if is_final {
                state.reset_active_utterance();
            }
            return Ok(Vec::new());
        }

        let start_ms = val
            .pointer("/metadata/start_time")
            .and_then(Value::as_f64)
            .or_else(|| {
                val.get("results")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|item| item.get("start_time"))
                    .and_then(Value::as_f64)
            })
            .map(secs_to_ms)
            .unwrap_or_else(|| {
                state
                    .utterance_start_ms
                    .unwrap_or(state.last_audio_timestamp_ms)
            });

        let end_ms = val
            .pointer("/metadata/end_time")
            .and_then(Value::as_f64)
            .or_else(|| {
                val.get("results")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.last())
                    .and_then(|item| item.get("end_time"))
                    .and_then(Value::as_f64)
            })
            .map(secs_to_ms)
            .unwrap_or(state.last_audio_timestamp_ms)
            .max(start_ms);

        let seg_id = allocate_or_reuse_segment_id(state, next_segment_id, is_final, start_ms);

        Ok(vec![TranscriptEvent {
            session_id: session_id.to_owned(),
            segment_id: seg_id,
            channel,
            text: transcript,
            is_final,
            start_ms,
            end_ms,
            language: language_tag(language).to_owned(),
            engine: self.engine_name().to_owned(),
        }])
    }
}

fn extract_speechmatics_transcript(val: &Value) -> String {
    if let Some(t) = val
        .pointer("/metadata/transcript")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return t.to_owned();
    }

    let Some(results) = val.get("results").and_then(Value::as_array) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in results {
        if let Some(content) = item
            .pointer("/alternatives/0/content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(content);
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use core_types::CloudSttProviderKind;

    use super::*;

    #[test]
    fn speechmatics_default_url_and_start_recognition_are_valid_across_languages() {
        let dialect = SpeechmaticsDialect;
        let cfg = CloudSttConfig {
            provider: CloudSttProviderKind::Speechmatics,
            api_key: "sm_live_key".to_owned(),
            ..CloudSttConfig::default()
        };

        for (mode, expected_lang) in [
            (LanguageMode::Vietnamese, "vi"),
            (LanguageMode::English, "en"),
            (LanguageMode::Bilingual, "en"),
        ] {
            let req = dialect.build_request(&cfg, mode).expect("build request");
            assert_eq!(req.uri().to_string(), "wss://eu2.rt.speechmatics.com/v2");
            assert_eq!(
                req.headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer sm_live_key")
            );

            let msg = dialect
                .initial_message(&cfg, mode)
                .expect("StartRecognition message");
            let Message::Text(txt) = msg else {
                panic!("expected JSON text StartRecognition frame");
            };
            let val: Value = serde_json::from_str(txt.as_str()).expect("valid json");
            assert_eq!(
                val.get("message").and_then(Value::as_str),
                Some("StartRecognition")
            );
            assert_eq!(
                val.pointer("/transcription_config/language")
                    .and_then(Value::as_str),
                Some(expected_lang)
            );
        }
    }
}
