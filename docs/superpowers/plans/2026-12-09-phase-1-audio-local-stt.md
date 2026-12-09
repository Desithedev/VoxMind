# Kế hoạch Triển khai Phase 1: Rust Audio Capture 2 Kênh & Local STT Core (MIT) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Phân tách phạm vi (Scope Split):** Tài liệu thiết kế tổng thể được chia thành 4 bản kế hoạch nối tiếp độc lập, mỗi phase đều cho ra phần mềm chạy và kiểm thử được:
- **Phase 1 (Bản kế hoạch này):** Khởi tạo Cargo workspace, cài `leonardomso/rust-skills`, `core-types`, `audio-capture` (Windows WASAPI 2 kênh + `rtrb` + `sonora` AEC3 + `rubato` + Stereo WAV recorder), `stt-engine` (Local STT 100% MIT + Opt-In guard) và `tools/phase1-cli`.
- **Phase 2 (Lập kế hoạch sau Phase 1):** `apps/desktop` (Tauri v2 + `tauri-specta` + React/Zustand) + `storage-export` (`sqlx` WAL + FTS5 + Crash Recovery + Markdown + Webhook Outbox) + Hybrid LLM Client + Post-Call 3-Part Summary.
- **Phase 3 (Lập kế hoạch sau Phase 2):** `mcp-host` (`rmcp`) + `live-agent` Stateful Orchestrator (Metrics Engine + `McpContextStore` + Live Coaching + `Hỏi AI ngay` tool-calling + Background MCP Auto-Trigger) + Compact Always-on-Top UI.
- **Phase 4 (Lập kế hoạch sau Phase 3):** `CloudWsSttProvider` (Deepgram Nova / Speechmatics / OpenAI Realtime) + 5s Auto-Fallback + Model Manager UI hoàn thiện.

**Goal:** Xây dựng lõi Rust độc lập thu âm 2 kênh Windows WASAPI có khử vọng âm `sonora` AEC3, phiên âm cục bộ 100% MIT (`moonshine-streaming-tiny-vi` + Whisper ONNX qua `sherpa-onnx` shared DLL) và công cụ CLI kiểm chứng toàn trình.

**Architecture:** Cargo workspace tách rõ trách nhiệm giữa `core-types` (domain DTOs chuẩn hóa), `audio-capture` (lock-free `rtrb` ring buffer, clock-aligned 10ms DSP thread dùng `sonora` AEC3 và `rubato`, Stereo WAV recorder), `stt-engine` (`TranscriptionProvider`, 2 thực thể Silero VAD độc lập, `LocalAsrBackend` chia sẻ trọng số model qua `Arc`, hàng đợi suy luận `spawn_blocking` giới hạn đồng thời) và `tools/phase1-cli` ghép toàn bộ đường ống kiểm thử mà không tạo phụ thuộc vòng giữa các crate lõi.

**Tech Stack:** Rust (`rustc 1.99.1`, Edition 2021), `tokio`, `async-trait`, `thiserror`, `serde`, `serde_json`, `specta` (`=2.0.0-rc.27`), `wasapi`, `rtrb`, `sonora`, `rubato` (`=0.16.2`), `hound`, `sherpa-onnx` (`2.0.3`, `default-features = false, features = ["shared"]`), `sha2`, `clap`, `leonardomso/rust-skills`.

**Spec:** `docs/superpowers/specs/2026-12-09-rust-live-meeting-agent-design.md`

---

## Global Constraints

- Hệ điều hành mục tiêu v1: Windows 10/11 x64 MSVC (`rustc 1.99.1`, `cargo 1.99.1`, Visual Studio MSVC).
- Bắt buộc cấu hình `sherpa-onnx = { version = "2.0.3", default-features = false, features = ["shared"] }` trên Windows để dùng liên kết động `.dll`, tránh xung đột CRT `/MT` và `/MD` với WebView2/Tauri, đồng thời hỗ trợ biến môi trường `SHERPA_ONNX_LIB_DIR` cho build offline.
- Tầng DSP dùng pure Rust (`sonora`, `rubato`, `rtrb`) — không kéo chuỗi build C++ WebRTC gốc.
- Cài đặt `leonardomso/rust-skills` trước khi viết mã Phase 1 và bật workspace lints (`clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`, cho phép riêng trong test qua `clippy.toml`), dùng `thiserror` trong thư viện lõi, chỉ dùng `bounded` channel, tuyệt đối không giữ `std::sync::MutexGuard` qua `.await`, cô lập mọi `unsafe` FFI trong wrapper RAII.
- OS audio callback tuyệt đối không cấp phát heap, không khóa `Mutex`, không gọi async.
- Hai kênh `You` và `Them` chỉ nạp 01 thực thể model vào RAM (`Arc`), dùng 02 `Silero VAD` và 02 stream / utterance buffer độc lập.
- Pipeline tiếng Việt mặc định phải 100% MIT (`moonshine-streaming-tiny-vi`, Whisper ONNX); mọi mô hình phi thương mại (`Zipformer-30M-RNNT-Streaming-6000h` `CC-BY-NC-ND-4.0`, `moonshine-base-vi` `Moonshine Community License`) bị từ chối bằng lỗi có kiểu nếu thiếu `non_commercial_license_accepted == true`.
- Tuyệt đối không sử dụng ký tự dấu chấm giữa trong mã nguồn, tên file, comment hoặc output log.

## Review Focus

1. **WASAPI Loopback im lặng (không phát callback khi đối phương không nói):** Vòng DSP 10ms phải chủ động chèn frame `0.0_f32` theo đồng hồ đơn điệu để `You` và `Them` không lệch `timestamp_ms` quá +-20ms và file Stereo WAV không trượt pha -> chốt bởi `test_clock_aligner_pads_silence_when_loopback_idle` (Task 3).
2. **Lệch sample rate và số kênh giữa Mic và Loa (VD: Mic 44.1 kHz stereo / Bluetooth 16 kHz mono, Loa 48 kHz đa kênh):** Phải tự động downmix về mono và resample độc lập về 48 kHz (cho `sonora` AEC3) và 16 kHz (cho STT) không panic -> chốt bởi `test_dsp_pipeline_handles_mismatched_44100_stereo_and_48000_mono` (Task 3).
3. **Người nói liên tục >30 giây không ngắt nghỉ cho Silero VAD:** Utterance buffer phải chặn trần ở `30s` (`480_000` mẫu 16 kHz), tự force-flush phát `is_final: true` và mở `segment_id` mới tránh tràn RAM -> chốt bởi `test_local_stt_force_flushes_utterance_at_30s_cap` (Task 5).
4. **Nghẽn cổ chai khi CPU tăng đột biến (disk WAV writer hoặc downstream STT chậm hơn thu âm):** Ring buffer `rtrb` và bounded channel của WAV recorder không bao giờ chặn DSP/audio thread; bỏ frame dư sạch sẽ và cộng dồn bộ đếm `dropped_samples` / `dropped_frames` -> chốt bởi `test_ring_buffer_backpressure_counts_drops_without_blocking` (Task 2) và `test_wav_writer_drops_when_bounded_channel_full_without_stalling_dsp` (Task 4).
5. **Thiếu/hỏng file model ONNX hoặc chọn Opt-In Phi thương mại khi chưa xác nhận bản quyền:** Trả lỗi tường minh (`SttError::LicenseNotAccepted`, `SttError::ModelFileMissing`, `SttError::ModelChecksumMismatch`) trước khi chạm vào C++ FFI -> chốt bởi `test_opt_in_non_commercial_pipeline_rejected_without_acknowledgment` và `test_missing_model_file_returns_typed_error` (Task 5).

---

## File Structure

