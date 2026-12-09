//! Audio signal level metering (RMS and peak amplitude).

use core_types::{AudioMeterReading, SpeakerChannel};

/// Computes linear root-mean-square (RMS) and peak amplitude over `samples`.
///
/// Returns `(0.0, 0.0)` when `samples` is empty. Non-finite samples are treated as `0.0`.
#[must_use]
pub fn compute_rms_and_peak(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }

    let mut sum_sq = 0.0_f64;
    let mut peak = 0.0_f32;
    for &sample in samples {
        let clean = if sample.is_finite() { sample } else { 0.0 };
        let abs = clean.abs();
        if abs > peak {
            peak = abs;
        }
        let val = f64::from(clean);
        sum_sq += val * val;
    }

    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    (rms, peak)
}

/// Builds an [`AudioMeterReading`] from `samples` for `channel` at `timestamp_ms`.
#[must_use]
pub fn build_meter_reading(
    channel: SpeakerChannel,
    samples: &[f32],
    timestamp_ms: u64,
) -> AudioMeterReading {
    let (rms, peak) = compute_rms_and_peak(samples);
    AudioMeterReading {
        channel,
        rms,
        peak,
        timestamp_ms,
    }
}
