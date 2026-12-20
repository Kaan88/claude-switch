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
const FORK_PREFIX: &str = "fork-prefix";

pub(crate) fn mark_fork_prefix(conversation: &mut Conversation) {
    for message in conversation.messages_mut() {
        if let Some(inference) = &mut message.metadata.inference {
            inference.provider_session_id = None;
        }
        message.metadata.set_operation_note(FORK_PREFIX, "inherited", json!(true));
    }
}

pub(crate) fn inherited(message: &Message) -> bool {
    message.metadata.operation_note(FORK_PREFIX, "inherited").and_then(Value::as_bool) == Some(true)
}

pub struct History {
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

struct State {
    file: File,
    parent: Option<String>,
    /// Where to remove a partially written record before trying another append.
    partial_at: Option<u64>,
}

impl History {
    /// Copies the journal up to the selected prompt, using the history as it was when that
    /// prompt arrived. A later compaction or undo must not rewrite the new session's prefix.
    pub fn fork_before(source: &Path, target: &Path, session: &str, prompt: &str) -> io::Result<()> {
        let mut input = BufReader::new(File::open(source)?);
        let dir = target.parent().ok_or_else(|| io::Error::other("The fork has no history folder."))?;
        std::fs::create_dir_all(dir)?;
        let temporary = dir.join(format!(".fork-{}.tmp", uuid::Uuid::new_v4()));
        let mut output = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let result = (|| {
            let mut line = Vec::new();
            loop {
                line.clear();
                if input.read_until(b'\n', &mut line)? == 0 {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "The prompt is no longer in the journal."));
                }
                let Ok(mut record) = serde_json::from_slice::<Value>(&line) else { continue };
                let kind = record["type"].as_str();
                if kind == Some("user") && record["native"]["id"].as_str() == Some(prompt) {
                    break;
                }
                if !matches!(kind, Some("user" | "assistant" | OWN_TYPE)) {
                    continue;
                }
                record["sessionId"] = json!(session);
                serde_json::to_writer(&mut output, &record).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
            }
            serde_json::to_writer(&mut output, &json!({"type": OWN_TYPE, "op": FORK_PREFIX, "sessionId": session}))
                .map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            output.sync_all()
        })();
        drop(output);
        // Publish only a complete fork, and refuse a destination already claimed by another tab.
        let result = result.and_then(|()| std::fs::hard_link(&temporary, target));
        let _ = std::fs::remove_file(temporary);
        result
    }

    /// Opens (or makes) the file and reads the conversation in it. A last line cut short by a crash
    /// is left out; a new record starts on a line of its own after it.
    pub fn open(path: &Path, session_id: &str, cwd: &Path, model: &str) -> io::Result<(History, Conversation)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        let (conversation, parent, torn, title) = read(&mut file)?;
        if torn {
            file.write_all(b"\n")?;
        }
        let history = History {
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            state: Mutex::new(State { file, parent, partial_at: None }),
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
        }
        result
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
    ForkPrefix,
    Other,
}

fn parse(record: &Value) -> Option<Line> {
    if record["type"] == OWN_TYPE {
        if !record["native"].is_null() {
            return serde_json::from_value(record["native"].clone()).ok().map(Line::Message);
        }
        let s = |k: &str| record[k].as_str().map(str::to_string);
        let change = match record["op"].as_str()? {
            FORK_PREFIX => return Some(Line::ForkPrefix),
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
fn read(file: &mut File) -> io::Result<(Conversation, Option<String>, bool, Option<String>)> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    let mut torn = false;
    let (mut custom, mut ai) = (None, None);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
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
            Some(Line::ForkPrefix) => mark_fork_prefix(&mut conversation),
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    Ok((conversation, parent, torn, custom.or(ai)))
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    #[test]
    fn a_fork_restores_the_context_at_the_prompt_even_after_compaction() {
        let dir = std::env::temp_dir().join(format!("cs-fork-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let before = dir.join("before.jsonl");
        let after = dir.join("after.jsonl");
        let (source, _) = History::open(&original, "original", &dir, "test").unwrap();
        let mut first = Message::user().with_text("First question");
        first.id = Some("one".into());
        let mut reply = Message::assistant().with_text("First answer");
        reply.metadata.inference = Some(oi_kit_provider_types::conversation::message::InferenceMetadata {
            provider: "fixture".into(),
            requested_model: "test".into(),
            resolved_model: None,
            provider_session_id: Some("original-provider-process".into()),
        });
        let mut second = Message::user().with_text("Second question");
        second.id = Some("two".into());
        for message in [&first, &reply, &second] {
            source.message(message, None).unwrap();
        }
        let compacted = crate::compaction::compacted(&[first, reply, second], "Earlier summary");
        source.change(&ConversationEffect::ReplaceConversation(compacted)).unwrap();
        let mut third = Message::user().with_text("Third question");
        third.id = Some("three".into());
        source.message(&third, None).unwrap();

        let original_bytes = std::fs::read(&original).unwrap();
        History::fork_before(&original, &before, "before", "two").unwrap();
        History::fork_before(&original, &after, "after", "three").unwrap();
        assert!(std::fs::read_to_string(&before).unwrap().contains("\"sessionId\":\"before\""));
        let (fork, prefix) = History::open(&before, "before", &dir, "test").unwrap();
        assert_eq!(prefix.messages().len(), 2);
        assert_eq!(prefix.messages()[1].as_concat_text(), "First answer");
        assert!(prefix.messages().iter().all(|m| m.metadata.agent_visible));
        assert!(prefix.messages().iter().all(inherited));
        assert!(prefix.messages()[1].metadata.inference.as_ref().unwrap().provider_session_id.is_none());
        let (after_fork, prefix) = History::open(&after, "after", &dir, "test").unwrap();
        assert!(prefix.messages().iter().any(|m| m.is_compaction_summary()));
        assert!(prefix.messages().iter().all(|m| m.id.as_deref() != Some("three")));
        assert!(History::fork_before(&original, &before, "ignored", "one").is_err());
        assert!(std::fs::read(&original).unwrap() == original_bytes);
        drop((source, fork, after_fork));
        for file in [original, before, after] {
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
