//! Cloud WebSocket streaming speech-to-text provider with dual-channel speaker isolation
//! (Deepgram Nova, Speechmatics, and OpenAI Realtime Transcription dialects).

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use core_types::{CloudSttProviderKind, LanguageMode, SpeakerChannel, TranscriptEvent};
use futures_util::{SinkExt, StreamExt};
use http::HeaderValue;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};
use url::{Host, Url};

use crate::error::{redact_secret, SttError};
use crate::provider::{SttSessionConfig, TranscriptionProvider};

const AUDIO_QUEUE_CAPACITY: usize = 128;
const TRANSCRIPT_CHANNEL_CAPACITY: usize = 256;
const STOP_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RECONNECT_BACKOFF_INITIAL: Duration = Duration::from_millis(250);
const DEFAULT_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(2);
const DEFAULT_FALLBACK_DISCONNECT_THRESHOLD: Duration = Duration::from_secs(5);

/// Converts normalized `[-1.0, 1.0]` `f32` audio samples into little-endian 16-bit signed PCM.
///
/// Finite samples outside `[-1.0, 1.0]` are clamped; `NaN` and `+/-Inf` map to `0i16`.
#[must_use]
pub fn f32_to_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
    for &sample in samples {
        let pcm = if sample.is_finite() {
            let clamped = sample.clamp(-1.0_f32, 1.0_f32);
            (clamped * f32::from(i16::MAX)).round() as i16
        } else {
            0i16
        };
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

/// Validates a Cloud STT WebSocket URL.
///
/// Accepts `wss://` (any valid host) or plaintext `ws://` strictly on loopback hosts
/// (`127.0.0.1`, `localhost`, `[::1]`). Rejects remote plaintext `ws://`, non-WebSocket
/// schemes, missing hosts, and embedded userinfo credentials.
///
/// # Errors
///
/// Returns [`SttError::InvalidCloudConfig`] if the URL is empty, malformed, uses an
/// unsupported scheme, embeds credentials, or uses plaintext `ws://` on a non-loopback host.
pub fn validate_cloud_ws_url(raw: &str) -> Result<Url, SttError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|err| {
        SttError::InvalidCloudConfig(redact_secret(
            &format!("malformed cloud WebSocket URL: {err}"),
            "",
        ))
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must not embed username/password credentials".to_owned(),
        ));
    }

    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must include a host".to_owned(),
        ));
    }

    match parsed.scheme() {
        "wss" => Ok(parsed),
        "ws" => {
            if is_loopback_host(&parsed) {
                Ok(parsed)
            } else {
                Err(SttError::InvalidCloudConfig(
                    "plaintext ws:// is permitted only on loopback hosts (localhost, 127.0.0.1, [::1]); use wss:// for remote endpoints".to_owned(),
                ))
            }
        }
        other => Err(SttError::InvalidCloudConfig(format!(
            "unsupported WebSocket scheme `{other}`, expected wss or loopback ws"
        ))),
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Configuration for [`CloudWsSttProvider`].
///
/// [`fmt::Debug`] implementation redacts [`Self::api_key`] so secrets never leak in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudSttConfig {
    /// Target cloud STT provider dialect.
    pub provider: CloudSttProviderKind,
    /// Provider API key (stored in OS keyring by desktop callers, never logged).
    pub api_key: String,
    /// Optional custom WebSocket URL overriding the provider default (e.g. local proxy or test server).
    pub endpoint_override: Option<String>,
    /// Optional provider-specific model name override.
    pub model: Option<String>,
    /// Handshake timeout per WebSocket connection attempt.
    pub connect_timeout: Duration,
    /// Initial backoff delay before reconnecting after an unexpected disconnect.
    pub reconnect_backoff_initial: Duration,
    /// Maximum exponential backoff delay between reconnect attempts.
    pub reconnect_backoff_max: Duration,
    /// Continuous disconnect duration after which health transitions to [`CloudConnectionHealth::DegradedExceeded`].
    pub fallback_disconnect_threshold: Duration,
}

impl Default for CloudSttConfig {
    fn default() -> Self {
        Self {
            provider: CloudSttProviderKind::DeepgramNova,
            api_key: String::new(),
            endpoint_override: None,
            model: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            reconnect_backoff_initial: DEFAULT_RECONNECT_BACKOFF_INITIAL,
            reconnect_backoff_max: DEFAULT_RECONNECT_BACKOFF_MAX,
            fallback_disconnect_threshold: DEFAULT_FALLBACK_DISCONNECT_THRESHOLD,
        }
    }
}

