//! Sequential snapshot for handovers. Shares the view's record, tool and task parsers,
//! without opening agent sidecars or the tool-result/picture pipeline.
use super::*;
use std::io::BufReader;

pub(crate) enum Entry {
    Prompt(Option<String>, String),
    Assistant(String),
    Tool {
        id: String,
        kind: &'static str,
        path: Option<String>,
        command: Option<String>,
    },
    /// A tool call that came back as an error (`is_error`), with the start and end of its text.
    /// A call the user declined is not a failure and is left out.
    Failed {
        id: String,
        text: String,
    },
    /// The native agent's notice that background work ended (`claude_switch_agent::news`),
    /// which no model answer followed: the model never read it, so the summary carries it. It
    /// is the program's, not the user's words.
    Notice(String),
    /// The native agent replaced its conversation (an undo made final, a compaction): what came
    /// before is set aside, and the entries that follow are the conversation as it now is.
    Reset,
}

/// The native agent's wrapping of a message sent while it worked (`claude_switch_agent::steer`):
/// the user's own words are inside it.
const STEER_OPEN: &str = "<system-reminder>\nThe user sent this while you were working. Read it before you go on:\n\n";
const STEER_CLOSE: &str = "\n</system-reminder>";

fn unwrap_steer(text: &str) -> &str {
    text.strip_prefix(STEER_OPEN).and_then(|t| t.strip_suffix(STEER_CLOSE)).unwrap_or(text)
}

/// The native agent's wrapping of a notice sent while a turn ran (`claude_switch_agent::news`).
fn unwrap_notice(text: &str) -> &str {
    text.strip_prefix("<system-reminder>\n").and_then(|t| t.strip_suffix("\n</system-reminder>")).unwrap_or(text)
}

/// The notices of background work on the way through a file: each is held until it is known
/// whether a model answer followed it. One nobody answered is work the summary must carry.
#[derive(Default)]
struct Notices(Option<String>);

impl Notices {
    fn notice(&mut self, text: &str, visit: &mut impl FnMut(Entry)) {
        self.flush(visit);
        self.0 = Some(text.to_owned());
    }

    /// A model answer: the notice before it was read.
    fn answered(&mut self) {
        self.0 = None;
    }

    fn flush(&mut self, visit: &mut impl FnMut(Entry)) {
        if let Some(text) = self.0.take() {
            visit(Entry::Notice(text));
        }
    }
}

/// A record of the native agent that is its notice of background work: the text, unwrapped.
fn notice_of(record: &Value) -> Option<String> {
    if record["version"] != "claude-switch-native" || record["origin"]["kind"] != "task-notification" {
        return None;
    }
    let content = &record["message"]["content"];
    let text = content
        .as_str()
        .into_iter()
        .chain(blocks(content).filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten()))
        .collect::<Vec<_>>()
        .join("\n");
    Some(unwrap_notice(&text).to_owned())
}

/// A native agent `replace` record: the conversation as it now is, read as prompts and answers
/// the model reads. An earlier summary is kept as work, not as the user's words.
fn replaced(value: &Value, visit: &mut impl FnMut(Entry), notices: &mut Notices, include: bool) {
    visit(Entry::Reset);
    // A replacement already containing a reissued notice supersedes the
    // pre-compaction copy. Older files can have only the original.
    let reissued =
        value["conversation"].as_array().into_iter().flatten().any(|m| {
            m["metadata"]["agentVisible"] == true && m["metadata"]["operations"]["background"]["ids"].is_array()
        });
    if include && !reissued {
        notices.flush(visit);
    } else {
        notices.answered();
    }
    for m in value["conversation"].as_array().into_iter().flatten() {
        let meta = &m["metadata"];
        if meta["agentVisible"] != true {
            continue;
        }
        let text = blocks(&m["content"])
            .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            .collect::<Vec<_>>()
            .join("\n");
        // The native agent's notice of background work: the program's, not the user's.
        if meta["operations"]["background"]["ids"].is_array() {
            if include {
                notices.notice(unwrap_notice(&text), visit);
            }
            continue;
        }
        match m["role"].as_str() {
            Some("assistant") if meta["userVisible"] == true => notices.answered(),
            _ => {}
        }
        if text.trim().is_empty() {
            continue;
        }
        match m["role"].as_str() {
            Some("user") if meta["compactionSummary"] == true => {
                visit(Entry::Assistant(format!("Summary of the conversation before this point:\n{text}")))
            }
            Some("user") if meta["userVisible"] == true => {
                let own = crate::prompt_clean::user_blocks(std::iter::once(unwrap_steer(&text))).collect::<Vec<_>>();
                let own = own.join("\n");
                if !own.is_empty() {
                    visit(Entry::Prompt(m["created"].as_i64().map(|s| s.to_string()), own));
                }
            }
            Some("assistant") if meta["userVisible"] == true => visit(Entry::Assistant(text)),
            _ => {}
        }
    }
}

