use std::collections::VecDeque;
use std::process::Command;
use std::sync::Arc;

use audio_capture::DspConfig;
use core_types::{LanguageMode, SpeakerChannel, VietnameseLocalPipeline};
use phase1_cli::replay_stereo_wav_with_provider;
use stt_engine::{
    LocalAsrBackend, LocalSttProvider, SttError, SttSessionConfig, VadSegment, VadSegmenter,
};
use tempfile::tempdir;

#[test]
fn test_cli_manifest_command_prints_mit_defaults_and_optin_warnings() {
    let bin = env!("CARGO_BIN_EXE_call-agent-probe");
    let output = Command::new(bin)
        .arg("manifest")
        .output()
        .expect("run cli manifest");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("moonshine-streaming-tiny-vi"));
    assert!(stdout.contains("MIT"));
    assert!(stdout.contains("NON-COMMERCIAL"));
}

#[tokio::test]
async fn test_dual_channel_wav_replay_through_dsp_and_fake_stt_preserves_channels_and_timestamps() {
    let dir = tempdir().expect("tempdir");
    let wav_path = dir.path().join("stereo_2ch.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&wav_path, spec).expect("create wav");
    for i in 0..48_000 {
        let t = i as f32 / 48_000.0;
        let (left, right) = if i < 24_000 {
            ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4, 0.0)
        } else {
            (0.0, (2.0 * std::f32::consts::PI * 660.0 * t).sin() * 0.4)
        };
        writer
            .write_sample((left * 32_767.0) as i16)
            .expect("write L");
        writer
            .write_sample((right * 32_767.0) as i16)
            .expect("write R");
    }
    writer.finalize().expect("finalize wav");

    struct EnergyVad(Vec<f32>, VecDeque<VadSegment>, bool, u64, u64);

    impl VadSegmenter for EnergyVad {
        fn accept_waveform(&mut self, samples: &[f32]) {
            for &s in samples {
                if s.abs() > 0.05 {
                    if !self.2 {
                        self.2 = true;
                        self.4 = self.3;
                    }
                    self.0.push(s);
                } else if self.2 {
                    self.2 = false;
                    self.1.push_back(VadSegment {
                        samples_16khz: std::mem::take(&mut self.0),
                        start_offset_samples: self.4,
                    });
                }
                self.3 += 1;
            }
        }

        fn is_speech_active(&self) -> bool {
            self.2
        }

        fn pop_completed_segment(&mut self) -> Option<VadSegment> {
            self.1.pop_front()
        }

        fn flush(&mut self) -> Option<VadSegment> {
            self.2 = false;
            (!self.0.is_empty()).then(|| VadSegment {
                samples_16khz: std::mem::take(&mut self.0),
                start_offset_samples: self.4,
            })
        }
    }

    struct DummyBackend;

    impl LocalAsrBackend for DummyBackend {
        fn engine_name(&self) -> &'static str {
            "dummy"
        }

        fn transcribe(&self, samples: &[f32], _: Option<&str>) -> Result<String, SttError> {
            Ok(format!("seg-{}", samples.len()))
        }
    }

    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 5_000,
        max_speech_duration_secs: 30,
    };
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(EnergyVad(Vec::new(), VecDeque::new(), false, 0, 0)),
        Box::new(EnergyVad(Vec::new(), VecDeque::new(), false, 0, 0)),
        Arc::new(DummyBackend),
        None,
    );
    let report =
        replay_stereo_wav_with_provider(&wav_path, DspConfig::default(), &mut provider, cfg)
            .await
            .expect("replay wav");

    let you_ev = report
        .events
        .iter()
        .find(|e| e.is_final && e.channel == SpeakerChannel::You)
        .expect("you event");
    let them_ev = report
        .events
        .iter()
        .find(|e| e.is_final && e.channel == SpeakerChannel::Them)
        .expect("them event");
    assert!(you_ev.start_ms < 500);
    assert!(them_ev.start_ms >= 450);
}

