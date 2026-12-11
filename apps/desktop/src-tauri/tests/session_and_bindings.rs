use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use audio_capture::{AudioStreamFormat, MockAudioBackend};
use call_agent_desktop_lib::{
    export_typescript_bindings, AppError, AppPaths, AppSettingsDto, LlmProfileDto,
    LlmProviderKindDto, McpServerStateDto, McpTransportInput, RunPreCallMcpToolInput,
    SaveAppSettingsInput, SessionEventSink, SessionManager, SessionRuntimeEvent,
    SetMcpToolPolicyInput, StartMeetingRequest, SttProviderFactory, ToolPolicyDto,
    UpsertMcpServerInput, UpsertWebhookInput,
};
use core_types::{
    AskAiTurnState, CoachingCardKind, LanguageMode, McpInvocationOrigin, McpInvocationStatus,
    SessionState, SpeakerChannel, SttMode, TranscriptEvent, VietnameseLocalPipeline,
};
use hmac::{Hmac, Mac};
use mcp_host::{
    McpConnector, McpError, McpServerConfig, McpToolCallResult, McpToolDescriptor,
    McpTransportClient, ToolPolicy,
};
use sha2::{Digest, Sha256};
use storage_export::{MeetingRepository, MemorySecretStore, NewMeeting, SecretStore};
use stt_engine::{SttError, SttSessionConfig, TranscriptionProvider};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Default)]
struct RecordingEventSink {
    events: Mutex<Vec<SessionRuntimeEvent>>,
}

