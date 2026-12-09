//! Channel downmixing and synchronous FFT audio resampling via `rubato`.

use std::collections::VecDeque;

use rubato::{FftFixedIn, Resampler};

use crate::backend::AudioStreamFormat;
use crate::error::AudioError;

/// Downmixes interleaved multi-channel audio to mono and resamples to a fixed target rate.
pub struct MonoResampler {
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
        })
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
            if self.resampler.is_some() {
                self.mono_in.extend(samples.iter().copied());
            } else {
                self.mono_out.extend(samples.iter().copied());
            }
            return;
        }

        let inv_channels = 1.0_f32 / (self.in_channels as f32);
        let mut slice = samples;

        if !self.partial_interleaved.is_empty() {
            let needed = self.in_channels - self.partial_interleaved.len();
            let take = needed.min(slice.len());
            self.partial_interleaved.extend_from_slice(&slice[..take]);
            slice = &slice[take..];

            if self.partial_interleaved.len() == self.in_channels {
                let mono = self.partial_interleaved.iter().sum::<f32>() * inv_channels;
                self.partial_interleaved.clear();
                self.push_mono_sample(mono);
            }
        }

        let mut chunks = slice.chunks_exact(self.in_channels);
        for frame in &mut chunks {
            let mono = frame.iter().sum::<f32>() * inv_channels;
            self.push_mono_sample(mono);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.partial_interleaved.extend_from_slice(rem);
        }
    }

    fn push_mono_sample(&mut self, sample: f32) {
        if self.resampler.is_some() {
            self.mono_in.push_back(sample);
        } else {
            self.mono_out.push_back(sample);
        }
    }

    fn drain_resampled_chunks(&mut self) -> Result<(), AudioError> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(());
        };

        while self.mono_in.len() >= self.in_chunk_len {
            self.in_scratch[0].clear();
            self.in_scratch[0].extend(self.mono_in.drain(..self.in_chunk_len));

            let (_consumed, produced) = resampler
                .process_into_buffer(&self.in_scratch, &mut self.out_scratch, None)
                .map_err(|err| AudioError::ResampleFailed(err.to_string()))?;

            self.mono_out
                .extend(self.out_scratch[0][..produced].iter().copied());
        }

        Ok(())
    }
}
