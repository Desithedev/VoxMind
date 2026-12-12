# Sổ 2: Sổ Làm Việc & Bản Đồ Kiến Trúc (Worklog & Module Map)

**Cập nhật lần cuối:** 2026-12-11
**Nhánh hiện tại:** `feat/launch-readiness-completion` (tách từ `main` tại `2ec1e86`)
**Trạng thái tổng thể:** Hoàn thiện Launch-Readiness trên `feat/launch-readiness-completion` — đóng gói bộ cài Windows MSI + NSIS kèm 4 DLL `sherpa-onnx`/`onnxruntime` trong `$INSTDIR`, kiểm chứng chạy thực tế binary độc lập (0 panic/0 stderr, thoát sạch 42ms), kiểm chứng phần cứng WASAPI thật và Silero VAD ONNX thật (280.7x realtime), vá Speechmatics RT v2 Bilingual handshake, thêm graceful shutdown khi đóng app (dọn audio preview & tiến trình MCP stdio), và tự động làm mới danh sách model khi đổi `models_dir`.

---

## 1. Bản Đồ Kết Nối Module BE (Hexagonal / OOP)

| Tầng | Crate / Đường dẫn | Ports (Interfaces / Traits) | Adapters / Services / Repositories |
| :--- | :--- | :--- | :--- |
| **Domain Core** | `crates/core-types` | Shared DTOs, Enums, Value Objects (`serde` + `specta::Type`) | `audio`, `stt`, `session`, `agent` |
| **Audio Capture** | `crates/audio-capture` | `AudioCaptureBackend` | `platform/windows/` (WASAPI Mic + Loopback), `ring`, `aligner`, `resampler`, `dsp` (`sonora-aec3`), `recorder`, `meter`, `engine` |
| **STT & Models** | `crates/stt-engine` | `TranscriptionProvider`, `CloudSttDialect`, `LocalAsrBackend`, `VadSegmenter` | `cloud/` (Deepgram, Speechmatics, OpenAI Realtime), `local/`, `fallback/`, `manifest/`, `model_manager/`, `backend`, `vad` |
| **MCP Host** | `crates/mcp-host` | `McpConnector`, `McpTransportClient` | `client` (`rmcp` stdio + Streamable HTTP), `pool/`, `config`, `policy`, `error` |
| **Live Agent** | `crates/live-agent` | `LlmProtocolAdapter` | `llm/` (OpenAI-compatible, Anthropic native, SSE, `HybridLlmClient`), `orchestrator/` (Coaching, MCP Router, Ask AI), `metrics`, `context/`, `guardrails`, `summarizer/` |
| **Storage & Export** | `crates/storage-export` | `SecretStore` (`KeyringSecretStore` / `MemorySecretStore`) | `db/` (`MeetingRepository`: meetings, transcripts, intelligence, search FTS5, webhooks), `webhook` (HMAC + backoff), `markdown` |
| **Desktop App BE** | `apps/desktop/src-tauri` | `SessionEventSink`, `SttProviderFactory` | `session/` (`SessionManager` Facade + domain modules: lifecycle, pipeline, intelligence, mcp, meetings, webhooks, settings, models), `dto/`, `commands/`, `events`, `error` |
| **Desktop FE** | `apps/desktop/src` | Contract `src/bindings.ts` (`tauri-specta`) | 4 Zustand stores + 5 Views (PreCall, LiveCall, PostCall, History, Settings) |

---

## 2. Hướng Dẫn Mở Rộng Tính Năng (Kiểu OOP)

- **Thêm nhà cung cấp Cloud STT mới:** tạo file mới trong `crates/stt-engine/src/cloud/<provider>.rs` implement trait `CloudSttDialect`, thêm enum variant trong `core-types`, và đăng ký vào `dialect_for_kind`. Không cần sửa `provider.rs` hay `fallback.rs`.
- **Thêm nhà cung cấp LLM mới:** tạo file mới trong `crates/live-agent/src/llm/<provider>.rs` implement trait `LlmProtocolAdapter`, đăng ký vào `HybridLlmClient`.
- **Thêm nền tảng Audio mới (macOS/Linux):** tạo `crates/audio-capture/src/platform/macos.rs` (hoặc `linux.rs`) implement trait `AudioCaptureBackend`. Không sửa DSP, STT hay Orchestrator.
- **Thêm bảng / truy vấn DB mới:** thêm migration SQL và một module repository riêng trong `crates/storage-export/src/db/`.
- **Thêm chức năng IPC Tauri mới:** thêm DTO vào `apps/desktop/src-tauri/src/dto/<domain>.rs`, phương thức dịch vụ vào `session/<domain>.rs`, command vào `commands/<domain>.rs`, đăng ký trong `lib.rs` và chạy test để cập nhật `apps/desktop/src/bindings.ts`.

