//! Live session memory combining pre-call brief, rolling summary, 3-minute sliding transcript
//! window, and LRU-bounded [`McpContextStore`] for grounded coaching and Ask AI prompts.

use std::collections::VecDeque;
use std::fmt::Write as _;

use core_types::{
    McpInvocationOrigin, McpInvocationRecord, McpInvocationStatus, SpeakerChannel, TranscriptEvent,
};
use serde::{Deserialize, Serialize};

/// Default per-entry character cap in [`McpContextStore`] (~300 tokens).
pub const DEFAULT_MCP_ENTRY_MAX_CHARS: usize = 1_200;

/// Default total character budget across all entries in [`McpContextStore`] (~1,500 tokens).
pub const DEFAULT_MCP_TOTAL_MAX_CHARS: usize = 6_000;

/// Default sliding transcript window retained in [`LiveContextWindow`] (3 minutes = `180_000`ms).
pub const DEFAULT_TRANSCRIPT_WINDOW_MS: u64 = 180_000;

/// Default number of finalized transcript segments between rolling summary compactions (`10`).
pub const DEFAULT_ROLLING_SUMMARY_INTERVAL: usize = 10;

/// Maximum character length retained for the deterministic rolling summary buffer.
const MAX_ROLLING_SUMMARY_CHARS: usize = 2_000;

/// Compact MCP invocation summary stored in [`McpContextStore`] for live prompt grounding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpContextEntry {
    /// Unique identifier matching [`McpInvocationRecord::id`].
    pub invocation_id: String,
    /// Workflow origin (`AutoLive`, `AskAi`, or `PreCall`).
    pub origin: McpInvocationOrigin,
    /// MCP server identifier that produced this result.
    pub server_id: String,
    /// Tool name that produced this result.
    pub tool_name: String,
    /// Concise summary truncated to the configured per-entry character cap.
    pub summary: String,
    /// Creation timestamp relative to session start in milliseconds.
    pub created_at_ms: u64,
}

/// LRU-evicting in-memory store bounding live MCP tool results injected into prompts.
///
/// Entries are ordered from least-recently-used (front) to most-recently-used (back).
/// Each entry's [`McpContextEntry::summary`] is truncated UTF-8-safely to
/// [`Self::max_entry_chars`], and oldest least-recently-used entries are evicted whenever
/// [`Self::total_chars`] would exceed [`Self::max_total_chars`].
#[derive(Debug, Clone)]
pub struct McpContextStore {
    max_entry_chars: usize,
    max_total_chars: usize,
    entries: VecDeque<McpContextEntry>,
    total_chars: usize,
}

impl Default for McpContextStore {
    fn default() -> Self {
        Self::new(DEFAULT_MCP_ENTRY_MAX_CHARS, DEFAULT_MCP_TOTAL_MAX_CHARS)
    }
}

impl McpContextStore {
    /// Creates an [`McpContextStore`] with explicit per-entry and total character limits.
    #[must_use]
    pub fn new(max_entry_chars: usize, max_total_chars: usize) -> Self {
        Self {
            max_entry_chars,
            max_total_chars,
            entries: VecDeque::new(),
            total_chars: 0,
        }
    }

    /// Maximum character count allowed for a single entry summary.
    #[must_use]
    pub const fn max_entry_chars(&self) -> usize {
        self.max_entry_chars
    }

    /// Maximum total character count allowed across all active entries.
    #[must_use]
    pub const fn max_total_chars(&self) -> usize {
        self.max_total_chars
    }

