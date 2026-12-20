//! The native agent's side of a chat tab (docs/NATIVE-AGENT-PLAN.md, N7): a [`Port`] over one
//! `claude_switch_agent::Session`, so the OpenCode chat pane draws it unchanged. Commands become
//! session calls; the session's events and its conversation become [`Update`]s.
//!
//! The conversation is rebuilt into items only when the session's version moves, and the items
//! are sent as a diff (a reset only the first time). Streamed text that is not in the stored
//! conversation yet is shown from the events, under its message, until the stored one has it.
//! Commands the agent does not have (models, agents, slash commands, compaction, undo, sessions)
//! are answered with a notice and their text put back, never dropped.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use claude_switch_agent::shown::{Shown, ShownKind};
use claude_switch_agent::{Answer, End, Event, Failure, Session};
use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind, ToolCard, ToolState};

use crate::opencode_chat::panels::{
    Child, ChildState, DiffLoadState, FileDiffItem, FileDiffStatus, MAX_DIFF_FILES, MAX_PATCH_BYTES, McpLoadState,
    McpServer, McpStatus, Shell, TodoItem, TodoStatus,
};
use crate::opencode_chat::types::{
    Activity, Ask, AskKey, Choice, Command, CommandInfo, Decision, Field, FieldKind, FormAsk, LinkState, ModelInfo,
    ModelRef, Outgoing, PermissionAsk, Port, PromptText, RevertBusy, RevertFile, RevertInfo, RunState, SendState,
    SessionCheck, SessionList, SessionSummary, SessionTarget, Status, Step, StepKind, Update,
};
use claude_switch_agent::commands::CustomCommand;
use claude_switch_agent::subagents::ChildState as SubState;
use claude_switch_agent::tools::question::{self, Question};
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::undo::{FileChange, Staged};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) mod goal;
pub(crate) mod limit;

pub type Wake = Arc<dyn Fn() + Send + Sync>;
/// A written summary with the conversation's version it covers, or why there is none.
pub type Summarized = Result<(String, u64), String>;
const CONTEXT_FULL: &str = "The conversation no longer fits the model. Hand it over to a new tab.";
#[derive(Debug)]
pub enum CompactionOutcome {
    Applied,
    Discarded,
    Failed,
}
pub const ENDPOINT_CHANGED: &str =
    "This tab's endpoint changed. Choose a model again or restore the endpoint in Settings.";

/// What the tab reads of its chat without the pane: the context in use and how the last turn
/// ended, for the handover point (N8).
#[derive(Default)]
pub struct Meter {
    pub(crate) limit: Mutex<limit::Limit>,
    pub(crate) goal: Mutex<Option<goal::Goal>>,
    pub endpoint_changed: std::sync::atomic::AtomicBool,
    pub history_changed: std::sync::atomic::AtomicBool,
    /// Tokens in the context at the newest model call.
    pub tokens: std::sync::atomic::AtomicU64,
    /// The last turn ended because the conversation no longer fits the model.
    pub full: std::sync::atomic::AtomicBool,
    /// No turn runs and nothing waits for an answer.
    pub idle: std::sync::atomic::AtomicBool,
    /// Calls of MCP servers do (a worker's job): a model pick waits for them.
    pub jobs: std::sync::atomic::AtomicBool,
    /// What "Always" saved since the window last looked: command prefixes (`true`) or path
    /// globs, already in the session's rules; the window keeps them in Settings.
    pub always: Mutex<Vec<(bool, Vec<String>)>>,
    /// The model and effort the picker chose; the window moves the tab to it once its turn is
    /// over.
    pub switch: Mutex<Option<ModelRef>>,
    /// Servers of the folder's `.mcp.json` that `/mcp allow` let run; the window saves them in
    /// Settings and starts the tab's session again once its turn is over.
    /// Project servers allowed with `/mcp allow`: name and the mark of the entry as shown.
    pub allow_mcp: Mutex<Vec<(String, String)>>,
    /// `/compact` was asked (M5 L1): the window writes the summary once the tab is idle.
    pub compact: std::sync::atomic::AtomicBool,
    /// Access to the session for history reads and close, while the pane owns it.
    session: Mutex<Weak<Session>>,
    /// Since when the tab is idle, for the cold-cache rule; `None` while a turn runs.
    pub idle_since: Mutex<Option<std::time::Instant>>,
    /// A summary the window wrote and the version it was written from, or why none was, with
    /// whether it is an automatic one, said by its muted line alone. The pane compacts the
    /// session with it at its next drain.
    pub compacted: Mutex<Option<(bool, Summarized)>>,
    pub compaction_outcome: Mutex<Option<CompactionOutcome>>,
}

impl Meter {
    pub(crate) fn session(&self) -> Option<Arc<Session>> {
        self.session.lock().unwrap().upgrade()
    }
}

/// The saved sessions a tab's `/sessions` picker offers, newest first. Run off the window thread.
pub type Lister = Arc<dyn Fn() -> Vec<SessionSummary> + Send + Sync>;
/// A list read off the window thread, by request, until the next drain takes it.
type Listed = Arc<Mutex<Option<(u64, Vec<SessionSummary>)>>>;

/// Prompts, with what follows each, in one page of a long conversation.
pub const PAGE_PROMPTS: usize = 40;

/// The tab's own command: how many subagents run at once (E10: 4 unless set in the chat).
pub const SUBAGENTS: &str = "subagents";

/// The tab's own command: the MCP servers, and `/mcp allow NAME` for a project's (E5).
pub const MCP: &str = "mcp";

/// The built-in slash commands a native tab answers.
pub const CLIENT_COMMANDS: &[&str] = &["model", "redo", "sessions", "undo"];

/// What a native tab says when asked for something only OpenCode does.
pub const NOT_HERE: &str = "The native agent does not do that yet.";
/// Said when `/compact` is taken: the summary is written with the handover writer in Settings.
pub const COMPACTING: &str = "Writing a summary to compact this conversation, with the handover writer in Settings…";
/// Said when a model is picked while calls of MCP servers run in the background.
pub const WAITS_FOR_JOBS: &str =
    "The model changes once the background calls in the Shells panel have ended: they would end with this session.";
/// Said once a compaction that was asked for (`/compact` or the menu) has landed. An automatic one
/// is quiet: the muted line alone.
pub const COMPACTED: &str =
    "Compacted: the model goes on from the summary. The earlier conversation stays above and in its file.";

/// The worker jobs that `run` calls of MCP servers started in `shown`, before message `undone`.
fn worker_runs_of(
    shown: &[claude_switch_agent::shown::Shown],
    undone: Option<usize>,
) -> Vec<crate::opencode_chat::panels::WorkerRun> {
    use crate::opencode_chat::panels::WorkerRun;
    use crate::opencode_chat::session::worker_runs::started_jobs;
    let mut runs: Vec<WorkerRun> = Vec::new();
    for s in shown.iter().filter(|s| undone.is_none_or(|at| s.message < at)) {
        let ShownKind::Tool { id, name, input, result: Some((text, false)) } = &s.kind else { continue };
        if !(name.starts_with(claude_switch_agent::mcp::PREFIX) && name.ends_with("__run")) {
            continue;
        }
        let Some((job, worker)) = started_jobs(text).into_iter().next() else { continue };
        if runs.iter().any(|r| r.job == job) {
            continue;
        }
        let mut call = claude_switch_core::bridge::WorkerCall::from_input(input);
        if call.worker.is_none() {
            call.worker = worker;
        }
        runs.push(WorkerRun { job, call: id.clone(), input: call, started: Some(s.created * 1000), state: None });
    }
    runs
}

/// The MCP panel's word for a `.mcp.json` server that waits for `/mcp allow`.
pub const MCP_NOT_ALLOWED: &str = "not allowed yet";

/// The window's end of one native chat.
pub struct NativePort {
    inner: Mutex<Inner>,
    wake: Wake,
}

