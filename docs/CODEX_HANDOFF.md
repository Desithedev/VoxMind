# Codex Handoff Context — CALL (Local-First Rust Live Meeting Agent)

**Workspace:** `d:\Code\AI-Audio\CALL`
**Primary Branch:** `main` (clean linear history, all Phases 1-4 + OOP/Hexagonal BE Modularization + Adversarial Review Hardening merged and verified)
**Platform:** Windows 11 x64 MSVC, PowerShell 5.1, Rust `1.99.1`, Node `v26.7.0`, pnpm `12.3.4`

---

## 1. Read First (Mandatory Context Entrypoints)

Codex reads `AGENTS.md` automatically at repo root. Always load these 4 files before making any edits:

1. Root rule: `AGENTS.md`
2. Full Vibe Coding rules & hard policies: `.agents/rules/vibe-coding-workflow.md`
3. Sổ 1 (Immutable architectural & security decisions): `docs/DECISIONS.md`
4. Sổ 2 (Live progress, module map, OOP extension recipes): `docs/WORKLOG.md`

Boundary guides (never edit across layers without explicit request):
- Pure Rust core crates: `crates/AGENTS.md` (zero Tauri/UI deps)
- Desktop Tauri backend: `apps/desktop/src-tauri/AGENTS.md`
- Desktop React/Zustand frontend: `apps/desktop/src/AGENTS.md`

---

## 2. Project Summary & Current State

CALL is a local-first Rust desktop meeting intelligence app built with **Tauri v2 + Pure Rust Core + React/TypeScript/Zustand + `tauri-specta` + SQLite WAL/FTS5 (`sqlx`) + `rmcp` (MCP SDK) + `keyring` + `sonora-aec3` + `sherpa-onnx` 2.0.3 + Cloud WebSocket STT**.

### Completed & Verified Scope (100% on `main`)
- **Audio Capture (`crates/audio-capture`):** Dual-channel WASAPI (Mic = `You`, Loopback = `Them`), lock-free SPSC ring buffers, drift-compensated clock aligner, 48 kHz -> 16 kHz resampler, `sonora-aec3` AEC/NS/AGC DSP pipeline, stereo 48 kHz WAV recorder, real-time RMS meter.
- **STT & Model Manager (`crates/stt-engine`):**
  - Local STT: Silero VAD + `sherpa-onnx` 2.0.3 (`moonshine-base-vi-int8`, `zipformer-30m-rnnt-streaming-6000h`, `whisper`), strict MIT vs opt-in non-commercial license gate, hot language switching, 30s utterance cap.
  - Cloud WS STT: Strategy Pattern via `CloudSttDialect` (`DeepgramNovaDialect`, `SpeechmaticsDialect`, `OpenAiRealtimeDialect`) + dual-channel reconnect worker + health monitor.
  - Auto-Fallback: `AutoFallbackSttProvider` with 5s outage threshold, bounded audio replay buffer, monotonic `segment_id` remapping, and synced mid-call `switch_language`.
  - Model Manager: manifest validation, resumable download progress, SHA-256 verification, cooperative cancellation, path-traversal-safe deletion.
- **MCP Host (`crates/mcp-host`):** `rmcp` stdio (direct exec, no shell) + Streamable HTTP transport, server pool with auto-restart budget, default-deny tool policies (`AutoReadOnly` / `RequireApproval` / `Disabled`), secret redaction.
- **Live Agent & Summarizer (`crates/live-agent`):**
  - Hybrid LLM client: Strategy Pattern via `LlmProtocolAdapter` (`OpenAiCompatibleAdapter` + `AnthropicNativeAdapter`), non-streaming JSON (with code-fence & `<think>` stripping + `"error": null` guard), tool calling, UTF-8-safe byte-buffered SSE streaming.
  - Live Orchestrator: deterministic metrics (talk ratio, WPM, monologue, 400ms overlap), 4-layer `LiveContextWindow` + LRU `McpContextStore`, anti-spam `McpGuardrails` (10m dedupe, 30s cooldown), MCP-grounded coaching, Ask AI with 3-step hard cap and approval pause/resume.
  - Post-Call Summarizer: 3-part `SummaryDocument` with 20-minute Map-Reduce.
- **Storage, Secrets, Webhooks & Export (`crates/storage-export`):**
  - SQLite WAL + FK + FTS5 (`MeetingRepository` split into `models`, `codec`, `rows`, `meetings`, `artifacts`, `search`, `webhooks`), sanitized FTS5 query builder, startup crash recovery (`recording` -> `recovered`).
  - `SecretStore` (`KeyringSecretStore` / `MemorySecretStore`), zero plaintext secrets on disk/DB/logs/`Debug`.
  - Transactional webhook outbox with HMAC-SHA256 signing and `[5, 30, 120, 600, 3600]`s backoff + manual retry.
  - Obsidian/Notion-compatible Markdown export with Windows filename sanitization and path-traversal protection.
