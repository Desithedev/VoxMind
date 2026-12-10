# Sổ 2: Sổ Làm Việc & Bản Đồ Kiến Trúc (Worklog & Module Map)

**Cập nhật lần cuối:** 2026-12-10
**Nhánh hiện tại:** `main` (đã merge toàn bộ `refactor/be-modular-oop` từ gốc `aad8ce6`)
**Trạng thái tổng thể:** Phases 1–4 + Final Security/Logic/Benchmark Audit + Tái cấu trúc BE Hexagonal/OOP (`<= 500` dòng/file, 10/10 Quality Gates, Adversarial Review + Hardening) + Bộ rule `.agents/rules/vibe-coding-workflow.md` + `docs/CODEX_HANDOFF.md` đã hoàn tất trên `main`.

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
