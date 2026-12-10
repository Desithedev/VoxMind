//! Reproducible Phase 1 release benchmarks for dual-channel DSP, WAV replay + `LocalSttProvider`,
//! and `sherpa-onnx` shared DLL / Silero VAD execution.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use audio_capture::{
    create_audio_ring, AudioStreamFormat, DspConfig, DualChannelDspProcessor, FRAME_SAMPLES_48KHZ,
};
use core_types::{
    ActionItem, CloudSttProviderKind, KeyPointItem, LanguageMode, SpeakerChannel, SttMode,
    SummaryDocument, TranscriptEvent, VietnameseLocalPipeline,
};
use futures_util::{SinkExt, StreamExt};
use hound::{SampleFormat, WavSpec, WavWriter};
use live_agent::{MetricsConfig, MetricsEngine};
use serde_json::json;
use storage_export::{MeetingRepository, NewMeeting};
use stt_engine::{
    f32_to_pcm16_le, onnxruntime_version, sherpa_onnx_version, AutoFallbackSttProvider,
    CloudConnectionHealth, CloudSttConfig, CloudWsSttProvider, LocalAsrBackend, LocalSttBuilder,
    LocalSttProvider, SherpaSileroVad, SttError, SttSessionConfig, TranscriptionProvider,
    VadSegment, VadSegmenter,
};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

use crate::replay_stereo_wav_with_timings;

const SAMPLE_RATE_48K: usize = 48_000;
const SAMPLE_RATE_16K: usize = 16_000;
const CHUNK_10MS_16K: usize = 160;

/// Measured performance and echo-attenuation metrics for [`DualChannelDspProcessor`].
#[derive(Debug, Clone, PartialEq)]
pub struct DspBenchmarkMetrics {
    /// Total simulated audio duration in milliseconds.
    pub audio_duration_ms: u64,
    /// Measured wall-clock duration in milliseconds.
    pub wall_time_ms: u64,
    /// Measured wall-clock duration in microseconds.
    pub wall_time_us: u64,
    /// Real-time factor (`wall_time / audio_duration`).
    pub rtf: f64,
    /// Total aligned 10 ms frame pairs emitted.
    pub frames_emitted: usize,
    /// Total 48 kHz samples processed per channel.
    pub samples_processed_per_channel: usize,
    /// Processing throughput in 48 kHz samples per second per channel.
    pub throughput_samples_per_sec: f64,
    /// Steady-state root-mean-square amplitude of the raw 10 ms speaker bleed at the microphone.
    pub input_bleed_rms: f64,
    /// Steady-state root-mean-square amplitude of the `You` channel after full DSP (`AEC3+NS+AGC2`).
    pub output_you_rms: f64,
    /// Measured steady-state echo attenuation in decibels (`20 * log10(input_rms / output_rms)`).
    pub echo_attenuation_db: f64,
    /// Steady-state echo attenuation in decibels with AEC3 isolated (`NS=false, AGC2=false`).
    pub aec_isolated_attenuation_db: f64,
}

/// Measured throughput and latency metrics for `replay-wav` through DSP + [`LocalSttProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayBenchmarkMetrics {
    /// Total WAV audio duration in milliseconds.
    pub audio_duration_ms: u64,
    /// Measured wall-clock duration in milliseconds.
    pub wall_time_ms: u64,
    /// Real-time factor (`wall_time / audio_duration`).
    pub rtf: f64,
    /// Total 10 ms stereo frames replayed.
    pub frames_replayed: usize,
    /// Total transcript events emitted across both channels.
    pub events_emitted: usize,
    /// Median per-push / per-utterance latency reported by `ReplayReport` in milliseconds.
    pub median_latency_ms: u64,
    /// 95th percentile per-push / per-utterance latency reported by `ReplayReport` in milliseconds.
    pub p95_latency_ms: u64,
    /// Median end-to-end replay per-push latency measured in nanoseconds.
    pub median_push_ns: u64,
    /// 95th percentile end-to-end replay per-push latency measured in nanoseconds.
    pub p95_push_ns: u64,
    /// Median utterance decode + event dispatch latency measured in microseconds.
    pub median_utterance_us: u64,
    /// 95th percentile utterance decode + event dispatch latency measured in microseconds.
    pub p95_utterance_us: u64,
}

/// Measured `sherpa-onnx` shared DLL load status and optional real Silero VAD throughput.
#[derive(Debug, Clone, PartialEq)]
pub struct SherpaDllBenchmarkMetrics {
    /// Version string reported by `sherpa_onnx::version()`.
    pub sherpa_onnx_version: String,
    /// Version string reported by `sherpa_onnx::onnxruntime_version()`.
    pub onnxruntime_version: String,
    /// Whether a real `silero_vad.onnx` model was found and benchmarked.
    pub silero_vad_benchmarked: bool,
    /// Resolved path of the `silero_vad.onnx` model if benchmarked.
    pub silero_vad_model_path: Option<String>,
    /// Simulated 16 kHz audio duration pushed through Silero VAD in milliseconds.
    pub silero_vad_audio_duration_ms: u64,
    /// Measured wall-clock time for Silero VAD inference in milliseconds.
    pub silero_vad_wall_time_ms: u64,
    /// Measured wall-clock time for Silero VAD inference in microseconds.
    pub silero_vad_wall_time_us: u64,
    /// Real-time factor for real Silero VAD inference, if benchmarked.
    pub silero_vad_rtf: Option<f64>,
    /// Number of speech segments detected by real Silero VAD, if benchmarked.
    pub silero_vad_segments_detected: usize,
}

/// Complete reproducible benchmark report covering DSP, WAV replay + STT, and `sherpa-onnx`.
#[derive(Debug, Clone, PartialEq)]
pub struct Phase1BenchmarkReport {
    /// Whether the binary was compiled with debug assertions disabled (`--release` optimization).
    pub is_release_build: bool,
    /// Dual-channel `sonora` DSP + resampler benchmark metrics.
    pub dsp: DspBenchmarkMetrics,
    /// Stereo WAV replay through DSP + `LocalSttProvider` metrics.
    pub replay: ReplayBenchmarkMetrics,
    /// Shared `sherpa-onnx` DLL and Silero VAD metrics.
    pub sherpa: SherpaDllBenchmarkMetrics,
}

/// Measured throughput for `live-agent`'s deterministic [`MetricsEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsBenchmarkMetrics {
    /// Total 10 ms dual-channel VAD frames processed.
    pub vad_frames: usize,
    /// Total finalized transcript ticks processed.
    pub transcript_ticks: usize,
    /// Total measured wall-clock time in microseconds.
    pub wall_time_us: u64,
    /// Total measured wall-clock time in milliseconds.
    pub wall_time_ms: f64,
    /// Average wall-clock time per VAD frame in microseconds.
    pub us_per_frame: f64,
    /// Sustained throughput in VAD frames per second.
    pub frames_per_sec: f64,
    /// Deterministic overlap count observed across the simulated call.
    pub overlaps_detected: u32,
}

