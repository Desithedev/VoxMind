use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use core_types::{
    ActionItem, KeyPointItem, McpInvocationOrigin, McpInvocationRecord, McpInvocationStatus,
    MeetingMetrics, SpeakerChannel, SummaryDocument, TranscriptEvent,
};
use live_agent::{
    AgentError, ChatMessage, HybridLlmClient, LlmClientConfig, LlmCompletionRequest, LlmProfile,
    LlmProviderKind, PostCallSummarizer, SummarizerConfig,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
struct CapturedRequest {
    method_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl CapturedRequest {
    fn path(&self) -> &str {
        self.method_line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body_json(&self) -> serde_json::Value {
        match serde_json::from_str(&self.body) {
            Ok(val) => val,
            Err(err) => panic!("captured HTTP body should be valid JSON: {err}"),
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0_u8; 1024];
    let mut header_end = None;

    let hdr_end = loop {
        if let Some(pos) = header_end {
            break pos;
        }
        let n = match stream.read(&mut tmp).await {
            Ok(n) => n,
            Err(err) => panic!("read request headers failed: {err}"),
        };
        assert!(n > 0, "unexpected EOF while reading HTTP request headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let method_line = lines.next().unwrap_or_default().to_owned();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().unwrap_or(0);
            }
            headers.push((key, val));
        }
    }

    while buf.len() < hdr_end + content_length {
        let n = match stream.read(&mut tmp).await {
            Ok(n) => n,
            Err(err) => panic!("read request body failed: {err}"),
        };
        assert!(n > 0, "unexpected EOF while reading HTTP request body");
        buf.extend_from_slice(&tmp[..n]);
    }

    let body = String::from_utf8_lossy(&buf[hdr_end..hdr_end + content_length]).into_owned();
    CapturedRequest {
        method_line,
        headers,
        body,
    }
}

async fn write_json_response(stream: &mut TcpStream, status_line: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if let Err(err) = stream.write_all(response.as_bytes()).await {
        panic!("write response failed: {err}");
    }
    let _ = stream.shutdown().await;
}

fn openai_profile(base_url: String) -> LlmProfile {
    LlmProfile {
        id: "fast".to_owned(),
        name: "Fast OpenAI".to_owned(),
        provider: LlmProviderKind::OpenAiCompatible,
        base_url,
        model: "gpt-4o-mini".to_owned(),
        secret_ref: "llm-fast-key".to_owned(),
        temperature: 0.2,
        max_tokens: 1024,
    }
}

fn anthropic_profile(base_url: String) -> LlmProfile {
    LlmProfile {
        id: "strong".to_owned(),
        name: "Strong Claude".to_owned(),
        provider: LlmProviderKind::AnthropicNative,
        base_url,
        model: "claude-sonnet-4-20250514".to_owned(),
        secret_ref: "llm-strong-key".to_owned(),
        temperature: 0.1,
        max_tokens: 2048,
    }
}

fn make_segment(
    segment_id: u64,
    channel: SpeakerChannel,
    start_ms: u64,
    end_ms: u64,
    text: &str,
) -> TranscriptEvent {
    TranscriptEvent {
        session_id: "sess-p2-2".to_owned(),
        segment_id,
        channel,
        text: text.to_owned(),
        is_final: true,
        start_ms,
        end_ms,
        language: "vi".to_owned(),
        engine: "moonshine-streaming-vi".to_owned(),
    }
}

#[tokio::test]
async fn test_openai_json_completion_and_url_normalization() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let captured_srv = Arc::clone(&captured);

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let req = read_http_request(&mut stream).await;
            captured_srv.lock().await.push(req);
            let resp = serde_json::json!({
                "id": "chatcmpl-1",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "{\"status\":\"ok\",\"count\":2}" },
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            write_json_response(&mut stream, "200 OK", &resp).await;
        }
    });

    let client = HybridLlmClient::new().expect("client builds");
    let req = LlmCompletionRequest::new(vec![
        ChatMessage::system("Return JSON."),
        ChatMessage::user("Status check"),
    ])
    .with_json_schema(
        "status_reply",
        serde_json::json!({
            "type": "object",
            "required": ["status", "count"],
            "properties": {
                "status": { "type": "string" },
                "count": { "type": "integer" }
            }
        }),
    );

    let profile_no_v1 = openai_profile(format!("http://{addr}"));
    let out1 = client
        .complete_json(&profile_no_v1, "sk-openai-test-123", &req)
        .await
        .expect("first completion succeeds");
    assert_eq!(out1["status"], "ok");
    assert_eq!(out1["count"], 2);

    // Local Ollama style: base_url includes /v1 and api_key is empty.
    let profile_with_v1 = openai_profile(format!("http://{addr}/v1/"));
    let out2 = client
        .complete_json(&profile_with_v1, "", &req)
        .await
        .expect("second completion succeeds");
    assert_eq!(out2["status"], "ok");

    server.await.expect("server completes");
    let requests = captured.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path(), "/v1/chat/completions");
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer sk-openai-test-123")
    );
    assert_eq!(requests[0].body_json()["stream"], false);
    assert_eq!(
        requests[0].body_json()["response_format"]["type"],
        "json_schema"
    );

    assert_eq!(requests[1].path(), "/v1/chat/completions");
    assert_eq!(requests[1].header("authorization"), None);
}

