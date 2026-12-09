# Phase 1 Security, Logic Audit & Release Benchmark Report

**Date:** 2026-12-09
**Scope:** `crates/core-types`, `crates/audio-capture`, `crates/stt-engine`, `tools/phase1-cli`
**Environment:** AMD Ryzen 7 7435HS (8 cores / 16 threads), Windows 11 Home Single Language 10.0.26300, `rustc 1.99.1` / `cargo 1.99.1`

---

## 1. Executive Summary

A full line-by-line security, concurrency, FFI safety, DSP, and CLI input validation audit of all Phase 1 Rust crates identified **9 concrete defects** (including path traversal, empty 0-byte model acceptance, Windows `System32\onnxruntime.dll` shadowing in test targets, silent zero-padding/remainder risk in 16 kHz DSP draining, missing PCM 24-in-32 decoding, infinite capture-thread spin on WASAPI device invalidation, concurrent same-channel `push_audio` event reordering, post-flush license gate checks in language switching, and crafted WAV header OOM allocation risk).

Every defect was covered with a failing-first TDD regression test before implementing the fix. All workspace tests (debug and release), `clippy --all-targets -- -D warnings`, `cargo fmt --check`, and `cargo doc` pass cleanly with zero `.unwrap()` / `.expect()` / `panic!` / `todo!` in non-test production code and zero `U+00B7` middle-dot characters.

---

## 2. Part 1 - Security & Logic Findings and TDD Regression Fixes

