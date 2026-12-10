//! Two-tier background MCP intent routing and pre-call MCP tool execution.

use std::fmt::Write as _;
use std::sync::PoisonError;

use core_types::{
    McpInvocationOrigin, McpInvocationRecord, McpInvocationStatus, McpToolProposal, TranscriptEvent,
};
use mcp_host::{McpToolDescriptor, ToolPolicy};
use serde_json::Value;

use crate::context::truncate_chars;
use crate::error::{redact_secret, AgentError};
use crate::guardrails::{canonicalize_json, GuardrailDecision};
use crate::llm::{ChatMessage, LlmCompletionRequest};

use super::catalog::normalize_args_object;
use super::types::{LiveAgentEvent, PendingProposal, ROUTER_SYSTEM_PROMPT};
use super::LiveOrchestrator;

impl LiveOrchestrator {
    /// Manually runs an MCP tool during pre-call preparation, inserts completed output into
    /// [`crate::context::McpContextStore`] with `origin: McpInvocationOrigin::PreCall`, and emits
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

    pub(super) async fn run_background_mcp_router(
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
}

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