struct Inner {
    session: Arc<Session>,
    status: Status,
    status_changed: bool,
    endpoint_warning: bool,
    history_warning: bool,
    items: BTreeMap<ItemId, Item>,
    /// The conversation's version the items were built from; `None` before the first build.
    built: Option<u64>,
    /// Pieces streamed but not yet in the stored conversation: message id, text, reasoning.
    live: Vec<(String, String, bool)>,
    /// Sent messages not in the conversation yet, oldest first, with their text.
    waiting: BTreeMap<String, (String, PromptText)>,
    /// Updates that go out before the next items and status (text put back).
    early: Vec<Update>,
    /// Stop and send the held messages once the turn has stopped ("Stop and send now").
    send_after_stop: bool,
    context_window: Option<u64>,
    meter: Arc<Meter>,
    /// Prompts' pictures as the pane shows them, decoded once, by message and block.
    pictures: BTreeMap<(usize, usize), Vec<claude_switch_core::transcript::Picture>>,
    /// The questions of each call shown as a form, by call id.
    forms: std::collections::HashMap<AskKey, Vec<Question>>,
    /// The custom commands of `~/.claude/commands` and the folder's `.claude/commands`, read when
    /// the tab opens and after each turn.
    custom: Vec<CustomCommand>,
    /// Where `~/.claude` is; `None` reads only the project's commands.
    home: Option<PathBuf>,
    /// The folder's `.mcp.json` servers that wait for `/mcp allow`, by name.
    /// The folder's `.mcp.json` servers not allowed yet: name, what runs, and its mark.
    mcp_waiting: Vec<(String, String, String)>,
    /// The subagent whose conversation the pane shows instead of the tab's.
    viewing: Option<String>,
    /// The subagent and its conversation's version the items were built from.
    child_built: Option<(String, u64)>,
    /// An undo asked for while a turn ran: staged once the turn is over.
    pending_undo: Option<(String, bool)>,
    /// A finished turn would have asked for the title while a goal might still want the last model
    /// calls: it is asked for once no goal does.
    title_waits: bool,
    /// How many pages of prompts are drawn, from the newest (Earlier adds one).
    pages: usize,
    /// Prompts in a page: `PAGE_PROMPTS`, fewer in tests.
    page: usize,
    lister: Option<Lister>,
    /// A list read for the picker, waiting for the next drain: its request and rows.
    listed: Listed,
    /// The last list given to the picker: a choice is checked against it.
    known: Vec<SessionSummary>,
    wake: Wake,
}

impl NativePort {
    /// A port over `session`. The first drain gives the whole conversation and the status.
    /// The models the picker offers; without it, only the tab's own.
    pub fn with_models(self, models: Vec<ModelInfo>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            if !models.is_empty() {
                inner.status.models = models;
                inner.status_changed = true;
            }
        }
        self
    }

    #[cfg(test)]
    fn with_page(self, page: usize) -> NativePort {
        self.inner.lock().unwrap().page = page;
        self
    }

    #[cfg(test)]
    fn with_home(self, home: Option<PathBuf>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.home = home;
            inner.load_commands();
        }
        self
    }

    /// The servers of the folder's `.mcp.json` that wait for `/mcp allow`: shown, not run.
    pub fn with_mcp_waiting(self, names: Vec<(String, String, String)>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.mcp_waiting = names;
            inner.mcp_panel();
            inner.load_commands();
        }
        self
    }

    /// Where the `/sessions` picker reads the folder's saved sessions; without it, it has none.
    pub fn with_sessions(self, lister: Option<Lister>) -> NativePort {
        self.inner.lock().unwrap().lister = lister;
        self
    }

    pub fn with_unsent(self, unsent: Vec<crate::opencode_chat::types::Unsent>) -> Self {
        {
            let mut inner = self.inner.lock().unwrap();
            for prompt in unsent {
                inner.set_outgoing(&prompt.id, prompt.text, SendState::Held);
            }
        }
        self
    }

    pub fn new(
        session: Session,
        model: ModelRef,
        context_window: Option<u64>,
        meter: Arc<Meter>,
        wake: Wake,
    ) -> NativePort {
        let session = Arc::new(session);
        *meter.session.lock().unwrap() = Arc::downgrade(&session);
        let images = claude_switch_agent::probe::takes_pictures(session.format(), &model.id);
        let mut status = Status {
            link: LinkState::Ready { version: "native".into() },
            loaded: true,
            model: Some(model.clone()),
            models: vec![ModelInfo {
                provider: model.provider.clone(),
                id: model.id.clone(),
                name: model.id.clone(),
                variants: Vec::new(),
                images,
            }],
            ..Status::default()
        };
        status.title = session.title();
        status.notice = session.writer_status().err();
        status.revert = session.staged().map(|s| revert_info(&s, session.cwd(), 0));
        status.client_commands = Some(CLIENT_COMMANDS);
        status.panels.context.limit = context_window;
        let mut inner = Inner {
            session,
            status,
            status_changed: true,
            endpoint_warning: false,
            history_warning: false,
            items: BTreeMap::new(),
            built: None,
            live: Vec::new(),
            waiting: BTreeMap::new(),
            forms: Default::default(),
            pictures: BTreeMap::new(),
            early: Vec::new(),
            send_after_stop: false,
            context_window,
            meter,
            pages: 1,
            pending_undo: None,
            title_waits: false,
            mcp_waiting: Vec::new(),
            viewing: None,
            child_built: None,
            custom: Vec::new(),
            home: claude_switch_agent::commands::home(),
            page: PAGE_PROMPTS,
            lister: None,
            listed: Arc::new(Mutex::new(None)),
            known: Vec::new(),
            wake: wake.clone(),
        };
        inner.turn_diff();
        inner.mcp_panel();
        inner.load_commands();
        NativePort { inner: Mutex::new(inner), wake }
    }
}

impl Port for NativePort {
    fn send(&self, command: Command) -> bool {
        self.inner.lock().unwrap().command(command);
        (self.wake)();
        true
    }

    fn drain(&self) -> Vec<Update> {
        self.inner.lock().unwrap().drain()
    }
}

impl Inner {
    fn ack(&mut self, operation: u64) {
        if operation > self.status.acknowledged_operation {
            self.status.acknowledged_operation = operation;
            self.status_changed = true;
        }
    }

    fn notice(&mut self, text: &str) {
        self.status.notice = Some(text.to_owned());
        self.status_changed = true;
    }

    fn refuse(&mut self, operation: u64, id: &str, text: PromptText) {
        self.ack(operation);
        self.notice(NOT_HERE);
        self.early.push(Update::PutBack { id: id.to_owned(), text });
    }

