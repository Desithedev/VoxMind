//! Integration tests for `mcp-host`: default-deny tool policy, config validation,
//! timeout / restart cap / secret redaction in the pool, and the real `rmcp`
//! adapter driving a child-process MCP server offline.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::McpInvocationStatus;
use mcp_host::{
    redact_secret, resolve_tool_policy, McpConfigFile, McpError, McpPoolConfig, McpServerConfig,
    McpServerPool, McpServerState, McpTransportClient, McpTransportConfig, RmcpClientAdapter,
    ToolPolicy, DEFAULT_CALL_TIMEOUT, DEFAULT_MAX_RESTARTS,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const MOCK_SERVER: &str = env!("CARGO_BIN_EXE_mcp-host-mock-server");

fn mock_server_config(id: &str) -> McpServerConfig {
    McpServerConfig {
        id: id.to_owned(),
        name: "Mock stdio server".to_owned(),
        enabled: true,
        default_tool_policy: None,
        tool_policies: BTreeMap::new(),
        transport: McpTransportConfig::Stdio {
            command: MOCK_SERVER.to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    }
}

fn http_config(id: &str, url: &str, auth_secret_ref: Option<&str>) -> McpServerConfig {
    McpServerConfig {
        id: id.to_owned(),
        name: "Remote server".to_owned(),
        enabled: true,
        default_tool_policy: None,
        tool_policies: BTreeMap::new(),
        transport: McpTransportConfig::StreamableHttp {
            url: url.to_owned(),
            auth_secret_ref: auth_secret_ref.map(str::to_owned),
        },
    }
}

/// Spawns a local HTTP server that rejects every request with `401` and echoes
/// the received `Authorization` header (and the raw token) back in both the
/// `WWW-Authenticate` header and the body, so any unredacted error leaks it.
async fn spawn_unauthorized_http_server() -> std::io::Result<(String, Arc<Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_task = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let captured = Arc::clone(&captured_task);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let auth = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_owned())
                    })
                    .unwrap_or_default();
                captured.lock().await.push(auth.clone());
                let raw_token = auth.strip_prefix("Bearer ").unwrap_or(&auth).to_owned();
                let body = format!("rejected credentials {auth} raw={raw_token}");
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"mock\", error=\"invalid_token\", error_description=\"rejected {auth} raw={raw_token}\"\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    Ok((format!("http://{addr}/mcp"), captured))
}

#[test]
fn test_tool_policy_defaults_unknown_and_mutating_tools_to_require_approval() {
    use ToolPolicy::{AutoReadOnly, Disabled, RequireApproval};

    // Without any user override only an explicit read-only hint may auto-run.
    assert_eq!(resolve_tool_policy(None, None, None), RequireApproval);
    assert_eq!(
        resolve_tool_policy(Some(false), None, None),
        RequireApproval
    );
    assert_eq!(resolve_tool_policy(Some(true), None, None), AutoReadOnly);

    // A server-level default set by the user beats the server-provided hint.
    assert_eq!(
        resolve_tool_policy(Some(true), Some(RequireApproval), None),
        RequireApproval
    );
    assert_eq!(
        resolve_tool_policy(Some(false), Some(Disabled), None),
        Disabled
    );
    assert_eq!(
        resolve_tool_policy(None, Some(AutoReadOnly), None),
        AutoReadOnly
    );

    // A per-tool user override beats everything else.
    assert_eq!(
        resolve_tool_policy(Some(false), Some(Disabled), Some(AutoReadOnly)),
        AutoReadOnly
    );
    assert_eq!(
        resolve_tool_policy(Some(true), Some(AutoReadOnly), Some(Disabled)),
        Disabled
    );
    assert_eq!(
        resolve_tool_policy(Some(true), None, Some(RequireApproval)),
        RequireApproval
    );

    // The safe default of the type itself is approval.
    assert_eq!(ToolPolicy::default(), RequireApproval);

    // Server config helper applies the same precedence.
    let mut config = mock_server_config("crm");
    config
        .tool_policies
        .insert("search_contacts".to_owned(), AutoReadOnly);
    assert_eq!(
        config.effective_tool_policy("search_contacts", None),
        AutoReadOnly
    );
    assert_eq!(
        config.effective_tool_policy("send_email", None),
        RequireApproval
    );
    assert_eq!(
        config.effective_tool_policy("send_email", Some(false)),
        RequireApproval
    );
    assert_eq!(
        config.effective_tool_policy("get_deal", Some(true)),
        AutoReadOnly
    );

    // Policies map onto the shared invocation lifecycle.
    assert_eq!(
        AutoReadOnly.initial_invocation_status(),
        Some(McpInvocationStatus::AutoRunning)
    );
    assert_eq!(
        RequireApproval.initial_invocation_status(),
        Some(McpInvocationStatus::Proposed)
    );
    assert_eq!(Disabled.initial_invocation_status(), None);
}

