//! Post-call three-part meeting summarizer with code-fence stripping and 20-minute Map-Reduce.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use core_types::{
    ActionItem, KeyPointItem, McpInvocationRecord, MeetingMetrics, SpeakerChannel, SummaryDocument,
    TranscriptEvent,
};
use serde::{Deserialize, Serialize};

use crate::error::AgentError;
use crate::llm::{ChatMessage, HybridLlmClient, LlmCompletionRequest, LlmProfile};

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

const SUMMARY_SYSTEM_PROMPT: &str = "\
You are an expert meeting intelligence analyst. Produce a strictly valid JSON object matching the \
three-part SummaryDocument schema with fields: \
`narrative_overview` (concise paragraph summarizing decisions and context), \
`key_points` (array of `{timestamp_ms, text}` ordered chronologically), and \
`action_items` (array of `{owner, description, due_date, priority}` where `owner` is `\"you\"` or `\"them\"` \
and `priority` is `\"high\"`, `\"medium\"`, or `\"low\"`). \
Do not wrap the response in markdown prose.";

const MAP_CHUNK_SYSTEM_PROMPT: &str = "\
You are summarizing one chronological segment window of a longer meeting. Extract a concise \
`narrative_overview` for this window, preserve exact `timestamp_ms` values in `key_points`, and \
capture all `action_items` with `owner` (`\"you\"` or `\"them\"`) and `priority` (`\"high\"`, `\"medium\"`, `\"low\"`). \
Return strictly valid JSON matching the SummaryDocument schema.";

const REDUCE_SYSTEM_PROMPT: &str = "\
You are synthesizing sequential chunk summaries from a long meeting into one unified, deduplicated \
three-part SummaryDocument JSON (`narrative_overview`, `key_points`, `action_items`). Preserve accurate \
`timestamp_ms` references, reconcile duplicate tasks, and incorporate verified MCP lookup context.";

fn summary_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["narrative_overview", "key_points", "action_items"],
        "properties": {
            "narrative_overview": { "type": "string" },
            "key_points": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["timestamp_ms", "text"],
                    "properties": {
                        "timestamp_ms": { "type": "integer", "minimum": 0 },
                        "text": { "type": "string" }
                    }
                }
            },
            "action_items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["owner", "description", "due_date", "priority"],
                    "properties": {
                        "owner": { "type": "string", "enum": ["you", "them"] },
                        "description": { "type": "string" },
                        "due_date": { "type": ["string", "null"] },
                        "priority": { "type": "string", "enum": ["high", "medium", "low"] }
                    }
                }
            }
        }
    })
}

fn build_single_pass_prompt(
    title: &str,
    total_duration_ms: u64,
    metrics: Option<&MeetingMetrics>,
    segments: &[&TranscriptEvent],
    mcp_records: &[McpInvocationRecord],
) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "Meeting Title: {}", title.trim());
    let _ = writeln!(out, "Duration: {}\n", format_mm_ss(total_duration_ms));

    if let Some(m) = metrics {
        append_metrics(&mut out, m);
    }

    if !mcp_records.is_empty() {
        out.push_str("## Verified MCP Tool Context\n");
        for rec in mcp_records {
            append_mcp_record(&mut out, rec);
        }
        out.push('\n');
    }

    out.push_str("## Dual-Channel Transcript\n");
    for seg in segments {
        append_transcript_line(&mut out, seg);
    }
    out
}

fn build_map_chunk_prompt(
    title: &str,
    window_start_ms: u64,
    window_end_ms: u64,
    segments: &[&TranscriptEvent],
    mcp_records: &[&McpInvocationRecord],
) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "Meeting Title: {}", title.trim());
    let _ = writeln!(
        out,
        "Window Range: {} - {} ({window_start_ms}ms..{window_end_ms}ms)\n",
        format_mm_ss(window_start_ms),
        format_mm_ss(window_end_ms)
    );

    if !mcp_records.is_empty() {
        out.push_str("## MCP Tool Lookups In This Window\n");
        for rec in mcp_records {
            append_mcp_record(&mut out, rec);
        }
        out.push('\n');
    }

    out.push_str("## Window Transcript\n");
    for seg in segments {
        append_transcript_line(&mut out, seg);
    }
    out
}

