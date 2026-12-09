//! Dual-channel DSP pipeline powered by `sonora` AEC3, NS, AGC2, and 16 kHz STT downsampling.

use sonora::config::{
    AdaptiveDigital, Config, EchoCanceller, GainController2, MaxProcessingRate, NoiseSuppression,
    Pipeline,
};
use sonora::{AudioProcessing, StreamConfig};

use crate::aligner::{ClockAligner, FRAME_SAMPLES_48KHZ};
use crate::backend::AudioStreamFormat;
use crate::error::AudioError;
use crate::resampler::MonoResampler;
use crate::ring::AudioRingConsumer;

/// Number of samples in a 10 ms mono frame at 16 kHz (STT input rate).
pub const FRAME_SAMPLES_16KHZ: usize = 160;

/// Configuration flags for the dual-channel DSP pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DspConfig {
    /// Enables acoustic echo cancellation using `Them` as the far-end reference.
    pub aec_enabled: bool,
    /// Disables echo cancellation while keeping NS/AGC active when wearing headphones.
    pub headphone_mode: bool,
    /// Enables background noise suppression on the microphone stream.
    pub noise_suppression: bool,
    /// Enables adaptive digital automatic gain control (AGC2) on the microphone stream.
    pub agc_enabled: bool,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self {
            aec_enabled: true,
            headphone_mode: false,
            noise_suppression: true,
            agc_enabled: true,
        }
    }
}

/// Synchronized 10 ms frame pair containing both 48 kHz (WAV) and 16 kHz (STT) audio.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedFramePair {
    /// Monotonic session-relative timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Processed 48 kHz mono frame for the `You` (microphone) channel.
    pub you_48khz: [f32; FRAME_SAMPLES_48KHZ],
    /// Aligned 48 kHz mono frame for the `Them` (system loopback) channel.
    pub them_48khz: [f32; FRAME_SAMPLES_48KHZ],
    /// Downsampled 16 kHz mono frame for the `You` channel.
    pub you_16khz: [f32; FRAME_SAMPLES_16KHZ],
    /// Downsampled 16 kHz mono frame for the `Them` channel.
    pub them_16khz: [f32; FRAME_SAMPLES_16KHZ],
}

/// Dual-channel DSP processor performing clock alignment, `sonora` AEC3/NS/AGC2, and 16 kHz downsampling.
pub struct DualChannelDspProcessor {
    aligner: ClockAligner,
    apm: AudioProcessing,
    aec_active: bool,
    you_to_16k: MonoResampler,
    them_to_16k: MonoResampler,
    render_scratch: [f32; FRAME_SAMPLES_48KHZ],
}

impl DualChannelDspProcessor {
    /// Builds a new [`DualChannelDspProcessor`] for the given input stream formats and DSP options.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] if any resampler stage fails to initialize.
    pub fn new(
        you_format: AudioStreamFormat,
        them_format: AudioStreamFormat,
        cfg: DspConfig,
    ) -> Result<Self, AudioError> {
        let aligner = ClockAligner::new(you_format, them_format)?;
        let mono_48k = AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        };
        let you_to_16k = MonoResampler::new(mono_48k, 16_000)?;
        let them_to_16k = MonoResampler::new(mono_48k, 16_000)?;

        let aec_active = cfg.aec_enabled && !cfg.headphone_mode;
        let apm_config = Config {
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                multi_channel_render: false,
                multi_channel_capture: false,
                ..Pipeline::default()
            },
            echo_canceller: aec_active.then(EchoCanceller::default),
            noise_suppression: cfg.noise_suppression.then(NoiseSuppression::default),
            gain_controller2: cfg.agc_enabled.then(|| GainController2 {
                adaptive_digital: Some(AdaptiveDigital::default()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let stream_cfg = StreamConfig::new(48_000, 1);
        let mut apm = AudioProcessing::builder()
            .config(apm_config)
            .capture_config(stream_cfg)
            .render_config(stream_cfg)
            .build();
        if aec_active {
            let _ = apm.set_stream_delay_ms(0);
        }

        Ok(Self {
            aligner,
            apm,
            aec_active,
            you_to_16k,
            them_to_16k,
            render_scratch: [0.0_f32; FRAME_SAMPLES_48KHZ],
        })
    }

    /// Processes queued audio for a clock tick at `elapsed_ms` and returns aligned DSP output frames.
    ///
    /// For every aligned 10 ms 48 kHz pair, the `Them` far-end reference is fed to
    /// [`AudioProcessing::process_render_f32`] before processing `You` via
    /// [`AudioProcessing::process_capture_f32`], and both channels are downsampled to 16 kHz.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::ResampleFailed`] or [`AudioError::DspFailed`] if resampling
    /// or `sonora` audio processing reports an error.
    pub fn process_tick(
        &mut self,
        elapsed_ms: u64,
        you_rx: &mut AudioRingConsumer,
        them_rx: &mut AudioRingConsumer,
    ) -> Result<Vec<AlignedFramePair>, AudioError> {
        let raw_pairs = self.aligner.step_tick(elapsed_ms, you_rx, them_rx)?;
        let mut results = Vec::with_capacity(raw_pairs.len());

        for (timestamp_ms, you_in_48k, them_48khz) in raw_pairs {
            if self.aec_active {
                let render_src: [&[f32]; 1] = [&them_48khz];
                let mut render_dest: [&mut [f32]; 1] = [&mut self.render_scratch];
                self.apm
                    .process_render_f32(&render_src, &mut render_dest)
                    .map_err(|err| AudioError::DspFailed(err.to_string()))?;
            }

            let mut you_48khz = [0.0_f32; FRAME_SAMPLES_48KHZ];
            let capture_src: [&[f32]; 1] = [&you_in_48k];
            let mut capture_dest: [&mut [f32]; 1] = [&mut you_48khz];
            self.apm
                .process_capture_f32(&capture_src, &mut capture_dest)
                .map_err(|err| AudioError::DspFailed(err.to_string()))?;

            self.you_to_16k.push_interleaved(&you_48khz)?;
            self.them_to_16k.push_interleaved(&them_48khz)?;

            let mut you_16khz = [0.0_f32; FRAME_SAMPLES_16KHZ];
            let mut them_16khz = [0.0_f32; FRAME_SAMPLES_16KHZ];
            let _ = self.you_to_16k.pop_10ms_frame(&mut you_16khz);
            let _ = self.them_to_16k.pop_10ms_frame(&mut them_16khz);

            results.push(AlignedFramePair {
                timestamp_ms,
                you_48khz,
                them_48khz,
                you_16khz,
                them_16khz,
            });
        }

        Ok(results)
    }
}