#[tokio::test]
async fn test_pool_lists_tools_with_effective_policy_and_blocks_disabled_tools() {
    let pool = McpServerPool::new(McpPoolConfig::default());
    let mut config = mock_server_config("mock");
    config
        .tool_policies
        .insert("fail".to_owned(), ToolPolicy::Disabled);

    let tools = pool.connect_server(config, None).await.unwrap();
    let find = |name: &str| {
        tools
            .iter()
            .find(|t| t.tool_name == name)
            .unwrap_or_else(|| panic!("tool {name} missing"))
            .clone()
    };
    let echo = find("echo");
    assert_eq!(echo.server_id, "mock");
    assert_eq!(echo.read_only_hint, Some(true));
    assert_eq!(echo.effective_policy, ToolPolicy::AutoReadOnly);
    assert_eq!(echo.description.as_deref(), Some("Echo text back"));
    let schema: Value = serde_json::from_str(&echo.input_schema_json).unwrap();
    assert_eq!(schema["type"], "object");

    let delete = find("delete_record");
    assert_eq!(delete.read_only_hint, Some(false));
    assert_eq!(delete.effective_policy, ToolPolicy::RequireApproval);

    let mystery = find("mystery");
    assert_eq!(mystery.read_only_hint, None);
    assert_eq!(mystery.effective_policy, ToolPolicy::RequireApproval);

    assert_eq!(find("fail").effective_policy, ToolPolicy::Disabled);

    let cached = pool.list_tools(Some("mock")).await.unwrap();
    assert_eq!(cached.len(), tools.len());
    let status = pool.server_status("mock").await.unwrap();
    assert_eq!(status.state, McpServerState::Connected);
    assert_eq!(status.tool_count, tools.len());

    let err = pool.call_tool("mock", "fail", json!({})).await.unwrap_err();
    assert!(matches!(err, McpError::ToolDisabled { .. }), "{err:?}");
    let err = pool
        .call_tool("mock", "does_not_exist", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::ToolNotFound { .. }), "{err:?}");
    let err = pool
        .call_tool("unknown-server", "echo", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::ConnectionFailed { .. }), "{err:?}");

    // Removing the override makes the tool callable again without reconnecting.
    pool.set_tool_policies("mock", None, BTreeMap::new())
        .await
        .unwrap();
    let result = pool.call_tool("mock", "fail", json!({})).await.unwrap();
    assert!(result.is_error);
    assert_eq!(result.summary_text, "tool failed");
    assert_eq!(
        result.final_invocation_status(),
        McpInvocationStatus::Failed
    );

    // Server-wide default override applies to tools without a per-tool entry.
    pool.set_tool_policies("mock", Some(ToolPolicy::Disabled), BTreeMap::new())
        .await
        .unwrap();
    let tools = pool.list_tools(Some("mock")).await.unwrap();
    assert!(tools
        .iter()
        .all(|t| t.effective_policy == ToolPolicy::Disabled));

    // A disabled server config is never spawned.
    let mut disabled = mock_server_config("off");
    disabled.enabled = false;
    let err = pool.connect_server(disabled, None).await.unwrap_err();
    assert!(matches!(err, McpError::InvalidConfig(_)), "{err:?}");

    pool.disconnect_server("mock").await.unwrap();
    assert!(pool.server_status("mock").await.is_none());
}

