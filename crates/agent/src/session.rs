//! The blocking front of one native session: the window calls `send`, `stop` and `drain` and is
//! woken when there are events. The turn runs as one task on the agent runtime.

use crate::tools::shells::Delivery;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::exit_on_error::ExitOnErrorOperation;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{StateMachine, Step};
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolOperation;
use oi_kit_agent::tool_approval::{ToolApprovalOperation, confirmation_response_message};
use oi_kit_agent::unhandled_tool_calls::UnhandledToolCallsOperation;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::permission::Permission;
use rmcp::model::{CallToolResult, ContentBlock};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::event::{self, End, Event, Usage};
use crate::history::{Current, History, LockedWriter};
use crate::provider::{self, Client};
use crate::store::{Loaded, Observer, Store};

use crate::tools::{Context, Tools};

mod autonomy;
pub use autonomy::Review;
pub(crate) use autonomy::{Caller, Calls, RESERVED};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
pub enum ActionError {
    Writer(String),
    Changed(&'static str),
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Writer(why) => f.write_str(why),
            Self::Changed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ActionError {}

impl Drop for Inner {
    fn drop(&mut self) {
        // What ended in the background and nobody saved the telling of goes into the
        // conversation, as the next message would have brought it: a session opened on the file
        // then knows the model reads it, and what the work wrote is not lost.
        if self.config.wake
            && !*self.tools.context().shells.sealed.lock().unwrap()
            && let Ok(state) = self.state.try_lock()
            && !state.running
            && state.asking.is_empty()
            && self.file.as_ref().is_none_or(|f| f.current() == Current::Same)
        {
            let _ = self.save_news();
        }
        if let Some(s) = &self.subagents {
            s.stop_all();
        }
        if self.temp_undo {
            let _ = std::fs::remove_dir_all(crate::undo::Undo::dir(&self.undo));
        }
        if let Some(file) = &self.file {
            file.close_writer();
        }
    }
}

const TITLER: &str = "You name chat sessions. Reply with a title for the conversation that starts with the \
user's message below: at most eight words, in the language of the message, no quotes, no full stop, \
nothing else.";

/// The first prompt's text, cut to a few thousand characters: all a title needs.
fn first_prompt(conversation: &Conversation) -> Option<String> {
    let first = conversation.messages().iter().find(|m| m.role == rmcp::model::Role::User)?;
    let text: String = first
        .content
        .iter()
        .filter_map(|c| match c {
            MessageContent::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(4000).collect())
}

/// The model's answer as one short line: no quotes, no "Title:", at most 80 characters.
pub(crate) fn clean_title(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").unwrap_or(line).trim();
    let line = line.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”' | '.') || c.is_whitespace());
    if line.is_empty() {
        return None;
    }
    let mut out: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        out = out.trim_end().to_owned();
        out.push('…');
    }
    Some(out)
}

pub struct Session {
    owner: bool,
    inner: Arc<Inner>,
}

struct Inner {
    id: String,
    config: Config,
    client: Client,
    store: Store,
    tools: Arc<Tools>,
    events: Events,
    state: Arc<Mutex<State>>,
    file: Option<Arc<History>>,
    undo: Arc<crate::undo::Undo>,
    subagents: Option<Arc<crate::subagents::Subagents>>,
    /// The undo folder is a temporary one (a session kept in memory): removed with the session.
    temp_undo: bool,
    /// A title request is out or done: asked once per session.
    titling: AtomicBool,
    /// The model calls since the user's last message, shared with the children and the reviewer.
    calls: Arc<Calls>,
}

#[derive(Default)]
struct State {
    running: bool,
    cancel: Option<CancellationToken>,
    queue: VecDeque<Submission>,
    /// Calls waiting for the user's answer; the turn goes on when every one is answered.
    asking: Vec<String>,
    /// Background work that ends starts no turn until the user does something: after Stop, after a
    /// failed turn and in a session just opened. The news waits for the next message.
    quiet: bool,
    handing_over: bool,
    /// The session was closed.
    closed: bool,
    /// The turn goes on from words of the user (a question's answer, a reason for a no): news waits
    /// for a later step, so the model does not read it as part of them.
    answered: bool,
    /// The window moves the tab to another model: automatic work waits for it.
    switching: bool,
}

impl State {
    /// Starts a turn: its cancel token.
    fn start(&mut self) -> CancellationToken {
        let cancel = CancellationToken::new();
        self.running = true;
        self.cancel = Some(cancel.clone());
        cancel
    }
}

/// What the next turn starts from.
enum Next {
    Prompt(Submission),
    News,
}

/// Endings that come close together make one message.
const GATHER: std::time::Duration = std::time::Duration::from_millis(500);

/// What the user sends: text and the pictures with it, each its media type and base64 data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Prompt {
    pub text: String,
    pub pictures: Vec<(String, String)>,
}

pub(crate) struct Submission {
    own: bool,
    id: String,
    pub(crate) prompt: Prompt,
}

impl Submission {
    pub(crate) fn message(&self, text: String) -> Message {
        let mut message = self.prompt.message(text);
        message.id = Some(self.id.clone());
        if self.own {
            message.metadata.set_operation_note("background", "own", serde_json::json!(true));
        }
        message
    }

    fn unsent(self) -> event::Unsent {
        event::Unsent { id: self.id, text: self.prompt.text }
    }
}

impl From<String> for Prompt {
    fn from(text: String) -> Prompt {
        Prompt { text, pictures: Vec::new() }
    }
}

impl From<&str> for Prompt {
    fn from(text: &str) -> Prompt {
        Prompt { text: text.to_owned(), pictures: Vec::new() }
    }
}

impl Prompt {
    /// The user message: the text first, then the pictures.
    pub(crate) fn message(&self, text: String) -> Message {
        let mut m = Message::user();
        if !text.is_empty() || self.pictures.is_empty() {
            m = m.with_text(text);
        }
        for (media, data) in &self.pictures {
            m = m.with_image(data.clone(), media.clone());
        }
        m
    }
}

/// One file in the turn diff. `change` reads as what the turn did: `Recreated` is added,
/// `Removed` deleted, `Restored` modified (see [`crate::undo::FileChange::word`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFile {
    pub path: std::path::PathBuf,
    pub change: crate::undo::FileChange,
    pub patch: String,
    pub additions: usize,
    pub deletions: usize,
}

/// The user's answer to a call that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Once,
    Reject,
    /// Rejected, with the user's words for the model: they become the call's result.
    RejectWith(String),
    /// Answered by the user in place of running: the text is the call's result (questions).
    Reply(String),
    /// Not run, with this text as the call's error result (questions closed unanswered).
    Error(String),
}

/// What the model reads for a call the user turned down with words of their own.
pub fn declined_with(reason: &str) -> String {
    format!("The user declined to run this tool, and said: {}", reason.trim())
}

/// A session's events in the order they happened. What the running turn streams comes through
/// oi-kit's channel, the rest straight from the code that knows it: whatever the channel holds goes
/// in before anything else does, so neither overtakes the other.
#[derive(Default)]
struct Stream {
    events: Vec<Event>,
    turn: Option<tokio::sync::mpsc::UnboundedReceiver<AgentEvent>>,
}

impl Stream {
    fn streamed(&mut self, e: AgentEvent) {
        if let AgentEvent::Message(m) = e {
            event::from_message(&m, &mut self.events);
        }
    }

    /// Takes in what the channel holds.
    fn catch_up(&mut self) {
        while let Some(e) = self.turn.as_mut().and_then(|t| t.try_recv().ok()) {
            self.streamed(e);
        }
    }

    /// The same, for the task that waits for the channel: ready once the turn has let go of it.
    fn poll(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        while let Some(turn) = self.turn.as_mut() {
            match turn.poll_recv(cx) {
                std::task::Poll::Ready(Some(e)) => self.streamed(e),
                std::task::Poll::Ready(None) => self.turn = None,
                std::task::Poll::Pending => return std::task::Poll::Pending,
            }
        }
        std::task::Poll::Ready(())
    }
}

/// The queue the window drains, and the call that wakes it.
#[derive(Clone)]
struct Events {
    /// The call budget, started over by a message of the user's that a running turn took.
    calls: Arc<Calls>,
    queue: Arc<Mutex<Stream>>,
    wake: Wake,
    /// Messages the running turn took between two steps and has not saved yet.
    steering: Arc<Mutex<VecDeque<event::Unsent>>>,
}

impl Events {
    /// Queues `event` without waking the window: for a caller that holds the session's state and
    /// wakes once it has let go ([`Self::wake`]).
    fn queue(&self, event: Event) {
        let mut q = self.queue.lock().unwrap();
        q.catch_up();
        q.events.push(event);
    }

    fn wake(&self) {
        (self.wake)();
    }

    fn push(&self, events: impl IntoIterator<Item = Event>) {
        let mut any = false;
        {
            let mut q = self.queue.lock().unwrap();
            q.catch_up();
            for e in events {
                q.events.push(e);
                any = true;
            }
        }
        if any {
            (self.wake)();
        }
    }
}