/// Measured throughput and latency for `stt-engine` Cloud WS streaming and Auto-Fallback.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudSttBenchmarkMetrics {
    /// Total `f32` audio samples converted via [`stt_engine::f32_to_pcm16_le`].
    pub pcm16_samples: usize,
    /// Wall-clock duration for PCM16 conversion in microseconds.
    pub pcm16_wall_time_us: u64,
    /// Throughput of `f32_to_pcm16_le` in samples per second.
    pub pcm16_samples_per_sec: f64,
    /// Real-time multiplier (`pcm16_samples_per_sec / 16_000`).
    pub pcm16_realtime_x: f64,
    /// Total dual-channel transcript events round-tripped over loopback WebSocket.
    pub ws_events_received: usize,
    /// Median loopback Cloud WS push-to-transcript round-trip latency in microseconds.
    pub ws_median_latency_us: u64,
    /// 95th percentile loopback Cloud WS push-to-transcript round-trip latency in microseconds.
    pub ws_p95_latency_us: u64,
    /// Measured failover switchover latency (from `DegradedExceeded` trigger to Local active) in microseconds.
    pub fallback_switchover_us: u64,
    /// Measured failover switchover latency in milliseconds.
    pub fallback_switchover_ms: f64,
    /// Whether buffered outage audio replayed cleanly with strictly monotonic `segment_id`.
    pub fallback_replay_monotonic: bool,
}

/// Measured SQLite WAL + FTS5 full-text search latency for `storage-export`.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageFtsBenchmarkMetrics {
    /// Number of meetings indexed in the benchmark corpus.
    pub corpus_meetings: usize,
    /// Total finalized transcript segments indexed in the benchmark corpus.
    pub corpus_segments: usize,
    /// Number of FTS5 search queries executed.
    pub queries_executed: usize,
    /// Median FTS5 query latency in microseconds.
    pub median_query_us: u64,
    /// 95th percentile FTS5 query latency in microseconds.
    pub p95_query_us: u64,
    /// Maximum FTS5 query latency in microseconds.
    pub max_query_us: u64,
    /// Median FTS5 query latency in milliseconds.
    pub median_query_ms: f64,
    /// 95th percentile FTS5 query latency in milliseconds.
    pub p95_query_ms: f64,
}

/// Complete reproducible full-app release benchmark report across all 4 core subsystems.
#[derive(Debug, Clone, PartialEq)]
pub struct FullAppBenchmarkReport {
    /// Phase 1 audio-capture DSP, replay-wav, and `sherpa-onnx` / Silero VAD metrics.
    pub phase1: Phase1BenchmarkReport,
    /// Deterministic `live-agent` [`MetricsEngine`] throughput metrics.
    pub live_metrics: MetricsBenchmarkMetrics,
    /// `stt-engine` PCM16, loopback Cloud WS, and Auto-Fallback switchover metrics.
    pub cloud_stt: CloudSttBenchmarkMetrics,
    /// `storage-export` SQLite WAL + FTS5 full-text search latency metrics.
    pub storage_fts: StorageFtsBenchmarkMetrics,
}

/// Runs the full-app reproducible benchmark suite across `audio-capture`, `live-agent`,
/// `stt-engine`, and `storage-export`.
///
/// # Errors
///
/// Returns an error if any subsystem benchmark fails initialization or verification.
pub async fn run_full_app_benchmark(
    dsp_seconds: u64,
    replay_seconds: u64,
    silero_vad_model: Option<&Path>,
    metrics_frames: usize,
    corpus_meetings: usize,
) -> Result<FullAppBenchmarkReport> {
    ensure!(metrics_frames >= 100, "metrics_frames must be at least 100");
    ensure!(corpus_meetings >= 5, "corpus_meetings must be at least 5");

    let phase1 = run_phase1_benchmark(dsp_seconds, replay_seconds, silero_vad_model).await?;
    let live_metrics = benchmark_live_metrics_engine(metrics_frames);
    let cloud_stt = benchmark_cloud_stt_and_fallback().await?;
    let storage_fts = benchmark_storage_fts5(corpus_meetings).await?;

    Ok(FullAppBenchmarkReport {
        phase1,
        live_metrics,
        cloud_stt,
        storage_fts,
    })
}

/// Formats [`FullAppBenchmarkReport`] as a deterministic plain-ASCII report (zero `U+00B7`).
#[must_use]
pub fn format_full_benchmark_report(report: &FullAppBenchmarkReport) -> String {
    let mut out = format_benchmark_report(&report.phase1);
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "[4] live-agent MetricsEngine (deterministic VAD + transcript ticks)"
    );
    let _ = writeln!(
        out,
        "  vad_frames                  : {}",
        report.live_metrics.vad_frames
    );
    let _ = writeln!(
        out,
        "  transcript_ticks            : {}",
        report.live_metrics.transcript_ticks
    );
    let _ = writeln!(
        out,
        "  wall_time_ms                : {:.3} ms ({} us)",
        report.live_metrics.wall_time_ms, report.live_metrics.wall_time_us
    );
    let _ = writeln!(
        out,
        "  avg_us_per_frame            : {:.4} us/frame",
        report.live_metrics.us_per_frame
    );
    let _ = writeln!(
        out,
        "  throughput_frames_per_sec   : {:.0} frames/s",
        report.live_metrics.frames_per_sec
    );
    let _ = writeln!(
        out,
        "  overlaps_detected           : {}",
        report.live_metrics.overlaps_detected
    );
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "[5] stt-engine Cloud WS Streaming & Auto-Fallback Switchover"
    );
    let _ = writeln!(
        out,
        "  pcm16_samples               : {} (60s @ 16 kHz)",
        report.cloud_stt.pcm16_samples
    );
    let _ = writeln!(
        out,
        "  pcm16_wall_time_us          : {} us ({:.2} ms)",
        report.cloud_stt.pcm16_wall_time_us,
        report.cloud_stt.pcm16_wall_time_us as f64 / 1_000.0
    );
    let _ = writeln!(
        out,
        "  pcm16_throughput            : {:.0} samples/s ({:.1}x realtime)",
        report.cloud_stt.pcm16_samples_per_sec, report.cloud_stt.pcm16_realtime_x
    );
    let _ = writeln!(
        out,
        "  ws_events_received          : {}",
        report.cloud_stt.ws_events_received
    );
    let _ = writeln!(
        out,
        "  ws_median_us / p95_us       : {} us / {} us",
        report.cloud_stt.ws_median_latency_us, report.cloud_stt.ws_p95_latency_us
    );
    let _ = writeln!(
        out,
        "  fallback_switchover_ms      : {:.3} ms ({} us from DegradedExceeded -> Local active)",
        report.cloud_stt.fallback_switchover_ms, report.cloud_stt.fallback_switchover_us
    );
    let _ = writeln!(
        out,
        "  fallback_replay_monotonic   : {}",
        report.cloud_stt.fallback_replay_monotonic
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[6] storage-export SQLite WAL + FTS5 Full-Text Search");
    let _ = writeln!(
        out,
        "  corpus_size                 : {} meetings, {} transcript segments",
        report.storage_fts.corpus_meetings, report.storage_fts.corpus_segments
    );
    let _ = writeln!(
        out,
        "  queries_executed            : {}",
        report.storage_fts.queries_executed
    );
    let _ = writeln!(
        out,
        "  median_query_ms / p95_ms    : {:.3} ms ({} us) / {:.3} ms ({} us)",
        report.storage_fts.median_query_ms,
        report.storage_fts.median_query_us,
        report.storage_fts.p95_query_ms,
        report.storage_fts.p95_query_us
    );
    let _ = writeln!(
        out,
        "  max_query_ms                : {:.3} ms ({} us) [target < 20.0 ms]",
        report.storage_fts.max_query_us as f64 / 1_000.0,
        report.storage_fts.max_query_us
    );

    out
}