### 2.1 `crates/stt-engine/src/manifest.rs` & `error.rs`: Path Traversal & 0-Byte Model Rejection
- **Finding:** `validate_model_dir` joined `models_dir.join(&entry.id)` and `model_dir.join(&file.relative_path)` without checking path components, allowing `..`, `.`, leading `/` or `\`, drive prefixes (`C:\`, `C:`), UNC paths, colons (NTFS ADS), or interior NULs. In addition, 0-byte files passed validation whenever `sha256` was `None` or `verify_checksum` was `false`.
- **Fix:** Added typed `SttError::InvalidModelPath` and `SttError::ModelFileEmpty` variants in `crates/stt-engine/src/error.rs`. Updated `validate_model_dir` in `crates/stt-engine/src/manifest.rs` to validate `entry.id` (single `Component::Normal`, no separators, colons, or NULs) and `file.relative_path` (non-empty, relative, all `Component::Normal`, no colons or NULs) before touching disk, verify canonical symlink containment within `models_dir`, and reject 0-byte files regardless of `verify_checksum`.
- **Regression Test:** `manifest::tests::validate_model_dir_rejects_path_traversal_and_empty_files` (`crates/stt-engine/src/manifest.rs`).

### 2.2 `crates/audio-capture/src/dsp.rs`, `resampler.rs`, `aligner.rs`: `pop_10ms_frame`, Priming Latency, Remainder Flush & OOM Guard
- **Finding 1 (`dsp.rs`):** `DualChannelDspProcessor::process_tick` discarded the `bool` return from `self.you_to_16k.pop_10ms_frame(&mut you_16khz)` / `them_to_16k`. If `FftFixedIn` had priming latency (`pop_10ms_frame` returning `false`) or emitted multi-frame bursts, `process_tick` emitted zero-padded `[0.0; 160]` frames and orphaned buffered samples in `mono_out`.
- **Finding 2 (`resampler.rs`):** `MonoResampler` lacked a `flush()` method to drain sub-chunk remainders and internal `FftFixedIn` overlap at end-of-stream, and did not sanitize non-finite input floats before FFT resampling.
- **Finding 3 (`aligner.rs`):** `ClockAligner::step_tick` sized `Vec::with_capacity(ready_pairs.max(expected_additional))` directly from `elapsed_ms`, risking an OOM panic on extreme monotonic clock jumps (e.g., OS sleep).
- **Fix:** Added `pending_48k: VecDeque` buffering and a synchronized `drain_ready_pairs` loop plus `DualChannelDspProcessor::flush()` in `crates/audio-capture/src/dsp.rs` so 16 kHz frames only emit when both resamplers hold complete 10 ms frames and never emit silent zero-padding artifacts. Added `MonoResampler::flush()` (bounded to exact expected resampled output length) and `NaN`/`Inf` sanitization in `crates/audio-capture/src/resampler.rs`. Capped initial `Vec::with_capacity` hint in `crates/audio-capture/src/aligner.rs` to `16_384` frames. Wired `dsp.flush()` into `AudioCaptureEngine` shutdown drain (`crates/audio-capture/src/engine.rs`) and `replay_stereo_wav_with_timings` (`tools/phase1-cli/src/lib.rs`).
- **Regression Tests:**
  - `dsp::tests::priming_latency_queues_pending_48k_without_zero_padding_16khz` (`crates/audio-capture/src/dsp.rs`)
  - `test_mono_resampler_48khz_to_16khz_and_96khz_and_44100_stereo_preserve_samples_and_tone` (`crates/audio-capture/tests/dsp_pipeline.rs`)
  - `test_dsp_resampler_priming_latency_emits_no_zero_padded_frames_and_drops_no_samples` (`crates/audio-capture/tests/dsp_pipeline.rs`)

### 2.3 `crates/audio-capture/src/platform/windows.rs`: PCM Formats, >2 Channels, Disconnect Spin & Zero-Allocation Packet Loop
- **Finding 1 (PCM Decoding & Validation):** `decode_pcm_bytes_into` ignored `wave_fmt.get_validbitspersample()` (mis-scaling 24-in-32 padded PCM when padding bits are non-zero), lacked 8-bit unsigned PCM and 64-bit float decoding, and silently ignored unsupported formats (`_ => {}`) instead of failing stream initialization cleanly.
- **Finding 2 (Device Disconnect Infinite Spin):** In `capture_loop`, `Err(_)` from `get_next_packet_size()` or `read_from_device()` (such as `AUDCLNT_E_DEVICE_INVALIDATED` or `AUDCLNT_E_SERVICE_NOT_RUNNING`) only exited the inner packet loop while the outer `while !stop_flag` loop continued spinning. Similarly, an oversized packet `break` left the packet unconsumed and looped indefinitely.
- **Finding 3 (Overflow / RAII / Allocation Safety):** Buffer capacity multiplications in `run_capture_thread` were unchecked (`capacity_frames * block_align`), and `windows.rs` had no unit test coverage for PCM decoding or device invalidation.
- **Fix:** Added `validate_capture_format`, `valid_bits_per_sample` handling (including 24-in-32 bit-shift `>> 8`, 8-bit unsigned, 16-bit, 24-bit packed, 32-bit int, 32-bit float, 64-bit float, and `>2` channels), checked buffer capacity multiplications (`checked_mul`), zero heap allocation inside `drain_available_packets`, `is_fatal_stream_error` + `DrainControl::StopStream` clean thread exit on device disconnect/invalidation, and explicit COM object drop order before thread exit. Zero `unsafe` blocks exist in `windows.rs` itself.
- **Regression Tests:**
  - `platform::windows::tests::decode_pcm_supports_8_16_24_packed_24_in_32_32_int_float_and_6ch`
  - `platform::windows::tests::validate_capture_format_rejects_mismatched_block_align_or_unsupported_bits`
  - `platform::windows::tests::drain_packets_exits_gracefully_on_device_invalidation_without_heap_alloc`

### 2.4 `crates/stt-engine/src/local.rs`, `backend.rs`, `vad.rs`, `build.rs`: Concurrency Ordering, License Gate, FFI Safety & Windows DLL Resolution
- **Finding 1 (Concurrent `push_audio` Out-of-Order Events):** Concurrent `push_audio` calls on the same `SpeakerChannel` released `channel_mutex` before `spawn_blocking` inference on `inference_semaphore` (2 permits). A fast second call could overtake a slower first call and emit later utterances before earlier ones.
- **Finding 2 (`switch_language` License Gate Ordering & Stale VAD Reload):** `switch_language` flushed all VAD buffers and decoded segments before running `check_license_gate`. Furthermore, `LocalSttProvider::start` did not reload `SherpaSileroVad` instances when `models_dir` or `max_speech_duration_secs` changed.
- **Finding 3 (`sherpa-onnx` FFI Safety):** `sherpa-onnx` 2.0.3 calls `CString::new(...).unwrap()` inside `to_c_ptr`, which panics on interior NUL bytes, and passes `samples.len() as i32` directly to C FFI. Empty 0-byte files also reached ONNX Runtime C++ initialization.
- **Finding 4 (Windows `System32\onnxruntime.dll` Shadowing in `target/*/deps`):** `sherpa-onnx-sys` copies `onnxruntime.dll` (1.28.2) only into `target/<profile>` and `target/<profile>/examples`, not `target/<profile>/deps`. On Windows 11 systems containing `C:\Windows\System32\onnxruntime.dll` (1.17.1), test executables in `deps/` loaded ORT 1.17.1 via SafeDllSearchMode before `PATH`, causing `STATUS_ACCESS_VIOLATION` (`0xc0000005`) when `sherpa-onnx` requested ORT API version 28.
- **Fix:**
  - Added per-channel FIFO ordering semaphores (`you_order`, `them_order`: `Semaphore::new(1)`) in `LocalSttProvider` (`crates/stt-engine/src/local.rs`) so same-channel `push_audio` calls are serialized while `You` and `Them` remain parallel across `inference_semaphore`. Confirmed zero `MutexGuard` held across `.await`.
  - Enforced `check_license_gate` before flushing in `switch_language` and new `switch_vi_pipeline`, plus per-manifest-entry license enforcement inside `validate_manifest_model`. Reloaded `SherpaSileroVad` on `models_dir`/`max_speech_duration_secs` changes in `start()`.
  - Added `require_file_string` (UTF-8, NUL-byte, existence, and non-zero size checks) and `with_sanitized_waveform` (`NaN`/`Inf` sanitization and `i32::MAX` chunking) in `backend.rs` and `vad.rs`.
  - Added minimal idempotent `crates/stt-engine/build.rs` to copy the `sherpa-onnx` and `onnxruntime` Windows DLLs into `target/<profile>/deps` alongside `target/<profile>`.
- **Regression Tests:**
  - `test_concurrent_same_channel_push_audio_preserves_event_ordering` (`crates/stt-engine/tests/local_stt_orchestration.rs`)
  - `test_switch_language_enforces_license_gate_before_flushing_active_speech` (`crates/stt-engine/tests/local_stt_orchestration.rs`)
  - `test_ffi_wrappers_reject_empty_model_files_before_sherpa_onnx` (`crates/stt-engine/tests/local_stt_orchestration.rs`)

### 2.5 `crates/audio-capture/src/recorder.rs` & `tools/phase1-cli`: CLI Input Validation & WAV Header OOM Defense
- **Finding 1 (`--seconds 0` & Timer Overflow):** `record-test --seconds` accepted `0` at clap parse time and allowed huge `u64` values that could panic `tokio::time::sleep`.
- **Finding 2 (Path Validation):** `StereoWavRecorder::start` did not reject empty paths, directory paths, or paths missing a file name prior to `create_dir_all`. `replay-wav` did not pre-validate `--wav` and `--models-dir`.
- **Finding 3 (Crafted WAV Header OOM):** `read_stereo_wav` allocated `Vec::with_capacity(reader.len() / 2)` directly from the untrusted WAV header size, allowing a 44-byte file claiming `0xFFFFFFFF` bytes to trigger multi-GB OOM panic.
- **Fix:** Restricted `--seconds` via `clap::value_parser!(u64).range(1..=86_400)`, added `validate_output_wav_path` and path checks in `StereoWavRecorder::start` / `run_replay_wav`, and bounded `read_stereo_wav` initial vector capacity by actual file size from `std::fs::metadata`.
- **Regression Tests:**
  - `test_wav_recorder_rejects_empty_and_directory_paths` (`crates/audio-capture/tests/recorder_and_engine.rs`)
  - `cli_rejects_zero_and_excessive_record_test_seconds` (`tools/phase1-cli/src/main.rs`)
  - `test_cli_record_test_rejects_zero_seconds_without_creating_file` (`tools/phase1-cli/tests/replay_pipeline.rs`)
  - `test_replay_rejects_crafted_oversized_wav_header_without_oom` (`tools/phase1-cli/tests/replay_pipeline.rs`)

---

## 3. Supply-Chain & `rust-skills` Audit

### 3.1 `cargo tree --workspace` License Summary
Inspected full `cargo tree --workspace --format "{p} :: {l}"` across all normal, build, and dev dependencies:
- **Copyleft / Weak Copyleft Licenses Found:** **0** (zero GPL, zero AGPL, zero LGPL, zero MPL).
- **Direct Key Crates:**
  - `core-types`, `audio-capture`, `stt-engine`, `phase1-cli`: `MIT`
  - `wasapi 0.28.0`: `MIT`
  - `rubato 0.16.2`: `MIT`
  - `rtrb 0.3.6`: `MIT OR Apache-2.0`
  - `hound 3.5.1`: `Apache-2.0`
  - `sherpa-onnx 2.0.3` / `sherpa-onnx-sys 2.0.3`: `Apache-2.0`
  - `sonora 0.3.0` (and `sonora-{aec3,agc2,common-audio,fft,ns,simd}`): `BSD-3-Clause`
  - `tokio 1.54.1`: `MIT`
- **Transitive License Set:** Strictly permissive (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `bzip2-1.0.6`, `CC0-1.0`, `MIT-0`, `0BSD`, `Unlicense`, `Unicode-3.0`, `CDLA-Permissive-2.0`).

### 3.2 `rust-skills` & Code Quality Verification
- Zero `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, or `unimplemented!()` calls in non-test production code (`unwrap_used = "deny"`, `expect_used = "deny"` in workspace `[workspace.lints.clippy]`).
- Zero `std::sync::MutexGuard` or `tokio::sync::MutexGuard` held across `.await` (`await_holding_lock = "deny"`).
- `#![warn(missing_docs)]` clean across all workspace crates; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` passes with 0 warnings.
- Zero `U+00B7` middle-dot characters in any tracked file or CLI output.

---

## 4. Part 2 - Reproducible `--release` Benchmark Results

Command executed: `cargo run --release -p phase1-cli -- benchmark`

```text
=== Phase 1 Benchmark Report (release (optimized)) ===

[1] DualChannelDspProcessor (48 kHz -> sonora AEC3/NS/AGC2 -> 16 kHz)
  audio_duration_ms           : 60000
  wall_time_ms                : 515 (515241 us)
  RTF                         : 0.008587
  frames_emitted              : 6000
  throughput_samples_per_sec  : 5589615 samples/s/ch (116.5x realtime)
  input_bleed_rms             : 0.085572
  output_you_rms              : 0.003453
  echo_attenuation_db (full)  : 27.88 dB
  echo_attenuation_db (AEC3)  : 31.29 dB

[2] replay-wav (DSP + LocalSttProvider)
  audio_duration_ms           : 30000
  wall_time_ms                : 235
  RTF                         : 0.007833
  frames_replayed             : 3000
  events_emitted              : 60
  median_latency_ms / p95_ms  : 0 ms / 0 ms
  median_push_ns / p95_ns     : 400 ns / 2100 ns
  median_utterance_us / p95   : 63 us / 139 us

[3] sherpa-onnx Shared DLL & Silero VAD
  sherpa_onnx_version         : 2.0.3
  onnxruntime_version         : 1.28.2
  silero_vad_model            : C:\Users\Minec\AppData\Local\Temp\call-phase1-bench\silero_vad.onnx
  silero_vad_audio_ms         : 60000
  silero_vad_wall_ms          : 195 (195818 us)
  silero_vad_rtf              : 0.003264 (306.4x realtime)
  silero_vad_segments         : 26
```

### Benchmark Takeaways
1. **`DualChannelDspProcessor` (60s @ 48 kHz -> AEC3/NS/AGC2 -> 16 kHz):** Measured RTF **0.008587** (116.5x realtime, >23x faster than the `0.20` target), sustaining 5.59M samples/s per channel and attenuating 10 ms broadband speaker bleed by **27.88 dB** with full AEC3+NS+AGC2 (**31.29 dB** with isolated AEC3).
2. **`replay-wav` (30s stereo WAV -> DSP + `LocalSttProvider`):** Measured wall time **235 ms** (**RTF 0.007833**), per-push p50/p95 **400 ns / 2100 ns**, and utterance decode/dispatch p50/p95 **63 us / 139 us**.
3. **`sherpa-onnx` Shared DLL & Real Silero VAD:** `sherpa-onnx` v2.0.3 (`onnxruntime.dll` v1.28.2) loaded cleanly in `--release` mode. Real `silero_vad.onnx` (643,854 bytes downloaded to `%TEMP%\call-phase1-bench\silero_vad.onnx`, outside the git repository) processed 60s of 16 kHz audio in **195 ms** (**RTF 0.003264**, **306.4x realtime**, 26 segments detected).

---

## 5. Verification Command Results

| Check | Outcome |
|---|---|
| `cargo test --workspace` | Passed (47 passed, 0 failed, 1 pre-existing hardware WASAPI test ignored) |
| `cargo test --workspace --release` | Passed (47 passed, 0 failed, 1 pre-existing hardware WASAPI test ignored) |
| `cargo clippy --workspace --all-targets -- -D warnings` | Passed (0 warnings) |
| `cargo fmt --check` | Passed |
| `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` | Passed (0 warnings) |
| `cargo run --release -p phase1-cli -- benchmark` | Passed (RTF 0.008587 DSP, 0.007833 replay, 0.003264 Silero VAD) |