impl Observer for Events {
    fn usage(&self, usage: &ProviderUsage) {
        // An endpoint that sends no usage still gets an empty record from oi-kit: not a count.
        if usage.usage.input_tokens.is_none() && usage.usage.output_tokens.is_none() {
            return;
        }
        self.push([Event::Usage(Usage::from_provider(usage))]);
    }

    fn steered(&self, message: &Message) {
        let mut steering = self.steering.lock().unwrap();
        let Some(at) = steering.iter().position(|s| Some(&s.id) == message.id.as_ref()) else { return };
        let sent = steering.remove(at).unwrap();
        drop(steering);
        // The user's message that went in between two steps starts the call budget over.
        self.calls.reset();
        self.push([Event::Taken(sent.id)]);
    }
}

impl Session {
    /// A session kept in memory only, with the given history.
    pub fn open(id: impl Into<String>, config: Config, history: Conversation, wake: Wake) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        Self::with_store(id.into(), config, history, None, wake)
    }

    /// A session kept in a JSONL file: read back if it exists, every change appended to it.
    pub fn open_file(
        id: impl Into<String>,
        config: Config,
        file: &std::path::Path,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        let id = id.into();
        let (history, conversation) =
            History::open(file, &id, &config.cwd, &config.model, crate::redact::Redactor::new(&config.api_key))?;
        Self::with_history(id, config, history, conversation, wake)
    }

    /// Uses the ownership already acquired by a caller that also prepares the session file.
    pub fn open_file_with_writer(
        id: impl Into<String>,
        config: Config,
        file: &std::path::Path,
        writer: LockedWriter,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        let id = id.into();
        let (history, conversation) = History::with_writer(
            file,
            &id,
            &config.cwd,
            &config.model,
            writer,
            crate::redact::Redactor::new(&config.api_key),
        )?;
        Self::with_history(id, config, history, conversation, wake)
    }

    fn with_history(
        id: String,
        config: Config,
        history: History,
        mut conversation: Conversation,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        if history.writer_status().is_ok() {
            Self::recover_results(&history, &mut conversation)?;
        }
        Self::with_store(id, config, conversation, Some(Arc::new(history)), wake)
    }

    fn recover_results(history: &History, conversation: &mut Conversation) -> anyhow::Result<()> {
        // After a restart a missing result cannot tell us whether the tool ran. Preserve the
        // call with an explicit result, as oi-kit's machine does on interruption (Apache-2.0).
        if let Ok(turn) = oi_kit_agent::operation::messages_since_kickoff(conversation) {
            let asking = crate::approval::pending(conversation);
            let mut unknown = Message::user().with_generated_id_if_missing();
            for request in oi_kit_agent::tool_call_state::pending_tool_requests(turn)
                .filter(|request| !asking.iter().any(|ask| ask.id == request.id))
            {
                unknown.add_tool_response_with_metadata(
                    request.id.clone(),
                    Ok(CallToolResult::error(vec![ContentBlock::text(crate::history::UNKNOWN_OUTCOME)])),
                    request.metadata.as_ref(),
                );
            }
            if !unknown.content.is_empty() {
                history.message(&unknown, None).map_err(|e| anyhow::anyhow!("Could not save a tool result: {e}"))?;
                conversation.push(unknown);
            }
        }
        Ok(())
    }

    /// Changes models while retaining the writer. A failed rebuild leaves the old session usable.
    pub fn reopen_file(&self, mut config: Config, wake: Wake) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        let file = self.inner.file.as_ref().ok_or_else(|| anyhow::anyhow!("The session has no history file."))?;
        // The call budget goes along: what was used, and that Stop holds.
        config.calls = Some(self.inner.calls.clone());
        let cwd = config.cwd.clone();
        let model = config.model.clone();
        self.switch_model(|| {
            file.replace_writer(&model, &cwd, crate::redact::Redactor::new(&config.api_key), |history, conversation| {
                Self::with_store(
                    self.inner.id.clone(),
                    config.clone(),
                    conversation,
                    Some(Arc::new(history)),
                    wake.clone(),
                )
            })
            .map_err(|e| e.to_string())
        })
        .map_err(anyhow::Error::msg)
    }

    /// The reason this open session is read-only, if any.
    pub fn writer_status(&self) -> Result<(), String> {
        self.inner.file.as_ref().map_or(Ok(()), |file| file.writer_status().map_err(|e| e.to_string()))
    }

    /// Preflight for a prompt the window still holds, before handing it to the agent.
    pub fn prepare_action(&self) -> Result<bool, ActionError> {
        self.action_state().map(|(_, taken)| taken)
    }

    // All entry points that write or prepare to write use this guard. A stale reader becomes
    // current, but the action it confirmed against the old view is refused.
    fn action_state(&self) -> Result<(MutexGuard<'_, State>, bool), ActionError> {
        let mut state = self.inner.state.lock().unwrap();
        let before = self.writer_status().is_err().then(|| (self.conversation(), self.staged()));
        let taken = self.take_writer(&mut state).map_err(|e| ActionError::Writer(e.to_string()))?;
        if taken {
            self.show_recovered_asks();
            self.inner.events.wake();
            if let Some((conversation, undo)) = before {
                let conversation_changed = conversation != self.conversation() || !state.asking.is_empty();
                let undo_changed = undo != self.staged();
                let why = match (conversation_changed, undo_changed) {
                    (true, true) => Some("The conversation and staged undo changed. Review them, then send again."),
                    (true, false) => Some("The conversation changed. Review it, then send again."),
                    (false, true) => Some("The staged undo changed. Review it, then send again."),
                    (false, false) => None,
                };
                if let Some(why) = why {
                    return Err(ActionError::Changed(why));
                }
            }
        }
        Ok((state, taken))
    }

    fn take_writer(&self, state: &mut State) -> anyhow::Result<bool> {
        let Some(file) = &self.inner.file else { return Ok(false) };
        let Some(mut conversation) = file.take_writer(Self::recover_results)? else {
            return Ok(false);
        };
        self.inner.undo.reload();
        self.inner.undo.forget_staged_unless(|id| conversation.messages().iter().any(|m| m.id.as_deref() == Some(id)));
        let asks = crate::approval::pending(&conversation);
        state.asking = asks.iter().map(|a| a.id.clone()).collect();
        if self.inner.config.wake {
            let mut records = std::mem::take(&mut *file.work.lock().unwrap());
            let known = records.len();
            crate::news::legacy(&mut conversation, &mut records);
            self.inner.tools.context().shells.restore(self.inner.store.clone(), records, known);
        }
        self.inner.store.reload(conversation, file.users.load(Ordering::Acquire));
        self.inner.titling.store(file.title().is_some(), Ordering::SeqCst);
        Ok(true)
    }

    fn show_recovered_asks(&self) {
        if self.inner.config.unattended.is_none() {
            self.inner.events.push(crate::approval::pending(&self.conversation()).into_iter().map(|a| Event::Ask {
                id: a.id,
                name: a.name,
                input: a.input,
            }));
        }
    }

    fn with_store(
        id: String,
        mut config: Config,
        history: Conversation,
        file: Option<Arc<History>>,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        // Assembled once: the same text on every request of the session, for the provider's cache.
        if config.system_prompt.is_empty() {
            config.system_prompt = crate::prompt::system(&crate::prompt::Environment::here(&config.cwd));
        }
        // A child draws from its parent's budget; otherwise the file's count goes on, and what the
        // last session on this file still held (the cost of a review, that Stop holds).
        let calls = if config.child
            && let Some(shared) = &config.calls
        {
            shared.clone()
        } else {
            Calls::new(config.max_turns, file.as_ref(), config.calls.as_deref())
        };
        config.calls = Some(calls.clone());
        let client = provider::build_for_session(&config, &id)?;
        let events = Events { calls: calls.clone(), queue: Arc::default(), wake, steering: Arc::default() };
        let mut history = history;
        let mut records = file.as_ref().map(|h| std::mem::take(&mut *h.work.lock().unwrap())).unwrap_or_default();
        let known = records.len();
        if config.wake && file.as_ref().is_none_or(|f| f.writer_status().is_ok()) {
            crate::news::legacy(&mut history, &mut records);
        }
        let store = Store::new(id.clone(), history, Arc::new(events.clone()), file.clone());
        let temp_undo = file.is_none();
        let undo_dir = match &file {
            Some(f) => crate::undo::Undo::dir_for(f.path()),
            None => std::env::temp_dir().join(format!(
                "cs-native-undo-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            )),
        };
        let undo = Arc::new(crate::undo::Undo::open(undo_dir));
        let writable = file.as_ref().is_none_or(|f| f.writer_status().is_ok());
        if writable {
            let conversation = store.snapshot();
            undo.forget_staged_unless(|id| conversation.messages().iter().any(|m| m.id.as_deref() == Some(id)));
        }
        let cx = Context::new(config.cwd.clone())
            .with_undo(undo.clone())
            .with_rules(config.rules.clone())
            .with_wake(config.wake)
            .with_private(&config.private_folders);
        // MCP servers: a subagent shares its parent's; a session with none has none.
        let own_mcp = config.shared_mcp.is_none() && !config.mcp_servers.is_empty();
        let mcp = config.shared_mcp.clone().or_else(|| {
            own_mcp.then(|| {
                Arc::new(crate::mcp::Mcp::new(
                    &id,
                    config.cwd.clone(),
                    config.mcp_servers.clone(),
                    config.shell_env_remove.clone(),
                ))
            })
        });
        config.shared_mcp = mcp.clone();
        let mut tools = Tools::all(Arc::new(cx), config.shell_env_remove.clone());
        if let Some(m) = &mcp {
            tools = tools.with_mcp(m.clone());
        }
        if let Some(names) = &config.tools_only {
            tools = tools.only(names);
        }
        let subagents = (!config.child).then(|| {
            let dir = file.as_ref().map(|f| f.path().with_extension("agents"));
            Arc::new(crate::subagents::Subagents::new(&id, config.clone(), dir, tools.context().shells.clone()))
        });
        if let Some(s) = &subagents {
            tools = tools.with_subagents(s.clone(), &config.subagent_models, s.agents());
        }
        tools = tools.with_skills(crate::skills::load(&config.cwd, config.claude_home.as_deref()));
        tools = tools.with_search(config.search.clone());
        tools = tools.without(&config.tools_without);
        let tools = Arc::new(tools);
        if config.wake && writable {
            tools.context().shells.restore(store.clone(), records, known);
        }
        if let Some(s) = &subagents {
            let events = events.clone();
            let relayed = events.clone();
            s.set_notify(Arc::new(move || events.push([Event::Children])));
            s.set_relay(Arc::new(move |e| relayed.push([e])));
        }
        if let Some(m) = mcp.as_ref().filter(|_| own_mcp) {
            let events = events.clone();
            m.set_notify(Arc::new(move || events.push([Event::Mcp])));
        }
        // Calls that asked before the session was closed ask again: the conversation reopens
        // paused at them.
        let asks = if writable { crate::approval::pending(&store.snapshot()) } else { Vec::new() };
        let state = State { asking: asks.iter().map(|a| a.id.clone()).collect(), quiet: true, ..State::default() };
        // Where nobody answers they stay unrun: the next message closes them.
        if config.unattended.is_none() {
            events.push(asks.into_iter().map(|a| Event::Ask { id: a.id, name: a.name, input: a.input }));
        }
        let state = Arc::new(Mutex::new(state));
        let titling = AtomicBool::new(file.as_ref().is_some_and(|f| f.title().is_some()));
        let inner = Arc::new(Inner {
            id,
            config,
            client,
            store,
            tools,
            events,
            state,
            file,
            undo,
            temp_undo,
            titling,
            subagents,
            calls,
        });
        let this = Arc::downgrade(&inner);
        inner.tools.context().shells.set_notify(Arc::new(move || {
            let Some(inner) = this.upgrade() else { return };
            inner.events.push([Event::Shells]);
            inner.wake_soon();
        }));
        Ok(Session { inner, owner: true })
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// What the newest prompt's turn did to files: each file Write or Edit changed, with its
    /// patch from before the turn to now (the Files panel's turn diff).
    pub fn turn_diff(&self) -> Vec<TurnFile> {
        let Some(anchor) =
            crate::shown::shown(&self.inner.store.snapshot()).into_iter().rev().find_map(|s| match s.kind {
                crate::shown::ShownKind::Prompt(_) => s.message_id,
                _ => None,
            })
        else {
            return Vec::new();
        };
        self.inner
            .undo
            .turn_files(&anchor)
            .into_iter()
            .filter_map(|(path, before)| {
                let now = std::fs::read(&path).ok();
                if now == before {
                    return None;
                }
                let text =
                    |b: &Option<Vec<u8>>| b.as_deref().map(String::from_utf8_lossy).unwrap_or_default().into_owned();
                let (patch, additions, deletions) = crate::diff::unified(&text(&before), &text(&now));
                let change = match (&before, &now) {
                    (None, _) => crate::undo::FileChange::Recreated,
                    (_, None) => crate::undo::FileChange::Removed,
                    _ => crate::undo::FileChange::Restored,
                };
                Some(TurnFile { path, change, patch, additions, deletions })
            })
            .collect()
    }

    /// The staged undo, if any: the prompt it undid to and what it did to the files.
    pub fn staged(&self) -> Option<crate::undo::Staged> {
        self.inner.undo.staged()
    }

    /// The prompts from `message_id` on, oldest first: what an undo to it takes back.
    fn prompts_from(&self, message_id: &str) -> Option<Vec<String>> {
        let prompts: Vec<String> = crate::shown::shown(&self.inner.store.snapshot())
            .into_iter()
            .filter_map(|s| match s.kind {
                crate::shown::ShownKind::Prompt(_) => s.message_id,
                _ => None,
            })
            .collect();
        let at = prompts.iter().position(|p| p == message_id)?;
        Some(prompts[at..].to_vec())
    }

    /// Undoes to prompt `message_id`: it and what follows are to be hidden, and with `files` the
    /// files Write and Edit changed since go back. Not while a turn runs.
    pub fn stage_undo(&self, message_id: &str, files: bool) -> Result<crate::undo::Staged, String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Stop the turn before undoing.".into());
        }
        let prompts = self.prompts_from(message_id).ok_or("That message is not in the conversation.")?;
        // The model reads a compacted conversation from its summary on: undoing to before it would
        // take the summary away and leave the model nothing before the cut.
        let conversation = self.inner.store.snapshot();
        let messages = conversation.messages();
        let at = messages.iter().position(|m| m.id.as_deref() == Some(message_id));
        if let Some(at) = at
            && messages[at..].iter().any(|m| m.is_compaction_summary())
        {
            return Err("The conversation was compacted after that message, so it cannot be undone to there. \
                        Undo to a message after the summary."
                .into());
        }
        let staged = self.inner.undo.stage(message_id, &prompts, files)?;
        // The subagents the undone turns started go with them.
        if let (Some(at), Some(children)) = (at, &self.inner.subagents) {
            children.discard_from(at);
        }
        Ok(staged)
    }

    /// Redo: the staged undo is taken back. The files changed since it are listed, left as they are.
    pub fn redo(&self, restore_files: bool) -> Result<Vec<std::path::PathBuf>, String> {
        self.redo_if(restore_files, |_| Ok(()))
    }

    pub fn redo_if(
        &self,
        restore_files: bool,
        confirmed: impl FnOnce(Option<&crate::undo::Staged>) -> Result<(), String>,
    ) -> Result<Vec<std::path::PathBuf>, String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Stop the turn before redoing.".into());
        }
        confirmed(self.staged().as_ref())?;
        let left = self.inner.undo.redo(restore_files);
        // News waited while the undo was staged.
        self.inner.wake_soon();
        left
    }

    /// Makes the staged undo final before a new prompt: the undone messages leave the conversation.
    pub fn commit_undo(&self) -> Result<(), String> {
        self.commit_undo_if(|_| Ok(()))
    }

    pub fn commit_undo_if(
        &self,
        confirmed: impl FnOnce(Option<&crate::undo::Staged>) -> Result<(), String>,
    ) -> Result<(), String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Stop the turn before undoing.".into());
        }
        confirmed(self.staged().as_ref())?;
        self.inner.commit_staged()
    }

    /// Save completed tool results still held in memory.
    pub fn flush_results(&self) -> Result<(), String> {
        self.inner.store.flush_results().map_err(|e| e.to_string())
    }

    /// The version a reader of this idle session's file can use, once its results are saved.
    pub fn prepare_history_read(&self) -> Result<u64, String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Wait for the turn to finish.".into());
        }
        if self.staged().is_some() {
            return Err("A staged undo waits for Redo or the next message.".into());
        }
        self.flush_results()?;
        Ok(self.version())
    }

    /// A deterministic worker wait for the offscreen handover tests.
    #[cfg(feature = "fake")]
    pub fn fake_worker(&self, job: &str) -> impl FnOnce() + use<> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let report = format!("REPORT_{job}");
        self.inner.tools.context().shells.add_call(
            "",
            ("w".into(), "result".into(), serde_json::json!({"job":job})),
            0,
            CancellationToken::new(),
            move |_| async move {
                let _ = rx.await;
                (report, false)
            },
        );
        move || {
            tx.send(()).unwrap();
        }
    }

    #[cfg(feature = "fake")]
    pub fn fake_worker_read(&self, job: &str) {
        let input = serde_json::json!({"job":job});
        let mut scan = crate::news::scan(&self.conversation());
        let text = self.inner.tools.context().shells.answer_of("w", &input, "read", &mut scan).unwrap();
        let mut msg =
            Message::user().with_tool_response("read", Ok(CallToolResult::success(vec![ContentBlock::text(text)])));
        scan.annotate(&mut msg);
        self.inner.store.append(msg).unwrap();
    }

    #[cfg(feature = "fake")]
    pub fn fail_history_on(&self, text: Option<&str>) {
        *self.inner.file.as_ref().unwrap().broken.lock().unwrap() = text.map(str::to_owned);
    }

    /// Goes on from `summary` (roadmap M5 L1): the model reads it in place of the conversation so
    /// far, which stays in the history and on screen. `basis` is [`Self::version`] when the
    /// summary's writing started: a conversation that moved on since is not compacted, since the
    /// summary would miss what came after.
    pub fn compact(&self, summary: &str, basis: u64) -> Result<(), String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("The conversation was not compacted: a turn was running.".into());
        }
        if self.inner.store.has_unsaved_results() {
            return Err("Save the tool result before writing a summary.".into());
        }
        if self.inner.store.version() != basis {
            return Err("The conversation was not compacted: it moved on while the summary was written.".into());
        }
        if self.inner.undo.staged().is_some() {
            return Err("The conversation was not compacted: an undo waits for Redo or the next message.".into());
        }
        if summary.trim().is_empty() {
            return Err("The conversation was not compacted: the summary was empty.".into());
        }
        let conversation = self.inner.store.snapshot();
        let shells = &self.inner.tools.context().shells;
        let _gate = shells.sealed.lock().unwrap();
        let mut compacted = crate::compaction::compacted(conversation.messages(), summary);
        if self.inner.config.wake
            && let Some(news) = shells.news(&crate::news::scan(&compacted), false, Delivery::Automatic)
        {
            compacted.push(news);
        }
        self.inner.store.replace(compacted).map_err(|e| format!("Could not save the compaction: {e}"))?;
        // A notice the summary hides that the model never answered is told again (`news::scan`).
        self.inner.wake_soon();
        Ok(())
    }

    /// The history owned by this session, for checking the basis of a summary.
    pub fn history_file(&self) -> Option<Arc<History>> {
        self.inner.file.clone()
    }

    /// The session's background shells, oldest first.
    pub fn shells(&self) -> Vec<crate::tools::shells::ShellInfo> {
        self.inner.tools.context().shells.list()
    }

    /// Ends every background shell that still runs.
    pub fn end_shells(&self) {
        self.inner.tools.context().shells.end_all();
    }

    /// The tools offered to the model, by name; the MCP servers' are known once they started.
    pub fn tool_names(&self) -> Vec<String> {
        let mut names = self.inner.tools.names();
        if let Some(m) = &self.inner.config.shared_mcp {
            let without = &self.inner.config.tools_without;
            names.extend(m.tools().into_iter().map(|t| t.name.to_string()).filter(|n| !without.contains(n)));
        }
        names
    }

    /// Another handle on this session.
    pub fn handle(&self) -> Session {
        Session { owner: false, inner: self.inner.clone() }
    }

    /// Save through the same queue as tool results. Keep the old session live
    /// when the write fails so a later attempt can retry.
    pub fn settle(&self) -> Result<u64, String> {
        self.writer_status()?;
        let _state = self.inner.at_rest().ok_or("Wait for the turn to finish.")?;
        let _gate = self.inner.tools.context().shells.sealed.lock().unwrap();
        self.flush_results()?;
        self.inner.save_news()?;
        Ok(self.version())
    }

    /// No wake or publication can slip between the final save and opening
    /// the file again. On failure the old session retains ownership.
    fn switch_model<T>(&self, open: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let (mut state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Wait for the turn to finish.".into());
        }
        let shells = &self.inner.tools.context().shells;
        let mut sealed = shells.sealed.lock().unwrap();
        self.flush_results()?;
        self.inner.save_news()?;
        let next = match open() {
            Ok(next) => next,
            Err(error) => {
                // The saved notice still belongs to the old session. It can
                // start the next request if the ordinary wake rules allow it.
                drop(sealed);
                drop(state);
                self.inner.wake_soon();
                return Err(error);
            }
        };
        *sealed = true;
        state.closed = true;
        Ok(next)
    }

    /// Keep completions for the destination while the pane writes the summary.
    pub fn handing_over(&self, writing: bool) {
        self.inner.state.lock().unwrap().handing_over = writing;
        if !writing {
            self.inner.wake_soon();
        }
    }

    /// Apply a completed summary. The new session gets a separate, durable
    /// notice before its first prompt, with its own copy of the output.
    pub fn handover_to(&self, basis: u64, next: &Session) -> Result<(), String> {
        let mut state = self.inner.at_rest().ok_or("Wait for the turn to finish.")?;
        self.writer_status()?;
        next.writer_status()?;
        if self.version() != basis || self.inner.undo.staged().is_some() {
            return Err("The conversation changed while the summary was written.".into());
        }
        let shells = &self.inner.tools.context().shells;
        let mut sealed = shells.sealed.lock().unwrap();
        self.flush_results()?;
        self.inner.save_news()?;
        let target = &next.inner.tools.context().shells;
        let running = shells.transfer(&self.inner.store.answered(), target);
        next.settle()?;
        if let (Some(old), Some(new)) = (&self.inner.config.shared_mcp, &next.inner.config.shared_mcp) {
            new.inherit(old);
        }
        shells.adopt_running(target, running);
        *sealed = true;
        state.closed = true;
        Ok(())
    }

    /// The session's MCP servers and where each stands.
    pub fn mcp(&self) -> Vec<crate::mcp::ServerInfo> {
        self.inner.config.shared_mcp.as_ref().map(|m| m.list()).unwrap_or_default()
    }

    /// The session's subagents, oldest first.
    pub fn children(&self) -> Vec<crate::subagents::ChildInfo> {
        self.inner.subagents.as_ref().map(|s| s.list()).unwrap_or_default()
    }

    /// A subagent's session, to show its conversation.
    pub fn child(&self, id: &str) -> Option<Session> {
        self.inner.subagents.as_ref()?.session(id)
    }

    /// The user's answer to a subagent's call.
    pub fn answer_child(&self, child: &str, call: &str, answer: Answer) {
        if let Some(s) = &self.inner.subagents {
            s.answer(child, call, answer);
            self.inner.wake_soon();
        }
    }

    /// How many subagents may run at once.
    pub fn subagent_limit(&self) -> usize {
        self.inner.subagents.as_ref().map_or(0, |s| s.limit())
    }

    /// Sets how many subagents may run at once (1 to 16); gives what was set.
    pub fn set_subagent_limit(&self, n: usize) -> usize {
        self.inner.subagents.as_ref().map_or(0, |s| s.set_limit(n))
    }

    /// The saved session's title, if it has one.
    pub fn title(&self) -> Option<String> {
        self.inner.file.as_ref().and_then(|f| f.title())
    }

    /// Asks the model, once, for a short title from the first prompt, with no tools, and saves
    /// it in the history (`Event::Title` when it comes). Nothing for a session kept in memory,
    /// one that has a title, or one with no prompt yet. A failed request leaves it untitled.
    pub fn name_itself(&self) {
        let Some(file) = self.inner.file.clone() else { return };
        if file.writer_status().is_err() {
            return;
        }
        let Some(prompt) = first_prompt(&self.inner.store.snapshot()) else { return };
        if self.inner.titling.swap(true, Ordering::SeqCst) {
            return;
        }
        // The title takes a model call of the tab's budget too.
        if self.inner.calls.calling(Caller::Title).is_err() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let config = self.inner.config.clone();
        crate::runtime::get().spawn(async move {
            // Its own client, outside the conversation's: under the session's name, this one-off
            // history would end the gateway's kept process and its cache.
            let Ok(client) = provider::build(&config) else { return };
            let ask = Message::user().with_text(prompt);
            let Ok((reply, _)) = client.provider.complete(&client.model, TITLER, &[ask], &[]).await else {
                return;
            };
            let Some(title) = clean_title(&reply.as_concat_text()) else { return };
            // Only the session that asked still holds its file: one that was replaced on a model
            // change, or that another program wrote to, stays as it is.
            let Some(inner) = weak.upgrade() else { return };
            let state = inner.state.lock().unwrap();
            let file = inner.file.as_ref();
            if !state.closed
                && file.is_some_and(|file| file.is_current().unwrap_or(false) && file.set_title(&title).is_ok())
            {
                drop(state);
                inner.events.push([Event::Title(title)]);
            }
        });
    }

    /// Sends a message. While a turn runs it waits and goes when the turn ends. While calls wait
    /// for an answer, they are left unrun and the message starts the next turn. Returns its id.
    pub fn send(&self, prompt: impl Into<Prompt>) -> String {
        let own = !self.inner.config.child;
        self.submit(prompt.into(), own, false).expect("unconditional send")
    }

    pub fn send_handover(&self, prompt: Prompt) -> String {
        self.submit(prompt, false, false).expect("unconditional send")
    }

    /// A goal's round or a scheduled continuation: the program's message, not the user's. It never
    /// takes the place of an answer, commits a staged undo or queues behind a turn that just
    /// started, and it starts only while automatic work is admitted (after Stop only a goal the
    /// user set or resumed again, [`Self::request_goal`]). False when it was not sent.
    pub fn send_if_idle(&self, prompt: impl Into<Prompt>) -> bool {
        self.submit(prompt.into(), false, true).is_some()
    }

    /// `own`: the user's words; they lift the hold Stop put on background work and start the call
    /// budget over. `idle_only`: [`Self::send_if_idle`].
    fn submit(&self, prompt: Prompt, own: bool, idle_only: bool) -> Option<String> {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        let submission = Submission { own, id: id.clone(), prompt };
        let mut state = match self.action_state() {
            Ok((state, _)) => state,
            Err(error) => {
                if idle_only {
                    // No turn was started, so the window hears why the automatic one was not.
                    self.inner
                        .events
                        .push([Event::Idle(End::Failed { kind: event::Failure::Other, message: error.to_string() })]);
                    return None;
                }
                self.inner.events.push([
                    Event::Unsent(vec![submission.unsent()]),
                    Event::Idle(End::Failed { kind: event::Failure::Other, message: error.to_string() }),
                ]);
                return Some(id);
            }
        };
        if idle_only && (state.running || !self.inner.may_continue(&state)) {
            return None;
        }
        if state.closed {
            return Some(id);
        }
        if !idle_only && own {
            // The user's own message ends Stop for automatic work.
            self.inner.calls.stopped.store(false, Ordering::Release);
        }
        if state.running {
            state.queue.push_back(submission);
            return Some(id);
        }
        let unanswered = !std::mem::take(&mut state.asking).is_empty();
        state.answered = false;
        state.quiet = false;
        let cancel = state.start();
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move {
            if unanswered {
                inner.close_asks().await;
            }
            // A staged undo is made final before the next message, whichever way it is sent, so
            // the model never reads undone turns over files that were put back.
            if let Err(e) = inner.commit_staged() {
                inner.finish(End::Failed { kind: event::Failure::Other, message: e }, Some(submission.unsent()));
                return;
            }
            if inner.enter(Some(submission)) {
                inner.run(cancel).await
            }
        });
        Some(id)
    }

    /// Answers a call that asked. An answer for a call that is not waiting is ignored. When the
    /// last waiting call is answered, the turn goes on.
    pub fn answer(&self, id: &str, answer: Answer) {
        let mut state = self.inner.state.lock().unwrap();
        let Some(at) = state.asking.iter().position(|a| a == id) else { return };
        state.asking.remove(at);
        state.answered |= !matches!(answer, Answer::Once | Answer::Reject);
        let permission = match answer {
            Answer::Once => Permission::AllowOnce,
            Answer::Reject | Answer::RejectWith(_) | Answer::Error(_) => Permission::DenyOnce,
            Answer::Reply(_) => Permission::AllowOnce,
        };
        let mut saved = self.inner.store.append(confirmation_response_message(id, permission));
        // The reason or reply is the call's result, so the approval step and the tool step have
        // nothing left to do for it.
        let result = match &answer {
            Answer::RejectWith(reason) => Some(CallToolResult::error(vec![ContentBlock::text(declined_with(reason))])),
            Answer::Reply(text) => Some(CallToolResult::success(vec![ContentBlock::text(text.clone())])),
            Answer::Error(text) => Some(CallToolResult::error(vec![ContentBlock::text(text.clone())])),
            _ => None,
        };
        if let (Ok(()), Some(result)) = (&saved, result)
            && let Some(result) = self.result_message(id, result)
        {
            let mut out = Vec::new();
            event::from_message(&result, &mut out);
            saved = self.inner.store.append(result);
            if saved.is_ok() {
                self.inner.events.push(out);
            }
        }
        if let Err(e) = saved {
            state.asking.clear();
            drop(state);
            let message = format!("Could not save the answer: {e}");
            self.inner.finish(End::Failed { kind: event::Failure::Other, message }, None);
            return;
        }
        if !state.asking.is_empty() {
            return;
        }
        state.quiet = false;
        let cancel = state.start();
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move { inner.run(cancel).await });
    }

    /// The message that carries `result` for the waiting call `id`.
    fn result_message(&self, id: &str, result: CallToolResult) -> Option<Message> {
        let conversation = self.inner.store.snapshot();
        let request = conversation.messages().iter().rev().find_map(|m| {
            m.content.iter().find_map(|c| match c {
                MessageContent::ToolRequest(r) if r.id == id => Some(r.clone()),
                _ => None,
            })
        })?;
        let mut message = Message::user().with_generated_id_if_missing();
        message.add_tool_response_with_metadata(request.id.clone(), Ok(result), request.metadata.as_ref());
        Some(message)
    }

    /// Stops the running turn, or leaves the calls that wait for an answer unrun. Messages waiting
    /// behind the turn come back as [`Event::Unsent`]. Work that runs then waits for the user's
    /// next saved message (`Shells::pause_running`); so does all automatic work (`Calls::stopped`).
    pub fn stop(&self) {
        if self.inner.config.wake {
            self.inner.tools.context().shells.pause_running();
        }
        if let Some(s) = &self.inner.subagents {
            s.stop_all();
        }
        let mut state = self.inner.state.lock().unwrap();
        if let Some(cancel) = &state.cancel {
            cancel.cancel();
        }
        if !self.inner.config.child {
            self.inner.calls.stopped.store(true, Ordering::Release);
        }
        state.quiet = true;
        let unsent: Vec<_> = state.queue.drain(..).map(Submission::unsent).collect();
        let asking = !std::mem::take(&mut state.asking).is_empty() && !state.running;
        if asking {
            state.running = true;
        }
        if !unsent.is_empty() {
            self.inner.events.queue(Event::Unsent(unsent));
        }
        drop(state);
        self.inner.events.wake();
        if asking {
            let inner = self.inner.clone();
            crate::runtime::get().spawn(async move {
                inner.close_asks().await;
                inner.finish(End::Stopped, None);
            });
        }
    }

    /// The wire format it talks.
    pub fn format(&self) -> crate::Format {
        self.inner.config.format
    }

    /// Whether the selected model can receive pictures.
    pub fn supports_images(&self) -> bool {
        self.inner.client.model.supports_vision == Some(true)
    }

    /// The folder its tools run in.
    pub fn cwd(&self) -> &std::path::Path {
        &self.inner.config.cwd
    }

    /// The rules this session runs calls by, shared: what is added shows from the next call.
    pub fn rules(&self) -> &crate::rules::SharedRules {
        &self.inner.config.rules
    }

    /// Takes a message back from those waiting behind the turn. False when it already went in.
    pub fn take_back(&self, text: &str) -> bool {
        self.take_back_where(|p| p.prompt.text == text)
    }

    /// Takes back the queued submission with the id returned by [`Self::send`].
    pub fn take_back_submission(&self, id: &str) -> bool {
        self.take_back_where(|p| p.id == id)
    }

    fn take_back_where(&self, matches: impl FnMut(&Submission) -> bool) -> bool {
        let mut state = self.inner.state.lock().unwrap();
        match state.queue.iter().position(matches) {
            Some(at) => {
                state.queue.remove(at);
                true
            }
            None => false,
        }
    }

    /// Whether calls wait for an answer.
    pub fn is_asking(&self) -> bool {
        !self.inner.state.lock().unwrap().asking.is_empty()
    }

    /// The window is moving the tab to another model (`pending`): automatic work waits for it.
    pub fn switching(&self, pending: bool) {
        self.inner.state.lock().unwrap().switching = pending;
        if !pending {
            self.inner.wake_soon();
        }
    }

    pub fn is_running(&self) -> bool {
        self.inner.state.lock().unwrap().running
    }

    /// The events since the last call.
    pub fn drain(&self) -> Vec<Event> {
        let mut q = self.inner.events.queue.lock().unwrap();
        q.catch_up();
        std::mem::take(&mut q.events)
    }

    /// The conversation as stored. A subagent discarded by an undo shows none.
    pub fn conversation(&self) -> Conversation {
        if self.inner.config.child && self.inner.state.lock().unwrap().closed {
            return Conversation::empty();
        }
        self.inner.store.snapshot()
    }

    /// The conversation as the window shows it.
    pub fn shown(&self) -> Vec<crate::shown::Shown> {
        crate::shown::shown(&self.conversation())
    }

    /// Position and creation time of a terminal usage failure, for restoring a scheduled retry.
    pub fn last_usage_stop(&self) -> Option<(usize, i64)> {
        let history = self.inner.store.snapshot();
        let last = history.messages().last()?;
        matches!(event::end_of(Some(last)), End::Failed { kind: event::Failure::Exhausted, .. })
            .then_some((history.messages().len(), last.created))
    }

    /// A subagent the undo made final is over: its turn stops and it shows no conversation.
    pub(crate) fn discard_child(&self) {
        self.stop();
        self.inner.state.lock().unwrap().closed = true;
    }

    /// A number that changes whenever the conversation does, so the window rebuilds its view
    /// only then.
    pub fn version(&self) -> u64 {
        self.inner.store.version()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        let mut state = self.inner.state.lock().unwrap();
        state.closed = true;
        if let Some(s) = &self.inner.subagents {
            s.stop_all();
        }
        if let Some(cancel) = &state.cancel {
            cancel.cancel();
        }
        if !state.running
            && let Some(file) = &self.inner.file
        {
            // An idle turn may still be waking the window. It has finished writing, so a
            // reopen can claim ownership now even if that task still holds the last Inner.
            let mut sealed = self.inner.tools.context().shells.sealed.lock().unwrap();
            if !*sealed && self.inner.config.wake && state.asking.is_empty() && file.writer_status().is_ok() {
                let _ = self.inner.save_news();
            }
            *sealed = true;
            file.close_writer();
        }
    }
}

