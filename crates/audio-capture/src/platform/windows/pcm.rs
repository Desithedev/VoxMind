//! WASAPI audio format validation and allocation-free PCM decoding into `f32`.

use wasapi::SampleType;

use crate::error::AudioError;

pub(super) fn validate_capture_format(
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    channels: usize,
    block_align: usize,
) -> Result<(), AudioError> {
    if channels == 0 || block_align == 0 {
        return Err(AudioError::StreamInitFailed(
            "WASAPI reported zero block alignment or channels".to_string(),
        ));
    }
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    if !bits_per_sample.is_multiple_of(8)
        || bytes_per_sample == 0
        || channels.checked_mul(bytes_per_sample) != Some(block_align)
    {
        return Err(AudioError::StreamInitFailed(format!(
            "inconsistent WASAPI block_align={block_align} for channels={channels}, bits={bits_per_sample}"
        )));
    }
    let supported = matches!(
        (sample_type, bits_per_sample, valid_bits_per_sample),
        (SampleType::Float, 32 | 64, _)
            | (SampleType::Int, 8 | 16 | 24, _)
            | (SampleType::Int, 32, 0 | 24 | 32)
    );
    if !supported {
        return Err(AudioError::StreamInitFailed(format!(
            "unsupported WASAPI format: {sample_type:?} {valid_bits_per_sample}/{bits_per_sample} bits"
        )));
    }
    Ok(())
}

pub(super) fn decode_pcm_bytes_into(
    bytes: &[u8],
    sample_type: SampleType,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    out: &mut Vec<f32>,
) {
    match (sample_type, bits_per_sample, valid_bits_per_sample) {
        (SampleType::Float, 32, _) => {
            for &chunk in bytes.as_chunks::<4>().0 {
                let sample = f32::from_le_bytes(chunk);
                out.push(if sample.is_finite() { sample } else { 0.0 });
            }
        }
        (SampleType::Float, 64, _) => {
            for &chunk in bytes.as_chunks::<8>().0 {
                let sample = f64::from_le_bytes(chunk);
                out.push(if sample.is_finite() {
                    sample as f32
                } else {
                    0.0
                });
            }
        }
        (SampleType::Int, 8, _) => {
            for &byte in bytes {
                out.push((f32::from(byte) - 128.0) / 128.0);
            }
        }
        (SampleType::Int, 16, _) => {
            for &chunk in bytes.as_chunks::<2>().0 {
                let sample = i16::from_le_bytes(chunk);
                out.push(f32::from(sample) / 32_768.0);
            }
        }
        (SampleType::Int, 24, _) => {
            for &chunk in bytes.as_chunks::<3>().0 {
                let signed = (i32::from(chunk[2] as i8) << 16)
                    | (i32::from(chunk[1]) << 8)
                    | i32::from(chunk[0]);
                out.push(signed as f32 / 8_388_608.0);
            }
        }
        (SampleType::Int, 32, 24) => {
            // WASAPI WAVEFORMATEXTENSIBLE 24-in-32 stores valid 24-bit signed audio in MSBs.
            for &chunk in bytes.as_chunks::<4>().0 {
                let raw = i32::from_le_bytes(chunk) >> 8;
                out.push(raw as f32 / 8_388_608.0);
            }
        }
        (SampleType::Int, 32, _) => {
            for &chunk in bytes.as_chunks::<4>().0 {
                let sample = i32::from_le_bytes(chunk);
                out.push((sample as f64 / 2_147_483_648.0) as f32);
            }
        }
        _ => {}
    }
}