impl RecordingEventSink {
    fn snapshot(&self) -> Vec<SessionRuntimeEvent> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl SessionEventSink for RecordingEventSink {
    fn emit(&self, event: SessionRuntimeEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

struct FakeSttProvider {
    session_id: String,
    language: LanguageMode,
    tx: Option<mpsc::Sender<TranscriptEvent>>,
    saw_audio: Arc<AtomicBool>,
    seq: AtomicU64,
}

impl FakeSttProvider {
    fn new(saw_audio: Arc<AtomicBool>) -> Self {
        Self {
            session_id: String::new(),
            language: LanguageMode::Vietnamese,
            tx: None,
            saw_audio,
            seq: AtomicU64::new(1),
        }
    }
}

#[async_trait]
impl TranscriptionProvider for FakeSttProvider {
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError> {
        self.session_id = session_id.to_owned();
        self.language = cfg.language;
        let (tx, rx) = mpsc::channel(64);
        self.tx = Some(tx);
        Ok(rx)
    }

    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError> {
        let Some(tx) = &self.tx else {
            return Err(SttError::SessionNotStarted);
        };
        let has_signal = samples_16khz.iter().any(|s| s.abs() > 0.05);
        if has_signal && !self.saw_audio.swap(true, Ordering::SeqCst) {
            let seg_id = self.seq.fetch_add(1, Ordering::SeqCst);
            let _ = tx
                .send(TranscriptEvent {
                    session_id: self.session_id.clone(),
                    segment_id: seg_id,
                    channel,
                    text: "Xin chao quy khach".to_owned(),
                    is_final: false,
                    start_ms: timestamp_ms,
                    end_ms: timestamp_ms + 200,
                    language: "vi".to_owned(),
                    engine: "fake-stt".to_owned(),
                })
                .await;
            let _ = tx
                .send(TranscriptEvent {
                    session_id: self.session_id.clone(),
                    segment_id: seg_id,
                    channel,
                    text: "Xin chao quy khach hang doanh nghiep".to_owned(),
                    is_final: true,
                    start_ms: timestamp_ms,
                    end_ms: timestamp_ms + 500,
                    language: "vi".to_owned(),
                    engine: "fake-stt".to_owned(),
                })
                .await;
        }
        Ok(())
    }

    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError> {
        self.language = language;
        Ok(())
    }

    async fn stop(&mut self) -> Result<(), SttError> {
        if let Some(tx) = self.tx.take() {
            let seg_id = self.seq.fetch_add(1, Ordering::SeqCst);
            let _ = tx
                .send(TranscriptEvent {
                    session_id: self.session_id.clone(),
                    segment_id: seg_id,
                    channel: SpeakerChannel::Them,
                    text: "Chung toi muon nhan bao gia goi Pro".to_owned(),
                    is_final: true,
                    start_ms: 800,
                    end_ms: 1_500,
                    language: "vi".to_owned(),
                    engine: "fake-stt".to_owned(),
                })
                .await;
        }
        Ok(())
    }
}

struct FakeSttFactory {
    saw_audio: Arc<AtomicBool>,
}

impl SttProviderFactory for FakeSttFactory {
    fn create(&self, _cfg: &SttSessionConfig) -> Result<Box<dyn TranscriptionProvider>, SttError> {
        Ok(Box::new(FakeSttProvider::new(Arc::clone(&self.saw_audio))))
    }
}

async fn spawn_mock_llm_server() -> std::io::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let _ = stream.read(&mut buf).await;
                let summary_json = serde_json::json!({
                    "narrative_overview": "Khach hang trao doi nhu cau goi Pro va yeu cau bao gia.",
                    "key_points": [
                        { "timestamp_ms": 800, "text": "Khach hang muon nhan bao gia goi Pro." }
                    ],
                    "action_items": [
                        {
                            "owner": "you",
                            "description": "Gui bang bao gia chi tiet",
                            "due_date": "2026-12-12",
                            "priority": "high"
                        }
                    ]
                });
                let body = serde_json::json!({
                    "id": "chatcmpl-mock",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": summary_json.to_string()
                        },
                        "finish_reason": "stop"
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((format!("http://{addr}/v1"), handle))
}

#[derive(Debug, Clone)]
struct CapturedWebhook {
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn spawn_mock_webhook_server() -> std::io::Result<(
    String,
    Arc<Mutex<Vec<CapturedWebhook>>>,
    tokio::task::JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let cap = Arc::clone(&captured_bg);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0_u8; 4096];
                let mut header_end = None;
                let mut content_length = 0_usize;

                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head_str = String::from_utf8_lossy(&buf[..pos]);
                            for line in head_str.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_length {
                            break;
                        }
                    }
                }

                if let Some(end) = header_end {
                    let head_str = String::from_utf8_lossy(&buf[..end - 4]);
                    let mut headers = BTreeMap::new();
                    for line in head_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let body_end = (end + content_length).min(buf.len());
                    let body = buf[end..body_end].to_vec();
                    if let Ok(mut guard) = cap.lock() {
                        guard.push(CapturedWebhook { headers, body });
                    }
                }

                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    Ok((format!("http://{addr}/hook"), captured, handle))
}

#[tokio::test]
async fn test_session_manager_state_transitions_and_crash_recovery() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());
    let db_path = paths.db_path();

    // Seed an interrupted recording session to verify startup crash recovery.
    {
        let seed_repo = MeetingRepository::connect(&db_path).await.expect("connect");
        seed_repo
            .create_meeting(NewMeeting {
                id: "crashed-call-1".to_owned(),
                title: "Cuoc hop bi tat dot ngot".to_owned(),
                started_at: 1_765_200_000_000,
                stt_mode: SttMode::Local,
                language_mode: LanguageMode::Vietnamese,
                audio_path: None,
                pre_call_brief: "Trao doi gia han".to_owned(),
            })
            .await
            .expect("seed meeting");
        seed_repo
            .append_final_segment(&TranscriptEvent {
                session_id: "crashed-call-1".to_owned(),
                segment_id: 1,
                channel: SpeakerChannel::Them,
                text: "Can gia han hop dong truoc thu Sau".to_owned(),
                is_final: true,
                start_ms: 100,
                end_ms: 900,
                language: "vi".to_owned(),
                engine: "moonshine-streaming-vi".to_owned(),
            })
            .await
            .expect("seed segment");
        seed_repo.pool().close().await;
    }

    let (llm_url, llm_server) = spawn_mock_llm_server().await.expect("mock llm");
    let (webhook_url, webhook_reqs, webhook_server) =
        spawn_mock_webhook_server().await.expect("mock webhook");

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let saw_audio = Arc::new(AtomicBool::new(false));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::clone(&saw_audio),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize(
        paths.clone(),
        Arc::clone(&secrets),
        audio_backend.clone(),
        stt_factory,
        sink.clone(),
    )
    .await
    .expect("initialize session manager");

    // 1. Startup must detect stale 'recording' and transition to Recovered.
    let boot = manager.bootstrap_state().await.expect("bootstrap");
    assert_eq!(boot.session.state, SessionState::Recovered);
    assert_eq!(boot.session.recovered_meetings.len(), 1);
    assert_eq!(boot.session.recovered_meetings[0].id, "crashed-call-1");
    assert_eq!(
        boot.session.recovered_meetings[0].status,
        SessionState::Recovered
    );

    // Configure LLM + secret + webhook before testing recovery finalization & live call.
    let raw_llm_key = "sk-live-secret-should-stay-in-keyring";
    let raw_wh_secret = "whsec-hmac-secret-should-stay-in-keyring";
    let saved_settings = manager
        .save_settings(SaveAppSettingsInput {
            settings: AppSettingsDto {
                stt_mode: SttMode::Local,
                cloud_stt_provider: core_types::CloudSttProviderKind::DeepgramNova,
                language_mode: LanguageMode::Vietnamese,
                vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
                non_commercial_license_accepted: false,
                selected_input_device_id: None,
                selected_output_device_id: None,
                aec_enabled: true,
                headphone_mode: false,
                noise_suppression: true,
                agc_enabled: true,
                record_audio_wav: true,
                models_dir: paths.models_dir.display().to_string(),
                export_dir: paths.export_dir.display().to_string(),
                fast_llm: LlmProfileDto {
                    id: "fast".to_owned(),
                    name: "Mock Fast".to_owned(),
                    provider: LlmProviderKindDto::OpenAiCompatible,
                    base_url: llm_url.clone(),
                    model: "qwen2.5:7b".to_owned(),
                    secret_ref: "llm-fast-api-key".to_owned(),
                    temperature: 0.2,
                    max_tokens: 1024,
                    has_api_key: false,
                },
                strong_llm: LlmProfileDto {
                    id: "strong".to_owned(),
                    name: "Mock Strong".to_owned(),
                    provider: LlmProviderKindDto::OpenAiCompatible,
                    base_url: llm_url.clone(),
                    model: "gpt-4o".to_owned(),
                    secret_ref: "llm-strong-api-key".to_owned(),
                    temperature: 0.2,
                    max_tokens: 2048,
                    has_api_key: false,
                },
                cloud_stt_secret_ref: "cloud-stt-api-key".to_owned(),
                cloud_stt_endpoint_override: None,
                has_cloud_stt_api_key: false,
            },
            fast_llm_api_key: Some(raw_llm_key.to_owned()),
            strong_llm_api_key: Some(raw_llm_key.to_owned()),
            cloud_stt_api_key: None,
        })
        .await
        .expect("save settings");

    assert!(saved_settings.fast_llm.has_api_key);
    assert!(saved_settings.strong_llm.has_api_key);
    assert!(!saved_settings.has_cloud_stt_api_key);
    let settings_json = serde_json::to_string(&saved_settings).expect("serialize settings");
    assert!(!settings_json.contains(raw_llm_key));

    let webhooks = manager
        .upsert_webhook_endpoint(UpsertWebhookInput {
            id: "wh-1".to_owned(),
            name: "n8n Prod".to_owned(),
            platform: "n8n".to_owned(),
            url: webhook_url,
            secret_ref: "webhook-wh-1".to_owned(),
            enabled: true,
            auto_send_on_complete: true,
            secret: Some(raw_wh_secret.to_owned()),
        })
        .await
        .expect("upsert webhook");
    assert_eq!(webhooks.len(), 1);
    assert!(webhooks[0].has_secret);
    assert!(!serde_json::to_string(&webhooks)
        .expect("ser webhooks")
        .contains(raw_wh_secret));

    // Finalize the recovered session -> generates summary & marks Completed.
    let recovered_detail = manager
        .finalize_recovered_meeting("crashed-call-1")
        .await
        .expect("finalize recovered");
    assert_eq!(recovered_detail.meeting.status, SessionState::Completed);
    assert!(recovered_detail.summary.is_some());

    // 2. Enter Pre-Call Ready.
    let pre = manager.enter_pre_call().await.expect("enter pre call");
    assert_eq!(pre.state, SessionState::PreCallReady);

    // 3. Start Meeting -> Recording; duplicate start_meeting MUST be rejected.
    let started = manager
        .start_meeting(StartMeetingRequest {
            title: "Tu van giai phap doanh nghiep".to_owned(),
            pre_call_brief: "Chot nhu cau goi Pro".to_owned(),
            stt_mode: Some(SttMode::Local),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start meeting");
    assert_eq!(started.state, SessionState::Recording);
    let active_id = started
        .active_meeting_id
        .clone()
        .expect("active meeting id");

    let dup_err = manager
        .start_meeting(StartMeetingRequest {
            title: "Duplicate call".to_owned(),
            pre_call_brief: String::new(),
            stt_mode: None,
            language_mode: None,
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        dup_err,
        AppError::SessionAlreadyActive | AppError::InvalidState { .. }
    ));

    // Push mock speech samples through MockAudioBackend -> DSP -> FakeSttProvider.
    let speech = vec![0.35_f32; 4_800];
    audio_backend.push_mock_samples(SpeakerChannel::You, &speech);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // 4. Pause & Resume transitions (must reject start_meeting while Paused too).
    let paused = manager.pause_meeting().await.expect("pause");
    assert_eq!(paused.state, SessionState::Paused);
    assert!(manager
        .start_meeting(StartMeetingRequest {
            title: "Blocked while paused".to_owned(),
            pre_call_brief: String::new(),
            stt_mode: None,
            language_mode: None,
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .is_err());

    let resumed = manager.resume_meeting().await.expect("resume");
    assert_eq!(resumed.state, SessionState::Recording);

    // 5. Stop Meeting -> Finalizing -> Completed -> Summary + Webhook Outbox + WAV.
    let detail = manager.stop_meeting().await.expect("stop meeting");
    assert_eq!(detail.meeting.id, active_id);
    assert_eq!(detail.meeting.status, SessionState::Completed);
    assert!(detail.transcript.iter().any(|s| s.is_final));
    assert!(detail.summary.is_some());

    let snap_after = manager.session_snapshot();
    assert_eq!(snap_after.state, SessionState::Completed);

    // Verify WAV file was written cleanly.
    let wav_path = PathBuf::from(detail.meeting.audio_path.as_deref().expect("wav path"));
    assert!(wav_path.is_file());

    // Verify HMAC-SHA256 webhook delivery happened without leaking secret.
    let delivered = webhook_reqs.lock().expect("webhook reqs").clone();
    assert!(!delivered.is_empty());
    let last_hook = delivered.last().expect("hook request");
    assert_eq!(
        last_hook
            .headers
            .get("x-callagent-event")
            .map(String::as_str),
        Some("meeting.completed")
    );
    let sig = last_hook
        .headers
        .get("x-callagent-signature")
        .expect("signature header");
    let mut mac = Hmac::<Sha256>::new_from_slice(raw_wh_secret.as_bytes()).expect("hmac");
    mac.update(&last_hook.body);
    let expected_sig = format!(
        "sha256={}",
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert_eq!(sig, &expected_sig);

    // Verify Markdown export & sanitized FTS5 search.
    let exported = manager
        .export_markdown(&active_id, None)
        .await
        .expect("export markdown");
    assert!(PathBuf::from(&exported.path).is_file());
    assert!(!exported.markdown.contains('\u{00B7}'));
    assert!(exported.markdown.contains("## 1. Tổng quan tường thuật"));

    // Injection operators must not cause FTS5 syntax errors.
    let _safe_inj = manager
        .search_meetings("\"giai phap\" OR NEAR *", 10)
        .await
        .expect("sanitized fts search");
    // Normal query matches the persisted meeting.
    let hits = manager
        .search_meetings("giai phap", 10)
        .await
        .expect("fts search");
    assert!(hits.iter().any(|h| h.meeting.id == active_id));

    // Verify runtime events captured Recording -> Paused -> Recording -> Finalizing -> Completed.
    let emitted = sink.snapshot();
    assert!(emitted.iter().any(|ev| matches!(
        ev,
        SessionRuntimeEvent::SessionState(s) if s.state == SessionState::Finalizing
    )));
    assert!(emitted.iter().any(|ev| matches!(
        ev,
        SessionRuntimeEvent::SessionState(s) if s.state == SessionState::Completed
    )));
    assert!(emitted
        .iter()
        .any(|ev| matches!(ev, SessionRuntimeEvent::Transcript(t) if t.segment.is_final)));

    llm_server.abort();
    webhook_server.abort();
}

#[test]
fn test_tauri_specta_exports_valid_typescript_bindings() {
    let dir = tempdir().expect("tempdir");
    let bindings_path = dir.path().join("bindings.ts");
    export_typescript_bindings(&bindings_path).expect("export bindings");

    let canonical_bindings = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("src")
        .join("bindings.ts");
    export_typescript_bindings(&canonical_bindings).expect("export canonical bindings");

    let ts = std::fs::read_to_string(&canonical_bindings).expect("read canonical bindings.ts");
    assert!(
        !ts.contains('\u{00B7}'),
        "bindings.ts must not contain U+00B7"
    );

    for symbol in [
        "export const commands =",
        "export const events =",
        "bootstrapState",
        "startMeeting",
        "pauseMeeting",
        "resumeMeeting",
        "stopMeeting",
        "askAiNow",
        "approveMcpTool",
        "rejectMcpTool",
        "exportMarkdown",
        "retryWebhook",
        "searchMeetings",
        "downloadModel",
        "verifyModel",
        "deleteModel",
        "cancelModelDownload",
        "saveSettings",
        "listAudioDevices",
        "setCompactMode",
        "listMcpServers",
        "upsertMcpServer",
        "deleteMcpServer",
        "testMcpServer",
        "setMcpToolPolicy",
        "runPreCallMcpTool",
        "audioMeterEvent",
        "transcriptStreamEvent",
        "metricsEvent",
        "coachingCardEvent",
        "askAiTurnStateEvent",
        "mcpProposalEvent",
        "mcpResultEvent",
        "sessionStateEvent",
        "modelDownloadProgressEvent",
        "TranscriptEvent",
        "SummaryDocument",
        "SessionState",
        "MeetingMetrics",
        "AskAiTurnResponseDto",
        "McpProposalResolutionDto",
        "McpServerDto",
        "McpToolDescriptorDto",
        "McpServerTestResultDto",
        "ToolPolicyDto",
        "UpsertMcpServerInput",
        "SetMcpToolPolicyInput",
        "RunPreCallMcpToolInput",
        "cloud_stt_endpoint_override?: string | null",
        "stt_mode: SttMode",
        "installed_bytes: number",
        "verified_sha256: boolean",
        "file_hashes:",
        "file_index: number",
        "file_count: number",
        "overall_downloaded_bytes: number",
        "overall_total_bytes: number | null",
        "has_api_key: boolean",
        "has_secret: boolean",
        "has_auth_token: boolean",
        "compact_mode: boolean",
    ] {
        assert!(
            ts.contains(symbol),
            "generated bindings.ts missing expected symbol `{symbol}`"
        );
    }
}

// ---------------------------------------------------------------------------
// Phase 3 Task P3-3 integration helpers & TDD tests
// ---------------------------------------------------------------------------

type ToolResponder =
    Arc<dyn Fn(&str, &serde_json::Value) -> Result<McpToolCallResult, McpError> + Send + Sync>;

struct ScriptedMcpClient {
    tools: Vec<McpToolDescriptor>,
    call_count: Arc<AtomicUsize>,
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    closed: AtomicBool,
    responder: ToolResponder,
}

#[async_trait]
impl McpTransportClient for ScriptedMcpClient {
    async fn list_tools(&self) -> Result<Vec<McpToolDescriptor>, McpError> {
        Ok(self.tools.clone())
    }

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<McpToolCallResult, McpError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.calls.lock() {
            guard.push((tool_name.to_owned(), arguments.clone()));
        }
        (self.responder)(tool_name, &arguments)
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    async fn shutdown(&self) -> Result<(), McpError> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }
}

struct ScriptedMcpConnector {
    tools: Vec<McpToolDescriptor>,
    call_count: Arc<AtomicUsize>,
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    seen_tokens: Arc<Mutex<Vec<Option<String>>>>,
    fail_connect_with_token_leak: Arc<AtomicBool>,
    responder: ToolResponder,
}

#[async_trait]
impl McpConnector for ScriptedMcpConnector {
    async fn connect(
        &self,
        config: &McpServerConfig,
        bearer_token: Option<&str>,
    ) -> Result<Arc<dyn McpTransportClient>, McpError> {
        if let Ok(mut guard) = self.seen_tokens.lock() {
            guard.push(bearer_token.map(ToOwned::to_owned));
        }
        if self.fail_connect_with_token_leak.load(Ordering::Acquire) {
            let leaked = bearer_token.unwrap_or("none");
            return Err(McpError::ConnectionFailed {
                server_id: config.id.clone(),
                message: format!("upstream auth rejected Bearer {leaked}"),
            });
        }
        Ok(Arc::new(ScriptedMcpClient {
            tools: self.tools.clone(),
            call_count: Arc::clone(&self.call_count),
            calls: Arc::clone(&self.calls),
            closed: AtomicBool::new(false),
            responder: Arc::clone(&self.responder),
        }))
    }
}

async fn spawn_scripted_openai_server(
    replies: Vec<serde_json::Value>,
    fallback: serde_json::Value,
) -> std::io::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let fallback = Arc::new(fallback);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let q = Arc::clone(&queue);
            let fb = Arc::clone(&fallback);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0_u8; 4096];
                let mut header_end = None;
                let mut content_length = 0_usize;
                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head_str = String::from_utf8_lossy(&buf[..pos]);
                            for line in head_str.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_length {
                            break;
                        }
                    }
                }

                let next_body = q
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.pop_front())
                    .unwrap_or_else(|| (*fb).clone())
                    .to_string();

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    next_body.len(),
                    next_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    Ok((format!("http://{addr}/v1"), handle))
}

