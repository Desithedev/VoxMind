use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use core_types::{CloudSttProviderKind, LanguageMode, SpeakerChannel, SttMode, TranscriptEvent};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stt_engine::{
    f32_to_pcm16_le, redact_secret, validate_cloud_ws_url, AutoFallbackSttProvider,
    CancelDownloadToken, CloudConnectionHealth, CloudSttConfig, CloudWsSttProvider,
    LocalAsrBackend, LocalSttBuilder, LocalSttProvider, ModelDownloadProgress, ModelFileSpec,
    ModelLicense, ModelManager, ModelManifestEntry, SttError, SttFallbackNotice, SttSessionConfig,
    TranscriptionProvider, VadSegment, VadSegmenter,
};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{
    Request as ServerReq, Response as ServerResp,
};
use tokio_tungstenite::tungstenite::Message;

struct ScriptedVad {
    active: bool,
    buffer: Vec<f32>,
    ready: VecDeque<VadSegment>,
    cursor: u64,
    segment_start: u64,
}

impl ScriptedVad {
    fn new() -> Self {
        Self {
            active: false,
            buffer: Vec::new(),
            ready: VecDeque::new(),
            cursor: 0,
            segment_start: 0,
        }
    }
}

impl VadSegmenter for ScriptedVad {
    fn accept_waveform(&mut self, samples_16khz: &[f32]) {
        for &s in samples_16khz {
            if s.abs() > 0.05 {
                if !self.active {
                    self.active = true;
                    self.segment_start = self.cursor;
                }
                self.buffer.push(s);
            } else if self.active {
                self.active = false;
                let samples = std::mem::take(&mut self.buffer);
                self.ready.push_back(VadSegment {
                    samples_16khz: samples,
                    start_offset_samples: self.segment_start,
                });
            }
            self.cursor += 1;
        }
    }

    fn is_speech_active(&self) -> bool {
        self.active
    }

    fn pop_completed_segment(&mut self) -> Option<VadSegment> {
        self.ready.pop_front()
    }

    fn flush(&mut self) -> Option<VadSegment> {
        self.active = false;
        if self.buffer.is_empty() {
            None
        } else {
            Some(VadSegment {
                samples_16khz: std::mem::take(&mut self.buffer),
                start_offset_samples: self.segment_start,
            })
        }
    }
}

struct SpyAsrBackend {
    name: &'static str,
    prefix: &'static str,
}

impl LocalAsrBackend for SpyAsrBackend {
    fn engine_name(&self) -> &'static str {
        self.name
    }

    fn transcribe(&self, samples_16khz: &[f32], lang: Option<&str>) -> Result<String, SttError> {
        Ok(format!(
            "{}:{}:{}",
            self.prefix,
            lang.unwrap_or("auto"),
            samples_16khz.len()
        ))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

#[derive(Debug, Clone)]
struct RecordedConn {
    uri: String,
    auth: Option<String>,
    openai_beta: Option<String>,
}

async fn collect_events_until(
    rx: &mut mpsc::Receiver<TranscriptEvent>,
    expected_count: usize,
) -> Vec<TranscriptEvent> {
    let mut out = Vec::with_capacity(expected_count);
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);

    while out.len() < expected_count {
        tokio::select! {
            () = &mut deadline => panic!("timed out waiting for {expected_count} events, got {}: {out:?}", out.len()),
            ev = rx.recv() => {
                match ev {
                    Some(e) => out.push(e),
                    None => break,
                }
            }
        }
    }
    out
}

type BinaryFramesLog = Arc<Mutex<Vec<(usize, Vec<u8>)>>>;