| Đường dẫn File | Trách nhiệm đơn nhất |
| :--- | :--- |
| `.gitignore` | Loại trừ `target/`, file model tải về, file WAV tạm, giữ `docs/` và mã nguồn sạch |
| `clippy.toml` | Cho phép `unwrap()`/`expect()` trong unit/integration tests trong khi cấm ở code sản phẩm |
| `Cargo.toml` | Cargo workspace manifest, phiên bản dependencies chung và `[workspace.lints]` |
| `crates/core-types/Cargo.toml` | Manifest crate kiểu dữ liệu dùng chung (`serde`, `specta`) |
| `crates/core-types/src/lib.rs` | Re-export toàn bộ domain types của hệ thống |
| `crates/core-types/src/audio.rs` | `SpeakerChannel`, `AudioDeviceInfo`, `AudioMeterReading` |
| `crates/core-types/src/stt.rs` | `SttMode`, `CloudSttProviderKind`, `LanguageMode`, `VietnameseLocalPipeline`, `TranscriptEvent` |
| `crates/core-types/src/session.rs` | `SessionState`, `MeetingMetrics` |
| `crates/core-types/src/agent.rs` | `CoachingCard`, `CoachingCardKind`, `McpInvocationOrigin`, `McpInvocationStatus`, `McpToolProposal`, `McpInvocationRecord`, `AskAiTurnState`, `SummaryDocument`, `KeyPointItem`, `ActionItem` |
| `crates/core-types/tests/types_serialization.rs` | Kiểm thử tuần tự hóa JSON và định dạng enum/field |
| `crates/audio-capture/Cargo.toml` | Manifest crate thu âm 2 kênh và DSP (`wasapi`, `rtrb`, `sonora`, `rubato`, `hound`) |
| `crates/audio-capture/src/lib.rs` | Module export công khai cho `audio-capture` |
| `crates/audio-capture/src/error.rs` | `AudioError` dùng `thiserror` |
| `crates/audio-capture/src/ring.rs` | Wrapper SPSC lock-free `rtrb` (`AudioRingProducer`, `AudioRingConsumer`) đếm drop không blocking |
| `crates/audio-capture/src/meter.rs` | Tính RMS và Peak trên cửa sổ mẫu `f32` |
| `crates/audio-capture/src/backend.rs` | `AudioStreamFormat`, trait `AudioCaptureBackend`, `CaptureHandles`, `MockAudioBackend` |
| `crates/audio-capture/src/resampler.rs` | `MonoResampler` downmix N kênh -> mono và resample bằng `rubato::FftFixedIn` |
| `crates/audio-capture/src/aligner.rs` | `ClockAligner` gom khung 10ms theo đồng hồ đơn điệu, chèn silence khi Loopback im lặng |
| `crates/audio-capture/src/dsp.rs` | `DspConfig`, `AlignedFramePair`, `DualChannelDspProcessor` tích hợp `sonora::AudioProcessing` (AEC3/NS/AGC2) |
| `crates/audio-capture/src/platform/mod.rs` | Điều hướng backend theo hệ điều hành (`windows` ở v1) |
| `crates/audio-capture/src/platform/windows.rs` | `WindowsWasapiBackend` (`wasapi` Capture + Loopback dùng `Direction::Capture`, COM MTA, zero heap alloc) |
| `crates/audio-capture/src/recorder.rs` | `StereoWavRecorder` chạy bounded channel trên OS thread riêng, ghi WAV 48 kHz Stereo `L=You, R=Them` |
| `crates/audio-capture/src/engine.rs` | `AudioCaptureEngine`, `AudioPipelineFrame`, điều phối capture + DSP thread + WAV recorder + RMS meter |
| `crates/audio-capture/tests/ring_and_meter.rs` | Test ring buffer backpressure, RMS meter và `MockAudioBackend` |
| `crates/audio-capture/tests/dsp_pipeline.rs` | Test `ClockAligner`, mismatch sample rate và suy giảm tiếng vọng `sonora` AEC3 |
| `crates/audio-capture/tests/recorder_and_engine.rs` | Test WAV stereo writer, drop bounded queue và end-to-end `AudioCaptureEngine` |
| `crates/stt-engine/Cargo.toml` | Manifest crate phiên âm (`sherpa-onnx` shared, `sha2`, `tokio`, `async-trait`) |
| `crates/stt-engine/src/lib.rs` | Module export công khai cho `stt-engine` |
| `crates/stt-engine/src/error.rs` | `SttError` dùng `thiserror` |
| `crates/stt-engine/src/provider.rs` | `SttSessionConfig` và trait bất đồng bộ `TranscriptionProvider` |
| `crates/stt-engine/src/manifest.rs` | `ModelLicense`, `ModelManifestEntry`, `default_model_manifest()`, `validate_model_dir()` |
| `crates/stt-engine/src/vad.rs` | Trait `VadSegmenter`, `VadChunk` và `SherpaSileroVad` (16 kHz, 30s buffer) |
| `crates/stt-engine/src/backend.rs` | Trait `LocalAsrBackend`, `SherpaMoonshineV2Backend`, `SherpaWhisperBackend`, `SherpaZipformerStreamingBackend` |
| `crates/stt-engine/src/local.rs` | `LocalSttProvider` quản lý 2 kênh `You`/`Them`, chia sẻ 1 model `Arc`, 30s cap, 2-Pass & hot-switch ngôn ngữ |
| `crates/stt-engine/tests/local_stt_orchestration.rs` | Test license gate, thiếu file, tách kênh, 2-pass replacement, 30s force flush, đổi ngôn ngữ nóng |
| `tools/phase1-cli/Cargo.toml` | Manifest công cụ CLI kiểm thử Phase 1 (`clap`) |
| `tools/phase1-cli/src/lib.rs` | Logic thư viện `format_manifest_table()` và `replay_stereo_wav_with_provider()` để tái sử dụng và kiểm thử |
| `tools/phase1-cli/src/main.rs` | Binary `call-agent-probe` (`devices`, `record-test`, `replay-wav`, `manifest`) |
| `tools/phase1-cli/tests/replay_pipeline.rs` | Test CLI manifest và phát lại tệp stereo WAV qua DSP + fake STT giữ nguyên 2 kênh |

---

### Task 1: Khởi tạo Git, cài `leonardomso/rust-skills`, Cargo Workspace & `crates/core-types`

**Files:**
- Create: `.gitignore`
- Create: `clippy.toml`
- Create: `Cargo.toml`
- Create: `crates/core-types/Cargo.toml`
- Create: `crates/core-types/src/lib.rs`
- Create: `crates/core-types/src/audio.rs`
- Create: `crates/core-types/src/stt.rs`
- Create: `crates/core-types/src/session.rs`
- Create: `crates/core-types/src/agent.rs`
- Test: `crates/core-types/tests/types_serialization.rs`

**Interfaces:**
- Consumes: Không có (crate nền tảng).
- Produces (trong `crates/core-types`):
  - `SpeakerChannel { You, Them }`
  - `AudioDeviceInfo { pub id: String, pub name: String, pub is_default: bool, pub sample_rate: u32, pub channels: u16 }`
  - `AudioMeterReading { pub channel: SpeakerChannel, pub rms: f32, pub peak: f32, pub timestamp_ms: u64 }`
  - `SttMode { Local, CloudWs }`, `CloudSttProviderKind { DeepgramNova, Speechmatics, OpenAiRealtime }`, `LanguageMode { Vietnamese, English, Bilingual }`, `VietnameseLocalPipeline { MitMoonshineStreaming, MitMoonshinePlusWhisperTurbo, OptInNonCommercialZipformerMoonshine }`
  - `TranscriptEvent { pub session_id: String, pub segment_id: u64, pub channel: SpeakerChannel, pub text: String, pub is_final: bool, pub start_ms: u64, pub end_ms: u64, pub language: String, pub engine: String }`
  - `SessionState { Idle, PreCallReady, Recording, Paused, Finalizing, Completed, Recovered, Error }`
  - `MeetingMetrics { pub you_talk_ms: u64, pub them_talk_ms: u64, pub you_ratio: f32, pub you_wpm: u32, pub them_wpm: u32, pub overlap_count: u32, pub monologue_alert_active: bool, pub current_monologue_secs: u32 }`
  - `CoachingCardKind`, `CoachingCard`, `McpInvocationOrigin`, `McpInvocationStatus`, `McpToolProposal`, `McpInvocationRecord`, `AskAiTurnState`, `KeyPointItem`, `ActionItem`, `SummaryDocument` (tất cả dẫn xuất `Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type`).

