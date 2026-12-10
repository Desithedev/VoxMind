//! Deterministic zero-latency conversation metrics computed from dual-channel VAD frames
//! and finalized transcript segments without LLM calls.

use std::collections::VecDeque;

use core_types::{MeetingMetrics, SpeakerChannel, TranscriptEvent};
use serde::{Deserialize, Serialize};

/// Default continuous speaking duration in seconds before triggering a monologue warning (`90`s).
pub const DEFAULT_MONOLOGUE_THRESHOLD_SECS: u32 = 90;

/// Default continuous silence duration in milliseconds required to reset a monologue streak (`2_000`ms).
pub const DEFAULT_MONOLOGUE_RESET_SILENCE_MS: u64 = 2_000;

/// Default minimum continuous dual-channel speech overlap in milliseconds counted as an overlap (`400`ms).
pub const DEFAULT_OVERLAP_THRESHOLD_MS: u64 = 400;

/// Default sliding window duration in milliseconds used for WPM calculation (`60_000`ms).
pub const DEFAULT_WPM_WINDOW_MS: u64 = 60_000;

/// Threshold configuration for [`MetricsEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsConfig {
    /// Continuous single-speaker speaking time (in seconds) before activating the monologue alert.
    pub monologue_threshold_secs: u32,
    /// Continuous silence gap (in milliseconds) required to reset an active monologue streak.
    pub monologue_reset_silence_ms: u64,
    /// Minimum continuous dual-channel speaking duration (in milliseconds) counted as one overlap.
    pub overlap_threshold_ms: u64,
    /// Sliding window length (in milliseconds) over which per-channel WPM is computed.
    pub wpm_window_ms: u64,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            monologue_threshold_secs: DEFAULT_MONOLOGUE_THRESHOLD_SECS,
            monologue_reset_silence_ms: DEFAULT_MONOLOGUE_RESET_SILENCE_MS,
            overlap_threshold_ms: DEFAULT_OVERLAP_THRESHOLD_MS,
            wpm_window_ms: DEFAULT_WPM_WINDOW_MS,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WordEntry {
    channel: SpeakerChannel,
    timestamp_ms: u64,
    words: u32,
}

/// Deterministic real-time metrics engine tracking talk ratio, 60-second sliding WPM,
/// monologue alerts (`>= 90s`, ignoring `< 2s` pauses and resetting on `>= 2s` silence),
/// and dual-channel speech overlaps (`>= 400ms`).
#[derive(Debug, Clone)]
pub struct MetricsEngine {
    config: MetricsConfig,
    you_talk_ms: u64,
    them_talk_ms: u64,
    overlap_streak_ms: u64,
    overlap_counted_for_streak: bool,
    overlap_count: u32,
    monologue_speaker: Option<SpeakerChannel>,
    monologue_ms: u64,
    silence_gap_ms: u64,
    latest_ts_ms: u64,
    word_window: VecDeque<WordEntry>,
}

impl Default for MetricsEngine {
    fn default() -> Self {
        Self::new(MetricsConfig::default())
    }
}

impl MetricsEngine {
    /// Creates a new [`MetricsEngine`] with the provided threshold configuration.
    #[must_use]
    pub fn new(config: MetricsConfig) -> Self {
        Self {
            config,
            you_talk_ms: 0,
            them_talk_ms: 0,
            overlap_streak_ms: 0,
            overlap_counted_for_streak: false,
            overlap_count: 0,
            monologue_speaker: None,
            monologue_ms: 0,
            silence_gap_ms: 0,
            latest_ts_ms: 0,
            word_window: VecDeque::new(),
        }
    }

    /// Returns the active [`MetricsConfig`].
    #[must_use]
    pub const fn config(&self) -> MetricsConfig {
        self.config
    }

    /// Resets all accumulated conversation metrics while keeping [`MetricsConfig`].
    pub fn reset(&mut self) {
        self.you_talk_ms = 0;
        self.them_talk_ms = 0;
        self.overlap_streak_ms = 0;
        self.overlap_counted_for_streak = false;
        self.overlap_count = 0;
        self.monologue_speaker = None;
        self.monologue_ms = 0;
        self.silence_gap_ms = 0;
        self.latest_ts_ms = 0;
        self.word_window.clear();
    }

