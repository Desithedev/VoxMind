# Kế hoạch Triển khai Phase 2: Tauri v2 Desktop, Lưu trữ SQLite/FTS5, Webhook Outbox & Hybrid LLM Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Xây dựng tầng lưu trữ bền vững (`storage-export`), tầng trí tuệ lai + tóm tắt 3 phần (`live-agent`), và ứng dụng desktop Tauri v2 + `tauri-specta` + React/Zustand hoàn chỉnh luồng Pre-Call, Live Transcript, Post-Call Summary, Lịch sử FTS5, Xuất Markdown và Webhook Outbox.

**Architecture:** Tách 3 đơn vị độc lập: `crates/storage-export` (SQLite WAL + FTS5 + `keyring` + HMAC Webhook Outbox + Markdown Exporter), `crates/live-agent` (Hybrid LLM OpenAI-compatible/Anthropic SSE client + Map-Reduce 3-Part Summarizer), và `apps/desktop` (Tauri v2 composition root `SessionManager` + `tauri-specta` sinh `src/bindings.ts` + React/TypeScript/Zustand). Không tạo phụ thuộc chéo giữa `storage-export` và `live-agent`.

**Tech Stack:** Rust (`rustc 1.99.1`, Edition 2021), `sqlx` (SQLite + `migrate!`), `keyring` (`3`, `windows-native`), `hmac`, `sha2`, `reqwest` (`rustls-tls`, SSE stream), `tauri` (`2`), `tauri-build` (`2`), `specta` (`=2.0.0-rc.27`), `specta-typescript` (`0.0.14`), `tauri-specta` (`=2.0.0-rc.27`), React, TypeScript, Vite, Zustand, Vitest.

**Spec:** `docs/superpowers/specs/2026-12-09-rust-live-meeting-agent-design.md`

---

## Global Constraints

- Windows 10/11 x64 MSVC (`rustc 1.99.1`, `cargo 1.99.1`, `node v26.7.0`, `pnpm 12.3.4`).
- Không xóa, làm yếu, hay `#[ignore]` bất kỳ bài test nào (chỉ giữ nguyên 1 smoke test phần cứng WASAPI đã đánh dấu `#[ignore]` từ Phase 1).
- Tuân thủ `.agents/skills/rust-skills/SKILL.md` và workspace lints: `unwrap_used = "deny"`, `expect_used = "deny"` (cho phép trong test qua `clippy.toml`), `await_holding_lock = "deny"`, `#![warn(missing_docs)]` sạch, mọi lỗi thư viện dùng `thiserror`.
- Tuyệt đối không lưu API key, Bearer token hoặc Webhook HMAC secret dạng plain-text trong SQLite; dùng Windows Credential Manager qua `SecretStore` (`keyring`) và chỉ lưu `secret_ref` trong DB.
- Không giữ `std::sync::MutexGuard` qua `.await`; sử dụng bounded channels.
- Sử dụng `sqlx::query` / `sqlx::query_as` (`#[derive(sqlx::FromRow)]`) + `sqlx::migrate!()` để biên dịch sạch không cần `DATABASE_URL` lúc build.
- Tuyệt đối không sử dụng ký tự dấu chấm giữa trong mã nguồn, SQL, Markdown xuất ra, UI hay log.

## Review Focus