#[tokio::test]
async fn test_mcp_pool_enforces_timeout_restart_cap_and_secret_redaction() {
    // Defaults required by the design: 10s call timeout, 3 restarts.
    assert_eq!(DEFAULT_CALL_TIMEOUT, Duration::from_secs(10));
    assert_eq!(DEFAULT_MAX_RESTARTS, 3);
    let defaults = McpPoolConfig::default();
    assert_eq!(defaults.call_timeout, Duration::from_secs(10));
    assert_eq!(defaults.max_restarts, 3);

    // --- Timeout -----------------------------------------------------------
    let pool = McpServerPool::new(McpPoolConfig {
        call_timeout: Duration::from_millis(300),
        ..McpPoolConfig::default()
    });
    pool.connect_server(mock_server_config("mock"), None)
        .await
        .unwrap();
    let started = Instant::now();
    let err = pool
        .call_tool("mock", "slow", json!({ "ms": 5000 }))
        .await
        .unwrap_err();
    assert!(
        matches!(err, McpError::Timeout { ref server_id, timeout_ms: 300 } if server_id == "mock"),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    // A slow call is not a crash: the same process keeps serving.
    let ok = pool
        .call_tool("mock", "echo", json!({ "text": "still alive" }))
        .await
        .unwrap();
    assert_eq!(ok.summary_text, "echo: still alive");
    assert_eq!(ok.final_invocation_status(), McpInvocationStatus::Completed);
    assert_eq!(pool.server_status("mock").await.unwrap().restart_count, 0);

    // --- Restart cap ---------------------------------------------------------
    for attempt in 1..=3_u32 {
        let err = pool
            .call_tool("mock", "crash", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, McpError::ConnectionFailed { .. }), "{err:?}");
        assert_eq!(
            pool.server_status("mock").await.unwrap().state,
            McpServerState::Crashed
        );
        let ok = pool
            .call_tool(
                "mock",
                "echo",
                json!({ "text": format!("restart {attempt}") }),
            )
            .await
            .unwrap();
        assert_eq!(ok.summary_text, format!("echo: restart {attempt}"));
        let status = pool.server_status("mock").await.unwrap();
        assert_eq!(status.restart_count, attempt);
        assert_eq!(status.state, McpServerState::Connected);
    }
    let err = pool
        .call_tool("mock", "crash", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::ConnectionFailed { .. }), "{err:?}");
    for _ in 0..2 {
        let err = pool
            .call_tool("mock", "echo", json!({ "text": "x" }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, McpError::RestartLimitExceeded { ref server_id, max_restarts: 3 } if server_id == "mock"),
            "{err:?}"
        );
    }
    assert_eq!(
        pool.server_status("mock").await.unwrap().state,
        McpServerState::Failed
    );
    let err = pool.healthcheck("mock").await.unwrap_err();
    assert!(
        matches!(err, McpError::RestartLimitExceeded { .. }),
        "{err:?}"
    );

    // An explicit reconnect by the user resets the restart budget.
    pool.connect_server(mock_server_config("mock"), None)
        .await
        .unwrap();
    let status = pool.healthcheck("mock").await.unwrap();
    assert_eq!(status.restart_count, 0);
    assert_eq!(status.state, McpServerState::Connected);
    pool.disconnect_server("mock").await.unwrap();

    // --- Secret redaction over Streamable HTTP --------------------------------
    let secret = "sk-live-TOPSECRET-1234567890";
    let (url, captured) = spawn_unauthorized_http_server().await.unwrap();
    let remote = http_config("remote", &url, Some("mcp/remote-crm"));

    let err = pool.connect_server(remote.clone(), None).await.unwrap_err();
    assert!(
        matches!(err, McpError::SecretMissing { ref server_id } if server_id == "remote"),
        "{err:?}"
    );

    let err = pool
        .connect_server(remote, Some(secret.to_owned()))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::ConnectionFailed { .. }), "{err:?}");
    let display = err.to_string();
    let debug = format!("{err:?}");
    assert!(!display.contains(secret), "display leaked: {display}");
    assert!(!debug.contains(secret), "debug leaked: {debug}");

    // The token really was sent as a Bearer header.
    let seen = captured.lock().await.clone();
    assert!(
        seen.iter().any(|h| h == &format!("Bearer {secret}")),
        "authorization headers seen: {}",
        seen.len()
    );

    let status = pool.server_status("remote").await.unwrap();
    assert_eq!(status.state, McpServerState::Failed);
    let last_error = status.last_error.clone().unwrap_or_default();
    assert!(!last_error.is_empty());
    assert!(!last_error.contains(secret));
    assert!(!format!("{status:?}").contains(secret));

    // Helpers and directly constructed errors are redacted as well.
    assert_eq!(
        redact_secret("Authorization: Bearer abc.def-ghi", None),
        "Authorization: Bearer [REDACTED]"
    );
    let redacted = redact_secret(&format!("token={secret}&x=1"), Some(secret));
    assert!(!redacted.contains(secret));
    assert!(redacted.contains("[REDACTED]"));
    let manual = McpError::Protocol {
        server_id: "x".to_owned(),
        message: format!("upstream said: authorization: bearer {secret}"),
    };
    assert!(!manual.to_string().contains(secret));
    assert!(!format!("{manual:?}").contains(secret));
}