    /// Records a dual-channel VAD frame of length `duration_ms` starting at `timestamp_ms`.
    ///
    /// Zero-duration frames advance the clock without mutating talk durations or overlap counts.
    pub fn record_vad_frame(
        &mut self,
        timestamp_ms: u64,
        duration_ms: u64,
        you_active: bool,
        them_active: bool,
    ) -> MeetingMetrics {
        let frame_end = timestamp_ms.saturating_add(duration_ms);
        self.latest_ts_ms = self.latest_ts_ms.max(frame_end);
        self.prune_word_window();

        if duration_ms == 0 {
            return self.snapshot();
        }

        if you_active {
            self.you_talk_ms = self.you_talk_ms.saturating_add(duration_ms);
        }
        if them_active {
            self.them_talk_ms = self.them_talk_ms.saturating_add(duration_ms);
        }

        if you_active && them_active {
            self.overlap_streak_ms = self.overlap_streak_ms.saturating_add(duration_ms);
            if !self.overlap_counted_for_streak
                && self.overlap_streak_ms >= self.config.overlap_threshold_ms
            {
                self.overlap_counted_for_streak = true;
                self.overlap_count = self.overlap_count.saturating_add(1);
            }
        } else {
            self.overlap_streak_ms = 0;
            self.overlap_counted_for_streak = false;
        }

        match (you_active, them_active) {
            (true, false) => self.advance_monologue(SpeakerChannel::You, duration_ms),
            (false, true) => self.advance_monologue(SpeakerChannel::Them, duration_ms),
            (false, false) => {
                self.silence_gap_ms = self.silence_gap_ms.saturating_add(duration_ms);
                if self.silence_gap_ms >= self.config.monologue_reset_silence_ms {
                    self.monologue_speaker = None;
                    self.monologue_ms = 0;
                }
            }
            (true, true) => {
                self.silence_gap_ms = 0;
            }
        }

        self.snapshot()
    }

    /// Records a [`TranscriptEvent`] into the sliding WPM window.
    ///
    /// Interim hypotheses (`event.is_final == false`) are ignored so words are never double-counted.
    pub fn record_transcript(&mut self, event: &TranscriptEvent) -> MeetingMetrics {
        if !event.is_final {
            return self.snapshot();
        }

        let ts = event.end_ms.max(event.start_ms);
        self.latest_ts_ms = self.latest_ts_ms.max(ts);

        let words = u32::try_from(event.text.split_whitespace().count()).unwrap_or(u32::MAX);
        if words > 0 {
            self.word_window.push_back(WordEntry {
                channel: event.channel,
                timestamp_ms: ts,
                words,
            });
        }

        self.prune_word_window();
        self.snapshot()
    }

    /// Produces a deterministic [`MeetingMetrics`] snapshot without allocations or `NaN` values.
    #[must_use]
    pub fn snapshot(&self) -> MeetingMetrics {
        let total_talk_ms = self.you_talk_ms.saturating_add(self.them_talk_ms);
        let you_ratio = if total_talk_ms == 0 {
            0.0_f32
        } else {
            let ratio = (self.you_talk_ms as f64) / (total_talk_ms as f64);
            if ratio.is_finite() {
                ratio.clamp(0.0, 1.0) as f32
            } else {
                0.0_f32
            }
        };

        let you_wpm = self.channel_wpm(SpeakerChannel::You);
        let them_wpm = self.channel_wpm(SpeakerChannel::Them);

        let threshold_ms = u64::from(self.config.monologue_threshold_secs).saturating_mul(1_000);
        let monologue_alert_active = threshold_ms > 0 && self.monologue_ms >= threshold_ms;
        let current_monologue_secs = u32::try_from(self.monologue_ms / 1_000).unwrap_or(u32::MAX);

        MeetingMetrics {
            you_talk_ms: self.you_talk_ms,
            them_talk_ms: self.them_talk_ms,
            you_ratio,
            you_wpm,
            them_wpm,
            overlap_count: self.overlap_count,
            monologue_alert_active,
            current_monologue_secs,
        }
    }

    fn advance_monologue(&mut self, speaker: SpeakerChannel, duration_ms: u64) {
        self.silence_gap_ms = 0;
        if self.monologue_speaker == Some(speaker) {
            self.monologue_ms = self.monologue_ms.saturating_add(duration_ms);
        } else {
            self.monologue_speaker = Some(speaker);
            self.monologue_ms = duration_ms;
        }
    }

    fn prune_word_window(&mut self) {
        if self.config.wpm_window_ms == 0 {
            self.word_window.clear();
            return;
        }
        let cutoff = self.latest_ts_ms.saturating_sub(self.config.wpm_window_ms);
        while let Some(front) = self.word_window.front() {
            if front.timestamp_ms < cutoff {
                self.word_window.pop_front();
            } else {
                break;
            }
        }
    }

    fn channel_wpm(&self, channel: SpeakerChannel) -> u32 {
        if self.config.wpm_window_ms == 0 {
            return 0;
        }
        let words: u64 = self
            .word_window
            .iter()
            .filter(|e| e.channel == channel)
            .map(|e| u64::from(e.words))
            .sum();

        if self.config.wpm_window_ms == DEFAULT_WPM_WINDOW_MS {
            return u32::try_from(words).unwrap_or(u32::MAX);
        }

        let scaled = ((words as f64) * 60_000.0) / (self.config.wpm_window_ms as f64);
        if !scaled.is_finite() || scaled <= 0.0 {
            0
        } else if scaled >= f64::from(u32::MAX) {
            u32::MAX
        } else {
            scaled.round() as u32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_wpm_window_never_panics_or_produces_nan() {
        let mut engine = MetricsEngine::new(MetricsConfig {
            wpm_window_ms: 0,
            ..MetricsConfig::default()
        });
        let snap = engine.record_vad_frame(100, 100, false, false);
        assert_eq!(snap.you_wpm, 0);
        assert_eq!(snap.you_ratio, 0.0);
        assert!(!snap.you_ratio.is_nan());
    }
}