impl fmt::Debug for CloudSttConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key_marker = if self.api_key.is_empty() {
            "<empty>"
        } else {
            "[REDACTED]"
        };
        let sanitized_override = self
            .endpoint_override
            .as_deref()
            .map(|u| redact_secret(u, &self.api_key));
        f.debug_struct("CloudSttConfig")
            .field("provider", &self.provider)
            .field("api_key", &key_marker)
            .field("endpoint_override", &sanitized_override)
            .field("model", &self.model)
            .field("connect_timeout", &self.connect_timeout)
            .field("reconnect_backoff_initial", &self.reconnect_backoff_initial)
            .field("reconnect_backoff_max", &self.reconnect_backoff_max)
            .field(
                "fallback_disconnect_threshold",
                &self.fallback_disconnect_threshold,
            )
            .finish()
    }
}

/// Live connection health observed across the dual `You`/`Them` Cloud STT WebSocket streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudConnectionHealth {
    /// Both `You` and `Them` WebSocket streams are connected.
    Connected,
    /// At least one stream disconnected and is actively attempting bounded reconnects.
    Reconnecting {
        /// Redacted diagnostic reason for the latest disconnect.
        last_error: String,
    },
    /// At least one stream remained disconnected continuously for at least `fallback_disconnect_threshold`.
    DegradedExceeded {
        /// Continuous outage duration in milliseconds.
        elapsed_ms: u64,
        /// Redacted diagnostic reason for the latest disconnect.
        last_error: String,
    },
}

/// Per-channel parser state carried across incoming WebSocket messages.
#[derive(Debug, Default)]
pub struct DialectParseState {
    active_segment_id: Option<u64>,
    active_item_id: Option<String>,
    delta_buffer: String,
    last_audio_timestamp_ms: u64,
    utterance_start_ms: Option<u64>,
    had_partial: bool,
}

impl DialectParseState {
    fn reset_active_utterance(&mut self) {
        self.active_segment_id = None;
        self.active_item_id = None;
        self.delta_buffer.clear();
        self.utterance_start_ms = None;
        self.had_partial = false;
    }
}

/// Wire-protocol adapter trait implemented for each supported Cloud WebSocket STT provider.
pub trait CloudSttDialect: Send + Sync {
    /// Stable engine identifier stamped onto emitted [`TranscriptEvent`]s.
    fn engine_name(&self) -> &'static str;

    /// Builds the WebSocket HTTP upgrade request with provider endpoint, query parameters, and auth headers.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::InvalidCloudConfig`] if the endpoint URL or API key header is invalid.
    fn build_request(
        &self,
        cfg: &CloudSttConfig,
        language: LanguageMode,
    ) -> Result<WsRequest, SttError>;

    /// Optional initial JSON control message sent immediately after WebSocket handshake.
    fn initial_message(&self, cfg: &CloudSttConfig, language: LanguageMode) -> Option<Message>;

    /// Encodes a 16 kHz mono little-endian PCM16 frame for transmission over WebSocket.
    fn encode_audio(&self, pcm16_le: Vec<u8>) -> Message;

    /// Optional end-of-stream / commit message sent prior to closing the WebSocket.
    fn stop_message(&self, sent_frames: u64) -> Option<Message>;

    /// Parses one JSON text frame emitted by the provider into zero or more [`TranscriptEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns an error string (redacted by caller) if the server reported a protocol-level error frame.
    fn parse_server_text(
        &self,
        text: &str,
        state: &mut DialectParseState,
        channel: SpeakerChannel,
        session_id: &str,
        language: LanguageMode,
        next_segment_id: &AtomicU64,
    ) -> Result<Vec<TranscriptEvent>, String>;
}

/// Deepgram Nova Streaming WebSocket dialect (`wss://api.deepgram.com/v1/listen`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DeepgramNovaDialect;

/// Speechmatics Real-Time WebSocket dialect (`wss://eu2.rt.speechmatics.com/v2/<lang>`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SpeechmaticsDialect;

/// OpenAI Realtime Transcription WebSocket dialect (`wss://api.openai.com/v1/realtime?intent=transcription`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiRealtimeDialect;

