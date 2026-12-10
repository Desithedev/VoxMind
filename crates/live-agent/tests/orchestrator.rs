//! Integration tests for `live-agent` Phase 3 (Review Focus #3 and #4):
//! deterministic metrics engine, background MCP dedupe/cooldown guardrails,
//! LRU `McpContextStore` grounding Live Coaching, `Ask AI` pause/resume on
//! Approve & Reject with a hard 3-step tool cap, and OpenAI/Anthropic tool calling.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use core_types::{
    AskAiTurnState, CoachingCardKind, McpInvocationOrigin, McpInvocationRecord,
    McpInvocationStatus, SpeakerChannel, TranscriptEvent,
};
use live_agent::{
    canonicalize_json, AgentError, ChatMessage, GuardrailDecision, HybridLlmClient, LiveAgentEvent,
    LiveContextWindow, LiveOrchestrator, LiveOrchestratorConfig, LlmCompletionRequest, LlmProfile,
    LlmProviderKind, McpContextEntry, McpContextStore, McpGuardrailConfig, McpGuardrails,
    MetricsConfig, MetricsEngine, ToolDefinition, DEFAULT_MCP_ENTRY_MAX_CHARS,
    DEFAULT_MCP_TOTAL_MAX_CHARS, HARD_MAX_ASK_AI_TOOL_STEPS,
};
use mcp_host::{
    McpConnector, McpError, McpPoolConfig, McpServerConfig, McpServerPool, McpToolCallResult,
    McpToolDescriptor, McpTransportClient, McpTransportConfig, ToolPolicy,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

// ---------------------------------------------------------------------------
// Offline mock HTTP LLM server helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    method_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl CapturedHttpRequest {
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

    fn body_json(&self) -> Value {
        match serde_json::from_str(&self.body) {
            Ok(val) => val,
            Err(err) => panic!("captured HTTP body must be valid JSON: {err}"),
        }
    }
}

struct MockHttpReply {
    status_line: &'static str,
    body: String,
}

impl MockHttpReply {
    fn ok_json(body: Value) -> Self {
        Self {
            status_line: "200 OK",
            body: body.to_string(),
        }
    }

    fn status_json(status_line: &'static str, body: Value) -> Self {
        Self {
            status_line,
            body: body.to_string(),
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> CapturedHttpRequest {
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
    CapturedHttpRequest {
        method_line,
        headers,
        body,
    }
}

async fn write_http_reply(stream: &mut TcpStream, reply: &MockHttpReply) {
    let response = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.status_line,
        reply.body.len(),
        reply.body
    );
    if let Err(err) = stream.write_all(response.as_bytes()).await {
        panic!("write mock HTTP reply failed: {err}");
    }
    let _ = stream.shutdown().await;
}

async fn spawn_scripted_llm_server(
    replies: Vec<MockHttpReply>,
) -> (
    String,
    Arc<Mutex<Vec<CapturedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(err) => panic!("bind mock LLM server failed: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(err) => panic!("mock LLM local addr failed: {err}"),
    };
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        for reply in replies {
            let (mut stream, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(err) => panic!("accept LLM client failed: {err}"),
            };
            let req = read_http_request(&mut stream).await;
            captured_srv.lock().await.push(req);
            write_http_reply(&mut stream, &reply).await;
        }
    });

    (format!("http://{addr}/v1"), captured, handle)
}

fn openai_text_reply(content: &str) -> MockHttpReply {
    MockHttpReply::ok_json(json!({
        "id": "chatcmpl-mock",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    }))
}

fn openai_tool_call_reply(call_id: &str, name: &str, args: Value) -> MockHttpReply {
    MockHttpReply::ok_json(json!({
        "id": "chatcmpl-tool",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": args.to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    }))
}

fn openai_profile(base_url: String) -> LlmProfile {
    LlmProfile {
        id: "fast".to_owned(),
        name: "Mock OpenAI Fast".to_owned(),
        provider: LlmProviderKind::OpenAiCompatible,
        base_url,
        model: "gpt-4o-mini".to_owned(),
        secret_ref: "llm-fast".to_owned(),
        temperature: 0.2,
        max_tokens: 1024,
    }
}

fn anthropic_profile(base_url: String) -> LlmProfile {
    LlmProfile {
        id: "fast-anthropic".to_owned(),
        name: "Mock Anthropic Fast".to_owned(),
        provider: LlmProviderKind::AnthropicNative,
        base_url,
        model: "claude-sonnet-4-20250514".to_owned(),
        secret_ref: "llm-anthropic".to_owned(),
        temperature: 0.2,
        max_tokens: 1024,
    }
}

// ---------------------------------------------------------------------------
// Offline mock McpTransportClient + McpConnector for McpServerPool
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedMcpCall {
    tool_name: String,
    arguments: Value,
}

type MockToolResponder =
    Box<dyn Fn(&str, &Value) -> Result<McpToolCallResult, McpError> + Send + Sync>;

struct MockMcpClient {
    tools: Vec<McpToolDescriptor>,
    calls: Arc<Mutex<Vec<RecordedMcpCall>>>,
    call_count: Arc<AtomicUsize>,
    closed: AtomicBool,
    responder: MockToolResponder,
}

impl McpTransportClient for MockMcpClient {
    fn list_tools<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<McpToolDescriptor>, McpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let tools = self.tools.clone();
        Box::pin(async move { Ok(tools) })
    }

    fn call_tool<'life0, 'life1, 'async_trait>(
        &'life0 self,
        tool_name: &'life1 str,
        arguments: Value,
    ) -> Pin<Box<dyn Future<Output = Result<McpToolCallResult, McpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let name = tool_name.to_owned();
        let result = (self.responder)(&name, &arguments);
        let calls = Arc::clone(&self.calls);
        let count = Arc::clone(&self.call_count);
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            calls.lock().await.push(RecordedMcpCall {
                tool_name: name,
                arguments,
            });
            result
        })
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn shutdown<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = Result<(), McpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.closed.store(true, Ordering::Release);
        Box::pin(async move { Ok(()) })
    }
}

struct MockMcpConnector {
    client: Arc<MockMcpClient>,
}

impl McpConnector for MockMcpConnector {
    fn connect<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        _config: &'life1 McpServerConfig,
        _bearer_token: Option<&'life2 str>,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Arc<dyn McpTransportClient>, McpError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        let client = Arc::clone(&self.client);
        Box::pin(async move { Ok(client as Arc<dyn McpTransportClient>) })
    }
}

