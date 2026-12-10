//! Type-safe IPC Data Transfer Objects shared with the React frontend via `tauri-specta`.
//!
//! Secret credentials (API keys, MCP Bearer tokens, webhook HMAC secrets) are strictly
//! excluded from every readable DTO and replaced with `has_api_key` / `has_auth_token` /
//! `has_secret` flags.

use std::collections::BTreeMap;

use core_types::{
    AskAiTurnState, AudioDeviceInfo, CloudSttProviderKind, CoachingCard, LanguageMode,
    McpInvocationRecord, McpToolProposal, MeetingMetrics, SessionState, SttMode, SummaryDocument,
    TranscriptEvent, VietnameseLocalPipeline,
};
use live_agent::{LlmProfile, LlmProviderKind};
use mcp_host::{
    McpServerConfig, McpServerState, McpServerStatus, McpToolDescriptor, McpTransportConfig,
    ToolPolicy,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use storage_export::{
    MeetingDetail, MeetingRecord, MeetingSearchHit, WebhookDeliveryStatus, WebhookEndpoint,
    WebhookOutboxItem,
};
use stt_engine::{ModelInstallReport, ModelLicense, ModelManifestEntry};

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
    /// Whether the desktop window is currently in compact always-on-top mode.
    pub compact_mode: bool,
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
    /// Total on-disk size in bytes of present required files.
    pub installed_bytes: u64,
    /// Whether SHA-256 checksums have been verified for all required files.
    pub verified_sha256: bool,
    /// Lowercase hexadecimal SHA-256 digests keyed by relative file path.
    pub file_hashes: BTreeMap<String, String>,
}

impl ModelStatusDto {
    /// Builds a [`ModelStatusDto`] from a manifest entry and [`ModelInstallReport`].
    #[must_use]
    pub fn from_manifest_and_report(entry: ModelManifestEntry, report: ModelInstallReport) -> Self {
        Self {
            id: entry.id,
            display_name: entry.display_name,
            license: entry.license.into(),
            is_non_commercial: entry.is_opt_in_non_commercial,
            description: entry.description,
            approx_size_bytes: entry.approx_size_bytes,
            source_repo: entry.source_repo,
            installed: report.installed,
            missing_files: report.missing_files,
            installed_bytes: report.installed_bytes,
            verified_sha256: report.verified_sha256,
            file_hashes: report.file_hashes,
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

/// Execution policy selectable for an MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicyDto {
    /// Runs automatically without prompting (read-only tools only).
    AutoReadOnly,
    /// Prompts for one-tap user confirmation before execution (safe default).
    #[default]
    RequireApproval,
    /// Hidden from the LLM catalog and blocked from execution.
    Disabled,
}

impl From<ToolPolicy> for ToolPolicyDto {
    fn from(policy: ToolPolicy) -> Self {
        match policy {
            ToolPolicy::AutoReadOnly => Self::AutoReadOnly,
            ToolPolicy::RequireApproval => Self::RequireApproval,
            ToolPolicy::Disabled => Self::Disabled,
        }
    }
}

impl From<ToolPolicyDto> for ToolPolicy {
    fn from(policy: ToolPolicyDto) -> Self {
        match policy {
            ToolPolicyDto::AutoReadOnly => Self::AutoReadOnly,
            ToolPolicyDto::RequireApproval => Self::RequireApproval,
            ToolPolicyDto::Disabled => Self::Disabled,
        }
    }
}

/// Runtime connection status of a configured MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum McpServerStateDto {
    /// Configured on disk but not currently connected in the pool.
    #[default]
    Disconnected,
    /// Connected and serving MCP requests.
    Connected,
    /// Transport dropped; next request will attempt an automatic restart within budget.
    Crashed,
    /// Handshake failed or automatic restart budget was exhausted.
    Failed,
}

impl From<McpServerState> for McpServerStateDto {
    fn from(state: McpServerState) -> Self {
        match state {
            McpServerState::Connected => Self::Connected,
            McpServerState::Crashed => Self::Crashed,
            McpServerState::Failed => Self::Failed,
        }
    }
}

/// Sanitized MCP transport descriptor returned to the UI (never includes raw Bearer tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportDto {
    /// Local child process spawned directly without a shell over stdio.
    Stdio {
        /// Executable path or program name resolved via `PATH`.
        command: String,
        /// Verbatim command-line arguments passed to the child process.
        args: Vec<String>,
        /// Extra environment variables supplied to the child process.
        env: BTreeMap<String, String>,
    },
    /// Remote MCP server accessed via Streamable HTTP.
    StreamableHttp {
        /// Validated `http` or `https` endpoint URL without embedded credentials.
        url: String,
        /// Opaque OS keyring reference for the optional Bearer token.
        auth_secret_ref: Option<String>,
        /// Whether a Bearer token is currently stored in OS credential storage.
        has_auth_token: bool,
    },
}

