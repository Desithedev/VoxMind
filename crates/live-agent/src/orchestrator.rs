//! Stateful Live Agent Orchestrator coordinating deterministic metrics, two-tier background
//! MCP routing with anti-spam guardrails, MCP-grounded live coaching, interactive Ask AI
//! tool-calling with approval pause/resume, and pre-call MCP lookups.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use core_types::{
    AskAiTurnState, CoachingCard, CoachingCardKind, McpInvocationOrigin, McpInvocationRecord,
    McpInvocationStatus, McpToolProposal, MeetingMetrics, TranscriptEvent,
};
use mcp_host::{McpServerPool, McpToolDescriptor, ToolPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::context::{
    truncate_chars, LiveContextWindow, McpContextStore, DEFAULT_MCP_ENTRY_MAX_CHARS,
    DEFAULT_MCP_TOTAL_MAX_CHARS, DEFAULT_ROLLING_SUMMARY_INTERVAL, DEFAULT_TRANSCRIPT_WINDOW_MS,
};
use crate::error::{redact_secret, AgentError};
use crate::guardrails::{canonicalize_json, GuardrailDecision, McpGuardrailConfig, McpGuardrails};
use crate::llm::{
    ChatMessage, HybridLlmClient, LlmCompletionRequest, LlmProfile, ToolCallRequest, ToolDefinition,
};
use crate::metrics::{MetricsConfig, MetricsEngine};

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

const ROUTER_SYSTEM_PROMPT: &str = "\
You are a fast background MCP intent router for a live meeting assistant. Decide whether one \
read-only or user-approved MCP tool call would immediately help answer a factual question or \
fetch missing customer/project context from the latest transcript turn. \
Respond with strictly valid JSON matching either:\n\
{\"action\":\"none\"}\n\
or:\n\
{\"action\":\"invoke\",\"server_id\":\"...\",\"tool_name\":\"...\",\"arguments\":{...},\"reason\":\"...\"}\n\
Only select tools from the provided tool catalog. Emit at most one action.";

const COACHING_SYSTEM_PROMPT: &str = "\
You are a real-time executive meeting coach. Read the pre-call brief, rolling summary, recent \
transcript, and active MCP context items tagged with [mcp:<id>]. Return strictly valid JSON:\n\
{\"emit\":true,\"kind\":\"suggested_reply\"|\"coaching_warning\"|\"follow_up_question\",\
\"title\":\"...\",\"content\":\"...\",\"source_mcp_invocation_ids\":[\"<id>\"]}\n\
or {\"emit\":false} when no guidance is warranted. Ground recommendations in active [mcp:<id>] \
facts whenever relevant and list only the exact <id> values you relied on in \
`source_mcp_invocation_ids`.";

const ASK_AI_SYSTEM_PROMPT: &str = "\
You are a concise, accurate live meeting assistant answering an explicit Ask AI request. \
Ground your answer in the provided meeting context and [mcp:<id>] facts. When additional \
external data or an action is needed, invoke an available MCP tool. Never fabricate tool \
outputs, and if a tool call is rejected by the user, respect the refusal and answer directly \
without retrying that tool.";

/// Non-secret configuration for [`LiveOrchestrator`].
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
    /// Threshold configuration for the embedded [`MetricsEngine`].
    pub metrics: MetricsConfig,
    /// Deduplication and cooldown configuration for [`McpGuardrails`].
    pub guardrails: McpGuardrailConfig,
    /// Per-entry character cap in [`McpContextStore`] (default: `1_200`).
    pub mcp_entry_max_chars: usize,
    /// Total LRU character budget in [`McpContextStore`] (default: `6_000`).
    pub mcp_total_max_chars: usize,
    /// Sliding finalized transcript window in milliseconds (default: `180_000`).
    pub transcript_window_ms: u64,
    /// Finalized segment count between automatic rolling summary compactions (default: `10`).
    pub rolling_summary_interval: usize,
    /// Bounded channel capacity used by [`LiveOrchestrator::with_channel`] (default: `64`).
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

/// Real-time events emitted by [`LiveOrchestrator`] over its bounded event channel.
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

/// Summary of actions taken during [`LiveOrchestrator::ingest_final_transcript`].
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

/// Result of approving or rejecting a pending [`McpToolProposal`] via [`LiveOrchestrator::resolve_proposal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalResolution {
    /// Final audit record (`Completed`, `Failed`, or `Rejected`) for the resolved proposal.
    pub record: McpInvocationRecord,
    /// Resumed Ask AI turn outcome when the resolved proposal had paused an Ask AI turn.
    pub resumed_ask_ai: Option<AskAiTurnOutcome>,
}

/// Wrapper keeping the in-memory LLM API key out of `Debug` output.
#[derive(Clone)]
struct RedactedSecret(String);

impl RedactedSecret {
    fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug, Clone)]
struct PendingProposal {
    proposal: McpToolProposal,
    arguments: Value,
    tool_call_id: Option<String>,
}

#[derive(Debug, Clone)]
struct PausedAskAiTurn {
    ask_id: String,
    question: String,
    messages: Vec<ChatMessage>,
    tool_steps_taken: usize,
    used_mcp_invocation_ids: Vec<String>,
    initial_context_mcp_ids: Vec<String>,
    triggered_by_segment_id: Option<u64>,
    pending_tool_calls: VecDeque<ToolCallRequest>,
    accumulated_summaries: Vec<String>,
}

struct OrchestratorState {
    fast_profile: LlmProfile,
    api_key: RedactedSecret,
    context: LiveContextWindow,
    guardrails: McpGuardrails,
    last_coaching_at_ms: Option<u64>,
    pending_proposals: HashMap<String, PendingProposal>,
    paused_ask_turns: HashMap<String, PausedAskAiTurn>,
    next_seq: u64,
}

impl OrchestratorState {
    fn next_id(&mut self, prefix: &str) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        format!("{prefix}-{}", self.next_seq)
    }
}

