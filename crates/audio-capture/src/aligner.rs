//! Monotonic clock alignment for dual-channel microphone and loopback streams.

use crate::backend::AudioStreamFormat;
use crate::error::AudioError;
use crate::resampler::MonoResampler;
use crate::ring::AudioRingConsumer;

/// Target sample rate (48 kHz) used for clock alignment and `sonora` AEC3 processing.
const ALIGNED_SAMPLE_RATE: u32 = 48_000;

/// Number of samples in a 10 ms frame at 48 kHz.
pub const FRAME_SAMPLES_48KHZ: usize = 480;

/// Synchronized 10 ms 48 kHz pair emitted by [`ClockAligner::step_tick`]:
/// `(timestamp_ms, you_48khz, them_48khz)`.
pub type RawAlignedFrame = (u64, [f32; FRAME_SAMPLES_48KHZ], [f32; FRAME_SAMPLES_48KHZ]);

/// Maximum clock drift jitter (in 10 ms frames) tolerated before padding silence.
const JITTER_TOLERANCE_FRAMES: u64 = 2;

/// Synchronizes `You` (microphone) and `Them` (loopback) audio into locked 10 ms 48 kHz frames.
///
/// When Windows WASAPI loopback pauses event delivery during speaker silence,
/// [`ClockAligner::step_tick`] pads `0.0_f32` frames according to the monotonic
/// elapsed session clock so both channels stay phase-locked within 20 ms.
pub struct ClockAligner {
    you_resampler: MonoResampler,
    them_resampler: MonoResampler,
    you_scratch: Vec<f32>,
    them_scratch: Vec<f32>,
    emitted_frames: u64,
}

impl ClockAligner {
    /// Creates a new [`ClockAligner`] that normalizes both capture streams to 48 kHz mono.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if either source format cannot be resampled to 48 kHz.
    pub fn new(
        you_format: AudioStreamFormat,
        them_format: AudioStreamFormat,
    ) -> Result<Self, AudioError> {
        let you_resampler = MonoResampler::new(you_format, ALIGNED_SAMPLE_RATE)?;
        let them_resampler = MonoResampler::new(them_format, ALIGNED_SAMPLE_RATE)?;

        Ok(Self {
            you_resampler,
            them_resampler,
            you_scratch: Vec::with_capacity(4_800),
            them_scratch: Vec::with_capacity(4_800),
            emitted_frames: 0,
        })
    }

    /// Drains queued samples from both ring buffers and emits aligned `(timestamp_ms, you, them)` frames.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if resampling either channel fails.
    pub fn step_tick(
        &mut self,
        elapsed_ms: u64,
        you_rx: &mut AudioRingConsumer,
        them_rx: &mut AudioRingConsumer,
    ) -> Result<Vec<RawAlignedFrame>, AudioError> {
        let you_avail_raw = you_rx.available();
        if you_avail_raw > 0 {
            self.you_scratch.clear();
            you_rx.pop_into(&mut self.you_scratch, you_avail_raw);
            self.you_resampler.push_interleaved(&self.you_scratch)?;
        }

        let them_avail_raw = them_rx.available();
        if them_avail_raw > 0 {
            self.them_scratch.clear();
            them_rx.pop_into(&mut self.them_scratch, them_avail_raw);
            self.them_resampler.push_interleaved(&self.them_scratch)?;
        }

        let expected_frames = elapsed_ms / 10;
        let ready_pairs = self
            .you_resampler
            .available_10ms_frames()
            .min(self.them_resampler.available_10ms_frames());
        let expected_additional =
            usize::try_from(expected_frames.saturating_sub(self.emitted_frames)).unwrap_or(0);
        let mut out = Vec::with_capacity(ready_pairs.max(expected_additional).min(16_384));

        // 1. Emit every pair where both channels produced real samples.
        while self.you_resampler.available_10ms_frames() > 0
            && self.them_resampler.available_10ms_frames() > 0
        {
            let mut you_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
            let mut them_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
            let popped_you = self.you_resampler.pop_10ms_frame(&mut you_frame);
            let popped_them = self.them_resampler.pop_10ms_frame(&mut them_frame);
            if !(popped_you && popped_them) {
                break;
            }
            let ts_ms = self.emitted_frames * 10;
            self.emitted_frames += 1;
            out.push((ts_ms, you_frame, them_frame));
        }

        // 2. Pad silence for any stalled stream once monotonic time advances beyond jitter tolerance.
        while self.emitted_frames < expected_frames {
            let you_frames = self.you_resampler.available_10ms_frames();
            let them_frames = self.them_resampler.available_10ms_frames();
            let behind = expected_frames - self.emitted_frames;

            if you_frames > 0 && them_frames == 0 {
                if behind < JITTER_TOLERANCE_FRAMES
                    && (you_frames as u64) <= JITTER_TOLERANCE_FRAMES
                {
                    break;
                }
                let mut you_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
                if !self.you_resampler.pop_10ms_frame(&mut you_frame) {
                    break;
                }
                let ts_ms = self.emitted_frames * 10;
                self.emitted_frames += 1;
                out.push((ts_ms, you_frame, [0.0_f32; FRAME_SAMPLES_48KHZ]));
            } else if them_frames > 0 && you_frames == 0 {
                if behind < JITTER_TOLERANCE_FRAMES
                    && (them_frames as u64) <= JITTER_TOLERANCE_FRAMES
                {
                    break;
                }
                let mut them_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
                if !self.them_resampler.pop_10ms_frame(&mut them_frame) {
                    break;
                }
                let ts_ms = self.emitted_frames * 10;
                self.emitted_frames += 1;
                out.push((ts_ms, [0.0_f32; FRAME_SAMPLES_48KHZ], them_frame));
            } else if you_frames == 0 && them_frames == 0 {
                if behind <= JITTER_TOLERANCE_FRAMES {
                    break;
                }
                let ts_ms = self.emitted_frames * 10;
                self.emitted_frames += 1;
                out.push((
                    ts_ms,
                    [0.0_f32; FRAME_SAMPLES_48KHZ],
                    [0.0_f32; FRAME_SAMPLES_48KHZ],
                ));
            } else {
                // Both channels became ready; emit them together.
                let mut you_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
                let mut them_frame = [0.0_f32; FRAME_SAMPLES_48KHZ];
                if !(self.you_resampler.pop_10ms_frame(&mut you_frame)
                    && self.them_resampler.pop_10ms_frame(&mut them_frame))
                {
                    break;
                }
                let ts_ms = self.emitted_frames * 10;
                self.emitted_frames += 1;
                out.push((ts_ms, you_frame, them_frame));
            }
        }

        Ok(out)
    }
}
