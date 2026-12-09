use audio_capture::{
    compute_rms_and_peak, create_audio_ring, AudioCaptureBackend, AudioStreamFormat,
    MockAudioBackend,
};
use core_types::SpeakerChannel;

#[test]
fn test_ring_buffer_backpressure_counts_drops_without_blocking() {
    let (mut tx, mut rx) = create_audio_ring(4);
    let dropped_first = tx.push_slice_lossy(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(dropped_first, 2);
    assert_eq!(tx.dropped_samples(), 2);
    assert_eq!(rx.dropped_samples(), 2);

    let mut out = Vec::new();
    let popped = rx.pop_into(&mut out, 8);
    assert_eq!(popped, 4);
    assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0]);

    let dropped_after = tx.push_slice_lossy(&[7.0, 8.0]);
    assert_eq!(dropped_after, 0);
    assert_eq!(tx.dropped_samples(), 2);
}

#[test]
fn test_rms_meter_silence_and_sine_wave() {
    assert_eq!(compute_rms_and_peak(&[]), (0.0, 0.0));
    assert_eq!(compute_rms_and_peak(&[0.0; 160]), (0.0, 0.0));

    let samples: Vec<f32> = (0..480)
        .map(|i| 0.5_f32 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin())
        .collect();
    let (rms, peak) = compute_rms_and_peak(&samples);
    assert!((rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.02);
    assert!(peak > 0.49 && peak <= 0.51);
}

#[test]
fn test_mock_backend_produces_independent_you_and_them_streams() {
    let backend = MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 2,
        },
        1024,
    );
    let mut handles = backend
        .start_capture(None, None)
        .expect("start mock capture");
    backend.push_mock_samples(SpeakerChannel::You, &[0.25, -0.25]);
    backend.push_mock_samples(SpeakerChannel::Them, &[0.75, 0.75, -0.75, -0.75]);

    let mut you_out = Vec::new();
    let mut them_out = Vec::new();
    handles.you_rx.pop_into(&mut you_out, 16);
    handles.them_rx.pop_into(&mut them_out, 16);
    assert_eq!(you_out, vec![0.25, -0.25]);
    assert_eq!(them_out, vec![0.75, 0.75, -0.75, -0.75]);
}
