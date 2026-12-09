//! High-level dual-channel capture engine coordinating capture backend, DSP thread, meter, and WAV recorder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_types::{AudioMeterReading, SpeakerChannel};
use tokio::sync::mpsc;

use crate::aligner::FRAME_SAMPLES_48KHZ;
use crate::backend::{AudioCaptureBackend, CaptureHandles};
use crate::dsp::{DspConfig, DualChannelDspProcessor};
use crate::error::AudioError;
use crate::meter::build_meter_reading;
use crate::recorder::StereoWavRecorder;

/// Bounded capacity for 16 kHz STT pipeline frames (~2.56 seconds at 10 ms/frame).
const AUDIO_CHANNEL_CAPACITY: usize = 256;

/// Bounded capacity for 50 ms UI level meter readings.
const METER_CHANNEL_CAPACITY: usize = 64;

/// Bounded queue depth (in 10 ms frames) for the stereo WAV writer thread.
const WAV_QUEUE_CAPACITY: usize = 256;

/// Number of 10 ms frames per meter emission window (50 ms).
const METER_WINDOW_FRAMES: usize = 5;

/// Synchronized 16 kHz dual-channel frame produced by [`AudioCaptureEngine`] for STT consumption.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioPipelineFrame {
    /// Monotonic session-relative frame start timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Echo-cancelled, noise-suppressed 16 kHz mono microphone samples (`You`).
    pub you_16khz: Vec<f32>,
    /// Aligned 16 kHz mono system loopback samples (`Them`).
    pub them_16khz: Vec<f32>,
}

/// Cumulative drop counters collected when a capture session stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureStats {
    /// Number of raw microphone samples dropped by the SPSC ring buffer.
    pub you_dropped_samples: u64,
    /// Number of raw loopback samples dropped by the SPSC ring buffer.
    pub them_dropped_samples: u64,
    /// Number of 48 kHz frames dropped by the bounded stereo WAV writer queue.
    pub wav_dropped_frames: u64,
}

/// Running capture session handle providing 16 kHz audio frames, UI meter readings, and clean shutdown.
pub struct CaptureSessionHandle {
    /// Receiver of processed 16 kHz dual-channel frames for `stt-engine`.
    pub audio_rx: mpsc::Receiver<AudioPipelineFrame>,
    /// Receiver of 50 ms RMS/peak meter readings for `You` and `Them`.
    pub meter_rx: mpsc::Receiver<AudioMeterReading>,
    backend: Arc<dyn AudioCaptureBackend>,
    stop_flag: Arc<AtomicBool>,
    dsp_thread: Option<JoinHandle<Result<CaptureStats, AudioError>>>,
}

impl CaptureSessionHandle {
    /// Stops audio capture and DSP processing, finalizes the WAV recording, and returns drop stats.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::DspFailed`], [`AudioError::ResampleFailed`], or
    /// [`AudioError::RecorderFailed`] if the DSP loop or WAV finalization encountered an error.
    pub fn stop(mut self) -> Result<CaptureStats, AudioError> {
        self.shutdown_internal()
    }

    fn shutdown_internal(&mut self) -> Result<CaptureStats, AudioError> {
        self.stop_flag.store(true, Ordering::Release);
        self.backend.stop_capture();
        if let Some(handle) = self.dsp_thread.take() {
            let stats = handle
                .join()
                .map_err(|_| AudioError::DspFailed("audio DSP thread panicked".to_string()))??;
            return Ok(stats);
        }
        Ok(CaptureStats::default())
    }
}

impl Drop for CaptureSessionHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_internal();
    }
}

/// Coordinator that wires an [`AudioCaptureBackend`], [`DualChannelDspProcessor`], and optional [`StereoWavRecorder`].
pub struct AudioCaptureEngine;

impl AudioCaptureEngine {
    /// Starts dual-channel capture, 10 ms clock-aligned DSP processing, metering, and optional WAV recording.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AudioError::AlreadyRunning`] or [`AudioError::DeviceNotFound`] or [`AudioError::StreamInitFailed`]
    ///   if the backend cannot open the capture streams
    /// - [`AudioError::ResampleFailed`] if DSP resampler setup fails
    /// - [`AudioError::RecorderFailed`] if `wav_path` cannot be opened for writing
    pub fn start(
        backend: Arc<dyn AudioCaptureBackend>,
        input_device_id: Option<&str>,
        output_device_id: Option<&str>,
        dsp_cfg: DspConfig,
        wav_path: Option<PathBuf>,
    ) -> Result<CaptureSessionHandle, AudioError> {
        let handles = backend.start_capture(input_device_id, output_device_id)?;
        let dsp =
            match DualChannelDspProcessor::new(handles.you_format, handles.them_format, dsp_cfg) {
                Ok(dsp) => dsp,
                Err(err) => {
                    handles.stop_flag.store(true, Ordering::Release);
                    backend.stop_capture();
                    return Err(err);
                }
            };

        let recorder = match wav_path {
            Some(path) => match StereoWavRecorder::start(&path, WAV_QUEUE_CAPACITY) {
                Ok(rec) => Some(rec),
                Err(err) => {
                    handles.stop_flag.store(true, Ordering::Release);
                    backend.stop_capture();
                    return Err(err);
                }
            },
            None => None,
        };

        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_CHANNEL_CAPACITY);
        let (meter_tx, meter_rx) = mpsc::channel(METER_CHANNEL_CAPACITY);
        let stop_flag = Arc::clone(&handles.stop_flag);

