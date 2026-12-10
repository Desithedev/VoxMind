//! Windows WASAPI dual-channel capture backend (microphone + shared system loopback).

mod capture;
mod pcm;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use core_types::AudioDeviceInfo;
use wasapi::{initialize_mta, Device, DeviceEnumerator, Direction};

use crate::backend::{AudioCaptureBackend, AudioStreamFormat, CaptureHandles};
use crate::error::AudioError;
use crate::ring::create_audio_ring;

use self::capture::run_capture_thread;

/// Default ring buffer capacity per channel (~2 seconds at 48 kHz stereo).
const DEFAULT_RING_CAPACITY_SAMPLES: usize = 192_000;

struct ActiveCapture {
    stop_flag: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

/// Windows WASAPI implementation of [`AudioCaptureBackend`].
///
/// Captures the selected microphone (`Direction::Capture`) and system playback
/// loopback (`Direction::Render` initialized with `Direction::Capture` + shared mode)
/// on separate MTA threads using pre-allocated buffers and lock-free SPSC rings.
#[derive(Default)]
pub struct WindowsWasapiBackend {
    active: Mutex<Option<ActiveCapture>>,
}

impl WindowsWasapiBackend {
    /// Creates a new [`WindowsWasapiBackend`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Drop for WindowsWasapiBackend {
    fn drop(&mut self) {
        self.stop_capture();
    }
}

impl AudioCaptureBackend for WindowsWasapiBackend {
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        list_devices_for_direction(Direction::Capture)
    }

    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        list_devices_for_direction(Direction::Render)
    }

    fn start_capture(
        &self,
        input_device_id: Option<&str>,
        output_device_id: Option<&str>,
    ) -> Result<CaptureHandles, AudioError> {
        let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_some() {
            return Err(AudioError::AlreadyRunning);
        }

        let (you_tx, you_rx) = create_audio_ring(DEFAULT_RING_CAPACITY_SAMPLES);
        let (them_tx, them_rx) = create_audio_ring(DEFAULT_RING_CAPACITY_SAMPLES);
        let stop_flag = Arc::new(AtomicBool::new(false));

        let (you_ready_tx, you_ready_rx) =
            mpsc::sync_channel::<Result<AudioStreamFormat, AudioError>>(1);
        let (them_ready_tx, them_ready_rx) =
            mpsc::sync_channel::<Result<AudioStreamFormat, AudioError>>(1);

        let mic_id = input_device_id.map(str::to_owned);
        let mic_stop = Arc::clone(&stop_flag);
        let mic_handle = thread::Builder::new()
            .name("wasapi-mic".to_string())
            .spawn(move || {
                run_capture_thread(Direction::Capture, mic_id, you_tx, mic_stop, you_ready_tx);
            })
            .map_err(|err| AudioError::StreamInitFailed(format!("spawn mic thread: {err}")))?;

        let loopback_id = output_device_id.map(str::to_owned);
        let loopback_stop = Arc::clone(&stop_flag);
        let loopback_handle = match thread::Builder::new()
            .name("wasapi-loopback".to_string())
            .spawn(move || {
                run_capture_thread(
                    Direction::Render,
                    loopback_id,
                    them_tx,
                    loopback_stop,
                    them_ready_tx,
                );
            }) {
            Ok(handle) => handle,
            Err(err) => {
                stop_flag.store(true, Ordering::Release);
                let _ = mic_handle.join();
                return Err(AudioError::StreamInitFailed(format!(
                    "spawn loopback thread: {err}"
                )));
            }
        };

        let you_res = you_ready_rx.recv().unwrap_or_else(|_| {
            Err(AudioError::StreamInitFailed(
                "mic capture thread exited before initialization".to_string(),
            ))
        });
        let them_res = them_ready_rx.recv().unwrap_or_else(|_| {
            Err(AudioError::StreamInitFailed(
                "loopback capture thread exited before initialization".to_string(),
            ))
        });

        let (you_format, them_format) = match (you_res, them_res) {
            (Ok(yf), Ok(tf)) => (yf, tf),
            (Err(err), _) | (_, Err(err)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = mic_handle.join();
                let _ = loopback_handle.join();
                return Err(err);
            }
        };

        *guard = Some(ActiveCapture {
            stop_flag: Arc::clone(&stop_flag),
            threads: vec![mic_handle, loopback_handle],
        });

        Ok(CaptureHandles {
            you_rx,
            you_format,
            them_rx,
            them_format,
            stop_flag,
        })
    }

    fn stop_capture(&self) {
        let active = {
            let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            guard.take()
        };

        if let Some(active) = active {
            active.stop_flag.store(true, Ordering::Release);
            for handle in active.threads {
                let _ = handle.join();
            }
        }
    }
}

fn list_devices_for_direction(direction: Direction) -> Result<Vec<AudioDeviceInfo>, AudioError> {
    // Allow enumeration both on MTA workers and on pre-initialized STA threads.
    let _ = initialize_mta();

    let enumerator = DeviceEnumerator::new()
        .map_err(|err| AudioError::StreamInitFailed(format!("create device enumerator: {err}")))?;
    let default_id = enumerator
        .get_default_device(direction)
        .ok()
        .and_then(|dev| dev.get_id().ok());
    let collection = enumerator
        .get_device_collection(direction)
        .map_err(|err| AudioError::StreamInitFailed(format!("enumerate audio devices: {err}")))?;

    let mut devices = Vec::new();
    for entry in &collection {
        let Ok(device) = entry else {
            continue;
        };
        let Ok(id) = device.get_id() else {
            continue;
        };
        let name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "Unknown Audio Device".to_string());
        let format = query_device_format(&device).unwrap_or(AudioStreamFormat {
            sample_rate: 48_000,
            channels: 2,
        });
        let is_default = default_id.as_deref() == Some(id.as_str());

        devices.push(AudioDeviceInfo {
            id,
            name,
            is_default,
            sample_rate: format.sample_rate,
            channels: format.channels,
        });
    }

    Ok(devices)
}

fn query_device_format(device: &Device) -> Option<AudioStreamFormat> {
    let wave_fmt = device
        .get_device_format()
        .or_else(|_| device.get_iaudioclient()?.get_mixformat())
        .ok()?;

    Some(AudioStreamFormat {
        sample_rate: wave_fmt.get_samplespersec(),
        channels: wave_fmt.get_nchannels(),
    })
}