---

## 3. Tiến Độ Nhánh `refactor/be-modular-oop`

- [x] Tạo nhánh cô lập `refactor/be-modular-oop` từ `aad8ce6`
- [x] Lập Sổ 1 (`docs/DECISIONS.md`), Sổ 2 (`docs/WORKLOG.md`), file ranh giới `CLAUDE.md` + `AGENTS.md`, và `scripts/quality-gates.ps1` (`2b2cc66`)
- [x] Tách `crates/audio-capture` (`platform/windows/{mod,capture,pcm,tests}`) & `crates/mcp-host` (`pool/{mod,types,lifecycle}`) xuống `<= 500` dòng/file (`b01427f`)
- [x] Tách `crates/stt-engine` (`cloud/{mod,config,dialect,deepgram,speechmatics,openai_realtime,health,worker,provider}`, `local/{mod,loader,pipeline,tests}`, `model_manager/{mod,types,download}`, `manifest/{mod,validation,tests}`, `fallback/{mod,buffer,watcher}`) xuống `<= 500` dòng/file (`b01427f`)
- [x] Tách `crates/live-agent` (`llm/{mod,types,json_utils,adapter,openai,anthropic,sse,client,tests}`, `orchestrator/{mod,types,mcp_router,coaching,proposals,ask_ai,catalog}`, `summarizer/{mod,prompts,parser}`, `context/{mod,mcp_store,window}`) xuống `<= 500` dòng/file (`0164b20`)
- [x] Tách `crates/storage-export` (`db/{mod,models,codec,rows,meetings,artifacts,search,webhooks}`) xuống `<= 500` dòng/file (`2bb16ef`)
- [x] Tách `apps/desktop/src-tauri` (`dto/{mod,settings,webhook,meeting,session,model,mcp}`, `commands/{mod,session,intelligence,mcp,meetings,webhooks,settings,models}`, `session/{mod,audio_preview,start,lifecycle,pipeline,scoping,intelligence,mcp,mcp_runtime,meetings,webhooks,settings,models}`) xuống `<= 500` dòng/file (`c28e2ec`)
- [x] Chạy toàn bộ `scripts/quality-gates.ps1` (10/10 gates xanh: `127/127` file BE `<= 500` dòng, `0` ký tự `U+00B7`, `0` panic/unsafe/unwrap/expect trong `122` file non-test, `fmt`, `clippy -D warnings`, `rustdoc -D warnings`, 113 Rust tests debug & `--release` + 1 pre-existing ignored WASAPI hardware smoke, 0 copyleft runtime deps, FE `tsc` + 9/9 Vitest + `vite build`, 0 drift `bindings.ts`)
- [x] Chạy Adversarial Review Agent độc lập trên diff `master..HEAD` và vá dứt điểm 3 High + 2 Medium + 2 Low findings (`Debug` redaction trên 3 write-only DTO, teardown chống kẹt `Finalizing` ở `stop_meeting`/`start_meeting`, thứ tự DB-before-state ở `pause`/`resume`, đồng bộ `switch_language` sang failover watcher, guard `"error": null` ở OpenAI adapter, emit `AskAiTurnState::Failed` khi `list_enabled_tools` lỗi) + kiểm định lại 10/10 quality gates
- [x] Tạo bộ rule `.agents/rules/vibe-coding-workflow.md`, `AGENTS.md`, tài liệu bàn giao `docs/CODEX_HANDOFF.md` và merge fast-forward sang nhánh `main`

---

## 4. Tiến Độ Nhánh `feat/launch-readiness-completion` (Launch-Readiness & Production Packaging)

