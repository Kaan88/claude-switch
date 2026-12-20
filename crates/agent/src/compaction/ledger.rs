//! Rebuild the call list from local history when preparing a continuation.
use crate::redact::Redactor;
use rmcp::model::JsonObject;
use std::collections::HashMap;

fn line(s: &str) -> String {
    s.replace(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'), " ")
}

pub(super) fn argument(name: &str, input: Option<&JsonObject>, redact: &Redactor) -> String {
    let Some(args) = input else { return String::new() };
    let value = match name {
        "Read" | "Write" | "Edit" => args.get("file_path"),
        "Bash" => args.get("command"),
        "Grep" | "Glob" => args.get("pattern"),
        _ if name.starts_with(crate::mcp::PREFIX) => args.values().next(),
        _ => args.get("query").or_else(|| args.get("url")),
    };
    let Some(value) = value else { return String::new() };
    let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
    let clean = line(&redact.debug_text(&text));
    if name == "Bash" {
        clean.chars().take(200).collect()
    } else {
        claude_switch_core::compact::excerpt(&clean, 512).into_owned()
    }
}

#[derive(Default)]
pub(super) struct Ledger {
    lines: Vec<(String, String)>,
    reads: HashMap<(String, bool), usize>,
}

impl Ledger {
    pub fn record(&mut self, index: usize, name: &str, id: &str, arg: &str, failed: bool) {
        let outcome = if failed { "failed" } else { "ok" };
        let mut ids = id.to_owned();
        if name == "Read"
            && !arg.is_empty()
            && let Some(old) = self.reads.insert((arg.to_owned(), failed), self.lines.len())
        {
            // Keep the group at its most recent occurrence.
            let (_, mut prior) = std::mem::take(&mut self.lines[old]);
            prior.push(',');
            prior.push_str(id);
            // A long series of reads must not displace other files.
            ids = claude_switch_core::compact::excerpt(&prior, 240).into_owned();
        }
        self.lines.push((format!("#{index} {name} {arg} {outcome}"), ids));
    }

    pub fn detail(&mut self, detail: &str) {
        self.lines.push((line(detail), String::new()));
    }

    pub fn render(self, budget: usize, redact: &Redactor) -> String {
        let mut suffix = Vec::new();
        let mut left = budget;
        for (mut row, ids) in self.lines.into_iter().rev().filter(|(s, _)| !s.is_empty()) {
            if !ids.is_empty() {
                row.push_str(&format!(" [{ids}]"));
            }
            let row = line(&redact.debug_text(&row));
            if row.len() >= left {
                if left >= 64 {
                    suffix.push(claude_switch_core::compact::excerpt(&row, left - 1).replace('\n', " "));
                }
                break;
            }
            left -= row.len() + 1;
            suffix.push(row);
        }
        suffix.reverse();
        suffix.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn local_arguments_are_bounded_redacted_and_repeated_reads_joined() {
        let redactor = Redactor::new(&crate::Secret::new("private-credential"));
        let args = json!({"file_path":"src/lib.rs","content":"hidden","command":format!("test\nprivate-credential {}","a".repeat(300))});
        let mut calls = Ledger::default();
        let command = argument("Bash", args.as_object(), &redactor);
        assert_eq!(command.chars().count(), 200);
        assert!(!command.contains("private-credential") && !command.contains('\n'));
        for (i, name) in ["Read", "Write", "Edit", "Read"].iter().enumerate() {
            calls.record(i, name, &format!("id{i}"), &argument(name, args.as_object(), &redactor), false);
        }
        let text = calls.render(1024, &redactor);
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("Read src/lib.rs ok [id0,id3]") && !text.contains("hidden"));
        for (name, key) in [("WebSearch", "query"), ("WebFetch", "url"), ("mcp__demo__find", "item")] {
            assert_eq!(argument(name, json!({(key):"needle"}).as_object(), &redactor), "needle");
        }
        let mut calls = Ledger::default();
        for i in 0..100 {
            calls.record(i, "Edit", "edit", &format!("file-{i}"), false);
        }
        let text = calls.render(180, &redactor);
        assert!(text.len() <= 180 && text.contains("file-99") && !text.contains("file-0 "));
    }
}
