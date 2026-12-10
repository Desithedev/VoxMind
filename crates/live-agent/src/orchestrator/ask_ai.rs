//! Interactive Ask AI turn execution, MCP tool loop, and approval pause/resume driver.

use std::collections::VecDeque;
use std::sync::PoisonError;

use core_types::{
    AskAiTurnState, CoachingCard, CoachingCardKind, McpInvocationOrigin, McpInvocationRecord,
    McpInvocationStatus, McpToolProposal,
};
use mcp_host::ToolPolicy;

use crate::context::truncate_chars;
use crate::error::{redact_secret, AgentError};
use crate::guardrails::canonicalize_json;
use crate::llm::{ChatMessage, LlmCompletionRequest, ToolDefinition};

use super::catalog::{
    build_llm_tool_catalog, collect_ask_ai_sources, finalize_ask_ai_content, normalize_args_object,
    resolve_descriptor_for_llm,
};
use super::types::{
    AskAiTurnOutcome, LiveAgentEvent, PausedAskAiTurn, PendingProposal, ASK_AI_SYSTEM_PROMPT,
};
use super::LiveOrchestrator;

impl LiveOrchestrator {
    /// Runs an explicit user-initiated Ask AI turn with full MCP tool calling, pausing in
    /// [`AskAiTurnState::AwaitingToolApproval`] when a `RequireApproval` tool is requested
    /// and hard-capping sequential tool calls at [`super::HARD_MAX_ASK_AI_TOOL_STEPS`] (`3`).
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

    pub(super) async fn drive_ask_ai_session(
        &self,
        mut session: PausedAskAiTurn,
        now_ms: u64,
    ) -> Result<AskAiTurnOutcome, AgentError> {
        let max_steps = self.config.effective_ask_ai_max_tool_steps();
        let enabled_tools = match self.list_enabled_tools().await {
            Ok(tools) => tools,
            Err(err) => {
                self.emit_event(LiveAgentEvent::AskAiState(AskAiTurnState::Failed))
                    .await;
                return Err(err);
            }
        };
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