impl Inner {
    /// Makes the staged undo, if any, final: the undone messages leave the conversation.
    fn commit_staged(&self) -> Result<(), String> {
        let Some(staged) = self.undo.staged() else { return Ok(()) };
        let conversation = self.store.snapshot();
        let prompts: Vec<String> = crate::shown::shown(&conversation)
            .into_iter()
            .filter_map(|s| match s.kind {
                crate::shown::ShownKind::Prompt(_) => s.message_id,
                _ => None,
            })
            .collect();
        let prompts = match prompts.iter().position(|p| *p == staged.message_id) {
            Some(at) => prompts[at..].to_vec(),
            None => Vec::new(),
        };
        if let Some(at) = conversation.messages().iter().position(|m| m.id.as_deref() == Some(&staged.message_id)) {
            let kept = Conversation::new_unvalidated(conversation.messages()[..at].iter().cloned());
            self.store.replace(kept).map_err(|e| format!("Could not save the undo: {e}"))?;
        }
        // What the undone turns told of background work went with them: it is told again with the
        // next message, and work only they knew of is not told of (`Shells::pending`).
        self.undo.commit(&prompts)
    }

    /// The state, held, when no turn runs and no call waits for an answer: none can start until it
    /// is let go, also not by itself.
    fn at_rest(&self) -> Option<std::sync::MutexGuard<'_, State>> {
        let state = self.state.lock().unwrap();
        (!state.running && state.asking.is_empty()).then_some(state)
    }

    /// Background work that ended and the conversation does not tell the model of.
    fn has_news(&self) -> bool {
        let current = self.store.delivery();
        let scan = current.get().unwrap();
        // Compaction can install a notice during the gather delay. The next
        // inference already has it, but still needs to start if allowed.
        scan.last_notice || !self.tools.context().shells.pending(scan, Delivery::Automatic).is_empty()
    }

    /// Whether background work that ended may go to the model now without the user.
    fn may_wake(&self, state: &State) -> bool {
        self.config.wake
            && !state.quiet
            && !state.handing_over
            && !state.closed
            && self.has_news()
            && self.may_continue(state)
    }

    /// Whether the program may start automatic work now: a goal's round, a review or a wake.
    fn may_continue(&self, state: &State) -> bool {
        self.admission(state).is_ok()
    }

    /// Starts a turn shortly, if background work ended and nothing stands in the way then.
    fn wake_soon(self: &Arc<Self>) {
        if !self.config.wake || !self.has_news() {
            return;
        }
        let this = Arc::downgrade(self);
        crate::runtime::get().spawn(async move {
            tokio::time::sleep(GATHER).await;
            let Some(inner) = this.upgrade() else { return };
            let cancel = {
                // Not at rest: the running turn takes the news, or the one after the answer does.
                // A staged undo waits for the user: a turn would make it final.
                let Some(mut state) = inner.at_rest() else { return };
                if !inner.may_wake(&state) || inner.undo.staged().is_some() {
                    return;
                }
                inner.events.queue(Event::Woke);
                state.start()
            };
            inner.events.wake();
            if inner.enter(None) {
                inner.run(cancel).await;
            }
        });
    }

    /// The message about what ended in the background and the conversation does not tell of yet.
    fn take_news(&self, steered: bool, delivery: Delivery) -> Option<Message> {
        if !self.config.wake {
            return None;
        }
        self.tools.context().shells.news(self.store.delivery().get().unwrap(), steered, delivery)
    }

    /// Saves that message, as the next one of the user would have it saved before it: the model
    /// reads it with the next message.
    fn save_news(&self) -> Result<(), String> {
        self.take_news(false, Delivery::Automatic)
            .map_or(Ok(()), |m| self.store.append(m).map_err(|e| format!("Could not save the message: {e}")))
    }

    /// Saves what starts a turn and tells of it: the news of background work, if any, then the
    /// user's message, each a message of its own. Ends the turn when it cannot be saved.
    fn enter(&self, submission: Option<Submission>) -> bool {
        let saved = if let Some(submission) = &submission {
            let delivery = if submission.own { Delivery::User } else { Delivery::Automatic };
            let notice = self.take_news(false, delivery);
            let saved = self
                .store
                .submit(notice, submission.message(submission.prompt.text.clone()))
                .map_err(|e| format!("Could not save the message: {e}"));
            if saved.is_ok() {
                // The user's message that was saved starts the call budget over.
                if submission.own {
                    self.calls.reset();
                }
                self.events.push([Event::Taken(submission.id.clone())]);
            }
            saved
        } else {
            self.save_news()
        };
        let Err(message) = saved else { return true };
        self.finish(End::Failed { kind: event::Failure::Other, message }, submission.map(|s| s.unsent()));
        false
    }

    /// Ends the turn without running it. `lost` is the message that should have started it: it
    /// comes back with the ones that waited.
    fn finish(&self, end: End, lost: Option<event::Unsent>) {
        let mut state = self.state.lock().unwrap();
        state.running = false;
        state.cancel = None;
        state.quiet = true;
        let unsent: Vec<_> = lost.into_iter().chain(state.queue.drain(..).map(Submission::unsent)).collect();
        // Queued under the lock: a message sent from now on starts its turn after them.
        if !unsent.is_empty() {
            self.events.queue(Event::Unsent(unsent));
        }
        self.events.queue(Event::Idle(end));
        drop(state);
        self.events.wake();
    }

    async fn run(self: Arc<Self>, mut cancel: CancellationToken) {
        loop {
            let end = self.turn(cancel.clone()).await;
            if end.is_none() {
                // Calls wait for an answer: the turn is paused, not over (`turn` set the state).
                return;
            }
            let end = end.unwrap();
            let next = {
                let mut state = self.state.lock().unwrap();
                state.answered = false;
                // After Stop, an error or a limit only the user starts the next turn.
                state.quiet |= end != End::Done;
                // Messages the turn took and could not save: they come back, and the ones behind
                // them too, so that none overtakes another.
                let mut unsent: Vec<_> = self.events.steering.lock().unwrap().drain(..).collect();
                if !unsent.is_empty() || self.store.has_unsaved_results() {
                    unsent.extend(state.queue.drain(..).map(Submission::unsent));
                }
                if !unsent.is_empty() {
                    self.events.queue(Event::Unsent(unsent));
                }
                let next = match state.queue.pop_front() {
                    Some(text) if !cancel.is_cancelled() => {
                        state.quiet = false;
                        Some(Next::Prompt(text))
                    }
                    None if self.may_wake(&state) => Some(Next::News),
                    _ => None,
                };
                if next.is_some() {
                    cancel = state.start();
                } else {
                    state.running = false;
                    state.cancel = None;
                }
                // Queued with the state already settled and still held: whoever wakes on Idle sees
                // the session no longer running (when nothing was queued), and a message sent now
                // starts its turn after this Idle, not before it. The wake comes once it is let go.
                self.events.queue(Event::Idle(end));
                if matches!(next, Some(Next::News)) {
                    self.events.queue(Event::Woke);
                }
                next
            };
            self.events.wake();
            let prompt = match next {
                Some(Next::Prompt(prompt)) => Some(prompt),
                Some(Next::News) => None,
                None => return,
            };
            if !self.enter(prompt) {
                return;
            }
        }
    }

    /// Answers every call that waits as left unrun (the machine's own "interrupted" result), so
    /// the history stays whole.
    async fn close_asks(self: &Arc<Self>) {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let _ = self.turn(cancel).await;
    }

    /// One user turn: the machine runs until the model stops, the turn is stopped, or calls wait
    /// for an answer (`None`: the asks are out as events).
    async fn turn(self: &Arc<Self>, cancel: CancellationToken) -> Option<End> {
        // Set when the call budget, not the provider, refused the request.
        let denied = Arc::new(AtomicBool::new(false));
        let runner: InferenceRunner<'static, Loaded, crate::store::Effect> =
            InferenceRunner::new(self.client.provider.clone(), self.client.model.clone()).with_request_preparer(
                Arc::new(crate::machine::Preparer {
                    system: self.config.system_prompt.clone(),
                    calling: {
                        let events = self.events.clone();
                        let calls = self.calls.clone();
                        let denied = denied.clone();
                        let who = if self.config.child { Caller::Child } else { Caller::Parent };
                        // Every client of the session draws from one budget, at the dispatch boundary.
                        Box::new(move || {
                            if let Err(why) = calls.calling(who) {
                                denied.store(why == RESERVED || calls.exhausted(), Ordering::Release);
                                anyhow::bail!(why);
                            }
                            crate::retry::new_call();
                            events.push([Event::Calling]);
                            Ok(())
                        })
                    },
                }),
            );
        let tools: ToolOperation<Loaded> = ToolOperation::new().with_provider(self.tools.clone());
        let approval = ToolApprovalOperation::new(Arc::new(crate::approval::Policy {
            rules: self.config.rules.clone(),
            cwd: self.config.cwd.clone(),
            quiet: crate::mcp::Mcp::quiet_names(&self.config.mcp_servers),
            sandboxed_calls: self.tools.cx.sandboxed_calls(),
            folder_calls: self.tools.cx.folder_calls(),
            unattended: self.config.unattended.clone(),
            declined: {
                let events = self.events.clone();
                Box::new(move |c| {
                    events.push([Event::Declined { id: c.id, name: c.name, input: c.input, parent: None }])
                })
            },
        }));
        let state = self.state.clone();
        let steering = self.events.steering.clone();
        let take: crate::steer::Take = Arc::new(move || {
            let state = &mut *state.lock().unwrap();
            let prompts: Vec<_> = state.queue.drain(..).collect();
            steering
                .lock()
                .unwrap()
                .extend(prompts.iter().map(|p| event::Unsent { id: p.id.clone(), text: p.prompt.text.clone() }));
            prompts
        });
        let this = self.clone();
        let news: crate::steer::News = Arc::new(move || {
            let mut state = this.state.lock().unwrap();
            if std::mem::take(&mut state.answered) {
                return None;
            }
            // What it tells of is told once the message is in the conversation (`Shells::pending`);
            // stopped before that, it is told again.
            this.take_news(true, Delivery::Automatic)
        });
        let steps: Vec<Step<'static, Loaded, crate::store::Effect>> = vec![
            Step::Operation(Arc::new(ExitOnErrorOperation)),
            Step::Operation(Arc::new(approval)),
            Step::Operation(Arc::new(tools)),
            Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
            Step::Operation(Arc::new(crate::budget::Budget {
                calls: self.calls.clone(),
                wake_turns: if self.config.max_turns == 0 { u32::MAX } else { self.config.wake_turns },
            })),
            Step::Operation(Arc::new(crate::steer::Steer { take, news })),
            Step::Inference(Arc::new(runner)),
        ];
        let machine = StateMachine::new(steps, cancel.clone());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        self.events.queue.lock().unwrap().turn = Some(rx);
        let events = self.events.clone();
        let forward = tokio::spawn(std::future::poll_fn(move |cx| {
            let (polled, any) = {
                let mut q = events.queue.lock().unwrap();
                let before = q.events.len();
                (q.poll(cx), q.events.len() > before)
            };
            if any {
                events.wake();
            }
            polled
        }));
        let retried = self.events.clone();
        let redact_retry = crate::redact::Redactor::new(&self.config.api_key);
        let retried = Arc::new(move |mut r: crate::retry::Retry| {
            r.error = redact_retry.debug_text(&r.error);
            retried.push([Event::Retry(r)]);
        });
        let (result, reset) = crate::retry::telling(retried, machine.run(&self.store, &self.id, &emit)).await;
        drop(emit);
        drop(machine);
        let _ = forward.await;
        if cancel.is_cancelled() && !self.store.has_unsaved_results() {
            return Some(End::Stopped);
        }
        if denied.load(Ordering::Acquire) {
            return Some(End::TurnLimit);
        }
        match result {
            Ok(loaded) => {
                use oi_kit_agent::machine::MachineSession;
                let conversation = loaded.conversation()?;
                let asks = crate::approval::pending(conversation);
                if !asks.is_empty() {
                    // Paused before the window hears of it, so an answer or a message sent the
                    // moment the asks arrive finds the session waiting, not running.
                    {
                        let mut state = self.state.lock().unwrap();
                        state.asking = asks.iter().map(|a| a.id.clone()).collect();
                        state.running = false;
                        state.cancel = None;
                    }
                    self.events.push(asks.into_iter().map(|a| Event::Ask { id: a.id, name: a.name, input: a.input }));
                    return None;
                }
                let mut end = event::end_of(conversation.last());
                if let End::Failed { kind: event::Failure::Exhausted, message } = &mut end
                    && let Some(at) = reset
                {
                    *message = format!("Usage limit reached. Reset at {at}");
                }
                Some(end)
            }
            Err(e) => Some(End::Failed { kind: event::Failure::Other, message: e.to_string() }),
        }
    }
}

