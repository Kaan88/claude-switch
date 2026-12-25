//! The conversation as the window shows it, in plain data: no oi-kit, rmcp or tokio type, so the
//! window's crate needs none of them (docs/NATIVE-AGENT-PLAN.md, section 3).

use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::MessageContent;
use rmcp::model::Role;

pub(crate) const EXIT_CODE: &str = "switch/exitCode";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trace {
    pub queued: bool,
    pub interrupted: bool,
    pub refused: bool,
    pub ended: Option<i64>,
    pub patch: serde_json::Value,
}

/// One shown piece of the conversation. `message` is its message's place in the conversation and
/// `block` its place in that message, so the pair stays the same while the message grows.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub trace: Trace,
    pub message: usize,
    pub block: usize,
    /// The message's id, when it has one.
    pub message_id: Option<String>,
    /// Copied from another session. Its tool rows are historical.
    pub inherited: bool,
    /// Unix seconds.
    pub created: i64,
    pub kind: ShownKind,
    /// A prompt's pictures: media type and base64 data, in the order sent.
    pub pictures: Vec<(String, String)>,
    /// Byte ranges in a prompt's text that came from pasted-text cards.
    pub pastes: Vec<std::ops::Range<usize>>,
    /// The subagent a Task call started or went on with, as the session recorded it
    /// (`crate::subagents::ChildRecord`), while there is one to open.
    pub subagent: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShownKind {
    /// What the user sent.
    Prompt(String),
    /// The model's answer, or a piece of it while it streams.
    Answer(String),
    /// The model's reasoning, when the provider sends it.
    Thought(String),
    /// A tool call, with its result once there is one: the text and whether it failed.
    Tool { id: String, name: String, input: serde_json::Value, result: Option<(String, bool)>, exit_code: Option<i32> },
    /// A failed model call, in words for the user.
    Error(String),
    /// The conversation was compacted here (roadmap M5 L1): the summary the model goes on from.
    Compacted(String),
    /// Background work ended and the model was told: how it ended in the first line, then its
    /// output. It may have started the turn that follows.
    Background(String),
}

/// The shown pieces of `conversation`, in order. Tool results are put on their calls.
pub fn shown(conversation: &Conversation) -> Vec<Shown> {
    shown_with_pictures(conversation, true)
}

