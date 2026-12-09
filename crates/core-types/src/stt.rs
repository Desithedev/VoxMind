//! Shared speech-to-text configuration and transcript event types.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::audio::SpeakerChannel;

/// Selects whether transcription runs locally on-device or via cloud WebSocket streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SttMode {
    /// On-device Silero VAD and local ASR pipeline.
    #[default]
    Local,
    /// Remote cloud WebSocket streaming STT provider.
    CloudWs,
}

/// Supported cloud WebSocket STT provider backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CloudSttProviderKind {
    /// Deepgram Nova streaming WebSocket API.
    #[default]
    DeepgramNova,
    /// Speechmatics real-time WebSocket API.
    Speechmatics,
    /// OpenAI Realtime transcription WebSocket API.
    OpenAiRealtime,
}

/// Spoken language profile active for transcription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum LanguageMode {
    /// Vietnamese-first transcription pipeline.
    #[default]
    Vietnamese,
    /// English-first transcription pipeline.
    English,
    /// Mixed Vietnamese and English bilingual mode.
    Bilingual,
}

/// Local Vietnamese ASR pipeline choice, separating MIT defaults from opt-in non-commercial models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum VietnameseLocalPipeline {
    /// Commercial-safe MIT default using streaming Moonshine Tiny Vietnamese.
    #[default]
    MitMoonshineStreaming,
    /// Commercial-safe 2-pass MIT pipeline combining Moonshine partial drafts with Whisper Turbo finalization.
    MitMoonshinePlusWhisperTurbo,
    /// Opt-in non-commercial community pipeline requiring explicit license acceptance.
    OptInNonCommercialZipformerMoonshine,
}

/// Unified transcript segment emitted by local or cloud STT providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct TranscriptEvent {
    /// Identifier of the meeting session that produced this event.
    pub session_id: String,
    /// Monotonic segment identifier allowing partial updates to be replaced by a final transcript.
    pub segment_id: u64,
    /// Speaker channel that produced the utterance.
    pub channel: SpeakerChannel,
    /// Recognized transcript text.
    pub text: String,
    /// Whether this segment is finalized (`true`) or an interim hypothesis (`false`).
    pub is_final: bool,
    /// Segment start time relative to session start in milliseconds.
    pub start_ms: u64,
    /// Segment end time relative to session start in milliseconds.
    pub end_ms: u64,
    /// BCP-47 / short language tag such as `"vi"` or `"en"`.
    pub language: String,
    /// Engine identifier such as `"moonshine-streaming-vi"` or `"whisper-turbo"`.
    pub engine: String,
}
