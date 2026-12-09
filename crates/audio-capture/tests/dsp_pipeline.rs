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

#[test]
fn test_mono_resampler_48khz_to_16khz_and_96khz_and_44100_stereo_preserve_samples_and_tone() {
    use audio_capture::MonoResampler;

    // 1. 48 kHz mono -> 16 kHz mono: push in non-480-sample chunks (317 samples) and flush remainder
    let mut r48 = MonoResampler::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        16_000,
    )
    .expect("48k->16k");
    let tone_48k: Vec<f32> = (0..48_000)
        .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 500.0 * (i as f32) / 48_000.0).sin())
        .collect();
    for chunk in tone_48k.chunks(317) {
        r48.push_interleaved(chunk).expect("push 48k");
    }
    r48.flush().expect("flush 48k");
    let mut out_16k = Vec::new();
    let mut frame_16k = [0.0_f32; 160];
    while r48.pop_10ms_frame(&mut frame_16k) {
        out_16k.extend_from_slice(&frame_16k);
    }
    assert_eq!(out_16k.len(), 16_000);
    let rms_16k = (out_16k[800..15_200].iter().map(|x| x * x).sum::<f32>() / 14_400.0).sqrt();
    assert!(
        (rms_16k - 0.4 / std::f32::consts::SQRT_2).abs() < 0.02,
        "48k->16k RMS mismatch: {rms_16k}"
    );

    // 2. 44.1 kHz stereo -> 48 kHz mono -> 16 kHz mono via DualChannelDspProcessor
    let (mut you_tx, mut you_rx) = create_audio_ring(192_000);
    let (mut them_tx, mut them_rx) = create_audio_ring(192_000);
    let mut dsp = DualChannelDspProcessor::new(
        AudioStreamFormat {
            sample_rate: 44_100,
            channels: 2,
        },
        AudioStreamFormat {
            sample_rate: 96_000,
            channels: 1,
        },
        DspConfig {
            aec_enabled: false,
            headphone_mode: true,
            noise_suppression: false,
            agc_enabled: false,
        },
    )
    .expect("create 44.1k stereo + 96k mono dsp");

    // 1.0s of 44.1 kHz stereo (interleaved 88_200 floats) and 1.0s of 96 kHz mono (96_000 floats)
    let mut you_441_stereo = Vec::with_capacity(44_100 * 2);
    for i in 0..44_100 {
        let s = 0.35 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 44_100.0).sin();
        you_441_stereo.push(s);
        you_441_stereo.push(s);
    }
    let them_96_mono: Vec<f32> = (0..96_000)
        .map(|i| 0.30 * (2.0 * std::f32::consts::PI * 660.0 * (i as f32) / 96_000.0).sin())
        .collect();

    // Push in odd-sized chunk boundaries to exercise partial interleaved + remainder buffering
    let mut frames_collected = Vec::new();
    let mut y_off = 0usize;
    let mut t_off = 0usize;
    for step in 1..=100u64 {
        let y_end = ((step as usize * 44_100 * 2) / 100).min(you_441_stereo.len());
        let t_end = ((step as usize * 96_000) / 100).min(them_96_mono.len());
        // Make y_end intentionally odd on alternating ticks to split stereo pairs across calls
        let y_end = if step % 2 == 1 && y_end > y_off + 1 {
            y_end - 1
        } else {
            y_end
        };
        you_tx.push_slice_lossy(&you_441_stereo[y_off..y_end]);
        them_tx.push_slice_lossy(&them_96_mono[t_off..t_end]);
        y_off = y_end;
        t_off = t_end;
        let out = dsp
            .process_tick(step * 10, &mut you_rx, &mut them_rx)
            .expect("process 44.1k/96k tick");
        frames_collected.extend(out);
    }
    assert_eq!(frames_collected.len(), 100);
    // Verify no zero-padded 16 kHz frames after initial 10 ms FIR ramp-up
    for (idx, frame) in frames_collected.iter().enumerate().skip(2) {
        let y_rms = (frame.you_16khz.iter().map(|x| x * x).sum::<f32>() / 160.0).sqrt();
        let t_rms = (frame.them_16khz.iter().map(|x| x * x).sum::<f32>() / 160.0).sqrt();
        assert!(
            y_rms > 0.15,
            "unexpected zero/drop artifact in you_16khz at frame {idx}: rms={y_rms}"
        );
        assert!(
            t_rms > 0.12,
            "unexpected zero/drop artifact in them_16khz at frame {idx}: rms={t_rms}"
        );
    }
}

#[test]
fn test_dsp_resampler_priming_latency_emits_no_zero_padded_frames_and_drops_no_samples() {
    use audio_capture::MonoResampler;

    // 22.05 kHz -> 16 kHz has fft_size_in = 441 vs in_chunk_len = 220 (priming latency of 2 chunks
    // followed by 320-sample bursts = 2x 10ms frames). Verify pop_10ms_frame returns false until
    // full frame ready and preserves exact total frames across bursts without zero-padding.
    let mut r = MonoResampler::new(
        AudioStreamFormat {
            sample_rate: 22_050,
            channels: 1,
        },
        16_000,
    )
    .expect("22.05k->16k");

    let input: Vec<f32> = (0..22_050)
        .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 300.0 * (i as f32) / 22_050.0).sin())
        .collect();
    let mut popped = Vec::new();
    let mut frame = [0.0_f32; 160];

    for chunk in input.chunks(220) {
        r.push_interleaved(chunk).expect("push 22.05k");
        while r.pop_10ms_frame(&mut frame) {
            popped.extend_from_slice(&frame);
        }
    }
    r.flush().expect("flush 22.05k");
    while r.pop_10ms_frame(&mut frame) {
        popped.extend_from_slice(&frame);
    }

    // 1.0s at 16 kHz = 16_000 samples (100 frames)
    assert_eq!(popped.len(), 16_000);
    // Ensure middle frames have no zero-padded holes
    for (idx, chunk) in popped
        .as_chunks::<160>()
        .0
        .iter()
        .enumerate()
        .skip(2)
        .take(95)
    {
        let rms = (chunk.iter().map(|x| x * x).sum::<f32>() / 160.0).sqrt();
        assert!(
            rms > 0.25,
            "dropped/zero-padded frame detected at frame {idx}: rms={rms}"
        );
    }
}