#[tokio::test]
async fn test_cloud_ws_deepgram_dual_channel_pcm16_streaming_and_language_switch() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let recorded_conns: Arc<Mutex<Vec<RecordedConn>>> = Arc::new(Mutex::new(Vec::new()));
    let close_streams_seen = Arc::new(AtomicUsize::new(0));
    let binary_frames_received: BinaryFramesLog = Arc::new(Mutex::new(Vec::new()));

    let conns_clone = Arc::clone(&recorded_conns);
    let closes_clone = Arc::clone(&close_streams_seen);
    let bins_clone = Arc::clone(&binary_frames_received);

    let server_task = tokio::spawn(async move {
        for conn_idx in 0..4usize {
            let (stream, _) = listener.accept().await.expect("accept");
            let conns_inner = Arc::clone(&conns_clone);
            let closes_inner = Arc::clone(&closes_clone);
            let bins_inner = Arc::clone(&bins_clone);

            tokio::spawn(async move {
                let captured: Arc<Mutex<Option<RecordedConn>>> = Arc::new(Mutex::new(None));
                let cap_cb = Arc::clone(&captured);

                let ws = accept_hdr_async(stream, move |req: &ServerReq, resp: ServerResp| {
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *cap_cb.lock().expect("cap lock") = Some(RecordedConn {
                        uri: req.uri().to_string(),
                        auth,
                        openai_beta: None,
                    });
                    Ok(resp)
                })
                .await
                .expect("accept ws");

                if let Some(info) = captured.lock().expect("cap lock").take() {
                    conns_inner.lock().expect("conns lock").push(info);
                }

                let (mut sink, mut read) = ws.split();
                let mut sent_for_conn = false;

                while let Some(msg_res) = read.next().await {
                    let Ok(msg) = msg_res else { break };
                    match msg {
                        Message::Binary(bytes) => {
                            bins_inner
                                .lock()
                                .expect("bins lock")
                                .push((conn_idx, bytes.to_vec()));

                            if !sent_for_conn {
                                sent_for_conn = true;
                                let tag = if conn_idx < 2 {
                                    format!("vi-c{conn_idx}")
                                } else {
                                    format!("en-c{conn_idx}")
                                };
                                let partial = json!({
                                    "type": "Results",
                                    "start": 0.1,
                                    "duration": 0.2,
                                    "is_final": false,
                                    "channel": {
                                        "alternatives": [{ "transcript": format!("draft-{tag}") }]
                                    }
                                });
                                sink.send(Message::text(partial.to_string()))
                                    .await
                                    .expect("send partial");

                                let final_msg = json!({
                                    "type": "Results",
                                    "start": 0.1,
                                    "duration": 0.4,
                                    "is_final": true,
                                    "channel": {
                                        "alternatives": [{ "transcript": format!("final-{tag}") }]
                                    }
                                });
                                sink.send(Message::text(final_msg.to_string()))
                                    .await
                                    .expect("send final");
                            }
                        }
                        Message::Text(txt) => {
                            if let Ok(val) = serde_json::from_str::<Value>(txt.as_str()) {
                                if val.get("type").and_then(Value::as_str) == Some("CloseStream") {
                                    closes_inner.fetch_add(1, Ordering::SeqCst);
                                    let _ = sink.send(Message::Close(None)).await;
                                    break;
                                }
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });

    let cfg = CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "dg_test_secret_abc".to_owned(),
        endpoint_override: Some(format!("ws://{addr}/v1/listen")),
        model: Some("nova-3".to_owned()),
        ..CloudSttConfig::default()
    };

    let mut provider = CloudWsSttProvider::new(cfg).expect("create cloud provider");
    let health_rx = provider.health_receiver();
    let mut rx = provider
        .start(
            "sess-dg",
            SttSessionConfig {
                language: LanguageMode::Vietnamese,
                ..SttSessionConfig::default()
            },
        )
        .await
        .expect("start deepgram");
    assert_eq!(*health_rx.borrow(), CloudConnectionHealth::Connected);

    let test_samples = [
        0.5_f32,
        -0.5_f32,
        f32::NAN,
        f32::INFINITY,
        2.0_f32,
        -2.0_f32,
    ];
    let expected_pcm = f32_to_pcm16_le(&test_samples);
    assert_eq!(expected_pcm.len(), 12);
    assert_eq!(&expected_pcm[4..6], &[0, 0]); // NaN -> 0
    assert_eq!(&expected_pcm[6..8], &[0, 0]); // Inf -> 0
    assert_eq!(
        i16::from_le_bytes([expected_pcm[8], expected_pcm[9]]),
        i16::MAX
    );
    assert_eq!(
        i16::from_le_bytes([expected_pcm[10], expected_pcm[11]]),
        -i16::MAX
    );

    provider
        .push_audio(SpeakerChannel::You, 100, &test_samples)
        .await
        .expect("push you");
    provider
        .push_audio(SpeakerChannel::Them, 120, &[0.25_f32; 80])
        .await
        .expect("push them");

    let vi_events = collect_events_until(&mut rx, 4).await;
    assert_eq!(vi_events.len(), 4);
    assert!(vi_events.iter().all(|e| e.engine == "deepgram-nova"));
    assert!(vi_events.iter().all(|e| e.language == "vi"));

    let you_partial = vi_events
        .iter()
        .find(|e| e.channel == SpeakerChannel::You && !e.is_final)
        .expect("you partial");
    let you_final = vi_events
        .iter()
        .find(|e| e.channel == SpeakerChannel::You && e.is_final)
        .expect("you final");
    assert_eq!(you_partial.segment_id, you_final.segment_id);

    let them_final = vi_events
        .iter()
        .find(|e| e.channel == SpeakerChannel::Them && e.is_final)
        .expect("them final");
    assert_ne!(you_final.segment_id, them_final.segment_id);

    // Hot language switch cleanly closes old streams and reconnects with language=en.
    provider
        .switch_language(LanguageMode::English)
        .await
        .expect("switch language");

    provider
        .push_audio(SpeakerChannel::You, 500, &[0.2_f32; 160])
        .await
        .expect("push you en");
    provider
        .push_audio(SpeakerChannel::Them, 520, &[0.3_f32; 160])
        .await
        .expect("push them en");

    let en_events = collect_events_until(&mut rx, 4).await;
    assert_eq!(en_events.len(), 4);
    assert!(en_events.iter().all(|e| e.language == "en"));
    let max_vi_id = vi_events
        .iter()
        .map(|e| e.segment_id)
        .max()
        .expect("max vi");
    assert!(en_events.iter().all(|e| e.segment_id > max_vi_id));

    provider.stop().await.expect("stop");
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task)
        .await
        .expect("server join");

    let conns = recorded_conns.lock().expect("conns");
    assert_eq!(conns.len(), 4);
    for c in conns.iter() {
        assert_eq!(c.auth.as_deref(), Some("Token dg_test_secret_abc"));
        assert!(c.uri.contains("model=nova-3"));
        assert!(c.uri.contains("encoding=linear16"));
        assert!(c.uri.contains("sample_rate=16000"));
    }
    assert!(conns[0].uri.contains("language=vi"));
    assert!(conns[1].uri.contains("language=vi"));
    assert!(conns[2].uri.contains("language=en"));
    assert!(conns[3].uri.contains("language=en"));

    assert_eq!(close_streams_seen.load(Ordering::SeqCst), 4);
    let bins = binary_frames_received.lock().expect("bins");
    assert!(bins.iter().any(|(_, b)| b == &expected_pcm));
}

#[tokio::test]
async fn test_cloud_ws_speechmatics_and_openai_realtime_dialects() {
    // Part A: Speechmatics
    let sm_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind sm");
    let sm_addr = sm_listener.local_addr().expect("sm addr");
    let sm_init_msgs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sm_end_count = Arc::new(AtomicUsize::new(0));
    let sm_auths: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));

    let sm_init_clone = Arc::clone(&sm_init_msgs);
    let sm_end_clone = Arc::clone(&sm_end_count);
    let sm_auth_clone = Arc::clone(&sm_auths);

    let sm_server = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = sm_listener.accept().await.expect("accept sm");
            let init_c = Arc::clone(&sm_init_clone);
            let end_c = Arc::clone(&sm_end_clone);
            let auth_c = Arc::clone(&sm_auth_clone);

            tokio::spawn(async move {
                let auth_holder = Arc::new(Mutex::new(None));
                let auth_cb = Arc::clone(&auth_holder);
                let ws = accept_hdr_async(stream, move |req: &ServerReq, resp: ServerResp| {
                    *auth_cb.lock().expect("auth lock") = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Ok(resp)
                })
                .await
                .expect("accept sm ws");
                auth_c
                    .lock()
                    .expect("auths lock")
                    .push(auth_holder.lock().expect("holder").take());

                let (mut sink, mut read) = ws.split();
                let mut replied = false;
                while let Some(Ok(msg)) = read.next().await {
                    match msg {
                        Message::Text(txt) => {
                            let val: Value = serde_json::from_str(txt.as_str()).expect("sm json");
                            match val.get("message").and_then(Value::as_str) {
                                Some("StartRecognition") => {
                                    init_c.lock().expect("init").push(val);
                                    let ack = json!({ "message": "RecognitionStarted" });
                                    sink.send(Message::text(ack.to_string()))
                                        .await
                                        .expect("send ack");
                                }
                                Some("EndOfStream") => {
                                    end_c.fetch_add(1, Ordering::SeqCst);
                                    let _ = sink.send(Message::Close(None)).await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        Message::Binary(_) if !replied => {
                            replied = true;
                            let partial = json!({
                                "message": "AddPartialTranscript",
                                "metadata": {
                                    "transcript": "sm partial",
                                    "start_time": 0.2,
                                    "end_time": 0.5
                                }
                            });
                            let final_msg = json!({
                                "message": "AddTranscript",
                                "metadata": {
                                    "transcript": "sm final",
                                    "start_time": 0.2,
                                    "end_time": 0.9
                                }
                            });
                            sink.send(Message::text(partial.to_string()))
                                .await
                                .expect("sm partial");
                            sink.send(Message::text(final_msg.to_string()))
                                .await
                                .expect("sm final");
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });

    let mut sm_provider = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::Speechmatics,
        api_key: "sm_secret_123".to_owned(),
        endpoint_override: Some(format!("ws://{sm_addr}/v2/vi")),
        ..CloudSttConfig::default()
    })
    .expect("sm provider");
    let mut sm_rx = sm_provider
        .start("sess-sm", SttSessionConfig::default())
        .await
        .expect("start sm");
    sm_provider
        .push_audio(SpeakerChannel::You, 200, &[0.3_f32; 160])
        .await
        .expect("push you sm");
    sm_provider
        .push_audio(SpeakerChannel::Them, 220, &[0.3_f32; 160])
        .await
        .expect("push them sm");

    let sm_events = collect_events_until(&mut sm_rx, 4).await;
    assert_eq!(sm_events.len(), 4);
    assert!(sm_events.iter().all(|e| e.engine == "speechmatics"));
    let sm_you_p = sm_events
        .iter()
        .find(|e| e.channel == SpeakerChannel::You && !e.is_final)
        .expect("sm partial");
    let sm_you_f = sm_events
        .iter()
        .find(|e| e.channel == SpeakerChannel::You && e.is_final)
        .expect("sm final");
    assert_eq!(sm_you_p.segment_id, sm_you_f.segment_id);
    assert_eq!(sm_you_f.text, "sm final");

    sm_provider.stop().await.expect("stop sm");
    sm_server.await.expect("sm server join");
    assert_eq!(sm_end_count.load(Ordering::SeqCst), 2);
    assert_eq!(sm_init_msgs.lock().expect("inits").len(), 2);
    for init in sm_init_msgs.lock().expect("inits").iter() {
        assert_eq!(
            init.pointer("/audio_format/encoding")
                .and_then(Value::as_str),
            Some("pcm_s16le")
        );
        assert_eq!(
            init.pointer("/transcription_config/enable_partials")
                .and_then(Value::as_bool),
            Some(true)
        );
    }
    for auth in sm_auths.lock().expect("auths").iter() {
        assert_eq!(auth.as_deref(), Some("Bearer sm_secret_123"));
    }

    // Part B: OpenAI Realtime
    let oai_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind oai");
    let oai_addr = oai_listener.local_addr().expect("oai addr");
    let oai_headers: Arc<Mutex<Vec<RecordedConn>>> = Arc::new(Mutex::new(Vec::new()));
    let oai_session_updates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let oai_commits = Arc::new(AtomicUsize::new(0));
    let oai_decoded_audio: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));

    let h_c = Arc::clone(&oai_headers);
    let u_c = Arc::clone(&oai_session_updates);
    let c_c = Arc::clone(&oai_commits);
    let a_c = Arc::clone(&oai_decoded_audio);

    let oai_server = tokio::spawn(async move {
        for idx in 0..2usize {
            let (stream, _) = oai_listener.accept().await.expect("accept oai");
            let h_in = Arc::clone(&h_c);
            let u_in = Arc::clone(&u_c);
            let c_in = Arc::clone(&c_c);
            let a_in = Arc::clone(&a_c);

            tokio::spawn(async move {
                let holder = Arc::new(Mutex::new(None));
                let holder_cb = Arc::clone(&holder);
                let ws = accept_hdr_async(stream, move |req: &ServerReq, resp: ServerResp| {
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let beta = req
                        .headers()
                        .get("openai-beta")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *holder_cb.lock().expect("holder") = Some(RecordedConn {
                        uri: req.uri().to_string(),
                        auth,
                        openai_beta: beta,
                    });
                    Ok(resp)
                })
                .await
                .expect("accept oai ws");

                if let Some(rec) = holder.lock().expect("holder").take() {
                    h_in.lock().expect("h").push(rec);
                }

                let (mut sink, mut read) = ws.split();
                let mut sent_transcript = false;
                while let Some(Ok(msg)) = read.next().await {
                    match msg {
                        Message::Text(txt) => {
                            let val: Value = serde_json::from_str(txt.as_str()).expect("oai json");
                            match val.get("type").and_then(Value::as_str) {
                                Some("transcription_session.update") => {
                                    u_in.lock().expect("u").push(val);
                                }
                                Some("input_audio_buffer.append") => {
                                    let b64 = val
                                        .get("audio")
                                        .and_then(Value::as_str)
                                        .expect("base64 audio");
                                    let decoded = BASE64_STANDARD.decode(b64).expect("decode b64");
                                    a_in.lock().expect("a").push(decoded);

                                    if !sent_transcript {
                                        sent_transcript = true;
                                        let d1 = json!({
                                            "type": "conversation.item.input_audio_transcription.delta",
                                            "item_id": format!("item-{idx}"),
                                            "delta": "Xin "
                                        });
                                        let d2 = json!({
                                            "type": "conversation.item.input_audio_transcription.delta",
                                            "item_id": format!("item-{idx}"),
                                            "delta": "chào"
                                        });
                                        let done = json!({
                                            "type": "conversation.item.input_audio_transcription.completed",
                                            "item_id": format!("item-{idx}"),
                                            "transcript": "Xin chào!"
                                        });
                                        sink.send(Message::text(d1.to_string())).await.expect("d1");
                                        sink.send(Message::text(d2.to_string())).await.expect("d2");
                                        sink.send(Message::text(done.to_string()))
                                            .await
                                            .expect("done");
                                    }
                                }
                                Some("input_audio_buffer.commit") => {
                                    c_in.fetch_add(1, Ordering::SeqCst);
                                    let _ = sink.send(Message::Close(None)).await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });

    let mut oai_provider = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::OpenAiRealtime,
        api_key: "oai_secret_456".to_owned(),
        endpoint_override: Some(format!("ws://{oai_addr}/v1/realtime?intent=transcription")),
        ..CloudSttConfig::default()
    })
    .expect("oai provider");

    let mut oai_rx = oai_provider
        .start("sess-oai", SttSessionConfig::default())
        .await
        .expect("start oai");

    let oai_samples = [0.25_f32, -0.25_f32, 0.75_f32, -0.75_f32];
    let expected_oai_pcm = f32_to_pcm16_le(&oai_samples);

    oai_provider
        .push_audio(SpeakerChannel::You, 300, &oai_samples)
        .await
        .expect("push you oai");
    oai_provider
        .push_audio(SpeakerChannel::Them, 320, &[0.1_f32; 8])
        .await
        .expect("push them oai");

    let oai_events = collect_events_until(&mut oai_rx, 6).await;
    assert_eq!(oai_events.len(), 6);
    assert!(oai_events.iter().all(|e| e.engine == "openai-realtime"));

    let you_oai: Vec<_> = oai_events
        .iter()
        .filter(|e| e.channel == SpeakerChannel::You)
        .collect();
    assert_eq!(you_oai.len(), 3);
    assert_eq!(you_oai[0].text, "Xin");
    assert_eq!(you_oai[1].text, "Xin chào");
    assert_eq!(you_oai[2].text, "Xin chào!");
    assert!(!you_oai[0].is_final);
    assert!(!you_oai[1].is_final);
    assert!(you_oai[2].is_final);
    assert_eq!(you_oai[0].segment_id, you_oai[1].segment_id);
    assert_eq!(you_oai[1].segment_id, you_oai[2].segment_id);

    oai_provider.stop().await.expect("stop oai");
    oai_server.await.expect("oai server join");

    assert_eq!(oai_commits.load(Ordering::SeqCst), 2);
    for rec in oai_headers.lock().expect("headers").iter() {
        assert_eq!(rec.auth.as_deref(), Some("Bearer oai_secret_456"));
        assert_eq!(rec.openai_beta.as_deref(), Some("realtime=v1"));
    }
    for upd in oai_session_updates.lock().expect("updates").iter() {
        assert_eq!(
            upd.pointer("/session/input_audio_format")
                .and_then(Value::as_str),
            Some("pcm16")
        );
        assert_eq!(
            upd.pointer("/session/input_audio_transcription/model")
                .and_then(Value::as_str),
            Some("gpt-4o-mini-transcribe")
        );
    }
    assert!(oai_decoded_audio
        .lock()
        .expect("decoded")
        .iter()
        .any(|b| b == &expected_oai_pcm));
}

#[tokio::test]
async fn test_cloud_ws_rejects_invalid_url_plaintext_remote_and_redacts_api_key() {
    assert!(validate_cloud_ws_url("wss://api.deepgram.com/v1/listen").is_ok());
    assert!(validate_cloud_ws_url("ws://127.0.0.1:9000/ws").is_ok());
    assert!(validate_cloud_ws_url("ws://localhost:8080/listen").is_ok());
    assert!(validate_cloud_ws_url("ws://[::1]:8080/listen").is_ok());

    for bad in [
        "",
        "   ",
        "http://127.0.0.1:8080/listen",
        "https://api.deepgram.com/v1/listen",
        "ws://api.deepgram.com/v1/listen",
        "ws://192.168.1.42:8080/listen",
        "wss://user:secret@api.deepgram.com/v1/listen",
        "ws://user@localhost:8080/listen",
        "not a url",
    ] {
        let err = validate_cloud_ws_url(bad).unwrap_err();
        assert!(
            matches!(err, SttError::InvalidCloudConfig(_)),
            "expected InvalidCloudConfig for {bad:?}, got {err:?}"
        );
    }

    let secret = "super_secret_cloud_key_XYZ";
    let cfg = CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: secret.to_owned(),
        endpoint_override: Some("ws://127.0.0.1:9/v1/listen?token=query_secret_123".to_owned()),
        ..CloudSttConfig::default()
    };
    let debug_str = format!("{cfg:?}");
    assert!(!debug_str.contains(secret));
    assert!(!debug_str.contains("query_secret_123"));
    assert!(debug_str.contains("[REDACTED]"));

    let redacted = redact_secret(
        "failed Bearer b_secret Token t_secret url?api_key=k_secret&token=q_secret exact=super_secret_cloud_key_XYZ",
        secret,
    );
    assert!(!redacted.contains("b_secret"));
    assert!(!redacted.contains("t_secret"));
    assert!(!redacted.contains("k_secret"));
    assert!(!redacted.contains("q_secret"));
    assert!(!redacted.contains(secret));

    // Reject blank API key and invalid remote ws:// via CloudWsSttProvider::new
    assert!(matches!(
        CloudWsSttProvider::new(CloudSttConfig {
            api_key: "   ".to_owned(),
            ..CloudSttConfig::default()
        }),
        Err(SttError::InvalidCloudConfig(_))
    ));
    assert!(matches!(
        CloudWsSttProvider::new(CloudSttConfig {
            api_key: secret.to_owned(),
            endpoint_override: Some("ws://remote.example.com/ws".to_owned()),
            ..CloudSttConfig::default()
        }),
        Err(SttError::InvalidCloudConfig(_))
    ));

    // Verify closed-port wss:// attempt exercises explicit rustls ring CryptoProvider without panic
    // and redacts secrets from connection failure errors.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let closed_port = listener.local_addr().expect("addr").port();
    drop(listener);

    let mut tls_provider = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: secret.to_owned(),
        endpoint_override: Some(format!(
            "wss://127.0.0.1:{closed_port}/v1/listen?api_key={secret}"
        )),
        connect_timeout: Duration::from_millis(500),
        ..CloudSttConfig::default()
    })
    .expect("construct wss provider");

    let start_err = tls_provider
        .start("sess-err", SttSessionConfig::default())
        .await
        .unwrap_err();
    assert!(matches!(start_err, SttError::CloudConnectionFailed(_)));
    let err_txt = start_err.to_string();
    assert!(
        !err_txt.contains(secret),
        "secret leaked in error: {err_txt}"
    );
}

#[tokio::test]
async fn test_auto_fallback_switches_to_local_after_threshold_without_segment_collision() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let drop_connections = Arc::new(AtomicBool::new(false));
    let drop_flag = Arc::clone(&drop_connections);

    let drop_notify = Arc::new(Notify::new());
    let drop_notify_srv = Arc::clone(&drop_notify);

    let server_task = tokio::spawn(async move {
        // Accept initial 2 connections (`You` and `Them`) concurrently, emit Cloud transcripts, then close.
        let mut conn_handles = Vec::new();
        for conn_idx in 0..2usize {
            let (stream, _) = listener.accept().await.expect("accept");
            let dn = Arc::clone(&drop_notify_srv);
            conn_handles.push(tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("accept ws");
                let (mut sink, mut read) = ws.split();

                tokio::select! {
                    maybe_msg = read.next() => {
                        if let Some(Ok(Message::Binary(_))) = maybe_msg {
                            let res = json!({
                                "type": "Results",
                                "start": 0.0,
                                "duration": 0.3,
                                "is_final": true,
                                "channel": {
                                    "alternatives": [{ "transcript": format!("cloud-seg-{conn_idx}") }]
                                }
                            });
                            let _ = sink.send(Message::text(res.to_string())).await;
                        }
                    }
                    () = dn.notified() => {}
                }

                dn.notified().await;
                let _ = sink.send(Message::Close(None)).await;
            }));
        }

        while !drop_flag.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop_notify_srv.notify_waiters();
        for h in conn_handles {
            let _ = h.await;
        }
        // Drop listener so subsequent Cloud reconnects immediately fail.
        drop(listener);
    });

    let cloud_cfg = CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "dg_fallback_key".to_owned(),
        endpoint_override: Some(format!("ws://{addr}/v1/listen")),
        connect_timeout: Duration::from_millis(150),
        reconnect_backoff_initial: Duration::from_millis(30),
        reconnect_backoff_max: Duration::from_millis(60),
        fallback_disconnect_threshold: Duration::from_millis(160),
        ..CloudSttConfig::default()
    };
    let cloud = CloudWsSttProvider::new(cloud_cfg).expect("cloud");

    let notices: Arc<Mutex<Vec<SttFallbackNotice>>> = Arc::new(Mutex::new(Vec::new()));
    let notices_cb = Arc::clone(&notices);

    let local_builder: LocalSttBuilder = Arc::new(|cfg: &SttSessionConfig| {
        let provider = LocalSttProvider::new_with_components(
            cfg.clone(),
            Box::new(ScriptedVad::new()),
            Box::new(ScriptedVad::new()),
            Arc::new(SpyAsrBackend {
                name: "moonshine-streaming-vi",
                prefix: "local",
            }),
            None,
        );
        Ok(Box::new(provider))
    });

    let on_fallback = Arc::new(move |notice: SttFallbackNotice| {
        notices_cb.lock().expect("notices").push(notice);
    });

    let mut provider = AutoFallbackSttProvider::new(cloud, local_builder, Some(on_fallback));
    let session_cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        ..SttSessionConfig::default()
    };
    let mut rx = provider
        .start("sess-fb", session_cfg.clone())
        .await
        .expect("start fallback provider");

    assert!(!provider.is_local_active());

    // Trigger initial Cloud transcripts on both channels.
    provider
        .push_audio(SpeakerChannel::You, 0, &[0.2_f32; 160])
        .await
        .expect("cloud you");
    provider
        .push_audio(SpeakerChannel::Them, 20, &[0.2_f32; 160])
        .await
        .expect("cloud them");

    let cloud_events = collect_events_until(&mut rx, 2).await;
    let max_cloud_id = cloud_events
        .iter()
        .map(|e| e.segment_id)
        .max()
        .expect("cloud segment id");
    assert!(cloud_events.iter().all(|e| e.engine == "deepgram-nova"));

    // Sever Cloud WS and drop listener so Cloud cannot reconnect.
    drop_connections.store(true, Ordering::Release);
    drop_notify.notify_waiters();
    server_task.await.expect("server join");

    // Push speech during the outage window (buffered for replay into Local STT on failover).
    tokio::time::sleep(Duration::from_millis(40)).await;
    let mut outage_speech = vec![0.3_f32; 1_600];
    outage_speech.extend(vec![0.0_f32; 160]);
    provider
        .push_audio(SpeakerChannel::You, 500, &outage_speech)
        .await
        .expect("push during outage");

    // Wait for DegradedExceeded -> Local STT failover + replay transcript event.
    let replayed = collect_events_until(&mut rx, 1).await;
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].engine, "moonshine-streaming-vi");
    assert!(
        replayed[0].segment_id > max_cloud_id,
        "replayed local segment_id {} must be strictly > max cloud segment_id {max_cloud_id}",
        replayed[0].segment_id
    );
    assert!(replayed[0].text.ends_with(":1600"));
    assert!(provider.is_local_active());

    // Push post-failover speech on Them and switch language to English.
    provider
        .switch_language(LanguageMode::English)
        .await
        .expect("switch language on local");
    let mut post_speech = vec![0.25_f32; 800];
    post_speech.extend(vec![0.0_f32; 160]);
    provider
        .push_audio(SpeakerChannel::Them, 1200, &post_speech)
        .await
        .expect("push post failover");

    let post_events = collect_events_until(&mut rx, 1).await;
    assert_eq!(post_events.len(), 1);
    assert_eq!(post_events[0].channel, SpeakerChannel::Them);
    assert_eq!(post_events[0].language, "en");
    assert!(post_events[0].segment_id > replayed[0].segment_id);

    provider.stop().await.expect("stop");

    {
        let captured_notices = notices.lock().expect("notices");
        assert_eq!(captured_notices.len(), 1);
        assert_eq!(captured_notices[0].from, SttMode::CloudWs);
        assert_eq!(captured_notices[0].to, SttMode::Local);
        assert!(captured_notices[0].local_active);
    }

    // Subtest B: Missing Local models during failover emits local_active: false without panicking.
    let fail_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fail");
    let fail_addr = fail_listener.local_addr().expect("fail addr");
    let drop_fail = Arc::new(AtomicBool::new(false));
    let drop_fail_c = Arc::clone(&drop_fail);
    let fail_server = tokio::spawn(async move {
        let mut streams = Vec::new();
        for _ in 0..2 {
            let (s, _) = fail_listener.accept().await.expect("accept");
            streams.push(tokio_tungstenite::accept_async(s).await.expect("ws"));
        }
        while !drop_fail_c.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for mut ws in streams {
            let _ = ws.send(Message::Close(None)).await;
        }
        drop(fail_listener);
    });

    let missing_notices: Arc<Mutex<Vec<SttFallbackNotice>>> = Arc::new(Mutex::new(Vec::new()));
    let missing_notices_c = Arc::clone(&missing_notices);
    let missing_builder: LocalSttBuilder = Arc::new(|_cfg| {
        Err(SttError::ModelFileMissing {
            path: Path::new("missing/silero_vad.onnx").to_path_buf(),
        })
    });
    let cloud2 = CloudWsSttProvider::new(CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "dg_missing_local".to_owned(),
        endpoint_override: Some(format!("ws://{fail_addr}/v1/listen")),
        connect_timeout: Duration::from_millis(100),
        reconnect_backoff_initial: Duration::from_millis(30),
        reconnect_backoff_max: Duration::from_millis(60),
        fallback_disconnect_threshold: Duration::from_millis(120),
        ..CloudSttConfig::default()
    })
    .expect("cloud2");

    let mut provider2 = AutoFallbackSttProvider::new(
        cloud2,
        missing_builder,
        Some(Arc::new(move |notice| {
            missing_notices_c.lock().expect("mn").push(notice);
        })),
    );
    let _rx2 = provider2
        .start("sess-missing", session_cfg)
        .await
        .expect("start provider2");
    drop_fail.store(true, Ordering::Release);
    fail_server.await.expect("fail server");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !missing_notices.lock().expect("mn").is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for local_active=false fallback notice"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mn = missing_notices.lock().expect("mn").clone();
    assert_eq!(mn.len(), 1);
    assert!(!mn[0].local_active);
    assert!(!provider2.is_local_active());
    provider2.stop().await.expect("stop provider2");
}