- [ ] **Step 1: Khởi tạo git, cài `leonardomso/rust-skills` và tạo khung file `.gitignore`, `clippy.toml`, `Cargo.toml`**

Chạy trong thư mục `d:\Code\AI-Audio\CALL`:
```powershell
git init
npx --yes add-skill leonardomso/rust-skills
```
*(Nếu môi trường ngoại tuyến khiến `npx add-skill` lỗi mạng, ghi chú và clone trực tiếp từ `https://github.com/leonardomso/rust-skills` vào `.agents/skills/rust-skills`.)*

Tạo `.gitignore` (chặn `target/`, `*.onnx`, `*.ort`, `*.wav`, `.env`, `node_modules/`), `clippy.toml` (`allow-unwrap-in-tests = true`, `allow-expect-in-tests = true`), và `Cargo.toml` workspace:
- Members: `["crates/core-types", "crates/audio-capture", "crates/stt-engine"]` (sẽ thêm `"tools/phase1-cli"` ở Task 6; tạo thư mục tương ứng khi tới task hoặc đặt workspace members theo từng task). Thực tế để Cargo resolve từng bước gọn gàng, ở Task 1 đặt `members = ["crates/core-types"]` và mở rộng dần ở Task 2, 5, 6.
- `[workspace.package]`: `edition = "2021"`, `license = "MIT"`, `version = "0.1.0"`.
- `[workspace.lints.clippy]`: `unwrap_used = "deny"`, `expect_used = "deny"`, `await_holding_lock = "deny"`.

- [ ] **Step 2: Viết failing test tại `crates/core-types/tests/types_serialization.rs`**

```rust
use core_types::{
    ActionItem, AskAiTurnState, AudioDeviceInfo, AudioMeterReading, CoachingCard,
    CoachingCardKind, KeyPointItem, LanguageMode, McpInvocationOrigin, McpInvocationRecord,
    McpInvocationStatus, McpToolProposal, MeetingMetrics, SessionState, SpeakerChannel, SttMode,
    SummaryDocument, TranscriptEvent, VietnameseLocalPipeline,
};

#[test]
fn test_transcript_event_and_enums_roundtrip_json() {
    let ev = TranscriptEvent {
        session_id: "sess-001".to_string(),
        segment_id: 42,
        channel: SpeakerChannel::You,
        text: "Xin chao anh".to_string(),
        is_final: true,
        start_ms: 1200,
        end_ms: 2450,
        language: "vi".to_string(),
        engine: "moonshine-streaming-vi".to_string(),
    };
    let json = serde_json::to_string(&ev).expect("serialize TranscriptEvent");
    let decoded: TranscriptEvent = serde_json::from_str(&json).expect("deserialize TranscriptEvent");
    assert_eq!(ev, decoded);

    let pipeline_json = serde_json::to_string(&VietnameseLocalPipeline::MitMoonshineStreaming)
        .expect("serialize pipeline");
    assert_eq!(pipeline_json, "\"mit_moonshine_streaming\"");

    let mode_json = serde_json::to_string(&SttMode::CloudWs).expect("serialize SttMode");
    assert_eq!(mode_json, "\"cloud_ws\"");
}

#[test]
fn test_agent_and_summary_types_roundtrip_json() {
    let card = CoachingCard {
        id: "card-1".to_string(),
        kind: CoachingCardKind::SuggestedReply,
        title: "Goi y phan hoi gia".to_string(),
        content: "Theo CRM, khach dang dung goi Pro".to_string(),
        source_mcp_invocation_ids: vec!["mcp-9".to_string()],
        created_at_ms: 55_000,
        triggered_by_segment_id: Some(12),
    };
    let card_rt: CoachingCard =
        serde_json::from_str(&serde_json::to_string(&card).expect("ser")).expect("de");
    assert_eq!(card, card_rt);

    let ask_state = AskAiTurnState::AwaitingToolApproval {
        ask_id: "ask-1".to_string(),
        pending_proposal_id: "prop-3".to_string(),
    };
    let ask_rt: AskAiTurnState =
        serde_json::from_str(&serde_json::to_string(&ask_state).expect("ser")).expect("de");
    assert_eq!(ask_state, ask_rt);

    let summary = SummaryDocument {
        narrative_overview: "Cuoc goi trao doi gia han hop dong.".to_string(),
        key_points: vec![KeyPointItem {
            timestamp_ms: 10_000,
            text: "Khach can ho tro API webhook".to_string(),
        }],
        action_items: vec![ActionItem {
            owner: SpeakerChannel::You,
            description: "Gui tai lieu tich hop".to_string(),
            due_date: Some("2026-12-12".to_string()),
            priority: "high".to_string(),
        }],
    };
    let sum_rt: SummaryDocument =
        serde_json::from_str(&serde_json::to_string(&summary).expect("ser")).expect("de");
    assert_eq!(summary, sum_rt);
    let _ = (
        AudioDeviceInfo {
            id: "dev-1".to_string(),
            name: "Mic".to_string(),
            is_default: true,
            sample_rate: 48_000,
            channels: 1,
        },
        AudioMeterReading {
            channel: SpeakerChannel::Them,
            rms: 0.1,
            peak: 0.3,
            timestamp_ms: 100,
        },
        LanguageMode::Bilingual,
        SessionState::Recording,
        MeetingMetrics::default(),
        McpInvocationOrigin::AskAi,
        McpInvocationStatus::Proposed,
        McpToolProposal {
            id: "p1".to_string(),
            origin: McpInvocationOrigin::AutoLive,
            parent_ask_id: None,
            server_id: "crm".to_string(),
            tool_name: "update_deal".to_string(),
            arguments_json: "{}".to_string(),
            reason: "Update stage".to_string(),
            created_at_ms: 1000,
        },
        McpInvocationRecord {
            id: "r1".to_string(),
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: "crm".to_string(),
            tool_name: "get_account".to_string(),
            arguments_json: "{}".to_string(),
            status: McpInvocationStatus::Completed,
            result_summary: Some("OK".to_string()),
            raw_result_json: None,
            duration_ms: 120,
            created_at_ms: 2000,
        },
    );
}
```

- [ ] **Step 3: Chạy test để xác nhận thất bại**

Run: `cargo test -p core-types`
Expected: FAIL vì chưa có `crates/core-types/Cargo.toml` và mã nguồn.

- [ ] **Step 4: Triển khai `crates/core-types`**

Tạo `crates/core-types/Cargo.toml` (`serde = { version = "1", features = ["derive"] }`, `specta = { version = "=2.0.0-rc.27", features = ["derive"] }`, `[dev-dependencies] serde_json = "1"`, `[lints] workspace = true`) và các file `src/audio.rs`, `src/stt.rs`, `src/session.rs`, `src/agent.rs`, `src/lib.rs`:
- Dùng `#[serde(rename_all = "snake_case")]` cho tất cả enum unit-only (`SpeakerChannel`, `SttMode`, `CloudSttProviderKind`, `LanguageMode`, `VietnameseLocalPipeline`, `SessionState`, `CoachingCardKind`, `McpInvocationOrigin`, `McpInvocationStatus`) và `#[serde(tag = "state", rename_all = "snake_case")]` cho `AskAiTurnState`.
- Cài `Default` hợp lý cho `MeetingMetrics`, `SttMode` (`Local`), `LanguageMode` (`Vietnamese`), `VietnameseLocalPipeline` (`MitMoonshineStreaming`).

- [ ] **Step 5: Chạy test và clippy để xác nhận đạt**

Run: `cargo test -p core-types`
Expected: PASS (2 tests passed).
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 6: Commit**

