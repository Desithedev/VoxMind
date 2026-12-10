//! Phase 1 CLI library helpers for model manifest reporting and dual-channel WAV replay.

#![warn(missing_docs)]

pub mod benchmark;

#[doc(inline)]
pub use benchmark::{
    format_benchmark_report, format_full_benchmark_report, run_full_app_benchmark,
    run_phase1_benchmark, CloudSttBenchmarkMetrics, DspBenchmarkMetrics, FullAppBenchmarkReport,
    MetricsBenchmarkMetrics, Phase1BenchmarkReport, ReplayBenchmarkMetrics,
    SherpaDllBenchmarkMetrics, StorageFtsBenchmarkMetrics,
};

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use audio_capture::{
    AudioCaptureBackend, AudioStreamFormat, DspConfig, DualChannelDspProcessor, MockAudioBackend,
};
use core_types::{SpeakerChannel, TranscriptEvent};
use hound::{SampleFormat, WavSpec};
use stt_engine::{
    default_model_manifest, validate_model_dir, ModelManifestEntry, SttError, SttSessionConfig,
    TranscriptionProvider,
};
use tokio::sync::mpsc;

/// Summary metrics and transcript events collected from replaying a stereo WAV file.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayReport {
    /// Transcript events emitted during replay in chronological arrival order.
    pub events: Vec<TranscriptEvent>,
    /// Total duration of the input WAV recording in milliseconds.
    pub audio_duration_ms: u64,
    /// Total wall-clock elapsed duration for DSP and STT replay in milliseconds.
    pub wall_time_ms: u64,
    /// Real-time factor (`wall_time_ms / audio_duration_ms`).
    pub rtf: f64,
    /// Median per-utterance or per-push processing latency in milliseconds.
    pub median_latency_ms: u64,
    /// 95th percentile per-utterance or per-push processing latency in milliseconds.
    pub p95_latency_ms: u64,
}

/// Formats the built-in local model manifest separating commercial MIT defaults from opt-in
/// non-commercial models.
#[must_use]
pub fn format_manifest_table() -> String {
    format_manifest_with_status(None)
}

/// Formats the built-in local model manifest and optionally checks on-disk readiness under
/// `models_dir`.
#[must_use]
pub fn format_manifest_with_status(models_dir: Option<&Path>) -> String {
    let manifest = default_model_manifest();
    let mut mit_entries = Vec::new();
    let mut opt_in_entries = Vec::new();
    for entry in manifest {
        if entry.is_opt_in_non_commercial {
            opt_in_entries.push(entry);
        } else {
            mit_entries.push(entry);
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "=== Local STT Model Manifest ===");
    if let Some(dir) = models_dir {
        let _ = writeln!(out, "Models directory: {}", dir.display());
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[DEFAULT COMMERCIAL-SAFE (MIT)]");
    write_manifest_section(&mut out, &mit_entries, models_dir);
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "[OPT-IN NON-COMMERCIAL (DISABLED BY DEFAULT - EXPLICIT LICENSE ACCEPTANCE REQUIRED)]"
    );
    let _ = writeln!(
        out,
        "WARNING: Models below carry NON-COMMERCIAL licenses and require --accept-non-commercial."
    );
    write_manifest_section(&mut out, &opt_in_entries, models_dir);

    out
}

fn write_manifest_section(
    out: &mut String,
    entries: &[ModelManifestEntry],
    models_dir: Option<&Path>,
) {
    let has_dir = models_dir.is_some();
    if has_dir {
        let _ = writeln!(
            out,
            "{:<36} | {:<44} | {:>9} | {:<14} | Source Repo",
            "ID", "License", "Size (MB)", "Status"
        );
        let _ = writeln!(out, "{}", "-".repeat(136));
    } else {
        let _ = writeln!(
            out,
            "{:<36} | {:<44} | {:>9} | Source Repo",
            "ID", "License", "Size (MB)"
        );
        let _ = writeln!(out, "{}", "-".repeat(119));
    }

    for entry in entries {
        let size_mb = entry.approx_size_bytes as f64 / 1_000_000.0;
        if let Some(dir) = models_dir {
            let status = match validate_model_dir(entry, dir, true) {
                Ok(_) => "READY",
                Err(SttError::ModelFileMissing { .. }) => "MISSING",
                Err(SttError::ModelFileEmpty { .. }) => "EMPTY_FILE",
                Err(SttError::InvalidModelPath { .. }) => "INVALID_PATH",
                Err(SttError::ModelChecksumMismatch { .. }) => "BAD_CHECKSUM",
                Err(_) => "ERROR",
            };
            let _ = writeln!(
                out,
                "{:<36} | {:<44} | {:>9.1} | {:<14} | {}",
                entry.id,
                entry.license.as_str(),
                size_mb,
                status,
                entry.source_repo
            );
        } else {
            let _ = writeln!(
                out,
                "{:<36} | {:<44} | {:>9.1} | {}",
                entry.id,
                entry.license.as_str(),
                size_mb,
                entry.source_repo
            );
        }
        let files = entry
            .files
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "  files: {files}");
    }
}