1. **SQLite FTS5 injection & tiếng Việt có dấu:** Truy vấn tìm kiếm chứa `"`, `*`, `NEAR`, `OR`, `-`, dấu tiếng Việt hoặc chuỗi rỗng không bao giờ gây lỗi cú pháp FTS5 -> chốt bởi `test_fts5_search_sanitizes_operators_and_matches_vietnamese` (Task P2-1).
2. **Rò rỉ bí mật (API key / Webhook HMAC secret):** Không lưu plain-text trong SQLite và không để lọt secret vào `Display`/`Debug` hay `webhook_outbox.last_error` / HTTP 401/500 error strings -> chốt bởi `test_webhook_secret_never_persisted_in_sqlite_or_errors` (Task P2-1) và `test_llm_errors_redact_api_key` (Task P2-2).
3. **Path traversal & tên file Windows không hợp lệ khi xuất Markdown:** Tiêu đề chứa `../`, `:`, `*`, `?`, `<`, `>`, `|`, `CON`, `NUL` phải được làm sạch an toàn và file kết quả phải nằm gọn bên trong thư mục xuất -> chốt bởi `test_markdown_export_sanitizes_windows_filename_and_blocks_traversal` (Task P2-1).
4. **SSE phân mảnh qua nhiều gói TCP & JSON bọc code fence từ Ollama/local LLM:** Parser SSE ghép đúng dòng bị cắt giữa các TCP chunk và `PostCallSummarizer` bóc sạch code fence + chạy Map-Reduce khi cuộc họp >20 phút -> chốt bởi `test_openai_sse_handles_split_chunks_across_tcp_reads` và `test_summarizer_strips_code_fence_and_runs_map_reduce_over_20min` (Task P2-2).
5. **Phục hồi crash & máy trạng thái phiên họp (`SessionManager`) + TypeScript contract:** Khởi động lại gặp bản ghi `recording` tự chuyển sang `recovered`, từ chối `start_meeting` trùng khi đang ghi âm, `tauri-specta` xuất `src/bindings.ts` khớp `tsc --noEmit` và `vitest` -> chốt bởi `test_session_manager_state_transitions_and_crash_recovery` (Task P2-3) và bộ `vitest` store tests (Task P2-4).

---

## File Structure

| Đường dẫn File | Trách nhiệm đơn nhất |
| :--- | :--- |
| `crates/storage-export/Cargo.toml` | Manifest crate lưu trữ (`sqlx`, `keyring`, `hmac`, `sha2`, `chrono`, `reqwest`) |
| `crates/storage-export/migrations/202612090001_initial.sql` | Schema SQLite 7 bảng cốt lõi + FTS5 + indexes |
| `crates/storage-export/src/lib.rs` | Export công khai module `storage-export` |
| `crates/storage-export/src/error.rs` | `StorageError` (`thiserror`) |
| `crates/storage-export/src/secrets.rs` | `SecretStore`, `KeyringSecretStore`, `MemorySecretStore` |
| `crates/storage-export/src/db.rs` | `MeetingRepository`, WAL/FK pragmas, FTS5 search, crash recovery, outbox CRUD |
| `crates/storage-export/src/webhook.rs` | `WebhookPayload`, HMAC-SHA256 signing, `WebhookDispatcher` backoff `[5,30,120,600,3600]`s |
| `crates/storage-export/src/markdown.rs` | `render_meeting_markdown`, `export_meeting_markdown`, sanitize tên file Windows |
| `crates/storage-export/tests/storage_and_export.rs` | Integration tests SQLite WAL, FTS5 injection, crash recovery, webhook HMAC/retry, Markdown traversal |
| `crates/live-agent/Cargo.toml` | Manifest crate agent (`core-types`, `reqwest`, `tokio`, `serde`, `thiserror`, `futures-util`) |
| `crates/live-agent/src/lib.rs` | Export công khai module `live-agent` |
| `crates/live-agent/src/error.rs` | `AgentError` có che giấu API key |
| `crates/live-agent/src/llm.rs` | `LlmProviderKind`, `LlmProfile`, `ChatMessage`, `HybridLlmClient` (OpenAI + Anthropic JSON/SSE) |
| `crates/live-agent/src/summarizer.rs` | `PostCallSummarizer` (3-Part JSON Schema + fence stripping + 20-min Map-Reduce) |
| `crates/live-agent/tests/llm_and_summarizer.rs` | Integration tests mock TCP HTTP server cho OpenAI/Anthropic SSE, redact key, Map-Reduce |
| `apps/desktop/src-tauri/Cargo.toml` | Manifest Tauri v2 + `tauri-specta = "=2.0.0-rc.27"` |
| `apps/desktop/src-tauri/tauri.conf.json` | Cấu hình Tauri v2, CSP an toàn, cửa sổ desktop, bundle Windows |
| `apps/desktop/src-tauri/capabilities/default.json` | Quyền tối thiểu cho cửa sổ chính |
| `apps/desktop/src-tauri/build.rs` | `tauri_build::build()` |
| `apps/desktop/src-tauri/src/{main.rs,lib.rs,error.rs,dto.rs,events.rs,session.rs,commands.rs}` | Composition root `SessionManager`, state machine, `tauri-specta` export `../src/bindings.ts` |
| `apps/desktop/src-tauri/tests/session_and_bindings.rs` | Test state machine, crash recovery, và xác thực xuất `bindings.ts` |
| `apps/desktop/{package.json,tsconfig.json,vite.config.ts,vitest.config.ts,index.html}` | Cấu hình frontend React + Vite + TypeScript strict + Vitest |
| `apps/desktop/src/bindings.ts` | Tự sinh từ `tauri-specta` (không sửa tay logic) |
| `apps/desktop/src/stores/{sessionStore.ts,transcriptStore.ts,intelligenceStore.ts,settingsStore.ts}` | 4 Zustand stores khớp spec §5.3 Module 7 |
| `apps/desktop/src/views/{PreCallView.tsx,LiveCallView.tsx,PostCallView.tsx,HistoryView.tsx,SettingsView.tsx}` | 5 màn hình desktop theo vòng đời cuộc gọi |
| `apps/desktop/src/App.tsx` | Điều hướng 5 view, khôi phục phiên `recovered`, lắng nghe typed events |
| `apps/desktop/src/__tests__/stores.test.ts` | Vitest kiểm thử stores & luồng IPC qua `@tauri-apps/api/mocks` |