/// Returns the [`CloudSttDialect`] implementation corresponding to `kind`.
#[must_use]
pub fn dialect_for_kind(kind: CloudSttProviderKind) -> Arc<dyn CloudSttDialect> {
    match kind {
        CloudSttProviderKind::DeepgramNova => Arc::new(DeepgramNovaDialect),
        CloudSttProviderKind::Speechmatics => Arc::new(SpeechmaticsDialect),
        CloudSttProviderKind::OpenAiRealtime => Arc::new(OpenAiRealtimeDialect),
    }
}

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

impl CloudSttDialect for SpeechmaticsDialect {
    fn engine_name(&self) -> &'static str {
        "speechmatics"
    }

    fn build_request(
        &self,
        cfg: &CloudSttConfig,
        language: LanguageMode,
    ) -> Result<WsRequest, SttError> {
        let lang = language_tag(language);
        let url = match non_empty_override(cfg) {
            Some(raw) => validate_cloud_ws_url(raw)?,
            None => validate_cloud_ws_url(&format!("wss://eu2.rt.speechmatics.com/v2/{lang}"))?,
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
        let lang = match language {
            LanguageMode::Vietnamese => "vi",
            LanguageMode::English => "en",
            LanguageMode::Bilingual => "en",
        };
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

fn non_empty_override(cfg: &CloudSttConfig) -> Option<&str> {
    cfg.endpoint_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn build_ws_request_with_auth(
    url: &Url,
    auth_header_value: &str,
    secret_for_redaction: &str,
) -> Result<WsRequest, SttError> {
    let mut request = url.as_str().into_client_request().map_err(|err| {
        SttError::InvalidCloudConfig(redact_secret(
            &format!("invalid WebSocket request URI: {err}"),
            secret_for_redaction,
        ))
    })?;
    let auth = HeaderValue::from_str(auth_header_value).map_err(|_| {
        SttError::InvalidCloudConfig(
            "cloud STT api_key contains invalid HTTP header characters".to_owned(),
        )
    })?;
    request
        .headers_mut()
        .insert(http::header::AUTHORIZATION, auth);
    Ok(request)
}

fn language_tag(language: LanguageMode) -> &'static str {
    match language {
        LanguageMode::Vietnamese => "vi",
        LanguageMode::English => "en",
        LanguageMode::Bilingual => "multi",
    }
}

fn secs_to_ms(secs: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        0
    } else {
        (secs * 1000.0).round() as u64
    }
}

fn allocate_or_reuse_segment_id(
    state: &mut DialectParseState,
    next_segment_id: &AtomicU64,
    is_final: bool,
    start_ms: u64,
) -> u64 {
    let seg_id = state
        .active_segment_id
        .unwrap_or_else(|| next_segment_id.fetch_add(1, Ordering::Relaxed));
    if is_final {
        state.reset_active_utterance();
    } else {
        state.active_segment_id = Some(seg_id);
        state.had_partial = true;
        state.utterance_start_ms.get_or_insert(start_ms);
    }
    seg_id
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

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

enum AudioCmd {
    Samples { timestamp_ms: u64, pcm16: Vec<u8> },
    Stop,
}

struct SharedHealthState {
    you_connected: bool,
    them_connected: bool,
    you_disconnected_since: Option<Instant>,
    them_disconnected_since: Option<Instant>,
    last_error: Option<String>,
    stopped: bool,
}

impl SharedHealthState {
    fn new() -> Self {
        Self {
            you_connected: false,
            them_connected: false,
            you_disconnected_since: None,
            them_disconnected_since: None,
            last_error: None,
            stopped: false,
        }
    }

    fn set_connected(&mut self, channel: SpeakerChannel) {
        match channel {
            SpeakerChannel::You => {
                self.you_connected = true;
                self.you_disconnected_since = None;
            }
            SpeakerChannel::Them => {
                self.them_connected = true;
                self.them_disconnected_since = None;
            }
        }
        if self.you_connected && self.them_connected {
            self.last_error = None;
        }
    }

    fn set_disconnected(&mut self, channel: SpeakerChannel, err: String) {
        let now = Instant::now();
        match channel {
            SpeakerChannel::You => {
                self.you_connected = false;
                self.you_disconnected_since.get_or_insert(now);
            }
            SpeakerChannel::Them => {
                self.them_connected = false;
                self.them_disconnected_since.get_or_insert(now);
            }
        }
        self.last_error = Some(err);
    }

    fn evaluate(&self, threshold: Duration) -> (CloudConnectionHealth, Option<Instant>, bool) {
        if self.you_connected && self.them_connected {
            return (CloudConnectionHealth::Connected, None, self.stopped);
        }
        let earliest = match (self.you_disconnected_since, self.them_disconnected_since) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let last_error = self
            .last_error
            .clone()
            .unwrap_or_else(|| "cloud WebSocket disconnected".to_owned());

        let Some(since) = earliest else {
            return (
                CloudConnectionHealth::Reconnecting { last_error },
                None,
                self.stopped,
            );
        };

        let elapsed = Instant::now().saturating_duration_since(since);
        if elapsed >= threshold {
            let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            (
                CloudConnectionHealth::DegradedExceeded {
                    elapsed_ms,
                    last_error,
                },
                None,
                self.stopped,
            )
        } else {
            let deadline = since.checked_add(threshold);
            (
                CloudConnectionHealth::Reconnecting { last_error },
                deadline,
                self.stopped,
            )
        }
    }
}

struct ActiveSession {
    session_id: String,
    language: LanguageMode,
    tls_connector: Connector,
    transcript_tx: mpsc::Sender<TranscriptEvent>,
    you_tx: mpsc::Sender<AudioCmd>,
    them_tx: mpsc::Sender<AudioCmd>,
    you_task: JoinHandle<()>,
    them_task: JoinHandle<()>,
    health_monitor_task: JoinHandle<()>,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
}

/// Cloud WebSocket STT provider opening two independent speaker streams (`You` and `Them`)
/// backed by bounded `mpsc::channel(128)` queues for 100% deterministic channel separation.
pub struct CloudWsSttProvider {
    config: CloudSttConfig,
    dialect: Arc<dyn CloudSttDialect>,
    health_tx: watch::Sender<CloudConnectionHealth>,
    health_rx: watch::Receiver<CloudConnectionHealth>,
    next_segment_id: Arc<AtomicU64>,
    session: AsyncMutex<Option<ActiveSession>>,
    audio_senders: Mutex<Option<(mpsc::Sender<AudioCmd>, mpsc::Sender<AudioCmd>)>>,
}

impl fmt::Debug for CloudWsSttProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudWsSttProvider")
            .field("config", &self.config)
            .field("engine", &self.dialect.engine_name())
            .finish_non_exhaustive()
    }
}