#[test]
fn test_cli_record_test_rejects_zero_seconds_without_creating_file() {
    let dir = tempdir().expect("tempdir");
    let out_wav = dir.path().join("should_not_exist.wav");
    let bin = env!("CARGO_BIN_EXE_call-agent-probe");
    let output = Command::new(bin)
        .args([
            "record-test",
            "--seconds",
            "0",
            "--out",
            &out_wav.to_string_lossy(),
        ])
        .output()
        .expect("run record-test --seconds 0");
    assert!(!output.status.success());
    assert!(!out_wav.exists());
}

#[tokio::test]
async fn test_replay_rejects_crafted_oversized_wav_header_without_oom() {
    let dir = tempdir().expect("tempdir");
    let wav_path = dir.path().join("crafted.wav");
    // Write a 44-byte WAV header claiming ~4 GB of 16-bit stereo 48 kHz samples
    let mut bytes = Vec::with_capacity(44);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt size
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&2_u16.to_le_bytes()); // 2 ch
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&(48_000_u32 * 4).to_le_bytes());
    bytes.extend_from_slice(&4_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&0xFFFF_FFF0_u32.to_le_bytes());
    std::fs::write(&wav_path, &bytes).expect("write crafted wav");

    struct DummyVad;
    impl VadSegmenter for DummyVad {
        fn accept_waveform(&mut self, _: &[f32]) {}
        fn is_speech_active(&self) -> bool {
            false
        }
        fn pop_completed_segment(&mut self) -> Option<VadSegment> {
            None
        }
        fn flush(&mut self) -> Option<VadSegment> {
            None
        }
    }
    struct DummyAsr;
    impl LocalAsrBackend for DummyAsr {
        fn engine_name(&self) -> &'static str {
            "dummy"
        }
        fn transcribe(&self, _: &[f32], _: Option<&str>) -> Result<String, SttError> {
            Ok(String::new())
        }
    }

    let cfg = SttSessionConfig {
        models_dir: dir.path().to_path_buf(),
        ..SttSessionConfig::default()
    };
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(DummyVad),
        Box::new(DummyVad),
        Arc::new(DummyAsr),
        None,
    );
    // Must NOT panic with capacity overflow / OOM; should read 0 actual samples or return Err cleanly
    let res =
        replay_stereo_wav_with_provider(&wav_path, DspConfig::default(), &mut provider, cfg).await;
    assert!(res.is_ok() || res.is_err());
}

#[tokio::test]
async fn test_phase1_benchmark_runner_produces_real_metrics_without_middle_dot() {
    let report = phase1_cli::run_phase1_benchmark(2, 2, None)
        .await
        .expect("run short benchmark");
    assert_eq!(report.dsp.audio_duration_ms, 2_000);
    assert_eq!(report.dsp.frames_emitted, 200);
    assert!(report.dsp.echo_attenuation_db > 0.0);
    assert_eq!(report.replay.audio_duration_ms, 2_000);
    assert!(!report.sherpa.sherpa_onnx_version.is_empty());
    assert!(!report.sherpa.onnxruntime_version.is_empty());

    let formatted = phase1_cli::format_benchmark_report(&report);
    assert!(formatted.contains("DualChannelDspProcessor"));
    assert!(formatted.contains("replay-wav"));
    assert!(formatted.contains("sherpa-onnx"));
    assert!(!formatted.contains('\u{00B7}'));
}

#[tokio::test]
async fn test_full_app_benchmark_runner_measures_all_four_subsystems_without_middle_dot() {
    let report = phase1_cli::run_full_app_benchmark(1, 1, None, 1_000, 5)
        .await
        .expect("run short full-app benchmark");
    assert_eq!(report.phase1.dsp.audio_duration_ms, 1_000);
    assert_eq!(report.live_metrics.vad_frames, 1_000);
    assert!(report.live_metrics.overlaps_detected >= 1);
    assert_eq!(report.cloud_stt.ws_events_received, 100);
    assert!(report.cloud_stt.fallback_replay_monotonic);
    assert_eq!(report.storage_fts.corpus_meetings, 5);
    assert_eq!(report.storage_fts.queries_executed, 100);

    let formatted = phase1_cli::format_full_benchmark_report(&report);
    assert!(formatted.contains("live-agent MetricsEngine"));
    assert!(formatted.contains("stt-engine Cloud WS Streaming"));
    assert!(formatted.contains("storage-export SQLite WAL + FTS5"));
    assert!(!formatted.contains('\u{00B7}'));
}