async fn build_mock_pool(
    server_id: &str,
    tools: Vec<McpToolDescriptor>,
    responder: MockToolResponder,
) -> (
    Arc<McpServerPool>,
    Arc<Mutex<Vec<RecordedMcpCall>>>,
    Arc<AtomicUsize>,
) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let call_count = Arc::new(AtomicUsize::new(0));
    let client = Arc::new(MockMcpClient {
        tools,
        calls: Arc::clone(&calls),
        call_count: Arc::clone(&call_count),
        closed: AtomicBool::new(false),
        responder,
    });
    let connector = Arc::new(MockMcpConnector { client });
    let pool = Arc::new(McpServerPool::with_connector(
        McpPoolConfig::default(),
        connector,
    ));

    let cfg = McpServerConfig {
        id: server_id.to_owned(),
        name: format!("Mock {server_id}"),
        enabled: true,
        default_tool_policy: None,
        tool_policies: BTreeMap::new(),
        transport: McpTransportConfig::Stdio {
            command: "mock-mcp".to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    };
    if let Err(err) = pool.connect_server(cfg, None).await {
        panic!("connect mock MCP server failed: {err}");
    }

    (pool, calls, call_count)
}

fn tool_descriptor(
    server_id: &str,
    tool_name: &str,
    description: &str,
    read_only_hint: Option<bool>,
) -> McpToolDescriptor {
    McpToolDescriptor {
        server_id: server_id.to_owned(),
        tool_name: tool_name.to_owned(),
        description: Some(description.to_owned()),
        input_schema_json: json!({
            "type": "object",
            "properties": {
                "a": { "type": "integer" },
                "b": { "type": "integer" },
                "query": { "type": "string" }
            }
        })
        .to_string(),
        read_only_hint,
        effective_policy: if read_only_hint == Some(true) {
            ToolPolicy::AutoReadOnly
        } else {
            ToolPolicy::RequireApproval
        },
    }
}

