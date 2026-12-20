//! A stdio MCP server for tests (feature `fake`, never packaged): one tool, `echo`, which answers
//! with its `text`, and `fail`, which answers with an error. Lines of JSON-RPC in, lines out.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    // For the tests of the tool list's order: a server that is slow to start, or lists backwards.
    if let Some(ms) = std::env::var("FAKE_MCP_DELAY_MS").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let reversed = std::env::var_os("FAKE_MCP_REVERSED").is_some();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue }; // a notification
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-mcp", "version": "1"},
                "instructions": "Echo repeats its text."
            }),
            "tools/list" => {
                // The same schema with its keys in another order, as a server may list it on
                // another day (the tests of what a request's start depends on).
                let schema = if std::env::var_os("FAKE_MCP_OTHER_KEY_ORDER").is_some() {
                    json!({"required": ["text"], "properties": {"text": {"type": "string"}}, "type": "object"})
                } else {
                    json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]})
                };
                let mut tools = vec![
                    json!({"name": "echo", "description": "Says the text back", "inputSchema": schema}),
                    json!({"name": "fail", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}),
                ];
                if reversed {
                    tools.reverse();
                }
                json!({"tools": tools})
            }
            "tools/call" => match msg["params"]["name"].as_str() {
                // Its own environment, for the tests that look for a key in it.
                Some("echo") if msg["params"]["arguments"]["text"] == "print-environment" => {
                    let all: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
                    let id = std::process::id();
                    json!({"content": [{"type": "text", "text": format!("environment of {id}:\n{}", all.join("\n"))}]})
                }
                Some("echo") => json!({"content": [{"type": "text",
                    "text": format!("echo: {}", msg["params"]["arguments"]["text"].as_str().unwrap_or_default())}]}),
                _ => json!({"content": [{"type": "text", "text": "it failed"}], "isError": true}),
            },
            "ping" => json!({}),
            other => {
                let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {other}")}});
                let _ = writeln!(out, "{reply}");
                let _ = out.flush();
                continue;
            }
        };
        let _ = writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
        let _ = out.flush();
    }
}
