//! What a session tells the window. Plain data: no tokio or oi-kit type crosses into the GUI.

use oi_kit_provider_types::conversation::message::{BUSY, Message, MessageContent, MessageErrorKind};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::Role;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A piece of the assistant's answer. Pieces of one message share `message`.
    Text { message: String, text: String },
    /// A piece of the model's reasoning, when the provider sends it.
    Reasoning { message: String, text: String },
    /// A tool call, whole (the gateway sends a call's arguments at the end of the turn).
    ToolCall { message: String, id: String, name: String, input: serde_json::Value },
    /// A tool's result, or the reason it did not run.
    ToolResult { id: String, output: String, is_error: bool },
    /// One model call's token counts.
    Usage(Usage),
    /// Summary or rejected request. Included in totals, never the live context gauge.
    OtherUsage(Usage),
    /// The turn is over and the session waits for the next message.
    Idle(End),
    /// Messages returned after stopping or a save failure.
    Unsent(Vec<Unsent>),
    /// The submitted message with this id is in the conversation and saved.
    Taken(String),
    /// A model call is about to be made.
    Calling,
    /// Something the user should know and can put right; the turn goes on.
    Warning(String),
    /// A model call failed and is made again ([`crate::retry::listen`]).
    Retry(crate::retry::Retry),
    /// The gateway is busy: the model call waits this long and is made again.
    /// `None` once it was taken.
    Busy(Option<std::time::Duration>),
    /// A call that would have asked was declined, where nobody answers (`Config::unattended`).
    /// `parent` is the Task call of the subagent that made it.
    Declined { id: String, name: String, input: serde_json::Value, parent: Option<String> },
    /// A call waits for the user's answer (`Session::answer`). Several come in the order made;
    /// the turn goes on once all are answered.
    Ask { id: String, name: String, input: serde_json::Value },
    /// The MCP servers started, or failed to (`Session::mcp`).
    Mcp,
    /// A subagent started, asked, was answered or ended (`Session::children`).
    Children,
    /// A background shell started or ended (`Session::shells`).
    Shells,
    /// The session started a turn by itself, to tell the model of background work that ended.
    Woke,
    /// The session's title, once the model has named it (`Session::name_itself`).
    Title(String),
    /// One suggested next prompt after a completed turn (`Session::suggest_next_prompt`).
    NextPrompt(String),
    /// The endpoint rejected a request as longer than the model's context window, so Switch
    /// lowered the effective window for this model and is compacting to try again.
    /// `version` is the window-edit version observed when the refused request started, so the host
    /// can ignore stale events after a newer user edit in Settings.
    ContextWindowLowered { window: u64, previous: Option<u64>, version: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// All input tokens of the call, cached ones included: the context in use.
    pub input: u64,
    pub output: u64,
    /// Of `output`: thinking tokens when the provider reports them separately.
    pub reasoning: Option<u64>,
    /// Of `input`: read from the provider's cache, and written to it. `None` is "not reported",
    /// which is not the same as none.
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    /// The model calls these counts are the sum of: more than one when the endpoint gave zeros for
    /// the ones before (0 in a default value reads as 1).
    pub calls: u32,
}

/// Whether a usage record counts anything: a model call always reads something.
pub(crate) fn counted(u: &ProviderUsage) -> bool {
    u.usage.input_tokens.unwrap_or(0) > 0 || u.usage.output_tokens.unwrap_or(0) > 0
}

impl Usage {
    pub(crate) fn from_provider(u: &ProviderUsage, calls: u32) -> Usage {
        let known = |v: Option<i64>| v.map(|v| v.max(0) as u64);
        let n = |v: Option<i64>| known(v).unwrap_or(0);
        Usage {
            input: n(u.usage.input_tokens),
            output: n(u.usage.output_tokens),
            reasoning: known(u.usage.reasoning_tokens),
            cache_read: known(u.usage.cache_read_input_tokens),
            cache_write: known(u.usage.cache_write_input_tokens),
            calls,
        }
    }

    /// The input that was neither read from the cache nor written to it, as far as that is known.
    pub fn uncached(&self) -> u64 {
        self.input.saturating_sub(self.cache_read.unwrap_or(0).saturating_add(self.cache_write.unwrap_or(0)))
    }

    /// The tokens in the context after the newest of these calls, cached ones counted once.
    /// `before` is what it was: a sum over several calls is far more than the context, so then it
    /// is their average, and never less than before.
    pub fn context(&self, before: u64) -> u64 {
        match self.calls {
            0 | 1 => self.input + self.output,
            n => ((self.input + self.output) / u64::from(n)).max(before),
        }
    }