#[tokio::test]
async fn test_model_manager_download_progress_sha256_verify_cancel_and_delete() {
    let dir = tempdir().expect("tempdir");
    let models_dir = dir.path().join("models");
    let outside_dir = dir.path().join("outside");
    std::fs::create_dir_all(&outside_dir).expect("outside dir");
    std::fs::write(outside_dir.join("keep.txt"), b"must-not-delete").expect("keep");

    let file1_bytes = vec![0x42_u8; 96 * 1024];
    let file2_bytes = b"0 0\n1 a\n2 b\n".to_vec();
    let file1_sha = sha256_hex(&file1_bytes);
    let file2_sha = sha256_hex(&file2_bytes);

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let stall_release = Arc::new(Notify::new());
    let stall_c = Arc::clone(&stall_release);
    let f1_c = file1_bytes.clone();
    let f2_c = file2_bytes.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
    let addr = listener.local_addr().expect("http addr");

    let http_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            hits_c.fetch_add(1, Ordering::SeqCst);
            let f1 = f1_c.clone();
            let f2 = f2_c.clone();
            let stall = Arc::clone(&stall_c);

            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                if path == "/mit-model/encoder.onnx" {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        f1.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&f1).await;
                } else if path == "/mit-model/tokens.txt" {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        f2.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&f2).await;
                } else if path == "/slow-model/weights.onnx" {
                    let hdr =
                        "HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(b"partial-chunk").await;
                    let _ = sock.flush().await;
                    stall.notified().await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });

    let manifest = vec![
        ModelManifestEntry {
            id: "mit-model".to_owned(),
            display_name: "MIT Test Model".to_owned(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "MIT test".to_owned(),
            approx_size_bytes: (file1_bytes.len() + file2_bytes.len()) as u64,
            source_repo: "test/mit".to_owned(),
            files: vec![
                ModelFileSpec {
                    relative_path: "encoder.onnx".to_owned(),
                    download_url: "https://example.com/encoder.onnx".to_owned(),
                    sha256: Some(file1_sha.clone()),
                },
                ModelFileSpec {
                    relative_path: "tokens.txt".to_owned(),
                    download_url: "https://example.com/tokens.txt".to_owned(),
                    sha256: Some(file2_sha.clone()),
                },
            ],
        },
        ModelManifestEntry {
            id: "nc-model".to_owned(),
            display_name: "NC Test Model".to_owned(),
            license: ModelLicense::CcByNcNd40,
            is_opt_in_non_commercial: true,
            description: "Non-commercial test".to_owned(),
            approx_size_bytes: 1024,
            source_repo: "test/nc".to_owned(),
            files: vec![ModelFileSpec {
                relative_path: "encoder.onnx".to_owned(),
                download_url: "https://example.com/nc.onnx".to_owned(),
                sha256: None,
            }],
        },
        ModelManifestEntry {
            id: "slow-model".to_owned(),
            display_name: "Slow Cancel Model".to_owned(),
            license: ModelLicense::Mit,
            is_opt_in_non_commercial: false,
            description: "Slow cancel test".to_owned(),
            approx_size_bytes: 1_000_000,
            source_repo: "test/slow".to_owned(),
            files: vec![ModelFileSpec {
                relative_path: "weights.onnx".to_owned(),
                download_url: "https://example.com/slow.onnx".to_owned(),
                sha256: None,
            }],
        },
    ];

    // Remote non-HTTPS URL must be rejected.
    assert!(matches!(
        ModelManager::with_manifest_and_base_url(
            manifest.clone(),
            Some("http://remote.example.com/models".to_owned())
        ),
        Err(SttError::DownloadFailed(_))
    ));

    let mgr = ModelManager::with_manifest_and_base_url(manifest, Some(format!("http://{addr}")))
        .expect("create ModelManager");

    // 1. Non-commercial license gate checked BEFORE touching disk or network.
    let lic_err = mgr
        .download_model("nc-model", &models_dir, false, None, None)
        .await
        .unwrap_err();
    assert!(matches!(lic_err, SttError::LicenseNotAccepted { .. }));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(!models_dir.join("nc-model").exists());

    // 2. Multi-file download with progress events and SHA-256 verification.
    let progress_events: Arc<Mutex<Vec<ModelDownloadProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let p_cb = Arc::clone(&progress_events);
    let report = mgr
        .download_model(
            "mit-model",
            &models_dir,
            false,
            None,
            Some(Arc::new(move |p| {
                p_cb.lock().expect("prog").push(p);
            })),
        )
        .await
        .expect("download mit-model");

    assert!(report.installed);
    assert!(report.verified_sha256);
    assert_eq!(
        report.installed_bytes,
        (file1_bytes.len() + file2_bytes.len()) as u64
    );
    assert_eq!(report.file_hashes.get("encoder.onnx"), Some(&file1_sha));
    assert_eq!(report.file_hashes.get("tokens.txt"), Some(&file2_sha));
    assert!(!models_dir
        .join("mit-model")
        .join("encoder.onnx.download.tmp")
        .exists());

    {
        let prog = progress_events.lock().expect("prog");
        assert!(!prog.is_empty());
        assert!(prog.iter().all(|p| p.file_count == 2));
        assert!(prog.iter().any(|p| p.file_index == 1));
        assert!(prog.iter().any(|p| p.file_index == 2));
        let last_p = prog.last().expect("last progress");
        assert!(last_p.completed);
        assert_eq!(last_p.overall_downloaded_bytes, report.installed_bytes);
        for pair in prog.windows(2) {
            assert!(pair[1].overall_downloaded_bytes >= pair[0].overall_downloaded_bytes);
        }
    }

    // Re-downloading over existing files succeeds cleanly on Windows.
    let overwrite_report = mgr
        .download_model("mit-model", &models_dir, false, None, None)
        .await
        .expect("overwrite existing files");
    assert!(overwrite_report.verified_sha256);

    // 3. Corruption detection via verify_model.
    let enc_path = models_dir.join("mit-model").join("encoder.onnx");
    let mut corrupted = std::fs::read(&enc_path).expect("read enc");
    corrupted[0] ^= 0xFF;
    std::fs::write(&enc_path, corrupted).expect("write corrupt");
    let verify_err = mgr.verify_model("mit-model", &models_dir).unwrap_err();
    assert!(matches!(verify_err, SttError::ModelChecksumMismatch { .. }));

    // 4. Cooperative cancellation removes temp files promptly.
    let cancel_token = CancelDownloadToken::new();
    let cancel_trigger = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel_trigger.cancel();
    });
    let cancel_err = mgr
        .download_model("slow-model", &models_dir, false, Some(cancel_token), None)
        .await
        .unwrap_err();
    assert!(matches!(
        cancel_err,
        SttError::DownloadCancelled { ref model_id } if model_id == "slow-model"
    ));
    assert!(!models_dir
        .join("slow-model")
        .join("weights.onnx.download.tmp")
        .exists());

    // 5. Path traversal guard on delete_model + clean deletion.
    let trav_err = mgr.delete_model("../outside", &models_dir).unwrap_err();
    assert!(matches!(trav_err, SttError::InvalidModelPath { .. }));
    assert!(outside_dir.join("keep.txt").exists());

    mgr.delete_model("mit-model", &models_dir)
        .expect("delete mit-model");
    assert!(!models_dir.join("mit-model").exists());

    let listed = mgr.list_models(&models_dir);
    let mit_listed = listed
        .iter()
        .find(|r| r.model_id == "mit-model")
        .expect("mit listed");
    assert!(!mit_listed.installed);
    assert_eq!(mit_listed.missing_files.len(), 2);

    stall_release.notify_waiters();
    http_task.abort();
}

