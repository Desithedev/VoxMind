# Phase 4 Implementation Plan: Cloud WebSocket STT, 5s Auto-Fallback, Model Manager & Final Audit

**Date:** 2026-12-10
**Baseline Commit:** `7dfd3bf` (Phases 1, 2, and 3 verified cleanly on HEAD)
**Architecture Spec:** `docs/superpowers/specs/2026-12-09-rust-live-meeting-agent-design.md` (Section 5, Phase 4)
**Target Platform:** Windows 10/11 x64 MSVC (`rustc 1.99.1`, `node v26.7.0`, `pnpm 12.3.4`)

---

## Global Invariants & Constraints

1. **Zero Test Bypass Policy:** NEVER delete, weaken, skip, or add `#[ignore]` to any test. Only the single pre-existing hardware WASAPI smoke test `test_windows_wasapi_lists_devices_smoke` in `crates/audio-capture` may be `#[ignore]`.
2. **Rust Safety & Clippy Discipline (`leonardomso/rust-skills`):**
   - Zero `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or `unsafe` in non-test Rust code.
   - `#![warn(missing_docs)]` remains clean (`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`).
   - Zero `std::sync::MutexGuard` held across `.await` points (`clippy::await_holding_lock = "deny"`).
   - Bounded async channels (`tokio::sync::mpsc::channel`) everywhere with explicit backpressure/drop policies.
3. **Secret Hygiene:**
   - Cloud STT API keys, LLM API keys, MCP Bearer tokens, and Webhook HMAC secrets are stored exclusively in `SecretStore` (OS Windows Credential Manager via `keyring`) and NEVER serialized into SQLite, JSON config files, IPC DTOs, frontend state, logs, `Debug` output, or error strings.
4. **Formatting Rule:** Zero middle-dot characters (`U+00B7`) anywhere in source files, UI copy, docs, or reports.
5. **Sequential Single-Author Execution:** Only one author worker edits the workspace at a time on `workspace: "inherit"`, gated by an independent read-only verifier (`verifier-4`).

---

## Mandatory Verification Gates (Per Task & Whole Branch)

Every Rust/Desktop task must pass ALL 7 debug gates on a clean git working tree before approval:
1. `cargo test --workspace` (0 failed; only pre-existing 1 ignored hardware WASAPI smoke test)
2. `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings)
3. `cargo fmt --check` (0 formatting diffs)
4. `$env:RUSTDOCFLAGS="-D warnings"; cargo doc --workspace --no-deps` (0 doc warnings)
5. `pnpm --dir apps/desktop exec tsc --noEmit` (exit 0)
6. `pnpm --dir apps/desktop test` (all Vitest suites pass)
7. `pnpm --dir apps/desktop build` (exit 0)

In addition, **Task P4-4 (Final Audit & Benchmark)** requires:
8. `cargo test --workspace --release` (0 failed; only pre-existing 1 ignored)
9. `cargo tree -e normal --format "{p} ({l})"` (zero copyleft GPL/AGPL/LGPL runtime dependencies)
10. Real `--release` benchmark execution and saved report at `docs/superpowers/reports/2026-12-10-final-security-logic-benchmark.md`.

---

## Task P4-1 (`stt-cloud-dev`): `crates/stt-engine` Cloud WS STT, 5s Auto-Fallback & Reusable `ModelManager`

**Owned files:** `Cargo.lock`, `crates/stt-engine/{Cargo.toml,src/{lib,error,manifest,cloud,fallback,model_manager}.rs}` (and unit/integration tests inside `crates/stt-engine`). Do NOT edit other crates.

### 1. Dependencies (`crates/stt-engine/Cargo.toml`)
- Add:
  - `base64 = "0.22"`
  - `futures-util = "0.3"`
  - `http = "1"`
  - `reqwest = { version = "0.12", default-features = false, features = ["stream", "rustls-tls"] }`
  - `rustls = { version = "0.23", default-features = false, features = ["ring", "std"] }` (explicit `ring` CryptoProvider connector for `wss://` because workspace `Cargo.lock` contains both `ring` and `aws-lc-rs`)
  - `serde = { version = "1", features = ["derive"] }`
  - `serde_json = "1"`
  - `tokio-tungstenite = { version = "0.30", features = ["rustls-tls-webpki-roots"] }`
  - `url = "2"`
  - `webpki-roots = "1"` (or match `tokio-rustls`/`rustls` root certs cleanly)