    /// A goal is active and may still ask for a model call: its review, or its next round.
    fn goal_may_call(&self) -> bool {
        self.meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active)
    }

    fn start_turn(&mut self) {
        if self.status.run != RunState::Running {
            self.status.run = RunState::Running;
            self.status.turn_number += 1;
            self.status_changed = true;
        }
    }

    fn send_text(&mut self, id: String, text: PromptText) {
        self.meter.limit.lock().unwrap().clear();
        match self.session.prepare_action() {
            Ok(true) => {
                self.status.notice = None;
                self.status_changed = true;
            }
            Ok(false) => {}
            Err(claude_switch_agent::session::ActionError::Changed(why)) => {
                self.status.outgoing.retain(|outgoing| outgoing.id != id);
                self.early.push(Update::PutBack { id, text });
                self.notice(why);
                return;
            }
            Err(why) => {
                self.set_outgoing(&id, text, SendState::Held);
                self.notice(&why.to_string());
                return;
            }
        }
        let idle = !self.session.is_running();
        let pictures =
            text.pictures.iter().filter_map(|p| Some((p.media_type.clone(), STANDARD.encode(p.bytes()?)))).collect();
        let prompt = claude_switch_agent::Prompt { text: text.full.clone(), pictures };
        let submission = if text.handover { self.session.send_handover(prompt) } else { self.session.send(prompt) };
        let state = if idle { SendState::Sending } else { SendState::Queued };
        self.set_outgoing(&id, text.clone(), state);
        self.waiting.insert(submission, (id, text));
        self.start_turn();
    }

    fn set_outgoing(&mut self, id: &str, text: PromptText, state: SendState) {
        match self.status.outgoing.iter_mut().find(|o| o.id == id) {
            Some(o) => o.state = state,
            None => self.status.outgoing.push(Outgoing { id: id.to_owned(), text, state }),
        }
        self.status_changed = true;
    }

    /// "Always" for call `id`: what its card offered to save goes into the session's rules now and
    /// to the window, which keeps it in Settings.
    fn always(&mut self, key: &AskKey) {
        let Some(ask) = self.status.asks.iter().find_map(|a| match a {
            Ask::Permission(p) if &p.key == key && !p.save.is_empty() => Some(p.clone()),
            _ => None,
        }) else {
            return;
        };
        let command = ask.action == "bash";
        {
            let mut rules = self.session.rules().write().unwrap();
            for pattern in &ask.save {
                if command { rules.add_command(pattern) } else { rules.add_path(pattern) }
            }
        }
        self.meter.always.lock().unwrap().push((command, ask.save));
    }

    /// A call that waits for the user, the session's own (`subagent` none) or a subagent's: a
    /// form for questions, else a permission card.
    fn add_ask(&mut self, session: &str, id: String, name: String, input: Value, subagent: Option<String>) {
        let key = AskKey { session: session.to_owned(), id: id.clone(), revision: 0 };
        if name == question::NAME {
            match question::questions(&input) {
                Ok(questions) => {
                    let mut form = form_ask(key.clone(), &questions);
                    form.subagent = subagent;
                    self.status.asks.push(Ask::Form(form));
                    self.forms.insert(key, questions);
                    self.status_changed = true;
                }
                // Questions the form cannot show go back to the model as an error.
                Err(e) => {
                    let answer = Answer::Error(format!("The questions could not be shown: {e}"));
                    if session == self.session.id() {
                        self.session.answer(&id, answer);
                        if self.status.asks.is_empty() {
                            self.start_turn();
                        }
                    } else {
                        self.session.answer_child(session, &id, answer);
                    }
                }
            }
            return;
        }
        let save = if subagent.is_some() {
            // A subagent's card offers no Always: the rule would be the tab's, decided on a
            // call the user may not be reading closely.
            Vec::new()
        } else {
            claude_switch_agent::rules::Rules::would_save(
                self.session.cwd(),
                claude_switch_agent::command_safety::Shell::here(),
                &name,
                &input,
            )
        };
        let resources = ["command", "file_path", "path"]
            .iter()
            .find_map(|k| input[*k].as_str())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();
        self.status.asks.push(Ask::Permission(PermissionAsk {
            key,
            subagent,
            action: name.to_lowercase(),
            resources,
            save,
            message: None,
            incomplete: false,
        }));
        self.status_changed = true;
    }

    /// The Agents panel and the subagents' asks, as the session has them now.
    fn children(&mut self) {
        let list = self.session.children();
        let endpoint = self.status.model.as_ref().map(|m| m.provider.clone()).unwrap_or_default();
        let rows: Vec<Child> = list
            .iter()
            .map(|c| Child {
                model: Some(ModelRef { provider: endpoint.clone(), id: c.model.clone(), variant: None }),
                id: c.id.clone(),
                parent: self.session.id().to_owned(),
                name: c.kind.clone(),
                title: c.title.clone(),
                state: match c.state {
                    SubState::Waiting => ChildState::Waiting,
                    SubState::Running | SubState::Asking => ChildState::Running,
                    SubState::Done => ChildState::Finished,
                    SubState::Failed => ChildState::Failed,
                    SubState::Stopped => ChildState::Stopped,
                },
                started: c.started_ms,
                ended: c.ended_ms,
            })
            .collect();
        if self.viewing.as_ref().is_some_and(|id| !rows.iter().any(|c| &c.id == id)) {
            self.viewing = None;
            self.status.panels.viewing = None;
            self.child_built = None;
            self.built = None;
        }
        if *self.status.panels.children != rows {
            self.status.panels.children = Arc::new(rows);
            self.status_changed = true;
        }
        // Asks of children that no longer wait go; new ones come.
        let own = self.session.id().to_owned();
        let waiting: Vec<(String, String)> =
            list.iter().flat_map(|c| c.asks.iter().map(|a| (c.id.clone(), a.id.clone()))).collect();
        let before = self.status.asks.len();
        self.status.asks.retain(|a| {
            let k = match a {
                Ask::Permission(p) => &p.key,
                Ask::Form(f) => &f.key,
            };
            k.session == own || waiting.contains(&(k.session.clone(), k.id.clone()))
        });
        if self.status.asks.len() != before {
            self.status_changed = true;
        }
        for c in &list {
            for a in &c.asks {
                let shown = self.status.asks.iter().any(|x| match x {
                    Ask::Permission(p) => p.key.session == c.id && p.key.id == a.id,
                    Ask::Form(f) => f.key.session == c.id && f.key.id == a.id,
                });
                if !shown {
                    let who = if c.title.is_empty() { c.kind.clone() } else { c.title.clone() };
                    self.add_ask(&c.id, a.id.clone(), a.name.clone(), a.input.clone(), Some(who));
                }
            }
        }
    }

    /// Gives the user's answer to call `id` of `session` (the tab's or a subagent's) and takes
    /// its card away.
    fn answered(&mut self, session: &str, id: &str, answer: Answer) {
        if session == self.session.id() {
            self.session.answer(id, answer);
        } else {
            self.session.answer_child(session, id, answer);
        }
        let n = self.status.answers.processed;
        self.status.answers.succeeded.push_back(n);
        while self.status.answers.succeeded.len() > 64 {
            self.status.answers.succeeded.pop_front();
        }
        self.status.asks.retain(|a| match a {
            Ask::Permission(p) => p.key.id != id || p.key.session != session,
            Ask::Form(f) => f.key.id != id || f.key.session != session,
        });
        if session == self.session.id() && !self.session.is_asking() {
            self.start_turn();
        }
        self.status_changed = true;
    }

    fn command(&mut self, command: Command) {
        let handover = matches!(&command, Command::Handover { .. });
        match command {
            Command::Send { operation, id, text } | Command::Handover { operation, id, text } => {
                self.ack(operation);
                if self.status.outgoing.iter().any(|o| o.id == id) {
                    return;
                }
                let mut text = text;
                text.handover |= handover;
                self.send_text(id, text);
            }
            Command::Resend { operation, id } => {
                self.ack(operation);
                self.send_held(&id);
            }
            Command::SendNow { id } => {
                if self.status.outgoing.iter().any(|o| o.id == id && o.state == SendState::Held) {
                    self.send_held(&id);
                } else if self.session.is_running() {
                    self.send_after_stop = true;
                    self.stop();
                }
            }
            Command::TakeBack { operation, id } => {
                self.ack(operation);
                let Some(i) = self.status.outgoing.iter().position(|o| o.id == id) else { return };
                let o = &self.status.outgoing[i];
                // A queued message is still in the session's queue until the step's results are
                // in; one that already went in cannot come back.
                let back = match o.state {
                    SendState::Queued => self
                        .waiting
                        .iter()
                        .find(|(_, (id, _))| id == &o.id)
                        .is_some_and(|(id, _)| self.session.take_back_submission(id)),
                    SendState::Sending => false,
                    _ => true,
                };
                if !back {
                    self.notice("That message already went in, so it can't be taken back.");
                    return;
                }
                let o = self.status.outgoing.remove(i);
                self.waiting.retain(|_, (w, _)| *w != o.id);
                self.early.push(Update::PutBack { id: o.id, text: o.text });
                self.status_changed = true;
            }
            Command::Adopt { operation, unsent } => {
                self.ack(operation);
                for u in unsent {
                    self.set_outgoing(&u.id, u.text, SendState::Held);
                }
            }
            Command::Stop => self.stop(),
            Command::Permission { key, decision, message } => {
                self.status.answers.processed += 1;
                if decision == Decision::Always {
                    self.always(&key);
                }
                // "No, and tell the agent what to do instead": the reason is the call's result.
                let answer = match message.filter(|m| !m.trim().is_empty()) {
                    _ if decision != Decision::Reject => Answer::Once,
                    Some(reason) => Answer::RejectWith(reason),
                    None => Answer::Reject,
                };
                self.answered(&key.session, &key.id, answer);
            }
            Command::FormReply { key, answer } => {
                self.status.answers.processed += 1;
                let questions = self.forms.remove(&key).unwrap_or_default();
                let answers: Vec<Vec<String>> = (0..questions.len())
                    .map(|i| match answer.get(&format!("q{i}")) {
                        Some(serde_json::Value::String(s)) => vec![s.clone()],
                        Some(serde_json::Value::Array(list)) => {
                            list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
                        }
                        _ => Vec::new(),
                    })
                    .collect();
                self.answered(&key.session, &key.id, Answer::Reply(question::reply(&questions, &answers)));
            }
            Command::FormCancel { key } => {
                self.status.answers.processed += 1;
                self.forms.remove(&key);
                self.answered(
                    &key.session,
                    &key.id,
                    Answer::Error("The user closed the questions without answering.".into()),
                );
            }
            Command::ListSessions { request } => match self.lister.clone() {
                None => {
                    self.status.sessions =
                        Some(SessionList { request, rows: Err("This tab keeps no saved sessions.") });
                    self.status_changed = true;
                }
                Some(lister) => {
                    let (listed, wake) = (self.listed.clone(), self.wake.clone());
                    std::thread::spawn(move || {
                        let rows = lister();
                        *listed.lock().unwrap() = Some((request, rows));
                        wake();
                    });
                }
            },
            Command::CheckSession { request, session } => {
                let target = if session == self.session.id() {
                    Err("This tab already shows that session.")
                } else if self.known.iter().any(|s| s.id == session) {
                    Ok(SessionTarget { id: session, project: None })
                } else {
                    Err("That session is no longer saved.")
                };
                self.status.session_check = Some(SessionCheck { request, target });
                self.status_changed = true;
            }
            Command::Slash { operation, id, name, text, .. } if name.eq_ignore_ascii_case(SUBAGENTS) => {
                self.ack(operation);
                let _ = id;
                match text.trim().parse::<usize>() {
                    Ok(n) if n > 0 => {
                        let set = self.session.set_subagent_limit(n);
                        self.notice(&format!("Up to {set} subagents run at once in this tab."));
                        self.load_commands();
                    }
                    _ => {
                        let now = self.session.subagent_limit();
                        self.notice(&format!(
                            "Up to {now} subagents run at once in this tab. Type /{SUBAGENTS} and a number from 1 to {MAX} to change it.",
                            MAX = claude_switch_agent::subagents::MAX_LIMIT
                        ));
                    }
                }
            }
            Command::Slash { operation, name, text, .. } if name.eq_ignore_ascii_case(MCP) => {
                self.ack(operation);
                self.mcp_command(text.trim());
            }
            Command::Slash { operation, id, name, text, raw } => {
                match self.custom.iter().find(|c| c.name.eq_ignore_ascii_case(&name)) {
                    Some(command) => {
                        let prompt = claude_switch_agent::commands::expand(command, &text);
                        self.ack(operation);
                        if !self.status.outgoing.iter().any(|o| o.id == id) {
                            self.send_text(id, prompt.into());
                        }
                    }
                    None => self.refuse(operation, &id, raw.into()),
                }
            }
            Command::Compact { operation, .. } => {
                self.ack(operation);
                if self.meter.history_changed.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                self.meter.compact.store(true, std::sync::atomic::Ordering::Relaxed);
                self.notice(if self.status.revert.is_some() {
                    "Compaction waits for Redo or the next message."
                } else {
                    COMPACTING
                });
            }
            Command::SendCommitRevert { operation, id, text, expected } => {
                self.ack(operation);
                match self.session.commit_undo_if(|staged| confirmed_undo(staged, &expected, self.session.cwd())) {
                    Ok(()) => {
                        self.status.revert = None;
                        self.status_changed = true;
                        self.send_text(id, text);
                    }
                    Err(e) => {
                        self.notice(&e);
                        self.early.push(Update::PutBack { id, text });
                    }
                }
            }
            Command::RevertStage { message_id, files } => self.stage_undo(message_id, files),
            Command::RevertClear { expected, restore_files } => {
                match self
                    .session
                    .redo_if(restore_files, |staged| confirmed_undo(staged, &expected, self.session.cwd()))
                {
                    Ok(left) => {
                        self.status.revert = None;
                        self.built = self.built.map(|_| u64::MAX);
                        self.turn_diff();
                        self.status_changed = true;
                        if !left.is_empty() {
                            self.notice(&format!(
                                "{} changed after the undo and {} left as {}.",
                                files_named(&left, self.session.cwd()),
                                if left.len() == 1 { "was" } else { "were" },
                                if left.len() == 1 { "it is" } else { "they are" },
                            ));
                        }
                    }
                    Err(e) => self.notice(&e),
                }
            }
            Command::Model(m) => {
                const WAIT: &str = "The model changes once this turn is over.";
                let shown = self.status.model.as_ref() == Some(&m);
                let rebinding = self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed);
                let queued = {
                    let mut pending = self.meter.switch.lock().unwrap();
                    if shown && (pending.is_some() || !rebinding) {
                        *pending = None;
                        false
                    } else {
                        *pending = Some(m);
                        true
                    }
                };
                if queued {
                    self.meter.limit.lock().unwrap().clear();
                    self.session.switching(true);
                    if self.session.is_running() || self.session.is_asking() {
                        self.notice(WAIT);
                    } else if self.meter.jobs.load(std::sync::atomic::Ordering::Relaxed) {
                        self.notice(WAITS_FOR_JOBS);
                    }
                } else if matches!(self.status.notice.as_deref(), Some(WAIT | WAITS_FOR_JOBS)) {
                    self.status.notice = None;
                    self.status_changed = true;
                }
            }
            Command::Earlier => {
                if self.status.has_earlier {
                    self.pages += 1;
                    self.built = self.built.map(|_| u64::MAX);
                }
                self.status.earlier_result += 1;
                self.status_changed = true;
            }
            Command::Agent(_) => self.notice(NOT_HERE),
            Command::ViewChild(id) => {
                let id = id.filter(|id| self.status.panels.children.iter().any(|c| c.id == *id));
                if id != self.viewing {
                    self.viewing = id.clone();
                    self.status.panels.viewing = id;
                    self.child_built = None;
                    // Back to the tab's own conversation: drawn whole again.
                    self.built = None;
                    self.status_changed = true;
                }
            }
            Command::RefreshDiff => self.turn_diff(),
            // Nothing to retry, start or refresh.
            _ => {}
        }
    }

    fn send_held(&mut self, id: &str) {
        let Some(o) = self.status.outgoing.iter().find(|o| o.id == id).cloned() else { return };
        if matches!(o.state, SendState::Held | SendState::Uncertain | SendState::Failed(_)) {
            self.send_text(o.id, o.text);
        }
    }

    fn stop(&mut self) {
        self.meter.limit.lock().unwrap().clear();
        if let Some(goal) = self.meter.goal.lock().unwrap().as_mut() {
            goal.pause("Paused");
        }
        let active = self.session.is_running() || self.session.is_asking();
        self.session.stop();
        if active {
            self.status.run = RunState::Stopping;
            self.status_changed = true;
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Text { message, text } => self.stream(message, text, false),
            Event::Reasoning { message, text } => self.stream(message, text, true),
            Event::ToolCall { .. } | Event::ToolResult { .. } => {}
            // For programs without a window (the headless binary).
            Event::Taken(submission) => {
                if let Some((id, _)) = self.waiting.remove(&submission) {
                    self.status.outgoing.retain(|o| o.id != id);
                    self.status_changed = true;
                }
            }
            Event::Calling | Event::Retry(_) | Event::Declined { .. } => {}
            Event::Usage(u) => {
                self.meter.tokens.store(u.input + u.output, std::sync::atomic::Ordering::Relaxed);
                let context = &mut self.status.panels.context;
                context.tokens = Some(u.input + u.output);
                context.limit = self.context_window;
                context.percent = self
                    .context_window
                    .filter(|w| *w > 0)
                    .map(|w| ((100 * (u.input + u.output)) as f64 / w as f64).round() as u32);
                // As OpenCode counts a step: input without the cached part, which is apart.
                context.step_breakdown = Some(crate::opencode_chat::panels::TokenBreakdown {
                    input: u.input.saturating_sub(u.cache_read + u.cache_write),
                    output: u.output,
                    reasoning: 0,
                    cache_read: u.cache_read,
                    cache_write: u.cache_write,
                });
                context.step_model = self.status.model.clone();
                // An estimate from the catalogue's prices; once one call is priced, the sum is.
                let model = self.status.model.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
                match claude_switch_agent::probe::estimate_cost(self.session.format(), model, &u) {
                    Some(usd) => {
                        let nanos = (usd * 1e9).round() as u64;
                        context.total_cost_nanos = context.total_cost_nanos.saturating_add(nanos);
                        context.root_cost_nanos = context.total_cost_nanos;
                        context.estimated = Some(true);
                    }
                    None if context.estimated != Some(true) => context.estimated = Some(false),
                    None => {}
                }
                self.status_changed = true;
            }
            Event::Ask { id, name, input } => {
                let session = self.session.id().to_owned();
                self.add_ask(&session, id, name, input, None);
            }
            Event::Children => self.children(),
            Event::Unsent(prompts) => {
                // The queued messages the stopped turn did not take: held for the user.
                for prompt in prompts {
                    if let Some((id, text)) = self.waiting.remove(&prompt.id) {
                        self.set_outgoing(&id, text, SendState::Held);
                    }
                }
            }
            Event::Shells => self.shells(),
            Event::Woke => self.start_turn(),
            Event::Mcp => self.mcp_panel(),
            Event::Title(title) => {
                self.status.title = Some(title);
                self.status_changed = true;
            }
            Event::Idle(end) => {
                if let Some(goal) = self.meter.goal.lock().unwrap().as_mut() {
                    if end == End::TurnLimit && goal.active {
                        goal.at_limit(&self.session)
                    } else {
                        goal.ended(end == End::Done);
                    }
                }
                self.status.run = RunState::Idle;
                self.load_commands();
                self.turn_diff();
                if let Some((message_id, files)) = self.pending_undo.take() {
                    self.stage_undo(message_id, files);
                }
                let full = matches!(end, End::Failed { kind: Failure::ContextFull, .. });
                self.meter.full.store(full, std::sync::atomic::Ordering::Relaxed);
                self.status.asks.clear();
                self.forms.clear();
                self.children();
                match end {
                    End::Done => {
                        // The title takes a model call too. A goal's review and next round go first.
                        if self.goal_may_call() {
                            self.title_waits = true;
                        } else {
                            self.session.name_itself();
                        }
                    }
                    End::Stopped => {}
                    End::TurnLimit => {
                        self.notice(&format!("{}. Send a message to go on.", self.session.budget_notice()))
                    }
                    End::Failed { kind, message } => {
                        let text = match kind {
                            Failure::Auth => {
                                "The gateway refused the key. Check it in Settings › Native agent.".to_owned()
                            }
                            Failure::ContextFull => CONTEXT_FULL.to_owned(),
                            Failure::Exhausted => {
                                self.exhausted(&message);
                                "This account is out of usage for now.".to_owned()
                            }
                            Failure::Other => message.chars().take(300).collect(),
                        };
                        self.notice(&text);
                    }
                }
                self.live.clear();
                self.status_changed = true;
                if std::mem::take(&mut self.send_after_stop) {
                    let held: Vec<String> = self
                        .status
                        .outgoing
                        .iter()
                        .filter(|o| o.state == SendState::Held)
                        .map(|o| o.id.clone())
                        .collect();
                    for id in held {
                        self.send_held(&id);
                    }
                }
            }
        }
    }

    /// Compacts the session with the summary the window wrote (M5 L1), or says why it did not.
    /// An automatic one (`quiet`) lands as the muted line alone, and a summary of a conversation
    /// that moved on meanwhile, or is not at rest, is dropped without a word: the window writes it
    /// again at the next idle. A failure is said either way.
    fn compacted(&mut self, result: Summarized, quiet: bool) -> CompactionOutcome {
        let applied = match result {
            Ok((summary, basis)) => {
                if quiet
                    && (self.session.automatic().is_err()
                        || self.session.is_running()
                        || self.session.is_asking()
                        || self.session.version() != basis
                        || self.status.revert.is_some())
                {
                    return CompactionOutcome::Discarded;
                }
                self.session.compact(&summary, basis)
            }
            Err(why) => Err(why),
        };
        match applied {
            Ok(()) => {
                self.meter.tokens.store(0, std::sync::atomic::Ordering::Relaxed);
                self.meter.full.store(false, std::sync::atomic::Ordering::Relaxed);
                let context = &mut self.status.panels.context;
                context.tokens = None;
                context.percent = None;
                if self.status.notice.as_deref() == Some(CONTEXT_FULL) {
                    self.status.notice = None;
                }
                self.status_changed = true;
                if !quiet {
                    self.notice(COMPACTED);
                }
                CompactionOutcome::Applied
            }
            Err(why) => {
                if self.session.history_file().is_some_and(|h| h.is_current().ok() == Some(false)) {
                    self.meter.history_changed.store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.notice(&why);
                }
                CompactionOutcome::Failed
            }
        }
    }

    fn stream(&mut self, message: String, text: String, thought: bool) {
        match self.live.iter_mut().rev().find(|(m, _, t)| *m == message && *t == thought) {
            Some((_, buffer, _)) => buffer.push_str(&text),
            None => self.live.push((message, text, thought)),
        }
        self.status.activity.writing = true;
    }

    fn drain(&mut self) -> Vec<Update> {
        for e in self.session.drain() {
            self.event(e);
        }
        // An undo waits for the turn's end, which may come with no event left to say so.
        if self.pending_undo.is_some() && !self.session.is_running() && !self.session.is_asking() {
            let (message_id, files) = self.pending_undo.take().unwrap();
            self.stage_undo(message_id, files);
        }
        let listed = self.listed.lock().unwrap().take();
        if let Some((request, rows)) = listed {
            self.known = rows.clone();
            self.status.sessions = Some(SessionList { request, rows: Ok(rows.into()) });
            self.status_changed = true;
        }
        let extra = self.session.take_review_cost_nanos();
        if extra != 0 {
            let context = &mut self.status.panels.context;
            context.total_cost_nanos = context.total_cost_nanos.saturating_add(extra);
            context.root_cost_nanos = context.root_cost_nanos.saturating_add(extra);
            context.estimated = Some(true);
            self.status_changed = true;
        }
        let mut out = std::mem::take(&mut self.early);
        let compacted = self.meter.compacted.lock().unwrap().take();
        if let Some((quiet, result)) = compacted {
            let outcome = self.compacted(result, quiet);
            *self.meter.compaction_outcome.lock().unwrap() = Some(outcome);
        }
        let items = if self.viewing.is_some() { self.build_child() } else { self.build() };
        if let Some(items) = items {
            out.push(items);
        }
        self.activity();
        if !self.history_warning && self.meter.history_changed.load(std::sync::atomic::Ordering::Relaxed) {
            self.history_warning = true;
            self.notice("This conversation has continued in another window. Close and reopen this tab to reload it.");
        }
        let endpoint_changed = self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed);
        if self.endpoint_warning != endpoint_changed {
            self.endpoint_warning = endpoint_changed;
            if endpoint_changed {
                self.notice(ENDPOINT_CHANGED);
            } else if self.status.notice.as_deref() == Some(ENDPOINT_CHANGED) {
                self.status.notice = None;
                self.status_changed = true;
            }
        }
        let idle = self.status.run == RunState::Idle
            && self.status.asks.is_empty()
            && !self.status.panels.children.iter().any(|c| c.state.active());
        let switching = self.meter.switch.lock().unwrap().is_some();
        self.advance_limit(idle && !switching);
        self.advance_goal(
            !switching && idle && self.status.run == RunState::Idle && self.status.native_limit.is_none(),
        );
        if self.title_waits && !self.goal_may_call() {
            self.title_waits = false;
            self.session.name_itself();
        }
        let idle = idle
            && self.status.run == RunState::Idle
            && (switching || !self.status.native_goal.as_ref().is_some_and(|g| g.active));
        self.meter.idle.store(idle, std::sync::atomic::Ordering::Relaxed);
        let mut since = self.meter.idle_since.lock().unwrap();
        if !idle {
            *since = None;
        } else if since.is_none() {
            *since = Some(std::time::Instant::now());
        }
        drop(since);
        if self.status_changed {
            self.status_changed = false;
            out.push(Update::Status(Box::new(self.status.clone())));
        }
        out
    }

    fn activity(&mut self) {
        let activity = if self.status.run == RunState::Running {
            let steps = self
                .items
                .values()
                .rev()
                .filter_map(|item| match &item.kind {
                    ItemKind::Tool { name, summary, state: ToolState::Running, .. } => {
                        Some(Step { kind: StepKind::Tool(name.clone()), title: summary.clone(), started: None })
                    }
                    _ => None,
                })
                .take(4)
                .collect::<Vec<_>>();
            Activity { writing: steps.is_empty() && !self.live.is_empty(), steps }
        } else {
            Activity::default()
        };
        if activity != self.status.activity {
            self.status.activity = activity;
            self.status_changed = true;
        }
    }

    /// The items again when the conversation or the streamed text changed.
    /// Undo to prompt `message_id`: a turn that runs is stopped first, and the undo is staged
    /// once it is over.
    fn stage_undo(&mut self, message_id: String, files: bool) {
        self.meter.limit.lock().unwrap().clear();
        if let Some(goal) = self.meter.goal.lock().unwrap().as_mut() {
            goal.pause("Paused");
        }
        if self.session.is_running() || self.session.is_asking() {
            self.pending_undo = Some((message_id.clone(), files));
            self.status.revert_busy = Some(RevertBusy::Interrupting { message_id });
            self.status_changed = true;
            self.stop();
            return;
        }
        self.status.revert_busy = None;
        self.status_changed = true;
        match self.session.stage_undo(&message_id, files) {
            Ok(staged) => {
                let cwd = self.session.cwd().to_path_buf();
                self.status.revert = Some(revert_info(&staged, &cwd, 0));
                self.built = self.built.map(|_| u64::MAX);
                self.turn_diff();
                let kept: Vec<PathBuf> =
                    staged.files.iter().filter(|f| f.change == FileChange::Kept).map(|f| f.path.clone()).collect();
                let mut notice = Vec::new();
                if !kept.is_empty() {
                    notice.push(format!(
                        "{} changed after the turn, or could not be put back, and {} left as {}.",
                        files_named(&kept, &cwd),
                        if kept.len() == 1 { "was" } else { "were" },
                        if kept.len() == 1 { "it is" } else { "they are" },
                    ));
                }
                if files {
                    notice.push("Changes made by commands or by subagents are not undone.".into());
                }
                if !notice.is_empty() {
                    self.notice(&notice.join(" "));
                }
            }
            Err(e) => self.notice(&e),
        }
    }

    /// The Agents panel's worker jobs: each workers bridge job a `run` call of an MCP server
    /// started ("started job_… on worker …" in its answer), before a staged undo. The pane reads
    /// each job's state file (roadmap M4 A5).
    fn worker_runs(&mut self, shown: &[claude_switch_agent::shown::Shown], undone: Option<usize>) {
        let runs = worker_runs_of(shown, undone);
        let same = runs.len() == self.status.panels.workers.len()
            && runs.iter().zip(&self.status.panels.workers).all(|(a, b)| a.job == b.job && a.call == b.call);
        if !same {
            self.status.panels.workers = runs;
            self.status_changed = true;
        }
    }

    /// The MCP panel: the tab's servers as they stand, then the folder's that wait for `/mcp allow`.
    fn mcp_panel(&mut self) {
        use claude_switch_agent::mcp::ServerState;
        let mut rows: Vec<McpServer> = self
            .session
            .mcp()
            .into_iter()
            .map(|s| McpServer {
                name: s.name,
                title: None,
                status: match s.state {
                    ServerState::Pending => McpStatus::Pending,
                    ServerState::Ready { .. } => McpStatus::Connected,
                    ServerState::Failed(why) => McpStatus::Failed(why),
                },
            })
            .collect();
        rows.extend(self.mcp_waiting.iter().map(|(name, _, _)| McpServer {
            name: name.clone(),
            title: None,
            status: McpStatus::Other(MCP_NOT_ALLOWED.into()),
        }));
        let state = McpLoadState::Ready(rows);
        if self.status.panels.mcp != state {
            self.status.panels.mcp = state;
            self.status_changed = true;
        }
    }

    /// `/mcp`: lists the servers; `/mcp allow NAME` lets one of the folder's `.mcp.json` run.
    fn mcp_command(&mut self, text: &str) {
        use claude_switch_agent::mcp::ServerState;
        if let Some(name) = text.strip_prefix("allow").filter(|_| text.split_whitespace().next() == Some("allow")) {
            let name = name.trim();
            if let Some((name, shown, mark)) = self.mcp_waiting.iter().find(|w| w.0 == name).cloned() {
                self.mcp_waiting.retain(|w| w.0 != name);
                self.meter.allow_mcp.lock().unwrap().push((name.clone(), mark));
                self.mcp_panel();
                self.notice(&format!(
                    "{name} is allowed in this folder to run {shown}, while its .mcp.json entry stays the same. It \
                     starts once this turn is over; if the entry has changed by then, it is not started and waits \
                     to be allowed again."
                ));
            } else {
                self.notice(&format!("No server named \"{name}\" waits in this folder's .mcp.json."));
            }
            return;
        }
        let mut lines: Vec<String> = self
            .session
            .mcp()
            .into_iter()
            .map(|s| match s.state {
                ServerState::Pending => format!("{}: starts with the next message.", s.name),
                ServerState::Ready { tools } => format!("{}: running, {tools} tools.", s.name),
                ServerState::Failed(why) => format!("{}: did not start. {why}", s.name),
            })
            .collect();
        for (name, shown, _) in &self.mcp_waiting {
            lines.push(format!(
                "{name}: in this folder's .mcp.json, not allowed yet. It would run: {shown}. Type /{MCP} allow {name} to run it."
            ));
        }
        if lines.is_empty() {
            lines.push("No MCP servers. Add them in Settings › Native agent, or in this folder's .mcp.json.".into());
        }
        self.notice(&lines.join("\n"));
    }

    /// Reads the custom commands again; the slash menu offers them.
    fn load_commands(&mut self) {
        self.custom = claude_switch_agent::commands::load(self.session.cwd(), self.home.as_deref());
        let mut infos = vec![
            CommandInfo {
                name: MCP.into(),
                description: if self.mcp_waiting.is_empty() {
                    "The MCP servers of this tab".into()
                } else {
                    format!("The MCP servers of this tab; allow this folder's with /{MCP} allow NAME")
                },
            },
            CommandInfo {
                name: SUBAGENTS.into(),
                description: format!(
                    "How many subagents run at once in this tab, now {}: /{SUBAGENTS} 2",
                    self.session.subagent_limit()
                ),
            },
        ];
        infos.extend(
            self.custom
                .iter()
                .filter(|c| c.name != SUBAGENTS && c.name != MCP)
                .map(|c| CommandInfo { name: c.name.clone(), description: c.description.clone() }),
        );
        if infos != self.status.commands {
            self.status.commands = infos;
            self.status_changed = true;
        }
    }

    /// The Files panel: what the newest prompt's turn changed, from the files kept for undo.
    fn turn_diff(&mut self) {
        let cwd = self.session.cwd().to_path_buf();
        let items: Vec<FileDiffItem> = self
            .session
            .turn_diff()
            .into_iter()
            .take(MAX_DIFF_FILES)
            .map(|f| {
                let more = f.patch.len() > MAX_PATCH_BYTES;
                let mut patch = f.patch;
                if more {
                    let mut end = MAX_PATCH_BYTES;
                    while !patch.is_char_boundary(end) {
                        end -= 1;
                    }
                    patch.truncate(end);
                }
                FileDiffItem {
                    file: f.path.strip_prefix(&cwd).unwrap_or(&f.path).display().to_string(),
                    patch,
                    additions: f.additions,
                    deletions: f.deletions,
                    status: match f.change {
                        FileChange::Recreated => FileDiffStatus::Added,
                        FileChange::Removed => FileDiffStatus::Deleted,
                        _ => FileDiffStatus::Modified,
                    },
                    more,
                }
            })
            .collect();
        let diff = DiffLoadState::Ready(items);
        if diff != self.status.panels.diff {
            self.status.panels.diff = diff;
            self.status_changed = true;
        }
    }

    /// The items of the subagent being viewed, whole when it was just opened.
    fn build_child(&mut self) -> Option<Update> {
        let id = self.viewing.clone()?;
        let child = self.session.child(&id);
        let version = child.as_ref().map_or(u64::MAX, |c| c.version());
        let first = self.child_built.as_ref().is_none_or(|(built, _)| *built != id);
        if !first && self.child_built.as_ref().is_some_and(|(_, v)| *v == version) {
            return None;
        }
        self.child_built = Some((id, version));
        let mut items = BTreeMap::new();
        let mut message_ids = BTreeMap::new();
        if let Some(child) = &child {
            let running = child.is_running() || child.is_asking();
            for s in child.shown() {
                let id = ItemId { offset: s.message as u64, block: s.block };
                message_ids.insert(id.offset, s.message_id.clone().unwrap_or_else(|| format!("native-{}", s.message)));
                items.insert(id, item(&s, running));
            }
        }
        let message_ids = Arc::new(message_ids);
        if first {
            self.items = items.clone();
            return Some(Update::Items {
                message_ids,
                reset: true,
                upsert: items.into_iter().collect(),
                remove: Vec::new(),
            });
        }
        let upsert: Vec<(ItemId, Item)> = items
            .iter()
            .filter(|(id, item)| self.items.get(id) != Some(item))
            .map(|(id, i)| (*id, i.clone()))
            .collect();
        let remove: Vec<ItemId> = self.items.keys().filter(|id| !items.contains_key(id)).copied().collect();
        self.items = items;
        (!upsert.is_empty() || !remove.is_empty()).then_some(Update::Items {
            message_ids,
            reset: false,
            upsert,
            remove,
        })
    }

    /// The Shells panel: the session's background shells, as they stand.
    fn shells(&mut self) {
        let all = self.session.shells();
        let running = all.iter().any(|s| s.ended.is_none() && s.is_call);
        self.meter.jobs.store(running, std::sync::atomic::Ordering::Relaxed);
        let shells: Vec<Shell> = all
            .into_iter()
            .map(|s| {
                let (state, ended) = match s.ended {
                    None => (ChildState::Running, None),
                    Some((Ending::Exit(0), at)) => (ChildState::Finished, Some(at)),
                    Some((Ending::Killed | Ending::Lost, at)) => (ChildState::Stopped, Some(at)),
                    Some((_, at)) => (ChildState::Failed, Some(at)),
                };
                Shell { state, ended, script: false, title: s.title, started: Some(s.started_ms) }
            })
            .collect();
        if shells != self.status.panels.shells {
            self.status.panels.shells = shells;
            self.status_changed = true;
        }
    }

    fn build(&mut self) -> Option<Update> {
        let version = self.session.version();
        if self.built == Some(version) && self.live.is_empty() {
            return None;
        }
        let first = self.built.is_none();
        if self.built != Some(version) {
            let staged = self.session.staged().map(|staged| revert_info(&staged, self.session.cwd(), 0));
            let same = match (&self.status.revert, &staged) {
                (Some(old), Some(new)) => old.same_boundary(new),
                _ => self.status.revert.is_none() && staged.is_none(),
            };
            if !same {
                self.status.revert = staged;
                self.status_changed = true;
            }
            let title = self.session.title();
            if self.status.title != title {
                self.status.title = title;
                self.status_changed = true;
            }
        }
        self.built = Some(version);
        let shown = self.session.shown();
        // Only the last pages of a long conversation are drawn; Earlier adds a page.
        let cutoff = shown
            .iter()
            .filter(|s| matches!(s.kind, ShownKind::Prompt(_)))
            .rev()
            .nth(self.pages * self.page - 1)
            .map_or(0, |s| s.message);
        // A staged undo hides its prompt and all that follows.
        let undone = self.status.revert.as_ref().and_then(|r| {
            shown.iter().find(|s| s.message_id.as_deref() == Some(r.message_id.as_str())).map(|s| s.message)
        });
        let hidden = undone
            .map_or(0, |at| shown.iter().filter(|s| s.message >= at && matches!(s.kind, ShownKind::Prompt(_))).count());
        if let Some(r) = &mut self.status.revert
            && r.hidden_messages != hidden
        {
            r.hidden_messages = hidden;
            self.status_changed = true;
        }
        let has_earlier = cutoff > 0;
        self.worker_runs(&shown, undone);
        if has_earlier != self.status.has_earlier {
            self.status.has_earlier = has_earlier;
            self.status_changed = true;
        }
        // A call that waits for the user's answer is still running, not failed.
        let running = self.session.is_running() || self.session.is_asking();
        let mut items = BTreeMap::new();
        let mut message_ids = BTreeMap::new();
        let mut known = std::collections::HashSet::new();
        let mut next = 0;
        for s in &shown {
            if let Some(id) = &s.message_id {
                known.insert(id.clone());
            }
            next = next.max(s.message + 1);
            if s.message < cutoff || undone.is_some_and(|at| s.message >= at) {
                continue;
            }
            let id = ItemId { offset: s.message as u64, block: s.block };
            message_ids.insert(id.offset, s.message_id.clone().unwrap_or_else(|| format!("native-{}", s.message)));
            let mut item = item(s, running);
            if !s.pictures.is_empty()
                && let ItemKind::Prompt { pictures, .. } = &mut item.kind
            {
                *pictures = self
                    .pictures
                    .entry((s.message, s.block))
                    .or_insert_with(|| {
                        s.pictures
                            .iter()
                            .filter_map(|(media, data)| {
                                Some(claude_switch_core::transcript::Picture::inline(
                                    media,
                                    STANDARD.decode(data).ok()?,
                                ))
                            })
                            .collect()
                    })
                    .clone();
            }
            items.insert(id, item);
        }
        // The task list is the newest TodoWrite call's (its input, as Claude Code's).
        let todos = shown.iter().rev().find_map(|s| match &s.kind {
            ShownKind::Tool { name, input, .. } if name == "TodoWrite" => Some(todo_items(input)),
            _ => None,
        });
        if let Some(todos) = todos
            && todos != self.status.panels.todos
        {
            self.status.panels.todos = todos;
            self.status_changed = true;
        }
        // Streamed pieces of messages the stored conversation does not have yet.
        self.live.retain(|(m, _, _)| !known.contains(m));
        for (k, (message, text, thought)) in self.live.iter().enumerate() {
            let id = ItemId { offset: next as u64, block: k };
            message_ids.insert(id.offset, message.clone());
            let kind = if *thought {
                ItemKind::Notice { kind: NoticeKind::Thought, text: text.clone() }
            } else {
                ItemKind::Assistant { markdown: text.clone(), thought: false }
            };
            items.insert(id, Item { timestamp: None, kind });
        }
        // Transferred notices can precede the armed handover's first prompt.
        let session = (shown.iter().any(|s| !matches!(s.kind, ShownKind::Background(_)))
            || !self.live.is_empty()
            || self.status.outgoing.iter().any(|o| o.state != SendState::Held))
        .then(|| self.session.id().to_owned());
        if session != self.status.session {
            self.status.session = session;
            self.status_changed = true;
        }
        let message_ids = Arc::new(message_ids);
        if first {
            self.items = items.clone();
            return Some(Update::Items {
                message_ids,
                reset: true,
                upsert: items.into_iter().collect(),
                remove: Vec::new(),
            });
        }
        let upsert: Vec<(ItemId, Item)> = items
            .iter()
            .filter(|(id, item)| self.items.get(id) != Some(item))
            .map(|(id, i)| (*id, i.clone()))
            .collect();
        let remove: Vec<ItemId> = self.items.keys().filter(|id| !items.contains_key(id)).copied().collect();
        self.items = items;
        (!upsert.is_empty() || !remove.is_empty()).then_some(Update::Items {
            message_ids,
            reset: false,
            upsert,
            remove,
        })
    }
}