    /// Current total summary character count across all stored entries.
    #[must_use]
    pub const fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Number of currently active entries in the store.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the store contains no MCP context entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes all stored entries and resets the character count to zero.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_chars = 0;
    }

    /// Read-only view of stored entries ordered from least-recently-used to most-recently-used.
    #[must_use]
    pub fn entries(&self) -> &VecDeque<McpContextEntry> {
        &self.entries
    }

    /// Returns active [`McpContextEntry::invocation_id`] values ordered from LRU to MRU.
    #[must_use]
    pub fn active_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|e| e.invocation_id.clone())
            .collect()
    }

    /// Marks `invocation_id` as most-recently-used if present, returning `true` when found.
    pub fn touch(&mut self, invocation_id: &str) -> bool {
        let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.invocation_id == invocation_id)
        else {
            return false;
        };
        if let Some(entry) = self.entries.remove(pos) {
            self.entries.push_back(entry);
            return true;
        }
        false
    }

    /// Looks up `invocation_id` and marks it as most-recently-used if present.
    pub fn get(&mut self, invocation_id: &str) -> Option<&McpContextEntry> {
        if !self.touch(invocation_id) {
            return None;
        }
        self.entries.back()
    }

    /// Inserts or updates an [`McpContextEntry`], truncating its summary to the per-entry cap
    /// and evicting least-recently-used entries until the total budget is satisfied.
    ///
    /// Returns the `invocation_id` values evicted to stay within [`Self::max_total_chars`].
    pub fn insert(&mut self, mut entry: McpContextEntry) -> Vec<String> {
        if self.max_total_chars == 0 || self.max_entry_chars == 0 {
            return Vec::new();
        }

        // Remove any prior copy of this invocation_id before reinserting as MRU.
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.invocation_id == entry.invocation_id)
        {
            if let Some(old) = self.entries.remove(pos) {
                self.total_chars = self.total_chars.saturating_sub(old.summary.chars().count());
            }
        }

        let effective_cap = self.max_entry_chars.min(self.max_total_chars);
        entry.summary = truncate_chars(&entry.summary, effective_cap);
        let new_chars = entry.summary.chars().count();

        let mut evicted = Vec::new();
        while self.total_chars.saturating_add(new_chars) > self.max_total_chars {
            let Some(oldest) = self.entries.pop_front() else {
                break;
            };
            self.total_chars = self
                .total_chars
                .saturating_sub(oldest.summary.chars().count());
            evicted.push(oldest.invocation_id);
        }

        self.total_chars = self.total_chars.saturating_add(new_chars);
        self.entries.push_back(entry);
        evicted
    }

    /// Inserts a completed [`McpInvocationRecord`] into the store, returning any evicted IDs.
    ///
    /// Non-completed records and records with empty result text are ignored.
    pub fn insert_record(&mut self, record: &McpInvocationRecord) -> Vec<String> {
        if record.status != McpInvocationStatus::Completed {
            return Vec::new();
        }
        let summary = record
            .result_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                record
                    .raw_result_json
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let Some(summary) = summary else {
            return Vec::new();
        };

        self.insert(McpContextEntry {
            invocation_id: record.id.clone(),
            origin: record.origin,
            server_id: record.server_id.clone(),
            tool_name: record.tool_name.clone(),
            summary: summary.to_owned(),
            created_at_ms: record.created_at_ms,
        })
    }

    /// Renders active MCP context entries into prompt lines tagged with `[mcp:<id>]`.
    #[must_use]
    pub fn format_for_prompt(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out =
            String::with_capacity(self.total_chars.saturating_add(self.entries.len() * 64));
        for entry in &self.entries {
            let _ = writeln!(
                out,
                "- [mcp:{}] ({}::{}): {}",
                entry.invocation_id, entry.server_id, entry.tool_name, entry.summary
            );
        }
        out
    }
}

/// Stateful live prompt context window aggregating:
/// 1. Pre-call brief
/// 2. Rolling summary (compacted every 10 finalized segments)
/// 3. 3-minute sliding finalized transcript window
/// 4. LRU-bounded [`McpContextStore`]
#[derive(Debug, Clone)]
pub struct LiveContextWindow {
    pre_call_brief: String,
    rolling_summary: String,
    transcript_window_ms: u64,
    rolling_summary_interval: usize,
    sliding_segments: VecDeque<TranscriptEvent>,
    total_final_segments: usize,
    segments_since_compaction: usize,
    latest_ts_ms: u64,
    last_segment_id: Option<u64>,
    mcp_store: McpContextStore,
}

impl Default for LiveContextWindow {
    fn default() -> Self {
        Self::new("")
    }
}

impl LiveContextWindow {
    /// Creates a [`LiveContextWindow`] with default window sizes and the given pre-call brief.
    #[must_use]
    pub fn new(pre_call_brief: impl Into<String>) -> Self {
        Self::with_limits(
            pre_call_brief,
            DEFAULT_TRANSCRIPT_WINDOW_MS,
            DEFAULT_ROLLING_SUMMARY_INTERVAL,
            McpContextStore::default(),
        )
    }

