//! Dual-channel audio capture, lock-free buffering, and signal metering.

#![warn(missing_docs)]

pub mod backend;
pub mod error;
pub mod meter;
pub mod ring;

#[doc(inline)]
pub use backend::{AudioCaptureBackend, AudioStreamFormat, CaptureHandles, MockAudioBackend};
#[doc(inline)]
pub use error::AudioError;
#[doc(inline)]
pub use meter::{build_meter_reading, compute_rms_and_peak};
#[doc(inline)]
pub use ring::{create_audio_ring, AudioRingConsumer, AudioRingProducer};