#[tokio::test]
async fn test_openai_sse_handles_split_chunks_across_tcp_reads() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("local addr");

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let req = read_http_request(&mut stream).await;
        assert_eq!(req.path(), "/v1/chat/completions");
        assert_eq!(req.body_json()["stream"], true);

        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("write headers");
        stream.flush().await.expect("flush headers");

        // Split lines AND multi-byte UTF-8 ("ch\xC3\xA0o", "t\xE1\xBB\x91t") across separate TCP reads.
        let fragments: &[&[u8]] = &[
            b": keepalive\r\n\r\n",
            b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n",
            b"da",
            b"ta: {\"choices\":[{\"delta\":{\"content\":\"Xin ch",
            b"\xC3",
            b"\xA0o! \"}}]}\n",
            b"\n",
            b"data: {\"choices\":[{\"delta\":{\"content\":\"H\xC3\xB4m nay r\xE1\xBA",
            b"\xA5t t\xE1",
            b"\xBB\x91t.\"}}]}\r\n\r\n",
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            b"data: [DONE]\n\n",
        ];

        for chunk in fragments {
            stream.write_all(chunk).await.expect("write fragment");
            stream.flush().await.expect("flush fragment");
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        let _ = stream.shutdown().await;
    });

    let client = HybridLlmClient::new().expect("client builds");
    let profile = openai_profile(format!("http://{addr}/v1"));
    let req = LlmCompletionRequest::new(vec![ChatMessage::user("Greet in Vietnamese")]);

    let mut rx = client
        .stream_chat(&profile, "sk-stream-key", &req)
        .await
        .expect("stream starts");

    let mut assembled = String::new();
    while let Some(item) = rx.recv().await {
        let delta = item.expect("delta chunk succeeds");
        assembled.push_str(&delta);
    }

    server.await.expect("server completes");
    assert_eq!(assembled, "Xin chào! Hôm nay rất tốt.");
}

