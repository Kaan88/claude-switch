//! A stdio MCP server for tests (feature `fake`, never packaged): one tool, `echo`, which answers
//! with its `text`, and `fail`, which answers with an error. Lines of JSON-RPC in, lines out.
//!
//! With `FAKE_JOBS`, a folder, it also has what claude-workers' bridge has: `run` starts
//! `job_<n>-<label>`, which is done once `<job>.done` with its answer is in the folder; `result`
//! waits for it, `cancel` ends it, `list` counts; and `slow`, which waits for a file. With
//! `FAKE_RUN_GATE`, a file, `run` answers once that file is there.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

fn text(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

/// Answers `id` with what `file` holds once it is there, on a thread of its own.
fn when_there(id: Value, file: PathBuf, answer: impl FnOnce(String) -> String + Send + 'static) {
    std::thread::spawn(move || {
        while !file.exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let result = text(answer(std::fs::read_to_string(&file).unwrap_or_default()));
        println!("{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
    });
}

fn main() {
    let jobs = std::env::var_os("FAKE_JOBS").map(PathBuf::from);
    let reconnect = std::env::var_os("FAKE_RECONNECT").map(PathBuf::from);
    let restarted = reconnect.as_ref().is_some_and(|path| path.exists());
    let mut started = 0;
    let mut failed = false;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue }; // a notification
        let args = &msg["params"]["arguments"];
        if let (Some(dir), "tools/call") = (&jobs, msg["method"].as_str().unwrap_or_default()) {
            let done = |job: &Value| dir.join(format!("{}.done", job.as_str().unwrap_or_default()));
            let answer = match msg["params"]["name"].as_str().unwrap_or_default() {
                "run" => {
                    started += 1;
                    let label = args["label"].as_str().unwrap_or_default();
                    let answer = format!("started job_{started}-{label} on worker w (m), limit 60s.");
                    // With `FAKE_RUN_GATE`, a file: `run` answers once the file is there, as a
                    // bridge does that takes long to start a job.
                    if let Some(gate) = std::env::var_os("FAKE_RUN_GATE") {
                        when_there(id.clone(), PathBuf::from(gate), move |_| answer);
                        continue;
                    }
                    Some(answer)
                }
                "result" if !failed && dir.join("fail-first").exists() => {
                    failed = true;
                    let failure = json!({"content":[{"type":"text","text":"wait unavailable"}],"isError":true});
                    println!("{}", json!({"jsonrpc":"2.0","id":id,"result":failure}));
                    continue;
                }
                "result" => {
                    when_there(id.clone(), done(&args["job"]), |answer| answer);
                    continue;
                }
                "slow" => {
                    when_there(id.clone(), dir.join(args["file"].as_str().unwrap()), |_| "slow answer".into());
                    continue;
                }
                "cancel" => {
                    std::fs::write(done(&args["job"]), "cancelled").unwrap();
                    Some("cancelled".into())
                }
                "list" => Some(format!("{started} jobs run")),
                _ => None,
            };
            if let Some(answer) = answer {
                println!("{}", json!({"jsonrpc": "2.0", "id": id, "result": text(answer)}));
                continue;
            }
        }
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-mcp", "version": "1"},
                "instructions": if restarted { "Changed instructions." } else { "Echo repeats its text." }
            }),
            "tools/list" if jobs.is_some() => {
                let tool = |name: &str| json!({"name": name, "description": name, "inputSchema": {"type": "object"}});
                let tools = ["run", "result", "cancel", "list", "slow"].map(tool);
                json!({"tools": tools})
            }
            "tools/list" if restarted => json!({"tools": [
                {"name": "echo", "description": "Changed description", "inputSchema": {"type": "object"}}
            ]}),
            "tools/list" => json!({"tools": [
                {"name": "echo", "description": "Says the text back", "inputSchema": {
                    "type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
                {"name": "fail", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}
            ]}),
            "tools/call" => match msg["params"]["name"].as_str() {
                Some("echo") if reconnect.is_some() && args["text"] == "drop" => {
                    let path = reconnect.as_ref().unwrap();
                    let mut record = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
                    writeln!(record, "called").unwrap();
                    return;
                }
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
