# Final Security, Logic, License & Release Benchmark Audit Report

**Date:** 2026-12-10  
**Scope:** Full 8-crate Rust workspace + Tauri v2 / React 19 / TypeScript desktop frontend (`Phases 1-4`)  
**Baseline Audited:** `ff79895` (`feat(desktop): integrate Cloud WS STT, 5s auto-fallback, and ModelManager UI`)  
**Platform:** Windows 10/11 x64 MSVC (`rustc 1.99.1`, `node v26.7.0`, `pnpm 12.3.4`, `sherpa-onnx 2.0.3`, `onnxruntime 1.28.2`)  
**Verdict:** **PASS** -- All security, license, concurrency, and performance invariants verified; 3 real findings remediated via TDD; all 8 mandatory verification gates green (111 Rust tests + 9 Vitest tests = 120 passed, 0 failed, 1 pre-existing hardware WASAPI smoke test ignored).

---

## 1. Audit Findings & TDD Remediation

### Finding 1 (Concurrency / High): Cloud-to-Local Switchover Stall Under Full Transcript Channel (`verifier-4` Note (b))
- **Location:** [fallback.rs](../../../crates/stt-engine/src/fallback.rs)
- **Root Cause:** `forward_cloud_events` held `forward_guard` (`tokio::sync::Mutex`) across `outer_tx.send(ev).await`, while `perform_atomic_switchover` acquired `route.write().await` before awaiting `forward_guard.lock().await`. When `outer_rx` (capacity 256) was saturated at failover time, `perform_atomic_switchover` stalled holding `route.write()`, blocking all concurrent `push_audio`, `switch_language`, and `stop` calls (deadlock risk if the caller called `stop` or `push_audio` before draining `outer_rx`).
- **TDD Regression Test:** `test_auto_fallback_switchover_does_not_stall_when_transcript_channel_full` in [cloud_fallback_and_model_manager.rs](../../../crates/stt-engine/tests/cloud_fallback_and_model_manager.rs) saturates all 256 slots of `outer_rx` plus a pending forwarder send, severs Cloud WS, and verifies both Local switchover and `push_audio` complete without draining `outer_rx` first while preserving strictly monotonic `segment_id`s. Confirmed failing (2s timeout stall) before the fix.
- **Fix:** Replaced `tokio::sync::Mutex<ForwardGuard>` with a synchronous `std::sync::Mutex<ForwardGuard>` (never held across `.await`) paired with a `watch::channel(false)` switchover signal (`wait_until_switched`). `forward_cloud_events` now reserves channel capacity via `tokio::select!` (`wait_until_switched` vs `outer_tx.reserve()`) without holding any lock, then synchronously locks `forward_guard`, checks `switched_to_local`, updates `next_safe_local_base`, and commits via non-blocking `permit.send(ev)`.

### Finding 2 (Local Model Compatibility / Medium): `moonshine-base-vi` `.ort` Extension Mismatch & Upstream Manifest Audit (`verifier-4` Note (a))
- **Location:** [manifest.rs](../../../crates/stt-engine/src/manifest.rs), [backend.rs](../../../crates/stt-engine/src/backend.rs)
- **Root Cause (Verified via Live Hugging Face API):**
  1. `moonshine-base-vi` (`csukuangfj2/sherpa-onnx-moonshine-base-vi-quantized-2026-02-27`) ships ONNX Runtime flatbuffer `.ort` models (`encoder_model.ort`, `decoder_model_merged.ort`, `tokens.txt`). Previously, `manifest.rs` saved them as `encoder_model.onnx` / `decoder_model_merged.onnx`, breaking ONNX Runtime's extension-based `LoadOrtModelWithLoader` dispatch, and `SherpaMoonshineV2Backend::from_model_dir` only probed `.onnx`.
  2. Verified upstream file listings for `silero-vad`, `whisper-small-en`, `whisper-large-v3-turbo-int8` (`turbo-encoder.int8.onnx` is 674.7 MB standalone without `.weights`), and `zipformer-30m-rnnt-streaming-6000h`: all 4 match `sherpa-onnx` upstream layouts exactly.
  3. Verified upstream architecture note for `moonshine-streaming-tiny-vi` (`moonshine-ai/moonshine-streaming-tiny-vi`, MIT): no official `csukuangfj/sherpa-onnx` 2-graph export exists yet on Hugging Face; the community mirror `Masterx/moonshine-streaming-tiny-vi-ONNX` exports a 5-graph incremental streaming pipeline (`frontend.onnx`, `encoder_int8.onnx`, `adapter_int8.onnx`, `cross_kv_int8.onnx`, `decoder_kv_int8.onnx` + Hugging Face `tokenizer.json`) rather than 2-graph `OfflineMoonshineModelConfig` (`encoder_model.onnx` + `decoder_model_merged.onnx` + `tokens.txt`). This upstream architectural status is now documented directly in [manifest.rs](../../../crates/stt-engine/src/manifest.rs); for turnkey out-of-the-box local Vietnamese inference today, users can use MIT `whisper-large-v3-turbo-int8` (bilingual/Pass-2), opt-in `moonshine-base-vi` / `zipformer-30m-rnnt-streaming-6000h`, or Cloud WS STT.
