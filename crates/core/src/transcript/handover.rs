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

    /// Of records kept back so far ([`retain_record`]), the notice no model answer followed:
    /// the last one that is a notice or an answer decides.
    fn unread_in(records: &[(LineKind, Value)]) -> Option<String> {
        for (_, r) in records.iter().rev() {
            if r["message"]["role"] == "assistant" && !flag(r, "isApiErrorMessage") {
                return None;
            }
            if let Some(text) = notice_of(r) {
                return Some(text);
            }
        }
        None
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

/// Calls carrying provider metadata have no lossless Claude Code block.
/// They live inline in the native message, even in a regular append.
fn native_tool(block: &Value) -> Option<Value> {
    use serde_json::json;
    match block["type"].as_str()? {
        "toolRequest" => {
            let call = &block["toolCall"]["value"];
            Some(json!({"type":"tool_use","id":block["id"],"name":call["name"],"input":call["arguments"]}))
        }
        "toolResponse" => {
            let result = &block["toolResult"]["value"];
            let text: Vec<_> =
                blocks(&result["content"]).filter(|b| b["type"] == "text" && b["annotations"].is_null()).collect();
            Some(json!({"type":"tool_result","tool_use_id":block["id"],"is_error":result["isError"],"content":text}))
        }
        _ => None,
    }
}

/// Turn a legacy replacement back into the same blocks as ordinary
/// records, including the calls that rebuild local plans and shell history.
/// The native agent's notice of background work keeps its marks, as the record it was has them.
fn replaced(m: &Value) -> Option<(LineKind, Value)> {
    use serde_json::json;
    let meta = &m["metadata"];
    let notice = meta["operations"]["background"]["ids"].is_array();
    if notice && meta["agentVisible"] != true {
        return None;
    }
    if (meta["userVisible"] != true && !notice) || meta["compactionSummary"] == true {
        return None;
    }
    let kind = match m["role"].as_str()? {
        "user" => LineKind::User,
        "assistant" => LineKind::Assistant,
        _ => return None,
    };
    let mut content = Vec::new();
    for b in blocks(&m["content"]) {
        match b["type"].as_str() {
            Some("text") if b["annotations"].is_null() => content.push(b.clone()),
            Some("image") => content.push(json!({"type":"image"})),
            _ => content.extend(native_tool(b)),
        }
    }
    let mut record = json!({"type":m["role"],"native":{"id":m["id"]},"timestamp":m["created"].as_i64().map(|n|n.to_string()),
        "message":{"role":m["role"],"content":content}});
    if notice {
        record["version"] = json!("claude-switch-native");
        record["origin"] = json!({"kind": "task-notification"});
    }
    Some((kind, record))
}

/// Keep the small handover inputs until we know which native turns survive.
/// Large tool output and pictures stay on disk.
fn retain_record(records: &mut Vec<(LineKind, Value)>, kind: LineKind, mut record: Value) {
    // Follow the native order, resolving references into the shared
    // content array only once. Never turn private text into evidence.
    if let Some(native) = record["native"].get("content").and_then(Value::as_array)
        && native.iter().any(|b| matches!(b["type"].as_str(), Some("toolRequest" | "toolResponse")))
    {
        let mut shared = record["message"]["content"].take();
        let content = blocks(&record["native"]["content"])
            .filter_map(|b| {
                if let Some(index) = b["cc"].as_u64() {
                    return shared.get_mut(index as usize).map(Value::take);
                }
                native_tool(b)
            })
            .collect();
        record["message"]["content"] = Value::Array(content);
    }
    let id = record["native"]["id"].take();
    record["native"] = serde_json::json!({"id":id});
    if let Some(parts) = record["message"]["content"].as_array_mut() {
        for block in parts {
            match block["type"].as_str() {
                Some("image") => *block = serde_json::json!({"type":"image"}),
                Some("tool_result") => {
                    let text = match &block["content"] {
                        Value::String(t) => crate::compact::excerpt(t, 4096).into_owned(),
                        other => blocks(other)
                            .filter_map(|p| p["text"].as_str())
                            .map(|t| crate::compact::excerpt(t, 4096))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    };
                    block["content"] = Value::String(text);
                }
                _ => {}
            }
        }
    }
    records.push((kind, record));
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

/// Record the offsets of payloads only at the content paths native
/// messages use. Tool arguments and arbitrary metadata are never pictures.
fn picture_offsets(record: &Value) -> std::collections::HashSet<u64> {
    fn picture(block: &Value) -> Option<u64> {
        match block["type"].as_str()? {
            "image" => block["data"].as_u64().or_else(|| block["source"]["data"].as_u64()),
            "resource" if block["resource"]["mimeType"].as_str()?.get(..6)?.eq_ignore_ascii_case("image/") => {
                block["resource"]["blob"].as_u64()
            }
            _ => None,
        }
    }
    let mut offsets = std::collections::HashSet::new();
    for message in [&record["native"], &record["message"]].into_iter().chain(blocks(&record["conversation"])) {
        for block in blocks(&message["content"]) {
            let parts = match block["type"].as_str() {
                Some("toolResponse") => &block["toolResult"]["value"]["content"],
                Some("tool_result") => &block["content"],
                _ => {
                    offsets.extend(picture(block));
                    continue;
                }
            };
            offsets.extend(blocks(parts).filter_map(picture));
        }
    }
    offsets
}

/// Native JSONL uses compact keys. Temporarily index candidate strings by
/// file position so the type and MIME can follow the payload. Serde reads
/// the complete string, including escaped quotes, without allocating it.
fn without_pictures(source: &mut File, count: u64, line: &mut Vec<u8>) -> io::Result<bool> {
    use std::io::{BufRead, Seek, SeekFrom};
    let start = source.stream_position()?;
    let mut input = BufReader::new((&mut *source).take(count));
    let mut fields = Vec::new();
    let mut pos = 0;
    while line.len() <= MAX_LINE {
        let room = MAX_LINE + 1 - line.len();
        let n = (&mut input).take(room as u64).read_until(b'"', line)?;
        if n == 0 {
            break;
        }
        pos += n as u64;
        if line.ends_with(br#""data":""#) || line.ends_with(br#""blob":""#) {
            let from = pos - 1;
            let reader = (&b"\""[..]).chain(&mut input);
            let mut string = serde_json::Deserializer::from_reader(reader).into_iter::<serde::de::IgnoredAny>();
            if !matches!(string.next(), Some(Ok(_))) {
                return Ok(false);
            }
            pos = from + string.byte_offset() as u64;
            line.pop();
            let at = line.len();
            line.extend_from_slice(from.to_string().as_bytes());
            fields.push((at..line.len(), from..pos));
        }
    }
    if line.len() > MAX_LINE || fields.is_empty() {
        return Ok(false);
    }
    let Ok(record) = serde_json::from_slice::<Value>(line) else { return Ok(false) };
    if !record["native"].is_object() && record["type"] != "native-agent" {
        return Ok(false);
    }
    let pictures = picture_offsets(&record);
    if pictures.is_empty() {
        return Ok(false);
    }
    let mut output = Vec::new();
    let mut cursor = 0;
    for (field, bytes) in fields {
        output.extend_from_slice(&line[cursor..field.start]);
        cursor = field.end;
        if pictures.contains(&bytes.start) {
            output.extend_from_slice(b"\"\"");
        } else {
            let len = bytes.end - bytes.start;
            if len > MAX_LINE.saturating_sub(output.len()) as u64 {
                return Ok(false);
            }
            source.seek(SeekFrom::Start(start + bytes.start))?;
            (&mut *source).take(len).read_to_end(&mut output)?;
        }
    }
    output.extend_from_slice(&line[cursor..]);
    *line = output;
    Ok(line.len() <= MAX_LINE)
}

/// Wraps a `Take<File>` and hashes every byte read in the same pass so the unbound source digest
/// covers the exact bytes the handover summary was built from (Blocker 2).
struct HashingRead {
    inner: std::io::Take<File>,
    ctx: ring::digest::Context,
    bytes: u64,
}

impl HashingRead {
    fn new(file: File, limit: u64) -> Self {
        Self { inner: file.take(limit), ctx: ring::digest::Context::new(&ring::digest::SHA256), bytes: 0 }
    }

    fn finish(self) -> (u64, String) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let digest = self.ctx.finish();
        let mut hex = String::with_capacity(64);
        for &b in digest.as_ref() {
            hex.push(HEX[(b >> 4) as usize] as char);
            hex.push(HEX[(b & 0x0f) as usize] as char);
        }
        (self.bytes, hex)
    }
}

impl Read for HashingRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.ctx.update(&buf[..n]);
            self.bytes = self.bytes.saturating_add(n as u64);
        }
        Ok(n)
    }
}