fn openai_chat_reply(content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "chatcmpl-p3",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    })
}

fn openai_tool_call_reply(
    call_id: &str,
    tool_name: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "id": "chatcmpl-tool-p3",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": serde_json::Value::Null,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": tool_name,
                        "arguments": args.to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    })
}

fn make_test_settings(paths: &AppPaths, llm_url: &str) -> AppSettingsDto {
    AppSettingsDto {
        stt_mode: SttMode::Local,
        cloud_stt_provider: core_types::CloudSttProviderKind::DeepgramNova,
        language_mode: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        non_commercial_license_accepted: false,
        selected_input_device_id: None,
        selected_output_device_id: None,
        aec_enabled: false,
        headphone_mode: true,
        noise_suppression: false,
        agc_enabled: false,
        record_audio_wav: false,
        models_dir: paths.models_dir.display().to_string(),
        export_dir: paths.export_dir.display().to_string(),
        fast_llm: LlmProfileDto {
            id: "fast".to_owned(),
            name: "Mock Fast".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: llm_url.to_owned(),
            model: "gpt-4o-mini".to_owned(),
            secret_ref: "llm-fast-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 1024,
            has_api_key: false,
        },
        strong_llm: LlmProfileDto {
            id: "strong".to_owned(),
            name: "Mock Strong".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: llm_url.to_owned(),
            model: "gpt-4o".to_owned(),
            secret_ref: "llm-strong-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 2048,
            has_api_key: false,
        },
        cloud_stt_secret_ref: "cloud-stt-api-key".to_owned(),
        cloud_stt_endpoint_override: None,
        has_cloud_stt_api_key: false,
    }
}