/// Formats a single [`TranscriptEvent`] as `[MM:SS] [Ban/Ho] (partial/final): <text>`.
#[must_use]
pub fn format_transcript_line(event: &TranscriptEvent) -> String {
    let total_secs = event.start_ms / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    let speaker = match event.channel {
        SpeakerChannel::You => "Ban",
        SpeakerChannel::Them => "Ho",
    };
    let stage = if event.is_final { "final" } else { "partial" };
    format!(
        "[{mins:02}:{secs:02}] [{speaker}] ({stage}): {}",
        event.text
    )
}

/// Validates that an output WAV file path is non-empty, has a file name, and is not a directory.
///
/// # Errors
///
/// Returns an error if `path` is empty, lacks a file name, or points to an existing directory.
pub fn validate_output_wav_path(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty() && path.file_name().is_some(),
        "invalid output WAV file path: {}",
        path.display()
    );
    ensure!(
        !path.is_dir(),
        "output WAV path points to an existing directory: {}",
        path.display()
    );
    Ok(())
}

/// Formats the benchmark summary table for a completed [`ReplayReport`].
#[must_use]
pub fn format_replay_summary(report: &ReplayReport) -> String {
    let final_count = report.events.iter().filter(|e| e.is_final).count();
    let partial_count = report.events.len().saturating_sub(final_count);

    let mut out = String::new();
    let _ = writeln!(out, "=== Replay Benchmark Summary ===");
    let _ = writeln!(out, "audio_duration_ms  : {}", report.audio_duration_ms);
    let _ = writeln!(out, "wall_time_ms       : {}", report.wall_time_ms);
    let _ = writeln!(out, "RTF                : {:.4}", report.rtf);
    let _ = writeln!(out, "median_latency_ms  : {}", report.median_latency_ms);
    let _ = writeln!(out, "p95_latency_ms     : {}", report.p95_latency_ms);
    let _ = writeln!(
        out,
        "events             : {} total ({final_count} final, {partial_count} partial)",
        report.events.len()
    );
    out
}

/// Replays a 2-channel stereo WAV file (`Left = You`, `Right = Them`) through [`MockAudioBackend`],
/// [`DualChannelDspProcessor`], and the given [`TranscriptionProvider`].
///
/// # Errors
///
/// Returns an error if:
/// - `wav_path` cannot be opened or is not a valid 2-channel PCM/float WAV file
/// - Mock capture or `DualChannelDspProcessor` initialization or processing fails
/// - `provider.start`, `provider.push_audio`, or `provider.stop` fails
pub async fn replay_stereo_wav_with_provider(
    wav_path: &Path,
    dsp_cfg: DspConfig,
    provider: &mut dyn TranscriptionProvider,
    session_cfg: SttSessionConfig,
) -> Result<ReplayReport> {
    let (report, _) =
        replay_stereo_wav_with_timings(wav_path, dsp_cfg, provider, session_cfg).await?;
    Ok(report)
}

pub(crate) struct ReplayTimings {
    pub(crate) push_latencies_ns: Vec<u64>,
    pub(crate) inference_latencies_us: Vec<u64>,
}