/// The pane's view of a staged undo: its prompt and what it did to each file.
fn confirmed_undo(staged: Option<&Staged>, expected: &RevertInfo, cwd: &Path) -> Result<(), String> {
    if staged.is_some_and(|staged| revert_info(staged, cwd, 0).same_boundary(expected)) {
        Ok(())
    } else {
        Err(crate::opencode_chat::types::REVERT_CHANGED.into())
    }
}

fn revert_info(staged: &Staged, cwd: &Path, hidden: usize) -> RevertInfo {
    RevertInfo {
        message_id: staged.message_id.clone(),
        part_id: None,
        snapshot: None,
        files: staged
            .files
            .iter()
            .map(|f| RevertFile {
                file: f.path.strip_prefix(cwd).unwrap_or(&f.path).display().to_string(),
                additions: f.additions,
                deletions: f.deletions,
                status: f.change.word().to_owned(),
            })
            .collect(),
        hidden_messages: hidden,
    }
}

/// "a.rs", "a.rs and b.rs" or "3 files", as a sentence names them.
fn files_named(paths: &[PathBuf], cwd: &Path) -> String {
    let name = |p: &PathBuf| p.strip_prefix(cwd).unwrap_or(p).display().to_string();
    match paths {
        [one] => name(one),
        [a, b] => format!("{} and {}", name(a), name(b)),
        more => format!("{} files", more.len()),
    }
}