    /// The counts of one call when these are the sum of `calls`: each shared out over them, in
    /// whole tokens. For a breakdown shown beside [`Self::context`], so that both speak of one
    /// call and not of a turn beside it.
    pub fn per_call(self) -> Usage {
        let n = u64::from(self.calls.max(1));
        Usage {
            input: self.input / n,
            output: self.output / n,
            reasoning: self.reasoning.map(|r| r / n),
            cache_read: self.cache_read.map(|c| c / n),
            cache_write: self.cache_write.map(|c| c / n),
            calls: self.calls,
        }
    }

    /// The sum of both. A cache count is reported in the sum when either reported it.
    pub fn plus(self, other: Usage) -> Usage {
        let sum = |a: Option<u64>, b: Option<u64>| a.map_or(b, |a| Some(a + b.unwrap_or(0)));
        Usage {
            input: self.input + other.input,
            output: self.output + other.output,
            reasoning: sum(self.reasoning, other.reasoning),
            cache_read: sum(self.cache_read, other.cache_read),
            cache_write: sum(self.cache_write, other.cache_write),
            calls: self.calls + other.calls,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The model finished its answer.
    Done,
    /// Stopped by the user.
    Stopped,
    /// The turn made as many model calls as it may (`Config::max_turns`) and stopped to ask.
    TurnLimit,
    /// The model call failed; the text is for the user, never holds the key.
    Failed { kind: Failure, message: String },
}

impl End {
    /// Whether the messages behind such a turn go back: they would meet the same failure. Not after
    /// the limit of calls, as the user's next message starts the count over, nor after a fault
    /// inside Switch, which ended that one turn.
    pub fn gives_back(&self) -> bool {
        match self {
            End::Done | End::TurnLimit => false,
            End::Stopped => true,
            End::Failed { message, .. } => !message.starts_with(crate::panics::TURN),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The key was refused.
    Auth,
    /// The conversation no longer fits the model: hand over, do not retry.
    ContextFull,
    /// Out of credits or usage.
    Exhausted,
    Other,
}

/// The events one streamed message (or piece of one) carries.
pub(crate) fn from_message(message: &Message, out: &mut Vec<Event>) {
    let id = message.id.clone().unwrap_or_default();
    for content in &message.content {
        match content {
            MessageContent::Text(t) if message.role == Role::Assistant && !t.text.is_empty() => {
                out.push(Event::Text { message: id.clone(), text: t.text.clone() })
            }
            MessageContent::Thinking(t) if !t.thinking.is_empty() => {
                out.push(Event::Reasoning { message: id.clone(), text: t.thinking.clone() })
            }
            MessageContent::ToolRequest(r) => {
                let (name, input) = match &r.tool_call {
                    Ok(call) => {
                        (call.name.to_string(), serde_json::Value::Object(call.arguments.clone().unwrap_or_default()))
                    }
                    Err(e) => (String::new(), serde_json::Value::String(e.to_string())),
                };
                out.push(Event::ToolCall { message: id.clone(), id: r.id.clone(), name, input })
            }
            MessageContent::ToolResponse(r) => {
                let (output, is_error) = match &r.tool_result {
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
                out.push(Event::ToolResult { id: r.id.clone(), output, is_error })
            }
            _ => {}
        }
    }
}

/// How the turn ended, read from the conversation's last message.
pub(crate) fn end_of(last: Option<&Message>) -> End {
    let Some(last) = last else { return End::Done };
    let Some(kind) = last.error_kind() else { return End::Done };
    let text: String = last
        .content
        .iter()
        .filter_map(|c| match c {
            MessageContent::Error(e) => Some(e.message.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    if kind == MessageErrorKind::ResourceExhausted && text == oi_kit_agent::max_turns::MAX_TURNS_MESSAGE {
        return End::TurnLimit;
    }
    let kind = match kind {
        MessageErrorKind::Authentication => Failure::Auth,
        MessageErrorKind::ContextLengthExceeded => Failure::ContextFull,
        MessageErrorKind::CreditsExhausted | MessageErrorKind::ResourceExhausted => Failure::Exhausted,
        MessageErrorKind::Other if text.starts_with(BUSY) => Failure::Other,
        // oi-kit gives a 429 that outlasted its retries no kind of its own; its text names it.
        MessageErrorKind::Other if text.contains("Rate limit exceeded") => Failure::Exhausted,
        MessageErrorKind::Other if crate::compaction::overflow::is_context_too_long_text(&text) => Failure::ContextFull,
        MessageErrorKind::Other => Failure::Other,
    };
    End::Failed { kind, message: text }
}