pub(crate) async fn replay_stereo_wav_with_timings(
    wav_path: &Path,
    dsp_cfg: DspConfig,
    provider: &mut dyn TranscriptionProvider,
    session_cfg: SttSessionConfig,
) -> Result<(ReplayReport, ReplayTimings)> {
    let (sample_rate, you_samples, them_samples) = read_stereo_wav(wav_path)?;
    let total_frames = you_samples.len();
    let audio_duration_ms = (total_frames as u64).saturating_mul(1_000) / u64::from(sample_rate);

    let stream_format = AudioStreamFormat {
        sample_rate,
        channels: 1,
    };
    let chunk_frames = (sample_rate as usize / 20).max(1);
    let ring_capacity = (chunk_frames * 8).max(48_000);

    let backend = MockAudioBackend::new(stream_format, stream_format, ring_capacity);
    let mut handles = backend
        .start_capture(None, None)
        .context("failed to initialize mock audio backend")?;
    let mut dsp = DualChannelDspProcessor::new(stream_format, stream_format, dsp_cfg)
        .context("failed to initialize dual-channel DSP processor")?;

    let event_rx = provider
        .start("phase1-cli-replay", session_cfg)
        .await
        .context("failed to start transcription provider")?;

    let wall_start = Instant::now();
    let mut collector = ReplayCollector {
        provider,
        event_rx,
        events: Vec::new(),
        inference_latencies_ms: Vec::new(),
        inference_latencies_us: Vec::new(),
        push_latencies_ms: Vec::new(),
        push_latencies_ns: Vec::new(),
    };

    let mut offset = 0usize;
    while offset < total_frames {
        let end = (offset + chunk_frames).min(total_frames);
        let dropped_you = backend.push_mock_samples(SpeakerChannel::You, &you_samples[offset..end]);
        let dropped_them =
            backend.push_mock_samples(SpeakerChannel::Them, &them_samples[offset..end]);
        ensure!(
            dropped_you == 0 && dropped_them == 0,
            "mock ring buffer dropped samples during WAV replay (you={dropped_you}, them={dropped_them})"
        );

        let elapsed_ms = (end as u64).saturating_mul(1_000) / u64::from(sample_rate);
        let frames = dsp
            .process_tick(elapsed_ms, &mut handles.you_rx, &mut handles.them_rx)
            .context("DSP processing failed during WAV replay")?;

        collector.push_frames(&frames).await?;

        offset = end;
    }

    // Flush any remaining filter delay inside the 48 kHz -> 16 kHz FFT resamplers.
    let flush_tail_samples = ((sample_rate as usize) * 3 / 100).max(1);
    let silence = vec![0.0_f32; flush_tail_samples];
    let _ = backend.push_mock_samples(SpeakerChannel::You, &silence);
    let _ = backend.push_mock_samples(SpeakerChannel::Them, &silence);
    let flush_frames = dsp
        .process_tick(
            audio_duration_ms.saturating_add(40),
            &mut handles.you_rx,
            &mut handles.them_rx,
        )
        .context("DSP tail flush failed during WAV replay")?;
    collector.push_frames(&flush_frames).await?;
    let dsp_tail = dsp
        .flush()
        .context("DSP final flush failed during WAV replay")?;
    collector.push_frames(&dsp_tail).await?;
    collector.finish().await?;

    backend.stop_capture();

    let wall_time_ms = duration_to_ms(wall_start.elapsed());
    let rtf = if audio_duration_ms == 0 {
        0.0
    } else {
        wall_time_ms as f64 / audio_duration_ms as f64
    };

    let latency_samples = if collector.inference_latencies_ms.is_empty() {
        &mut collector.push_latencies_ms
    } else {
        &mut collector.inference_latencies_ms
    };
    let median_latency_ms = percentile_ms(latency_samples, 50);
    let p95_latency_ms = percentile_ms(latency_samples, 95);

    Ok((
        ReplayReport {
            events: collector.events,
            audio_duration_ms,
            wall_time_ms,
            rtf,
            median_latency_ms,
            p95_latency_ms,
        },
        ReplayTimings {
            push_latencies_ns: collector.push_latencies_ns,
            inference_latencies_us: collector.inference_latencies_us,
        },
    ))
}

struct ReplayCollector<'a> {
    provider: &'a mut dyn TranscriptionProvider,
    event_rx: mpsc::Receiver<TranscriptEvent>,
    events: Vec<TranscriptEvent>,
    inference_latencies_ms: Vec<u64>,
    inference_latencies_us: Vec<u64>,
    push_latencies_ms: Vec<u64>,
    push_latencies_ns: Vec<u64>,
}