impl CloudWsSttProvider {
    /// Validates `config` and constructs a [`CloudWsSttProvider`].
    ///
    /// # Errors
    ///
    /// Returns [`SttError::InvalidCloudConfig`] if `api_key` is blank, contains invalid HTTP
    /// header bytes, or `endpoint_override` fails [`validate_cloud_ws_url`].
    pub fn new(config: CloudSttConfig) -> Result<Self, SttError> {
        validate_cloud_config(&config)?;
        let dialect = dialect_for_kind(config.provider);
        let (health_tx, health_rx) = watch::channel(CloudConnectionHealth::Reconnecting {
            last_error: "not started".to_owned(),
        });
        Ok(Self {
            config,
            dialect,
            health_tx,
            health_rx,
            next_segment_id: Arc::new(AtomicU64::new(1)),
            session: AsyncMutex::new(None),
            audio_senders: Mutex::new(None),
        })
    }

    /// Returns a watch receiver observing live [`CloudConnectionHealth`] across both speaker streams.
    #[must_use]
    pub fn health_receiver(&self) -> watch::Receiver<CloudConnectionHealth> {
        self.health_rx.clone()
    }

    /// Returns the validated configuration for this provider (with `Debug` redacting `api_key`).
    #[must_use]
    pub fn config(&self) -> &CloudSttConfig {
        &self.config
    }
}

fn validate_cloud_config(cfg: &CloudSttConfig) -> Result<(), SttError> {
    if cfg.api_key.trim().is_empty() {
        return Err(SttError::InvalidCloudConfig(
            "cloud STT api_key must not be empty".to_owned(),
        ));
    }
    if HeaderValue::from_str(cfg.api_key.trim()).is_err() {
        return Err(SttError::InvalidCloudConfig(
            "cloud STT api_key contains invalid HTTP header characters".to_owned(),
        ));
    }
    if let Some(override_url) = non_empty_override(cfg) {
        let _ = validate_cloud_ws_url(override_url)?;
    }
    Ok(())
}