```powershell
git add .gitignore clippy.toml Cargo.toml .agents crates/core-types
git commit -m "chore: init workspace, rust-skills, and core-types crate"
```

---

### Task 2: `crates/audio-capture` — `AudioCaptureBackend` Trait, Lock-Free Ring Buffer (`rtrb`), RMS Meter & Mock Backend

**Files:**
- Modify: `Cargo.toml` (thêm `"crates/audio-capture"` vào `workspace.members`)
- Create: `crates/audio-capture/Cargo.toml`
- Create: `crates/audio-capture/src/lib.rs`
- Create: `crates/audio-capture/src/error.rs`
- Create: `crates/audio-capture/src/ring.rs`
- Create: `crates/audio-capture/src/meter.rs`
- Create: `crates/audio-capture/src/backend.rs`
- Test: `crates/audio-capture/tests/ring_and_meter.rs`

**Interfaces:**
- Consumes: `core_types::{AudioDeviceInfo, AudioMeterReading, SpeakerChannel}`.
- Produces:
  - `pub enum AudioError` (`DeviceNotFound(String)`, `StreamInitFailed(String)`, `ResampleFailed(String)`, `DspFailed(String)`, `RecorderFailed(String)`, `AlreadyRunning`)
  - `pub struct AudioStreamFormat { pub sample_rate: u32, pub channels: u16 }`
  - `pub fn create_audio_ring(capacity_samples: usize) -> (AudioRingProducer, AudioRingConsumer)`
  - `AudioRingProducer::push_slice_lossy(&mut self, samples: &[f32]) -> usize` & `dropped_samples(&self) -> u64`
  - `AudioRingConsumer::pop_into(&mut self, out: &mut Vec<f32>, max_samples: usize) -> usize` & `available(&self) -> usize` & `dropped_samples(&self) -> u64`
  - `pub fn compute_rms_and_peak(samples: &[f32]) -> (f32, f32)`
  - `pub struct CaptureHandles { pub you_rx: AudioRingConsumer, pub you_format: AudioStreamFormat, pub them_rx: AudioRingConsumer, pub them_format: AudioStreamFormat, pub stop_flag: Arc<AtomicBool> }`
  - `pub trait AudioCaptureBackend: Send + Sync` với `list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>`, `list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>`, `start_capture(&self, input_device_id: Option<&str>, output_device_id: Option<&str>) -> Result<CaptureHandles, AudioError>`
  - `pub struct MockAudioBackend` (cho phép bơm khung `f32` giả lập vào `You` và `Them` trong kiểm thử không cần card âm thanh).

- [ ] **Step 1: Viết failing test tại `crates/audio-capture/tests/ring_and_meter.rs`**

```rust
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
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        AudioStreamFormat { sample_rate: 48_000, channels: 2 },
        1024,
    );
    let mut handles = backend.start_capture(None, None).expect("start mock capture");
    backend.push_mock_samples(SpeakerChannel::You, &[0.25, -0.25]);
    backend.push_mock_samples(SpeakerChannel::Them, &[0.75, 0.75, -0.75, -0.75]);

    let mut you_out = Vec::new();
    let mut them_out = Vec::new();
    handles.you_rx.pop_into(&mut you_out, 16);
    handles.them_rx.pop_into(&mut them_out, 16);
    assert_eq!(you_out, vec![0.25, -0.25]);
    assert_eq!(them_out, vec![0.75, 0.75, -0.75, -0.75]);
}
```

- [ ] **Step 2: Chạy test để xác nhận thất bại**

Run: `cargo test -p audio-capture`
Expected: FAIL vì crate `audio-capture` chưa tồn tại.

- [ ] **Step 3: Triển khai nền tảng `crates/audio-capture`**

- Cập nhật `Cargo.toml` thêm `"crates/audio-capture"` và tạo `crates/audio-capture/Cargo.toml` (`core-types = { path = "../core-types" }`, `rtrb = "0.3"`, `thiserror = "2"`, `[lints] workspace = true`).
- `ring.rs`: dùng `rtrb::RingBuffer::<f32>::new(capacity_samples)`, dùng `rtrb::Producer::write_chunk_uninit` (hoặc vòng lặp `push` qua chunk khả dụng, tránh heap alloc) và cập nhật `Arc<AtomicU64>` dùng chung giữa Producer và Consumer.
- `meter.rs`: tính `rms = (sum_sq / len as f32).sqrt()` và `peak = max(abs)` (trả `(0.0, 0.0)` nếu rỗng).
- `backend.rs`: `MockAudioBackend` bọc producer trong `std::sync::Mutex` (chỉ dùng cho mock test).

- [ ] **Step 4: Chạy test và clippy để xác nhận đạt**

Run: `cargo test -p audio-capture --test ring_and_meter`
Expected: PASS (3 tests passed).
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/audio-capture
git commit -m "feat(audio-capture): add AudioCaptureBackend trait, lock-free rtrb ring, and RMS meter"
```

---

### Task 3: `crates/audio-capture` — Clock-Aligned Dual-Channel DSP (`sonora` AEC3 + `rubato` Resampling)

**Files:**
- Modify: `crates/audio-capture/Cargo.toml` (thêm `sonora`, `rubato = "=0.16.2"`)
- Modify: `crates/audio-capture/src/lib.rs`
- Create: `crates/audio-capture/src/resampler.rs`
- Create: `crates/audio-capture/src/aligner.rs`
- Create: `crates/audio-capture/src/dsp.rs`
- Test: `crates/audio-capture/tests/dsp_pipeline.rs`

**Interfaces:**
- Consumes: `AudioError`, `AudioStreamFormat`, `AudioRingConsumer` từ Task 2.
- Produces:
  - `pub struct DspConfig { pub aec_enabled: bool, pub headphone_mode: bool, pub noise_suppression: bool, pub agc_enabled: bool }` (mặc định bật `aec_enabled = true`, `headphone_mode = false`, `noise_suppression = true`, `agc_enabled = true`)
  - `pub struct AlignedFramePair { pub timestamp_ms: u64, pub you_48khz: [f32; 480], pub them_48khz: [f32; 480], pub you_16khz: [f32; 160], pub them_16khz: [f32; 160] }`
  - `pub struct MonoResampler`: `new(in_format: AudioStreamFormat, target_sample_rate: u32) -> Result<Self, AudioError>`, `push_interleaved(&mut self, samples: &[f32]) -> Result<(), AudioError>`, `pop_10ms_frame(&mut self, out: &mut [f32]) -> bool`
  - `pub struct ClockAligner`: `new(you_format: AudioStreamFormat, them_format: AudioStreamFormat) -> Result<Self, AudioError>`, `step_tick(&mut self, elapsed_ms: u64, you_rx: &mut AudioRingConsumer, them_rx: &mut AudioRingConsumer) -> Result<Vec<(u64, [f32; 480], [f32; 480])>, AudioError>`
  - `pub struct DualChannelDspProcessor`: `new(you_format: AudioStreamFormat, them_format: AudioStreamFormat, cfg: DspConfig) -> Result<Self, AudioError>`, `process_tick(&mut self, elapsed_ms: u64, you_rx: &mut AudioRingConsumer, them_rx: &mut AudioRingConsumer) -> Result<Vec<AlignedFramePair>, AudioError>`

- [ ] **Step 1: Viết failing test tại `crates/audio-capture/tests/dsp_pipeline.rs`**

```rust
use audio_capture::{
    create_audio_ring, AudioStreamFormat, ClockAligner, DspConfig, DualChannelDspProcessor,
};

