//! The lines of Claude Code's JSON mode, both ways. One JSON object per line.
//!
//! Parsed by hand from [`serde_json::Value`], tolerant by rule (docs/JSON-MODE.md, "Wire types"):
//! an unknown type is [`Incoming::Unknown`] and is ignored; an unknown field is ignored; a known
//! type without a field Chat needs is [`Incoming::Malformed`], which is never read as good news.
//! Key order means nothing. A request from the CLI ([`Incoming::Ask`], [`Incoming::Request`]) is
//! never ignored: it waits for an answer.
//!
//! What every shape looks like was recorded from Claude Code 2.1.333 through Switch's own launch
//! (`tools/screen-recorder/stream`, fixtures in `crates/stream/fixtures`).

use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

/// JSON kept as it came (a permission request's input, a suggestion), to be sent back unchanged.
#[derive(Debug, Clone)]
pub struct Raw(Box<RawValue>);

impl Raw {
    pub fn get(&self) -> &str {
        self.0.get()
    }

    /// From JSON text; `None` when it is not JSON.
    pub fn from_text(text: &str) -> Option<Raw> {
        RawValue::from_string(text.to_owned()).ok().map(Raw)
    }

    pub fn value(&self) -> Value {
        serde_json::from_str(self.get()).unwrap_or(Value::Null)
    }
}

impl PartialEq for Raw {
    fn eq(&self, other: &Raw) -> bool {
        self.get() == other.get()
    }
}

/// A line from the CLI's stdout, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// `system/init`: the facts of the session. It comes with every turn, not once.
    Init(Init),
    /// `system/status`: `requesting`, `compacting` or none, and the permission mode.
    Status(Status),
    /// `assistant`: a message of the model (one per content block as it is written).
    Assistant(Note),
    /// `user`: tool results, local command output, a subagent's prompt. Pokes the reader only.
    User(UserNote),
    /// `result`: a turn ended.
    Result(TurnResult),
    /// `conversation_reset`: `/clear`, a plan approved with a clean context, and others. The
    /// session id changes; the new one comes with the next `system/init`.
    Reset(Reset),
    /// `command_lifecycle`: what became of a message the host wrote (or one from elsewhere).
    Lifecycle(Lifecycle),
    /// `system/compact_boundary`: the conversation was compacted.
    Compacted,
    /// The session's title changed (`/rename`, `rename_session`, or Claude Code's own).
    TitleChanged(String),
    /// `prompt_suggestion`: Claude Code's guess at the next prompt, after a turn's `result`, only
    /// with `--prompt-suggestions` (recorded with 2.1.333). Shown, never sent by itself.
    Suggestion(String),
    /// `system/background_tasks_changed`.
    TasksChanged,
    /// `system/task_started`, `task_progress`, `task_notification` and others of a task.
    Task(TaskNote),
    /// `system/api_retry`.
    ApiRetry {
        attempt: u32,
    },
    /// `rate_limit_event`: the reset (Unix seconds) when its status is `rejected` (the usage
    /// limit stopped the run), `None` for any other status.
    RateLimit {
        rejected_until: Option<i64>,
        /// `rateLimitType` (`five_hour`, `seven_day`, …).
        kind: Option<String>,
    },
    /// `system/local_command`: output of a local command such as `/context`.
    /// With the "Set model to …" line its output holds, if any.
    LocalCommand(Option<String>),
    /// Lines that change nothing shown: `system/thinking_tokens`,
    /// `keep_alive`, `stream_event`, `system/hook_*`.
    Quiet,
    /// `control_request` `can_use_tool`: may this tool run? Waits for an answer.
    Ask(Box<Ask>),
    /// Any other `control_request` from the CLI. Waits for an answer.
    Request {
        request_id: String,
        subtype: String,
        server: Option<String>,
    },
    /// `control_cancel_request`: the CLI no longer waits for this request's answer.
    CancelAsk {
        request_id: String,
    },
    /// `control_response` to a request of the host's.
    Reply(Reply),
    Unknown {
        name: String,
    },
    Malformed {
        name: String,
        why: &'static str,
    },
}