---

### Task P2-1: `crates/storage-export` — SQLite WAL/FTS5, Keyring Secrets, Webhook Outbox & Markdown Exporter

**Files:**
- Modify: `Cargo.toml` (thêm `"crates/storage-export"` vào `workspace.members`)
- Create: `crates/storage-export/Cargo.toml`, `migrations/202612090001_initial.sql`, `src/{lib.rs,error.rs,secrets.rs,db.rs,webhook.rs,markdown.rs}`, `tests/storage_and_export.rs`

**Interfaces:**
- Consumes: `core_types` (`ActionItem`, `CoachingCard`, `KeyPointItem`, `LanguageMode`, `McpInvocationOrigin`, `McpInvocationRecord`, `McpInvocationStatus`, `MeetingMetrics`, `SessionState`, `SpeakerChannel`, `SttMode`, `SummaryDocument`, `TranscriptEvent`).
- Produces:
  - `StorageError` (`Database`, `Migration`, `SecretStore`, `InvalidPath`, `InvalidUrl`, `Io`, `Http`, `NotFound`)
  - `SecretStore` trait + `KeyringSecretStore` + `MemorySecretStore`
  - `MeetingRecord`, `MeetingSearchHit`, `WebhookEndpoint`, `WebhookOutboxItem`, `WebhookDeliveryStatus`
  - `MeetingRepository` (`connect`, `connect_in_memory`, `create_meeting`, `append_final_segment`, `save_live_insight`, `save_mcp_invocation`, `finalize_meeting`, `save_summary`, `list_meetings`, `get_meeting_detail`, `search_meetings_fts`, `recover_crashed_meetings`, `upsert_webhook_endpoint`, `list_webhook_endpoints`, `delete_webhook_endpoint`, `enqueue_webhook`, `list_outbox_for_meeting`, `mark_outbox_retry`)
  - `WebhookPayload`, `compute_hmac_signature`, `WebhookDispatcher` (`dispatch_due_once`, `retry_outbox_item`)
  - `render_meeting_markdown`, `export_meeting_markdown`

