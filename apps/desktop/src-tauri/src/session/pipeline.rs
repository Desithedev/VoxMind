//! Real-time Tokio worker tasks forwarding audio frames, meters, metrics, transcripts, and live agent events.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use audio_capture::CaptureSessionHandle;
use core_types::{AskAiTurnState, SpeakerChannel, TranscriptEvent};
use live_agent::{LiveAgentEvent, LiveOrchestrator};
use storage_export::MeetingRepository;
use stt_engine::TranscriptionProvider;
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;

use crate::events::{
    AskAiTurnStateEvent, AudioMeterEvent, CoachingCardEvent, McpProposalEvent, McpResultEvent,
    MetricsEvent, SessionEventSink, SessionRuntimeEvent, TranscriptStreamEvent,
};

use super::scoping::{
    scope_ask_ai_state, scope_coaching_card, scope_mcp_proposal, scope_mcp_record,
};

const METER_SPEECH_RMS_THRESHOLD: f32 = 0.015;
pub(super) const LIVE_INGEST_CHANNEL_CAPACITY: usize = 64;
pub(super) const LIVE_EVENT_FLUSH_CHANNEL_CAPACITY: usize = 16;

pub(super) fn spawn_audio_forwarder(
    mut audio_rx: tokio::sync::mpsc::Receiver<audio_capture::AudioPipelineFrame>,
    paused: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
    stt_provider: Arc<AsyncMutex<Box<dyn TranscriptionProvider>>>,
    orchestrator: Arc<LiveOrchestrator>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let frame_opt = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                maybe_frame = audio_rx.recv() => maybe_frame,
            };
            let Some(frame) = frame_opt else {
                break;
            };
            if paused.load(Ordering::Acquire) {
                continue;
            }

            let you_active = frame_rms(&frame.you_16khz) >= METER_SPEECH_RMS_THRESHOLD;
            let them_active = frame_rms(&frame.them_16khz) >= METER_SPEECH_RMS_THRESHOLD;
            let _ = orchestrator.record_vad_frame(frame.timestamp_ms, 10, you_active, them_active);

            {
                let provider = stt_provider.lock().await;
                if let Err(err) = provider
                    .push_audio(SpeakerChannel::You, frame.timestamp_ms, &frame.you_16khz)
                    .await
                {
                    eprintln!("push_audio(You) error: {err}");
                }
                if let Err(err) = provider
                    .push_audio(SpeakerChannel::Them, frame.timestamp_ms, &frame.them_16khz)
                    .await
                {
                    eprintln!("push_audio(Them) error: {err}");
                }
            }
        }
    })
}

pub(super) fn spawn_metrics_ticker(
    orchestrator: Arc<LiveOrchestrator>,
    mut stop_rx: watch::Receiver<bool>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip immediate t=0 tick so first emission reflects real elapsed metrics.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let metrics = orchestrator.metrics_snapshot();
                    event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent { metrics }));
                }
            }
        }
    })
}

pub(super) fn spawn_meter_forwarder(
    mut meter_rx: tokio::sync::mpsc::Receiver<core_types::AudioMeterReading>,
    mut stop_rx: watch::Receiver<bool>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                maybe_reading = meter_rx.recv() => {
                    match maybe_reading {
                        Some(reading) => {
                            event_sink.emit(SessionRuntimeEvent::AudioMeter(AudioMeterEvent { reading }));
                        }
                        None => break,
                    }
                }
            }
        }
    })
}

pub(super) fn spawn_transcript_collector(
    mut transcript_rx: tokio::sync::mpsc::Receiver<TranscriptEvent>,
    repo: MeetingRepository,
    live_ingest_tx: mpsc::Sender<TranscriptEvent>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(segment) = transcript_rx.recv().await {
            if segment.is_final {
                if let Err(err) = repo.append_final_segment(&segment).await {
                    eprintln!("failed to persist finalized transcript segment: {err}");
                }
                // Bounded backpressure: drop live intelligence trigger only if overloaded or stopped.
                let _ = live_ingest_tx.try_send(segment.clone());
            }
            event_sink.emit(SessionRuntimeEvent::Transcript(TranscriptStreamEvent {
                segment,
            }));
        }
    })
}

pub(super) fn spawn_intelligence_worker(
    mut ingest_rx: mpsc::Receiver<TranscriptEvent>,
    mut stop_rx: watch::Receiver<bool>,
    orchestrator: Arc<LiveOrchestrator>,
    flush_tx: mpsc::Sender<oneshot::Sender<()>>,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let segment_opt = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                maybe_seg = ingest_rx.recv() => maybe_seg,
            };
            let Some(segment) = segment_opt else {
                break;
            };

            let ingest_res = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = orchestrator.ingest_final_transcript(segment) => res,
            };

            match ingest_res {
                Ok(outcome) => {
                    flush_live_events(&flush_tx).await;
                    event_sink.emit(SessionRuntimeEvent::Metrics(MetricsEvent {
                        metrics: outcome.metrics,
                    }));
                }
                Err(err) => {
                    eprintln!("live orchestrator ingest error: {err}");
                }
            }
        }
    })
}

