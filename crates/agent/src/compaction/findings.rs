use std::collections::HashSet;
use std::fmt::Write;

use oi_kit_provider_types::conversation::message::Message;

pub(super) fn belongs(note: &Message, destination: Option<&str>) -> bool {
    destination.is_some_and(|destination| {
        note.metadata.operation_note("native", "summary_destination").and_then(serde_json::Value::as_str)
            == Some(destination)
    })
}

fn split(text: &str) -> (String, Vec<&str>) {
    let mut body = String::new();
    let mut lines = Vec::new();
    let mut in_findings = false;
    for line in text.lines() {
        if line.trim() == "## Findings" {
            in_findings = true;
            continue;
        }
        if line.starts_with("## ") {
            in_findings = false;
        }
        if in_findings {
            let fact = line.strip_prefix("> ").unwrap_or(line);
            if !fact.trim().is_empty() && !fact.trim().eq_ignore_ascii_case("unknown") {
                lines.push(fact);
            }
        } else {
            let _ = writeln!(body, "{line}");
        }
    }
    (body, lines)
}

pub(super) fn without(text: &str) -> String {
    if text.lines().any(|line| line.trim() == "## Findings") { split(text).0 } else { text.to_owned() }
}

pub(super) fn lines(text: &str) -> Vec<&str> {
    split(text).1
}

pub(super) fn carry(text: &str, earlier: &[&str]) -> String {
    let (mut body, latest) = split(text);
    if latest.is_empty() && earlier.is_empty() {
        return text.to_owned();
    }
    let mut seen = HashSet::new();
    let _ = writeln!(body, "\n## Findings\n");
    for line in latest.into_iter().chain(earlier.iter().copied()) {
        if seen.insert(line.chars().filter(|c| !c.is_whitespace()).collect::<String>()) {
            let _ = writeln!(body, "> {line}");
        }
    }
    body
}