#[tokio::test]
async fn test_anthropic_native_json_and_sse_content_block_delta() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let captured_srv = Arc::clone(&captured);

    let server = tokio::spawn(async move {
        // Request 1: Non-streaming JSON
        {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let req = read_http_request(&mut stream).await;
            captured_srv.lock().await.push(req);
            let resp = serde_json::json!({
                "id": "msg_01",
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "text", "text": "{\"decision\":\"approved\"}" }]
            })
            .to_string();
            write_json_response(&mut stream, "200 OK", &resp).await;
        }

        // Request 2: Streaming SSE content_block_delta
        {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let req = read_http_request(&mut stream).await;
            captured_srv.lock().await.push(req);

            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                )
                .await
                .expect("write headers");

            let events: &[&[u8]] = &[
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_02\"}}\n\n",
                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                b"event: ping\ndata: {\"type\":\"ping\"}\n\n",
                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_de",
                b"lta\",\"text\":\"Ch\xC3\xA0o \"}}\n\n",
                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"b\xE1\xBA\xA1n!\"}}\n\n",
                b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            ];

            for ev in events {
                stream.write_all(ev).await.expect("write sse");
                stream.flush().await.expect("flush sse");
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
            let _ = stream.shutdown().await;
        }
    });

    let client = HybridLlmClient::new().expect("client builds");
    let profile = anthropic_profile(format!("http://{addr}"));
    let req = LlmCompletionRequest::new(vec![
        ChatMessage::system("You are concise."),
        ChatMessage::user("Approve?"),
    ]);

    let json_val = client
        .complete_json(&profile, "sk-ant-secret-key-42", &req)
        .await
        .expect("anthropic json succeeds");
    assert_eq!(json_val["decision"], "approved");

    let mut rx = client
        .stream_chat(&profile, "sk-ant-secret-key-42", &req)
        .await
        .expect("anthropic sse starts");
    let mut streamed = String::new();
    while let Some(chunk) = rx.recv().await {
        streamed.push_str(&chunk.expect("sse delta ok"));
    }
    assert_eq!(streamed, "Chào bạn!");

    server.await.expect("server completes");
    let requests = captured.lock().await;
    assert_eq!(requests.len(), 2);
    for (idx, r) in requests.iter().enumerate() {
        assert_eq!(r.path(), "/v1/messages", "request {idx} path");
        assert_eq!(
            r.header("x-api-key"),
            Some("sk-ant-secret-key-42"),
            "request {idx} x-api-key"
        );
        assert_eq!(
            r.header("anthropic-version"),
            Some("2023-06-01"),
            "request {idx} anthropic-version"
        );
        let body = r.body_json();
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["messages"][0]["role"], "user");
        assert!(
            body["system"]
                .as_str()
                .is_some_and(|s| s.contains("You are concise.")),
            "system prompt must be top-level"
        );
    }
}

#[tokio::test]
async fn test_llm_errors_redact_api_key() {
    let secret = "sk-live-secret-token-never-leak-987654";
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("local addr");

    let statuses: [(&str, u16); 6] = [
        ("401 Unauthorized", 401),
        ("429 Too Many Requests", 429),
        ("500 Internal Server Error", 500),
        ("401 Unauthorized", 401),
        ("429 Too Many Requests", 429),
        ("500 Internal Server Error", 500),
    ];

    let server = tokio::spawn(async move {
        for (status_line, code) in statuses {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let _req = read_http_request(&mut stream).await;
            let body = serde_json::json!({
                "error": {
                    "code": code,
                    "message": format!("Provider rejected credential Bearer {secret} on request")
                }
            })
            .to_string();
            write_json_response(&mut stream, status_line, &body).await;
        }
    });

    let client = HybridLlmClient::new().expect("client builds");
    let oa_profile = openai_profile(format!("http://{addr}"));
    let ant_profile = anthropic_profile(format!("http://{addr}"));
    let req = LlmCompletionRequest::new(vec![ChatMessage::user("ping")]);

    // Check OpenAI 401/429/500 across complete_json and stream_chat
    for (idx, expected_status) in [401_u16, 429, 500].into_iter().enumerate() {
        let err = if idx == 1 {
            client
                .stream_chat(&oa_profile, secret, &req)
                .await
                .expect_err("expected HTTP error")
        } else {
            client
                .complete_json(&oa_profile, secret, &req)
                .await
                .expect_err("expected HTTP error")
        };

        assert!(
            matches!(err, AgentError::HttpStatus { status, .. } if status == expected_status),
            "unexpected error variant: {err:?}"
        );
        let display = err.to_string();
        let debug = format!("{err:?}");
        assert!(
            !display.contains(secret),
            "Display leaked secret: {display}"
        );
        assert!(!debug.contains(secret), "Debug leaked secret: {debug}");
        assert!(
            display.contains("[redacted]"),
            "Display should show redaction marker: {display}"
        );
    }

    // Check Anthropic 401/429/500
    for (idx, expected_status) in [401_u16, 429, 500].into_iter().enumerate() {
        let err = if idx == 2 {
            client
                .stream_chat(&ant_profile, secret, &req)
                .await
                .expect_err("expected HTTP error")
        } else {
            client
                .complete_json(&ant_profile, secret, &req)
                .await
                .expect_err("expected HTTP error")
        };

        assert!(
            matches!(err, AgentError::HttpStatus { status, .. } if status == expected_status),
            "unexpected error variant: {err:?}"
        );
        let display = err.to_string();
        let debug = format!("{err:?}");
        assert!(
            !display.contains(secret),
            "Display leaked secret: {display}"
        );
        assert!(!debug.contains(secret), "Debug leaked secret: {debug}");
        assert!(
            display.contains("[redacted]"),
            "Display should show redaction marker: {display}"
        );
    }

    // Also verify invalid embedded-credential URL never leaks embedded password.
    let bad_url_profile = openai_profile(format!("https://user:{secret}@api.example.com/v1"));
    let url_err = client
        .complete_json(&bad_url_profile, secret, &req)
        .await
        .expect_err("embedded credentials must be rejected");
    assert!(matches!(url_err, AgentError::InvalidUrl(_)));
    assert!(!url_err.to_string().contains(secret));
    assert!(!format!("{url_err:?}").contains(secret));

    // Also verify mid-stream SSE error events redact the API key (OpenAI & Anthropic).
    let sse_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sse error listener");
    let sse_addr = sse_listener.local_addr().expect("local addr");
    let sse_server = tokio::spawn(async move {
        for is_anthropic in [false, true] {
            let (mut stream, _) = sse_listener.accept().await.expect("accept");
            let _req = read_http_request(&mut stream).await;
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                )
                .await
                .expect("write headers");
            let ev = if is_anthropic {
                format!(
                    "event: error\ndata: {{\"type\":\"error\",\"error\":{{\"message\":\"Rejected {secret}\"}}}}\n\n"
                )
            } else {
                format!("data: {{\"error\":{{\"message\":\"Rate limit for {secret}\"}}}}\n\n")
            };
            stream
                .write_all(ev.as_bytes())
                .await
                .expect("write sse error");
            let _ = stream.shutdown().await;
        }
    });

    for prof in [
        openai_profile(format!("http://{sse_addr}")),
        anthropic_profile(format!("http://{sse_addr}")),
    ] {
        let mut rx = client
            .stream_chat(&prof, secret, &req)
            .await
            .expect("stream handshake ok");
        let item = rx.recv().await.expect("error item sent");
        let stream_err = item.expect_err("stream must surface error");
        assert!(!stream_err.to_string().contains(secret));
        assert!(!format!("{stream_err:?}").contains(secret));
        assert!(stream_err.to_string().contains("[redacted]"));
    }

    sse_server.await.expect("sse error server completes");
    server.await.expect("server completes");
}