/// Runs the reproducible Phase 1 benchmark suite measuring real local CPU timings.
///
/// # Errors
///
/// Returns an error if DSP initialization/processing, WAV generation/replay, or provided
/// Silero VAD model loading fails.
pub async fn run_phase1_benchmark(
    dsp_seconds: u64,
    replay_seconds: u64,
    silero_vad_model: Option<&Path>,
) -> Result<Phase1BenchmarkReport> {
    ensure!(dsp_seconds >= 1, "--dsp-seconds must be at least 1");
    ensure!(replay_seconds >= 1, "--replay-seconds must be at least 1");

    let dsp = benchmark_dual_channel_dsp(dsp_seconds)?;
    let replay = benchmark_replay_wav_pipeline(replay_seconds).await?;
    let sherpa = benchmark_sherpa_onnx(silero_vad_model, dsp_seconds.min(60))?;

    Ok(Phase1BenchmarkReport {
        is_release_build: !cfg!(debug_assertions),
        dsp,
        replay,
        sherpa,
    })
}

/// Formats [`Phase1BenchmarkReport`] as a deterministic plain-ASCII report (no U+00B7 middle dots).
#[must_use]
pub fn format_benchmark_report(report: &Phase1BenchmarkReport) -> String {
    let mut out = String::new();
    let profile = if report.is_release_build {
        "release (optimized)"
    } else {
        "debug (unoptimized)"
    };
    let _ = writeln!(out, "=== Phase 1 Benchmark Report ({profile}) ===");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "[1] DualChannelDspProcessor (48 kHz -> sonora AEC3/NS/AGC2 -> 16 kHz)"
    );
    let _ = writeln!(
        out,
        "  audio_duration_ms           : {}",
        report.dsp.audio_duration_ms
    );
    let _ = writeln!(
        out,
        "  wall_time_ms                : {} ({} us)",
        report.dsp.wall_time_ms, report.dsp.wall_time_us
    );
    let _ = writeln!(out, "  RTF                         : {:.6}", report.dsp.rtf);
    let _ = writeln!(
        out,
        "  frames_emitted              : {}",
        report.dsp.frames_emitted
    );
    let _ = writeln!(
        out,
        "  throughput_samples_per_sec  : {:.0} samples/s/ch ({:.1}x realtime)",
        report.dsp.throughput_samples_per_sec,
        if report.dsp.rtf > 0.0 {
            1.0 / report.dsp.rtf
        } else {
            0.0
        }
    );
    let _ = writeln!(
        out,
        "  input_bleed_rms             : {:.6}",
        report.dsp.input_bleed_rms
    );
    let _ = writeln!(
        out,
        "  output_you_rms              : {:.6}",
        report.dsp.output_you_rms
    );
    let _ = writeln!(
        out,
        "  echo_attenuation_db (full)  : {:.2} dB",
        report.dsp.echo_attenuation_db
    );
    let _ = writeln!(
        out,
        "  echo_attenuation_db (AEC3)  : {:.2} dB",
        report.dsp.aec_isolated_attenuation_db
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[2] replay-wav (DSP + LocalSttProvider)");
    let _ = writeln!(
        out,
        "  audio_duration_ms           : {}",
        report.replay.audio_duration_ms
    );
    let _ = writeln!(
        out,
        "  wall_time_ms                : {}",
        report.replay.wall_time_ms
    );
    let _ = writeln!(
        out,
        "  RTF                         : {:.6}",
        report.replay.rtf
    );
    let _ = writeln!(
        out,
        "  frames_replayed             : {}",
        report.replay.frames_replayed
    );
    let _ = writeln!(
        out,
        "  events_emitted              : {}",
        report.replay.events_emitted
    );
    let _ = writeln!(
        out,
        "  median_latency_ms / p95_ms  : {} ms / {} ms",
        report.replay.median_latency_ms, report.replay.p95_latency_ms
    );
    let _ = writeln!(
        out,
        "  median_push_ns / p95_ns     : {} ns / {} ns",
        report.replay.median_push_ns, report.replay.p95_push_ns
    );
    let _ = writeln!(
        out,
        "  median_utterance_us / p95   : {} us / {} us",
        report.replay.median_utterance_us, report.replay.p95_utterance_us
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "[3] sherpa-onnx Shared DLL & Silero VAD");
    let _ = writeln!(
        out,
        "  sherpa_onnx_version         : {}",
        report.sherpa.sherpa_onnx_version
    );
    let _ = writeln!(
        out,
        "  onnxruntime_version         : {}",
        report.sherpa.onnxruntime_version
    );
    if report.sherpa.silero_vad_benchmarked {
        let _ = writeln!(
            out,
            "  silero_vad_model            : {}",
            report
                .sherpa
                .silero_vad_model_path
                .as_deref()
                .unwrap_or("unknown")
        );
        let _ = writeln!(
            out,
            "  silero_vad_audio_ms         : {}",
            report.sherpa.silero_vad_audio_duration_ms
        );
        let _ = writeln!(
            out,
            "  silero_vad_wall_ms          : {} ({} us)",
            report.sherpa.silero_vad_wall_time_ms, report.sherpa.silero_vad_wall_time_us
        );
        let rtf = report.sherpa.silero_vad_rtf.unwrap_or(0.0);
        let _ = writeln!(
            out,
            "  silero_vad_rtf              : {:.6} ({:.1}x realtime)",
            rtf,
            if rtf > 0.0 { 1.0 / rtf } else { 0.0 }
        );
        let _ = writeln!(
            out,
            "  silero_vad_segments         : {}",
            report.sherpa.silero_vad_segments_detected
        );
    } else {
        let _ = writeln!(
            out,
            "  silero_vad_status           : skipped (no silero_vad.onnx found; pass --silero-vad-model <path>)"
        );
    }

    out
}

