//! Hybrid LLM HTTP/SSE client and 20-minute Map-Reduce post-call meeting summarizer.

#![warn(missing_docs)]

pub mod error;
pub mod llm;
pub mod summarizer;

#[doc(inline)]
pub use error::{redact_secret, AgentError};
#[doc(inline)]
pub use llm::{
    strip_json_code_fence, validate_base_url, ChatMessage, ChatRole, HybridLlmClient,
    LlmClientConfig, LlmCompletionRequest, LlmProfile, LlmProviderKind,
};
#[doc(inline)]
pub use summarizer::{
    parse_summary_json, PostCallSummarizer, SummarizerConfig, DEFAULT_MAP_WINDOW_MS,
};