- Extend `tokio` features to `["fs", "net", "rt", "sync", "time"]`, and `dev-dependencies` `tokio` to `["macros", "rt-multi-thread", "net", "io-util"]`.
- **Windows / `rustls` TLS note:** Build an explicit `tokio_tungstenite::Connector::Rustls` using `rustls::crypto::ring::default_provider()` (or install once safely with `.ok()`) + `webpki_roots::TLS_SERVER_ROOTS` for `wss://`, while connecting plain TCP/WebSocket directly for validated `ws://` loopback test servers.

### 2. Error Extensions & Redaction (`crates/stt-engine/src/error.rs`)
- Keep all existing `SttError` variants intact.
- Add variants:
  - `InvalidCloudConfig(String)`
  - `CloudConnectionFailed(String)`
  - `CloudDisconnected(String)`
  - `DownloadFailed(String)`
  - `DownloadCancelled { model_id: String }`
- Add public `redact_secret(text: &str, secret: &str) -> String` redacting the exact non-empty `secret` as well as `Bearer <tok>`, `Token <tok>`, `api_key=<tok>`, and `token=<tok>`.

### 3. Manifest URL Fixes & Requirements Helper (`crates/stt-engine/src/manifest.rs`)
- Add `pub download_url: String` to `ModelFileSpec`.
- Fix `silero-vad` URL specifically to `https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx`.
- Set real Hugging Face `/resolve/main/...` `download_url` values for the 5 ONNX ASR manifest entries (`moonshine-streaming-tiny-vi`, `whisper-small-en`, `whisper-large-v3-turbo-int8`, `zipformer-30m-rnnt-streaming-6000h`, `moonshine-base-vi`).
- Add `pub fn required_model_ids_for_config(language: LanguageMode, vi_pipeline: VietnameseLocalPipeline) -> Vec<&'static str>` returning the exact model IDs required for each `(language, vi_pipeline)` combination so Pre-Call readiness checks and Settings stay synchronized.

### 4. Cloud WebSocket STT (`crates/stt-engine/src/cloud.rs`)
- `pub fn f32_to_pcm16_le(samples: &[f32]) -> Vec<u8>`: clamps finite values to `[-1.0, 1.0]` and maps `NaN` / `Inf` to `0i16` before writing little-endian `i16` bytes.
- `pub fn validate_cloud_ws_url(raw: &str) -> Result<Url, SttError>`: accepts `wss://` (any host, forbidding embedded username/password) OR `ws://` strictly on loopback hosts (`127.0.0.1`, `localhost`, `[::1]`). Rejects remote plaintext `ws://`, non-WS schemes, and embedded userinfo credentials.
- `CloudSttConfig` (custom `Debug` impl redacting `api_key`):
  - `provider: CloudSttProviderKind`
  - `api_key: String`
  - `endpoint_override: Option<String>`
  - `model: Option<String>`
  - `connect_timeout: Duration` (default `5s`)
  - `reconnect_backoff_initial: Duration` (default `250ms`)
  - `reconnect_backoff_max: Duration` (default `2s`)
  - `fallback_disconnect_threshold: Duration` (default `5s`)
