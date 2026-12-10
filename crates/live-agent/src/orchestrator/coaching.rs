//! MCP-grounded live coaching card generation and provenance resolution.

use std::collections::HashSet;
use std::sync::PoisonError;

use core_types::{CoachingCard, CoachingCardKind, TranscriptEvent};
use serde_json::Value;

use crate::context::truncate_chars;
use crate::error::AgentError;
use crate::llm::{ChatMessage, LlmCompletionRequest};

use super::types::{LiveAgentEvent, COACHING_SYSTEM_PROMPT};
use super::LiveOrchestrator;

impl LiveOrchestrator {
    pub(super) async fn maybe_run_live_coaching(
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