    /// Creates a [`LiveContextWindow`] with custom transcript window, rolling interval, and MCP store.
    #[must_use]
    pub fn with_limits(
        pre_call_brief: impl Into<String>,
        transcript_window_ms: u64,
        rolling_summary_interval: usize,
        mcp_store: McpContextStore,
    ) -> Self {
        Self {
            pre_call_brief: pre_call_brief.into().trim().to_owned(),
            rolling_summary: String::new(),
            transcript_window_ms,
            rolling_summary_interval,
            sliding_segments: VecDeque::new(),
            total_final_segments: 0,
            segments_since_compaction: 0,
            latest_ts_ms: 0,
            last_segment_id: None,
            mcp_store,
        }
    }

    /// Replaces the pre-call brief text.
    pub fn set_pre_call_brief(&mut self, brief: impl Into<String>) {
        self.pre_call_brief = brief.into().trim().to_owned();
    }

    /// Returns the current pre-call brief.
    #[must_use]
    pub fn pre_call_brief(&self) -> &str {
        &self.pre_call_brief
    }

    /// Replaces the rolling summary text (bounded to the rolling summary budget).
    pub fn set_rolling_summary(&mut self, summary: impl Into<String>) {
        self.rolling_summary = truncate_chars(&summary.into(), MAX_ROLLING_SUMMARY_CHARS);
    }

    /// Returns the current rolling summary text.
    #[must_use]
    pub fn rolling_summary(&self) -> &str {
        &self.rolling_summary
    }

    /// Returns the most recently ingested finalized `segment_id`, if any.
    #[must_use]
    pub const fn latest_segment_id(&self) -> Option<u64> {
        self.last_segment_id
    }

    /// Returns the finalized segments currently inside the sliding window.
    #[must_use]
    pub fn recent_segments(&self) -> &VecDeque<TranscriptEvent> {
        &self.sliding_segments
    }

    /// Read-only access to the underlying [`McpContextStore`].
    #[must_use]
    pub const fn mcp_store(&self) -> &McpContextStore {
        &self.mcp_store
    }

    /// Mutable access to the underlying [`McpContextStore`].
    pub fn mcp_store_mut(&mut self) -> &mut McpContextStore {
        &mut self.mcp_store
    }

    /// Appends a finalized [`TranscriptEvent`], evicts segments older than the 3-minute window,
    /// and compacts older highlights into the rolling summary every `rolling_summary_interval`
    /// finalized segments.
    ///
    /// Returns `true` if a rolling-summary compaction checkpoint fired on this segment.
    pub fn push_final_segment(&mut self, segment: TranscriptEvent) -> bool {
        if !segment.is_final || segment.text.trim().is_empty() {
            return false;
        }

        let ts = segment.end_ms.max(segment.start_ms);
        self.latest_ts_ms = self.latest_ts_ms.max(ts);
        self.last_segment_id = Some(segment.segment_id);
        self.total_final_segments = self.total_final_segments.saturating_add(1);
        self.segments_since_compaction = self.segments_since_compaction.saturating_add(1);
        self.sliding_segments.push_back(segment);

        // Evict segments outside the sliding transcript window, preserving highlights in rolling_summary.
        let cutoff = self.latest_ts_ms.saturating_sub(self.transcript_window_ms);
        let mut evicted_lines = Vec::new();
        while let Some(front) = self.sliding_segments.front() {
            if front.end_ms.max(front.start_ms) < cutoff {
                if let Some(old) = self.sliding_segments.pop_front() {
                    evicted_lines.push(format_segment_line(&old));
                }
            } else {
                break;
            }
        }
        if !evicted_lines.is_empty() {
            self.append_rolling_lines(&evicted_lines);
        }

        let should_compact = self.rolling_summary_interval > 0
            && self.segments_since_compaction >= self.rolling_summary_interval;
        if should_compact {
            self.segments_since_compaction = 0;
            let digest_lines: Vec<String> = self
                .sliding_segments
                .iter()
                .take(self.rolling_summary_interval)
                .map(format_segment_line)
                .collect();
            if !digest_lines.is_empty() {
                self.append_rolling_lines(&digest_lines);
            }
        }
        should_compact
    }

    /// Inserts a completed [`McpInvocationRecord`] into the embedded [`McpContextStore`],
    /// returning any evicted invocation IDs.
    pub fn add_mcp_result(&mut self, record: &McpInvocationRecord) -> Vec<String> {
        self.mcp_store.insert_record(record)
    }

    /// Inserts an explicit [`McpContextEntry`] into the embedded [`McpContextStore`],
    /// returning any evicted invocation IDs.
    pub fn add_mcp_entry(&mut self, entry: McpContextEntry) -> Vec<String> {
        self.mcp_store.insert(entry)
    }

