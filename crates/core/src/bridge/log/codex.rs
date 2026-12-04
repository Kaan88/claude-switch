//! Entries from `codex exec --json`. A completion carries the whole item, so it can also
//! be shown when its start fell outside the tail.
use super::{Entry, Kind, Value, squeeze, str_field};
use std::collections::VecDeque;

/// Codex items seen in the tail that have yet to deliver a completion. Keep calls in start
/// order, and only the latest snapshot of the plan. Neither belongs to the permanent history.
#[derive(Clone, Default)]
pub struct Pending {
    calls: VecDeque<(String, String)>,
    plan: Option<(String, Vec<Entry>)>,
}

impl Pending {
    pub(super) fn observe(&mut self, event: &Value) -> bool {
        let item = &event["item"];
        let Some(id) = str_field(item, "id").filter(|s| !s.is_empty() && s.len() <= super::TEXT) else { return false };
        let kind = str_field(item, "type");
        match (str_field(event, "type"), kind) {
            (Some("item.completed"), Some("todo_list")) => self.plan.take_if(|(plan, _)| plan == id).is_some(),
            (Some("item.completed"), Some("command_execution" | "mcp_tool_call")) => {
                let Some(i) = self.calls.iter().position(|(key, _)| key == id) else { return false };
                self.calls.remove(i);
                true
            }
            (Some("item.started" | "item.updated"), Some("todo_list")) => {
                self.plan = Some((id.to_owned(), plan_entries(item)));
                true
            }
            (Some("item.started" | "item.updated"), Some("command_execution" | "mcp_tool_call")) => {
                let label = if kind == Some("command_execution") { command_line(item) } else { mcp_name(item) };
                if let Some((_, old)) = self.calls.iter_mut().find(|(key, _)| key == id) {
                    *old = label;
                } else {
                    if self.calls.len() == super::KEEP {
                        self.calls.pop_front();
                    }
                    self.calls.push_back((id.to_owned(), label));
                }
                true
            }
            _ => false,
        }
    }

    pub fn rows(&self, live: bool) -> Vec<Entry> {
        let (kind, title) = if live { (Kind::Tool, "Running") } else { (Kind::Error, "Did not finish") };
        let mut rows: Vec<_> = self.calls.iter().map(|(_, label)| Entry::new(kind, title, label)).collect();
        if let Some((_, steps)) = &self.plan {
            let (kind, title) = if live { (Kind::Note, "Current plan") } else { (Kind::Error, "Plan did not finish") };
            rows.push(Entry::new(kind, title, ""));
            rows.extend_from_slice(steps);
        }
        rows
    }
}

fn command_line(item: &Value) -> String {
    line(command_body(str_field(item, "command").unwrap_or("")), 400)
}

fn mcp_name(item: &Value) -> String {
    let field = |key| squeeze(str_field(item, key).unwrap_or(""), 100);
    format!("{}/{}", field("server"), field("tool"))
}

fn plan_entries(item: &Value) -> Vec<Entry> {
    item["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|todo| {
            let task = str_field(todo, "text")?;
            let title = if todo["completed"].as_bool() == Some(true) { "Done" } else { "To do" };
            Some(Entry::new(Kind::Note, title, &squeeze(task, 300)))
        })
        .take(super::KEEP)
        .collect()
}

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
            let body: String = display_chars(text("text"), true).take(super::TEXT + 1).collect();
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
            out.push(Entry::new(kind, title, &command_line(item)));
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
        "todo_list" if completed => return plan_entries(item),
        "mcp_tool_call" if completed => {
            let name = mcp_name(item);
            if failed {
                let why = str_field(&item["error"], "message").map(|s| squeeze(s, 300)).unwrap_or_default();
                out.push(Entry::new(Kind::Error, name, &why));
            } else {
                out.push(Entry::new(Kind::Tool, "MCP finished", &name));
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

fn display_chars(mut value: &str, multiline: bool) -> impl Iterator<Item = char> {
    std::iter::from_fn(move || {
        while value.starts_with('\u{1b}') {
            value = &value[crate::transcript::escape_len(value)..];
        }
        let c = value.chars().next()?;
        value = &value[c.len_utf8()..];
        if multiline && matches!(c, '\r' | '\n') {
            if c == '\r' {
                value = value.strip_prefix('\n').unwrap_or(value);
            }
            return Some('\n');
        }
        Some(if c.is_control() { ' ' } else { c })
    })
}

/// Preserve spaces inside quoted arguments and file names while keeping the row on one line.
fn line(value: &str, limit: usize) -> String {
    display_chars(value, false).take(limit).collect()
}

/// Combining marks, joiners and variation selectors, which belong to the character before them.
fn continues_grapheme(c: char) -> bool {
    matches!(
        c,
        '\u{300}'..='\u{36F}'
            | '\u{483}'..='\u{489}'
            | '\u{591}'..='\u{5BD}'
            | '\u{5BF}' | '\u{5C1}'..='\u{5C2}' | '\u{5C4}'..='\u{5C5}' | '\u{5C7}'
            | '\u{610}'..='\u{61A}'
            | '\u{64B}'..='\u{65F}'
            | '\u{670}'
            | '\u{6D6}'..='\u{6DC}'
            | '\u{6DF}'..='\u{6E4}'
            | '\u{900}'..='\u{903}'
            | '\u{93A}'..='\u{93C}'
            | '\u{93E}'..='\u{94F}'
            | '\u{E31}' | '\u{E34}'..='\u{E3A}' | '\u{E47}'..='\u{E4E}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
    )
}

/// Keep the final 300 characters after squeezing whitespace, even for multi-MiB output.
fn output_tail(value: &str) -> String {
    const LIMIT: usize = 300;
    let mut tail = VecDeque::with_capacity(LIMIT);
    let mut space = false;
    let mut truncated = false;
    for c in display_chars(value, false) {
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
    // The cut may have taken the base of a grapheme: do not begin with what only goes onto one.
    while truncated && tail.front().is_some_and(|&c| c == ' ' || continues_grapheme(c)) {
        tail.pop_front();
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
