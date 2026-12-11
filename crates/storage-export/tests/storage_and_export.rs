use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use core_types::{
    ActionItem, CoachingCard, CoachingCardKind, KeyPointItem, LanguageMode, McpInvocationOrigin,
    McpInvocationRecord, McpInvocationStatus, MeetingMetrics, SessionState, SpeakerChannel,
    SttMode, SummaryDocument, TranscriptEvent,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::Row;
use storage_export::{
    compute_hmac_signature, export_meeting_markdown, export_meeting_markdown_to_file,
    render_meeting_markdown, sanitize_windows_filename, KeyringSecretStore, MeetingDetail,
    MeetingRecord, MeetingRepository, MemorySecretStore, NewMeeting, SecretStore, StorageError,
    WebhookDeliveryStatus, WebhookDispatcher, WebhookEndpoint, WebhookPayload,
};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
struct MockServerConfig {
    status_code: u16,
    status_text: String,
    body: String,
}

async fn spawn_mock_webhook_server(
    config: Arc<Mutex<MockServerConfig>>,
) -> std::io::Result<(
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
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
            let cfg = Arc::clone(&config);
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
                    let mut lines = head_str.lines();
                    let request_line = lines.next().unwrap_or_default();
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    let mut headers = BTreeMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let body_end = (end + content_length).min(buf.len());
                    let body = buf[end..body_end].to_vec();
                    if let Ok(mut guard) = cap.lock() {
                        guard.push(CapturedRequest {
                            method,
                            path,
                            headers,
                            body,
                        });
                    }
                }

                let response_cfg = cfg.lock().map(|g| g.clone()).unwrap_or(MockServerConfig {
                    status_code: 500,
                    status_text: "Internal Server Error".to_owned(),
                    body: "lock error".to_owned(),
                });
                let resp = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_cfg.status_code,
                    response_cfg.status_text,
                    response_cfg.body.len(),
                    response_cfg.body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    Ok((format!("http://{addr}/webhook"), captured, handle))
}

fn sample_metrics() -> MeetingMetrics {
    MeetingMetrics {
        you_talk_ms: 42_000,
        them_talk_ms: 58_000,
        you_ratio: 0.42,
        you_wpm: 132,
        them_wpm: 145,
        overlap_count: 2,
        monologue_alert_active: false,
        current_monologue_secs: 18,
    }
}

fn sample_summary() -> SummaryDocument {
    SummaryDocument {
        narrative_overview: "Cuộc họp rà soát hợp đồng Q4 và chốt mốc triển khai.".to_owned(),
        key_points: vec![
            KeyPointItem {
                timestamp_ms: 15_000,
                text: "Khách hàng yêu cầu bản báo giá chi tiết gói Enterprise.".to_owned(),
            },
            KeyPointItem {
                timestamp_ms: 95_000,
                text: "Thống nhất mốc thử nghiệm tuần sau.".to_owned(),
            },
        ],
        action_items: vec![
            ActionItem {
                owner: SpeakerChannel::You,
                description: "Gửi hợp đồng bản thảo và báo giá".to_owned(),
                due_date: Some("2026-12-12".to_owned()),
                priority: "high".to_owned(),
            },
            ActionItem {
                owner: SpeakerChannel::Them,
                description: "Phản hồi danh sách nhân sự UAT".to_owned(),
                due_date: None,
                priority: "medium".to_owned(),
            },
        ],
    }
}

