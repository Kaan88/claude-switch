//! Entries from `codex exec --json`. A completion carries the whole item, so it can also
//! be shown when its start fell outside the tail.
use super::{Entry, Kind, Value, squeeze, str_field};
use std::collections::VecDeque;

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
        "agent_message" if completed => {
            let body = line(text("text"), super::TEXT + 1);
            if !body.trim().is_empty() {
                out.push(Entry::new(Kind::Text, "", &body));
            }
        }
        "reasoning" if completed => {
            let body = text("text");
            if !body.trim().is_empty() {
                out.push(Entry::new(Kind::Thought, "", body));
            }
        }
        "command_execution" if completed => {
            let code = item["exit_code"].as_i64();
            let (kind, title) = if text("status") == "declined" {
                (Kind::Error, "Declined".to_owned())
            } else {
                let failed = failed || code.is_some_and(|n| n != 0);
                let fallback = if failed { "Command failed" } else { "Command finished" };
                (
                    if failed { Kind::Error } else { Kind::Tool },
                    code.map_or_else(|| fallback.to_owned(), |n| format!("Exit {n}")),
                )
            };
            out.push(Entry::new(kind, title, &line(command_body(text("command")), 400)));
            let preview = output_tail(text("aggregated_output"));
            if !preview.is_empty() {
                out.push(Entry::new(Kind::Note, "Output", &preview));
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
        "todo_list" if completed => {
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

/// The bridge's `codexCommand`: a shell executable (possibly a quoted path), one or more
/// switches and the command. Only remove a matching pair of quotes around the whole body.
fn command_body(command: &str) -> &str {
    let trimmed = command.trim();
    let end = match trimmed.strip_prefix('"') {
        Some(quoted) => quoted.find('"').map(|i| i + 2),
        None => trimmed.find(char::is_whitespace),
    };
    let Some(end) = end else { return command };
    let (executable, args) = trimmed.split_at(end);
    let name = executable.trim_matches('"').rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
    if !args.starts_with(char::is_whitespace)
        || !matches!(name.strip_suffix(".exe").unwrap_or(&name), "pwsh" | "powershell" | "bash" | "zsh" | "sh" | "cmd")
    {
        return command;
    }
    let args = args.trim_start();
    let mut body = args;
    while let Some((flag, rest)) = body.split_once(char::is_whitespace) {
        let Some(word) = flag.strip_prefix(['-', '/']) else { break };
        if word.is_empty() || !word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            break;
        }
        body = rest.trim_start();
    }
    if body == args {
        return command;
    }
    for quote in ['\'', '"'] {
        if let Some(inner) = body.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
            return inner;
        }
    }
    body
}

fn display_chars(mut value: &str) -> impl Iterator<Item = char> {
    std::iter::from_fn(move || {
        while value.starts_with('\u{1b}') {
            value = &value[crate::transcript::escape_len(value)..];
        }
        let c = value.chars().next()?;
        value = &value[c.len_utf8()..];
        Some(if c.is_control() { ' ' } else { c })
    })
}

/// Preserve spaces inside quoted arguments and file names while keeping the row on one line.
fn line(value: &str, limit: usize) -> String {
    display_chars(value).take(limit).collect()
}

/// Keep the final 300 characters after squeezing whitespace, even for multi-MiB output.
fn output_tail(value: &str) -> String {
    const LIMIT: usize = 300;
    let mut tail = VecDeque::with_capacity(LIMIT);
    let mut space = false;
    let mut truncated = false;
    for c in display_chars(value) {
        if c.is_whitespace() {
            space = !tail.is_empty();
            continue;
        }
        for visible in space.then_some(' ').into_iter().chain([c]) {
            if tail.len() == LIMIT {
                tail.pop_front();
                truncated = true;
            }
            tail.push_back(visible);
        }
        space = false;
    }
    truncated.then_some('…').into_iter().chain(tail).collect()
}

fn error(value: &Value) -> Vec<Entry> {
    let Some(message) = str_field(value, "message") else { return Vec::new() };
    if message.starts_with("Codex is ignoring ") && message.contains("unrecognized configuration setting") {
        return Vec::new();
    }
    vec![Entry::new(Kind::Error, "Error", message)]
}