fn benchmark_dual_channel_dsp(dsp_seconds: u64) -> Result<DspBenchmarkMetrics> {
    let total_samples = usize::try_from(dsp_seconds)
        .context("dsp_seconds overflows usize")?
        .checked_mul(SAMPLE_RATE_48K)
        .context("total DSP samples overflows usize")?;
    let total_frames = total_samples / FRAME_SAMPLES_48KHZ;
    let audio_duration_ms = dsp_seconds.saturating_mul(1_000);

    // Broadband speech-band far-end signal (deterministic PRNG + formant modulation) with
    // 10 ms (480 samples) speaker bleed at 50% gain so AEC3 subband filters converge cleanly.
    let mut prng_state = 0x5EED_CAFE_1234_5678_u64;
    let mut lp_prev = 0.0_f32;
    let far_end: Vec<f32> = (0..total_samples)
        .map(|i| {
            prng_state = prng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let white = ((prng_state >> 33) as f32 / (u32::MAX as f32)) - 0.5;
            // Warm voice-band low-pass + speech syllable envelope + voiced glottal fundamental
            lp_prev = 0.72 * lp_prev + 0.28 * white;
            let t = i as f32 / SAMPLE_RATE_48K as f32;
            let env = 0.65 + 0.35 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let voiced = 0.12 * (2.0 * std::f32::consts::PI * 220.0 * t).sin();
            env * (lp_prev * 0.9 + voiced)
        })
        .collect();
    let mut mic_bleed = vec![0.0_f32; total_samples];
    for i in FRAME_SAMPLES_48KHZ..total_samples {
        mic_bleed[i] = 0.5 * far_end[i - FRAME_SAMPLES_48KHZ];
    }

    let fmt = AudioStreamFormat {
        sample_rate: 48_000,
        channels: 1,
    };

    let (full_elapsed, full_frames) = run_dsp_pass(
        fmt,
        DspConfig::default(),
        &mic_bleed,
        &far_end,
        total_frames,
    )?;
    let (_aec_elapsed, aec_frames) = run_dsp_pass(
        fmt,
        DspConfig {
            aec_enabled: true,
            headphone_mode: false,
            noise_suppression: false,
            agc_enabled: false,
        },
        &mic_bleed,
        &far_end,
        total_frames,
    )?;

    let converge_start_frame = total_frames / 3;
    let converge_start_sample = converge_start_frame * FRAME_SAMPLES_48KHZ;
    let input_bleed_rms = rms_f64(&mic_bleed[converge_start_sample..]);
    let output_you_rms = rms_frames_48k(&full_frames[converge_start_frame..]);
    let aec_isolated_rms = rms_frames_48k(&aec_frames[converge_start_frame..]);

    let echo_attenuation_db = 20.0 * (input_bleed_rms / output_you_rms.max(1e-12)).log10();
    let aec_isolated_attenuation_db =
        20.0 * (input_bleed_rms / aec_isolated_rms.max(1e-12)).log10();

    let wall_time_us = u64::try_from(full_elapsed.as_micros()).unwrap_or(u64::MAX);
    let wall_time_ms = u64::try_from(full_elapsed.as_millis()).unwrap_or(u64::MAX);
    let wall_secs = full_elapsed.as_secs_f64();
    let audio_secs = dsp_seconds as f64;
    let rtf = wall_secs / audio_secs;
    let throughput_samples_per_sec = if wall_secs > 0.0 {
        total_samples as f64 / wall_secs
    } else {
        0.0
    };

    Ok(DspBenchmarkMetrics {
        audio_duration_ms,
        wall_time_ms,
        wall_time_us,
        rtf,
        frames_emitted: full_frames.len(),
        samples_processed_per_channel: total_samples,
        throughput_samples_per_sec,
        input_bleed_rms,
        output_you_rms,
        echo_attenuation_db,
        aec_isolated_attenuation_db,
    })
}

fn run_dsp_pass(
    fmt: AudioStreamFormat,
    cfg: DspConfig,
    you_samples: &[f32],
    them_samples: &[f32],
    total_frames: usize,
) -> Result<(Duration, Vec<audio_capture::AlignedFramePair>)> {
    let (mut you_tx, mut you_rx) = create_audio_ring(96_000);
    let (mut them_tx, mut them_rx) = create_audio_ring(96_000);
    let mut dsp = DualChannelDspProcessor::new(fmt, fmt, cfg)?;
    let mut out_frames = Vec::with_capacity(total_frames);

    let start = Instant::now();
    for tick in 0..total_frames {
        let start_idx = tick * FRAME_SAMPLES_48KHZ;
        let end_idx = start_idx + FRAME_SAMPLES_48KHZ;
        let dy = you_tx.push_slice_lossy(&you_samples[start_idx..end_idx]);
        let dt = them_tx.push_slice_lossy(&them_samples[start_idx..end_idx]);
        ensure!(dy == 0 && dt == 0, "DSP benchmark ring overflow");
        let elapsed_ms = u64::try_from((tick + 1) * 10).unwrap_or(u64::MAX);
        let frames = dsp.process_tick(elapsed_ms, &mut you_rx, &mut them_rx)?;
        for frame in frames {
            black_box(&frame.you_48khz);
            black_box(&frame.you_16khz);
            out_frames.push(frame);
        }
    }
    let tail = dsp.flush()?;
    for frame in tail {
        black_box(&frame.you_16khz);
        out_frames.push(frame);
    }
    let elapsed = start.elapsed();
    Ok((elapsed, out_frames))
}

