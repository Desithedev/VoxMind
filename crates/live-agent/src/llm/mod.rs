//! Hybrid LLM HTTP client supporting OpenAI-compatible endpoints and native Anthropic Messages
//! over both non-streaming JSON and fragmented TCP Server-Sent Events (SSE).
//!
//! Organized using the Strategy + Facade pattern:
//! - [`types`]: [`LlmProfile`], [`ChatMessage`], [`ToolDefinition`], [`LlmCompletionRequest`], and [`LlmClientConfig`].
//! - [`adapter`]: [`LlmProtocolAdapter`] trait and [`adapter_for_provider`] factory.
//! - [`openai`] & [`anthropic`]: concrete wire-protocol adapters.
//! - [`client`]: [`HybridLlmClient`] HTTP/SSE facade.

pub mod adapter;
pub mod anthropic;
pub mod client;
mod json_utils;
pub mod openai;
mod sse;
pub mod types;

#[cfg(test)]
mod tests;

#[doc(inline)]
pub use self::adapter::{adapter_for_provider, LlmProtocolAdapter, StreamAction};
#[doc(inline)]
pub use self::anthropic::AnthropicNativeAdapter;
#[doc(inline)]
pub use self::client::HybridLlmClient;
#[doc(inline)]
pub use self::json_utils::{strip_json_code_fence, validate_base_url};
#[doc(inline)]
pub use self::openai::OpenAiCompatibleAdapter;
#[doc(inline)]
pub use self::types::{
    ChatMessage, ChatRole, LlmClientConfig, LlmCompletionRequest, LlmProfile, LlmProviderKind,
    LlmToolResponse, ToolCallRequest, ToolDefinition,
};