#[tokio::test]
async fn test_sqlite_wal_foreign_keys_and_crud_roundtrip() {
    let dir = tempdir().expect("create temp dir");
    let db_path = dir.path().join("data").join("meetings.db");

    let repo = MeetingRepository::connect(&db_path)
        .await
        .expect("connect sqlite db");

    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
        .fetch_one(repo.pool())
        .await
        .expect("query journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous;")
        .fetch_one(repo.pool())
        .await
        .expect("query synchronous");
    assert_eq!(synchronous, 1);

    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys;")
        .fetch_one(repo.pool())
        .await
        .expect("query foreign_keys");
    assert_eq!(foreign_keys, 1);

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name ASC;",
    )
    .fetch_all(repo.pool())
    .await
    .expect("list tables");

    for expected in [
        "meetings",
        "transcript_segments",
        "live_insights",
        "mcp_invocations",
        "meeting_summaries",
        "webhook_endpoints",
        "webhook_outbox",
        "meetings_fts",
    ] {
        assert!(
            tables.iter().any(|t| t == expected),
            "missing table {expected} in {tables:?}"
        );
    }

    // Foreign key constraint must reject orphan segments
    let orphan_err = repo
        .append_final_segment(&TranscriptEvent {
            session_id: "nonexistent-meeting".to_owned(),
            segment_id: 1,
            channel: SpeakerChannel::You,
            text: "orphan".to_owned(),
            is_final: true,
            start_ms: 0,
            end_ms: 1000,
            language: "vi".to_owned(),
            engine: "moonshine-streaming-vi".to_owned(),
        })
        .await;
    assert!(orphan_err.is_err(), "FK should reject orphan segment");

    let created = repo
        .create_meeting(NewMeeting {
            id: "mtg-001".to_owned(),
            title: "Trao đổi triển khai Q4".to_owned(),
            started_at: 1_765_256_400_000,
            stt_mode: SttMode::Local,
            language_mode: LanguageMode::Vietnamese,
            audio_path: Some("recordings/mtg-001.wav".to_owned()),
            pre_call_brief: "Chuẩn bị báo giá Enterprise".to_owned(),
        })
        .await
        .expect("create meeting");
    assert_eq!(created.status, SessionState::Recording);

    // Interim non-final event must NOT be stored
    repo.append_final_segment(&TranscriptEvent {
        session_id: "mtg-001".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::You,
        text: "bản nháp tạm".to_owned(),
        is_final: false,
        start_ms: 1_000,
        end_ms: 1_500,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    })
    .await
    .expect("ignore interim segment");

    let seg1 = TranscriptEvent {
        session_id: "mtg-001".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::You,
        text: "Chào anh, mình trao đổi về gói Enterprise nhé.".to_owned(),
        is_final: true,
        start_ms: 1_000,
        end_ms: 4_500,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    };
    let seg2 = TranscriptEvent {
        session_id: "mtg-001".to_owned(),
        segment_id: 2,
        channel: SpeakerChannel::Them,
        text: "Bên mình cần xem bảng giá và SLA cam kết.".to_owned(),
        is_final: true,
        start_ms: 5_000,
        end_ms: 9_000,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    };
    repo.append_final_segment(&seg1).await.expect("append seg1");
    repo.append_final_segment(&seg2).await.expect("append seg2");

    let mcp = McpInvocationRecord {
        id: "mcp-1".to_owned(),
        origin: McpInvocationOrigin::AutoLive,
        parent_ask_id: None,
        server_id: "crm".to_owned(),
        tool_name: "lookup_pricing".to_owned(),
        arguments_json: r#"{"tier":"enterprise"}"#.to_owned(),
        status: McpInvocationStatus::AutoRunning,
        result_summary: None,
        raw_result_json: None,
        duration_ms: 0,
        created_at_ms: 6_000,
    };
    repo.save_mcp_invocation("mtg-001", &mcp)
        .await
        .expect("insert mcp");

    let mcp_done = McpInvocationRecord {
        status: McpInvocationStatus::Completed,
        result_summary: Some("Gói Enterprise 499 USD/tháng, SLA 99.9%".to_owned()),
        raw_result_json: Some(r#"{"price":499,"sla":"99.9%"}"#.to_owned()),
        duration_ms: 210,
        ..mcp
    };
    repo.save_mcp_invocation("mtg-001", &mcp_done)
        .await
        .expect("update mcp");

    let card = CoachingCard {
        id: "card-1".to_owned(),
        kind: CoachingCardKind::SuggestedReply,
        title: "Đề xuất trả lời về SLA".to_owned(),
        content: "Xác nhận SLA 99.9% và giá 499 USD/tháng từ CRM.".to_owned(),
        source_mcp_invocation_ids: vec!["mcp-1".to_owned()],
        created_at_ms: 6_500,
        triggered_by_segment_id: Some(2),
    };
    repo.save_live_insight("mtg-001", &card)
        .await
        .expect("save coaching card");

    let metrics = sample_metrics();
    repo.finalize_meeting(
        "mtg-001",
        SessionState::Completed,
        1_765_256_500_000,
        100_000,
        Some(&metrics),
    )
    .await
    .expect("finalize meeting");

    let summary = sample_summary();
    repo.save_summary("mtg-001", &summary, "gpt-4o", 1_765_256_505_000)
        .await
        .expect("save summary");

    let meetings = repo.list_meetings(20, 0).await.expect("list meetings");
    assert_eq!(meetings.len(), 1);
    assert_eq!(meetings[0].status, SessionState::Completed);

    let detail = repo
        .get_meeting_detail("mtg-001")
        .await
        .expect("get detail");
    assert_eq!(detail.meeting.duration_ms, 100_000);
    assert_eq!(detail.meeting.metrics, Some(metrics));
    assert_eq!(detail.transcript, vec![seg1, seg2]);
    assert_eq!(detail.live_insights, vec![card]);
    assert_eq!(detail.mcp_invocations, vec![mcp_done]);
    assert_eq!(detail.summary, Some(summary));
    assert_eq!(detail.summary_model_used.as_deref(), Some("gpt-4o"));
}

