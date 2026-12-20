//! The blocking front of one native session: the window calls `send`, `stop` and `drain` and is
//! woken when there are events. The turn runs as one task on the agent runtime.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::exit_on_error::ExitOnErrorOperation;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{StateMachine, Step};
use oi_kit_agent::max_turns::MaxTurnsOperation;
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
use crate::history::History;
use crate::provider::{self, Client};
use crate::store::{Loaded, Observer, Store};
use crate::tools::{Context, Tools};

pub type Wake = Arc<dyn Fn() + Send + Sync>;
pub type KeyLoader = Arc<dyn Fn() -> Result<crate::Secret, String> + Send + Sync>;

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(s) = &self.subagents {
            s.stop_all();
        }
        if self.temp_undo {
            let _ = std::fs::remove_dir_all(crate::undo::Undo::dir(&self.undo));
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
    inner: Arc<Inner>,
}

struct Inner {
    id: String,
    config: Config,
    client: Mutex<Option<Arc<Client>>>,
    key_changed: Arc<AtomicBool>,
    key_loader: Option<KeyLoader>,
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
}

#[derive(Default)]
struct State {
    running: bool,
    cancel: Option<CancellationToken>,
    queue: VecDeque<Prompt>,
    /// Calls waiting for the user's answer; the turn goes on when every one is answered.
    asking: Vec<String>,
}

/// What the user sends: text and the pictures with it, each its media type and base64 data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Prompt {
    pub text: String,
    pub pictures: Vec<(String, String)>,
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
        m.with_generated_id_if_missing()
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

/// The queue the window drains, and the call that wakes it.
#[derive(Clone)]
struct Events {
    queue: Arc<Mutex<Vec<Event>>>,
    wake: Wake,
}

impl Events {
    /// Queues `event` without waking the window: for a caller that holds the session's state and
    /// wakes once it has let go ([`Self::wake`]).
    fn queue(&self, event: Event) {
        self.queue.lock().unwrap().push(event);
    }

    fn wake(&self) {
        (self.wake)();
    }

