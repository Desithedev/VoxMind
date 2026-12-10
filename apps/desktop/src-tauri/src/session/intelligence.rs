//! Live and post-call Ask AI turns and guarded MCP proposal approval/rejection handlers.

use std::fmt::Write as _;
use std::sync::{Arc, PoisonError};

use chrono::Utc;
use core_types::{AskAiTurnState, CoachingCard, CoachingCardKind, SpeakerChannel, TranscriptEvent};
use live_agent::{ChatMessage, LlmCompletionRequest};
use uuid::Uuid;

use crate::dto::{AskAiTurnResponseDto, McpProposalResolutionDto};
use crate::error::AppError;
use crate::events::{AskAiTurnStateEvent, CoachingCardEvent, SessionRuntimeEvent};

use super::pipeline::flush_live_events;
use super::scoping::{
    relative_now_ms, scope_ask_ai_outcome, scope_proposal_resolution, unscope_id,
};
use super::SessionManager;

impl SessionManager {
    /// Runs an interactive Ask AI turn with full MCP tool calling (and approval suspend/resume when live).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `question` is blank, or [`AppError::Agent`] / [`AppError::Mcp`]
    /// if the LLM or MCP request fails.
    pub async fn ask_ai_now(&self, question: &str) -> Result<AskAiTurnResponseDto, AppError> {
        let trimmed = question.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "Ask AI question must not be empty".to_owned(),
            ));
        }

        let active_ctx = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|active| {
                (
                    active.meeting_id.clone(),
                    active.started_at_ms,
                    Arc::clone(&active.orchestrator),
                    active.live_event_flush_tx.clone(),
                )
            })
        };

        if let Some((meeting_id, started_at_ms, orchestrator, flush_tx)) = active_ctx {
            let now_ms = relative_now_ms(started_at_ms);
            let outcome = orchestrator.ask_ai(trimmed, now_ms).await?;
            flush_live_events(&flush_tx).await;
            return Ok(scope_ask_ai_outcome(&meeting_id, outcome));
        }

        // Post-call / idle fallback over the latest completed meeting transcript.
        let meeting_id_opt = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.last_completed_meeting_id.clone()
        };
        let transcript = if let Some(id) = &meeting_id_opt {
            self.repo
                .get_meeting_detail(id)
                .await
                .map(|d| d.transcript)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let ask_id = Uuid::new_v4().to_string();
        let meeting_label = meeting_id_opt.clone().unwrap_or_default();
        self.event_sink
            .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_label.clone(),
                ask_id: ask_id.clone(),
                state: AskAiTurnState::Streaming,
            }));

        let fast_profile = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fast_llm
            .to_live_profile();
        let api_key = self
            .secrets
            .get_secret(&fast_profile.secret_ref)?
            .unwrap_or_default();

        let prompt = build_ask_ai_prompt(trimmed, &transcript);
        let request = LlmCompletionRequest::new(vec![
            ChatMessage::system(
                "You are a concise, helpful live meeting assistant. Answer directly in the language of the question using only facts from the transcript when available.",
            ),
            ChatMessage::user(prompt),
        ]);

        let mut rx = match self
            .llm_client
            .stream_chat(&fast_profile, &api_key, &request)
            .await
        {
            Ok(rx) => rx,
            Err(err) => {
                self.event_sink
                    .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                        meeting_id: meeting_label,
                        ask_id,
                        state: AskAiTurnState::Failed,
                    }));
                return Err(AppError::from(err));
            }
        };

        let mut answer = String::new();
        while let Some(chunk_res) = rx.recv().await {
            match chunk_res {
                Ok(chunk) => answer.push_str(&chunk),
                Err(err) => {
                    self.event_sink.emit(SessionRuntimeEvent::AskAiTurnState(
                        AskAiTurnStateEvent {
                            meeting_id: meeting_label,
                            ask_id,
                            state: AskAiTurnState::Failed,
                        },
                    ));
                    return Err(AppError::from(err));
                }
            }
        }

        let card = CoachingCard {
            id: ask_id.clone(),
            kind: CoachingCardKind::ManualAnswer,
            title: trimmed.chars().take(72).collect(),
            content: answer.trim().to_owned(),
            source_mcp_invocation_ids: Vec::new(),
            created_at_ms: u64::try_from(Utc::now().timestamp_millis().max(0)).unwrap_or(0),
            triggered_by_segment_id: transcript.last().map(|s| s.segment_id),
        };

        if let Some(id) = &meeting_id_opt {
            let _ = self.repo.save_live_insight(id, &card).await;
        }

        self.event_sink
            .emit(SessionRuntimeEvent::CoachingCard(CoachingCardEvent {
                card: card.clone(),
            }));
        self.event_sink
            .emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_label,
                ask_id: ask_id.clone(),
                state: AskAiTurnState::Completed,
            }));

        Ok(AskAiTurnResponseDto {
            ask_id,
            state: AskAiTurnState::Completed,
            card: Some(card),
            pending_proposal: None,
            mcp_records: Vec::new(),
        })
    }

    /// Approves a pending MCP tool proposal, executes the tool, persists the audit record, and resumes any paused Ask AI turn.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], [`AppError::Agent`], or [`AppError::Mcp`] on failure.
    pub async fn approve_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpProposalResolutionDto, AppError> {
        self.resolve_mcp_proposal(proposal_id, true).await
    }

    /// Rejects a pending MCP tool proposal, persists the rejection record, and resumes any paused Ask AI turn without running the tool.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::NoActiveSession`], [`AppError::InvalidInput`], or [`AppError::Agent`] on failure.
    pub async fn reject_mcp_tool(
        &self,
        proposal_id: &str,
    ) -> Result<McpProposalResolutionDto, AppError> {
        self.resolve_mcp_proposal(proposal_id, false).await
    }

    async fn resolve_mcp_proposal(
        &self,
        proposal_id: &str,
        approve: bool,
    ) -> Result<McpProposalResolutionDto, AppError> {
        let (meeting_id, started_at_ms, orchestrator, flush_tx) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            (
                active.meeting_id.clone(),
                active.started_at_ms,
                Arc::clone(&active.orchestrator),
                active.live_event_flush_tx.clone(),
            )
        };

        let local_proposal_id = unscope_id(&meeting_id, proposal_id);
        let now_ms = relative_now_ms(started_at_ms);
        let resolution = orchestrator
            .resolve_proposal(local_proposal_id, approve, now_ms)
            .await?;
        flush_live_events(&flush_tx).await;
        Ok(scope_proposal_resolution(&meeting_id, resolution))
    }
}

fn build_ask_ai_prompt(question: &str, transcript: &[TranscriptEvent]) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("Recent call transcript:\n");
    let start_idx = transcript.len().saturating_sub(24);
    for seg in &transcript[start_idx..] {
        let who = match seg.channel {
            SpeakerChannel::You => "Ban",
            SpeakerChannel::Them => "Ho",
        };
        let _ = writeln!(out, "[{}ms] {who}: {}", seg.start_ms, seg.text.trim());
    }
    let _ = writeln!(out, "\nUser question: {question}");
    out
}