fn build_ring_tls_connector() -> Result<Connector, SttError> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[expect(
        deprecated,
        reason = "explicit ring CryptoProvider required because Cargo.lock also contains aws-lc-rs"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| {
            SttError::CloudConnectionFailed(format!("failed to initialize TLS protocols: {err}"))
        })?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(tls_config)))
}

async fn connect_and_init_stream(
    dialect: &dyn CloudSttDialect,
    cfg: &CloudSttConfig,
    language: LanguageMode,
    tls_connector: &Connector,
) -> Result<WsStream, SttError> {
    let request = dialect.build_request(cfg, language)?;
    let use_tls = request.uri().scheme_str() == Some("wss");
    let connector = if use_tls {
        tls_connector.clone()
    } else {
        Connector::Plain
    };

    let connect_fut = connect_async_tls_with_config(request, None, true, Some(connector));
    let (mut ws, _resp) = tokio::time::timeout(cfg.connect_timeout, connect_fut)
        .await
        .map_err(|_| {
            SttError::CloudConnectionFailed(format!(
                "cloud WebSocket handshake timed out after {}ms",
                cfg.connect_timeout.as_millis()
            ))
        })?
        .map_err(|err| {
            SttError::CloudConnectionFailed(redact_secret(&err.to_string(), &cfg.api_key))
        })?;

    if let Some(init_msg) = dialect.initial_message(cfg, language) {
        tokio::time::timeout(cfg.connect_timeout, ws.send(init_msg))
            .await
            .map_err(|_| {
                SttError::CloudConnectionFailed("cloud STT handshake message timed out".to_owned())
            })?
            .map_err(|err| {
                SttError::CloudConnectionFailed(redact_secret(&err.to_string(), &cfg.api_key))
            })?;
    }

    Ok(ws)
}

struct SpawnPairParams<'a> {
    session_id: &'a str,
    language: LanguageMode,
    cfg: &'a CloudSttConfig,
    dialect: &'a Arc<dyn CloudSttDialect>,
    tls_connector: &'a Connector,
    transcript_tx: &'a mpsc::Sender<TranscriptEvent>,
    next_segment_id: &'a Arc<AtomicU64>,
    health_state: &'a Arc<Mutex<SharedHealthState>>,
    health_notify: &'a Arc<Notify>,
}

async fn spawn_channel_pair(
    params: SpawnPairParams<'_>,
) -> Result<
    (
        mpsc::Sender<AudioCmd>,
        mpsc::Sender<AudioCmd>,
        JoinHandle<()>,
        JoinHandle<()>,
    ),
    SttError,
> {
    let (you_ws, them_ws) = tokio::try_join!(
        connect_and_init_stream(
            params.dialect.as_ref(),
            params.cfg,
            params.language,
            params.tls_connector
        ),
        connect_and_init_stream(
            params.dialect.as_ref(),
            params.cfg,
            params.language,
            params.tls_connector
        ),
    )?;

    {
        if let Ok(mut guard) = params.health_state.lock() {
            guard.set_connected(SpeakerChannel::You);
            guard.set_connected(SpeakerChannel::Them);
        }
    }
    params.health_notify.notify_one();

    let (you_tx, you_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);
    let (them_tx, them_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);

    let you_task = tokio::spawn(run_channel_worker(
        you_ws,
        ChannelWorkerParams {
            channel: SpeakerChannel::You,
            session_id: params.session_id.to_owned(),
            language: params.language,
            cfg: params.cfg.clone(),
            dialect: Arc::clone(params.dialect),
            tls_connector: params.tls_connector.clone(),
            audio_rx: you_rx,
            transcript_tx: params.transcript_tx.clone(),
            next_segment_id: Arc::clone(params.next_segment_id),
            health_state: Arc::clone(params.health_state),
            health_notify: Arc::clone(params.health_notify),
        },
    ));

    let them_task = tokio::spawn(run_channel_worker(
        them_ws,
        ChannelWorkerParams {
            channel: SpeakerChannel::Them,
            session_id: params.session_id.to_owned(),
            language: params.language,
            cfg: params.cfg.clone(),
            dialect: Arc::clone(params.dialect),
            tls_connector: params.tls_connector.clone(),
            audio_rx: them_rx,
            transcript_tx: params.transcript_tx.clone(),
            next_segment_id: Arc::clone(params.next_segment_id),
            health_state: Arc::clone(params.health_state),
            health_notify: Arc::clone(params.health_notify),
        },
    ));

    Ok((you_tx, them_tx, you_task, them_task))
}

