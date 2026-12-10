# Sổ 2: Sổ Làm Việc & Bản Đồ Kiến Trúc (Worklog & Module Map)

**Cập nhật lần cuối:** 2026-12-10
**Nhánh hiện tại:** `refactor/be-modular-oop` (tách từ `master` tại `aad8ce6`)
**Trạng thái tổng thể:** Phases 1–4 + Final Security/Logic/Benchmark Audit đã hoàn tất trên `master` (`aad8ce6`). Đang thực hiện tái cấu trúc BE theo Phương án 1 (Hexagonal Ports & Adapters + Trait-based OOP + khóa cứng `<= 500` dòng/file + `scripts/quality-gates.ps1`).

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
- [x] Lập Sổ 1 (`docs/DECISIONS.md`), Sổ 2 (`docs/WORKLOG.md`), file ranh giới `CLAUDE.md` + `AGENTS.md`, và `scripts/quality-gates.ps1`
- [ ] Tách `crates/audio-capture` & `crates/mcp-host` xuống `<= 500` dòng/file
- [ ] Tách `crates/stt-engine` (`cloud/`, `local/`, `model_manager/`, `manifest/`, `fallback/`) xuống `<= 500` dòng/file
- [ ] Tách `crates/live-agent` (`llm/`, `orchestrator/`, `summarizer/`, `context/`) xuống `<= 500` dòng/file
- [ ] Tách `crates/storage-export` (`db/`) xuống `<= 500` dòng/file
- [ ] Tách `apps/desktop/src-tauri` (`dto/`, `commands/`, `session/`) xuống `<= 500` dòng/file
- [ ] Chạy toàn bộ `scripts/quality-gates.ps1` (debug + `--release` + FE + `bindings.ts` drift)
- [ ] Chạy Adversarial Review Agent độc lập trên diff `master..HEAD`
