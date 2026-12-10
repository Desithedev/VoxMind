# Kế hoạch Triển khai Phase 3: MCP Host (`rmcp`), Stateful Live Orchestrator & Desktop Live UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Xây dựng `crates/mcp-host` trên SDK Rust chính thức `rmcp`, nâng cấp `crates/live-agent` thành Stateful Live Agent Orchestrator (Metrics 0ms, `McpContextStore`, Live Coaching tổng hợp dữ liệu MCP, `Hỏi AI ngay` hỗ trợ tool-calling có tạm dừng duyệt, và Background MCP Auto-Trigger 2 tầng chống spam), đồng thời nối hoàn chỉnh vào ứng dụng desktop Tauri v2 + React/Zustand kèm chế độ cửa sổ nổi Always-on-Top.

**Architecture:** Tách 3 lớp rõ ràng: `crates/mcp-host` (chỉ phụ thuộc `core-types`, quản lý cấu hình JSON, pool tiến trình con `stdio` & remote `Streamable HTTP`, policy mặc định an toàn `RequireApproval`), `crates/live-agent` (chỉ phụ thuộc `core-types` và `mcp-host`, điều phối `MetricsEngine`, `McpContextStore` LRU, `McpGuardrails`, `LiveOrchestrator`), và `apps/desktop` (nối `SessionManager` <-> `McpServerPool` <-> `LiveOrchestrator` <-> `MeetingRepository` + phát đủ typed events cho 4 Zustand stores và UI).

**Tech Stack:** Rust (`rustc 1.99.1`, Edition 2021), `rmcp` (`3.x` với `client`, `transport-child-process`, `transport-streamable-http-client`, `transport-streamable-http-client-reqwest`, `reqwest`), `tokio`, `reqwest` (`rustls-tls`), `serde`, `serde_json`, `thiserror`, `url`, `tauri` (`2`), `tauri-specta` (`=2.0.0-rc.29`), React, TypeScript, Zustand, Vitest.

**Spec:** `docs/superpowers/specs/2026-12-09-rust-live-meeting-agent-design.md`

---

## Global Constraints

- Windows 10/11 x64 MSVC (`rustc 1.99.1`, `cargo 1.99.1`, `node v26.7.0`, `pnpm 12.3.4`).
- KHÔNG xóa, làm yếu, skip hay `#[ignore]` bất kỳ bài test nào (chỉ giữ nguyên 1 smoke test phần cứng WASAPI đã đánh dấu `#[ignore]` từ Phase 1).
- Tuân thủ `.agents/skills/rust-skills/SKILL.md` và workspace lints: `unwrap_used = "deny"`, `expect_used = "deny"` (cho phép riêng trong test qua `clippy.toml`), `await_holding_lock = "deny"`, `#![warn(missing_docs)]` sạch, mọi lỗi thư viện dùng `thiserror`.
- Tuyệt đối không lưu Bearer token của MCP server trong `mcp_servers.json` hoặc SQLite; lưu `auth_secret_ref` qua `SecretStore` và che giấu secret trong mọi chuỗi lỗi/Debug.
- Không gọi shell (`cmd /C`, `powershell -Command`) khi spawn tiến trình MCP `stdio`; truyền trực tiếp `Command::new(program).args(args)` và kiểm tra URL `http`/`https` không chứa userinfo password.
- Không giữ `std::sync::MutexGuard` qua `.await`; sử dụng bounded channels.
- Tuyệt đối không sử dụng ký tự dấu chấm giữa trong mã nguồn, tên file, SQL, UI hay log.

## Review Focus

