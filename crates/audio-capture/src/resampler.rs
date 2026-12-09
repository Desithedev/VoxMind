//! Channel downmixing and synchronous FFT audio resampling via `rubato`.

use std::collections::VecDeque;

use rubato::{FftFixedIn, Resampler};

use crate::backend::AudioStreamFormat;
use crate::error::AudioError;

/// Downmixes interleaved multi-channel audio to mono and resamples to a fixed target rate.
pub struct MonoResampler {
    in_sample_rate: u32,
    in_channels: usize,
    target_sample_rate: u32,
    out_frame_len: usize,
    partial_interleaved: Vec<f32>,
    mono_in: VecDeque<f32>,
    mono_out: VecDeque<f32>,
    resampler: Option<FftFixedIn<f32>>,
    in_chunk_len: usize,
    in_scratch: Vec<Vec<f32>>,
    out_scratch: Vec<Vec<f32>>,
    total_mono_in: u64,
    total_resampled_out: u64,
}

impl MonoResampler {
    /// Creates a new [`MonoResampler`] converting from `in_format` to `target_sample_rate` Hz mono.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if `in_format` has a zero sample rate or
    /// channel count, `target_sample_rate` is below 100 Hz, or `rubato` rejects the rate ratio.
    pub fn new(in_format: AudioStreamFormat, target_sample_rate: u32) -> Result<Self, AudioError> {
        if in_format.sample_rate == 0 || target_sample_rate < 100 {
            return Err(AudioError::ResampleFailed(format!(
                "invalid sample rates: in={}, out={target_sample_rate}",
                in_format.sample_rate
            )));
        }
        if in_format.channels == 0 {
            return Err(AudioError::ResampleFailed(
                "input channel count must be non-zero".to_string(),
            ));
        }

        let out_frame_len = (target_sample_rate as usize) / 100;
        let in_channels = usize::from(in_format.channels);
        let in_chunk_len = (in_format.sample_rate as usize / 100).max(1);

        let (resampler, in_scratch, out_scratch) = if in_format.sample_rate == target_sample_rate {
            (None, Vec::new(), Vec::new())
        } else {
            let fft = FftFixedIn::<f32>::new(
                in_format.sample_rate as usize,
                target_sample_rate as usize,
                in_chunk_len,
                1,
                1,
            )
            .map_err(|err| AudioError::ResampleFailed(err.to_string()))?;

            let max_out = fft.output_frames_max();
            let in_scratch = vec![Vec::with_capacity(in_chunk_len)];
            let out_scratch = vec![vec![0.0_f32; max_out]];
            (Some(fft), in_scratch, out_scratch)
        };

        Ok(Self {
            in_sample_rate: in_format.sample_rate,
            in_channels,
            target_sample_rate,
            out_frame_len,
            partial_interleaved: Vec::with_capacity(in_channels),
            mono_in: VecDeque::with_capacity(in_chunk_len * 4),
            mono_out: VecDeque::with_capacity(out_frame_len * 8),
            resampler,
            in_chunk_len,
            in_scratch,
            out_scratch,
            total_mono_in: 0,
            total_resampled_out: 0,
        })
    }

    /// Flushes any sub-chunk remainder samples and internal FFT overlap buffered at end of stream.
    ///
    /// Pads the minimal zero tail needed to flush buffered input samples without emitting extra
    /// trailing zero-padded frames beyond the expected resampled length.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if `rubato` fails while flushing buffered chunks.
    pub fn flush(&mut self) -> Result<(), AudioError> {
        if !self.partial_interleaved.is_empty() {
            while self.partial_interleaved.len() < self.in_channels {
                self.partial_interleaved.push(0.0);
            }
            let inv_channels = 1.0_f32 / (self.in_channels as f32);
            let mono = self.partial_interleaved.iter().sum::<f32>() * inv_channels;
            self.partial_interleaved.clear();
            self.push_mono_sample(mono);
        }

        if self.resampler.is_none() {
            return Ok(());
        }

        let expected_total_out = u64::try_from(
            (u128::from(self.total_mono_in) * u128::from(self.target_sample_rate))
                .div_ceil(u128::from(self.in_sample_rate)),
        )
        .unwrap_or(u64::MAX);

        if self.total_resampled_out >= expected_total_out && self.mono_in.is_empty() {
            return Ok(());
        }

        let max_flush_chunks = (self.mono_in.len() / self.in_chunk_len).saturating_add(16);
        let mut iterations = 0usize;
        while self.total_resampled_out < expected_total_out && iterations < max_flush_chunks {
            iterations += 1;
            while self.mono_in.len() < self.in_chunk_len {
                self.mono_in.push_back(0.0);
            }
            let produced = self.process_one_chunk()?;
            if produced == 0 && !self.mono_in.is_empty() {
                continue;
            }
        }

        Ok(())
    }

