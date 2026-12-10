//! Per-channel VAD segmentation, 30s utterance capping, and bounded blocking ASR dispatch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use tokio::sync::{mpsc, Semaphore};

use crate::backend::LocalAsrBackend;
use crate::error::SttError;
use crate::vad::{VadSegment, VadSegmenter};

pub(super) const SAMPLE_RATE_HZ: usize = 16_000;

#[derive(Clone)]
pub(super) struct BackendPair {
    pub(super) pass1: Arc<dyn LocalAsrBackend>,
    pub(super) pass2: Option<Arc<dyn LocalAsrBackend>>,
}

pub(super) struct ChannelState {
    vad: Box<dyn VadSegmenter>,
    active_segment_id: Option<u64>,
    speech_buffer: Vec<f32>,
    segment_start_ms: u64,
    last_partial_at_ms: u64,
    had_partial: bool,
}

impl ChannelState {
    pub(super) fn new(vad: Box<dyn VadSegmenter>) -> Self {
        Self {
            vad,
            active_segment_id: None,
            speech_buffer: Vec::new(),
            segment_start_ms: 0,
            last_partial_at_ms: 0,
            had_partial: false,
        }
    }

    pub(super) fn reset(&mut self) {
        while self.vad.pop_completed_segment().is_some() {}
        let _ = self.vad.flush();
        while self.vad.pop_completed_segment().is_some() {}
        self.active_segment_id = None;
        self.speech_buffer.clear();
        self.segment_start_ms = 0;
        self.last_partial_at_ms = 0;
        self.had_partial = false;
    }
}

pub(super) struct PendingDecode {
    channel: SpeakerChannel,
    segment_id: u64,
    samples_16khz: Vec<f32>,
    is_final: bool,
    start_ms: u64,
    end_ms: u64,
    had_partial: bool,
}

fn samples_to_ms(samples: usize) -> u64 {
    (samples as u64).saturating_mul(1000) / (SAMPLE_RATE_HZ as u64)
}

fn language_tags(language: LanguageMode) -> (&'static str, Option<&'static str>) {
    match language {
        LanguageMode::Vietnamese => ("vi", Some("vi")),
        LanguageMode::English => ("en", Some("en")),
        LanguageMode::Bilingual => ("auto", None),
    }
}

fn push_capped_final_segment(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    segment: VadSegment,
    fallback_start_ms: u64,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
    jobs: &mut Vec<PendingDecode>,
) {
    if segment.samples_16khz.is_empty() {
        return;
    }

    let mut base_start_ms = if state.active_segment_id.is_some() {
        state.segment_start_ms
    } else {
        fallback_start_ms
    };
    let mut first_id = state.active_segment_id.take();
    let mut first_had_partial = std::mem::replace(&mut state.had_partial, false);
    state.speech_buffer.clear();

    for chunk in segment.samples_16khz.chunks(max_speech_samples.max(1)) {
        let seg_id = first_id
            .take()
            .unwrap_or_else(|| next_segment_id.fetch_add(1, Ordering::Relaxed));
        let had_partial = std::mem::take(&mut first_had_partial);
        let end_ms = base_start_ms.saturating_add(samples_to_ms(chunk.len()));
        jobs.push(PendingDecode {
            channel,
            segment_id: seg_id,
            samples_16khz: chunk.to_vec(),
            is_final: true,
            start_ms: base_start_ms,
            end_ms,
            had_partial,
        });
        base_start_ms = end_ms;
    }
}