- [ ] **Step 1:** Thêm `"crates/storage-export"` vào `Cargo.toml`, tạo `crates/storage-export/Cargo.toml` (`sqlx = { version = "0.8", features = ["runtime-tokio", "sqlite", "migrate"] }`, `keyring = { version = "3", features = ["windows-native"] }`, `hmac = "0.12"`, `sha2 = "0.10"`, `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }`, `chrono = "0.4"`, `uuid = { version = "1", features = ["v4"] }`, `thiserror = "2"`, `serde`, `serde_json`, `tokio`, `core-types`).
- [ ] **Step 2:** Viết integration test trước tại `crates/storage-export/tests/storage_and_export.rs` bao gồm đủ: CRUD + WAL/FK check, `test_fts5_search_sanitizes_operators_and_matches_vietnamese`, crash recovery (`recording` -> `recovered`), `test_webhook_secret_never_persisted_in_sqlite_or_errors`, mock HTTP webhook HMAC-SHA256 + backoff retry (5s..3600s, max 5 attempts -> `failed`) + manual retry, `test_markdown_export_sanitizes_windows_filename_and_blocks_traversal`. Chạy `cargo test -p storage-export` xác nhận FAIL.
- [ ] **Step 3:** Viết migration `202612090001_initial.sql` (đủ 7 bảng + `meetings_fts` virtual table theo spec §5.3 Module 6) và triển khai `error.rs`, `secrets.rs`, `db.rs`, `webhook.rs`, `markdown.rs`, `lib.rs`. Đảm bảo sanitizer FTS5 tách token an toàn (bọc từng token bằng dấu ngoặc kép, thoát `"`) và Markdown sanitizer loại bỏ `..`, dấu phân cách đường dẫn, ký tự cấm Windows và tên thiết bị `CON`/`PRN`/`AUX`/`NUL`/`COM1..9`/`LPT1..9`.
- [ ] **Step 4:** Chạy `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] **Step 5:** Commit sạch và báo `@verifier-2 [done] Task P2-1 complete`.

---

### Task P2-2: `crates/live-agent` — Hybrid LLM Client & Post-Call 3-Part Summarizer

**Files:**
- Modify: `Cargo.toml` (thêm `"crates/live-agent"`)
- Create: `crates/live-agent/Cargo.toml`, `src/{lib.rs,error.rs,llm.rs,summarizer.rs}`, `tests/llm_and_summarizer.rs`

**Interfaces:**
- Consumes: `core_types::{ActionItem, KeyPointItem, McpInvocationRecord, MeetingMetrics, SpeakerChannel, SummaryDocument, TranscriptEvent}`.
- Produces:
  - `AgentError` (tự động che giấu API key trong `Display`/`Debug`)
  - `LlmProviderKind { OpenAiCompatible, AnthropicNative }`, `LlmProfile { id, name, provider, base_url, model, secret_ref, temperature, max_tokens }`, `ChatRole { System, User, Assistant }`, `ChatMessage { role, content }`, `LlmCompletionRequest`
  - `HybridLlmClient` (`new`, `complete_json`, `stream_chat` -> `tokio::sync::mpsc::Receiver<Result<String, AgentError>>`)
  - `SummarizerConfig { map_window_ms: u64 }` (mặc định `1_200_000` = 20 phút), `PostCallSummarizer::summarize(client, profile, api_key, title, metrics, transcript, mcp_records, cfg) -> Result<SummaryDocument, AgentError>`

- [ ] **Step 1:** Tạo `crates/live-agent/Cargo.toml` (`core-types`, `reqwest` `json` + `stream` + `rustls-tls`, `futures-util`, `tokio`, `serde`, `serde_json`, `thiserror`, `url`).
- [ ] **Step 2:** Viết integration test trước tại `crates/live-agent/tests/llm_and_summarizer.rs` dùng `tokio::net::TcpListener` mock server: OpenAI JSON + `test_openai_sse_handles_split_chunks_across_tcp_reads`, Anthropic native headers (`x-api-key`, `anthropic-version`) + SSE `content_block_delta`, `test_llm_errors_redact_api_key` (HTTP 401/500 thân phản hồi chứa key vẫn bị che), và `test_summarizer_strips_code_fence_and_runs_map_reduce_over_20min`. Chạy `cargo test -p live-agent` xác nhận FAIL.
- [ ] **Step 3:** Triển khai `error.rs` (hàm `redact_secret`), `llm.rs` (kiểm tra scheme `http`/`https`, parser SSE tích lũy `Vec<u8>` theo dòng `\n`, timeout rõ ràng) và `summarizer.rs` (bóc ```` ```json ```` code fence, chuẩn hóa 3 phần `SummaryDocument`, Map-Reduce theo cửa sổ `map_window_ms`).
- [ ] **Step 4:** Chạy `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] **Step 5:** Commit sạch và báo `@verifier-2 [done] Task P2-2 complete`.

---

### Task P2-3: `apps/desktop/src-tauri` — Tauri v2, `SessionManager` State Machine & `tauri-specta` Commands

**Files:**
- Modify: `Cargo.toml` (thêm `"apps/desktop/src-tauri"`)
- Create: `apps/desktop/src-tauri/{Cargo.toml,build.rs,tauri.conf.json,capabilities/default.json,icons/icon.png,icons/icon.ico}`
- Create: `apps/desktop/src-tauri/src/{main.rs,lib.rs,error.rs,dto.rs,events.rs,session.rs,commands.rs}`
- Create: `apps/desktop/src-tauri/tests/session_and_bindings.rs`

**Interfaces:**
- Consumes: `core_types`, `audio_capture`, `stt_engine`, `storage_export`, `live-agent`.
- Produces: Toàn bộ Tauri commands & typed events qua `tauri_specta::Builder` xuất sang `apps/desktop/src/bindings.ts` khi build/test, và `SessionManager` state machine (`Idle <-> PreCallReady -> Recording <-> Paused -> Finalizing -> Completed` + startup `Recovered`).

- [ ] **Step 1:** Viết test trước tại `apps/desktop/src-tauri/tests/session_and_bindings.rs`: `test_session_manager_state_transitions_and_crash_recovery` và `test_tauri_specta_exports_valid_typescript_bindings`. Xác nhận FAIL.
- [ ] **Step 2:** Tạo cấu hình Tauri v2 (`tauri.conf.json` + icon hợp lệ cho Windows resource compiler), `Cargo.toml` (`tauri = "2"`, `specta = "=2.0.0-rc.27"`, `tauri-specta = "=2.0.0-rc.27"`, `specta-typescript = "0.0.14"`).
- [ ] **Step 3:** Triển khai `error.rs`, `dto.rs` (các `specta::Type` cho config, lịch sử, webhook, model status — giữ API key ẩn qua trường `has_api_key: bool`), `events.rs`, `session.rs` (điều phối Audio -> LocalSTT -> `MeetingRepository` -> `PostCallSummarizer` -> `WebhookOutbox` không giữ lock qua `.await`), `commands.rs`, `lib.rs`, `main.rs`.
- [ ] **Step 4:** Chạy `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, kiểm tra file `apps/desktop/src/bindings.ts` đã được sinh sạch.
- [ ] **Step 5:** Commit và ping `@verifier-2 [review] Task P2-3 ready`. Chờ `@verifier-2` duyệt trước khi qua Task P2-4.

