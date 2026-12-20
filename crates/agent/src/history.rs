//! A session's history on disk: one append-only JSONL file in Claude Code's record shape
//! (docs/NATIVE-AGENT-PLAN.md, D3), so Switch's transcript reader and handover read it with no
//! second parser. Each record also carries what oi-kit needs to rebuild the conversation exactly
//! (`native`): the message's id, time and metadata, and any content block Claude Code has no shape
//! for. Messages the user never sees, and changes to earlier messages, are records of a type of our
//! own (`native-agent`) that the transcript reader skips.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use oi_kit_agent::operation::ConversationEffect;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Role};
use serde_json::{Value, json};

/// Our own record type: hidden messages and changes to earlier messages.
pub const OWN_TYPE: &str = "native-agent";

pub struct History {
    path: PathBuf,
    session_id: String,
    cwd: String,
    model: String,
    state: Mutex<State>,
    title: Mutex<Option<String>>,
    /// The notices about instruction files already shown in this session, by their keys.
    told: Mutex<Vec<String>>,
    /// Takes the endpoint's key out of whatever is written (an error text may repeat it).
    redactor: crate::redact::Redactor,
    /// Writing a record that holds this fails, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) broken: Mutex<Option<String>>,
}

struct State {
    file: File,
    parent: Option<String>,
    end: Option<FileEnd>,
    /// Where to remove a partially written record before trying another append.
    partial_at: Option<u64>,
}

const TAIL_BYTES: usize = 128;

#[derive(Clone, PartialEq, Eq)]
struct FileEnd {
    len: u64,
    tail: Vec<u8>,
}

impl FileEnd {
    fn read(file: &mut File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Self::read_at(file, len)
    }

    fn read_at(file: &mut File, len: u64) -> io::Result<Self> {
        let start = len.saturating_sub(TAIL_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = vec![0; (len - start) as usize];
        file.read_exact(&mut tail)?;
        Ok(Self { len, tail })
    }

    fn advance(&mut self, bytes: &[u8]) {
        self.len += bytes.len() as u64;
        let keep = TAIL_BYTES.saturating_sub(bytes.len());
        self.tail.drain(..self.tail.len().saturating_sub(keep));
        self.tail.extend_from_slice(&bytes[bytes.len().saturating_sub(TAIL_BYTES)..]);
    }

    /// Advance over complete records that do not change the conversation being summarized.
    fn with_metadata(&self, file: &mut File) -> io::Result<Option<Self>> {
        let len = file.metadata()?.len();
        if len < self.len || Self::read_at(file, self.len)? != *self {
            return Ok(None);
        }
        let mut end = self.clone();
        let mut reader = BufReader::new(file.take(len - self.len));
        let mut line = Vec::new();
        while end.len < len {
            line.clear();
            if reader.by_ref().take(1024 * 1024).read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
                return Ok(None);
            }
            let Ok(record) = serde_json::from_slice::<Value>(&line) else { return Ok(None) };
            // A notice shown or forgotten changes no message either.
            let harmless = matches!(record["type"].as_str(), Some("ai-title" | "custom-title"))
                || (record["type"] == OWN_TYPE
                    && (matches!(record["op"].as_str(), Some("note" | "told" | "untold"))
                        || !claude_switch_core::transcript::native_record_at(&record, end.len)));
            if !harmless {
                return Ok(None);
            }
            end.advance(&line);
        }
        Ok(Some(end))
    }
}

fn moved() -> io::Error {
    io::Error::other("The session file changed. Reopen the conversation before compacting it.")
}

impl State {
    fn append(&mut self, bytes: &[u8], replacing: bool) -> io::Result<()> {
        if !replacing && let Some(end) = &self.end {
            self.end = end.with_metadata(&mut self.file)?;
        }
        if replacing && self.end.is_none() {
            return Err(moved());
        }
        self.file.write_all(bytes)?;
        self.file.flush()?;
        if let Some(end) = &mut self.end {
            let previous = end.clone();
            end.advance(bytes);
            if replacing && FileEnd::read_at(&mut self.file, end.len)? != *end {
                *end = previous;
                return Err(moved());
            }
        }
        Ok(())
    }
}