    /// Touches an active MCP invocation ID so it stays warm in the LRU cache.
    pub fn touch_mcp(&mut self, invocation_id: &str) -> bool {
        self.mcp_store.touch(invocation_id)
    }

    /// Returns the IDs of all MCP invocations currently retained in [`McpContextStore`].
    #[must_use]
    pub fn active_mcp_ids(&self) -> Vec<String> {
        self.mcp_store.active_ids()
    }

    /// Formats all 4 live context layers (pre-call brief, rolling summary, 3-minute transcript,
    /// and `[mcp:<id>]` active MCP context) into a single prompt block.
    #[must_use]
    pub fn format_prompt_context(&self) -> String {
        let mut out = String::with_capacity(2048);

        if !self.pre_call_brief.is_empty() {
            out.push_str("## Pre-Call Brief\n");
            out.push_str(&self.pre_call_brief);
            out.push_str("\n\n");
        }

        if !self.rolling_summary.is_empty() {
            out.push_str("## Rolling Summary\n");
            out.push_str(&self.rolling_summary);
            out.push_str("\n\n");
        }

        if !self.sliding_segments.is_empty() {
            out.push_str("## Recent Transcript\n");
            for seg in &self.sliding_segments {
                let _ = writeln!(out, "{}", format_segment_line(seg));
            }
            out.push('\n');
        }

        if !self.mcp_store.is_empty() {
            out.push_str("## Active MCP Context\n");
            out.push_str(&self.mcp_store.format_for_prompt());
        }

        out.trim().to_owned()
    }

    fn append_rolling_lines(&mut self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let mut combined = String::with_capacity(self.rolling_summary.len() + 512);
        if !self.rolling_summary.is_empty() {
            combined.push_str(&self.rolling_summary);
            combined.push('\n');
        }
        for line in lines {
            combined.push_str(line);
            combined.push('\n');
        }
        // Keep the newest tail within the rolling summary character budget.
        let trimmed = combined.trim();
        let total_chars = trimmed.chars().count();
        if total_chars <= MAX_ROLLING_SUMMARY_CHARS {
            self.rolling_summary = trimmed.to_owned();
        } else {
            let skip = total_chars - MAX_ROLLING_SUMMARY_CHARS;
            self.rolling_summary = trimmed.chars().skip(skip).collect();
        }
    }
}

/// Truncates `text` to at most `max_chars` Unicode scalar values without splitting UTF-8 characters.
#[must_use]
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 3 {
        return trimmed.chars().take(max_chars).collect();
    }
    let mut out: String = trimmed.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn format_segment_line(seg: &TranscriptEvent) -> String {
    let speaker = match seg.channel {
        SpeakerChannel::You => "You",
        SpeakerChannel::Them => "Them",
    };
    let total_secs = seg.start_ms / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("[{mins:02}:{secs:02}] {speaker}: {}", seg.text.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_respects_multibyte_vietnamese_boundaries() {
        let s = "Tiếng Việt có dấu rất dài";
        let truncated = truncate_chars(s, 10);
        assert!(truncated.chars().count() <= 10);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn rolling_summary_compacts_at_tenth_segment_and_evicts_old_window() {
        let mut window = LiveContextWindow::new("Brief");
        for i in 1..=10_u64 {
            let compacted = window.push_final_segment(TranscriptEvent {
                session_id: "s".to_owned(),
                segment_id: i,
                channel: SpeakerChannel::Them,
                text: format!("Segment {i}"),
                is_final: true,
                start_ms: i * 1_000,
                end_ms: i * 1_000 + 500,
                language: "vi".to_owned(),
                engine: "mock".to_owned(),
            });
            assert_eq!(compacted, i == 10);
        }
        assert!(!window.rolling_summary().is_empty());

        // Jump ahead 5 minutes -> old segments outside 3-minute window are evicted.
        window.push_final_segment(TranscriptEvent {
            session_id: "s".to_owned(),
            segment_id: 11,
            channel: SpeakerChannel::You,
            text: "Latest turn".to_owned(),
            is_final: true,
            start_ms: 300_000,
            end_ms: 305_000,
            language: "vi".to_owned(),
            engine: "mock".to_owned(),
        });
        assert_eq!(window.recent_segments().len(), 1);
        assert_eq!(window.recent_segments()[0].segment_id, 11);
    }
}