fn build_reduce_prompt(
    title: &str,
    total_duration_ms: u64,
    metrics: Option<&MeetingMetrics>,
    mcp_records: &[McpInvocationRecord],
    chunks: &[(u64, u64, SummaryDocument)],
) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "Meeting Title: {}", title.trim());
    let _ = writeln!(out, "Total Duration: {}\n", format_mm_ss(total_duration_ms));

    if let Some(m) = metrics {
        append_metrics(&mut out, m);
    }

    if !mcp_records.is_empty() {
        out.push_str("## All Verified MCP Tool Lookups\n");
        for rec in mcp_records {
            append_mcp_record(&mut out, rec);
        }
        out.push('\n');
    }

    out.push_str("## Chronological Window Summaries\n");
    for (idx, (start_ms, end_ms, doc)) in chunks.iter().enumerate() {
        let _ = writeln!(
            out,
            "### Chunk {} [{} - {}]",
            idx + 1,
            format_mm_ss(*start_ms),
            format_mm_ss(*end_ms)
        );
        let _ = writeln!(out, "Overview: {}", doc.narrative_overview);
        for kp in &doc.key_points {
            let _ = writeln!(
                out,
                "- KeyPoint [{} / {}ms]: {}",
                format_mm_ss(kp.timestamp_ms),
                kp.timestamp_ms,
                kp.text
            );
        }
        for ai in &doc.action_items {
            let owner_label = match ai.owner {
                SpeakerChannel::You => "you",
                SpeakerChannel::Them => "them",
            };
            let due = ai.due_date.as_deref().unwrap_or("unspecified");
            let _ = writeln!(
                out,
                "- ActionItem [owner={owner_label}, priority={}, due={due}]: {}",
                ai.priority, ai.description
            );
        }
        out.push('\n');
    }

    out
}

fn append_metrics(out: &mut String, m: &MeetingMetrics) {
    let you_pct = (f64::from(m.you_ratio) * 100.0).clamp(0.0, 100.0);
    let them_pct = (100.0 - you_pct).clamp(0.0, 100.0);
    out.push_str("## Conversation Metrics\n");
    let _ = writeln!(
        out,
        "- Talk ratio: You {you_pct:.1}% ({}s, {} WPM) | Them {them_pct:.1}% ({}s, {} WPM)",
        m.you_talk_ms / 1000,
        m.you_wpm,
        m.them_talk_ms / 1000,
        m.them_wpm
    );
    let _ = writeln!(out, "- Overlaps detected: {}\n", m.overlap_count);
}

fn append_mcp_record(out: &mut String, rec: &McpInvocationRecord) {
    let summary = rec
        .result_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("no summary");
    let _ = writeln!(
        out,
        "- [{} | {}::{} ({:?})] {}",
        format_mm_ss(rec.created_at_ms),
        rec.server_id,
        rec.tool_name,
        rec.status,
        summary
    );
}

fn append_transcript_line(out: &mut String, seg: &TranscriptEvent) {
    let speaker = match seg.channel {
        SpeakerChannel::You => "You",
        SpeakerChannel::Them => "Them",
    };
    let _ = writeln!(
        out,
        "[{} / {}ms] {speaker}: {}",
        format_mm_ss(seg.start_ms),
        seg.start_ms,
        seg.text.trim()
    );
}