pub(crate) fn read(
    path: &Path,
    cancelled: impl Fn() -> bool,
    notices: bool,
    mut visit: impl FnMut(Entry),
) -> io::Result<(Vec<Task>, u64, Option<crate::handed_over::SourceDigest>)> {
    if path.parent().and_then(Path::file_name).is_some_and(|n| n == "subagents") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a main transcript"));
    }
    let symlink_meta = std::fs::symlink_metadata(path).ok();
    let plain_file = symlink_meta.as_ref().is_some_and(|m| m.is_file() && !m.file_type().is_symlink());
    let canonical = plain_file.then(|| std::fs::canonicalize(path).ok()).flatten();
    // Bound the snapshot to the initial file length; a simultaneous append is for the next handover.
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    // Read as a stream and only prompts and answers are kept, so the size bounds time, not memory.
    // Long sessions with large tool output reach a few hundred MiB.
    if size > 2 * 1024 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Handover transcript exceeds 2 GiB"));
    }
    let mut reader = BufReader::new(HashingRead::new(file, size));
    let mut line = Vec::new();
    let mut records = Vec::new();
    let mut replay: Option<std::vec::IntoIter<(LineKind, Value)>> = None;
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
        let (kind, value) = if let Some(iter) = &mut replay {
            let Some(record) = Iterator::next(iter) else { break };
            record
        } else {
            line.clear();
            let mut oversized = false;
            let start = offset;
            let (count, _) = bounded_line(&mut reader, &mut line, &mut oversized, MAX_LINE)?;
            offset += count;
            if count == 0 {
                replay = Some(std::mem::take(&mut records).into_iter());
                continue;
            }
            // Old native undo wrote the retained conversation as one line.
            // Keep the ordinary transcript cap for every other record.
            if oversized {
                use std::io::{Seek, SeekFrom};
                let mut source = File::open(path)?;
                source.seek(SeekFrom::Start(start))?;
                if without_pictures(&mut source, count, &mut line)? {
                    oversized = false;
                } else {
                    line.clear();
                    source.seek(SeekFrom::Start(start))?;
                    let mut source = source.take(count);
                    (&mut source).take(4096).read_to_end(&mut line)?;
                    // Sorted keys can put the conversation before the type.
                    if !line.windows(14).any(|w| w == b"\"native-agent\"" || w == b"\"conversation\"") {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
                    }
                    source.read_to_end(&mut line)?;
                }
            }
            if (oversized || line.windows(14).any(|w| w == b"\"native-agent\""))
                && let Ok(value) = serde_json::from_slice::<Value>(&line)
                && value["type"] == "native-agent"
                && (!oversized || value["op"] == "replace")
            {
                if !native_record_at(&value, start) {
                    continue;
                }
                match value["op"].as_str() {
                    Some("replace") => {
                        // A notice of background work that no answer followed before the
                        // replacement is work a handover carries; a compaction leaves it to the
                        // session. A replacement that reissues the notice supersedes the old one.
                        let reissued = value["conversation"].as_array().into_iter().flatten().any(|m| {
                            m["metadata"]["agentVisible"] == true
                                && m["metadata"]["operations"]["background"]["ids"].is_array()
                        });
                        visit(Entry::Reset);
                        if notices {
                            if reissued {
                                unread.answered();
                            } else if let Some(text) = Notices::unread_in(&records) {
                                unread.notice(&text, &mut visit);
                            }
                            unread.flush(&mut visit);
                        }
                        records.clear();
                        tasks.clear();
                        native = native_tasks::Tasks::default();
                        plan_calls.clear();
                        native_is_latest = false;
                        for message in value["conversation"].as_array().into_iter().flatten() {
                            if let Some((kind, record)) = replaced(message) {
                                retain_record(&mut records, kind, record);
                            }
                        }
                    }
                    Some("cut") => {
                        if let Some(id) = value["before"].as_str()
                            && let Some(i) = records.iter().position(|(_, r)| r["native"]["id"] == id)
                        {
                            records.truncate(i);
                        }
                    }
                    Some("visibility") => {
                        if let Some(id) = value["message_id"].as_str()
                            && value["user_visible"] == false
                        {
                            records.retain(|(_, r)| r["native"]["id"].as_str() != Some(id));
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if oversized {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
            }
            let Some((kind, value)) = message_line(&line) else { continue };
            if value["native"].is_object() || !records.is_empty() {
                retain_record(&mut records, kind, value);
                continue;
            }
            (kind, value)
        };
        if !flag(&value, "isSidechain")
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
                                    "WebFetch" | "WebSearch" | "WebResearch" => "Web",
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
    let (hashed_bytes, digest) = reader.into_inner().finish();
    let source_digest = canonical.filter(|_| hashed_bytes == size).map(|file| crate::handed_over::SourceDigest {
        file,
        covered_bytes: size,
        digest,
    });
    Ok((if native_is_latest { native.finish() } else { tasks }, size, source_digest))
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

#[cfg(test)]
#[test]
fn picture_filter_preserves_data_and_blob_in_tool_arguments() {
    use serde_json::json;
    let t = crate::util::testing::TempDir::new("picture-filter");
    let file = t.0.join("record");
    let args = json!({"data":"quoted \"text\"","blob":"a\\b","nested":{"type":"image","data":"text"}});
    let record = json!({"native":{"content":[
        {"type":"toolRequest","toolCall":{"value":{"arguments":args}}},
        {"type":"image","data":"AAAA"},
        {"type":"toolResponse","toolResult":{"value":{"content":[
            {"type":"resource","resource":{"blob":"BBBB","mimeType":"image/png"}},
            {"type":"resource","resource":{"blob":"CCCC","mimeType":"audio/mp3"}}
        ]}}}
    ]}});
    std::fs::write(&file, record.to_string()).unwrap();
    let mut source = File::open(file).unwrap();
    let len = source.metadata().unwrap().len();
    let mut line = Vec::new();
    assert!(without_pictures(&mut source, len, &mut line).unwrap());
    let mut expected = record;
    expected["native"]["content"][1]["data"] = json!("");
    expected["native"]["content"][2]["toolResult"]["value"]["content"][0]["resource"]["blob"] = json!("");
    assert!(serde_json::from_slice::<Value>(&line).unwrap() == expected);
}
