//! CLI entry point (`call-agent-probe`) for Phase 1 audio capture and local STT probing.

#![warn(missing_docs)]

use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::time::Duration;

#[cfg(target_os = "windows")]
use anyhow::ensure;
use anyhow::{Context, Result};
use audio_capture::DspConfig;
#[cfg(target_os = "windows")]
use audio_capture::{AudioCaptureBackend, AudioCaptureEngine, WindowsWasapiBackend};
use clap::{Parser, Subcommand, ValueEnum};
#[cfg(target_os = "windows")]
use core_types::AudioDeviceInfo;
use core_types::{LanguageMode, VietnameseLocalPipeline};
use phase1_cli::{
    format_benchmark_report, format_full_benchmark_report, format_manifest_with_status,
    format_replay_summary, format_transcript_line, replay_stereo_wav_with_provider,
    run_full_app_benchmark, run_phase1_benchmark, validate_output_wav_path,
};
use stt_engine::{LocalSttProvider, SttSessionConfig};

#[derive(Debug, Parser)]
#[command(
    name = "call-agent-probe",
    version,
    about = "Phase 1 dual-channel audio capture and local STT diagnostic CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Lists available audio input (microphone) and output (loopback) devices.
    Devices,
    /// Records dual-channel audio (`Left = You`, `Right = Them`) through DSP to a stereo WAV file.
    RecordTest {
        /// Recording duration in seconds (1..=86400).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86_400))]
        seconds: u64,
        /// Output stereo WAV path.
        #[arg(long)]
        out: PathBuf,
        /// Disable acoustic echo cancellation (for headphone testing).
        #[arg(long, default_value_t = false)]
        headphone: bool,
        /// Optional input (microphone) device ID override.
        #[arg(long)]
        input_device: Option<String>,
        /// Optional output (loopback) device ID override.
        #[arg(long)]
        output_device: Option<String>,
    },
    /// Replays a 2-channel stereo WAV file through DSP and local STT, printing transcripts and RTF.
    ReplayWav {
        /// Path to the 2-channel stereo WAV file (`Left = You`, `Right = Them`).
        #[arg(long)]
        wav: PathBuf,
        /// Root directory containing `<model_id>/` directories.
        #[arg(long)]
        models_dir: PathBuf,
        /// Spoken language profile.
        #[arg(long, value_enum, default_value_t = CliLang::Vi)]
        lang: CliLang,
        /// Local Vietnamese ASR pipeline selection.
        #[arg(long, value_enum, default_value_t = CliPipeline::MoonshineBaseVi)]
        pipeline: CliPipeline,
        /// Explicit acceptance required when selecting an opt-in non-commercial pipeline.
        #[arg(long, default_value_t = false)]
        accept_non_commercial: bool,
        /// Disable acoustic echo cancellation during replay.
        #[arg(long, default_value_t = false)]
        headphone: bool,
    },
    /// Displays built-in MIT default models and opt-in non-commercial license warnings.
    Manifest {
        /// Optional local models root directory to check file readiness.
        #[arg(long)]
        models_dir: Option<PathBuf>,
    },
    /// Runs reproducible DSP, STT, live-agent, and SQLite FTS5 benchmarks.
    Benchmark {
        /// Simulated duration in seconds for the dual-channel AEC3 DSP benchmark.
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=600))]
        dsp_seconds: u64,
        /// Simulated duration in seconds for the replay-wav + LocalSttProvider benchmark.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=600))]
        replay_seconds: u64,
        /// Optional path to `silero_vad.onnx` for benchmarking real Silero VAD throughput.
        #[arg(long)]
        silero_vad_model: Option<PathBuf>,
        /// Also benchmark live-agent MetricsEngine, Cloud WS + Auto-Fallback, and SQLite WAL/FTS5.
        #[arg(long, default_value_t = false)]
        full: bool,
        /// Number of 10 ms VAD frames processed by the live-agent MetricsEngine benchmark (`--full`).
        #[arg(long, default_value_t = 10_000, value_parser = clap::value_parser!(usize))]
        metrics_frames: usize,
        /// Number of meetings populated in the SQLite WAL/FTS5 corpus benchmark (`--full`).
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(usize))]
        corpus_meetings: usize,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliLang {
    #[value(name = "vi")]
    Vi,
    #[value(name = "en")]
    En,
    #[value(name = "bilingual")]
    Bilingual,
}