#[test]
fn test_config_rejects_empty_command() {
    for command in ["", "   "] {
        let mut config = mock_server_config("blank");
        config.transport = McpTransportConfig::Stdio {
            command: command.to_owned(),
            args: vec!["--x".to_owned()],
            env: BTreeMap::new(),
        };
        let err = config.validate().unwrap_err();
        assert!(matches!(err, McpError::InvalidConfig(_)), "{err:?}");
        let file = McpConfigFile {
            servers: vec![config],
            ..McpConfigFile::default()
        };
        assert!(matches!(file.validate(), Err(McpError::InvalidConfig(_))));
    }
    let json = r#"{"servers":[{"id":"a","name":"A","transport":{"type":"stdio","command":""}}]}"#;
    assert!(matches!(
        McpConfigFile::from_json_str(json),
        Err(McpError::InvalidConfig(_))
    ));
    let mut empty_id = mock_server_config("");
    empty_id.name = "No id".to_owned();
    assert!(matches!(
        empty_id.validate(),
        Err(McpError::InvalidConfig(_))
    ));
}

#[test]
fn test_config_rejects_non_http_url() {
    for url in [
        "ftp://example.com/mcp",
        "file:///C:/Windows/System32",
        "ws://example.com/mcp",
        "not a url",
        "",
        "javascript:alert(1)",
    ] {
        let err = http_config("remote", url, None).validate().unwrap_err();
        assert!(matches!(err, McpError::InvalidUrl(_)), "{url}: {err:?}");
    }
    for url in [
        "http://localhost:8080/mcp",
        "https://mcp.example.com/v1/mcp",
    ] {
        http_config("remote", url, None).validate().unwrap();
    }
}

#[test]
fn test_config_rejects_url_with_password_userinfo() {
    let err = http_config(
        "remote",
        "https://alice:hunter2pass@mcp.example.com/mcp",
        None,
    )
    .validate()
    .unwrap_err();
    assert!(matches!(err, McpError::InvalidUrl(_)), "{err:?}");
    assert!(!err.to_string().contains("hunter2pass"));
    assert!(!format!("{err:?}").contains("hunter2pass"));

    let err = http_config("remote", "https://:sk-abc999@mcp.example.com/mcp", None)
        .validate()
        .unwrap_err();
    assert!(matches!(err, McpError::InvalidUrl(_)), "{err:?}");
    assert!(!err.to_string().contains("sk-abc999"));

    let json = r#"{"servers":[{"id":"r","name":"R","transport":{"type":"streamable_http","url":"https://u:p4ssw0rd@x.example.com/mcp"}}]}"#;
    let err = McpConfigFile::from_json_str(json).unwrap_err();
    assert!(matches!(err, McpError::InvalidUrl(_)), "{err:?}");
    assert!(!err.to_string().contains("p4ssw0rd"));
}

