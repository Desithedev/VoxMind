//! Dedicated Windows WASAPI COM MTA capture loop and packet draining.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use wasapi::{
    initialize_mta, AudioCaptureClient, AudioClient, BufferInfo, DeviceEnumerator, Direction,
    Handle, SampleType, StreamMode, WasapiError, WaveFormat,
};

use crate::backend::AudioStreamFormat;
use crate::error::AudioError;
use crate::ring::AudioRingProducer;

use super::pcm::{decode_pcm_bytes_into, validate_capture_format};

/// Event wait timeout in milliseconds so loopback silence does not block shutdown.
const EVENT_WAIT_TIMEOUT_MS: u32 = 50;

pub(super) struct CaptureLoopBuffers {
    pub(super) raw_bytes: Vec<u8>,
    pub(super) f32_scratch: Vec<f32>,
}

#[derive(Clone, Copy)]
pub(super) struct CaptureLoopParams {
    pub(super) block_align: usize,
    pub(super) channels: usize,
    pub(super) sample_type: SampleType,
    pub(super) bits_per_sample: u16,
    pub(super) valid_bits_per_sample: u16,
}

pub(super) trait PacketReader {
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
pub(super) enum DrainControl {
    Continue,
    StopStream,
}

pub(super) fn run_capture_thread(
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

pub(super) fn drain_available_packets<R: PacketReader>(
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