1. **MCP Default-Deny Policy (`read_only_hint`):** Tool có `read_only_hint == None` hoặc `Some(false)` bắt buộc mặc định thành `RequireApproval` (không bao giờ tự chạy nền nếu người dùng chưa gắn `AutoReadOnly`) -> chốt bởi `test_tool_policy_defaults_unknown_and_mutating_tools_to_require_approval` (Task P3-1).
2. **An toàn tiến trình con `stdio`, URL HTTP & giới hạn khởi động lại MCP:** Spawn trực tiếp qua `Command::new(program).args(args)`, kiểm tra URL `http`/`https`, Bearer token chỉ lấy từ `SecretStore` và bị che trong lỗi, timeout 10s, giới hạn auto-restart tối đa 3 lần -> chốt bởi `test_mcp_pool_enforces_timeout_restart_cap_and_secret_redaction` (Task P3-1).
3. **Metrics Engine 0ms chính xác ở biên:** Không sinh `NaN` khi tổng thời lượng = 0, cảnh báo độc thoại tại `>= 90s` bỏ qua khoảng nghỉ `< 2s` và reset khi nghỉ `>= 2s`, chỉ đếm ngắt lời (`overlap`) khi hai kênh cùng nói liên tục `>= 400ms` -> chốt bởi `test_metrics_engine_talk_ratio_wpm_monologue_and_overlap_400ms` (Task P3-2).
4. **Chống spam MCP, ngân sách `McpContextStore` & tạm dừng duyệt trong `Ask AI` (`max_tool_steps = 3`):**
   - Dedupe theo `(tool_name, canonical_json_args)` bất kể thứ tự khóa JSON (`{"b":2,"a":1}` == `{"a":1,"b":2}`) trong 10 phút, cooldown 30s/tool -> `test_background_mcp_dedupes_reordered_json_and_enforces_cooldown` (Task P3-2).
   - `McpContextStore` giới hạn mỗi mục (~1,200 ký tự) và tổng ngân sách (~6,000 ký tự) bằng LRU eviction, nạp trực tiếp vào Live Coaching kèm `source_mcp_invocation_ids` -> `test_mcp_context_store_evicts_lru_within_budget_and_grounds_coaching` (Task P3-2).
   - `Ask AI` tạm dừng ở `AwaitingToolApproval` khi gặp tool `RequireApproval`, nối lại mượt cho cả Approve lẫn Reject, và chặn cứng tối đa `max_tool_steps = 3` bước -> `test_ask_ai_suspends_for_approval_resumes_on_approve_and_reject_and_caps_3_steps` (Task P3-2).
5. **Tích hợp Tauri v2 + SQLite + Frontend `bindings.ts`:** `SessionManager` lưu `live_insights` (`source_mcp_invocation_ids_json`) & `mcp_invocations` (`origin`, `parent_ask_id`), phát `MetricsEvent`, `CoachingCardEvent`, `McpProposalEvent`, `McpResultEvent`, `AskAiTurnStateEvent`; `tauri-specta` xuất `apps/desktop/src/bindings.ts` khớp 100% `tsc --noEmit`, `vitest`, `vite build` -> chốt trong `apps/desktop/src-tauri/tests/session_and_bindings.rs` và `apps/desktop/src/__tests__/` (Task P3-3).

---

## File Structure

| Đường dẫn File | Trách nhiệm đơn nhất |
| :--- | :--- |
| `crates/mcp-host/Cargo.toml` | Manifest crate MCP host (`rmcp`, `tokio`, `serde`, `serde_json`, `thiserror`, `url`, `core-types`) |
| `crates/mcp-host/src/lib.rs` | Export công khai module `mcp-host` |
| `crates/mcp-host/src/error.rs` | `McpError` (`thiserror`) kèm `redact_secret` |
| `crates/mcp-host/src/config.rs` | `McpServerConfig`, `McpTransportConfig`, `ToolPolicy`, đọc/ghi `mcp_servers.json` |
| `crates/mcp-host/src/policy.rs` | `resolve_tool_policy` mặc định `RequireApproval` cho tool chưa rõ hoặc có ghi dữ liệu |
| `crates/mcp-host/src/client.rs` | `McpToolDescriptor`, `McpToolCallResult`, trait `McpTransportClient` và `RmcpClientAdapter` |
| `crates/mcp-host/src/pool.rs` | `McpServerPool` quản lý kết nối nóng, timeout 10s, auto-restart tối đa 3 lần |
| `crates/mcp-host/tests/mcp_host.rs` | Integration tests cho policy, config, timeout, restart cap, redaction và `rmcp` adapter |
| `crates/live-agent/Cargo.toml` | Bổ sung `mcp-host = { path = "../mcp-host" }` |
| `crates/live-agent/src/llm.rs` | Mở rộng `ToolDefinition`, `ToolCallRequest`, `LlmToolResponse`, `complete_with_tools` (OpenAI + Anthropic) |
| `crates/live-agent/src/metrics.rs` | `MetricsConfig`, `MetricsEngine` (talk ratio, WPM 60s, monologue 90s, overlap >= 400ms) |
| `crates/live-agent/src/context.rs` | `McpContextStore` (LRU budget ~6,000 chars) và `LiveContextWindow` (brief + rolling summary + 3m window) |
| `crates/live-agent/src/guardrails.rs` | `canonicalize_json` và `McpGuardrails` (dedupe 10m + cooldown 30s/tool) |
| `crates/live-agent/src/orchestrator.rs` | `LiveOrchestrator` điều phối Coaching, Background MCP Router, `Ask AI` (approval pause/resume, cap 3 steps), Pre-Call MCP |
| `crates/live-agent/tests/orchestrator.rs` | Integration tests Review Focus #3 và #4 trên local mock OpenAI/Anthropic + mock `McpTransportClient` |
| `apps/desktop/src-tauri/Cargo.toml` | Bổ sung `mcp-host` |
| `apps/desktop/src-tauri/src/{dto,events,session,commands,lib}.rs` | Nối `McpServerPool`, `MetricsEngine`, `LiveOrchestrator`, `set_compact_mode`, MCP commands vào `SessionManager` và `bindings.ts` |
| `apps/desktop/src-tauri/tests/session_and_bindings.rs` | Bổ sung test tích hợp Live Metrics, Coaching provenance, Ask AI approval, MCP server CRUD |
| `apps/desktop/src/bindings.ts` | Tự động cập nhật từ `tauri-specta` |
| `apps/desktop/src/stores/{sessionStore,intelligenceStore,settingsStore}.ts` | Lắng nghe đủ typed events, hành động MCP approval/reject, Pre-Call MCP, Compact mode |
| `apps/desktop/src/views/{PreCallView,LiveCallView,SettingsView}.tsx` | UI Metrics 0ms, Coaching kèm badge nguồn MCP, đề xuất MCP 1 chạm, Ask AI chờ duyệt, Compact Always-on-Top, MCP Servers settings |
| `apps/desktop/src/__tests__/*.test.ts*` | Vitest cho toàn bộ store và UI flow mới |