#[tokio::test]
async fn test_fts5_search_sanitizes_operators_and_matches_vietnamese() {
    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");

    repo.create_meeting(NewMeeting {
        id: "vn-1".to_owned(),
        title: "Đàm phán hợp đồng Enterprise".to_owned(),
        started_at: 1_765_256_400_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::Vietnamese,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create vn-1");

    repo.append_final_segment(&TranscriptEvent {
        session_id: "vn-1".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::Them,
        text: "Khách hàng cần báo giá tiếng Việt cho 200 tài khoản.".to_owned(),
        is_final: true,
        start_ms: 1_000,
        end_ms: 4_000,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    })
    .await
    .expect("append vn-1 seg");

    repo.save_summary(
        "vn-1",
        &SummaryDocument {
            narrative_overview: "Thống nhất lộ trình nghiệm thu và ký kết hợp đồng.".to_owned(),
            key_points: vec![],
            action_items: vec![],
        },
        "claude-sonnet",
        1_765_256_450_000,
    )
    .await
    .expect("save vn-1 summary");

    repo.create_meeting(NewMeeting {
        id: "en-2".to_owned(),
        title: "Architecture Latency Review".to_owned(),
        started_at: 1_765_256_300_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::English,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create en-2");

    repo.append_final_segment(&TranscriptEvent {
        session_id: "en-2".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::You,
        text: "Throughput stays stable under heavy load.".to_owned(),
        is_final: true,
        start_ms: 500,
        end_ms: 2_000,
        language: "en".to_owned(),
        engine: "whisper-small-en".to_owned(),
    })
    .await
    .expect("append en-2 seg");

    // Vietnamese with diacritics across title, transcript, summary
    let hits_title = repo
        .search_meetings_fts("hợp đồng", 10)
        .await
        .expect("search Vietnamese title");
    assert_eq!(hits_title.len(), 1);
    assert_eq!(hits_title[0].meeting.id, "vn-1");

    let hits_transcript = repo
        .search_meetings_fts("báo giá tiếng Việt", 10)
        .await
        .expect("search Vietnamese transcript");
    assert_eq!(hits_transcript.len(), 1);
    assert_eq!(hits_transcript[0].meeting.id, "vn-1");

    let hits_summary = repo
        .search_meetings_fts("nghiệm thu", 10)
        .await
        .expect("search Vietnamese summary");
    assert_eq!(hits_summary.len(), 1);
    assert_eq!(hits_summary[0].meeting.id, "vn-1");

    // Dangerous FTS5 operators, unbalanced quotes, wildcards, empty strings must NEVER error
    let hostile_queries = [
        "",
        "   ",
        "\"",
        "\"\"\"",
        "*",
        "***",
        "-",
        "---",
        "NEAR",
        "OR",
        "AND",
        "NOT",
        "title:hack OR (1=1) NEAR/2 -missing*",
        "\"báo giá\"* NEAR OR -lỗi",
        "\"hợp đồng",
        "\"\"\"tiếng Việt\"\"\" *",
        "hợp\0đồng",
    ];
    for q in hostile_queries {
        let res = repo.search_meetings_fts(q, 10).await;
        assert!(
            res.is_ok(),
            "query `{q}` must not fail FTS5 syntax: {res:?}"
        );
    }

    let zero_limit = repo
        .search_meetings_fts("hợp đồng", 0)
        .await
        .expect("limit 0 returns empty");
    assert!(zero_limit.is_empty());

    let wildcard_wrapped = repo
        .search_meetings_fts("\"tiếng Việt\"*", 10)
        .await
        .expect("quoted wildcard Vietnamese query");
    assert_eq!(wildcard_wrapped.len(), 1);
    assert_eq!(wildcard_wrapped[0].meeting.id, "vn-1");
}

#[tokio::test]
async fn test_crash_recovery_marks_stale_recording_sessions_as_recovered() {
    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");

    repo.create_meeting(NewMeeting {
        id: "crash-1".to_owned(),
        title: "Crashed Meeting 1".to_owned(),
        started_at: 1_765_256_100_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::Vietnamese,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create crash-1");
    repo.append_final_segment(&TranscriptEvent {
        session_id: "crash-1".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::You,
        text: "Đoạn đã lưu trước khi crash.".to_owned(),
        is_final: true,
        start_ms: 0,
        end_ms: 2_000,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    })
    .await
    .expect("append crash-1 segment");

    repo.create_meeting(NewMeeting {
        id: "clean-2".to_owned(),
        title: "Finished Meeting".to_owned(),
        started_at: 1_765_256_200_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::English,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create clean-2");
    repo.finalize_meeting(
        "clean-2",
        SessionState::Completed,
        1_765_256_250_000,
        50_000,
        None,
    )
    .await
    .expect("finalize clean-2");

    let recovered = repo
        .recover_crashed_meetings()
        .await
        .expect("recover crashed");
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, "crash-1");
    assert_eq!(recovered[0].status, SessionState::Recovered);

    let detail = repo
        .get_meeting_detail("crash-1")
        .await
        .expect("load crash-1");
    assert_eq!(detail.meeting.status, SessionState::Recovered);
    assert_eq!(detail.transcript.len(), 1);

    let clean_detail = repo
        .get_meeting_detail("clean-2")
        .await
        .expect("load clean-2");
    assert_eq!(clean_detail.meeting.status, SessionState::Completed);

    // Running recovery again returns empty
    let second_pass = repo
        .recover_crashed_meetings()
        .await
        .expect("second recovery pass");
    assert!(second_pass.is_empty());
}

#[tokio::test]
async fn test_webhook_secret_never_persisted_in_sqlite_or_errors() {
    let secret_value = "whsec_live_ultra_secret_token_88421";
    let secret_ref = "webhook/ep-n8n-prod";

    let server_cfg = Arc::new(Mutex::new(MockServerConfig {
        status_code: 500,
        status_text: "Internal Server Error".to_owned(),
        body: format!("downstream echo leaked {secret_value}"),
    }));
    let (url, _captured, server_handle) = spawn_mock_webhook_server(Arc::clone(&server_cfg))
        .await
        .expect("spawn mock webhook server");

    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");
    let secrets = MemorySecretStore::new();
    secrets
        .set_secret(secret_ref, secret_value)
        .expect("store secret in memory secret store");

    repo.create_meeting(NewMeeting {
        id: "m-sec".to_owned(),
        title: "Security Audit Meeting".to_owned(),
        started_at: 1_765_256_400_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::Vietnamese,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create meeting");

    let endpoint = WebhookEndpoint {
        id: "ep-1".to_owned(),
        name: "n8n".to_owned(),
        platform: "n8n".to_owned(),
        url,
        secret_ref: secret_ref.to_owned(),
        enabled: true,
        auto_send_on_complete: true,
    };
    repo.upsert_webhook_endpoint(&endpoint)
        .await
        .expect("upsert webhook endpoint");

    let detail = repo.get_meeting_detail("m-sec").await.expect("get detail");
    let payload = WebhookPayload::from_detail(&detail);
    let outbox_id = repo
        .enqueue_webhook("m-sec", "ep-1", &payload, 1_765_256_405_000)
        .await
        .expect("enqueue webhook");

    let dispatcher =
        WebhookDispatcher::new(repo.clone(), Arc::new(secrets.clone())).expect("create dispatcher");
    dispatcher
        .dispatch_due_once(1_765_256_405_000)
        .await
        .expect("dispatch due once");

    let outbox_items = repo
        .list_outbox_for_meeting("m-sec")
        .await
        .expect("list outbox");
    assert_eq!(outbox_items.len(), 1);
    assert_eq!(outbox_items[0].id, outbox_id);
    let last_err = outbox_items[0]
        .last_error
        .as_deref()
        .expect("last_error recorded");
    assert!(
        !last_err.contains(secret_value),
        "last_error leaked secret: {last_err}"
    );
    assert!(last_err.contains("[redacted]"));

    // Scan ALL SQLite tables for any occurrence of raw secret
    let endpoints_rows =
        sqlx::query("SELECT id, name, platform, url, secret_ref FROM webhook_endpoints")
            .fetch_all(repo.pool())
            .await
            .expect("query endpoints");
    for row in endpoints_rows {
        for idx in 0..5 {
            let val: String = row.get(idx);
            assert!(!val.contains(secret_value), "endpoint column leaked secret");
        }
    }

    let outbox_rows = sqlx::query("SELECT id, payload_json, last_error FROM webhook_outbox")
        .fetch_all(repo.pool())
        .await
        .expect("query outbox");
    for row in outbox_rows {
        let id: String = row.get(0);
        let payload_json: String = row.get(1);
        let last_err_col: Option<String> = row.get(2);
        assert!(!id.contains(secret_value));
        assert!(!payload_json.contains(secret_value));
        if let Some(err) = last_err_col {
            assert!(!err.contains(secret_value));
        }
    }

    // Debug output of secret store must never dump raw secret values
    let debug_store = format!("{secrets:?}");
    assert!(!debug_store.contains(secret_value));

    // Missing secret error must never expose secrets and fails cleanly
    let empty_secrets = MemorySecretStore::new();
    let missing_dispatcher = WebhookDispatcher::new(repo.clone(), Arc::new(empty_secrets))
        .expect("create missing dispatcher");
    missing_dispatcher
        .dispatch_due_once(1_765_256_410_000)
        .await
        .expect("dispatch handles missing secret safely");

    // Invalid URL scheme rejected
    let bad_endpoint = WebhookEndpoint {
        id: "ep-bad".to_owned(),
        name: "bad".to_owned(),
        platform: "custom".to_owned(),
        url: "file:///C:/Windows/win.ini".to_owned(),
        secret_ref: "webhook/bad".to_owned(),
        enabled: true,
        auto_send_on_complete: false,
    };
    let bad_res = repo.upsert_webhook_endpoint(&bad_endpoint).await;
    assert!(matches!(bad_res, Err(StorageError::InvalidUrl(_))));

    server_handle.abort();
}

#[tokio::test]
async fn test_webhook_hmac_signing_backoff_schedule_max_attempts_and_manual_retry() {
    let secret = "test-hmac-signing-key-2026";
    let secret_ref = "webhook/ep-backoff";

    let server_cfg = Arc::new(Mutex::new(MockServerConfig {
        status_code: 503,
        status_text: "Service Unavailable".to_owned(),
        body: "retry later".to_owned(),
    }));
    let (url, captured, server_handle) = spawn_mock_webhook_server(Arc::clone(&server_cfg))
        .await
        .expect("spawn mock webhook server");

    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");
    let secrets = Arc::new(MemorySecretStore::new());
    secrets.set_secret(secret_ref, secret).expect("set secret");

    repo.create_meeting(NewMeeting {
        id: "m-wh".to_owned(),
        title: "Webhook Retry Test".to_owned(),
        started_at: 1_765_256_400_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::Vietnamese,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create meeting");
    repo.append_final_segment(&TranscriptEvent {
        session_id: "m-wh".to_owned(),
        segment_id: 1,
        channel: SpeakerChannel::You,
        text: "Kiểm tra gửi webhook".to_owned(),
        is_final: true,
        start_ms: 0,
        end_ms: 1_000,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    })
    .await
    .expect("append segment");
    repo.finalize_meeting(
        "m-wh",
        SessionState::Completed,
        1_765_256_460_000,
        60_000,
        Some(&sample_metrics()),
    )
    .await
    .expect("finalize meeting");
    repo.save_summary("m-wh", &sample_summary(), "gpt-4o", 1_765_256_461_000)
        .await
        .expect("save summary");

    repo.upsert_webhook_endpoint(&WebhookEndpoint {
        id: "ep-backoff".to_owned(),
        name: "Zapier".to_owned(),
        platform: "zapier".to_owned(),
        url,
        secret_ref: secret_ref.to_owned(),
        enabled: true,
        auto_send_on_complete: true,
    })
    .await
    .expect("upsert endpoint");

    let detail = repo.get_meeting_detail("m-wh").await.expect("get detail");
    let payload = WebhookPayload::from_detail(&detail);
    let mut now_ms = 10_000_000_i64;
    let outbox_id = repo
        .enqueue_webhook("m-wh", "ep-backoff", &payload, now_ms)
        .await
        .expect("enqueue webhook");

    let dispatcher = WebhookDispatcher::new(repo.clone(), secrets).expect("create dispatcher");

    // Verify exact backoff schedule [5, 30, 120, 600, 3600]s across 5 attempts -> Failed
    let expected_backoffs_ms = [5_000_i64, 30_000, 120_000, 600_000, 3_600_000];
    for (idx, delay_ms) in expected_backoffs_ms.iter().enumerate() {
        // Before due time, dispatch must skip
        if idx > 0 {
            let early = dispatcher
                .dispatch_due_once(now_ms - 1)
                .await
                .expect("early dispatch");
            assert_eq!(early.attempted, 0);
        }

        let summary = dispatcher
            .dispatch_due_once(now_ms)
            .await
            .expect("dispatch attempt");
        assert_eq!(summary.attempted, 1);

        let items = repo.list_outbox_for_meeting("m-wh").await.expect("outbox");
        assert_eq!(items[0].attempt_count, (idx + 1) as u32);
        assert_eq!(items[0].next_retry_at, now_ms + delay_ms);
        if idx < 4 {
            assert_eq!(items[0].status, WebhookDeliveryStatus::Pending);
        } else {
            assert_eq!(items[0].status, WebhookDeliveryStatus::Failed);
        }
        now_ms += delay_ms;
    }

    // Even far in the future, a Failed item is not auto-retried
    let no_more = dispatcher
        .dispatch_due_once(now_ms + 10_000_000)
        .await
        .expect("skip failed item");
    assert_eq!(no_more.attempted, 0);

    // Switch mock server to 200 OK and trigger manual retry
    {
        let mut cfg = server_cfg.lock().expect("lock cfg");
        cfg.status_code = 200;
        cfg.status_text = "OK".to_owned();
        cfg.body = "accepted".to_owned();
    }

    let retried = dispatcher
        .retry_outbox_item(&outbox_id, now_ms + 100)
        .await
        .expect("manual retry");
    assert_eq!(retried.status, WebhookDeliveryStatus::Delivered);
    assert!(retried.last_error.is_none());

    let requests = captured.lock().expect("lock captured").clone();
    assert_eq!(requests.len(), 6);
    let last_req = requests.last().expect("last request");
    assert_eq!(last_req.method, "POST");
    assert_eq!(last_req.path, "/webhook");
    assert_eq!(
        last_req
            .headers
            .get("x-callagent-event")
            .map(String::as_str),
        Some("meeting.completed")
    );

    // Verify HMAC-SHA256 signature independently against exact request body bytes
    let sig_header = last_req
        .headers
        .get("x-callagent-signature")
        .expect("signature header");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(&last_req.body);
    let digest = mac.finalize().into_bytes();
    let expected_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let expected_sig = format!("sha256={expected_hex}");
    assert_eq!(sig_header, &expected_sig);
    assert_eq!(
        sig_header,
        &compute_hmac_signature(secret, &last_req.body).expect("compute_hmac_signature")
    );

    let parsed_payload: WebhookPayload =
        serde_json::from_slice(&last_req.body).expect("parse webhook JSON payload");
    assert_eq!(parsed_payload.meeting_id, "m-wh");
    assert_eq!(parsed_payload.transcript.len(), 1);
    assert!(parsed_payload.summary.is_some());

    server_handle.abort();
}

#[test]
fn test_markdown_export_sanitizes_windows_filename_and_blocks_traversal() {
    let dir = tempdir().expect("create temp dir");
    let export_dir = dir.path().join("exports");
    let canonical_export_dir = {
        std::fs::create_dir_all(&export_dir).expect("create export dir");
        std::fs::canonicalize(&export_dir).expect("canonicalize export dir")
    };

    // Reserved Windows device names & traversal strings sanitized cleanly
    for reserved in [
        "CON",
        "con",
        "PRN",
        "AUX",
        "NUL",
        "COM1",
        "COM9",
        "LPT1",
        "LPT9",
        "CON.md",
        "NUL.",
        "../../CON:*?<>|\\",
        "",
    ] {
        let safe = sanitize_windows_filename(reserved);
        assert!(!safe.is_empty(), "sanitized name must not be empty");
        assert!(!safe.contains(".."));
        for forbidden in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
            assert!(
                !safe.contains(forbidden),
                "forbidden char `{forbidden}` remained in `{safe}`"
            );
        }
        let stem = safe.split('.').next().unwrap_or(&safe).to_ascii_uppercase();
        assert!(
            ![
                "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
                "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
                "LPT9",
            ]
            .contains(&stem.as_str()),
            "reserved device stem `{stem}` survived in `{safe}`"
        );
    }

    let nasty_titles = [
        "../../etc/passwd: *?<>|",
        "..\\..\\Windows\\System32\\CON",
        "CON",
        "NUL",
        "Báo giá Q4: khách hàng *VIP* | <2026>",
    ];

    for (idx, title) in nasty_titles.iter().enumerate() {
        let detail = MeetingDetail {
            meeting: MeetingRecord {
                id: format!("mtg-{idx}"),
                title: (*title).to_owned(),
                started_at: 1_765_256_400_000 + (idx as i64) * 60_000,
                ended_at: Some(1_765_256_460_000),
                duration_ms: 60_000,
                status: SessionState::Completed,
                stt_mode: SttMode::Local,
                language_mode: LanguageMode::Vietnamese,
                audio_path: None,
                pre_call_brief: String::new(),
                metrics: Some(sample_metrics()),
            },
            transcript: vec![TranscriptEvent {
                session_id: format!("mtg-{idx}"),
                segment_id: 1,
                channel: SpeakerChannel::You,
                text: "Nội dung kiểm thử xuất Markdown.".to_owned(),
                is_final: true,
                start_ms: 5_000,
                end_ms: 8_000,
                language: "vi".to_owned(),
                engine: "moonshine-streaming-vi".to_owned(),
            }],
            live_insights: vec![],
            mcp_invocations: vec![],
            summary: Some(sample_summary()),
            summary_model_used: Some("gpt-4o".to_owned()),
            summary_updated_at: Some(1_765_256_465_000),
        };

        let out_path =
            export_meeting_markdown(&detail, &export_dir).expect("export markdown safely");
        let canonical_out = std::fs::canonicalize(&out_path).expect("canonicalize output");
        assert!(
            canonical_out.starts_with(&canonical_export_dir),
            "escaped export dir: {}",
            canonical_out.display()
        );
        assert_eq!(
            canonical_out.parent(),
            Some(canonical_export_dir.as_path()),
            "must write directly inside export_dir"
        );
        let file_name = canonical_out
            .file_name()
            .and_then(|s| s.to_str())
            .expect("utf-8 filename");
        assert!(file_name.ends_with(".md"));
        assert!(!file_name.contains(".."));

        let content = std::fs::read_to_string(&canonical_out).expect("read exported markdown");
        assert!(!content.contains('\u{00B7}'), "U+00B7 found in markdown");
        assert!(content.contains("## 1. Tổng quan tường thuật"));
        assert!(content.contains("## 2. Các điểm chính"));
        assert!(content.contains("## 3. Các mục hành động"));
        assert!(content.contains("- [ ] [Bạn]"));
        assert!(content.contains("[00:05] **Bạn**: Nội dung kiểm thử xuất Markdown."));
    }

    // Explicit filename override must strictly block traversal & Windows device names
    let detail = MeetingDetail {
        meeting: MeetingRecord {
            id: "mtg-block".to_owned(),
            title: "Safe Title".to_owned(),
            started_at: 1_765_256_400_000,
            ended_at: None,
            duration_ms: 0,
            status: SessionState::Completed,
            stt_mode: SttMode::Local,
            language_mode: LanguageMode::Vietnamese,
            audio_path: None,
            pre_call_brief: String::new(),
            metrics: None,
        },
        transcript: vec![],
        live_insights: vec![],
        mcp_invocations: vec![],
        summary: None,
        summary_model_used: None,
        summary_updated_at: None,
    };

    for bad_override in [
        "../outside.md",
        "..\\outside.md",
        "sub/nested.md",
        "CON.md",
        "NUL",
        "bad:name.md",
        "C:\\evil.md",
    ] {
        let err = export_meeting_markdown_to_file(&detail, &export_dir, bad_override);
        assert!(
            matches!(err, Err(StorageError::InvalidPath(_))),
            "expected InvalidPath for `{bad_override}`, got {err:?}"
        );
    }
}

#[test]
fn test_markdown_rendering_contains_all_spec_sections_and_zero_middle_dot() {
    let detail = MeetingDetail {
        meeting: MeetingRecord {
            id: "mtg-render".to_owned(),
            title: "Họp khách hàng: Gói \"Pro\"\nDòng 2".to_owned(),
            started_at: 1_765_256_400_000,
            ended_at: Some(1_765_256_525_000),
            duration_ms: 125_000,
            status: SessionState::Completed,
            stt_mode: SttMode::Local,
            language_mode: LanguageMode::Bilingual,
            audio_path: None,
            pre_call_brief: "Mục tiêu: chốt điều khoản".to_owned(),
            metrics: Some(sample_metrics()),
        },
        transcript: vec![
            TranscriptEvent {
                session_id: "mtg-render".to_owned(),
                segment_id: 1,
                channel: SpeakerChannel::You,
                text: "Xin chào, hôm nay chúng ta rà soát SLA.".to_owned(),
                is_final: true,
                start_ms: 5_000,
                end_ms: 9_000,
                language: "vi".to_owned(),
                engine: "moonshine-streaming-vi".to_owned(),
            },
            TranscriptEvent {
                session_id: "mtg-render".to_owned(),
                segment_id: 2,
                channel: SpeakerChannel::Them,
                text: "Agreed, please send the draft contract.".to_owned(),
                is_final: true,
                start_ms: 65_000,
                end_ms: 69_000,
                language: "en".to_owned(),
                engine: "whisper-turbo".to_owned(),
            },
        ],
        live_insights: vec![CoachingCard {
            id: "c-1".to_owned(),
            kind: CoachingCardKind::FollowUpQuestion,
            title: "Hỏi về lịch nghiệm thu".to_owned(),
            content: "Hỏi thời gian UAT dự kiến của khách hàng.".to_owned(),
            source_mcp_invocation_ids: vec!["inv-1".to_owned()],
            created_at_ms: 10_000,
            triggered_by_segment_id: Some(1),
        }],
        mcp_invocations: vec![McpInvocationRecord {
            id: "inv-1".to_owned(),
            origin: McpInvocationOrigin::AskAi,
            parent_ask_id: Some("ask-1".to_owned()),
            server_id: "notion".to_owned(),
            tool_name: "search_sla".to_owned(),
            arguments_json: r#"{"plan":"pro"}"#.to_owned(),
            status: McpInvocationStatus::Completed,
            result_summary: Some("SLA Pro là 99.5%".to_owned()),
            raw_result_json: None,
            duration_ms: 150,
            created_at_ms: 8_000,
        }],
        summary: Some(sample_summary()),
        summary_model_used: Some("claude-sonnet".to_owned()),
        summary_updated_at: Some(1_765_256_530_000),
    };

    let md = render_meeting_markdown(&detail);
    assert!(!md.contains('\u{00B7}'));
    assert!(md.starts_with("---\n"));
    assert!(md.contains("id: \"mtg-render\""));
    assert!(md.contains("talk_ratio_you:"));
    assert!(md.contains("talk_ratio_them:"));
    assert!(md.contains("## 1. Tổng quan tường thuật"));
    assert!(md.contains("## 2. Các điểm chính"));
    assert!(md.contains("- **[00:15]** Khách hàng yêu cầu bản báo giá chi tiết gói Enterprise."));
    assert!(md.contains("## 3. Các mục hành động"));
    assert!(md
        .contains("- [ ] [Bạn] Gửi hợp đồng bản thảo và báo giá (Hạn: 2026-12-12, Ưu tiên: high)"));
    assert!(md.contains(
        "- [ ] [Họ] Phản hồi danh sách nhân sự UAT (Hạn: Chưa xác định, Ưu tiên: medium)"
    ));
    assert!(md.contains("search_sla"));
    assert!(md.contains("ask_ai"));
    assert!(md.contains("SLA Pro là 99.5%"));
    assert!(md.contains("[00:05] **Bạn**: Xin chào, hôm nay chúng ta rà soát SLA."));
    assert!(md.contains("[01:05] **Họ**: Agreed, please send the draft contract."));
}

#[tokio::test]
async fn test_auto_send_outbox_filtering_status_updates_and_secret_store_guards() {
    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");

    // Nonexistent meeting/outbox must return NotFound
    assert!(matches!(
        repo.update_meeting_status("missing-id", SessionState::Paused)
            .await,
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        repo.get_meeting_detail("missing-id").await,
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        repo.mark_outbox_retry("missing-outbox", 1_000, "err").await,
        Err(StorageError::NotFound(_))
    ));

    repo.create_meeting(NewMeeting {
        id: "m-auto".to_owned(),
        title: "Auto Webhook Filter".to_owned(),
        started_at: 1_765_256_400_000,
        stt_mode: SttMode::Local,
        language_mode: LanguageMode::Vietnamese,
        audio_path: None,
        pre_call_brief: String::new(),
    })
    .await
    .expect("create m-auto");
    repo.update_meeting_status("m-auto", SessionState::Paused)
        .await
        .expect("pause meeting");

    repo.upsert_webhook_endpoint(&WebhookEndpoint {
        id: "ep-auto-on".to_owned(),
        name: "Auto Enabled".to_owned(),
        platform: "n8n".to_owned(),
        url: "https://example.com/hook-1".to_owned(),
        secret_ref: "wh/1".to_owned(),
        enabled: true,
        auto_send_on_complete: true,
    })
    .await
    .expect("ep1");
    repo.upsert_webhook_endpoint(&WebhookEndpoint {
        id: "ep-disabled".to_owned(),
        name: "Disabled".to_owned(),
        platform: "n8n".to_owned(),
        url: "https://example.com/hook-2".to_owned(),
        secret_ref: "wh/2".to_owned(),
        enabled: false,
        auto_send_on_complete: true,
    })
    .await
    .expect("ep2");
    repo.upsert_webhook_endpoint(&WebhookEndpoint {
        id: "ep-manual".to_owned(),
        name: "Manual Only".to_owned(),
        platform: "crm".to_owned(),
        url: "https://example.com/hook-3".to_owned(),
        secret_ref: "wh/3".to_owned(),
        enabled: true,
        auto_send_on_complete: false,
    })
    .await
    .expect("ep3");

    let detail = repo.get_meeting_detail("m-auto").await.expect("detail");
    assert_eq!(detail.meeting.status, SessionState::Paused);
    let queued = repo
        .enqueue_webhooks_for_completed_meeting(&detail, 1_765_256_450_000)
        .await
        .expect("enqueue auto webhooks");
    assert_eq!(queued.len(), 1);
    let outbox = repo
        .list_outbox_for_meeting("m-auto")
        .await
        .expect("list outbox");
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].endpoint_id, "ep-auto-on");

    // Delete endpoint removes it cleanly
    repo.delete_webhook_endpoint("ep-manual")
        .await
        .expect("delete endpoint");
    assert_eq!(repo.list_webhook_endpoints().await.expect("list").len(), 2);

    // KeyringSecretStore rejects empty refs and returns Ok(None) for nonexistent entry
    let keyring = KeyringSecretStore::new("call-agent-test-nonexistent-9f2a");
    assert!(matches!(
        keyring.set_secret("   ", "secret"),
        Err(StorageError::SecretStore(_))
    ));
    assert_eq!(
        keyring
            .get_secret("definitely-missing-entry-9f2a")
            .expect("keyring lookup"),
        None
    );

    // MemorySecretStore CRUD + has_secret
    let mem = MemorySecretStore::new();
    assert!(!mem.has_secret("k1").expect("has_secret false"));
    mem.set_secret("k1", "val1").expect("set_secret");
    assert!(mem.has_secret("k1").expect("has_secret true"));
    assert_eq!(
        mem.get_secret("k1").expect("get_secret").as_deref(),
        Some("val1")
    );
    mem.delete_secret("k1").expect("delete_secret");
    assert!(!mem.has_secret("k1").expect("has_secret after delete"));
}

#[tokio::test]
async fn test_recover_crashed_meetings_recovers_recording_paused_and_finalizing_only() {
    let repo = MeetingRepository::connect_in_memory()
        .await
        .expect("connect in-memory");

    for (id, started_at, target_status) in [
        ("m-rec", 1_000, SessionState::Recording),
        ("m-paused", 2_000, SessionState::Paused),
        ("m-fin", 3_000, SessionState::Finalizing),
        ("m-done", 4_000, SessionState::Completed),
        ("m-err", 5_000, SessionState::Error),
    ] {
        repo.create_meeting(NewMeeting {
            id: id.to_owned(),
            title: format!("Meeting {id}"),
            started_at,
            stt_mode: SttMode::Local,
            language_mode: LanguageMode::Vietnamese,
            audio_path: None,
            pre_call_brief: String::new(),
        })
        .await
        .expect("create meeting");
        if target_status != SessionState::Recording {
            repo.update_meeting_status(id, target_status)
                .await
                .expect("update status");
        }
    }

    let recovered = repo
        .recover_crashed_meetings()
        .await
        .expect("recover crashed");
    let recovered_ids: Vec<&str> = recovered.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(recovered_ids, vec!["m-fin", "m-paused", "m-rec"]);
    assert!(recovered
        .iter()
        .all(|m| m.status == SessionState::Recovered));

    assert_eq!(
        repo.get_meeting_detail("m-done")
            .await
            .expect("m-done")
            .meeting
            .status,
        SessionState::Completed
    );
    assert_eq!(
        repo.get_meeting_detail("m-err")
            .await
            .expect("m-err")
            .meeting
            .status,
        SessionState::Error
    );
}