/// The model's questions as the pane's form: one field per question, keyed `q0`, `q1`, ..., each
/// with its choices and room for the user's own answer.
fn form_ask(key: AskKey, questions: &[Question]) -> FormAsk {
    let fields = questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let options = q
                .options
                .iter()
                .map(|(label, description)| Choice {
                    value: label.clone(),
                    label: label.clone(),
                    description: description.clone(),
                })
                .collect();
            Field {
                key: format!("q{i}"),
                title: if q.header.is_empty() { q.question.clone() } else { q.header.clone() },
                description: if q.header.is_empty() { String::new() } else { q.question.clone() },
                required: true,
                kind: if q.multi {
                    FieldKind::Many { options, custom: true }
                } else {
                    FieldKind::One { options, custom: true }
                },
            }
        })
        .collect();
    let n = questions.len();
    FormAsk {
        key,
        subagent: None,
        title: if n == 1 { "A question for you".into() } else { format!("{n} questions for you") },
        description: String::new(),
        fields: Some(fields),
    }
}

/// A TodoWrite call's list as the Tasks panel's items.
fn todo_items(input: &serde_json::Value) -> Vec<TodoItem> {
    input["todos"]
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(|t| {
            let content = t["content"].as_str().filter(|c| !c.trim().is_empty())?.to_owned();
            let status = match t["status"].as_str()? {
                "pending" => TodoStatus::Pending,
                "in_progress" => TodoStatus::InProgress,
                "completed" => TodoStatus::Completed,
                _ => return None,
            };
            Some(TodoItem { content, status })
        })
        .collect()
}

