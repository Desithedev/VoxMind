use std::sync::Arc;
use std::time::Duration;

use audio_capture::{
    AlignedFramePair, AudioCaptureEngine, AudioStreamFormat, DspConfig, MockAudioBackend,
    StereoWavRecorder,
};
use core_types::SpeakerChannel;
use tempfile::tempdir;

#[test]
fn test_wav_writer_writes_valid_stereo_48khz_left_you_right_them() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("test_call.wav");
    let recorder = StereoWavRecorder::start(&path, 64).expect("start recorder");

    let frame = AlignedFramePair {
        timestamp_ms: 0,
        you_48khz: [0.5_f32; 480],
        them_48khz: [-0.25_f32; 480],
        you_16khz: [0.0; 160],
        them_16khz: [0.0; 160],
    };
    assert!(recorder.try_push_frame(&frame));
    let out_path = recorder.finish().expect("finish wav");

    let mut reader = hound::WavReader::open(&out_path).expect("open wav");
    assert_eq!(reader.spec().channels, 2);
    assert_eq!(reader.spec().sample_rate, 48_000);
    let samples: Vec<i16> = reader
        .samples::<i16>()
        .map(|s| s.expect("sample"))
        .collect();
    assert_eq!(samples.len(), 960);
    assert!(samples[0] > 15_000); // Left channel (You = +0.5)
    assert!(samples[1] < -7_000); // Right channel (Them = -0.25)
}

#[test]
fn test_wav_writer_drops_when_bounded_channel_full_without_stalling_dsp() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("drop_test.wav");
    let recorder = StereoWavRecorder::start(&path, 2).expect("start tiny bounded recorder");
    let frame = AlignedFramePair {
        timestamp_ms: 0,
        you_48khz: [0.1; 480],
        them_48khz: [0.1; 480],
        you_16khz: [0.0; 160],
        them_16khz: [0.0; 160],
    };
    let mut rejected = 0;
    for _ in 0..500 {
        if !recorder.try_push_frame(&frame) {
            rejected += 1;
        }
    }
    assert_eq!(rejected as u64, recorder.dropped_frames());
    let _ = recorder.finish().expect("finish");
}

#[tokio::test]
async fn test_capture_engine_end_to_end_with_mock_backend() {
    let dir = tempdir().expect("tempdir");
    let wav_path = dir.path().join("session.wav");
    let backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));

    let mut session = AudioCaptureEngine::start(
        backend.clone(),
        None,
        None,
        DspConfig::default(),
        Some(wav_path.clone()),
    )
    .expect("start engine");

    backend.push_mock_samples(SpeakerChannel::You, &vec![0.15_f32; 4_800]);
    backend.push_mock_samples(SpeakerChannel::Them, &vec![0.10_f32; 4_800]);

    let first = tokio::time::timeout(Duration::from_secs(2), session.audio_rx.recv())
        .await
        .expect("timeout waiting audio frame")
        .expect("audio frame present");
    assert_eq!(first.you_16khz.len(), 160);
    assert_eq!(first.them_16khz.len(), 160);

    let stats = session.stop().expect("stop engine");
    assert_eq!(stats.you_dropped_samples, 0);
    assert!(wav_path.exists());
}

#[test]
fn test_wav_recorder_rejects_empty_and_directory_paths() {
    let dir = tempdir().expect("tempdir");
    assert!(StereoWavRecorder::start(std::path::Path::new(""), 8).is_err());
    assert!(StereoWavRecorder::start(std::path::Path::new("."), 8).is_err());
    assert!(StereoWavRecorder::start(dir.path(), 8).is_err());
    assert!(StereoWavRecorder::start(&dir.path().join("valid.wav"), 0).is_err());
}
