//! Session lifecycle, audio device enumeration, and desktop bootstrap IPC DTOs.

use core_types::{
    AudioDeviceInfo, LanguageMode, MeetingMetrics, SessionState, SttMode, VietnameseLocalPipeline,
};
use serde::{Deserialize, Serialize};
use specta::Type;

use super::mcp::McpServerDto;
use super::meeting::MeetingRecordDto;
use super::model::ModelStatusDto;
use super::settings::AppSettingsDto;
use super::webhook::WebhookEndpointDto;

/// Enumerated OS audio input and output loopback devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AudioDevicesDto {
    /// Available microphone capture devices.
    pub inputs: Vec<AudioDeviceInfo>,
    /// Available playback / loopback capture devices.
    pub outputs: Vec<AudioDeviceInfo>,
}

/// Request payload for starting a live recording and transcription session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StartMeetingRequest {
    /// Human-readable meeting title.
    pub title: String,
    /// Optional pre-call agenda, customer context, and goals.
    pub pre_call_brief: String,
    /// Optional STT mode override for this session.
    pub stt_mode: Option<SttMode>,
    /// Optional spoken language override for this session.
    pub language_mode: Option<LanguageMode>,
    /// Optional Vietnamese local ASR pipeline override.
    pub vi_pipeline: Option<VietnameseLocalPipeline>,
    /// Explicit non-commercial license acceptance override.
    pub non_commercial_license_accepted: Option<bool>,
    /// Optional microphone device ID override.
    pub input_device_id: Option<String>,
    /// Optional system loopback device ID override.
    pub output_device_id: Option<String>,
}

/// Live snapshot of the desktop session state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SessionSnapshotDto {
    /// Current session state.
    pub state: SessionState,
    /// Active meeting ID if recording, paused, or finalizing.
    pub active_meeting_id: Option<String>,
    /// Active meeting title if a session is open.
    pub active_title: Option<String>,
    /// Active STT mode.
    pub stt_mode: SttMode,
    /// Active spoken language mode.
    pub language_mode: LanguageMode,
    /// Whether the desktop window is currently in compact always-on-top mode.
    pub compact_mode: bool,
    /// Non-fatal notice explaining automatic fallback or summary status, if any.
    pub fallback_notice: Option<String>,
    /// Any meetings automatically recovered from a prior crash on startup.
    pub recovered_meetings: Vec<MeetingRecordDto>,
    /// Latest deterministic conversation metrics.
    pub metrics: MeetingMetrics,
}

/// Initial state payload loaded by the desktop frontend on boot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct BootstrapStateDto {
    /// Current session state machine snapshot (including recovered meetings).
    pub session: SessionSnapshotDto,
    /// Current sanitized application settings.
    pub settings: AppSettingsDto,
    /// Enumerated local audio input and output devices.
    pub audio_devices: AudioDevicesDto,
    /// Local STT model catalog separated into MIT and opt-in entries.
    pub models: Vec<ModelStatusDto>,
    /// Configured webhook endpoints with `has_secret` flags.
    pub webhooks: Vec<WebhookEndpointDto>,
    /// Configured MCP servers with live pool states, discovered tools, and `has_auth_token` flags.
    pub mcp_servers: Vec<McpServerDto>,
    /// Recent meeting history ordered newest-first.
    pub recent_meetings: Vec<MeetingRecordDto>,
}
