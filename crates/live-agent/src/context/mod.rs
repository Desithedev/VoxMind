//! Live session memory combining pre-call brief, rolling summary, 3-minute sliding transcript
//! window, and LRU-bounded [`McpContextStore`] for grounded coaching and Ask AI prompts.

mod mcp_store;
mod window;

pub(crate) use self::mcp_store::truncate_chars;
#[doc(inline)]
pub use self::mcp_store::{
    McpContextEntry, McpContextStore, DEFAULT_MCP_ENTRY_MAX_CHARS, DEFAULT_MCP_TOTAL_MAX_CHARS,
};
#[doc(inline)]
pub use self::window::{
    LiveContextWindow, DEFAULT_ROLLING_SUMMARY_INTERVAL, DEFAULT_TRANSCRIPT_WINDOW_MS,
};