pub(super) fn spawn_live_event_consumer(
    meeting_id: String,
    mut event_rx: mpsc::Receiver<LiveAgentEvent>,
    mut flush_rx: mpsc::Receiver<oneshot::Sender<()>>,
    repo: MeetingRepository,
    event_sink: Arc<dyn SessionEventSink>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut active_ask_id = String::new();
        loop {
            tokio::select! {
                biased;
                maybe_event = event_rx.recv() => {
                    match maybe_event {
                        Some(ev) => {
                            process_live_agent_event(
                                &meeting_id,
                                ev,
                                &mut active_ask_id,
                                &repo,
                                event_sink.as_ref(),
                            )
                            .await;
                        }
                        None => break,
                    }
                }
                maybe_ack = flush_rx.recv() => {
                    let Some(ack) = maybe_ack else {
                        continue;
                    };
                    while let Ok(ev) = event_rx.try_recv() {
                        process_live_agent_event(
                            &meeting_id,
                            ev,
                            &mut active_ask_id,
                            &repo,
                            event_sink.as_ref(),
                        )
                        .await;
                    }
                    let _ = ack.send(());
                }
            }
        }
        // Drain any trailing flush waiters once event_rx closes.
        while let Ok(ack) = flush_rx.try_recv() {
            let _ = ack.send(());
        }
    })
}

async fn process_live_agent_event(
    meeting_id: &str,
    event: LiveAgentEvent,
    active_ask_id: &mut String,
    repo: &MeetingRepository,
    event_sink: &dyn SessionEventSink,
) {
    match event {
        LiveAgentEvent::CoachingCard(card) => {
            let scoped = scope_coaching_card(meeting_id, card);
            if let Err(err) = repo.save_live_insight(meeting_id, &scoped).await {
                eprintln!("failed to persist live coaching card: {err}");
            }
            event_sink.emit(SessionRuntimeEvent::CoachingCard(CoachingCardEvent {
                card: scoped,
            }));
        }
        LiveAgentEvent::McpProposal(proposal) => {
            let scoped = scope_mcp_proposal(meeting_id, proposal);
            if let Some(ask_id) = &scoped.parent_ask_id {
                active_ask_id.clone_from(ask_id);
            }
            event_sink.emit(SessionRuntimeEvent::McpProposal(McpProposalEvent {
                proposal: scoped,
            }));
        }
        LiveAgentEvent::McpResult(record) => {
            let scoped = scope_mcp_record(meeting_id, record);
            if let Some(ask_id) = &scoped.parent_ask_id {
                active_ask_id.clone_from(ask_id);
            }
            if let Err(err) = repo.save_mcp_invocation(meeting_id, &scoped).await {
                eprintln!("failed to persist MCP invocation record: {err}");
            }
            event_sink.emit(SessionRuntimeEvent::McpResult(McpResultEvent {
                record: scoped,
            }));
        }
        LiveAgentEvent::AskAiState(state) => {
            let scoped_state = scope_ask_ai_state(meeting_id, state);
            if let AskAiTurnState::AwaitingToolApproval { ask_id, .. } = &scoped_state {
                active_ask_id.clone_from(ask_id);
            }
            event_sink.emit(SessionRuntimeEvent::AskAiTurnState(AskAiTurnStateEvent {
                meeting_id: meeting_id.to_owned(),
                ask_id: active_ask_id.clone(),
                state: scoped_state,
            }));
        }
    }
}

pub(super) async fn flush_live_events(flush_tx: &mpsc::Sender<oneshot::Sender<()>>) {
    let (ack_tx, ack_rx) = oneshot::channel();
    if flush_tx.send(ack_tx).await.is_ok() {
        let _ = ack_rx.await;
    }
}

pub(super) fn take_audio_rx(
    capture: &mut CaptureSessionHandle,
) -> Option<tokio::sync::mpsc::Receiver<audio_capture::AudioPipelineFrame>> {
    let (_, dummy_rx) = tokio::sync::mpsc::channel(1);
    Some(std::mem::replace(&mut capture.audio_rx, dummy_rx))
}

pub(super) fn take_meter_rx(
    capture: &mut CaptureSessionHandle,
) -> Option<tokio::sync::mpsc::Receiver<core_types::AudioMeterReading>> {
    let (_, dummy_rx) = tokio::sync::mpsc::channel(1);
    Some(std::mem::replace(&mut capture.meter_rx, dummy_rx))
}

fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}
