//! Resolution of guarded MCP tool proposals (Approve / Reject) and Ask AI turn resumption.

use std::sync::PoisonError;

use core_types::{AskAiTurnState, McpInvocationRecord, McpInvocationStatus};

use crate::context::truncate_chars;
use crate::error::{redact_secret, AgentError};
use crate::llm::ChatMessage;

use super::types::{LiveAgentEvent, ProposalResolution};
use super::LiveOrchestrator;

impl LiveOrchestrator {
    /// Resolves a pending [`core_types::McpToolProposal`] by either approving (`approve = true`) or
    /// rejecting (`approve = false`) it.
    ///
    /// Approved tools execute via [`mcp_host::McpServerPool`], insert completed outputs into
    /// [`crate::context::McpContextStore`], and emit [`LiveAgentEvent::McpResult`]. If the proposal
    /// had paused an Ask AI turn (`parent_ask_id`), the Ask AI loop automatically resumes for both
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
}
