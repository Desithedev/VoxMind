//! Post-call three-part meeting summarizer with code-fence stripping and 20-minute Map-Reduce.

mod parser;
mod prompts;

use std::collections::BTreeMap;

use core_types::{McpInvocationRecord, MeetingMetrics, SummaryDocument, TranscriptEvent};
use serde::{Deserialize, Serialize};

use crate::error::AgentError;
use crate::llm::{ChatMessage, HybridLlmClient, LlmCompletionRequest, LlmProfile};

use self::parser::normalize_summary_value;
use self::prompts::{
    build_map_chunk_prompt, build_reduce_prompt, build_single_pass_prompt, summary_json_schema,
    MAP_CHUNK_SYSTEM_PROMPT, REDUCE_SYSTEM_PROMPT, SUMMARY_SYSTEM_PROMPT,
};

/// Default Map-Reduce chunk window duration in milliseconds (20 minutes = `1_200_000` ms).
pub const DEFAULT_MAP_WINDOW_MS: u64 = 1_200_000;

/// Configuration for [`PostCallSummarizer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarizerConfig {
    /// Maximum time span per Map chunk in milliseconds before switching to Map-Reduce summarization.
    pub map_window_ms: u64,
}

impl Default for SummarizerConfig {
    fn default() -> Self {
        Self {
            map_window_ms: DEFAULT_MAP_WINDOW_MS,
        }
    }
}

/// Stateless orchestrator that produces a structured three-part [`SummaryDocument`] from
/// dual-channel transcripts, deterministic conversation metrics, and audited MCP records.
#[derive(Debug, Clone, Copy, Default)]
pub struct PostCallSummarizer;

impl PostCallSummarizer {
    /// Summarizes a completed or recovered meeting into a three-part [`SummaryDocument`].
    ///
    /// Runs a single LLM call when all finalized transcript segments fit within one
    /// [`SummarizerConfig::map_window_ms`] window, or executes chronological Map-Reduce chunks
    /// when the meeting spans multiple windows.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AgentError::InvalidConfig`] if `cfg.map_window_ms` is zero or the profile/URL is invalid
    /// - [`AgentError::Summarization`] if `transcript` has no non-empty finalized segments or the
    ///   returned summary lacks a narrative overview
    /// - [`AgentError::Http`], [`AgentError::HttpStatus`], [`AgentError::Timeout`], or
    ///   [`AgentError::InvalidJson`] if the underlying LLM request or structured output fails
    #[allow(clippy::too_many_arguments)]
    pub async fn summarize(
        client: &HybridLlmClient,
        profile: &LlmProfile,
        api_key: &str,
        title: &str,
        metrics: Option<&MeetingMetrics>,
        transcript: &[TranscriptEvent],
        mcp_records: &[McpInvocationRecord],
        cfg: SummarizerConfig,
    ) -> Result<SummaryDocument, AgentError> {
        if cfg.map_window_ms == 0 {
            return Err(AgentError::InvalidConfig(
                "map_window_ms must be greater than zero".to_owned(),
            ));
        }

        let mut finalized: Vec<&TranscriptEvent> = transcript
            .iter()
            .filter(|seg| seg.is_final && !seg.text.trim().is_empty())
            .collect();

        if finalized.is_empty() {
            return Err(AgentError::Summarization(
                "transcript has no finalized segments to summarize".to_owned(),
            ));
        }

        finalized.sort_by_key(|seg| (seg.start_ms, seg.end_ms, seg.segment_id));

        let mut windows: BTreeMap<u64, Vec<&TranscriptEvent>> = BTreeMap::new();
        for seg in &finalized {
            let bucket = seg.start_ms / cfg.map_window_ms;
            windows.entry(bucket).or_default().push(seg);
        }

        let total_duration_ms = finalized
            .iter()
            .map(|seg| seg.end_ms.max(seg.start_ms))
            .max()
            .unwrap_or(0);

        if windows.len() <= 1 {
            let prompt = build_single_pass_prompt(
                title,
                total_duration_ms,
                metrics,
                &finalized,
                mcp_records,
            );
            let request = LlmCompletionRequest::new(vec![
                ChatMessage::system(SUMMARY_SYSTEM_PROMPT),
                ChatMessage::user(prompt),
            ])
            .with_json_schema("summary_document", summary_json_schema());

            let value = client.complete_json(profile, api_key, &request).await?;
            return normalize_summary_value(value);
        }

        let mut chunk_summaries = Vec::with_capacity(windows.len());
        for (bucket_idx, chunk_segments) in &windows {
            let window_start_ms = bucket_idx.saturating_mul(cfg.map_window_ms);
            let window_end_ms = window_start_ms.saturating_add(cfg.map_window_ms);
            let chunk_mcp: Vec<&McpInvocationRecord> = mcp_records
                .iter()
                .filter(|rec| {
                    rec.created_at_ms >= window_start_ms && rec.created_at_ms < window_end_ms
                })
                .collect();

            let map_prompt = build_map_chunk_prompt(
                title,
                window_start_ms,
                window_end_ms,
                chunk_segments,
                &chunk_mcp,
            );
            let map_request = LlmCompletionRequest::new(vec![
                ChatMessage::system(MAP_CHUNK_SYSTEM_PROMPT),
                ChatMessage::user(map_prompt),
            ])
            .with_json_schema("summary_chunk", summary_json_schema());

            let chunk_val = client.complete_json(profile, api_key, &map_request).await?;
            let chunk_doc = normalize_summary_value(chunk_val)?;
            chunk_summaries.push((window_start_ms, window_end_ms, chunk_doc));
        }

        let reduce_prompt = build_reduce_prompt(
            title,
            total_duration_ms,
            metrics,
            mcp_records,
            &chunk_summaries,
        );
        let reduce_request = LlmCompletionRequest::new(vec![
            ChatMessage::system(REDUCE_SYSTEM_PROMPT),
            ChatMessage::user(reduce_prompt),
        ])
        .with_json_schema("summary_document", summary_json_schema());

        let final_value = client
            .complete_json(profile, api_key, &reduce_request)
            .await?;
        normalize_summary_value(final_value)
    }
}

/// Parses raw LLM output (stripping markdown ```` ```json ... ``` ```` code fences if present)
/// into a normalized [`SummaryDocument`].
///
/// # Errors
///
/// Returns:
/// - [`AgentError::InvalidJson`] if `raw` does not contain valid summary JSON
/// - [`AgentError::Summarization`] if `narrative_overview` is empty or action item owners are unrecognized
pub fn parse_summary_json(raw: &str) -> Result<SummaryDocument, AgentError> {
    let value = HybridLlmClient::parse_json_payload(raw, "")?;
    normalize_summary_value(value)
}
