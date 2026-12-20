//! A skill may finish its launch and clean up its focus file after the summary's byte boundary.
//! Track calls on both sides of that boundary and recognize only the shipped skill's operations.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;

use serde_json::Value;

use super::leaves_conversation;

const RECEIPT_START: &str = "Claude Switch is making the handover of “";
const RECEIPT_END: &str =
    "” in the background and will show the result in its window. Nothing more to do in this chat.";

pub fn skill_handover_receipt(title: &str) -> String {
    format!("{RECEIPT_START}{title}{RECEIPT_END}")
}

/// `reader` starts at the beginning of the transcript and ends at its sampled length.
pub fn skill_tail_covered(mut reader: impl BufRead, covered: u64, session: &str) -> bool {
    let mut state = Tail::default();
    let mut offset = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let Ok(read) = reader.read_until(b'\n', &mut line) else { return false };
        if read == 0 {
            break;
        }
        let start = offset;
        offset += read as u64;
        if line.last() != Some(&b'\n') {
            return false;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
        if start < covered && offset > covered {
            return false;
        }
        if state.record(&record, start >= covered, session).is_none() {
            return false;
        }
    }
    offset >= covered && state.calls.is_empty() && state.edits.is_subset(&state.tool_messages)
}

#[derive(Default)]
struct Tail {
    calls: HashMap<String, Call>,
    edits: HashSet<String>,
    tool_messages: HashSet<String>,
    launch: Option<String>,
    receipt: Option<String>,
    cleaned: bool,
    closed: bool,
}

struct Call {
    signature: [u8; 32],
    announcement: bool,
    message: bool,
    step: Option<Step>,
}

enum Step {
    Launch(String),
    RemoveFocus,
}

impl Tail {
    fn record(&mut self, record: &Value, tail: bool, session: &str) -> Option<()> {
        if leaves_conversation(record) {
            return Some(());
        }
        if tail && (self.closed || record["isSidechain"] == true) {
            return None;
        }
        let content = &record["message"]["content"];
        match record["type"].as_str()? {
            "file-history-delta" if !tail => {
                self.edits.insert(super::announced(record)?.to_owned());
            }
            "call-started" => self.call(record["toolUseId"].as_str()?, record, true, tail, session)?,
            "assistant" => {
                if let Some(blocks) = content.as_array() {
                    let steps = blocks.iter().filter(|block| block["type"] != "thinking");
                    if tail && (blocks.is_empty() || steps.clone().take(2).count() > 1) {
                        return None;
                    }
                    for block in steps {
                        if block["type"] == "tool_use" {
                            self.call(block["id"].as_str()?, block, false, tail, session)?;
                            if let Some(uuid) = record["uuid"].as_str() {
                                self.tool_messages.insert(uuid.to_owned());
                            }
                        } else if block["type"] == "text" {
                            self.answer(block["text"].as_str(), tail)?;
                        } else if tail {
                            return None;
                        }
                    }
                } else {
                    self.answer(content.as_str(), tail)?;
                }
            }
            "user" => {
                let results = content
                    .as_array()
                    .filter(|blocks| !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "tool_result"));
                if let Some(results) = results {
                    for result in results {
                        self.result(result, tail)?;
                    }
                } else if tail {
                    return None;
                } else {
                    self.launch = None;
                    self.receipt = None;
                    self.cleaned = false;
                    self.closed = false;
                }
            }
            _ if tail => return None,
            _ => {}
        }
        Some(())
    }

    fn call(&mut self, id: &str, tool: &Value, announcement: bool, tail: bool, session: &str) -> Option<()> {
        if id.is_empty() {
            return None;
        }
        let signature = crate::duplicates::value_digest(&serde_json::json!([tool["name"], tool["input"]]));
        if !self.calls.contains_key(id) {
            let step = if matches!(tool["name"].as_str(), Some("Bash" | "PowerShell")) {
                tool["input"]["command"].as_str().and_then(|command| self.step(command, session))
            } else {
                None
            };
            if tail && (step.is_none() || !self.calls.is_empty()) {
                return None;
            }
            let call = Call { signature, announcement: false, message: false, step };
            match &call.step {
                Some(Step::Launch(focus)) => self.launch = Some(focus.clone()),
                Some(Step::RemoveFocus) => self.cleaned = true,
                None => {}
            }
            self.calls.insert(id.to_owned(), call);
        }
        let call = self.calls.get_mut(id)?;
        if call.signature != signature || (tail && call.step.is_none()) {
            return None;
        }
        let seen = if announcement { &mut call.announcement } else { &mut call.message };
        if *seen {
            return None;
        }
        *seen = true;
        Some(())
    }

    fn result(&mut self, result: &Value, tail: bool) -> Option<()> {
        let id = result["tool_use_id"].as_str()?;
        let Some(call) = self.calls.remove(id) else { return (!tail).then_some(()) };
        if !call.message || (tail && (call.step.is_none() || result["is_error"] == true)) {
            return None;
        }
        if matches!(call.step, Some(Step::Launch(_))) {
            self.receipt = result_text(&result["content"])
                .filter(|text| {
                    result["is_error"] != true
                        && !text.contains(['\r', '\n'])
                        && text.strip_prefix(RECEIPT_START).is_some_and(|rest| rest.ends_with(RECEIPT_END))
                })
                .map(str::to_owned);
            if tail && self.receipt.is_none() {
                return None;
            }
        }
        Some(())
    }

    fn answer(&mut self, text: Option<&str>, tail: bool) -> Option<()> {
        if self.calls.is_empty() && self.receipt.as_deref().is_some_and(|receipt| text.map(str::trim) == Some(receipt))
        {
            self.closed = true;
        } else if tail {
            return None;
        } else {
            self.receipt = None;
        }
        Some(())
    }

    fn step(&self, command: &str, session: &str) -> Option<Step> {
        let command = command.trim();
        let command = command.strip_prefix("& ").and_then(|s| s.strip_suffix(" 2>&1 | Out-String")).unwrap_or(command);
        let args = literal_args(command)?;
        match args.as_slice() {
            [program, "compact", "--session", id, "--open", "--background", "--focus-file", focus, options @ ..]
                if self.launch.is_none()
                    && id.eq_ignore_ascii_case(session)
                    && crate::launch::validate_session_id(id).is_ok()
                    && switch_program(program)
                    && absolute(focus)
                    && (options.is_empty()
                        || matches!(options, ["--agent", name] if crate::launch::session_agent_args(name).is_ok())) =>
            {
                Some(Step::Launch((*focus).to_owned()))
            }
            ["rm", focus]
            | ["rm", "--" | "-f", focus]
            | ["rm", "-f", "--", focus]
            | ["Remove-Item", "-LiteralPath", focus]
                if self.receipt.is_some() && !self.cleaned && self.launch.as_deref() == Some(*focus) =>
            {
                Some(Step::RemoveFocus)
            }
            _ => None,
        }
    }
}