#[test]
fn test_clock_aligner_pads_silence_when_loopback_idle() {
    let (mut you_tx, mut you_rx) = create_audio_ring(48_000);
    let (_them_tx, mut them_rx) = create_audio_ring(48_000);
    let mut aligner = ClockAligner::new(
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
    )
    .expect("create aligner");

    let you_chunk = vec![0.2_f32; 4_800]; // 100ms
    you_tx.push_slice_lossy(&you_chunk);

    // Loopback khong co mau nao nhung elapsed_ms = 100ms -> phai sinh ~10 frame va chen 0.0 cho Them
    let frames = aligner.step_tick(100, &mut you_rx, &mut them_rx).expect("step tick");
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
        AudioStreamFormat { sample_rate: 44_100, channels: 2 },
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        DspConfig::default(),
    )
    .expect("create dsp");

    // 200ms stereo 44.1 kHz (8820 * 2 = 17640 mau) va 200ms mono 48 kHz (9600 mau)
    let you_441_stereo: Vec<f32> = (0..17_640).map(|i| ((i % 100) as f32) * 0.002).collect();
    let them_48_mono: Vec<f32> = (0..9_600).map(|i| ((i % 80) as f32) * 0.002).collect();
    you_tx.push_slice_lossy(&you_441_stereo);
    them_tx.push_slice_lossy(&them_48_mono);

    let out = dsp.process_tick(200, &mut you_rx, &mut them_rx).expect("process dsp");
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
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        DspConfig {
            aec_enabled: true,
            headphone_mode: false,
            noise_suppression: false,
            agc_enabled: false,
        },
    )
    .expect("create dsp");

    // 1.5s tin hieu loa gia lap (da am) bi lot 50% vao mic voi do tre 10ms (480 mau)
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

    let frames = dsp.process_tick(1500, &mut you_rx, &mut them_rx).expect("process aec");
    assert!(frames.len() >= 140);

    // Do RMS 20 frame cuoi sau khi bo loc thich nghi hoi tu vs RMS goc cua mic bleed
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
```

- [ ] **Step 2: Chạy test để xác nhận thất bại**

Run: `cargo test -p audio-capture --test dsp_pipeline`
Expected: FAIL vì chưa có `resampler.rs`, `aligner.rs`, `dsp.rs`.

- [ ] **Step 3: Triển khai `resampler.rs`, `aligner.rs`, `dsp.rs`**

- Cập nhật `crates/audio-capture/Cargo.toml` thêm `sonora = "0.3"` (nếu API mới hơn trên crates.io khác nhẹ ở tên struct config thì khớp trực tiếp với docs của `sonora`, giữ tối thiểu `EchoCanceller` + `NoiseSuppression` + `GainController2`) và `rubato = "=0.16.2"`.
- `resampler.rs`: `MonoResampler` gom interleaved N-channel về mono bằng trung bình cộng các kênh, dùng `rubato::FftFixedIn::<f32>::new(in_rate, target_rate, in_chunk, 1, 1)` (hoặc bypass copy thẳng nếu `in_rate == target_rate`), tích lũy output buffer để xuất đúng khung 10ms (`480` mẫu tại 48 kHz hoặc `160` mẫu tại 16 kHz).
- `aligner.rs`: `ClockAligner` chạy 2 `MonoResampler` lên 48 kHz; mỗi tick đối chiếu `expected_frames = elapsed_ms / 10` với `emitted_frames`: bất kỳ khi nào `You` đã sẵn sàng hoặc `elapsed_ms` tiến vượt 20ms mà `Them` thiếu frame, tự động chèn frame `0.0_f32` vào `Them` (và ngược lại nếu `You` trễ) để 2 kênh luôn khớp số frame và timestamp.
- `dsp.rs`: `DualChannelDspProcessor` khởi tạo `sonora::AudioProcessing` với `StreamConfig::new(48000, 1)` cho cả capture và render; với mỗi cặp 48 kHz 10ms: nếu `aec_enabled && !headphone_mode`, gọi `process_render_f32` cho `them_48khz` trước rồi `process_capture_f32` cho `you_48khz`; nếu `headphone_mode`, tắt `echo_canceller` chỉ giữ `noise_suppression`/`gain_controller2`; sau đó hạ 48 kHz -> 16 kHz bằng 2 `MonoResampler` riêng cho `You` và `Them`.

- [ ] **Step 4: Chạy test và clippy để xác nhận đạt**

Run: `cargo test -p audio-capture --test dsp_pipeline`
Expected: PASS (3 tests passed).
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```powershell
git add crates/audio-capture
git commit -m "feat(audio-capture): add clock-aligned dual-channel resampling and sonora AEC3 DSP"
```

---

### Task 4: `crates/audio-capture` — Windows WASAPI Backend, Stereo WAV Recorder & `AudioCaptureEngine`

**Files:**
- Modify: `crates/audio-capture/Cargo.toml` (thêm `tokio`, `hound`, `[target.'cfg(target_os = "windows")'.dependencies] wasapi`)
- Modify: `crates/audio-capture/src/lib.rs`
- Create: `crates/audio-capture/src/platform/mod.rs`
- Create: `crates/audio-capture/src/platform/windows.rs`
- Create: `crates/audio-capture/src/recorder.rs`
- Create: `crates/audio-capture/src/engine.rs`
- Test: `crates/audio-capture/tests/recorder_and_engine.rs`

**Interfaces:**
- Consumes: Task 2 (`AudioCaptureBackend`, `AudioRingProducer`, `compute_rms_and_peak`) và Task 3 (`DualChannelDspProcessor`, `AlignedFramePair`, `DspConfig`).
- Produces:
  - `pub struct WindowsWasapiBackend` (`#[cfg(target_os = "windows")]`, triển khai `AudioCaptureBackend`)
  - `pub struct StereoWavRecorder`: `start(path: &Path, queue_capacity: usize) -> Result<Self, AudioError>`, `try_push_frame(&self, frame: &AlignedFramePair) -> bool`, `dropped_frames(&self) -> u64`, `finish(self) -> Result<PathBuf, AudioError>`
  - `pub struct AudioPipelineFrame { pub timestamp_ms: u64, pub you_16khz: Vec<f32>, pub them_16khz: Vec<f32> }`
  - `pub struct CaptureStats { pub you_dropped_samples: u64, pub them_dropped_samples: u64, pub wav_dropped_frames: u64 }`
  - `pub struct AudioCaptureEngine`: `start(backend: Arc<dyn AudioCaptureBackend>, input_device_id: Option<&str>, output_device_id: Option<&str>, dsp_cfg: DspConfig, wav_path: Option<PathBuf>) -> Result<CaptureSessionHandle, AudioError>`
  - `pub struct CaptureSessionHandle { pub audio_rx: tokio::sync::mpsc::Receiver<AudioPipelineFrame>, pub meter_rx: tokio::sync::mpsc::Receiver<AudioMeterReading>, ... }` với `stop(self) -> Result<CaptureStats, AudioError>`.

- [ ] **Step 1: Viết failing test tại `crates/audio-capture/tests/recorder_and_engine.rs`**

```rust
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
    let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.expect("sample")).collect();
    assert_eq!(samples.len(), 960);
    assert!(samples[0] > 15_000);  // Kenh trai (You = +0.5)
    assert!(samples[1] < -7_000);  // Kenh phai (Them = -0.25)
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
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
        AudioStreamFormat { sample_rate: 48_000, channels: 1 },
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
```

- [ ] **Step 2: Chạy test để xác nhận thất bại**

Run: `cargo test -p audio-capture --test recorder_and_engine`
Expected: FAIL vì chưa có `platform/`, `recorder.rs`, `engine.rs`.

- [ ] **Step 3: Triển khai `platform/windows.rs`, `recorder.rs`, `engine.rs`**

- `platform/windows.rs`:
  - Khởi tạo COM trên từng OS capture thread bằng `wasapi::initialize_mta()`.
  - Với Playback Loopback: lấy `Render` device (`wasapi::get_default_device(&Direction::Render)` hoặc theo `device_id`), sau đó gọi `audio_client.initialize_client(&format, 100_000, &Direction::Capture, &ShareMode::Shared, true)` (bắt buộc `Direction::Capture` cho loopback theo chuẩn `wasapi`).
  - Dùng buffer đọc thô tiền cấp phát bên ngoài vòng lặp, chuyển đổi byte mẫu (16-bit int hoặc 32-bit float) sang `Vec<f32>` tiền cấp phát rồi đẩy vào `AudioRingProducer::push_slice_lossy` — tuyệt đối không cấp phát heap mới trong vòng đọc gói.
  - Thêm 1 `#[ignore]` smoke test `test_windows_wasapi_lists_devices_smoke` liệt kê device thực trên Windows.