fn sine_wave(freq_hz: f32, sample_rate: usize, sample_count: usize, amp: f32) -> Vec<f32> {
    (0..sample_count)
        .map(|i| {
            let t = (i as f32) / (sample_rate as f32);
            (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amp
        })
        .collect()
}

#[tokio::test]
async fn test_live_metrics_and_mcp_grounded_coaching_persisted_to_sqlite() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());

    // Scripted OpenAI replies:
    // 1. Background MCP router -> invoke crm::lookup_account (AutoReadOnly)
    // 2. Live Coaching -> emit SuggestedReply citing [mcp:mcp-1]
    // 3. Fallback -> valid 3-part Post-Call summary
    let router_reply = openai_chat_reply(
        &serde_json::json!({
            "action": "invoke",
            "server_id": "crm",
            "tool_name": "lookup_account",
            "arguments": { "account": "Acme" },
            "reason": "Khach hang nhac den goi doanh nghiep"
        })
        .to_string(),
    );
    let coaching_reply = openai_chat_reply(
        &serde_json::json!({
            "emit": true,
            "kind": "suggested_reply",
            "title": "De xuat gia han goi Enterprise",
            "content": "Dua tren [mcp:mcp-1], Acme dang dung goi Enterprise 50 ghe, co the de xuat chiet khau 10%.",
            "source_mcp_invocation_ids": ["mcp-1"]
        })
        .to_string(),
    );
    let summary_fallback = openai_chat_reply(
        &serde_json::json!({
            "narrative_overview": "Cuoc hop trao doi goi Enterprise cho Acme.",
            "key_points": [{ "timestamp_ms": 500, "text": "Tra cuu CRM xac nhan Acme dung 50 ghe." }],
            "action_items": [{
                "owner": "you",
                "description": "Gui de xuat gia han kem chiet khau 10%",
                "due_date": "2026-12-15",
                "priority": "high"
            }]
        })
        .to_string(),
    );

    let (llm_url, llm_handle) =
        spawn_scripted_openai_server(vec![router_reply, coaching_reply], summary_fallback)
            .await
            .expect("scripted openai");

    let mcp_call_count = Arc::new(AtomicUsize::new(0));
    let mcp_calls = Arc::new(Mutex::new(Vec::new()));
    let connector: Arc<dyn McpConnector> = Arc::new(ScriptedMcpConnector {
        tools: vec![McpToolDescriptor {
            server_id: "crm".to_owned(),
            tool_name: "lookup_account".to_owned(),
            description: Some("Read-only CRM lookup".to_owned()),
            input_schema_json: serde_json::json!({
                "type": "object",
                "properties": { "account": { "type": "string" } }
            })
            .to_string(),
            read_only_hint: Some(true),
            effective_policy: ToolPolicy::AutoReadOnly,
        }],
        call_count: Arc::clone(&mcp_call_count),
        calls: Arc::clone(&mcp_calls),
        seen_tokens: Arc::new(Mutex::new(Vec::new())),
        fail_connect_with_token_leak: Arc::new(AtomicBool::new(false)),
        responder: Arc::new(|tool_name, args| {
            Ok(McpToolCallResult {
                summary_text: format!("CRM {tool_name}: Acme Enterprise 50 seats ({args})"),
                raw_json: serde_json::json!({ "account": "Acme", "seats": 50 }).to_string(),
                is_error: false,
                duration_ms: 18,
            })
        }),
    });

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let saw_audio = Arc::new(AtomicBool::new(false));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::clone(&saw_audio),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize_with_mcp_connector(
        paths.clone(),
        Arc::clone(&secrets),
        audio_backend.clone(),
        stt_factory,
        sink.clone(),
        connector,
    )
    .await
    .expect("init manager");

    manager
        .save_settings(SaveAppSettingsInput {
            settings: make_test_settings(&paths, &llm_url),
            fast_llm_api_key: Some("sk-fast-live-test".to_owned()),
            strong_llm_api_key: Some("sk-strong-live-test".to_owned()),
            cloud_stt_api_key: None,
        })
        .await
        .expect("save settings");

    manager
        .upsert_mcp_server(UpsertMcpServerInput {
            id: "crm".to_owned(),
            name: "Acme CRM".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::Stdio {
                command: "mock-crm-mcp".to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            auth_token: None,
        })
        .await
        .expect("upsert crm server");

    // Verify compact mode snapshot state tracking.
    let compact_on = manager.set_compact_mode(true);
    assert!(compact_on.compact_mode);
    let compact_off = manager.set_compact_mode(false);
    assert!(!compact_off.compact_mode);

    let started = manager
        .start_meeting(StartMeetingRequest {
            title: "Gia han hop dong Acme".to_owned(),
            pre_call_brief: "Kiem tra thong tin goi Acme Enterprise".to_owned(),
            stt_mode: Some(SttMode::Local),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start meeting");
    let meeting_id = started.active_meeting_id.clone().expect("meeting id");

    // Push 600ms of simultaneous dual-channel speech (exceeds 400ms overlap threshold)
    // and wait past 1s so the 1-second MetricsEvent tick fires.
    let you_tone = sine_wave(440.0, 48_000, 28_800, 0.35);
    let them_tone = sine_wave(733.0, 48_000, 28_800, 0.35);
    audio_backend.push_mock_samples(SpeakerChannel::You, &you_tone);
    audio_backend.push_mock_samples(SpeakerChannel::Them, &them_tone);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let emitted = sink.snapshot();
        let has_metrics = emitted.iter().any(|ev| {
            matches!(
                ev,
                SessionRuntimeEvent::Metrics(m)
                    if m.metrics.you_talk_ms > 0
                        && m.metrics.them_talk_ms > 0
                        && m.metrics.overlap_count >= 1
            )
        });
        let has_card = emitted.iter().any(|ev| {
            matches!(
                ev,
                SessionRuntimeEvent::CoachingCard(c)
                    if !c.card.source_mcp_invocation_ids.is_empty()
            )
        });
        if has_metrics && has_card {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for MetricsEvent + MCP-grounded CoachingCardEvent; events: {:?}",
            emitted.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(mcp_call_count.load(Ordering::SeqCst), 1);

    let detail = manager.stop_meeting().await.expect("stop meeting");
    assert_eq!(detail.meeting.id, meeting_id);

    // Verify persisted metrics_json in SQLite.
    let persisted_metrics = detail.meeting.metrics.expect("persisted metrics_json");
    assert!(persisted_metrics.you_talk_ms > 0);
    assert!(persisted_metrics.them_talk_ms > 0);
    assert!(persisted_metrics.you_ratio.is_finite());
    assert!(persisted_metrics.overlap_count >= 1);
    assert!(persisted_metrics.you_wpm > 0);

    // Verify persisted MCP invocation & MCP-grounded CoachingCard provenance in SQLite.
    assert_eq!(detail.mcp_invocations.len(), 1);
    let inv = &detail.mcp_invocations[0];
    assert_eq!(inv.origin, McpInvocationOrigin::AutoLive);
    assert_eq!(inv.parent_ask_id, None);
    assert_eq!(inv.status, McpInvocationStatus::Completed);
    assert_eq!(inv.tool_name, "lookup_account");

    let grounded_card = detail
        .live_insights
        .iter()
        .find(|c| c.kind == CoachingCardKind::SuggestedReply)
        .expect("persisted coaching card");
    assert_eq!(
        grounded_card.source_mcp_invocation_ids,
        vec![inv.id.clone()]
    );

    llm_handle.abort();
}

#[tokio::test]
async fn test_ask_ai_approval_suspend_resume_and_reject_persisted_to_sqlite() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());

    // Scripted OpenAI replies:
    // 1. Ask AI #1 -> calls RequireApproval tool crm__create_crm_note -> suspends
    // 2. Ask AI #1 resumed after Approve -> final answer citing tool output
    // 3. Ask AI #2 -> calls RequireApproval tool crm__create_crm_note -> suspends
    // 4. Ask AI #2 resumed after Reject -> final answer without tool
    let replies = vec![
        openai_tool_call_reply(
            "call_approve_1",
            "crm__create_crm_note",
            serde_json::json!({ "note": "Khach hang dong y chot goi Pro" }),
        ),
        openai_chat_reply("Da luu ghi chu CRM thanh cong cho khach hang."),
        openai_tool_call_reply(
            "call_reject_2",
            "crm__create_crm_note",
            serde_json::json!({ "note": "Gui email xac nhan" }),
        ),
        openai_chat_reply("Toi da ton trong viec tu choi luu CRM va tra loi truc tiep."),
    ];
    let fallback = openai_chat_reply(
        &serde_json::json!({
            "narrative_overview": "Tom tat phien Ask AI.",
            "key_points": [],
            "action_items": []
        })
        .to_string(),
    );
    let (llm_url, llm_handle) = spawn_scripted_openai_server(replies, fallback)
        .await
        .expect("scripted openai");

    let mcp_call_count = Arc::new(AtomicUsize::new(0));
    let connector: Arc<dyn McpConnector> = Arc::new(ScriptedMcpConnector {
        tools: vec![McpToolDescriptor {
            server_id: "crm".to_owned(),
            tool_name: "create_crm_note".to_owned(),
            description: Some("Write CRM note (mutating)".to_owned()),
            input_schema_json: serde_json::json!({
                "type": "object",
                "properties": { "note": { "type": "string" } }
            })
            .to_string(),
            read_only_hint: Some(false),
            effective_policy: ToolPolicy::RequireApproval,
        }],
        call_count: Arc::clone(&mcp_call_count),
        calls: Arc::new(Mutex::new(Vec::new())),
        seen_tokens: Arc::new(Mutex::new(Vec::new())),
        fail_connect_with_token_leak: Arc::new(AtomicBool::new(false)),
        responder: Arc::new(|_tool_name, args| {
            Ok(McpToolCallResult {
                summary_text: format!("Saved CRM note: {args}"),
                raw_json: serde_json::json!({ "ok": true }).to_string(),
                is_error: false,
                duration_ms: 25,
            })
        }),
    });

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let saw_audio = Arc::new(AtomicBool::new(false));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory { saw_audio });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize_with_mcp_connector(
        paths.clone(),
        Arc::clone(&secrets),
        audio_backend,
        stt_factory,
        sink.clone(),
        connector,
    )
    .await
    .expect("init manager");

    manager
        .save_settings(SaveAppSettingsInput {
            settings: make_test_settings(&paths, &llm_url),
            fast_llm_api_key: Some("sk-fast-askai".to_owned()),
            strong_llm_api_key: Some("sk-strong-askai".to_owned()),
            cloud_stt_api_key: None,
        })
        .await
        .expect("save settings");

    manager
        .upsert_mcp_server(UpsertMcpServerInput {
            id: "crm".to_owned(),
            name: "CRM".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::Stdio {
                command: "mock-crm".to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            auth_token: None,
        })
        .await
        .expect("upsert crm");

    let started = manager
        .start_meeting(StartMeetingRequest {
            title: "Phien Ask AI Approval".to_owned(),
            pre_call_brief: String::new(),
            stt_mode: Some(SttMode::Local),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start meeting");
    let meeting_id = started.active_meeting_id.clone().expect("meeting id");

    // 1. Ask AI #1 suspends on RequireApproval tool.
    let ask1 = manager
        .ask_ai_now("Luu ghi chu CRM cho Acme")
        .await
        .expect("ask ai 1");
    let (ask1_id, prop1_id) = match &ask1.state {
        AskAiTurnState::AwaitingToolApproval {
            ask_id,
            pending_proposal_id,
        } => (ask_id.clone(), pending_proposal_id.clone()),
        other => panic!("expected AwaitingToolApproval, got {other:?}"),
    };
    assert_eq!(ask1.ask_id, ask1_id);
    assert!(ask1.card.is_none());
    let prop1 = ask1.pending_proposal.expect("pending proposal 1");
    assert_eq!(prop1.id, prop1_id);
    assert_eq!(prop1.origin, McpInvocationOrigin::AskAi);
    assert_eq!(prop1.parent_ask_id.as_deref(), Some(ask1_id.as_str()));
    assert_eq!(mcp_call_count.load(Ordering::SeqCst), 0);

    // Approve proposal #1 -> executes tool & resumes Ask AI #1 to Completed.
    let approved = manager
        .approve_mcp_tool(&prop1_id)
        .await
        .expect("approve proposal 1");
    assert_eq!(mcp_call_count.load(Ordering::SeqCst), 1);
    assert_eq!(approved.record.status, McpInvocationStatus::Completed);
    assert_eq!(approved.record.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        approved.record.parent_ask_id.as_deref(),
        Some(ask1_id.as_str())
    );
    let resumed1 = approved.resumed_ask_ai.expect("resumed ask ai 1");
    assert_eq!(resumed1.state, AskAiTurnState::Completed);
    let card1 = resumed1.card.expect("card 1");
    assert_eq!(card1.kind, CoachingCardKind::ManualAnswer);
    assert!(card1
        .source_mcp_invocation_ids
        .contains(&approved.record.id));

    // 2. Ask AI #2 suspends on RequireApproval tool, then Reject resumes WITHOUT executing tool.
    let ask2 = manager
        .ask_ai_now("Gui email xac nhan ngay")
        .await
        .expect("ask ai 2");
    let (ask2_id, prop2_id) = match &ask2.state {
        AskAiTurnState::AwaitingToolApproval {
            ask_id,
            pending_proposal_id,
        } => (ask_id.clone(), pending_proposal_id.clone()),
        other => panic!("expected AwaitingToolApproval for ask 2, got {other:?}"),
    };
    let rejected = manager
        .reject_mcp_tool(&prop2_id)
        .await
        .expect("reject proposal 2");
    assert_eq!(mcp_call_count.load(Ordering::SeqCst), 1);
    assert_eq!(rejected.record.status, McpInvocationStatus::Rejected);
    assert_eq!(rejected.record.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        rejected.record.parent_ask_id.as_deref(),
        Some(ask2_id.as_str())
    );
    let resumed2 = rejected.resumed_ask_ai.expect("resumed ask ai 2");
    assert_eq!(resumed2.state, AskAiTurnState::Completed);
    assert!(resumed2.card.is_some());

    // Verify SQLite persistence of origin, parent_ask_id, and source_mcp_invocation_ids_json.
    let detail = manager
        .get_meeting_detail(&meeting_id)
        .await
        .expect("get detail");
    assert_eq!(detail.mcp_invocations.len(), 2);
    assert!(detail.mcp_invocations.iter().any(|r| {
        r.id == approved.record.id
            && r.origin == McpInvocationOrigin::AskAi
            && r.parent_ask_id.as_deref() == Some(ask1_id.as_str())
            && r.status == McpInvocationStatus::Completed
    }));
    assert!(detail.mcp_invocations.iter().any(|r| {
        r.id == rejected.record.id
            && r.origin == McpInvocationOrigin::AskAi
            && r.parent_ask_id.as_deref() == Some(ask2_id.as_str())
            && r.status == McpInvocationStatus::Rejected
    }));
    assert!(detail.live_insights.iter().any(|c| {
        c.id == card1.id && c.source_mcp_invocation_ids.contains(&approved.record.id)
    }));

    // Verify AskAiTurnStateEvent(AwaitingToolApproval) & McpProposalEvent reached sink.
    let emitted = sink.snapshot();
    assert!(emitted.iter().any(|ev| matches!(
        ev,
        SessionRuntimeEvent::AskAiTurnState(s)
            if matches!(s.state, AskAiTurnState::AwaitingToolApproval { .. })
    )));
    assert!(emitted
        .iter()
        .any(|ev| matches!(ev, SessionRuntimeEvent::McpProposal(p) if p.proposal.id == prop1_id)));

    let _ = manager.stop_meeting().await.expect("stop meeting");
    llm_handle.abort();
}

#[tokio::test]
async fn test_mcp_server_crud_policy_pre_call_and_zero_leaked_tokens() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());
    let raw_bearer = "mcp-super-secret-bearer-token-987654321";

    let mcp_call_count = Arc::new(AtomicUsize::new(0));
    let seen_tokens = Arc::new(Mutex::new(Vec::new()));
    let fail_connect = Arc::new(AtomicBool::new(false));
    let connector: Arc<dyn McpConnector> = Arc::new(ScriptedMcpConnector {
        tools: vec![
            McpToolDescriptor {
                server_id: "notion".to_owned(),
                tool_name: "search_docs".to_owned(),
                description: Some("Search Notion docs".to_owned()),
                input_schema_json: serde_json::json!({ "type": "object" }).to_string(),
                read_only_hint: Some(true),
                effective_policy: ToolPolicy::AutoReadOnly,
            },
            McpToolDescriptor {
                server_id: "notion".to_owned(),
                tool_name: "create_page".to_owned(),
                description: Some("Create Notion page".to_owned()),
                input_schema_json: serde_json::json!({ "type": "object" }).to_string(),
                read_only_hint: None,
                effective_policy: ToolPolicy::RequireApproval,
            },
        ],
        call_count: Arc::clone(&mcp_call_count),
        calls: Arc::new(Mutex::new(Vec::new())),
        seen_tokens: Arc::clone(&seen_tokens),
        fail_connect_with_token_leak: Arc::clone(&fail_connect),
        responder: Arc::new(|tool_name, args| {
            Ok(McpToolCallResult {
                summary_text: format!("Notion {tool_name} found Q4 SLA doc ({args})"),
                raw_json: serde_json::json!({ "title": "Q4 SLA" }).to_string(),
                is_error: false,
                duration_ms: 14,
            })
        }),
    });

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::new(AtomicBool::new(false)),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize_with_mcp_connector(
        paths.clone(),
        Arc::clone(&secrets),
        audio_backend,
        stt_factory,
        sink.clone(),
        connector,
    )
    .await
    .expect("init manager");

    // Reject URL with embedded userinfo credentials.
    let bad_url = manager
        .upsert_mcp_server(UpsertMcpServerInput {
            id: "bad-http".to_owned(),
            name: "Bad".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::StreamableHttp {
                url: "https://user:secretpass@mcp.example.com/rpc".to_owned(),
                auth_secret_ref: None,
            },
            auth_token: None,
        })
        .await;
    assert!(bad_url.is_err());

    // Upsert valid Streamable HTTP server with Bearer token stored only in SecretStore.
    let servers = manager
        .upsert_mcp_server(UpsertMcpServerInput {
            id: "notion".to_owned(),
            name: "Notion Workspace".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::StreamableHttp {
                url: "https://mcp.notion.example.com/v1".to_owned(),
                auth_secret_ref: Some("mcp_notion_bearer".to_owned()),
            },
            auth_token: Some(raw_bearer.to_owned()),
        })
        .await
        .expect("upsert notion");
    assert_eq!(servers.len(), 1);
    assert!(servers[0].has_auth_token);

    // Raw token MUST NEVER appear in DTOs, bootstrap state, or mcp_servers.json.
    let dto_json = serde_json::to_string(&servers).expect("ser servers");
    assert!(!dto_json.contains(raw_bearer));
    let boot = manager.bootstrap_state().await.expect("bootstrap");
    let boot_json = serde_json::to_string(&boot).expect("ser boot");
    assert!(!boot_json.contains(raw_bearer));
    let disk_json =
        std::fs::read_to_string(paths.mcp_servers_path()).expect("read mcp_servers.json");
    assert!(!disk_json.contains(raw_bearer));
    assert!(disk_json.contains("mcp_notion_bearer"));
    assert_eq!(
        secrets
            .get_secret("mcp_notion_bearer")
            .expect("secret lookup")
            .as_deref(),
        Some(raw_bearer)
    );

    // Test connection -> passes token from SecretStore and discovers tools with default-deny policy.
    let test_ok = manager.test_mcp_server("notion").await.expect("test mcp");
    assert!(test_ok.ok);
    assert_eq!(test_ok.state, McpServerStateDto::Connected);
    assert_eq!(test_ok.tool_count, 2);
    assert_eq!(
        seen_tokens.lock().expect("seen tokens").last().cloned(),
        Some(Some(raw_bearer.to_owned()))
    );
    let create_page = test_ok
        .tools
        .iter()
        .find(|t| t.tool_name == "create_page")
        .expect("create_page tool");
    assert_eq!(create_page.effective_policy, ToolPolicyDto::RequireApproval);

    // Error redaction: even if upstream transport error echoes token, test_mcp_server MUST redact it.
    fail_connect.store(true, Ordering::Release);
    let test_err = manager
        .test_mcp_server("notion")
        .await
        .expect("test mcp err result");
    assert!(!test_err.ok);
    let err_msg = test_err.error.expect("error message");
    assert!(
        !err_msg.contains(raw_bearer),
        "raw Bearer token leaked in test_mcp_server error: {err_msg}"
    );
    fail_connect.store(false, Ordering::Release);
    let _ = manager.test_mcp_server("notion").await.expect("reconnect");

    // Per-tool policy override persists to mcp_servers.json and updates pool immediately.
    let updated_server = manager
        .set_mcp_tool_policy(SetMcpToolPolicyInput {
            server_id: "notion".to_owned(),
            tool_name: "create_page".to_owned(),
            policy: ToolPolicyDto::Disabled,
        })
        .await
        .expect("set policy");
    assert_eq!(
        updated_server.tool_policies.get("create_page"),
        Some(&ToolPolicyDto::Disabled)
    );
    assert!(updated_server
        .tools
        .iter()
        .any(|t| t.tool_name == "create_page" && t.effective_policy == ToolPolicyDto::Disabled));

    // Disabled tool cannot be invoked in pre-call.
    let disabled_res = manager
        .run_pre_call_mcp_tool(RunPreCallMcpToolInput {
            server_id: "notion".to_owned(),
            tool_name: "create_page".to_owned(),
            arguments_json: "{}".to_owned(),
        })
        .await;
    assert!(disabled_res.is_err());

    // Pre-call MCP tool query executes cleanly and emits McpResultEvent with origin PreCall.
    let pre_record = manager
        .run_pre_call_mcp_tool(RunPreCallMcpToolInput {
            server_id: "notion".to_owned(),
            tool_name: "search_docs".to_owned(),
            arguments_json: "{\"query\":\"Q4 SLA\"}".to_owned(),
        })
        .await
        .expect("pre-call mcp");
    assert_eq!(pre_record.origin, McpInvocationOrigin::PreCall);
    assert_eq!(pre_record.status, McpInvocationStatus::Completed);
    assert!(pre_record
        .result_summary
        .as_deref()
        .unwrap_or_default()
        .contains("Q4 SLA"));
    assert!(sink.snapshot().iter().any(|ev| matches!(
        ev,
        SessionRuntimeEvent::McpResult(r) if r.record.id == pre_record.id
    )));

    // Starting a meeting persists staged pre-call MCP records to SQLite.
    let started = manager
        .start_meeting(StartMeetingRequest {
            title: "Pre-call MCP carryover".to_owned(),
            pre_call_brief: "Brief with Notion context".to_owned(),
            stt_mode: Some(SttMode::Local),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start meeting");
    let mid = started.active_meeting_id.expect("meeting id");
    let detail = manager.get_meeting_detail(&mid).await.expect("detail");
    assert!(detail
        .mcp_invocations
        .iter()
        .any(|r| r.id == pre_record.id && r.origin == McpInvocationOrigin::PreCall));
    let _ = manager.stop_meeting().await.expect("stop");

    // Deleting server removes config and clears stored Bearer secret.
    let after_del = manager
        .delete_mcp_server("notion")
        .await
        .expect("delete notion");
    assert!(after_del.is_empty());
    assert!(secrets
        .get_secret("mcp_notion_bearer")
        .expect("secret check")
        .is_none());
}

// ---------------------------------------------------------------------------
// Phase 4 Task P4-2 integration helpers & tests
// ---------------------------------------------------------------------------

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0_u32; 80];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0_u8; 20];
    for (idx, word) in h.iter().enumerate() {
        out[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn ws_accept_header(sec_ws_key: &str) -> String {
    let mut combined = String::with_capacity(sec_ws_key.len() + 36);
    combined.push_str(sec_ws_key.trim());
    combined.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(&sha1_digest(combined.as_bytes()))
}

async fn write_ws_server_frame(
    stream: &mut tokio::net::TcpStream,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(10);
    header.push(0x80 | (opcode & 0x0F));
    if payload.len() <= 125 {
        header.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        header.push(126);
        header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    stream.write_all(&header).await?;
    stream.write_all(payload).await?;
    stream.flush().await
}

async fn read_ws_client_frame(
    stream: &mut tokio::net::TcpStream,
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0_u8; 2];
    if let Err(err) = stream.read_exact(&mut head).await {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            return Ok(None);
        }
        return Err(err);
    }
    let opcode = head[0] & 0x0F;
    let masked = (head[1] & 0x80) != 0;
    let len_code = head[1] & 0x7F;
    let payload_len: usize = if len_code <= 125 {
        len_code as usize
    } else if len_code == 126 {
        let mut ext = [0_u8; 2];
        stream.read_exact(&mut ext).await?;
        u16::from_be_bytes(ext) as usize
    } else {
        let mut ext = [0_u8; 8];
        stream.read_exact(&mut ext).await?;
        u64::from_be_bytes(ext) as usize
    };
    let mut mask_key = [0_u8; 4];
    if masked {
        stream.read_exact(&mut mask_key).await?;
    }
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        stream.read_exact(&mut payload).await?;
    }
    if masked {
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask_key[idx % 4];
        }
    }
    Ok(Some((opcode, payload)))
}