fn final_segment(
    segment_id: u64,
    channel: SpeakerChannel,
    start_ms: u64,
    end_ms: u64,
    text: &str,
) -> TranscriptEvent {
    TranscriptEvent {
        session_id: "sess-p3".to_owned(),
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

fn drain_events(rx: &mut tokio::sync::mpsc::Receiver<LiveAgentEvent>) -> Vec<LiveAgentEvent> {
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    events
}

// ---------------------------------------------------------------------------
// Review Focus #3: Metrics Engine 0ms edge-case precision
// ---------------------------------------------------------------------------

#[test]
fn test_metrics_engine_talk_ratio_wpm_monologue_and_overlap_400ms() {
    let mut engine = MetricsEngine::new(MetricsConfig::default());

    // Zero duration must never produce NaN.
    let initial = engine.snapshot();
    assert_eq!(initial.you_talk_ms, 0);
    assert_eq!(initial.them_talk_ms, 0);
    assert!(!initial.you_ratio.is_nan());
    assert!(initial.you_ratio.is_finite());
    assert_eq!(initial.you_ratio, 0.0);
    assert_eq!(initial.you_wpm, 0);
    assert_eq!(initial.them_wpm, 0);
    assert_eq!(initial.overlap_count, 0);
    assert!(!initial.monologue_alert_active);
    assert_eq!(initial.current_monologue_secs, 0);

    // Zero-duration VAD frame also never creates NaN or overlap.
    let zero_frame = engine.record_vad_frame(0, 0, true, true);
    assert!(!zero_frame.you_ratio.is_nan());
    assert_eq!(zero_frame.you_ratio, 0.0);
    assert_eq!(zero_frame.overlap_count, 0);

    // --- Monologue >= 90s ignoring < 2s pauses and resetting >= 2s pause ---
    // Speak 89.9s continuously as You (899 frames x 100ms).
    let mut ts = 0_u64;
    for _ in 0..899 {
        engine.record_vad_frame(ts, 100, true, false);
        ts += 100;
    }
    let before_threshold = engine.snapshot();
    assert_eq!(before_threshold.you_talk_ms, 89_900);
    assert_eq!(before_threshold.current_monologue_secs, 89);
    assert!(
        !before_threshold.monologue_alert_active,
        "monologue alert must stay false below 90s"
    );

    // Pause for 1,900ms (< 2s): must NOT reset monologue streak.
    for _ in 0..19 {
        engine.record_vad_frame(ts, 100, false, false);
        ts += 100;
    }
    let during_short_pause = engine.snapshot();
    assert_eq!(during_short_pause.current_monologue_secs, 89);
    assert!(!during_short_pause.monologue_alert_active);

    // Resume speaking for 100ms -> reaches 90,000ms -> alert activates.
    let at_threshold = engine.record_vad_frame(ts, 100, true, false);
    ts += 100;
    assert_eq!(at_threshold.you_talk_ms, 90_000);
    assert_eq!(at_threshold.current_monologue_secs, 90);
    assert!(
        at_threshold.monologue_alert_active,
        "monologue alert must activate at >= 90s even across a < 2s pause"
    );

    // Another < 2s pause (1,500ms) keeps monologue alert active.
    for _ in 0..15 {
        engine.record_vad_frame(ts, 100, false, false);
        ts += 100;
    }
    assert!(engine.snapshot().monologue_alert_active);

    // Reaching >= 2s continuous silence (500ms more -> 2,000ms total) resets monologue.
    for _ in 0..5 {
        engine.record_vad_frame(ts, 100, false, false);
        ts += 100;
    }
    let after_reset_pause = engine.snapshot();
    assert!(
        !after_reset_pause.monologue_alert_active,
        "monologue alert must reset after >= 2s silence"
    );
    assert_eq!(after_reset_pause.current_monologue_secs, 0);

    // --- Talk ratio with Them speaking 60s -> You=90s, Them=60s -> ratio 0.6 ---
    for _ in 0..600 {
        engine.record_vad_frame(ts, 100, false, true);
        ts += 100;
    }
    let ratio_snap = engine.snapshot();
    assert_eq!(ratio_snap.you_talk_ms, 90_000);
    assert_eq!(ratio_snap.them_talk_ms, 60_000);
    assert!(
        (ratio_snap.you_ratio - 0.6).abs() < 0.001,
        "expected you_ratio ~0.6, got {}",
        ratio_snap.you_ratio
    );

    // --- Overlap counted ONLY when >= 400ms ---
    // 390ms dual speech (39 frames x 10ms) must NOT count as overlap.
    for _ in 0..39 {
        engine.record_vad_frame(ts, 10, true, true);
        ts += 10;
    }
    assert_eq!(
        engine.snapshot().overlap_count,
        0,
        "390ms dual speech must not count as overlap"
    );

    // Break dual speech, then overlap for 650ms (65 frames x 10ms) -> exactly 1 overlap.
    engine.record_vad_frame(ts, 10, false, false);
    ts += 10;
    for _ in 0..65 {
        engine.record_vad_frame(ts, 10, true, true);
        ts += 10;
    }
    assert_eq!(
        engine.snapshot().overlap_count,
        1,
        "continuous 650ms dual speech must count as exactly 1 overlap"
    );

    // Break dual speech, then overlap with a single 400ms frame -> count becomes 2.
    engine.record_vad_frame(ts, 10, false, false);
    ts += 10;
    engine.record_vad_frame(ts, 400, true, true);
    assert_eq!(engine.snapshot().overlap_count, 2);

    // --- Sliding 60s WPM per channel (ignores interim segments & expires old words) ---
    engine.reset();
    assert_eq!(engine.snapshot().you_talk_ms, 0);
    assert_eq!(engine.snapshot().overlap_count, 0);

    // Interim (is_final = false) must be ignored.
    let mut interim = final_segment(1, SpeakerChannel::You, 0, 5_000, "one two three four five");
    interim.is_final = false;
    engine.record_transcript(&interim);
    assert_eq!(engine.snapshot().you_wpm, 0);

    // Final segments inside first 60s window.
    engine.record_transcript(&final_segment(
        2,
        SpeakerChannel::You,
        1_000,
        10_000,
        "mot hai ba bon nam sau bay tam chin muoi",
    )); // 10 words at t=10s
    engine.record_transcript(&final_segment(
        3,
        SpeakerChannel::Them,
        11_000,
        20_000,
        "alpha beta gamma delta epsilon",
    )); // 5 words at t=20s
    let wpm_early = engine.snapshot();
    assert_eq!(wpm_early.you_wpm, 10);
    assert_eq!(wpm_early.them_wpm, 5);

    // Advance past 60s from segment 2 (end_ms = 75_000 -> cutoff = 15_000).
    // Segment 2 (10_000 < 15_000) expires; segment 3 (20_000 >= 15_000) remains; new You segment adds 4 words.
    engine.record_transcript(&final_segment(
        4,
        SpeakerChannel::You,
        70_000,
        75_000,
        "chot phuong an nay",
    )); // 4 words
    let wpm_slid = engine.snapshot();
    assert_eq!(wpm_slid.you_wpm, 4);
    assert_eq!(wpm_slid.them_wpm, 5);
}

// ---------------------------------------------------------------------------
// Review Focus #4 (Part 1): Background MCP dedupe (reordered JSON) & cooldown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_background_mcp_dedupes_reordered_json_and_enforces_cooldown() {
    // 1. Canonical JSON treats reordered keys identically, including nested objects.
    let c1 = canonicalize_json(&json!({"b": 2, "a": 1, "nested": {"z": true, "x": [2, 1]}}));
    let c2 = canonicalize_json(&json!({"nested": {"x": [2, 1], "z": true}, "a": 1, "b": 2}));
    assert_eq!(c1, c2);
    assert_eq!(
        canonicalize_json(&json!({"b": 2, "a": 1})),
        "{\"a\":1,\"b\":2}"
    );

    // 2. Direct guardrail boundary check: 10m dedupe + 30s cooldown.
    let mut guardrails = McpGuardrails::new(McpGuardrailConfig::default());
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"b": 2, "a": 1}), 1_000),
        GuardrailDecision::Allowed { .. }
    ));
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"a": 1, "b": 2}), 5_000),
        GuardrailDecision::Deduplicated { .. }
    ));
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"a": 99}), 30_999),
        GuardrailDecision::CooldownActive { .. }
    ));
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"a": 99}), 31_000),
        GuardrailDecision::Allowed { .. }
    ));
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"a": 1, "b": 2}), 600_999),
        GuardrailDecision::Deduplicated { .. }
    ));
    assert!(matches!(
        guardrails.check_and_record("lookup_crm", &json!({"a": 1, "b": 2}), 601_000),
        GuardrailDecision::Allowed { .. }
    ));

    // 3. Full LiveOrchestrator integration with mock LLM router + mock McpServerPool.
    // Even if router proposes 2 actions in one trigger, at most 1 auto call executes per trigger.
    let router_replies = vec![
        // Trigger 1 (t = 1_000ms): router emits TWO actions -> only 1 auto call may execute!
        openai_text_reply(
            &json!({
                "actions": [
                    {
                        "action": "invoke",
                        "server_id": "crm",
                        "tool_name": "lookup_crm",
                        "arguments": { "b": 2, "a": 1 },
                        "reason": "Customer asked about Acme plan"
                    },
                    {
                        "action": "invoke",
                        "server_id": "crm",
                        "tool_name": "lookup_secondary",
                        "arguments": { "query": "backup" },
                        "reason": "Extra call that exceeds max 1 auto call per trigger"
                    }
                ]
            })
            .to_string(),
        ),
        // Trigger 2 (t = 5_000ms): reordered JSON {"a":1,"b":2} -> deduped!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "lookup_crm",
                "arguments": { "a": 1, "b": 2 },
                "reason": "Duplicate lookup with reordered keys"
            })
            .to_string(),
        ),
        // Trigger 3 (t = 15_000ms): different args within 30s cooldown -> blocked by cooldown!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "lookup_crm",
                "arguments": { "a": 42 },
                "reason": "Too soon for same tool"
            })
            .to_string(),
        ),
        // Trigger 4 (t = 32_000ms): past 30s cooldown with new args -> allowed!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "lookup_crm",
                "arguments": { "a": 42 },
                "reason": "Cooldown elapsed"
            })
            .to_string(),
        ),
        // Trigger 5 (t = 65_000ms): past 30s cooldown, still within 10m dedupe for {"a":1,"b":2} -> deduped!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "lookup_crm",
                "arguments": { "a": 1, "b": 2 },
                "reason": "Still inside 10m dedupe window"
            })
            .to_string(),
        ),
        // Trigger 6 (t = 602_000ms): past 10m dedupe AND 30s cooldown -> allowed again!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "lookup_crm",
                "arguments": { "a": 1, "b": 2 },
                "reason": "10m dedupe window expired"
            })
            .to_string(),
        ),
        // Trigger 7 (t = 605_000ms): RequireApproval tool -> proposed, NEVER auto-executed!
        openai_text_reply(
            &json!({
                "action": "invoke",
                "server_id": "crm",
                "tool_name": "update_crm",
                "arguments": { "a": 1 },
                "reason": "Log follow-up note"
            })
            .to_string(),
        ),
    ];

    let (base_url, _captured_llm, llm_handle) = spawn_scripted_llm_server(router_replies).await;
    let tools = vec![
        tool_descriptor("crm", "lookup_crm", "Lookup CRM account", Some(true)),
        tool_descriptor("crm", "lookup_secondary", "Secondary lookup", Some(true)),
        tool_descriptor("crm", "update_crm", "Update CRM account", Some(false)),
    ];
    let (pool, mcp_calls, mcp_count) = build_mock_pool(
        "crm",
        tools,
        Box::new(|name, args| {
            Ok(McpToolCallResult {
                summary_text: format!("Result for {name}: {args}"),
                raw_json: json!({ "tool": name, "args": args }).to_string(),
                is_error: false,
                duration_ms: 12,
            })
        }),
    )
    .await;

    let mut cfg = LiveOrchestratorConfig::new(openai_profile(base_url));
    cfg.coaching_enabled = false;
    let client = HybridLlmClient::new().expect("build LLM client");
    let (orchestrator, mut events_rx) =
        LiveOrchestrator::with_channel(cfg, client, "sk-test-guardrails", pool);

    // Trigger 1: executes ONLY 1 auto call despite router suggesting 2.
    let out1 = orchestrator
        .ingest_final_transcript(final_segment(
            1,
            SpeakerChannel::Them,
            500,
            1_000,
            "Check Acme plan details",
        ))
        .await
        .expect("trigger 1 succeeds");
    assert_eq!(out1.mcp_results.len(), 1);
    assert_eq!(out1.mcp_results[0].tool_name, "lookup_crm");
    assert_eq!(out1.mcp_results[0].origin, McpInvocationOrigin::AutoLive);
    assert_eq!(out1.mcp_results[0].status, McpInvocationStatus::Completed);
    assert_eq!(mcp_count.load(Ordering::SeqCst), 1);

    // Trigger 2: reordered JSON deduped.
    let out2 = orchestrator
        .ingest_final_transcript(final_segment(
            2,
            SpeakerChannel::Them,
            4_500,
            5_000,
            "Repeat Acme plan details",
        ))
        .await
        .expect("trigger 2 succeeds");
    assert!(out2.mcp_results.is_empty());
    assert_eq!(mcp_count.load(Ordering::SeqCst), 1);

    // Trigger 3: different args blocked by 30s per-tool cooldown.
    let out3 = orchestrator
        .ingest_final_transcript(final_segment(
            3,
            SpeakerChannel::Them,
            14_500,
            15_000,
            "Check another deal",
        ))
        .await
        .expect("trigger 3 succeeds");
    assert!(out3.mcp_results.is_empty());
    assert_eq!(mcp_count.load(Ordering::SeqCst), 1);

    // Trigger 4: past 30s cooldown -> executes.
    let out4 = orchestrator
        .ingest_final_transcript(final_segment(
            4,
            SpeakerChannel::Them,
            31_500,
            32_000,
            "Check deal 42 now",
        ))
        .await
        .expect("trigger 4 succeeds");
    assert_eq!(out4.mcp_results.len(), 1);
    assert_eq!(mcp_count.load(Ordering::SeqCst), 2);

    // Trigger 5: past 30s cooldown but inside 10m dedupe for {"a":1,"b":2}.
    let out5 = orchestrator
        .ingest_final_transcript(final_segment(
            5,
            SpeakerChannel::Them,
            64_500,
            65_000,
            "Check Acme again",
        ))
        .await
        .expect("trigger 5 succeeds");
    assert!(out5.mcp_results.is_empty());
    assert_eq!(mcp_count.load(Ordering::SeqCst), 2);

    // Trigger 6: past 10m dedupe -> allowed again.
    let out6 = orchestrator
        .ingest_final_transcript(final_segment(
            6,
            SpeakerChannel::Them,
            601_500,
            602_000,
            "Refresh Acme after 10 minutes",
        ))
        .await
        .expect("trigger 6 succeeds");
    assert_eq!(out6.mcp_results.len(), 1);
    assert_eq!(mcp_count.load(Ordering::SeqCst), 3);

    // Trigger 7: RequireApproval tool emits McpProposal instead of auto-executing.
    let out7 = orchestrator
        .ingest_final_transcript(final_segment(
            7,
            SpeakerChannel::Them,
            604_500,
            605_000,
            "Please update CRM",
        ))
        .await
        .expect("trigger 7 succeeds");
    assert!(out7.mcp_results.is_empty());
    assert_eq!(out7.mcp_proposals.len(), 1);
    assert_eq!(out7.mcp_proposals[0].tool_name, "update_crm");
    assert_eq!(out7.mcp_proposals[0].origin, McpInvocationOrigin::AutoLive);
    assert_eq!(out7.mcp_proposals[0].parent_ask_id, None);
    assert_eq!(mcp_count.load(Ordering::SeqCst), 3);

    // Approve the AutoLive proposal -> executes tool and updates McpContextStore;
    // resolving it a second time returns ProposalNotFound.
    let prop_id = out7.mcp_proposals[0].id.clone();
    let approved_auto = orchestrator
        .resolve_proposal(&prop_id, true, 606_000)
        .await
        .expect("approving AutoLive proposal succeeds");
    assert_eq!(approved_auto.record.origin, McpInvocationOrigin::AutoLive);
    assert_eq!(approved_auto.record.status, McpInvocationStatus::Completed);
    assert!(approved_auto.resumed_ask_ai.is_none());
    assert_eq!(mcp_count.load(Ordering::SeqCst), 4);
    assert!(orchestrator.active_mcp_ids().contains(&prop_id));
    assert!(matches!(
        orchestrator.resolve_proposal(&prop_id, true, 606_500).await,
        Err(AgentError::ProposalNotFound(_))
    ));

    let recorded = mcp_calls.lock().await;
    assert_eq!(recorded.len(), 4);
    assert_eq!(
        recorded
            .iter()
            .filter(|c| c.tool_name == "lookup_crm")
            .count(),
        3
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|c| c.tool_name == "update_crm")
            .count(),
        1
    );

    let events = drain_events(&mut events_rx);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, LiveAgentEvent::McpResult(_)))
            .count(),
        4
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, LiveAgentEvent::McpProposal(_)))
            .count(),
        1
    );

    // Also verify orchestrator exposes zero-latency metrics_snapshot.
    let m = orchestrator.record_vad_frame(606_500, 500, true, false);
    assert_eq!(m.you_talk_ms, 500);
    assert_eq!(orchestrator.metrics_snapshot().you_talk_ms, 500);

    llm_handle.await.expect("mock LLM server finished");
}