/// Write-only MCP transport configuration accepted by `upsert_mcp_server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportInput {
    /// Local stdio child process settings.
    Stdio {
        /// Executable path or program name.
        command: String,
        /// Verbatim command-line arguments.
        args: Vec<String>,
        /// Extra environment variables.
        env: BTreeMap<String, String>,
    },
    /// Remote Streamable HTTP settings.
    StreamableHttp {
        /// Endpoint URL (`http` or `https` without userinfo credentials).
        url: String,
        /// Optional keyring reference key (defaults automatically when `auth_token` is provided).
        auth_secret_ref: Option<String>,
    },
}

/// Sanitized MCP tool descriptor with resolved effective policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpToolDescriptorDto {
    /// Owning MCP server identifier.
    pub server_id: String,
    /// Tool name advertised by the MCP server.
    pub tool_name: String,
    /// Optional human-readable description.
    pub description: Option<String>,
    /// JSON Schema of tool arguments serialized as JSON text.
    pub input_schema_json: String,
    /// Server-provided `readOnlyHint` annotation, if declared.
    pub read_only_hint: Option<bool>,
    /// Effective execution policy after applying default-deny rules and user overrides.
    pub effective_policy: ToolPolicyDto,
}

impl From<McpToolDescriptor> for McpToolDescriptorDto {
    fn from(tool: McpToolDescriptor) -> Self {
        Self {
            server_id: tool.server_id,
            tool_name: tool.tool_name,
            description: tool.description,
            input_schema_json: tool.input_schema_json,
            read_only_hint: tool.read_only_hint,
            effective_policy: tool.effective_policy.into(),
        }
    }
}

/// Sanitized MCP server configuration and live connection state returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpServerDto {
    /// Stable unique server identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled for live and pre-call use.
    pub enabled: bool,
    /// Optional server-wide default policy override.
    pub default_tool_policy: Option<ToolPolicyDto>,
    /// User-configured per-tool policy overrides keyed by tool name.
    pub tool_policies: BTreeMap<String, ToolPolicyDto>,
    /// Sanitized transport settings.
    pub transport: McpTransportDto,
    /// Whether a Bearer token is stored in OS credential storage for this server.
    pub has_auth_token: bool,
    /// Current pool connection state.
    pub state: McpServerStateDto,
    /// Number of automatic restarts since the last explicit connect.
    pub restart_count: u32,
    /// Most recent secret-redacted error message, if any.
    pub last_error: Option<String>,
    /// Cached tools discovered from this server, if connected.
    pub tools: Vec<McpToolDescriptorDto>,
}

