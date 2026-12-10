//! Type-safe IPC Data Transfer Objects shared with the React frontend via `tauri-specta`.
//!
//! Secret credentials (API keys, MCP Bearer tokens, webhook HMAC secrets) are strictly
//! excluded from every readable DTO and replaced with `has_api_key` / `has_auth_token` /
//! `has_secret` flags.

mod mcp;
mod meeting;
mod model;
mod session;
mod settings;
mod webhook;

#[doc(inline)]
pub use self::mcp::{
    AskAiTurnResponseDto, McpProposalResolutionDto, McpServerDto, McpServerStateDto,
    McpServerTestResultDto, McpToolDescriptorDto, McpTransportDto, McpTransportInput,
    RunPreCallMcpToolInput, SetMcpToolPolicyInput, ToolPolicyDto, UpsertMcpServerInput,
};
#[doc(inline)]
pub use self::meeting::{
    ExportMarkdownResultDto, MeetingDetailDto, MeetingRecordDto, MeetingSearchHitDto,
};
#[doc(inline)]
pub use self::model::{ModelLicenseDto, ModelStatusDto};
#[doc(inline)]
pub use self::session::{
    AudioDevicesDto, BootstrapStateDto, SessionSnapshotDto, StartMeetingRequest,
};
#[doc(inline)]
pub use self::settings::{AppSettingsDto, LlmProfileDto, LlmProviderKindDto, SaveAppSettingsInput};
#[doc(inline)]
pub use self::webhook::{
    UpsertWebhookInput, WebhookDeliveryStatusDto, WebhookEndpointDto, WebhookOutboxDto,
};