---

### Task P2-4: `apps/desktop` Frontend — React + TypeScript + Zustand + Vitest

**Files:**
- Modify: `.gitignore` (thêm `apps/desktop/dist/` nếu chưa có; `node_modules/` đã có)
- Create: `apps/desktop/{package.json,tsconfig.json,vite.config.ts,vitest.config.ts,index.html}`
- Create: `apps/desktop/src/{main.tsx,App.tsx,index.css}`
- Create: `apps/desktop/src/stores/{sessionStore.ts,transcriptStore.ts,intelligenceStore.ts,settingsStore.ts}`
- Create: `apps/desktop/src/views/{PreCallView.tsx,LiveCallView.tsx,PostCallView.tsx,HistoryView.tsx,SettingsView.tsx}`
- Create: `apps/desktop/src/__tests__/stores.test.ts`

- [ ] **Step 1:** Cài đặt dependencies trong `apps/desktop` (`react`, `react-dom`, `zustand`, `@tauri-apps/api`, `vite`, `@vitejs/plugin-react`, `typescript`, `vitest`, `@testing-library/react`, `jsdom`) và viết failing Vitest suite tại `apps/desktop/src/__tests__/stores.test.ts` kiểm thử `useTranscriptStore` (cập nhật partial -> final theo `segment_id` phân màu Bạn/Họ), `useSessionStore` (chuyển view theo `SessionState` và recovery banner), `useSettingsStore` (hiển thị tab MIT vs Opt-In cảnh báo bản quyền và không lưu secret trong UI state), mock IPC qua `@tauri-apps/api/mocks`. Chạy `pnpm --dir apps/desktop test` xác nhận FAIL.
- [ ] **Step 2:** Triển khai 4 Zustand stores nối thẳng vào `src/bindings.ts` do `tauri-specta` sinh ra, và triển khai 5 view hoàn chỉnh + `App.tsx` (sạch sẽ, trực quan, tiếng Việt rõ ràng, zero U+00B7).
- [ ] **Step 3:** Chạy toàn bộ cổng kiểm tra:
  - `pnpm --dir apps/desktop exec tsc --noEmit`
  - `pnpm --dir apps/desktop test`
  - `pnpm --dir apps/desktop build`
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo fmt --check`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
- [ ] **Step 4:** Commit sạch (`git status` sạch) và báo `@verifier-2 [done] Task P2-4 complete (Phase 2 ready for whole-branch audit)`.