fn pcm16_has_speech_energy(pcm16_le: &[u8]) -> bool {
    pcm16_le.as_chunks::<2>().0.iter().any(|&pair| {
        let sample = i16::from_le_bytes(pair);
        sample.saturating_abs() > 800
    })
}

async fn spawn_mock_deepgram_ws_server() -> std::io::Result<(
    String,
    Arc<Mutex<Vec<Option<String>>>>,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
)> {
    // Sanity-check RFC 6455 accept vector once.
    assert_eq!(
        ws_accept_header("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let seen_auth = Arc::new(Mutex::new(Vec::new()));
    let seen_auth_bg = Arc::clone(&seen_auth);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

    let handle = tokio::spawn(async move {
        let mut child_handles = Vec::new();
        loop {
            let accept_res = tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = listener.accept() => res,
            };
            let Ok((mut stream, _)) = accept_res else {
                break;
            };
            let auth_log = Arc::clone(&seen_auth_bg);
            let mut conn_shutdown = shutdown_rx.clone();
            let child = tokio::spawn(async move {
                let mut req_buf = Vec::new();
                let mut tmp = [0_u8; 2048];
                let header_end = loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    req_buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head_str = String::from_utf8_lossy(&req_buf[..header_end]);
                let mut ws_key = None;
                let mut auth_hdr = None;
                for line in head_str.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                            ws_key = Some(v.trim().to_owned());
                        } else if k.trim().eq_ignore_ascii_case("authorization") {
                            auth_hdr = Some(v.trim().to_owned());
                        }
                    }
                }
                let Some(key) = ws_key else {
                    return;
                };
                if let Ok(mut guard) = auth_log.lock() {
                    guard.push(auth_hdr);
                }
                let accept = ws_accept_header(&key);
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if stream.write_all(resp.as_bytes()).await.is_err() {
                    return;
                }

                let mut sent_cloud_transcript = false;
                loop {
                    let frame_res = tokio::select! {
                        _ = conn_shutdown.changed() => {
                            if *conn_shutdown.borrow() {
                                let _ = stream.shutdown().await;
                                break;
                            }
                            continue;
                        }
                        res = read_ws_client_frame(&mut stream) => res,
                    };
                    let Ok(Some((opcode, payload))) = frame_res else {
                        break;
                    };
                    match opcode {
                        0x02 => {
                            if !sent_cloud_transcript && pcm16_has_speech_energy(&payload) {
                                sent_cloud_transcript = true;
                                let partial = serde_json::json!({
                                    "type": "Results",
                                    "start": 0.1,
                                    "duration": 0.2,
                                    "is_final": false,
                                    "channel": {
                                        "alternatives": [{
                                            "transcript": "Cloud dang nhan dien"
                                        }]
                                    }
                                })
                                .to_string();
                                let _ =
                                    write_ws_server_frame(&mut stream, 0x01, partial.as_bytes())
                                        .await;

                                let final_msg = serde_json::json!({
                                    "type": "Results",
                                    "start": 0.1,
                                    "duration": 0.5,
                                    "is_final": true,
                                    "channel": {
                                        "alternatives": [{
                                            "transcript": "Cloud xin chao tu Deepgram Nova"
                                        }]
                                    }
                                })
                                .to_string();
                                let _ =
                                    write_ws_server_frame(&mut stream, 0x01, final_msg.as_bytes())
                                        .await;
                            }
                        }
                        0x08 => {
                            let _ = write_ws_server_frame(&mut stream, 0x08, &[]).await;
                            break;
                        }
                        0x09 => {
                            let _ = write_ws_server_frame(&mut stream, 0x0A, &payload).await;
                        }
                        _ => {}
                    }
                }
            });
            child_handles.push(child);
        }
        drop(listener);
        for child in child_handles {
            let _ = child.await;
        }
    });

    Ok((
        format!("ws://{addr}/v1/listen"),
        seen_auth,
        shutdown_tx,
        handle,
    ))
}