- [x] **Đóng gói Windows Production (`tauri build`) & Native DLL Bundling:**
  - Cài `@tauri-apps/cli@2.13.0` và thêm script `"tauri": "tauri"` trong `apps/desktop/package.json`.
  - Tạo `apps/desktop/src-tauri/tauri.windows.conf.json` khai báo `bundle.resources` ánh xạ 4 DLL gốc (`onnxruntime.dll`, `onnxruntime_providers_shared.dll`, `sherpa-onnx-c-api.dll`, `sherpa-onnx-cxx-api.dll`) vào thẳng `$INSTDIR` cạnh `call-agent-desktop.exe`.
  - Cập nhật `apps/desktop/src-tauri/build.rs` tự động stage 4 DLL từ `target/` sang `apps/desktop/src-tauri/native-libs/` (đã thêm vào `.gitignore`) trước `tauri_build::build()`.
  - Build thành công 2 bộ cài thực tế: `Call Agent_0.1.0_x64_en-US.msi` (19.29 MiB) và `Call Agent_0.1.0_x64-setup.exe` (13.00 MiB), xác nhận WiX `main.wxs` & NSIS `installer.nsi` đều gói đủ 4 DLL trong `$INSTDIR`.
- [x] **Sửa lỗi Speechmatics RT v2 Bilingual Handshake:** đổi endpoint mặc định `SpeechmaticsDialect::build_request` sang `wss://eu2.rt.speechmatics.com/v2` (tránh gửi `/v2/multi` không hợp lệ khi `LanguageMode::Bilingual`) + unit test regression.
- [x] **Graceful Desktop Shutdown (Chống rò rỉ tiến trình MCP & Audio Preview):** thêm `McpServerPool::disconnect_all`, `SessionManager::shutdown`, và nối `tauri::RunEvent::Exit` (bọc `tokio::time::timeout` trong `async move` bên trong `tauri::async_runtime::block_on` — phát hiện và vá ngay panic reactor khi test đóng cửa sổ thật) + 2 integration tests.
- [x] **Làm mới catalog mô hình khi đổi `models_dir`:** `useSettingsStore.saveSettings` tự gọi `commands.listModels()` khi `models_dir` thay đổi + Vitest regression test.
- [x] **Kiểm chứng phần cứng, binary độc lập & mô hình ONNX thật:**
  - Copy riêng `call-agent-desktop.exe` + 4 DLL vào thư mục tạm cô lập ngoài repo: cửa sổ `Rust Live Meeting Agent` hiển thị bình thường, khởi tạo `meetings.db` WAL, đóng bằng `WM_CLOSE` trong `40 ms` với `ExitCode=0`, `STDOUT=[]`, `STDERR=[]`.
  - `cargo test --workspace test_windows_wasapi_lists_devices_smoke -- --ignored --nocapture`: PASS (`test_windows_wasapi_lists_devices_smoke`).
  - `call-agent-probe devices`: liệt kê thiết bị WASAPI thật (Realtek Mic + Realtek Speakers + NVIDIA Audio).
  - `call-agent-probe benchmark --full --silero-vad-model <silero_vad.onnx>` (643,854 bytes thật): AEC3 `28.66 dB` (113.2x realtime), Silero VAD ONNX thật `280.7x realtime` (RTF `0.003563`, 6 segments), Auto-Fallback `0.215 ms`, SQLite FTS5 p95 `1.951 ms`.