- `recorder.rs`: dùng `std::sync::mpsc::sync_channel::<RecorderMsg>(queue_capacity)`; `try_push_frame` gọi `try_send`, nếu `TrySendError::Full(_)` tăng `AtomicU64` rồi trả `false` ngay lập tức; worker thread ghi mẫu interleaved `i16` (`clamp(-1.0, 1.0) * 32767.0`) bằng `hound::WavWriter`.
- Thêm `[dev-dependencies]`: `tempfile = "3"` và `tokio = { version = "1", features = ["macros", "rt-multi-thread", "time", "sync"] }` vào `crates/audio-capture/Cargo.toml`.
- `engine.rs`: khởi động dedicated DSP thread chạy tick 10ms, phát `AudioPipelineFrame` qua bounded `tokio::sync::mpsc::channel(256)` (`try_send` để không chặn DSP thread) và `AudioMeterReading` mỗi 50ms qua bounded channel `channel(64)`. Khi gọi `stop()`, bật `stop_flag`, `join()` DSP & capture threads và hoàn tất `StereoWavRecorder::finish()`.

- [ ] **Step 4: Chạy test và clippy để xác nhận đạt**

Run: `cargo test -p audio-capture`
Expected: PASS (all unit/integration tests pass; `#[ignore]` hardware test skipped by default).
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```powershell
git add crates/audio-capture
git commit -m "feat(audio-capture): add Windows WASAPI dual-channel capture, WAV recorder, and AudioCaptureEngine"
```

---

### Task 5: `crates/stt-engine` — `TranscriptionProvider`, Model Manifest/License Guard, Silero VAD & `LocalSttProvider`

**Files:**
- Modify: `Cargo.toml` (thêm `"crates/stt-engine"` vào `workspace.members`)
- Create: `crates/stt-engine/Cargo.toml`
- Create: `crates/stt-engine/src/lib.rs`
- Create: `crates/stt-engine/src/error.rs`
- Create: `crates/stt-engine/src/provider.rs`
- Create: `crates/stt-engine/src/manifest.rs`
- Create: `crates/stt-engine/src/vad.rs`
- Create: `crates/stt-engine/src/backend.rs`
- Create: `crates/stt-engine/src/local.rs`
- Test: `crates/stt-engine/tests/local_stt_orchestration.rs`

**Interfaces:**
- Consumes: `core_types::{LanguageMode, SpeakerChannel, SttMode, TranscriptEvent, VietnameseLocalPipeline}`.
- Produces:
  - `pub enum SttError`: `LicenseNotAccepted { model_id: String }`, `ModelFileMissing { path: PathBuf }`, `ModelChecksumMismatch { path: PathBuf, expected: String, actual: String }`, `EngineInitFailed(String)`, `DecodeFailed(String)`, `SessionNotStarted`
  - `pub struct SttSessionConfig { pub language: LanguageMode, pub vi_pipeline: VietnameseLocalPipeline, pub models_dir: PathBuf, pub non_commercial_license_accepted: bool, pub partial_interval_ms: u64, pub max_speech_duration_secs: u32 }`
  - `#[async_trait] pub trait TranscriptionProvider: Send + Sync` (`start`, `push_audio`, `switch_language`, `stop`)
  - `pub enum ModelLicense { Mit, CcByNcNd40, MoonshineCommunityLicense }`, `pub struct ModelManifestEntry`, `pub fn default_model_manifest() -> Vec<ModelManifestEntry>`, `pub fn validate_model_dir(entry: &ModelManifestEntry, models_dir: &Path, verify_checksum: bool) -> Result<PathBuf, SttError>`
  - `pub struct VadSegment { pub samples_16khz: Vec<f32>, pub start_offset_samples: u64 }`
  - `pub trait VadSegmenter: Send`: `accept_waveform(&mut self, samples_16khz: &[f32])`, `is_speech_active(&self) -> bool`, `pop_completed_segment(&mut self) -> Option<VadSegment>`, `flush(&mut self) -> Option<VadSegment>`
  - `pub trait LocalAsrBackend: Send + Sync`: `engine_name(&self) -> &'static str`, `transcribe(&self, samples_16khz: &[f32], language_hint: Option<&str>) -> Result<String, SttError>`
  - `pub struct SherpaSileroVad`, `pub struct SherpaMoonshineV2Backend`, `pub struct SherpaWhisperBackend`, `pub struct SherpaZipformerStreamingBackend`
  - `pub struct LocalSttProvider` với:
    - `pub fn new_with_components(cfg: SttSessionConfig, you_vad: Box<dyn VadSegmenter>, them_vad: Box<dyn VadSegmenter>, pass1_backend: Arc<dyn LocalAsrBackend>, pass2_backend: Option<Arc<dyn LocalAsrBackend>>) -> Self`
    - `pub fn from_config(cfg: &SttSessionConfig) -> Result<Self, SttError>` (kiểm tra license & manifest trước khi nạp model thật qua `sherpa-onnx`).

- [ ] **Step 1: Viết failing test tại `crates/stt-engine/tests/local_stt_orchestration.rs`**

