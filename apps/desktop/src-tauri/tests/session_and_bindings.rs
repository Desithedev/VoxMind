use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use audio_capture::{AudioStreamFormat, MockAudioBackend};
use call_agent_desktop_lib::{
    export_typescript_bindings, AppError, AppPaths, AppSettingsDto, LlmProfileDto,
    LlmProviderKindDto, SaveAppSettingsInput, SessionEventSink, SessionManager,
    SessionRuntimeEvent, StartMeetingRequest, SttProviderFactory, UpsertWebhookInput,
};
use core_types::{
    LanguageMode, SessionState, SpeakerChannel, SttMode, TranscriptEvent, VietnameseLocalPipeline,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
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
        "saveSettings",
        "listAudioDevices",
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
        "has_api_key: boolean",
        "has_secret: boolean",
    ] {
        assert!(
            ts.contains(symbol),
            "generated bindings.ts missing expected symbol `{symbol}`"
        );
    }
}
