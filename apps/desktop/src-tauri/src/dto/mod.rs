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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use core_types::{CloudSttProviderKind, LanguageMode, SttMode, VietnameseLocalPipeline};

    use super::*;

    #[test]
    fn write_only_dto_debug_redacts_all_plaintext_secrets() {
        let settings_input = SaveAppSettingsInput {
            settings: AppSettingsDto {
                stt_mode: SttMode::Local,
                cloud_stt_provider: CloudSttProviderKind::DeepgramNova,
                language_mode: LanguageMode::Vietnamese,
                vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
                non_commercial_license_accepted: false,
                selected_input_device_id: None,
                selected_output_device_id: None,
                aec_enabled: true,
                headphone_mode: false,
                noise_suppression: true,
                agc_enabled: true,
                record_audio_wav: false,
                models_dir: String::new(),
                export_dir: String::new(),
                fast_llm: LlmProfileDto {
                    id: "fast".to_owned(),
                    name: "Fast".to_owned(),
                    provider: LlmProviderKindDto::OpenAiCompatible,
                    base_url: "http://localhost:11434/v1".to_owned(),
                    model: "qwen2.5:7b".to_owned(),
                    secret_ref: "fast-ref".to_owned(),
                    temperature: 0.2,
                    max_tokens: 512,
                    has_api_key: false,
                },
                strong_llm: LlmProfileDto {
                    id: "strong".to_owned(),
                    name: "Strong".to_owned(),
                    provider: LlmProviderKindDto::OpenAiCompatible,
                    base_url: "http://localhost:11434/v1".to_owned(),
                    model: "qwen2.5:14b".to_owned(),
                    secret_ref: "strong-ref".to_owned(),
                    temperature: 0.2,
                    max_tokens: 1024,
                    has_api_key: false,
                },
                cloud_stt_secret_ref: "stt-ref".to_owned(),
                cloud_stt_endpoint_override: None,
                has_cloud_stt_api_key: false,
            },
            fast_llm_api_key: Some("sk-fast-secret-123".to_owned()),
            strong_llm_api_key: Some("sk-strong-secret-456".to_owned()),
            cloud_stt_api_key: Some("dg-cloud-secret-789".to_owned()),
        };
        let s_dbg = format!("{settings_input:?}");
        assert!(!s_dbg.contains("sk-fast-secret-123"));
        assert!(!s_dbg.contains("sk-strong-secret-456"));
        assert!(!s_dbg.contains("dg-cloud-secret-789"));
        assert!(s_dbg.contains("[redacted]"));

        let mcp_input = UpsertMcpServerInput {
            id: "crm".to_owned(),
            name: "CRM".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::StreamableHttp {
                url: "https://mcp.example.com".to_owned(),
                auth_secret_ref: None,
            },
            auth_token: Some("mcp-bearer-secret-999".to_owned()),
        };
        let m_dbg = format!("{mcp_input:?}");
        assert!(!m_dbg.contains("mcp-bearer-secret-999"));
        assert!(m_dbg.contains("[redacted]"));

        let webhook_input = UpsertWebhookInput {
            id: "wh-1".to_owned(),
            name: "n8n".to_owned(),
            platform: "n8n".to_owned(),
            url: "https://hooks.example.com/call".to_owned(),
            secret_ref: "wh-ref".to_owned(),
            enabled: true,
            auto_send_on_complete: true,
            secret: Some("hmac-secret-xyz".to_owned()),
        };
        let w_dbg = format!("{webhook_input:?}");
        assert!(!w_dbg.contains("hmac-secret-xyz"));
        assert!(w_dbg.contains("[redacted]"));
    }
}
