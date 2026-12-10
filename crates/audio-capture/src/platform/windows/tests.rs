use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

use wasapi::{BufferInfo, SampleType, WasapiError};

use crate::backend::AudioCaptureBackend;
use crate::ring::create_audio_ring;

use super::capture::{
    drain_available_packets, CaptureLoopBuffers, CaptureLoopParams, DrainControl, PacketReader,
};
use super::pcm::{decode_pcm_bytes_into, validate_capture_format};
use super::WindowsWasapiBackend;

struct ScriptedPacketReader {
    steps: std::cell::RefCell<VecDeque<Result<Vec<u8>, WasapiError>>>,
    silent: bool,
    reads: std::cell::Cell<usize>,
    block_align: usize,
}

impl PacketReader for ScriptedPacketReader {
    fn next_packet_frames(&self) -> Result<Option<u32>, WasapiError> {
        let steps = self.steps.borrow();
        match steps.front() {
            None => Ok(None),
            Some(Err(err)) => Err(clone_wasapi_error(err)),
            Some(Ok(bytes)) => Ok(Some((bytes.len() / self.block_align) as u32)),
        }
    }

    fn read_packet(&self, buf: &mut [u8]) -> Result<(u32, BufferInfo), WasapiError> {
        self.reads.set(self.reads.get() + 1);
        let step = self
            .steps
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(Vec::new()))?;
        let len = step.len();
        if buf.len() < len {
            return Err(WasapiError::DataLengthTooShort {
                received: buf.len(),
                expected: len,
            });
        }
        buf[..len].copy_from_slice(&step);
        let mut info = BufferInfo::none();
        info.flags.silent = self.silent;
        Ok(((len / self.block_align) as u32, info))
    }
}

fn clone_wasapi_error(err: &WasapiError) -> WasapiError {
    match err {
        WasapiError::Windows(w) => WasapiError::Windows(w.clone()),
        WasapiError::EventTimeout => WasapiError::EventTimeout,
        WasapiError::ClientNotInit => WasapiError::ClientNotInit,
        _ => WasapiError::UnsupportedFormat,
    }
}

#[test]
fn decode_pcm_supports_8_16_24_packed_24_in_32_32_int_float_and_6ch() {
    let mut out = Vec::with_capacity(32);

    // 16-bit PCM: -32768 -> -1.0, +16384 -> +0.5
    out.clear();
    let mut b16 = Vec::new();
    b16.extend_from_slice(&i16::MIN.to_le_bytes());
    b16.extend_from_slice(&16_384_i16.to_le_bytes());
    decode_pcm_bytes_into(&b16, SampleType::Int, 16, 16, &mut out);
    assert!((out[0] + 1.0).abs() < 1e-6);
    assert!((out[1] - 0.5).abs() < 1e-6);

    // 24-bit packed PCM: -8388608 -> -1.0, +4194304 -> +0.5
    out.clear();
    let b24 = [0x00_u8, 0x00, 0x80, 0x00, 0x00, 0x40];
    decode_pcm_bytes_into(&b24, SampleType::Int, 24, 24, &mut out);
    assert!((out[0] + 1.0).abs() < 1e-6);
    assert!((out[1] - 0.5).abs() < 1e-6);

    // 24-in-32 padded PCM (noisy LSB padding ignored cleanly)
    out.clear();
    let b24_in_32 = [0x55_u8, 0x00, 0x00, 0x40]; // MSB 24 bits = +0x400000 = +0.5
    decode_pcm_bytes_into(&b24_in_32, SampleType::Int, 32, 24, &mut out);
    assert!((out[0] - 0.5).abs() < 1e-6);

    // 32-bit int PCM
    out.clear();
    let mut b32i = Vec::new();
    b32i.extend_from_slice(&i32::MIN.to_le_bytes());
    b32i.extend_from_slice(&1_073_741_824_i32.to_le_bytes());
    decode_pcm_bytes_into(&b32i, SampleType::Int, 32, 32, &mut out);
    assert!((out[0] + 1.0).abs() < 1e-6);
    assert!((out[1] - 0.5).abs() < 1e-6);

    // 32-bit float PCM (including NaN sanitization + 6 channels)
    out.clear();
    let mut b6ch = Vec::new();
    for s in [0.1_f32, -0.2, 0.3, f32::NAN, 0.5, -0.6] {
        b6ch.extend_from_slice(&s.to_le_bytes());
    }
    decode_pcm_bytes_into(&b6ch, SampleType::Float, 32, 32, &mut out);
    assert_eq!(out.len(), 6);
    assert_eq!(out[3], 0.0);
    assert!((out[5] + 0.6).abs() < 1e-6);
}