impl McpServerDto {
    /// Builds a sanitized [`McpServerDto`] combining config, keyring presence, pool status, and tools.
    #[must_use]
    pub fn from_config_and_runtime(
        cfg: &McpServerConfig,
        has_auth_token: bool,
        status: Option<&McpServerStatus>,
        tools: Vec<McpToolDescriptor>,
    ) -> Self {
        let transport = match &cfg.transport {
            McpTransportConfig::Stdio { command, args, env } => McpTransportDto::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: env.clone(),
            },
            McpTransportConfig::StreamableHttp {
                url,
                auth_secret_ref,
            } => McpTransportDto::StreamableHttp {
                url: url.clone(),
                auth_secret_ref: auth_secret_ref.clone(),
                has_auth_token,
            },
        };
        let tool_policies = cfg
            .tool_policies
            .iter()
            .map(|(k, v)| (k.clone(), (*v).into()))
            .collect();
        let (state, restart_count, last_error) = match status {
            Some(st) => (st.state.into(), st.restart_count, st.last_error.clone()),
            None => (McpServerStateDto::Disconnected, 0, None),
        };
        Self {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            enabled: cfg.enabled,
            default_tool_policy: cfg.default_tool_policy.map(Into::into),
            tool_policies,
            transport,
            has_auth_token,
            state,
            restart_count,
            last_error,
            tools: tools.into_iter().map(Into::into).collect(),
        }
    }
}

/// Write-only payload for creating or updating an MCP server configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UpsertMcpServerInput {
    /// Stable unique server identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Whether this server is enabled.
    pub enabled: bool,
    /// Optional server-wide default policy override.
    pub default_tool_policy: Option<ToolPolicyDto>,
    /// Per-tool policy overrides keyed by tool name.
    pub tool_policies: BTreeMap<String, ToolPolicyDto>,
    /// Transport settings (`stdio` or `streamable_http`).
    pub transport: McpTransportInput,
    /// Write-only Bearer token (`None` keeps existing token, `""` clears it).
    pub auth_token: Option<String>,
}

/// Result returned by `test_mcp_server` after attempting handshake and tool discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpServerTestResultDto {
    /// Identifier of the tested server.
    pub server_id: String,
    /// Whether connecting and listing tools succeeded.
    pub ok: bool,
    /// Resulting pool connection state.
    pub state: McpServerStateDto,
    /// Number of tools discovered on success.
    pub tool_count: u32,
    /// Discovered tools with resolved effective policies.
    pub tools: Vec<McpToolDescriptorDto>,
    /// Secret-redacted error message on failure.
    pub error: Option<String>,
}

/// Input payload for updating a single MCP tool's execution policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SetMcpToolPolicyInput {
    /// Target MCP server identifier.
    pub server_id: String,
    /// Target MCP tool name.
    pub tool_name: String,
    /// New execution policy (`auto_read_only`, `require_approval`, or `disabled`).
    pub policy: ToolPolicyDto,
}

/// Input payload for running an MCP tool manually during pre-call preparation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RunPreCallMcpToolInput {
    /// Target MCP server identifier.
    pub server_id: String,
    /// Target tool name to execute.
    pub tool_name: String,
    /// JSON object string representing tool arguments (empty or `"{}"` for none).
    pub arguments_json: String,
}

/// Response returned by `ask_ai_now`, capturing either completion or a tool-approval pause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AskAiTurnResponseDto {
    /// Unique identifier of this Ask AI turn.
    pub ask_id: String,
    /// Current Ask AI state (`completed` or `awaiting_tool_approval`).
    pub state: AskAiTurnState,
    /// Completed `ManualAnswer` card when the turn finished immediately.
    pub card: Option<CoachingCard>,
    /// Pending MCP tool proposal when the turn paused for one-tap approval.
    pub pending_proposal: Option<McpToolProposal>,
    /// Any `AutoReadOnly` MCP invocations executed during this turn slice.
    pub mcp_records: Vec<McpInvocationRecord>,
}

/// Response returned by `approve_mcp_tool` and `reject_mcp_tool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpProposalResolutionDto {
    /// Final persisted MCP invocation audit record (`completed`, `failed`, or `rejected`).
    pub record: McpInvocationRecord,
    /// Resumed Ask AI turn outcome when the proposal had paused an Ask AI request.
    pub resumed_ask_ai: Option<AskAiTurnResponseDto>,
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
