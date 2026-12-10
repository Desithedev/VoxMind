//! Anti-spam guardrails for background MCP triggers: canonical JSON key-order normalization,
//! 10-minute `(tool_name, canonical_args)` deduplication, and 30-second per-tool cooldowns.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default deduplication window in milliseconds for identical `(tool_name, canonical_args)` calls (`10` minutes).
pub const DEFAULT_DEDUPE_WINDOW_MS: u64 = 600_000;

/// Default minimum cooldown in milliseconds between automatic calls to the same `tool_name` (`30` seconds).
pub const DEFAULT_TOOL_COOLDOWN_MS: u64 = 30_000;

/// Produces a deterministic, compact canonical JSON string with object keys sorted lexicographically
/// at every nesting depth.
///
/// Key ordering is computed explicitly rather than depending on `serde_json`'s `preserve_order`
/// feature, ensuring `{"b":2,"a":1}` and `{"a":1,"b":2}` always canonicalize identically.
#[must_use]
pub fn canonicalize_json(value: &Value) -> String {
    let mut out = String::with_capacity(128);
    write_canonical_value(value, &mut out);
    out
}

fn write_canonical_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            if let Ok(encoded) = serde_json::to_string(s) {
                out.push_str(&encoded);
            } else {
                out.push_str("\"\"");
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(ka, _)| *ka);
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(key) {
                    out.push_str(&encoded_key);
                } else {
                    out.push_str("\"\"");
                }
                out.push(':');
                write_canonical_value(val, out);
            }
            out.push('}');
        }
    }
}

/// Window configuration for [`McpGuardrails`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpGuardrailConfig {
    /// Window (in milliseconds) during which duplicate `(tool_name, canonical_args)` calls are blocked.
    pub dedupe_window_ms: u64,
    /// Minimum cooldown (in milliseconds) between automatic invocations of the same `tool_name`.
    pub tool_cooldown_ms: u64,
}

impl Default for McpGuardrailConfig {
    fn default() -> Self {
        Self {
            dedupe_window_ms: DEFAULT_DEDUPE_WINDOW_MS,
            tool_cooldown_ms: DEFAULT_TOOL_COOLDOWN_MS,
        }
    }
}

/// Result of checking a proposed background MCP invocation against [`McpGuardrails`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardrailDecision {
    /// Call is permitted and has been recorded against both dedupe and cooldown windows.
    Allowed {
        /// Canonicalized JSON string for the tool arguments.
        canonical_args: String,
    },
    /// Call was blocked because `(tool_name, canonical_args)` ran within `dedupe_window_ms`.
    Deduplicated {
        /// Remaining milliseconds until the dedupe entry expires.
        retry_after_ms: u64,
    },
    /// Call was blocked because `tool_name` ran automatically within `tool_cooldown_ms`.
    CooldownActive {
        /// Remaining milliseconds until the per-tool cooldown expires.
        retry_after_ms: u64,
    },
}

/// Session-scoped anti-spam guardrails enforcing deduplication and per-tool cooldowns
/// for automatic background MCP triggers.
#[derive(Debug, Clone)]
pub struct McpGuardrails {
    config: McpGuardrailConfig,
    dedupe_history: HashMap<(String, String), u64>,
    tool_last_auto_ms: HashMap<String, u64>,
}

impl Default for McpGuardrails {
    fn default() -> Self {
        Self::new(McpGuardrailConfig::default())
    }
}

impl McpGuardrails {
    /// Creates a new [`McpGuardrails`] instance with the specified timing windows.
    #[must_use]
    pub fn new(config: McpGuardrailConfig) -> Self {
        Self {
            config,
            dedupe_history: HashMap::new(),
            tool_last_auto_ms: HashMap::new(),
        }
    }

    /// Returns the active [`McpGuardrailConfig`].
    #[must_use]
    pub const fn config(&self) -> McpGuardrailConfig {
        self.config
    }

    /// Evaluates whether an automatic background call to `(tool_name, arguments)` at `now_ms`
    /// is allowed; if allowed, records the invocation immediately.
    pub fn check_and_record(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> GuardrailDecision {
        let canonical_args = canonicalize_json(arguments);
        let dedupe_key = (tool_name.to_owned(), canonical_args.clone());

        if let Some(&last_ms) = self.dedupe_history.get(&dedupe_key) {
            let elapsed = now_ms.saturating_sub(last_ms);
            if elapsed < self.config.dedupe_window_ms {
                return GuardrailDecision::Deduplicated {
                    retry_after_ms: self.config.dedupe_window_ms.saturating_sub(elapsed),
                };
            }
        }

        if let Some(&last_tool_ms) = self.tool_last_auto_ms.get(tool_name) {
            let elapsed = now_ms.saturating_sub(last_tool_ms);
            if elapsed < self.config.tool_cooldown_ms {
                return GuardrailDecision::CooldownActive {
                    retry_after_ms: self.config.tool_cooldown_ms.saturating_sub(elapsed),
                };
            }
        }

        self.dedupe_history.insert(dedupe_key, now_ms);
        self.tool_last_auto_ms.insert(tool_name.to_owned(), now_ms);

        GuardrailDecision::Allowed { canonical_args }
    }

    /// Records a user-initiated manual execution (for example pre-call, Ask AI, or manual
    /// approval), refreshing the deduplication window so background auto-triggers do not
    /// immediately repeat the exact same call without imposing a cooldown on manual actions.
    pub fn record_manual_override(&mut self, tool_name: &str, arguments: &Value, now_ms: u64) {
        let canonical_args = canonicalize_json(arguments);
        self.dedupe_history
            .insert((tool_name.to_owned(), canonical_args), now_ms);
    }

    /// Clears all recorded deduplication and cooldown timestamps.
    pub fn reset(&mut self) {
        self.dedupe_history.clear();
        self.tool_last_auto_ms.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manual_override_updates_dedupe_without_blocking_other_args() {
        let mut guardrails = McpGuardrails::default();
        guardrails.record_manual_override("search", &json!({"b": 2, "a": 1}), 1_000);

        assert!(matches!(
            guardrails.check_and_record("search", &json!({"a": 1, "b": 2}), 5_000),
            GuardrailDecision::Deduplicated { .. }
        ));
        assert!(matches!(
            guardrails.check_and_record("search", &json!({"a": 9}), 5_000),
            GuardrailDecision::Allowed { .. }
        ));
    }
}