struct ChannelWorkerParams {
    channel: SpeakerChannel,
    session_id: String,
    language: LanguageMode,
    cfg: CloudSttConfig,
    dialect: Arc<dyn CloudSttDialect>,
    tls_connector: Connector,
    audio_rx: mpsc::Receiver<AudioCmd>,
    transcript_tx: mpsc::Sender<TranscriptEvent>,
    next_segment_id: Arc<AtomicU64>,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
}

async fn run_channel_worker(initial_ws: WsStream, mut params: ChannelWorkerParams) {
    let mut current_ws = Some(initial_ws);
    let mut parse_state = DialectParseState::default();
    let mut pending_reconnect: VecDeque<(u64, Vec<u8>)> = VecDeque::new();

    loop {
        if let Some(ws) = current_ws.take() {
            let (mut ws_sink, mut ws_read) = ws.split();
            let mut sent_frames: u64 = 0;
            let mut pre_disconnect: Option<String> = None;

            while let Some((ts_ms, pcm16)) = pending_reconnect.pop_front() {
                parse_state.last_audio_timestamp_ms = ts_ms;
                let msg = params.dialect.encode_audio(pcm16);
                if let Err(err) = ws_sink.send(msg).await {
                    pre_disconnect = Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                    break;
                }
                sent_frames = sent_frames.saturating_add(1);
            }

            let disconnect_reason: Option<String> = if let Some(reason) = pre_disconnect {
                Some(reason)
            } else {
                loop {
                    tokio::select! {
                        maybe_cmd = params.audio_rx.recv() => {
                            match maybe_cmd {
                                None | Some(AudioCmd::Stop) => {
                                    if let Some(stop_msg) = params.dialect.stop_message(sent_frames) {
                                        let _ = ws_sink.send(stop_msg).await;
                                    }
                                    let _ = ws_sink.flush().await;
                                    drain_trailing_messages(
                                        &mut ws_read,
                                        &params,
                                        &mut parse_state,
                                    ).await;
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    let _ = ws_sink.close().await;
                                    return;
                                }
                                Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                    parse_state.last_audio_timestamp_ms = timestamp_ms;
                                    let msg = params.dialect.encode_audio(pcm16);
                                    if let Err(err) = ws_sink.send(msg).await {
                                        break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                    }
                                    sent_frames = sent_frames.saturating_add(1);
                                }
                            }
                        }
                        maybe_msg = ws_read.next() => {
                            match maybe_msg {
                                Some(Ok(Message::Text(txt))) => {
                                    match params.dialect.parse_server_text(
                                        txt.as_str(),
                                        &mut parse_state,
                                        params.channel,
                                        &params.session_id,
                                        params.language,
                                        &params.next_segment_id,
                                    ) {
                                        Ok(events) => {
                                            for ev in events {
                                                if params.transcript_tx.send(ev).await.is_err() {
                                                    return;
                                                }
                                            }
                                        }
                                        Err(err_msg) => {
                                            break Some(redact_secret(&err_msg, &params.cfg.api_key));
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    if let Err(err) = ws_sink.send(Message::Pong(payload)).await {
                                        break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None => {
                                    break Some("remote WebSocket closed".to_owned());
                                }
                                Some(Ok(_)) => {}
                                Some(Err(err)) => {
                                    break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                }
                            }
                        }
                    }
                }
            };

            if let Some(reason) = disconnect_reason {
                parse_state.reset_active_utterance();
                mark_channel_disconnected(
                    &params.health_state,
                    &params.health_notify,
                    params.channel,
                    reason,
                );
            }
        }

        // Reconnect loop with bounded backoff while continuing to drain audio_rx so push_audio never deadlocks.
        let mut backoff = params
            .cfg
            .reconnect_backoff_initial
            .max(Duration::from_millis(10));
        let max_backoff = params.cfg.reconnect_backoff_max.max(backoff);

        loop {
            let sleep_fut = tokio::time::sleep(backoff);
            tokio::pin!(sleep_fut);
            let mut should_stop = false;

            loop {
                tokio::select! {
                    () = &mut sleep_fut => break,
                    maybe_cmd = params.audio_rx.recv() => {
                        match maybe_cmd {
                            None | Some(AudioCmd::Stop) => {
                                should_stop = true;
                                break;
                            }
                            Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                if pending_reconnect.len() >= AUDIO_QUEUE_CAPACITY {
                                    pending_reconnect.pop_front();
                                }
                                pending_reconnect.push_back((timestamp_ms, pcm16));
                            }
                        }
                    }
                }
            }

            if should_stop {
                return;
            }

            let connect_fut = connect_and_init_stream(
                params.dialect.as_ref(),
                &params.cfg,
                params.language,
                &params.tls_connector,
            );
            tokio::pin!(connect_fut);

            let connect_result = loop {
                tokio::select! {
                    res = &mut connect_fut => break Some(res),
                    maybe_cmd = params.audio_rx.recv() => {
                        match maybe_cmd {
                            None | Some(AudioCmd::Stop) => break None,
                            Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                if pending_reconnect.len() >= AUDIO_QUEUE_CAPACITY {
                                    pending_reconnect.pop_front();
                                }
                                pending_reconnect.push_back((timestamp_ms, pcm16));
                            }
                        }
                    }
                }
            };

            match connect_result {
                None => return,
                Some(Ok(new_ws)) => {
                    if let Ok(mut guard) = params.health_state.lock() {
                        guard.set_connected(params.channel);
                    }
                    params.health_notify.notify_one();
                    current_ws = Some(new_ws);
                    break;
                }
                Some(Err(err)) => {
                    let msg = redact_secret(&err.to_string(), &params.cfg.api_key);
                    mark_channel_disconnected(
                        &params.health_state,
                        &params.health_notify,
                        params.channel,
                        msg,
                    );
                    backoff = backoff.saturating_mul(2).min(max_backoff);
                }
            }
        }
    }
}

fn mark_channel_disconnected(
    health_state: &Arc<Mutex<SharedHealthState>>,
    health_notify: &Arc<Notify>,
    channel: SpeakerChannel,
    reason: String,
) {
    if let Ok(mut guard) = health_state.lock() {
        guard.set_disconnected(channel, reason);
    }
    health_notify.notify_one();
}

async fn drain_trailing_messages<S>(
    ws_read: &mut S,
    params: &ChannelWorkerParams,
    parse_state: &mut DialectParseState,
) where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + STOP_DRAIN_TIMEOUT;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let Ok(maybe_msg) = tokio::time::timeout(remaining, ws_read.next()).await else {
            break;
        };
        match maybe_msg {
            Some(Ok(Message::Text(txt))) => {
                if let Ok(events) = params.dialect.parse_server_text(
                    txt.as_str(),
                    parse_state,
                    params.channel,
                    &params.session_id,
                    params.language,
                    &params.next_segment_id,
                ) {
                    for ev in events {
                        if params.transcript_tx.send(ev).await.is_err() {
                            return;
                        }
                    }
                }
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
            Some(Ok(_)) => {}
        }
    }
}

