//! Typed Tauri events emitted via `tauri-specta` and testable sink abstraction.

use core_types::{
    AskAiTurnState, AudioMeterReading, CoachingCard, McpInvocationRecord, McpToolProposal,
    MeetingMetrics, SessionState, SttMode, TranscriptEvent,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Wry};
use tauri_specta::Event;

/// Live RMS/peak level meter event for the `You` or `Them` audio channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, Event)]
pub struct AudioMeterEvent {
    /// Instantaneous RMS and peak reading.
    pub reading: AudioMeterReading,
}

/// Live partial or finalized transcript segment emitted during a recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct TranscriptStreamEvent {
    /// Transcript hypothesis or finalized segment.
    pub segment: TranscriptEvent,
}

/// Periodic deterministic conversation metrics update.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, Event)]
pub struct MetricsEvent {
    /// Current session metrics snapshot.
    pub metrics: MeetingMetrics,
}

/// Live coaching or Ask AI response card emitted to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct CoachingCardEvent {
    /// Coaching or Ask AI card payload.
    pub card: CoachingCard,
}

/// Execution progress event for an interactive Ask AI turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct AskAiTurnStateEvent {
    /// Associated meeting identifier, if active.
    pub meeting_id: String,
    /// Ask AI turn identifier.
    pub ask_id: String,
    /// Current Ask AI turn state.
    pub state: AskAiTurnState,
}

/// Guarded MCP tool invocation proposal awaiting one-tap user decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct McpProposalEvent {
    /// Tool proposal details.
    pub proposal: McpToolProposal,
}

/// Completed, rejected, or failed MCP tool invocation update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct McpResultEvent {
    /// Persisted MCP invocation record.
    pub record: McpInvocationRecord,
}

/// Session lifecycle state transition notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct SessionStateEvent {
    /// New session state.
    pub state: SessionState,
    /// Active meeting identifier associated with this transition, if any.
    pub meeting_id: Option<String>,
    /// Active transcription mode (`local` or `cloud_ws`), updated live on failover.
    pub stt_mode: SttMode,
    /// Optional fallback or non-fatal notice.
    pub fallback_notice: Option<String>,
    /// Optional error message when `state == Error`.
    pub error_message: Option<String>,
}

/// Progress update while downloading a local STT model artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct ModelDownloadProgressEvent {
    /// Target model identifier from the manifest.
    pub model_id: String,
    /// File currently being downloaded.
    pub file_name: String,
    /// 1-based index of the current file within the model package.
    pub file_index: u32,
    /// Total number of files in the model package.
    pub file_count: u32,
    /// Bytes received so far for this file.
    pub downloaded_bytes: u64,
    /// Total file size in bytes if known from `Content-Length`.
    pub total_bytes: Option<u64>,
    /// Cumulative bytes downloaded across all files of this model so far.
    pub overall_downloaded_bytes: u64,
    /// Cumulative expected bytes across the model package if known.
    pub overall_total_bytes: Option<u64>,
    /// Whether the entire model download finished successfully.
    pub completed: bool,
    /// Error message if download or verification failed.
    pub error: Option<String>,
}

/// Unified enum of runtime events dispatched through [`SessionEventSink`].
#[derive(Debug, Clone, PartialEq)]
pub enum SessionRuntimeEvent {
    /// Audio meter update.
    AudioMeter(AudioMeterEvent),
    /// Live transcript segment update.
    Transcript(TranscriptStreamEvent),
    /// Conversation metrics update.
    Metrics(MetricsEvent),
    /// Coaching or Ask AI card update.
    CoachingCard(CoachingCardEvent),
    /// Ask AI turn state change.
    AskAiTurnState(AskAiTurnStateEvent),
    /// Pending MCP tool approval proposal.
    McpProposal(McpProposalEvent),
    /// Completed or rejected MCP invocation result.
    McpResult(McpResultEvent),
    /// Session state machine transition.
    SessionState(SessionStateEvent),
    /// Local STT model download progress.
    ModelDownloadProgress(ModelDownloadProgressEvent),
}

/// Abstraction over event emission so [`crate::SessionManager`] runs identically in Tauri and tests.
pub trait SessionEventSink: Send + Sync {
    /// Emits a typed [`SessionRuntimeEvent`] to listeners.
    fn emit(&self, event: SessionRuntimeEvent);
}

/// Production [`SessionEventSink`] forwarding typed events to a Tauri [`AppHandle`].
#[derive(Clone)]
pub struct TauriEventSink {
    app_handle: AppHandle<Wry>,
}

impl std::fmt::Debug for TauriEventSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TauriEventSink").finish_non_exhaustive()
    }
}

impl TauriEventSink {
    /// Wraps a Tauri [`AppHandle`] for typed event emission.
    #[must_use]
    pub fn new(app_handle: AppHandle<Wry>) -> Self {
        Self { app_handle }
    }
}

impl SessionEventSink for TauriEventSink {
    fn emit(&self, event: SessionRuntimeEvent) {
        let res = match event {
            SessionRuntimeEvent::AudioMeter(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::Transcript(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::Metrics(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::CoachingCard(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::AskAiTurnState(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::McpProposal(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::McpResult(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::SessionState(ev) => ev.emit(&self.app_handle),
            SessionRuntimeEvent::ModelDownloadProgress(ev) => ev.emit(&self.app_handle),
        };
        if let Err(err) = res {
            eprintln!("failed to emit Tauri event: {err}");
        }
    }
}
