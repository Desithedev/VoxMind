//! Dual-channel audio capture, lock-free buffering, signal metering, and AEC3 DSP.

#![warn(missing_docs)]

pub mod aligner;
pub mod backend;
pub mod dsp;
pub mod error;
pub mod meter;
pub mod resampler;
pub mod ring;

#[doc(inline)]
pub use aligner::{ClockAligner, RawAlignedFrame, FRAME_SAMPLES_48KHZ};
#[doc(inline)]
pub use backend::{AudioCaptureBackend, AudioStreamFormat, CaptureHandles, MockAudioBackend};
#[doc(inline)]
pub use dsp::{AlignedFramePair, DspConfig, DualChannelDspProcessor, FRAME_SAMPLES_16KHZ};
#[doc(inline)]
pub use error::AudioError;
#[doc(inline)]
pub use meter::{build_meter_reading, compute_rms_and_peak};
#[doc(inline)]
pub use resampler::MonoResampler;
#[doc(inline)]
pub use ring::{create_audio_ring, AudioRingConsumer, AudioRingProducer};