async fn benchmark_replay_wav_pipeline(replay_seconds: u64) -> Result<ReplayBenchmarkMetrics> {
    let dir = tempdir().context("create temp dir for replay benchmark WAV")?;
    let wav_path = dir.path().join("benchmark_stereo_48k.wav");
    write_synthetic_dialogue_wav(&wav_path, replay_seconds)?;

    let session_cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };

    struct EnergyBenchVad {
        buf: Vec<f32>,
        ready: VecDeque<VadSegment>,
        active: bool,
        silent_run: usize,
        cursor: u64,
        start_offset: u64,
    }

    impl EnergyBenchVad {
        fn new() -> Self {
            Self {
                buf: Vec::new(),
                ready: VecDeque::new(),
                active: false,
                silent_run: 0,
                cursor: 0,
                start_offset: 0,
            }
        }
    }

    impl VadSegmenter for EnergyBenchVad {
        fn accept_waveform(&mut self, samples_16khz: &[f32]) {
            if samples_16khz.is_empty() {
                return;
            }
            let rms = (samples_16khz.iter().map(|s| s * s).sum::<f32>()
                / samples_16khz.len() as f32)
                .sqrt();
            if rms > 0.03 {
                if !self.active {
                    self.active = true;
                    self.start_offset = self.cursor;
                }
                self.silent_run = 0;
                self.buf.extend_from_slice(samples_16khz);
            } else if self.active {
                self.silent_run += samples_16khz.len();
                self.buf.extend_from_slice(samples_16khz);
                if self.silent_run >= 4_800 {
                    self.active = false;
                    self.silent_run = 0;
                    self.ready.push_back(VadSegment {
                        samples_16khz: std::mem::take(&mut self.buf),
                        start_offset_samples: self.start_offset,
                    });
                }
            }
            self.cursor += samples_16khz.len() as u64;
        }

        fn is_speech_active(&self) -> bool {
            self.active
        }

        fn pop_completed_segment(&mut self) -> Option<VadSegment> {
            self.ready.pop_front()
        }

        fn flush(&mut self) -> Option<VadSegment> {
            self.active = false;
            self.silent_run = 0;
            (!self.buf.is_empty()).then(|| VadSegment {
                samples_16khz: std::mem::take(&mut self.buf),
                start_offset_samples: self.start_offset,
            })
        }
    }

    struct BenchAsrBackend {
        decodes: AtomicUsize,
    }

    impl LocalAsrBackend for BenchAsrBackend {
        fn engine_name(&self) -> &'static str {
            "bench-moonshine-vi"
        }

        fn transcribe(&self, samples_16khz: &[f32], _: Option<&str>) -> Result<String, SttError> {
            let n = self.decodes.fetch_add(1, Ordering::Relaxed);
            black_box(samples_16khz.len());
            Ok(format!("bench-seg-{n}-{}", samples_16khz.len()))
        }
    }

    let mut provider = LocalSttProvider::new_with_components(
        session_cfg.clone(),
        Box::new(EnergyBenchVad::new()),
        Box::new(EnergyBenchVad::new()),
        Arc::new(BenchAsrBackend {
            decodes: AtomicUsize::new(0),
        }),
        None,
    );

    let (report, mut timings) =
        replay_stereo_wav_with_timings(&wav_path, DspConfig::default(), &mut provider, session_cfg)
            .await?;

    let median_push_ns = crate::percentile_ms(&mut timings.push_latencies_ns, 50);
    let p95_push_ns = crate::percentile_ms(&mut timings.push_latencies_ns, 95);
    let median_utterance_us = crate::percentile_ms(&mut timings.inference_latencies_us, 50);
    let p95_utterance_us = crate::percentile_ms(&mut timings.inference_latencies_us, 95);

    Ok(ReplayBenchmarkMetrics {
        audio_duration_ms: report.audio_duration_ms,
        wall_time_ms: report.wall_time_ms,
        rtf: report.rtf,
        frames_replayed: usize::try_from(report.audio_duration_ms / 10).unwrap_or(0),
        events_emitted: report.events.len(),
        median_latency_ms: report.median_latency_ms,
        p95_latency_ms: report.p95_latency_ms,
        median_push_ns,
        p95_push_ns,
        median_utterance_us,
        p95_utterance_us,
    })
}

fn benchmark_sherpa_onnx(
    silero_vad_model: Option<&Path>,
    vad_seconds: u64,
) -> Result<SherpaDllBenchmarkMetrics> {
    let sherpa_ver = sherpa_onnx_version().to_string();
    let ort_ver = onnxruntime_version().to_string();
    ensure!(
        !sherpa_ver.is_empty() && !ort_ver.is_empty(),
        "sherpa-onnx shared DLL returned empty version string"
    );

    let resolved_path = resolve_silero_vad_path(silero_vad_model);
    let Some(model_path) = resolved_path else {
        return Ok(SherpaDllBenchmarkMetrics {
            sherpa_onnx_version: sherpa_ver,
            onnxruntime_version: ort_ver,
            silero_vad_benchmarked: false,
            silero_vad_model_path: None,
            silero_vad_audio_duration_ms: 0,
            silero_vad_wall_time_ms: 0,
            silero_vad_wall_time_us: 0,
            silero_vad_rtf: None,
            silero_vad_segments_detected: 0,
        });
    };

    let mut vad = SherpaSileroVad::new(&model_path, 30)
        .with_context(|| format!("failed to load Silero VAD at {}", model_path.display()))?;
    let total_samples = usize::try_from(vad_seconds)
        .unwrap_or(60)
        .saturating_mul(SAMPLE_RATE_16K);
    let audio_duration_ms = vad_seconds.saturating_mul(1_000);

    // Alternating 1.2s voiced multi-tone + 0.8s silence at 16 kHz.
    let signal: Vec<f32> = (0..total_samples)
        .map(|i| {
            let phase = (i % (2 * SAMPLE_RATE_16K)) as f32 / SAMPLE_RATE_16K as f32;
            if phase < 1.2 {
                let t = i as f32 / SAMPLE_RATE_16K as f32;
                0.35 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                    + 0.20 * (2.0 * std::f32::consts::PI * 520.0 * t).sin()
            } else {
                0.0
            }
        })
        .collect();

    let mut segments = 0usize;
    let start = Instant::now();
    for chunk in signal.chunks(CHUNK_10MS_16K) {
        vad.accept_waveform(chunk);
        while let Some(seg) = vad.pop_completed_segment() {
            black_box(seg.samples_16khz.len());
            segments += 1;
        }
    }
    if let Some(seg) = vad.flush() {
        black_box(seg.samples_16khz.len());
        segments += 1;
    }
    let elapsed = start.elapsed();
    let wall_time_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let wall_time_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let rtf = elapsed.as_secs_f64() / (vad_seconds as f64);

    Ok(SherpaDllBenchmarkMetrics {
        sherpa_onnx_version: sherpa_ver,
        onnxruntime_version: ort_ver,
        silero_vad_benchmarked: true,
        silero_vad_model_path: Some(model_path.display().to_string()),
        silero_vad_audio_duration_ms: audio_duration_ms,
        silero_vad_wall_time_ms: wall_time_ms,
        silero_vad_wall_time_us: wall_time_us,
        silero_vad_rtf: Some(rtf),
        silero_vad_segments_detected: segments,
    })
}

fn resolve_silero_vad_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.is_dir() {
            let nested = path.join("silero_vad.onnx");
            if nested.is_file() {
                return Some(nested);
            }
        }
        return Some(path.to_path_buf());
    }
    if let Some(env_path) = std::env::var_os("CALL_SILERO_VAD_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let cached = std::env::temp_dir()
        .join("call-phase1-bench")
        .join("silero_vad.onnx");
    cached.is_file().then_some(cached)
}