#[tokio::test]
async fn test_url_scheme_validation_and_timeout() {
    let client = HybridLlmClient::with_config(LlmClientConfig {
        connect_timeout: Duration::from_millis(200),
        request_timeout: Duration::from_millis(150),
        stream_idle_timeout: Duration::from_millis(150),
    })
    .expect("client builds");

    let req = LlmCompletionRequest::new(vec![ChatMessage::user("hello")]);

    for bad_url in [
        "",
        "file:///C:/Windows/win.ini",
        "ftp://example.com/v1",
        "not a url",
    ] {
        let profile = openai_profile(bad_url.to_owned());
        let err = client
            .complete_json(&profile, "sk-test", &req)
            .await
            .expect_err("invalid scheme/url must fail");
        assert!(
            matches!(err, AgentError::InvalidUrl(_)),
            "expected InvalidUrl for `{bad_url}`, got {err:?}"
        );
    }

    // Stalled server triggers explicit request timeout
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let _req = read_http_request(&mut stream).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    let slow_profile = openai_profile(format!("http://{addr}"));
    let timeout_err = client
        .complete_json(&slow_profile, "sk-test", &req)
        .await
        .expect_err("slow request should time out");
    assert!(
        matches!(timeout_err, AgentError::Timeout(_)),
        "expected Timeout error, got {timeout_err:?}"
    );
    server.await.expect("server completes");

    // Stalled SSE chunk mid-stream triggers explicit stream idle timeout
    let sse_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sse timeout listener");
    let sse_addr = sse_listener.local_addr().expect("local addr");
    let sse_server = tokio::spawn(async move {
        let (mut stream, _) = sse_listener.accept().await.expect("accept");
        let _req = read_http_request(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("write headers");
        stream
            .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n")
            .await
            .expect("write first chunk");
        stream.flush().await.expect("flush");
        tokio::time::sleep(Duration::from_millis(450)).await;
    });

    let mut rx = client
        .stream_chat(
            &openai_profile(format!("http://{sse_addr}")),
            "sk-test",
            &req,
        )
        .await
        .expect("stream starts");
    assert_eq!(rx.recv().await.expect("first item").expect("ok"), "Hi");
    let mid_err = rx
        .recv()
        .await
        .expect("timeout item")
        .expect_err("expected idle timeout");
    assert!(
        matches!(mid_err, AgentError::Timeout(_)),
        "expected stream idle Timeout, got {mid_err:?}"
    );
    sse_server.await.expect("sse timeout server completes");
}

#[tokio::test]
async fn test_summarizer_strips_code_fence_and_runs_map_reduce_over_20min() {
    // Part A: Single-window <= 20 min where local Ollama wraps JSON in ```json ... ``` code fences.
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("local addr");
        let call_count = Arc::new(AtomicUsize::new(0));
        let call_count_srv = Arc::clone(&call_count);

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let _req = read_http_request(&mut stream).await;
            call_count_srv.fetch_add(1, Ordering::SeqCst);

            let fenced_content = "Here is the structured summary:\n```json\n{\n  \"narrative_overview\": \"Cuộc họp chốt lộ trình Phase 2.\",\n  \"key_points\": [{\"timestamp_ms\": 12000, \"text\": \"Thống nhất dùng SQLite FTS5.\"}],\n  \"action_items\": [{\"owner\": \"You\", \"description\": \"Hoàn thiện live-agent\", \"due_date\": \"2026-12-10\", \"priority\": \"high\"}]\n}\n```\n";
            let resp = serde_json::json!({
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": fenced_content },
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            write_json_response(&mut stream, "200 OK", &resp).await;
        });

        let client = HybridLlmClient::new().expect("client builds");
        let profile = openai_profile(format!("http://{addr}/v1"));
        let metrics = MeetingMetrics {
            you_talk_ms: 120_000,
            them_talk_ms: 180_000,
            you_ratio: 0.4,
            you_wpm: 130,
            them_wpm: 140,
            overlap_count: 1,
            monologue_alert_active: false,
            current_monologue_secs: 15,
        };
        let transcript = vec![
            make_segment(
                1,
                SpeakerChannel::You,
                5_000,
                15_000,
                "Chốt lộ trình Phase 2 nhé.",
            ),
            make_segment(
                2,
                SpeakerChannel::Them,
                16_000,
                30_000,
                "Đồng ý, dùng SQLite FTS5.",
            ),
        ];

        let summary = PostCallSummarizer::summarize(
            &client,
            &profile,
            "",
            "Sprint Planning",
            Some(&metrics),
            &transcript,
            &[],
            SummarizerConfig::default(),
        )
        .await
        .expect("single-window fenced summary succeeds");

        server.await.expect("server completes");
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            summary,
            SummaryDocument {
                narrative_overview: "Cuộc họp chốt lộ trình Phase 2.".to_owned(),
                key_points: vec![KeyPointItem {
                    timestamp_ms: 12_000,
                    text: "Thống nhất dùng SQLite FTS5.".to_owned(),
                }],
                action_items: vec![ActionItem {
                    owner: SpeakerChannel::You,
                    description: "Hoàn thiện live-agent".to_owned(),
                    due_date: Some("2026-12-10".to_owned()),
                    priority: "high".to_owned(),
                }],
            }
        );
    }

    // Part B: Over 20 minutes (default map_window_ms = 1_200_000) across 3 windows -> 3 Map + 1 Reduce.
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("local addr");
        let captured_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured_bodies);

        let server = tokio::spawn(async move {
            for idx in 0..4_usize {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let req = read_http_request(&mut stream).await;
                let body_json = req.body_json();
                let prompt_text = body_json["messages"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| m["content"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                captured_srv.lock().await.push(prompt_text);

                let content = if idx < 3 {
                    format!(
                        "```json\n{{\"narrative_overview\":\"Chunk {idx} summary\",\"key_points\":[{{\"timestamp_ms\":{},\"text\":\"Key point chunk {idx}\"}}],\"action_items\":[{{\"owner\":\"them\",\"description\":\"Task chunk {idx}\",\"due_date\":null,\"priority\":\"medium\"}}]}}\n```",
                        (idx as u64) * 1_200_000 + 30_000
                    )
                } else {
                    "```json\n{\"narrative_overview\":\"Tổng hợp cuộc họp 45 phút qua 3 chặng.\",\"key_points\":[{\"timestamp_ms\":30000,\"text\":\"Mở đầu kế hoạch Q1\"},{\"timestamp_ms\":1260000,\"text\":\"Kiểm tra giá hợp đồng từ CRM\"},{\"timestamp_ms\":2500000,\"text\":\"Chốt ngày bàn giao\"}],\"action_items\":[{\"owner\":\"you\",\"description\":\"Gửi báo giá cập nhật\",\"due_date\":\"2026-12-15\",\"priority\":\"high\"},{\"owner\":\"them\",\"description\":\"Xác nhận ngân sách\",\"due_date\":null,\"priority\":\"medium\"}]}\n```".to_owned()
                };

                let resp = serde_json::json!({
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": content },
                        "finish_reason": "stop"
                    }]
                })
                .to_string();
                write_json_response(&mut stream, "200 OK", &resp).await;
            }
        });

        let client = HybridLlmClient::new().expect("client builds");
        let profile = openai_profile(format!("http://{addr}/v1"));
        let metrics = MeetingMetrics {
            you_talk_ms: 900_000,
            them_talk_ms: 1_500_000,
            you_ratio: 0.375,
            you_wpm: 120,
            them_wpm: 135,
            overlap_count: 3,
            monologue_alert_active: false,
            current_monologue_secs: 20,
        };
        let transcript = vec![
            make_segment(
                1,
                SpeakerChannel::You,
                30_000,
                90_000,
                "WINDOW_ZERO_ALPHA khởi động Q1.",
            ),
            make_segment(
                2,
                SpeakerChannel::Them,
                1_260_000,
                1_320_000,
                "WINDOW_ONE_BETA kiểm tra giá CRM.",
            ),
            make_segment(
                3,
                SpeakerChannel::You,
                2_500_000,
                2_560_000,
                "WINDOW_TWO_GAMMA chốt lịch bàn giao.",
            ),
        ];
        let mcp_records = vec![McpInvocationRecord {
            id: "mcp-1".to_owned(),
            origin: McpInvocationOrigin::AutoLive,
            parent_ask_id: None,
            server_id: "crm".to_owned(),
            tool_name: "lookup_contract".to_owned(),
            arguments_json: "{\"account\":\"Acme\"}".to_owned(),
            status: McpInvocationStatus::Completed,
            result_summary: Some("Contract #AC-99 expires Jan 2027".to_owned()),
            raw_result_json: None,
            duration_ms: 210,
            created_at_ms: 1_265_000,
        }];

        let cfg = SummarizerConfig::default();
        assert_eq!(cfg.map_window_ms, 1_200_000);

        let summary = PostCallSummarizer::summarize(
            &client,
            &profile,
            "sk-map-reduce",
            "Quarterly Deal Review",
            Some(&metrics),
            &transcript,
            &mcp_records,
            cfg,
        )
        .await
        .expect("map-reduce summary succeeds");

        server.await.expect("server completes");

        let prompts = captured_bodies.lock().await;
        assert_eq!(prompts.len(), 4, "expected 3 map calls + 1 reduce call");
        assert!(prompts[0].contains("WINDOW_ZERO_ALPHA"));
        assert!(!prompts[0].contains("WINDOW_ONE_BETA"));
        assert!(prompts[1].contains("WINDOW_ONE_BETA"));
        assert!(!prompts[1].contains("WINDOW_TWO_GAMMA"));
        assert!(prompts[2].contains("WINDOW_TWO_GAMMA"));
        assert!(prompts[3].contains("Chunk 0 summary"));
        assert!(prompts[3].contains("Chunk 1 summary"));
        assert!(prompts[3].contains("Chunk 2 summary"));
        assert!(prompts[3].contains("lookup_contract"));
        assert!(prompts[3].contains("Contract #AC-99 expires Jan 2027"));

        assert_eq!(
            summary.narrative_overview,
            "Tổng hợp cuộc họp 45 phút qua 3 chặng."
        );
        assert_eq!(summary.key_points.len(), 3);
        assert_eq!(summary.action_items.len(), 2);
        assert_eq!(summary.action_items[0].owner, SpeakerChannel::You);
        assert_eq!(summary.action_items[1].owner, SpeakerChannel::Them);
    }
}