    /// Downmixes interleaved `samples` to mono and pushes them through the resampler.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if `rubato` fails to process an audio chunk.
    pub fn push_interleaved(&mut self, samples: &[f32]) -> Result<(), AudioError> {
        if samples.is_empty() {
            return Ok(());
        }

        self.downmix_into_input(samples);

        if self.resampler.is_some() {
            self.drain_resampled_chunks()?;
        }

        Ok(())
    }

    /// Pops one 10 ms mono frame into `out` if enough resampled samples are buffered.
    ///
    /// Returns `true` when `out[..frame_len]` has been filled, or `false` if fewer than
    /// 10 ms of audio is available or `out` is shorter than the target 10 ms frame length.
    pub fn pop_10ms_frame(&mut self, out: &mut [f32]) -> bool {
        if out.len() < self.out_frame_len || self.mono_out.len() < self.out_frame_len {
            return false;
        }

        for (dst, src) in out[..self.out_frame_len]
            .iter_mut()
            .zip(self.mono_out.drain(..self.out_frame_len))
        {
            *dst = src;
        }
        true
    }

    /// Returns the number of complete 10 ms frames currently ready to pop.
    #[must_use]
    pub(crate) fn available_10ms_frames(&self) -> usize {
        self.mono_out.len() / self.out_frame_len
    }

    /// Returns the target sample rate in Hz.
    #[must_use]
    pub fn target_sample_rate(&self) -> u32 {
        self.target_sample_rate
    }

    fn downmix_into_input(&mut self, samples: &[f32]) {
        if self.in_channels == 1 {
            self.total_mono_in = self.total_mono_in.saturating_add(samples.len() as u64);
            if self.resampler.is_some() {
                self.mono_in
                    .extend(samples.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
            } else {
                self.mono_out
                    .extend(samples.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
                self.total_resampled_out = self
                    .total_resampled_out
                    .saturating_add(samples.len() as u64);
            }
            return;
        }

        let inv_channels = 1.0_f32 / (self.in_channels as f32);
        let mut slice = samples;

        if !self.partial_interleaved.is_empty() {
            let needed = self.in_channels - self.partial_interleaved.len();
            let take = needed.min(slice.len());
            self.partial_interleaved
                .extend(
                    slice[..take]
                        .iter()
                        .map(|&s| if s.is_finite() { s } else { 0.0 }),
                );
            slice = &slice[take..];

            if self.partial_interleaved.len() == self.in_channels {
                let mono = self.partial_interleaved.iter().sum::<f32>() * inv_channels;
                self.partial_interleaved.clear();
                self.push_mono_sample(mono);
            }
        }

        let mut chunks = slice.chunks_exact(self.in_channels);
        for frame in &mut chunks {
            let mono = frame
                .iter()
                .map(|&s| if s.is_finite() { s } else { 0.0 })
                .sum::<f32>()
                * inv_channels;
            self.push_mono_sample(mono);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.partial_interleaved
                .extend(rem.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
        }
    }

    fn push_mono_sample(&mut self, sample: f32) {
        let clean = if sample.is_finite() { sample } else { 0.0 };
        self.total_mono_in = self.total_mono_in.saturating_add(1);
        if self.resampler.is_some() {
            self.mono_in.push_back(clean);
        } else {
            self.mono_out.push_back(clean);
            self.total_resampled_out = self.total_resampled_out.saturating_add(1);
        }
    }

    fn drain_resampled_chunks(&mut self) -> Result<(), AudioError> {
        while self.mono_in.len() >= self.in_chunk_len {
            let _ = self.process_one_chunk()?;
        }

        Ok(())
    }

    fn process_one_chunk(&mut self) -> Result<usize, AudioError> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(0);
        };
        if self.mono_in.len() < self.in_chunk_len {
            return Ok(0);
        }

        self.in_scratch[0].clear();
        self.in_scratch[0].extend(self.mono_in.drain(..self.in_chunk_len));

        let (_consumed, produced) = resampler
            .process_into_buffer(&self.in_scratch, &mut self.out_scratch, None)
            .map_err(|err| AudioError::ResampleFailed(err.to_string()))?;

        let expected_cap = u64::try_from(
            (u128::from(self.total_mono_in) * u128::from(self.target_sample_rate))
                .div_ceil(u128::from(self.in_sample_rate)),
        )
        .unwrap_or(u64::MAX);
        let allowed = usize::try_from(expected_cap.saturating_sub(self.total_resampled_out))
            .unwrap_or(usize::MAX);
        let to_push = produced.min(allowed);
        if to_push > 0 {
            self.mono_out
                .extend(self.out_scratch[0][..to_push].iter().copied());
            self.total_resampled_out = self.total_resampled_out.saturating_add(to_push as u64);
        }

        Ok(to_push)
    }
}