- **TDD Regression Tests:** `manifest::tests::moonshine_base_vi_preserves_upstream_ort_extensions` in [manifest.rs](../../../crates/stt-engine/src/manifest.rs) and `backend::tests::moonshine_from_model_dir_accepts_both_onnx_and_ort_layouts` in [backend.rs](../../../crates/stt-engine/src/backend.rs). Confirmed failing before the fix; after the fix, ONNX Runtime visibly dispatches `.ort` artifacts to `InferenceSession::LoadOrtModelWithLoader`.
- **Fix:** Updated `moonshine-base-vi` in [manifest.rs](../../../crates/stt-engine/src/manifest.rs) to preserve `encoder_model.ort` and `decoder_model_merged.ort`, and updated `SherpaMoonshineV2Backend::from_model_dir` in [backend.rs](../../../crates/stt-engine/src/backend.rs) via `resolve_moonshine_artifact` to support both `.onnx` and `.ort` files cleanly.

### Finding 3 (Security / Medium): Webhook URL Username-Only Userinfo Bypass & Pre-Validation Keyring Mutation
- **Location:** [webhook.rs](../../../crates/storage-export/src/webhook.rs), [session.rs](../../../apps/desktop/src-tauri/src/session.rs)
- **Root Cause:**
  1. `validate_webhook_url` checked `parsed.password().is_some()` but omitted `!parsed.username().is_empty()`, permitting URLs with username-only embedded tokens (e.g. `https://secret_api_token@hooks.example.com/meeting`), unlike `live-agent`, `mcp-host`, and `stt-engine`.
  2. `SessionManager::upsert_webhook_endpoint` mutated `SecretStore` with `input.secret` before `repo.upsert_webhook_endpoint` validated `input.url`, leaving stale/orphaned secrets in the OS keyring if URL validation failed.
- **TDD Regression Tests:** `webhook::tests::validate_webhook_url_rejects_username_only_and_password_userinfo` in [webhook.rs](../../../crates/storage-export/src/webhook.rs) and `test_upsert_webhook_rejects_userinfo_url_without_mutating_secret_store` in [session_and_bindings.rs](../../../apps/desktop/src-tauri/tests/session_and_bindings.rs). Confirmed failing before the fix.
- **Fix:** Enforced `!parsed.username().is_empty() || parsed.password().is_some()` in `validate_webhook_url` and added upfront `storage_export::validate_webhook_url(&input.url)?;` before touching `self.secrets` in `SessionManager::upsert_webhook_endpoint`.

---

## 2. Workspace Security & Code Hygiene Audit

