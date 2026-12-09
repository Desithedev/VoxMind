//! Bounded non-blocking stereo WAV recorder (`Left = You`, `Right = Them` at 48 kHz 16-bit PCM).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use hound::{SampleFormat, WavSpec, WavWriter};

use crate::aligner::FRAME_SAMPLES_48KHZ;
use crate::dsp::AlignedFramePair;
use crate::error::AudioError;

struct WavFrame {
    you: [f32; FRAME_SAMPLES_48KHZ],
    them: [f32; FRAME_SAMPLES_48KHZ],
}

/// Writes aligned 48 kHz stereo audio (`Left = You`, `Right = Them`) on a dedicated writer thread.
///
/// Uses a bounded synchronous channel so disk I/O stalls drop frames cleanly without ever
/// blocking the real-time DSP thread.
pub struct StereoWavRecorder {
    path: PathBuf,
    tx: Option<SyncSender<WavFrame>>,
    dropped: Arc<AtomicU64>,
    thread: Option<JoinHandle<Result<(), AudioError>>>,
}

impl StereoWavRecorder {
    /// Opens `path` for writing 48 kHz 16-bit stereo WAV frames and starts the background writer thread.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::RecorderFailed`] if `queue_capacity` is zero, parent directories
    /// cannot be created, the WAV file cannot be opened, or the writer thread fails to spawn.
    pub fn start(path: &Path, queue_capacity: usize) -> Result<Self, AudioError> {
        if queue_capacity == 0 {
            return Err(AudioError::RecorderFailed(
                "WAV recorder queue capacity must be at least 1".to_string(),
            ));
        }
        if path.as_os_str().is_empty() || path.file_name().is_none() || path.is_dir() {
            return Err(AudioError::RecorderFailed(format!(
                "invalid output WAV path: {}",
                path.display()
            )));
        }

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    AudioError::RecorderFailed(format!("create WAV directory: {err}"))
                })?;
            }
        }

        let spec = WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut writer = WavWriter::create(path, spec)
            .map_err(|err| AudioError::RecorderFailed(format!("create WAV file: {err}")))?;

        let (tx, rx) = mpsc::sync_channel::<WavFrame>(queue_capacity);
        let dropped = Arc::new(AtomicU64::new(0));

        let handle = thread::Builder::new()
            .name("wav-writer".to_string())
            .spawn(move || {
                while let Ok(frame) = rx.recv() {
                    for (&you, &them) in frame.you.iter().zip(frame.them.iter()) {
                        writer.write_sample(float_to_i16(you)).map_err(|err| {
                            AudioError::RecorderFailed(format!("write left sample: {err}"))
                        })?;
                        writer.write_sample(float_to_i16(them)).map_err(|err| {
                            AudioError::RecorderFailed(format!("write right sample: {err}"))
                        })?;
                    }
                }
                writer
                    .finalize()
                    .map_err(|err| AudioError::RecorderFailed(format!("finalize WAV: {err}")))?;
                Ok(())
            })
            .map_err(|err| AudioError::RecorderFailed(format!("spawn WAV writer thread: {err}")))?;

        Ok(Self {
            path: path.to_path_buf(),
            tx: Some(tx),
            dropped,
            thread: Some(handle),
        })
    }

    /// Attempts to enqueue one aligned 48 kHz frame pair without blocking.
    ///
    /// Returns `true` if queued, or `false` if the bounded queue is full (incrementing
    /// [`Self::dropped_frames`]).
    pub fn try_push_frame(&self, frame: &AlignedFramePair) -> bool {
        let Some(tx) = self.tx.as_ref() else {
            return false;
        };

        let msg = WavFrame {
            you: frame.you_48khz,
            them: frame.them_48khz,
        };
        match tx.try_send(msg) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Returns the total number of frames dropped due to bounded queue saturation.
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Flushes all queued frames, finalizes the WAV header on disk, and returns the output path.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::RecorderFailed`] if the writer thread encountered a write or
    /// finalization error or exited abnormally.
    pub fn finish(mut self) -> Result<PathBuf, AudioError> {
        drop(self.tx.take());
        if let Some(handle) = self.thread.take() {
            let result = handle.join().map_err(|_| {
                AudioError::RecorderFailed("WAV writer thread panicked".to_string())
            })?;
            result?;
        }
        Ok(self.path.clone())
    }
}

impl Drop for StereoWavRecorder {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn float_to_i16(sample: f32) -> i16 {
    let clean = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (clean * 32_767.0).round() as i16
}
