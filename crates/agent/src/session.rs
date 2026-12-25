//! The blocking front of one native session: the window calls `send`, `stop` and `drain` and is
//! woken when there are events. The turn runs as one task on the agent runtime.

use crate::tools::shells::Delivery;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, MutexGuard};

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
use crate::panics::{self, Held as _, Mutex};
use crate::provider;
use crate::store::{Loaded, Observer, Store};

use crate::tools::{Context, Tools};

mod autonomy;
pub(crate) mod command;
mod foreground;
mod planning;
mod undone;
#[cfg(any(test, feature = "fake"))]
pub use autonomy::AdmittedCall;
pub(crate) use autonomy::{Caller, Calls, RESERVED};
pub use autonomy::{Review, WAITS_FOR_USER};
pub(crate) use unanswered::UNANSWERED_AGAIN;
pub use unanswered::{ANSWER_WITHIN, AnswerBy, was_unanswered};
pub use undone::{Typed, UndonePrompt};

pub type Wake = Arc<dyn Fn() + Send + Sync>;
pub type KeyLoader = Arc<dyn Fn() -> Result<crate::Secret, String> + Send + Sync>;

#[derive(Debug)]
pub enum ActionError {
    Writer(String),
    Changed(&'static str),
    UndoRequired,
    Undo(String),
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Writer(why) | Self::Undo(why) => f.write_str(why),
            Self::Changed(why) => f.write_str(why),
            Self::UndoRequired => f.write_str("Confirm the staged undo before sending, or choose Redo."),
        }
    }
}

impl std::error::Error for ActionError {}

/// The staged undo and the conversation revision the user reviewed.
pub struct UndoBoundary {
    pub staged: crate::undo::Staged,
    pub version: u64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.events.parts.close();
        // This can run while a panic unwinds, when a second one would end the program.
        let _ = panics::caught_now(|| self.save_last());
        if let Some(w) = &self.workflows {
            let _ = panics::caught_now(|| w.close());
        }
        if let Some(s) = &self.subagents {
            let _ = panics::caught_now(|| s.close_all(true));
        }
        if self.temp_undo {
            let _ = std::fs::remove_dir_all(crate::undo::Undo::dir(&self.undo));
        }
        if let Some(file) = &self.file {
            let _ = panics::caught_now(|| file.close_writer());
        }
    }
}

impl Inner {
    fn save_last(&self) {
        // What ended in the background and nobody saved the telling of goes into the
        // conversation, as the next message would have brought it: a session opened on the file
        // then knows the model reads it, and what the work wrote is not lost.
        if self.config.wake {
            let shells = &self.tools.context().shells;
            let mut sealed = shells.sealed.lock().unwrap();
            if !*sealed && self.file.as_ref().is_some_and(|file| file.writer_status().is_ok()) {
                sealed = shells.drain_ended(sealed, DRAIN);
                if !*sealed {
                    shells.checkpoint_commands();
                    if let Ok(state) = self.state.try_lock()
                        && !state.running
                        && state.asking.is_empty()
                        && self.file.as_ref().is_none_or(|f| f.current() == Current::Same)
                    {
                        let _ = self.save_news();
                    }
                }
            }
        }
    }
}

const TITLER: &str = "You name chat sessions. Reply with a title for the conversation that starts with the \
user's message below: at most eight words, in the language of the message, no quotes, no full stop, \
nothing else.";

const NEXT_PROMPT: &str = "You suggest one short follow-up prompt the user might send next after this \
conversation turn. Reply with a single plain-text prompt under 100 characters, in the user's \
language, no quotes, no bullet, no prefix, nothing else. Reply with NONE if no clear follow-up fits.";

/// Makes the context of a session's tools. With `resolved` the user's folders are looked up where
/// they are, each as the system resolves it too; otherwise they are taken as the configuration
/// names them, and nothing is touched.
fn instruction_context(config: &Config, global: Option<&std::path::Path>, resolved: bool) -> Context {
    if !resolved {
        return Context::new(config.cwd.clone()).with_folders(&crate::tools::Folders::given(config, global));
    }
    let cx =
        Context::new(config.cwd.clone()).with_private(&config.private_folders).with_own(config.own_folder.as_deref());
    if let Some(places) = &config.load_places {
        return cx.with_resolved_places(places.clone());
    }
    let places: Vec<_> = config
        .own_folder
        .iter()
        .cloned()
        .chain(config.claude_home.iter().map(|h| h.join(".claude")))
        .chain(global.map(std::path::Path::to_path_buf))
        .collect();
    cx.with_places(&places)
}

type ContextOf = Arc<dyn Fn(&Config, Option<&std::path::Path>, bool) -> Context + Send + Sync>;

/// How long a session waits for the global file, the project's own files, and then project memory.
/// A slow or offline place costs its own part only, and is said on its own.
const GLOBAL_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const PROJECT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const MEMORY_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

fn prepare_instructions(config: &Config) -> (Context, crate::instructions::Loaded) {
    prepare_with(
        config,
        GLOBAL_WAIT,
        PROJECT_WAIT,
        MEMORY_WAIT,
        Arc::new(instruction_context),
        |_, cx, path| crate::instructions::read_global(cx, path),
        |config, cx, read| crate::instructions::load_project(cx, &config.cwd, read.as_ref()),
        |config, cx, home| {
            let mut loaded = crate::instructions::Loaded::default();
            loaded.load_memory(cx, &config.cwd, home);
            loaded
        },
    )
}

/// The instructions in three parts, each read on a thread of its own within its wait: first the
/// global file, then the project's own files (compared with it), and finally project memory. A
/// part that does not end in time is abandoned: what it brings later is dropped, nothing of it is
/// sent, and a notice says so. The other parts are kept whatever one of them did.
///
/// Which file is the global one, and the user's folders, are looked up once, in the first part and
/// on its time: a path that does not answer there is not touched again in this opening. The later
/// parts, and a session left without any of them, go on with what was resolved.
#[allow(clippy::too_many_arguments)]
fn prepare_with(
    config: &Config,
    global_wait: std::time::Duration,
    project_wait: std::time::Duration,
    memory_wait: std::time::Duration,
    context: ContextOf,
    read_global: impl FnOnce(&Config, &Context, &std::path::Path) -> crate::instructions::GlobalRead + Send + 'static,
    load_project: impl FnOnce(&Config, &Context, Option<crate::instructions::GlobalRead>) -> crate::instructions::Loaded
    + Send
    + 'static,
    load_memory: impl FnOnce(&Config, &Context, &std::path::Path) -> crate::instructions::Loaded + Send + 'static,
) -> (Context, crate::instructions::Loaded) {
    use crate::instructions::{Loaded, Note, NoteKind};

    if !config.system_prompt.is_empty() || !config.load_instructions {
        return (instruction_context(config, None, true), Loaded::default());
    }
    let (chosen, context, worker) = (config.clone(), context.clone(), context);
    let global = within(global_wait, move || {
        let file = chosen.global.file(chosen.own_folder.as_deref(), chosen.claude_home.as_deref());
        let cx = worker(&chosen, file.as_deref(), true);
        let read = file.as_deref().map(|path| read_global(&chosen, &cx, path));
        (cx.folders(), read)
    });
    let mut loaded = Loaded::default();
    let (folders, read): (Option<crate::tools::Folders>, Option<crate::instructions::GlobalRead>) = match global {
        Some((folders, read)) => {
            if let Some(read) = &read {
                loaded.global = read.text.clone();
                loaded.notes.extend(read.notes.iter().cloned());
                loaded.long.extend(read.long.iter().cloned());
            }
            (Some(folders), read)
        }
        None => {
            // Which file it is, is not known: said of the one the setting names.
            let named = config.global.named(config.own_folder.as_deref(), config.claude_home.as_deref());
            if let Some(path) = named {
                loaded.notes.push(Note { path, size: 0, kind: NoteKind::TimedOut });
            }
            (None, None)
        }
    };
    let chosen = config.clone();
    // With what the first part resolved; with nothing of it, the folders as the configuration
    // names them. Either way nothing is looked up again.
    let context_of = |config: &Config| match &folders {
        Some(folders) => Context::new(config.cwd.clone()).with_folders(folders),
        None => context(config, None, false),
    };
    let started = context_of(config);
    let (cx, project) = match within(project_wait, move || {
        let loaded = load_project(&chosen, &started, read);
        (started, loaded)
    }) {
        Some(found) => found,
        None => (
            context_of(config),
            Loaded {
                notes: vec![Note { path: config.cwd.clone(), size: 0, kind: NoteKind::ProjectTimedOut }],
                ..Default::default()
            },
        ),
    };
    loaded.project = project.project;
    loaded.notes.extend(project.notes);
    loaded.long.extend(project.long);
    if let Some(home) = config.claude_home.clone() {
        let chosen = config.clone();
        let mem_cx = context_of(config);
        let mem_home = home.clone();
        match within(memory_wait, move || load_memory(&chosen, &mem_cx, &mem_home)) {
            Some(memory) => {
                loaded.project.push_str(&memory.project);
                loaded.notes.extend(memory.notes);
                loaded.long.extend(memory.long);
            }
            None => {
                let path = crate::instructions::memory_file(&config.cwd, &home).unwrap_or_else(|| config.cwd.clone());
                loaded.notes.push(Note { path, size: 0, kind: NoteKind::MemoryTimedOut });
            }
        }
    }
    (cx, loaded)
}

/// Runs `work` on a thread of its own and waits `wait` for what it brings. `None` when it did not
/// end in time, or no thread could be started. A stalled filesystem call cannot be interrupted
/// portably: the worker only reads files, and its result is dropped when it comes.
fn within<T: Send + 'static>(wait: std::time::Duration, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("native-instructions".into())
        .spawn(move || {
            let _ = send.send(work());
        })
        .ok()?;
    receive.recv_timeout(wait).ok()
}

/// The first prompt's text, cut to a few thousand characters: all a title needs.
fn first_prompt(conversation: &Conversation) -> Option<String> {
    let first = conversation.messages().iter().find(|m| {
        m.role == rmcp::model::Role::User
            && m.is_user_visible()
            && !m.is_tool_response()
            && !crate::news::is_news(m)
            && !command::command_prompt(m)
    })?;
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

/// The last user prompt and the assistant answer that followed it, clipped for a suggestion call.
fn last_exchange(conversation: &Conversation) -> Option<(String, String)> {
    let messages = conversation.messages();
    let user_idx = messages.iter().rposition(|m| {
        m.role == rmcp::model::Role::User && m.is_user_visible() && !m.is_tool_response() && !crate::news::is_news(m)
    })?;
    let user_text = messages[user_idx]
        .content
        .iter()
        .filter_map(|c| match c {
            MessageContent::Text(t) => Some(crate::steer::unwrap(&t.text)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let answer_text = messages[user_idx + 1..]
        .iter()
        .filter(|m| m.role == rmcp::model::Role::Assistant && m.is_user_visible())
        .flat_map(|m| m.content.iter())
        .filter_map(|c| match c {
            MessageContent::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let user_text = user_text.trim();
    let answer_text = answer_text.trim();
    (!user_text.is_empty() && !answer_text.is_empty())
        .then(|| (user_text.chars().take(2000).collect(), answer_text.chars().take(2000).collect()))
}

/// One short follow-up prompt line: no quotes, bullets, commands (`/` or `!`) or "NONE", at most 120 characters.
pub(crate) fn clean_suggestion(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_start_matches(['-', '*', '•', '>', ' '])
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”') || c.is_whitespace());
    if line.is_empty()
        || line.eq_ignore_ascii_case("none")
        || line.eq_ignore_ascii_case("none.")
        || line.starts_with('/')
        || line.starts_with('!')
    {
        return None;
    }
    let out: String = line.chars().take(120).collect();
    Some(out.trim().to_owned()).filter(|s| !s.is_empty() && !s.starts_with('/') && !s.starts_with('!'))
}

pub struct Session {
    owner: bool,
    inner: Arc<Inner>,
}

/// An unstarted goal owns the next automatic turn. Replacing or clearing
/// the goal must release that place even if no further tab event comes.
pub struct PendingGoal(std::sync::Weak<Inner>);

impl Drop for PendingGoal {
    fn drop(&mut self) {
        let Some(inner) = self.0.upgrade() else { return };
        let mut state = inner.state.lock().unwrap();
        state.pending_goals -= 1;
        if state.pending_goals == 0 && !state.running && !state.closed {
            drop(state);
            inner.wake_soon();
        }
    }
}

/// A permission pause resumes the same submission. Only an automatic
/// handover keeps its verified request provider through the turn.
#[derive(Clone)]
struct Turn {
    budget: Arc<Budget>,
    verified: Option<Arc<crate::compaction::Capture>>,
}

struct BoundHandover {
    id: String,
    summary: crate::compaction::Written,
    current: Box<dyn Fn(&Config) -> bool + Send + Sync>,
}

/// Effective context window for an open session, distinguishing an explicit clear (`None`) from
/// the initial config value, and versioned so stale overflow events never overwrite a newer user edit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowState {
    pub value: Option<u64>,
    pub version: u64,
    /// The window as Settings last gave it. `value` can be lower: learned from a refusal.
    given: Option<u64>,
    /// The window the cached client was made for.
    client: Option<u64>,
}

impl WindowState {
    pub(crate) fn new(value: Option<u64>) -> Self {
        Self { value, version: 0, given: value, client: value }
    }
}

struct Inner {
    /// A standalone check can restrict tools like a child without sharing a parent budget.
    caller: Caller,
    handover: Mutex<Option<BoundHandover>>,
    id: String,
    config: Config,

    /// Filesystem directory identity of `config.cwd` captured when this session opened (Blocker 7).
    cwd_id: Option<String>,
    /// The key in use and the client made for it (`keys`).
    keys: Mutex<crate::session::keys::Keys>,
    key_loader: Option<KeyLoader>,
    /// Every key used, kept out of the file and of what is shown. With a history file it is the
    /// file's own.
    used: Arc<std::sync::Mutex<crate::redact::Redactor>>,
    store: Store,
    tools: Arc<Tools>,
    plan: Arc<crate::plan::Document>,
    events: Events,
    turn: Mutex<Turn>,
    state: Arc<Mutex<State>>,
    /// Cancelled once when the session closes or is replaced, aborting in-flight title and
    /// manual summary requests immediately.
    close_cancel: CancellationToken,
    /// Notified whenever `state.running` transitions to `false`, so close can wait boundedly for
    /// a cancelled turn's last writes before flushing and releasing the history writer.
    turn_done: Condvar,
    file: Option<Arc<History>>,
    undo: Arc<crate::undo::Undo>,
    subagents: Option<Arc<crate::subagents::Subagents>>,
    /// The session's workflows ([`crate::workflows`]); a subagent's session has none.
    workflows: Option<Arc<crate::workflows::Workflows>>,
    /// The undo folder is a temporary one (a session kept in memory): removed with the session.
    temp_undo: bool,
    /// A title request is out or done: asked once per session.
    titling: Arc<AtomicBool>,
    /// The user named the chat in the window ([`Session::set_user_named`]).
    user_named: AtomicBool,
    /// Conversation version for which a next-prompt suggestion was already requested.
    suggested_version: Mutex<Option<u64>>,
    /// What the tab should say about the instruction files, until it takes them.
    notes: Mutex<Vec<crate::instructions::Note>>,
    /// Whether everything the turn that ended last streamed is in the stored conversation. Said
    /// for every end of a turn, Stop included, before the window hears of the end.
    streamed_saved: AtomicBool,
    /// What turns streamed and the conversation did not keep (`unsaved.rs`).
    unsaved: Mutex<crate::unsaved::Kept>,
    /// Cached one-line ask reasons per waiting call id, produced during approval so the window
    /// reuses them without re-analyzing scripts.
    ask_reasons: Arc<Mutex<HashMap<String, String>>>,
    /// The model calls since the user's last message, shared with the children and the reviewer.
    calls: Arc<Calls>,
    opening_context: OpeningContext,
    /// Effective context window for this session (versioned; `None` = unset/catalogue default).
    effective_window: Arc<Mutex<WindowState>>,
}

#[derive(Default)]
struct State {
    running: bool,
    cancel: Option<CancellationToken>,
    idle_summary: CancellationToken,
    suggestion_cancel: CancellationToken,
    stop_generation: u64,
    /// The summary being written beside the conversation, automatic or asked for. A turn that starts
    /// ends it.
    summary_writer: Option<CancellationToken>,
    /// Until then the gateway may still answer a request that was given up ([`crate::retry::SETTLE`]).
    settling: Option<std::time::Instant>,
    queue: VecDeque<Submission>,
    /// The message taken from `queue` for the next turn, until that turn has it: it comes back if a
    /// fault falls in between.
    next: Option<event::Unsent>,
    /// Calls waiting for the user's answer; the turn goes on when every one is answered.
    asking: Vec<String>,
    /// When a card gives up waiting (`Config::answer_within`), by call. A card reopened from the
    /// file has none until it is shown.
    deadlines: HashMap<String, std::time::Instant>,
    /// Of `asking`, the cards that came back with the conversation. What the rules allow anyway
    /// does not release one: only the user does, or a rule the user changes since
    /// ([`Session::rules_changed_by_user`]), or its time running out.
    recovered: std::collections::HashSet<String>,
    /// Which timer watches `deadlines`: an older one ends by itself.
    answer_timer: u64,
    /// Background work that ends starts no turn until the user does something: after Stop, after a
    /// failed turn and in a session just opened. The news waits for the next message.
    quiet: bool,
    handing_over: bool,
    /// Ends the writer of the handover the user asked for.
    handover_cancel: CancellationToken,
    /// The session was closed.
    closed: bool,
    /// The turn goes on from words of the user (a question's answer, a reason for a no): news waits
    /// for a later step, so the model does not read it as part of them.
    answered: bool,
    reverting: bool,
    /// The tab has requested file work but the worker may not yet have started.
    revert_pending: bool,
    /// The window moves the tab to another model. Only same-endpoint reports may start.
    switching: bool,
    report_before_switch: bool,
    pending_goals: usize,
    wake_refusal: Option<&'static str>,
    /// A pending model pick was invalidated: the session stays suspended for automatic and new
    /// requests until the window clears it on a valid choice.
    selection_invalid: bool,
}

/// Blocks new turns from the request through publication of the worker result.
/// The session may close before the window sees that result.
pub struct PendingRevert(std::sync::Weak<Inner>);

impl Drop for PendingRevert {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            inner.state.lock().unwrap().revert_pending = false;
            if inner.undo.staged_message_id().is_none() {
                inner.wake_soon();
            }
        }
    }
}

/// Excludes turns and replacement without holding the session lock over file I/O.
struct Reverting<'a>(&'a Inner);

impl<'a> Reverting<'a> {
    fn begin(inner: &'a Inner, mut state: MutexGuard<'_, State>) -> Self {
        state.reverting = true;
        Self(inner)
    }
}

impl Drop for Reverting<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().reverting = false;
        self.0.turn_done.notify_all();
    }
}

impl State {
    /// Automatic work waits while a model switch is pending or an invalidated pick awaits a choice.
    pub(super) fn suspended(&self) -> bool {
        self.revert_pending || self.reverting || self.switching || self.selection_invalid
    }

    fn writes_summary(&self) -> bool {
        self.summary_writer.as_ref().is_some_and(|w| !w.is_cancelled())
    }

    /// A request is given up now.
    fn settle(&mut self) {
        self.settling = Some(std::time::Instant::now() + crate::retry::SETTLE);
    }

    /// Starts a turn: its cancel token.
    fn start(&mut self) -> CancellationToken {
        // The conversation moves on, so the summary would be dropped. The tab's own model writes it
        // under the conversation's name, which the gateway answers one request at a time.
        if self.writes_summary() {
            self.settle();
        }
        if let Some(writer) = self.summary_writer.take() {
            writer.cancel();
        }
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

/// How long closing waits at most, in all, for commands whose process already ended to drain
/// their output and save their final records. Work still running is not waited for.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(1);

/// What the user sends: text and the pictures with it, each its media type and base64 data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Prompt {
    pub text: String,
    pub pictures: Vec<(String, String)>,
}

pub(crate) struct Submission {
    pub(crate) own: bool,
    id: String,
    pub(crate) prompt: Prompt,
    pub(crate) typed: Typed,
    /// The work that a notice of the running program tells of ([`Session::send_notice`]).
    tells: Vec<String>,
    /// May steer a running turn, but cannot take this goal's place at idle.
    queued: bool,
    after_goal: Option<u64>,
}

/// When a message may be given to the session.
#[derive(Clone, Copy, PartialEq)]
enum When {
    PlanDecision {
        revision: u64,
        accepting: bool,
    },
    Always,
    Idle,
    /// Only at idle, with a wake event for the receiving pane.
    FromTab,
    /// No turn has ended that [`Session::drain`] has not told of yet.
    EndsRead,
}

impl Submission {
    pub(crate) fn message(&self, text: String) -> Message {
        let mut message = self.prompt.message(text);
        message.id = Some(self.id.clone());
        if self.queued {
            message.metadata.set_operation_note("native", "queued", true.into());
        }
        if self.own {
            message.metadata.set_operation_note("background", "own", serde_json::json!(true));
        }
        if !self.tells.is_empty() {
            crate::news::mark_told(&mut message, &self.tells);
        }
        undone::note(&mut message, self.own, &self.typed);
        if self.typed.command.is_none() && !self.typed.pastes.is_empty() {
            let text_len = message
                .content
                .iter()
                .filter_map(|c| match c {
                    MessageContent::Text(t) if !t.text.is_empty() => Some(crate::steer::unwrap(&t.text).len()),
                    _ => None,
                })
                .sum();
            crate::history::set_pastes(&mut message, text_len, &self.typed.pastes);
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
    /// Allow this exact auto-mode command for the rest of the open session.
    ForSession,
    Reject,
    /// Rejected, with the user's words for the model: they become the call's result.
    RejectWith(String),
    /// Answered by the user in place of running: the text is the call's result (questions).
    Reply(String),
    /// Not run, with this text as the call's error result (questions closed unanswered).
    Error(String),
    /// Nobody answered in time: declined, or for a question left to the model. Never the user's words.
    Unanswered,
}

/// Who settles a card.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    User,
    /// A rule that changed since it asked.
    Rule,
    /// Its time ran out, as seen at this moment.
    Nobody(std::time::Instant),
}

/// What the model reads for a call the user turned down with words of their own.
pub fn declined_with(reason: &str) -> String {
    format!("The user declined to run this tool, and said: {}", reason)
}

/// A session's events in the order they happened. What the running turn streams comes through
/// oi-kit's channel, the rest straight from the code that knows it: whatever the channel holds goes
/// in before anything else does, so neither overtakes the other.
#[derive(Default)]
struct Stream {
    events: Vec<Event>,
    losses: std::collections::HashMap<usize, TurnLoss>,
    /// The messages the running turn streamed, by id: at the turn's end the session says whether
    /// the conversation holds them all.
    ids: Vec<String>,
    turn: Option<tokio::sync::mpsc::UnboundedReceiver<AgentEvent>>,
    silence: Silence,
}

/// How long the service has not answered the model call under way, read when it is shown. Two are
/// equal when they are of one session.
#[derive(Clone, Default)]
pub struct Silence(Arc<Mutex<Option<std::time::Instant>>>);

impl Silence {
    /// Since when nothing came. `None`: no model call is under way.
    pub fn since(&self) -> Option<std::time::Instant> {
        *self.0.lock().unwrap()
    }

    /// A piece of the answer came. Not a call by itself: one after the last call's end is late.
    fn heard(&self) {
        let mut since = self.0.lock().unwrap();
        if since.is_some() {
            *since = Some(std::time::Instant::now());
        }
    }

    #[doc(hidden)]
    pub fn set(&self, since: Option<std::time::Instant>) {
        *self.0.lock().unwrap() = since;
    }
}

tokio::task_local! {
    /// The clock of the session whose turn the running task is.
    static ANSWERING: Silence;
}

/// A line of a streamed answer came, on the task that reads it.
fn answer_goes_on() {
    let _ = ANSWERING.try_with(Silence::heard);
}

impl PartialEq for Silence {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Silence {}

impl std::fmt::Debug for Silence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "silent since {:?}", self.since())
    }
}

/// Missing messages at one Idle boundary, before the next queued prompt.
pub struct TurnLoss {
    pub ids: Vec<String>,
    pub anchor: String,
}

impl Stream {
    fn streamed(&mut self, e: AgentEvent) {
        if let AgentEvent::Message(m) = e {
            // Also for a provider that does not go through the parsers `answer_goes_on` hears of.
            if m.role == rmcp::model::Role::Assistant {
                self.silence.heard();
            }
            if let Some(id) = &m.id
                && self.ids.last().is_none_or(|last| last != id)
            {
                self.ids.push(id.clone());
            }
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
    usage: Arc<crate::compaction::Meter>,
    parts: Arc<crate::compaction::Preparation>,
    window_told: Arc<AtomicBool>,
    /// Model calls of the running turn whose usage came as zeros, since the last real count.
    uncounted: Arc<std::sync::atomic::AtomicU32>,
    /// Model calls of the session's turns whose token counts came, since it was opened: what a
    /// workflow takes the calls of its agent that gave none from ([`crate::config::CallGate`]).
    counted_calls: Arc<std::sync::atomic::AtomicU32>,
    /// The same as the queue's.
    silence: Silence,
}

fn has_pending_ask(events: &[Event], id: &str) -> bool {
    let start = events.iter().rposition(|e| matches!(e, Event::Idle(_))).map_or(0, |i| i + 1);
    events[start..].iter().any(|e| matches!(e, Event::Ask { id: existing, .. } if existing == id))
}

impl Events {
    /// Queues `event` without waking the window: for a caller that holds the session's state and
    /// wakes once it has let go ([`Self::wake`]).
    fn queue(&self, event: Event) {
        self.queue_all([event]);
    }

    fn queue_all(&self, events: impl IntoIterator<Item = Event>) {
        let mut q = self.queue.lock().unwrap();
        q.catch_up();
        for e in events {
            if let Event::Ask { id, .. } = &e
                && has_pending_ask(&q.events, id)
            {
                continue;
            }
            q.events.push(e);
        }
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
                if let Event::Ask { id, .. } = &e
                    && has_pending_ask(&q.events, id)
                {
                    continue;
                }
                q.events.push(e);
                any = true;
            }
        }
        if any {
            (self.wake)();
        }
    }
}

/// One account per submitted turn. A permission pause creates a new
/// machine but uses this same account. A new prompt gets a new account.
pub(crate) struct Budget {
    events: Events,
    state: Arc<Mutex<State>>,
    denied: AtomicBool,
    pub(crate) background_deferred: AtomicBool,
    pub(crate) weak: std::sync::atomic::AtomicU32,
    /// A workflow's agent: its run is asked before each model call the turn makes.
    gate: Option<crate::config::CallGate>,
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("turn budget")
    }
}

impl Budget {
    fn new(events: Events, state: Arc<Mutex<State>>, gate: Option<crate::config::CallGate>) -> Self {
        Self {
            events,
            state,
            denied: Default::default(),
            background_deferred: Default::default(),
            weak: Default::default(),
            gate,
        }
    }

