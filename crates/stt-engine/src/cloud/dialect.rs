//! Wire-protocol Strategy trait ([`CloudSttDialect`]), shared parse state, and dialect factory.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use core_types::{CloudSttProviderKind, LanguageMode, SpeakerChannel, TranscriptEvent};
use http::HeaderValue;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::cloud::config::CloudSttConfig;
use crate::cloud::deepgram::DeepgramNovaDialect;
use crate::cloud::openai_realtime::OpenAiRealtimeDialect;
use crate::cloud::speechmatics::SpeechmaticsDialect;
use crate::error::{redact_secret, SttError};

/// Per-channel parser state carried across incoming WebSocket messages.
#[derive(Debug, Default)]
pub struct DialectParseState {
    pub(super) active_segment_id: Option<u64>,
    pub(super) active_item_id: Option<String>,
    pub(super) delta_buffer: String,
    pub(super) last_audio_timestamp_ms: u64,
    pub(super) utterance_start_ms: Option<u64>,
    pub(super) had_partial: bool,
}

impl DialectParseState {
    pub(super) fn reset_active_utterance(&mut self) {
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

/// Returns the [`CloudSttDialect`] implementation corresponding to `kind`.
#[must_use]
pub fn dialect_for_kind(kind: CloudSttProviderKind) -> Arc<dyn CloudSttDialect> {
    match kind {
        CloudSttProviderKind::DeepgramNova => Arc::new(DeepgramNovaDialect),
        CloudSttProviderKind::Speechmatics => Arc::new(SpeechmaticsDialect),
        CloudSttProviderKind::OpenAiRealtime => Arc::new(OpenAiRealtimeDialect),
    }
}

pub(super) fn build_ws_request_with_auth(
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

pub(super) fn language_tag(language: LanguageMode) -> &'static str {
    match language {
        LanguageMode::Vietnamese => "vi",
        LanguageMode::English => "en",
        LanguageMode::Bilingual => "multi",
    }
}

pub(super) fn secs_to_ms(secs: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        0
    } else {
        (secs * 1000.0).round() as u64
    }
}

pub(super) fn allocate_or_reuse_segment_id(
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