---

### Task P3-1: `crates/mcp-host` — Official `rmcp` Client Pool & Tool Safety Policy

**Files:**
- Modify: `Cargo.toml` (thêm `"crates/mcp-host"` vào `workspace.members`)
- Create: `crates/mcp-host/Cargo.toml`, `src/{lib.rs,error.rs,config.rs,policy.rs,client.rs,pool.rs}`, `tests/mcp_host.rs`

**Interfaces:**
- Consumes: `core_types` (`McpInvocationOrigin`, `McpInvocationStatus`).
- Produces:
  - `McpError` (`InvalidConfig`, `InvalidUrl`, `SecretMissing`, `ConnectionFailed`, `ToolNotFound`, `ToolDisabled`, `Timeout`, `Protocol`, `RestartLimitExceeded`)
  - `ToolPolicy { AutoReadOnly, RequireApproval, Disabled }`
  - `McpTransportConfig { Stdio { command, args, env }, StreamableHttp { url, auth_secret_ref } }`
  - `McpServerConfig { id, name, enabled, default_tool_policy, tool_policies: BTreeMap<String, ToolPolicy>, transport }`
  - `McpConfigFile` (`load`, `save`, `validate`)
  - `resolve_tool_policy(read_only_hint: Option<bool>, server_default: Option<ToolPolicy>, tool_override: Option<ToolPolicy>) -> ToolPolicy`
  - `McpToolDescriptor { server_id, tool_name, description, input_schema_json, read_only_hint, effective_policy }`
  - `McpToolCallResult { summary_text, raw_json, is_error, duration_ms }`
  - `McpTransportClient` trait + `RmcpClientAdapter` (dùng `rmcp::transport::TokioChildProcess` và `rmcp::transport::StreamableHttpClientTransport`)
  - `McpServerPool` (`connect_server`, `disconnect_server`, `list_tools`, `call_tool`, `healthcheck`, `server_status`)