#[test]
fn test_config_save_never_contains_raw_tokens_only_auth_secret_ref() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config").join("mcp_servers.json");

    // Missing file loads as an empty config.
    let empty = McpConfigFile::load(&path).unwrap();
    assert!(empty.servers.is_empty());

    let mut stdio = mock_server_config("local");
    stdio.default_tool_policy = Some(ToolPolicy::RequireApproval);
    stdio
        .tool_policies
        .insert("echo".to_owned(), ToolPolicy::AutoReadOnly);
    let file = McpConfigFile {
        servers: vec![
            stdio,
            http_config("crm", "https://crm.example.com/mcp", Some("mcp/crm")),
        ],
        ..McpConfigFile::default()
    };
    file.save(&path).unwrap();

    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\"auth_secret_ref\""));
    assert!(saved.contains("mcp/crm"));
    for forbidden in ["token", "Bearer", "password", "authorization"] {
        assert!(
            !saved
                .to_ascii_lowercase()
                .contains(&forbidden.to_ascii_lowercase()),
            "saved config contains {forbidden}: {saved}"
        );
    }

    let loaded = McpConfigFile::load(&path).unwrap();
    assert_eq!(loaded, file);
    assert_eq!(
        loaded
            .server("crm")
            .and_then(McpServerConfig::auth_secret_ref),
        Some("mcp/crm")
    );

    // A file that tries to smuggle a raw token is rejected, without echoing it.
    let smuggled = r#"{"servers":[{"id":"crm","name":"CRM","transport":{"type":"streamable_http","url":"https://crm.example.com/mcp","bearer_token":"sk-raw-LEAK-777"}}]}"#;
    let err = McpConfigFile::from_json_str(smuggled).unwrap_err();
    assert!(matches!(err, McpError::InvalidConfig(_)), "{err:?}");
    assert!(!err.to_string().contains("sk-raw-LEAK-777"));

    // Empty secret refs and duplicate ids are invalid.
    let bad_ref = http_config("crm", "https://crm.example.com/mcp", Some("  "));
    assert!(matches!(
        bad_ref.validate(),
        Err(McpError::InvalidConfig(_))
    ));
    let dupes = McpConfigFile {
        servers: vec![mock_server_config("same"), mock_server_config("same")],
        ..McpConfigFile::default()
    };
    assert!(matches!(dupes.validate(), Err(McpError::InvalidConfig(_))));
    assert!(matches!(dupes.save(&path), Err(McpError::InvalidConfig(_))));
    // A failed save never clobbers the previous good file.
    assert_eq!(McpConfigFile::load(&path).unwrap(), file);
}

#[tokio::test]
async fn test_rmcp_client_adapter_lists_and_calls_tools_over_real_stdio_child_process() {
    let tricky_arg = "a b & echo pwned | calc \"quoted\"".to_owned();
    let mut env = BTreeMap::new();
    env.insert("MCP_HOST_MOCK_MARKER".to_owned(), "marker-42".to_owned());

    let adapter = RmcpClientAdapter::connect_stdio(
        "mock",
        MOCK_SERVER,
        &[tricky_arg.clone(), "--flag".to_owned()],
        &env,
    )
    .await
    .unwrap();
    let client: &dyn McpTransportClient = &adapter;
    assert!(!client.is_closed());

    let tools = client.list_tools().await.unwrap();
    let by_name = |name: &str| tools.iter().find(|t| t.tool_name == name).cloned();
    let echo = by_name("echo").unwrap();
    assert_eq!(echo.server_id, "mock");
    assert_eq!(echo.read_only_hint, Some(true));
    assert_eq!(echo.effective_policy, ToolPolicy::AutoReadOnly);
    assert_eq!(by_name("mystery").unwrap().read_only_hint, None);
    assert_eq!(
        by_name("mystery").unwrap().effective_policy,
        ToolPolicy::RequireApproval
    );
    assert_eq!(
        by_name("delete_record").unwrap().read_only_hint,
        Some(false)
    );

    let result = client
        .call_tool("echo", json!({ "text": "xin chao" }))
        .await
        .unwrap();
    assert_eq!(result.summary_text, "echo: xin chao");
    assert!(!result.is_error);
    let raw: Value = serde_json::from_str(&result.raw_json).unwrap();
    assert_eq!(raw["content"][0]["text"], "echo: xin chao");

    // Arguments reach the child verbatim: no shell ever interprets them.
    let argv = client.call_tool("argv", json!({})).await.unwrap();
    let argv: Vec<String> = serde_json::from_str(&argv.summary_text).unwrap();
    assert_eq!(argv, vec![tricky_arg, "--flag".to_owned()]);

    let marker = client
        .call_tool("env", json!({ "name": "MCP_HOST_MOCK_MARKER" }))
        .await
        .unwrap();
    assert_eq!(marker.summary_text, "marker-42");

    let failed = client.call_tool("fail", Value::Null).await.unwrap();
    assert!(failed.is_error);

    let err = client.call_tool("nope", json!({})).await.unwrap_err();
    assert!(matches!(err, McpError::Protocol { .. }), "{err:?}");
    let err = client.call_tool("echo", json!([1, 2])).await.unwrap_err();
    assert!(matches!(err, McpError::Protocol { .. }), "{err:?}");

    client.shutdown().await.unwrap();
    assert!(client.is_closed());

    let err = RmcpClientAdapter::connect_stdio(
        "ghost",
        "definitely-not-a-real-mcp-binary-4242",
        &[],
        &BTreeMap::new(),
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(err, McpError::ConnectionFailed { .. }), "{err:?}");
}

