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
