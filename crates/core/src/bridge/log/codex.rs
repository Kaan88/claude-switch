//! Entries from `codex exec --json`. A completion carries the whole item, so it can also
//! be shown when its start fell outside the tail.
use super::{Entry, Kind, Value, squeeze, str_field};

pub(super) fn entries(event: &Value) -> Vec<Entry> {
    let phase = str_field(event, "type").unwrap_or("");
    let item = &event["item"];
    let completed = phase == "item.completed";
    let mut out = Vec::new();
    match phase {
        "error" => return error(event),
        "turn.failed" => return error(&event["error"]),
        "item.started" | "item.updated" | "item.completed" => {}
        // OpenCode step boundaries have no visible separator either.
        _ => return out,
    }
    let text = |field| str_field(item, field).unwrap_or("");
    let failed = text("status") == "failed";
    match text("type") {
        "agent_message" | "reasoning" if completed => {
            let body = text("text");
            if !body.trim().is_empty() {
                let kind = if text("type") == "reasoning" { Kind::Thought } else { Kind::Text };
                out.push(Entry::new(kind, "", body));
            }
        }
        "command_execution" if phase != "item.updated" => {
            let code = item["exit_code"].as_i64();
            let (kind, title) = if !completed {
                (Kind::Tool, "Running".to_owned())
            } else {
                let failed = failed || code.is_some_and(|n| n != 0);
                let fallback = if failed { "Command failed" } else { "Command finished" };
                (
                    if failed { Kind::Error } else { Kind::Tool },
                    code.map_or_else(|| fallback.to_owned(), |n| format!("Exit {n}")),
                )
            };
            out.push(Entry::new(kind, title, &line(text("command"), 400)));
            if completed {
                let mut preview = squeeze(text("aggregated_output"), 301);
                if preview.chars().count() == 301 {
                    preview.pop();
                    preview.push('…');
                }
                if !preview.is_empty() {
                    out.push(Entry::new(Kind::Note, "Output", &preview));
                }
            }
        }
        "file_change" if completed => {
            for change in item["changes"].as_array().into_iter().flatten() {
                if let Some(path) = str_field(change, "path") {
                    let path = line(path, 1024);
                    let change = str_field(change, "kind").unwrap_or("");
                    let detail = match change {
                        "add" | "update" | "delete" => format!("{path} ({change})"),
                        _ => path,
                    };
                    let (kind, title) = if failed { (Kind::Error, "Edit failed") } else { (Kind::Tool, "Edited") };
                    out.push(Entry::new(kind, title, &detail));
                }
            }
        }
        "web_search" if completed => {
            out.push(Entry::new(Kind::Tool, "Web search", &squeeze(text("query"), 300)));
        }
        "error" if completed => return error(item),
        "todo_list" => {
            for todo in item["items"].as_array().into_iter().flatten() {
                if let Some(task) = str_field(todo, "text") {
                    let title = if todo["completed"].as_bool() == Some(true) { "Done" } else { "To do" };
                    out.push(Entry::new(Kind::Note, title, &squeeze(task, 300)));
                }
            }
        }
        "mcp_tool_call" if phase != "item.updated" => {
            let name = format!("{}/{}", squeeze(text("server"), 100), squeeze(text("tool"), 100));
            if failed {
                let why = str_field(&item["error"], "message").map(|s| squeeze(s, 300)).unwrap_or_default();
                out.push(Entry::new(Kind::Error, name, &why));
            } else {
                out.push(Entry::new(Kind::Tool, if completed { "MCP finished" } else { "MCP call" }, &name));
            }
        }
        _ => {}
    }
    out
}

/// Preserve spaces inside quoted arguments and file names while keeping the row on one line.
fn line(value: &str, limit: usize) -> String {
    value.chars().take(limit).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn error(value: &Value) -> Vec<Entry> {
    let Some(message) = str_field(value, "message") else { return Vec::new() };
    if message.starts_with("Codex is ignoring 1 unrecognized configuration setting") {
        return Vec::new();
    }
    vec![Entry::new(Kind::Error, "Error", message)]
}
