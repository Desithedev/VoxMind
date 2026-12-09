//! Type-safe IPC Data Transfer Objects shared with the React frontend via `tauri-specta`.
//!
//! Secret credentials (API keys, webhook HMAC secrets) are strictly excluded from every
//! readable DTO and replaced with `has_api_key` / `has_secret` flags.

use core_types::{
    AudioDeviceInfo, CloudSttProviderKind, CoachingCard, LanguageMode, McpInvocationRecord,
    MeetingMetrics, SessionState, SttMode, SummaryDocument, TranscriptEvent,
    VietnameseLocalPipeline,
};
use live_agent::{LlmProfile, LlmProviderKind};
use serde::{Deserialize, Serialize};
use specta::Type;
use storage_export::{
    MeetingDetail, MeetingRecord, MeetingSearchHit, WebhookDeliveryStatus, WebhookEndpoint,
    WebhookOutboxItem,
};
use stt_engine::{ModelLicense, ModelManifestEntry};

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
    /// Whether a cloud STT API key is currently present in OS credential storage.
    pub has_cloud_stt_api_key: bool,
}

/// Write-only settings payload carrying optional secret updates into OS credential storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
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

/// Sanitized webhook endpoint descriptor returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WebhookEndpointDto {
    /// Unique endpoint identifier.
    pub id: String,
    /// Friendly display label.
    pub name: String,
    /// Target platform (`"n8n"`, `"zapier"`, `"crm"`, or `"custom"`).
    pub platform: String,
    /// HTTP/HTTPS destination URL.
    pub url: String,
    /// Opaque keyring reference used for HMAC-SHA256 signing.
    pub secret_ref: String,
    /// Whether the endpoint is enabled.
    pub enabled: bool,
    /// Whether completed meetings automatically enqueue delivery jobs to this endpoint.
    pub auto_send_on_complete: bool,
    /// Whether a signing secret exists in OS credential storage for `secret_ref`.
    pub has_secret: bool,
}

impl WebhookEndpointDto {
    /// Builds a [`WebhookEndpointDto`] with the resolved `has_secret` indicator.
    #[must_use]
    pub fn from_record(ep: WebhookEndpoint, has_secret: bool) -> Self {
        Self {
            id: ep.id,
            name: ep.name,
            platform: ep.platform,
            url: ep.url,
            secret_ref: ep.secret_ref,
            enabled: ep.enabled,
            auto_send_on_complete: ep.auto_send_on_complete,
            has_secret,
        }
    }
}

/// Write-only payload for creating or updating a webhook endpoint and optional HMAC secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UpsertWebhookInput {
    /// Endpoint identifier.
    pub id: String,
    /// Friendly display label.
    pub name: String,
    /// Platform label (`"n8n"`, `"zapier"`, `"crm"`, `"custom"`).
    pub platform: String,
    /// Target HTTP/HTTPS URL.
    pub url: String,
    /// Opaque credential reference key.
    pub secret_ref: String,
    /// Whether this endpoint is active.
    pub enabled: bool,
    /// Whether completed calls automatically enqueue delivery.
    pub auto_send_on_complete: bool,
    /// Optional HMAC secret (`None` preserves existing secret, `""` clears it).
    pub secret: Option<String>,
}

/// Delivery status of a queued webhook outbox job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDeliveryStatusDto {
    /// Queued for initial attempt or scheduled backoff retry.
    Pending,
    /// Acknowledged with HTTP 2xx by the remote server.
    Delivered,
    /// Exhausted maximum retries and awaiting manual retry.
    Failed,
}

impl From<WebhookDeliveryStatus> for WebhookDeliveryStatusDto {
    fn from(status: WebhookDeliveryStatus) -> Self {
        match status {
            WebhookDeliveryStatus::Pending => Self::Pending,
            WebhookDeliveryStatus::Delivered => Self::Delivered,
            WebhookDeliveryStatus::Failed => Self::Failed,
        }
    }
}

/// Sanitized webhook delivery outbox entry for UI status inspection and manual retries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WebhookOutboxDto {
    /// Unique outbox delivery identifier.
    pub id: String,
    /// Associated meeting identifier.
    pub meeting_id: String,
    /// Target endpoint identifier.
    pub endpoint_id: String,
    /// Current delivery state.
    pub status: WebhookDeliveryStatusDto,
    /// Number of delivery attempts executed so far.
    pub attempt_count: u32,
    /// Next retry timestamp in Unix epoch milliseconds.
    pub next_retry_at: i64,
    /// Secret-redacted error message from the latest failed attempt.
    pub last_error: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl From<WebhookOutboxItem> for WebhookOutboxDto {
    fn from(item: WebhookOutboxItem) -> Self {
        Self {
            id: item.id,
            meeting_id: item.meeting_id,
            endpoint_id: item.endpoint_id,
            status: item.status.into(),
            attempt_count: item.attempt_count,
            next_retry_at: item.next_retry_at,
            last_error: item.last_error,
            created_at: item.created_at,
            updated_at: item.updated_at,
        }
    }
}

/// Meeting metadata record exposed over IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingRecordDto {
    /// Unique meeting identifier.
    pub id: String,
    /// Meeting title.
    pub title: String,
    /// Start timestamp in Unix epoch milliseconds.
    pub started_at: i64,
    /// End timestamp in Unix epoch milliseconds, if finalized.
    pub ended_at: Option<i64>,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Current lifecycle state.
    pub status: SessionState,
    /// STT mode used for this meeting.
    pub stt_mode: SttMode,
    /// Spoken language mode used for this meeting.
    pub language_mode: LanguageMode,
    /// Optional recorded stereo WAV file path.
    pub audio_path: Option<String>,
    /// Pre-call preparation notes.
    pub pre_call_brief: String,
    /// Deterministic conversation metrics.
    pub metrics: Option<MeetingMetrics>,
}