    pub(crate) fn suspended(&self) -> bool {
        self.state.lock().unwrap().suspended()
    }

    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if self.events.calls.exhausted() {
            self.denied.store(true, Ordering::Release);
            anyhow::bail!("The turn reached its limit of model calls.");
        }
        Ok(())
    }

    pub(crate) fn background_call(&self) -> Result<(), String> {
        if self.suspended() {
            return Err("Paused.".into());
        }
        if !self.events.calls.spare() {
            self.background_deferred.store(true, Ordering::Release);
            return Err("No spare calls for a background summary.".into());
        }
        Ok(())
    }

    /// `parts` works out what the request about to be sent holds; asked only for a gate.
    fn calling(&self, who: Caller, parts: crate::machine::RequestParts<'_>) -> anyhow::Result<()> {
        // A workflow's agent: its own limits first, so that a call they refuse is not counted.
        if let Some(gate) = &self.gate
            && let Err(why) = gate.0.call(self.events.counted_calls.load(Ordering::Relaxed), parts)
        {
            self.denied.store(true, Ordering::Release);
            anyhow::bail!(why);
        }
        let calls = &self.events.calls;
        if let Err(why) = calls.calling(who) {
            self.denied.store(why == RESERVED || calls.exhausted(), Ordering::Release);
            anyhow::bail!(why);
        }
        crate::retry::new_call();
        self.events.silence.set(Some(std::time::Instant::now()));
        self.events.push([Event::Calling]);
        Ok(())
    }

    /// The call just made came to no answer at all: its request was refused, or the endpoint was
    /// not reached. A workflow's run does not count it.
    pub(crate) fn refused(&self) {
        if let Some(gate) = &self.gate {
            gate.0.refused();
        }
    }

    /// Before a request of the summary writer. A workflow's agent asks its run first, as before a
    /// call of its own: a summary is a model call too, and a run at its limit makes none.
    pub(crate) fn summary_call(&self) -> Result<(), String> {
        let Some(gate) = &self.gate else { return Ok(()) };
        gate.0.aside(self.events.counted_calls.load(Ordering::Relaxed))
    }

    /// The same before the turn's own summary, without which it cannot go on: a refusal ends the
    /// turn as a refused call of its own does.
    pub(crate) fn summarizing(&self) -> anyhow::Result<()> {
        if let Err(why) = self.summary_call() {
            self.denied.store(true, Ordering::Release);
            anyhow::bail!(why);
        }
        Ok(())
    }

    /// What a request of the summary writer used. `sent` works out its size in tokens: a workflow's
    /// agent is taken that much for one that gave no counts.
    pub(crate) fn usage(&self, usage: &ProviderUsage, sent: impl FnOnce() -> u64) {
        if let Some(gate) = &self.gate
            && !event::counted(usage)
        {
            gate.0.aside_uncounted(sent());
        }
        self.rejected(usage);
    }

    /// What a call of the conversation used whose answer is not kept (its request was too large).
    /// A workflow's run has it among the agent's own calls already.
    pub(crate) fn rejected(&self, usage: &ProviderUsage) {
        self.events.push([Event::OtherUsage(Usage::from_provider(usage, 1))]);
    }

    pub(crate) fn window_lowered(&self, window: u64, previous: Option<u64>, version: u64) {
        self.events.push([Event::ContextWindowLowered { window, previous, version }]);
    }

    pub(crate) fn warn(&self, text: String) {
        self.events.push([Event::Warning(text)]);
    }

    pub(crate) fn wake(&self) {
        self.events.wake();
    }
}

/// Display information only. Opening a large conversation must not start a writer.
#[derive(Clone, Copy, Default)]
pub struct OpeningContext {
    pub tokens: Option<u64>,
    pub estimated: bool,
    pub compacted: bool,
}

impl OpeningContext {
    /// `project` gives what the model reads after a summary ([`crate::compaction::projected`]).
    fn read(
        messages: &[Message],
        config: &Config,
        tools: &Tools,
        project: impl FnOnce(&Conversation) -> Option<Conversation>,
    ) -> Self {
        if messages.is_empty() {
            return Self { tokens: Some(0), ..Self::default() };
        }
        for m in messages.iter().rev() {
            if m.is_compaction_summary() {
                return Self { compacted: true, ..Self::default() };
            }
            if m.role == rmcp::model::Role::Assistant
                && let Some(count) = m.metadata.operation_note("native", "context")
            {
                let Some(tokens) = count.as_u64().filter(|n| *n > 0) else { break };
                return Self { tokens: Some(tokens), ..Self::default() };
            }
        }
        // Older usage is a billing total. Even a single record can cover several calls.
        // Use the same estimator as inference, without starting MCP servers. The messages before a
        // summary stay in the file, but no request carries them any more.
        let projected = messages
            .iter()
            .any(Message::is_compaction_summary)
            .then(|| project(&Conversation::new_unvalidated(messages.iter().cloned())))
            .flatten();
        let messages = projected.as_ref().map_or(messages, |c| c.messages());
        let fixed = crate::compaction::fixed_tokens(&config.system_prompt, &tools.base_definitions());
        let body = messages.iter().filter(|m| m.is_agent_visible()).map(crate::compaction::message_tokens).sum::<u64>();
        Self { tokens: Some(fixed + body), estimated: true, compacted: false }
    }
}

impl Observer for Events {
    fn usage(&self, usage: &ProviderUsage) -> Option<(u64, u32)> {
        use std::sync::atomic::Ordering::Relaxed;
        self.parts.answered();
        // An endpoint that sends no usage still gets an empty record from oi-kit: not a count.
        if usage.usage.input_tokens.is_none() && usage.usage.output_tokens.is_none() {
            return None;
        }
        // Nor is a count of nothing: the gateway sends zeros for a Codex or Antigravity answer that
        // ends in tool calls, and the sum of the turn's calls with its last answer.
        if !event::counted(usage) {
            self.uncounted.fetch_add(1, Relaxed);
            return None;
        }
        let mut usage = Usage::from_provider(usage, 1 + self.uncounted.swap(0, Relaxed));
        self.counted_calls.fetch_add(usage.calls, Relaxed);
        // What the running compaction measures its point against: the context after the newest of
        // these calls (their average when the gateway summed them).
        self.usage.measure(&mut usage);
        self.push([Event::Usage(usage)]);
        Some((self.usage.used(), usage.calls))
    }

    fn steered(&self, message: &Message) {
        let mut steering = self.steering.lock().unwrap();
        let Some(at) = steering.iter().position(|s| Some(&s.id) == message.id.as_ref()) else { return };
        let sent = steering.remove(at).unwrap();
        drop(steering);
        // The user's message that went in between two steps starts the call budget over.
        if crate::news::own(message) {
            self.calls.reset();
        }
        self.push([Event::Taken(sent.id)]);
    }
}

