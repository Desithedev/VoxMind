//! Minimal line-delimited JSON-RPC MCP stdio server used by the `mcp-host`
//! integration tests to exercise the real `rmcp` `TokioChildProcess` transport
//! fully offline.
//!
//! Supported tools:
//! - `echo` (read-only): returns `echo: <text>`.
//! - `argv` (read-only): returns the process arguments as a JSON array.
//! - `env` (read-only): returns the value of the environment variable `name`.
//! - `slow` (read-only): replies after sleeping `ms` milliseconds.
//! - `crash` (read-only): terminates the process without replying.
//! - `fail` (read-only): returns a tool-level error result.
//! - `delete_record` (mutating, `readOnlyHint: false`).
//! - `mystery` (no annotations at all).

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

type SharedStdout = Arc<Mutex<std::io::Stdout>>;

fn main() {
    let stdout: SharedStdout = Arc::new(Mutex::new(std::io::stdout()));
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // Notifications (no `id`) need no reply.
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => write_result(
                &stdout,
                &id,
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "mcp-host-mock-server", "version": "0.1.0" }
                }),
            ),
            "ping" => write_result(&stdout, &id, json!({})),
            "tools/list" => write_result(&stdout, &id, json!({ "tools": tool_catalog() })),
            "tools/call" => handle_tool_call(&stdout, id, &params),
            _ => write_error(&stdout, &id, -32601, "method not found"),
        }
    }
}

fn tool_catalog() -> Value {
    let schema = json!({ "type": "object", "properties": {} });
    let read_only = json!({ "readOnlyHint": true });
    json!([
        { "name": "echo", "description": "Echo text back", "inputSchema": {
            "type": "object", "properties": { "text": { "type": "string" } } },
          "annotations": read_only },
        { "name": "argv", "description": "Return process arguments", "inputSchema": schema, "annotations": read_only },
        { "name": "env", "description": "Return an environment variable", "inputSchema": schema, "annotations": read_only },
        { "name": "slow", "description": "Reply after a delay", "inputSchema": schema, "annotations": read_only },
        { "name": "crash", "description": "Terminate the server", "inputSchema": schema, "annotations": read_only },
        { "name": "fail", "description": "Return a tool error", "inputSchema": schema, "annotations": read_only },
        { "name": "delete_record", "description": "Delete a CRM record", "inputSchema": schema,
          "annotations": { "readOnlyHint": false, "destructiveHint": true } },
        { "name": "mystery", "description": "Tool without annotations", "inputSchema": schema }
    ])
}

fn handle_tool_call(stdout: &SharedStdout, id: Value, params: &Value) {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let text_arg = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match name {
        "echo" => write_text(stdout, &id, &format!("echo: {}", text_arg("text")), false),
        "argv" => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            write_text(stdout, &id, &json!(args).to_string(), false);
        }
        "env" => {
            let value = std::env::var(text_arg("name")).unwrap_or_default();
            write_text(stdout, &id, &value, false);
        }
        "slow" => {
            let ms = arguments
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(30_000);
            let stdout = Arc::clone(stdout);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                write_text(&stdout, &id, "slow done", false);
            });
        }
        "crash" => std::process::exit(3),
        "fail" => write_text(stdout, &id, "tool failed", true),
        "delete_record" => write_text(stdout, &id, "deleted", false),
        "mystery" => write_text(stdout, &id, "mystery result", false),
        _ => write_error(stdout, &id, -32602, "unknown tool"),
    }
}

fn write_text(stdout: &SharedStdout, id: &Value, text: &str, is_error: bool) {
    write_result(
        stdout,
        id,
        json!({ "content": [ { "type": "text", "text": text } ], "isError": is_error }),
    );
}

fn write_result(stdout: &SharedStdout, id: &Value, result: Value) {
    write_line(
        stdout,
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    );
}

fn write_error(stdout: &SharedStdout, id: &Value, code: i64, message: &str) {
    write_line(
        stdout,
        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    );
}

fn write_line(stdout: &SharedStdout, message: &Value) {
    let mut guard = match stdout.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    // A closed pipe means the client went away; there is nobody left to notify.
    if writeln!(guard, "{message}").is_err() || guard.flush().is_err() {
        std::process::exit(0);
    }
}
