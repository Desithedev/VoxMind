//! Shared meeting session lifecycle state and live metrics types.

use serde::{Deserialize, Serialize};
use specta::Type;

/// Lifecycle state machine for a meeting session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No active or staged meeting session.
    #[default]
    Idle,
    /// Pre-call setup and device checks are ready.
    PreCallReady,
    /// Actively capturing audio and transcribing.
    Recording,
    /// Capture is temporarily paused within an open session.
    Paused,
    /// Flushing buffers and generating post-call summary outputs.
    Finalizing,
    /// Session finalized cleanly and available in history.
    Completed,
    /// Session recovered after an unexpected termination.
    Recovered,
    /// Session encountered a fatal error.
    Error,
}

/// Real-time deterministic conversation metrics computed from dual-channel VAD and transcripts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct MeetingMetrics {
    /// Cumulative active speaking duration for the local user in milliseconds.
    pub you_talk_ms: u64,
    /// Cumulative active speaking duration for remote participants in milliseconds.
    pub them_talk_ms: u64,
    /// Fraction of total speaking time belonging to the local user (`0.0..=1.0`).
    pub you_ratio: f32,
    /// Local user speaking rate in words per minute over the sliding window.
    pub you_wpm: u32,
    /// Remote participant speaking rate in words per minute over the sliding window.
    pub them_wpm: u32,
    /// Count of detected overlapping speech / interruption events.
    pub overlap_count: u32,
    /// Whether a continuous monologue warning is currently active.
    pub monologue_alert_active: bool,
    /// Duration of the current continuous monologue in seconds.
    pub current_monologue_secs: u32,
}