fn write_synthetic_dialogue_wav(path: &Path, seconds: u64) -> Result<()> {
    let spec = WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut writer = WavWriter::create(path, spec)
        .with_context(|| format!("create benchmark WAV {}", path.display()))?;
    let total_frames = usize::try_from(seconds)
        .unwrap_or(1)
        .saturating_mul(SAMPLE_RATE_48K);

    // 3-second cycle: [0..1s] You speaks, [1..1.5s] silence, [1.5..2.5s] Them speaks, [2.5..3s] silence
    let cycle_frames = SAMPLE_RATE_48K * 3;
    for i in 0..total_frames {
        let pos = i % cycle_frames;
        let t = i as f32 / SAMPLE_RATE_48K as f32;
        let (left, right) = if pos < SAMPLE_RATE_48K {
            (0.35 * (2.0 * std::f32::consts::PI * 380.0 * t).sin(), 0.0)
        } else if ((SAMPLE_RATE_48K * 3) / 2..(SAMPLE_RATE_48K * 5) / 2).contains(&pos) {
            (0.0, 0.35 * (2.0 * std::f32::consts::PI * 620.0 * t).sin())
        } else {
            (0.0, 0.0)
        };
        writer.write_sample((left * 32_767.0) as i16)?;
        writer.write_sample((right * 32_767.0) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

fn rms_f64(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

fn rms_frames_48k(frames: &[audio_capture::AlignedFramePair]) -> f64 {
    if frames.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for frame in frames {
        for &s in &frame.you_48khz {
            sum_sq += f64::from(s) * f64::from(s);
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum_sq / count as f64).sqrt()
    }
}

fn benchmark_live_metrics_engine(vad_frames: usize) -> MetricsBenchmarkMetrics {
    let mut engine = MetricsEngine::new(MetricsConfig::default());
    let mut transcript_ticks = 0usize;

    // Pre-build deterministic transcript events fired every 50 VAD frames (500 ms).
    let mut events = Vec::with_capacity(vad_frames / 50 + 1);
    for idx in (50..=vad_frames).step_by(50) {
        let end_ms = u64::try_from(idx * 10).unwrap_or(u64::MAX);
        let start_ms = end_ms.saturating_sub(500);
        let channel = if (idx / 50) % 2 == 0 {
            SpeakerChannel::You
        } else {
            SpeakerChannel::Them
        };
        events.push((
            idx,
            TranscriptEvent {
                session_id: "bench-metrics".to_owned(),
                segment_id: u64::try_from(idx / 50).unwrap_or(0),
                channel,
                text: "Chung ta thong nhat ke hoach trien khai hop dong quy nay".to_owned(),
                is_final: true,
                start_ms,
                end_ms,
                language: "vi".to_owned(),
                engine: "bench".to_owned(),
            },
        ));
    }

    let mut ev_cursor = 0usize;
    let start = Instant::now();
    for frame_idx in 0..vad_frames {
        let ts_ms = u64::try_from(frame_idx * 10).unwrap_or(u64::MAX);
        let cycle = frame_idx % 500;
        let (you_active, them_active) = if cycle < 200 {
            (true, false)
        } else if cycle < 260 {
            // 600 ms simultaneous overlap -> exceeds 400 ms overlap threshold
            (true, true)
        } else if cycle < 460 {
            (false, true)
        } else {
            (false, false)
        };
        let snap = engine.record_vad_frame(ts_ms, 10, you_active, them_active);
        black_box(snap.you_ratio);

        let next_idx = frame_idx + 1;
        if let Some((target_idx, ev)) = events.get(ev_cursor) {
            if *target_idx == next_idx {
                let snap_t = engine.record_transcript(ev);
                black_box(snap_t.you_wpm);
                transcript_ticks += 1;
                ev_cursor += 1;
            }
        }
    }
    let elapsed = start.elapsed();
    let final_snap = engine.snapshot();

    let wall_time_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let wall_time_ms = elapsed.as_secs_f64() * 1_000.0;
    let us_per_frame = if vad_frames > 0 {
        elapsed.as_secs_f64() * 1_000_000.0 / (vad_frames as f64)
    } else {
        0.0
    };
    let frames_per_sec = if elapsed.as_secs_f64() > 0.0 {
        (vad_frames as f64) / elapsed.as_secs_f64()
    } else {
        0.0
    };

    MetricsBenchmarkMetrics {
        vad_frames,
        transcript_ticks,
        wall_time_us,
        wall_time_ms,
        us_per_frame,
        frames_per_sec,
        overlaps_detected: final_snap.overlap_count,
    }
}

async fn benchmark_cloud_stt_and_fallback() -> Result<CloudSttBenchmarkMetrics> {
    // Part A: f32_to_pcm16_le throughput on 60s of 16 kHz audio (960,000 samples in 10 ms chunks).
    let pcm16_samples = 60 * SAMPLE_RATE_16K;
    let waveform: Vec<f32> = (0..pcm16_samples)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE_16K as f32;
            0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
        })
        .collect();
    let pcm_start = Instant::now();
    for chunk in waveform.chunks(CHUNK_10MS_16K) {
        let encoded = f32_to_pcm16_le(chunk);
        black_box(encoded.len());
    }
    let pcm_elapsed = pcm_start.elapsed();
    let pcm16_wall_time_us = u64::try_from(pcm_elapsed.as_micros()).unwrap_or(u64::MAX);
    let pcm16_samples_per_sec = if pcm_elapsed.as_secs_f64() > 0.0 {
        pcm16_samples as f64 / pcm_elapsed.as_secs_f64()
    } else {
        0.0
    };
    let pcm16_realtime_x = pcm16_samples_per_sec / (SAMPLE_RATE_16K as f64);

    // Part B: Loopback dual-channel CloudWsSttProvider streaming round-trip latency.
    let ws_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind loopback Cloud WS benchmark server")?;
    let ws_addr = ws_listener
        .local_addr()
        .context("get loopback Cloud WS addr")?;

    let ws_server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((stream, _)) = ws_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut read) = ws.split();
                let mut seq = 0u64;
                while let Some(Ok(msg)) = read.next().await {
                    match msg {
                        Message::Binary(_) => {
                            seq += 1;
                            let reply = json!({
                                "type": "Results",
                                "start": (seq as f64) * 0.01,
                                "duration": 0.01,
                                "is_final": true,
                                "channel": {
                                    "alternatives": [{ "transcript": format!("ws-seg-{seq}") }]
                                }
                            });
                            if sink.send(Message::text(reply.to_string())).await.is_err() {
                                break;
                            }
                        }
                        Message::Text(txt) if txt.contains("CloseStream") => {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });

    let mut cloud = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "bench_loopback_key".to_owned(),
        endpoint_override: Some(format!("ws://{ws_addr}/v1/listen")),
        ..CloudSttConfig::default()
    })
    .context("create loopback CloudWsSttProvider")?;
    let mut ws_rx = cloud
        .start("bench-cloud-ws", SttSessionConfig::default())
        .await
        .context("start loopback CloudWsSttProvider")?;

    let frame_10ms = [0.25_f32; CHUNK_10MS_16K];
    let mut ws_latencies_us = Vec::with_capacity(100);
    for idx in 0..100u64 {
        let ch = if idx % 2 == 0 {
            SpeakerChannel::You
        } else {
            SpeakerChannel::Them
        };
        let t0 = Instant::now();
        cloud
            .push_audio(ch, idx * 10, &frame_10ms)
            .await
            .context("push loopback Cloud WS audio")?;
        let ev = tokio::time::timeout(Duration::from_secs(3), ws_rx.recv())
            .await
            .context("loopback Cloud WS recv timeout")?
            .context("loopback Cloud WS stream closed unexpectedly")?;
        black_box(&ev.text);
        ws_latencies_us.push(u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    cloud.stop().await.context("stop loopback Cloud WS")?;
    let _ = ws_server.await;

    let ws_events_received = ws_latencies_us.len();
    let ws_median_latency_us = crate::percentile_ms(&mut ws_latencies_us, 50);
    let ws_p95_latency_us = crate::percentile_ms(&mut ws_latencies_us, 95);

    // Part C: AutoFallbackSttProvider switchover latency (DegradedExceeded -> Local active).
    let fb_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind fallback benchmark WS server")?;
    let fb_addr = fb_listener
        .local_addr()
        .context("get fallback benchmark WS addr")?;
    let drop_flag = Arc::new(AtomicBool::new(false));
    let drop_flag_srv = Arc::clone(&drop_flag);
    let drop_notify = Arc::new(Notify::new());
    let drop_notify_srv = Arc::clone(&drop_notify);

    let fb_server = tokio::spawn(async move {
        let mut handles = Vec::new();
        for conn_idx in 0..2usize {
            let Ok((stream, _)) = fb_listener.accept().await else {
                break;
            };
            let dn = Arc::clone(&drop_notify_srv);
            handles.push(tokio::spawn(async move {
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut read) = ws.split();
                tokio::select! {
                    maybe_msg = read.next() => {
                        if let Some(Ok(Message::Binary(_))) = maybe_msg {
                            let res = json!({
                                "type": "Results",
                                "start": 0.0,
                                "duration": 0.2,
                                "is_final": true,
                                "channel": {
                                    "alternatives": [{ "transcript": format!("fb-cloud-{conn_idx}") }]
                                }
                            });
                            let _ = sink.send(Message::text(res.to_string())).await;
                        }
                    }
                    () = dn.notified() => {}
                }
                dn.notified().await;
                let _ = sink.send(Message::Close(None)).await;
            }));
        }
        while !drop_flag_srv.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop_notify_srv.notify_waiters();
        for h in handles {
            let _ = h.await;
        }
        drop(fb_listener);
    });

    struct FastBenchVad {
        active: bool,
        buf: Vec<f32>,
        ready: VecDeque<VadSegment>,
    }
    impl VadSegmenter for FastBenchVad {
        fn accept_waveform(&mut self, samples: &[f32]) {
            for &s in samples {
                if s.abs() > 0.05 {
                    self.active = true;
                    self.buf.push(s);
                } else if self.active {
                    self.active = false;
                    self.ready.push_back(VadSegment {
                        samples_16khz: std::mem::take(&mut self.buf),
                        start_offset_samples: 0,
                    });
                }
            }
        }
        fn is_speech_active(&self) -> bool {
            self.active
        }
        fn pop_completed_segment(&mut self) -> Option<VadSegment> {
            self.ready.pop_front()
        }
        fn flush(&mut self) -> Option<VadSegment> {
            self.active = false;
            (!self.buf.is_empty()).then(|| VadSegment {
                samples_16khz: std::mem::take(&mut self.buf),
                start_offset_samples: 0,
            })
        }
    }
    struct FastBenchAsr;
    impl LocalAsrBackend for FastBenchAsr {
        fn engine_name(&self) -> &'static str {
            "bench-local-fallback"
        }
        fn transcribe(&self, samples: &[f32], _: Option<&str>) -> Result<String, SttError> {
            Ok(format!("local-replayed-{}", samples.len()))
        }
    }

    let fb_cloud = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "bench_fb_key".to_owned(),
        endpoint_override: Some(format!("ws://{fb_addr}/v1/listen")),
        connect_timeout: Duration::from_millis(80),
        reconnect_backoff_initial: Duration::from_millis(20),
        reconnect_backoff_max: Duration::from_millis(40),
        fallback_disconnect_threshold: Duration::from_millis(120),
        ..CloudSttConfig::default()
    })
    .context("create fallback benchmark CloudWsSttProvider")?;
    let mut health_rx = fb_cloud.health_receiver();

    let local_builder: LocalSttBuilder = Arc::new(|cfg: &SttSessionConfig| {
        Ok(Box::new(LocalSttProvider::new_with_components(
            cfg.clone(),
            Box::new(FastBenchVad {
                active: false,
                buf: Vec::new(),
                ready: VecDeque::new(),
            }),
            Box::new(FastBenchVad {
                active: false,
                buf: Vec::new(),
                ready: VecDeque::new(),
            }),
            Arc::new(FastBenchAsr),
            None,
        )))
    });

    let switchover_done_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let switchover_done_cb = Arc::clone(&switchover_done_at);
    let switchover_notify = Arc::new(Notify::new());
    let switchover_notify_cb = Arc::clone(&switchover_notify);

    let mut fallback = AutoFallbackSttProvider::new(
        fb_cloud,
        local_builder,
        Some(Arc::new(move |notice| {
            if notice.local_active {
                if let Ok(mut guard) = switchover_done_cb.lock() {
                    *guard = Some(Instant::now());
                }
                switchover_notify_cb.notify_waiters();
            }
        })),
    );

    let mut fb_rx = fallback
        .start("bench-fallback", SttSessionConfig::default())
        .await
        .context("start AutoFallbackSttProvider benchmark")?;

    fallback
        .push_audio(SpeakerChannel::You, 0, &frame_10ms)
        .await
        .context("push initial cloud audio")?;
    let cloud_ev = tokio::time::timeout(Duration::from_secs(3), fb_rx.recv())
        .await
        .context("timeout waiting for initial cloud event")?
        .context("cloud channel closed")?;
    let max_cloud_id = cloud_ev.segment_id;

    // Sever Cloud WS and wait for DegradedExceeded trigger timestamp.
    let trigger_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let trigger_at_task = Arc::clone(&trigger_at);
    let health_watch_task = tokio::spawn(async move {
        loop {
            if matches!(
                *health_rx.borrow_and_update(),
                CloudConnectionHealth::DegradedExceeded { .. }
            ) {
                if let Ok(mut guard) = trigger_at_task.lock() {
                    *guard = Some(Instant::now());
                }
                break;
            }
            if health_rx.changed().await.is_err() {
                break;
            }
        }
    });

    drop_flag.store(true, Ordering::Release);
    drop_notify.notify_waiters();
    let _ = fb_server.await;

    // Buffer an utterance during outage window for replay verification.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut outage_audio = vec![0.3_f32; 800];
    outage_audio.extend(vec![0.0_f32; 160]);
    fallback
        .push_audio(SpeakerChannel::You, 300, &outage_audio)
        .await
        .context("push outage audio")?;

    tokio::time::timeout(Duration::from_secs(3), switchover_notify.notified())
        .await
        .context("timed out waiting for AutoFallback switchover")?;
    let _ = health_watch_task.await;

    let switchover_dur = match (
        trigger_at.lock().ok().and_then(|g| *g),
        switchover_done_at.lock().ok().and_then(|g| *g),
    ) {
        (Some(t_trig), Some(t_done)) => t_done.saturating_duration_since(t_trig),
        _ => bail!("failed to capture switchover trigger/completion timestamps"),
    };

    let replayed_ev = tokio::time::timeout(Duration::from_secs(3), fb_rx.recv())
        .await
        .context("timeout waiting for replayed local event")?
        .context("fallback rx closed before replayed event")?;
    let fallback_replay_monotonic =
        replayed_ev.engine == "bench-local-fallback" && replayed_ev.segment_id > max_cloud_id;

    fallback
        .stop()
        .await
        .context("stop AutoFallbackSttProvider")?;

    let fallback_switchover_us = u64::try_from(switchover_dur.as_micros()).unwrap_or(u64::MAX);
    let fallback_switchover_ms = switchover_dur.as_secs_f64() * 1_000.0;

    Ok(CloudSttBenchmarkMetrics {
        pcm16_samples,
        pcm16_wall_time_us,
        pcm16_samples_per_sec,
        pcm16_realtime_x,
        ws_events_received,
        ws_median_latency_us,
        ws_p95_latency_us,
        fallback_switchover_us,
        fallback_switchover_ms,
        fallback_replay_monotonic,
    })
}

