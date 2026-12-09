//! Shared live coaching, MCP invocation tracking, Ask AI, and summary DTOs.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::audio::SpeakerChannel;

/// Category of an AI coaching or manual response card shown during a live call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CoachingCardKind {
    /// Suggested phrasing or talking point for the user.
    SuggestedReply,
    /// Real-time behavioral or factual coaching alert.
    CoachingWarning,
    /// Recommended follow-up question to ask the remote participant.
    FollowUpQuestion,
    /// Direct answer generated for an explicit Ask AI query.
    ManualAnswer,
}

/// Live coaching or Ask AI output card grounded in transcript and MCP context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CoachingCard {
    /// Unique identifier for the card.
    pub id: String,
    /// Classification of the coaching card.
    pub kind: CoachingCardKind,
    /// Short headline displayed on the card.
    pub title: String,
    /// Full body content of the guidance or answer.
    pub content: String,
    /// Identifiers of MCP invocations whose outputs informed this card.
    pub source_mcp_invocation_ids: Vec<String>,
    /// Creation timestamp relative to session start in milliseconds.
    pub created_at_ms: u64,
    /// Transcript segment identifier that triggered this card, if applicable.
    pub triggered_by_segment_id: Option<u64>,
}

/// Identifies which workflow initiated an MCP tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum McpInvocationOrigin {
    /// Triggered automatically by the background live intent router.
    AutoLive,
    /// Triggered by a user-initiated Ask AI turn.
    AskAi,
    /// Triggered manually during pre-call preparation.
    PreCall,
}

/// Execution lifecycle status of an MCP tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum McpInvocationStatus {
    /// Proposed to the user and awaiting approval.
    Proposed,
    /// Automatically executing without user prompt (read-only policy).
    AutoRunning,
    /// Approved by the user and currently executing.
    ApprovedRunning,
    /// Finished successfully.
    Completed,
    /// Declined by the user.
    Rejected,
    /// Failed due to transport, timeout, or tool execution error.
    Failed,
}

/// Proposal for a guarded MCP tool invocation awaiting one-tap user confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpToolProposal {
    /// Unique identifier for the proposal.
    pub id: String,
    /// Workflow origin that requested the tool call.
    pub origin: McpInvocationOrigin,
    /// Parent Ask AI turn identifier when this proposal pauses an Ask AI request.
    pub parent_ask_id: Option<String>,
    /// Target MCP server identifier.
    pub server_id: String,
    /// Tool name on the target MCP server.
    pub tool_name: String,
    /// JSON-serialized arguments for the tool invocation.
    pub arguments_json: String,
    /// Human-readable rationale for why the tool call is needed.
    pub reason: String,
    /// Creation timestamp relative to session start in milliseconds.
    pub created_at_ms: u64,
}

/// Persistent audit record for an MCP tool invocation and its summarized result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct McpInvocationRecord {
    /// Unique identifier for the invocation record.
    pub id: String,
    /// Workflow origin that requested the tool call.
    pub origin: McpInvocationOrigin,
    /// Parent Ask AI turn identifier when invoked from Ask AI.
    pub parent_ask_id: Option<String>,
    /// Target MCP server identifier.
    pub server_id: String,
    /// Tool name on the target MCP server.
    pub tool_name: String,
    /// JSON-serialized arguments passed to the tool.
    pub arguments_json: String,
    /// Final or current execution status.
    pub status: McpInvocationStatus,
    /// Condensed summary stored in live context memory, if available.
    pub result_summary: Option<String>,
    /// Raw JSON response payload returned by the MCP tool, if available.
    pub raw_result_json: Option<String>,
    /// Execution duration in milliseconds.
    pub duration_ms: u64,
    /// Creation timestamp relative to session start in milliseconds.
    pub created_at_ms: u64,
}

/// Execution state of an interactive Ask AI turn that may pause for MCP tool approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AskAiTurnState {
    /// LLM response is actively streaming.
    Streaming,
    /// Turn is paused pending user decision on an MCP tool proposal.
    AwaitingToolApproval {
        /// Identifier of the paused Ask AI turn.
        ask_id: String,
        /// Identifier of the pending [`McpToolProposal`].
        pending_proposal_id: String,
    },
    /// Turn completed and produced a final answer.
    Completed,
    /// Turn terminated with an error.
    Failed,
}

/// Highlighted discussion point in the post-call summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct KeyPointItem {
    /// Approximate transcript timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Concise summary of the key point.
    pub text: String,
}

/// Follow-up action item extracted from a meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ActionItem {
    /// Conversation side responsible for the action item.
    pub owner: SpeakerChannel,
    /// Description of the action to be completed.
    pub description: String,
    /// Optional target due date string (for example ISO-8601 `YYYY-MM-DD`).
    pub due_date: Option<String>,
    /// Priority label such as `"high"`, `"medium"`, or `"low"`.
    pub priority: String,
}

/// Standardized three-part post-call meeting summary document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SummaryDocument {
    /// Part 1: Narrative overview of the meeting.
    pub narrative_overview: String,
    /// Part 2: Timestamped key discussion points.
    pub key_points: Vec<KeyPointItem>,
    /// Part 3: Structured action items with ownership and priority.
    pub action_items: Vec<ActionItem>,
}
