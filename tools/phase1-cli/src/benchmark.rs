//! Reproducible Phase 1 release benchmarks for dual-channel DSP, WAV replay + `LocalSttProvider`,
//! and `sherpa-onnx` shared DLL / Silero VAD execution.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use audio_capture::{
    create_audio_ring, AudioStreamFormat, DspConfig, DualChannelDspProcessor, FRAME_SAMPLES_48KHZ,
};
use core_types::{LanguageMode, VietnameseLocalPipeline};
use hound::{SampleFormat, WavSpec, WavWriter};
use stt_engine::{
    onnxruntime_version, sherpa_onnx_version, LocalAsrBackend, LocalSttProvider, SherpaSileroVad,
    SttError, SttSessionConfig, VadSegment, VadSegmenter,
};
use tempfile::tempdir;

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