    fn push(&self, events: impl IntoIterator<Item = Event>) {
        let mut any = false;
        {
            let mut q = self.queue.lock().unwrap();
            for e in events {
                q.push(e);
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
}

impl Session {
    /// A session kept in memory only, with the given history.
    pub fn open(id: impl Into<String>, config: Config, history: Conversation, wake: Wake) -> anyhow::Result<Session> {
        Self::with_store(id.into(), config, history, None, wake, false, None)
    }

    /// A session kept in a JSONL file: read back if it exists, every change appended to it.
    pub fn open_file(
        id: impl Into<String>,
        config: Config,
        file: &std::path::Path,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        let id = id.into();
        let (history, conversation) = History::open(file, &id, &config.cwd, &config.model)?;
        Self::with_store(id, config, conversation, Some(Arc::new(history)), wake, false, None)
    }

    /// Opens a tab's history on the window thread and builds its client on the first turn's worker.
    pub fn open_tab(
        id: String,
        config: Config,
        file: Option<&std::path::Path>,
        wake: Wake,
        key_loader: Option<KeyLoader>,
    ) -> anyhow::Result<Session> {
        let (history, store) = match file {
            Some(file) => {
                let (store, history) = History::open(file, &id, &config.cwd, &config.model)?;
                (history, Some(Arc::new(store)))
            }
            None => (Conversation::empty(), None),
        };
        Self::with_store(id, config, history, store, wake, true, key_loader)
    }

    fn with_store(
        id: String,
        mut config: Config,
        history: Conversation,
        file: Option<Arc<History>>,
        wake: Wake,
        defer_client: bool,
        key_loader: Option<KeyLoader>,
    ) -> anyhow::Result<Session> {
        // Assembled once: the same text on every request of the session, for the provider's cache.
        if config.system_prompt.is_empty() {
            config.system_prompt = crate::prompt::system(&crate::prompt::Environment::here(&config.cwd));
        }
        let client = if defer_client { None } else { Some(Arc::new(provider::build_for_session(&config, &id)?)) };
        let events = Events { queue: Arc::new(Mutex::new(Vec::new())), wake };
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
        {
            let conversation = store.snapshot();
            undo.forget_staged_unless(|id| conversation.messages().iter().any(|m| m.id.as_deref() == Some(id)));
        }
        let cx = Context::new(config.cwd.clone())
            .with_undo(undo.clone())
            .with_rules(config.rules.clone())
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
            Arc::new(crate::subagents::Subagents::new(&id, config.clone(), dir, key_loader.clone()))
        });
        if let Some(s) = &subagents {
            tools = tools.with_subagents(s.clone(), &config.subagent_models, s.agents());
        }
        tools = tools.with_skills(crate::skills::load(&config.cwd, config.claude_home.as_deref()));
        tools = tools.with_search(config.search.clone());
        let tools = Arc::new(tools);
        {
            let events = events.clone();
            tools.context().shells.set_notify(Arc::new(move || events.push([Event::Shells])));
        }
        if let Some(s) = &subagents {
            let events = events.clone();
            s.set_notify(Arc::new(move || events.push([Event::Children])));
        }
        if let Some(m) = mcp.as_ref().filter(|_| own_mcp) {
            let events = events.clone();
            m.set_notify(Arc::new(move || events.push([Event::Mcp])));
        }
        // Calls that asked before the session was closed ask again: the conversation reopens
        // paused at them.
        let asks = crate::approval::pending(&store.snapshot());
        let state = State { asking: asks.iter().map(|a| a.id.clone()).collect(), ..State::default() };
        events.push(asks.into_iter().map(|a| Event::Ask { id: a.id, name: a.name, input: a.input }));
        let state = Arc::new(Mutex::new(state));
        let titling = AtomicBool::new(file.as_ref().is_some_and(|f| f.title().is_some()));
        Ok(Session {
            inner: Arc::new(Inner {
                id,
                config,
                client: Mutex::new(client),
                key_changed: Arc::default(),
                key_loader,
                store,
                tools,
                events,
                state,
                file,
                undo,
                temp_undo,
                titling,
                subagents,
            }),
        })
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
        if self.is_running() || self.is_asking() {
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
        self.inner.undo.stage(message_id, &prompts, files)
    }

    /// Redo: the staged undo is taken back. The files changed since it are listed, left as they are.
    pub fn redo(&self, restore_files: bool) -> Result<Vec<std::path::PathBuf>, String> {
        self.inner.undo.redo(restore_files)
    }

    /// Makes the staged undo final before a new prompt: the undone messages leave the conversation.
    pub fn commit_undo(&self) -> Result<(), String> {
        if self.is_running() || self.is_asking() {
            return Err("Stop the turn before undoing.".into());
        }
        self.inner.commit_staged()
    }

    /// Goes on from `summary` (roadmap M5 L1): the model reads it in place of the conversation so
    /// far, which stays in the history and on screen. `basis` is [`Self::version`] when the
    /// summary's writing started: a conversation that moved on since is not compacted, since the
    /// summary would miss what came after.
    pub fn compact(&self, summary: &str, basis: u64) -> Result<(), String> {
        if self.is_running() || self.is_asking() {
            return Err("The conversation was not compacted: a turn was running.".into());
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
        let compacted = crate::compaction::compacted(conversation.messages(), summary);
        self.inner.store.replace(compacted).map_err(|e| format!("Could not save the compaction: {e}"))
    }

    /// The history owned by this session, for checking the basis of a summary.
    pub fn history_file(&self) -> Option<Arc<History>> {
        self.inner.file.clone()
    }

    /// The session's background shells, oldest first.
    pub fn shells(&self) -> Vec<crate::tools::shells::ShellInfo> {
        self.inner.tools.context().shells.list()
    }

    /// Another handle on this session.
    pub(crate) fn handle(&self) -> Session {
        Session { inner: self.inner.clone() }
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
        let Some(prompt) = first_prompt(&self.inner.store.snapshot()) else { return };
        if self.inner.titling.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move {
            // Its own client, outside the conversation's: under the session's name, this one-off
            // history would end the gateway's kept process and its cache.
            let Ok(config) = inner.config_with_key() else {
                inner.titling.store(false, Ordering::SeqCst);
                return;
            };
            let Ok(client) = provider::build(&config) else { return };
            let ask = Message::user().with_text(prompt);
            let Ok((reply, _)) = client.provider.complete(&client.model, TITLER, &[ask], &[]).await else {
                return;
            };
            let Some(title) = clean_title(&reply.as_concat_text()) else { return };
            if file.set_title(&title).is_ok() {
                inner.events.push([Event::Title(title)]);
            }
        });
    }

    /// Sends a message. While a turn runs it waits and goes when the turn ends. While calls wait
    /// for an answer, they are left unrun and the message starts the next turn.
    pub fn send(&self, prompt: impl Into<Prompt>) {
        let text: Prompt = prompt.into();
        let mut state = self.inner.state.lock().unwrap();
        if state.running {
            state.queue.push_back(text);
            return;
        }
        let unanswered = !std::mem::take(&mut state.asking).is_empty();
        state.running = true;
        let cancel = CancellationToken::new();
        state.cancel = Some(cancel.clone());
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move {
            if unanswered {
                inner.close_asks().await;
            }
            // A staged undo is made final before the next message, whichever way it is sent, so
            // the model never reads undone turns over files that were put back.
            if let Err(e) = inner.commit_staged() {
                inner.finish(End::Failed { kind: event::Failure::Other, message: e });
                return;
            }
            if let Err(e) = inner.store.append(text.message(text.text.clone())) {
                inner.finish(End::Failed {
                    kind: event::Failure::Other,
                    message: format!("Could not save the message: {e}"),
                });
                return;
            }
            inner.run(cancel).await
        });
    }

    /// Answers a call that asked. An answer for a call that is not waiting is ignored. When the
    /// last waiting call is answered, the turn goes on.
    pub fn answer(&self, id: &str, answer: Answer) {
        let mut state = self.inner.state.lock().unwrap();
        let Some(at) = state.asking.iter().position(|a| a == id) else { return };
        state.asking.remove(at);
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
            self.inner.finish(End::Failed {
                kind: event::Failure::Other,
                message: format!("Could not save the answer: {e}"),
            });
            return;
        }
        if !state.asking.is_empty() {
            return;
        }
        state.running = true;
        let cancel = CancellationToken::new();
        state.cancel = Some(cancel.clone());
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
    /// behind the turn come back as [`Event::Unsent`].
    pub fn stop(&self) {
        if let Some(s) = &self.inner.subagents {
            s.stop_all();
        }
        let mut state = self.inner.state.lock().unwrap();
        if let Some(cancel) = &state.cancel {
            cancel.cancel();
        }
        let unsent: Vec<String> = state.queue.drain(..).map(|p| p.text).collect();
        let asking = !std::mem::take(&mut state.asking).is_empty() && !state.running;
        if asking {
            state.running = true;
        }
        drop(state);
        if !unsent.is_empty() {
            self.inner.events.push([Event::Unsent(unsent)]);
        }
        if asking {
            let inner = self.inner.clone();
            crate::runtime::get().spawn(async move {
                inner.close_asks().await;
                inner.finish(End::Stopped);
            });
        }
    }

    pub fn uses_custom_endpoint(&self) -> bool {
        self.inner.config.provider.is_none()
    }

    /// Where its model's data is looked up ([`Config::catalogue`]).
    pub fn catalogue(&self) -> &str {
        self.inner.config.catalogue()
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
        let mut state = self.inner.state.lock().unwrap();
        match state.queue.iter().position(|p| p.text == text) {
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

    pub fn is_running(&self) -> bool {
        self.inner.state.lock().unwrap().running
    }

    /// The events since the last call.
    pub fn drain(&self) -> Vec<Event> {
        std::mem::take(&mut *self.inner.events.queue.lock().unwrap())
    }

    /// Set this after replacing the tab's saved key to rebuild its client on the next request.
    pub fn key_change_flag(&self) -> Arc<AtomicBool> {
        self.inner.key_changed.clone()
    }

    /// The conversation as stored.
    pub fn conversation(&self) -> Conversation {
        self.inner.store.snapshot()
    }

    /// The conversation as the window shows it.
    pub fn shown(&self) -> Vec<crate::shown::Shown> {
        crate::shown::shown(&self.inner.store.snapshot())
    }

    /// A number that changes whenever the conversation does, so the window rebuilds its view
    /// only then.
    pub fn version(&self) -> u64 {
        self.inner.store.version()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(cancel) = &self.inner.state.lock().unwrap().cancel {
            cancel.cancel();
        }
    }
}

impl Inner {
    fn config_with_key(&self) -> Result<Config, String> {
        let mut config = self.config.clone();
        if let Some(load) = &self.key_loader {
            config.api_key = load()?;
        }
        Ok(config)
    }

    fn client(&self) -> Result<Arc<Client>, String> {
        let mut slot = self.client.lock().unwrap();
        if self.key_changed.swap(false, Ordering::AcqRel) {
            *slot = None;
        }
        if let Some(client) = &*slot {
            return Ok(client.clone());
        }
        let config = self.config_with_key()?;
        let client = Arc::new(provider::build_for_session(&config, &self.id).map_err(|e| e.to_string())?);
        *slot = Some(client.clone());
        Ok(client)
    }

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
        self.undo.commit(&prompts)
    }

    /// Ends the turn without running it.
    fn finish(&self, end: End) {
        let mut state = self.state.lock().unwrap();
        state.running = false;
        state.cancel = None;
        state.queue.clear();
        drop(state);
        self.events.push([Event::Idle(end)]);
    }

    async fn run(self: Arc<Self>, mut cancel: CancellationToken) {
        loop {
            let end = self.turn(cancel.clone()).await;
            if end.is_none() {
                // Calls wait for an answer: the turn is paused, not over (`turn` set the state).
                return;
            }
            let next = {
                let mut state = self.state.lock().unwrap();
                let next = match state.queue.pop_front() {
                    Some(text) if !cancel.is_cancelled() => {
                        cancel = CancellationToken::new();
                        state.cancel = Some(cancel.clone());
                        Some(text)
                    }
                    _ => {
                        state.running = false;
                        state.cancel = None;
                        None
                    }
                };
                // Queued with the state already settled and still held: whoever wakes on Idle sees
                // the session no longer running (when nothing was queued), and a message sent now
                // starts its turn after this Idle, not before it. The wake comes once it is let go.
                self.events.queue(Event::Idle(end.unwrap()));
                next
            };
            self.events.wake();
            match next {
                Some(text) => {
                    if let Err(e) = self.store.append(text.message(text.text.clone())) {
                        self.finish(End::Failed {
                            kind: event::Failure::Other,
                            message: format!("Could not save the message: {e}"),
                        });
                        return;
                    }
                }
                None => return,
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
        let client = match self.client() {
            Ok(client) => client,
            Err(message) => return Some(End::Failed { kind: event::Failure::Other, message }),
        };
        let request_provider = if self.key_loader.is_some() {
            Arc::new(reload::Reloading { session: self.clone(), original: client.provider.clone() })
                as Arc<dyn oi_kit_providers::base::Provider>
        } else {
            client.provider.clone()
        };
        let runner: InferenceRunner<'_, Loaded, crate::store::Effect> =
            InferenceRunner::new(request_provider, client.model.clone()).with_request_preparer(Arc::new(
                crate::machine::Preparer { system: self.config.system_prompt.clone() },
            ));
        let tools: ToolOperation<Loaded> = ToolOperation::new().with_provider(self.tools.clone());
        let approval = ToolApprovalOperation::new(Arc::new(crate::approval::Policy {
            rules: self.config.rules.clone(),
            cwd: self.config.cwd.clone(),
            quiet: crate::mcp::Mcp::quiet_names(&self.config.mcp_servers),
            sandboxed_calls: self.tools.cx.sandboxed_calls(),
            folder_calls: self.tools.cx.folder_calls(),
        }));
        let state = self.state.clone();
        let take: crate::steer::Take = Arc::new(move || state.lock().unwrap().queue.drain(..).collect());
        let steps: Vec<Step<'_, Loaded, crate::store::Effect>> = vec![
            Step::Operation(Arc::new(ExitOnErrorOperation)),
            Step::Operation(Arc::new(approval)),
            Step::Operation(Arc::new(tools)),
            Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
            Step::Operation(Arc::new(MaxTurnsOperation::new(self.config.max_turns))),
            Step::Operation(Arc::new(crate::steer::Steer { take, wrapped: self.config.provider.is_none() })),
            Step::Inference(Arc::new(runner)),
        ];
        let machine = StateMachine::new(steps, cancel.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let events = self.events.clone();
        let forward = tokio::spawn(async move {
            while let Some(e) = rx.recv().await {
                if let AgentEvent::Message(m) = e {
                    let mut out = Vec::new();
                    event::from_message(&m, &mut out);
                    events.push(out);
                }
            }
        });
        let result = machine.run(&self.store, &self.id, &emit).await;
        drop(emit);
        drop(machine);
        let _ = forward.await;
        if cancel.is_cancelled() {
            return Some(End::Stopped);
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
                Some(event::end_of(conversation.last()))
            }
            Err(e) => Some(End::Failed { kind: event::Failure::Other, message: e.to_string() }),
        }
    }
}

mod reload;

#[cfg(test)]
mod tab_tests {
    use super::*;

    #[test]
    fn opening_a_tab_defers_building_the_provider_client() {
        let mut config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::new(""), "model");
        config.system_prompt = "Test".into();
        config.claude_home = None;
        let session = Session::open_tab("tab".into(), config, None, Arc::new(|| {}), None).unwrap();
        assert!(session.inner.client.lock().unwrap().is_none());
    }

    #[test]
    fn replacing_a_saved_key_discards_the_cached_client() {
        let config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::new(""), "model");
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = reads.clone();
        let load: KeyLoader = Arc::new(move || {
            let n = counted.fetch_add(1, Ordering::Relaxed);
            Ok(crate::Secret::new(format!("fixture-{n}")))
        });
        let session = Session::open_tab("replace-key".into(), config, None, Arc::new(|| {}), Some(load)).unwrap();
        let old = session.inner.client().unwrap();
        session.key_change_flag().store(true, Ordering::Release);
        let new = session.inner.client().unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(reads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_client_can_retry_after_the_key_arrives() {
        let config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::new(""), "model");
        let ready = Arc::new(AtomicBool::new(false));
        let load: KeyLoader = {
            let ready = ready.clone();
            Arc::new(move || {
                ready
                    .load(Ordering::Relaxed)
                    .then(|| crate::Secret::new("fixture"))
                    .ok_or_else(|| "A save is in progress.".to_owned())
            })
        };
        let session = Session::open_tab("tab-key".into(), config, None, Arc::new(|| {}), Some(load)).unwrap();
        assert!(session.inner.client().is_err());
        ready.store(true, Ordering::Relaxed);
        assert!(session.inner.client().is_ok());
    }
}
