//! Shared domain models, enums, and DTOs for the Rust Live Meeting Agent workspace.
//!
//! All public types derive [`serde::Serialize`], [`serde::Deserialize`], and
//! [`specta::Type`] so backend crates and the Tauri frontend share a single
//! strongly typed contract.

#![warn(missing_docs)]

pub mod agent;
pub mod audio;
pub mod session;
pub mod stt;

#[doc(inline)]
pub use agent::{
    ActionItem, AskAiTurnState, CoachingCard, CoachingCardKind, KeyPointItem, McpInvocationOrigin,
    McpInvocationRecord, McpInvocationStatus, McpToolProposal, SummaryDocument,
};
#[doc(inline)]
pub use audio::{AudioDeviceInfo, AudioMeterReading, SpeakerChannel};
#[doc(inline)]
pub use session::{MeetingMetrics, SessionState};
#[doc(inline)]
pub use stt::{
    CloudSttProviderKind, LanguageMode, SttMode, TranscriptEvent, VietnameseLocalPipeline,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configs_and_metrics_match_spec() {
        assert_eq!(SttMode::default(), SttMode::Local);
        assert_eq!(
            CloudSttProviderKind::default(),
            CloudSttProviderKind::DeepgramNova
        );
        assert_eq!(LanguageMode::default(), LanguageMode::Vietnamese);
        assert_eq!(
            VietnameseLocalPipeline::default(),
            VietnameseLocalPipeline::MitMoonshineStreaming
        );
        assert_eq!(SessionState::default(), SessionState::Idle);

        let metrics = MeetingMetrics::default();
        assert_eq!(metrics.you_talk_ms, 0);
        assert_eq!(metrics.them_talk_ms, 0);
        assert_eq!(metrics.you_ratio, 0.0);
        assert_eq!(metrics.you_wpm, 0);
        assert_eq!(metrics.them_wpm, 0);
        assert_eq!(metrics.overlap_count, 0);
        assert!(!metrics.monologue_alert_active);
        assert_eq!(metrics.current_monologue_secs, 0);
    }

    #[test]
    fn specta_type_definitions_register_cleanly() {
        let mut types = specta::Types::default();
        types
            .register_mut::<SpeakerChannel>()
            .register_mut::<AudioDeviceInfo>()
            .register_mut::<AudioMeterReading>()
            .register_mut::<SttMode>()
            .register_mut::<CloudSttProviderKind>()
            .register_mut::<LanguageMode>()
            .register_mut::<VietnameseLocalPipeline>()
            .register_mut::<TranscriptEvent>()
            .register_mut::<SessionState>()
            .register_mut::<MeetingMetrics>()
            .register_mut::<CoachingCardKind>()
            .register_mut::<CoachingCard>()
            .register_mut::<McpInvocationOrigin>()
            .register_mut::<McpInvocationStatus>()
            .register_mut::<McpToolProposal>()
            .register_mut::<McpInvocationRecord>()
            .register_mut::<AskAiTurnState>()
            .register_mut::<KeyPointItem>()
            .register_mut::<ActionItem>()
            .register_mut::<SummaryDocument>();
        assert!(types.len() >= 20);
    }
}
