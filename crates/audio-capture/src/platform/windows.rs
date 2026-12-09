//! Windows WASAPI dual-channel capture backend (microphone + shared system loopback).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use core_types::AudioDeviceInfo;
use wasapi::{
    initialize_mta, AudioCaptureClient, AudioClient, BufferInfo, Device, DeviceEnumerator,
    Direction, Handle, SampleType, StreamMode, WasapiError, WaveFormat,
};

use crate::backend::{AudioCaptureBackend, AudioStreamFormat, CaptureHandles};
use crate::error::AudioError;
use crate::ring::{create_audio_ring, AudioRingProducer};

/// Default ring buffer capacity per channel (~2 seconds at 48 kHz stereo).
const DEFAULT_RING_CAPACITY_SAMPLES: usize = 192_000;

/// Event wait timeout in milliseconds so loopback silence does not block shutdown.
const EVENT_WAIT_TIMEOUT_MS: u32 = 50;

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

fn run_capture_thread(
    endpoint_direction: Direction,
    device_id: Option<String>,
    mut producer: AudioRingProducer,
    stop_flag: Arc<AtomicBool>,
    ready_tx: mpsc::SyncSender<Result<AudioStreamFormat, AudioError>>,
) {
    if let Err(err) = initialize_mta().ok() {
        let _ = ready_tx.send(Err(AudioError::StreamInitFailed(format!(
            "COM MTA initialization failed: {err}"
        ))));
        return;
    }

    let setup = init_wasapi_client(endpoint_direction, device_id.as_deref());
    let (audio_client, capture_client, event_handle, wave_fmt) = match setup {
        Ok(parts) => parts,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let sample_type = match wave_fmt.get_subformat() {
        Ok(sample_type) => sample_type,
        Err(err) => {
            let _ = ready_tx.send(Err(AudioError::StreamInitFailed(format!(
                "unsupported WASAPI sample subformat: {err}"
            ))));
            return;
        }
    };
    let bits_per_sample = wave_fmt.get_bitspersample();
    let valid_bits = wave_fmt.get_validbitspersample();
    let valid_bits_per_sample = if valid_bits == 0 {
        bits_per_sample
    } else {
        valid_bits
    };
    let channels = usize::from(wave_fmt.get_nchannels());
    let block_align = wave_fmt.get_blockalign() as usize;
    let stream_format = AudioStreamFormat {
        sample_rate: wave_fmt.get_samplespersec(),
        channels: wave_fmt.get_nchannels(),
    };

    if let Err(err) = validate_capture_format(
        sample_type,
        bits_per_sample,
        valid_bits_per_sample,
        channels,
        block_align,
    ) {
        let _ = ready_tx.send(Err(err));
        return;
    }

    let buffer_frames = match audio_client.get_buffer_size() {
        Ok(frames) => frames as usize,
        Err(err) => {
            let _ = ready_tx.send(Err(AudioError::StreamInitFailed(format!(
                "query WASAPI buffer size: {err}"
            ))));
            return;
        }
    };

    // Pre-allocate packet read and float conversion buffers outside the real-time loop.
    let capacity_frames = buffer_frames.max(8192);
    let Some(raw_byte_cap) = capacity_frames.checked_mul(block_align) else {
        let _ = ready_tx.send(Err(AudioError::StreamInitFailed(
            "WASAPI buffer byte capacity overflow".to_string(),
        )));
        return;
    };
    let Some(f32_cap) = capacity_frames.checked_mul(channels) else {
        let _ = ready_tx.send(Err(AudioError::StreamInitFailed(
            "WASAPI sample scratch capacity overflow".to_string(),
        )));
        return;
    };
    let mut buffers = CaptureLoopBuffers {
        raw_bytes: vec![0_u8; raw_byte_cap],
        f32_scratch: Vec::<f32>::with_capacity(f32_cap),
    };
    let params = CaptureLoopParams {
        block_align,
        channels,
        sample_type,
        bits_per_sample,
        valid_bits_per_sample,
    };

    if let Err(err) = audio_client.start_stream() {
        let _ = ready_tx.send(Err(AudioError::StreamInitFailed(format!(
            "start WASAPI stream: {err}"
        ))));
        return;
    }

    let _ = ready_tx.send(Ok(stream_format));

    capture_loop(
        &capture_client,
        event_handle.as_ref(),
        &stop_flag,
        &mut producer,
        &mut buffers,
        params,
    );

    let _ = audio_client.stop_stream();
    drop(capture_client);
    drop(event_handle);
    drop(audio_client);
}

struct CaptureLoopBuffers {
    raw_bytes: Vec<u8>,
    f32_scratch: Vec<f32>,
}

#[derive(Clone, Copy)]
struct CaptureLoopParams {
    block_align: usize,
    channels: usize,
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
}

fn init_wasapi_client(
    endpoint_direction: Direction,
    device_id: Option<&str>,
) -> Result<(AudioClient, AudioCaptureClient, Option<Handle>, WaveFormat), AudioError> {
    let enumerator = DeviceEnumerator::new()
        .map_err(|err| AudioError::StreamInitFailed(format!("create device enumerator: {err}")))?;

    let device = match device_id {
        Some(id) => {
            let dev = enumerator
                .get_device(id)
                .map_err(|_| AudioError::DeviceNotFound(id.to_string()))?;
            if dev.get_direction() != endpoint_direction {
                return Err(AudioError::DeviceNotFound(id.to_string()));
            }
            dev
        }
        None => enumerator
            .get_default_device(endpoint_direction)
            .map_err(|err| {
                AudioError::DeviceNotFound(format!("default {endpoint_direction:?} device: {err}"))
            })?,
    };

    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|err| AudioError::StreamInitFailed(format!("activate IAudioClient: {err}")))?;
    let wave_fmt = audio_client
        .get_mixformat()
        .map_err(|err| AudioError::StreamInitFailed(format!("get WASAPI mix format: {err}")))?;
    let (default_period, _min_period) = audio_client
        .get_device_period()
        .map_err(|err| AudioError::StreamInitFailed(format!("get WASAPI device period: {err}")))?;

    let buffer_duration_hns = default_period.max(100_000);
    let events_mode = StreamMode::EventsShared {
        autoconvert: false,
        buffer_duration_hns,
    };

    // For system loopback on a Direction::Render device, wasapi::initialize_client
    // requires Direction::Capture + ShareMode::Shared. Try event-driven shared mode first;
    // fall back to PollingShared if the loopback driver rejects EVENTCALLBACK.
    let event_handle = match audio_client.initialize_client(
        &wave_fmt,
        Direction::Capture,
        events_mode,
        None,
    ) {
        Ok(()) => Some(audio_client.set_get_eventhandle().map_err(|err| {
            AudioError::StreamInitFailed(format!("set WASAPI event handle: {err}"))
        })?),
        Err(events_err) if endpoint_direction == Direction::Render => {
            audio_client = device.get_iaudioclient().map_err(|err| {
                AudioError::StreamInitFailed(format!("re-activate IAudioClient: {err}"))
            })?;
            let polling_mode = StreamMode::PollingShared {
                autoconvert: false,
                buffer_duration_hns,
            };
            audio_client
                .initialize_client(&wave_fmt, Direction::Capture, polling_mode, None)
                .map_err(|poll_err| {
                    AudioError::StreamInitFailed(format!(
                        "initialize WASAPI loopback client (events: {events_err}, polling: {poll_err})"
                    ))
                })?;
            None
        }
        Err(err) => {
            return Err(AudioError::StreamInitFailed(format!(
                "initialize WASAPI client: {err}"
            )));
        }
    };

    let capture_client = audio_client
        .get_audiocaptureclient()
        .map_err(|err| AudioError::StreamInitFailed(format!("get capture client: {err}")))?;

    Ok((audio_client, capture_client, event_handle, wave_fmt))
}