impl History {
    /// Opens (or makes) the file and reads the conversation in it. A last line cut short by a crash
    /// is left out; a new record starts on a line of its own after it.
    pub fn open(path: &Path, session_id: &str, cwd: &Path, model: &str) -> io::Result<(History, Conversation)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        let end = FileEnd::read(&mut file)?;
        let (conversation, parent, torn, title, told) = read(&mut file)?;
        let mut state = State { file, parent, end: Some(end), partial_at: None };
        if torn {
            state.append(b"\n", false)?;
        }
        let history = History {
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            state: Mutex::new(state),
            title: Mutex::new(title),
            told: Mutex::new(told),
            redactor: Default::default(),
            #[cfg(any(test, feature = "fake"))]
            broken: Default::default(),
        };
        Ok((history, conversation))
    }

    /// Keeps `key` out of every record written from here on.
    pub fn without_key(mut self, key: &crate::Secret) -> History {
        self.redactor = crate::redact::Redactor::new(key);
        self
    }

    /// Removes the record a failed write left cut short, so that the next starts on a line of its own.
    fn repair(&self, state: &mut State) -> io::Result<()> {
        if let Some(at) = state.partial_at {
            // The append handle cannot truncate on Windows.
            OpenOptions::new().write(true).open(&self.path)?.set_len(at)?;
            state.partial_at = None;
        }
        Ok(())
    }

    /// Writes one record. A replacement (`replacing`) goes only where this instance read the
    /// conversation to; anything else appended since makes it refuse.
    fn write(&self, state: &mut State, mut record: Value, replacing: bool) -> io::Result<()> {
        self.repair(state)?;
        if replacing && state.end.is_none() {
            return Err(moved());
        }
        if !replacing && let Some(end) = &state.end {
            state.end = end.with_metadata(&mut state.file)?;
        }
        #[cfg(any(test, feature = "fake"))]
        let broken = self.broken.lock().unwrap().as_ref().is_some_and(|b| record.to_string().contains(b));
        self.redactor.json(&mut record);
        let mut line = serde_json::to_vec(&record).map_err(io::Error::other)?;
        line.push(b'\n');
        let start = state.file.metadata()?.len();
        #[cfg(any(test, feature = "fake"))]
        if broken {
            state.partial_at = Some(start);
            state.file.write_all(&line[..line.len() / 2])?;
            return Err(io::Error::other("the disk is full"));
        }
        let result = state.file.write_all(&line).and_then(|()| state.file.flush());
        if result.is_err() {
            state.partial_at = Some(start);
            return result;
        }
        if let Some(end) = &mut state.end {
            let previous = end.clone();
            end.advance(&line);
            if replacing && FileEnd::read_at(&mut state.file, end.len)? != *end {
                *end = previous;
                return Err(moved());
            }
        }
        Ok(())
    }

    /// The session's title: a rename's (`custom-title`) before the model's (`ai-title`).
    pub fn title(&self) -> Option<String> {
        self.title.lock().unwrap().clone()
    }

    /// Saves the model's title as Claude Code does, an `ai-title` record: Switch's session reader
    /// shows it, and a rename still comes first.
    pub fn set_title(&self, title: &str) -> io::Result<()> {
        let record = json!({"type": "ai-title", "aiTitle": title, "sessionId": self.session_id});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        self.title.lock().unwrap().get_or_insert_with(|| title.to_owned());
        Ok(())
    }

    /// Whether the notice `key` was shown in this session before.
    pub fn told(&self, key: &str) -> bool {
        self.told.lock().unwrap().iter().any(|k| k == key)
    }

    /// Every notice shown in this session before, by its key.
    pub fn told_keys(&self) -> Vec<String> {
        self.told.lock().unwrap().clone()
    }

    /// Remembers that the notices `keys` were shown.
    pub fn set_told(&self, keys: Vec<String>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let record = json!({"type": OWN_TYPE, "op": "told", "timestamp": now(), "sessionId": self.session_id,
                            "keys": keys});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        self.told.lock().unwrap().extend(keys);
        Ok(())
    }

    /// Forgets that the notices `keys` were shown, so that one that comes again is told again.
    pub fn untold(&self, keys: Vec<String>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let record = json!({"type": OWN_TYPE, "op": "untold", "timestamp": now(), "sessionId": self.session_id,
                            "keys": keys});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        let mut told = self.told.lock().unwrap();
        told.retain(|k| !keys.contains(k));
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a summary can still apply to this instance's conversation. A record this instance
    /// could not finish writing is removed first: the file is judged as this instance left it.
    pub fn is_current(&self) -> io::Result<bool> {
        let mut state = self.state.lock().unwrap();
        self.repair(&mut state)?;
        let Some(end) = &state.end else { return Ok(false) };
        match File::open(&self.path) {
            Ok(mut file) => Ok(end.with_metadata(&mut file)?.is_some()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// One whole message, with the usage of the model call that wrote it, if any.
    pub fn message(&self, message: &Message, usage: Option<&ProviderUsage>) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let uuid = uuid::Uuid::new_v4().to_string();
        let record = self.record(message, usage, &uuid, state.parent.as_deref());
        self.write(&mut state, record, false)?;
        state.parent = Some(uuid);
        Ok(())
    }

    /// A change to messages already written (notes, patches, visibility, a replaced history).
    pub fn change(&self, effect: &ConversationEffect) -> io::Result<()> {
        let change = match effect {
            ConversationEffect::AppendMessage(m) => return self.message(m, None),
            ConversationEffect::ReplaceConversation(c) => json!({"op": "replace", "conversation": c}),
            ConversationEffect::PatchToolRequestMeta { tool_call_id, patch } => {
                json!({"op": "patch", "tool_call_id": tool_call_id, "patch": patch})
            }
            ConversationEffect::SetMessageOperationNote { message_id, operation, key, value } => {
                json!({"op": "note", "message_id": message_id, "operation": operation, "key": key, "value": value})
            }
            ConversationEffect::SetMessageVisibility { message_id, user_visible, agent_visible } => {
                json!({"op": "visibility", "message_id": message_id, "user_visible": user_visible, "agent_visible": agent_visible})
            }
        };
        let mut state = self.state.lock().unwrap();
        let mut record = json!({"type": OWN_TYPE, "timestamp": now(), "sessionId": self.session_id});
        record.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let replacing = matches!(effect, ConversationEffect::ReplaceConversation(_));
        if replacing {
            self.repair(&mut state)?;
            let end = state.end.as_ref().ok_or_else(moved)?;
            let end = end.with_metadata(&mut File::open(&self.path)?)?.ok_or_else(moved)?;
            if FileEnd::read(&mut state.file)? != end {
                return Err(moved());
            }
            // If another append wins the race after the check, replay skips this replacement.
            record["replacesAt"] = json!(end.len);
            state.end = Some(end);
        }
        self.write(&mut state, record, replacing)
    }

    fn record(&self, message: &Message, usage: Option<&ProviderUsage>, uuid: &str, parent: Option<&str>) -> Value {
        let mut native = serde_json::to_value(message).expect("a message serializes");
        let native_obj = native.as_object_mut().unwrap();
        let timestamp = timestamp(message.created);
        let hidden = !message.metadata.user_visible || !message.metadata.agent_visible;
        let error = message.content.iter().any(|c| matches!(c, MessageContent::Error(_)));
        if hidden {
            return json!({"type": OWN_TYPE, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
                          "sessionId": self.session_id, "native": native});
        }
        let mut blocks = Vec::new();
        let mut kept = Vec::new();
        for content in &message.content {
            match claude_block(content) {
                Some(block) => {
                    kept.push(json!({"cc": blocks.len()}));
                    blocks.push(block);
                }
                None => kept.push(serde_json::to_value(content).expect("content serializes")),
            }
        }
        native_obj.insert("content".into(), Value::Array(kept));
        let role = if message.role == Role::Assistant { "assistant" } else { "user" };
        let mut body = json!({"role": role, "content": blocks});
        if error {
            // Claude Code's own shape for a failed call, which its readers skip as an answer.
            let text: Vec<String> =
                message.content.iter().filter_map(|c| c.as_error().map(|e| e.message.clone())).collect();
            body["content"] = json!([{"type": "text", "text": format!("API Error: {}", text.join("\n"))}]);
        }
        if role == "assistant" {
            body["model"] = json!(self.model);
            if let Some(id) = &message.id {
                body["id"] = json!(id);
            }
            if let Some(u) = usage {
                body["usage"] = claude_usage(u);
            }
        }
        let mut record = json!({
            "type": role, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
            "sessionId": self.session_id, "cwd": self.cwd, "isSidechain": false, "userType": "external",
            "version": "claude-switch-native", "message": body, "native": native,
        });
        if error {
            record["isApiErrorMessage"] = json!(true);
        }
        record
    }
}

fn now() -> String {
    timestamp(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
    )
}

/// Seconds since 1970 as Claude Code writes its timestamps (`2026-12-19T00:00:00.000Z`).
/// Unix seconds as Claude Code writes a record's time (`2026-12-19T08:33:20.000Z`).
pub fn timestamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Claude Code counts input without the cached part; oi-kit counts it all.
fn claude_usage(u: &ProviderUsage) -> Value {
    let n = |v: Option<i64>| v.unwrap_or(0).max(0);
    let (read, write) = (n(u.usage.cache_read_input_tokens), n(u.usage.cache_write_input_tokens));
    json!({
        "input_tokens": (n(u.usage.input_tokens) - read - write).max(0),
        "cache_read_input_tokens": read,
        "cache_creation_input_tokens": write,
        "output_tokens": n(u.usage.output_tokens),
    })
}

/// The block in Claude Code's shape, when it has one and maps back to the same content.
fn claude_block(content: &MessageContent) -> Option<Value> {
    match content {
        MessageContent::Text(t) if t.annotations.is_none() && t.meta.is_none() => {
            Some(json!({"type": "text", "text": t.text}))
        }
        MessageContent::Thinking(t) => {
            Some(json!({"type": "thinking", "thinking": t.thinking, "signature": t.signature}))
        }
        MessageContent::RedactedThinking(t) => Some(json!({"type": "redacted_thinking", "data": t.data})),
        // A picture the user sent, as Claude Code writes one (M2 P8).
        MessageContent::Image(i) if i.annotations.is_none() && i.meta.is_none() => {
            Some(json!({"type": "image", "source": {"type": "base64", "media_type": i.mime_type, "data": i.data}}))
        }
        MessageContent::ToolRequest(r) if r.metadata.is_none() && r.tool_meta.is_none() => {
            let call = r.tool_call.as_ref().ok()?;
            if call.meta.is_some() || call.input_responses.is_some() {
                return None;
            }
            Some(json!({"type": "tool_use", "id": r.id, "name": call.name,
                        "input": Value::Object(call.arguments.clone().unwrap_or_default())}))
        }
        MessageContent::ToolResponse(r) if r.metadata.is_none() => {
            let result = r.tool_result.as_ref().ok()?;
            if result.structured_content.is_some() || result.meta.is_some() || result.is_error.is_none() {
                return None;
            }
            let mut parts = Vec::new();
            for c in &result.content {
                let t = c.as_text()?;
                if t.annotations.is_some() || t.meta.is_some() {
                    return None;
                }
                parts.push(json!({"type": "text", "text": t.text}));
            }
            Some(json!({"type": "tool_result", "tool_use_id": r.id, "content": parts, "is_error": result.is_error}))
        }
        _ => None,
    }
}

/// The content block back from Claude Code's shape.
fn from_claude_block(block: &Value) -> Option<MessageContent> {
    let s = |k: &str| block[k].as_str().map(str::to_string);
    Some(match block["type"].as_str()? {
        "text" => MessageContent::text(s("text")?),
        "thinking" => MessageContent::thinking(s("thinking")?, s("signature").unwrap_or_default()),
        "redacted_thinking" => MessageContent::redacted_thinking(s("data")?),
        "image" if block["source"]["type"] == "base64" => {
            let source = &block["source"];
            MessageContent::image(source["data"].as_str()?, source["media_type"].as_str()?)
        }
        "tool_use" => {
            let mut call = CallToolRequestParams::new(s("name")?);
            if let Value::Object(input) = &block["input"] {
                call = call.with_arguments(input.clone());
            }
            MessageContent::tool_request(s("id")?, Ok(call))
        }
        "tool_result" => {
            let parts: Vec<ContentBlock> = block["content"]
                .as_array()?
                .iter()
                .map(|p| p["text"].as_str().map(ContentBlock::text))
                .collect::<Option<_>>()?;
            let result =
                if block["is_error"] == true { CallToolResult::error(parts) } else { CallToolResult::success(parts) };
            MessageContent::tool_response(s("tool_use_id")?, Ok(result))
        }
        _ => return None,
    })
}

/// The message a record holds, or the change it makes.
enum Line {
    Message(Message),
    Change(ConversationEffect),
    Other,
}

fn parse(record: &Value) -> Option<Line> {
    if record["type"] == OWN_TYPE {
        if !record["native"].is_null() {
            return serde_json::from_value(record["native"].clone()).ok().map(Line::Message);
        }
        let s = |k: &str| record[k].as_str().map(str::to_string);
        let change = match record["op"].as_str()? {
            "replace" => {
                ConversationEffect::ReplaceConversation(serde_json::from_value(record["conversation"].clone()).ok()?)
            }
            "patch" => ConversationEffect::PatchToolRequestMeta {
                tool_call_id: s("tool_call_id")?,
                patch: record["patch"].clone(),
            },
            "note" => ConversationEffect::SetMessageOperationNote {
                message_id: s("message_id")?,
                operation: s("operation")?,
                key: s("key")?,
                value: record["value"].clone(),
            },
            "visibility" => ConversationEffect::SetMessageVisibility {
                message_id: s("message_id")?,
                user_visible: record["user_visible"].as_bool()?,
                agent_visible: record["agent_visible"].as_bool()?,
            },
            _ => return Some(Line::Other),
        };
        return Some(Line::Change(change));
    }
    if record["type"] != "user" && record["type"] != "assistant" {
        return Some(Line::Other);
    }
    let mut native = record["native"].as_object()?.clone();
    let blocks = record["message"]["content"].as_array().cloned().unwrap_or_default();
    let error = record["isApiErrorMessage"] == true;
    let content: Vec<Value> = native
        .get("content")?
        .as_array()?
        .iter()
        .map(|c| match c.get("cc").and_then(Value::as_u64) {
            Some(i) if !error => serde_json::to_value(from_claude_block(blocks.get(i as usize)?)?).ok(),
            Some(_) => None,
            None => Some(c.clone()),
        })
        .collect::<Option<_>>()?;
    native.insert("content".into(), Value::Array(content));
    serde_json::from_value(Value::Object(native)).ok().map(Line::Message)
}

/// What a session's file holds: the conversation, the last record's uuid, whether the file ends in
/// a line cut short, the title, and the notices shown before.
type Contents = (Conversation, Option<String>, bool, Option<String>, Vec<String>);

/// Reads every whole record.
fn read(file: &mut File) -> io::Result<Contents> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    let mut torn = false;
    let (mut custom, mut ai) = (None, None);
    let mut told = Vec::new();
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        line.clear();
        let start = offset;
        offset += reader.read_until(b'\n', &mut line)? as u64;
        if offset == start {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            if !complete {
                torn = true;
            }
            continue;
        };
        if !complete {
            // Whole JSON but no line end: still a record, the next one needs its own line.
            torn = true;
        }
        if !claude_switch_core::transcript::native_record_at(&record, start) {
            continue;
        }
        if let Some(uuid) = record["uuid"].as_str() {
            parent = Some(uuid.to_string());
        }
        match (record["type"].as_str(), record["customTitle"].as_str(), record["aiTitle"].as_str()) {
            (Some("custom-title"), Some(t), _) => custom = Some(t.to_owned()),
            (Some("ai-title"), _, Some(t)) => ai = Some(t.to_owned()),
            _ => {}
        }
        if record["type"] == OWN_TYPE && record["op"] == "told" {
            told.extend(record["keys"].as_array().into_iter().flatten().filter_map(|k| Some(k.as_str()?.to_owned())));
        }
        if record["type"] == OWN_TYPE && record["op"] == "untold" {
            let passed: Vec<&str> =
                record["keys"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
            told.retain(|k| !passed.contains(&k.as_str()));
        }
        match parse(&record) {
            Some(Line::Message(m)) => conversation.push(m),
            Some(Line::Change(effect)) => crate::store::apply(&mut conversation, &effect),
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    Ok((conversation, parent, torn, custom.or(ai), told))
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn a_failed_notice_append_is_retried_and_survives_reopening() {
        let path = std::env::temp_dir().join(format!("cs-history-told-{}.jsonl", uuid::Uuid::new_v4()));
        let cwd = path.parent().unwrap();
        let key = "cut AGENTS.md";
        let (history, _) = History::open(&path, "notice", cwd, "model").unwrap();
        *history.broken.lock().unwrap() = Some(key.into());
        assert!(history.set_told(vec![key.into()]).is_err());
        assert!(!history.told(key));
        *history.broken.lock().unwrap() = None;
        history.set_told(vec![key.into()]).unwrap();
        drop(history);
        let (history, _) = History::open(&path, "notice", cwd, "model").unwrap();
        assert!(history.told(key));
        drop(history);
        std::fs::remove_file(path).unwrap();
    }

    /// A notice whose state passed is forgotten for good, also in the file: told again when it comes back.
    #[test]
    fn a_notice_that_passed_is_not_told_after_reopening() {
        let path = std::env::temp_dir().join(format!("cs-history-untold-{}.jsonl", uuid::Uuid::new_v4()));
        let cwd = path.parent().unwrap();
        let (passed, kept) = ("left-out AGENTS.md", "unreadable CLAUDE.md");
        let (history, _) = History::open(&path, "notice", cwd, "model").unwrap();
        history.set_told(vec![passed.into(), kept.into()]).unwrap();
        assert_eq!(history.told_keys(), [passed, kept]);
        history.untold(vec![passed.into()]).unwrap();
        assert!(!history.told(passed) && history.told(kept));
        drop(history);
        let (history, _) = History::open(&path, "notice", cwd, "model").unwrap();
        assert!(!history.told(passed) && history.told(kept), "the file remembers what was forgotten");
        drop(history);
        std::fs::remove_file(path).unwrap();
    }
}