// ---------------------------------------------------------------------------
// Review Focus #4 (Part 2): McpContextStore LRU eviction & Coaching grounding
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_mcp_context_store_evicts_lru_within_budget_and_grounds_coaching() {
    // 1. Per-entry cap (~1,200 chars, UTF-8 safe) and ~6,000 char LRU budget.
    assert_eq!(DEFAULT_MCP_ENTRY_MAX_CHARS, 1_200);
    assert_eq!(DEFAULT_MCP_TOTAL_MAX_CHARS, 6_000);

    let mut store = McpContextStore::default();
    let long_vietnamese = "Tiếng Việt ngữ cảnh CRM khách hàng Acme ".repeat(80); // > 3,000 chars
    assert!(long_vietnamese.chars().count() > 2_000);

    for idx in 1..=5_u64 {
        let evicted = store.insert(McpContextEntry {
            invocation_id: format!("inv-{idx}"),
            origin: McpInvocationOrigin::AutoLive,
            server_id: "crm".to_owned(),
            tool_name: "get_account".to_owned(),
            summary: format!("Entry {idx}: {long_vietnamese}"),
            created_at_ms: idx * 1_000,
        });
        assert!(evicted.is_empty(), "first 5 entries fit in 6,000 chars");
    }
    assert_eq!(store.len(), 5);
    assert!(
        store
            .entries()
            .iter()
            .all(|e| e.summary.chars().count() <= DEFAULT_MCP_ENTRY_MAX_CHARS),
        "every entry must respect the 1,200 char per-entry cap"
    );
    assert!(store.total_chars() <= DEFAULT_MCP_TOTAL_MAX_CHARS);

    // Touch inv-1 so it becomes MRU; inv-2 is now the least recently used.
    assert!(store.touch("inv-1"));

    let evicted = store.insert(McpContextEntry {
        invocation_id: "inv-6".to_owned(),
        origin: McpInvocationOrigin::PreCall,
        server_id: "notion".to_owned(),
        tool_name: "read_spec".to_owned(),
        summary: format!("Entry 6: {long_vietnamese}"),
        created_at_ms: 6_000,
    });
    assert_eq!(
        evicted,
        vec!["inv-2".to_owned()],
        "LRU eviction must evict inv-2 after inv-1 was touched"
    );
    assert!(store.total_chars() <= DEFAULT_MCP_TOTAL_MAX_CHARS);
    let ids = store.active_ids();
    assert!(ids.contains(&"inv-1".to_owned()));
    assert!(!ids.contains(&"inv-2".to_owned()));
    assert!(ids.contains(&"inv-6".to_owned()));

    // Verify LiveContextWindow exposes [mcp:<id>] formatting and 3-minute sliding window.
    let mut window = LiveContextWindow::new("Close Enterprise renewal");
    for idx in 1..=3_u64 {
        window.add_mcp_result(&McpInvocationRecord {
            id: format!("rec-{idx}"),
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: "crm".to_owned(),
            tool_name: "lookup".to_owned(),
            arguments_json: "{}".to_owned(),
            status: McpInvocationStatus::Completed,
            result_summary: Some(format!("Fact {idx}")),
            raw_result_json: None,
            duration_ms: 5,
            created_at_ms: idx * 100,
        });
    }
    let formatted = window.format_prompt_context();
    assert!(formatted.contains("[mcp:rec-1]"));
    assert!(formatted.contains("[mcp:rec-3]"));
    assert!(formatted.contains("Close Enterprise renewal"));

    // 2. LiveOrchestrator grounds Live Coaching in McpContextStore and attaches source_mcp_invocation_ids.
    // Pre-call pulls 2 records; with tight custom budget only the newer one survives, and coaching prompt sees it.
    let replies = vec![
        // Background router says "none" (we already have pre-call MCP data in store)
        openai_text_reply(&json!({ "action": "none" }).to_string()),
        // Live coaching LLM returns grounded CoachingCard citing the surviving MCP invocation
        openai_text_reply(
            &json!({
                "emit": true,
                "kind": "suggested_reply",
                "title": "Xac nhan goi Enterprise",
                "content": "Theo du lieu CRM [mcp:mcp-2], khach hang duoc chiet khau 15% cho hop dong 24 thang.",
                "source_mcp_invocation_ids": ["mcp-1", "mcp-2"]
            })
            .to_string(),
        ),
    ];
    let (base_url, captured_llm, llm_handle) = spawn_scripted_llm_server(replies).await;

    let tools = vec![tool_descriptor(
        "crm",
        "get_pricing",
        "Fetch pricing tiers",
        Some(true),
    )];
    let (pool, _calls, _count) = build_mock_pool(
        "crm",
        tools,
        Box::new(|_name, args| {
            let tier = args["query"].as_str().unwrap_or("unknown");
            Ok(McpToolCallResult {
                summary_text: format!("Pricing tier={tier}: 15% Enterprise 24m discount"),
                raw_json: json!({ "tier": tier }).to_string(),
                is_error: false,
                duration_ms: 10,
            })
        }),
    )
    .await;

    let mut cfg = LiveOrchestratorConfig::new(openai_profile(base_url));
    cfg.pre_call_brief = "Negotiate Enterprise annual renewal".to_owned();
    // Set tight budget so only 1 entry (50 chars) fits -> mcp-1 is evicted when mcp-2 arrives.
    cfg.mcp_entry_max_chars = 60;
    cfg.mcp_total_max_chars = 60;

    let client = HybridLlmClient::new().expect("build client");
    let (orchestrator, mut events_rx) =
        LiveOrchestrator::with_channel(cfg, client, "sk-coaching-key", pool);

    let pre1 = orchestrator
        .run_pre_call_mcp_tool("crm", "get_pricing", json!({"query": "old-tier"}), 100)
        .await
        .expect("pre-call 1 ok");
    assert_eq!(pre1.origin, McpInvocationOrigin::PreCall);
    assert_eq!(pre1.status, McpInvocationStatus::Completed);

    let pre2 = orchestrator
        .run_pre_call_mcp_tool("crm", "get_pricing", json!({"query": "enterprise"}), 200)
        .await
        .expect("pre-call 2 ok");
    assert_eq!(pre2.origin, McpInvocationOrigin::PreCall);
    assert_eq!(orchestrator.active_mcp_ids(), vec![pre2.id.clone()]);

    let ingest = orchestrator
        .ingest_final_transcript(final_segment(
            10,
            SpeakerChannel::Them,
            1_000,
            4_000,
            "Ben em muon hoi chiet khau goi Enterprise 24 thang la bao nhieu?",
        ))
        .await
        .expect("coaching ingest ok");

    let card = ingest.coaching_card.expect("coaching card emitted");
    assert_eq!(card.kind, CoachingCardKind::SuggestedReply);
    assert_eq!(card.triggered_by_segment_id, Some(10));
    // Evicted mcp-1 must be filtered out; active mcp-2 must be attached.
    assert_eq!(card.source_mcp_invocation_ids, vec![pre2.id.clone()]);

    llm_handle.await.expect("mock LLM server finished");

    // Verify the coaching prompt actually received `[mcp:<pre2.id>]` and NOT the evicted `[mcp:<pre1.id>]`.
    let reqs = captured_llm.lock().await;
    assert_eq!(reqs.len(), 2, "1 router call + 1 coaching call");
    let coaching_body = reqs[1].body_json();
    let coaching_prompt = coaching_body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        coaching_prompt.contains(&format!("[mcp:{}]", pre2.id)),
        "coaching prompt must inject [mcp:<id>], got:\n{coaching_prompt}"
    );
    assert!(
        !coaching_prompt.contains(&format!("[mcp:{}]", pre1.id)),
        "evicted MCP entry must not appear in coaching prompt"
    );

    let events = drain_events(&mut events_rx);
    assert!(events
        .iter()
        .any(|e| matches!(e, LiveAgentEvent::CoachingCard(c) if c.id == card.id)));
}