```rust
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent, VietnameseLocalPipeline};
use stt_engine::{
    default_model_manifest, LocalAsrBackend, LocalSttProvider, ModelLicense, SttError,
    SttSessionConfig, TranscriptionProvider, VadSegment, VadSegmenter,
};
use tempfile::tempdir;

struct ScriptedVad {
    active: bool,
    buffer: Vec<f32>,
    ready: VecDeque<VadSegment>,
    cursor: u64,
    segment_start: u64,
}

impl ScriptedVad {
    fn new() -> Self {
        Self { active: false, buffer: Vec::new(), ready: VecDeque::new(), cursor: 0, segment_start: 0 }
    }
}

impl VadSegmenter for ScriptedVad {
    fn accept_waveform(&mut self, samples_16khz: &[f32]) {
        for &s in samples_16khz {
            if s.abs() > 0.05 {
                if !self.active {
                    self.active = true;
                    self.segment_start = self.cursor;
                }
                self.buffer.push(s);
            } else if self.active {
                self.active = false;
                let samples = std::mem::take(&mut self.buffer);
                self.ready.push_back(VadSegment { samples_16khz: samples, start_offset_samples: self.segment_start });
            }
            self.cursor += 1;
        }
    }
    fn is_speech_active(&self) -> bool { self.active }
    fn pop_completed_segment(&mut self) -> Option<VadSegment> { self.ready.pop_front() }
    fn flush(&mut self) -> Option<VadSegment> {
        self.active = false;
        if self.buffer.is_empty() {
            None
        } else {
            Some(VadSegment { samples_16khz: std::mem::take(&mut self.buffer), start_offset_samples: self.segment_start })
        }
    }
}

struct SpyAsrBackend {
    name: &'static str,
    calls: AtomicUsize,
    prefix: &'static str,
}

impl LocalAsrBackend for SpyAsrBackend {
    fn engine_name(&self) -> &'static str { self.name }
    fn transcribe(&self, samples_16khz: &[f32], lang: Option<&str>) -> Result<String, SttError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!("{}:{}:{}", self.prefix, lang.unwrap_or("auto"), samples_16khz.len()))
    }
}

async fn drain_events(mut rx: tokio::sync::mpsc::Receiver<TranscriptEvent>) -> Vec<TranscriptEvent> {
    let mut out = Vec::new();
    while let Some(ev) = rx.recv().await {
        out.push(ev);
    }
    out
}

#[test]
fn test_opt_in_non_commercial_pipeline_rejected_without_acknowledgment() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let err = LocalSttProvider::from_config(&cfg).unwrap_err();
    assert!(matches!(err, SttError::LicenseNotAccepted { .. }));
}

#[test]
fn test_missing_model_file_returns_typed_error() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let err = LocalSttProvider::from_config(&cfg).unwrap_err();
    assert!(matches!(err, SttError::ModelFileMissing { .. }));
    assert!(default_model_manifest()
        .iter()
        .any(|m| m.id == "moonshine-streaming-tiny-vi" && m.license == ModelLicense::Mit));
}

#[tokio::test]
async fn test_local_stt_isolates_you_and_them_and_shares_single_backend_instance() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let shared_backend = Arc::new(SpyAsrBackend {
        name: "moonshine-streaming-vi",
        calls: AtomicUsize::new(0),
        prefix: "vi",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        shared_backend.clone(),
        None,
    );
    let rx = provider.start("sess-1", cfg).await.expect("start");
    provider.push_audio(SpeakerChannel::You, 0, &vec![0.2; 1600]).await.expect("push you");
    provider.push_audio(SpeakerChannel::You, 100, &[0.0; 160]).await.expect("end you");
    provider.push_audio(SpeakerChannel::Them, 200, &vec![0.3; 3200]).await.expect("push them");
    provider.push_audio(SpeakerChannel::Them, 400, &[0.0; 160]).await.expect("end them");
    provider.stop().await.expect("stop");

    let events = drain_events(rx).await;
    let finals: Vec<_> = events.into_iter().filter(|e| e.is_final).collect();
    assert_eq!(finals.len(), 2);
    assert_eq!(finals[0].channel, SpeakerChannel::You);
    assert_eq!(finals[1].channel, SpeakerChannel::Them);
    assert_ne!(finals[0].segment_id, finals[1].segment_id);
    assert_eq!(shared_backend.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_local_stt_two_pass_replaces_partial_with_final_same_segment_id() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 200,
        max_speech_duration_secs: 30,
    };
    let pass1 = Arc::new(SpyAsrBackend { name: "moonshine-streaming-vi", calls: AtomicUsize::new(0), prefix: "p1" });
    let pass2 = Arc::new(SpyAsrBackend { name: "whisper-turbo", calls: AtomicUsize::new(0), prefix: "p2" });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        pass1,
        Some(pass2),
    );
    let rx = provider.start("sess-2", cfg).await.expect("start");
    provider.push_audio(SpeakerChannel::You, 0, &vec![0.2; 4_800]).await.expect("partial");
    provider.push_audio(SpeakerChannel::You, 300, &vec![0.2; 4_800]).await.expect("more");
    provider.push_audio(SpeakerChannel::You, 600, &[0.0; 160]).await.expect("end");
    provider.stop().await.expect("stop");

    let events = drain_events(rx).await;
    let partial = events.iter().find(|e| !e.is_final).expect("has partial");
    let final_ev = events.iter().find(|e| e.is_final).expect("has final");
    assert_eq!(partial.segment_id, final_ev.segment_id);
    assert!(partial.text.starts_with("p1:"));
    assert!(final_ev.text.starts_with("p2:"));
}

#[tokio::test]
async fn test_local_stt_force_flushes_utterance_at_30s_cap() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 10_000,
        max_speech_duration_secs: 30,
    };
    let backend = Arc::new(SpyAsrBackend { name: "moonshine-streaming-vi", calls: AtomicUsize::new(0), prefix: "cap" });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend,
        None,
    );
    let rx = provider.start("sess-3", cfg).await.expect("start");
    // 31 giay lien tuc khong co khoang lang (496_000 mau)
    for sec in 0..31u64 {
        provider.push_audio(SpeakerChannel::You, sec * 1000, &vec![0.25; 16_000]).await.expect("push");
    }
    provider.stop().await.expect("stop");

    let finals: Vec<_> = drain_events(rx).await.into_iter().filter(|e| e.is_final).collect();
    assert_eq!(finals.len(), 2);
    assert!(finals[0].text.ends_with(":480000"));
    assert!(finals[1].text.ends_with(":16000"));
    assert_ne!(finals[0].segment_id, finals[1].segment_id);
}

#[tokio::test]
async fn test_local_stt_hot_language_switch_flushes_active_segment() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 5_000,
        max_speech_duration_secs: 30,
    };
    let backend = Arc::new(SpyAsrBackend { name: "moonshine-streaming-vi", calls: AtomicUsize::new(0), prefix: "sw" });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend,
        None,
    );
    let rx = provider.start("sess-4", cfg).await.expect("start");
    provider.push_audio(SpeakerChannel::You, 0, &vec![0.2; 3_200]).await.expect("vi audio");
    provider.switch_language(LanguageMode::English).await.expect("switch en");
    provider.push_audio(SpeakerChannel::You, 500, &vec![0.2; 1_600]).await.expect("en audio");
    provider.stop().await.expect("stop");

    let finals: Vec<_> = drain_events(rx).await.into_iter().filter(|e| e.is_final).collect();
    assert_eq!(finals.len(), 2);
    assert_eq!(finals[0].language, "vi");
    assert_eq!(finals[1].language, "en");
}
```

- [ ] **Step 2: Chạy test để xác nhận thất bại**

Run: `cargo test -p stt-engine`
Expected: FAIL vì crate `stt-engine` chưa tồn tại.

- [ ] **Step 3: Triển khai `crates/stt-engine`**

- Cập nhật `Cargo.toml` thêm `"crates/stt-engine"`. Tạo `crates/stt-engine/Cargo.toml` với `core-types = { path = "../core-types" }`, `sherpa-onnx = { version = "2.0.3", default-features = false, features = ["shared"] }`, `tokio = { version = "1", features = ["rt", "sync", "time"] }`, `async-trait = "0.1"`, `thiserror = "2"`, `sha2 = "0.10"`, `[dev-dependencies]` (`tempfile = "3"`, `tokio = { version = "1", features = ["macros", "rt-multi-thread"] }`), `[lints] workspace = true`.
- `manifest.rs`: khai báo danh mục đầy đủ gồm:
  - Tab MIT mặc định: `silero-vad` (`Mit`), `moonshine-streaming-tiny-vi` (`Mit`), `whisper-small-en` (`Mit`), `whisper-large-v3-turbo-int8` (`Mit`).
  - Tab Opt-In phi thương mại: `zipformer-30m-rnnt-streaming-6000h` (`CcByNcNd40`, `is_opt_in_non_commercial = true`), `moonshine-base-vi` (`MoonshineCommunityLicense`, `is_opt_in_non_commercial = true`).
  - `from_config` kiểm tra `non_commercial_license_accepted` **trước tiên** cho `OptInNonCommercialZipformerMoonshine`, rồi kiểm tra file tồn tại qua `validate_model_dir`.
- `vad.rs` & `backend.rs`: bọc `sherpa_onnx::VoiceActivityDetector` (16 kHz, `window_size = 512`, `buffer_size_in_seconds = 30.0`), `OfflineRecognizer` cho Moonshine v2 (`encoder`, `merged_decoder`, `tokens`) và Whisper (`encoder`, `decoder`, `tokens`, `language`, `task = "transcribe"`), `OnlineRecognizer` cho Zipformer Opt-In. Toàn bộ lời gọi suy luận đi qua `tokio::sync::Semaphore::new(2)` và `tokio::task::spawn_blocking`.
- `local.rs`: mỗi kênh `You` / `Them` giữ `ChannelState { vad: Box<dyn VadSegmenter>, active_segment_id: Option<u64>, speech_buffer: Vec<f32>, segment_start_ms: u64, last_partial_at_ms: u64 }`. Khi `speech_buffer.len() >= cfg.max_speech_duration_secs as usize * 16_000`, tự động cắt tại `480_000` mẫu, chốt `is_final: true` và mở `segment_id` mới cho phần dư.

- [ ] **Step 4: Chạy test và clippy để xác nhận đạt**