- [x] **Review & Hardening vòng 2 (Launch-Readiness Polish & Crash/Shutdown Guarantees):**
  - **Khóa thứ tự build script sạch cho Windows DLL (`Cargo.toml` + `build.rs`):** thêm phụ thuộc trực tiếp `[target.'cfg(windows)'.dependencies] sherpa-onnx-sys` (`links = "sherpa-onnx"`) để Cargo đảm bảo `sherpa-onnx-sys/build.rs` chạy trước `call-agent-desktop/build.rs` ngay cả trên bản clone sạch/`cargo clean`; hỗ trợ `SHERPA_ONNX_LIB_DIR`, thêm `cargo:rerun-if-*`, và cô lập `CARGO_TARGET_DIR`.
  - **Graceful shutdown khi đang ghi/tạm dừng (`session/mod.rs`, `session/lifecycle.rs`, `lib.rs`):** `SessionManager::shutdown()` giờ dừng `ActiveCallState` (gọi `capture.stop()` hoàn tất header RIFF/WAV trên đĩa và gọi `stt.stop()` xả nốt transcript về SQLite, giữ trạng thái phiên có thể khôi phục khi mở lại) với ngân sách thoát 5s + integration test xác nhận header WAV hợp lệ, transcript xả đủ và khôi phục sau khởi động lại.
  - **Khôi phục phiên tạm dừng & đang hoàn tất (`crates/storage-export/src/db/meetings.rs`):** mở rộng `recover_crashed_meetings()` từ `status = 'recording'` sang `status IN ('recording', 'paused', 'finalizing')` + TDD regression test.
  - **Ngắt kết nối MCP song song (`crates/mcp-host/src/pool/mod.rs`):** đổi `McpServerPool::disconnect_all()` từ tuần tự sang `tokio::task::JoinSet` song song tránh 1 server treo chặn các tiến trình stdio khác + integration test xác nhận tính song song.
  - **Cải thiện UX cài đặt, mô tả model & bộ icon độ phân giải cao:** trim `models_dir`/`export_dir` ở BE, xóa `downloadProgress` cũ và báo lỗi rõ nếu `listModels()` lỗi khi đổi `models_dir`, làm rõ ghi chú 2-graph cho `moonshine-streaming-tiny-vi`, thay icon placeholder 32x32 bằng bộ icon `256x256` PNG + multi-res ICO (`16/32/48/64/128/256px`), và build lại hoàn chỉnh cả 2 bộ cài MSI (`19.34 MiB`) + NSIS (`13.03 MiB`) sau khi xóa sạch `native-libs/`.
- [x] **Vá lỗi thực chiến khi mở app Windows (`custom-protocol` + chống crash C++ `sherpa-onnx`):**
  - **Khóa nhúng frontend trong bản release (`apps/desktop/src-tauri/Cargo.toml` + `scripts/quality-gates.ps1`):** khai báo feature `custom-protocol = ["tauri/custom-protocol"]`, chạy Vite build trước Gate 9 release test với `--features call-agent-desktop/custom-protocol` và kiểm tra tự động sự tồn tại của `/assets/index-` trong `target/release/call-agent-desktop.exe` để không bị rơi về `localhost:1420`.
  - **Chặn crash C++ `sherpa-onnx` `exit(-1)` & đổi pipeline MIT Tiếng Việt mặc định (`crates/stt-engine` + `apps/desktop/src`):** bổ sung `validate_sherpa_tokens_file()` từ chối `tokenizer.json` / file sai định dạng `<symbol> <id>` trước FFI; thay gói community không tương thích `moonshine-streaming-tiny-vi` bằng gói chính chủ MIT `whisper-small-vi` (`csukuangfj/sherpa-onnx-whisper-small`) tương thích 100% với `sherpa-onnx`.
- [x] **Nâng cấp bộ STT Tiếng Việt mặc định (`Moonshine Base Vietnamese` + `Zipformer Vietnamese Streaming int8`):**
  - Đặt `VietnameseLocalPipeline::MoonshineBaseVi` (`moonshine-base-vi`, `csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized-2026-02-27`, ~135 MB, Moonshine Community License) làm pipeline Tiếng Việt mặc định ngay trên tab chính để nhận dạng Tiếng Việt tốt hơn hẳn `whisper-small-vi`.
  - Bổ sung `VietnameseLocalPipeline::ZipformerViStreaming` chạy độc lập `zipformer-30m-rnnt-streaming-6000h` (bản `int8` ~32 MB từ `csukuangfj2/sherpa-onnx-zipformer-vi-30M-int8-2026-02-09`, nguồn `hynt/Zipformer-30M-RNNT-Streaming-6000h`, `CC-BY-NC-ND-4.0`) + hỗ trợ tự động cả layout `.int8.onnx` và `.onnx` trong `SherpaZipformerStreamingBackend::from_model_dir`.
  - Tái sinh `apps/desktop/src/bindings.ts` qua `tauri-specta` (0 drift) và cập nhật lựa chọn pipeline trên `PreCallView` & `SettingsView`.