- `CloudConnectionHealth`: `Connected`, `Reconnecting { last_error: String }`, `DegradedExceeded { elapsed_ms: u64, last_error: String }`.
- `CloudWsSttProvider` implementing `TranscriptionProvider`:
  - Opens **2 independent WebSocket streams** (`You` and `Them`) backed by bounded `mpsc::channel(128)` audio queues for 100% deterministic speaker separation without server-side diarization.
  - Supports 3 provider dialects via `CloudSttDialect`:
    1. **Deepgram Nova (Priority):** `wss://api.deepgram.com/v1/listen?model=<nova-2|nova-3>&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&punctuate=true&smart_format=true&endpointing=300&language=<vi|en|multi>`, header `Authorization: Token <key>`, sends binary PCM16 frames, sends `{"type":"CloseStream"}` on stop, parses `Results` messages (`is_final` partial/final reuse of `segment_id` until `is_final: true`), sets `engine: "deepgram-nova"`.
    2. **Speechmatics:** `wss://eu2.rt.speechmatics.com/v2/<lang>`, header `Authorization: Bearer <key>`, sends JSON `StartRecognition` (`pcm_s16le`, `16000`, `enable_partials: true`), sends binary PCM16 frames, sends `EndOfStream` on stop, parses `AddPartialTranscript` / `AddTranscript`, sets `engine: "speechmatics"`.
    3. **OpenAI Realtime:** `wss://api.openai.com/v1/realtime?intent=transcription`, headers `Authorization: Bearer <key>` and `OpenAI-Beta: realtime=v1`, sends JSON `transcription_session.update` (`pcm16`, `gpt-4o-mini-transcribe`), sends `input_audio_buffer.append` (base64 PCM16), sends `input_audio_buffer.commit` on stop, parses `.delta` / `.completed`, sets `engine: "openai-realtime"`.
  - Exposes `health_receiver() -> watch::Receiver<CloudConnectionHealth>` transitioning to `DegradedExceeded` once disconnected continuously for `>= fallback_disconnect_threshold`.
  - Supports hot `switch_language(language)` by cleanly closing and reconnecting both WS streams with the updated language.
  - Redacts `api_key` and auth tokens from every error and reconnect log.

### 5. Auto-Fallback Orchestrator (`crates/stt-engine/src/fallback.rs`)
- Types:
  - `pub type LocalSttBuilder = Arc<dyn Fn(&SttSessionConfig) -> Result<Box<dyn TranscriptionProvider>, SttError> + Send + Sync>;`
  - `pub type FallbackNoticeCallback = Arc<dyn Fn(SttFallbackNotice) + Send + Sync>;`
  - `SttFallbackNotice { from: SttMode, to: SttMode, local_active: bool, reason: String }`
- `AutoFallbackSttProvider` implementing `TranscriptionProvider`:
  - Buffers up to `fallback_disconnect_threshold` (default 5s) of 16 kHz audio frames per channel in a strictly bounded `VecDeque` while Cloud WS is `Reconnecting` (clearing buffer cleanly once `Connected`).
  - As soon as `CloudConnectionHealth::DegradedExceeded` is observed (or initial Cloud connection fails on `start`):
    1. Instantiates and starts Local STT using `LocalSttBuilder` inside `tokio::task::spawn_blocking`.
    2. **Monotonic `segment_id` Remapping:** Offsets all forwarded Local STT `TranscriptEvent.segment_id` values strictly above `max_cloud_segment_id` so Cloud and Local segments NEVER collide in UI maps or SQLite!
    3. Replays buffered audio frames from the disconnect window into Local STT so spoken words during outage are preserved.
    4. Atomically switches routing (`push_audio`, `switch_language`, `stop`) to Local STT without interrupting `audio-capture`, shuts down Cloud WS in the background, and invokes `FallbackNoticeCallback`.
    5. If Local STT models are missing/invalid when failover triggers, does not panic: invokes `SttFallbackNotice { from: SttMode::CloudWs, to: SttMode::Local, local_active: false, reason }` while Cloud WS keeps bounded reconnect retries alive.

### 6. Reusable `ModelManager` (`crates/stt-engine/src/model_manager.rs`)
- Provides:
  - `ModelInstallReport`, `ModelDownloadProgress`, `ModelDownloadProgressFn`, `CancelDownloadToken`
  - `list_models(models_dir: &Path) -> Vec<ModelInstallReport>`
  - `verify_model(model_id: &str, models_dir: &Path) -> Result<ModelInstallReport, SttError>` (validates directory containment, file presence, non-empty size, and computes/verifies lowercase SHA-256 hex digest per file)
  - `download_model(model_id, models_dir, non_commercial_accepted, cancel_token, progress_cb) -> Result<ModelInstallReport, SttError>`:
    - Enforces `non_commercial_license_accepted` BEFORE touching disk or network.
    - Enforces HTTPS-only for remote URLs (HTTP allowed strictly on loopback `127.0.0.1` / `localhost` / `[::1]` for deterministic tests).
    - Writes to `<dest>.download.tmp` with RAII/explicit cleanup on every error or cancellation path.
    - On Windows MSVC, cleanly removes existing destination file before rename overwrite (`tokio::fs::rename` fails on Windows if target exists).
    - Computes SHA-256 while streaming and checks manifest digest (if pinned), reporting `file_index`, `file_count`, `downloaded_bytes`, `total_bytes`, `overall_downloaded_bytes`, `overall_total_bytes`.
  - `delete_model(model_id: &str, models_dir: &Path) -> Result<(), SttError>` with canonical path traversal guards so only `<models_dir>/<model_id>` inside `models_dir` can be removed.
  - `ModelManager::with_manifest_and_base_url(...)` for offline HTTP test suites.