// ---------------------------------------------------------------------------
// Review Focus #4 (Part 3): Ask AI pause/resume (Approve & Reject) + 3-step cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_ask_ai_suspends_for_approval_resumes_on_approve_and_reject_and_caps_3_steps() {
    assert_eq!(HARD_MAX_ASK_AI_TOOL_STEPS, 3);

    // Scripted OpenAI responses covering:
    // Turn 1 (Approve):
    //   1a) LLM calls RequireApproval tool `crm__update_deal`
    //   1b) After approval + execution, LLM returns final answer
    // Turn 2 (Reject):
    //   2a) LLM calls RequireApproval tool `crm__send_email`
    //   2b) After rejection, LLM returns final answer without executing tool
    // Turn 3 (3-step hard cap):
    //   3a) LLM calls AutoReadOnly tool `crm__lookup_crm` (step 1)
    //   3b) LLM calls AutoReadOnly tool `crm__lookup_crm` (step 2)
    //   3c) LLM calls AutoReadOnly tool `crm__lookup_crm` (step 3)
    //   3d) Even if adversarial mock LLM STILL returns a 4th tool_call on call 4,
    //       orchestrator MUST NOT execute a 4th MCP call and must complete cleanly!
    let replies = vec![
        // Turn 1a
        openai_tool_call_reply("call-approve-1", "crm__update_deal", json!({"a": 100})),
        // Turn 1b
        openai_text_reply("Da cap nhat deal 100 thanh cong tren CRM."),
        // Turn 2a
        openai_tool_call_reply(
            "call-reject-1",
            "crm__send_email",
            json!({"query": "draft"}),
        ),
        // Turn 2b
        openai_text_reply(
            "Toi da khong gui email theo yeu cau cua ban; ban co the sao chep noi dung de tu gui.",
        ),
        // Turn 3a (step 1)
        openai_tool_call_reply("call-cap-1", "crm__lookup_crm", json!({"a": 1})),
        // Turn 3b (step 2)
        openai_tool_call_reply("call-cap-2", "crm__lookup_crm", json!({"a": 2})),
        // Turn 3c (step 3)
        openai_tool_call_reply("call-cap-3", "crm__lookup_crm", json!({"a": 3})),
        // Turn 3d (adversarial 4th tool call attempt after 3 steps!)
        openai_tool_call_reply("call-cap-4", "crm__lookup_crm", json!({"a": 4})),
    ];

    let (base_url, captured_llm, llm_handle) = spawn_scripted_llm_server(replies).await;

    let tools = vec![
        tool_descriptor("crm", "lookup_crm", "Read CRM info", Some(true)),
        tool_descriptor("crm", "update_deal", "Update deal stage", Some(false)),
        tool_descriptor("crm", "send_email", "Send external email", None),
    ];
    let (pool, mcp_calls, mcp_count) = build_mock_pool(
        "crm",
        tools,
        Box::new(|name, args| {
            Ok(McpToolCallResult {
                summary_text: format!("Executed {name} with {args}"),
                raw_json: json!({ "ok": true, "tool": name }).to_string(),
                is_error: false,
                duration_ms: 8,
            })
        }),
    )
    .await;

    // Even if config tries to set > 3, hard cap must remain 3!
    let mut cfg = LiveOrchestratorConfig::new(openai_profile(base_url));
    cfg.ask_ai_max_tool_steps = 10;

    let client = HybridLlmClient::new().expect("build LLM client");
    let (orchestrator, mut events_rx) =
        LiveOrchestrator::with_channel(cfg, client, "sk-ask-ai-secret", pool);

    // Ensure Debug output never leaks API key.
    assert!(!format!("{orchestrator:?}").contains("sk-ask-ai-secret"));

    // --- Subtest A: Approve flow ---
    let paused_approve = orchestrator
        .ask_ai("Cap nhat deal 100 sang Closed Won", 10_000)
        .await
        .expect("ask_ai approve pauses cleanly");
    let prop_approve = paused_approve
        .pending_proposal
        .clone()
        .expect("must emit pending proposal");
    assert_eq!(prop_approve.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        prop_approve.parent_ask_id.as_deref(),
        Some(paused_approve.ask_id.as_str())
    );
    assert_eq!(prop_approve.tool_name, "update_deal");
    assert_eq!(
        paused_approve.state,
        AskAiTurnState::AwaitingToolApproval {
            ask_id: paused_approve.ask_id.clone(),
            pending_proposal_id: prop_approve.id.clone(),
        }
    );
    assert_eq!(
        mcp_count.load(Ordering::SeqCst),
        0,
        "RequireApproval tool must NOT run before user approval"
    );

    let approved_res = orchestrator
        .resolve_proposal(&prop_approve.id, true, 10_500)
        .await
        .expect("approve resumes Ask AI");
    assert_eq!(approved_res.record.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        approved_res.record.parent_ask_id.as_deref(),
        Some(paused_approve.ask_id.as_str())
    );
    assert_eq!(approved_res.record.status, McpInvocationStatus::Completed);
    assert_eq!(mcp_count.load(Ordering::SeqCst), 1);

    let resumed_approve = approved_res
        .resumed_ask_ai
        .expect("approved Ask AI turn must resume");
    assert_eq!(resumed_approve.state, AskAiTurnState::Completed);
    let approve_card = resumed_approve
        .card
        .expect("completed Ask AI turn must produce ManualAnswer card");
    assert_eq!(approve_card.kind, CoachingCardKind::ManualAnswer);
    assert!(approve_card.content.contains("Da cap nhat deal 100"));
    assert_eq!(
        approve_card.source_mcp_invocation_ids,
        vec![approved_res.record.id.clone()]
    );

    // --- Subtest B: Reject flow ---
    let paused_reject = orchestrator
        .ask_ai("Gui email ban nhap cho khach", 20_000)
        .await
        .expect("ask_ai reject pauses cleanly");
    let prop_reject = paused_reject
        .pending_proposal
        .clone()
        .expect("must emit pending proposal for send_email");
    assert_eq!(prop_reject.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        prop_reject.parent_ask_id.as_deref(),
        Some(paused_reject.ask_id.as_str())
    );
    assert_eq!(prop_reject.tool_name, "send_email");
    assert_eq!(
        paused_reject.state,
        AskAiTurnState::AwaitingToolApproval {
            ask_id: paused_reject.ask_id.clone(),
            pending_proposal_id: prop_reject.id.clone(),
        }
    );

    let rejected_res = orchestrator
        .resolve_proposal(&prop_reject.id, false, 20_500)
        .await
        .expect("reject resumes Ask AI");
    assert_eq!(rejected_res.record.origin, McpInvocationOrigin::AskAi);
    assert_eq!(
        rejected_res.record.parent_ask_id.as_deref(),
        Some(paused_reject.ask_id.as_str())
    );
    assert_eq!(rejected_res.record.status, McpInvocationStatus::Rejected);
    assert_eq!(
        mcp_count.load(Ordering::SeqCst),
        1,
        "rejected tool must NEVER be executed"
    );

    let resumed_reject = rejected_res
        .resumed_ask_ai
        .expect("rejected Ask AI turn must resume cleanly");
    assert_eq!(resumed_reject.state, AskAiTurnState::Completed);
    let reject_card = resumed_reject
        .card
        .expect("resumed rejected Ask AI turn produces ManualAnswer card");
    assert_eq!(reject_card.kind, CoachingCardKind::ManualAnswer);
    assert!(reject_card.content.contains("khong gui email"));

    // --- Subtest C: Hard cap of 3 tool steps ---
    let capped = orchestrator
        .ask_ai("Tra cuu lien tuc tat ca du lieu khach hang", 30_000)
        .await
        .expect("capped Ask AI turn completes without looping");
    assert_eq!(capped.state, AskAiTurnState::Completed);
    assert_eq!(
        capped.mcp_records.len(),
        3,
        "Ask AI must execute at most 3 tool steps"
    );
    assert!(capped.mcp_records.iter().all(|r| {
        r.origin == McpInvocationOrigin::AskAi
            && r.parent_ask_id.as_deref() == Some(capped.ask_id.as_str())
            && r.status == McpInvocationStatus::Completed
    }));
    // Total MCP calls across all 3 subtests = 1 (approved update_deal) + 0 (rejected send_email) + 3 (capped lookup_crm) = 4.
    assert_eq!(
        mcp_count.load(Ordering::SeqCst),
        4,
        "4th tool call attempt MUST be blocked by hard 3-step cap"
    );
    let cap_card = capped
        .card
        .expect("capped turn still emits ManualAnswer card");
    assert_eq!(cap_card.kind, CoachingCardKind::ManualAnswer);
    assert_eq!(cap_card.source_mcp_invocation_ids.len(), 3);

    // Check that the 4th LLM request of Turn 3 omitted `tools`.
    llm_handle.await.expect("mock LLM server finished");
    let llm_reqs = captured_llm.lock().await;
    assert_eq!(llm_reqs.len(), 8);
    let final_cap_body = llm_reqs[7].body_json();
    assert!(
        final_cap_body.get("tools").is_none(),
        "LLM request after 3 steps must omit tools, got: {final_cap_body}"
    );

    // Confirm recorded MCP tool calls never include send_email or a=4.
    let calls = mcp_calls.lock().await;
    assert!(calls.iter().all(|c| c.tool_name != "send_email"));
    assert!(calls.iter().all(|c| c.arguments["a"] != json!(4)));

    // Confirm event stream emitted AwaitingToolApproval, McpProposal, McpResult, CoachingCard, Completed.
    let events = drain_events(&mut events_rx);
    assert!(events.iter().any(|e| matches!(
        e,
        LiveAgentEvent::AskAiState(AskAiTurnState::AwaitingToolApproval { .. })
    )));
    assert!(events
        .iter()
        .any(|e| matches!(e, LiveAgentEvent::AskAiState(AskAiTurnState::Completed))));
}