/// How much of a failed call's text the handover keeps: its first line, and its last lines.
const FAILED_TAIL_LINES: usize = 8;
const FAILED_CHARS: usize = 800;

fn failure_excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || ["The user doesn't want to", "The user declined"].iter().any(|p| text.starts_with(p)) {
        return None;
    }
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let mut kept: Vec<&str> = Vec::new();
    if lines.len() > FAILED_TAIL_LINES + 1 {
        kept.push(lines[0]);
        kept.push("[...]");
        kept.extend(&lines[lines.len() - FAILED_TAIL_LINES..]);
    } else {
        kept.extend(&lines);
    }
    let joined = kept.join("\n");
    if joined.chars().count() <= FAILED_CHARS {
        return Some(joined);
    }
    // Keep the end, where the error usually is.
    let skip = joined.chars().count() - FAILED_CHARS;
    Some(format!("[...]{}", joined.chars().skip(skip).collect::<String>()))
}

pub(crate) fn read(
    path: &Path,
    cancelled: impl Fn() -> bool,
    notices: bool,
    mut visit: impl FnMut(Entry),
) -> io::Result<Vec<Task>> {
    if path.parent().and_then(Path::file_name).is_some_and(|n| n == "subagents") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a main transcript"));
    }
    // Bound the snapshot to the initial file length; a simultaneous append is for the next handover.
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    // Read as a stream and only prompts and answers are kept, so the size bounds time, not memory.
    // Long sessions with large tool output reach a few hundred MiB.
    if size > 2 * 1024 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Handover transcript exceeds 2 GiB"));
    }
    let mut reader = BufReader::new(file.take(size));
    let mut line = Vec::new();
    let mut tasks = Vec::new();
    let mut native = native_tasks::Tasks::default();
    let mut native_is_latest = false;
    // Calls to the task tools: their results (task subjects included) stay local, failed or not.
    let mut plan_calls = std::collections::HashSet::<String>::new();
    let mut unread = Notices::default();
    let mut offset = 0;
    loop {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Handover cancelled"));
        }
        let mut oversized = false;
        let (count, _) = bounded_line(&mut reader, &mut line, &mut oversized, MAX_LINE)?;
        if count == 0 {
            break;
        }
        if oversized {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
        }
        let start = offset;
        offset += count;
        if line.windows(14).any(|w| w == b"\"native-agent\"")
            && let Ok(value) = serde_json::from_slice::<Value>(&line)
            && value["type"] == "native-agent"
            && value["op"] == "replace"
        {
            if native_record_at(&value, start) {
                replaced(&value, &mut visit, &mut unread, notices);
                native_is_latest = false;
            }
            continue;
        }
        if let Some((kind, value)) = message_line(&line)
            && !flag(&value, "isSidechain")
            && !flag(&value, "isCompactSummary")
            && !flag(&value, "isApiErrorMessage")
            && value["parent_tool_use_id"].is_null()
        {
            let content = &value["message"]["content"];
            // The native agent's notice of background work, which no answer followed (or none is
            // looked for): the program's, not the user's words.
            if let Some(text) = notice_of(&value) {
                if notices {
                    unread.notice(&text, &mut visit);
                }
            } else {
                match kind {
                    LineKind::User if value["message"]["role"].as_str().is_none_or(|r| r == "user") => {
                        if native.results(content, &value["toolUseResult"]) {
                            native_is_latest = true;
                        }
                        for block in blocks(content).filter(|b| b["type"] == "tool_result" && b["is_error"] == true) {
                            let Some(id) = string(&block["tool_use_id"]).filter(|id| !plan_calls.contains(id)) else {
                                continue;
                            };
                            let text = match &block["content"] {
                                Value::String(text) => text.clone(),
                                other => blocks(other)
                                    .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            };
                            if let Some(text) = failure_excerpt(&text) {
                                visit(Entry::Failed { id, text });
                            }
                        }
                        let parts =
                            content.as_str().map(unwrap_steer).into_iter().chain(blocks(content).filter_map(|block| {
                                match block["type"].as_str()? {
                                    "text" => block["text"].as_str().map(unwrap_steer),
                                    "image" => Some("[picture]"),
                                    _ => None,
                                }
                            }));
                        let text = if crate::prompt_clean::main_user(&value) {
                            crate::prompt_clean::user_blocks(parts).collect::<Vec<_>>().join("\n")
                        } else {
                            String::new()
                        };
                        if !text.is_empty() {
                            visit(Entry::Prompt(string(&value["timestamp"]), text));
                        }
                    }
                    LineKind::Assistant if value["message"]["role"].as_str().is_none_or(|r| r == "assistant") => {
                        // A model answer: whatever notice came before it was read.
                        unread.answered();
                        if let Some(text) = content.as_str() {
                            visit(Entry::Assistant(text.into()));
                        }
                        let mut cleaned = crate::prompt_clean::strip_blocks(
                            blocks(content).filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten()),
                        )
                        .into_iter();
                        for block in blocks(content) {
                            if block["type"] == "text" {
                                if block["text"].is_string()
                                    && let Some(text) = cleaned.next().filter(|s| !s.is_empty())
                                {
                                    visit(Entry::Assistant(text));
                                }
                            } else if let Some((id, name, input)) = tool_use(block) {
                                native.call(id, name, input);
                                if matches!(name, "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "TodoWrite") {
                                    plan_calls.insert(id.to_owned());
                                }
                                if let Some(plan) = Plan::parse(name, input) {
                                    native_is_latest = false;
                                    match plan {
                                        Plan::Snapshot(snapshot) => tasks = snapshot,
                                        other => other.apply(&mut tasks),
                                    }
                                }
                                let path = matches!(name, "Write" | "Edit" | "MultiEdit")
                                    .then(|| string(&input["file_path"]).or_else(|| string(&input["path"])))
                                    .flatten();
                                let command =
                                    matches!(name, "Bash" | "PowerShell").then(|| string(&input["command"])).flatten();
                                let kind = match name {
                                    "Write" => "Write",
                                    "Edit" | "MultiEdit" => "Edit",
                                    "Read" => "Read",
                                    "Bash" | "PowerShell" => "Shell",
                                    "Grep" | "Glob" => "Search",
                                    "WebFetch" | "WebSearch" => "Web",
                                    name if delegates(name) => "Delegate",
                                    _ => "Other",
                                };
                                visit(Entry::Tool { id: id.into(), kind, path, command });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        line.clear();
    }
    unread.flush(&mut visit);
    Ok(if native_is_latest { native.finish() } else { tasks })
}

/// A tool call that hands work to an agent or worker: Claude Code's Agent (formerly Task),
/// messages to agents, workflows, and MCP tools named for workers or agents.
fn delegates(name: &str) -> bool {
    if matches!(name, "Agent" | "Task" | "SendMessage" | "Workflow") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.starts_with("mcp__") && ["worker", "agent", "delegate"].iter().any(|w| lower.contains(w))
}