pub(crate) fn shown_with_pictures(conversation: &Conversation, include_pictures: bool) -> Vec<Shown> {
    let mut results = std::collections::HashMap::new();
    let mut refused = std::collections::HashSet::new();
    let mut calls = std::collections::HashMap::new();
    for (i, message) in conversation.messages().iter().enumerate() {
        if let Some(id) = message.metadata.operation_note("native", "refused").and_then(|v| v.as_str())
            && let Some(&request) = calls.get(id)
        {
            refused.insert((request, id));
        }
        for content in &message.content {
            if let MessageContent::ToolRequest(r) = content {
                calls.insert(r.id.as_str(), i);
            }
            if let MessageContent::ToolResponse(r) = content
                && let Some(&request) = calls.get(r.id.as_str())
            {
                let result = match &r.tool_result {
                    Ok(result) => (
                        result
                            .content
                            .iter()
                            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        result.is_error.unwrap_or(false),
                    ),
                    Err(e) => (e.to_string(), true),
                };
                let code = r
                    .tool_result
                    .as_ref()
                    .ok()
                    .and_then(|r| r.meta.as_ref()?.0.get(EXIT_CODE)?.as_i64())
                    .and_then(|n| i32::try_from(n).ok());
                let response = r.tool_result.as_ref().ok();
                let pictures = response
                    .into_iter()
                    .flat_map(|r| &r.content)
                    .filter_map(crate::compaction::picture)
                    .filter(|_| include_pictures)
                    .map(|(data, media)| (media.to_owned(), data.to_owned()))
                    .collect::<Vec<_>>();
                let patch = response
                    .and_then(|r| r.meta.as_ref()?.0.get("switch/structuredPatch"))
                    .cloned()
                    .unwrap_or_default();
                let trace = Trace {
                    ended: Some(message.created),
                    refused: refused.contains(&(request, r.id.as_str())),
                    patch,
                    ..Default::default()
                };
                results.insert((request, r.id.as_str()), (result, code, trace, pictures));
            }
        }
    }
    let mut out = Vec::new();
    for (i, message) in conversation.messages().iter().enumerate() {
        if message.metadata.operation_note("native", "interrupted").is_some() {
            out.push(Shown {
                trace: Trace { interrupted: true, ..Default::default() },
                message: i,
                block: 0,
                message_id: message.id.clone(),
                inherited: crate::history::inherited(message),
                created: message.created,
                kind: ShownKind::Background("Interrupted".into()),
                pictures: Vec::new(),
                pastes: Vec::new(),
                subagent: None,
            });
            continue;
        }
        if message.is_compaction_summary() {
            out.push(Shown {
                trace: Trace::default(),
                message: i,
                block: 0,
                message_id: message.id.clone(),
                inherited: crate::history::inherited(message),
                created: message.created,
                kind: ShownKind::Compacted(message.as_concat_text()),
                pictures: Vec::new(),
                pastes: Vec::new(),
                subagent: None,
            });
            continue;
        }
        if !message.is_user_visible() {
            continue;
        }
        if crate::news::is_news(message) {
            let endings = crate::news::shown(message).unwrap_or_default();
            out.extend(endings.into_iter().enumerate().map(|(block, text)| Shown {
                trace: Trace::default(),
                message: i,
                block,
                message_id: message.id.clone(),
                created: message.created,
                kind: ShownKind::Background(text),
                pictures: Vec::new(),
                pastes: Vec::new(),
                subagent: None,
                inherited: crate::history::inherited(message),
            }));
            continue;
        }
        // A user's message is one prompt: its text and its pictures together.
        if message.role == Role::User {
            let mut first = None;
            let mut text = Vec::new();
            let mut pictures = Vec::new();
            for (j, content) in message.content.iter().enumerate() {
                match content {
                    MessageContent::Text(t) if !t.text.is_empty() => {
                        text.push(crate::steer::unwrap(&t.text).to_owned())
                    }
                    MessageContent::Image(p) => {
                        let data = if include_pictures { p.data.clone() } else { String::new() };
                        pictures.push((p.mime_type.clone(), data));
                    }
                    _ => continue,
                }
                first.get_or_insert(j);
            }
            if let Some(j) = first {
                let prompt_text = text.join("\n");
                let pastes = crate::history::pastes(message, &prompt_text);
                let kind = ShownKind::Prompt(prompt_text);
                out.push(Shown {
                    trace: Trace {
                        queued: message.metadata.steer || message.metadata.operation_note("native", "queued").is_some(),
                        ..Default::default()
                    },
                    message: i,
                    block: j,
                    message_id: message.id.clone(),
                    inherited: crate::history::inherited(message),
                    created: message.created,
                    kind,
                    pictures,
                    pastes,
                    subagent: None,
                });
            }
        }
        for (j, content) in message.content.iter().enumerate() {
            let mut trace = Trace::default();
            let mut pictures = Vec::new();
            let kind = match content {
                MessageContent::Text(t) if message.role == Role::Assistant && !t.text.is_empty() => {
                    ShownKind::Answer(t.text.clone())
                }
                MessageContent::Thinking(t) if !t.thinking.is_empty() => ShownKind::Thought(t.thinking.clone()),
                MessageContent::ToolRequest(r) => {
                    let (name, input) = match &r.tool_call {
                        Ok(call) => (
                            call.name.to_string(),
                            serde_json::Value::Object(call.arguments.clone().unwrap_or_default()),
                        ),
                        Err(e) => (String::new(), serde_json::Value::String(e.to_string())),
                    };
                    let (result, code) = results
                        .remove(&(i, r.id.as_str()))
                        .map(|(result, code, t, p)| {
                            trace = t;
                            pictures = p;
                            (result, code)
                        })
                        .unzip();
                    let exit_code = if name == crate::tools::bash::NAME { code.flatten() } else { None };
                    ShownKind::Tool { id: r.id.clone(), name, input, result, exit_code }
                }
                MessageContent::Error(e) => ShownKind::Error(e.message.clone()),
                _ => continue,
            };
            out.push(Shown {
                trace,
                message: i,
                block: j,
                message_id: message.id.clone(),
                inherited: crate::history::inherited(message),
                created: message.created,
                kind,
                pictures,
                pastes: Vec::new(),
                subagent: None,
            });
        }
    }
    out
}
