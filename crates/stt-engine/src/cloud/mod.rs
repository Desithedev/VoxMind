//! Cloud WebSocket streaming speech-to-text provider with dual-channel speaker isolation
//! (Deepgram Nova, Speechmatics, and OpenAI Realtime Transcription dialects).
//!
//! Organized using the Strategy + Facade pattern:
//! - [`config`]: PCM16 encoding, URL validation, [`CloudSttConfig`], [`CloudConnectionHealth`], and TLS builder.
//! - [`dialect`]: [`CloudSttDialect`] trait, shared parser state, and [`dialect_for_kind`] factory.
//! - [`deepgram`], [`speechmatics`], [`openai_realtime`]: concrete provider dialect implementations.
//! - [`provider`]: [`CloudWsSttProvider`] dual-channel streaming and reconnect orchestrator.

pub mod config;
pub mod deepgram;
pub mod dialect;
mod health;
pub mod openai_realtime;
pub mod provider;
pub mod speechmatics;
mod worker;

#[doc(inline)]
pub use config::{f32_to_pcm16_le, validate_cloud_ws_url, CloudConnectionHealth, CloudSttConfig};
#[doc(inline)]
pub use deepgram::DeepgramNovaDialect;
#[doc(inline)]
pub use dialect::{dialect_for_kind, CloudSttDialect, DialectParseState};
#[doc(inline)]
pub use openai_realtime::OpenAiRealtimeDialect;
#[doc(inline)]
pub use provider::CloudWsSttProvider;
#[doc(inline)]
pub use speechmatics::SpeechmaticsDialect;
