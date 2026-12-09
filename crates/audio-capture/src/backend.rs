//! Cross-platform audio capture backend abstraction and mock backend for testing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use core_types::{AudioDeviceInfo, SpeakerChannel};

use crate::error::AudioError;
use crate::ring::{create_audio_ring, AudioRingConsumer, AudioRingProducer};

/// Native stream format reported by a capture device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStreamFormat {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Number of interleaved audio channels.
    pub channels: u16,
}

/// Active capture stream handles returned by [`AudioCaptureBackend::start_capture`].
pub struct CaptureHandles {
    /// Ring buffer consumer carrying raw microphone samples (`You`).
    pub you_rx: AudioRingConsumer,
    /// Native stream format of the microphone source.
    pub you_format: AudioStreamFormat,
    /// Ring buffer consumer carrying raw system loopback samples (`Them`).
    pub them_rx: AudioRingConsumer,
    /// Native stream format of the system loopback source.
    pub them_format: AudioStreamFormat,
    /// Shared shutdown signal; setting this to `true` instructs capture threads to exit.
    pub stop_flag: Arc<AtomicBool>,
}

/// Platform-independent interface for enumerating devices and capturing dual-channel audio.
pub trait AudioCaptureBackend: Send + Sync {
    /// Lists available audio input (microphone) devices.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::StreamInitFailed`] if device enumeration fails.
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>;

    /// Lists available audio output (playback/loopback) devices.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::StreamInitFailed`] if device enumeration fails.
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>;

    /// Starts simultaneous capture of the selected input and output loopback devices.
    ///
    /// Passing `None` for either device identifier selects the OS default device.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AudioError::AlreadyRunning`] if a capture session is already active
    /// - [`AudioError::DeviceNotFound`] if the requested device ID does not exist
    /// - [`AudioError::StreamInitFailed`] if the OS audio client cannot be initialized
    fn start_capture(
        &self,
        input_device_id: Option<&str>,
        output_device_id: Option<&str>,
    ) -> Result<CaptureHandles, AudioError>;

    /// Signals active capture threads to stop and waits for them to join.
    ///
    /// Backends without background threads may keep the default no-op implementation.
    fn stop_capture(&self) {}
}

struct MockCaptureState {
    you_tx: AudioRingProducer,
    you_rx: Option<AudioRingConsumer>,
    them_tx: AudioRingProducer,
    them_rx: Option<AudioRingConsumer>,
    stop_flag: Option<Arc<AtomicBool>>,
}

/// Deterministic in-memory [`AudioCaptureBackend`] for unit and integration tests.
///
/// Allows tests to inject arbitrary sample frames into the `You` and `Them`
/// ring buffers without requiring physical audio hardware.
pub struct MockAudioBackend {
    you_format: AudioStreamFormat,
    them_format: AudioStreamFormat,
    capacity_samples: usize,
    state: Mutex<MockCaptureState>,
}

impl MockAudioBackend {
    /// Creates a new mock backend with the specified stream formats and ring capacity.
    #[must_use]
    pub fn new(
        you_format: AudioStreamFormat,
        them_format: AudioStreamFormat,
        capacity_samples: usize,
    ) -> Self {
        let (you_tx, you_rx) = create_audio_ring(capacity_samples);
        let (them_tx, them_rx) = create_audio_ring(capacity_samples);
        Self {
            you_format,
            them_format,
            capacity_samples,
            state: Mutex::new(MockCaptureState {
                you_tx,
                you_rx: Some(you_rx),
                them_tx,
                them_rx: Some(them_rx),
                stop_flag: None,
            }),
        }
    }

    /// Pushes interleaved `f32` samples into the mock ring buffer for `channel`.
    ///
    /// Returns the number of samples dropped if the ring buffer is full.
    pub fn push_mock_samples(&self, channel: SpeakerChannel, samples: &[f32]) -> usize {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match channel {
            SpeakerChannel::You => guard.you_tx.push_slice_lossy(samples),
            SpeakerChannel::Them => guard.them_tx.push_slice_lossy(samples),
        }
    }
}

impl AudioCaptureBackend for MockAudioBackend {
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        Ok(vec![AudioDeviceInfo {
            id: "mock-input".to_string(),
            name: "Mock Microphone".to_string(),
            is_default: true,
            sample_rate: self.you_format.sample_rate,
            channels: self.you_format.channels,
        }])
    }

    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        Ok(vec![AudioDeviceInfo {
            id: "mock-output".to_string(),
            name: "Mock Loopback".to_string(),
            is_default: true,
            sample_rate: self.them_format.sample_rate,
            channels: self.them_format.channels,
        }])
    }

    fn start_capture(
        &self,
        input_device_id: Option<&str>,
        output_device_id: Option<&str>,
    ) -> Result<CaptureHandles, AudioError> {
        if let Some(id) = input_device_id {
            if id != "mock-input" {
                return Err(AudioError::DeviceNotFound(id.to_string()));
            }
        }
        if let Some(id) = output_device_id {
            if id != "mock-output" {
                return Err(AudioError::DeviceNotFound(id.to_string()));
            }
        }

        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let is_active = guard
            .stop_flag
            .as_ref()
            .is_some_and(|flag| !flag.load(Ordering::Acquire));
        if is_active && guard.you_rx.is_none() {
            return Err(AudioError::AlreadyRunning);
        }

        let (you_rx, them_rx) = match (guard.you_rx.take(), guard.them_rx.take()) {
            (Some(you_rx), Some(them_rx)) => (you_rx, them_rx),
            _ => {
                let (you_tx, you_rx) = create_audio_ring(self.capacity_samples);
                let (them_tx, them_rx) = create_audio_ring(self.capacity_samples);
                guard.you_tx = you_tx;
                guard.them_tx = them_tx;
                (you_rx, them_rx)
            }
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        guard.stop_flag = Some(Arc::clone(&stop_flag));

        Ok(CaptureHandles {
            you_rx,
            you_format: self.you_format,
            them_rx,
            them_format: self.them_format,
            stop_flag,
        })
    }

    fn stop_capture(&self) {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(flag) = &guard.stop_flag {
            flag.store(true, Ordering::Release);
        }
    }
}
