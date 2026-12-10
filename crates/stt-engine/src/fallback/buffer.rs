//! Bounded reconnect audio buffer and switchover synchronization state for [`super::AutoFallbackSttProvider`].

use std::collections::VecDeque;
use std::time::Duration;

use core_types::SpeakerChannel;

use crate::cloud::CloudWsSttProvider;
use crate::provider::TranscriptionProvider;

const SAMPLE_RATE_HZ: usize = 16_000;

#[derive(Debug, Clone)]
pub(super) struct BufferedAudioChunk {
    pub(super) channel: SpeakerChannel,
    pub(super) timestamp_ms: u64,
    pub(super) samples_16khz: Vec<f32>,
}

pub(super) struct ReconnectBuffer {
    you: VecDeque<BufferedAudioChunk>,
    you_samples: usize,
    them: VecDeque<BufferedAudioChunk>,
    them_samples: usize,
    max_samples_per_channel: usize,
}

impl ReconnectBuffer {
    pub(super) fn new(threshold: Duration) -> Self {
        let secs = threshold.as_secs_f64();
        let computed = if secs.is_finite() && secs > 0.0 {
            (secs * SAMPLE_RATE_HZ as f64).ceil() as usize
        } else {
            SAMPLE_RATE_HZ
        };
        let max_samples_per_channel = computed.max(SAMPLE_RATE_HZ);
        Self {
            you: VecDeque::new(),
            you_samples: 0,
            them: VecDeque::new(),
            them_samples: 0,
            max_samples_per_channel,
        }
    }

    pub(super) fn push(
        &mut self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) {
        if samples_16khz.is_empty() {
            return;
        }
        let max_cap = self.max_samples_per_channel;
        let (queue, count) = match channel {
            SpeakerChannel::You => (&mut self.you, &mut self.you_samples),
            SpeakerChannel::Them => (&mut self.them, &mut self.them_samples),
        };

        let slice = if samples_16khz.len() > max_cap {
            &samples_16khz[samples_16khz.len() - max_cap..]
        } else {
            samples_16khz
        };

        while count.saturating_add(slice.len()) > max_cap {
            let Some(evicted) = queue.pop_front() else {
                *count = 0;
                break;
            };
            *count = count.saturating_sub(evicted.samples_16khz.len());
        }

        *count = count.saturating_add(slice.len());
        queue.push_back(BufferedAudioChunk {
            channel,
            timestamp_ms,
            samples_16khz: slice.to_vec(),
        });
    }

    pub(super) fn clear(&mut self) {
        self.you.clear();
        self.you_samples = 0;
        self.them.clear();
        self.them_samples = 0;
    }

    pub(super) fn drain_chronological(&mut self) -> Vec<BufferedAudioChunk> {
        let mut combined = Vec::with_capacity(self.you.len().saturating_add(self.them.len()));
        combined.extend(self.you.drain(..));
        combined.extend(self.them.drain(..));
        self.you_samples = 0;
        self.them_samples = 0;
        combined.sort_by_key(|chunk| chunk.timestamp_ms);
        combined
    }
}

pub(super) struct ForwardGuard {
    pub(super) switched_to_local: bool,
    pub(super) next_safe_local_base: u64,
}

impl ForwardGuard {
    pub(super) fn new() -> Self {
        Self {
            switched_to_local: false,
            next_safe_local_base: 0,
        }
    }
}

pub(super) enum RouteTarget {
    Stopped,
    Cloud(Box<CloudWsSttProvider>),
    Local(Box<dyn TranscriptionProvider>),
}