/// Thread-safe stateful live agent orchestrator for a single meeting session.
///
/// Internal mutexes are only acquired for brief synchronous state reads/updates and are
/// never held across `.await` points.
pub struct LiveOrchestrator {
    config: LiveOrchestratorConfig,
    llm_client: HybridLlmClient,
    mcp_pool: Arc<McpServerPool>,
    event_tx: mpsc::Sender<LiveAgentEvent>,
    metrics: Mutex<MetricsEngine>,
    state: Mutex<OrchestratorState>,
}

impl fmt::Debug for LiveOrchestrator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveOrchestrator")
            .field("config", &self.config)
            .field("metrics", &self.metrics_snapshot())
            .finish_non_exhaustive()
    }
}

impl LiveOrchestrator {
    /// Creates a [`LiveOrchestrator`] delivering events to the provided bounded `event_tx`.
    #[must_use]
    pub fn new(
        config: LiveOrchestratorConfig,
        llm_client: HybridLlmClient,
        api_key: impl Into<String>,
        mcp_pool: Arc<McpServerPool>,
        event_tx: mpsc::Sender<LiveAgentEvent>,
    ) -> Self {
        let mcp_store =
            McpContextStore::new(config.mcp_entry_max_chars, config.mcp_total_max_chars);
        let context = LiveContextWindow::with_limits(
            config.pre_call_brief.clone(),
            config.transcript_window_ms,
            config.rolling_summary_interval,
            mcp_store,
        );
        let metrics = MetricsEngine::new(config.metrics);
        let guardrails = McpGuardrails::new(config.guardrails);
        let fast_profile = config.fast_profile.clone();

        Self {
            config,
            llm_client,
            mcp_pool,
            event_tx,
            metrics: Mutex::new(metrics),
            state: Mutex::new(OrchestratorState {
                fast_profile,
                api_key: RedactedSecret::new(api_key),
                context,
                guardrails,
                last_coaching_at_ms: None,
                pending_proposals: HashMap::new(),
                paused_ask_turns: HashMap::new(),
                next_seq: 0,
            }),
        }
    }

    /// Creates a [`LiveOrchestrator`] together with a bounded [`mpsc::Receiver`] for [`LiveAgentEvent`]s.
    #[must_use]
    pub fn with_channel(
        config: LiveOrchestratorConfig,
        llm_client: HybridLlmClient,
        api_key: impl Into<String>,
        mcp_pool: Arc<McpServerPool>,
    ) -> (Self, mpsc::Receiver<LiveAgentEvent>) {
        let capacity = config.event_channel_capacity.max(1);
        let (tx, rx) = mpsc::channel(capacity);
        (Self::new(config, llm_client, api_key, mcp_pool, tx), rx)
    }

    /// Records a dual-channel VAD frame directly into the embedded [`MetricsEngine`] with zero latency.
    #[must_use]
    pub fn record_vad_frame(
        &self,
        timestamp_ms: u64,
        duration_ms: u64,
        you_active: bool,
        them_active: bool,
    ) -> MeetingMetrics {
        let mut metrics = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
        metrics.record_vad_frame(timestamp_ms, duration_ms, you_active, them_active)
    }

    /// Returns a zero-latency snapshot of current conversation metrics.
    #[must_use]
    pub fn metrics_snapshot(&self) -> MeetingMetrics {
        let metrics = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
        metrics.snapshot()
    }

    /// Resets the embedded [`MetricsEngine`] counters.
    pub fn reset_metrics(&self) {
        let mut metrics = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
        metrics.reset();
    }