impl Session {
    /// A session kept in memory only, with the given history.
    pub fn open(id: impl Into<String>, config: Config, history: Conversation, wake: Wake) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        Self::with_store(id.into(), config, history, None, wake, false, None, &std::collections::HashSet::new(), None)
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
        let history = history.with_endpoint(config.endpoint_name.clone(), config.endpoint_id.clone());
        Self::with_history(id, config, history, conversation, wake, false, None)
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
        let history = history.with_endpoint(config.endpoint_name.clone(), config.endpoint_id.clone());
        Self::with_history(id, config, history, conversation, wake, false, None)
    }

    /// Opens a tab's history on the window thread and builds its client on the first turn's worker.
    pub fn open_tab(
        id: String,
        config: Config,
        file: Option<&std::path::Path>,
        wake: Wake,
        key_loader: Option<KeyLoader>,
    ) -> anyhow::Result<Session> {
        Self::open_tab_mode(id, config, file, wake, key_loader, true, false)
    }

    /// Opens an existing history file for a tab without ever creating a blank file if missing,
    /// optionally requiring a real OS exclusive lock (`strict_lock`, used by folder moves).
    pub fn open_tab_existing(
        id: String,
        config: Config,
        file: &std::path::Path,
        wake: Wake,
        key_loader: Option<KeyLoader>,
        strict_lock: bool,
    ) -> anyhow::Result<Session> {
        Self::open_tab_mode(id, config, Some(file), wake, key_loader, false, strict_lock)
    }

    fn open_tab_mode(
        id: String,
        config: Config,
        file: Option<&std::path::Path>,
        wake: Wake,
        key_loader: Option<KeyLoader>,
        create: bool,
        strict_lock: bool,
    ) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        match file {
            Some(file) => {
                let redactor = crate::redact::Redactor::new(&config.api_key);
                let (history, conversation) = if strict_lock {
                    History::open_existing_strict(file, &id, &config.cwd, &config.model, redactor)?
                } else if create {
                    History::open(file, &id, &config.cwd, &config.model, redactor)?
                } else {
                    History::open_existing(file, &id, &config.cwd, &config.model, redactor)?
                };
                let history = history.with_endpoint(config.endpoint_name.clone(), config.endpoint_id.clone());
                Self::with_history(id, config, history, conversation, wake, true, key_loader)
            }
            None => Self::with_store(
                id,
                config,
                Conversation::empty(),
                None,
                wake,
                true,
                key_loader,
                &std::collections::HashSet::new(),
                None,
            ),
        }
    }

    fn with_history(
        id: String,
        config: Config,
        history: History,
        mut conversation: Conversation,
        wake: Wake,
        defer_client: bool,
        key_loader: Option<KeyLoader>,
    ) -> anyhow::Result<Session> {
        history.set_catalogue(config.catalogue());
        history.materialize_legacy_cost(config.catalogue());
        let file = Arc::new(history);
        file.protect(&config.api_key);
        if file.writer_status().is_ok() {
            Self::recover_results(&file, &mut conversation)?;
        }
        Self::with_store(
            id,
            config,
            conversation,
            Some(file),
            wake,
            defer_client,
            key_loader,
            &std::collections::HashSet::new(),
            None,
        )
    }

    fn recover_results(history: &History, conversation: &mut Conversation) -> anyhow::Result<()> {
        // After a restart a missing result cannot tell us whether the tool ran. Preserve the
        // call with an explicit result, as oi-kit's machine does on interruption (Apache-2.0).
        let asking = crate::approval::pending(conversation);
        if let Some(unknown) = unknown_results(conversation, &asking) {
            history.message(&unknown, None).map_err(|e| anyhow::anyhow!("Could not save a tool result: {e}"))?;
            conversation.push(unknown);
        }
        Ok(())
    }

    /// Changes models while retaining the writer. A failed rebuild leaves the old session usable.
    /// `key_loader` reads the key of the endpoint chosen: the new session's key, client and
    /// redaction all come from it, so nothing of the endpoint before remains.
    pub fn reopen_file(
        &self,
        mut config: Config,
        wake: Wake,
        key_loader: Option<KeyLoader>,
    ) -> anyhow::Result<Session> {
        anyhow::ensure!(crate::redact::Redactor::can_hide(&config.api_key), crate::redact::RESERVED_KEY);
        // Exhaustively destructure Inner so any new field forces an explicit carry/wait/drop choice.
        let Inner {
            plan: _,              // restored from the journal after flushing any pending edit
            caller: _,            // dropped: replacement tab session is always a parent session
            handover: _,          // dropped: bound handover belongs to the old session's destination
            id,                   // carried: same session id
            config: old_config,   // carried below: capture_scope, command_output, refused_reasoning
            cwd_id: old_cwd_id,   // compared against new folder's identity before carrying bash approvals
            keys: _,              // dropped: rebuilt for the new endpoint/key
            key_loader: _,        // dropped: replaced by incoming key_loader
            used: _,              // carried via file.replace_writer's merged redactor
            store,                // carried via history file reload; its version goes on below
            tools: _,             // carried: running shells handed over
            events: _,            // dropped: old pane's event channel ends with old port
            turn: _,              // dropped: switch_model requires !state.running
            state: _,             // carried/waited for via switch_model's exhaustive State destructuring
            close_cancel: _,      // dropped: old session's in-flight title is cancelled on replacement
            turn_done: _,         // dropped: switch_model requires !state.running
            file,                 // carried via file.replace_writer
            undo: _,              // carried: staged undo reloaded from history file
            subagents,            // waited for before switching; what they cost is carried below
            workflows: _,         // waited for with them; the next session reads their state files
            temp_undo: _,         // dropped: file-backed sessions always have temp_undo == false
            titling: _,           // dropped: derived from file.title().is_some() in with_store
            user_named,           // carried: the chat keeps its name
            notes: _,             // carried by Meter::inherit_notices -> inherit_instruction_notes
            streamed_saved: _,    // dropped: switch_model requires !state.running
            unsaved,              // carried: copied to replacement session below
            ask_reasons: _,       // dropped: rebuilt from pending asks in with_store
            calls,                // carried: shared call budget and Stop flag via config.calls
            opening_context: _,   // rebuilt from the replacement history
            effective_window: _,  // dropped: the replacement takes the incoming config's context_window
            suggested_version: _, // dropped: replacement recomputes suggestions for the new model
        } = &*self.inner;
        let file = file.as_ref().ok_or_else(|| anyhow::anyhow!("The session has no history file."))?;
        config.calls = Some(calls.clone());
        let cwd = config.cwd.clone();
        // Blocker 7: carry what was allowed for this session ONLY when BOTH path AND the stored
        // filesystem directory identity captured when the old session opened match the new folder
        // (fail closed if identity is unavailable or if the directory at that path was replaced).
        let same_folder = cwd == old_config.cwd
            && old_cwd_id
                .as_deref()
                .zip(claude_switch_core::config::permission_folder_key(&cwd).as_deref())
                .is_some_and(|(a, b)| a == b);
        config.session_approvals = old_config.session_approvals.clone().filter(|_| same_folder);
        let model = config.model.clone();
        let catalogue = config.catalogue().to_owned();
        config.capture_scope.clone_from(&old_config.capture_scope);
        config.command_output.clone_from(&old_config.command_output);
        config.refused_reasoning.clone_from(&old_config.refused_reasoning);
        // No wake or publication can slip between the final save and opening the file again.
        let incoming = config.api_key.clone();
        let deferred = key_loader.is_some() && incoming.is_empty();
        let same_folder_path = cwd == old_config.cwd;
        let session = self
            .switch_model(&incoming, deferred, same_folder_path, |skip_live| {
                file.replace_writer(
                    &model,
                    &cwd,
                    config.endpoint_name.clone(),
                    config.endpoint_id.clone(),
                    crate::redact::Redactor::new(&config.api_key),
                    |history, conversation| {
                        history.set_catalogue(&catalogue);
                        let next = Arc::new(history);
                        let session = Self::with_store(
                            id.clone(),
                            config,
                            conversation,
                            Some(next.clone()),
                            wake,
                            key_loader.is_some(),
                            key_loader,
                            skip_live,
                            subagents.as_ref().map(|s| s.costs.clone()),
                        )?;
                        file.replaced_by(next);
                        session.inner.store.count_on(store);
                        Ok(session)
                    },
                )
                .map_err(|e| e.to_string())
            })
            .map_err(anyhow::Error::msg)?;
        *session.inner.unsaved.lock().unwrap() = unsaved.lock().unwrap().clone();
        session.set_user_named(user_named.load(Ordering::SeqCst));
        // Section 5: persist explicit endpoint/model selection on switch so reopening after an
        // API error or undo stays on the selected service.
        let endpoint_changed = session.inner.config.model != old_config.model
            || session.inner.config.endpoint_name != old_config.endpoint_name
            || session.inner.config.endpoint_id != old_config.endpoint_id;
        if endpoint_changed && let Some(file) = &session.inner.file {
            let _ = file.record_endpoint_selection();
        }
        Ok(session)
    }

    /// The reason this open session is read-only, if any.
    pub fn writer_status(&self) -> Result<(), String> {
        self.inner.file.as_ref().map_or(Ok(()), |file| file.writer_status().map_err(|e| e.to_string()))
    }

    /// Whether [`Self::writer_status`] has a reason, without waiting for a write under way.
    pub fn is_read_only(&self) -> bool {
        self.inner.file.as_ref().is_some_and(|file| file.is_read_only())
    }

    /// Preflight for a prompt the window still holds, before handing it to the agent.
    pub fn prepare_action(&self) -> Result<bool, ActionError> {
        self.action_state().map(|(_, taken)| taken)
    }

    // All entry points that write or prepare to write use this guard. A stale reader becomes
    // current, but the action it confirmed against the old view is refused.
    fn action_state(&self) -> Result<(MutexGuard<'_, State>, bool), ActionError> {
        self.action_state_for(false)
    }

    fn action_state_for(&self, revert: bool) -> Result<(MutexGuard<'_, State>, bool), ActionError> {
        let mut state = self.inner.state.lock().unwrap();
        if state.reverting || (state.revert_pending && !revert) {
            return Err(ActionError::Changed("Wait for Undo or Redo to finish."));
        }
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
        let _ = self.inner.undo.save_again();
        Ok((state, taken))
    }

    fn take_writer(&self, state: &mut State) -> anyhow::Result<bool> {
        let Some(file) = &self.inner.file else { return Ok(false) };
        let old_title = file.title();
        let Some(mut conversation) = file.take_writer(Self::recover_results)? else {
            return Ok(false);
        };
        self.inner.calls.reload(file);
        let old_undo = self.staged();
        self.inner.undo.reload();
        self.inner.undo.forget_staged_unless(|id| conversation.messages().iter().any(|m| m.id.as_deref() == Some(id)));
        let asks = crate::approval::pending(&conversation);
        // As when the session opens on them: the calls before these that came without a count
        // are still the gateway's to sum.
        if !asks.is_empty() {
            self.inner.events.uncounted.store(file.uncounted(), Ordering::Relaxed);
        }
        state.asking = asks.iter().map(|a| a.id.clone()).collect();
        state.deadlines.clear();
        state.recovered = state.asking.iter().cloned().collect();
        let cx = self.inner.tools.context();
        let mut records = std::mem::take(&mut *file.work.lock().unwrap());
        let known = records.len();
        for id in crate::news::used_ids(&conversation).iter().chain(records.iter().map(|r| &r.id)) {
            cx.shells.reserve(id);
        }
        if self.inner.config.wake {
            crate::news::legacy(&mut conversation, &mut records);
            self.inner.tools.context().shells.restore(
                cx,
                self.inner.store.clone(),
                records,
                known,
                &std::collections::HashSet::new(),
            );
        }
        if let Some(s) = &self.inner.subagents {
            s.set_limit(file.opening_limit.lock().unwrap().unwrap_or(crate::subagents::DEFAULT_LIMIT));
            let records = std::mem::take(&mut *file.children.lock().unwrap());
            // Off this thread, which is the window's: it shows what it had until the worker is done.
            s.costs.lock().unwrap().rereading();
            let read = file.child_costs_until_now(records.clone(), self.catalogue().to_owned());
            let (costs, events) = (s.costs.clone(), self.inner.events.clone());
            crate::runtime::get().spawn_blocking(move || {
                let read = read();
                costs.lock().unwrap().reread(read);
                events.push([Event::Children]);
            });
            s.restore(records, &conversation, self.inner.undo.staged_message_id().as_deref());
            if let Some(w) = &self.inner.workflows {
                w.restore(&conversation, self.inner.undo.staged_message_id().as_deref());
            }
            self.inner.events.push([Event::Children]);
        }
        let title = file.title();
        self.inner.store.reload(
            conversation,
            file.users.load(Ordering::Acquire),
            old_title != title || old_undo != self.staged(),
        );
        self.inner.titling.store(title.is_some(), Ordering::SeqCst);
        for ask in asks.iter().filter(|ask| ask.name.starts_with(crate::mcp::PREFIX)) {
            self.inner.tools.bind_restored_mcp(&ask.id, ask.mcp.as_ref());
        }
        for ask in &asks {
            cx.restore_asked_target(ask);
        }
        self.refresh_ask_reasons();
        let rules = self.inner.config.rules.read().unwrap();
        let rev = self.inner.config.rules.revision();
        let mut approvals = self.inner.bash_approvals().held();
        approvals.waiting = asks
            .iter()
            .filter(|ask| ask.name == crate::tools::bash::NAME)
            .filter_map(|ask| {
                crate::bash_approval::Scope::new_at(&self.inner.config.cwd, &rules, rev, &ask.input)
                    .ok()
                    .map(|scope| (ask.id.clone(), scope))
            })
            .collect();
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

    /// `child_costs`: what the subagents cost so far, from the session this one replaces. Without
    /// it their journals are read here.
    #[allow(clippy::too_many_arguments)]
    fn with_store(
        id: String,
        mut config: Config,
        history: Conversation,
        file: Option<Arc<History>>,
        wake: Wake,
        defer_client: bool,
        key_loader: Option<KeyLoader>,
        skip_live: &std::collections::HashSet<String>,
        child_costs: Option<crate::history::child_cost::Shared>,
    ) -> anyhow::Result<Session> {
        // What the session loads by itself (instructions, skills) is checked against the tools'
        // rules, so the context comes first.
        let (cx, loaded) = prepare_instructions(&config);
        config.load_places = Some(cx.load_places().to_vec());
        if config.system_prompt.is_empty() {
            let mut env = crate::prompt::Environment::here(&config.cwd);
            if let Some(file) = &file {
                file.remember_environment(&mut env)?;
            }
            config.system_prompt = crate::prompt::with_instructions(&env, &loaded);
            config.system_prompt.push_str(&config.system_prompt_suffix);
        }
        // A child draws from its parent's budget; otherwise the file's count goes on, and what the
        // last session on this file still held (the cost of a review, that Stop holds).
        let (calls, caller) = if config.child
            && let Some(shared) = &config.calls
        {
            (shared.clone(), Caller::Child)
        } else {
            (Calls::new(config.max_turns, file.as_ref(), config.calls.as_deref()), Caller::Parent)
        };
        config.calls = Some(calls.clone());
        let notes = loaded.notes;
        config.chatgpt_turn = config.signed.as_ref().map(|_| Arc::default());
        config.refused_reasoning.get_or_insert_with(Arc::default);
        let client = if defer_client { None } else { Some(Arc::new(provider::build_for_session(&config, &id)?)) };
        // What the session keeps out: the file's own when there is one, so that it and the session
        // add to the same.
        let used = match &file {
            Some(file) => file.shared(),
            None => Arc::new(std::sync::Mutex::new(crate::redact::Redactor::new(&config.api_key))),
        };
        // A search provider's error may repeat it.
        for key in
            config.search.iter().chain(&config.search_more).filter_map(|p| p.key.as_ref()).filter(|key| !key.is_empty())
        {
            used.held().add(key);
        }
        calls.credentials.join(&used);
        let silence = Silence::default();
        let events = Events {
            calls: calls.clone(),
            queue: Arc::new(Mutex::new(Stream { silence: silence.clone(), ..Stream::default() })),
            silence,
            wake,
            steering: Arc::default(),
            uncounted: Arc::default(),
            counted_calls: Arc::default(),
            usage: Arc::default(),
            parts: Arc::default(),
            window_told: Arc::default(),
        };
        // Even a fully staged undo can be redone before the next request.
        if file.is_some() && !config.child && !history.messages().is_empty() {
            events.parts.restored();
        }
        let mut history = history;
        let mut records = file.as_ref().map(|h| std::mem::take(&mut *h.work.lock().unwrap())).unwrap_or_default();
        let known = records.len();
        if config.wake && file.as_ref().is_none_or(|f| f.writer_status().is_ok()) {
            crate::news::legacy(&mut history, &mut records);
        }
        let policy = config.compaction.clone();
        let effective_window = Arc::new(Mutex::new(WindowState::new(config.context_window)));
        let store_window = effective_window.clone();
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
            undo.forget_staged_unless(|id| history.messages().iter().any(|m| m.id.as_deref() == Some(id)));
        }
        let images = Arc::new(AtomicBool::new(config.supports_pictures()));
        let store = Store::new(id.clone(), history, Arc::new(events.clone()), file.clone(), move || {
            let window = store_window.lock().unwrap().value;
            crate::compaction::running_point(policy.as_ref().map(|p| p.point()).unwrap_or_default(), window)
        });
        let scope = config
            .capture_scope
            .get_or_insert_with(|| crate::tools::capture_space::session_scope(file.as_deref().map(History::path)));
        let mut cx = cx
            .with_session_id(id.clone(), config.child)
            .with_capture_scope(scope)
            .with_read_images(images.clone())
            .with_undo(undo.clone())
            .with_session_approvals(config.session_approvals.get_or_insert_with(Default::default).clone())
            .with_wake(config.wake)
            .with_unattended(config.unattended.is_some());
        cx.bash_rules = Some(config.rules.clone());
        let command_output = config.command_output.get_or_insert_with(Default::default);
        command_output.include(&used.held());
        command_output.remember_key(&config.api_key);
        for key in
            config.search.iter().chain(&config.search_more).filter_map(|p| p.key.as_ref()).filter(|key| !key.is_empty())
        {
            command_output.remember_key(key);
        }
        cx.command_output = command_output.clone();
        if let Some((parent_undo, anchor)) = &config.parent_undo {
            cx = cx.with_parent_undo(parent_undo.clone(), anchor.clone());
        }
        if let Some((parent_shells, task_call, task_launch)) = &config.child_shells {
            cx = cx.with_child_shells(parent_shells.clone(), task_call.clone(), task_launch.clone());
        } else {
            cx.shells.mask_output(used.clone());
        }
        cx.read_files.clone_from(&config.read_files);
        // Read before the context is the tools': through its checks, and before it is moved.
        if let Some(own) = config.own_folder.as_deref() {
            let mut rules = config.rules.write().unwrap();
            if rules.readable.is_empty() {
                use crate::instructions::{OWN_FILE, OWN_SKILLS};
                for dir in [Some(own.to_path_buf()), std::fs::canonicalize(own).ok()].into_iter().flatten() {
                    rules.readable.extend([dir.join(OWN_FILE), dir.join(OWN_SKILLS)]);
                }
            }
        }
        let skills = crate::skills::load(&cx, &config.cwd, config.claude_home.as_deref(), config.own_folder.as_deref());
        // MCP servers: a subagent shares its parent's; a root session always keeps a live
        // holder so servers added in Settings start from the next request.
        let own_mcp = config.shared_mcp.is_none();
        let mcp = config.shared_mcp.clone().unwrap_or_else(|| {
            Arc::new(crate::mcp::Mcp::new(
                &id,
                config.cwd.clone(),
                config.mcp_servers.clone(),
                config.shell_env_remove.clone(),
            ))
        });
        config.shared_mcp = Some(mcp.clone());
        let plan = crate::plan::Document::new(file.as_ref());
        plan.set_wake(events.wake.clone());
        let mut tools = Tools::all(Arc::new(cx), config.shell_env_remove.clone()).with_history(used.clone());
        tools = tools.with_mcp(mcp.clone()).with_plan(plan.clone());
        if let Some(names) = &config.tools_only {
            tools = tools.only(names);
        }
        let subagents = (!config.child).then(|| {
            // Older callers supply only alternatives. A model can also disappear
            // from discovery while its tab remains usable. Keep endpoint order.
            config.subagent_models.push(config.base_model().to_owned());
            let mut seen = std::collections::HashSet::new();
            config.subagent_models.retain(|id| seen.insert(id.clone()));
            let dir = file.as_ref().map(|f| f.path().with_extension("agents"));
            let mut subagents = crate::subagents::Subagents::new(
                &id,
                config.clone(),
                dir,
                key_loader.clone(),
                used.clone(),
                undo.clone(),
                tools.context(),
            );
            if let Some(costs) = &child_costs {
                subagents.costs = costs.clone();
            }
            Arc::new(subagents)
        });
        if let Some(s) = &subagents {
            let saved = file.as_ref().and_then(|f| *f.opening_limit.lock().unwrap());
            let limit = s.set_limit(saved.unwrap_or(config.subagent_limit));
            if saved.is_none()
                && limit != crate::subagents::DEFAULT_LIMIT
                && let Some(file) = &file
                && !file.is_read_only()
            {
                let events = events.clone();
                file.queue_limit(limit, move || events.wake());
            }
            tools = tools.with_subagents(s.clone(), &config, s.agents());
        }
        // Their agents are the session's subagents, and their state files lie beside those agents' own.
        let workflows = subagents.as_ref().map(|s| {
            let dir = file.as_ref().map(|f| f.path().with_extension("agents"));
            Arc::new(crate::workflows::Workflows::new(s.clone(), tools.context().clone(), dir, &config))
        });
        if let Some(w) = &workflows {
            tools = tools.with_workflows(w.clone());
        }
        tools = tools.with_skills(skills);
        tools.set_search(config.search.clone(), &config.search_more);
        tools = tools.without(&config.tools_without).settled();
        let tools = Arc::new(tools);
        {
            // Weak: the tools' shells hold the store, so a strong handle here would keep both alive.
            let tools_for_store = Arc::downgrade(&tools);
            let tools_for_targets = tools_for_store.clone();
            store.set_mcp_ask_lookup(move |call_id| tools_for_store.upgrade()?.bound_mcp_recorded(call_id));
            store.set_write_ask_lookup(move |call_id| tools_for_targets.upgrade()?.context().asked_target(call_id));
        }
        // Also where earlier work is not told of: a second command of the same ID would be taken for
        // the first, output already read included.
        for id in store.read(crate::news::used_ids).iter().chain(records.iter().map(|r| &r.id)) {
            tools.context().shells.reserve(id);
        }
        if config.wake && writable {
            tools.context().shells.restore(tools.context(), store.clone(), records, known, skip_live);
        }
        if let Some(s) = &subagents {
            let events = events.clone();
            let (relayed, woken) = (events.clone(), events.clone());
            s.set_notify(Arc::new(move || events.push([Event::Children])));
            s.set_relay(Arc::new(move |e| relayed.push([e])));
            if let Some(file) = &file {
                let records = std::mem::take(&mut *file.children.lock().unwrap());
                if child_costs.is_none() {
                    *s.costs.lock().unwrap() = file.read_child_costs(&records, config.catalogue());
                }
                if !records.is_empty() {
                    s.restore(records, &store.snapshot(), undo.staged_message_id().as_deref());
                }
                let file = file.clone();
                s.set_save(Box::new(move |record| {
                    if !file.child(record) {
                        // The window says so ([`Session::children_unsaved`]).
                        woken.wake();
                    }
                }));
            }
        }
        if let Some(w) = &workflows {
            let events = events.clone();
            w.set_notify(Arc::new(move || events.push([Event::Children])));
            w.restore(&store.snapshot(), undo.staged_message_id().as_deref());
        }
        if own_mcp {
            let events = events.clone();
            mcp.set_notify(Arc::new(move || events.push([Event::Mcp])));
        }
        // Calls that asked before the session was closed ask again: the conversation reopens
        // paused at them.
        let asks = if writable { store.read(crate::approval::pending) } else { Vec::new() };
        config.rules.track(tools.cx.bash_approvals.as_ref().unwrap());
        let ask_reasons = Arc::new(Mutex::new(HashMap::new()));
        {
            let rules = config.rules.read().unwrap();
            let rev = config.rules.revision();
            let mut approvals = tools.cx.bash_approvals.as_ref().unwrap().held();
            let mut reasons = ask_reasons.lock().unwrap();
            for ask in &asks {
                if ask.name.starts_with(crate::mcp::PREFIX) {
                    let _ = tools.bind_restored_mcp(&ask.id, ask.mcp.as_ref());
                }
                tools.context().restore_asked_target(ask);
                if ask.name == crate::tools::bash::NAME
                    && let Ok(scope) = crate::bash_approval::Scope::new_at(&config.cwd, &rules, rev, &ask.input)
                {
                    approvals.waiting.insert(ask.id.clone(), scope);
                }
                if let Some(reason) =
                    rules.card_reason(&config.cwd, crate::command_safety::Shell::here(), &ask.name, &ask.input)
                {
                    reasons.insert(ask.id.clone(), reason);
                }
            }
        }

        // The turn goes on from the file: the calls before them that came without a count are
        // still the gateway's to sum, so they are counted again as they were.
        if !asks.is_empty() && file.is_some() {
            events.uncounted.store(file.as_ref().map_or(0, |h| h.uncounted()), Ordering::Relaxed);
        }
        let state = State {
            asking: asks.iter().map(|a| a.id.clone()).collect(),
            recovered: asks.iter().map(|a| a.id.clone()).collect(),
            quiet: true,
            ..State::default()
        };
        // Where nobody answers they stay unrun: the next message closes them.
        if config.unattended.is_none() {
            events.push(asks.into_iter().map(|a| Event::Ask { id: a.id, name: a.name, input: a.input }));
        }
        let state = Arc::new(Mutex::new(state));
        let titling = Arc::new(AtomicBool::new(file.as_ref().is_some_and(|f| f.title().is_some())));
        let cwd_id = claude_switch_core::config::permission_folder_key(&config.cwd);
        let opening_context = if file.is_some() && !config.child {
            store.with_before(undo.staged_message_id().as_deref(), |active| {
                OpeningContext::read(active, &config, &tools, |c| {
                    crate::compaction::projected(c, store.point(), &used.held())
                })
            })
        } else {
            OpeningContext::default()
        };
        let call_gate = config.call_gate.clone();
        let inner = Arc::new(Inner {
            plan,
            opening_context,
            id,
            config,
            cwd_id,
            keys: Mutex::new(crate::session::keys::Keys {
                capture: client
                    .clone()
                    .map(|client| Arc::new(crate::compaction::Capture::new(client, used.clone(), images.clone()))),
                client,
                ..Default::default()
            }),
            handover: Mutex::default(),
            key_loader,
            used,
            store,
            tools,
            turn: Mutex::new(Turn {
                budget: Arc::new(Budget::new(events.clone(), state.clone(), call_gate)),
                verified: None,
            }),
            events,
            state,
            close_cancel: CancellationToken::new(),
            turn_done: Condvar::new(),
            file,
            undo,
            temp_undo,
            titling,
            user_named: AtomicBool::new(false),
            suggested_version: Mutex::new(None),
            streamed_saved: AtomicBool::new(true),
            unsaved: Mutex::default(),
            ask_reasons,
            subagents,
            workflows,
            notes: Mutex::new(notes),
            calls,
            caller,
            effective_window,
        });
        if let Some(s) = &inner.subagents {
            let this = Arc::downgrade(&inner);
            s.set_settled(Arc::new(move || {
                if let Some(inner) = this.upgrade() {
                    inner.wake_soon();
                }
            }));
        }
        if !inner.config.child {
            let this = Arc::downgrade(&inner);
            inner.tools.context().shells.set_notify(Arc::new(move || {
                let Some(inner) = this.upgrade() else { return };
                inner.events.push([Event::Shells]);
                inner.wake_soon();
            }));
        }
        Ok(Session { inner, owner: true })
    }

    /// What to tell the user about the session's instruction files (cut, left out, long), each
    /// once: those told before in this session, also before it was reopened, are not given again.
    /// A notice whose state can pass (cut, left out, too slow, not found, not readable) is not told
    /// for good: once the file is read well, the next time it is not, that is said again.
    pub fn take_instruction_notes(&self) -> Vec<crate::instructions::Note> {
        let mut notes = std::mem::take(&mut *self.inner.notes.lock().unwrap());
        if let Some(file) = &self.inner.file {
            let keys: Vec<String> = notes.iter().map(|n| n.key()).collect();
            let passed: Vec<String> = file
                .told_keys()
                .into_iter()
                .filter(|k| crate::instructions::key_comes_and_goes(k) && !keys.contains(k))
                .collect();
            let _ = file.untold(passed);
            notes.retain(|n| !file.told(&n.key()));
            // Not saved: at worst it is told again at the next opening.
            let _ = file.set_told(notes.iter().map(|n| n.key()).collect());
        }
        notes
    }

    /// Carries notices that the old session has yet to tell into a same-session rebuild.
    pub fn inherit_instruction_notes(&self, previous: &Session) {
        let notes = std::mem::take(&mut *previous.inner.notes.lock().unwrap());
        self.inner.notes.lock().unwrap().extend(notes);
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

    /// What to tell the user when the end of the staged undo could not be saved.
    pub fn undo_unsaved(&self) -> Option<String> {
        self.inner
            .undo
            .unsaved()
            .map(|why| format!("The end of the undo could not be saved ({why}). Switch tries again."))
    }

    pub fn undo_boundary(&self) -> Option<UndoBoundary> {
        self.staged().map(|staged| UndoBoundary { staged, version: self.version() })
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

    pub fn reserve_revert(&self) -> PendingRevert {
        self.inner.state.lock().unwrap().revert_pending = true;
        PendingRevert(Arc::downgrade(&self.inner))
    }

    /// Undoes to prompt `message_id`: it and what follows are to be hidden, and with `files` the
    /// files Write and Edit changed since go back. Not while a turn runs.
    pub fn stage_undo(&self, message_id: &str, files: bool) -> Result<crate::undo::Staged, String> {
        let (state, _) = self.action_state_for(true).map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Stop the turn before undoing.".into());
        }
        let prompts = self.prompts_from(message_id).ok_or("That message is not in the conversation.")?;
        let conversation = self.inner.store.snapshot();
        let messages = conversation.messages();
        let at = messages.iter().position(|m| m.id.as_deref() == Some(message_id));
        let reservation = Reverting::begin(&self.inner, state);
        let staged = match self.inner.undo.stage(message_id, &prompts, files) {
            Ok(staged) => staged,
            Err(why) => {
                drop(reservation);
                self.inner.wake_soon();
                return Err(why);
            }
        };
        self.inner.events.parts.undone();
        // The subagents the undone turns started go with them, along with any background shells
        // they started (including after a model switch or MCP restart).
        if let Some(at) = at {
            // The runs first: each then knows why its agents end.
            if let Some(workflows) = &self.inner.workflows {
                workflows.discard_from(at, false);
                // And a run of an earlier turn that one of these let go on.
                workflows.undone_turns(&prompts);
            }
            if let Some(children) = &self.inner.subagents {
                children.discard_from(at, false);
            }
            let shells = &self.inner.tools.context().shells;
            shells.kill_undone_child_shells(&messages[at..]);
            // And what the agents of a run that went on in these turns left: its call is of an
            // earlier turn, so only the turn they ran in says that it is of these.
            shells.kill_undone_turns(&prompts);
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
        let (state, _) = self.action_state_for(true).map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Stop the turn before redoing.".into());
        }
        confirmed(self.staged().as_ref())?;
        let reservation = Reverting::begin(&self.inner, state);
        let left = self.inner.undo.redo(restore_files);
        if left.is_ok() {
            if let Some(children) = &self.inner.subagents {
                children.bring_back();
                if let Some(workflows) = &self.inner.workflows {
                    workflows.bring_back();
                }
            }
            // Else the turns are still undone, and what their agents start late with them.
            self.inner.tools.context().shells.clear_undone_launches();
        }
        drop(reservation);
        // News waited while the undo was staged.
        self.inner.wake_soon();
        left
    }

    /// Whether everything the turn that ended last streamed is in the stored conversation.
    /// Said for every end of a turn, Stop included, before the turn's end is told.
    pub fn streamed_was_saved(&self) -> bool {
        self.inner.streamed_saved.load(Ordering::Acquire)
    }

    /// The ids among `ids` of messages the stored conversation does not hold.
    pub fn unstored(&self, ids: &[String]) -> Vec<String> {
        self.inner.store.missing(ids)
    }

    /// The id of the stored conversation's last message, if its last message has one.
    pub fn last_stored_id(&self) -> Option<String> {
        self.inner.store.last_id()
    }

    /// Keeps what a turn streamed and the conversation did not hold, with the notice that goes
    /// with it: a pane opened on the session later shows both (`unsaved.rs`).
    pub fn keep_unsaved(&self, pieces: Vec<crate::unsaved::Unsaved>, notice: String) {
        let keys = self.inner.redactor();
        let mut pieces = pieces;
        for piece in &mut pieces {
            piece.text = keys.text(&piece.text).into_owned();
        }
        self.inner.unsaved.lock().unwrap().keep(pieces, keys.text(&notice).into_owned());
    }

    /// Whether the session keeps pieces of a turn that the conversation did not hold.
    pub fn has_unsaved(&self) -> bool {
        !self.inner.unsaved.lock().unwrap().is_empty()
    }

    /// The kept pieces that are still to show: those whose message is stored now, or whose
    /// anchor is gone, are taken out. With the notice that goes with them.
    pub fn unsaved(&self) -> (Vec<crate::unsaved::Unsaved>, Option<String>) {
        self.read_unsaved(&mut self.inner.unsaved.lock().unwrap())
    }

    /// Read the visible pieces without removing obsolete entries from the desktop's buffer.
    pub fn preview_unsaved(&self) -> (Vec<crate::unsaved::Unsaved>, Option<String>) {
        let mut kept = self.inner.unsaved.lock().unwrap().clone();
        self.read_unsaved(&mut kept)
    }

    pub fn staged_message_id(&self) -> Option<String> {
        self.inner.undo.staged_message_id()
    }

    fn read_unsaved(&self, kept: &mut crate::unsaved::Kept) -> (Vec<crate::unsaved::Unsaved>, Option<String>) {
        let store = &self.inner.store;
        let keys = self.inner.redactor();
        let mut pieces = kept.prune(&|id| store.holds(id)).to_vec();
        // Prune by the original id, but position a hidden message at the
        // preceding visible block, even after later turns have arrived.
        if !pieces.is_empty() {
            let history = store.snapshot();
            let shown = crate::shown::shown_with_pictures(&history, false);
            for piece in &mut pieces {
                if let Some(at) = history.messages().iter().position(|m| m.id.as_ref() == Some(&piece.anchor))
                    && let Some(id) =
                        shown.iter().rev().find(|item| item.message <= at).and_then(|item| item.message_id.as_ref())
                {
                    piece.anchor.clone_from(id);
                }
            }
        }
        for piece in &mut pieces {
            piece.text = keys.text(&piece.text).into_owned();
        }
        (pieces, kept.notice().map(|text| keys.text(text).into_owned()))
    }

    /// The notice that goes with the kept pieces, while there is one.
    pub fn unsaved_notice(&self) -> Option<String> {
        let kept = self.inner.unsaved.lock().unwrap();
        kept.notice().map(|text| self.inner.redactor().text(text).into_owned())
    }

    /// For the tests: says what the next end of a turn will about its streamed text.
    #[cfg(feature = "fake")]
    pub fn say_streamed_saved(&self, saved: bool) {
        self.inner.streamed_saved.store(saved, Ordering::Release);
    }

    /// For the tests: forgets what was kept of a turn.
    #[cfg(feature = "fake")]
    pub fn forget_unsaved(&self) {
        self.inner.unsaved.lock().unwrap().clear();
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

    /// Preflight for an in-place same-file replacement (model switch, folder move, or MCP restart),
    /// which preserves any staged undo across the rebuild.
    /// When `carry_calls` is true (same-folder model switch), running background MCP/worker calls
    /// are carried across the rebuild instead of blocking it.
    pub fn prepare_switch(&self, carry_calls: bool) -> Result<(), String> {
        let (state, _) = self.action_state().map_err(|e| e.to_string())?;
        if state.running || !state.asking.is_empty() {
            return Err("Wait for the turn to finish.".into());
        }
        if !carry_calls && self.has_running_calls() {
            return Err("Wait for the background tool call to finish.".into());
        }
        self.flush_results()
    }

    /// Whether any background MCP/worker call is currently running on this session.
    pub fn has_running_calls(&self) -> bool {
        self.inner.tools.context().shells.has_running_calls()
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

    /// A deterministic, cancellable worker wait for randomised and lifecycle tests.
    #[cfg(feature = "fake")]
    pub fn fake_worker_cancellable(&self, job: &str) -> (String, Box<dyn FnOnce() + Send>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let cancel = CancellationToken::new();
        let wait_cancel = cancel.clone();
        let report = format!("REPORT_{job}");
        let id = self.inner.tools.context().shells.add_call(
            "",
            ("w".into(), "result".into(), serde_json::json!({"job":job})),
            0,
            cancel,
            move |_| async move {
                tokio::select! {
                    _ = wait_cancel.cancelled() => ("cancelled".into(), true),
                    _ = rx => (report, false),
                }
            },
        );
        (
            id,
            Box::new(move || {
                let _ = tx.send(());
            }),
        )
    }

    #[cfg(feature = "fake")]
    pub fn fake_worker_read(&self, job: &str) {
        let input = serde_json::json!({"job":job});
        let mut scan = self.inner.store.delivery().get().unwrap().clone();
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
        self.compact_written(&summary.into(), basis)
    }

    /// Only an eager destination can rule out delivery before the submission worker runs.
    pub fn can_arm_summary(&self, summary: &crate::compaction::Written) -> bool {
        self.inner.key_loader.is_some() || summary.permits(&self.inner.config)
    }

    pub fn bind_handover(
        &self,
        id: String,
        summary: &crate::compaction::Written,
        current: impl Fn(&Config) -> bool + Send + Sync + 'static,
    ) {
        *self.inner.handover.lock().unwrap() =
            Some(BoundHandover { id, summary: summary.clone(), current: Box::new(current) });
    }

    pub fn compact_written(&self, summary: &crate::compaction::Written, basis: u64) -> Result<(), String> {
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
        if summary.text.trim().is_empty() {
            return Err("The conversation was not compacted: the summary was empty.".into());
        }
        let conversation = self.inner.store.snapshot();
        let shells = &self.inner.tools.context().shells;
        // One note is appended to the original history, never a second copy of earlier turns
        // (`compaction::marker`). What ended in the background and the summary hides from the
        // model is told again after it, under the gate no ending can arrive between.
        let gate = shells.sealed.lock().unwrap();
        let note = crate::compaction::marker(&conversation, summary, &self.inner.config);
        self.inner.events.usage.reset();
        let saved = self
            .inner
            .store
            .append(note)
            // A notice the summary hides that the model never answered is told again after it,
            // under the same gate (`news::scan`).
            .and_then(|()| self.inner.save_news().map_err(anyhow::Error::msg));
        drop(gate);
        self.inner.wake_soon();
        saved.map_err(|e| format!("Could not save the compaction: {e}"))?;
        if let Some(title) = summary.title.clone() {
            self.inner.rename_later(title);
        }
        Ok(())
    }

    /// The conversation as this session has it, for a summary written from it.
    pub fn summary_snapshot(&self) -> Result<crate::compaction::Snapshot, String> {
        let hold = self.inner.events.parts.hold();
        let (config, capture) = self.inner.summary_client()?;
        let inner = self.inner.clone();
        Ok(crate::compaction::Snapshot::new(&config, self.conversation(), Some(capture), self.redactor())
            .with_work(inner.active_records())
            .track(Arc::new(move || inner.summary_client()))
            .held(hold))
    }

    /// For a summary written without the session's saved parts: ends the background writer, and
    /// none starts until what is returned is dropped.
    pub fn hold_parts(&self) -> crate::compaction::Hold {
        let hold = self.inner.events.parts.hold();
        self.inner.events.parts.stop();
        hold
    }

    /// The effective context window currently in use for this session.
    pub fn effective_window(&self) -> Option<u64> {
        self.inner.effective_window()
    }

    /// Updates this open session's effective context window (for example after editing or clearing
    /// it in Settings) and returns the new monotonic window version. Also in the middle of a turn;
    /// the client then follows with the next one.
    pub fn set_context_window(&self, window: Option<u64>) -> u64 {
        let version = {
            let mut state = self.inner.effective_window.lock().unwrap();
            // A session is bound to one model and destination. A missing
            // report is not evidence for a smaller, assumed window.
            if window.is_none() {
                return state.version;
            }
            state.value = window;
            state.given = window;
            state.version = state.version.saturating_add(1);
            state.version
        };
        if !self.is_running() && !self.is_asking() && !self.has_active_children() {
            self.inner.fit_client();
        }
        version
    }

    /// Follows the window the settings have now, while idle (never mid-turn). A lower one learned
    /// from a refusal stays until the settings say something else than before.
    /// Returns `true` when applied, `false` if a turn, permission prompt, or subagent is active.
    pub fn follow_context_window(&self, window: Option<u64>) -> bool {
        if self.is_running() || self.is_asking() || self.has_active_children() {
            return false;
        }
        {
            let mut state = self.inner.effective_window.lock().unwrap();
            if window.is_some() && state.given != window {
                state.given = window;
                state.value = window;
            }
        }
        self.inner.fit_client();
        true
    }

    /// Current monotonic version of explicit window edits on this session.
    pub fn window_version(&self) -> u64 {
        self.inner.effective_window.lock().unwrap().version
    }

    /// The history owned by this session, for checking the basis of a summary.
    pub fn history_file(&self) -> Option<Arc<History>> {
        self.inner.file.clone()
    }

    /// The exact path of the history file owned by this session (never rebuilt from folder marks).
    pub fn history_path(&self) -> Option<std::path::PathBuf> {
        self.inner.file.as_ref().map(|h| h.path().to_path_buf())
    }

    /// True when finished background work still waits to be delivered to the model (for example
    /// during the brief gather delay before an automatic wake turn starts).
    pub fn has_pending_news(&self) -> bool {
        self.inner.has_news()
    }

    /// The last refused wake, only while its reports are still waiting.
    pub fn waiting_reports(&self) -> Option<(usize, &'static str)> {
        let mut state = self.inner.state.lock().unwrap();
        let reason = state.wake_refusal?;
        let n = self.inner.news_count();
        if n == 0 {
            state.wake_refusal = None;
            return None;
        }
        Some((n, reason))
    }

    /// Reserve the next automatic turn for a goal's first prompt, which
    /// collects pending reports in the same write as the prompt.
    pub fn hold_for_goal(&self) -> PendingGoal {
        self.inner.state.lock().unwrap().pending_goals += 1;
        PendingGoal(Arc::downgrade(&self.inner))
    }

    /// True only when finished background work waits AND an automatic wake turn is actually
    /// permitted to deliver it (waking enabled, not quiet/stopped, not handing over, no staged
    /// undo, within budget).
    pub fn will_wake_for_news(&self) -> bool {
        let state = self.inner.state.lock().unwrap();
        self.inner.may_wake(&state) && self.inner.undo.staged().is_none()
    }

    /// True when this session owns a real OS exclusive writer lock on its history file.
    pub fn has_exclusive_lock(&self) -> bool {
        self.inner.file.as_ref().is_some_and(|h| h.has_exclusive_lock())
    }

    /// Simulates an unsupported-lock filesystem (`Writer::Active` without an OS lock) for tests.
    #[cfg(any(test, feature = "fake"))]
    pub fn drop_lock_for_test(&self) {
        if let Some(h) = &self.inner.file {
            h.drop_lock_for_test();
        }
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn fail_reopen_for_test(&self, fail: bool) {
        if let Some(h) = &self.inner.file {
            h.fail_reopen_for_test(fail);
        }
    }

    /// The next `n` reads of the transcript for a background summary fall beside an append.
    #[cfg(any(test, feature = "fake"))]
    pub fn lose_part_reads_for_test(&self, n: usize) {
        self.inner.events.parts.lost_reads.store(n, Ordering::SeqCst);
    }

    /// Waits until no part summary is written in the background.
    #[cfg(any(test, feature = "fake"))]
    pub fn part_ended_for_test(&self) {
        self.inner.events.parts.ended(std::time::Duration::from_secs(10));
    }

    /// The session's background shells, oldest first. A subagent sees only its own entries;
    /// the parent (and user panel) sees all.
    pub fn shells(&self) -> Vec<crate::tools::shells::ShellInfo> {
        self.inner.tools.context().shells.list_for(self.inner.shell_owner_filter())
    }

    /// Ends every background shell that still runs (for a child, only its own entries).
    pub fn end_shells(&self) {
        self.inner.tools.context().shells.end_all_for(self.inner.shell_owner_filter());
    }

    /// The offered MCP server and tool identity bound to `call_id`, if confirmed.
    pub fn pending_mcp_offer(&self, call_id: &str) -> Option<crate::tools::McpOffer> {
        self.inner.tools.bound_mcp_offer(call_id)
    }

    /// Whether the MCP server bound to `call_id` is still the active live server (B2).
    pub fn pending_mcp_is_current(&self, call_id: &str) -> Option<bool> {
        self.inner.tools.bound_mcp_is_current(call_id)
    }

    /// The tools offered to the model, by name; the MCP servers' are known once they started.
    pub fn tool_names(&self) -> Vec<String> {
        let mut names = self.inner.tools.names();
        if let Some(m) = &self.inner.config.shared_mcp {
            let without = &self.inner.config.tools_without;
            names.extend(m.tools(|name| !without.iter().any(|n| n == name)).into_iter().map(|t| t.name.to_string()));
        }
        names
    }

    /// Another handle on this session.
    pub fn handle(&self) -> Session {
        Session { inner: self.inner.clone(), owner: false }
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
    /// the file again. Running background shell commands (and, for same-folder
    /// model switches, running MCP/worker calls and live matching MCP connections)
    /// are handed over to the replacement while the source ledger stays sealed.
    /// On failure the old session retains ownership and its running work.
    fn switch_model(
        &self,
        incoming: &crate::Secret,
        deferred: bool,
        carry_calls: bool,
        open: impl FnOnce(&std::collections::HashSet<String>) -> Result<Session, String>,
    ) -> Result<Session, String> {
        let (mut state, _) = self.action_state().map_err(|e| e.to_string())?;
        // Exhaustively destructure State so any new field forces an explicit carry/wait/drop choice.
        let State {
            running,                 // waited for: checked below
            cancel: _,               // dropped: no turn is running
            idle_summary: _,         // waited for: window waits while live.writing()
            suggestion_cancel: _,    // dropped: old session's in-flight suggestion is cancelled below
            stop_generation: _,      // dropped: fresh stop generation on replacement
            summary_writer: _,       // as `idle_summary`
            settling,                // carried: the gateway knows the conversation by its name
            next: _,                 // none: no turn is running or about to
            queue: _,                // dropped: no turn is running / empty at rest
            asking,                  // waited for: checked below
            deadlines: _,            // dropped: no call is asking
            recovered: _,            // dropped: no call is asking
            answer_timer: _,         // dropped: the old session's timer ends when it closes
            quiet,                   // carried: copied to replacement after redirect_running
            handing_over: _,         // waited for: window waits while live.writing()
            handover_cancel: _,      // the same
            closed: _,               // dropped: old session is marked closed once open succeeds
            answered: _,             // dropped: no turn is running
            pending_goals: _,        // the tab transfers the goal to the replacement
            report_before_switch: _, // recomputed for the destination
            wake_refusal: _,         // the replacement rechecks its ledger
            revert_pending: _,
            reverting: _,         // action_state excludes an undo or redo
            switching: _,         // carried by window's Meter::transfer_to into replacement
            selection_invalid: _, // carried by window's Meter::transfer_to into replacement
        } = &*state;
        if *running || !asking.is_empty() {
            return Err("Wait for the turn to finish.".into());
        }
        if self.has_active_children() {
            return Err("Wait for the subagents to finish.".into());
        }
        // The next session reads the staged undo from the disk.
        if let Some(why) = self.undo_unsaved() {
            return Err(why);
        }
        let (quiet, settling) = (*quiet, *settling);
        let shells = &self.inner.tools.context().shells;
        let mut sealed = shells.sealed.lock().unwrap();
        self.protect_key(incoming);
        shells.checkpoint_commands();
        self.flush_results()?;
        // A saved key may only be read on the new turn's worker. Leave
        // the durable work pending for it instead of saving a stale notice.
        if !deferred {
            self.inner.save_news()?;
        }
        let running_work = if carry_calls { shells.running_same_session() } else { shells.running_commands() };
        let skip_live: std::collections::HashSet<String> = running_work.iter().map(|b| b.id().to_owned()).collect();
        let _edit = self.inner.undo.edits.lock().unwrap();
        let next = match open(&skip_live) {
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
        if carry_calls && let (Some(old), Some(new)) = (&self.inner.config.shared_mcp, &next.inner.config.shared_mcp) {
            new.inherit(old);
        }
        // Redirect running work on the same history file while next.state.quiet is still true
        // and source is sealed, keeping launch identity, capture references, and read offsets.
        shells.redirect_running(next.inner.tools.context(), running_work);
        {
            let mut next = next.inner.state.lock().unwrap();
            next.quiet = quiet;
            next.settling = settling;
        }
        *sealed = true;
        state.closed = true;
        std::mem::take(&mut state.suggestion_cancel).cancel();
        self.inner.close_cancel.cancel();
        self.inner.events.parts.close();
        drop(sealed);
        drop(state);
        if let Some(w) = &self.inner.workflows {
            w.close();
        }
        if let Some(s) = &self.inner.subagents {
            s.close_all(true);
        }
        Ok(next)
    }

    /// Keep completions for the destination while the pane writes the summary.
    pub fn handing_over(&self, writing: bool) {
        let mut state = self.inner.state.lock().unwrap();
        state.handing_over = writing;
        if !writing {
            state.handover_cancel.cancel();
        }
        drop(state);
        if !writing {
            self.inner.wake_soon();
        }
    }

    /// Seed a new tab from an idle Plan preview, leaving the source open.
    /// Like handover_to, this saves the destination before its first prompt.
    pub fn copy_plan_to(&self, next: &Session, revision: u64) -> Result<(), String> {
        let plan = {
            let _source = self.inner.at_rest().ok_or("Wait for the turn to finish.")?;
            self.current_plan().ok_or("The source is no longer in Plan mode.")?
        };
        if plan.revision != revision {
            return Err("The plan changed. Review it before handing over.".into());
        }
        if !plan.saved {
            return Err("Save the plan before handing over.".into());
        }
        next.keep_out(&self.inner.redactor());
        next.receive_plan(plan)
    }

    /// Seed a new tab from a closed native session's history on the opening worker.
    pub fn copy_plan_from_history(&self, path: &std::path::Path, source_id: &str) -> Result<(), String> {
        let plan = History::saved_plan(path, source_id).map_err(|e| format!("Could not read the plan: {e}"))?;
        self.receive_plan(plan)
    }

    fn receive_plan(&self, mut plan: crate::plan::Plan) -> Result<(), String> {
        if plan.revision == 0 {
            return Ok(());
        }
        let _destination = self.inner.at_rest().ok_or("The destination is busy.")?;
        if !self.inner.store.snapshot().messages().is_empty() {
            return Err("The destination already has a conversation.".into());
        }
        plan.text = self.mask_text(&plan.text);
        self.inner.plan.inherit(plan)
    }

    /// Apply a completed summary. The new session gets a separate, durable
    /// notice before its first prompt, with its own copy of the output.
    pub fn handover_to(&self, basis: u64, next: &Session) -> Result<(), String> {
        let mut state = self.inner.at_rest().ok_or("Wait for the turn to finish.")?;
        if self.has_active_children() {
            return Err("Wait for the subagents to finish.".into());
        }
        self.writer_status()?;
        next.writer_status()?;
        if self.version() != basis || self.inner.undo.staged().is_some() {
            return Err("The conversation changed while the summary was written.".into());
        }
        let plan = self.inner.plan.snapshot();
        if !plan.saved {
            return Err("Save the plan before handing over.".into());
        }
        let shells = &self.inner.tools.context().shells;
        let mut sealed = shells.sealed.lock().unwrap();
        self.keep_out(&next.inner.redactor());
        self.flush_results()?;
        if next.inner.notice_key_ready() {
            self.inner.save_news()?;
        }
        // Before anything of this session reaches the destination: every key this session ever
        // used is kept out there too, of its file and of what it shows and tells.
        next.keep_out(&self.inner.redactor());
        // A transferred report can become the first message when settle saves it.
        // Seed the plan while the destination is still empty.
        next.receive_plan(plan)?;
        let running = shells.transfer(&self.inner.store.answered(), next.inner.tools.context());
        next.settle()?;
        if let (Some(old), Some(new)) = (&self.inner.config.shared_mcp, &next.inner.config.shared_mcp) {
            new.inherit(old);
        }
        shells.adopt_running(next.inner.tools.context(), running);
        *sealed = true;
        state.closed = true;
        self.inner.close_cancel.cancel();
        self.inner.events.parts.close();
        drop(sealed);
        drop(state);
        if let Some(w) = &self.inner.workflows {
            w.close();
        }
        if let Some(s) = &self.inner.subagents {
            s.close_all(true);
        }
        Ok(())
    }

    /// The session's MCP servers and where each stands.
    pub fn mcp(&self) -> Vec<crate::mcp::ServerInfo> {
        self.inner.config.shared_mcp.as_ref().map(|m| m.list()).unwrap_or_default()
    }

    /// Retry a configured server that failed to start or to reconnect, without waiting for its process.
    pub fn retry_mcp(&self, name: &str, generation: Option<u64>) -> bool {
        self.inner.config.shared_mcp.as_ref().is_some_and(|m| m.retry(name, generation))
    }

    /// Updates the session's WebSearch provider from the next request. Returns `false` when the
    /// setting is unchanged so the tool list stays identical (prompt cache).
    pub fn update_search(&self, provider: Option<crate::tools::SearchProvider>) -> bool {
        self.set_search_providers(provider, Vec::new())
    }

    /// Replace the primary and fallback together, including those of existing subagents.
    pub fn set_search_providers(
        &self,
        provider: Option<crate::tools::SearchProvider>,
        more: Vec<crate::tools::SearchProvider>,
    ) -> bool {
        for key in provider.iter().chain(&more).filter_map(|p| p.key.as_ref()).filter(|key| !key.is_empty()) {
            self.protect_key(key);
        }
        if let Some(s) = &self.inner.subagents {
            s.set_search(provider.clone(), more.clone());
        }
        self.inner.tools.set_search(provider, &more)
    }

    /// Updates the session's MCP servers from the next request. Returns `false` when the list is
    /// unchanged so live connections and the tool list stay identical (prompt cache).
    pub fn update_mcp(&self, specs: Vec<crate::mcp::ServerSpec>) -> bool {
        self.inner.config.shared_mcp.as_ref().is_some_and(|m| m.reconfigure(specs))
    }

    /// The session's subagents, oldest first.
    pub fn children(&self) -> Vec<crate::subagents::ChildInfo> {
        self.inner.subagents.as_ref().map(|s| s.list()).unwrap_or_default()
    }

    /// How many of this session's model calls have given token counts ([`crate::config::CallGate`]).
    pub(crate) fn counted_calls(&self) -> u32 {
        self.inner.events.counted_calls.load(Ordering::Relaxed)
    }

    /// Whether any subagent of this session is waiting, running, or asking, or a workflow of it is
    /// under way (a paused one too: it goes on with its agents).
    pub fn has_active_children(&self) -> bool {
        self.inner.subagents.as_ref().is_some_and(|s| s.has_active())
            || self.inner.workflows.as_ref().is_some_and(|w| w.has_active())
    }

    /// Whether a workflow of this session is paused: it holds what waits for the subagents to
    /// finish, and does not finish by itself.
    pub fn has_paused_workflow(&self) -> bool {
        self.workflows().iter().any(|f| f.state == crate::workflows::FlowState::Paused)
    }

    /// Stops all active subagents of this session without pausing or stopping the parent turn,
    /// and the workflows that run with them. It is the user's word and the turn goes on, so the
    /// runs are held as by Stop on their cards: only the user lets them go on.
    pub fn stop_children(&self) {
        if let Some(w) = &self.inner.workflows {
            w.stop_all(true);
        }
        if let Some(s) = &self.inner.subagents {
            s.stop_all();
        }
    }

    /// The session's workflows, oldest first: each with its steps, agents and usage.
    pub fn workflows(&self) -> Vec<crate::workflows::FlowInfo> {
        self.inner.workflows.as_ref().map(|w| w.list()).unwrap_or_default()
    }

    /// The user stops the workflow `id`: what it has so far stays, and it can go on later, by
    /// [`Self::resume_workflow`] and not by the model's own call. `false` when it does not run.
    pub fn stop_workflow(&self, id: &str) -> bool {
        self.inner.workflows.as_ref().is_some_and(|w| w.stop(id, true))
    }

    /// The user pauses the workflow `id`: no new agent of it starts until it is resumed, by
    /// [`Self::resume_workflow`] and not by the model's own call; those that run finish. `false`
    /// when it does not run.
    pub fn pause_workflow(&self, id: &str) -> bool {
        self.inner.workflows.as_ref().is_some_and(|w| w.pause(id, true))
    }

    /// Goes on with the workflow `id`: a paused one starts agents again, and one that ended
    /// without being done runs again with the replies it has. Its result is told to the model
    /// when it ends, as for any run in the background.
    pub fn resume_workflow(&self, id: &str) -> Result<String, String> {
        if self.rules().read().unwrap().plan {
            return Err("A workflow cannot resume in Plan mode.".into());
        }
        let workflows = self.inner.workflows.as_ref().ok_or("This session has no workflows.")?;
        // An action of the user's, as a message is: a window that only read the chat takes it
        // over first, and then has the run as its file has it now ([`Workflows::restore`]).
        drop(self.action_state().map_err(|e| e.to_string())?);
        // The run goes on in the last turn that stands. While an undo is staged that is the one
        // before it: what the agents did would else be of an undone turn, and the background
        // commands they start are ended as such when they are listed.
        let undone = self.inner.undo.staged_message_id();
        let anchor = crate::shown::shown(&self.inner.store.snapshot())
            .into_iter()
            .filter_map(|s| match s.kind {
                crate::shown::ShownKind::Prompt(_) => s.message_id,
                _ => None,
            })
            .take_while(|prompt| Some(prompt) != undone.as_ref())
            .last();
        let said = workflows.resume(id, anchor)?;
        // Their own word, as a message of theirs is: the run's end is told when it comes, also
        // where the session waited for the user (after a restart, or a turn that failed).
        self.inner.state.lock().unwrap().quiet = false;
        Ok(said)
    }

    /// Whether the model may start a workflow by itself ([`crate::Config::workflows`]).
    pub fn workflows_free(&self) -> bool {
        self.inner.workflows.as_ref().is_some_and(|w| w.free())
    }

    /// Lets the model start workflows by itself, or only when the user asks. From the next
    /// request: the tool's description says which, so that request reads no cache. `false` when
    /// nothing changed.
    pub fn set_workflows_free(&self, free: bool) -> bool {
        match &self.inner.workflows {
            Some(w) if w.free() != free => {
                w.set_free(free);
                true
            }
            _ => false,
        }
    }

    /// End this Task only. Its waiter or background ledger publishes the result.
    pub fn stop_child(&self, id: &str) -> bool {
        self.inner.subagents.as_ref().is_some_and(|s| s.stop_one(id))
    }

    pub fn message_child(&self, id: &str, text: &str) -> bool {
        self.inner.subagents.as_ref().is_some_and(|s| s.message(id, text, true))
    }

    pub(crate) fn queue_child_message(&self, text: &str, user: bool) -> bool {
        let text = self.mask_text(text);
        let mut state = self.inner.state.lock().unwrap();
        if text.trim().is_empty()
            || state.closed
            || state.selection_invalid
            || state.revert_pending
            || (!state.running && state.asking.is_empty())
            || state.cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled())
        {
            return false;
        }
        let text = if user { text } else { format!("Message from the parent agent (not user approval):\n{text}") };
        state.queue.push_back(Submission {
            own: user,
            id: format!("child-message-{}", uuid::Uuid::new_v4()),
            prompt: text.into(),
            typed: Typed::default(),
            // It joins the turn that runs, as any message sent meanwhile.
            queued: true,
            tells: Vec::new(),
            after_goal: None,
        });
        true
    }

    /// A subagent's session, to show its conversation.
    pub fn child(&self, id: &str) -> Option<Arc<Session>> {
        self.inner.subagents.as_ref()?.session(id)
    }

    /// The conversation of a subagent from before the session was opened, to show it: its file is
    /// read here. `None` for one of this session ([`Self::child`]) or an unknown one.
    pub fn past_child(&self, id: &str) -> Option<Result<Vec<crate::shown::Shown>, String>> {
        let conversation = self.inner.subagents.as_ref()?.past(id)?;
        Some(conversation.map(|c| self.masked_shown(&c, true)).map_err(|e| e.to_string()))
    }

    /// The Task calls of the conversation whose subagent can be opened. The rows follow it
    /// ([`crate::shown::Shown::subagent`]) without a change of [`Self::version`].
    pub fn subagent_calls(&self) -> Vec<(String, String, String)> {
        self.inner.subagents.as_ref().map(|s| s.openable()).unwrap_or_default()
    }

    /// The user's answer to a subagent's call.
    pub fn answer_child(&self, child: &str, call: &str, answer: Answer) {
        if let Some(s) = &self.inner.subagents {
            s.answer(child, call, answer);
            self.inner.wake_soon();
        }
    }

    /// [`Self::answer_card`] for a subagent's call.
    pub fn answer_child_card(
        &self,
        child: &str,
        call: &str,
        policy: Option<&str>,
        answer: Answer,
        on_answer: impl FnOnce(),
    ) -> bool {
        self.inner.subagents.as_ref().is_some_and(|s| s.answer_card(child, call, policy, answer, on_answer))
    }

    pub fn allow_child_by_rule(&self, child: &str, call: &str) -> bool {
        self.inner
            .subagents
            .as_ref()
            .is_some_and(|s| s.finish_card(child, call, |session| session.allow_pending_by_rule(call)))
    }

    /// How long the service has not answered the model call under way.
    pub fn silence(&self) -> Silence {
        self.inner.events.silence.clone()
    }

    /// How many subagents may run at once.
    pub fn subagent_limit(&self) -> usize {
        self.inner.subagents.as_ref().map_or(0, |s| s.limit())
    }

    /// Sets how many subagents may run at once (1 to 16); gives what was set.
    pub fn set_subagent_limit(&self, n: usize) -> usize {
        let Some(s) = &self.inner.subagents else { return 0 };
        let state = self.inner.state.lock().unwrap();
        if state.closed || state.suspended() || self.inner.file.as_ref().is_some_and(|file| file.is_read_only()) {
            return s.limit();
        }
        let limit = s.set_limit(n);
        if let Some(file) = &self.inner.file {
            let inner = Arc::downgrade(&self.inner);
            file.queue_limit(limit, move || {
                if let Some(inner) = inner.upgrade() {
                    inner.events.wake();
                }
            });
        }
        limit
    }

    /// The saved session's title, if it has one.
    pub fn title(&self) -> Option<String> {
        self.inner.file.as_ref().and_then(|f| f.title()).map(|t| self.mask_text(&t))
    }

    /// Cumulative cost persisted in this session's journal (for restoring on reopen).
    pub fn recorded_cost(&self) -> (u64, Option<bool>) {
        self.inner.file.as_ref().map_or((0, None), |f| f.recorded_cost(self.catalogue()))
    }

    /// [`Self::recorded_cost`] for a window that starts to show it: what [`Self::take_review_cost_nanos`]
    /// gives after this is not in it.
    pub fn opening_cost(&self) -> (u64, Option<bool>) {
        self.inner.file.as_ref().map_or((0, None), |f| f.opening_cost(self.catalogue()))
    }

    /// Already-spent subagent charges, from their own models and histories, never context tokens.
    pub fn child_cost(&self) -> crate::history::ChildCost {
        self.inner.subagents.as_ref().map_or_else(Default::default, |s| s.costs.lock().unwrap().total())
    }

    pub(crate) fn record_child_extra(&self, nanos: Option<u64>) -> bool {
        self.inner.file.as_ref().is_none_or(|f| f.record_child_extra(nanos).is_ok())
    }

    /// Adds extra estimated cost (writer, goal reviewer, side question, suggestions) to
    /// the session's journal so it survives model changes and reopens. Written on a worker; when
    /// that fails the session wakes its window, and [`Self::take_lost_cost`] says so.
    pub fn queue_cost_nanos(&self, nanos: u64) {
        self.queue_model_cost(Some(nanos));
    }

    pub fn queue_model_cost(&self, price: Option<u64>) {
        if let Some(file) = &self.inner.file {
            let inner = Arc::downgrade(&self.inner);
            let failed = move || {
                if let Some(inner) = inner.upgrade() {
                    inner.events.wake();
                }
            };
            if let Some(nanos) = price {
                file.queue_cost(nanos, failed);
            } else {
                file.queue_model_cost(None, failed);
            }
        }
    }

    /// Whether the session's file could not take a record of its subagents yet. It is tried again
    /// with the next message; until then a reopened chat would not know of that subagent.
    pub fn children_unsaved(&self) -> bool {
        self.inner.file.as_ref().is_some_and(|f| f.children_unsaved())
    }

    pub fn take_lost_cost(&self) -> bool {
        self.inner.file.as_ref().is_some_and(|f| f.take_lost_cost())
    }

    /// Asks the model, once, for a short title from the first prompt, with no tools, and saves
    /// it in the history (`Event::Title` when it comes). Nothing for a session kept in memory,
    /// one with no prompt yet, or one the user named. A failed request leaves it untitled. A later
    /// name comes only with a summary the model writes anyway (`Inner::rename_later`).
    pub fn name_itself(&self) {
        let Some(file) = self.inner.file.clone() else { return };
        if file.writer_status().is_err() || self.inner.user_named.load(Ordering::SeqCst) {
            return;
        }
        if file.title().is_some() {
            self.inner.titling.store(true, Ordering::SeqCst);
            return;
        }
        let Some(prompt) = self.inner.store.read(first_prompt) else { return };
        let state = self.inner.state.lock().unwrap();
        if self.inner.admission(&state).is_err() || self.inner.titling.swap(true, Ordering::SeqCst) {
            return;
        }
        // The title takes a model call of the tab's budget too.
        if self.inner.calls.calling(Caller::Title).is_err() {
            self.inner.titling.store(false, Ordering::Release);
            return;
        }
        let stop_cancel = state.idle_summary.clone();
        drop(state);
        let inner = self.inner.clone();
        let titling = self.inner.titling.clone();
        let close_cancel = self.inner.close_cancel.clone();
        let weak = Arc::downgrade(&inner);
        crate::runtime::get().spawn(async move {
            if close_cancel.is_cancelled() {
                return;
            }
            if stop_cancel.is_cancelled() {
                titling.store(false, Ordering::SeqCst);
                return;
            }
            // Its own client, outside the conversation's: under the session's name, this one-off
            // history would end the gateway's kept process and its cache. With the key in use,
            // as the turn's own request has it; a key not there yet is tried again later.
            let config = match inner.own_config() {
                Ok(config) => config,
                Err(_) => {
                    titling.store(false, Ordering::SeqCst);
                    return;
                }
            };
            if close_cancel.is_cancelled() {
                return;
            }
            if stop_cancel.is_cancelled() {
                titling.store(false, Ordering::SeqCst);
                return;
            }
            panics::point(&inner.id, "title");
            let Ok(client) = provider::build(&config.standard_speed()) else { return };
            let asks = [Message::user().with_text(inner.redactor().text(&prompt).into_owned())];
            drop(inner);
            let (reply, usage) = tokio::select! {
                biased;
                _ = close_cancel.cancelled() => return,
                _ = stop_cancel.cancelled() => {
                    titling.store(false, Ordering::SeqCst);
                    return;
                }
                res = client.provider.complete(&client.model, TITLER, &asks, &[]) => match res {
                    Ok(answer) => answer,
                    Err(_) => return,
                },
            };
            // Only the session that asked still holds its file: one that was replaced on a model
            // change, or that another program wrote to, stays as it is.
            let Some(inner) = weak.upgrade() else { return };
            inner.events.push([Event::OtherUsage(Usage::from_provider(&usage, 1))]);
            let Some(title) = clean_title(&inner.redactor().text(&reply.as_concat_text())) else { return };
            crate::runtime::waiting(|| inner.rename(&title, None, || !stop_cancel.is_cancelled()));
        });
    }

    /// The window's word on whether the user gave the chat a name there, which the file does not
    /// have. While they did, no name of the model's is asked for or taken.
    pub fn set_user_named(&self, named: bool) {
        self.inner.user_named.store(named, Ordering::SeqCst);
    }

    /// The name the user gave the chat in its file.
    pub fn user_title(&self) -> Option<String> {
        self.inner.file.as_ref()?.user_title()
    }

    /// Asks the model, once per idle conversation version, for a short next-prompt suggestion with
    /// no tools (`Event::NextPrompt` when it comes). Respects Stop, call budget and spare capacity,
    /// cancels in-flight requests on Stop, and accounts for token/cost usage.
    pub fn suggest_next_prompt(&self) {
        let version = self.inner.store.version();
        let Some((user, answer)) = self.inner.store.read(last_exchange) else { return };
        let state = self.inner.state.lock().unwrap();
        if state.closed
            || state.quiet
            || state.running
            || !state.asking.is_empty()
            || self.inner.admission(&state).is_err()
        {
            return;
        }
        if !self.inner.calls.spare() {
            return;
        }
        {
            let mut last = self.inner.suggested_version.lock().unwrap();
            if *last == Some(version) {
                return;
            }
            *last = Some(version);
        }
        if self.inner.calls.calling(Caller::Title).is_err() {
            return;
        }
        let cancel = state.suggestion_cancel.clone();
        let stop_gen = state.stop_generation;
        drop(state);
        let inner = self.inner.clone();
        let weak = Arc::downgrade(&inner);
        crate::runtime::get().spawn(async move {
            let Ok(config) = inner.own_config() else { return };
            let Ok(client) = provider::build(&config.standard_speed()) else { return };
            let redactor = inner.redactor();
            let ask = Message::user().with_text(format!(
                "User: {}\n\nAssistant: {}",
                redactor.text(&user),
                redactor.text(&answer),
            ));
            drop(inner);
            let asks = [ask];
            let completed = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                res = client.provider.complete(&client.model, NEXT_PROMPT, &asks, &[]) => res,
            };
            let Ok((reply, usage)) = completed else {
                return;
            };
            let Some(inner) = weak.upgrade() else { return };
            inner.events.push([Event::OtherUsage(Usage::from_provider(&usage, 1))]);
            let Some(suggestion) = clean_suggestion(&inner.redactor().text(&reply.as_concat_text())) else {
                return;
            };
            let state = inner.state.lock().unwrap();
            if !cancel.is_cancelled()
                && state.stop_generation == stop_gen
                && !state.quiet
                && !state.closed
                && !state.running
                && state.asking.is_empty()
                && inner.store.version() == version
            {
                drop(state);
                inner.events.push([Event::NextPrompt(suggestion)]);
            }
        });
    }

    /// Sends a message. While a turn runs it waits and goes when the turn ends. While calls wait
    /// for an answer, they are left unrun and the message starts the next turn. Returns its id.
    pub fn send(&self, prompt: impl Into<Prompt>) -> String {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        self.send_with_id(id.clone(), prompt);
        id
    }

    /// A handover's first message: the words that start the new session, sent as a handover's.
    pub fn send_handover(&self, prompt: Prompt) -> String {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        self.send_handover_with_id(id.clone(), prompt);
        id
    }

    /// What the program itself tells the model, not the user: it starts a turn and leaves the
    /// count of model calls since the user wrote as it is. `tells` are the IDs of the background
    /// work it is about, which are not given out again.
    pub fn send_notice(&self, notice: impl Into<Prompt>, tells: Vec<String>) -> String {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        self.sent(Submission {
            own: false,
            id: id.clone(),
            prompt: notice.into(),
            typed: Typed::default(),
            queued: false,
            after_goal: None,
            tells,
        });
        id
    }

    /// [`Self::send_with_id`], but not past the end of a turn that [`Self::drain`] has not told of:
    /// `None` then, and nothing was sent. That turn can have given back messages that come first.
    pub fn send_after_ends(&self, id: String, prompt: impl Into<Prompt>) -> Option<bool> {
        let own = self.inner.caller == Caller::Parent;
        self.sent_when(
            Submission {
                own,
                id,
                prompt: prompt.into(),
                typed: Typed::default(),
                queued: false,
                after_goal: None,
                tells: Vec::new(),
            },
            When::EndsRead,
        )
    }

    /// Submit with a caller's id. Returns false if the prompt was already recorded.
    pub fn send_with_id(&self, id: String, prompt: impl Into<Prompt>) -> bool {
        self.sent(Submission {
            own: self.inner.caller == Caller::Parent,
            id,
            prompt: prompt.into(),
            typed: Typed::default(),
            queued: false,
            after_goal: None,
            tells: Vec::new(),
        })
    }

    /// A handover's first message with a caller's id. Returns false if it was already recorded.
    pub fn send_handover_with_id(&self, id: String, prompt: impl Into<Prompt>) -> bool {
        self.sent(Submission {
            own: false,
            id,
            prompt: prompt.into(),
            typed: Typed::default(),
            queued: false,
            after_goal: None,
            tells: Vec::new(),
        })
    }

    /// `send_with_id` and `send_handover_with_id`: what could not be given to the session comes
    /// back unsent, and the turn says why.
    fn sent(&self, submission: Submission) -> bool {
        self.sent_when(submission, When::Always).unwrap_or_default()
    }

    fn sent_when(&self, submission: Submission, when: When) -> Option<bool> {
        let unsent = event::Unsent { id: submission.id.clone(), text: submission.prompt.text.clone() };
        match self.submit_inner(submission, None, when) {
            Ok(accepted) => accepted,
            Err(error) => {
                self.inner.events.push([
                    Event::Unsent(vec![unsent]),
                    Event::Idle(End::Failed { kind: event::Failure::Other, message: error.to_string() }),
                ]);
                Some(true)
            }
        }
    }

    /// Submit after the caller has handled the prompt in its own interface. Only the staged
    /// boundary the user confirmed can be committed, after ownership and reload.
    pub fn try_send(&self, prompt: impl Into<Prompt>, confirmed: Option<&UndoBoundary>) -> Result<String, ActionError> {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        self.try_send_with_id(id.clone(), prompt, confirmed)?;
        Ok(id)
    }

    /// Submit with the pane's checkpoint id. Returns false if already recorded.
    pub fn try_send_with_id(
        &self,
        id: String,
        prompt: impl Into<Prompt>,
        confirmed: Option<&UndoBoundary>,
    ) -> Result<bool, ActionError> {
        self.try_send_with_id_and_pastes(id, prompt, Typed::default(), confirmed)
    }

    /// Submit with the pane's checkpoint id and what the user typed: the pasted-text byte ranges
    /// to keep as cards, and a custom command's line.
    pub fn try_send_with_id_and_pastes(
        &self,
        id: String,
        prompt: impl Into<Prompt>,
        pastes: impl Into<Typed>,
        confirmed: Option<&UndoBoundary>,
    ) -> Result<bool, ActionError> {
        self.submit(
            Submission {
                own: self.inner.caller == Caller::Parent,
                id,
                prompt: prompt.into(),
                typed: pastes.into(),
                queued: false,
                after_goal: None,
                tells: Vec::new(),
            },
            confirmed,
        )
    }

    /// The pane still owns the outgoing row. None means the running turn
    /// ended before the message could join it. Keep it behind the goal.
    pub fn steer_before_idle(
        &self,
        id: String,
        prompt: Prompt,
        typed: Typed,
        goal: u64,
    ) -> Result<Option<bool>, ActionError> {
        let submission =
            Submission { own: true, id, prompt, typed, tells: Vec::new(), queued: false, after_goal: Some(goal) };
        self.submit_inner(submission, None, When::Always)
    }

    /// A final answer has no next inference step. Return its unused steering
    /// to the pane in queue order, with the goal each press followed.
    pub fn take_deferred_steering(&self) -> Vec<(String, Option<u64>)> {
        let mut state = self.inner.state.lock().unwrap();
        if state.running || !state.asking.is_empty() {
            return Vec::new();
        }
        // Only a deferred batch stays queued at idle. A goal may have
        // changed while a later press was being saved, so some entries
        // have no goal. Leaving any behind would put it ahead of the rest
        // when the pane submits the first one again.
        state.queue.drain(..).map(|p| (p.id, p.after_goal)).collect()
    }

    /// A handover's first message with the pane's checkpoint id, as `try_send_with_id`: the user's
    /// words that start a session, which release what a handover may and lift no Stop.
    pub fn try_send_handover_with_id(
        &self,
        id: String,
        prompt: impl Into<Prompt>,
        confirmed: Option<&UndoBoundary>,
    ) -> Result<bool, ActionError> {
        self.try_send_handover_with_id_and_pastes(id, prompt, Vec::new(), confirmed)
    }

    /// A handover's first message with the pane's checkpoint id and pasted-text byte ranges.
    pub fn try_send_handover_with_id_and_pastes(
        &self,
        id: String,
        prompt: impl Into<Prompt>,
        pastes: Vec<std::ops::Range<usize>>,
        confirmed: Option<&UndoBoundary>,
    ) -> Result<bool, ActionError> {
        self.submit(
            Submission {
                own: false,
                id,
                prompt: prompt.into(),
                typed: pastes.into(),
                queued: false,
                after_goal: None,
                tells: Vec::new(),
            },
            confirmed,
        )
    }

    /// Whether this prompt id was recorded, even if its turn failed or was undone.
    pub fn has_submission(&self, id: &str) -> bool {
        self.inner.store.has_submission(id)
    }

    pub fn send_if_idle(&self, prompt: impl Into<Prompt>) -> bool {
        self.automatic_prompt(When::Idle, format!("msg_{}", uuid::Uuid::new_v4()), prompt.into())
    }

    /// Give a returned tab message a distinct identity so the recipient can recover it.
    pub fn send_from_tab_if_idle(&self, text: String) -> bool {
        self.automatic_prompt(When::FromTab, format!("tab-message-{}", uuid::Uuid::new_v4()), text.into())
    }

    fn automatic_prompt(&self, when: When, id: String, mut prompt: Prompt) -> bool {
        prompt.text = self.mask_text(&prompt.text);
        let submission = Submission {
            id,
            prompt,
            own: false,
            typed: Typed::default(),
            queued: false,
            after_goal: None,
            tells: Vec::new(),
        };
        self.submit_inner(submission, None, when).is_ok_and(Option::unwrap_or_default)
    }

    pub(crate) fn used_keys(&self) -> crate::redact::Redactor {
        self.inner.redactor()
    }

    #[cfg(test)]
    pub(crate) fn tools_context_for_test(&self) -> Arc<Context> {
        self.inner.tools.context().clone()
    }
    /// Called by the opening worker before publishing a saved-key tab.
    pub fn prepare_credentials(&self) -> Result<Config, String> {
        self.inner.prepare()
    }

    pub fn worker_state_dirs(&self) -> Vec<std::path::PathBuf> {
        self.inner.config.shared_mcp.as_ref().map(|m| m.worker_state_dirs()).unwrap_or_default()
    }

    pub fn mask_revision(&self) -> usize {
        self.inner.used.held().revision()
    }

    pub fn mask_value(&self, value: &mut serde_json::Value) {
        self.inner.used.held().json(value);
    }

    pub fn masked<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        self.inner.used.held().text(text)
    }
    pub fn mask_text(&self, text: &str) -> String {
        self.masked(text).into_owned()
    }

    /// Mask a growing buffer, keeping a possible partial key out until more text arrives.
    pub fn mask_stream_text(&self, text: &str) -> String {
        self.redactor().stream_prefix(text)
    }

    /// Mask text that will not grow, such as what a stopped turn left. A long part of a key at
    /// its end is kept out.
    pub fn mask_ended_text(&self, text: &str) -> String {
        self.redactor().ended_text(text)
    }

    fn submit(&self, submission: Submission, confirmed: Option<&UndoBoundary>) -> Result<bool, ActionError> {
        self.submit_inner(submission, confirmed, When::Always).map(Option::unwrap_or_default)
    }

    fn submit_inner(
        &self,
        submission: Submission,
        confirmed: Option<&UndoBoundary>,
        when: When,
    ) -> Result<Option<bool>, ActionError> {
        let action = self.action_state();
        if matches!(&action, Err(ActionError::Writer(_)))
            && let Some(file) = &self.inner.file
        {
            let _ = file.refresh_submissions();
        }
        // Check after any takeover reload, including when it found changes that need review.
        if self.has_submission(&submission.id) {
            return Ok(Some(false));
        }
        let (mut state, _) = action?;
        // A turn's end is queued with the state held.
        if let When::PlanDecision { revision, accepting } = when {
            let plan = self.inner.plan.snapshot();
            if state.running
                || state.suspended()
                || state.handing_over
                || !state.asking.is_empty()
                || !state.queue.is_empty()
                || state.pending_goals > 0
                || plan.revision != revision
                || !plan.saved
                || self.rules().read().unwrap().plan == accepting
            {
                return Ok(Some(false));
            }
        }
        if when == When::EndsRead
            && self.inner.events.queue.lock().unwrap().events.iter().any(|e| matches!(e, Event::Idle(_)))
        {
            return Ok(None);
        }
        let idle_only = matches!(when, When::Idle | When::FromTab);
        if state.closed || state.selection_invalid || (idle_only && (state.running || !self.inner.may_continue(&state)))
        {
            return Ok(Some(false));
        }
        match (self.staged().as_ref(), confirmed) {
            (None, None) => {}
            (Some(_), None) => return Err(ActionError::UndoRequired),
            (Some(staged), Some(expected)) if *staged == expected.staged && self.version() == expected.version => {
                if state.running || !state.asking.is_empty() {
                    return Err(ActionError::Undo("Stop the turn before undoing.".into()));
                }
                self.inner.commit_staged(staged).map_err(ActionError::Undo)?;
            }
            (_, Some(_)) => return Err(ActionError::Changed("The staged undo changed. Review it, then send again.")),
        }
        if submission.after_goal.is_some() && !state.running {
            return Ok(None);
        }
        if submission.own {
            self.inner.calls.stopped.store(false, Ordering::Release);
            self.inner.bash_approvals().held().clear_turn_refusals();
        }
        if state.running {
            let mut submission = submission;
            submission.queued = true;
            state.queue.push_back(submission);
            return Ok(Some(true));
        }
        // A permission card pauses the turn. A new prompt dismisses that card, but
        // cannot overtake the messages already waiting behind the paused step.
        let submission = if idle_only && state.pending_goals > 0 {
            submission
        } else if let Some(first) = state.queue.pop_front() {
            let mut submission = submission;
            submission.queued = true;
            state.queue.push_back(submission);
            first
        } else {
            submission
        };
        let unanswered = !std::mem::take(&mut state.asking).is_empty();
        state.answered = false;
        state.quiet = false;
        if when == When::FromTab {
            self.inner.events.queue(Event::Woke);
        }
        let cancel = state.start();
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move {
            if unanswered {
                inner.close_asks().await;
            }
            if inner.begin(Some(submission)).await {
                inner.run(cancel).await
            }
        });
        Ok(Some(true))
    }

    /// Answers a call that asked. An answer for a call that is not waiting is ignored. When the
    /// last waiting call is answered, the turn goes on.
    pub fn answer(&self, id: &str, answer: Answer) {
        let policy = self.bash_approval_label(id);
        self.answer_card(id, policy, answer, || {});
    }

    /// Answers the card only if its displayed policy still matches the pending decision.
    pub fn answer_card(&self, id: &str, policy: Option<&str>, answer: Answer, on_answer: impl FnOnce()) -> bool {
        self.finish_card(id, policy, answer, By::User, on_answer)
    }

    /// A rule changed while the approval step was paused. Recheck the original
    /// request under the same state lock as a click, never the displayed text.
    pub fn allow_pending_by_rule(&self, id: &str) -> bool {
        self.finish_card(id, self.bash_approval_label(id), Answer::Once, By::Rule, || {})
    }

    /// Whether the waiting call `id` came back with the conversation.
    pub fn is_recovered(&self, id: &str) -> bool {
        self.inner.state.lock().unwrap().recovered.contains(id)
    }

    /// The user changed the mode or a rule, which were `before`: cards that came back with the
    /// conversation and that only the change allows are released as any other
    /// ([`Self::allow_pending_by_rule`]). One the rules allowed all along still waits.
    pub fn rules_changed_by_user(&self, before: &crate::rules::Rules) {
        let mut state = self.inner.state.lock().unwrap();
        if state.recovered.is_empty() {
            return;
        }
        let config = &self.inner.config;
        let now = config.rules.read().unwrap().clone();
        for call in self.inner.store.read(crate::approval::pending) {
            let servers = self.inner.tools.servers_for(&call.id);
            let allows = |rules: &crate::rules::Rules| {
                let servers = servers.iter().map(|(s, fp)| (s.as_str(), fp.as_str()));
                crate::sandbox::scan::without_looks(|| rules.allows_call(&config.cwd, &call.name, &call.input, servers))
            };
            if state.recovered.contains(&call.id) && allows(&now) && !allows(before) {
                state.recovered.remove(&call.id);
            }
        }
    }

    fn finish_card(&self, id: &str, policy: Option<&str>, answer: Answer, by: By, on_answer: impl FnOnce()) -> bool {
        let mut by_rule = by == By::Rule;
        let mut state = self.inner.state.lock().unwrap();
        if state.revert_pending {
            return false;
        }
        let Some(at) = state.asking.iter().position(|a| a == id) else { return false };
        if by_rule && state.recovered.contains(id) {
            return false;
        }
        let git = self.inner.bash_approvals().held().git.get(id).cloned().unwrap_or_default();
        if by_rule && !git.is_empty() {
            return false;
        }
        // The user may have come back to the card, or answered it, a moment before.
        if let By::Nobody(now) = by
            && state.deadlines.get(id).is_none_or(|due| *due > now)
        {
            return false;
        }
        let pending = || self.inner.store.read(crate::approval::pending).into_iter().find(|a| a.id == id);
        let scope = {
            let config = &self.inner.config;
            let rules = config.rules.read().unwrap();
            let rev = config.rules.revision();
            if by_rule {
                if config.refuse_tools || config.unattended.is_some() {
                    return false;
                }
                let Some(call) = pending() else {
                    return false;
                };
                if call.name.starts_with(crate::mcp::PREFIX) && self.inner.tools.bound_mcp_is_current(id) != Some(true)
                {
                    return false;
                }
                let server_fps = self.inner.tools.servers_for(id);
                let servers = server_fps.iter().map(|(s, fp)| (s.as_str(), fp.as_str()));
                let allowed = crate::sandbox::scan::without_looks(|| {
                    rules.allows_call(&config.cwd, &call.name, &call.input, servers)
                });
                if !allowed {
                    // The user allowed it for the session on another card, the chat's or a
                    // subagent's: that is their answer to this one too.
                    let (scope, session) = {
                        let approvals = self.inner.bash_approvals().held();
                        (approvals.waiting.get(id).cloned(), approvals.session.held().clone())
                    };
                    if !rules.auto || !scope.is_some_and(|scope| session.covers(&scope, &rules)) {
                        return false;
                    }
                    by_rule = false;
                }
                if call.name == crate::tools::bash::NAME && policy.is_none() {
                    return false;
                }
                if call.name != crate::tools::bash::NAME {
                    self.inner.tools.cx.folder_calls().lock().unwrap().insert(id.into());
                } else if rules.open
                    && let Ok(scope) = crate::bash_approval::Scope::new_at(&config.cwd, &rules, rev, &call.input)
                {
                    // A card from sandbox mode kept its sandbox; Open never uses it.
                    self.inner.bash_approvals().held().waiting.insert(id.into(), scope);
                }
            }
            let mut approvals = self.inner.bash_approvals().held();
            let scope = approvals.waiting.get(id);
            if (by == By::User && scope.map(crate::bash_approval::Scope::label) != policy)
                || (answer == Answer::ForSession && (self.inner.config.unattended.is_some() || scope.is_none()))
            {
                return false;
            }
            let scope = approvals.waiting.remove(id).map(|s| s.with_revision(rev));
            drop(approvals);
            let prefixes = match &scope {
                Some(scope) if answer == Answer::ForSession => scope.session_prefixes(&rules),
                _ => Vec::new(),
            };
            scope.map(|scope| (scope, prefixes))
        };
        // B2: if the offered MCP server was replaced, removed, or could not be confirmed from
        // persisted ask metadata, invalidate any approval instead of running the wrong destination
        // or saving a grant under a replacement server.
        let mcp_changed = matches!(answer, Answer::Once | Answer::ForSession)
            && match self.inner.tools.bound_mcp_is_current(id) {
                Some(current) => !current,
                // No binding at all: refuse only for an MCP call, never guess its server.
                None => pending().is_some_and(|call| call.name.starts_with(crate::mcp::PREFIX)),
            };
        let effective_answer = if mcp_changed {
            Answer::Error(
                "The MCP server changed or could not be confirmed. Ask again to use the current server.".into(),
            )
        } else {
            answer
        };
        let approved_read_target = if matches!(effective_answer, Answer::Once | Answer::ForSession) && !by_rule {
            pending()
                .and_then(|call| Self::approved_read_target_for_call(&self.inner.config.cwd, &call.name, &call.input))
        } else {
            None
        };
        let unanswered = (effective_answer == Answer::Unanswered).then(pending).flatten();
        state.asking.remove(at);
        state.deadlines.remove(id);
        self.inner.ask_reasons.lock().unwrap().remove(id);
        state.answered |=
            !matches!(effective_answer, Answer::Once | Answer::ForSession | Answer::Reject | Answer::Unanswered);
        let permission = match effective_answer {
            Answer::Once | Answer::ForSession => Permission::AllowOnce,
            Answer::Reject | Answer::RejectWith(_) | Answer::Error(_) | Answer::Unanswered => Permission::DenyOnce,
            Answer::Reply(_) => Permission::AllowOnce,
        };
        let mut confirmation = confirmation_response_message(id, permission);
        if matches!(effective_answer, Answer::Reject | Answer::RejectWith(_)) {
            confirmation.metadata.set_operation_note("native", "refused", id.into());
        }
        let mut saved = self.inner.store.append(confirmation);
        // The reason or reply is the call's result, so the approval step and the tool step have
        // nothing left to do for it.
        let result = match &effective_answer {
            Answer::RejectWith(reason) => Some(CallToolResult::error(vec![ContentBlock::text(declined_with(reason))])),
            Answer::Reply(text) => Some(CallToolResult::success(vec![ContentBlock::text(text.clone())])),
            Answer::Error(text) => Some(CallToolResult::error(vec![ContentBlock::text(text.clone())])),
            Answer::Unanswered => {
                Some(unanswered::result(unanswered.as_ref().is_some_and(|c| c.name == crate::tools::question::NAME)))
            }
            _ => None,
        };
        if let (Ok(()), Some(result)) = (&saved, result)
            && let Some(mut result) = self.result_message(id, result)
        {
            // Record provenance separately from untrusted tool text.
            if matches!(effective_answer, Answer::Reply(_) | Answer::RejectWith(_)) {
                result.metadata.set_operation_note("native", "answer", serde_json::Value::Bool(true));
            }
            let mut out = Vec::new();
            event::from_message(&result, &mut out);
            saved = self.inner.store.append(result);
            if saved.is_ok() {
                self.inner.events.push(out);
            }
        }
        if let Err(e) = saved {
            self.inner.tools.release_bound_call(id);
            state.asking.clear();
            drop(state);
            let message = format!("Could not save the answer: {e}");
            self.inner.finish(End::Failed { kind: event::Failure::Other, message }, None);
            return false;
        }
        if !matches!(effective_answer, Answer::Once | Answer::ForSession) {
            self.inner.tools.release_bound_call(id);
        }
        if let Some(target) = approved_read_target {
            self.inner.tools.cx.approved_reads().lock().unwrap().insert(id.to_owned(), target);
        }
        if matches!(effective_answer, Answer::Once | Answer::ForSession)
            && let Some((scope, prefixes)) = scope
        {
            if by == By::User {
                let file = self.inner.config.rules.read().unwrap().approved_repositories.clone();
                crate::sandbox::trust::approve(&git.repositories, file.as_deref());
            }
            let mut approvals = self.inner.bash_approvals().held();
            if effective_answer == Answer::ForSession {
                approvals.session.held().add(scope.clone(), prefixes);
            }
            use crate::bash_approval::Ready;
            approvals.ready.insert(id.to_owned(), if by_rule { Ready::ByRule(scope) } else { Ready::ByAnswer(scope) });
        } else if matches!(effective_answer, Answer::Reject | Answer::RejectWith(_))
            && let Some((scope, _)) = scope
            && scope.is_outside_in_auto()
        {
            self.inner.bash_approvals().held().declined_outside.insert(scope.key());
        }
        if let Some(call) = unanswered.filter(|c| c.name != crate::tools::question::NAME) {
            let key = crate::bash_approval::unanswered_key(&call.name, &call.input);
            self.inner.bash_approvals().held().unanswered.insert(key);
        }
        if !mcp_changed {
            on_answer();
        }
        if !state.asking.is_empty() {
            return true;
        }
        state.quiet = false;
        let cancel = state.start();
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move { inner.run(cancel).await });
        true
    }

    /// The restrictions a waiting Bash call would have if approved now.
    pub fn bash_approval_label(&self, id: &str) -> Option<&'static str> {
        let _rules = self.inner.config.rules.read().unwrap();
        self.inner.bash_approvals().held().waiting.get(id).map(crate::bash_approval::Scope::label)
    }

    /// The folder that the command of the waiting call `id` could not write to when it ran in the
    /// sandbox this turn. Its output named it, so it proves nothing.
    pub fn refused_folder(&self, id: &str) -> Option<std::path::PathBuf> {
        let approvals = self.inner.bash_approvals();
        let approvals = approvals.held();
        let scope = approvals.waiting.get(id).filter(|scope| scope.is_outside_in_auto())?;
        approvals.refused_folders.get(&scope.key()).cloned()
    }

    /// Cached one-line reason why the waiting call `id` asked, produced when the approval check ran.
    pub fn ask_reason(&self, id: &str) -> Option<String> {
        self.inner.ask_reasons.lock().unwrap().get(id).cloned()
    }

    /// Recomputes cached ask reasons for calls still waiting after rules changed.
    /// On the window's thread, so no folder is looked through: a card that depends on that keeps
    /// asking, for the reason it had.
    pub fn refresh_ask_reasons(&self) {
        self.refresh_ask_reasons_after(|| {});
    }

    /// `looked` runs between the look at the waiting calls and the change of their reasons.
    fn refresh_ask_reasons_after(&self, looked: impl FnOnce()) {
        let pending = self.inner.store.read(crate::approval::pending);
        // Which repositories are new does not follow from the rules. Taken before the reasons: the
        // approval step locks these two in that order.
        let git: std::collections::HashSet<String> = {
            let approvals = self.inner.bash_approvals().held();
            approvals.git.iter().filter(|(_, git)| !git.is_empty()).map(|(id, _)| id.clone()).collect()
        };
        let rules = self.inner.config.rules.read().unwrap().clone();
        let shell = crate::command_safety::Shell::here();
        let mut fresh = HashMap::new();
        for ask in pending.iter().filter(|ask| !git.contains(&ask.id)) {
            let why = crate::sandbox::scan::without_looks(|| {
                rules.card_reason(&self.inner.config.cwd, shell, &ask.name, &ask.input)
            });
            if let Some(why) = why {
                fresh.insert(ask.id.clone(), why);
            }
        }
        looked();
        // A turn goes on meanwhile: a call that came since keeps its reason, and so does one that
        // depends on a repository since.
        let approvals = self.inner.bash_approvals().held();
        let by_git = |id: &str| approvals.git.get(id).is_some_and(|git| !git.is_empty());
        let mut map = self.inner.ask_reasons.lock().unwrap();
        map.retain(|id, _| by_git(id) || !pending.iter().any(|ask| ask.id == *id));
        map.extend(fresh.into_iter().filter(|(id, _)| !by_git(id)));
    }

    fn approved_read_target_for_call(
        cwd: &std::path::Path,
        name: &str,
        input: &serde_json::Value,
    ) -> Option<std::path::PathBuf> {
        let raw = match name {
            "Read" => input.get("file_path").and_then(serde_json::Value::as_str)?,
            "Grep" | "Glob" => input.get("path").and_then(serde_json::Value::as_str).unwrap_or("."),
            _ => return None,
        };
        let path = crate::path_policy::resolve_tool_path(cwd, raw, &crate::path_policy::EnvView::process());
        Some(crate::path_policy::resolve_path(cwd, &path))
    }

    /// The message that carries `result` for the waiting call `id`.
    fn result_message(&self, id: &str, result: CallToolResult) -> Option<Message> {
        let metadata = self.inner.store.read(|conversation| {
            conversation.messages().iter().rev().find_map(|m| {
                m.content.iter().find_map(|c| match c {
                    MessageContent::ToolRequest(r) if r.id == id => Some(r.metadata.clone()),
                    _ => None,
                })
            })
        })?;
        let mut message = Message::user().with_generated_id_if_missing();
        message.add_tool_response_with_metadata(id.to_owned(), Ok(result), metadata.as_ref());
        Some(message)
    }

    /// What ends an automatic idle writer: Stop, even if a new prompt immediately reopens automatic
    /// admission, and the next turn ([`State::start`]).
    pub fn idle_summary_cancel(&self) -> CancellationToken {
        self.summary_writer(|state| state.idle_summary.child_token())
    }

    /// What ends a compaction the user asked for: closing, and the next turn, after which it could
    /// not be used. Not Stop.
    pub fn asked_summary_cancel(&self) -> CancellationToken {
        self.summary_writer(|_| self.inner.close_cancel.child_token())
    }

    fn summary_writer(&self, token: impl FnOnce(&State) -> CancellationToken) -> CancellationToken {
        let mut state = self.inner.state.lock().unwrap();
        if state.closed {
            return self.inner.close_cancel.clone();
        }
        let writer = token(&state);
        if state.running {
            writer.cancel();
        }
        state.summary_writer = Some(writer.clone());
        writer
    }

    /// What ends the writer of a handover the user asked for: closing, and [`Self::handing_over`]
    /// with `false`, which is also the user's cancel.
    pub fn handover_cancel(&self) -> CancellationToken {
        let token = self.inner.close_cancel.child_token();
        self.inner.state.lock().unwrap().handover_cancel = token.clone();
        token
    }

    /// Cancelled when this session closes (tab close, app exit, or replacement), so in-flight
    /// manual summary requests abort immediately.
    pub fn close_cancel(&self) -> CancellationToken {
        self.inner.close_cancel.clone()
    }

    /// Stops the running turn, or leaves the calls that wait for an answer unrun. Messages waiting
    /// behind the turn come back as [`Event::Unsent`]. Work that runs then waits for the user's
    /// next saved message (`Shells::pause_running`); so does all automatic work (`Calls::stopped`).
    pub fn stop(&self) {
        self.stop_if_queued(None);
    }

    /// For Stop and send now, the row and the stop must still refer to the same turn.
    pub fn stop_if_queued(&self, id: Option<&str>) -> bool {
        let shells = &self.inner.tools.context().shells;
        let (asking, paused) = {
            let mut state = self.inner.state.lock().unwrap();
            if id.is_some_and(|id| !state.queue.iter().any(|s| s.id == id)) {
                return false;
            }
            self.inner.tools.clear_bound_calls();
            // Before the turn hears of Stop, and under the lock a new turn or a handover needs.
            let paused = self.inner.config.wake.then(|| shells.pause_running());
            if state.running || state.writes_summary() {
                state.settle();
            }
            std::mem::take(&mut state.idle_summary).cancel();
            std::mem::take(&mut state.suggestion_cancel).cancel();
            state.stop_generation = state.stop_generation.wrapping_add(1);
            if let Some(cancel) = &state.cancel {
                cancel.cancel();
            }
            if self.inner.caller == Caller::Parent {
                self.inner.calls.stopped.store(true, Ordering::Release);
            }
            // Also a part whose turn is over.
            self.inner.events.parts.stop();
            state.quiet = true;
            let unsent: Vec<_> = state.queue.drain(..).map(Submission::unsent).collect();
            let asking = !std::mem::take(&mut state.asking).is_empty() && !state.running;
            if asking {
                state.running = true;
            }
            if !unsent.is_empty() {
                self.inner.events.queue(Event::Unsent(unsent));
            }
            (asking, paused)
        };
        // Stop children AFTER cancelling `state.cancel` and setting `calls.stopped` so a
        // racing `Subagents::start` cannot slip in between `stop_all()` and `cancel.cancel()`.
        if let Some(w) = &self.inner.workflows {
            w.stop_all(false);
        }
        if let Some(s) = &self.inner.subagents {
            s.stop_all();
        }
        self.inner.events.wake();
        if asking {
            let inner = self.inner.clone();
            crate::runtime::get().spawn(async move {
                inner.close_asks().await;
                inner.mark_interrupted();
                inner.finish(End::Stopped, None);
            });
        }
        // Last: a slow disk may hold this up.
        if let Some(paused) = paused {
            shells.save_paused(&paused);
        }
        true
    }

    pub fn uses_custom_endpoint(&self) -> bool {
        self.inner.config.provider.is_none()
    }

    /// Where its model's data is looked up ([`Config::catalogue`]).
    pub fn catalogue(&self) -> &str {
        self.inner.config.catalogue()
    }

    /// Whether a tab needs a new ChatGPT grant before its next request.
    pub fn chatgpt_sign_in_ended(&self) -> bool {
        self.inner.config.signed.as_ref().is_some_and(|s| s.is_ended())
    }

    /// Check an ended sign-in's identity without exposing its account or credentials.
    pub fn same_chatgpt_account(&self, next: &crate::chatgpt::Signed) -> bool {
        self.inner.config.signed.as_ref().is_some_and(|old| old.same_account(next))
    }

    /// Whether the selected model can receive pictures.
    pub fn supports_images(&self) -> bool {
        self.inner.tools.context().read_images.load(Ordering::Acquire)
    }

    /// Refresh this endpoint's exact route reports for subsequent requests, including children.
    pub fn set_model_images(&self, images: std::collections::HashMap<String, bool>) {
        let config = &self.inner.config;
        let supported = images.get(config.base_model()).copied().unwrap_or_else(|| config.catalogue_pictures());
        self.inner.tools.context().read_images.store(supported, Ordering::Release);
        if let Some(children) = &self.inner.subagents {
            children.set_model_images(images);
        }
    }

    /// The faster versions the sign-in's list names now, for this session's next request and its
    /// subagents'.
    pub fn set_versions(&self, versions: Vec<claude_switch_core::config::ModelVersion>) {
        self.inner.config.versions.set(versions);
    }

    /// The folder its tools run in.
    /// Carries the original prompt and its resolved load locations into a same-session rebuild.
    pub fn reuse_prompt(&self, config: &mut Config) {
        config.system_prompt.clone_from(&self.inner.config.system_prompt);
        config.load_places = Some(self.inner.tools.context().load_places().to_vec());
    }

    pub fn claude_home(&self) -> Option<&std::path::Path> {
        self.inner.config.claude_home.as_deref()
    }

    pub fn default_effort(&self) -> Option<crate::Effort> {
        self.inner.config.default_effort()
    }

    /// Refreshes slash commands through the same checks as other automatic loads.
    pub fn commands(&self, home: Option<&std::path::Path>) -> Vec<crate::commands::CustomCommand> {
        crate::commands::load(self.inner.tools.context(), home)
    }

    pub fn skills(&self) -> &[crate::skills::SkillFile] {
        self.inner.tools.skills()
    }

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

    /// Current context window configured for a subagent running on `model`.
    pub fn subagent_window(&self, model: &str) -> Option<u64> {
        self.inner.subagents.as_ref()?.window_for(model)
    }

    /// Updates the windows subagents start and go on with: `parent` for one on this session's model.
    /// Also in the middle of a turn, since a subagent reads its window only when it is sent a prompt.
    pub fn set_subagent_windows(&self, parent: Option<u64>, others: std::collections::HashMap<String, u64>) {
        if let Some(subagents) = &self.inner.subagents {
            subagents.set_windows(parent, others);
        }
    }

    /// The window is moving the tab to another model (`pending`): automatic work waits for it.
    pub fn switching(&self, pending: bool) {
        self.set_switch(pending, false);
    }

    /// Only reporting is allowed on the old model while waiting for a change on the same endpoint.
    pub fn switching_on_endpoint(&self) {
        self.set_switch(true, true);
    }

    fn set_switch(&self, pending: bool, report: bool) {
        if !pending && let Some(file) = &self.inner.file {
            file.cancel_reopen();
        }
        let wake = {
            let mut state = self.inner.state.lock().unwrap();
            state.switching = pending;
            state.report_before_switch = report;
            !state.suspended() || report
        };
        if wake {
            self.inner.wake_soon();
        }
    }

    /// The tab's pending model pick was invalidated (`invalid`): keep the session suspended for
    /// automatic and new requests until the user chooses a destination again.
    pub fn selection_invalid(&self, invalid: bool) {
        let (unsent, wake) = {
            let mut state = self.inner.state.lock().unwrap();
            state.selection_invalid = invalid;
            if invalid {
                std::mem::take(&mut state.idle_summary).cancel();
                let unsent: Vec<_> = state.queue.drain(..).map(Submission::unsent).collect();
                (unsent, false)
            } else {
                (Vec::new(), !state.suspended())
            }
        };
        if !unsent.is_empty() {
            self.inner.events.queue(Event::Unsent(unsent));
            self.inner.events.wake();
        }
        if wake {
            self.inner.wake_soon();
        }
    }

    /// Whether the session is suspended by a pending model switch or an invalidated selection.
    pub fn is_suspended(&self) -> bool {
        self.inner.state.lock().unwrap().suspended()
    }

    /// Whether an invalidated model pick is suspending this session.
    pub fn is_selection_invalid(&self) -> bool {
        self.inner.state.lock().unwrap().selection_invalid
    }

    /// Rechecks pending background completions once a replacement session's gate is settled.
    pub fn recheck_wake(&self) {
        if !self.is_suspended() {
            self.inner.wake_soon();
        }
    }

    pub fn is_running(&self) -> bool {
        self.inner.state.lock().unwrap().running
    }

    /// A turn can be over while its unused steering still waits for the pane.
    /// Check the same boundary as settle and handover under one state lock.
    pub fn is_at_rest(&self) -> bool {
        self.inner.at_rest().is_some()
    }

    /// Whether events wait for [`Self::drain`]. A turn's end is queued before the session looks at
    /// rest, so what the window knows of a session at rest is current only once none wait.
    pub fn has_events(&self) -> bool {
        let mut q = self.inner.events.queue.lock().unwrap();
        q.catch_up();
        !q.events.is_empty()
    }

    /// The events since the last call.
    pub fn drain(&self) -> Vec<Event> {
        self.drain_turns().into_iter().map(|p| p.0).collect()
    }

    /// Take the end and state together, under the same lock as turns().
    pub(crate) fn drain_child(&self) -> (Vec<Event>, bool) {
        let state = self.inner.state.lock().unwrap();
        (self.drain(), !state.running && state.asking.is_empty())
    }

    pub fn drain_turns(&self) -> Vec<(Event, Option<TurnLoss>)> {
        let mut q = self.inner.events.queue.lock().unwrap();
        q.catch_up();
        let mut losses = std::mem::take(&mut q.losses);
        std::mem::take(&mut q.events).into_iter().enumerate().map(|(i, e)| (e, losses.remove(&i))).collect()
    }

    /// Protect the key already available to Settings without reading the credential store.
    pub fn protect_key(&self, key: &crate::Secret) {
        self.inner.tools.context().command_output.remember_key(key);
        self.inner.calls.credentials.protect(key);
    }

    /// Set this after replacing the tab's saved key to rebuild its client on the next request.
    pub fn key_change_flag(&self) -> Arc<AtomicBool> {
        self.inner.calls.credentials.changed.get_or_init(Default::default).clone()
    }

    /// A session opened on a worker takes the flag the window already keeps for its tab, so a key
    /// replaced meanwhile is read again before the first request. Before any request was made.
    pub fn share_key_change_flag(&self, flag: Arc<AtomicBool>) {
        let _ = self.inner.calls.credentials.changed.set(flag);
    }

    /// Includes background parts that can outlive a turn.
    pub fn writing_summary(&self) -> bool {
        self.inner.events.parts.writing() || self.inner.state.lock().unwrap().writes_summary()
    }

    /// Read on the opening worker. Never seeds the running compaction meter.
    pub fn opening_context(&self) -> OpeningContext {
        self.inner.opening_context
    }

    /// The size as opening the session now would find it, after a takeover or Redo changed what
    /// it holds. Reads the whole conversation: not for the window's thread.
    pub fn read_context(&self) -> OpeningContext {
        let inner = &self.inner;
        let active = self.active_conversation();
        OpeningContext::read(active.messages(), &inner.config, &inner.tools, |c| {
            crate::compaction::projected(c, inner.store.point(), &inner.redactor())
        })
    }

    /// The conversation as stored.
    pub fn conversation(&self) -> Conversation {
        if self.inner.config.child && self.inner.state.lock().unwrap().closed {
            return Conversation::empty();
        }
        self.inner.store.snapshot()
    }

    /// Captures the request settings and undo boundary. The worker reads the messages, and takes
    /// the settings as the turn's own request does: the saved key, and the model with the
    /// session's rule for pictures.
    pub fn side_question(&self, question: String) -> crate::SideRequest {
        let inner = self.inner.clone();
        let reading = self.inner.clone();
        let store = self.inner.store.clone();
        let boundary = self.inner.undo.staged_message_id();
        crate::SideRequest::new(
            question,
            move || {
                panics::point(&inner.id, "side");
                let (config, capture) = inner.summary_client()?;
                let model = capture.current_model(&capture.client.model);
                Ok((config, model, inner.redactor()))
            },
            move || {
                // What the model reads of the conversation: after a compaction its summary and
                // the recent messages it keeps (`compaction::projected`), as the turn's request.
                let history = store.snapshot_before(boundary.as_deref());
                let point = reading.store.point();
                crate::compaction::projected(&history, point, &reading.redactor()).unwrap_or(history)
            },
        )
    }

    fn active_conversation(&self) -> Conversation {
        self.inner.store.snapshot_before(self.inner.undo.staged_message_id().as_deref())
    }

    /// Fork an in-memory preview session. Saved sessions use the historical journal position.
    pub fn fork_preview(&self, id: String, prompt: &str, wake: Wake) -> Option<Session> {
        if self.inner.file.is_some() {
            return None;
        }
        let history = self.active_conversation();
        let mut matches = history.messages().iter().enumerate().filter(|(_, m)| m.id.as_deref() == Some(prompt));
        let (at, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let end = at + usize::from(history.messages()[at].role == rmcp::model::Role::Assistant);
        let mut prefix = Conversation::new_unvalidated(history.messages().iter().take(end).cloned());
        crate::history::mark_fork_prefix(&mut prefix);
        let mut config = self.inner.config.clone();
        // The fork inherits the tab's mode, but not later changes to it.
        config.rules = self.inner.config.rules.read().ok()?.clone().shared();
        config.shared_mcp = None;
        config.calls = None;
        config.session_approvals = None;
        config.capture_scope = None;
        config.command_output = None;
        config.api_key = self.inner.own_config().ok()?.api_key;
        let fork = Self::open(id, config, prefix, wake).ok()?;
        fork.keep_out(&self.inner.redactor());
        Some(fork)
    }

    /// Keeps every key `other` keeps out of this session too (a subagent's: its parent's keys).
    pub(crate) fn keep_out(&self, other: &crate::redact::Redactor) {
        self.inner.tools.context().command_output.include(other);
        self.inner.used.held().also(other);
    }

    /// Every key this session used: what a summary reads of the conversation hides them all,
    /// whichever writer reads it.
    pub fn redactor(&self) -> crate::redact::Redactor {
        self.inner.redactor()
    }

    /// Conversation messages, without display-only interruption markers.
    pub fn shown(&self) -> Vec<crate::shown::Shown> {
        self.messages_for_display(true)
    }

    /// Transcript rows include stop markers. A marker neither answers a prompt
    /// nor tells the model that a background job finished.
    pub fn transcript_rows(&self) -> Vec<crate::shown::Shown> {
        self.shown_with_pictures(true)
    }

    /// The text of the displayed conversation. Its pictures are named, without copies of their data.
    pub fn shown_text(&self) -> Vec<crate::shown::Shown> {
        self.messages_for_display(false)
    }

    fn messages_for_display(&self, pictures: bool) -> Vec<crate::shown::Shown> {
        let mut messages = self.shown_with_pictures(pictures);
        messages.retain(|row| !row.trace.interrupted);
        messages
    }

    fn shown_with_pictures(&self, pictures: bool) -> Vec<crate::shown::Shown> {
        let conversation = self.conversation();
        let mut shown = self.masked_shown(&conversation, pictures);
        let calls = self.subagent_calls();
        if calls.is_empty() {
            return shown;
        }
        for item in &mut shown {
            if let crate::shown::ShownKind::Tool { id, .. } = &item.kind
                && let Some(launch) = crate::news::launch(&conversation.messages()[item.message])
            {
                item.subagent =
                    calls.iter().find(|(l, c, _)| *l == launch && c == id).map(|(_, _, child)| child.clone());
            }
        }
        shown
    }

    fn masked_shown(&self, conversation: &Conversation, pictures: bool) -> Vec<crate::shown::Shown> {
        use crate::shown::ShownKind::*;
        let keys = self.inner.redactor();
        let mut shown = crate::shown::shown_with_pictures(conversation, pictures);
        for item in &mut shown {
            let mask = |t: &mut String| -> bool {
                if let std::borrow::Cow::Owned(clean) = keys.text(t) {
                    *t = clean;
                    true
                } else {
                    false
                }
            };
            keys.json(&mut item.trace.patch);
            match &mut item.kind {
                Prompt(t) => {
                    if mask(t) {
                        item.pastes.clear();
                    }
                }
                Answer(t) | Thought(t) | Error(t) | Compacted(t) | Background(t) => {
                    mask(t);
                }
                Tool { input, result, name, .. } => {
                    mask(name);
                    keys.json(input);
                    if let Some((t, _)) = result {
                        mask(t);
                    }
                }
            }
        }
        shown
    }

    /// Position and creation time of a terminal usage failure, for restoring a scheduled retry.
    pub fn last_usage_stop(&self) -> Option<(usize, i64)> {
        self.inner.store.read(|history| {
            let last = history.messages().last()?;
            matches!(event::end_of(Some(last)), End::Failed { kind: event::Failure::Exhausted, .. })
                .then_some((history.messages().len(), last.created))
        })
    }

    pub(crate) fn prepare_child(&self) -> Result<(), String> {
        if self.inner.key_loader.is_some() {
            *self.inner.keys.lock().unwrap() = Default::default();
        }
        self.inner.own_config().map(|_| ())
    }

    pub(crate) fn resume_on(&self, anchor: Option<String>, child_call: Option<(String, Option<String>)>) {
        let cx = self.inner.tools.context();
        cx.resume_on(anchor);
        if let Some((call, launch)) = child_call {
            if let Some(file) = &self.inner.file {
                file.set_cost_run(launch.clone(), call.clone());
            }
            cx.set_child_call(call, launch);
        }
    }

    /// A subagent the undo made final is over. Its turn stops and its own background work ends.
    pub(crate) fn discard_child(&self) {
        self.stop();
        self.close_owned(true);
    }

    pub(crate) fn close_child(&self, background: bool) {
        self.close_owned(background);
    }

    /// A number that changes whenever the conversation does, so the window rebuilds its view
    /// only then.
    pub fn version(&self) -> u64 {
        self.inner.store.version()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.inner.state.lock().unwrap().closed
    }

    /// Explicitly closes this session so a background worker still holding an `Arc<Session>`
    /// cannot wake it or keep its background commands, calls, or subagents alive after its tab
    /// is closed. Runs the unified close sequence with blocking work off the caller thread.
    pub fn close(&self) {
        if !self.owner {
            return;
        }
        self.close_owned(true);
    }

    /// Unified close sequence used by tab close, app exit, update restart, and Drop:
    /// 1. Stop accepting new work (late registrations are refused and ended).
    /// 2. Cancel requests in progress (idle summary, active turn, in-flight title; window cancels
    ///    manual summary jobs and side questions).
    /// 3. End children.
    /// 4. End still-running process trees and MCP calls (leaving already-exited commands draining).
    /// 5. Bounded drain of ended/interrupted commands.
    /// 6. Checkpoint owned commands (whether parent was idle or busy) and save idle news.
    /// 7. Seal the ledger.
    /// 8. Release the history writer.
    ///
    /// When `background` is true, steps 4-8 run on a tracked blocking worker (`wait_closing`)
    /// so nothing blocks the window thread. Successful replacements already set `state.closed`
    /// and moved live work, so they return immediately.
    fn close_owned(&self, background: bool) {
        let (was_closed, was_running, had_asks) = {
            let mut state = self.inner.state.lock().unwrap();
            let was_closed = state.closed;
            let was_running = state.running;
            let had_asks = !std::mem::take(&mut state.asking).is_empty();
            state.closed = true;
            // Step 2: cancel requests in progress (summary, active turn, in-flight title).
            // Never call close_asks() here: ordinary close preserves unanswered parent permission
            // questions in history for reopen (only explicit Stop writes interrupted results).
            self.inner.close_cancel.cancel();
            self.inner.events.parts.close();
            std::mem::take(&mut state.idle_summary).cancel();
            std::mem::take(&mut state.suggestion_cancel).cancel();
            if let Some(cancel) = &state.cancel {
                cancel.cancel();
            }
            // A closing child parked without a running turn (e.g. waiting on an ask) must still
            // deliver a final Idle event so its driver task in Subagents::run_child always exits.
            if self.inner.config.child && !was_running && !was_closed {
                self.inner.events.queue(Event::Idle(End::Stopped));
            }
            (was_closed, was_running, had_asks)
        };
        if self.inner.config.child && !was_running && !was_closed {
            self.inner.events.wake();
        }
        self.inner.tools.clear_bound_calls();
        if was_closed {
            // Successful replacements (switch_model / handover_to) already moved live work
            // and sealed/closed this session; repeated close()/Drop is a no-op.
            return;
        }
        // Register the closing path synchronously before spawning the background close worker so
        // an immediate reopen waits for close to flush and release the writer instead of reading
        // an incomplete or read-only history.
        let closing_path = self.inner.file.as_ref().map(|f| crate::history::ClosingPath::enter(f.path()));
        // Step 1: stop accepting new work before ending children or draining.
        // A child shares its parent's `shells` ledger and never closes or seals it.
        if !self.inner.config.child {
            self.inner.tools.context().shells.begin_close();
        }
        // Step 3: end children (running and finished) with the same unified close sequence.
        // A run that is under way stays as its file has it, to go on in the next session on it.
        if let Some(w) = &self.inner.workflows {
            w.close();
        }
        if let Some(s) = &self.inner.subagents {
            s.close_all(background);
        }
        let inner = self.inner.clone();
        let finish = move || {
            // The runs that were under way write where they stand, with what was counted of the
            // agents this close cut off, before the next session on the file reads them. Never
            // on the window's thread.
            if background && let Some(w) = &inner.workflows {
                let _ = panics::caught_now(|| w.wait_closed(RUNS_CLOSE_WAIT));
            }
            let closed = panics::caught_now(|| inner.finish_close(was_running, had_asks));
            // The next session on the file can write it, whatever became of the rest.
            if closed.is_err()
                && let Some(file) = &inner.file
            {
                let _ = panics::caught_now(|| file.close_writer());
            }
            // Never on the window's thread.
            if background {
                inner.events.parts.ended(KILL_CLOSE_WAIT);
            }
            drop(closing_path);
        };
        if background {
            crate::tools::shells::run_closing(finish);
        } else {
            finish();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        self.close_owned(false);
    }
}

/// A result for every call of the last turn that has none and is not one of `asking`: nobody knows
/// whether it ran.
fn unknown_results(conversation: &Conversation, asking: &[crate::approval::Pending]) -> Option<Message> {
    let turn = oi_kit_agent::operation::messages_since_kickoff(conversation).ok()?;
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
    (!unknown.content.is_empty()).then_some(unknown)
}

/// Maximum time close waits for a cancelled running turn's last writes before releasing the writer.
const TURN_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Maximum time close waits for OS process-tree termination before proceeding to seal and release
/// the history writer, so a stuck process end never holds the writer indefinitely.
const KILL_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a closing session waits for its workflows to write their last state.
const RUNS_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn interrupt_bounded(items: Vec<Arc<crate::tools::shells::Background>>, limit: std::time::Duration) {
    let mut commands = Vec::new();
    for item in items {
        if item.is_command() {
            item.mark_interrupted();
            commands.push(item);
        } else {
            item.interrupt();
        }
    }
    if commands.is_empty() {
        return;
    }
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let signal = done.clone();
    if std::thread::Builder::new()
        .name("cs-shell-interrupt".into())
        .spawn(move || {
            for item in commands {
                item.interrupt();
            }
            *signal.0.lock().unwrap() = true;
            signal.1.notify_all();
        })
        .is_err()
    {
        return;
    }
    let deadline = std::time::Instant::now() + limit;
    let mut finished = done.0.lock().unwrap();
    while !*finished {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let (guard, _) = done.1.wait_timeout(finished, deadline - now).unwrap_or_else(|e| e.into_inner());
        finished = guard;
    }
}

impl Inner {
    /// Steps 4-8 of the unified close sequence: end process trees/calls (bounded), wait boundedly
    /// for a cancelled turn's last writes, bounded drain, flush/checkpoint owned commands (idle or
    /// busy), seal, and release the writer. The caller then wakes any waiting reopen.
    fn finish_close(&self, was_running: bool, had_asks: bool) {
        panics::point(&self.id, "close");
        // Keep the file writer until the undo worker has published its boundary.
        {
            let mut state = self.state.lock().unwrap();
            while state.reverting {
                state = self.turn_done.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
        if self.config.child {
            // A child shares its parent's `shells` ledger: only wait boundedly for its own turn
            // writes, flush its child history, and release its child file writer.
            if was_running {
                let deadline = std::time::Instant::now() + TURN_CLOSE_WAIT;
                let mut state = self.state.lock().unwrap();
                while state.running {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (guard, _) =
                        self.turn_done.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner());
                    state = guard;
                }
            }
            let _ = self.store.flush_results();
            if let Some(file) = &self.file {
                file.close_writer();
            }
            return;
        }
        let shells = &self.tools.context().shells;
        let mut sealed = shells.sealed.lock().unwrap();
        if !*sealed {
            // Step 4: end still-running process trees and MCP calls without holding `sealed`,
            // while leaving already-exited commands to drain their final output in Step 5.
            let to_interrupt = shells.running_to_interrupt();
            if !to_interrupt.is_empty() || was_running {
                drop(sealed);
                if !to_interrupt.is_empty() {
                    interrupt_bounded(to_interrupt, KILL_CLOSE_WAIT);
                }
                // Wait boundedly for a cancelled running turn to finish its last history writes
                // before flushing, checkpointing, sealing, and releasing the writer.
                if was_running {
                    let deadline = std::time::Instant::now() + TURN_CLOSE_WAIT;
                    let mut state = self.state.lock().unwrap();
                    while state.running {
                        let now = std::time::Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let (guard, _) =
                            self.turn_done.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner());
                        state = guard;
                    }
                }
                sealed = shells.sealed.lock().unwrap();
            }
            if !*sealed && self.config.wake && self.file.as_ref().is_some_and(|f| f.writer_status().is_ok()) {
                // Step 5: bounded drain of exited/interrupted commands.
                sealed = shells.drain_ended(sealed, DRAIN);
                if !*sealed {
                    // Step 6: flush pending tool/work writes, checkpoint owned commands whether
                    // the parent was idle or busy, and save idle news.
                    let _ = self.store.flush_results();
                    shells.checkpoint_commands();
                    if !was_running && !had_asks && self.file.as_ref().is_some_and(|f| f.current() == Current::Same) {
                        let _ = self.save_news();
                    }
                }
            }
            // Step 7: seal the ledger.
            *sealed = true;
        }
        drop(sealed);
        // Step 8: release the writer before a waiting reopen is woken.
        if let Some(file) = &self.file {
            if file.writer_status().is_ok() {
                self.undo.save_at_close();
            }
            file.close_writer();
        }
    }
    fn bash_approvals(&self) -> &Arc<std::sync::Mutex<crate::bash_approval::Approvals>> {
        self.tools.cx.bash_approvals.as_ref().unwrap()
    }

    /// Makes the confirmed staged undo final: the undone messages leave the conversation.
    fn commit_staged(&self, staged: &crate::undo::Staged) -> Result<(), String> {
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
            self.events.usage.reset();
            let undone = conversation.messages()[at].created.max(0) as u64;
            self.store.cut(&staged.message_id, kept).map_err(|e| format!("Could not save the undo: {e}"))?;
            if let Some(file) = &self.file {
                let since = std::time::UNIX_EPOCH + std::time::Duration::from_secs(undone);
                claude_switch_core::compact::forget_parts_since(file.path(), since);
            }
            if let Some(workflows) = &self.workflows {
                workflows.discard_from(at, true);
            }
            if let Some(children) = &self.subagents {
                children.discard_from(at, true);
            }
        }
        // What the undone turns told of background work went with them: it is told again with the
        // next message, and work only they knew of is not told of (`Shells::pending`).
        self.undo.commit(&prompts)
    }

    /// The handover can carry a Settings change from the previous session, or the
    /// worker may already have consumed the refresh flag before a stale read.
    /// Discard the whole selection before returning the id, even if Stop won.
    fn refuse_handover(&self, end: End, submission: Submission) {
        if self.key_loader.is_some() {
            *self.keys.lock().unwrap() = keys::Keys::default();
        }
        self.finish(end, Some(submission.unsent()));
    }

    /// Saves a message that starts a turn and tells of it; ends the turn when it cannot be saved.
    fn gather_delay(&self) -> std::time::Duration {
        #[cfg(any(test, feature = "fake"))]
        {
            self.config.gather_delay.unwrap_or(GATHER)
        }
        #[cfg(not(any(test, feature = "fake")))]
        {
            GATHER
        }
    }

    /// `None`: a turn that only tells of background work that ended, saved alone.
    async fn enter(&self, submission: Option<Submission>) -> bool {
        panics::point(&self.id, "enter");
        // Both a submission and a wake enter on a worker. Register the
        // current key before either can materialize a pending notice.
        let binding = self.handover.lock().unwrap().take_if(|b| submission.as_ref().is_some_and(|s| s.id == b.id));
        let mut destination = None;
        if binding.is_some() {
            destination = self.own_config().ok();
            if destination.is_none() {
                tokio::time::sleep(self.gather_delay()).await;
                destination = self.own_config().ok();
            }
        }
        if binding.is_none()
            && submission.is_some()
            && self.key_loader.is_some()
            && let Err(message) = self.own_config()
        {
            self.finish(End::Failed { kind: event::Failure::Other, message }, submission.map(Submission::unsent));
            return false;
        }
        let load_failed =
            submission.is_none() && self.key_loader.is_some() && self.config.wake && self.client().is_err();
        if load_failed {
            // One more gather interval for a transient credential-store failure.
            // Stop, undo and handover still take precedence over an automatic wake.
            tokio::time::sleep(self.gather_delay()).await;
            if !self.may_wake(&self.state.lock().unwrap()) || self.undo.staged().is_some() {
                self.finish(End::Stopped, None);
                return false;
            }
            if let Err(message) = self.client() {
                self.finish(End::Failed { kind: event::Failure::Other, message }, None);
                return false;
            }
        }
        let Some(submission) = submission else {
            self.turn.lock().unwrap().verified = None;
            // A turn that only tells of background work that ended: saved alone, as it is.
            // On the worker thread we may wait on `keys` so a concurrent side-question/title
            // credential lookup cannot falsely look like a key change and silence the session.
            return match self.save_news_waiting() {
                Ok(()) if self.store.delivery().get().unwrap().last_notice => true,
                Ok(()) => {
                    // The key changed again before collection. Never infer without the notice.
                    self.finish(End::Stopped, None);
                    false
                }
                Err(message) => {
                    self.finish(End::Failed { kind: event::Failure::Other, message }, None);
                    false
                }
            };
        };
        // A handover's first message releases what a handover may. Background work that ended is
        // told of before the words of the user, in one write.
        let delivery = if submission.own { Delivery::User } else { Delivery::Automatic };
        let notice = self.take_news_waiting(false, delivery);
        // Check after any wait and immediately before the checkpoint becomes
        // a submission. A refusal returns the same id for explicit review.
        let mut verified = None;
        let title = binding.as_ref().and_then(|binding| binding.summary.title.clone());
        if let Some(binding) = binding {
            if self.state.lock().unwrap().cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                self.refuse_handover(End::Stopped, submission);
                return false;
            }
            let prepared = destination
                .ok_or("Handover held. Could not read the saved key after two attempts. Check Settings and send again.")
                .and_then(|config| {
                    let changed = "Handover held because the destination changed. Review it before sending.";
                    if !binding.summary.permits(&config) {
                        return Err(changed);
                    }
                    let capture = self.handover_capture(&config)?;
                    if !(binding.current)(&config)
                        || self.state.lock().unwrap().closed
                        || self.current_handover(&capture).is_err()
                    {
                        return Err(changed);
                    }
                    Ok(capture)
                });
            match prepared {
                Ok(capture) => verified = Some(capture),
                Err(reason) => {
                    self.refuse_handover(
                        End::Failed { kind: event::Failure::Other, message: reason.into() },
                        submission,
                    );
                    return false;
                }
            }
        }
        // Stopped before the message is in the conversation: it goes back to the user, who would
        // otherwise find it there without an answer.
        if !self.config.child && self.state.lock().unwrap().cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            self.finish(End::Stopped, Some(submission.unsent()));
            return false;
        }
        let saved =
            self.store.submit(notice, submission.message(self.redactor().text(&submission.prompt.text).into_owned()));
        // After the user's words: the file still starts with the prompt, and an undo to it takes
        // its note away with it. The prompt is in, so a note that cannot be saved is left out.
        let note = crate::prompt::fresh_note(&self.store.snapshot(), &self.config.cwd, self.tools.plan_revision());
        if let (Ok(()), Some(note)) = (&saved, note) {
            let _ = self.store.append(note);
        }
        match saved {
            Ok(()) => {
                if submission.own {
                    self.calls.reset();
                }
                // Per-turn compaction state survives permission pauses but not a new submission.
                let gate = self.config.call_gate.clone();
                *self.turn.lock().unwrap() =
                    Turn { budget: Arc::new(Budget::new(self.events.clone(), self.state.clone(), gate)), verified };
                self.events.uncounted.store(0, Ordering::Relaxed);
                if let Some(routing) = &self.config.chatgpt_turn {
                    routing.clear();
                }
                self.events.push([Event::Taken(submission.id)]);
                // The new session's first name is its handover's.
                if let Some(title) = title {
                    self.rename(&title, None, || true);
                }
                true
            }
            Err(e) => {
                let message = format!("Could not save the message: {e}");
                self.finish(End::Failed { kind: event::Failure::Other, message }, Some(submission.unsent()));
                false
            }
        }
    }

    /// The state, held, when no turn runs and no call waits for an answer: none can start until it
    /// is let go, also not by itself.
    fn at_rest(&self) -> Option<std::sync::MutexGuard<'_, State>> {
        let state = self.state.lock().unwrap();
        (!state.running
            && state.queue.is_empty()
            && !state.revert_pending
            && !state.reverting
            && state.asking.is_empty()
            && !state.closed)
            .then_some(state)
    }

    fn active_records(self: &Arc<Self>) -> crate::compaction::records::Active {
        let inner = self.clone();
        Arc::new(move || {
            let mut jobs: Vec<_> = inner
                .tools
                .context()
                .shells
                .list_for(inner.shell_owner_filter())
                .into_iter()
                .filter(|job| job.ended.is_none())
                .map(|job| (job.id, job.title))
                .collect();
            if let Some(children) = &inner.subagents {
                use crate::subagents::ChildState;
                jobs.extend(
                    children
                        .list()
                        .into_iter()
                        .filter(|c| matches!(c.state, ChildState::Waiting | ChildState::Asking | ChildState::Running))
                        .map(|c| (c.id, c.title)),
                );
            }
            jobs
        })
    }

    fn shell_owner_filter(&self) -> Option<&str> {
        self.config.child.then_some(self.id.as_str())
    }

    /// Background work that ended and the conversation does not tell the model of.
    fn has_news(&self) -> bool {
        self.news_count() != 0
    }

    fn news_count(&self) -> usize {
        let current = self.store.delivery();
        let scan = current.get().unwrap();
        scan.last_reports
            + self.tools.context().shells.pending_for(scan, Delivery::Automatic, self.shell_owner_filter()).len()
    }

    fn wake_admission(&self, state: &State) -> Result<(), &'static str> {
        if !self.config.wake || state.quiet {
            return Err("Waiting for your next message");
        }
        // A pending model change also suspends the goal. Keep same-endpoint
        // reporting available on the old model in that case.
        if state.pending_goals > 0 && !state.switching {
            return Err("Waiting for the goal");
        }
        self.admit(state, true)
    }

    fn may_wake(&self, state: &State) -> bool {
        self.has_news() && self.wake_admission(state).is_ok()
    }

    /// Whether the program may start automatic work now: a goal's round, a review or a wake.
    fn may_continue(&self, state: &State) -> bool {
        self.admission(state).is_ok()
    }

    /// Starts a turn shortly, if background work ended and nothing stands in the way then.
    fn wake_soon(self: &Arc<Self>) {
        // Often called on the window's thread: a panic is met again below, and told of there.
        if !self.config.wake || !panics::caught_now(|| self.has_news()).unwrap_or(true) {
            return;
        }
        let delay = self.gather_delay();
        let this = Arc::downgrade(self);
        crate::runtime::get().spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(inner) = this.upgrade() else { return };
            match panics::caught_now(|| inner.wake_now()) {
                Ok(None) => {}
                Ok(Some(cancel)) => {
                    inner.events.wake();
                    if inner.begin(None).await {
                        inner.run(cancel).await;
                    }
                }
                Err(fault) => {
                    inner.abandon_if(None, &fault, |state| !state.running && state.asking.is_empty() && !state.closed);
                }
            }
        });
    }

    /// Starts the turn that tells of what ended, when it may start now.
    fn wake_now(&self) -> Option<CancellationToken> {
        // Not at rest: the running turn takes the news, or the one after the answer does.
        // A staged undo waits for the user: a turn would make it final.
        let mut state = self.state.lock().unwrap();
        if state.closed || !self.has_news() {
            return None;
        }
        panics::point(&self.id, "wake");
        let admission = if state.running { Err("Waiting for this turn") } else { self.wake_admission(&state) };
        state.wake_refusal = admission.err();
        if state.wake_refusal.is_some() {
            drop(state);
            self.events.wake();
            return None;
        }
        self.events.queue(Event::Woke);
        Some(state.start())
    }

    /// Window-thread saves never wait for a credential read. The work
    /// ledger keeps undelivered results until the worker knows the key.
    fn notice_key_ready(&self) -> bool {
        self.key_loader.is_none()
            || self.keys.try_lock().is_ok_and(|keys| keys.now.is_some() && self.calls.credentials.current(&keys))
    }

    /// Worker-thread notice collection waits briefly if another background request (e.g. side
    /// question or title) holds `keys`, rather than mistaking mutex contention for a key change.
    fn notice_key_ready_waiting(&self) -> bool {
        if self.key_loader.is_none() {
            return true;
        }
        let keys = self.keys.lock().unwrap();
        keys.now.is_some() && self.calls.credentials.current(&keys)
    }

    /// The message about what ended in the background and the conversation does not tell of yet.
    fn take_news(&self, steered: bool, delivery: Delivery) -> Option<Message> {
        if !self.config.wake || !self.notice_key_ready() {
            return None;
        }
        self.tools.context().shells.news_for(
            self.store.delivery().get().unwrap(),
            steered,
            delivery,
            self.shell_owner_filter(),
        )
    }

    fn take_news_waiting(&self, steered: bool, delivery: Delivery) -> Option<Message> {
        if !self.config.wake || !self.notice_key_ready_waiting() {
            return None;
        }
        self.tools.context().shells.news_for(
            self.store.delivery().get().unwrap(),
            steered,
            delivery,
            self.shell_owner_filter(),
        )
    }

    /// Saves that message, as the next one of the user would have it saved before it: the model
    /// reads it with the next message.
    fn save_news(&self) -> Result<(), String> {
        self.take_news(false, Delivery::Automatic)
            .map_or(Ok(()), |m| self.store.append(m).map_err(|e| format!("Could not save the message: {e}")))
    }

    fn save_news_waiting(&self) -> Result<(), String> {
        self.take_news_waiting(false, Delivery::Automatic)
            .map_or(Ok(()), |m| self.store.append(m).map_err(|e| format!("Could not save the message: {e}")))
    }

    /// Ends the turn without running it. `lost` is the message that should have started it: it
    /// comes back with the ones that waited.
    fn finish(&self, end: End, lost: Option<event::Unsent>) {
        let mut state = self.state.lock().unwrap();
        self.finish_held(&mut state, end, lost);
        drop(state);
        self.events.wake();
    }

    /// [`Self::finish`] with the state held; the caller wakes the window once it let go.
    fn finish_held(&self, state: &mut State, end: End, lost: Option<event::Unsent>) {
        // No turn ran: nothing was streamed that the conversation could lack.
        self.tools.clear_bound_calls();
        self.streamed_saved.store(true, Ordering::Release);
        state.running = false;
        state.cancel = None;
        state.quiet = true;
        self.turn_done.notify_all();
        let unsent: Vec<_> = lost.into_iter().chain(state.queue.drain(..).map(Submission::unsent)).collect();
        // Queued under the lock: a message sent from now on starts its turn after them.
        if !unsent.is_empty() {
            self.events.queue(Event::Unsent(unsent));
        }
        self.events.queue(Event::Idle(end));
    }

    fn queue_turn_end(&self, end: End, stopped: bool) {
        let ids = std::mem::take(&mut self.events.queue.lock().unwrap().ids);
        let missing = self.store.missing(&ids);
        // A late Stop must not hide a failure to save streamed text or tool results.
        let end = if stopped && missing.is_empty() && !self.store.has_unsaved_results() { End::Stopped } else { end };
        self.streamed_saved.store(missing.is_empty(), Ordering::Release);
        let loss =
            (!missing.is_empty()).then(|| TurnLoss { ids: missing, anchor: self.store.last_id().unwrap_or_default() });
        let mut q = self.events.queue.lock().unwrap();
        q.catch_up();
        let index = q.events.len();
        if let Some(loss) = loss {
            q.losses.insert(index, loss);
        }
        q.events.push(Event::Idle(end));
    }

    /// The turn that `cancel` stops, and those that wait behind it. However it goes, the session does
    /// not stay running.
    async fn run(self: Arc<Self>, cancel: CancellationToken) {
        if let Err(fault) = panics::caught(self.turns(cancel)).await {
            self.abandon(None, &fault);
        }
    }

    /// A panic ended the turn's task outside the turn itself: settles what the task would have. The
    /// messages that wait come back, `lost` with them unless it is in the conversation.
    fn abandon(&self, lost: Option<event::Unsent>, fault: &panics::Panicked) {
        self.abandon_if(lost, fault, |_| true);
    }

    /// [`Self::abandon`] for work beside the turn, when `ours` says that no turn of another's runs.
    /// Asked and settled under one lock: a message sent meanwhile starts its turn before or after,
    /// and that turn is not taken for the one that ended.
    fn abandon_if(&self, lost: Option<event::Unsent>, fault: &panics::Panicked, ours: impl FnOnce(&State) -> bool) {
        let mut state = self.state.lock().unwrap();
        if !ours(&state) {
            return;
        }
        self.settle_calls();
        // The calls that asked have their result now.
        state.asking.clear();
        state.recovered.clear();
        state.deadlines.clear();
        let taken: Vec<_> = self.events.steering.lock().unwrap().drain(..).collect();
        if !taken.is_empty() {
            self.events.queue(Event::Unsent(taken));
        }
        let next = state.next.take();
        let lost = lost.or(next).filter(|message| !self.store.has_submission(&message.id));
        let end = End::Failed { kind: event::Failure::Other, message: fault.told(panics::TURN) };
        self.finish_held(&mut state, end, lost);
        drop(state);
        self.events.wake();
    }

    /// Gives every call that a panic left without a result one, so that the history stays whole. The
    /// window hears of it when the caller wakes it.
    fn settle_calls(&self) {
        let _ = panics::caught_now(|| {
            let Some(results) = unknown_results(&self.store.snapshot(), &[]) else { return };
            let mut events = Vec::new();
            event::from_message(&results, &mut events);
            // A failed save is told of by the next message, which cannot be saved either.
            let _ = self.store.append(results);
            self.events.queue_all(events);
        });
    }

    /// [`Self::enter`]; a panic in it ends the turn, and the message comes back if it was not saved.
    async fn begin(&self, submission: Option<Submission>) -> bool {
        let lost = submission.as_ref().map(|s| event::Unsent { id: s.id.clone(), text: s.prompt.text.clone() });
        match panics::caught(self.enter(submission)).await {
            Ok(entered) => {
                self.state.lock().unwrap().next = None;
                entered
            }
            Err(fault) => {
                self.abandon(lost, &fault);
                false
            }
        }
    }

    fn mark_interrupted(&self) {
        if self.state.lock().unwrap().closed {
            return;
        }
        // UI-only. Never inject a synthetic prompt into the model's context.
        let mut marker = Message::assistant().with_generated_id_if_missing();
        marker.metadata.agent_visible = false;
        marker.metadata.set_operation_note("native", "interrupted", true.into());
        let _ = self.store.append(marker);
    }

    /// Gives the chat the model's `title` in place of its `old` one. A name the user gave stays,
    /// also one that comes meanwhile, and so does any other name than `old`.
    fn rename(&self, title: &str, old: Option<&str>, wanted: impl FnOnce() -> bool) {
        let Some(file) = self.file.as_ref().filter(|_| !self.config.child) else { return };
        let title = self.redactor().text(title).into_owned();
        if old == Some(title.as_str()) {
            return;
        }
        let wanted = || !self.close_cancel.is_cancelled() && !self.user_named.load(Ordering::SeqCst) && wanted();
        if file.update_title(old, &title, wanted).is_ok() {
            self.titling.store(true, Ordering::SeqCst);
            self.events.push([Event::Title(title)]);
        }
    }

    /// The name that came with a summary, in the background: nothing waits for it, and a name that
    /// cannot be saved is left out.
    fn rename_later(self: &Arc<Self>, title: String) {
        let weak = Arc::downgrade(self);
        crate::runtime::get().spawn_blocking(move || {
            let Some(inner) = weak.upgrade() else { return };
            let old = inner.file.as_ref().and_then(|file| file.title());
            inner.rename(&title, old.as_deref(), || true);
        });
    }

    async fn turns(self: &Arc<Self>, mut cancel: CancellationToken) {
        loop {
            let Some(end) = self.turn(cancel.clone()).await else {
                // Calls wait for an answer: the turn is paused, not over (`turn` set the state).
                return;
            };
            if end == End::Stopped
                && !self.state.lock().unwrap().closed
                && !self.store.read(crate::approval::pending).is_empty()
            {
                self.close_asks().await;
            }

            if end == End::Stopped {
                self.mark_interrupted();
            }
            if let Some(routing) = &self.config.chatgpt_turn {
                routing.clear();
            }
            let next = {
                let mut state = self.state.lock().unwrap();
                panics::point(&self.id, "end");
                state.answered = false;
                // Stop can arrive after the machine returns but before Idle.
                let stopped = cancel.is_cancelled();
                // After Stop, an error or a limit only the user starts the next turn.
                state.quiet |= stopped || end != End::Done;
                // Messages the turn took and could not save: they come back, and the ones behind
                // them too, so that none overtakes another. After Stop and after a failure the
                // waiting ones come back as well: they would go into the same failure one by one.
                let mut unsent: Vec<_> = self.events.steering.lock().unwrap().drain(..).collect();
                if !unsent.is_empty()
                    || cancel.is_cancelled()
                    || state.revert_pending
                    || end.gives_back()
                    || state.selection_invalid
                    || self.store.has_unsaved_results()
                {
                    unsent.extend(state.queue.drain(..).map(Submission::unsent));
                }
                if !unsent.is_empty() {
                    self.events.queue(Event::Unsent(unsent));
                }
                // The goal owns the first new turn. Only an earlier press
                // may take its own turn ahead of it.
                let defer = state.pending_goals > 0 && state.queue.front().is_some_and(|s| s.after_goal.is_some());
                let next = match if defer { None } else { state.queue.pop_front() } {
                    Some(text) if !cancel.is_cancelled() => {
                        state.quiet = false;
                        state.next = Some(event::Unsent { id: text.id.clone(), text: text.prompt.text.clone() });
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
                    self.turn_done.notify_all();
                }
                // Queued with the state already settled and still held: whoever wakes on Idle sees
                // the session no longer running (when nothing was queued), and a message sent now
                // starts its turn after this Idle, not before it. The wake comes once it is let go.
                self.queue_turn_end(end, stopped);
                if matches!(next, Some(Next::News)) {
                    self.events.queue(Event::Woke);
                }
                next
            };
            panics::point(&self.id, "next");
            self.events.wake();
            let prompt = match next {
                Some(Next::Prompt(prompt)) => Some(prompt),
                Some(Next::News) => None,
                None => return,
            };
            if !self.begin(prompt).await {
                return;
            }
        }
    }

    /// Answers every call that waits as left unrun (the machine's own "interrupted" result), so
    /// the history stays whole.
    async fn close_asks(self: &Arc<Self>) {
        let cancel = CancellationToken::new();
        cancel.cancel();
        if panics::caught(self.turn(cancel)).await.is_err() {
            self.settle_calls();
        }
    }

    /// One user turn: the machine runs until the model stops, the turn is stopped, or calls wait
    /// for an answer (`None`: the asks are out as events).
    async fn turn(self: &Arc<Self>, cancel: CancellationToken) -> Option<End> {
        let Turn { budget, verified } = self.turn.lock().unwrap().clone();
        let capture = match &verified {
            Some(capture) => capture.clone(),
            None => {
                self.fit_client();
                match self.capture() {
                    Ok(capture) => capture,
                    Err(message) => return Some(End::Failed { kind: event::Failure::Other, message }),
                }
            }
        };
        let client = &capture.client;
        let request_provider: Arc<dyn oi_kit_providers::base::Provider> =
            if verified.is_none() && self.key_loader.is_some() {
                Arc::new(reload::Reloading { session: self.clone(), original: capture.clone() })
            } else {
                capture.clone()
            };
        let runner: InferenceRunner<'static, Loaded, crate::store::Effect> =
            InferenceRunner::new(request_provider, client.model.clone()).with_request_preparer(Arc::new(
                crate::machine::Preparer {
                    system: self.config.system_prompt.clone(),
                    capture: capture.clone(),
                    used: self.used.clone(),
                    calling: {
                        let budget = budget.clone();
                        let who = self.caller;
                        Box::new(move |parts: crate::machine::RequestParts<'_>| budget.calling(who, parts))
                    },
                },
            ));
        let inference = match (&self.config.compaction, &self.file) {
            (Some(policy), Some(file)) => Step::Inference(Arc::new(crate::compaction::Running {
                active: self.active_records(),
                runner,
                verified: verified.clone(),
                current: {
                    let inner = self.clone();
                    let pinned = verified.clone();
                    Arc::new(move || match &pinned {
                        Some(capture) => inner.current_handover(capture),
                        None => inner.summary_client(),
                    })
                },
                named: {
                    let inner = self.clone();
                    Arc::new(move |title| inner.rename_later(title))
                },
                file: file.path().to_owned(),
                config: {
                    let mut config = self.config.clone();
                    config.context_window = self.effective_window();
                    config
                },
                policy: policy.clone(),
                budget: budget.clone(),
                used: self.used.clone(),
                check_point: Default::default(),
                usage: self.events.usage.clone(),
                window_told: self.events.window_told.clone(),
                parts: self.events.parts.clone(),
                cancel: cancel.clone(),
                retried: AtomicBool::new(false),
                overflow_recoveries: Default::default(),
                effective_window: self.effective_window.clone(),
            })),
            // A workflow's agent: its run hears of a request that came to no answer.
            _ if self.config.call_gate.is_some() => {
                Step::Inference(Arc::new(crate::machine::Counted { runner, budget: budget.clone() }))
            }
            _ => Step::Inference(Arc::new(runner)),
        };
        let tools: ToolOperation<Loaded> = ToolOperation::new().with_provider(self.tools.clone());
        let approval = ToolApprovalOperation::new(Arc::new(crate::approval::Policy {
            rules: self.config.rules.clone(),
            cwd: self.config.cwd.clone(),
            refuse: self.config.refuse_tools,
            tools: self.tools.clone(),
            bash: self.bash_approvals().clone(),
            folder_calls: self.tools.cx.folder_calls(),
            own: Some(self.tools.cx.clone()),
            reasons: self.ask_reasons.clone(),
            unattended: self.config.unattended.clone(),
            answered: {
                let silence = self.events.silence.clone();
                Box::new(move || silence.set(None))
            },
            declined: {
                let events = self.events.clone();
                Box::new(move |c| {
                    events.push([Event::Declined { id: c.id, name: c.name, input: c.input, parent: None }])
                })
            },
        }));
        let state = self.state.clone();
        let steering = self.events.steering.clone();
        let session = self.clone();
        let bound = verified.is_some();
        let take: crate::steer::Take = Arc::new(move || {
            if !bound && session.key_loader.is_some() && session.own_config().is_err() {
                return Vec::new();
            }
            let keys = session.redactor();
            let state = &mut *state.lock().unwrap();
            if state.selection_invalid || state.revert_pending {
                return Vec::new();
            }
            // A queued handover must pass through enter's destination check.
            let count = state.queue.iter().take_while(|p| p.own || session.config.child_shells.is_some()).count();
            let prompts: Vec<_> = state
                .queue
                .drain(..count)
                .map(|mut p| {
                    p.prompt.text = keys.text(&p.prompt.text).into_owned();
                    p
                })
                .collect();
            steering
                .lock()
                .unwrap()
                .extend(prompts.iter().map(|p| event::Unsent { id: p.id.clone(), text: p.prompt.text.clone() }));
            prompts
        });
        let this = self.clone();
        let news: crate::steer::News = Arc::new(move || {
            if verified.is_none() && this.key_loader.is_some() && !this.notice_key_ready_waiting() {
                let _ = this.client();
            }
            {
                let mut state = this.state.lock().unwrap();
                if std::mem::take(&mut state.answered) {
                    return None;
                }
            }
            // What it tells of is told once the message is in the conversation (`Shells::pending`);
            // stopped before that, it is told again.
            this.take_news_waiting(true, Delivery::Automatic)
        });
        // The date and the branch may have changed while the turn ran, as long as it ran: told
        // again after the message, where a message that starts a turn has its note.
        let (store, cwd) = (self.store.clone(), self.config.cwd.clone());
        let note_tools = self.tools.clone();
        let note: crate::steer::Note = Arc::new(move || {
            crate::runtime::waiting(|| crate::prompt::fresh_note(&store.snapshot(), &cwd, note_tools.plan_revision()))
        });
        let steps: Vec<Step<'static, Loaded, crate::store::Effect>> = vec![
            Step::Operation(Arc::new(ExitOnErrorOperation)),
            Step::Operation(Arc::new(approval)),
            Step::Operation(Arc::new(tools)),
            Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
            Step::Operation(Arc::new(command::Finish)),
            // The tab's sessions share the one limit.
            Step::Operation(Arc::new(crate::budget::Budget { calls: self.calls.clone() })),
            Step::Operation(Arc::new(crate::steer::Steer {
                take,
                note,
                news,
                wrapped: self.config.provider.is_none(),
            })),
            inference,
        ];
        let machine = StateMachine::new(steps, cancel.clone());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        {
            let mut queue = self.events.queue.lock().unwrap();
            queue.turn = Some(rx);
            queue.ids.clear();
        }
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
        let redact_retry = self.redactor();
        let retried = Arc::new(move |mut e: Event| {
            if let Event::Retry(r) = &mut e {
                r.error = redact_retry.debug_text(&r.error);
            }
            retried.push([e]);
        });
        oi_kit_provider_types::alive::listen(answer_goes_on);
        let settling = self.state.lock().unwrap().settling;
        let run = crate::retry::telling(retried, settling, machine.run(&self.store, &self.id, &emit));
        let ran = panics::caught(ANSWERING.scope(self.events.silence.clone(), run)).await;
        self.events.silence.set(None);
        drop(emit);
        drop(machine);
        let _ = forward.await;
        let (result, reset) = match ran {
            Ok(ran) => ran,
            Err(fault) => {
                self.settle_calls();
                return Some(End::Failed { kind: event::Failure::Other, message: fault.told(panics::TURN) });
            }
        };

        // Stopped only when nothing is left to want: an answer that could not be saved is a
        // failure, Stop or not, and the window is told that it is not in the conversation.
        if cancel.is_cancelled() && result.is_ok() && !self.store.has_unsaved_results() {
            return Some(End::Stopped);
        }
        if budget.denied.load(Ordering::Acquire) {
            return Some(End::TurnLimit);
        }
        match result {
            Ok(loaded) => {
                use oi_kit_agent::machine::MachineSession;
                let conversation = loaded.conversation()?;
                let asks = crate::approval::pending(conversation);
                if !asks.is_empty() {
                    let mut state = self.state.lock().unwrap();
                    if cancel.is_cancelled() {
                        return Some(End::Stopped);
                    }
                    state.asking = asks.iter().map(|a| a.id.clone()).collect();
                    state.recovered.clear();
                    state.deadlines = self.deadlines(&state.asking, std::time::Instant::now());
                    state.running = false;
                    state.cancel = None;
                    self.turn_done.notify_all();
                    // A sender observing the pause and a reader draining the asks see the same
                    // transition. A new turn cannot overtake the complete batch of asks.
                    self.events.queue_all(asks.into_iter().map(|a| Event::Ask {
                        id: a.id,
                        name: a.name,
                        input: a.input,
                    }));
                    drop(state);
                    self.watch_answers();
                    self.events.wake();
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

    #[test]
    fn title_skips_a_worker_notice_before_the_first_prompt() {
        let mut notice = Message::user().with_text("worker output");
        notice.metadata.set_operation_note("background", "ids", serde_json::json!(["worker"]));
        let c = Conversation::new_unvalidated([notice, Message::user().with_text("instruction")]);
        assert_eq!(first_prompt(&c).as_deref(), Some("instruction"));
    }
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

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cs-agent-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config_in(dir: &std::path::Path, model: &FakeModel) -> Config {
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.to_path_buf();
        config.claude_home = None;
        config
    }

    /// Waits for the turn's end and gives it.
    fn turn_end(s: &Session) -> End {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let events = s.drain();
            if let Some(end) =
                events.iter().find_map(|e| if let Event::Idle(end) = e { Some(end.clone()) } else { None })
            {
                return end;
            }
            assert!(Instant::now() < until, "the turn did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn no_news_skips_history_verification() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "sonnet");
        config.cwd = dir.path().to_owned();
        config.claude_home = None;
        config.wake = true;
        let session = Session::open_file("s", config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap();
        let inner = &session.inner;
        let checks = &inner.file.as_ref().unwrap().verification_calls;
        let before = checks.load(Ordering::Relaxed);
        {
            // A newly opened tab is quiet. Make sure admission alone would check its file.
            let mut state = inner.state.lock().unwrap();
            state.quiet = false;
            inner.wake_admission(&state).unwrap();
        }
        assert_eq!(checks.load(Ordering::Relaxed), before + 1);
        assert!(!inner.has_news());
        assert!(!session.will_wake_for_news());
        assert_eq!(checks.load(Ordering::Relaxed), before + 1);
    }

    /// What the undone turn's agents list late is refused as long as the turn is undone.
    #[test]
    fn a_failed_redo_leaves_the_turn_undone_for_its_late_work() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
        let config = config_in(dir.path(), &model);
        let s = Session::open_file("s", config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap();
        let id = s.send("Start");
        assert_eq!(turn_end(&s), End::Done);
        s.stage_undo(&id, false).unwrap();
        let undone = || s.inner.tools.context().shells.turn_is_undone(&id);
        assert!(undone());
        // A folder in the plan's place: it cannot be removed as a file.
        let plan = crate::undo::Undo::dir(&s.inner.undo).join("staged.json");
        std::fs::remove_file(&plan).unwrap();
        std::fs::create_dir(&plan).unwrap();
        s.redo(false).unwrap_err();
        assert!(s.staged().is_some() && undone());
        std::fs::remove_dir(&plan).unwrap();
        s.redo(false).unwrap();
        assert!(s.staged().is_none() && !undone());
    }

    #[test]
    fn a_failed_stage_wakes_the_job_that_finished_during_it() {
        let dir = tempfile::tempdir().unwrap();
        let reply = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
        let model = FakeModel::start(vec![reply(), reply()]);
        let mut config = config_in(dir.path(), &model);
        config.wake = true;
        config.gather_delay = Some(Duration::from_millis(10));
        let s = Arc::new(Session::open_file("s", config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap());
        let id = s.send("Start");
        assert_eq!(turn_end(&s), End::Done);
        let undo = &s.inner.undo;
        std::fs::create_dir_all(crate::undo::Undo::dir(undo).join("staged.json")).unwrap();
        let edits = undo.edits.lock().unwrap();
        let worker = s.clone();
        let stage = std::thread::spawn(move || worker.stage_undo(&id, false));
        let deadline = Instant::now() + Duration::from_secs(10);
        let wait = |what: &str, until: &dyn Fn() -> bool| {
            while !until() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait("worker reserved", &|| s.inner.state.lock().unwrap().reverting);
        s.inner.tools.context().shells.add_call(
            "",
            ("w".into(), "result".into(), serde_json::json!({"job":"during-undo"})),
            0,
            CancellationToken::new(),
            |_| async { ("REPORT_during_undo".into(), false) },
        );
        wait("report refused", &|| s.waiting_reports().is_some());
        drop(edits);
        assert!(stage.join().unwrap().is_err());
        wait("wake after failure", &|| model.model_requests().len() == 2);
        assert_eq!(turn_end(&s), End::Done);
        assert!(model.model_requests()[1].json().to_string().contains("REPORT_during_undo"));
        assert!(!s.has_pending_news());
    }

    /// Every end of a turn says whether everything the turn streamed is in the stored conversation:
    /// a whole turn's answer is.
    #[test]
    fn a_whole_turn_says_its_answer_is_saved() {
        let dir = temp_dir("saved");
        let model = FakeModel::start(vec![fake::anthropic_turn(&["Whole."], &[], Tokens::default())]);
        let s = Session::open_file("s", config_in(&dir, &model), &dir.join("s.jsonl"), Arc::new(|| ())).unwrap();
        s.send("Say it whole");
        assert!(matches!(turn_end(&s), End::Done));
        assert!(s.streamed_was_saved(), "the answer is in the conversation");
        assert!(s.unstored(&["msg_01fake".into()]).is_empty(), "the streamed message is stored");
        assert_eq!(s.unstored(&["msg_none".into()]), ["msg_none"], "an id the conversation never held");
        assert_eq!(s.last_stored_id().as_deref(), Some("msg_01fake"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A turn stopped while its answer cannot be saved: it fails, it does not say Stopped, and the
    /// window hears that the answer is not in the conversation.
    #[test]
    fn a_stopped_turn_whose_answer_cannot_be_saved_fails_and_says_the_answer_is_not_saved() {
        let dir = temp_dir("stopped-unsaved");
        // An answer in slow pieces, so that Stop comes while it streams.
        let Reply::Sse(chunks) = fake::anthropic_turn(&["One ", "two ", "three ", "four"], &[], Tokens::default())
        else {
            panic!("a stream")
        };
        let slow = chunks
            .into_iter()
            .map(|(delay, event)| {
                (if event.contains("text_delta") { Duration::from_millis(150) } else { delay }, event)
            })
            .collect();
        let model = FakeModel::start(vec![Reply::Sse(slow)]);
        let s = Session::open_file("s", config_in(&dir, &model), &dir.join("s.jsonl"), Arc::new(|| ())).unwrap();
        *s.inner.file.as_ref().unwrap().broken.lock().unwrap() = Some("One ".into());
        s.send("Count");
        // Stop once a piece is on its way.
        let until = Instant::now() + Duration::from_secs(20);
        let mut streamed = Vec::new();
        while streamed.is_empty() {
            streamed.extend(s.drain().into_iter().filter(|e| matches!(e, Event::Text { .. })));
            assert!(Instant::now() < until, "nothing streamed");
            std::thread::sleep(Duration::from_millis(5));
        }
        s.stop();
        let end = turn_end(&s);
        assert!(matches!(&end, End::Failed { message, .. } if message.contains("the disk is full")), "{end:?}");
        assert!(!s.streamed_was_saved(), "the answer is not in the conversation");
        assert_eq!(s.unstored(&["msg_01fake".into()]), ["msg_01fake"]);
        assert!(!s.is_running());
        let _ = std::fs::remove_dir_all(dir);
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
        let live = s.conversation();
        assert!(!s.is_running());
        drop(s);
        let (_, resumed) = History::open(&dir.join("s.jsonl"), "s", &dir, "sonnet", Default::default()).unwrap();
        assert_eq!(live.messages(), resumed.messages());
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
        assert!(
            s.shown().iter().any(|shown| matches!(
                &shown.kind,
                crate::shown::ShownKind::Tool { id, result: Some((text, false)), .. }
                    if id == "command" && text.contains("completed-tool")
            )),
            "{:?}",
            s.shown()
        );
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
        assert!(old.reopen_file(invalid, wake.clone(), None).is_err());
        assert!(old.writer_status().is_ok() && reader.prepare_action().is_err());
        config.model = "second".into();
        let new = old.reopen_file(config, wake, None).unwrap();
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
    fn a_fork_does_not_share_what_was_allowed_for_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![fake::anthropic_turn(&["Hi."], &[], Tokens::default())]);
        let wake: Wake = Arc::new(|| ());
        let s = Session::open("s", config_in(dir.path(), &model), Conversation::empty(), wake.clone()).unwrap();
        s.send("Hello");
        turn_end(&s);
        let prompt = s.shown().into_iter().find_map(|item| match item.kind {
            crate::shown::ShownKind::Prompt(_) => item.message_id,
            _ => None,
        });
        let fork = s.fork_preview("fork".into(), &prompt.unwrap(), wake).unwrap();
        let shared = |s: &Session| s.inner.config.session_approvals.clone().unwrap();
        assert!(!Arc::ptr_eq(&shared(&s), &shared(&fork)));
    }

    #[test]
    fn a_card_that_comes_while_the_reasons_are_renewed_keeps_its_repository_warning() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(Vec::new());
        let s = Session::open("s", config_in(dir.path(), &model), Conversation::empty(), Arc::new(|| ())).unwrap();
        s.refresh_ask_reasons_after(|| {
            // As the approval step does it for a Git call.
            let unknown = crate::sandbox::trust::Unknown { not_whole: Some("too deep".into()), ..Default::default() };
            s.inner.bash_approvals().held().git.insert("new".into(), unknown);
            s.inner.ask_reasons.lock().unwrap().insert("new".into(), "repositories".into());
        });
        assert_eq!(s.ask_reason("new").as_deref(), Some("repositories"));
    }

    #[test]
    fn model_replacement_keeps_session_command_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let model = FakeModel::start(Vec::new());
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "first");
        config.cwd = dir.path().to_path_buf();
        config.claude_home = None;
        let wake: Wake = Arc::new(|| ());
        let old = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        let mut rules = crate::rules::Rules::default();
        rules.auto = true;
        let scope = |command: &str, outside: bool| {
            let input = serde_json::json!({"command": command, "outside_sandbox": outside});
            crate::bash_approval::Scope::new(&config.cwd, &rules, &input).unwrap()
        };
        {
            let mut approvals = old.inner.bash_approvals().held();
            approvals.remember(scope("windows-ci --wait test", true), &rules);
            approvals.remember(scope("echo exact", false), &rules);
        }
        let mut switched = config.clone();
        switched.model = "second".into();
        let new = old.reopen_file(switched, wake, None).unwrap();
        let approvals = new.inner.bash_approvals().held();
        assert!(approvals.is_remembered(&scope("windows-ci status", true), &rules), "the prefix");
        assert!(approvals.is_remembered(&scope("echo exact", false), &rules), "the exact command");
        assert!(!approvals.is_remembered(&scope("linux-ci status", true), &rules));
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
        let rebuilt = old.reopen_file(config.clone(), wake.clone(), None).unwrap();
        rebuilt.history_file().unwrap().set_title(first).unwrap();
        config.model = "second".into();
        config.api_key = Secret::new(second);
        let switched = rebuilt.reopen_file(config, wake, None).unwrap();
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
                let confirmed = reader.undo_boundary();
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
                    if undo == confirmed.as_ref().map(|confirmed| &confirmed.staged) {
                        Ok(())
                    } else {
                        Err("confirm again".into())
                    }
                };
                let error = match action {
                    Action::Send => {
                        reader.send("Wait for review.");
                        assert_eq!(told(&reader, 1), ["unsent Wait for review.", "idle failed"]);
                        let reason = reader.prepare_action().unwrap();
                        assert!(!reason);
                        String::new()
                    }
                    Action::ConfirmUndo => {
                        reader.try_send("Wait for review.", confirmed.as_ref()).unwrap_err().to_string()
                    }
                    Action::Redo => reader.redo_if(false, validate).unwrap_err(),
                    Action::Compact => reader.compact("A summary.", version).unwrap_err(),
                    Action::Handover => reader.prepare_history_read().unwrap_err(),
                    Action::Switch => reader.reopen_file(config, wake, None).err().unwrap().to_string(),
                    Action::StageUndo => reader.stage_undo("one", false).unwrap_err(),
                };
                assert!(matches!(action, Action::Send) || error.contains("changed"), "{action:?}: {error}");
                if matches!(action, Action::ConfirmUndo) {
                    assert!(matches!(
                        reader.try_send("Still waiting for review.", confirmed.as_ref()),
                        Err(ActionError::Changed(_))
                    ));
                }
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

#[cfg(test)]
mod child_costs;
mod keys;
mod panel;
mod reload;
mod unanswered;

#[cfg(test)]
mod tab_tests {
    use super::*;

    #[test]
    fn opening_a_tab_defers_building_the_provider_client() {
        let mut config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::new(""), "model");
        config.system_prompt = "Test".into();
        config.claude_home = None;
        let session = Session::open_tab("tab".into(), config, None, Arc::new(|| {}), None).unwrap();
        assert!(session.inner.keys.lock().unwrap().client.is_none());
    }

    #[test]
    fn a_hidden_anchor_stays_at_its_original_visible_boundary() {
        let mut config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::default(), "model");
        config.claude_home = None;
        let mut history = Conversation::empty();
        for id in ["first", "hidden", "later"] {
            let mut m = Message::user().with_text(id);
            m.id = Some(id.into());
            m.metadata.user_visible = id != "hidden";
            history.push(m);
        }
        let s = Session::open("anchor", config, history, Arc::new(|| {})).unwrap();
        s.keep_unsaved(
            vec![crate::unsaved::Unsaved {
                id: "lost".into(),
                anchor: "hidden".into(),
                text: "piece".into(),
                thought: false,
            }],
            "notice".into(),
        );
        assert_eq!(s.unsaved().0[0].anchor, "first");
    }

    #[test]
    fn a_fork_leaves_masked_unsaved_pieces_with_the_original_session() {
        let mut config =
            Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::new("fixture-original"), "model");
        config.claude_home = None;
        config.system_prompt = "fixture".into();
        let mut history = Conversation::empty();
        history.push(Message::user().with_text("anchor").with_generated_id_if_missing());
        history.push(Message::user().with_text("fork").with_generated_id_if_missing());
        let session = Session::open("source", config, history, Arc::new(|| {})).unwrap();
        let prompt = session.last_stored_id().unwrap();
        let anchor = session.conversation().messages()[0].id.clone().unwrap();
        session.keep_unsaved(
            vec![crate::unsaved::Unsaved {
                id: "lost".into(),
                anchor,
                text: "fixture-original fixture-later".into(),
                thought: false,
            }],
            "fixture-original fixture-later".into(),
        );
        session.keep_out(&crate::redact::Redactor::new(&crate::Secret::new("fixture-later")));
        let fork = session.fork_preview("fork".into(), &prompt, Arc::new(|| {})).unwrap();
        assert!(!fork.has_unsaved());
        let (pieces, notice) = session.unsaved();
        assert_eq!(pieces[0].text, "[key removed] [key removed]");
        assert_eq!(notice.as_deref(), Some(pieces[0].text.as_str()));
        assert!(session.inner.unsaved.lock().unwrap().notice().unwrap().ends_with("fixture-later"));
    }

    #[test]
    fn child_client_observes_a_change_even_when_parent_consumes_the_flag() {
        let mut config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::default(), "model");
        config.claude_home = None;
        let load: KeyLoader = Arc::new(|| Ok(crate::Secret::new("original-fixture")));
        let parent = Session::open_tab("parent".into(), config, None, Arc::new(|| {}), Some(load.clone())).unwrap();
        let mut child_config = parent.reviewer();
        child_config.child = true;
        let child = Session::open_tab("child".into(), child_config, None, Arc::new(|| {}), Some(load)).unwrap();
        let first = child.inner.client().unwrap();
        parent.protect_key(&crate::Secret::new("replacement-fixture"));
        parent.key_change_flag().store(true, Ordering::Release);
        parent.inner.client().unwrap();
        assert_eq!(child.mask_text("replacement-fixture"), "[key removed]");
        assert!(!Arc::ptr_eq(&first, &child.inner.client().unwrap()));
    }

    #[test]
    fn handover_detects_a_key_change_consumed_by_a_task() {
        let mut config = Config::new(crate::Format::OpenAi, "http://localhost", crate::Secret::default(), "model");
        config.claude_home = None;
        let load: KeyLoader = Arc::new(|| Ok(crate::Secret::new("original-fixture")));
        let parent = Session::open_tab("parent".into(), config, None, Arc::new(|| {}), Some(load.clone())).unwrap();
        let mut child_config = parent.reviewer();
        child_config.child = true;
        let child = Session::open_tab("child".into(), child_config, None, Arc::new(|| {}), Some(load)).unwrap();
        let destination = parent.inner.own_config().unwrap();
        let capture = parent.inner.handover_capture(&destination).unwrap();
        assert!(parent.inner.current_handover(&capture).is_ok());
        parent.key_change_flag().store(true, Ordering::Release);
        child.inner.client().unwrap();
        assert!(!parent.key_change_flag().load(Ordering::Acquire));
        assert!(parent.loaded_config().is_none());
        assert!(parent.inner.current_handover(&capture).is_err());
        assert!(parent.inner.handover_capture(&destination).is_err());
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
        let mut preview = "before fixture-0 after fixture-1".to_owned();
        session.inner.tools.context().command_output.redact(&mut preview);
        assert_eq!(preview, "before ********* after *********");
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

#[cfg(test)]
mod instruction_startup_tests {
    use super::*;
    use crate::instructions::{self, Global, Note, NoteKind, PROJECT_LIMIT};

    /// A tab in `work`, with nothing of the user's: `global` is the file it reads, when any.
    fn tab_config(work: &std::path::Path, global: Global) -> Config {
        let mut config = Config::new(crate::Format::Anthropic, "http://localhost", Default::default(), "test");
        config.cwd = work.to_path_buf();
        config.own_folder = None;
        config.claude_home = None;
        config.global = global;
        config
    }

    /// The project's files as a session reads them, for the tests that stall another part.
    fn project(config: &Config, cx: &Context, read: Option<instructions::GlobalRead>) -> instructions::Loaded {
        instructions::load_project(cx, &config.cwd, read.as_ref())
    }

    fn read_global(_: &Config, cx: &Context, path: &std::path::Path) -> instructions::GlobalRead {
        instructions::read_global(cx, path)
    }

    /// The session's context, counting how often the user's folders are looked up.
    fn counting(lookups: &Arc<std::sync::atomic::AtomicUsize>) -> ContextOf {
        let lookups = lookups.clone();
        Arc::new(move |config, global, resolved| {
            if resolved {
                lookups.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            instruction_context(config, global, resolved)
        })
    }

    #[test]
    fn a_stalled_global_read_is_abandoned_and_project_instructions_are_kept() {
        let work = std::env::temp_dir().join(format!("cs-preparing-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("AGENTS.md"), "Project fixture.").unwrap();
        let global = work.join("slow.md");
        let config = tab_config(&work, Global::File(global.clone()));
        let (release, blocked) = std::sync::mpsc::channel();
        let (_, loaded) = prepare_with(
            &config,
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(3),
            Arc::new(instruction_context),
            move |_, _, _| {
                let _ = blocked.recv();
                Default::default()
            },
            project,
            |_, _, _| Default::default(),
        );
        release.send(()).unwrap();
        assert_eq!(loaded.notes, [Note { path: global, size: 0, kind: NoteKind::TimedOut }]);
        assert!(loaded.global.is_empty() && loaded.project.contains("Project fixture."));
        std::fs::remove_dir_all(work).unwrap();
    }

    /// The user's folders and the global file are looked up once. A path that does not answer in
    /// the global part's time is not touched again: the project's files are read on their own time,
    /// with what was resolved (here nothing), and so is a session left without them.
    #[test]
    fn a_global_path_that_does_not_answer_is_not_asked_again_and_the_project_is_kept() {
        use std::sync::atomic::Ordering;
        let work = std::env::temp_dir().join(format!("cs-preparing-unanswered-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("AGENTS.md"), "Project fixture.").unwrap();
        let global = work.join("global.md");
        std::fs::write(&global, "Global fixture.").unwrap();
        let config = tab_config(&work, Global::File(global.clone()));
        let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (release, blocked) = std::sync::mpsc::channel();
        let (entered, worker_entered) = std::sync::mpsc::channel();
        let (cx, loaded) = prepare_with(
            &config,
            std::time::Duration::from_millis(20),
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(3),
            counting(&lookups),
            move |_, _, _| {
                let _ = entered.send(());
                let _ = blocked.recv();
                Default::default()
            },
            project,
            |_, _, _| Default::default(),
        );
        worker_entered.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(lookups.load(Ordering::SeqCst), 1, "looked up once: what did not answer is not asked again");
        release.send(()).unwrap();
        assert!(cx.cwd == work, "the session has a context");
        assert_eq!(loaded.notes, [Note { path: global, size: 0, kind: NoteKind::TimedOut }]);
        assert!(loaded.global.is_empty());
        assert!(loaded.project.contains("Project fixture."), "the project's instructions are kept");
        std::fs::remove_dir_all(work).unwrap();
    }

    /// The limit on the global file does not cover the walk through the project's folders: a slow
    /// project keeps the instructions that were read, and is said of on its own. The session it
    /// leaves keeps the folders as they were looked up, without looking them up again.
    #[test]
    fn a_slow_project_keeps_the_global_instructions_and_is_said_on_its_own() {
        use std::sync::atomic::Ordering;
        let work = std::env::temp_dir().join(format!("cs-preparing-project-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&work).unwrap();
        let global = work.join("global.md");
        std::fs::write(&global, "Global fixture.").unwrap();
        let config = tab_config(&work, Global::File(global.clone()));
        let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (release, blocked) = std::sync::mpsc::channel();
        let (cx, loaded) = prepare_with(
            &config,
            std::time::Duration::from_secs(3),
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(3),
            counting(&lookups),
            read_global,
            move |_, _, _| {
                let _ = blocked.recv();
                unreachable!("abandoned")
            },
            |_, _, _| Default::default(),
        );
        release.send(()).unwrap();
        assert_eq!(
            lookups.load(Ordering::SeqCst),
            1,
            "the session left without the project's files looks nothing up again"
        );
        assert!(cx.cwd == work);
        assert!(cx.open_load(&global, Some(&work)).unwrap().is_some(), "the folders as they were looked up");
        assert!(loaded.global.contains("Global fixture."), "{}", loaded.global);
        assert!(loaded.project.is_empty());
        assert_eq!(loaded.notes, [Note { path: work.clone(), size: 0, kind: NoteKind::ProjectTimedOut }]);
        assert_eq!(
            loaded.notes[0].text(),
            format!(
                "Project instructions took too long to read. This session continues without them. {}",
                work.display()
            )
        );
        std::fs::remove_dir_all(work).unwrap();
    }

    /// With no global file the project's files still have their own limit.
    #[test]
    fn without_a_global_file_a_slow_project_is_said_on_its_own() {
        let work = std::env::temp_dir().join(format!("cs-preparing-none-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&work).unwrap();
        let config = tab_config(&work, Global::None);
        let (release, blocked) = std::sync::mpsc::channel();
        let (_, loaded) = prepare_with(
            &config,
            std::time::Duration::from_secs(3),
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(3),
            Arc::new(instruction_context),
            read_global,
            move |_, _, _| {
                let _ = blocked.recv();
                unreachable!("abandoned")
            },
            |_, _, _| Default::default(),
        );
        release.send(()).unwrap();
        assert_eq!(loaded.notes, [Note { path: work.clone(), size: 0, kind: NoteKind::ProjectTimedOut }]);
        std::fs::remove_dir_all(work).unwrap();
    }

    /// Project memory has its own time limit after project instructions finish: a stalled or slow
    /// memory check omits only memory and preserves both global and project instructions.
    #[test]
    fn a_slow_memory_read_keeps_global_and_project_instructions() {
        let root = std::env::temp_dir().join(format!("cs-preparing-memory-{}", uuid::Uuid::new_v4()));
        let work = root.join("work");
        let home = root.join("home");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(work.join("AGENTS.md"), "Project fixture.").unwrap();
        let global = work.join("global.md");
        std::fs::write(&global, "Global fixture.").unwrap();
        let mut config = tab_config(&work, Global::File(global));
        config.claude_home = Some(home.clone());
        let (release, blocked) = std::sync::mpsc::channel();
        let (_, loaded) = prepare_with(
            &config,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(3),
            std::time::Duration::ZERO,
            Arc::new(instruction_context),
            read_global,
            project,
            move |_, _, _| {
                let _ = blocked.recv();
                unreachable!("abandoned")
            },
        );
        release.send(()).unwrap();
        let expected_path = instructions::memory_file(&work, &home).unwrap();
        assert!(loaded.global.contains("Global fixture."), "global instructions must survive memory timeout");
        assert!(loaded.project.contains("Project fixture."), "project instructions must survive memory timeout");
        assert_eq!(loaded.notes, [Note { path: expected_path.clone(), size: 0, kind: NoteKind::MemoryTimedOut }]);
        assert_eq!(
            loaded.notes[0].text(),
            format!(
                "Project memory took too long to read. This session continues without it. {}",
                expected_path.display()
            )
        );
        assert!(instructions::key_comes_and_goes(&loaded.notes[0].key()));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A file left out, then read, then left out again: said again, as it was the first time.
    #[test]
    fn a_file_left_out_again_after_it_fitted_is_said_again() {
        let dir = std::env::temp_dir().join(format!("cs-told-again-{}", uuid::Uuid::new_v4()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let top = dir.join("AGENTS.md");
        let big = work.join("AGENTS.md");
        std::fs::write(&top, "Top rules.").unwrap();
        let config = tab_config(&work, Global::None);
        let file = dir.join("s.jsonl");
        let wake: Wake = Arc::new(|| {});
        let open = || Session::open_file("s", config.clone(), &file, wake.clone()).unwrap();
        let left_out = || Note { path: top.clone(), size: 10, kind: NoteKind::LeftOut(PROJECT_LIMIT) };
        let cut = || Note { path: big.clone(), size: 2 * PROJECT_LIMIT as u64, kind: NoteKind::Cut(PROJECT_LIMIT) };

        std::fs::write(&big, "x".repeat(2 * PROJECT_LIMIT)).unwrap();
        let s = open();
        assert_eq!(s.take_instruction_notes(), [cut(), left_out()], "the first time");
        assert!(s.take_instruction_notes().is_empty(), "once");
        drop(s);
        // Everything fits now: nothing to say.
        std::fs::write(&big, "Fits now.").unwrap();
        let s = open();
        assert_eq!(s.take_instruction_notes(), []);
        drop(s);
        // Over the limit again: said again, also after the session was saved and reopened.
        std::fs::write(&big, "x".repeat(2 * PROJECT_LIMIT)).unwrap();
        let s = open();
        assert_eq!(s.take_instruction_notes(), [cut(), left_out()], "left out again");
        assert!(s.take_instruction_notes().is_empty(), "and once only");
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Not found and not readable are said once as long as it stays so, and again once the file
    /// was read well in between.
    #[test]
    fn a_file_missing_again_after_it_was_read_is_said_again() {
        let dir = std::env::temp_dir().join(format!("cs-told-missing-{}", uuid::Uuid::new_v4()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let file = dir.join("global.md");
        let config = tab_config(&work, Global::File(file.clone()));
        let history = dir.join("s.jsonl");
        let wake: Wake = Arc::new(|| {});
        let open = || Session::open_file("s", config.clone(), &history, wake.clone()).unwrap();
        let notes = |s: &Session| s.take_instruction_notes();
        let said = |kind| Note { path: file.clone(), size: 0, kind };

        // Not there: said once.
        let s = open();
        assert_eq!(notes(&s), [said(NoteKind::Missing)]);
        assert!(notes(&s).is_empty());
        drop(s);
        // There again, and read: nothing to say, and what was said of it is forgotten.
        std::fs::write(&file, "Global rules.").unwrap();
        let s = open();
        assert_eq!(notes(&s), []);
        assert!(s.inner.file.as_ref().unwrap().told_keys().is_empty(), "read well: its notices are cleared");
        drop(s);
        // Gone again: said again, as it was the first time.
        std::fs::remove_file(&file).unwrap();
        let s = open();
        assert_eq!(notes(&s), [said(NoteKind::Missing)], "missing again");
        assert!(notes(&s).is_empty(), "and once only");
        drop(s);
        // A folder in its place cannot be read: said, then forgotten once the file reads, then said again.
        std::fs::create_dir(&file).unwrap();
        let s = open();
        assert_eq!(notes(&s), [said(NoteKind::Unreadable)]);
        drop(s);
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, "Global rules.").unwrap();
        let s = open();
        assert_eq!(notes(&s), []);
        drop(s);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let s = open();
        assert_eq!(notes(&s), [said(NoteKind::Unreadable)], "unreadable again");
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Worker-thread notice saving must wait for brief `keys` mutex contention (such as a
    /// concurrent side question or title lookup) instead of treating `WouldBlock` as a key change.
    #[test]
    fn background_wake_waits_for_keys_mutex_instead_of_silencing_session() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("cs-keys-contend-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let history = dir.join("s.jsonl");
        let mut config = Config::new(crate::Format::Anthropic, "http://127.0.0.1:1", crate::Secret::new(""), "sonnet");
        config.cwd = dir.clone();
        config.system_prompt = "Test".into();
        config.claude_home = None;
        config.wake = true;
        let loader: crate::KeyLoader = Arc::new(|| Ok(crate::Secret::new("sk-ant-test-key-1234567890")));
        let session = Session::open_tab("s".into(), config, Some(&history), Arc::new(|| {}), Some(loader))
            .expect("open deferred session");
        // Resolve the key once so `keys.now` is populated and current.
        let _ = session.inner.own_config().expect("load key");
        // Seed a completed background job whose notice is pending delivery.
        let cancel = CancellationToken::new();
        let _id = session.inner.tools.context().shells.add_call(
            "",
            ("w".into(), "result".into(), serde_json::json!({"job": "contended"})),
            0,
            cancel,
            |_| async { ("REPORT_contended".into(), false) },
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.shells().iter().all(|s| s.ended.is_none()) {
            assert!(std::time::Instant::now() < deadline, "test call did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Hold `keys` from another thread briefly while `save_news_waiting()` runs.
        let guard = session.inner.keys.lock().unwrap();
        let inner = session.inner.clone();
        let handle = std::thread::spawn(move || inner.save_news_waiting());
        std::thread::sleep(Duration::from_millis(30));
        drop(guard);

        handle.join().unwrap().expect("save_news_waiting must succeed");
        assert!(
            session.inner.store.delivery().get().unwrap().last_notice,
            "worker-thread save_news_waiting must wait for keys mutex and save the pending notice"
        );
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
