//! Integer and enum SQLite column codecs for [`super::MeetingRepository`].

use core_types::{
    CoachingCardKind, LanguageMode, McpInvocationOrigin, McpInvocationStatus, SessionState,
    SpeakerChannel, SttMode,
};

use crate::error::StorageError;

use super::models::WebhookDeliveryStatus;

pub(super) fn u64_to_i64(val: u64, field: &str) -> Result<i64, StorageError> {
    i64::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("integer overflow converting {field}={val} to i64").into(),
        ))
    })
}

pub(super) fn i64_to_u64(val: i64, field: &str) -> Result<u64, StorageError> {
    u64::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("negative integer {val} in column {field}").into(),
        ))
    })
}

pub(super) fn i64_to_u32(val: i64, field: &str) -> Result<u32, StorageError> {
    u32::try_from(val).map_err(|_| {
        StorageError::Database(sqlx::Error::Decode(
            format!("invalid u32 value {val} in column {field}").into(),
        ))
    })
}

fn decode_enum_err(kind: &str, value: &str) -> StorageError {
    StorageError::Database(sqlx::Error::Decode(
        format!("unknown {kind} enum value `{value}`").into(),
    ))
}

pub(super) fn session_state_to_str(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "idle",
        SessionState::PreCallReady => "pre_call_ready",
        SessionState::Recording => "recording",
        SessionState::Paused => "paused",
        SessionState::Finalizing => "finalizing",
        SessionState::Completed => "completed",
        SessionState::Recovered => "recovered",
        SessionState::Error => "error",
    }
}

pub(super) fn parse_session_state(raw: &str) -> Result<SessionState, StorageError> {
    match raw {
        "idle" => Ok(SessionState::Idle),
        "pre_call_ready" => Ok(SessionState::PreCallReady),
        "recording" => Ok(SessionState::Recording),
        "paused" => Ok(SessionState::Paused),
        "finalizing" => Ok(SessionState::Finalizing),
        "completed" => Ok(SessionState::Completed),
        "recovered" => Ok(SessionState::Recovered),
        "error" => Ok(SessionState::Error),
        _ => Err(decode_enum_err("SessionState", raw)),
    }
}

pub(super) fn stt_mode_to_str(mode: SttMode) -> &'static str {
    match mode {
        SttMode::Local => "local",
        SttMode::CloudWs => "cloud_ws",
    }
}

pub(super) fn parse_stt_mode(raw: &str) -> Result<SttMode, StorageError> {
    match raw {
        "local" => Ok(SttMode::Local),
        "cloud_ws" => Ok(SttMode::CloudWs),
        _ => Err(decode_enum_err("SttMode", raw)),
    }
}

pub(super) fn language_mode_to_str(mode: LanguageMode) -> &'static str {
    match mode {
        LanguageMode::Vietnamese => "vietnamese",
        LanguageMode::English => "english",
        LanguageMode::Bilingual => "bilingual",
    }
}

pub(super) fn parse_language_mode(raw: &str) -> Result<LanguageMode, StorageError> {
    match raw {
        "vietnamese" => Ok(LanguageMode::Vietnamese),
        "english" => Ok(LanguageMode::English),
        "bilingual" => Ok(LanguageMode::Bilingual),
        _ => Err(decode_enum_err("LanguageMode", raw)),
    }
}

pub(super) fn speaker_channel_to_str(ch: SpeakerChannel) -> &'static str {
    match ch {
        SpeakerChannel::You => "you",
        SpeakerChannel::Them => "them",
    }
}

pub(super) fn parse_speaker_channel(raw: &str) -> Result<SpeakerChannel, StorageError> {
    match raw {
        "you" => Ok(SpeakerChannel::You),
        "them" => Ok(SpeakerChannel::Them),
        _ => Err(decode_enum_err("SpeakerChannel", raw)),
    }
}

pub(super) fn coaching_kind_to_str(kind: CoachingCardKind) -> &'static str {
    match kind {
        CoachingCardKind::SuggestedReply => "suggested_reply",
        CoachingCardKind::CoachingWarning => "coaching_warning",
        CoachingCardKind::FollowUpQuestion => "follow_up_question",
        CoachingCardKind::ManualAnswer => "manual_answer",
    }
}

pub(super) fn parse_coaching_kind(raw: &str) -> Result<CoachingCardKind, StorageError> {
    match raw {
        "suggested_reply" => Ok(CoachingCardKind::SuggestedReply),
        "coaching_warning" => Ok(CoachingCardKind::CoachingWarning),
        "follow_up_question" => Ok(CoachingCardKind::FollowUpQuestion),
        "manual_answer" => Ok(CoachingCardKind::ManualAnswer),
        _ => Err(decode_enum_err("CoachingCardKind", raw)),
    }
}

pub(super) fn mcp_origin_to_str(origin: McpInvocationOrigin) -> &'static str {
    match origin {
        McpInvocationOrigin::AutoLive => "auto_live",
        McpInvocationOrigin::AskAi => "ask_ai",
        McpInvocationOrigin::PreCall => "pre_call",
    }
}

pub(super) fn parse_mcp_origin(raw: &str) -> Result<McpInvocationOrigin, StorageError> {
    match raw {
        "auto_live" => Ok(McpInvocationOrigin::AutoLive),
        "ask_ai" => Ok(McpInvocationOrigin::AskAi),
        "pre_call" => Ok(McpInvocationOrigin::PreCall),
        _ => Err(decode_enum_err("McpInvocationOrigin", raw)),
    }
}

pub(super) fn mcp_status_to_str(status: McpInvocationStatus) -> &'static str {
    match status {
        McpInvocationStatus::Proposed => "proposed",
        McpInvocationStatus::AutoRunning => "auto_running",
        McpInvocationStatus::ApprovedRunning => "approved_running",
        McpInvocationStatus::Completed => "completed",
        McpInvocationStatus::Rejected => "rejected",
        McpInvocationStatus::Failed => "failed",
    }
}

pub(super) fn parse_mcp_status(raw: &str) -> Result<McpInvocationStatus, StorageError> {
    match raw {
        "proposed" => Ok(McpInvocationStatus::Proposed),
        "auto_running" => Ok(McpInvocationStatus::AutoRunning),
        "approved_running" => Ok(McpInvocationStatus::ApprovedRunning),
        "completed" => Ok(McpInvocationStatus::Completed),
        "rejected" => Ok(McpInvocationStatus::Rejected),
        "failed" => Ok(McpInvocationStatus::Failed),
        _ => Err(decode_enum_err("McpInvocationStatus", raw)),
    }
}

pub(super) fn webhook_status_to_str(status: WebhookDeliveryStatus) -> &'static str {
    match status {
        WebhookDeliveryStatus::Pending => "pending",
        WebhookDeliveryStatus::Delivered => "delivered",
        WebhookDeliveryStatus::Failed => "failed",
    }
}

pub(super) fn parse_webhook_status(raw: &str) -> Result<WebhookDeliveryStatus, StorageError> {
    match raw {
        "pending" => Ok(WebhookDeliveryStatus::Pending),
        "delivered" => Ok(WebhookDeliveryStatus::Delivered),
        "failed" => Ok(WebhookDeliveryStatus::Failed),
        _ => Err(decode_enum_err("WebhookDeliveryStatus", raw)),
    }
}
