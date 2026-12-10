//! Configuration, event/outcome DTOs, system prompts, and internal state types for [`super::LiveOrchestrator`].

use std::collections::{HashMap, VecDeque};
use std::fmt;

use core_types::{
    AskAiTurnState, CoachingCard, McpInvocationRecord, McpToolProposal, MeetingMetrics,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{
    LiveContextWindow, DEFAULT_MCP_ENTRY_MAX_CHARS, DEFAULT_MCP_TOTAL_MAX_CHARS,
    DEFAULT_ROLLING_SUMMARY_INTERVAL, DEFAULT_TRANSCRIPT_WINDOW_MS,
};
use crate::guardrails::{McpGuardrailConfig, McpGuardrails};
use crate::llm::{ChatMessage, LlmProfile, ToolCallRequest};
use crate::metrics::MetricsConfig;

/// Default minimum interval in milliseconds between automatic live coaching cards (`15`s).
pub const DEFAULT_COACHING_MIN_INTERVAL_MS: u64 = 15_000;

/// Default debounce window in milliseconds for live coaching triggers (`4`s).
pub const DEFAULT_COACHING_DEBOUNCE_MS: u64 = 4_000;

/// Default maximum batch window in milliseconds for background MCP intent routing (`5`s).
pub const DEFAULT_BACKGROUND_ROUTER_WINDOW_MS: u64 = 5_000;

/// Hard upper bound on sequential MCP tool steps allowed within a single Ask AI turn (`3`).
pub const HARD_MAX_ASK_AI_TOOL_STEPS: usize = 3;

/// Default maximum automatic background MCP invocations executed per transcript trigger (`1`).
pub const DEFAULT_MAX_AUTO_MCP_CALLS_PER_TRIGGER: usize = 1;

/// Default bounded capacity of the [`LiveAgentEvent`] notification channel (`64`).
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 64;

pub(super) const ROUTER_SYSTEM_PROMPT: &str = "\
You are a fast background MCP intent router for a live meeting assistant. Decide whether one \
read-only or user-approved MCP tool call would immediately help answer a factual question or \
fetch missing customer/project context from the latest transcript turn. \
Respond with strictly valid JSON matching either:\n\
{\"action\":\"none\"}\n\
or:\n\
{\"action\":\"invoke\",\"server_id\":\"...\",\"tool_name\":\"...\",\"arguments\":{...},\"reason\":\"...\"}\n\
Only select tools from the provided tool catalog. Emit at most one action.";

pub(super) const COACHING_SYSTEM_PROMPT: &str = "\
You are a real-time executive meeting coach. Read the pre-call brief, rolling summary, recent \
transcript, and active MCP context items tagged with [mcp:<id>]. Return strictly valid JSON:\n\
{\"emit\":true,\"kind\":\"suggested_reply\"|\"coaching_warning\"|\"follow_up_question\",\
\"title\":\"...\",\"content\":\"...\",\"source_mcp_invocation_ids\":[\"<id>\"]}\n\
or {\"emit\":false} when no guidance is warranted. Ground recommendations in active [mcp:<id>] \
facts whenever relevant and list only the exact <id> values you relied on in \
`source_mcp_invocation_ids`.";

pub(super) const ASK_AI_SYSTEM_PROMPT: &str = "\
You are a concise, accurate live meeting assistant answering an explicit Ask AI request. \
Ground your answer in the provided meeting context and [mcp:<id>] facts. When additional \
external data or an action is needed, invoke an available MCP tool. Never fabricate tool \
outputs, and if a tool call is rejected by the user, respect the refusal and answer directly \
without retrying that tool.";

/// Non-secret configuration for [`super::LiveOrchestrator`].
///
/// Raw LLM API keys are intentionally excluded so this struct is safe to log and serialize.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveOrchestratorConfig {
    /// Fast LLM profile used for background routing, live coaching, and interactive Ask AI.
    pub fast_profile: LlmProfile,
    /// Optional pre-call meeting goal and notes injected into live prompts.
    pub pre_call_brief: String,
    /// Whether automatic live coaching cards are enabled during transcript ingestion.
    pub coaching_enabled: bool,
    /// Whether two-tier background MCP auto-routing is enabled during transcript ingestion.
    pub auto_mcp_enabled: bool,
    /// Minimum interval (in milliseconds) between automatic live coaching cards (default: `15_000`).
    pub coaching_min_interval_ms: u64,
    /// Recommended coaching debounce window (in milliseconds, default: `4_000`).
    pub coaching_debounce_ms: u64,
    /// Recommended background router batching window (in milliseconds, default: `5_000`).
    pub background_router_window_ms: u64,
    /// Maximum tool steps allowed per Ask AI turn (clamped to [`HARD_MAX_ASK_AI_TOOL_STEPS`]).
    pub ask_ai_max_tool_steps: usize,
    /// Maximum automatic background MCP tool executions per trigger (default: `1`).
    pub max_auto_mcp_calls_per_trigger: usize,
    /// Threshold configuration for the embedded [`crate::metrics::MetricsEngine`].
    pub metrics: MetricsConfig,
    /// Deduplication and cooldown configuration for [`McpGuardrails`].
    pub guardrails: McpGuardrailConfig,
    /// Per-entry character cap in [`crate::context::McpContextStore`] (default: `1_200`).
    pub mcp_entry_max_chars: usize,
    /// Total LRU character budget in [`crate::context::McpContextStore`] (default: `6_000`).
    pub mcp_total_max_chars: usize,
    /// Sliding finalized transcript window in milliseconds (default: `180_000`).
    pub transcript_window_ms: u64,
    /// Finalized segment count between automatic rolling summary compactions (default: `10`).
    pub rolling_summary_interval: usize,
    /// Bounded channel capacity used by [`super::LiveOrchestrator::with_channel`] (default: `64`).
    pub event_channel_capacity: usize,
}

