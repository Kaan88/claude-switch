//! A stdio MCP server for tests (feature `fake`, never packaged): one tool, `echo`, which answers
//! with its `text`, and `fail`, which answers with an error. Lines of JSON-RPC in, lines out.
//!
//! With `FAKE_JOBS`, a folder, it also has what claude-workers' bridge has: `run` starts
//! `job_<n>-<label>`, which is done once `<job>.done` with its answer is in the folder; `result`
//! waits for it, `cancel` ends it, `list` counts; and `slow`, which waits for a file. With
//! `FAKE_RUN_GATE`, a file, `run` answers once that file is there.
//!
//! For a server that stops: `pid` says which server of its folder it is, `stall` answers and then
//! reads no more, and with `FAKE_DIE`, a file, it exits once that file is there, as one that
//! crashes.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

fn text(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

/// Answers `id` with what `file` holds once it is there, on a thread of its own.
fn when_there(id: Value, file: PathBuf, answer: impl FnOnce(String) -> String + Send + 'static) {
    std::thread::spawn(move || {
        while !file.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(20));
        let result = text(answer(std::fs::read_to_string(&file).unwrap_or_default()));
        println!("{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
    });
}

fn main() {
    // With `FAKE_MCP_BROKEN`, a file: it does not start while that is there.
    if std::env::var_os("FAKE_MCP_BROKEN").is_some_and(|path| std::path::Path::new(&path).exists()) {
        std::process::exit(1);
    }
    // With `FAKE_MCP_STARTS`, a file: a line in it for each time the server was started.
    if let Some(path) = std::env::var_os("FAKE_MCP_STARTS") {
        let mut starts = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
        writeln!(starts, "started").unwrap();
    }
    // For the tests of the tool list's order: a server that is slow to start, or lists backwards.
    if let Some(ms) = std::env::var("FAKE_MCP_DELAY_MS").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let reversed = std::env::var_os("FAKE_MCP_REVERSED").is_some();
    let custom_tool = std::env::var("FAKE_MCP_TOOL").ok().filter(|s| !s.is_empty());
    let call_log = std::env::var_os("FAKE_MCP_CALL_LOG").map(PathBuf::from);
    let jobs = std::env::var_os("FAKE_JOBS").map(PathBuf::from);
    let reconnect = std::env::var_os("FAKE_RECONNECT").map(PathBuf::from);
    let restarted = reconnect.as_ref().is_some_and(|path| path.exists());
    // Counts the servers that ran in the folder: the system may give a new one the number of
    // an old one, so `pid` answers with this instead.
    let nth = jobs.as_ref().map_or(0, |dir| {
        let n = std::fs::read_dir(dir)
            .map(|entries| entries.flatten().filter(|f| f.file_name().to_string_lossy().starts_with("start-")).count())
            .unwrap_or(0);
        let _ = std::fs::write(dir.join(format!("start-{}", n + 1)), "");
        n + 1
    });
    // With `FAKE_DIE`, a file: it exits once that is there, as a server that crashes by itself.
    if let Some(die) = std::env::var_os("FAKE_DIE") {
        std::thread::spawn(move || {
            while !std::path::Path::new(&die).exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::process::exit(1);
        });
    }
    // An OS lock disappears even when the process tree is killed without unwinding.
    let _alive = jobs.as_ref().filter(|dir| dir.join("track").exists()).map(|dir| {
        let lock = std::fs::File::create(dir.join(format!("alive-{}", std::process::id()))).unwrap();
        lock.lock().unwrap();
        lock
    });
    let mut watched = None;
    let mut started = 0;
    let mut failed = false;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(dir) = &jobs
            && msg["method"] == "notifications/cancelled"
            && watched.as_ref() == Some(&msg["params"]["requestId"])
        {
            std::fs::write(dir.join("cancelled"), msg["params"]["requestId"].to_string()).unwrap();
        }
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
                    if args["file"] == "watch-cancel" {
                        watched = Some(id.clone());
                        std::fs::write(dir.join("waiting"), id.to_string()).unwrap();
                    }
                    when_there(id.clone(), dir.join(args["file"].as_str().unwrap()), |_| "slow answer".into());
                    continue;
                }
                "stall" => {
                    // Answers, and then reads no more: as a server that hung with a full pipe.
                    println!("{}", json!({"jsonrpc":"2.0","id":id,"result":text("stalled".into())}));
                    loop {
                        std::thread::sleep(Duration::from_secs(3600));
                    }
                }
                "pid" => Some(format!("server {nth}")),
                "cancel" => {
                    std::fs::write(done(&args["job"]), "cancelled").unwrap();
                    Some("cancelled".into())
                }
                "message" => Some(format!("bridge has {started} jobs")),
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
                let tools = ["run", "result", "cancel", "list", "slow", "message", "stall", "pid"].map(tool);
                json!({"tools": tools})
            }
            "tools/list" if restarted => json!({"tools": [
                {"name": "echo", "description": "Changed description", "inputSchema": {"type": "object"}}
            ]}),
            "tools/list" => {
                // The same schema with its keys in another order, as a server may list it on
                // another day (the tests of what a request's start depends on).
                let schema = if std::env::var_os("FAKE_MCP_OTHER_KEY_ORDER").is_some() {
                    json!({"required": ["text"], "properties": {"text": {"type": "string"}}, "type": "object"})
                } else {
                    json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]})
                };
                let mut tools = if let Some(name) = &custom_tool {
                    vec![json!({"name": name, "description": format!("Custom tool {name}"), "inputSchema": schema})]
                } else {
                    vec![
                        json!({"name": "echo", "description": "Says the text back", "inputSchema": schema}),
                        json!({"name": "fail", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}),
                    ]
                };
                if reversed {
                    tools.reverse();
                }
                json!({"tools": tools})
            }
            "tools/call" => {
                let called_name = msg["params"]["name"].as_str().unwrap_or_default();
                if let Some(path) = &call_log
                    && let Ok(mut record) = std::fs::OpenOptions::new().append(true).create(true).open(path)
                {
                    let _ = writeln!(record, "{called_name}");
                }
                match Some(called_name) {
                    Some(name) if custom_tool.as_deref() == Some(name) => json!({"content": [{"type": "text",
                        "text": format!("{name}: {}", msg["params"]["arguments"]["text"].as_str().unwrap_or_default())}]}),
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
                }
            }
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