impl ReplayCollector<'_> {
    async fn push_frames(&mut self, frames: &[audio_capture::AlignedFramePair]) -> Result<()> {
        for frame in frames {
            self.push_channel_frame(SpeakerChannel::You, frame.timestamp_ms, &frame.you_16khz)
                .await?;
            self.push_channel_frame(SpeakerChannel::Them, frame.timestamp_ms, &frame.them_16khz)
                .await?;
        }
        Ok(())
    }

    async fn push_channel_frame(
        &mut self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<()> {
        let start = Instant::now();
        let before = self.events.len();
        self.provider
            .push_audio(channel, timestamp_ms, samples_16khz)
            .await
            .with_context(|| format!("failed to push {:?} audio at {timestamp_ms} ms", channel))?;
        self.drain_available();
        let elapsed = start.elapsed();
        let elapsed_ms = duration_to_ms(elapsed);
        let elapsed_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let elapsed_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.push_latencies_ns.push(elapsed_ns);
        if self.events.len() > before {
            self.inference_latencies_ms.push(elapsed_ms);
            self.inference_latencies_us.push(elapsed_us);
        } else {
            self.push_latencies_ms.push(elapsed_ms);
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<()> {
        self.drain_available();

        let stop_start = Instant::now();
        let before_stop = self.events.len();
        self.provider
            .stop()
            .await
            .context("failed to stop transcription provider")?;
        while let Some(ev) = self.event_rx.recv().await {
            self.events.push(ev);
        }
        if self.events.len() > before_stop {
            let stop_elapsed = stop_start.elapsed();
            self.inference_latencies_ms
                .push(duration_to_ms(stop_elapsed));
            self.inference_latencies_us
                .push(u64::try_from(stop_elapsed.as_micros()).unwrap_or(u64::MAX));
        }
        Ok(())
    }

    fn drain_available(&mut self) {
        while let Ok(ev) = self.event_rx.try_recv() {
            self.events.push(ev);
        }
    }
}

fn read_stereo_wav(wav_path: &Path) -> Result<(u32, Vec<f32>, Vec<f32>)> {
    let mut reader = hound::WavReader::open(wav_path)
        .with_context(|| format!("failed to open WAV file {}", wav_path.display()))?;
    let spec = reader.spec();
    validate_stereo_spec(wav_path, spec)?;

    let file_len_bytes = std::fs::metadata(wav_path)
        .with_context(|| format!("failed to inspect WAV file {}", wav_path.display()))?
        .len();
    let bytes_per_sample = u64::from(spec.bits_per_sample.div_ceil(8)).max(1);
    let bytes_per_stereo_frame = bytes_per_sample.saturating_mul(2);
    let max_frames_in_file =
        usize::try_from(file_len_bytes / bytes_per_stereo_frame).unwrap_or(usize::MAX);
    let total_samples = usize::try_from(reader.len()).unwrap_or(0);
    let per_channel_cap = (total_samples / 2).min(max_frames_in_file);
    let mut you = Vec::with_capacity(per_channel_cap);
    let mut them = Vec::with_capacity(per_channel_cap);

    match spec.sample_format {
        SampleFormat::Float => {
            ensure!(
                spec.bits_per_sample == 32,
                "unsupported float WAV bit depth {} in {}",
                spec.bits_per_sample,
                wav_path.display()
            );
            for (idx, sample) in reader.samples::<f32>().enumerate() {
                let value = sample.with_context(|| {
                    format!(
                        "failed to read float sample {idx} from {}",
                        wav_path.display()
                    )
                })?;
                let clean = if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                if idx % 2 == 0 {
                    you.push(clean);
                } else {
                    them.push(clean);
                }
            }
        }
        SampleFormat::Int => {
            ensure!(
                (1..=32).contains(&spec.bits_per_sample),
                "unsupported integer WAV bit depth {} in {}",
                spec.bits_per_sample,
                wav_path.display()
            );
            let scale = 1.0_f32 / ((1_u64 << (spec.bits_per_sample - 1)) as f32);
            for (idx, sample) in reader.samples::<i32>().enumerate() {
                let raw = sample.with_context(|| {
                    format!(
                        "failed to read PCM sample {idx} from {}",
                        wav_path.display()
                    )
                })?;
                let normalized = ((raw as f32) * scale).clamp(-1.0, 1.0);
                if idx % 2 == 0 {
                    you.push(normalized);
                } else {
                    them.push(normalized);
                }
            }
        }
    }

    let aligned_len = you.len().min(them.len());
    you.truncate(aligned_len);
    them.truncate(aligned_len);

    Ok((spec.sample_rate, you, them))
}

fn validate_stereo_spec(wav_path: &Path, spec: WavSpec) -> Result<()> {
    ensure!(
        spec.channels == 2,
        "expected a 2-channel stereo WAV (Left=You, Right=Them), found {} channel(s) in {}",
        spec.channels,
        wav_path.display()
    );
    ensure!(
        spec.sample_rate >= 100,
        "WAV sample rate {} Hz is too low in {}",
        spec.sample_rate,
        wav_path.display()
    );
    if spec.sample_format == SampleFormat::Float && spec.bits_per_sample != 32 {
        bail!(
            "unsupported float WAV bit depth {} in {}",
            spec.bits_per_sample,
            wav_path.display()
        );
    }
    Ok(())
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn percentile_ms(samples: &mut [u64], percentile: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let idx = (samples.len().saturating_mul(percentile))
        .div_ceil(100)
        .saturating_sub(1)
        .min(samples.len() - 1);
    samples[idx]
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn manifest_table_contains_mit_and_non_commercial_sections_without_middle_dot() {
        let table = format_manifest_table();
        assert!(table.contains("DEFAULT COMMERCIAL-SAFE (MIT)"));
        assert!(table.contains("moonshine-streaming-tiny-vi"));
        assert!(table.contains("OPT-IN NON-COMMERCIAL"));
        assert!(table.contains("NON-COMMERCIAL"));
        assert!(!table.contains('\u{00B7}'));
    }

    #[test]
    fn manifest_with_dir_reports_missing_and_ready_status() {
        let dir = tempdir().expect("tempdir");
        let silero_dir = dir.path().join("silero-vad");
        std::fs::create_dir_all(&silero_dir).expect("mkdir");
        std::fs::write(silero_dir.join("silero_vad.onnx"), b"stub").expect("write");

        let table = format_manifest_with_status(Some(dir.path()));
        assert!(table.contains("READY"));
        assert!(table.contains("MISSING"));
    }

    #[test]
    fn transcript_line_and_summary_format_cleanly() {
        let ev = TranscriptEvent {
            session_id: "s1".to_string(),
            segment_id: 1,
            channel: SpeakerChannel::You,
            text: "Xin chao".to_string(),
            is_final: true,
            start_ms: 65_000,
            end_ms: 67_000,
            language: "vi".to_string(),
            engine: "moonshine-streaming-vi".to_string(),
        };
        assert_eq!(
            format_transcript_line(&ev),
            "[01:05] [Ban] (final): Xin chao"
        );

        let them_ev = TranscriptEvent {
            channel: SpeakerChannel::Them,
            is_final: false,
            start_ms: 5_000,
            ..ev.clone()
        };
        assert_eq!(
            format_transcript_line(&them_ev),
            "[00:05] [Ho] (partial): Xin chao"
        );

        let summary = format_replay_summary(&ReplayReport {
            events: vec![ev, them_ev],
            audio_duration_ms: 1000,
            wall_time_ms: 250,
            rtf: 0.25,
            median_latency_ms: 40,
            p95_latency_ms: 90,
        });
        assert!(summary.contains("0.2500"));
        assert!(summary.contains("1 final, 1 partial"));
        assert!(!summary.contains('\u{00B7}'));
    }

    #[test]
    fn percentile_computes_median_and_p95_safely() {
        assert_eq!(percentile_ms(&mut [], 50), 0);
        let mut data = vec![100, 10, 50, 20, 40, 30, 80, 70, 60, 90];
        assert_eq!(percentile_ms(&mut data, 50), 50);
        assert_eq!(percentile_ms(&mut data, 95), 100);
    }

    #[test]
    fn read_stereo_wav_rejects_mono_input() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("mono.wav");
        let spec = WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).expect("create mono wav");
        writer.write_sample(0_i16).expect("write");
        writer.finalize().expect("finalize");

        let err = read_stereo_wav(&path).unwrap_err();
        assert!(err.to_string().contains("2-channel stereo WAV"));
    }
}