fn result_text(content: &Value) -> Option<&str> {
    content
        .as_str()
        .or_else(|| {
            let [block] = content.as_array()?.as_slice() else { return None };
            (block["type"] == "text").then(|| block["text"].as_str()).flatten()
        })
        .map(str::trim)
}

fn absolute(path: &str) -> bool {
    path.starts_with('/') || matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

fn switch_program(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    (program == name || absolute(program))
        && (name.eq_ignore_ascii_case("claude-switch") || name.eq_ignore_ascii_case("claude-switch.exe"))
}

/// Only literal words and simple quoted paths are evidence. Compound commands and expansions
/// cannot establish which file was touched.
fn literal_args(mut rest: &str) -> Option<Vec<&str>> {
    let mut args = Vec::new();
    while !rest.is_empty() {
        let (arg, after) = if let Some(quote @ ('\'' | '"')) = rest.chars().next() {
            rest[1..].split_once(quote)?
        } else {
            rest.split_at(rest.find(' ').unwrap_or(rest.len()))
        };
        if arg.is_empty()
            || !arg.chars().all(|ch| ch.is_alphanumeric() || " _-./\\:".contains(ch))
            || (!after.is_empty() && !after.starts_with(' '))
        {
            return None;
        }
        args.push(arg);
        rest = after.trim_start_matches(' ');
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn a_skill_tail_can_think_between_and_inside_its_steps() {
        let launch = format!("claude-switch compact --session {SESSION} --open --background --focus-file /tmp/focus");
        let receipt = skill_handover_receipt("Work");
        let thinking = |text| json!({"type":"thinking","thinking":text,"signature":"s"});
        let mut records = [
            json!({"type":"assistant","message":{"content":[thinking("")]}}),
            json!({"type":"assistant","message":{"content":[thinking("prepare"), {
                "type":"tool_use","id":"launch","name":"Bash","input":{"command":launch}
            }]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"launch","content":receipt}]}}),
            json!({"type":"assistant","message":{"content":[thinking("finish"), {"type":"text","text":receipt}]}}),
        ];
        let covered = |records: &[Value]| {
            let bytes = records.iter().map(|record| format!("{record}\n")).collect::<Vec<_>>().join("{\"type\":\n");
            skill_tail_covered(bytes.as_bytes(), 0, SESSION)
        };
        assert!(covered(&records));
        records[3]["message"]["content"].as_array_mut().unwrap().push(json!({"type":"text","text":"Other work"}));
        assert!(!covered(&records));
    }

    #[test]
    fn the_documented_skill_commands_are_recognized() {
        let skill = include_str!("../../../../plugin/skills/switch-compact/SKILL.md");
        let snippet = |start: &str| skill.split('`').skip(1).step_by(2).find(|code| code.starts_with(start)).unwrap();
        let launch = snippet("<program> compact ");
        let powershell = snippet("& $program ");
        let on_path = snippet("claude-switch");
        let bash_fallback = snippet("$LOCALAPPDATA/").replace("$LOCALAPPDATA", "C:/Users/test/AppData/Local");
        let windows_fallback = snippet("%LOCALAPPDATA%\\").replace("%LOCALAPPDATA%", "C:\\Users\\test\\AppData\\Local");
        let agent_flag = snippet("--agent");
        for (program, focus, wrapper) in [
            (on_path.to_owned(), "/tmp/focus", None),
            (format!("\"{bash_fallback}\""), "/tmp/focus", None),
            (on_path.to_owned(), "C:/Temp/focus", Some(powershell)),
            (format!("'{}'", windows_fallback.to_ascii_uppercase()), "C:/Temp/focus", Some(powershell)),
        ] {
            for agent in ["", &format!(" {agent_flag} review")] {
                let plain =
                    launch.replace("<program>", &program).replace("<id>", SESSION).replace("<temp-file>", focus);
                let mut command = plain + agent;
                if let Some(wrapper) = wrapper {
                    command = wrapper.replace("$program compact ...", &command);
                }
                assert!(
                    matches!(Tail::default().step(&command, SESSION), Some(Step::Launch(path)) if path == focus),
                    "{command}"
                );
                let done = Tail {
                    launch: Some(focus.into()),
                    receipt: Some(skill_handover_receipt("Work")),
                    ..Tail::default()
                };
                let cleanup =
                    snippet(if wrapper.is_some() { "Remove-Item " } else { "rm " }).replace("<temp-file>", focus);
                assert!(matches!(done.step(&cleanup, SESSION), Some(Step::RemoveFocus)));
            }
        }
    }
}
