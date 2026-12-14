//! Antigravity streams increments for each response and reports both ends of each tool step.
use std::collections::VecDeque;

use super::display::{display_chars, line, output_tail};
use super::{Entry, KEEP, Kind, TEXT, Value, squeeze, str_field};

#[derive(Clone)]
enum Step {
    Message(String),
    Tool { name: String, target: String },
}

impl Step {
    fn row(&self, live: bool) -> Option<Entry> {
        match self {
            Self::Message(text) => message(Kind::Text, "", text),
            Self::Tool { name, target } => {
                let (kind, state) = if live { (Kind::Tool, "Running") } else { (Kind::Error, "Did not finish") };
                Some(Entry::new(kind, format!("{state} {name}"), target))
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Pending {
    steps: VecDeque<(u64, Step)>,
}

impl Pending {
    pub(super) fn rows(&self, live: bool) -> impl Iterator<Item = Entry> + '_ {
        self.steps.iter().filter_map(move |(_, step)| step.row(live))
    }

    pub(super) fn observe(&mut self, event: &Value, rows: &mut Vec<Entry>) -> bool {
        if str_field(event, "event") == Some("result") {
            let changed = !self.steps.is_empty();
            rows.extend(self.rows(false));
            self.steps.clear();
            result(&event["result"], rows);
            return changed;
        }
        let data = &event["step_update"];
        let state = str_field(data, "state").unwrap_or("");
        let kind = str_field(data, "step_type").unwrap_or("");
        let index = data["step_index"].as_u64();
        let existing = index.and_then(|index| self.steps.iter().position(|(key, _)| *key == index));
        let delta = str_field(data, "text_delta").unwrap_or("");
        if state == "ACTIVE" {
            let Some(index) = index else { return false };
            let step = match kind {
                "agent_response" if !delta.is_empty() => {
                    if let Some((_, Step::Message(text))) = existing.and_then(|i| self.steps.get_mut(i)) {
                        return append_delta(text, delta);
                    }
                    let mut text = String::new();
                    append_delta(&mut text, delta);
                    Step::Message(text)
                }
                "tool" => {
                    let (name, target) = tool(data);
                    Step::Tool { name, target }
                }
                _ => return false,
            };
            if let Some(i) = existing {
                self.steps[i].1 = step;
            } else {
                if self.steps.len() == KEEP {
                    self.steps.pop_front();
                }
                self.steps.push_back((index, step));
            }
            return true;
        }
        if !matches!(state, "DONE" | "ERROR") {
            return false;
        }
        let pending = existing.and_then(|i| self.steps.remove(i)).map(|(_, step)| step);
        let changed = pending.is_some();
        if kind == "agent_response" {
            let mut text = match pending {
                Some(Step::Message(text)) => text,
                _ => String::new(),
            };
            append_delta(&mut text, delta);
            rows.extend(message(Kind::Text, "", &text));
        }
        if kind == "tool" {
            finished_tool(data, state == "ERROR", rows);
        } else if state == "ERROR" {
            let why = error_message(&data["error"]).unwrap_or("Step failed");
            rows.push(Entry::new(Kind::Error, "Error", why));
        }
        changed
    }
}

/// Retain enough bytes for Entry to mark truncation, without growing with every delta.
fn append_delta(text: &mut String, delta: &str) -> bool {
    let end = delta.ceil_char_boundary((TEXT + 1).saturating_sub(text.len()).min(delta.len()));
    text.push_str(&delta[..end]);
    end > 0
}

fn message(kind: Kind, title: &str, text: &str) -> Option<Entry> {
    let body: String = display_chars(text, true).take(TEXT + 1).collect();
    (!body.trim().is_empty()).then(|| Entry::new(kind, title, &body))
}

fn tool(data: &Value) -> (String, String) {
    let info = &data["tool_info"];
    let name = str_field(data, "tool_name").or_else(|| str_field(info, "name")).unwrap_or("tool");
    let parameters = &info["parameters"];
    let target = ["CommandLine", "TargetFile", "FilePath", "Path", "AbsolutePath"]
        .iter()
        .find_map(|key| str_field(parameters, key).filter(|s| !s.trim().is_empty()))
        .unwrap_or("");
    (squeeze(name, 100), line(target, if name == "run_command" { 400 } else { 1024 }))
}

fn finished_tool(data: &Value, failed: bool, rows: &mut Vec<Entry>) {
    let (name, mut target) = tool(data);
    let info = &data["tool_info"];
    if failed {
        let why = error_message(&info["error"]).or_else(|| error_message(&data["error"])).unwrap_or("Tool failed");
        if !target.is_empty() {
            target.push_str(" — ");
        }
        target.push_str(&squeeze(why, 300));
    }
    let output = if name == "run_command" { str_field(info, "output") } else { None };
    rows.push(Entry::new(if failed { Kind::Error } else { Kind::Tool }, name, &target));
    if let Some(output) = output {
        let preview = output_tail(command_output(output));
        if !preview.is_empty() {
            rows.push(Entry::new(Kind::Note, "Output", &preview));
        }
    }
}

fn command_output(output: &str) -> impl Iterator<Item = char> + '_ {
    const WARNING: &str =
        "Attempting to perform the InitializeDefaultDrives operation on the 'FileSystem' provider failed.";
    // agy wraps stdout in an exit-code and output header. Also accept bare stdout.
    let output = output.trim_start();
    let body = output
        .split_once('\n')
        .filter(|(header, _)| header.starts_with("Command exited with code "))
        .map_or(output, |(_, rest)| rest.trim_start());
    let body = body.strip_prefix("Command output:").map_or(body, str::trim_start);
    body.split_inclusive('\n').filter(|line| line.trim() != WARNING).flat_map(|line| display_chars(line, false))
}

fn error_message(error: &Value) -> Option<&str> {
    str_field(error, "message").or_else(|| error.as_str()).filter(|s| !s.trim().is_empty())
}

fn result(data: &Value, rows: &mut Vec<Entry>) {
    let status = str_field(data, "status").unwrap_or("");
    if let Some(why) = error_message(&data["error"]).or((!status.is_empty() && status != "SUCCESS").then_some(status)) {
        rows.push(Entry::new(Kind::Error, "Turn failed", why));
    }
    rows.extend(message(Kind::Result, "Answer", str_field(data, "response").unwrap_or("")));
}
