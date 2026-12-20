//! A stdio MCP server for tests (feature `fake`, never packaged): one tool, `echo`, which answers
//! with its `text`, and `fail`, which answers with an error. Lines of JSON-RPC in, lines out.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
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
            "tools/list" => json!({"tools": [
                {"name": "echo", "description": "Says the text back", "inputSchema": {
                    "type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
                {"name": "fail", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}
            ]}),
            "tools/call" => match msg["params"]["name"].as_str() {
                // Its own environment, for the tests that look for a key in it.
                Some("echo") if msg["params"]["arguments"]["text"] == "print-environment" => {
                    let all: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
                    let id = std::process::id();
                    json!({"content": [{"type": "text", "text": format!("environment of {id}:\n{}", all.join("\n"))}]})
                }
                Some("echo") if msg["params"]["arguments"]["text"] == "embedded" => json!({"content":[
                    {"type":"text","text":"diagnostic ".repeat(3000)},
                    {"type":"resource","resource":{"uri":"file:///test.png","blob":"YWFh".repeat(350_000),"mimeType":"image/png"}}
                ]}),
                Some("echo") if msg["params"]["arguments"]["text"] == "screenshot" => json!({"content":[
                    {"type":"text","text":"diagnostic ".repeat(3000)},
                    {"type":"image","data":"YWFh".repeat(350_000),"mimeType":"image/png"}
                ]}),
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