        let dsp_thread = thread::Builder::new()
            .name("audio-dsp".to_string())
            .spawn(move || run_dsp_loop(handles, dsp, recorder, audio_tx, meter_tx))
            .map_err(|err| {
                stop_flag.store(true, Ordering::Release);
                backend.stop_capture();
                AudioError::DspFailed(format!("spawn DSP thread: {err}"))
            })?;

        Ok(CaptureSessionHandle {
            audio_rx,
            meter_rx,
            backend,
            stop_flag,
            dsp_thread: Some(dsp_thread),
        })
    }
}

struct DspLoopState {
    handles: CaptureHandles,
    dsp: DualChannelDspProcessor,
    recorder: Option<StereoWavRecorder>,
    audio_tx: mpsc::Sender<AudioPipelineFrame>,
    meter_tx: mpsc::Sender<AudioMeterReading>,
    you_meter_window: Vec<f32>,
    them_meter_window: Vec<f32>,
    frames_since_meter: usize,
}

impl DspLoopState {
    fn process_and_emit(&mut self, elapsed_ms: u64) -> Result<(), AudioError> {
        let frames = self.dsp.process_tick(
            elapsed_ms,
            &mut self.handles.you_rx,
            &mut self.handles.them_rx,
        )?;

        for frame in frames {
            self.emit_frame(frame);
        }

        Ok(())
    }

    fn flush_and_emit(&mut self) -> Result<(), AudioError> {
        let frames = self.dsp.flush()?;
        for frame in frames {
            self.emit_frame(frame);
        }
        Ok(())
    }

    fn emit_frame(&mut self, frame: crate::dsp::AlignedFramePair) {
        if let Some(rec) = self.recorder.as_ref() {
            let _ = rec.try_push_frame(&frame);
        }

        self.you_meter_window.extend_from_slice(&frame.you_48khz);
        self.them_meter_window.extend_from_slice(&frame.them_48khz);
        self.frames_since_meter += 1;

        if self.frames_since_meter >= METER_WINDOW_FRAMES {
            let _ = self.meter_tx.try_send(build_meter_reading(
                SpeakerChannel::You,
                &self.you_meter_window,
                frame.timestamp_ms,
            ));
            let _ = self.meter_tx.try_send(build_meter_reading(
                SpeakerChannel::Them,
                &self.them_meter_window,
                frame.timestamp_ms,
            ));
            self.you_meter_window.clear();
            self.them_meter_window.clear();
            self.frames_since_meter = 0;
        }

        let _ = self.audio_tx.try_send(AudioPipelineFrame {
            timestamp_ms: frame.timestamp_ms,
            you_16khz: frame.you_16khz.to_vec(),
            them_16khz: frame.them_16khz.to_vec(),
        });
    }
}

fn run_dsp_loop(
    handles: CaptureHandles,
    dsp: DualChannelDspProcessor,
    recorder: Option<StereoWavRecorder>,
    audio_tx: mpsc::Sender<AudioPipelineFrame>,
    meter_tx: mpsc::Sender<AudioMeterReading>,
) -> Result<CaptureStats, AudioError> {
    let start_instant = Instant::now();
    let mut tick_count = 0_u64;
    let mut state = DspLoopState {
        handles,
        dsp,
        recorder,
        audio_tx,
        meter_tx,
        you_meter_window: Vec::with_capacity(FRAME_SAMPLES_48KHZ * METER_WINDOW_FRAMES),
        them_meter_window: Vec::with_capacity(FRAME_SAMPLES_48KHZ * METER_WINDOW_FRAMES),
        frames_since_meter: 0,
    };

    let mut run_result = Ok(());

    while !state.handles.stop_flag.load(Ordering::Acquire) {
        let elapsed_ms = u64::try_from(start_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Err(err) = state.process_and_emit(elapsed_ms) {
            run_result = Err(err);
            break;
        }

        tick_count += 1;
        let next_tick = start_instant + Duration::from_millis(tick_count * 10);
        if let Some(remaining) = next_tick.checked_duration_since(Instant::now()) {
            thread::sleep(remaining);
        }
    }

    // Drain any final queued samples produced right before stop_flag was raised.
    if run_result.is_ok() {
        let elapsed_ms = u64::try_from(start_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
        run_result = state
            .process_and_emit(elapsed_ms)
            .and_then(|()| state.flush_and_emit());
    }

    let wav_dropped_frames = match state.recorder.take() {
        Some(rec) => {
            let dropped = rec.dropped_frames();
            rec.finish()?;
            dropped
        }
        None => 0,
    };

    run_result?;

    Ok(CaptureStats {
        you_dropped_samples: state.handles.you_rx.dropped_samples(),
        them_dropped_samples: state.handles.them_rx.dropped_samples(),
        wav_dropped_frames,
    })
}
