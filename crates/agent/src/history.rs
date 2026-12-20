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
    pub(crate) calls: [u32; 4],
    pub(crate) stopped: std::collections::HashSet<String>,
    path: PathBuf,
    session_id: String,
    cwd: String,
    model: String,
    state: Mutex<State>,
    title: Mutex<Option<String>>,
    /// Takes the endpoint's key out of whatever is written (an error text may repeat it).
    redactor: crate::redact::Redactor,
    /// Writing a record that holds this fails, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) broken: Mutex<Option<String>>,
}

struct Verification {
    modified: std::time::SystemTime,
    matches: std::sync::Arc<std::sync::OnceLock<bool>>,
}

struct State {
    modified: Option<std::time::SystemTime>,
    verification: Option<Verification>,
    digest: ring::digest::Context,
    file: File,
    parent: Option<String>,
    /// Where to remove a partially written record before trying another append.
    partial_at: Option<u64>,
    end: Option<FileEnd>,
}

// Same writer protocol as native/tool-upgrades (#173). Keep the lock across model changes.
pub(crate) fn writer(path: &Path) -> io::Result<std::sync::Arc<File>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    lock_writer(&file)?;
    Ok(std::sync::Arc::new(file))
}
fn writer_busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "This session is open for writing elsewhere.")
}

#[cfg(not(windows))]
fn lock_writer(file: &File) -> io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(writer_busy()),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(windows)]
fn lock_writer(file: &File) -> io::Result<()> {
    // Lock a byte far beyond EOF so transcript readers can still read normal records.
    lock_writer_at(file, 1 << 62)
}

#[cfg(windows)]
fn lock_writer_at(file: &File, offset: u64) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
    let mut at = OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 { Offset: offset as u32, OffsetHigh: (offset >> 32) as u32 },
        },
        ..OVERLAPPED::default()
    };
    // SAFETY: the file handle is live, synchronous, and owns the lock until it closes.
    if unsafe {
        LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut at)
    } != 0
    {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) { Err(writer_busy()) } else { Err(error) }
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
            let harmless = matches!(record["type"].as_str(), Some("ai-title" | "custom-title"))
                || (record["type"] == OWN_TYPE
                    && (record["op"] == "note" || !claude_switch_core::transcript::native_record_at(&record, end.len)));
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