#[tokio::test]
async fn test_cloud_ws_stt_streaming_and_auto_fallback_to_local_mid_call() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());

    let (llm_url, llm_handle) = spawn_mock_llm_server().await.expect("mock llm");
    let (ws_url, seen_auth, ws_shutdown_tx, ws_server_handle) = spawn_mock_deepgram_ws_server()
        .await
        .expect("mock deepgram ws");

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let saw_local_audio = Arc::new(AtomicBool::new(false));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::clone(&saw_local_audio),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize(
        paths.clone(),
        Arc::clone(&secrets),
        audio_backend.clone(),
        stt_factory,
        sink.clone(),
    )
    .await
    .expect("init manager");
    manager.set_cloud_fallback_threshold_for_test(Duration::from_millis(150));

    // Reject insecure remote plaintext ws:// endpoint override.
    let mut bad_settings = make_test_settings(&paths, &llm_url);
    bad_settings.cloud_stt_endpoint_override = Some("ws://api.deepgram.com/v1/listen".to_owned());
    let bad_url_err = manager
        .save_settings(SaveAppSettingsInput {
            settings: bad_settings,
            fast_llm_api_key: None,
            strong_llm_api_key: None,
            cloud_stt_api_key: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(bad_url_err, AppError::InvalidInput(_)));

    // Starting CloudWs without an API key must fail cleanly with InvalidInput.
    let missing_key_err = manager
        .start_meeting(StartMeetingRequest {
            title: "Missing key".to_owned(),
            pre_call_brief: String::new(),
            stt_mode: Some(SttMode::CloudWs),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(missing_key_err, AppError::InvalidInput(_)));

    // Save valid CloudWs settings + API key exclusively in SecretStore.
    let raw_cloud_key = "dg-super-secret-cloud-stt-key-4242";
    let mut cloud_settings = make_test_settings(&paths, &llm_url);
    cloud_settings.stt_mode = SttMode::CloudWs;
    cloud_settings.cloud_stt_endpoint_override = Some(ws_url.clone());

    let saved = manager
        .save_settings(SaveAppSettingsInput {
            settings: cloud_settings,
            fast_llm_api_key: Some("sk-fast-p4".to_owned()),
            strong_llm_api_key: Some("sk-strong-p4".to_owned()),
            cloud_stt_api_key: Some(raw_cloud_key.to_owned()),
        })
        .await
        .expect("save cloud settings");
    assert!(saved.has_cloud_stt_api_key);
    assert_eq!(
        saved.cloud_stt_endpoint_override.as_deref(),
        Some(ws_url.as_str())
    );
    let persisted_settings_disk =
        std::fs::read_to_string(paths.settings_path()).expect("read settings.json");
    assert!(!persisted_settings_disk.contains(raw_cloud_key));

    // Start CloudWs meeting -> must start in CloudWs mode with no placeholder notice.
    let started = manager
        .start_meeting(StartMeetingRequest {
            title: "Cuoc hop Cloud WS + Auto-Fallback".to_owned(),
            pre_call_brief: "Kiem tra failover tu dong".to_owned(),
            stt_mode: Some(SttMode::CloudWs),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: None,
            non_commercial_license_accepted: None,
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start cloud ws meeting");
    assert_eq!(started.state, SessionState::Recording);
    assert_eq!(started.stt_mode, SttMode::CloudWs);
    assert!(started.fallback_notice.is_none());
    let meeting_id = started.active_meeting_id.clone().expect("meeting id");

    // Verify dual-channel connections sent Deepgram Authorization header.
    let auth_headers = seen_auth.lock().expect("auth lock").clone();
    assert!(
        auth_headers
            .iter()
            .any(|h| h.as_deref() == Some(&format!("Token {raw_cloud_key}"))),
        "expected Token auth header, got {auth_headers:?}"
    );

    // Push speech on You channel -> assert Cloud Deepgram transcript streams in.
    let speech_1 = sine_wave(440.0, 48_000, 9_600, 0.4);
    audio_backend.push_mock_samples(SpeakerChannel::You, &speech_1);

    let cloud_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let emitted = sink.snapshot();
        let has_cloud_final = emitted.iter().any(|ev| {
            matches!(
                ev,
                SessionRuntimeEvent::Transcript(t)
                    if t.segment.is_final
                        && t.segment.engine == "deepgram-nova"
                        && t.segment.text.contains("Cloud xin chao tu Deepgram Nova")
            )
        });
        if has_cloud_final {
            break;
        }
        assert!(
            tokio::time::Instant::now() < cloud_deadline,
            "timed out waiting for Cloud Deepgram transcript"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Abruptly kill the Cloud WS server mid-call -> trigger Auto-Fallback to Local STT!
    let _ = ws_shutdown_tx.send(true);
    let _ = ws_server_handle.await;

    let fallback_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let emitted = sink.snapshot();
        let saw_fallback_event = emitted.iter().any(|ev| {
            matches!(
                ev,
                SessionRuntimeEvent::SessionState(s)
                    if s.meeting_id.as_deref() == Some(meeting_id.as_str())
                        && s.stt_mode == SttMode::Local
                        && s.fallback_notice.is_some()
            )
        });
        if saw_fallback_event {
            break;
        }
        assert!(
            tokio::time::Instant::now() < fallback_deadline,
            "timed out waiting for SessionStateEvent failover to Local"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let snap_after_fallback = manager.session_snapshot();
    assert_eq!(snap_after_fallback.stt_mode, SttMode::Local);
    assert!(snap_after_fallback.fallback_notice.is_some());

    // Push fresh speech after failover -> Local STT must pick up seamlessly without interrupting capture.
    let speech_2 = sine_wave(520.0, 48_000, 9_600, 0.4);
    audio_backend.push_mock_samples(SpeakerChannel::You, &speech_2);

    let local_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let emitted = sink.snapshot();
        let has_local_final = emitted.iter().any(|ev| {
            matches!(
                ev,
                SessionRuntimeEvent::Transcript(t)
                    if t.segment.is_final
                        && t.segment.engine == "fake-stt"
                        && t.segment.text.contains("Xin chao quy khach hang doanh nghiep")
            )
        });
        if has_local_final {
            break;
        }
        assert!(
            tokio::time::Instant::now() < local_deadline,
            "timed out waiting for Local STT transcript after failover"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Stop meeting -> verify SQLite and Markdown contain BOTH Cloud and Local segments with unique segment_ids and zero secret leak.
    let detail = manager.stop_meeting().await.expect("stop meeting");
    assert_eq!(detail.meeting.status, SessionState::Completed);

    let cloud_segs: Vec<_> = detail
        .transcript
        .iter()
        .filter(|s| s.engine == "deepgram-nova")
        .collect();
    let local_segs: Vec<_> = detail
        .transcript
        .iter()
        .filter(|s| s.engine == "fake-stt")
        .collect();
    assert!(!cloud_segs.is_empty(), "expected persisted Cloud segments");
    assert!(!local_segs.is_empty(), "expected persisted Local segments");

    let mut unique_ids = std::collections::BTreeSet::new();
    for seg in &detail.transcript {
        assert!(
            unique_ids.insert(seg.segment_id),
            "segment_id collision detected across Cloud->Local failover: {}",
            seg.segment_id
        );
    }

    let exported = manager
        .export_markdown(&meeting_id, None)
        .await
        .expect("export markdown");
    assert!(exported
        .markdown
        .contains("Cloud xin chao tu Deepgram Nova"));
    assert!(exported
        .markdown
        .contains("Xin chao quy khach hang doanh nghiep"));
    assert!(!exported.markdown.contains('\u{00B7}'));
    assert!(!exported.markdown.contains(raw_cloud_key));

    let detail_json = serde_json::to_string(&detail).expect("ser detail");
    assert!(!detail_json.contains(raw_cloud_key));
    let events_dbg = format!("{:?}", sink.snapshot());
    assert!(
        !events_dbg.contains(raw_cloud_key),
        "raw cloud API key leaked in runtime events"
    );

    llm_handle.abort();
}

fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

async fn spawn_mock_model_http_server(
    files: Arc<BTreeMap<String, Vec<u8>>>,
    slow_path_prefix: Option<String>,
) -> std::io::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let table = Arc::clone(&files);
            let slow = slow_path_prefix.clone();
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");

                if let Some(body) = table.get(path) {
                    let is_slow = slow.as_deref().is_some_and(|p| path.starts_with(p));
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    if is_slow {
                        for chunk in body.chunks(64) {
                            if stream.write_all(chunk).await.is_err() {
                                return;
                            }
                            let _ = stream.flush().await;
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    } else {
                        let _ = stream.write_all(body).await;
                    }
                } else {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((format!("http://{addr}"), handle))
}

#[tokio::test]
async fn test_model_manager_ipc_download_verify_delete_and_license_gate() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());

    let mut served_files = BTreeMap::new();
    // MIT multi-file model: moonshine-streaming-tiny-vi (3 files)
    let enc_bytes = b"mock-moonshine-encoder-onnx-weights-v1".to_vec();
    let dec_bytes = b"mock-moonshine-decoder-onnx-weights-v1".to_vec();
    let tok_bytes = b"mock-moonshine-tokens-txt-v1".to_vec();
    served_files.insert(
        "/moonshine-streaming-tiny-vi/encoder_model.onnx".to_owned(),
        enc_bytes.clone(),
    );
    served_files.insert(
        "/moonshine-streaming-tiny-vi/decoder_model_merged.onnx".to_owned(),
        dec_bytes.clone(),
    );
    served_files.insert(
        "/moonshine-streaming-tiny-vi/tokens.txt".to_owned(),
        tok_bytes.clone(),
    );

    // Non-commercial opt-in model: zipformer-30m-rnnt-streaming-6000h (4 files)
    served_files.insert(
        "/zipformer-30m-rnnt-streaming-6000h/encoder.onnx".to_owned(),
        b"zipformer-enc".to_vec(),
    );
    served_files.insert(
        "/zipformer-30m-rnnt-streaming-6000h/decoder.onnx".to_owned(),
        b"zipformer-dec".to_vec(),
    );
    served_files.insert(
        "/zipformer-30m-rnnt-streaming-6000h/joiner.onnx".to_owned(),
        b"zipformer-join".to_vec(),
    );
    served_files.insert(
        "/zipformer-30m-rnnt-streaming-6000h/tokens.txt".to_owned(),
        b"zipformer-tok".to_vec(),
    );

    // Slow file for cooperative cancel_model_download test: silero-vad
    served_files.insert(
        "/silero-vad/silero_vad.onnx".to_owned(),
        vec![0xAB_u8; 4096],
    );

    let (base_url, http_handle) =
        spawn_mock_model_http_server(Arc::new(served_files), Some("/silero-vad/".to_owned()))
            .await
            .expect("mock model http server");

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::new(AtomicBool::new(false)),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = Arc::new(
        SessionManager::initialize(
            paths.clone(),
            Arc::clone(&secrets),
            audio_backend,
            stt_factory,
            sink.clone(),
        )
        .await
        .expect("init manager"),
    );
    manager
        .set_model_download_base_url_for_test(Some(base_url))
        .expect("set model base url");

    // 1. Non-commercial model MUST be blocked before license acceptance (touching neither disk nor network).
    let blocked = manager
        .download_model("zipformer-30m-rnnt-streaming-6000h")
        .await
        .unwrap_err();
    assert!(matches!(blocked, AppError::Stt(_)));
    assert!(!paths
        .models_dir
        .join("zipformer-30m-rnnt-streaming-6000h")
        .exists());

    // 2. MIT multi-file download emits multi-file ModelDownloadProgressEvent and verifies SHA-256.
    let downloaded = manager
        .download_model("moonshine-streaming-tiny-vi")
        .await
        .expect("download MIT model");
    assert!(downloaded.installed);
    assert!(downloaded.verified_sha256);
    assert!(downloaded.missing_files.is_empty());
    assert_eq!(
        downloaded.installed_bytes,
        (enc_bytes.len() + dec_bytes.len() + tok_bytes.len()) as u64
    );
    assert_eq!(
        downloaded
            .file_hashes
            .get("encoder_model.onnx")
            .map(String::as_str),
        Some(compute_sha256_hex(&enc_bytes).as_str())
    );
    assert_eq!(
        downloaded
            .file_hashes
            .get("decoder_model_merged.onnx")
            .map(String::as_str),
        Some(compute_sha256_hex(&dec_bytes).as_str())
    );
    assert_eq!(
        downloaded.file_hashes.get("tokens.txt").map(String::as_str),
        Some(compute_sha256_hex(&tok_bytes).as_str())
    );

    let progress_events: Vec<_> = sink
        .snapshot()
        .into_iter()
        .filter_map(|ev| match ev {
            SessionRuntimeEvent::ModelDownloadProgress(p)
                if p.model_id == "moonshine-streaming-tiny-vi" =>
            {
                Some(p)
            }
            _ => None,
        })
        .collect();
    assert!(
        progress_events
            .iter()
            .any(|p| p.file_index == 1 && p.file_count == 3),
        "expected file 1/3 progress event"
    );
    assert!(
        progress_events
            .iter()
            .any(|p| p.file_index == 3 && p.file_count == 3 && p.completed),
        "expected final 3/3 completed progress event"
    );
    assert!(progress_events
        .iter()
        .any(|p| p.overall_downloaded_bytes == downloaded.installed_bytes));

    // 3. Explicit verify_model returns verified SHA-256 digests and installed_bytes.
    let verified = manager
        .verify_model("moonshine-streaming-tiny-vi")
        .await
        .expect("verify model");
    assert!(verified.installed);
    assert!(verified.verified_sha256);
    assert_eq!(verified.file_hashes, downloaded.file_hashes);

    // 4. delete_model removes directory safely and reports installed: false.
    let after_delete = manager
        .delete_model("moonshine-streaming-tiny-vi")
        .await
        .expect("delete model");
    assert!(!after_delete.installed);
    assert_eq!(after_delete.installed_bytes, 0);
    assert!(!after_delete.verified_sha256);
    assert_eq!(after_delete.missing_files.len(), 3);
    assert!(!paths
        .models_dir
        .join("moonshine-streaming-tiny-vi")
        .exists());

    // 5. Cooperative cancel_model_download aborts in-flight slow download cleanly without leaving .download.tmp.
    let mgr_for_cancel = Arc::clone(&manager);
    let cancel_task =
        tokio::spawn(async move { mgr_for_cancel.download_model("silero-vad").await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(manager.cancel_model_download("silero-vad"));
    let cancel_res = cancel_task.await.expect("join cancel task");
    assert!(cancel_res.is_err());
    assert!(!paths
        .models_dir
        .join("silero-vad")
        .join("silero_vad.onnx.download.tmp")
        .exists());

    // 6. Accept non-commercial license -> opt-in Zipformer download succeeds.
    let mut updated_settings = manager.get_settings();
    updated_settings.non_commercial_license_accepted = true;
    manager
        .save_settings(SaveAppSettingsInput {
            settings: updated_settings,
            fast_llm_api_key: None,
            strong_llm_api_key: None,
            cloud_stt_api_key: None,
        })
        .await
        .expect("accept non-commercial license");

    let zipformer = manager
        .download_model("zipformer-30m-rnnt-streaming-6000h")
        .await
        .expect("download opt-in zipformer after license acceptance");
    assert!(zipformer.installed);
    assert!(zipformer.verified_sha256);
    assert_eq!(zipformer.file_hashes.len(), 4);

    http_handle.abort();
}

#[tokio::test]
async fn test_upsert_webhook_rejects_userinfo_url_without_mutating_secret_store() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::new(AtomicBool::new(false)),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize(
        paths,
        Arc::clone(&secrets),
        audio_backend,
        stt_factory,
        sink,
    )
    .await
    .expect("init manager");

    let err = manager
        .upsert_webhook_endpoint(UpsertWebhookInput {
            id: "wh-bad".to_owned(),
            name: "Bad URL".to_owned(),
            platform: "custom".to_owned(),
            url: "https://embedded_token@hooks.example.com/meeting".to_owned(),
            secret_ref: "webhook-wh-bad".to_owned(),
            enabled: true,
            auto_send_on_complete: true,
            secret: Some("should-never-be-stored".to_owned()),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Storage(_)));
    assert!(
        !secrets
            .has_secret("webhook-wh-bad")
            .expect("check secret store"),
        "invalid webhook URL must not mutate SecretStore"
    );
}

#[tokio::test]
async fn test_session_manager_shutdown_stops_preview_and_disconnects_mcp_pool() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::new(AtomicBool::new(false)),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let client_calls = Arc::new(AtomicUsize::new(0));
    let recorded_calls = Arc::new(Mutex::new(Vec::new()));
    let client = Arc::new(ScriptedMcpClient {
        tools: vec![McpToolDescriptor {
            server_id: "crm".to_owned(),
            tool_name: "ping".to_owned(),
            description: Some("Ping".to_owned()),
            input_schema_json: "{}".to_owned(),
            read_only_hint: Some(true),
            effective_policy: ToolPolicy::AutoReadOnly,
        }],
        call_count: Arc::clone(&client_calls),
        calls: Arc::clone(&recorded_calls),
        closed: AtomicBool::new(false),
        responder: Arc::new(|_, _| {
            Ok(McpToolCallResult {
                summary_text: "pong".to_owned(),
                raw_json: "{}".to_owned(),
                is_error: false,
                duration_ms: 1,
            })
        }),
    });

    struct DirectClientConnector(Arc<ScriptedMcpClient>);

    #[async_trait]
    impl McpConnector for DirectClientConnector {
        async fn connect(
            &self,
            _config: &McpServerConfig,
            _bearer_token: Option<&str>,
        ) -> Result<Arc<dyn McpTransportClient>, McpError> {
            Ok(Arc::clone(&self.0) as Arc<dyn McpTransportClient>)
        }
    }

    let connector = Arc::new(DirectClientConnector(Arc::clone(&client)));

    let manager = SessionManager::initialize_with_mcp_connector(
        paths,
        secrets,
        audio_backend,
        stt_factory,
        sink,
        connector,
    )
    .await
    .expect("init manager");

    manager
        .upsert_mcp_server(UpsertMcpServerInput {
            id: "crm".to_owned(),
            name: "CRM".to_owned(),
            enabled: true,
            default_tool_policy: None,
            tool_policies: BTreeMap::new(),
            transport: McpTransportInput::Stdio {
                command: "mock-crm".to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            auth_token: None,
        })
        .await
        .expect("upsert mcp");
    let test_res = manager.test_mcp_server("crm").await.expect("connect crm");
    assert!(test_res.ok);

    manager
        .start_audio_preview(None, None)
        .await
        .expect("start preview");

    manager.shutdown().await;

    assert!(
        client.closed.load(Ordering::SeqCst),
        "shutdown must gracefully close connected MCP clients"
    );
    let servers = manager.list_mcp_servers().await.expect("list mcp");
    assert_eq!(servers[0].state, McpServerStateDto::Disconnected);
}

#[tokio::test]
async fn test_session_manager_shutdown_during_active_and_paused_call_finalizes_wav_flushes_stt_and_recovers(
) {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::from_root(dir.path());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let audio_backend = Arc::new(MockAudioBackend::new(
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        AudioStreamFormat {
            sample_rate: 48_000,
            channels: 1,
        },
        48_000,
    ));
    let stt_factory: Arc<dyn SttProviderFactory> = Arc::new(FakeSttFactory {
        saw_audio: Arc::new(AtomicBool::new(false)),
    });
    let sink = Arc::new(RecordingEventSink::default());

    let manager = SessionManager::initialize(
        paths.clone(),
        Arc::clone(&secrets),
        Arc::clone(&audio_backend) as Arc<dyn audio_capture::AudioCaptureBackend>,
        Arc::clone(&stt_factory),
        Arc::clone(&sink) as Arc<dyn SessionEventSink>,
    )
    .await
    .expect("init manager");

    let snap = manager
        .start_meeting(StartMeetingRequest {
            title: "Shutdown WAV + Pause Recovery".to_owned(),
            pre_call_brief: "Verify clean WAV header and paused recovery".to_owned(),
            stt_mode: Some(SttMode::Local),
            language_mode: Some(LanguageMode::Vietnamese),
            vi_pipeline: Some(VietnameseLocalPipeline::MitMoonshineStreaming),
            non_commercial_license_accepted: Some(false),
            input_device_id: None,
            output_device_id: None,
        })
        .await
        .expect("start meeting");
    let meeting_id = snap.active_meeting_id.expect("active meeting id");

    // Push synthetic audio so StereoWavRecorder writes samples and STT receives signal.
    let tone = vec![0.25_f32; 4_800];
    audio_backend.push_mock_samples(SpeakerChannel::You, &tone);
    audio_backend.push_mock_samples(SpeakerChannel::Them, &tone);
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Pause before closing app to test BOTH active teardown and paused crash recovery.
    let paused_snap = manager.pause_meeting().await.expect("pause meeting");
    assert_eq!(paused_snap.state, SessionState::Paused);

    manager.shutdown().await;
    assert!(
        manager.session_snapshot().active_meeting_id.is_none(),
        "shutdown must tear down active session handle"
    );

    // 1) Stereo WAV recording on disk must have a finalized RIFF/WAVE header with non-zero data.
    let wav_path = paths.recordings_dir.join(format!("{meeting_id}.wav"));
    let wav_bytes = std::fs::read(&wav_path).expect("read finalized wav");
    assert!(
        wav_bytes.len() > 44,
        "WAV file must contain header + PCM data"
    );
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    let riff_size = u32::from_le_bytes([wav_bytes[4], wav_bytes[5], wav_bytes[6], wav_bytes[7]]);
    assert_eq!(
        usize::try_from(riff_size).expect("u32->usize") + 8,
        wav_bytes.len(),
        "RIFF chunk size must be finalized to match file length"
    );
    let data_size =
        u32::from_le_bytes([wav_bytes[40], wav_bytes[41], wav_bytes[42], wav_bytes[43]]);
    assert!(data_size > 0, "WAV data chunk size must be finalized > 0");

    // 2) Trailing STT segment emitted on stt.stop() must have been flushed into SQLite.
    let detail = manager
        .get_meeting_detail(&meeting_id)
        .await
        .expect("load meeting detail");
    assert!(
        detail
            .transcript
            .iter()
            .any(|seg| seg.text.contains("Chung toi muon nhan bao gia goi Pro")),
        "trailing STT utterance from stop() must be persisted on shutdown: {:?}",
        detail.transcript
    );

    // 3) Restarting SessionManager must recover the interrupted paused meeting automatically.
    let restarted = SessionManager::initialize(paths, secrets, audio_backend, stt_factory, sink)
        .await
        .expect("re-init manager");
    let boot = restarted.bootstrap_state().await.expect("bootstrap");
    assert_eq!(boot.session.state, SessionState::Recovered);
    assert_eq!(boot.session.recovered_meetings.len(), 1);
    assert_eq!(boot.session.recovered_meetings[0].id, meeting_id);
    assert_eq!(
        boot.session.recovered_meetings[0].status,
        SessionState::Recovered
    );
}
