//! OpenCode's messages, as its server's `/api/session/{id}/message` gives them, turned into the
//! native agent's (roadmap M5 L4, decision E6: a one-off conversion, not a feature).
//!
//! Prompts and answers stay as they were. A tool call becomes a short text in its answer (the
//! tool's name, its input and the start of its output), since a native tab has other tools and a
//! model must not be shown calls to tools it does not have. Reasoning is left out. A compaction
//! becomes a native one: what came before stays on screen, and the model reads the summary.

use claude_switch_agent::compaction::compacted;
use oi_kit_provider_types::conversation::merge_consecutive_messages;
use oi_kit_provider_types::conversation::message::Message;
use serde_json::Value;

/// The most of a tool's input and output kept in the text that stands for the call.
pub const INPUT_CHARS: usize = 600;
pub const OUTPUT_CHARS: usize = 3000;

/// `rows`, oldest first, as native messages.
pub fn messages(rows: &[Value]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for row in rows {
        let created = row["time"]["created"].as_i64().map(|ms| ms / 1000);
        let mut add = |mut m: Message| {
            if let Some(secs) = created {
                m.created = secs;
            }
            out.push(m);
        };
        match row["type"].as_str().unwrap_or_default() {
            "user" => {
                let text = row["text"].as_str().or_else(|| row["payload"]["text"].as_str()).unwrap_or_default();
                if !text.trim().is_empty() {
                    add(Message::user().with_text(text));
                }
            }
            "assistant" => {
                let mut pieces = Vec::new();
                for item in row["content"].as_array().into_iter().flatten() {
                    match item["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(t) = item["text"].as_str().filter(|t| !t.trim().is_empty()) {
                                pieces.push(t.to_owned());
                            }
                        }
                        "tool" => pieces.push(tool(item)),
                        _ => {}
                    }
                }
                if !pieces.is_empty() {
                    add(Message::assistant().with_text(pieces.join("\n\n")));
                }
            }
            kind @ ("compaction" | "compact" | "summary" | "system") => {
                if kind == "system" && row["metadata"]["notice"].as_str() != Some("compaction") {
                    continue;
                }
                let summary = ["summary", "description", "text"]
                    .iter()
                    .find_map(|k| row[*k].as_str())
                    .filter(|s| !s.trim().is_empty());
                if let Some(summary) = summary {
                    out = compacted(&out, summary).messages().to_vec();
                }
            }
            _ => {}
        }
    }
    merge_consecutive_messages(out).0
}

/// A tool call as text: `[Tool name] input`, then its output or error, each cut.
pub fn tool(item: &Value) -> String {
    let name = item["name"].as_str().unwrap_or("tool");
    let state = &item["state"];
    let input = match &state["input"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let mut text = format!("[Tool {name}] {}", cut(&input, INPUT_CHARS));
    let output = text_of(&state["content"]);
    let error = match &state["error"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other["message"].as_str().map(str::to_owned).unwrap_or_else(|| other.to_string()),
    };
    if !error.trim().is_empty() {
        text.push_str(&format!("\nFailed: {}", cut(&error, OUTPUT_CHARS)));
    } else if !output.trim().is_empty() {
        text.push_str(&format!("\n{}", cut(&output, OUTPUT_CHARS)));
    }
    text
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn cut(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let kept: String = s.chars().take(max).collect();
    format!("{kept} [cut]")
}