impl From<CliLang> for LanguageMode {
    fn from(value: CliLang) -> Self {
        match value {
            CliLang::Vi => Self::Vietnamese,
            CliLang::En => Self::English,
            CliLang::Bilingual => Self::Bilingual,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliPipeline {
    #[value(name = "moonshine-base-vi")]
    MoonshineBaseVi,
    #[value(name = "zipformer-streaming")]
    ZipformerStreaming,
    #[value(name = "mit-moonshine")]
    MitMoonshine,
    #[value(name = "mit-2pass")]
    Mit2Pass,
    #[value(name = "optin-zipformer")]
    OptinZipformer,
}

impl From<CliPipeline> for VietnameseLocalPipeline {
    fn from(value: CliPipeline) -> Self {
        match value {
            CliPipeline::MoonshineBaseVi => Self::MoonshineBaseVi,
            CliPipeline::ZipformerStreaming => Self::ZipformerViStreaming,
            CliPipeline::MitMoonshine => Self::MitMoonshineStreaming,
            CliPipeline::Mit2Pass => Self::MitMoonshinePlusWhisperTurbo,
            CliPipeline::OptinZipformer => Self::OptInNonCommercialZipformerMoonshine,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Devices => run_devices(),
        Commands::RecordTest {
            seconds,
            out,
            headphone,
            input_device,
            output_device,
        } => {
            run_record_test(
                seconds,
                out,
                headphone,
                input_device.as_deref(),
                output_device.as_deref(),
            )
            .await
        }
        Commands::ReplayWav {
            wav,
            models_dir,
            lang,
            pipeline,
            accept_non_commercial,
            headphone,
        } => {
            run_replay_wav(
                wav,
                models_dir,
                lang,
                pipeline,
                accept_non_commercial,
                headphone,
            )
            .await
        }
        Commands::Manifest { models_dir } => {
            print!("{}", format_manifest_with_status(models_dir.as_deref()));
            Ok(())
        }
        Commands::Benchmark {
            dsp_seconds,
            replay_seconds,
            silero_vad_model,
            full,
            metrics_frames,
            corpus_meetings,
        } => {
            if full {
                let report = run_full_app_benchmark(
                    dsp_seconds,
                    replay_seconds,
                    silero_vad_model.as_deref(),
                    metrics_frames,
                    corpus_meetings,
                )
                .await
                .context("Full-app benchmark failed")?;
                print!("{}", format_full_benchmark_report(&report));
            } else {
                let report =
                    run_phase1_benchmark(dsp_seconds, replay_seconds, silero_vad_model.as_deref())
                        .await
                        .context("Phase 1 benchmark failed")?;
                print!("{}", format_benchmark_report(&report));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "windows")]
fn run_devices() -> Result<()> {
    let backend = WindowsWasapiBackend::new();
    let inputs = backend
        .list_input_devices()
        .context("failed to list audio input devices")?;
    let outputs = backend
        .list_output_devices()
        .context("failed to list audio output devices")?;

    println!("Input Devices (Microphone):");
    print_device_list(&inputs);
    println!();
    println!("Output Devices (System Loopback):");
    print_device_list(&outputs);
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn run_devices() -> Result<()> {
    anyhow::bail!("live WASAPI audio device enumeration is only supported on Windows")
}

#[cfg(target_os = "windows")]
fn print_device_list(devices: &[AudioDeviceInfo]) {
    if devices.is_empty() {
        println!("  (none)");
        return;
    }
    for dev in devices {
        let marker = if dev.is_default {
            "[DEFAULT]"
        } else {
            "         "
        };
        println!(
            "  {marker} {} | {} Hz | {} ch | id={}",
            dev.name, dev.sample_rate, dev.channels, dev.id
        );
    }
}

#[cfg(target_os = "windows")]
async fn run_record_test(
    seconds: u64,
    out: PathBuf,
    headphone: bool,
    input_device: Option<&str>,
    output_device: Option<&str>,
) -> Result<()> {
    ensure!(seconds > 0, "--seconds must be at least 1");
    validate_output_wav_path(&out)?;

    let dsp_cfg = DspConfig {
        headphone_mode: headphone,
        ..DspConfig::default()
    };
    let backend = Arc::new(WindowsWasapiBackend::new());
    let mut session = AudioCaptureEngine::start(
        backend,
        input_device,
        output_device,
        dsp_cfg,
        Some(out.clone()),
    )
    .context("failed to start dual-channel audio capture")?;

    println!(
        "Recording {seconds}s to {} (headphone_mode={headphone})...",
        out.display()
    );

    let deadline = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);

    let mut frame_count = 0_u64;
    let mut meter_count = 0_u64;

    loop {
        tokio::select! {
            () = &mut deadline => break,
            maybe_frame = session.audio_rx.recv() => {
                if maybe_frame.is_none() {
                    break;
                }
                frame_count += 1;
            }
            maybe_meter = session.meter_rx.recv() => {
                if let Some(meter) = maybe_meter {
                    meter_count += 1;
                    if meter_count % 20 == 1 {
                        println!(
                            "  [{:>6} ms] {:?}: rms={:.4}, peak={:.4}",
                            meter.timestamp_ms, meter.channel, meter.rms, meter.peak
                        );
                    }
                }
            }
        }
    }

    let stats = tokio::task::spawn_blocking(move || session.stop())
        .await
        .context("capture stop task panicked")?
        .context("failed to finalize capture session")?;

    println!("Saved stereo WAV (Left=You, Right=Them): {}", out.display());
    println!(
        "Stats: frames_16khz={frame_count}, you_dropped_samples={}, them_dropped_samples={}, wav_dropped_frames={}",
        stats.you_dropped_samples, stats.them_dropped_samples, stats.wav_dropped_frames
    );
    Ok(())
}

#[cfg(not(target_os = "windows"))]
async fn run_record_test(
    _seconds: u64,
    _out: PathBuf,
    _headphone: bool,
    _input_device: Option<&str>,
    _output_device: Option<&str>,
) -> Result<()> {
    anyhow::bail!("live WASAPI audio recording is only supported on Windows")
}

async fn run_replay_wav(
    wav: PathBuf,
    models_dir: PathBuf,
    lang: CliLang,
    pipeline: CliPipeline,
    accept_non_commercial: bool,
    headphone: bool,
) -> Result<()> {
    anyhow::ensure!(wav.is_file(), "WAV file not found: {}", wav.display());
    anyhow::ensure!(
        models_dir.is_dir(),
        "models directory not found: {}",
        models_dir.display()
    );
    let session_cfg = SttSessionConfig {
        language: lang.into(),
        vi_pipeline: pipeline.into(),
        models_dir,
        non_commercial_license_accepted: accept_non_commercial,
        ..SttSessionConfig::default()
    };

    let mut provider = LocalSttProvider::from_config(&session_cfg)
        .context("failed to initialize local STT provider")?;
    let dsp_cfg = DspConfig {
        headphone_mode: headphone,
        ..DspConfig::default()
    };

    let report = replay_stereo_wav_with_provider(&wav, dsp_cfg, &mut provider, session_cfg)
        .await
        .context("stereo WAV replay failed")?;

    for ev in &report.events {
        println!("{}", format_transcript_line(ev));
    }
    println!();
    print!("{}", format_replay_summary(&report));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_all_four_subcommands_and_flags() {
        assert!(Cli::try_parse_from(["call-agent-probe", "devices"]).is_ok());
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "record-test",
            "--seconds",
            "10",
            "--out",
            "scratch.wav",
            "--headphone",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "replay-wav",
            "--wav",
            "call.wav",
            "--models-dir",
            "models",
            "--lang",
            "bilingual",
            "--pipeline",
            "mit-2pass",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "replay-wav",
            "--wav",
            "call.wav",
            "--models-dir",
            "models",
            "--lang",
            "vi",
            "--pipeline",
            "optin-zipformer",
            "--accept-non-commercial",
        ])
        .is_ok());
        assert!(Cli::try_parse_from(["call-agent-probe", "manifest"]).is_ok());
        assert!(
            Cli::try_parse_from(["call-agent-probe", "manifest", "--models-dir", "models"]).is_ok()
        );
        assert!(Cli::try_parse_from(["call-agent-probe", "benchmark"]).is_ok());
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "benchmark",
            "--dsp-seconds",
            "60",
            "--replay-seconds",
            "30",
        ])
        .is_ok());
    }

    #[test]
    fn cli_rejects_zero_and_excessive_record_test_seconds() {
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "record-test",
            "--seconds",
            "0",
            "--out",
            "scratch.wav",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "call-agent-probe",
            "record-test",
            "--seconds",
            "999999999",
            "--out",
            "scratch.wav",
        ])
        .is_err());
    }
}