async fn run_health_monitor(
    threshold: Duration,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
    health_tx: watch::Sender<CloudConnectionHealth>,
) {
    loop {
        let (next_health, deadline_opt, stopped) = {
            let Ok(guard) = health_state.lock() else {
                return;
            };
            guard.evaluate(threshold)
        };

        let _ = health_tx.send_if_modified(|cur| {
            if *cur == next_health {
                false
            } else {
                *cur = next_health.clone();
                true
            }
        });

        if stopped {
            return;
        }

        if let Some(deadline) = deadline_opt {
            tokio::select! {
                () = health_notify.notified() => {}
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
            }
        } else {
            health_notify.notified().await;
        }
    }
}

#[async_trait]
impl TranscriptionProvider for CloudWsSttProvider {
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError> {
        validate_cloud_config(&self.config)?;
        if self.session.lock().await.is_some() {
            let _ = self.stop().await;
        }

        let tls_connector = build_ring_tls_connector()?;
        let (transcript_tx, transcript_rx) = mpsc::channel(TRANSCRIPT_CHANNEL_CAPACITY);
        let health_state = Arc::new(Mutex::new(SharedHealthState::new()));
        let health_notify = Arc::new(Notify::new());

        let (you_tx, them_tx, you_task, them_task) = spawn_channel_pair(SpawnPairParams {
            session_id,
            language: cfg.language,
            cfg: &self.config,
            dialect: &self.dialect,
            tls_connector: &tls_connector,
            transcript_tx: &transcript_tx,
            next_segment_id: &self.next_segment_id,
            health_state: &health_state,
            health_notify: &health_notify,
        })
        .await?;

        let _ = self.health_tx.send(CloudConnectionHealth::Connected);
        let health_monitor_task = tokio::spawn(run_health_monitor(
            self.config.fallback_disconnect_threshold,
            Arc::clone(&health_state),
            Arc::clone(&health_notify),
            self.health_tx.clone(),
        ));

        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudConnectionFailed("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = Some((you_tx.clone(), them_tx.clone()));
        }

        let mut session_guard = self.session.lock().await;
        *session_guard = Some(ActiveSession {
            session_id: session_id.to_owned(),
            language: cfg.language,
            tls_connector,
            transcript_tx,
            you_tx,
            them_tx,
            you_task,
            them_task,
            health_monitor_task,
            health_state,
            health_notify,
        });

        Ok(transcript_rx)
    }

    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError> {
        if samples_16khz.is_empty() {
            return Ok(());
        }

        let tx = {
            let guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudDisconnected("audio sender lock poisoned".to_owned())
            })?;
            let (you_tx, them_tx) = guard.as_ref().ok_or(SttError::SessionNotStarted)?;
            match channel {
                SpeakerChannel::You => you_tx.clone(),
                SpeakerChannel::Them => them_tx.clone(),
            }
        };

        let pcm16 = f32_to_pcm16_le(samples_16khz);
        tx.send(AudioCmd::Samples {
            timestamp_ms,
            pcm16,
        })
        .await
        .map_err(|_| SttError::CloudDisconnected("cloud audio channel closed".to_owned()))
    }

    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError> {
        let mut guard = self.session.lock().await;
        let active = guard.as_mut().ok_or(SttError::SessionNotStarted)?;
        if active.language == language {
            return Ok(());
        }

        // Validate target request before tearing down active streams.
        let _ = self.dialect.build_request(&self.config, language)?;

        // Cleanly close existing dual WS connections while keeping the same transcript_tx open.
        if let Ok(mut senders_guard) = self.audio_senders.lock() {
            *senders_guard = None;
        }
        let _ = active.you_tx.send(AudioCmd::Stop).await;
        let _ = active.them_tx.send(AudioCmd::Stop).await;

        let old_you = std::mem::replace(&mut active.you_task, tokio::spawn(async {}));
        let old_them = std::mem::replace(&mut active.them_task, tokio::spawn(async {}));
        let _ = old_you.await;
        let _ = old_them.await;

        let (you_tx, them_tx, you_task, them_task) = match spawn_channel_pair(SpawnPairParams {
            session_id: &active.session_id,
            language,
            cfg: &self.config,
            dialect: &self.dialect,
            tls_connector: &active.tls_connector,
            transcript_tx: &active.transcript_tx,
            next_segment_id: &self.next_segment_id,
            health_state: &active.health_state,
            health_notify: &active.health_notify,
        })
        .await
        {
            Ok(pair) => pair,
            Err(err) => {
                drop(guard);
                let _ = self.stop().await;
                return Err(err);
            }
        };

        active.language = language;
        active.you_tx = you_tx.clone();
        active.them_tx = them_tx.clone();
        active.you_task = you_task;
        active.them_task = them_task;

        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudConnectionFailed("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = Some((you_tx, them_tx));
        }

        Ok(())
    }

    async fn stop(&mut self) -> Result<(), SttError> {
        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudDisconnected("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = None;
        }

        let active = {
            let mut guard = self.session.lock().await;
            guard.take().ok_or(SttError::SessionNotStarted)?
        };

        let _ = active.you_tx.send(AudioCmd::Stop).await;
        let _ = active.them_tx.send(AudioCmd::Stop).await;
        drop(active.you_tx);
        drop(active.them_tx);

        let _ = active.you_task.await;
        let _ = active.them_task.await;

        if let Ok(mut hs) = active.health_state.lock() {
            hs.stopped = true;
        }
        active.health_notify.notify_one();
        let _ = active.health_monitor_task.await;
        drop(active.transcript_tx);

        Ok(())
    }
}