### 7. Required P4-1 Tests (`crates/stt-engine`)
1. `test_cloud_ws_deepgram_dual_channel_pcm16_streaming_and_language_switch`
2. `test_cloud_ws_speechmatics_and_openai_realtime_dialects`
3. `test_cloud_ws_rejects_invalid_url_plaintext_remote_and_redacts_api_key`
4. `test_auto_fallback_switches_to_local_after_threshold_without_segment_collision`
5. `test_model_manager_download_progress_sha256_verify_cancel_and_delete`

---

## Task P4-2 (`desktop-p4`): Desktop Cloud STT, Auto-Fallback & Model Manager UI

**Owned files:** `apps/desktop/src-tauri/{Cargo.toml,src/{commands,dto,events,lib,session}.rs,tests/session_and_bindings.rs}`, `apps/desktop/src/{bindings.ts,index.css,stores/{sessionStore,settingsStore}.ts,utils/format.ts,views/{PreCallView,LiveCallView,SettingsView}.tsx,__tests__/{App.test.tsx,stores.test.ts}}`. Do NOT touch other crates.

### 1. Rust Backend (`apps/desktop/src-tauri`)
- **Events (`src/events.rs`):**
  - `SessionStateEvent`: add `pub stt_mode: SttMode`.
  - `ModelDownloadProgressEvent`: add `pub file_index: u32`, `pub file_count: u32`, `pub overall_downloaded_bytes: u64`, `pub overall_total_bytes: Option<u64>`.
- **DTOs (`src/dto.rs`):**
  - `AppSettingsDto`: add `#[serde(default)] pub cloud_stt_endpoint_override: Option<String>` (never contains secrets; validated with `stt_engine::validate_cloud_ws_url` in `save_settings` when non-empty).
  - `ModelStatusDto`: add `pub installed_bytes: u64`, `pub verified_sha256: bool`, `pub file_hashes: BTreeMap<String, String>`.
- **Session Manager (`src/session.rs`):**
  - Remove the Phase 2/3 placeholder notice (`"Cloud WebSocket STT se kha dung o Phase 4..."`).
  - Wire `CloudWsSttProvider` + `AutoFallbackSttProvider` into `start_meeting` when `requested_stt == SttMode::CloudWs`:
    - Fetch API key from `self.secrets.get_secret(&settings.cloud_stt_secret_ref)?`; reject missing/blank key cleanly via `AppError::InvalidInput`.
    - Support configurable `cloud_fallback_threshold` (default `5s`; test helper setter on `SessionManager` allows fast ~150ms failover integration tests without slowing CI).
    - Wrap with `AutoFallbackSttProvider` using `self.stt_factory` as `LocalSttBuilder`.
    - Fallback callback updates `SessionInner.stt_mode` to `SttMode::Local` (when `local_active`), sets clear Vietnamese `fallback_notice`, and emits `SessionStateEvent` with updated `stt_mode`, `meeting_id`, and `fallback_notice`.
  - Replace ad-hoc `download_model` implementation in `session.rs` with `stt_engine::ModelManager` + active cancellation registry (`Mutex<HashMap<String, CancelDownloadToken>>` or atomic map) + optional test base URL override (`set_model_download_base_url_for_test` or constructor/builder).
  - Implement `verify_model`, `delete_model`, `cancel_model_download`.
- **Commands (`src/commands.rs` & `src/lib.rs`):**
  - Register `verify_model`, `delete_model`, `cancel_model_download` in `collect_commands!`.
  - Regenerate `apps/desktop/src/bindings.ts` via `export_typescript_bindings`.
- **Rust Integration Tests (`apps/desktop/src-tauri/tests/session_and_bindings.rs`):**
  1. `test_cloud_ws_stt_streaming_and_auto_fallback_to_local_mid_call`
  2. `test_model_manager_ipc_download_verify_delete_and_license_gate`
  3. Extend `bindings.ts` verification test for new commands & updated event fields.