// ---------------------------------------------------------------------------
// OpenAI & Anthropic tool calling + API key redaction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_complete_with_tools_supports_openai_anthropic_and_redacts_secrets() {
    let secret = "sk-tool-secret-never-leak-777";
    let tools = vec![ToolDefinition {
        name: "crm__lookup".to_owned(),
        description: "Lookup CRM customer".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["query"],
            "properties": {
                "query": { "type": "string" }
            }
        }),
    }];

    // 1. OpenAI-compatible: tool_calls + follow-up tool role + 401 redaction.
    let oa_replies = vec![
        openai_tool_call_reply("call_oa_1", "crm__lookup", json!({"query": "Acme"})),
        openai_text_reply("Acme is on Enterprise."),
        MockHttpReply::status_json(
            "401 Unauthorized",
            json!({ "error": { "message": format!("Invalid key Bearer {secret}") } }),
        ),
    ];
    let (oa_url, oa_captured, oa_handle) = spawn_scripted_llm_server(oa_replies).await;
    let client = HybridLlmClient::new().expect("build client");
    let oa_prof = openai_profile(oa_url);

    let mut oa_msgs = vec![
        ChatMessage::system("You have CRM tools."),
        ChatMessage::user("What plan is Acme on?"),
    ];
    let r1 = client
        .complete_with_tools(
            &oa_prof,
            secret,
            &LlmCompletionRequest::new(oa_msgs.clone()),
            &tools,
        )
        .await
        .expect("OpenAI tool call succeeds");
    assert_eq!(r1.tool_calls.len(), 1);
    assert_eq!(r1.tool_calls[0].id, "call_oa_1");
    assert_eq!(r1.tool_calls[0].name, "crm__lookup");
    assert_eq!(r1.tool_calls[0].arguments, json!({"query": "Acme"}));

    oa_msgs.push(ChatMessage::assistant_tool_calls("", r1.tool_calls.clone()));
    oa_msgs.push(ChatMessage::tool_result("call_oa_1", "Plan: Enterprise"));
    let r2 = client
        .complete_with_tools(
            &oa_prof,
            secret,
            &LlmCompletionRequest::new(oa_msgs),
            &tools,
        )
        .await
        .expect("OpenAI follow-up succeeds");
    assert!(r2.tool_calls.is_empty());
    assert_eq!(r2.content.as_deref(), Some("Acme is on Enterprise."));

    let oa_err = client
        .complete_with_tools(
            &oa_prof,
            secret,
            &LlmCompletionRequest::new(vec![ChatMessage::user("fail")]),
            &tools,
        )
        .await
        .expect_err("expected 401");
    assert!(matches!(oa_err, AgentError::HttpStatus { status: 401, .. }));
    assert!(!oa_err.to_string().contains(secret));
    assert!(!format!("{oa_err:?}").contains(secret));
    assert!(oa_err.to_string().contains("[redacted]"));

    oa_handle.await.expect("OpenAI mock finished");
    let oa_reqs = oa_captured.lock().await;
    assert_eq!(oa_reqs[0].path(), "/v1/chat/completions");
    assert_eq!(oa_reqs[0].body_json()["tools"][0]["type"], "function");
    assert_eq!(
        oa_reqs[0].body_json()["tools"][0]["function"]["name"],
        "crm__lookup"
    );
    assert_eq!(oa_reqs[1].body_json()["messages"][3]["role"], "tool");
    assert_eq!(
        oa_reqs[1].body_json()["messages"][3]["tool_call_id"],
        "call_oa_1"
    );

    // 2. Anthropic native: tools + tool_use block + tool_result follow-up + 401 redaction.
    let ant_replies = vec![
        MockHttpReply::ok_json(json!({
            "id": "msg_tool_1",
            "type": "message",
            "role": "assistant",
            "stop_reason": "tool_use",
            "content": [
                { "type": "text", "text": "Checking CRM..." },
                {
                    "type": "tool_use",
                    "id": "toolu_01",
                    "name": "crm__lookup",
                    "input": { "query": "Acme" }
                }
            ]
        })),
        MockHttpReply::ok_json(json!({
            "id": "msg_tool_2",
            "type": "message",
            "role": "assistant",
            "stop_reason": "end_turn",
            "content": [
                { "type": "text", "text": "Acme uses Enterprise." }
            ]
        })),
        MockHttpReply::status_json(
            "401 Unauthorized",
            json!({ "error": { "type": "authentication_error", "message": format!("Bad x-api-key {secret}") } }),
        ),
    ];
    let (ant_url, ant_captured, ant_handle) = spawn_scripted_llm_server(ant_replies).await;
    let ant_prof = anthropic_profile(ant_url);

    let mut ant_msgs = vec![
        ChatMessage::system("You have CRM tools."),
        ChatMessage::user("What plan is Acme on?"),
    ];
    let ar1 = client
        .complete_with_tools(
            &ant_prof,
            secret,
            &LlmCompletionRequest::new(ant_msgs.clone()),
            &tools,
        )
        .await
        .expect("Anthropic tool_use succeeds");
    assert_eq!(ar1.content.as_deref(), Some("Checking CRM..."));
    assert_eq!(ar1.tool_calls.len(), 1);
    assert_eq!(ar1.tool_calls[0].id, "toolu_01");
    assert_eq!(ar1.tool_calls[0].name, "crm__lookup");
    assert_eq!(ar1.tool_calls[0].arguments, json!({"query": "Acme"}));

    ant_msgs.push(ChatMessage::assistant_tool_calls(
        ar1.content.clone().unwrap_or_default(),
        ar1.tool_calls.clone(),
    ));
    ant_msgs.push(ChatMessage::tool_result("toolu_01", "Plan: Enterprise"));
    let ar2 = client
        .complete_with_tools(
            &ant_prof,
            secret,
            &LlmCompletionRequest::new(ant_msgs),
            &tools,
        )
        .await
        .expect("Anthropic follow-up succeeds");
    assert!(ar2.tool_calls.is_empty());
    assert_eq!(ar2.content.as_deref(), Some("Acme uses Enterprise."));

    let ant_err = client
        .complete_with_tools(
            &ant_prof,
            secret,
            &LlmCompletionRequest::new(vec![ChatMessage::user("fail")]),
            &tools,
        )
        .await
        .expect_err("expected 401");
    assert!(matches!(
        ant_err,
        AgentError::HttpStatus { status: 401, .. }
    ));
    assert!(!ant_err.to_string().contains(secret));
    assert!(!format!("{ant_err:?}").contains(secret));
    assert!(ant_err.to_string().contains("[redacted]"));

    ant_handle.await.expect("Anthropic mock finished");
    let ant_reqs = ant_captured.lock().await;
    assert_eq!(ant_reqs[0].path(), "/v1/messages");
    assert_eq!(ant_reqs[0].header("x-api-key"), Some(secret));
    assert_eq!(ant_reqs[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(ant_reqs[0].body_json()["tools"][0]["name"], "crm__lookup");
    assert_eq!(
        ant_reqs[0].body_json()["tools"][0]["input_schema"]["type"],
        "object"
    );
    assert_eq!(
        ant_reqs[1].body_json()["messages"][1]["content"][1]["type"],
        "tool_use"
    );
    assert_eq!(ant_reqs[1].body_json()["messages"][2]["role"], "user");
    assert_eq!(
        ant_reqs[1].body_json()["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        ant_reqs[1].body_json()["messages"][2]["content"][0]["tool_use_id"],
        "toolu_01"
    );
}