#[tokio::test]
async fn test_auto_fallback_switchover_does_not_stall_when_transcript_channel_full() {
    // Regression test for Finding (b): when outer_rx (capacity 256) is completely full and
    // forward_cloud_events is blocked trying to deliver another Cloud event, Cloud failover
    // must NOT stall perform_atomic_switchover / push_audio / stop, and Local segment_ids
    // must still remain strictly above all delivered Cloud segment_ids.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let burst_done = Arc::new(Notify::new());
    let burst_done_srv = Arc::clone(&burst_done);
    let drop_notify = Arc::new(Notify::new());
    let drop_notify_srv = Arc::clone(&drop_notify);

    let server_task = tokio::spawn(async move {
        let mut conn_handles = Vec::new();
        for conn_idx in 0..2usize {
            let (stream, _) = listener.accept().await.expect("accept");
            let bd = Arc::clone(&burst_done_srv);
            let dn = Arc::clone(&drop_notify_srv);
            conn_handles.push(tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("accept ws");
                let (mut sink, _read) = ws.split();
                if conn_idx == 0 {
                    // Flood >256 events on one stream to saturate outer_tx (256) plus park
                    // forward_cloud_events awaiting channel capacity.
                    for seq in 0..320usize {
                        let res = json!({
                            "type": "Results",
                            "start": seq as f64 * 0.1,
                            "duration": 0.1,
                            "is_final": true,
                            "channel": {
                                "alternatives": [{ "transcript": format!("flood-{seq}") }]
                            }
                        });
                        if sink.send(Message::text(res.to_string())).await.is_err() {
                            break;
                        }
                    }
                    bd.notify_one();
                }
                dn.notified().await;
                let _ = sink.send(Message::Close(None)).await;
            }));
        }

        drop_notify_srv.notified().await;
        for h in conn_handles {
            let _ = h.await;
        }
        drop(listener);
    });

    let cloud_cfg = CloudSttConfig {
        provider: CloudSttProviderKind::DeepgramNova,
        api_key: "dg_backpressure_key".to_owned(),
        endpoint_override: Some(format!("ws://{addr}/v1/listen")),
        connect_timeout: Duration::from_millis(120),
        reconnect_backoff_initial: Duration::from_millis(25),
        reconnect_backoff_max: Duration::from_millis(50),
        fallback_disconnect_threshold: Duration::from_millis(120),
        ..CloudSttConfig::default()
    };
    let cloud = CloudWsSttProvider::new(cloud_cfg).expect("cloud");

    let local_builder: LocalSttBuilder = Arc::new(|cfg: &SttSessionConfig| {
        let provider = LocalSttProvider::new_with_components(
            cfg.clone(),
            Box::new(ScriptedVad::new()),
            Box::new(ScriptedVad::new()),
            Arc::new(SpyAsrBackend {
                name: "moonshine-streaming-vi",
                prefix: "local",
            }),
            None,
        );
        Ok(Box::new(provider))
    });

    let mut provider = AutoFallbackSttProvider::new(cloud, local_builder, None);
    let mut rx = provider
        .start("sess-full-chan", SttSessionConfig::default())
        .await
        .expect("start provider");

    // Wait until the server has pushed 320 events (filling all 256 slots of outer_rx + blocking forwarder).
    tokio::time::timeout(Duration::from_secs(3), burst_done.notified())
        .await
        .expect("server flood completes");
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Deliberately DO NOT drain `rx` yet! Trigger Cloud disconnect -> DegradedExceeded -> Local switchover.
    drop_notify.notify_waiters();
    server_task.await.expect("server join");

    // Failover MUST complete without stalling even while `rx` is full!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !provider.is_local_active() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "AutoFallbackSttProvider stalled during switchover while outer_rx was full"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // `push_audio` must ALSO succeed promptly (route.write() is not held across outer_tx.send).
    let mut post_speech = vec![0.3_f32; 640];
    post_speech.extend(vec![0.0_f32; 160]);
    tokio::time::timeout(
        Duration::from_secs(1),
        provider.push_audio(SpeakerChannel::You, 2_000, &post_speech),
    )
    .await
    .expect("push_audio must not stall when outer_rx is full")
    .expect("push_audio succeeds on local");

    // Now drain all Cloud + Local events and verify strict monotonic segment_id ordering.
    let mut max_cloud_id = 0_u64;
    let mut min_local_id = u64::MAX;
    let mut local_count = 0usize;

    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while local_count == 0 {
        let remaining = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
        let ev = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("drain timeout")
            .expect("channel open");
        if ev.engine == "deepgram-nova" {
            max_cloud_id = max_cloud_id.max(ev.segment_id);
        } else {
            min_local_id = min_local_id.min(ev.segment_id);
            local_count += 1;
        }
    }

    assert!(max_cloud_id >= 256, "expected >=256 buffered cloud events");
    assert!(
        min_local_id > max_cloud_id,
        "local segment_id {min_local_id} must be strictly > max cloud segment_id {max_cloud_id}"
    );

    provider.stop().await.expect("stop provider");
}
