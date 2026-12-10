//! Prompt templates, JSON schema, and transcript/metrics formatters for post-call summarization.

use std::fmt::Write as _;

use core_types::{
    McpInvocationRecord, MeetingMetrics, SpeakerChannel, SummaryDocument, TranscriptEvent,
};

pub(super) const SUMMARY_SYSTEM_PROMPT: &str = "\
You are an expert meeting intelligence analyst. Produce a strictly valid JSON object matching the \
three-part SummaryDocument schema with fields: \
`narrative_overview` (concise paragraph summarizing decisions and context), \
`key_points` (array of `{timestamp_ms, text}` ordered chronologically), and \
`action_items` (array of `{owner, description, due_date, priority}` where `owner` is `\"you\"` or `\"them\"` \
and `priority` is `\"high\"`, `\"medium\"`, or `\"low\"`). \
Do not wrap the response in markdown prose.";

pub(super) const MAP_CHUNK_SYSTEM_PROMPT: &str = "\
You are summarizing one chronological segment window of a longer meeting. Extract a concise \
`narrative_overview` for this window, preserve exact `timestamp_ms` values in `key_points`, and \
capture all `action_items` with `owner` (`\"you\"` or `\"them\"`) and `priority` (`\"high\"`, `\"medium\"`, `\"low\"`). \
Return strictly valid JSON matching the SummaryDocument schema.";

pub(super) const REDUCE_SYSTEM_PROMPT: &str = "\
You are synthesizing sequential chunk summaries from a long meeting into one unified, deduplicated \
three-part SummaryDocument JSON (`narrative_overview`, `key_points`, `action_items`). Preserve accurate \
`timestamp_ms` references, reconcile duplicate tasks, and incorporate verified MCP lookup context.";

pub(super) fn summary_json_schema() -> serde_json::Value {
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

pub(super) fn build_single_pass_prompt(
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

pub(super) fn build_map_chunk_prompt(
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

pub(super) fn build_reduce_prompt(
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