trait PacketReader {
    fn next_packet_frames(&self) -> Result<Option<u32>, WasapiError>;
    fn read_packet(&self, buf: &mut [u8]) -> Result<(u32, BufferInfo), WasapiError>;
}

impl PacketReader for AudioCaptureClient {
    fn next_packet_frames(&self) -> Result<Option<u32>, WasapiError> {
        self.get_next_packet_size()
    }

    fn read_packet(&self, buf: &mut [u8]) -> Result<(u32, BufferInfo), WasapiError> {
        self.read_from_device(buf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainControl {
    Continue,
    StopStream,
}

fn validate_capture_format(
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    channels: usize,
    block_align: usize,
) -> Result<(), AudioError> {
    if channels == 0 || block_align == 0 {
        return Err(AudioError::StreamInitFailed(
            "WASAPI reported zero block alignment or channels".to_string(),
        ));
    }
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    if !bits_per_sample.is_multiple_of(8)
        || bytes_per_sample == 0
        || channels.checked_mul(bytes_per_sample) != Some(block_align)
    {
        return Err(AudioError::StreamInitFailed(format!(
            "inconsistent WASAPI block_align={block_align} for channels={channels}, bits={bits_per_sample}"
        )));
    }
    let supported = matches!(
        (sample_type, bits_per_sample, valid_bits_per_sample),
        (SampleType::Float, 32 | 64, _)
            | (SampleType::Int, 8 | 16 | 24, _)
            | (SampleType::Int, 32, 0 | 24 | 32)
    );
    if !supported {
        return Err(AudioError::StreamInitFailed(format!(
            "unsupported WASAPI format: {sample_type:?} {valid_bits_per_sample}/{bits_per_sample} bits"
        )));
    }
    Ok(())
}

fn is_fatal_stream_error(err: &WasapiError) -> bool {
    // Device disconnect/invalidation, audio service shutdown, or invalidated resources
    // return HRESULT errors via WasapiError::Windows; retrying forever would spin.
    matches!(
        err,
        WasapiError::Windows(_) | WasapiError::ClientNotInit | WasapiError::UnsupportedFormat
    )
}

fn capture_loop<R: PacketReader>(
    capture_client: &R,
    event_handle: Option<&Handle>,
    stop_flag: &AtomicBool,
    producer: &mut AudioRingProducer,
    buffers: &mut CaptureLoopBuffers,
    params: CaptureLoopParams,
) {
    while !stop_flag.load(Ordering::Acquire) {
        match event_handle {
            Some(handle) => match handle.wait_for_event(EVENT_WAIT_TIMEOUT_MS) {
                Ok(()) | Err(WasapiError::EventTimeout) => {}
                Err(_) => break,
            },
            None => thread::sleep(std::time::Duration::from_millis(10)),
        }

        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        if drain_available_packets(capture_client, stop_flag, producer, buffers, params)
            == DrainControl::StopStream
        {
            break;
        }
    }
}

fn drain_available_packets<R: PacketReader>(
    capture_client: &R,
    stop_flag: &AtomicBool,
    producer: &mut AudioRingProducer,
    buffers: &mut CaptureLoopBuffers,
    params: CaptureLoopParams,
) -> DrainControl {
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return DrainControl::StopStream;
        }

        let next_frames = match capture_client.next_packet_frames() {
            Ok(Some(frames)) => frames as usize,
            Ok(None) => return DrainControl::Continue,
            Err(err) if is_fatal_stream_error(&err) => return DrainControl::StopStream,
            Err(_) => return DrainControl::Continue,
        };
        if next_frames == 0 {
            return DrainControl::Continue;
        }

        let Some(needed_bytes) = next_frames.checked_mul(params.block_align) else {
            return DrainControl::StopStream;
        };
        if needed_bytes > buffers.raw_bytes.len() {
            // Packet exceeds pre-allocated shared buffer without allocating inside the loop;
            // exit cleanly rather than wedging on the same oversized packet forever.
            return DrainControl::StopStream;
        }

        let (frames_read, info) =
            match capture_client.read_packet(&mut buffers.raw_bytes[..needed_bytes]) {
                Ok(packet) => packet,
                Err(err) if is_fatal_stream_error(&err) => return DrainControl::StopStream,
                Err(_) => return DrainControl::Continue,
            };
        if frames_read == 0 {
            return DrainControl::Continue;
        }

        let Some(sample_count) = (frames_read as usize).checked_mul(params.channels) else {
            return DrainControl::StopStream;
        };
        let Some(bytes_read) = (frames_read as usize).checked_mul(params.block_align) else {
            return DrainControl::StopStream;
        };
        if sample_count > buffers.f32_scratch.capacity() || bytes_read > buffers.raw_bytes.len() {
            return DrainControl::StopStream;
        }

        buffers.f32_scratch.clear();
        if info.flags.silent {
            buffers.f32_scratch.resize(sample_count, 0.0);
        } else {
            decode_pcm_bytes_into(
                &buffers.raw_bytes[..bytes_read],
                params.sample_type,
                params.bits_per_sample,
                params.valid_bits_per_sample,
                &mut buffers.f32_scratch,
            );
        }

        let _ = producer.push_slice_lossy(&buffers.f32_scratch);
    }
}

fn decode_pcm_bytes_into(
    bytes: &[u8],
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    out: &mut Vec<f32>,
) {
    match (sample_type, bits_per_sample, valid_bits_per_sample) {
        (SampleType::Float, 32, _) => {
            for &chunk in bytes.as_chunks::<4>().0 {
                let sample = f32::from_le_bytes(chunk);
                out.push(if sample.is_finite() { sample } else { 0.0 });
            }
        }
        (SampleType::Float, 64, _) => {
            for &chunk in bytes.as_chunks::<8>().0 {
                let sample = f64::from_le_bytes(chunk);
                out.push(if sample.is_finite() {
                    sample as f32
                } else {
                    0.0
                });
            }
        }
        (SampleType::Int, 8, _) => {
            for &byte in bytes {
                out.push((f32::from(byte) - 128.0) / 128.0);
            }
        }
        (SampleType::Int, 16, _) => {
            for &chunk in bytes.as_chunks::<2>().0 {
                let sample = i16::from_le_bytes(chunk);
                out.push(f32::from(sample) / 32_768.0);
            }
        }
        (SampleType::Int, 24, _) => {
            for &chunk in bytes.as_chunks::<3>().0 {
                let signed = (i32::from(chunk[2] as i8) << 16)
                    | (i32::from(chunk[1]) << 8)
                    | i32::from(chunk[0]);
                out.push(signed as f32 / 8_388_608.0);
            }
        }
        (SampleType::Int, 32, 24) => {
            // WASAPI WAVEFORMATEXTENSIBLE 24-in-32 stores valid 24-bit signed audio in MSBs.
            for &chunk in bytes.as_chunks::<4>().0 {
                let raw = i32::from_le_bytes(chunk) >> 8;
                out.push(raw as f32 / 8_388_608.0);
            }
        }
        (SampleType::Int, 32, _) => {
            for &chunk in bytes.as_chunks::<4>().0 {
                let sample = i32::from_le_bytes(chunk);
                out.push((sample as f64 / 2_147_483_648.0) as f32);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::ring::create_audio_ring;

    use super::*;

    struct ScriptedPacketReader {
        steps: std::cell::RefCell<VecDeque<Result<Vec<u8>, WasapiError>>>,
        silent: bool,
        reads: std::cell::Cell<usize>,
        block_align: usize,
    }

    impl PacketReader for ScriptedPacketReader {
        fn next_packet_frames(&self) -> Result<Option<u32>, WasapiError> {
            let steps = self.steps.borrow();
            match steps.front() {
                None => Ok(None),
                Some(Err(err)) => Err(clone_wasapi_error(err)),
                Some(Ok(bytes)) => Ok(Some((bytes.len() / self.block_align) as u32)),
            }
        }

        fn read_packet(&self, buf: &mut [u8]) -> Result<(u32, BufferInfo), WasapiError> {
            self.reads.set(self.reads.get() + 1);
            let step = self
                .steps
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(Vec::new()))?;
            let len = step.len();
            if buf.len() < len {
                return Err(WasapiError::DataLengthTooShort {
                    received: buf.len(),
                    expected: len,
                });
            }
            buf[..len].copy_from_slice(&step);
            let mut info = BufferInfo::none();
            info.flags.silent = self.silent;
            Ok(((len / self.block_align) as u32, info))
        }
    }

    fn clone_wasapi_error(err: &WasapiError) -> WasapiError {
        match err {
            WasapiError::Windows(w) => WasapiError::Windows(w.clone()),
            WasapiError::EventTimeout => WasapiError::EventTimeout,
            WasapiError::ClientNotInit => WasapiError::ClientNotInit,
            _ => WasapiError::UnsupportedFormat,
        }
    }

    #[test]
    fn decode_pcm_supports_8_16_24_packed_24_in_32_32_int_float_and_6ch() {
        let mut out = Vec::with_capacity(32);

        // 16-bit PCM: -32768 -> -1.0, +16384 -> +0.5
        out.clear();
        let mut b16 = Vec::new();
        b16.extend_from_slice(&i16::MIN.to_le_bytes());
        b16.extend_from_slice(&16_384_i16.to_le_bytes());
        decode_pcm_bytes_into(&b16, SampleType::Int, 16, 16, &mut out);
        assert!((out[0] + 1.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);

        // 24-bit packed PCM: -8388608 -> -1.0, +4194304 -> +0.5
        out.clear();
        let b24 = [0x00_u8, 0x00, 0x80, 0x00, 0x00, 0x40];
        decode_pcm_bytes_into(&b24, SampleType::Int, 24, 24, &mut out);
        assert!((out[0] + 1.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);

        // 24-in-32 padded PCM (noisy LSB padding ignored cleanly)
        out.clear();
        let b24_in_32 = [0x55_u8, 0x00, 0x00, 0x40]; // MSB 24 bits = +0x400000 = +0.5
        decode_pcm_bytes_into(&b24_in_32, SampleType::Int, 32, 24, &mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);

        // 32-bit int PCM
        out.clear();
        let mut b32i = Vec::new();
        b32i.extend_from_slice(&i32::MIN.to_le_bytes());
        b32i.extend_from_slice(&1_073_741_824_i32.to_le_bytes());
        decode_pcm_bytes_into(&b32i, SampleType::Int, 32, 32, &mut out);
        assert!((out[0] + 1.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);

        // 32-bit float PCM (including NaN sanitization + 6 channels)
        out.clear();
        let mut b6ch = Vec::new();
        for s in [0.1_f32, -0.2, 0.3, f32::NAN, 0.5, -0.6] {
            b6ch.extend_from_slice(&s.to_le_bytes());
        }
        decode_pcm_bytes_into(&b6ch, SampleType::Float, 32, 32, &mut out);
        assert_eq!(out.len(), 6);
        assert_eq!(out[3], 0.0);
        assert!((out[5] + 0.6).abs() < 1e-6);
    }

    #[test]
    fn validate_capture_format_rejects_mismatched_block_align_or_unsupported_bits() {
        assert!(validate_capture_format(SampleType::Float, 32, 32, 6, 24).is_ok());
        assert!(validate_capture_format(SampleType::Int, 32, 24, 2, 8).is_ok());
        assert!(validate_capture_format(SampleType::Int, 24, 24, 2, 6).is_ok());
        assert!(validate_capture_format(SampleType::Int, 16, 16, 1, 2).is_ok());
        assert!(validate_capture_format(SampleType::Int, 16, 16, 2, 2).is_err());
        assert!(validate_capture_format(SampleType::Int, 12, 12, 2, 3).is_err());
        assert!(validate_capture_format(SampleType::Float, 32, 32, 0, 0).is_err());
    }

    #[test]
    fn drain_packets_exits_gracefully_on_device_invalidation_without_heap_alloc() {
        let (mut producer, mut consumer) = create_audio_ring(1024);
        let stop_flag = AtomicBool::new(false);
        let params = CaptureLoopParams {
            block_align: 24, // 6 channels * 32-bit float
            channels: 6,
            sample_type: SampleType::Float,
            bits_per_sample: 32,
            valid_bits_per_sample: 32,
        };
        let mut buffers = CaptureLoopBuffers {
            raw_bytes: vec![0_u8; 64 * params.block_align],
            f32_scratch: Vec::with_capacity(64 * params.channels),
        };
        let raw_ptr_before = buffers.raw_bytes.as_ptr();
        let scratch_cap_before = buffers.f32_scratch.capacity();

        let mut pkt = Vec::new();
        for s in [0.25_f32, 0.25, 0.25, 0.25, 0.25, 0.25] {
            pkt.extend_from_slice(&s.to_le_bytes());
        }
        let invalidated = WasapiError::ClientNotInit;
        let reader = ScriptedPacketReader {
            steps: std::cell::RefCell::new(VecDeque::from([Ok(pkt), Err(invalidated)])),
            silent: false,
            reads: std::cell::Cell::new(0),
            block_align: params.block_align,
        };

        let control =
            drain_available_packets(&reader, &stop_flag, &mut producer, &mut buffers, params);
        assert_eq!(control, DrainControl::StopStream);
        assert_eq!(reader.reads.get(), 1);
        assert_eq!(buffers.raw_bytes.as_ptr(), raw_ptr_before);
        assert_eq!(buffers.f32_scratch.capacity(), scratch_cap_before);

        let mut popped = Vec::new();
        assert_eq!(consumer.pop_into(&mut popped, 64), 6);

        // Silent packets push zeroed frames without allocation
        let silent_reader = ScriptedPacketReader {
            steps: std::cell::RefCell::new(VecDeque::from([Ok(vec![0xAA_u8; 24])])),
            silent: true,
            reads: std::cell::Cell::new(0),
            block_align: params.block_align,
        };
        let silent_ctrl = drain_available_packets(
            &silent_reader,
            &stop_flag,
            &mut producer,
            &mut buffers,
            params,
        );
        assert_eq!(silent_ctrl, DrainControl::Continue);
        assert_eq!(buffers.raw_bytes.as_ptr(), raw_ptr_before);
        assert_eq!(buffers.f32_scratch.capacity(), scratch_cap_before);
        popped.clear();
        assert_eq!(consumer.pop_into(&mut popped, 64), 6);
        assert!(popped.iter().all(|&s| s == 0.0));
    }

    #[test]
    #[ignore = "requires physical or virtual Windows audio devices"]
    fn test_windows_wasapi_lists_devices_smoke() {
        let backend = WindowsWasapiBackend::new();
        let inputs = backend
            .list_input_devices()
            .expect("enumerate Windows input devices");
        let outputs = backend
            .list_output_devices()
            .expect("enumerate Windows output devices");
        assert!(!inputs.is_empty() || !outputs.is_empty());
    }
}
