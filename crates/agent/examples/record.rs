//! Records one streamed answer from the gateway as a test fixture (N1). Run on the owner's PC:
//!
//! `NATIVE_AGENT_KEY=... cargo run -p claude-switch-agent --example record -- anthropic http://gateway:8080 sonnet text`
//!
//! Arguments: the wire format (`anthropic` or `openai`), the gateway's address, the model and a
//! name for the case. Writes `crates/agent/fixtures/<format>/<case>.sse`, with the key, if the
//! gateway echoed it, replaced. The key is read from `NATIVE_AGENT_KEY` and is optional.
use std::io::Write;

use serde_json::json;

const PROMPT: &str = "Answer in two short sentences: what is a fixture in software testing?";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [format, base, model, case] = args.as_slice() else {
        eprintln!("usage: record <anthropic|openai> <gateway address> <model> <case>");
        std::process::exit(2);
    };
    let key = std::env::var("NATIVE_AGENT_KEY").unwrap_or_default();
    let root = base.trim().trim_end_matches('/');
    let root = root.strip_suffix("/v1").unwrap_or(root);
    claude_switch_agent::runtime::install_crypto();
    let client = reqwest::Client::builder().build().expect("client");
    let request = match format.as_str() {
        "anthropic" => {
            let mut r =
                client.post(format!("{root}/v1/messages")).header("anthropic-version", "2023-06-01").json(&json!({
                    "model": model,
                    "max_tokens": 32000,
                    "stream": true,
                    "output_config": { "effort": "low" },
                    "messages": [{ "role": "user", "content": PROMPT }],
                }));
            if !key.is_empty() {
                r = r.header("x-api-key", &key);
            }
            r
        }
        "openai" => {
            let mut r = client.post(format!("{root}/v1/chat/completions")).json(&json!({
                "model": model,
                "stream": true,
                "stream_options": { "include_usage": true },
                "reasoning_effort": "low",
                "messages": [{ "role": "user", "content": PROMPT }],
            }));
            if !key.is_empty() {
                r = r.bearer_auth(&key);
            }
            r
        }
        other => {
            eprintln!("unknown format {other}: anthropic or openai");
            std::process::exit(2);
        }
    };
    let rt = claude_switch_agent::runtime::get();
    let body = rt.block_on(async {
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|e| e.to_string())?;
        if status.is_success() { Ok(text) } else { Err(format!("{status}: {text}")) }
    });
    let mut body = match body {
        Ok(b) => b,
        Err(e) => {
            eprintln!("the gateway answered {}", if key.is_empty() { e } else { e.replace(&key, "<key>") });
            std::process::exit(1);
        }
    };
    if !key.is_empty() {
        body = body.replace(&key, "<key>");
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(format);
    std::fs::create_dir_all(&dir).expect("fixtures folder");
    let path = dir.join(format!("{case}.sse"));
    std::fs::File::create(&path).and_then(|mut f| f.write_all(body.as_bytes())).expect("write the fixture");
    println!("wrote {} ({} bytes)", path.display(), body.len());
}
