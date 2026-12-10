//! LRU-evicting in-memory store bounding live MCP tool results injected into prompts.

use std::collections::VecDeque;
use std::fmt::Write as _;

use core_types::{McpInvocationOrigin, McpInvocationRecord, McpInvocationStatus};
use serde::{Deserialize, Serialize};

/// Default per-entry character cap in [`McpContextStore`] (~300 tokens).
pub const DEFAULT_MCP_ENTRY_MAX_CHARS: usize = 1_200;

/// Default total character budget across all entries in [`McpContextStore`] (~1,500 tokens).
pub const DEFAULT_MCP_TOTAL_MAX_CHARS: usize = 6_000;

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
}