impl Default for LiveOrchestratorConfig {
    fn default() -> Self {
        Self::new(LlmProfile::default())
    }
}

impl LiveOrchestratorConfig {
    /// Creates a [`LiveOrchestratorConfig`] with spec defaults for the given `fast_profile`.
    #[must_use]
    pub fn new(fast_profile: LlmProfile) -> Self {
        Self {
            fast_profile,
            pre_call_brief: String::new(),
            coaching_enabled: true,
            auto_mcp_enabled: true,
            coaching_min_interval_ms: DEFAULT_COACHING_MIN_INTERVAL_MS,
            coaching_debounce_ms: DEFAULT_COACHING_DEBOUNCE_MS,
            background_router_window_ms: DEFAULT_BACKGROUND_ROUTER_WINDOW_MS,
            ask_ai_max_tool_steps: HARD_MAX_ASK_AI_TOOL_STEPS,
            max_auto_mcp_calls_per_trigger: DEFAULT_MAX_AUTO_MCP_CALLS_PER_TRIGGER,
            metrics: MetricsConfig::default(),
            guardrails: McpGuardrailConfig::default(),
            mcp_entry_max_chars: DEFAULT_MCP_ENTRY_MAX_CHARS,
            mcp_total_max_chars: DEFAULT_MCP_TOTAL_MAX_CHARS,
            transcript_window_ms: DEFAULT_TRANSCRIPT_WINDOW_MS,
            rolling_summary_interval: DEFAULT_ROLLING_SUMMARY_INTERVAL,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
        }
    }

    /// Returns the effective Ask AI tool-step limit enforced against [`HARD_MAX_ASK_AI_TOOL_STEPS`].
    #[must_use]
    pub fn effective_ask_ai_max_tool_steps(&self) -> usize {
        self.ask_ai_max_tool_steps.min(HARD_MAX_ASK_AI_TOOL_STEPS)
    }
}