impl Incoming {
    /// The line's name for the protocol log: `system/init`, `control_request/can_use_tool`.
    pub fn name(&self) -> String {
        match self {
            Incoming::Init(_) => "system/init".into(),
            Incoming::Status(_) => "system/status".into(),
            Incoming::Assistant(_) => "assistant".into(),
            Incoming::User(_) => "user".into(),
            Incoming::Result(r) => format!("result/{}", r.subtype),
            Incoming::Reset(_) => "conversation_reset".into(),
            Incoming::Lifecycle(l) => format!("command_lifecycle/{}", l.state),
            Incoming::Compacted => "system/compact_boundary".into(),
            Incoming::TitleChanged(_) => "session_title_changed".into(),
            Incoming::Suggestion(_) => "prompt_suggestion".into(),
            Incoming::TasksChanged => "system/background_tasks_changed".into(),
            Incoming::Task(t) => format!("system/{}", t.subtype),
            Incoming::ApiRetry { .. } => "system/api_retry".into(),
            Incoming::RateLimit { .. } => "rate_limit_event".into(),
            Incoming::LocalCommand(_) => "system/local_command".into(),
            Incoming::Quiet => "quiet".into(),
            Incoming::Ask(_) => "control_request/can_use_tool".into(),
            Incoming::Request { subtype, .. } => format!("control_request/{subtype}"),
            Incoming::CancelAsk { .. } => "control_cancel_request".into(),
            Incoming::Reply(r) => format!("control_response/{}", if r.result.is_ok() { "success" } else { "error" }),
            Incoming::Unknown { name } | Incoming::Malformed { name, .. } => name.clone(),
        }
    }