pub(super) fn process_channel_audio(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    timestamp_ms: u64,
    samples_16khz: &[f32],
    partial_interval_ms: u64,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
) -> Vec<PendingDecode> {
    let mut jobs = Vec::new();
    let cap = max_speech_samples.max(1);
    let mut offset = 0;

    while offset < samples_16khz.len() {
        let remaining_cap = cap.saturating_sub(state.speech_buffer.len()).max(1);
        let take = (samples_16khz.len() - offset).min(remaining_cap);
        let slice = &samples_16khz[offset..offset + take];
        let slice_start_ms = timestamp_ms.saturating_add(samples_to_ms(offset));
        let slice_end_ms = slice_start_ms.saturating_add(samples_to_ms(slice.len()));

        state.vad.accept_waveform(slice);

        while let Some(seg) = state.vad.pop_completed_segment() {
            push_capped_final_segment(
                channel,
                state,
                seg,
                slice_start_ms,
                cap,
                next_segment_id,
                &mut jobs,
            );
        }

        if state.vad.is_speech_active() {
            if state.active_segment_id.is_none() {
                state.active_segment_id = Some(next_segment_id.fetch_add(1, Ordering::Relaxed));
                state.segment_start_ms = slice_start_ms;
                state.last_partial_at_ms = slice_start_ms;
                state.had_partial = false;
            }

            let room = cap.saturating_sub(state.speech_buffer.len());
            if room > 0 {
                let to_append = slice.len().min(room);
                state.speech_buffer.extend_from_slice(&slice[..to_append]);
            }

            if state.speech_buffer.len() >= cap {
                if let Some(seg) = state.vad.flush() {
                    push_capped_final_segment(
                        channel,
                        state,
                        seg,
                        slice_start_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                } else {
                    let buffered = std::mem::take(&mut state.speech_buffer);
                    push_capped_final_segment(
                        channel,
                        state,
                        VadSegment {
                            samples_16khz: buffered,
                            start_offset_samples: 0,
                        },
                        slice_start_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                }
                while let Some(seg) = state.vad.pop_completed_segment() {
                    push_capped_final_segment(
                        channel,
                        state,
                        seg,
                        slice_end_ms,
                        cap,
                        next_segment_id,
                        &mut jobs,
                    );
                }
            } else if partial_interval_ms > 0
                && slice_end_ms.saturating_sub(state.last_partial_at_ms) >= partial_interval_ms
                && !state.speech_buffer.is_empty()
            {
                let seg_id = match state.active_segment_id {
                    Some(id) => id,
                    None => {
                        let id = next_segment_id.fetch_add(1, Ordering::Relaxed);
                        state.active_segment_id = Some(id);
                        id
                    }
                };
                state.last_partial_at_ms = slice_end_ms;
                state.had_partial = true;
                jobs.push(PendingDecode {
                    channel,
                    segment_id: seg_id,
                    samples_16khz: state.speech_buffer.clone(),
                    is_final: false,
                    start_ms: state.segment_start_ms,
                    end_ms: slice_end_ms,
                    had_partial: false,
                });
            }
        }

        offset += take;
    }

    jobs
}

pub(super) fn flush_channel_state(
    channel: SpeakerChannel,
    state: &mut ChannelState,
    max_speech_samples: usize,
    next_segment_id: &AtomicU64,
    jobs: &mut Vec<PendingDecode>,
) {
    let start_before = jobs.len();
    let fallback_start = state.segment_start_ms;

    while let Some(seg) = state.vad.pop_completed_segment() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    if let Some(seg) = state.vad.flush() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    while let Some(seg) = state.vad.pop_completed_segment() {
        push_capped_final_segment(
            channel,
            state,
            seg,
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    if jobs.len() == start_before && !state.speech_buffer.is_empty() {
        let buffered = std::mem::take(&mut state.speech_buffer);
        push_capped_final_segment(
            channel,
            state,
            VadSegment {
                samples_16khz: buffered,
                start_offset_samples: 0,
            },
            fallback_start,
            max_speech_samples,
            next_segment_id,
            jobs,
        );
    }

    state.speech_buffer.clear();
    state.active_segment_id = None;
    state.had_partial = false;
}

pub(super) async fn run_pending_decodes(
    jobs: Vec<PendingDecode>,
    session_id: &str,
    language: LanguageMode,
    backends: &BackendPair,
    semaphore: &Arc<Semaphore>,
    event_tx: &mpsc::Sender<TranscriptEvent>,
) -> Result<(), SttError> {
    let (lang_tag, lang_hint) = language_tags(language);

    for job in jobs {
        let backend = if job.is_final {
            backends
                .pass2
                .as_ref()
                .map_or_else(|| Arc::clone(&backends.pass1), Arc::clone)
        } else {
            Arc::clone(&backends.pass1)
        };

        let engine_name = backend.engine_name().to_string();
        let samples = job.samples_16khz;
        let hint = lang_hint.map(str::to_string);

        let permit = Arc::clone(semaphore)
            .acquire_owned()
            .await
            .map_err(|_| SttError::SessionNotStarted)?;

        let text = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            backend.transcribe(&samples, hint.as_deref())
        })
        .await
        .map_err(|err| SttError::DecodeFailed(format!("inference task failed: {err}")))??;

        let trimmed = text.trim();
        if trimmed.is_empty() && !(job.is_final && job.had_partial) {
            continue;
        }

        let event = TranscriptEvent {
            session_id: session_id.to_string(),
            segment_id: job.segment_id,
            channel: job.channel,
            text: trimmed.to_string(),
            is_final: job.is_final,
            start_ms: job.start_ms,
            end_ms: job.end_ms,
            language: lang_tag.to_string(),
            engine: engine_name,
        };

        if event_tx.send(event).await.is_err() {
            break;
        }
    }

    Ok(())
}