- **Desktop Backend (`apps/desktop/src-tauri`):**
  - `SessionManager` Facade (`session/{mod,audio_preview,start,lifecycle,pipeline,scoping,intelligence,mcp,mcp_runtime,meetings,webhooks,settings,models}`), hardened teardown (`stop_meeting` never wedges in `Finalizing`, `start_meeting` resolves credentials before opening hardware/STT/DB), redacting `Debug` on all write-only input DTOs.
  - Typed IPC via `dto/*`, `commands/*`, `events.rs`, exported to `apps/desktop/src/bindings.ts` (`0` drift).
- **Desktop Frontend (`apps/desktop/src`):** 4 Zustand stores + 5 Views (PreCall, LiveCall + Compact mode, PostCall, History/Search, Settings for Audio/STT/Models/LLM/MCP/Webhooks).

---

## 3. Hard Rules & Verification Commands

### Non-Negotiable Constraints (`docs/DECISIONS.md`)
1. **Never edit or commit directly on `main`.** Always create a new branch (e.g. `git checkout -b feat/<topic>`) before editing.
2. **Backend file size cap:** Every `.rs` file under `crates/*/src/**` and `apps/desktop/src-tauri/src/**` MUST stay `<= 500` lines.
3. **Zero forbidden constructs in non-test Rust:** No `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `unsafe {`, or `MutexGuard` held across `.await`.
4. **Zero plaintext secrets:** Only store `secret_ref` in JSON/SQLite; redact secrets in errors and `fmt::Debug`.
5. **Zero `bindings.ts` contract drift:** If IPC DTOs/commands change, regenerate `apps/desktop/src/bindings.ts` via `cargo test -p call-agent-desktop` and update FE + tests together.
6. **Zero `U+00B7` middle dots:** Never use the middle dot character anywhere in tracked files.
7. **Zero copyleft runtime dependencies:** Maintain 0 GPL/AGPL/LGPL runtime crates.

### Mandatory Quality Gate Command (All 10 Gates Must Pass)
Always set `$env:CARGO_BUILD_JOBS = "1"` on this Windows machine to prevent parallel `rustc` processes from exceeding the Windows paging file (os error 1455):

```powershell
$env:CARGO_BUILD_JOBS = "1"
powershell -ExecutionPolicy Bypass -File scripts/quality-gates.ps1
```

Last verified baseline on `main`:
- Gate 1: `127/127` backend `.rs` files `<= 500` lines
- Gate 2: `0` `U+00B7` across all tracked files
- Gate 3: `0` forbidden panic/unsafe/unwrap/expect in `122` non-test files
- Gate 4-6: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` -> 0 warnings
- Gate 7-8: `113` Rust tests pass in both debug and `--release` (plus 1 pre-existing `#[ignore]` hardware WASAPI smoke test)
- Gate 9: `0` GPL/AGPL/LGPL runtime crates
- Gate 10: `tsc --noEmit`, `vitest` (`9/9`), `vite build` -> PASS, `0` drift in `apps/desktop/src/bindings.ts`

### Windows Build Troubleshooting Notes
- Shell is **Windows PowerShell 5.1**: use `;` instead of `&&` / `||`.
- If `rustc` ever reports `E0462` or `os error 1455` after interrupted builds, clean stale `target/debug` (`Remove-Item -Recurse -Force target/debug`) and rebuild with `$env:CARGO_BUILD_JOBS = "1"`.

---

## 4. Suggested Next Backlog for Codex

When the user specifies the next milestone, typical follow-up tasks from this clean `main` baseline include:
1. **Real Hardware & Model E2E Smoke:** Download local ONNX models via Settings UI (`silero-vad`, `moonshine-base-vi-int8`, `whisper`), run real WASAPI mic+loopback test (`cargo test -p audio-capture -- --ignored`), and verify live Vietnamese/English transcription latency.
2. **Production Desktop Installer:** Run `pnpm --dir apps/desktop tauri build` (NSIS/MSI), verify `sherpa-onnx` DLL bundling alongside the binary, and test clean install on Windows.
3. **UI/UX Polish or New Adapters:** Add new Cloud STT dialect (`crates/stt-engine/src/cloud/<provider>.rs`), new LLM protocol adapter (`crates/live-agent/src/llm/<provider>.rs`), or macOS/Linux `AudioCaptureBackend` (`crates/audio-capture/src/platform/`).