impl From<MeetingRecord> for MeetingRecordDto {
    fn from(record: MeetingRecord) -> Self {
        Self {
            id: record.id,
            title: record.title,
            started_at: record.started_at,
            ended_at: record.ended_at,
            duration_ms: record.duration_ms,
            status: record.status,
            stt_mode: record.stt_mode,
            language_mode: record.language_mode,
            audio_path: record.audio_path,
            pre_call_brief: record.pre_call_brief,
            metrics: record.metrics,
        }
    }
}

/// Complete post-call or historical meeting snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingDetailDto {
    /// Meeting header record.
    pub meeting: MeetingRecordDto,
    /// Chronological finalized transcript segments.
    pub transcript: Vec<TranscriptEvent>,
    /// Live coaching and Ask AI cards recorded during the session.
    pub live_insights: Vec<CoachingCard>,
    /// Audited MCP invocations executed or proposed during the session.
    pub mcp_invocations: Vec<McpInvocationRecord>,
    /// Three-part post-call summary document, if generated.
    pub summary: Option<SummaryDocument>,
    /// Model identifier used to generate the summary, if available.
    pub summary_model_used: Option<String>,
    /// Summary update timestamp in Unix epoch milliseconds.
    pub summary_updated_at: Option<i64>,
    /// Webhook outbox deliveries associated with this meeting.
    pub outbox_items: Vec<WebhookOutboxDto>,
}

impl MeetingDetailDto {
    /// Converts a [`storage_export::MeetingDetail`] and outbox list into [`MeetingDetailDto`].
    #[must_use]
    pub fn from_storage(detail: MeetingDetail, outbox: Vec<WebhookOutboxItem>) -> Self {
        Self {
            meeting: detail.meeting.into(),
            transcript: detail.transcript,
            live_insights: detail.live_insights,
            mcp_invocations: detail.mcp_invocations,
            summary: detail.summary,
            summary_model_used: detail.summary_model_used,
            summary_updated_at: detail.summary_updated_at,
            outbox_items: outbox.into_iter().map(Into::into).collect(),
        }
    }
}

/// FTS5 search hit returned by `search_meetings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingSearchHitDto {
    /// Matched meeting header record.
    pub meeting: MeetingRecordDto,
    /// Highlighted snippet matching the search query.
    pub snippet: String,
    /// SQLite BM25 relevance rank.
    pub rank: f64,
}

impl From<MeetingSearchHit> for MeetingSearchHitDto {
    fn from(hit: MeetingSearchHit) -> Self {
        Self {
            meeting: hit.meeting.into(),
            snippet: hit.snippet,
            rank: hit.rank,
        }
    }
}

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
    /// Non-fatal notice explaining automatic fallback or summary status, if any.
    pub fallback_notice: Option<String>,
    /// Any meetings automatically recovered from a prior crash on startup.
    pub recovered_meetings: Vec<MeetingRecordDto>,
    /// Latest deterministic conversation metrics.
    pub metrics: MeetingMetrics,
}

/// License classification for a local STT model entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ModelLicenseDto {
    /// Commercial-safe MIT license.
    Mit,
    /// Creative Commons Attribution-NonCommercial-NoDerivatives 4.0.
    CcByNcNd40,
    /// Moonshine Community License (non-commercial / under $1M revenue).
    MoonshineCommunityLicense,
}

impl From<ModelLicense> for ModelLicenseDto {
    fn from(license: ModelLicense) -> Self {
        match license {
            ModelLicense::Mit => Self::Mit,
            ModelLicense::CcByNcNd40 => Self::CcByNcNd40,
            ModelLicense::MoonshineCommunityLicense => Self::MoonshineCommunityLicense,
        }
    }
}

/// Local STT model manifest item with current on-disk installation status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModelStatusDto {
    /// Stable model identifier (`<models_dir>/<id>/`).
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// License classification.
    pub license: ModelLicenseDto,
    /// Whether this model belongs to the opt-in non-commercial tab.
    pub is_non_commercial: bool,
    /// Role and language coverage summary.
    pub description: String,
    /// Approximate download size on disk in bytes.
    pub approx_size_bytes: u64,
    /// Upstream Hugging Face / GitHub repository slug.
    pub source_repo: String,
    /// Whether all required files exist locally and pass validation.
    pub installed: bool,
    /// List of missing or invalid file paths if not yet installed.
    pub missing_files: Vec<String>,
}

impl ModelStatusDto {
    /// Builds a [`ModelStatusDto`] from a manifest entry and validation summary.
    #[must_use]
    pub fn from_manifest(
        entry: ModelManifestEntry,
        installed: bool,
        missing_files: Vec<String>,
    ) -> Self {
        Self {
            id: entry.id,
            display_name: entry.display_name,
            license: entry.license.into(),
            is_non_commercial: entry.is_opt_in_non_commercial,
            description: entry.description,
            approx_size_bytes: entry.approx_size_bytes,
            source_repo: entry.source_repo,
            installed,
            missing_files,
        }
    }
}

/// Result returned after exporting a meeting to Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ExportMarkdownResultDto {
    /// Canonical filesystem path of the exported `.md` file.
    pub path: String,
    /// Rendered Markdown contents written to disk.
    pub markdown: String,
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
    /// Recent meeting history ordered newest-first.
    pub recent_meetings: Vec<MeetingRecordDto>,
}