Run: `cargo test -p stt-engine`
Expected: PASS (6 tests passed).
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml crates/stt-engine
git commit -m "feat(stt-engine): add TranscriptionProvider, MIT LocalSttProvider, license guard, and Silero VAD orchestration"
```

---

### Task 6: `tools/phase1-cli` — CLI Probe, Dual-Channel Replay Benchmark & Phase 1 Verification

**Files:**
- Modify: `Cargo.toml` (thêm `"tools/phase1-cli"` vào `workspace.members`)
- Create: `tools/phase1-cli/Cargo.toml`
- Create: `tools/phase1-cli/src/lib.rs`
- Create: `tools/phase1-cli/src/main.rs`
- Test: `tools/phase1-cli/tests/replay_pipeline.rs`

**Interfaces:**
- Consumes: `core_types`, `audio_capture`, `stt_engine`.
- Produces: Binary `call-agent-probe` với 4 subcommands:
  - `devices`
  - `record-test --seconds <u64> --out <PathBuf> [--headphone]`
  - `replay-wav --wav <PathBuf> --models-dir <PathBuf> --lang <vi|en|bilingual> --pipeline <mit-moonshine|mit-2pass|optin-zipformer> [--accept-non-commercial]`
  - `manifest [--models-dir <PathBuf>]`
- Và module thư viện `tools/phase1-cli/src/lib.rs` xuất `ReplayReport { pub events: Vec<TranscriptEvent>, pub audio_duration_ms: u64, pub wall_time_ms: u64, pub rtf: f64, pub median_latency_ms: u64, pub p95_latency_ms: u64 }`, `pub fn format_manifest_table() -> String`, và `pub async fn replay_stereo_wav_with_provider(wav_path: &Path, dsp_cfg: DspConfig, provider: &mut dyn TranscriptionProvider, session_cfg: SttSessionConfig) -> anyhow::Result<ReplayReport>`.

- [ ] **Step 1: Viết failing test tại `tools/phase1-cli/tests/replay_pipeline.rs`**

```rust
use std::collections::VecDeque;
use std::process::Command;
use std::sync::Arc;
use audio_capture::DspConfig;
use core_types::{LanguageMode, SpeakerChannel, VietnameseLocalPipeline};
use phase1_cli::replay_stereo_wav_with_provider;
use stt_engine::{LocalAsrBackend, LocalSttProvider, SttError, SttSessionConfig, VadSegment, VadSegmenter};
use tempfile::tempdir;

#[test]
fn test_cli_manifest_command_prints_mit_defaults_and_optin_warnings() {
    let bin = env!("CARGO_BIN_EXE_call-agent-probe");
    let output = Command::new(bin).arg("manifest").output().expect("run cli manifest");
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
        writer.write_sample((left * 32767.0) as i16).expect("write L");
        writer.write_sample((right * 32767.0) as i16).expect("write R");
    }
    writer.finalize().expect("finalize wav");

    // Dung EnergyVad + DummyAsrBackend tuong tu Task 5 (tao helper cuc bo trong file test)
    struct EnergyVad(Vec<f32>, VecDeque<VadSegment>, bool, u64, u64);
    impl VadSegmenter for EnergyVad {
        fn accept_waveform(&mut self, samples: &[f32]) {
            for &s in samples {
                if s.abs() > 0.05 {
                    if !self.2 { self.2 = true; self.4 = self.3; }
                    self.0.push(s);
                } else if self.2 {
                    self.2 = false;
                    self.1.push_back(VadSegment { samples_16khz: std::mem::take(&mut self.0), start_offset_samples: self.4 });
                }
                self.3 += 1;
            }
        }
        fn is_speech_active(&self) -> bool { self.2 }
        fn pop_completed_segment(&mut self) -> Option<VadSegment> { self.1.pop_front() }
        fn flush(&mut self) -> Option<VadSegment> {
            self.2 = false;
            (!self.0.is_empty()).then(|| VadSegment { samples_16khz: std::mem::take(&mut self.0), start_offset_samples: self.4 })
        }
    }
    struct DummyBackend;
    impl LocalAsrBackend for DummyBackend {
        fn engine_name(&self) -> &'static str { "dummy" }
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
    let report = replay_stereo_wav_with_provider(&wav_path, DspConfig::default(), &mut provider, cfg)
        .await
        .expect("replay wav");

    let you_ev = report.events.iter().find(|e| e.is_final && e.channel == SpeakerChannel::You).expect("you event");
    let them_ev = report.events.iter().find(|e| e.is_final && e.channel == SpeakerChannel::Them).expect("them event");
    assert!(you_ev.start_ms < 500);
    assert!(them_ev.start_ms >= 450);
}
```

- [ ] **Step 2: Chạy test để xác nhận thất bại**

Run: `cargo test -p phase1-cli`
Expected: FAIL vì `tools/phase1-cli` chưa tồn tại.

- [ ] **Step 3: Triển khai `tools/phase1-cli`**

- Cập nhật `Cargo.toml` thêm `"tools/phase1-cli"`. Tạo `tools/phase1-cli/Cargo.toml` (`[lib] name = "phase1_cli"`, `clap = { version = "4", features = ["derive"] }`, `tokio = { version = "1", features = ["full"] }`, `anyhow = "1"`, `hound = "3.5"`, `core-types`, `audio-capture`, `stt-engine`, `[dev-dependencies] tempfile = "3"`, `[lints] workspace = true`).
- Tách `tools/phase1-cli/src/lib.rs` chứa `format_manifest_table()` và `replay_stereo_wav_with_provider(...)` (đọc WAV qua `hound`, tách Left=`You` / Right=`Them` vào `MockAudioBackend`, qua `DualChannelDspProcessor` -> `TranscriptionProvider::push_audio`, thu về `ReplayReport { events, rtf, median_latency_ms, p95_latency_ms }`).
- `tools/phase1-cli/src/main.rs` định nghĩa `clap::Parser` cho 4 lệnh `devices`, `record-test`, `replay-wav`, `manifest` — khi chạy `replay-wav` in từng dòng `[MM:SS] [Ban/Ho] (partial/final): <text>` (không dùng ký tự dấu chấm giữa) và bảng thống kê `RTF`, `median_latency_ms`, `p95_latency_ms`.

- [ ] **Step 4: Chạy toàn bộ test và kiểm tra Phase 1**

Run: `cargo test --workspace`
Expected: PASS tất cả test trên `core-types`, `audio-capture`, `stt-engine`, `phase1-cli`.
Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS with 0 warnings.
Run: `cargo run -p phase1-cli -- manifest`
Expected: Hiển thị danh mục model MIT mặc định và cảnh báo Opt-In Phi thương mại sạch sẽ.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml tools/phase1-cli
git commit -m "feat(phase1-cli): add call-agent-probe CLI for device check, WAV replay, and RTF benchmark"
```

---

## Kiểm chứng thực tế sau khi hoàn thành Phase 1 (Manual Hardware & Benchmark Gate)

Sau khi 6 Task trên vượt qua `cargo test --workspace` và `cargo clippy --workspace --all-targets -- -D warnings`, thực hiện 2 bước kiểm thử thực tế trên máy Windows trước khi mở Phase 2:
1. Chạy `cargo run -p phase1-cli -- devices` và `cargo run -p phase1-cli -- record-test --seconds 10 --out ./scratch-test.wav` khi đang mở video/cuộc gọi loa ngoài để nghe lại file WAV 2 kênh (`L=You`, `R=Them`) và xác nhận `sonora` AEC3 triệt vọng rõ ràng.
2. Tải 2 model MIT (`silero_vad.onnx` và `moonshine-streaming-tiny-vi`), chạy `cargo run -p phase1-cli -- replay-wav --wav ./scratch-test.wav --models-dir <dir> --lang vi --pipeline mit-moonshine` để ghi nhận `RTF` và độ trễ trung vị/p95 thực tế trên CPU trước khi chốt cấu hình mặc định cho Phase 2.