| Check | Scope | Result | Evidence |
| :--- | :--- | :--- | :--- |
| Forbidden Rust patterns (`.unwrap()`, `.expect()`, `panic!`, `todo!`, `unimplemented!`, `unsafe`) | 59 non-test `.rs` files across `crates/*`, `tools/phase1-cli/src`, `apps/desktop/src-tauri/src` | **PASS (0 violations)** | Only text match was error message literal `"unsafe export filename"` in [markdown.rs](../../../crates/storage-export/src/markdown.rs) |
| `std::sync::MutexGuard` across `.await` | All 8 workspace crates | **PASS (0 violations)** | Workspace lint `clippy::await_holding_lock = "deny"` + explicit sync-scope drops verified |
| Secret storage & redaction (LLM, Cloud STT, MCP Bearer, Webhook HMAC) | `live-agent`, `stt-engine`, `mcp-host`, `storage-export`, `apps/desktop` | **PASS** | All credentials persisted exclusively via `KeyringSecretStore`; DTOs expose only `has_api_key` / `has_cloud_stt_api_key` / `has_auth_token` / `has_secret`; custom `Debug` & `redact_secret` scrub exact, trimmed, JSON-escaped, `Bearer`, `Token`, `api_key=`, `token=` values; frontend never uses `localStorage`/`sessionStorage` for secrets |
| Strict URL validation | `llm.rs`, `config.rs`, `webhook.rs`, `cloud.rs`, `model_manager.rs` | **PASS** | `http`/`https` without userinfo for LLM, MCP HTTP, Webhooks; `wss://` or loopback `ws://` without userinfo for Cloud STT; `https://` or loopback `http://` with redirect re-validation for `ModelManager` |
| Path traversal, symlinks, Windows ADS & reserved device names | [manifest.rs](../../../crates/stt-engine/src/manifest.rs), [model_manager.rs](../../../crates/stt-engine/src/model_manager.rs), [markdown.rs](../../../crates/storage-export/src/markdown.rs) | **PASS** | Rejects `..`, separators, drive prefixes, `:`, NUL, symlinks, canonical escape outside root, and Windows `CON`/`PRN`/`AUX`/`NUL`/`COM1-9`/`LPT1-9` |
| MCP safety & runtime guardrails | [policy.rs](../../../crates/mcp-host/src/policy.rs), [client.rs](../../../crates/mcp-host/src/client.rs), [pool.rs](../../../crates/mcp-host/src/pool.rs), [orchestrator.rs](../../../crates/live-agent/src/orchestrator.rs) | **PASS** | Default-deny `ToolPolicy::RequireApproval` for unknown/mutating tools; shell-free `tokio::process::Command::new(program).args(args)` with `CREATE_NO_WINDOW`; 10s `DEFAULT_CALL_TIMEOUT`; `DEFAULT_MAX_RESTARTS = 3`; `HARD_MAX_ASK_AI_TOOL_STEPS = 3` |
| Non-commercial license gates | [model_manager.rs](../../../crates/stt-engine/src/model_manager.rs), [local.rs](../../../crates/stt-engine/src/local.rs) | **PASS** | Checked before network/disk in `ModelManager::download_model` and before FFI/file access in `LocalSttProvider::from_config` / `start` / `switch_language` / `switch_vi_pipeline` |
| Zero `U+00B7` middle dots | All tracked files (`git ls-files`) | **PASS (0 hits)** | Verified UTF-8 byte scan across entire repository |
| Zero test bypass policy | All 8 workspace crates + Vitest | **PASS** | 0 deleted/weakened tests; only pre-existing `test_windows_wasapi_lists_devices_smoke` is `#[ignore]` |

---

## 3. Runtime Dependency License Audit

Verified via `cargo tree -e normal --format "{p} ({l})"` and `cargo metadata --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc`:

- **Total resolved Windows x64 runtime crates:** `428`
- **Copyleft (`GPL` / `AGPL` / `LGPL`) crates:** **`0`**
- **Crates missing SPDX license metadata:** **`0`**
- **Primary license breakdown:** `MIT OR Apache-2.0` (218), `MIT` (77), `Apache-2.0 OR MIT` (40), `Unicode-3.0` (18), `Unlicense OR MIT` (12), `BSD-3-Clause` (10), `Apache-2.0` (7), `MIT/Apache-2.0` (6), `MPL-2.0` (5, weak file-level permissive for distribution), plus `Zlib`, `ISC`, `BSD-2-Clause`, `CDLA-Permissive-2.0`, `0BSD`, `CC0-1.0`, `BSL-1.0`.

---

## 4. Real `--release` Benchmarks (All 4 Subsystems + Real Silero VAD)

**Reproducible Command:**
```powershell
cargo run --release -p phase1-cli -- benchmark --full --dsp-seconds 60 --replay-seconds 30 --metrics-frames 10000 --corpus-meetings 50 --silero-vad-model "<path-to-silero_vad.onnx>"
```