### 2. React + Zustand Frontend (`apps/desktop/src`)
- `stores/sessionStore.ts`: sync `stt_mode: payload.stt_mode` from `sessionStateEvent` into `session`.
- `stores/settingsStore.ts`: add `verifyingModelId`, `deletingModelId`, `verifyModel`, `deleteModel`, `cancelModelDownload`, multi-file progress handling.
- `views/SettingsView.tsx`:
  - Cloud WS STT custom endpoint override field + clear explanation of 5s Auto-Fallback behavior.
  - Full Model Manager cards: MIT vs Opt-In tabs, non-commercial license gate checkbox, multi-file progress (`file_index`/`file_count` + `overall_downloaded_bytes`), Cancel button during download, Verify SHA-256 button (displaying file hashes), Delete model button, installed size & missing file breakdown.
- `views/PreCallView.tsx`:
  - Show Local model readiness badge for the selected `(language_mode, vi_pipeline)` using `required_models` status (highlighting missing models with quick jump to Settings Model Manager).
  - Show Cloud WS readiness indicator (API key presence + Local fallback model readiness).
- `views/LiveCallView.tsx`:
  - Show live active STT engine badge (`Cloud WS` vs `Local (Fallback)` when `fallback_notice` occurred after Cloud start) in both full and compact toolbar/headers.
- Expand Vitest suite (`stores.test.ts`, `App.test.tsx`).

---

## Task P4-4 (`final-auditor` & `verifier-4`): Final Security, Logic & Release Benchmark Audit

**Scope:** Entire 8-crate Cargo workspace + Tauri/React frontend (`Phases 1-4`).

### 1. Security & License Audit
- Run `cargo tree -e normal --format "{p} ({l})"` -> verify zero copyleft runtime dependencies (`GPL`/`AGPL`/`LGPL`).
- Inspect all non-test `.rs` files across `crates/*`, `tools/phase1-cli`, and `apps/desktop/src-tauri/src` for:
  - Zero `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `unsafe`
  - Zero `std::sync::MutexGuard` held across `.await`
  - Secret redaction across LLM HTTP/SSE errors, Cloud WS errors/Debug impls, MCP Bearer tokens/errors, Webhook HMAC secrets, SQLite tables, `settings.json`, `mcp_servers.json`, DTOs, and UI stores
  - Strict URL validation (`http`/`https` without userinfo for LLM/Webhook/MCP HTTP; `wss` or loopback `ws` without userinfo for Cloud STT)
  - Path traversal / symlink / Windows ADS / reserved device filename guards in `ModelManager`, `validate_model_dir`, and `export_meeting_markdown`
  - Default-deny `RequireApproval` for unknown/mutating MCP tools, shell-free `Command::new` stdio spawn, 10s MCP timeout, 3-restart cap, 3-step `Ask AI` cap
  - Non-commercial model license gate enforced before both download and live STT start
  - Zero `U+00B7` characters across all tracked files (`git ls-files`).
- Verify zero deleted, skipped, weakened, or newly `#[ignore]`d tests across the repository.

### 2. Defect Triage & TDD Remediation
- Any security, concurrency, edge-case, or logic issue found must first receive a failing regression test, followed by the minimal clean root-cause fix.

### 3. Release Benchmarks (`--release`)
- Run full `cargo test --workspace --release` and verify 0 failures.
- Run real `--release` performance benchmarks measuring:
  - `audio-capture` 60s stereo DSP + `sonora-aec3` + `rubato` 16 kHz resample (RTF and echo attenuation in dB)
  - `live-agent` `MetricsEngine` deterministic processing throughput (10,000+ audio frames)
  - `stt-engine` `f32_to_pcm16_le` + loopback Cloud WS dual-channel streaming throughput & Auto-Fallback switchover latency
  - `storage-export` SQLite WAL + FTS5 full-text search query latency (verifying `< 20 ms` target).

### 4. Final Audit & Benchmark Report
- Document all verified findings, defense-in-depth checks, dependency license table, test counts, and exact `--release` measurements in `docs/superpowers/reports/2026-12-10-final-security-logic-benchmark.md`.
