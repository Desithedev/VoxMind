//! Stateful Live Agent Orchestrator coordinating deterministic metrics, two-tier background
//! MCP routing with anti-spam guardrails, MCP-grounded live coaching, interactive Ask AI
//! tool-calling with approval pause/resume, and pre-call MCP lookups.

mod ask_ai;
mod catalog;
mod coaching;
mod mcp_router;
mod proposals;
mod types;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use core_types::{McpInvocationStatus, McpToolProposal, MeetingMetrics, TranscriptEvent};
use mcp_host::{McpServerPool, McpToolDescriptor, ToolPolicy};
use tokio::sync::mpsc;

use crate::context::{LiveContextWindow, McpContextStore};
use crate::error::AgentError;
use crate::guardrails::McpGuardrails;
use crate::llm::{HybridLlmClient, LlmProfile};
use crate::metrics::MetricsEngine;

use self::types::{OrchestratorState, RedactedSecret};

#[doc(inline)]
pub use self::types::{
    AskAiTurnOutcome, IngestOutcome, LiveAgentEvent, LiveOrchestratorConfig, ProposalResolution,
    DEFAULT_BACKGROUND_ROUTER_WINDOW_MS, DEFAULT_COACHING_DEBOUNCE_MS,
    DEFAULT_COACHING_MIN_INTERVAL_MS, DEFAULT_EVENT_CHANNEL_CAPACITY,
    DEFAULT_MAX_AUTO_MCP_CALLS_PER_TRIGGER, HARD_MAX_ASK_AI_TOOL_STEPS,
};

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