fn format_mm_ss(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

#[derive(Deserialize)]
struct RawSummaryDocument {
    #[serde(default)]
    narrative_overview: String,
    #[serde(default)]
    key_points: Option<Vec<RawKeyPointItem>>,
    #[serde(default)]
    action_items: Option<Vec<RawActionItem>>,
}

#[derive(Deserialize)]
struct RawKeyPointItem {
    #[serde(default)]
    timestamp_ms: serde_json::Value,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct RawActionItem {
    #[serde(default)]
    owner: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    due_date: Option<String>,
    #[serde(default)]
    priority: String,
}

fn normalize_summary_value(value: serde_json::Value) -> Result<SummaryDocument, AgentError> {
    let raw: RawSummaryDocument = serde_json::from_value(value)
        .map_err(|err| AgentError::InvalidJson(format!("summary JSON shape mismatch: {err}")))?;

    let narrative_overview = raw.narrative_overview.trim().to_owned();
    if narrative_overview.is_empty() {
        return Err(AgentError::Summarization(
            "generated summary is missing narrative_overview".to_owned(),
        ));
    }

    let mut key_points = Vec::new();
    for item in raw.key_points.unwrap_or_default() {
        let text = item.text.trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let timestamp_ms = parse_timestamp_ms(&item.timestamp_ms)?;
        key_points.push(KeyPointItem { timestamp_ms, text });
    }
    key_points.sort_by_key(|kp| kp.timestamp_ms);

    let mut action_items = Vec::new();
    for item in raw.action_items.unwrap_or_default() {
        let description = item.description.trim().to_owned();
        if description.is_empty() {
            continue;
        }
        let owner = normalize_owner(&item.owner)?;
        let due_date = item.due_date.and_then(|d| {
            let trimmed = d.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("null")
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("n/a")
            {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
        let priority = normalize_priority(&item.priority);
        action_items.push(ActionItem {
            owner,
            description,
            due_date,
            priority,
        });
    }

    Ok(SummaryDocument {
        narrative_overview,
        key_points,
        action_items,
    })
}

fn parse_timestamp_ms(val: &serde_json::Value) -> Result<u64, AgentError> {
    match val {
        serde_json::Value::Null => Ok(0),
        serde_json::Value::Number(num) => {
            if let Some(u) = num.as_u64() {
                Ok(u)
            } else if let Some(i) = num.as_i64() {
                Ok(u64::try_from(i.max(0)).unwrap_or(0))
            } else if let Some(f) = num.as_f64() {
                if f.is_finite() && (0.0..=9_007_199_254_740_991.0).contains(&f) {
                    Ok(f.round() as u64)
                } else {
                    Err(AgentError::InvalidJson(
                        "key_point timestamp_ms is out of range".to_owned(),
                    ))
                }
            } else {
                Err(AgentError::InvalidJson(
                    "invalid key_point timestamp_ms".to_owned(),
                ))
            }
        }
        serde_json::Value::String(s) => s.trim().parse::<u64>().map_err(|_| {
            AgentError::InvalidJson("invalid string key_point timestamp_ms".to_owned())
        }),
        _ => Err(AgentError::InvalidJson(
            "key_point timestamp_ms must be an integer".to_owned(),
        )),
    }
}

fn normalize_owner(raw: &str) -> Result<SpeakerChannel, AgentError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "you" | "me" | "user" | "local" | "speaker_you" => Ok(SpeakerChannel::You),
        "them" | "client" | "customer" | "remote" | "partner" | "speaker_them" => {
            Ok(SpeakerChannel::Them)
        }
        other if other == "bạn" || other == "ban" => Ok(SpeakerChannel::You),
        other if other == "họ" || other == "ho" => Ok(SpeakerChannel::Them),
        _ => Err(AgentError::InvalidJson(format!(
            "unrecognized action_item owner `{}`",
            raw.trim()
        ))),
    }
}

fn normalize_priority(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "urgent" | "p0" | "p1" | "cao" => "high".to_owned(),
        "low" | "p3" | "thấp" | "thap" => "low".to_owned(),
        _ => "medium".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_summary_json_strips_fences_and_normalizes_variants() {
        let raw = r#"```json
{
  "narrative_overview": "  Summary body. ",
  "key_points": [
    {"timestamp_ms": 20000, "text": "Second"},
    {"timestamp_ms": 5000, "text": "First"}
  ],
  "action_items": [
    {"owner": "You", "description": "Send proposal", "due_date": "", "priority": "HIGH"},
    {"owner": "Client", "description": "Review pricing", "due_date": null, "priority": ""}
  ]
}
```"#;

        let doc = parse_summary_json(raw).expect("parses cleanly");
        assert_eq!(doc.narrative_overview, "Summary body.");
        assert_eq!(doc.key_points.len(), 2);
        assert_eq!(doc.key_points[0].timestamp_ms, 5000);
        assert_eq!(doc.key_points[1].timestamp_ms, 20000);
        assert_eq!(doc.action_items[0].owner, SpeakerChannel::You);
        assert_eq!(doc.action_items[0].due_date, None);
        assert_eq!(doc.action_items[0].priority, "high");
        assert_eq!(doc.action_items[1].owner, SpeakerChannel::Them);
        assert_eq!(doc.action_items[1].priority, "medium");
    }
}
