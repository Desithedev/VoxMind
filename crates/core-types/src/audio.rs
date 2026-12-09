//! Shared audio domain types for dual-channel capture and metering.

use serde::{Deserialize, Serialize};
use specta::Type;

/// Identifies which side of the conversation an audio stream or utterance belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerChannel {
    /// Local user microphone channel.
    You,
    /// Remote participant system loopback channel.
    Them,
}

/// Metadata describing an available audio input or output device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AudioDeviceInfo {
    /// Platform-specific device identifier.
    pub id: String,
    /// Human-readable device name.
    pub name: String,
    /// Whether this device is currently the OS default for its direction.
    pub is_default: bool,
    /// Native nominal sample rate in Hz.
    pub sample_rate: u32,
    /// Native channel count.
    pub channels: u16,
}

/// Instantaneous audio signal meter reading for UI level indicators.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct AudioMeterReading {
    /// Channel represented by this reading.
    pub channel: SpeakerChannel,
    /// Root-mean-square signal level in linear scale.
    pub rms: f32,
    /// Peak absolute sample amplitude in linear scale.
    pub peak: f32,
    /// Session-relative timestamp in milliseconds.
    pub timestamp_ms: u64,
}
