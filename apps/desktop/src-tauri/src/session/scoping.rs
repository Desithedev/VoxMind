//! Meeting-scoped ID helpers and timestamp/UTF-8 truncation utilities for live orchestrator events.

use chrono::Utc;
use core_types::{AskAiTurnState, CoachingCard, McpInvocationRecord, McpToolProposal};
use live_agent::{AskAiTurnOutcome, ProposalResolution};

use crate::dto::{AskAiTurnResponseDto, McpProposalResolutionDto};

pub(super) fn scope_id(meeting_id: &str, local_id: &str) -> String {
    let prefix = format!("{meeting_id}:");
    if local_id.starts_with(&prefix) {
        local_id.to_owned()
    } else {
        format!("{meeting_id}:{local_id}")
    }
}

pub(super) fn unscope_id<'a>(meeting_id: &str, maybe_scoped: &'a str) -> &'a str {
    maybe_scoped
        .strip_prefix(meeting_id)
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(maybe_scoped)
}

pub(super) fn scope_coaching_card(meeting_id: &str, mut card: CoachingCard) -> CoachingCard {
    card.id = scope_id(meeting_id, &card.id);
    card.source_mcp_invocation_ids = card
        .source_mcp_invocation_ids
        .into_iter()
        .map(|id| scope_id(meeting_id, &id))
        .collect();
    card
}

pub(super) fn scope_mcp_proposal(
    meeting_id: &str,
    mut proposal: McpToolProposal,
) -> McpToolProposal {
    proposal.id = scope_id(meeting_id, &proposal.id);
    proposal.parent_ask_id = proposal.parent_ask_id.map(|id| scope_id(meeting_id, &id));
    proposal
}

pub(super) fn scope_mcp_record(
    meeting_id: &str,
    mut record: McpInvocationRecord,
) -> McpInvocationRecord {
    record.id = scope_id(meeting_id, &record.id);
    record.parent_ask_id = record.parent_ask_id.map(|id| scope_id(meeting_id, &id));
    record
}

pub(super) fn scope_ask_ai_state(meeting_id: &str, state: AskAiTurnState) -> AskAiTurnState {
    match state {
        AskAiTurnState::AwaitingToolApproval {
            ask_id,
            pending_proposal_id,
        } => AskAiTurnState::AwaitingToolApproval {
            ask_id: scope_id(meeting_id, &ask_id),
            pending_proposal_id: scope_id(meeting_id, &pending_proposal_id),
        },
        other => other,
    }
}

pub(super) fn scope_ask_ai_outcome(
    meeting_id: &str,
    outcome: AskAiTurnOutcome,
) -> AskAiTurnResponseDto {
    AskAiTurnResponseDto {
        ask_id: scope_id(meeting_id, &outcome.ask_id),
        state: scope_ask_ai_state(meeting_id, outcome.state),
        card: outcome.card.map(|c| scope_coaching_card(meeting_id, c)),
        pending_proposal: outcome
            .pending_proposal
            .map(|p| scope_mcp_proposal(meeting_id, p)),
        mcp_records: outcome
            .mcp_records
            .into_iter()
            .map(|r| scope_mcp_record(meeting_id, r))
            .collect(),
    }
}

pub(super) fn scope_proposal_resolution(
    meeting_id: &str,
    resolution: ProposalResolution,
) -> McpProposalResolutionDto {
    McpProposalResolutionDto {
        record: scope_mcp_record(meeting_id, resolution.record),
        resumed_ask_ai: resolution
            .resumed_ask_ai
            .map(|o| scope_ask_ai_outcome(meeting_id, o)),
    }
}

pub(super) fn relative_now_ms(started_at_ms: i64) -> u64 {
    let elapsed = Utc::now()
        .timestamp_millis()
        .saturating_sub(started_at_ms)
        .max(0);
    u64::try_from(elapsed).unwrap_or(0)
}

pub(super) fn truncate_utf8_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}