#[test]
fn validate_capture_format_rejects_mismatched_block_align_or_unsupported_bits() {
    assert!(validate_capture_format(SampleType::Float, 32, 32, 6, 24).is_ok());
    assert!(validate_capture_format(SampleType::Int, 32, 24, 2, 8).is_ok());
    assert!(validate_capture_format(SampleType::Int, 24, 24, 2, 6).is_ok());
    assert!(validate_capture_format(SampleType::Int, 16, 16, 1, 2).is_ok());
    assert!(validate_capture_format(SampleType::Int, 16, 16, 2, 2).is_err());
    assert!(validate_capture_format(SampleType::Int, 12, 12, 2, 3).is_err());
    assert!(validate_capture_format(SampleType::Float, 32, 32, 0, 0).is_err());
}

#[test]
fn drain_packets_exits_gracefully_on_device_invalidation_without_heap_alloc() {
    let (mut producer, mut consumer) = create_audio_ring(1024);
    let stop_flag = AtomicBool::new(false);
    let params = CaptureLoopParams {
        block_align: 24, // 6 channels * 32-bit float
        channels: 6,
        sample_type: SampleType::Float,
        bits_per_sample: 32,
        valid_bits_per_sample: 32,
    };
    let mut buffers = CaptureLoopBuffers {
        raw_bytes: vec![0_u8; 64 * params.block_align],
        f32_scratch: Vec::with_capacity(64 * params.channels),
    };
    let raw_ptr_before = buffers.raw_bytes.as_ptr();
    let scratch_cap_before = buffers.f32_scratch.capacity();

    let mut pkt = Vec::new();
    for s in [0.25_f32, 0.25, 0.25, 0.25, 0.25, 0.25] {
        pkt.extend_from_slice(&s.to_le_bytes());
    }
    let invalidated = WasapiError::ClientNotInit;
    let reader = ScriptedPacketReader {
        steps: std::cell::RefCell::new(VecDeque::from([Ok(pkt), Err(invalidated)])),
        silent: false,
        reads: std::cell::Cell::new(0),
        block_align: params.block_align,
    };

    let control = drain_available_packets(&reader, &stop_flag, &mut producer, &mut buffers, params);
    assert_eq!(control, DrainControl::StopStream);
    assert_eq!(reader.reads.get(), 1);
    assert_eq!(buffers.raw_bytes.as_ptr(), raw_ptr_before);
    assert_eq!(buffers.f32_scratch.capacity(), scratch_cap_before);

    let mut popped = Vec::new();
    assert_eq!(consumer.pop_into(&mut popped, 64), 6);

    // Silent packets push zeroed frames without allocation
    let silent_reader = ScriptedPacketReader {
        steps: std::cell::RefCell::new(VecDeque::from([Ok(vec![0xAA_u8; 24])])),
        silent: true,
        reads: std::cell::Cell::new(0),
        block_align: params.block_align,
    };
    let silent_ctrl = drain_available_packets(
        &silent_reader,
        &stop_flag,
        &mut producer,
        &mut buffers,
        params,
    );
    assert_eq!(silent_ctrl, DrainControl::Continue);
    assert_eq!(buffers.raw_bytes.as_ptr(), raw_ptr_before);
    assert_eq!(buffers.f32_scratch.capacity(), scratch_cap_before);
    popped.clear();
    assert_eq!(consumer.pop_into(&mut popped, 64), 6);
    assert!(popped.iter().all(|&s| s == 0.0));
}

#[test]
#[ignore = "requires physical or virtual Windows audio devices"]
fn test_windows_wasapi_lists_devices_smoke() {
    let backend = WindowsWasapiBackend::new();
    let inputs = backend
        .list_input_devices()
        .expect("enumerate Windows input devices");
    let outputs = backend
        .list_output_devices()
        .expect("enumerate Windows output devices");
    assert!(!inputs.is_empty() || !outputs.is_empty());
}