/// One shown piece as the pane's item. Tool names and inputs are Claude Code's, so the pane's
/// cards draw them; Read, Grep and Glob show their output in a box, as OpenCode's do.
fn item(s: &Shown, running: bool) -> Item {
    let timestamp = (s.created > 0).then(|| claude_switch_agent::history::timestamp(s.created));
    let kind = match &s.kind {
        ShownKind::Prompt(text) => ItemKind::Prompt {
            text: text.clone(),
            // Undo goes to a prompt by its message id.
            uuid: s.message_id.clone(),
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        },
        ShownKind::Answer(text) => ItemKind::Assistant { markdown: text.clone(), thought: false },
        ShownKind::Thought(text) => ItemKind::Notice { kind: NoticeKind::Thought, text: text.clone() },
        ShownKind::Error(text) => ItemKind::Notice { kind: NoticeKind::ApiError, text: text.clone() },
        ShownKind::Background(text) => ItemKind::Notice { kind: NoticeKind::TaskNotification, text: text.clone() },
        ShownKind::Compacted(text) => ItemKind::Notice { kind: NoticeKind::Compaction, text: text.clone() },
        ShownKind::Tool { id, name, input, result } => {
            let summary = claude_switch_core::transcript::tool_summary(name, input);
            let lines =
                |text: &str| -> Vec<String> { text.lines().take(10).map(|l| l.chars().take(180).collect()).collect() };
            let card = match (ToolCard::from_input(name, input), result) {
                (Some(ToolCard::Shell { command, .. }), Some((output, _))) => {
                    Some(ToolCard::Shell { command, result: lines(output) })
                }
                (Some(card), _) => Some(card),
                (None, Some((output, _))) if !output.is_empty() => {
                    Some(ToolCard::Shell { command: summary.clone(), result: lines(output) })
                }
                (None, _) => None,
            };
            let state = match result {
                Some((_, true)) => ToolState::Failed,
                Some((_, false)) => ToolState::Ok,
                // A call with no result once the turn is over was stopped or refused.
                None if running => ToolState::Running,
                None => ToolState::Failed,
            };
            ItemKind::Tool {
                id: id.clone(),
                name: name.clone(),
                file_path: claude_switch_core::transcript::tool_path(name, input)
                    .filter(|p| p.len() <= 4096)
                    .map(str::to_owned),
                summary,
                state,
                duration_ms: None,
                pictures: Vec::new(),
                subagent: None,
                card,
                denial: None,
            }
        }
    };
    Item { timestamp, kind }
}

#[cfg(test)]
mod tests;