/// Real-time events emitted by [`super::LiveOrchestrator`] over its bounded event channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveAgentEvent {
    /// A new live coaching or Ask AI response card.
    CoachingCard(CoachingCard),
    /// A guarded MCP tool proposal waiting for one-tap user confirmation.
    McpProposal(McpToolProposal),
    /// A completed, rejected, or failed MCP tool invocation audit record.
    McpResult(McpInvocationRecord),
    /// State transition of an interactive Ask AI turn.
    AskAiState(AskAiTurnState),
}

/// Summary of actions taken during [`super::LiveOrchestrator::ingest_final_transcript`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IngestOutcome {
    /// Updated conversation metrics snapshot after ingesting the segment.
    pub metrics: MeetingMetrics,
    /// Automatic `AutoReadOnly` MCP invocations executed during this trigger.
    pub mcp_results: Vec<McpInvocationRecord>,
    /// Guarded `RequireApproval` MCP proposals emitted during this trigger.
    pub mcp_proposals: Vec<McpToolProposal>,
    /// Live coaching card emitted during this trigger, if any.
    pub coaching_card: Option<CoachingCard>,
}

/// Outcome of starting or resuming an interactive Ask AI turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAiTurnOutcome {
    /// Unique identifier of the Ask AI turn.
    pub ask_id: String,
    /// Current turn state (`AwaitingToolApproval` when paused, `Completed` when finished).
    pub state: AskAiTurnState,
    /// Final [`CoachingCard`] (`ManualAnswer`) when the turn has completed.
    pub card: Option<CoachingCard>,
    /// Pending [`McpToolProposal`] when the turn paused for user approval.
    pub pending_proposal: Option<McpToolProposal>,
    /// MCP invocation records executed automatically during this step of the turn.
    pub mcp_records: Vec<McpInvocationRecord>,
}

/// Result of approving or rejecting a pending [`McpToolProposal`] via [`super::LiveOrchestrator::resolve_proposal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalResolution {
    /// Final audit record (`Completed`, `Failed`, or `Rejected`) for the resolved proposal.
    pub record: McpInvocationRecord,
    /// Resumed Ask AI turn outcome when the resolved proposal had paused an Ask AI turn.
    pub resumed_ask_ai: Option<AskAiTurnOutcome>,
}

/// Wrapper keeping the in-memory LLM API key out of `Debug` output.
#[derive(Clone)]
pub(super) struct RedactedSecret(String);

impl RedactedSecret {
    pub(super) fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug, Clone)]
pub(super) struct PendingProposal {
    pub(super) proposal: McpToolProposal,
    pub(super) arguments: Value,
    pub(super) tool_call_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct PausedAskAiTurn {
    pub(super) ask_id: String,
    pub(super) question: String,
    pub(super) messages: Vec<ChatMessage>,
    pub(super) tool_steps_taken: usize,
    pub(super) used_mcp_invocation_ids: Vec<String>,
    pub(super) initial_context_mcp_ids: Vec<String>,
    pub(super) triggered_by_segment_id: Option<u64>,
    pub(super) pending_tool_calls: VecDeque<ToolCallRequest>,
    pub(super) accumulated_summaries: Vec<String>,
}

pub(super) struct OrchestratorState {
    pub(super) fast_profile: LlmProfile,
    pub(super) api_key: RedactedSecret,
    pub(super) context: LiveContextWindow,
    pub(super) guardrails: McpGuardrails,
    pub(super) last_coaching_at_ms: Option<u64>,
    pub(super) pending_proposals: HashMap<String, PendingProposal>,
    pub(super) paused_ask_turns: HashMap<String, PausedAskAiTurn>,
    pub(super) next_seq: u64,
}

impl OrchestratorState {
    pub(super) fn next_id(&mut self, prefix: &str) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        format!("{prefix}-{}", self.next_seq)
    }
}