| Subsystem | Benchmark Workload | Measured `--release` Result | Spec / Target Check |
| :--- | :--- | :--- | :--- |
| **`audio-capture` DSP** | 60s stereo 48 kHz -> `sonora` AEC3 + NS + AGC2 -> `rubato` 16 kHz (6,000 frames) | **536 ms** (`536,581 us`), **RTF 0.008943** (**111.8x realtime**, 5.37M samples/s/ch), **27.88 dB** full attenuation (**31.29 dB** isolated AEC3) | Far below 1.0 RTF budget; strong AEC3 bleed suppression |
| **`audio-capture` + `stt-engine` Replay** | 30s stereo 48 kHz WAV replay through DSP + `LocalSttProvider` (3,000 frames, 60 events) | **233 ms**, **RTF 0.007767**, push median/p95 **400 ns / 1,600 ns**, utterance dispatch median/p95 **56 us / 134 us** | Sub-millisecond orchestration overhead |
| **`stt-engine` `sherpa-onnx` + Real Silero VAD** | 60s 16 kHz audio through real `silero_vad.onnx` (`sherpa-onnx 2.0.3`, `onnxruntime 1.28.2`) | **277 ms** (`277,024 us`), **RTF 0.004617** (**216.6x realtime**), 26 segments detected | Negligible real-time CPU footprint (<0.5% single core) |
| **`live-agent` `MetricsEngine`** | 10,000 10 ms dual-channel VAD frames + 200 transcript ticks | **0.696 ms** (`696 us`), **0.0696 us/frame** (**14.37M frames/s**), 20 overlaps detected | Zero-latency deterministic metrics |
| **`stt-engine` Cloud WS & Auto-Fallback** | 60s `f32_to_pcm16_le` (960k samples) + 100 dual-channel loopback WS frames + failover switchover | PCM16: **2.27 ms** (**26,431.7x realtime**); WS RTT median/p95: **62 us / 107 us**; `DegradedExceeded` -> Local active switchover: **0.199 ms** (`198 us`), `fallback_replay_monotonic = true` | Seamless sub-millisecond failover switchover |
| **`storage-export` SQLite WAL + FTS5** | 50 meetings, 1,000 transcript segments, 50 summaries; 100 FTS5 queries (on-disk WAL) | Median **0.747 ms** (`747 us`), p95 **2.182 ms** (`2,182 us`), max **3.348 ms** (`3,348 us`) | **PASS** (well under `< 20 ms` target per spec Section 5.3.6) |

---

## 5. Mandatory Verification Gates & Full Test Matrix

All 8 mandatory verification gates executed cleanly with exit code `0`:

| # | Gate Command | Result | Details |
| :--- | :--- | :--- | :--- |
| 1 | `cargo fmt --check` | **PASS** | 0 formatting diffs |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **PASS** | 0 warnings across all 8 crates and all test/bin targets |
| 3 | `$env:RUSTDOCFLAGS="-D warnings"; cargo doc --workspace --no-deps` | **PASS** | 0 missing docs or broken intra-doc links |
| 4 | `cargo test --workspace` | **PASS** | 111 passed (109 unit/integration + 2 doc-tests), 0 failed, 1 pre-existing ignored |
| 5 | `cargo test --workspace --release` | **PASS** | 111 passed (109 unit/integration + 2 doc-tests), 0 failed, 1 pre-existing ignored |
| 6 | `pnpm --dir apps/desktop exec tsc --noEmit` | **PASS** | 0 TypeScript errors |
| 7 | `pnpm --dir apps/desktop test` | **PASS** | 2 Vitest files, 9 tests passed (`stores.test.ts` 6 + `App.test.tsx` 3) |
| 8 | `pnpm --dir apps/desktop build` | **PASS** | Vite production bundle built in 265 ms (`312.78 kB` JS / `89.37 kB` gzip) |

### Per-Crate Automated Test Breakdown

| Crate / Package | Unit | Integration | Doc-Tests | Ignored | Total Passed |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `crates/audio-capture` | 4 | 12 | 0 | 1 (WASAPI smoke) | 16 |
| `crates/core-types` | 2 | 3 | 0 | 0 | 5 |
| `crates/stt-engine` | 9 | 15 | 0 | 0 | 24 |
| `crates/storage-export` | 1 | 8 | 0 | 0 | 9 |
| `crates/mcp-host` | 3 | 8 | 2 | 0 | 13 |
| `crates/live-agent` | 12 | 11 | 0 | 0 | 23 |
| `tools/phase1-cli` | 7 | 6 | 0 | 0 | 13 |
| `apps/desktop/src-tauri` | 0 | 8 | 0 | 0 | 8 |
| `apps/desktop` (Vitest) | 6 | 3 | 0 | 0 | 9 |
| **Total** | **44** | **74** | **2** | **1** | **120** |