    /// Returns active MCP invocation IDs currently stored in [`McpContextStore`].
    #[must_use]
    pub fn active_mcp_ids(&self) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.context.active_mcp_ids()
    }

    /// Returns all currently pending [`McpToolProposal`]s awaiting user approval.
    #[must_use]
    pub fn pending_proposals(&self) -> Vec<McpToolProposal> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut proposals: Vec<McpToolProposal> = state
            .pending_proposals
            .values()
            .map(|p| p.proposal.clone())
            .collect();
        proposals.sort_by_key(|p| (p.created_at_ms, p.id.clone()));
        proposals
    }

    /// Renders the current 4-layer live prompt context (brief, rolling summary, 3m transcript, MCP store).
    #[must_use]
    pub fn format_prompt_context(&self) -> String {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.context.format_prompt_context()
    }

    /// Updates the pre-call brief injected into live prompts.
    pub fn set_pre_call_brief(&self, brief: impl Into<String>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.context.set_pre_call_brief(brief);
    }

    /// Updates the fast LLM profile and in-memory API key used for live inference.
    pub fn update_fast_profile(&self, profile: LlmProfile, api_key: impl Into<String>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.fast_profile = profile;
        state.api_key = RedactedSecret::new(api_key);
    }

    /// Ingests a finalized transcript segment, updates metrics and live context, runs the
    /// two-tier background MCP router (with 10-minute dedupe, 30-second per-tool cooldown,
    /// and max auto calls per trigger), and runs MCP-grounded live coaching.
    ///
    /// Interim segments (`segment.is_final == false`) or blank segments are ignored cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError`] if an LLM router/coaching call fails or MCP tool listing fails.
    pub async fn ingest_final_transcript(
        &self,
        segment: TranscriptEvent,
    ) -> Result<IngestOutcome, AgentError> {
        if !segment.is_final || segment.text.trim().is_empty() {
            return Ok(IngestOutcome {
                metrics: self.metrics_snapshot(),
                ..IngestOutcome::default()
            });
        }

        let metrics = {
            let mut m = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
            m.record_transcript(&segment)
        };

        let now_ms = segment.end_ms.max(segment.start_ms);
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.context.push_final_segment(segment.clone());
        }

        let (mcp_results, mcp_proposals) = if self.config.auto_mcp_enabled {
            self.run_background_mcp_router(&segment, now_ms).await?
        } else {
            (Vec::new(), Vec::new())
        };

        let auto_mcp_completed = mcp_results
            .iter()
            .any(|r| r.status == McpInvocationStatus::Completed);

        let coaching_card = if self.config.coaching_enabled {
            self.maybe_run_live_coaching(&segment, now_ms, auto_mcp_completed)
                .await?
        } else {
            None
        };

        Ok(IngestOutcome {
            metrics,
            mcp_results,
            mcp_proposals,
            coaching_card,
        })
    }

    /// Runs an explicit user-initiated Ask AI turn with full MCP tool calling, pausing in
    /// [`AskAiTurnState::AwaitingToolApproval`] when a `RequireApproval` tool is requested
    /// and hard-capping sequential tool calls at [`HARD_MAX_ASK_AI_TOOL_STEPS`] (`3`).
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::InvalidConfig`] if `question` is blank, or [`AgentError`] if
    /// the LLM request fails.
    pub async fn ask_ai(
        &self,
        question: &str,
        now_ms: u64,
    ) -> Result<AskAiTurnOutcome, AgentError> {
        let trimmed = question.trim();
        if trimmed.is_empty() {
            return Err(AgentError::InvalidConfig(
                "Ask AI question must not be empty".to_owned(),
            ));
        }

        let (ask_id, context_text, initial_context_mcp_ids, triggered_by_segment_id) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let ask_id = state.next_id("ask");
            let ctx = state.context.format_prompt_context();
            let ids = state.context.active_mcp_ids();
            let last_seg = state.context.latest_segment_id();
            (ask_id, ctx, ids, last_seg)
        };

        self.emit_event(LiveAgentEvent::AskAiState(AskAiTurnState::Streaming))
            .await;

        let user_prompt = if context_text.is_empty() {
            format!("## User Question\n{trimmed}")
        } else {
            format!("{context_text}\n\n## User Question\n{trimmed}")
        };

        let session = PausedAskAiTurn {
            ask_id,
            question: trimmed.to_owned(),
            messages: vec![
                ChatMessage::system(ASK_AI_SYSTEM_PROMPT),
                ChatMessage::user(user_prompt),
            ],
            tool_steps_taken: 0,
            used_mcp_invocation_ids: Vec::new(),
            initial_context_mcp_ids,
            triggered_by_segment_id,
            pending_tool_calls: VecDeque::new(),
            accumulated_summaries: Vec::new(),
        };

        self.drive_ask_ai_session(session, now_ms).await
    }

    /// Resolves a pending [`McpToolProposal`] by either approving (`approve = true`) or
    /// rejecting (`approve = false`) it.
    ///
    /// Approved tools execute via [`McpServerPool`], insert completed outputs into
    /// [`McpContextStore`], and emit [`LiveAgentEvent::McpResult`]. If the proposal had paused
    /// an Ask AI turn (`parent_ask_id`), the Ask AI loop automatically resumes for both
    /// Approve and Reject decisions.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::ProposalNotFound`] if `proposal_id` is unknown or already resolved,
    /// or [`AgentError`] if resuming a paused Ask AI LLM call fails.
    pub async fn resolve_proposal(
        &self,
        proposal_id: &str,
        approve: bool,
        now_ms: u64,
    ) -> Result<ProposalResolution, AgentError> {
        let (pending, api_key) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let pending = state
                .pending_proposals
                .remove(proposal_id)
                .ok_or_else(|| AgentError::ProposalNotFound(proposal_id.to_owned()))?;
            (pending, state.api_key.clone())
        };

        let record = if approve {
            {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.guardrails.record_manual_override(
                    &pending.proposal.tool_name,
                    &pending.arguments,
                    now_ms,
                );
            }

            let call_res = self
                .mcp_pool
                .call_tool(
                    &pending.proposal.server_id,
                    &pending.proposal.tool_name,
                    pending.arguments.clone(),
                )
                .await;

            let record = match call_res {
                Ok(res) => {
                    let summary = truncate_chars(
                        &redact_secret(&res.summary_text, api_key.expose()),
                        self.config.mcp_entry_max_chars,
                    );
                    let raw = redact_secret(&res.raw_json, api_key.expose());
                    McpInvocationRecord {
                        id: pending.proposal.id.clone(),
                        origin: pending.proposal.origin,
                        parent_ask_id: pending.proposal.parent_ask_id.clone(),
                        server_id: pending.proposal.server_id.clone(),
                        tool_name: pending.proposal.tool_name.clone(),
                        arguments_json: pending.proposal.arguments_json.clone(),
                        status: res.final_invocation_status(),
                        result_summary: Some(summary),
                        raw_result_json: Some(raw),
                        duration_ms: res.duration_ms,
                        created_at_ms: now_ms,
                    }
                }
                Err(err) => McpInvocationRecord {
                    id: pending.proposal.id.clone(),
                    origin: pending.proposal.origin,
                    parent_ask_id: pending.proposal.parent_ask_id.clone(),
                    server_id: pending.proposal.server_id.clone(),
                    tool_name: pending.proposal.tool_name.clone(),
                    arguments_json: pending.proposal.arguments_json.clone(),
                    status: McpInvocationStatus::Failed,
                    result_summary: Some(redact_secret(&err.to_string(), api_key.expose())),
                    raw_result_json: None,
                    duration_ms: 0,
                    created_at_ms: now_ms,
                },
            };

            if record.status == McpInvocationStatus::Completed {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.context.add_mcp_result(&record);
            }
            record
        } else {
            McpInvocationRecord {
                id: pending.proposal.id.clone(),
                origin: pending.proposal.origin,
                parent_ask_id: pending.proposal.parent_ask_id.clone(),
                server_id: pending.proposal.server_id.clone(),
                tool_name: pending.proposal.tool_name.clone(),
                arguments_json: pending.proposal.arguments_json.clone(),
                status: McpInvocationStatus::Rejected,
                result_summary: Some("User rejected MCP tool proposal.".to_owned()),
                raw_result_json: None,
                duration_ms: 0,
                created_at_ms: now_ms,
            }
        };

        self.emit_event(LiveAgentEvent::McpResult(record.clone()))
            .await;

        let paused_turn = if let Some(ask_id) = &pending.proposal.parent_ask_id {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.paused_ask_turns.remove(ask_id)
        } else {
            None
        };

        let resumed_ask_ai = if let Some(mut session) = paused_turn {
            session.tool_steps_taken = session.tool_steps_taken.saturating_add(1);
            let max_steps = self.config.effective_ask_ai_max_tool_steps();
            let tool_call_id = pending
                .tool_call_id
                .unwrap_or_else(|| pending.proposal.id.clone());

            let mut tool_msg = if approve {
                if record.status == McpInvocationStatus::Completed {
                    session.used_mcp_invocation_ids.push(record.id.clone());
                    let summary = record
                        .result_summary
                        .as_deref()
                        .unwrap_or("Completed")
                        .to_owned();
                    session
                        .accumulated_summaries
                        .push(format!("[mcp:{}] {}", record.id, summary));
                    format!("[mcp:{}] {}", record.id, summary)
                } else {
                    format!(
                        "Tool `{}` failed: {}",
                        record.tool_name,
                        record.result_summary.as_deref().unwrap_or("unknown error")
                    )
                }
            } else {
                format!(
                    "Tool call `{}` was rejected by the user. Do not invoke it again; answer directly without it.",
                    record.tool_name
                )
            };

            if session.tool_steps_taken >= max_steps {
                tool_msg.push_str(
                    "\n[System notice: maximum tool steps reached. Provide your final answer now without further tool calls.]",
                );
            }

            session
                .messages
                .push(ChatMessage::tool_result(tool_call_id, tool_msg));

            self.emit_event(LiveAgentEvent::AskAiState(AskAiTurnState::Streaming))
                .await;

            let outcome = self.drive_ask_ai_session(session, now_ms).await?;
            Some(outcome)
        } else {
            None
        };

        Ok(ProposalResolution {
            record,
            resumed_ask_ai,
        })
    }

    /// Manually runs an MCP tool during pre-call preparation, inserts completed output into
    /// [`McpContextStore`] with `origin: McpInvocationOrigin::PreCall`, and emits
    /// [`LiveAgentEvent::McpResult`].
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::Mcp`] if the MCP server or tool call fails.
    pub async fn run_pre_call_mcp_tool(
        &self,
        server_id: &str,
        tool_name: &str,
        arguments: Value,
        now_ms: u64,
    ) -> Result<McpInvocationRecord, AgentError> {
        let canonical_args = canonicalize_json(&arguments);
        let (invocation_id, api_key) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .guardrails
                .record_manual_override(tool_name, &arguments, now_ms);
            let id = state.next_id("mcp");
            (id, state.api_key.clone())
        };

        let result = match self
            .mcp_pool
            .call_tool(server_id, tool_name, arguments)
            .await
        {
            Ok(res) => res,
            Err(err) => {
                let err_text = redact_secret(&err.to_string(), api_key.expose());
                let failed = McpInvocationRecord {
                    id: invocation_id,
                    origin: McpInvocationOrigin::PreCall,
                    parent_ask_id: None,
                    server_id: server_id.to_owned(),
                    tool_name: tool_name.to_owned(),
                    arguments_json: canonical_args,
                    status: McpInvocationStatus::Failed,
                    result_summary: Some(err_text.clone()),
                    raw_result_json: None,
                    duration_ms: 0,
                    created_at_ms: now_ms,
                };
                self.emit_event(LiveAgentEvent::McpResult(failed)).await;
                return Err(AgentError::Mcp(err_text));
            }
        };

        let summary = truncate_chars(
            &redact_secret(&result.summary_text, api_key.expose()),
            self.config.mcp_entry_max_chars,
        );
        let raw = redact_secret(&result.raw_json, api_key.expose());
        let record = McpInvocationRecord {
            id: invocation_id,
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: server_id.to_owned(),
            tool_name: tool_name.to_owned(),
            arguments_json: canonical_args,
            status: result.final_invocation_status(),
            result_summary: Some(summary),
            raw_result_json: Some(raw),
            duration_ms: result.duration_ms,
            created_at_ms: now_ms,
        };

        if record.status == McpInvocationStatus::Completed {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.context.add_mcp_result(&record);
        }
        self.emit_event(LiveAgentEvent::McpResult(record.clone()))
            .await;

        Ok(record)
    }

    async fn emit_event(&self, event: LiveAgentEvent) {
        // Bounded channel; ignore SendError when no consumer is currently attached.
        let _ = self.event_tx.send(event).await;
    }

    async fn list_enabled_tools(&self) -> Result<Vec<McpToolDescriptor>, AgentError> {
        let tools = self.mcp_pool.list_tools(None).await?;
        Ok(tools
            .into_iter()
            .filter(|t| t.effective_policy != ToolPolicy::Disabled)
            .collect())
    }

    async fn run_background_mcp_router(
        &self,
        segment: &TranscriptEvent,
        now_ms: u64,
    ) -> Result<(Vec<McpInvocationRecord>, Vec<McpToolProposal>), AgentError> {
        let enabled_tools = self.list_enabled_tools().await?;
        if enabled_tools.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let (profile, api_key, context_text) = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (
                state.fast_profile.clone(),
                state.api_key.clone(),
                state.context.format_prompt_context(),
            )
        };

        let user_prompt = build_router_prompt(&context_text, segment, &enabled_tools);
        let req = LlmCompletionRequest::new(vec![
            ChatMessage::system(ROUTER_SYSTEM_PROMPT),
            ChatMessage::user(user_prompt),
        ]);

        let router_json = self
            .llm_client
            .complete_json(&profile, api_key.expose(), &req)
            .await?;

        let actions = parse_router_actions(&router_json);
        if actions.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let mut mcp_results = Vec::new();
        let mut mcp_proposals = Vec::new();
        let max_auto = self.config.max_auto_mcp_calls_per_trigger;
        let mut auto_executed: usize = 0;

        for action in actions {
            let Some(descriptor) =
                resolve_descriptor_for_router(&enabled_tools, &action.server_id, &action.tool_name)
            else {
                continue;
            };

            let arguments = normalize_args_object(action.arguments);

            match descriptor.effective_policy {
                ToolPolicy::Disabled => {}
                ToolPolicy::AutoReadOnly => {
                    if auto_executed >= max_auto {
                        break;
                    }

                    let decision = {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state
                            .guardrails
                            .check_and_record(&descriptor.tool_name, &arguments, now_ms)
                    };
                    let GuardrailDecision::Allowed { canonical_args } = decision else {
                        continue;
                    };

                    auto_executed = auto_executed.saturating_add(1);
                    let invocation_id = {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state.next_id("mcp")
                    };

                    let call_res = self
                        .mcp_pool
                        .call_tool(&descriptor.server_id, &descriptor.tool_name, arguments)
                        .await;

                    let record = match call_res {
                        Ok(res) => {
                            let summary = truncate_chars(
                                &redact_secret(&res.summary_text, api_key.expose()),
                                self.config.mcp_entry_max_chars,
                            );
                            let raw = redact_secret(&res.raw_json, api_key.expose());
                            McpInvocationRecord {
                                id: invocation_id,
                                origin: McpInvocationOrigin::AutoLive,
                                parent_ask_id: None,
                                server_id: descriptor.server_id.clone(),
                                tool_name: descriptor.tool_name.clone(),
                                arguments_json: canonical_args,
                                status: res.final_invocation_status(),
                                result_summary: Some(summary),
                                raw_result_json: Some(raw),
                                duration_ms: res.duration_ms,
                                created_at_ms: now_ms,
                            }
                        }
                        Err(err) => McpInvocationRecord {
                            id: invocation_id,
                            origin: McpInvocationOrigin::AutoLive,
                            parent_ask_id: None,
                            server_id: descriptor.server_id.clone(),
                            tool_name: descriptor.tool_name.clone(),
                            arguments_json: canonical_args,
                            status: McpInvocationStatus::Failed,
                            result_summary: Some(redact_secret(&err.to_string(), api_key.expose())),
                            raw_result_json: None,
                            duration_ms: 0,
                            created_at_ms: now_ms,
                        },
                    };

                    if record.status == McpInvocationStatus::Completed {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state.context.add_mcp_result(&record);
                    }
                    self.emit_event(LiveAgentEvent::McpResult(record.clone()))
                        .await;
                    mcp_results.push(record);
                }
                ToolPolicy::RequireApproval => {
                    if !mcp_proposals.is_empty() && max_auto <= 1 {
                        break;
                    }

                    let decision = {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state
                            .guardrails
                            .check_and_record(&descriptor.tool_name, &arguments, now_ms)
                    };
                    let GuardrailDecision::Allowed { canonical_args } = decision else {
                        continue;
                    };

                    let proposal = {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        let id = state.next_id("prop");
                        let proposal = McpToolProposal {
                            id: id.clone(),
                            origin: McpInvocationOrigin::AutoLive,
                            parent_ask_id: None,
                            server_id: descriptor.server_id.clone(),
                            tool_name: descriptor.tool_name.clone(),
                            arguments_json: canonical_args,
                            reason: if action.reason.trim().is_empty() {
                                format!(
                                    "Suggested by background router for {}::{}",
                                    descriptor.server_id, descriptor.tool_name
                                )
                            } else {
                                action.reason.trim().to_owned()
                            },
                            created_at_ms: now_ms,
                        };
                        state.pending_proposals.insert(
                            id,
                            PendingProposal {
                                proposal: proposal.clone(),
                                arguments,
                                tool_call_id: None,
                            },
                        );
                        proposal
                    };

                    self.emit_event(LiveAgentEvent::McpProposal(proposal.clone()))
                        .await;
                    mcp_proposals.push(proposal);
                }
            }
        }

        Ok((mcp_results, mcp_proposals))
    }

    async fn maybe_run_live_coaching(
        &self,
        segment: &TranscriptEvent,
        now_ms: u64,
        auto_mcp_completed: bool,
    ) -> Result<Option<CoachingCard>, AgentError> {
        let (should_run, profile, api_key, context_text, active_mcp_ids) = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let interval_elapsed = match state.last_coaching_at_ms {
                None => true,
                Some(last_ms) => {
                    now_ms.saturating_sub(last_ms) >= self.config.coaching_min_interval_ms
                }
            };
            let should_run = interval_elapsed || auto_mcp_completed;
            (
                should_run,
                state.fast_profile.clone(),
                state.api_key.clone(),
                state.context.format_prompt_context(),
                state.context.active_mcp_ids(),
            )
        };

        if !should_run {
            return Ok(None);
        }

        let req = LlmCompletionRequest::new(vec![
            ChatMessage::system(COACHING_SYSTEM_PROMPT),
            ChatMessage::user(context_text),
        ]);

        let raw = self
            .llm_client
            .complete_json(&profile, api_key.expose(), &req)
            .await?;

        let Some(parsed) = parse_coaching_response(&raw) else {
            return Ok(None);
        };

        let cited_ids = resolve_grounded_mcp_ids(
            parsed.source_mcp_invocation_ids,
            &parsed.title,
            &parsed.content,
            &active_mcp_ids,
        );

        let card = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            for id in &cited_ids {
                state.context.touch_mcp(id);
            }
            state.last_coaching_at_ms = Some(now_ms);
            let id = state.next_id("card");
            CoachingCard {
                id,
                kind: parsed.kind,
                title: parsed.title,
                content: parsed.content,
                source_mcp_invocation_ids: cited_ids,
                created_at_ms: now_ms,
                triggered_by_segment_id: Some(segment.segment_id),
            }
        };

        self.emit_event(LiveAgentEvent::CoachingCard(card.clone()))
            .await;

        Ok(Some(card))
    }

    async fn drive_ask_ai_session(
        &self,
        mut session: PausedAskAiTurn,
        now_ms: u64,
    ) -> Result<AskAiTurnOutcome, AgentError> {
        let max_steps = self.config.effective_ask_ai_max_tool_steps();
        let enabled_tools = self.list_enabled_tools().await?;
        let (tool_defs, tool_lookup) = build_llm_tool_catalog(&enabled_tools);
        let mut records_in_slice = Vec::new();

        loop {
            // Phase A: process any queued tool calls from the latest assistant turn.
            while let Some(tool_call) = session.pending_tool_calls.pop_front() {
                if session.tool_steps_taken >= max_steps {
                    session.messages.push(ChatMessage::tool_result(
                        tool_call.id,
                        "Tool execution skipped: maximum tool steps reached. Provide your final answer now.",
                    ));
                    continue;
                }

                let Some(descriptor) = resolve_descriptor_for_llm(&tool_lookup, &tool_call.name)
                else {
                    session.tool_steps_taken = session.tool_steps_taken.saturating_add(1);
                    session.messages.push(ChatMessage::tool_result(
                        tool_call.id,
                        format!("Tool `{}` is unavailable or disabled.", tool_call.name),
                    ));
                    continue;
                };

                let arguments = normalize_args_object(tool_call.arguments);

                match descriptor.effective_policy {
                    ToolPolicy::Disabled => {
                        session.tool_steps_taken = session.tool_steps_taken.saturating_add(1);
                        session.messages.push(ChatMessage::tool_result(
                            tool_call.id,
                            format!("Tool `{}` is disabled.", descriptor.tool_name),
                        ));
                    }
                    ToolPolicy::AutoReadOnly => {
                        session.tool_steps_taken = session.tool_steps_taken.saturating_add(1);
                        let canonical_args = canonicalize_json(&arguments);
                        let (invocation_id, api_key) = {
                            let mut state =
                                self.state.lock().unwrap_or_else(PoisonError::into_inner);
                            state.guardrails.record_manual_override(
                                &descriptor.tool_name,
                                &arguments,
                                now_ms,
                            );
                            (state.next_id("mcp"), state.api_key.clone())
                        };

                        let call_res = self
                            .mcp_pool
                            .call_tool(&descriptor.server_id, &descriptor.tool_name, arguments)
                            .await;

                        let record = match call_res {
                            Ok(res) => {
                                let summary = truncate_chars(
                                    &redact_secret(&res.summary_text, api_key.expose()),
                                    self.config.mcp_entry_max_chars,
                                );
                                let raw = redact_secret(&res.raw_json, api_key.expose());
                                McpInvocationRecord {
                                    id: invocation_id,
                                    origin: McpInvocationOrigin::AskAi,
                                    parent_ask_id: Some(session.ask_id.clone()),
                                    server_id: descriptor.server_id.clone(),
                                    tool_name: descriptor.tool_name.clone(),
                                    arguments_json: canonical_args,
                                    status: res.final_invocation_status(),
                                    result_summary: Some(summary),
                                    raw_result_json: Some(raw),
                                    duration_ms: res.duration_ms,
                                    created_at_ms: now_ms,
                                }
                            }
                            Err(err) => McpInvocationRecord {
                                id: invocation_id,
                                origin: McpInvocationOrigin::AskAi,
                                parent_ask_id: Some(session.ask_id.clone()),
                                server_id: descriptor.server_id.clone(),
                                tool_name: descriptor.tool_name.clone(),
                                arguments_json: canonical_args,
                                status: McpInvocationStatus::Failed,
                                result_summary: Some(redact_secret(
                                    &err.to_string(),
                                    api_key.expose(),
                                )),
                                raw_result_json: None,
                                duration_ms: 0,
                                created_at_ms: now_ms,
                            },
                        };

                        if record.status == McpInvocationStatus::Completed {
                            {
                                let mut state =
                                    self.state.lock().unwrap_or_else(PoisonError::into_inner);
                                state.context.add_mcp_result(&record);
                            }
                            session.used_mcp_invocation_ids.push(record.id.clone());
                            if let Some(summary) = &record.result_summary {
                                session
                                    .accumulated_summaries
                                    .push(format!("[mcp:{}] {}", record.id, summary));
                            }
                        }

                        self.emit_event(LiveAgentEvent::McpResult(record.clone()))
                            .await;
                        records_in_slice.push(record.clone());

                        let mut tool_msg = if record.status == McpInvocationStatus::Completed {
                            format!(
                                "[mcp:{}] {}",
                                record.id,
                                record.result_summary.as_deref().unwrap_or("Completed")
                            )
                        } else {
                            format!(
                                "Tool `{}` failed: {}",
                                record.tool_name,
                                record.result_summary.as_deref().unwrap_or("unknown error")
                            )
                        };
                        if session.tool_steps_taken >= max_steps {
                            tool_msg.push_str(
                                "\n[System notice: maximum tool steps reached. Provide your final answer now without further tool calls.]",
                            );
                        }
                        session
                            .messages
                            .push(ChatMessage::tool_result(tool_call.id, tool_msg));
                    }
                    ToolPolicy::RequireApproval => {
                        let canonical_args = canonicalize_json(&arguments);
                        let ask_id = session.ask_id.clone();
                        let proposal = {
                            let mut state =
                                self.state.lock().unwrap_or_else(PoisonError::into_inner);
                            let prop_id = state.next_id("prop");
                            let proposal = McpToolProposal {
                                id: prop_id.clone(),
                                origin: McpInvocationOrigin::AskAi,
                                parent_ask_id: Some(ask_id.clone()),
                                server_id: descriptor.server_id.clone(),
                                tool_name: descriptor.tool_name.clone(),
                                arguments_json: canonical_args,
                                reason: format!(
                                    "Ask AI requested {}::{} to answer: {}",
                                    descriptor.server_id,
                                    descriptor.tool_name,
                                    truncate_chars(&session.question, 120)
                                ),
                                created_at_ms: now_ms,
                            };
                            state.pending_proposals.insert(
                                prop_id,
                                PendingProposal {
                                    proposal: proposal.clone(),
                                    arguments,
                                    tool_call_id: Some(tool_call.id),
                                },
                            );
                            state.paused_ask_turns.insert(ask_id.clone(), session);
                            proposal
                        };

                        let awaiting = AskAiTurnState::AwaitingToolApproval {
                            ask_id: ask_id.clone(),
                            pending_proposal_id: proposal.id.clone(),
                        };

                        self.emit_event(LiveAgentEvent::McpProposal(proposal.clone()))
                            .await;
                        self.emit_event(LiveAgentEvent::AskAiState(awaiting.clone()))
                            .await;

                        return Ok(AskAiTurnOutcome {
                            ask_id,
                            state: awaiting,
                            card: None,
                            pending_proposal: Some(proposal),
                            mcp_records: records_in_slice,
                        });
                    }
                }
            }

            // Phase B: call the LLM; omit tools once the hard tool-step cap is reached.
            let (profile, api_key) = {
                let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                (state.fast_profile.clone(), state.api_key.clone())
            };

            let req = LlmCompletionRequest::new(session.messages.clone());
            let offered_tools: &[ToolDefinition] = if session.tool_steps_taken < max_steps {
                &tool_defs
            } else {
                &[]
            };

            let response = match self
                .llm_client
                .complete_with_tools(&profile, api_key.expose(), &req, offered_tools)
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    self.emit_event(LiveAgentEvent::AskAiState(AskAiTurnState::Failed))
                        .await;
                    return Err(err);
                }
            };

            if response.has_tool_calls() && session.tool_steps_taken < max_steps {
                session.messages.push(ChatMessage::assistant_tool_calls(
                    response.content.unwrap_or_default(),
                    response.tool_calls.clone(),
                ));
                session.pending_tool_calls.extend(response.tool_calls);
                continue;
            }

            // Finalize answer (also handles an adversarial LLM returning tool calls after cap).
            let content = finalize_ask_ai_content(
                response.content.as_deref(),
                &session.accumulated_summaries,
                max_steps,
            );
            let source_ids = collect_ask_ai_sources(
                &session.used_mcp_invocation_ids,
                &session.initial_context_mcp_ids,
                &content,
            );

            let card = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                for id in &source_ids {
                    state.context.touch_mcp(id);
                }
                let card_id = state.next_id("card");
                CoachingCard {
                    id: card_id,
                    kind: CoachingCardKind::ManualAnswer,
                    title: truncate_chars(&session.question, 72),
                    content,
                    source_mcp_invocation_ids: source_ids,
                    created_at_ms: now_ms,
                    triggered_by_segment_id: session.triggered_by_segment_id,
                }
            };

            self.emit_event(LiveAgentEvent::CoachingCard(card.clone()))
                .await;
            self.emit_event(LiveAgentEvent::AskAiState(AskAiTurnState::Completed))
                .await;

            return Ok(AskAiTurnOutcome {
                ask_id: session.ask_id,
                state: AskAiTurnState::Completed,
                card: Some(card),
                pending_proposal: None,
                mcp_records: records_in_slice,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

struct RouterAction {
    server_id: String,
    tool_name: String,
    arguments: Value,
    reason: String,
}

fn build_router_prompt(
    context_text: &str,
    segment: &TranscriptEvent,
    tools: &[McpToolDescriptor],
) -> String {
    let mut out = String::with_capacity(1024);
    if !context_text.is_empty() {
        out.push_str(context_text);
        out.push_str("\n\n");
    }
    let _ = writeln!(out, "## Latest Utterance\n{}\n", segment.text.trim());
    out.push_str("## Enabled MCP Tools\n");
    for tool in tools {
        let policy = match tool.effective_policy {
            ToolPolicy::AutoReadOnly => "auto_read_only",
            ToolPolicy::RequireApproval => "require_approval",
            ToolPolicy::Disabled => "disabled",
        };
        let desc = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("No description");
        let _ = writeln!(
            out,
            "- server_id=\"{}\" tool_name=\"{}\" policy=\"{}\" description=\"{}\" schema={}",
            tool.server_id, tool.tool_name, policy, desc, tool.input_schema_json
        );
    }
    out
}

fn parse_router_actions(value: &Value) -> Vec<RouterAction> {
    if let Some(arr) = value.get("actions").and_then(|v| v.as_array()) {
        return arr.iter().filter_map(parse_single_router_action).collect();
    }
    parse_single_router_action(value).into_iter().collect()
}

fn parse_single_router_action(value: &Value) -> Option<RouterAction> {
    let action = value.get("action").and_then(|v| v.as_str())?;
    if !action.eq_ignore_ascii_case("invoke") {
        return None;
    }
    let tool_name = value
        .get("tool_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let server_id = value
        .get("server_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let arguments = value
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let reason = value
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();

    Some(RouterAction {
        server_id,
        tool_name,
        arguments,
        reason,
    })
}

fn resolve_descriptor_for_router<'a>(
    tools: &'a [McpToolDescriptor],
    server_id: &str,
    tool_name: &str,
) -> Option<&'a McpToolDescriptor> {
    if !server_id.is_empty() {
        if let Some(found) = tools
            .iter()
            .find(|t| t.server_id == server_id && t.tool_name == tool_name)
        {
            return Some(found);
        }
    }
    let mut matches = tools.iter().filter(|t| t.tool_name == tool_name);
    let first = matches.next()?;
    if matches.next().is_none() {
        Some(first)
    } else {
        None
    }
}

struct ParsedCoaching {
    kind: CoachingCardKind,
    title: String,
    content: String,
    source_mcp_invocation_ids: Option<Vec<String>>,
}

fn parse_coaching_response(value: &Value) -> Option<ParsedCoaching> {
    if value.get("emit").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let content = value
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| truncate_chars(&content, 64));
    let kind = match value
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("suggested_reply")
        .to_ascii_lowercase()
        .as_str()
    {
        "coaching_warning" | "warning" => CoachingCardKind::CoachingWarning,
        "follow_up_question" | "question" => CoachingCardKind::FollowUpQuestion,
        _ => CoachingCardKind::SuggestedReply,
    };
    let source_mcp_invocation_ids = value
        .get("source_mcp_invocation_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().strip_prefix("mcp:").unwrap_or(s.trim()).to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        });

    Some(ParsedCoaching {
        kind,
        title,
        content,
        source_mcp_invocation_ids,
    })
}

fn resolve_grounded_mcp_ids(
    explicit: Option<Vec<String>>,
    title: &str,
    content: &str,
    active_mcp_ids: &[String],
) -> Vec<String> {
    if active_mcp_ids.is_empty() {
        return Vec::new();
    }
    let active_set: HashSet<&str> = active_mcp_ids.iter().map(String::as_str).collect();
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();

    if let Some(ids) = &explicit {
        for id in ids {
            if active_set.contains(id.as_str()) && seen.insert(id.clone()) {
                resolved.push(id.clone());
            }
        }
    }

    for id in active_mcp_ids {
        let marker = format!("[mcp:{id}]");
        if (content.contains(&marker) || title.contains(&marker)) && seen.insert(id.clone()) {
            resolved.push(id.clone());
        }
    }

    // If the model omitted `source_mcp_invocation_ids` and inline markers, preserve active provenance.
    if resolved.is_empty() && explicit.is_none() {
        resolved.extend(active_mcp_ids.iter().cloned());
    }

    resolved
}

fn collect_ask_ai_sources(
    used_ids: &[String],
    initial_context_ids: &[String],
    content: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in used_ids {
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    for id in initial_context_ids {
        let marker = format!("[mcp:{id}]");
        if content.contains(&marker) && seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    out
}

fn finalize_ask_ai_content(
    llm_content: Option<&str>,
    accumulated_summaries: &[String],
    max_steps: usize,
) -> String {
    if let Some(text) = llm_content.map(str::trim).filter(|s| !s.is_empty()) {
        return text.to_owned();
    }
    if accumulated_summaries.is_empty() {
        return format!("Reached the maximum of {max_steps} tool steps without a final answer.");
    }
    let mut out = format!(
        "Reached the maximum of {max_steps} MCP tool steps. Summary of gathered results:\n"
    );
    for item in accumulated_summaries {
        let _ = writeln!(out, "- {item}");
    }
    out.trim().to_owned()
}

fn sanitize_tool_identifier(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "tool".to_owned()
    } else {
        sanitized
    }
}

fn encode_llm_tool_name(server_id: &str, tool_name: &str) -> String {
    let combined = format!(
        "{}__{}",
        sanitize_tool_identifier(server_id),
        sanitize_tool_identifier(tool_name)
    );
    if combined.len() <= 64 {
        combined
    } else {
        combined[..64].to_owned()
    }
}

fn build_llm_tool_catalog(
    tools: &[McpToolDescriptor],
) -> (Vec<ToolDefinition>, Vec<(String, McpToolDescriptor)>) {
    let mut defs = Vec::with_capacity(tools.len());
    let mut lookup = Vec::with_capacity(tools.len());

    for tool in tools {
        let llm_name = encode_llm_tool_name(&tool.server_id, &tool.tool_name);
        let schema: Value = serde_json::from_str(&tool.input_schema_json).unwrap_or_else(|_| {
            serde_json::json!({
                "type": "object",
                "properties": {}
            })
        });
        let description = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("MCP tool {}::{}", tool.server_id, tool.tool_name));

        defs.push(ToolDefinition {
            name: llm_name.clone(),
            description,
            input_schema: schema,
        });
        lookup.push((llm_name, tool.clone()));
    }

    (defs, lookup)
}

fn resolve_descriptor_for_llm<'a>(
    lookup: &'a [(String, McpToolDescriptor)],
    requested_name: &str,
) -> Option<&'a McpToolDescriptor> {
    if let Some((_, desc)) = lookup.iter().find(|(encoded, _)| encoded == requested_name) {
        return Some(desc);
    }

    if let Some((srv, tool)) = requested_name
        .split_once("::")
        .or_else(|| requested_name.split_once('.'))
    {
        if let Some((_, desc)) = lookup
            .iter()
            .find(|(_, d)| d.server_id == srv && d.tool_name == tool)
        {
            return Some(desc);
        }
    }

    let mut matches = lookup
        .iter()
        .filter(|(_, d)| d.tool_name == requested_name)
        .map(|(_, d)| d);
    let first = matches.next()?;
    if matches.next().is_none() {
        Some(first)
    } else {
        None
    }
}

fn normalize_args_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        _ => serde_json::json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn public_types_are_send_and_sync() {
        assert_send_sync::<LiveOrchestrator>();
        assert_send_sync::<LiveOrchestratorConfig>();
        assert_send_sync::<LiveAgentEvent>();
        assert_send_sync::<IngestOutcome>();
        assert_send_sync::<AskAiTurnOutcome>();
        assert_send_sync::<ProposalResolution>();
    }

    #[test]
    fn ask_ai_max_tool_steps_is_hard_capped_at_three() {
        let mut cfg = LiveOrchestratorConfig::default();
        assert_eq!(cfg.effective_ask_ai_max_tool_steps(), 3);
        cfg.ask_ai_max_tool_steps = 99;
        assert_eq!(cfg.effective_ask_ai_max_tool_steps(), 3);
        cfg.ask_ai_max_tool_steps = 2;
        assert_eq!(cfg.effective_ask_ai_max_tool_steps(), 2);
    }
}