- [ ] **Step 1:** Commit kế hoạch Phase 3 (`docs: add Phase 3 implementation plan`), thêm `"crates/mcp-host"` vào `Cargo.toml`, tạo `crates/mcp-host/Cargo.toml` dùng `rmcp` phiên bản 3.x mới nhất trên crates.io (`client`, `transport-child-process`, `transport-streamable-http-client`, `transport-streamable-http-client-reqwest`, `reqwest`).
- [ ] **Step 2:** Viết integration tests trước tại `crates/mcp-host/tests/mcp_host.rs` gồm `test_tool_policy_defaults_unknown_and_mutating_tools_to_require_approval`, `test_mcp_pool_enforces_timeout_restart_cap_and_secret_redaction`, test config JSON validation (từ chối URL không hợp lệ, lệnh rỗng, kiểm tra không lưu token thật). Chạy `cargo test -p mcp-host` xác nhận FAIL.
- [ ] **Step 3:** Triển khai `error.rs`, `config.rs`, `policy.rs`, `client.rs` (bọc `rmcp` `TokioChildProcess` KHÔNG qua shell và `StreamableHttpClientTransport` hỗ trợ Bearer token), `pool.rs` (timeout 10s, auto-restart tối đa 3 lần), `lib.rs`.
- [ ] **Step 4:** Chạy `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] **Step 5:** Commit sạch và post `@verifier-3 [done] Task P3-1 complete`.

---

### Task P3-2: `crates/live-agent` — Stateful Live Agent Orchestrator

**Files:**
- Modify: `crates/live-agent/Cargo.toml` (thêm `mcp-host = { path = "../mcp-host" }`)
- Modify: `crates/live-agent/src/{lib.rs,llm.rs}`
- Create: `crates/live-agent/src/{metrics.rs,context.rs,guardrails.rs,orchestrator.rs}`, `crates/live-agent/tests/orchestrator.rs`

**Interfaces:**
- Consumes: `core_types`, `mcp_host::{McpServerPool, McpToolDescriptor, ToolPolicy}`.
- Produces:
  - `ToolDefinition`, `ToolCallRequest`, `LlmToolResponse`, `HybridLlmClient::complete_with_tools`
  - `MetricsConfig`, `MetricsEngine` (`record_vad_frame`, `record_transcript`, `snapshot`, `reset`)
  - `McpContextStore`, `LiveContextWindow` (`push_final_segment`, `add_mcp_result`, `active_mcp_ids`, `format_prompt_context`)
  - `canonicalize_json`, `McpGuardrails` (`check_and_record`, `record_manual_override`)
  - `LiveOrchestratorConfig`, `LiveAgentEvent { CoachingCard(CoachingCard), McpProposal(McpToolProposal), McpResult(McpInvocationRecord), AskAiState(AskAiTurnState) }`
  - `LiveOrchestrator` (`ingest_final_transcript`, `ask_ai`, `resolve_proposal`, `run_pre_call_mcp_tool`, `metrics_snapshot`)

- [ ] **Step 1:** Viết integration tests tại `crates/live-agent/tests/orchestrator.rs` (sử dụng local TCP mock OpenAI/Anthropic + mock `McpTransportClient`):
  - `test_metrics_engine_talk_ratio_wpm_monologue_and_overlap_400ms`
  - `test_background_mcp_dedupes_reordered_json_and_enforces_cooldown`
  - `test_mcp_context_store_evicts_lru_within_budget_and_grounds_coaching`
  - `test_ask_ai_suspends_for_approval_resumes_on_approve_and_reject_and_caps_3_steps`
  - Chạy `cargo test -p live-agent` xác nhận FAIL.
- [ ] **Step 2:** Triển khai mở rộng `llm.rs` (OpenAI + Anthropic tool calling) và các module `metrics.rs`, `context.rs`, `guardrails.rs`, `orchestrator.rs`, `lib.rs`.
- [ ] **Step 3:** Chạy `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] **Step 4:** Commit sạch và post `@verifier-3 [done] Task P3-2 complete`.

---

### Task P3-3: `apps/desktop` — Tích hợp Live Intelligence, MCP Host, `Ask AI` & Compact Always-on-Top UI

**Files:**
- Modify: `apps/desktop/src-tauri/Cargo.toml`
- Modify: `apps/desktop/src-tauri/src/{dto.rs,events.rs,session.rs,commands.rs,lib.rs}`
- Modify: `apps/desktop/src-tauri/tests/session_and_bindings.rs`
- Regenerate: `apps/desktop/src/bindings.ts`
- Modify: `apps/desktop/src/stores/{sessionStore.ts,intelligenceStore.ts,settingsStore.ts}`
- Modify: `apps/desktop/src/views/{PreCallView.tsx,LiveCallView.tsx,SettingsView.tsx}` and `apps/desktop/src/App.tsx`
- Modify/Add: `apps/desktop/src/__tests__/*.test.ts*`

- [ ] **Step 1:** Viết thêm tests trong `apps/desktop/src-tauri/tests/session_and_bindings.rs` (tích hợp `MetricsEngine`, `LiveOrchestrator` + `McpServerPool` mock, `approve_mcp_tool` / `reject_mcp_tool` nối lại `Ask AI`, lưu `live_insights.source_mcp_invocation_ids_json` và `mcp_invocations.origin`/`parent_ask_id`, MCP server CRUD không lộ token) -> FAIL.
- [ ] **Step 2:** Nối `McpServerPool`, `MetricsEngine`, `LiveOrchestrator` vào `SessionManager`, hiện thực đầy đủ `ask_ai_now`, `approve_mcp_tool`, `reject_mcp_tool`, `set_compact_mode` (thay đổi kích thước + `set_always_on_top`), và các lệnh MCP CRUD/policy/pre-call; cập nhật `apps/desktop/src/bindings.ts` qua `tauri-specta`.
- [ ] **Step 3:** Cập nhật Zustand stores + 3 views (`PreCallView`, `LiveCallView` gồm Metrics bar, Coaching kèm badge nguồn MCP, đề xuất MCP 1 chạm, `Ask AI` chờ duyệt, Compact toggle, và `SettingsView` MCP Servers + tool policy) + mở rộng `vitest` tests cho mọi luồng mới.
- [ ] **Step 4:** Chạy toàn bộ cổng kiểm tra:
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo fmt --check`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  - `pnpm --dir apps/desktop exec tsc --noEmit`
  - `pnpm --dir apps/desktop test`
  - `pnpm --dir apps/desktop build`
- [ ] **Step 5:** Commit sạch và post `@verifier-3 [done] Task P3-3 complete (Phase 3 ready for whole-branch audit)`.
