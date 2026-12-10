//! Hybrid LLM HTTP/SSE client, deterministic metrics engine, LRU MCP context store,
//! anti-spam MCP guardrails, stateful live agent orchestrator, and 20-minute Map-Reduce
//! post-call meeting summarizer.

#![warn(missing_docs)]

pub mod context;
pub mod error;
pub mod guardrails;
pub mod llm;
pub mod metrics;
pub mod orchestrator;
pub mod summarizer;

#[doc(inline)]
pub use context::{
    LiveContextWindow, McpContextEntry, McpContextStore, DEFAULT_MCP_ENTRY_MAX_CHARS,
    DEFAULT_MCP_TOTAL_MAX_CHARS, DEFAULT_ROLLING_SUMMARY_INTERVAL, DEFAULT_TRANSCRIPT_WINDOW_MS,
};
#[doc(inline)]
pub use error::{redact_secret, AgentError};
#[doc(inline)]
pub use guardrails::{
    canonicalize_json, GuardrailDecision, McpGuardrailConfig, McpGuardrails,
    DEFAULT_DEDUPE_WINDOW_MS, DEFAULT_TOOL_COOLDOWN_MS,
};
#[doc(inline)]
pub use llm::{
    strip_json_code_fence, validate_base_url, ChatMessage, ChatRole, HybridLlmClient,
    LlmClientConfig, LlmCompletionRequest, LlmProfile, LlmProviderKind, LlmToolResponse,
    ToolCallRequest, ToolDefinition,
};
#[doc(inline)]
pub use metrics::{
    MetricsConfig, MetricsEngine, DEFAULT_MONOLOGUE_RESET_SILENCE_MS,
    DEFAULT_MONOLOGUE_THRESHOLD_SECS, DEFAULT_OVERLAP_THRESHOLD_MS, DEFAULT_WPM_WINDOW_MS,
};
#[doc(inline)]
pub use orchestrator::{
    AskAiTurnOutcome, IngestOutcome, LiveAgentEvent, LiveOrchestrator, LiveOrchestratorConfig,
    ProposalResolution, DEFAULT_BACKGROUND_ROUTER_WINDOW_MS, DEFAULT_COACHING_DEBOUNCE_MS,
    DEFAULT_COACHING_MIN_INTERVAL_MS, DEFAULT_EVENT_CHANNEL_CAPACITY,
    DEFAULT_MAX_AUTO_MCP_CALLS_PER_TRIGGER, HARD_MAX_ASK_AI_TOOL_STEPS,
};
#[doc(inline)]
pub use summarizer::{
    parse_summary_json, PostCallSummarizer, SummarizerConfig, DEFAULT_MAP_WINDOW_MS,
};
