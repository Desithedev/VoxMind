//! Application settings and LLM profile IPC DTOs (strictly free of raw secrets).

use core_types::{CloudSttProviderKind, LanguageMode, SttMode, VietnameseLocalPipeline};
use live_agent::{LlmProfile, LlmProviderKind};
use serde::{Deserialize, Serialize};
use specta::Type;

/// Wire protocol dialect selectable for an LLM profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderKindDto {
    /// OpenAI `/v1/chat/completions` compatible HTTP/SSE API.
    #[default]
    OpenAiCompatible,
    /// Anthropic native `/v1/messages` API.
    AnthropicNative,
}

impl From<LlmProviderKind> for LlmProviderKindDto {
    fn from(kind: LlmProviderKind) -> Self {
        match kind {
            LlmProviderKind::OpenAiCompatible => Self::OpenAiCompatible,
            LlmProviderKind::AnthropicNative => Self::AnthropicNative,
        }
    }
}

impl From<LlmProviderKindDto> for LlmProviderKind {
    fn from(kind: LlmProviderKindDto) -> Self {
        match kind {
            LlmProviderKindDto::OpenAiCompatible => Self::OpenAiCompatible,
            LlmProviderKindDto::AnthropicNative => Self::AnthropicNative,
        }
    }
}

/// Sanitized LLM profile DTO exposing `has_api_key` instead of raw secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct LlmProfileDto {
    /// Profile identifier (`"fast"` or `"strong"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Protocol dialect (`open_ai_compatible` or `anthropic_native`).
    pub provider: LlmProviderKindDto,
    /// Base HTTP or HTTPS endpoint URL.
    pub base_url: String,
    /// Model identifier sent to the provider.
    pub model: String,
    /// Opaque key reference inside OS credential storage.
    pub secret_ref: String,
    /// Sampling temperature (`0.0..=2.0`).
    pub temperature: f32,
    /// Maximum tokens generated per response.
    pub max_tokens: u32,
    /// Whether a credential currently exists in the OS keyring for `secret_ref`.
    pub has_api_key: bool,
}

impl LlmProfileDto {
    /// Converts this DTO into a [`live_agent::LlmProfile`].
    #[must_use]
    pub fn to_live_profile(&self) -> LlmProfile {
        LlmProfile {
            id: self.id.clone(),
            name: self.name.clone(),
            provider: self.provider.into(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            secret_ref: self.secret_ref.clone(),
            temperature: self.temperature,
            max_tokens: self.max_tokens,
        }
    }
}

/// Persistent desktop application settings (strictly free of raw secrets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct AppSettingsDto {
    /// Active transcription mode (`local` or `cloud_ws`).
    pub stt_mode: SttMode,
    /// Preferred cloud WebSocket STT provider when `stt_mode == cloud_ws`.
    pub cloud_stt_provider: CloudSttProviderKind,
    /// Active spoken language profile.
    pub language_mode: LanguageMode,
    /// Selected local Vietnamese ASR pipeline.
    pub vi_pipeline: VietnameseLocalPipeline,
    /// Explicit opt-in acceptance for non-commercial local STT models.
    pub non_commercial_license_accepted: bool,
    /// Preferred input (microphone) device ID, or `None` for OS default.
    pub selected_input_device_id: Option<String>,
    /// Preferred output (loopback) device ID, or `None` for OS default.
    pub selected_output_device_id: Option<String>,
    /// Whether acoustic echo cancellation is enabled.
    pub aec_enabled: bool,
    /// Headphone mode disabling aggressive AEC while keeping NS/AGC.
    pub headphone_mode: bool,
    /// Background noise suppression toggle.
    pub noise_suppression: bool,
    /// Adaptive digital gain control toggle.
    pub agc_enabled: bool,
    /// Whether stereo 48 kHz WAV recording (`L=You, R=Them`) is written during calls.
    pub record_audio_wav: bool,
    /// Directory storing downloaded local STT model subdirectories.
    pub models_dir: String,
    /// Default directory for exported Markdown meeting notes.
    pub export_dir: String,
    /// Low-latency LLM profile used for live coaching and Ask AI.
    pub fast_llm: LlmProfileDto,
    /// High-capability LLM profile used for post-call 3-part summaries.
    pub strong_llm: LlmProfileDto,
    /// Opaque credential reference for the cloud STT API key.
    pub cloud_stt_secret_ref: String,
    /// Optional custom WebSocket endpoint URL overriding the cloud STT provider default (never stores secrets).
    #[serde(default)]
    pub cloud_stt_endpoint_override: Option<String>,
    /// Whether a cloud STT API key is currently present in OS credential storage.
    pub has_cloud_stt_api_key: bool,
}

/// Write-only settings payload carrying optional secret updates into OS credential storage.
#[derive(Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SaveAppSettingsInput {
    /// Updated configuration fields.
    pub settings: AppSettingsDto,
    /// Optional updated fast LLM API key (`None` leaves existing key untouched, `""` clears it).
    pub fast_llm_api_key: Option<String>,
    /// Optional updated strong LLM API key (`None` leaves existing key untouched, `""` clears it).
    pub strong_llm_api_key: Option<String>,
    /// Optional updated cloud STT API key (`None` leaves existing key untouched, `""` clears it).
    pub cloud_stt_api_key: Option<String>,
}

impl std::fmt::Debug for SaveAppSettingsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveAppSettingsInput")
            .field("settings", &self.settings)
            .field(
                "fast_llm_api_key",
                &self.fast_llm_api_key.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "strong_llm_api_key",
                &self.strong_llm_api_key.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "cloud_stt_api_key",
                &self.cloud_stt_api_key.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}
