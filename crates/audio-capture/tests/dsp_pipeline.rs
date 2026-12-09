use audio_capture::{
    create_audio_ring, AudioStreamFormat, ClockAligner, DspConfig, DualChannelDspProcessor,
};

#[test]
fn test_clock_aligner_pads_silence_when_loopback_idle() {
    let (mut you_tx, mut you_rx) = create_audio_ring(48_000);
    let (_them_tx, mut them_rx) = create_audio_ring(48_000);
    let mut aligner = ClockAligner::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
    )
    .expect("create aligner");

    let you_chunk = vec![0.2_f32; 4_800]; // 100ms
    you_tx.push_slice_lossy(&you_chunk);

    // Loopback has no samples while elapsed_ms = 100ms -> should produce ~10 frames padded with 0.0 for Them.
    let frames = aligner
        .step_tick(100, &mut you_rx, &mut them_rx)
        .expect("step tick");
    assert!((frames.len() as i32 - 10).abs() <= 2);
    for (ts, _you, them) in &frames {
        assert!(*ts <= 100);
        assert!(them.iter().all(|&s| s == 0.0));
    }
}

#[test]
fn test_dsp_pipeline_handles_mismatched_44100_stereo_and_48000_mono() {
    let (mut you_tx, mut you_rx) = create_audio_ring(48_000);
    let (mut them_tx, mut them_rx) = create_audio_ring(48_000);
    let mut dsp = DualChannelDspProcessor::new(
        AudioStreamFormat {
            sample_rate: 44_100,
            channels: 2,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        DspConfig::default(),
    )
    .expect("create dsp");

    // 200ms stereo 44.1 kHz (8820 * 2 = 17640 samples) and 200ms mono 48 kHz (9600 samples)
    let you_441_stereo: Vec<f32> = (0..17_640).map(|i| ((i % 100) as f32) * 0.002).collect();
    let them_48_mono: Vec<f32> = (0..9_600).map(|i| ((i % 80) as f32) * 0.002).collect();
    you_tx.push_slice_lossy(&you_441_stereo);
    them_tx.push_slice_lossy(&them_48_mono);

    let out = dsp
        .process_tick(200, &mut you_rx, &mut them_rx)
        .expect("process dsp");
    assert!(out.len() >= 15);
    assert_eq!(out[0].you_48khz.len(), 480);
    assert_eq!(out[0].you_16khz.len(), 160);
    assert_eq!(out[0].them_16khz.len(), 160);
}

#[test]
fn test_sonora_aec3_attenuates_synthetic_speaker_bleed_into_mic() {
    let (mut you_tx, mut you_rx) = create_audio_ring(96_000);
    let (mut them_tx, mut them_rx) = create_audio_ring(96_000);
    let mut dsp = DualChannelDspProcessor::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        DspConfig {
            aec_enabled: true,
            headphone_mode: false,
            noise_suppression: false,
            agc_enabled: false,
        },
    )
    .expect("create dsp");

    // 1.5s simulated speaker signal bleeding at 50% into mic with 10ms (480 samples) delay
    let total_samples = 72_000;
    let far_end: Vec<f32> = (0..total_samples)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            0.35 * (2.0 * std::f32::consts::PI * 300.0 * t).sin()
                + 0.25 * (2.0 * std::f32::consts::PI * 750.0 * t).sin()
        })
        .collect();
    let mut mic_bleed = vec![0.0_f32; total_samples];
    for i in 480..total_samples {
        mic_bleed[i] = 0.5 * far_end[i - 480];
    }

    them_tx.push_slice_lossy(&far_end);
    you_tx.push_slice_lossy(&mic_bleed);

    let frames = dsp
        .process_tick(1500, &mut you_rx, &mut them_rx)
        .expect("process aec");
    assert!(frames.len() >= 140);

    // Measure RMS of last 20 frames after adaptive filter converges vs raw mic bleed RMS
    let input_rms: f32 = (mic_bleed[48_000..].iter().map(|x| x * x).sum::<f32>()
        / (mic_bleed.len() - 48_000) as f32)
        .sqrt();
    let tail_samples: Vec<f32> = frames[frames.len() - 20..]
        .iter()
        .flat_map(|f| f.you_48khz)
        .collect();
    let output_rms: f32 =
        (tail_samples.iter().map(|x| x * x).sum::<f32>() / tail_samples.len() as f32).sqrt();
    assert!(
        output_rms < input_rms * 0.45,
        "AEC did not attenuate echo enough: input_rms={input_rms}, output_rms={output_rms}"
    );
}