    /// The session the line names, for the lines that name one (every kind but the control ones).
    pub fn session(&self) -> Option<&str> {
        match self {
            Incoming::Init(i) => Some(&i.session_id),
            Incoming::Assistant(n) => n.session_id.as_deref(),
            Incoming::Result(r) => r.session_id.as_deref(),
            Incoming::Reset(r) => r.session_id.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Init {
    pub session_id: String,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub version: Option<String>,
    pub cwd: Option<String>,
    pub slash_commands: Vec<String>,
    pub terminal_slash_commands: Vec<String>,
    pub capabilities: Vec<String>,
    /// `(name, status)`: `connected`, `pending`, `failed`, `needs-auth`.
    pub mcp_servers: Vec<(String, String)>,
    /// The host's messages this turn answers (empty for a turn that started by itself).
    pub user_message_uuids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub status: Option<String>,
    pub permission_mode: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Note {
    pub session_id: Option<String>,
    /// The API message id; one message can come as several lines.
    pub message_id: Option<String>,
    /// Set when a subagent wrote it.
    pub parent_tool_use_id: Option<String>,
    /// `text`, `thinking`, `tool_use`, ...
    pub blocks: Vec<String>,
    /// `(id, name)` of each `tool_use` block.
    pub tool_uses: Vec<(String, String)>,
    pub user_message_uuids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserNote {
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub is_replay: bool,
    pub mcp_start: bool,
    /// The "Set model to …" line of a local command's output (`/model` typed or sent).
    pub model_set: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnResult {
    pub session_id: Option<String>,
    /// `success`, `error_during_execution`, `error_max_turns`, ...
    pub subtype: String,
    pub is_error: bool,
    /// `completed`, `aborted_tools`, `aborted_streaming`, ...
    pub terminal_reason: Option<String>,
    /// The host's messages this turn answered.
    pub user_message_uuids: Vec<String>,
    pub queued_turn_count: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reset {
    /// The old session (the reset line still names it).
    pub session_id: Option<String>,
    /// `clear`, `plan_mode_exit`, `fresh_session`, `onboarding`.
    pub trigger: Option<String>,
    /// Not the new session id (seen: 2.1.333).
    pub new_conversation_id: Option<String>,
    /// The host's message that caused it (`/clear`).
    pub user_message_uuid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lifecycle {
    /// The message's uuid: the host's own, or one of a message from elsewhere (another session).
    pub command_uuid: String,
    /// `queued`, `started`, `completed`, `cancelled`, `discarded`, `refused`, ...
    pub state: String,
}

impl Lifecycle {
    /// The message is done with, one way or another.
    pub fn is_final(&self) -> bool {
        matches!(self.state.as_str(), "completed" | "cancelled" | "discarded" | "refused" | "failed")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskNote {
    pub subtype: String,
    pub backgrounded: bool,
    pub task_id: Option<String>,
    /// `local_bash`, `local_agent`, ...
    pub task_type: Option<String>,
    pub status: Option<String>,
}

/// A permission request (`can_use_tool`).
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub request_id: String,
    pub tool: String,
    pub display: Option<String>,
    pub title: Option<String>,
    /// As received; sent back unchanged on Allow.
    pub input: Raw,
    pub tool_use_id: Option<String>,
    pub description: Option<String>,
    pub suggestions: Vec<Suggestion>,
    pub blocked_path: Option<String>,
    /// Set when a subagent asks.
    pub agent_id: Option<String>,
    /// `requires_user_interaction` (questions): never answered by a rule.
    pub needs_user: bool,
    pub reason: Option<String>,
    pub mcp_server: Option<String>,
    /// Set when the request could not be read (why): the card offers only Deny.
    pub unreadable: Option<&'static str>,
}

impl Ask {
    /// A request whose id was read but not the rest.
    pub fn unreadable(request_id: String, why: &'static str) -> Ask {
        Ask {
            request_id,
            tool: String::new(),
            display: None,
            title: None,
            input: Raw::from_text("{}").expect("JSON"),
            tool_use_id: None,
            description: None,
            suggestions: Vec::new(),
            blocked_path: None,
            agent_id: None,
            needs_user: false,
            reason: None,
            mcp_server: None,
            unreadable: Some(why),
        }
    }

    /// The input as a value, for drawing the card.
    pub fn input_value(&self) -> Value {
        self.input.value()
    }
}

/// A `permission_suggestions` entry. `raw` is what is sent back when the user picks it.
#[derive(Debug, Clone, PartialEq)]
pub enum Suggestion {
    SetMode {
        mode: String,
        destination: String,
        raw: Raw,
    },
    AddRules {
        rules: Vec<(String, Option<String>)>,
        behavior: String,
        destination: String,
        raw: Raw,
    },
    AddDirectories {
        directories: Vec<String>,
        destination: String,
        raw: Raw,
    },
    /// Not understood: never offered.
    Other {
        raw: Raw,
    },
}

impl Suggestion {
    pub fn raw(&self) -> &Raw {
        match self {
            Suggestion::SetMode { raw, .. }
            | Suggestion::AddRules { raw, .. }
            | Suggestion::AddDirectories { raw, .. }
            | Suggestion::Other { raw } => raw,
        }
    }
}

/// A `control_response` to a request of the host's.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub request_id: String,
    /// The `response` object, or the error text.
    pub result: Result<Value, String>,
    /// An error reply's `error_code` (`auto_mode_settings`: Auto is off in the settings).
    pub error_code: Option<String>,
}

/// A line to the CLI's stdin.
#[derive(Debug, Clone, PartialEq)]
pub enum Outgoing {
    /// A user message; the host makes the uuid.
    Say {
        uuid: String,
        content: Content,
        /// Long pastes the text holds, each as it stands there: Claude Code records each in
        /// `<pasted_content>` tags in place, as it does a paste into its terminal input
        /// (`inline_pastes`, 2.1.346, seen).
        pastes: Vec<String>,
    },
    Request {
        request_id: String,
        body: Request,
    },
    /// The answer to an [`Ask`].
    Answer {
        request_id: String,
        answer: Answer,
    },
    /// The answer to a [`Incoming::Request`] the host cannot handle.
    Refuse {
        request_id: String,
        how: Refusal,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    /// A picture, base64 already.
    Image {
        media_type: String,
        data: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Declares only `perTaskStopAffordance`: no hooks, no MCP servers, no dialog kinds.
    Initialize,
    /// Stop. `turn` names the messages of the turn it is for (one to eight), so a Stop cannot hit
    /// the next turn.
    Interrupt {
        turn: Vec<String>,
        spare_background: bool,
        cancel_queued: bool,
    },
    /// Send now on a waiting message.
    SendNow {
        message_uuid: String,
    },
    CancelMessage {
        message_uuid: String,
    },
    StopTask {
        task_id: String,
    },
    /// Ctrl+B: the foreground task of this tool call (all of them without one) to the background.
    BackgroundTasks {
        tool_use_id: Option<String>,
    },
    SetPermissionMode {
        mode: String,
    },
    /// `None`: the default model.
    SetModel {
        model: Option<String>,
    },
    RenameSession {
        title: String,
    },
    McpStatus,
    /// The session's settings as Claude Code applies them (`get_settings`, recorded with 2.1.333):
    /// its reply's `applied` says whether Ultracode is in effect and can be turned on.
    GetSettings,
    /// The files Claude Code changed since this user message, back as they were before it
    /// (`rewind_files`, public). `dry_run`: only what would change. Needs file checkpointing,
    /// which a stream process has only with `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`.
    RewindFiles {
        user_message_id: String,
        dry_run: bool,
    },
    /// The conversation back to before this user message, in the running process
    /// (`rewind_conversation`, internal; recorded with 2.1.333). `last_seen` is the newest user
    /// message the host has shown: Claude Code refuses when it holds a later one.
    RewindConversation {
        target: String,
        last_seen: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// Declined during tab teardown. Claude Code gets the same answer as a plain No.
    TabClosed,
    /// `input` unchanged (or a question's input with its answers); `grant`: the suggestions picked.
    Allow {
        input: Raw,
        grant: Vec<Raw>,
    },
    Deny {
        message: String,
        interrupt: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// An MCP server's question (`elicitation`), declined.
    Decline,
    /// Anything else Chat cannot answer.
    Unsupported,
}

/// What the terminal's "No" sends as the tool's result (seen: 2.1.333, the terminal and the stream
/// write the same records with it: `toolDenialKind` `user-rejected`, then "[Request interrupted
/// by user for tool use]"). A plain Deny sends exactly this, with `interrupt` (owner, Q11).
/// Standard base64 with padding, for a picture's bytes in an image block.
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(ABC[(n >> 18) as usize & 63] as char);
        out.push(ABC[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ABC[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ABC[n as usize & 63] as char } else { '=' });
    }
    out
}

pub const TERMINAL_NO: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.";

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn texts(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// The host's messages a line names: `user_message_uuids`, else `user_message_uuid`.
fn message_uuids(v: &Value) -> Vec<String> {
    let list = texts(v, "user_message_uuids");
    if !list.is_empty() {
        return list;
    }
    text(v, "user_message_uuid").into_iter().collect()
}

fn raw(v: &Value) -> Raw {
    Raw(serde_json::value::to_raw_value(v)
        .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("null is JSON")))
}

/// Reads one line. Never fails: what cannot be read is [`Incoming::Malformed`] or
/// [`Incoming::Unknown`].
/// The last "Set model to …" line inside a `<local-command-stdout>` of `content` (a string),
/// without terminal escapes: how `/model` answers, in a replayed user record or a local command.
fn model_set(content: &Value) -> Option<String> {
    const OPEN: &str = "<local-command-stdout>";
    // Only a record that is a command's output, never a message quoting one.
    let text = content.as_str().filter(|t| t.trim_start().starts_with(OPEN))?;
    let mut found = None;
    for (at, _) in text.match_indices(OPEN) {
        let rest = &text[at + OPEN.len()..];
        let output = rest.find("</local-command-stdout>").map_or(rest, |end| &rest[..end]);
        for line in output.lines() {
            let line = without_escapes(line);
            let line = line.trim();
            if line.starts_with("Set model to ") && line.len() <= 200 {
                found = Some(line.to_owned());
            }
        }
    }
    found
}

/// `text` without CSI escape sequences (the CLI colors its command output).
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

pub fn parse(line: &str) -> Incoming {
    let v: Value = match serde_json::from_str(line.trim_end()) {
        Ok(v @ Value::Object(_)) => v,
        _ => return Incoming::Malformed { name: "(not a JSON object)".into(), why: "not a JSON object" },
    };
    let Some(kind) = v.get("type").and_then(Value::as_str) else {
        return Incoming::Malformed { name: "(no type)".into(), why: "no type" };
    };
    match kind {
        "system" => system(&v),
        "assistant" => assistant(&v),
        "user" => Incoming::User(UserNote {
            session_id: text(&v, "session_id"),
            parent_tool_use_id: text(&v, "parent_tool_use_id"),
            is_replay: v.get("isReplay").and_then(Value::as_bool).unwrap_or(false),
            mcp_start: v["message"]["content"].as_array().is_some_and(|blocks| blocks.iter().any(is_mcp_start_result)),
            model_set: model_set(&v["message"]["content"]),
        }),
        "result" => turn_result(&v),
        "conversation_reset" => Incoming::Reset(Reset {
            session_id: text(&v, "session_id"),
            trigger: text(&v, "trigger"),
            new_conversation_id: text(&v, "new_conversation_id"),
            user_message_uuid: text(&v, "user_message_uuid"),
        }),
        "command_lifecycle" => match (text(&v, "command_uuid"), text(&v, "state")) {
            (Some(command_uuid), Some(state)) => Incoming::Lifecycle(Lifecycle { command_uuid, state }),
            _ => Incoming::Malformed { name: "command_lifecycle".into(), why: "no command_uuid or state" },
        },
        "session_title_changed" => match text(&v, "title") {
            Some(title) => Incoming::TitleChanged(title),
            None => Incoming::Malformed { name: kind.into(), why: "no title" },
        },
        "prompt_suggestion" => match text(&v, "suggestion") {
            Some(suggestion) => Incoming::Suggestion(suggestion),
            None => Incoming::Malformed { name: kind.into(), why: "no suggestion" },
        },
        "control_request" => control_request(&v),
        "control_cancel_request" => match text(&v, "request_id") {
            Some(request_id) => Incoming::CancelAsk { request_id },
            None => Incoming::Malformed { name: kind.into(), why: "no request_id" },
        },
        "control_response" => control_response(&v),
        "rate_limit_event" => {
            let info = &v["rate_limit_info"];
            let rejected = info.get("status").and_then(Value::as_str) == Some("rejected");
            let resets = info.get("resetsAt").and_then(Value::as_i64).filter(|&r| r > 0);
            let kind = info.get("rateLimitType").and_then(Value::as_str).map(str::to_owned);
            Incoming::RateLimit { rejected_until: if rejected { resets.or(Some(0)) } else { None }, kind }
        }
        "keep_alive" | "stream_event" | "tool_progress" => Incoming::Quiet,
        other => Incoming::Unknown { name: other.to_owned() },
    }
}

fn system(v: &Value) -> Incoming {
    let sub = v.get("subtype").and_then(Value::as_str).unwrap_or("");
    match sub {
        "init" => {
            let Some(session_id) = text(v, "session_id") else {
                return Incoming::Malformed { name: "system/init".into(), why: "no session_id" };
            };
            let mcp_servers = v
                .get("mcp_servers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter().filter_map(|s| Some((text(s, "name")?, text(s, "status").unwrap_or_default()))).collect()
                })
                .unwrap_or_default();
            Incoming::Init(Init {
                session_id,
                model: text(v, "model"),
                permission_mode: text(v, "permissionMode"),
                version: text(v, "claude_code_version"),
                cwd: text(v, "cwd"),
                slash_commands: texts(v, "slash_commands"),
                terminal_slash_commands: texts(v, "terminal_slash_commands"),
                capabilities: texts(v, "capabilities"),
                mcp_servers,
                user_message_uuids: message_uuids(v),
            })
        }
        "status" => Incoming::Status(Status { status: text(v, "status"), permission_mode: text(v, "permissionMode") }),
        "compact_boundary" => Incoming::Compacted,
        "background_tasks_changed" => Incoming::TasksChanged,
        "session_title_changed" => match text(v, "title") {
            Some(title) => Incoming::TitleChanged(title),
            None => Incoming::Malformed { name: "system/session_title_changed".into(), why: "no title" },
        },
        "api_retry" => Incoming::ApiRetry { attempt: v.get("attempt").and_then(Value::as_u64).unwrap_or(0) as u32 },
        "local_command" | "local_command_output" => Incoming::LocalCommand(model_set(&v["content"])),
        "thinking_tokens" | "hook_started" | "hook_progress" | "hook_response" | "files_persisted" => Incoming::Quiet,
        s if s.starts_with("task_") => Incoming::Task(TaskNote {
            subtype: s.to_owned(),
            backgrounded: v.get("is_backgrounded").and_then(Value::as_bool) == Some(true),
            task_id: text(v, "task_id"),
            task_type: text(v, "task_type"),
            // `task_updated` carries its status in `patch` (fixture `background`).
            status: text(v, "status").or_else(|| v.get("patch").and_then(|p| text(p, "status"))),
        }),
        "" => Incoming::Malformed { name: "system".into(), why: "no subtype" },
        s => Incoming::Unknown { name: format!("system/{s}") },
    }
}

fn assistant(v: &Value) -> Incoming {
    let Some(message) = v.get("message").filter(|m| m.is_object()) else {
        return Incoming::Malformed { name: "assistant".into(), why: "no message" };
    };
    let content = message.get("content").and_then(Value::as_array);
    let blocks = content.map(|c| c.iter().filter_map(|b| text(b, "type")).collect()).unwrap_or_default();
    let tool_uses = content
        .map(|c| {
            c.iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                .filter_map(|b| Some((text(b, "id")?, text(b, "name")?)))
                .collect()
        })
        .unwrap_or_default();
    Incoming::Assistant(Note {
        session_id: text(v, "session_id"),
        message_id: text(message, "id"),
        parent_tool_use_id: text(v, "parent_tool_use_id"),
        blocks,
        tool_uses,
        user_message_uuids: message_uuids(v),
    })
}

fn turn_result(v: &Value) -> Incoming {
    let Some(subtype) = text(v, "subtype") else {
        return Incoming::Malformed { name: "result".into(), why: "no subtype" };
    };
    Incoming::Result(TurnResult {
        session_id: text(v, "session_id"),
        is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(subtype != "success"),
        subtype,
        terminal_reason: text(v, "terminal_reason"),
        user_message_uuids: message_uuids(v),
        queued_turn_count: v.get("queued_turn_count").and_then(Value::as_u64),
    })
}

fn control_request(v: &Value) -> Incoming {
    let Some(request_id) = text(v, "request_id") else {
        return Incoming::Malformed { name: "control_request".into(), why: "no request_id" };
    };
    let request = v.get("request").cloned().unwrap_or(Value::Null);
    let Some(subtype) = text(&request, "subtype") else {
        return Incoming::Request { request_id, subtype: String::new(), server: None };
    };
    if subtype != "can_use_tool" {
        let server = text(&request, "mcp_server_name").or_else(|| text(&request, "server_name"));
        return Incoming::Request { request_id, subtype, server };
    }
    let (Some(tool), Some(input)) = (text(&request, "tool_name"), request.get("input").filter(|i| i.is_object()))
    else {
        // The id is kept in the name so the host can still deny it.
        return Incoming::Malformed {
            name: format!("control_request/can_use_tool {request_id}"),
            why: "no tool_name or input",
        };
    };
    let suggestions = request
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(suggestion).collect())
        .unwrap_or_default();
    Incoming::Ask(Box::new(Ask {
        request_id,
        tool,
        display: text(&request, "display_name"),
        title: text(&request, "title"),
        input: raw(input),
        tool_use_id: text(&request, "tool_use_id"),
        description: text(&request, "description"),
        suggestions,
        blocked_path: text(&request, "blocked_path"),
        agent_id: text(&request, "agent_id"),
        needs_user: request.get("requires_user_interaction").and_then(Value::as_bool).unwrap_or(false),
        reason: text(&request, "decision_reason"),
        mcp_server: text(&request, "mcp_server"),
        unreadable: None,
    }))
}

fn suggestion(s: &Value) -> Suggestion {
    let r = raw(s);
    let destination = text(s, "destination").unwrap_or_default();
    match s.get("type").and_then(Value::as_str) {
        Some("setMode") if text(s, "mode").is_some() => {
            Suggestion::SetMode { mode: text(s, "mode").unwrap_or_default(), destination, raw: r }
        }
        Some("addRules") => {
            let rules: Vec<(String, Option<String>)> = s
                .get("rules")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| Some((text(x, "toolName")?, text(x, "ruleContent")))).collect())
                .unwrap_or_default();
            if rules.is_empty() {
                return Suggestion::Other { raw: r };
            }
            Suggestion::AddRules { rules, behavior: text(s, "behavior").unwrap_or_default(), destination, raw: r }
        }
        Some("addDirectories") => {
            let directories = texts(s, "directories");
            if directories.is_empty() {
                return Suggestion::Other { raw: r };
            }
            Suggestion::AddDirectories { directories, destination, raw: r }
        }
        _ => Suggestion::Other { raw: r },
    }
}

fn control_response(v: &Value) -> Incoming {
    let response = v.get("response").cloned().unwrap_or(Value::Null);
    let Some(request_id) = text(&response, "request_id") else {
        return Incoming::Malformed { name: "control_response".into(), why: "no request_id" };
    };
    let result = match response.get("subtype").and_then(Value::as_str) {
        Some("success") => Ok(response.get("response").cloned().unwrap_or(Value::Null)),
        _ => Err(text(&response, "error").unwrap_or_else(|| "error".into())),
    };
    let error_code = if result.is_err() { text(&response, "error_code") } else { None };
    Incoming::Reply(Reply { request_id, result, error_code })
}

/// One line, without its newline. Text is sent as given: nothing trimmed, nothing added.
pub fn encode(out: &Outgoing) -> String {
    let v = match out {
        Outgoing::Say { uuid, content, pastes } => {
            let content = match content {
                Content::Text(t) => Value::String(t.clone()),
                Content::Parts(parts) => Value::Array(
                    parts
                        .iter()
                        .map(|p| match p {
                            Part::Text(t) => json!({"type": "text", "text": t}),
                            Part::Image { media_type, data } => {
                                json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
                            }
                        })
                        .collect(),
                ),
            };
            let mut v = json!({
                "type": "user",
                "message": {"role": "user", "content": content},
                "parent_tool_use_id": null,
                "session_id": "",
                "uuid": uuid,
            });
            if !pastes.is_empty() {
                v["inline_pastes"] = json!(pastes);
            }
            v
        }
        Outgoing::Request { request_id, body } => {
            json!({"type": "control_request", "request_id": request_id, "request": request_body(body)})
        }
        Outgoing::Answer { request_id, answer } => {
            let body = match answer {
                Answer::Allow { input, grant } => {
                    let mut m = Map::new();
                    m.insert("behavior".into(), "allow".into());
                    m.insert("updatedInput".into(), input.value());
                    if !grant.is_empty() {
                        let grants = grant.iter().map(Raw::value).collect();
                        m.insert("updatedPermissions".into(), Value::Array(grants));
                    }
                    Value::Object(m)
                }
                Answer::Deny { message, interrupt } => {
                    let mut m = Map::new();
                    m.insert("behavior".into(), "deny".into());
                    m.insert("message".into(), Value::String(message.clone()));
                    if *interrupt {
                        m.insert("interrupt".into(), true.into());
                    }
                    Value::Object(m)
                }
                Answer::TabClosed => json!({"behavior":"deny","message":TERMINAL_NO,"interrupt":true}),
            };
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": body}})
        }
        Outgoing::Refuse { request_id, how } => match how {
            Refusal::Decline => {
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": {"action": "decline"}}})
            }
            Refusal::Unsupported => {
                json!({"type": "control_response", "response": {"subtype": "error", "request_id": request_id, "error": "unsupported_request"}})
            }
        },
    };
    v.to_string()
}

fn request_body(body: &Request) -> Value {
    match body {
        Request::Initialize => json!({"subtype": "initialize", "perTaskStopAffordance": true}),
        Request::Interrupt { turn, spare_background, cancel_queued } => {
            let mut m = Map::new();
            m.insert("subtype".into(), "interrupt".into());
            if !turn.is_empty() {
                m.insert("for_user_message_uuids".into(), turn.iter().take(8).cloned().collect::<Vec<_>>().into());
            }
            if *spare_background {
                m.insert("spare_background_tasks".into(), true.into());
            }
            if *cancel_queued {
                m.insert("cancel_queued".into(), true.into());
            }
            Value::Object(m)
        }
        Request::SendNow { message_uuid } => {
            json!({"subtype": "interrupt", "send_now": true, "message_uuid": message_uuid})
        }
        Request::CancelMessage { message_uuid } => {
            json!({"subtype": "cancel_async_message", "message_uuid": message_uuid})
        }
        Request::StopTask { task_id } => json!({"subtype": "stop_task", "task_id": task_id}),
        Request::BackgroundTasks { tool_use_id: Some(id) } => json!({"subtype": "background_tasks", "tool_use_id": id}),
        Request::BackgroundTasks { tool_use_id: None } => json!({"subtype": "background_tasks"}),
        Request::SetPermissionMode { mode } => json!({"subtype": "set_permission_mode", "mode": mode}),
        Request::SetModel { model: Some(m) } => json!({"subtype": "set_model", "model": m}),
        Request::SetModel { model: None } => json!({"subtype": "set_model"}),
        Request::RenameSession { title } => json!({"subtype": "rename_session", "title": title}),
        Request::McpStatus => json!({"subtype": "mcp_status"}),
        Request::GetSettings => json!({"subtype": "get_settings"}),
        Request::RewindFiles { user_message_id, dry_run: true } => {
            json!({"subtype": "rewind_files", "user_message_id": user_message_id, "dry_run": true})
        }
        Request::RewindFiles { user_message_id, dry_run: false } => {
            json!({"subtype": "rewind_files", "user_message_id": user_message_id})
        }
        Request::RewindConversation { target, last_seen } => json!({
            "subtype": "rewind_conversation",
            "target_message_uuid": target,
            "last_seen_user_message_uuid": last_seen,
        }),
    }
}

/// Whether a tool-result block holds Claude Code's server-side MCP task launch record
/// (`MCP tool "server/tool" started server-side task JOB. It was moved to the background as task ID`).
/// A copy of the transcript reader's matcher, so that this crate does not depend on the core;
/// a test keeps the two in step.
fn is_mcp_start_result(block: &Value) -> bool {
    let texts = block["content"].as_str().into_iter().chain(
        block["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten()),
    );
    block["type"] == "tool_result" && block["is_error"] != true && texts.into_iter().any(mcp_start)
}

fn mcp_start(text: &str) -> bool {
    let valid_id = |id: &str| {
        (1..=96).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let Some(rest) = text.trim_start().strip_prefix("MCP tool \"") else { return false };
    let Some((name, rest)) = rest.split_once("\" started server-side task ") else { return false };
    let Some((job, rest)) = rest.split_once(". It was moved to the background as task ") else { return false };
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
    let plain = |s: &str| (1..=200).contains(&s.len()) && !s.chars().any(|c| c.is_control() || c == '"');
    plain(name) && plain(job) && !job.contains(' ') && valid_id(&rest[..end])
}

#[cfg(test)]
mod tests;