async fn benchmark_storage_fts5(corpus_meetings: usize) -> Result<StorageFtsBenchmarkMetrics> {
    let dir = tempdir().context("create temp dir for SQLite WAL/FTS5 benchmark")?;
    let db_path = dir.path().join("bench_meetings.db");
    let repo = MeetingRepository::connect(&db_path)
        .await
        .context("connect SQLite WAL benchmark DB")?;

    let segments_per_meeting = 20usize;
    let base_ts = 1_765_256_400_000_i64;
    let topics = [
        "trien khai hop dong doanh nghiep va bao gia goi Pro",
        "nghien cuu kien truc phan tan SQLite WAL va FTS5",
        "tich hop CRM qua webhook HMAC va MCP server",
        "danh gia do tre WebSocket Deepgram Nova va failover Local",
        "ke hoach nghiem thu quy bon va lich ban giao khach hang",
    ];

    for m_idx in 0..corpus_meetings {
        let meeting_id = format!("bench-meeting-{m_idx:03}");
        let topic = topics[m_idx % topics.len()];
        repo.create_meeting(NewMeeting {
            id: meeting_id.clone(),
            title: format!("Cuoc hop #{m_idx} - {topic}"),
            started_at: base_ts + i64::try_from(m_idx * 60_000).unwrap_or(0),
            stt_mode: if m_idx % 2 == 0 {
                SttMode::Local
            } else {
                SttMode::CloudWs
            },
            language_mode: LanguageMode::Vietnamese,
            audio_path: None,
            pre_call_brief: format!("Muc tieu cuoc hop {m_idx}: {topic}"),
        })
        .await
        .context("insert benchmark meeting")?;

        for s_idx in 0..segments_per_meeting {
            let start_ms = u64::try_from(s_idx * 3_000).unwrap_or(0);
            repo.append_final_segment(&TranscriptEvent {
                session_id: meeting_id.clone(),
                segment_id: u64::try_from(s_idx + 1).unwrap_or(1),
                channel: if s_idx % 2 == 0 {
                    SpeakerChannel::You
                } else {
                    SpeakerChannel::Them
                },
                text: format!(
                    "Doan {s_idx} trong cuoc hop {m_idx}: khach hang trao doi ve {topic} voi chi tiet ky thuat so {}.",
                    m_idx * 100 + s_idx
                ),
                is_final: true,
                start_ms,
                end_ms: start_ms + 2_500,
                language: "vi".to_owned(),
                engine: "moonshine-streaming-vi".to_owned(),
            })
            .await
            .context("insert benchmark transcript segment")?;
        }

        repo.save_summary(
            &meeting_id,
            &SummaryDocument {
                narrative_overview: format!("Tom tat cuoc hop {m_idx} ve {topic}."),
                key_points: vec![KeyPointItem {
                    timestamp_ms: 3_000,
                    text: format!("Thong nhat {topic} cho giai doan tiep theo."),
                }],
                action_items: vec![ActionItem {
                    owner: SpeakerChannel::You,
                    description: format!("Gui tai lieu {topic}"),
                    due_date: Some("2026-12-18".to_owned()),
                    priority: "high".to_owned(),
                }],
            },
            "bench-model",
            base_ts + i64::try_from(m_idx * 60_000 + 30_000).unwrap_or(0),
        )
        .await
        .context("save benchmark summary")?;
    }

    let queries = [
        "hop dong",
        "SQLite WAL",
        "webhook HMAC",
        "Deepgram Nova",
        "nghiem thu",
        "bao gia goi Pro",
        "MCP server",
        "failover Local",
        "khach hang",
        "ky thuat",
    ];
    let mut query_latencies_us = Vec::with_capacity(100);
    for iter in 0..100usize {
        let q = queries[iter % queries.len()];
        let t0 = Instant::now();
        let hits = repo
            .search_meetings_fts(q, 20)
            .await
            .context("execute benchmark FTS5 query")?;
        black_box(hits.len());
        query_latencies_us.push(u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX));
    }

    let max_query_us = query_latencies_us.iter().copied().max().unwrap_or(0);
    let median_query_us = crate::percentile_ms(&mut query_latencies_us, 50);
    let p95_query_us = crate::percentile_ms(&mut query_latencies_us, 95);

    Ok(StorageFtsBenchmarkMetrics {
        corpus_meetings,
        corpus_segments: corpus_meetings.saturating_mul(segments_per_meeting),
        queries_executed: 100,
        median_query_us,
        p95_query_us,
        max_query_us,
        median_query_ms: median_query_us as f64 / 1_000.0,
        p95_query_ms: p95_query_us as f64 / 1_000.0,
    })
}