#[cfg(test)]
mod ledger;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, Call, FakeModel, Reply, Tokens};
    use crate::{Format, Secret};
    use std::time::{Duration, Instant};

    #[test]
    fn a_reserved_key_prevents_a_session_from_opening() {
        let dir = std::env::temp_dir().join(format!("cs-agent-reserved-{}", uuid::Uuid::new_v4()));
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("provider"), "test");
        config.cwd = dir.clone();
        config.claude_home = None;
        let wake: Wake = Arc::new(|| ());
        let file = dir.join("test.jsonl");
        assert!(Session::open("test", config.clone(), Conversation::empty(), wake.clone()).is_err());
        let error = Session::open_file("test", config, &file, wake).err().unwrap();
        assert_eq!(error.to_string(), crate::redact::RESERVED_KEY);
        assert!(!dir.exists());
    }

    /// The turn's events that say where messages went.
    fn told(s: &Session, idles: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut out = Vec::new();
        while out.iter().filter(|e: &&String| e.starts_with("idle")).count() < idles {
            assert!(Instant::now() < deadline, "{out:?}");
            std::thread::sleep(Duration::from_millis(10));
            out.extend(s.drain().into_iter().filter_map(|e| match e {
                Event::Taken(_) => Some("taken".into()),
                Event::Unsent(prompts) => {
                    Some(format!("unsent {}", prompts.into_iter().map(|p| p.text).collect::<Vec<_>>().join(",")))
                }
                Event::Idle(End::Failed { .. }) => Some("idle failed".into()),
                Event::Idle(_) => Some("idle".into()),
                _ => None,
            }));
        }
        out
    }

    /// Only a message that is saved counts as taken; one that could not be saved comes back, with
    /// those behind it, before the turn's end is told.
    #[test]
    fn a_message_that_cannot_be_saved_comes_back() {
        let dir = std::env::temp_dir().join(format!("cs-agent-unsaved-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let (open, gate) = std::sync::mpsc::channel();
        let read =
            fake::anthropic_turn(&[], &[Call("t1", "Glob", serde_json::json!({"pattern": "*"}))], Tokens::default());
        let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(read))]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.claude_home = None;
        let s = Session::open_file("s", config, &dir.join("s.jsonl"), Arc::new(|| ())).unwrap();
        *s.inner.file.as_ref().unwrap().broken.lock().unwrap() = Some("unsavable".into());

        s.send("unsavable one");
        assert_eq!(told(&s, 1), ["unsent unsavable one", "idle failed"]);

        s.send("good");
        s.send("unsavable two");
        open.send(()).unwrap();
        assert_eq!(told(&s, 1), ["taken", "unsent unsavable two", "idle failed"]);
        let (_, resumed) = History::open(&dir.join("s.jsonl"), "s", &dir, "sonnet", Default::default()).unwrap();
        assert_eq!(s.conversation().messages(), resumed.messages());
        assert!(!s.is_running());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_tool_result_is_kept_and_saved_before_the_next_request() {
        use serde_json::json;

        let dir = std::env::temp_dir().join(format!("cs-agent-result-{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("s.jsonl");
        let copied = dir.join("restarted.jsonl");
        let command = if cfg!(windows) {
            "Add-Content ran.txt once; Write-Output completed-tool"
        } else {
            "echo once >> ran.txt; echo completed-tool"
        };
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call("command", "Bash", json!({"command": command}))], Tokens::default()),
            fake::anthropic_turn(&["Continued."], &[], Tokens::default()),
            fake::anthropic_turn(&["Resumed."], &[], Tokens::default()),
        ]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.claude_home = None;
        let wake: Wake = Arc::new(|| ());
        let s = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        s.send("Run the command.");
        let until = Instant::now() + Duration::from_secs(20);
        while !s.is_asking() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        let file = s.inner.file.as_ref().unwrap();
        *file.broken.lock().unwrap() = Some("completed-tool".into());
        s.answer("command", Answer::Once);
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let events = s.drain();
            if let Some(end) = events.iter().find_map(|e| match e {
                Event::Idle(end) => Some(end),
                _ => None,
            }) {
                assert!(matches!(end, End::Failed { message, .. } if message.contains("Could not save a tool result")));
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(s.shown().iter().any(|shown| matches!(
            &shown.kind,
            crate::shown::ShownKind::Tool { id, result: Some((text, false)), .. }
                if id == "command" && text.contains("completed-tool")
        )));
        std::fs::copy(&path, &copied).unwrap();
        let torn = std::fs::read(&path).unwrap();
        assert!(!torn.ends_with(b"\n"));
        let reader = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        assert!(reader.writer_status().unwrap_err().contains(&format!("process {}", std::process::id())));
        assert!(reader.conversation().messages().iter().all(|m| !m.is_tool_response()));
        reader.send("Must wait.");
        assert_eq!(told(&reader, 1), ["unsent Must wait.", "idle failed"]);
        assert_eq!(std::fs::read(&path).unwrap(), torn, "opening a reader must not repair or append");

        s.send("Still blocked.");
        assert_eq!(told(&s, 1), ["unsent Still blocked.", "idle failed"]);
        assert_eq!(model.model_requests().len(), 1);

        let check_request = |body: serde_json::Value, output: &str, next: &str| {
            let blocks: Vec<_> =
                body["messages"].as_array().unwrap().iter().filter_map(|m| m["content"].as_array()).flatten().collect();
            let result = blocks
                .iter()
                .position(|b| {
                    b["type"] == "tool_result"
                        && b["tool_use_id"] == "command"
                        && b["content"].to_string().contains(output)
                })
                .unwrap();
            let prompt = blocks.iter().position(|b| b["text"] == next).unwrap();
            assert!(result < prompt);
        };
        *file.broken.lock().unwrap() = None;
        s.flush_results().unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(saved.starts_with(&torn), "the owner keeps the torn bytes");
        assert_eq!(saved[torn.len()], b'\n', "the repair separates the retry from the torn line");
        let (_, disk) = History::open(&path, "s", &dir, "sonnet", Default::default()).unwrap();
        assert_eq!(disk, s.conversation());
        // The turn's last wake can still hold the inner session when its window closes.
        let finishing = s.inner.clone();
        drop(s);
        reader.send("Review before continuing.");
        assert_eq!(told(&reader, 1), ["unsent Review before continuing.", "idle failed"]);
        reader.send("Continue.");
        assert_eq!(told(&reader, 1), ["taken", "idle"]);
        drop(finishing);
        let continued = model.model_requests()[1].json();
        check_request(continued.clone(), "completed-tool", "Continue.");
        assert!(!continued.to_string().contains("outcome is unknown"));

        let restarted = Session::open_file("s", config, &copied, wake).unwrap();
        restarted.send("Resume.");
        assert_eq!(told(&restarted, 1), ["taken", "idle"]);
        check_request(model.model_requests()[2].json(), "outcome is unknown", "Resume.");
        assert_eq!(std::fs::read_to_string(dir.join("ran.txt")).unwrap().lines().count(), 1);
        drop((reader, restarted));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_replacement_keeps_the_writer_and_invalidates_the_old_session() {
        let dir = std::env::temp_dir().join(format!("cs-agent-model-writer-{}", uuid::Uuid::new_v4()));
        let path = dir.join("session.jsonl");
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["First answer."], &[], Tokens::default()),
            fake::anthropic_turn(&["Second answer."], &[], Tokens::default()),
        ]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "first");
        config.cwd = dir.clone();
        config.claude_home = None;
        let wake: Wake = Arc::new(|| ());
        let old = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        old.send("First prompt.");
        assert_eq!(told(&old, 1), ["taken", "idle"]);
        let reader = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        drop(old.handle());
        assert!(reader.prepare_action().is_err());

        let mut invalid = config.clone();
        invalid.api_key = Secret::new("provider");
        assert!(old.reopen_file(invalid, wake.clone()).is_err());
        assert!(old.writer_status().is_ok() && reader.prepare_action().is_err());
        config.model = "second".into();
        let new = old.reopen_file(config, wake).unwrap();
        assert_eq!(new.conversation(), old.conversation());
        assert!(old.prepare_action().is_err());
        drop(old);
        assert!(reader.prepare_action().is_err());
        new.send("Second prompt.");
        assert_eq!(told(&new, 1), ["taken", "idle"]);
        assert_eq!(model.model_requests()[1].json()["model"], "second");
        drop(new);
        assert!(matches!(reader.prepare_action(), Err(ActionError::Changed(_))));
        assert!(reader.conversation().last().unwrap().as_concat_text().contains("Second answer."));
        drop(reader);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rebuilding_a_session_redacts_the_current_endpoint_key() {
        let dir = std::env::temp_dir().join(format!("cs-agent-rebuild-key-{}", uuid::Uuid::new_v4()));
        let path = dir.join("session.jsonl");
        let model = FakeModel::start(Vec::new());
        let first = "test-fixture-redaction-first";
        let second = "test-fixture-redaction-second";
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(first), "first");
        config.cwd = dir.clone();
        config.claude_home = None;
        let wake: Wake = Arc::new(|| ());
        let old = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        // The same rebuild is used after MCP permission changes.
        let rebuilt = old.reopen_file(config.clone(), wake.clone()).unwrap();
        rebuilt.history_file().unwrap().set_title(first).unwrap();
        config.model = "second".into();
        config.api_key = Secret::new(second);
        let switched = rebuilt.reopen_file(config, wake).unwrap();
        switched.history_file().unwrap().set_title(second).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains(first) && !disk.contains(second));
        assert_eq!(disk.matches("[key removed]").count(), 2);
        drop((old, rebuilt, switched));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn takeover_revalidates_each_action_before_writing() {
        #[derive(Debug, Clone, Copy)]
        enum Action {
            Send,
            ConfirmUndo,
            Redo,
            Compact,
            Handover,
            Switch,
            StageUndo,
        }
        for action in [
            Action::Send,
            Action::ConfirmUndo,
            Action::Redo,
            Action::Compact,
            Action::Handover,
            Action::Switch,
            Action::StageUndo,
        ] {
            for undo_changed in [true, false] {
                let dir = std::env::temp_dir().join(format!("cs-action-takeover-{}", uuid::Uuid::new_v4()));
                let path = dir.join("session.jsonl");
                let model = FakeModel::start(Vec::new());
                let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
                config.cwd = dir.clone();
                config.claude_home = None;
                let wake: Wake = Arc::new(|| ());
                let (file, _) = History::open(&path, "s", &dir, "sonnet", Default::default()).unwrap();
                for (id, text) in [("one", "First."), ("two", "Second.")] {
                    let mut prompt = Message::user().with_text(text);
                    prompt.id = Some(id.into());
                    file.message(&prompt, None).unwrap();
                }
                drop(file);
                let owner = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
                owner.stage_undo("one", false).unwrap();
                let reader = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
                let confirmed = reader.staged();
                let version = reader.version();
                let before = reader.conversation();
                if undo_changed {
                    owner.redo(false).unwrap();
                    owner.stage_undo("two", false).unwrap();
                } else {
                    owner.history_file().unwrap().message(&Message::user().with_text("Foreign prompt."), None).unwrap();
                }
                let actual_undo = owner.staged();
                drop(owner);
                let saved = std::fs::read(&path).unwrap();
                let validate = |undo: Option<&crate::undo::Staged>| {
                    assert_eq!(undo, actual_undo.as_ref(), "validate against the reloaded undo");
                    if undo == confirmed.as_ref() { Ok(()) } else { Err("confirm again".into()) }
                };
                let error = match action {
                    Action::Send => {
                        reader.send("Wait for review.");
                        assert_eq!(told(&reader, 1), ["unsent Wait for review.", "idle failed"]);
                        let reason = reader.prepare_action().unwrap();
                        assert!(!reason);
                        String::new()
                    }
                    Action::ConfirmUndo => reader.commit_undo_if(validate).unwrap_err(),
                    Action::Redo => reader.redo_if(false, validate).unwrap_err(),
                    Action::Compact => reader.compact("A summary.", version).unwrap_err(),
                    Action::Handover => reader.prepare_history_read().unwrap_err(),
                    Action::Switch => reader.reopen_file(config, wake).err().unwrap().to_string(),
                    Action::StageUndo => reader.stage_undo("one", false).unwrap_err(),
                };
                assert!(matches!(action, Action::Send) || error.contains("changed"), "{action:?}: {error}");
                assert_eq!(reader.staged(), actual_undo, "{action:?}");
                assert_eq!(reader.conversation() == before, undo_changed, "{action:?}");
                assert_eq!(std::fs::read(&path).unwrap(), saved, "{action:?}");
                assert!(model.model_requests().is_empty(), "{action:?}");
                drop(reader);
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }
}
