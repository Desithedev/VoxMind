//! Four-layer live prompt context window (brief, rolling summary, sliding transcript, MCP store).

use std::collections::VecDeque;
use std::fmt::Write as _;

use core_types::{McpInvocationRecord, SpeakerChannel, TranscriptEvent};

use super::mcp_store::{truncate_chars, McpContextEntry, McpContextStore};

/// Default sliding transcript window retained in [`LiveContextWindow`] (3 minutes = `180_000`ms).
pub const DEFAULT_TRANSCRIPT_WINDOW_MS: u64 = 180_000;

/// Default number of finalized transcript segments between rolling summary compactions (`10`).
pub const DEFAULT_ROLLING_SUMMARY_INTERVAL: usize = 10;

/// Maximum character length retained for the deterministic rolling summary buffer.
const MAX_ROLLING_SUMMARY_CHARS: usize = 2_000;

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
