//! LLM tool catalog encoding, descriptor lookup, and Ask AI answer finalization helpers.

use std::collections::HashSet;
use std::fmt::Write as _;

use mcp_host::McpToolDescriptor;
use serde_json::Value;

use crate::llm::ToolDefinition;

pub(super) fn collect_ask_ai_sources(
    used_ids: &[String],
    initial_context_ids: &[String],
    content: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in used_ids {
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    for id in initial_context_ids {
        let marker = format!("[mcp:{id}]");
        if content.contains(&marker) && seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    out
}

pub(super) fn finalize_ask_ai_content(
    llm_content: Option<&str>,
    accumulated_summaries: &[String],
    max_steps: usize,
) -> String {
    if let Some(text) = llm_content.map(str::trim).filter(|s| !s.is_empty()) {
        return text.to_owned();
    }
    if accumulated_summaries.is_empty() {
        return format!("Reached the maximum of {max_steps} tool steps without a final answer.");
    }
    let mut out = format!(
        "Reached the maximum of {max_steps} MCP tool steps. Summary of gathered results:\n"
    );
    for item in accumulated_summaries {
        let _ = writeln!(out, "- {item}");
    }
    out.trim().to_owned()
}

fn sanitize_tool_identifier(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "tool".to_owned()
    } else {
        sanitized
    }
}

fn encode_llm_tool_name(server_id: &str, tool_name: &str) -> String {
    let combined = format!(
        "{}__{}",
        sanitize_tool_identifier(server_id),
        sanitize_tool_identifier(tool_name)
    );
    if combined.len() <= 64 {
        combined
    } else {
        combined[..64].to_owned()
    }
}

pub(super) fn build_llm_tool_catalog(
    tools: &[McpToolDescriptor],
) -> (Vec<ToolDefinition>, Vec<(String, McpToolDescriptor)>) {
    let mut defs = Vec::with_capacity(tools.len());
    let mut lookup = Vec::with_capacity(tools.len());

    for tool in tools {
        let llm_name = encode_llm_tool_name(&tool.server_id, &tool.tool_name);
        let schema: Value = serde_json::from_str(&tool.input_schema_json).unwrap_or_else(|_| {
            serde_json::json!({
                "type": "object",
                "properties": {}
            })
        });
        let description = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("MCP tool {}::{}", tool.server_id, tool.tool_name));

        defs.push(ToolDefinition {
            name: llm_name.clone(),
            description,
            input_schema: schema,
        });
        lookup.push((llm_name, tool.clone()));
    }

    (defs, lookup)
}

pub(super) fn resolve_descriptor_for_llm<'a>(
    lookup: &'a [(String, McpToolDescriptor)],
    requested_name: &str,
) -> Option<&'a McpToolDescriptor> {
    if let Some((_, desc)) = lookup.iter().find(|(encoded, _)| encoded == requested_name) {
        return Some(desc);
    }

    if let Some((srv, tool)) = requested_name
        .split_once("::")
        .or_else(|| requested_name.split_once('.'))
    {
        if let Some((_, desc)) = lookup
            .iter()
            .find(|(_, d)| d.server_id == srv && d.tool_name == tool)
        {
            return Some(desc);
        }
    }

    let mut matches = lookup
        .iter()
        .filter(|(_, d)| d.tool_name == requested_name)
        .map(|(_, d)| d);
    let first = matches.next()?;
    if matches.next().is_none() {
        Some(first)
    } else {
        None
    }
}

pub(super) fn normalize_args_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        _ => serde_json::json!({}),
    }
}