impl History {
    // A different length or tail is conclusive. A changed timestamp alone
    // needs a full comparison. Never read the body or wait for it here.
    pub(crate) fn current(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(end) = state.end.as_ref() else { return false };
        let Ok(mut file) = File::open(&self.path) else { return false };
        let Ok(modified) = file.metadata().and_then(|m| m.modified()) else { return false };
        if FileEnd::read(&mut file).as_ref().ok() != Some(end) {
            return false;
        }
        if state.modified == Some(modified) {
            return true;
        }
        if let Some(check) = &state.verification
            && check.modified == modified
        {
            return check.matches.get() == Some(&true);
        }
        let expected = state.digest.clone().finish();
        let check = Verification { modified, matches: Default::default() };
        let result = check.matches.clone();
        state.verification = Some(check);
        crate::runtime::get().spawn_blocking(move || {
            let matches = (|| -> io::Result<bool> {
                file.rewind()?;
                let mut actual = ring::digest::Context::new(&ring::digest::SHA256);
                let mut buf = [0; 32768];
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    actual.update(&buf[..n]);
                }
                Ok(file.metadata()?.modified()? == modified && actual.finish().as_ref() == expected.as_ref())
            })();
            let _ = result.set(matches.unwrap_or(false));
        });
        false
    }

    /// Opens (or makes) the file and reads the conversation in it. A last line cut short by a crash
    /// is left out; a new record starts on a line of its own after it.
    pub fn open(path: &Path, session_id: &str, cwd: &Path, model: &str) -> io::Result<(History, Conversation)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        let end = FileEnd::read(&mut file)?;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut stopped = Default::default();
        let mut calls = [0; 4];
        let (conversation, parent, torn, title) = read(&mut file, &mut digest, &mut stopped, &mut calls)?;
        if torn {
            file.write_all(b"\n")?;
            digest.update(b"\n");
        }
        let history = History {
            calls,
            stopped,
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            state: Mutex::new(State {
                digest,
                modified: file.metadata()?.modified().ok(),
                verification: None,
                file,
                parent,
                partial_at: None,
                end: Some(if torn { FileEnd::read(&mut File::open(path)?)? } else { end }),
            }),
            title: Mutex::new(title),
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

    fn write(&self, state: &mut State, mut record: Value) -> io::Result<()> {
        if let Some(at) = state.partial_at {
            // The append handle cannot truncate on Windows.
            OpenOptions::new().write(true).open(&self.path)?.set_len(at)?;
            state.partial_at = None;
        }
        #[cfg(any(test, feature = "fake"))]
        let broken = self.broken.lock().unwrap().as_ref().is_some_and(|b| record.to_string().contains(b));
        self.redactor.json(&mut record);
        let mut line = serde_json::to_vec(&record).map_err(io::Error::other)?;
        line.push(b'\n');
        if let Some(end) = &state.end {
            state.end = end.with_metadata(&mut state.file)?;
        }
        let replacing = record["op"] == "replace";
        if replacing && state.end.is_none() {
            return Err(moved());
        }
        let start = state.file.metadata()?.len();
        #[cfg(any(test, feature = "fake"))]
        if broken {
            state.partial_at = Some(start);
            state.file.write_all(&line[..line.len() / 2])?;
            return Err(io::Error::other("the disk is full"));
        }
        let result = state.file.write_all(&line).and_then(|()| state.file.flush());
        if result.is_ok() {
            state.modified = state.file.metadata().and_then(|m| m.modified()).ok();
            state.verification = None;
            state.digest.update(&line);
            if let Some(end) = &mut state.end {
                end.advance(&line);
                if replacing && FileEnd::read_at(&mut state.file, end.len)? != *end {
                    state.end = None;
                    return Err(moved());
                }
            }
        } else {
            state.partial_at = Some(start);
        }
        result
    }

    pub(crate) fn save_calls(&self, counts: [u32; 4]) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let record = json!({"type":"native-budget","calls":counts.into_iter().map(u64::from).sum::<u64>(),"counts":counts,"parentUuid":state.parent});
        self.write(&mut state, record)
    }

    pub(crate) fn stopped_agents(&self, ids: Vec<String>) -> io::Result<()> {
        self.write(&mut self.state.lock().unwrap(), json!({"type":"native-stopped","agents":ids}))
    }

    /// The session's title: a rename's (`custom-title`) before the model's (`ai-title`).
    pub fn title(&self) -> Option<String> {
        self.title.lock().unwrap().clone()
    }

    /// Saves the model's title as Claude Code does, an `ai-title` record: Switch's session reader
    /// shows it, and a rename still comes first.
    pub fn set_title(&self, title: &str) -> io::Result<()> {
        let record = json!({"type": "ai-title", "aiTitle": title, "sessionId": self.session_id});
        self.write(&mut self.state.lock().unwrap(), record)?;
        self.title.lock().unwrap().get_or_insert_with(|| title.to_owned());
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a summary can still apply to this instance's conversation.
    pub fn is_current(&self) -> io::Result<bool> {
        let state = self.state.lock().unwrap();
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
        self.write(&mut state, record)?;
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
            let end = state.end.as_ref().ok_or_else(moved)?;
            let end = end.with_metadata(&mut File::open(&self.path)?)?.ok_or_else(moved)?;
            if FileEnd::read(&mut state.file)? != end {
                return Err(moved());
            }
            // If another append wins the race after the check, replay skips this replacement.
            record["replacesAt"] = json!(end.len);
            state.end = Some(end);
        }
        self.write(&mut state, record)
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
        if crate::news::shown(message).is_some() {
            // As Claude Code marks one: Switch's readers do not take it for the user's words.
            record["origin"] = json!({"kind": "task-notification"});
        }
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

/// Reads every whole record. Returns the conversation, the last record's uuid, and whether the
/// file ends in a line cut short.
fn read(
    file: &mut File,
    digest: &mut ring::digest::Context,
    stopped: &mut std::collections::HashSet<String>,
    calls: &mut [u32; 4],
) -> io::Result<(Conversation, Option<String>, bool, Option<String>)> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    let mut torn = false;
    let (mut custom, mut ai) = (None, None);
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        line.clear();
        let start = offset;
        offset += reader.read_until(b'\n', &mut line)? as u64;
        if offset == start {
            break;
        }
        digest.update(&line);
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
        if record["type"] == "native-budget"
            && let Some(n) = record["calls"].as_u64()
        {
            *calls =
                serde_json::from_value(record["counts"].clone()).unwrap_or([n.min(u32::MAX as u64) as u32, 0, 0, 0]);
        }
        if record["type"] == "native-stopped" {
            stopped
                .extend(record["agents"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(uuid) = record["uuid"].as_str() {
            parent = Some(uuid.to_string());
        }
        match (record["type"].as_str(), record["customTitle"].as_str(), record["aiTitle"].as_str()) {
            (Some("custom-title"), Some(t), _) => custom = Some(t.to_owned()),
            (Some("ai-title"), _, Some(t)) => ai = Some(t.to_owned()),
            _ => {}
        }
        match parse(&record) {
            Some(Line::Message(m)) => conversation.push(m),
            Some(Line::Change(effect)) => crate::store::apply(&mut conversation, &effect),
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    Ok((conversation, parent, torn, custom.or(ai)))
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    #[test]
    fn unchanged_checks_skip_the_body_and_a_rewrite_before_the_tail_is_verified_off_thread() {
        let path = std::env::temp_dir().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut data = vec![b' '; 1024 * 128];
        data.push(b'\n');
        std::fs::write(&path, &data).unwrap();
        let (h, _) = History::open(&path, "s", path.parent().unwrap(), "m").unwrap();
        for _ in 0..10 {
            assert!(h.current());
        }
        assert!(h.state.lock().unwrap().verification.is_none());
        for changed in [false, true] {
            if changed {
                data[0] = b'x';
            }
            std::fs::write(&path, &data).unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH
                        + std::time::Duration::from_secs(if changed { 1700000001 } else { 1700000000 }),
                )
                .unwrap();
            assert!(!h.current());
            let result = h.state.lock().unwrap().verification.as_ref().unwrap().matches.clone();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while result.get().is_none() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(h.current(), !changed);
        }
    }
}