#[tokio::test]
async fn test_pool_disconnect_all_reaps_all_connected_servers() {
    let pool = McpServerPool::new(McpPoolConfig::default());
    pool.connect_server(mock_server_config("mock-a"), None)
        .await
        .expect("connect mock-a");
    pool.connect_server(mock_server_config("mock-b"), None)
        .await
        .expect("connect mock-b");
    assert_eq!(pool.server_statuses().await.len(), 2);

    pool.disconnect_all().await;
    assert!(
        pool.server_statuses().await.is_empty(),
        "disconnect_all must drain and shut down all registered servers"
    );
}

#[tokio::test]
async fn test_pool_disconnect_all_shuts_down_servers_concurrently() {
    use async_trait::async_trait;
    use mcp_host::{McpConnector, McpToolCallResult, McpToolDescriptor};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SlowShutdownClient {
        delay: Duration,
        closed: Arc<AtomicBool>,
    }

    #[async_trait]
    impl McpTransportClient for SlowShutdownClient {
        async fn list_tools(&self) -> Result<Vec<McpToolDescriptor>, McpError> {
            Ok(Vec::new())
        }

        async fn call_tool(
            &self,
            _tool_name: &str,
            _arguments: Value,
        ) -> Result<McpToolCallResult, McpError> {
            Ok(McpToolCallResult {
                summary_text: String::new(),
                raw_json: "{}".to_owned(),
                is_error: false,
                duration_ms: 0,
            })
        }

        async fn shutdown(&self) -> Result<(), McpError> {
            tokio::time::sleep(self.delay).await;
            self.closed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
    }

    struct SlowConnector {
        closed_a: Arc<AtomicBool>,
        closed_b: Arc<AtomicBool>,
    }

    #[async_trait]
    impl McpConnector for SlowConnector {
        async fn connect(
            &self,
            config: &McpServerConfig,
            _bearer_token: Option<&str>,
        ) -> Result<Arc<dyn McpTransportClient>, McpError> {
            let closed = if config.id == "slow-a" {
                Arc::clone(&self.closed_a)
            } else {
                Arc::clone(&self.closed_b)
            };
            Ok(Arc::new(SlowShutdownClient {
                delay: Duration::from_millis(300),
                closed,
            }))
        }
    }

    let closed_a = Arc::new(AtomicBool::new(false));
    let closed_b = Arc::new(AtomicBool::new(false));
    let pool = McpServerPool::with_connector(
        McpPoolConfig::default(),
        Arc::new(SlowConnector {
            closed_a: Arc::clone(&closed_a),
            closed_b: Arc::clone(&closed_b),
        }),
    );

    pool.connect_server(mock_server_config("slow-a"), None)
        .await
        .expect("connect slow-a");
    pool.connect_server(mock_server_config("slow-b"), None)
        .await
        .expect("connect slow-b");

    let start = Instant::now();
    pool.disconnect_all().await;
    let elapsed = start.elapsed();

    assert!(closed_a.load(Ordering::SeqCst), "slow-a must be shut down");
    assert!(closed_b.load(Ordering::SeqCst), "slow-b must be shut down");
    assert!(
        elapsed < Duration::from_millis(520),
        "disconnect_all must shut down servers concurrently (~300ms), took {elapsed:?}"
    );
}
