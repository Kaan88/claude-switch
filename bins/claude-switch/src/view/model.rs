//! Asynchronous session reader. The selected conversation uses stable item IDs
//! until `generation` changes. Agents and tasks always describe the root.
mod file_refs;
mod memory_files;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

use claude_switch_core::transcript::{
    AgentEnd, Changes, EndSource, Item, ItemId, ItemKind, NoticeKind, Picture, Reader, Subagent, Task, TaskStatus,
    ToolState,
};
use mdshared_text::image::Image;
use mdshared_ui::thumbs::MemoryCache;

use super::agent_status::{Listed, Status};
use super::links::{self, Files, NamedFile, ShellLogs};
use super::{
    documents::{self, Document},
    outputs::{self, Output},
};
use claude_switch_core::transcript::{BackgroundShell, Launched, McpTask, ShellStatus, WorkflowRun};

const CHUNK: usize = 256 * 1024;
/// Large API request records can otherwise push an in-place handover's first prompt out of
/// the initial tail before the Read tool call arrives.
const HANDOVER_CHUNK: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub enum Source {
    File(PathBuf),
    Predicted(PathBuf),
    Demo(PathBuf),
    /// `beside`: the project folder of the transcript this pane followed from, when it is not
    /// `cwd`'s, looked in as well (`Source::follow`).
    Discover {
        config: PathBuf,
        cwd: PathBuf,
        started: SystemTime,
        verified: Arc<std::sync::OnceLock<String>>,
        beside: Option<PathBuf>,
    },
}

/// What a session ID's transcript looks like on disk for a [`Source::Discover`] pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Probe {
    /// The file exists, is new enough and records the tab's folder.
    Found(PathBuf),
    /// No file with that name yet: Claude Code writes it with the session's first prompt.
    Missing(PathBuf),
    /// Anything else: an invalid ID, an old or foreign file, or a read error.
    Rejected,
}

impl Source {
    /// A pane that follows `id` for the same process: an existing transcript of any age (`/resume`)
    /// or one the CLI has yet to write (`/clear`). `None` when this source has no project folder.
    ///
    /// Claude Code writes a new session's transcript in the project folder of the folder it runs
    /// in (`cwd`, the tab's). A resumed session's own transcript may be in another one: the
    /// session's records name the folder Claude last worked in, a subfolder of the one it was
    /// started in, and the tab was started there (owner, 2026-12-07: "turkish english sfera" in
    /// `Documents\Sfera`, the tab in `Documents\Sfera\1031774`; refusing to follow left three
    /// in-place handovers on an empty session). Both folders are looked in.
    pub(super) fn follow(&self, cwd: &Path, id: &str) -> Option<Self> {
        let (config, beside) = match self {
            Self::Discover { config, beside, .. } => (config.clone(), beside.clone()),
            Self::File(path) | Self::Predicted(path) => {
                let dir = path.parent()?;
                let projects = dir.parent()?;
                if projects.file_name().is_none_or(|name| name != "projects") {
                    return None;
                }
                let config = projects.parent()?.to_owned();
                let beside = (project(&config, cwd) != dir).then(|| dir.to_owned());
                (config, beside)
            }
            Self::Demo(_) => return None,
        };
        let verified = Arc::new(std::sync::OnceLock::new());
        verified.set(id.to_owned()).ok()?;
        Some(Self::Discover { config, cwd: cwd.to_owned(), started: SystemTime::UNIX_EPOCH, verified, beside })
    }

    pub(super) fn probe(&self, id: &str) -> Probe {
        match self {
            Self::Discover { config, cwd, started, beside, .. } => {
                match (probe(&project(config, cwd), cwd, *started, id), beside) {
                    // Not in the tab's folder's project: the one followed from may have it.
                    (Probe::Missing(path), Some(dir)) => match discover_beside(dir, *started, id) {
                        Ok(Some(found)) => Probe::Found(found),
                        Ok(None) => Probe::Missing(path),
                        Err(_) => Probe::Rejected,
                    },
                    (probe, _) => probe,
                }
            }
            Self::Predicted(path) => match fs::metadata(path) {
                Ok(meta) if meta.is_file() => Probe::Found(path.clone()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Probe::Missing(path.clone()),
                _ => Probe::Rejected,
            },
            Self::File(path) | Self::Demo(path) => Probe::Found(path.clone()),
        }
    }

    /// Pins `id` as this pane's session when nothing is pinned yet. False when another is.
    pub(super) fn pin(&self, id: &str) -> bool {
        match self {
            Self::Discover { verified, .. } => verified.get_or_init(|| id.to_owned()).eq_ignore_ascii_case(id),
            Self::File(_) | Self::Predicted(_) | Self::Demo(_) => true,
        }
    }

    pub fn find_file(&self) -> Option<PathBuf> {
        match self {
            Self::File(path) | Self::Predicted(path) | Self::Demo(path) => Some(path.clone()),
            Self::Discover { verified, .. } => self.locate(verified.get()?).ok().flatten(),
        }
    }
}

impl Source {
    /// A [`Source::Discover`]'s transcript of `id`: in the project folder of its `cwd`, else in
    /// the one it followed from (`beside`). `Ok(None)` while there is none yet.
    fn locate(&self, id: &str) -> io::Result<Option<PathBuf>> {
        let Self::Discover { config, cwd, started, beside, .. } = self else { return Ok(None) };
        if let Some(path) = discover(&project(config, cwd), cwd, *started, id)? {
            return Ok(Some(path));
        }
        match beside {
            Some(dir) => discover_beside(dir, *started, id),
            None => Ok(None),
        }
    }
}

/// `id`'s transcript in `dir`, the project folder of a transcript the pane followed from. Its
/// recorded folder is not compared with the tab's: that is the folder it was written for, and
/// `id` is the one the tab's own process named.
fn discover_beside(dir: &Path, started: SystemTime, id: &str) -> io::Result<Option<PathBuf>> {
    if claude_switch_core::launch::validate_session_id(id).is_err() {
        return Ok(None);
    }
    let path = dir.join(format!("{id}.jsonl"));
    match fs::symlink_metadata(&path) {
        Ok(meta) => Ok((meta.is_file() && meta.created()? >= started).then_some(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn project(config: &Path, cwd: &Path) -> PathBuf {
    config.join("projects").join(project_slug(cwd))
}

pub(crate) fn project_slug(cwd: &Path) -> String {
    crate::recent_folders::clean(cwd)
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn discover(dir: &Path, cwd: &Path, started: SystemTime, verified: &str) -> io::Result<Option<PathBuf>> {
    if claude_switch_core::launch::validate_session_id(verified).is_err() {
        return Ok(None);
    }
    let path = dir.join(format!("{verified}.jsonl"));
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok((meta.is_file() && meta.created()? >= started && super::discovery::cwd_matches(&path, cwd)).then_some(path))
}

fn probe(dir: &Path, cwd: &Path, started: SystemTime, id: &str) -> Probe {
    if claude_switch_core::launch::validate_session_id(id).is_err() {
        return Probe::Rejected;
    }
    let path = dir.join(format!("{id}.jsonl"));
    match discover(dir, cwd, started, id) {
        Ok(Some(path)) => Probe::Found(path),
        Ok(None) if matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound) => {
            Probe::Missing(path)
        }
        _ => Probe::Rejected,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Group {
    One(ItemId),
    Tools(Vec<ItemId>),
}

pub(super) fn group(items: &BTreeMap<ItemId, Item>) -> Vec<Group> {
    let mut groups = Vec::new();
    for (&id, item) in items {
        // A thought between tool calls stays in their group instead of splitting it.
        if matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Notice { kind: NoticeKind::Thought, .. }) {
            if let Some(Group::Tools(ids)) = groups.last_mut() {
                ids.push(id);
            } else {
                groups.push(Group::Tools(vec![id]));
            }
        } else {
            groups.push(Group::One(id));
        }
    }
    groups
}

#[derive(Clone, Copy, Debug)]
pub struct Follow(bool);
impl Default for Follow {
    fn default() -> Self {
        Self(true)
    }
}
impl Follow {
    pub fn scrolled(&mut self, offset: f32, max: f32) {
        self.0 = offset >= max - 1.0;
    }
    pub fn latest(&mut self) {
        self.0 = true;
    }
    pub fn pause(&mut self) {
        self.0 = false;
    }
    pub fn active(&self) -> bool {
        self.0
    }
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct Key {
    offset: u64,
    block: usize,
    index: usize,
    large: bool,
}
impl Key {
    fn new(id: ItemId, index: usize, large: bool) -> Self {
        Self { offset: id.offset, block: id.block, index, large }
    }
}

enum Command {
    Inherit(crate::auto_handover::MonitorSource),
    Poll,
    Earlier(u64),
    Select(Option<String>),
    Picture(u64, Key, Picture),
    Open(u64, Picture),
    /// Items of a conversation held in memory wait to be looked at (`memory_files::Links`).
    Items,
    ShellTail(u64, ItemId),
    /// The workflow runs whose agents are read (the ones expanded in the panel).
    Watch(BTreeSet<String>),
    /// The history before the tail, scanned for background work once the tail is delivered.
    HeadScan,
}

/// How far a transcript was read: where its whole records end, and how far its file was looked at
/// (past a record still being written).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Read {
    to: u64,
    through: u64,
}

#[derive(Default)]
struct Update {
    monitors_inherited: bool,
    /// The root conversation's shell rows while a subagent is selected: its running monitors
    /// still count for the goal and for sleep.
    root_shells: Option<Vec<BackgroundShell>>,
    reset: bool,
    items: Vec<(ItemId, Item)>,
    agents: Option<Vec<Subagent>>,
    tasks: Option<Vec<Task>>,
    earlier: bool,
    loaded_earlier: bool,
    agent: Option<String>,
    session: Option<String>,
    generation: u64,
    chat: claude_switch_core::transcript::ChatInfo,
    files: Vec<(ItemId, Files)>,
    outputs: Vec<(ItemId, Vec<Output>)>,
    shells: Option<Vec<BackgroundShell>>,
    mcp_tasks: Option<Vec<McpTask>>,
    launched: Option<Vec<Launched>>,
    workflows: Option<Vec<WorkflowRun>>,
    /// The writes of turns a rewind replaced, with their files, whenever the items are shown afresh.
    replaced: Option<Vec<(ItemId, Item, Files)>>,
    /// How far the root transcript was read (`Read`); `None` while a subagent's conversation is
    /// shown.
    read_to: Option<Read>,
}

enum Event {
    AwaitingTranscript(Vec<BackgroundShell>),
    /// The reader went on through records that change nothing shown: only how far it read.
    ReadTo(u64, Option<Read>),
    Update(Box<Update>),
    Picture(u64, Key, io::Result<Arc<Image>>),
    Markdown(u64, u64, io::Result<Document>),
    /// The files of a conversation held in memory whose links changed (`memory_files`).
    Files(u64, Vec<(ItemId, Files)>),
    ShellTail(u64, ItemId, Option<Vec<String>>),
    Error(Option<String>),
    /// A poll failed: the carried monitors may never settle (other commands' errors say nothing
    /// about them).
    PollFailed,
}

/// Why a file named here is not opened or read any more.
pub(super) const REFUSED: &str = "The change that allowed this file was undone.";

/// A click whose file is being checked. Another click, an undo or the end of the tab lets it go.
struct Opening(NamedFile, links::Click);

impl Drop for Opening {
    fn drop(&mut self) {
        self.1.let_go();
    }
}

/// What the task row can say about a recorded plan in this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskState {
    Pending,
    Running,
    Inactive,
    Completed,
}

impl TaskState {
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Pending => ("○", "Pending"),
            Self::Running => ("◉", "In progress"),
            Self::Inactive => ("○", "Last marked in progress"),
            Self::Completed => ("✓", "Completed"),
        }
    }
}

#[derive(Default)]
pub(super) struct RunningCounts {
    pub tasks: usize,
    /// Agents, MCP tasks and workflow runs each have one card.
    pub agents: usize,
    pub shells: usize,
    /// Included in the Shells badge, also shown separately on a waiting goal.
    pub monitors: usize,
    /// The root conversation's running monitors, whatever conversation is selected.
    pub root_monitors: usize,
}

impl RunningCounts {
    pub(super) fn commands(&self) -> usize {
        self.shells - self.monitors
    }
}

/// An agent as it was when the terminal's list showed its row in a state: its recorded end, its
/// newest record's time and its unanswered model call then, and when the row was seen so (Unix
/// ms). Record times, not the order the reader delivered them in, tell what is newer: a reader
/// that idled catches up later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSeen {
    end: Option<(AgentEnd, EndSource)>,
    activity: Option<i64>,
    request: Option<i64>,
    at: i64,
}

fn activity_ms(agent: &Subagent) -> Option<i64> {
    agent.last_activity_at.as_deref().and_then(claude_switch_core::transcript::timestamp_ms)
}

impl AgentSeen {
    fn of(agent: &Subagent, at: i64) -> Self {
        Self { end: agent.end, activity: activity_ms(agent), request: agent.request_ms, at }
    }

    /// An end recorded since the row turned Running: another kind, or the same kind once the
    /// agent wrote newer records (it ran again and ended again) and its own file shows no call or
    /// model request open. An old end the files still hold (a sidecar's mark, with no newer
    /// notification known) is no second end while the agent visibly works.
    fn ended_since(&self, agent: &Subagent) -> bool {
        let again = activity_ms(agent).is_some_and(|at| self.activity.is_none_or(|was| at > was))
            && !agent.tool_pending
            && agent.request_ms.is_none();
        agent.end.is_some() && (agent.end != self.end || again)
    }

    /// The agent recorded something after the stop was seen: a record or a model call that is
    /// new since then and dated later (one written before it and read late is no resumption, and
    /// one already there is none either, whatever its date says).
    fn active_since(&self, agent: &Subagent) -> bool {
        let later = |now: Option<i64>, was: Option<i64>| now.is_some_and(|at| at > self.at) && now != was;
        later(activity_ms(agent), self.activity) || later(agent.request_ms, self.request)
    }
}

pub struct Model {
    native_details: std::sync::Arc<claude_switch_core::transcript::Details>,
    dirty_outputs: BTreeSet<ItemId>,
    pub(super) awaiting_monitors: bool,
    pub(super) running: RunningCounts,
    pub items: BTreeMap<ItemId, Item>,
    pub groups: Vec<Group>,
    pub agents: Vec<Subagent>,
    /// An agent hit names an index in this roster. Status and unrelated transcript updates
    /// need a repaint but don't change the index's meaning.
    pub(super) agent_roster: u64,
    /// The agents the terminal's agent list shows, by id, as Chat last read it (only while the
    /// session runs in this tab).
    pub listed: BTreeMap<String, Listed>,
    /// Per agent the list shows, the agent as it was when its row took its state (`AgentSeen`):
    /// evidence newer than that outranks the row (`listed_state`). A row read again with the same
    /// state keeps it: other output redrawing the list is no newer evidence. `None` for an agent
    /// the transcript did not know yet.
    listed_seen: BTreeMap<String, Option<AgentSeen>>,
    /// Agents the list showed stopped, as they were then: once the row is cleared, the stop stands
    /// until the agent records something newer (a stop may leave no end mark, and an unanswered
    /// call must not make it Running again). Kept per session for the process's life (`Pane`).
    stopped_seen: BTreeMap<String, AgentSeen>,
    /// A model call sent before this time (Unix ms) is another process's: the tab's process
    /// attached to the session later, by `/resume` (`Pane::sync_parent`). Only that evidence is
    /// cut there; the background work a `/resume` carries keeps the process's start.
    request_floor: i64,
    parent: super::agent_status::Parent,
    pub tasks: Vec<Task>,
    pub agent: Option<String>,
    pub has_earlier: bool,
    pub earlier_version: u64,
    pub error: Option<String>,
    /// The reader has delivered the transcript at least once (it may hold nothing).
    pub loaded: bool,
    pub(super) missing_notice: Option<String>,
    pub revision: u64,
    pub generation: u64,
    /// Where the root transcript's records read so far end; `None` in memory and while a
    /// subagent's conversation is shown. Not a change to draw: it moves without a revision.
    read_to: Option<Read>,
    pub chat: claude_switch_core::transcript::ChatInfo,
    pub files: BTreeMap<ItemId, Files>,
    /// The root conversation's shell rows while a subagent is selected (`Update::root_shells`).
    pub(super) root_shells: Vec<BackgroundShell>,
    /// Writes and edits of turns a rewind replaced, with their files: the Files page keeps them,
    /// marked, as their changes may still be on disk.
    pub replaced: Vec<(ItemId, Item, Files)>,
    pub(super) outputs: BTreeMap<ItemId, Vec<Output>>,
    pub(super) output_list: Vec<Output>,
    pub(super) shells: Vec<BackgroundShell>,
    pub(super) mcp_tasks: Vec<McpTask>,
    pub(super) mcp_knowledge: super::chat::mcp_warning::Knowledge,
    /// The agents and workflows moved to the background, as the transcript records them.
    pub(super) launched: Vec<Launched>,
    /// The workflow runs, one row each: their agents are listed in the row and nowhere else.
    pub(super) workflows: Vec<WorkflowRun>,
    /// The runs asked of the worker to read the agents of.
    watched: BTreeSet<String>,
    shell_logs: ShellLogs,
    pub(super) shell_tails: BTreeMap<ItemId, Option<Vec<String>>>,
    tail_requested: BTreeSet<ItemId>,
    markdown_ticket: u64,
    markdown: Option<io::Result<Document>>,
    /// The file being read for the viewer.
    reading: Option<NamedFile>,
    /// The click whose file is being checked, to open it in its app or in Explorer.
    opening: Option<Opening>,
    /// How an answer from another thread gets here; `None` where no file is ever named.
    answers: Option<(mpsc::Sender<Event>, super::Wake)>,
    /// Some for a native pane, whose host opens child transcripts.
    pub(super) native_children: Option<Arc<Vec<crate::opencode_chat::panels::Child>>>,
    pub(super) native_message_ids: Arc<BTreeMap<u64, String>>,
    in_memory: bool,
    /// The links of a conversation in memory; `None` where there are none (an OpenCode chat).
    links: Option<memory_files::Links>,
    pub(super) streaming: BTreeSet<ItemId>,
    // Keep invisible parts out of grouping and newest-answer selection. A
    // pending prefix may need to reappear when only the stream status changes.
    hidden_replies: BTreeMap<ItemId, Item>,
    /// Each OpenCode reply's decision about Magic Context tags, for its text and stream state:
    /// kept with the reply and dropped with it, so a layout never decides an unchanged reply again.
    pub(super) tag_slots: BTreeMap<ItemId, std::rc::Rc<super::preview::tags::Slot>>,
    /// Set by `earlier()` on an in-memory model for its host (e.g. `OpenCodePane`) to take.
    earlier_requested: AtomicBool,
    session: Option<String>,
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Event>,
    polling: Arc<AtomicBool>,
    cache: MemoryCache<Key>,
    pub(super) picture_wake: Option<super::Wake>,
    inline_previews: HashMap<Key, super::chat::clipboard::worker::Task<Arc<Image>>>,
    requested: HashSet<Key>,
    /// Pictures that could not be shown, with the reason said under them.
    failed: HashMap<Key, &'static str>,
}

impl super::Pane {
    pub(crate) fn inherit_monitors(&mut self, source: crate::auto_handover::MonitorSource) {
        self.model.awaiting_monitors = self.model.tx.send(Command::Inherit(source)).is_ok();
    }
}

impl Model {
    pub fn new(source: Source, cwd: PathBuf, wake: impl Fn() + Send + 'static) -> Self {
        Self::after(source, cwd, 0, false, wake)
    }

    /// A reader whose generations continue after `generation`, so state keyed to an earlier
    /// reader's generation (selection, shells, recall) cannot match this one.
    pub fn after(
        source: Source,
        cwd: PathBuf,
        generation: u64,
        handover: bool,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let temp = if matches!(source, Source::Demo(_)) { cwd.clone() } else { std::env::temp_dir() };
        let shell_logs = ShellLogs::new(&temp, &cwd);
        let worker_logs = shell_logs.clone();
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let polling = Arc::new(AtomicBool::new(false));
        let queued = polling.clone();
        let wake = std::sync::Mutex::new(wake);
        let wake: super::Wake = Arc::new(move || (wake.lock().unwrap_or_else(|e| e.into_inner()))());
        let (answers, woken) = (events.clone(), wake.clone());
        std::thread::spawn(move || {
            let mut worker = Worker {
                source,
                cwd,
                initial_bytes: if handover { HANDOVER_CHUNK } else { CHUNK },
                root: None,
                child: None,
                session: None,
                generation,
                chat: Default::default(),
                refs: Default::default(),
                shells: Default::default(),
                root_shells: Default::default(),
                monitor_expiry: None,
                monitor_source: None,
                inherited_monitors: Default::default(),
                mcp_tasks: Default::default(),
                launched: Default::default(),
                workflows: Default::default(),
                watched: Default::default(),
                shell_logs: worker_logs,
                read_to: None,
            };
            let mut error = None;
            for command in commands {
                let poll = matches!(command, Command::Poll);
                if poll {
                    queued.store(false, Ordering::Release);
                }
                let result = worker.run(command);
                if poll && result.is_err() && events.send(Event::PollFailed).is_err() {
                    break;
                }
                let new_error = result.as_ref().err().map(ToString::to_string);
                let mut changed = false;
                if let Ok(Some(event)) = result {
                    if events.send(event).is_err() {
                        break;
                    }
                    changed = true;
                }
                // The tail is shown; the history before it is scanned for background work now
                // (up to 64 MB on a long session), and what it finds follows.
                if worker.root.as_ref().is_some_and(Reader::head_pending)
                    && let Ok(Some(event)) = worker.run(Command::HeadScan)
                {
                    if events.send(event).is_err() {
                        break;
                    }
                    changed = true;
                }
                if error != new_error {
                    error = new_error;
                    if events.send(Event::Error(error.clone())).is_err() {
                        break;
                    }
                    changed = true;
                }
                if changed {
                    woken();
                }
            }
        });
        Self {
            items: Default::default(),
            running: RunningCounts::default(),
            awaiting_monitors: false,
            groups: vec![],
            agents: vec![],
            agent_roster: 0,
            listed: BTreeMap::new(),
            listed_seen: BTreeMap::new(),
            stopped_seen: BTreeMap::new(),
            request_floor: i64::MIN,
            parent: Default::default(),
            tasks: vec![],
            agent: None,
            has_earlier: false,
            earlier_version: 0,
            error: None,
            loaded: false,
            missing_notice: None,
            revision: 0,
            generation,
            chat: Default::default(),
            files: Default::default(),
            replaced: Default::default(),
            outputs: Default::default(),
            output_list: Vec::new(),
            native_details: Default::default(),
            dirty_outputs: Default::default(),
            shells: Vec::new(),
            root_shells: Vec::new(),
            mcp_tasks: Vec::new(),
            mcp_knowledge: Default::default(),
            launched: Vec::new(),
            workflows: Vec::new(),
            watched: BTreeSet::new(),
            shell_logs,
            shell_tails: Default::default(),
            tail_requested: Default::default(),
            markdown_ticket: 0,
            markdown: None,
            reading: None,
            opening: None,
            answers: Some((answers, wake)),
            native_children: None,
            native_message_ids: Default::default(),
            in_memory: false,
            links: None,
            streaming: Default::default(),
            hidden_replies: Default::default(),
            tag_slots: Default::default(),
            earlier_requested: AtomicBool::new(false),
            session: None,
            tx,
            rx,
            polling,
            inline_previews: Default::default(),
            picture_wake: None,
            cache: MemoryCache::new(48 * 1024 * 1024),
            requested: Default::default(),
            failed: Default::default(),
            read_to: None,
        }
    }
    pub fn poll(&self) {
        if !self.polling.swap(true, Ordering::AcqRel) {
            let _ = self.tx.send(Command::Poll);
        }
    }
    pub fn collect(&mut self) -> bool {
        let mut changed = false;
        self.inline_previews.retain(|&key, task| {
            let Some(result) = task.take() else {
                return true;
            };
            changed = true;
            match result {
                Ok(im) => self.cache.insert(key, im),
                Err(error) => {
                    self.failed.insert(key, error);
                }
            }
            false
        });
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::AwaitingTranscript(rows) => {
                    self.awaiting_monitors = false;
                    if self.shells == rows {
                        continue;
                    }
                    self.shells = rows;
                    self.refresh_running_shells();
                    self.revision += 1;
                }
                Event::ReadTo(g, at) => {
                    if g == self.generation {
                        self.read_to = at;
                    }
                    continue;
                }
                Event::Update(u) => {
                    self.loaded = true;
                    self.read_to = u.read_to;
                    if u.monitors_inherited {
                        self.awaiting_monitors = false;
                    }
                    self.missing_notice = None;
                    if u.reset {
                        self.items.clear();
                        self.files.clear();
                        self.outputs.clear();
                        self.shell_tails.clear();
                        self.tail_requested.clear();
                        self.cancel_markdown();
                        self.opening = None;
                        self.cache.remove_where(|_| true);
                        self.requested.clear();
                        self.failed.clear();
                    }
                    if u.reset || !u.outputs.is_empty() {
                        for (id, outputs) in u.outputs {
                            if outputs.is_empty() {
                                self.outputs.remove(&id);
                            } else {
                                self.outputs.insert(id, outputs);
                            }
                        }
                        self.output_list = outputs::latest(&self.outputs);
                    }
                    let agents_changed = u.agents.is_some() || u.mcp_tasks.is_some() || u.workflows.is_some();
                    if let Some(tasks) = u.mcp_tasks {
                        self.mcp_knowledge.learn(&tasks);
                        self.mcp_tasks = tasks;
                    }
                    if let Some(launched) = u.launched {
                        self.launched = launched;
                    }
                    if let Some(workflows) = u.workflows {
                        self.workflows = workflows;
                    }
                    if let Some(replaced) = u.replaced {
                        self.replaced = replaced;
                    }
                    if let Some(rows) = u.root_shells {
                        self.root_shells = rows;
                        self.refresh_running_shells();
                    }
                    if let Some(shells) = u.shells {
                        self.shells = shells;
                        self.refresh_running_shells();
                        self.shell_tails.retain(|id, _| self.shells.iter().any(|s| s.tool == *id));
                    }
                    self.take_files(u.files);
                    let regroup = u.reset || !u.items.is_empty();
                    for (id, item) in u.items {
                        let changed_pictures = self.items.get(&id).is_some_and(|old| refs(old) != refs(&item));
                        self.items.insert(id, item);
                        if changed_pictures {
                            self.cache.remove_where(|k| k.offset == id.offset && k.block == id.block);
                            self.requested.retain(|k| k.offset != id.offset || k.block != id.block);
                            self.failed.retain(|k, _| k.offset != id.offset || k.block != id.block);
                        }
                    }
                    if regroup {
                        self.groups = group(&self.items);
                    }
                    if let Some(agents) = u.agents {
                        self.replace_agents(agents);
                    }
                    if agents_changed {
                        self.refresh_running_agents();
                    }
                    if let Some(tasks) = u.tasks {
                        self.tasks = tasks;
                        self.refresh_running_tasks();
                    }
                    self.has_earlier = u.earlier;
                    if u.loaded_earlier {
                        self.earlier_version = self.earlier_version.wrapping_add(1);
                    }
                    self.generation = u.generation;
                    let selected = self.agent != u.agent;
                    self.agent = u.agent;
                    if selected {
                        self.refresh_running_shells();
                    }
                    self.session = u.session;
                    self.chat = u.chat;
                    self.revision += 1;
                }
                Event::Picture(g, key, result) if g == self.generation => {
                    self.requested.remove(&key);
                    match result {
                        Ok(image) => self.cache.insert(key, image),
                        Err(error) => {
                            self.failed.insert(key, super::pictures::reason(&error));
                        }
                    }
                }
                Event::Picture(..) => continue,
                Event::Markdown(g, ticket, result) if g == self.generation && ticket == self.markdown_ticket => {
                    self.reading = None;
                    self.markdown = Some(result);
                }
                Event::Markdown(..) => continue,
                Event::Files(view, files) if self.links.as_ref().is_some_and(|l| l.view == view) => {
                    self.dirty_outputs.extend(files.iter().map(|(id, _)| *id));
                    self.take_files(files);
                    self.native_details(&self.native_details.clone());
                    self.revision += 1;
                }
                Event::Files(..) => continue,
                Event::ShellTail(g, id, lines) if g == self.generation => {
                    self.tail_requested.remove(&id);
                    if self.shell_tails.get(&id) == Some(&lines) {
                        continue;
                    }
                    self.shell_tails.insert(id, lines);
                }
                Event::ShellTail(..) => continue,
                // A poll that fails never settles the carried monitors: do not hold sleep and the
                // nudge on them for good.
                Event::PollFailed => {
                    if !std::mem::replace(&mut self.awaiting_monitors, false) {
                        continue;
                    }
                }
                Event::Error(e) => {
                    self.error = e;
                    self.revision += 1;
                }
            }
            changed = true;
        }
        changed
    }
    /// One streamed piece must not search the entire transcript for links again.
    pub(super) fn native_details(&mut self, details: &Arc<claude_switch_core::transcript::Details>) {
        if !self.in_memory {
            return;
        }
        if !Arc::ptr_eq(details, &self.native_details) {
            self.tasks.clone_from(&details.tasks);
            self.dirty_outputs.extend(
                self.native_details
                    .results
                    .keys()
                    .chain(details.results.keys())
                    .filter(|id| self.native_details.results.get(id) != details.results.get(id))
                    .copied(),
            );
            self.native_details = details.clone();
            self.revision += 1;
        }
        let mut changed = false;
        for id in std::mem::take(&mut self.dirty_outputs) {
            let next = self
                .items
                .get(&id)
                .map(|item| outputs::collect(id, item, details.results.get(&id), self.files.get(&id)))
                .unwrap_or_default();
            if next.is_empty() {
                changed |= self.outputs.remove(&id).is_some();
            } else if self.outputs.get(&id) != Some(&next) {
                self.outputs.insert(id, next);
                changed = true;
            }
        }
        if changed {
            self.output_list = outputs::latest(&self.outputs);
        }
    }

    fn take_files(&mut self, changed: Vec<(ItemId, Files)>) {
        for (id, files) in changed {
            if files.is_empty() {
                self.files.remove(&id);
            } else {
                self.files.insert(id, files);
            }
        }
    }

    /// Links the paths named in this conversation held in memory, as a transcript's are linked:
    /// relative ones are of `cwd`, and `wake` is called when links changed or a file was read.
    pub(super) fn link_files(&mut self, cwd: PathBuf, wake: super::Wake) {
        if !self.in_memory {
            return;
        }
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        self.polling = Arc::new(AtomicBool::new(false));
        self.answers = Some((events.clone(), wake.clone()));
        self.links = Some(memory_files::Links::start(cwd, commands, events, self.polling.clone(), wake));
        (self.tx, self.rx) = (tx, rx);
        self.refer_all();
    }

    /// Another conversation, or this one afresh: its links are found again.
    fn refer_all(&mut self) {
        let Some(links) = &mut self.links else { return };
        self.files.clear();
        self.opening = None;
        if links.replace(&self.items) {
            let _ = self.tx.send(Command::Items);
        }
        self.drop_refused();
    }

    /// One item is new or changed; without an item it is gone, and what it granted with it.
    fn refer(&mut self, id: ItemId, item: Option<Item>) {
        let Some(links) = &mut self.links else { return };
        if links.change(id, item) {
            let _ = self.tx.send(Command::Items);
        }
        self.drop_refused();
    }

    /// Whether `file` may still be opened or read here. The links found for an answer can be
    /// older than an undo, so this asks what the conversation grants now.
    fn allows(&self, file: &NamedFile) -> bool {
        self.links.as_ref().is_none_or(|links| links.allows(file))
    }

    /// An undo took back what allowed the file of a click under way: it neither opens nor shows.
    fn drop_refused(&mut self) {
        if self.opening.as_ref().is_some_and(|o| !self.allows(&o.0)) {
            self.opening = None;
        }
        if self.reading.as_ref().is_some_and(|file| !self.allows(file)) {
            self.cancel_markdown();
            self.markdown = Some(Err(io::Error::other(REFUSED)));
        }
    }

    /// Opens `file` in its app, or with `reveal` shows it in Explorer, once its drive answered and
    /// if no other click came before that. False when the conversation does not allow it any more.
    pub(super) fn open_file(&mut self, file: &NamedFile, reveal: bool) -> bool {
        self.opening = None;
        if !self.allows(file) {
            return false;
        }
        self.opening = Some(Opening(file.clone(), file.open(reveal)));
        true
    }

    /// What Chat says about an agent: see `agent_status`.
    pub fn agent_status(&self, agent: &Subagent) -> Status {
        Status::with_floor(agent, self.listed_state(agent), self.parent, self.request_floor)
    }

    /// What the terminal's agent list says about `agent`, as far as it still holds: a Running row
    /// gives way to an end recorded since the row took that state, a stopped row to a record or
    /// model call dated after the stop was seen (the list may not be readable again, as under a
    /// question), and a stopped row since cleared stays a stop until such newer activity.
    pub fn listed_state(&self, agent: &Subagent) -> Option<Listed> {
        let seen = self.listed_seen.get(&agent.id).and_then(Option::as_ref);
        match self.listed.get(&agent.id) {
            Some(Listed::Running) if seen.is_some_and(|seen| seen.ended_since(agent)) => None,
            Some(Listed::Stopped) if seen.is_some_and(|seen| seen.active_since(agent)) => None,
            Some(&state) => Some(state),
            None if agent.end.is_none()
                && self.stopped_seen.get(&agent.id).is_some_and(|seen| !seen.active_since(agent)) =>
            {
                Some(Listed::StoppedEarlier)
            }
            None => None,
        }
    }

    /// See `request_floor`; true when it changed.
    pub(super) fn set_request_floor(&mut self, floor: i64) -> bool {
        if self.request_floor == floor {
            return false;
        }
        self.request_floor = floor;
        self.refresh_running_agents();
        self.revision += 1;
        true
    }

    /// The stops the list showed in this session (`stopped_seen`), for the pane to keep while it
    /// reads another session.
    pub(super) fn take_stops(&mut self) -> BTreeMap<String, AgentSeen> {
        std::mem::take(&mut self.stopped_seen)
    }

    /// Stops kept from an earlier visit of this session (`take_stops`).
    pub(super) fn keep_stops(&mut self, stops: BTreeMap<String, AgentSeen>) {
        self.stopped_seen = stops;
        self.refresh_running_agents();
        self.revision += 1;
    }

    pub(super) fn replace_agents(&mut self, next: Vec<Subagent>) {
        if !self.agents.iter().map(|a| &a.id).eq(next.iter().map(|a| &a.id)) {
            self.agent_roster += 1;
        }
        self.agents = next;
    }

    /// Whether an MCP task still runs: no end is recorded, and the Claude Code that started it is
    /// not known to be gone. A task begun before this tab's process started, or whose process
    /// exited, will never write its end (as for an agent, `agent_status::Status::of`; review of
    /// 2026-12-01, F53).
    pub fn mcp_running(&self, task: &claude_switch_core::transcript::McpTask) -> bool {
        use claude_switch_core::transcript::McpStatus;
        task.status == McpStatus::Running && self.live_parent_since(task.start_ms)
    }

    /// Work started at `start_ms` (Unix ms) can still be reported: the Claude Code that started
    /// it is not known to be gone, and it started no earlier than the process the tab runs.
    pub fn live_parent_since(&self, start_ms: Option<i64>) -> bool {
        use super::agent_status::Parent;
        match self.parent {
            Parent::Exited => false,
            Parent::Running(start) => start_ms.is_none_or(|at| at >= start),
            Parent::Unverified => true,
        }
    }

    /// Whether a workflow run still runs: no end is recorded, and the Claude Code that started it
    /// is not known to be gone (as for an MCP task), and its folder was written in the last two
    /// minutes (`WorkflowRun::stalled`: a run stuck without its end notice no longer holds the gates).
    pub fn workflow_running(&self, run: &WorkflowRun) -> bool {
        use super::agent_status::Parent;
        if run.end.is_some() || run.stalled {
            return false;
        }
        match self.parent {
            Parent::Exited => false,
            Parent::Running(start) => run.start_ms.is_none_or(|at| at >= start),
            Parent::Unverified => true,
        }
    }

    /// The Claude Code running now is the one that started this run, so its `/workflows` lists it.
    pub(super) fn workflow_listed(&self, run: &WorkflowRun) -> bool {
        let super::agent_status::Parent::Running(start) = self.parent else { return false };
        run.start_ms.is_some_and(|at| at >= start)
    }

    pub(super) fn set_agent_parent(&mut self, parent: super::agent_status::Parent) -> bool {
        if self.parent == parent {
            return false;
        }
        self.parent = parent;
        self.refresh_running_tasks();
        self.refresh_running_agents();
        self.refresh_running_shells();
        self.revision += 1;
        true
    }

    pub fn recorded_agent_status(&self, agent: &Subagent) -> Status {
        Status::recorded(agent, self.listed_state(agent))
    }

    /// Whether an agent holds the goal, handover and send gates: running by explicit evidence
    /// (`recorded_agent_status`), or waiting on its own background work while the Claude Code that
    /// holds that work can still report it (not once it exited or the session was resumed in a new
    /// process since, when `agent_status` says Unknown). A hold only ever delays.
    pub fn agent_holds(&self, agent: &Subagent) -> bool {
        use super::agent_status::State;
        let recorded = self.recorded_agent_status(agent);
        recorded.running() || recorded.state == State::Waiting && self.agent_status(agent).state == State::Waiting
    }

    /// The terminal's agent list as just read; true when that changed what Chat shows.
    pub fn set_listed(&mut self, listed: BTreeMap<String, Listed>) -> bool {
        self.set_listed_at(listed, claude_switch_core::usage::now_ms() as i64)
    }

    /// `set_listed`, the list read at `now` (Unix ms).
    pub(super) fn set_listed_at(&mut self, listed: BTreeMap<String, Listed>, now: i64) -> bool {
        let mut seen = BTreeMap::new();
        let mut stopped = self.stopped_seen.clone();
        for (id, state) in &listed {
            // The same state as before: what it was compared with stands.
            let kept = self.listed.get(id).filter(|&old| old == state).and_then(|_| self.listed_seen.get(id).cloned());
            let now = match kept {
                Some(Some(kept)) => Some(kept),
                _ => self.agents.iter().find(|a| &a.id == id).map(|a| AgentSeen::of(a, now)),
            };
            match (state, &now) {
                (Listed::Stopped, Some(now)) => {
                    stopped.insert(id.clone(), now.clone());
                }
                (Listed::Stopped, None) => {}
                _ => {
                    stopped.remove(id);
                }
            }
            seen.insert(id.clone(), now);
        }
        if self.listed == listed && self.listed_seen == seen && self.stopped_seen == stopped {
            return false;
        }
        self.listed = listed;
        self.listed_seen = seen;
        self.stopped_seen = stopped;
        self.refresh_running_agents();
        self.revision += 1;
        true
    }

    /// Only stored messages from the root can be branched. Live blocks and
    /// fallback offsets have no durable identity in the session.
    pub(super) fn native_branch(&self, id: ItemId) -> Option<&str> {
        if self.agent.is_some() || self.native_children.is_none() || self.streaming.contains(&id) {
            return None;
        }
        match &self.items.get(&id)?.kind {
            ItemKind::Prompt { uuid: Some(uuid), synthetic: false, .. } if !uuid.is_empty() => Some(uuid),
            ItemKind::Assistant { thought: false, .. } => {
                let message = self.native_message_ids.get(&id.offset)?;
                let fallback = message.strip_prefix("native-").is_some_and(|n| n.parse::<u64>().is_ok());
                (!message.is_empty() && !fallback).then_some(message.as_str())
            }
            _ => None,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Where the root transcript's records read so far end (`Reader::read_to`): `None` in memory
    /// and while a subagent's conversation is shown.
    pub(crate) fn read_to(&self) -> Option<u64> {
        self.read_to.map(|r| r.to)
    }

    /// How far the root transcript's file was looked at, a record still being written included
    /// (`Reader::read_through`); `None` as for [`Model::read_to`].
    pub(crate) fn read_through(&self) -> Option<u64> {
        self.read_to.map(|r| r.through)
    }

    /// Whether this model is fed from memory rather than a Claude transcript worker.
    pub fn is_memory(&self) -> bool {
        self.in_memory
    }

    /// An in-memory model with no transcript worker, file path, or Claude session identity.
    #[allow(dead_code)] // Trial API: wired to a non-Claude tab kind in a later stage.
    pub fn in_memory() -> Self {
        let (tx, _) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        Self {
            items: Default::default(),
            running: RunningCounts::default(),
            awaiting_monitors: false,
            groups: vec![],
            agents: vec![],
            agent_roster: 0,
            listed: BTreeMap::new(),
            listed_seen: BTreeMap::new(),
            stopped_seen: BTreeMap::new(),
            request_floor: i64::MIN,
            parent: Default::default(),
            tasks: vec![],
            agent: None,
            has_earlier: false,
            earlier_version: 0,
            error: None,
            loaded: true,
            missing_notice: None,
            revision: 0,
            generation: 0,
            chat: Default::default(),
            files: Default::default(),
            replaced: Default::default(),
            outputs: Default::default(),
            output_list: Vec::new(),
            native_details: Default::default(),
            dirty_outputs: Default::default(),
            shells: Vec::new(),
            root_shells: Vec::new(),
            mcp_tasks: Vec::new(),
            mcp_knowledge: Default::default(),
            launched: Vec::new(),
            workflows: Vec::new(),
            watched: BTreeSet::new(),
            shell_logs: ShellLogs::new(Path::new(""), Path::new("")),
            shell_tails: Default::default(),
            tail_requested: Default::default(),
            markdown_ticket: 0,
            markdown: None,
            reading: None,
            opening: None,
            answers: None,
            native_children: None,
            native_message_ids: Default::default(),
            in_memory: true,
            links: None,
            streaming: Default::default(),
            hidden_replies: Default::default(),
            tag_slots: Default::default(),
            earlier_requested: AtomicBool::new(false),
            session: None,
            tx,
            rx,
            polling: Arc::new(AtomicBool::new(false)),
            inline_previews: Default::default(),
            picture_wake: None,
            cache: MemoryCache::new(48 * 1024 * 1024),
            requested: Default::default(),
            failed: Default::default(),
            read_to: None,
        }
    }

    /// Replaces every item in an in-memory model, preserving `generation` so scroll anchors,
    /// selections and expanded cards keyed by stable `ItemId` survive.
    #[allow(dead_code)] // Trial API: wired to a non-Claude tab kind in a later stage.
    pub fn set_items(&mut self, items: impl IntoIterator<Item = (ItemId, Item)>) {
        self.cache.remove_where(|_| true);
        self.inline_previews.clear();
        self.failed.clear();
        self.hidden_replies.clear();
        self.tag_slots.clear();
        self.items = items.into_iter().filter_map(|(id, item)| self.visible_item(id, item)).collect();
        self.dirty_outputs.extend(self.outputs.keys().chain(self.items.keys()).copied());
        self.refer_all();
        self.groups = group(&self.items);
        self.revision += 1;
    }

    fn visible_item(&mut self, id: ItemId, item: Item) -> Option<(ItemId, Item)> {
        self.hidden_replies.remove(&id);
        self.tag_slots.remove(&id);
        let raw = match &item.kind {
            ItemKind::Assistant { markdown, .. } => markdown,
            ItemKind::Notice { kind: NoticeKind::Thought, text } => text,
            _ => return Some((id, item)),
        };
        let slot = super::preview::tags::Slot::new(raw, self.streaming.contains(&id));
        let empty = super::preview::tags::empty(raw, slot.as_deref());
        if let Some(slot) = slot {
            self.tag_slots.insert(id, slot);
        }
        if empty {
            self.hidden_replies.insert(id, item);
            return None;
        }
        Some((id, item))
    }

    pub(super) fn set_streaming(&mut self, ids: &[ItemId]) {
        if self.streaming.iter().eq(ids) {
            return;
        }
        let old = std::mem::replace(&mut self.streaming, ids.iter().copied().collect());
        for id in old.symmetric_difference(&self.streaming).copied().collect::<Vec<_>>() {
            self.dirty_outputs.insert(id);
            if let Some(item) = self.items.remove(&id).or_else(|| self.hidden_replies.remove(&id))
                && let Some(entry) = self.visible_item(id, item)
            {
                self.items.insert(id, entry.1);
            }
        }
        self.groups = group(&self.items);
        self.revision += 1;
    }

    fn forget_pictures(&mut self, id: ItemId) {
        let matches = |k: &Key| k.offset == id.offset && k.block == id.block;
        self.cache.remove_where(matches);
        self.inline_previews.retain(|key, _| !matches(key));
        self.failed.retain(|key, _| !matches(key));
    }

    /// Inserts or updates one item in an in-memory model. Keeps `groups` intact when an existing
    /// item stays in the same grouping class (e.g. streamed Markdown or a tool result update).
    #[allow(dead_code)] // Trial API: wired to a non-Claude tab kind in a later stage.
    pub fn upsert_item(&mut self, id: ItemId, item: Item) {
        if self.items.get(&id) == Some(&item) {
            return;
        }
        self.dirty_outputs.insert(id);
        let Some((_, item)) = self.visible_item(id, item) else {
            if self.items.remove(&id).is_some() {
                self.refer(id, None);
                self.groups = group(&self.items);
                self.revision += 1;
            }
            return;
        };
        let grouped = |item: &Item| {
            matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Notice { kind: NoticeKind::Thought, .. })
        };
        if self.items.get(&id).is_some_and(|old| refs(old) != refs(&item)) {
            self.forget_pictures(id);
        }
        let same_slot = self.items.get(&id).is_some_and(|old| grouped(old) == grouped(&item));
        if self.links.is_some() {
            self.refer(id, Some(item.clone()));
        }
        self.items.insert(id, item);
        if !same_slot {
            self.groups = group(&self.items);
        }
        self.revision += 1;
    }

    /// Removes one item from an in-memory model.
    #[allow(dead_code)] // Trial API: wired to a non-Claude tab kind in a later stage.
    pub fn remove_item(&mut self, id: ItemId) -> Option<Item> {
        self.hidden_replies.remove(&id);
        self.tag_slots.remove(&id);
        let removed = self.items.remove(&id)?;
        self.dirty_outputs.insert(id);
        self.refer(id, None);
        if !refs(&removed).is_empty() {
            self.forget_pictures(id);
        }
        self.groups = group(&self.items);
        self.revision += 1;
        Some(removed)
    }

    /// Sets or clears the banner error shown above an in-memory conversation.
    #[allow(dead_code)] // Trial API: wired to a non-Claude tab kind in a later stage.
    pub fn set_error(&mut self, error: Option<String>) {
        if self.error != error {
            self.error = error;
            self.revision += 1;
        }
    }

    /// Tests: the reader named its session, so the window's tick takes the transcript's word
    /// (`Chat::observe`) as for a live tab.
    #[cfg(test)]
    pub(in crate::view) fn name_session(&mut self, id: &str) {
        self.session = Some(id.to_owned());
    }

    /// Where a branch at the message `item` cuts the transcript ([`branch_cut`]); `None` in a
    /// subagent's transcript, whose items are not the session's.
    pub fn branch_cut(&self, item: ItemId) -> Option<claude_switch_core::branch::Cut> {
        if self.agent.is_some() {
            return None;
        }
        branch_cut(&self.items, &self.chat, item)
    }
    pub fn earlier(&self) {
        if self.in_memory {
            self.earlier_requested.store(true, Ordering::Release);
        } else {
            let _ = self.tx.send(Command::Earlier(self.generation));
        }
    }

    /// Takes a pending "Load earlier" request recorded by `earlier()` on an in-memory model.
    #[allow(dead_code)] // Used by view::opencode until tabs wire it in.
    pub fn take_earlier_requested(&self) -> bool {
        self.earlier_requested.swap(false, Ordering::AcqRel)
    }
    pub fn select_agent(&self, agent: Option<&str>) {
        let _ = self.tx.send(Command::Select(agent.map(str::to_owned)));
    }
    /// Every picture of the conversation shown, in conversation order: a prompt's pasted
    /// pictures and a tool's results, each as its item and its place there. Nothing is loaded.
    pub fn pictures(&self) -> impl Iterator<Item = (ItemId, usize)> + '_ {
        self.items.iter().flat_map(|(&id, item)| (0..refs(item).len()).map(move |index| (id, index)))
    }
    /// Whether a picture's preview was asked of the worker, loaded or not.
    #[cfg(test)]
    pub fn picture_asked(&mut self, id: ItemId, index: usize, large: bool) -> bool {
        let key = Key::new(id, index, large);
        self.requested.contains(&key) || self.cache.get(&key).is_some() || self.failed.contains_key(&key)
    }
    fn reference(&self, id: ItemId, index: usize) -> Option<&Picture> {
        refs(self.items.get(&id)?).get(index)
    }
    /// Why a picture cannot be shown, once its decode failed.
    pub fn picture_failed(&self, id: ItemId, index: usize, large: bool) -> Option<&'static str> {
        self.failed.get(&Key::new(id, index, large)).copied()
    }
    pub fn picture(&mut self, id: ItemId, index: usize, large: bool) -> Option<Arc<Image>> {
        let key = Key::new(id, index, large);
        if let Some(image) = self.cache.get(&key) {
            return Some(image);
        }
        if !self.requested.contains(&key) && !self.inline_previews.contains_key(&key) && !self.failed.contains_key(&key)
        {
            let pic = self.reference(id, index)?.clone();
            if pic.digest().is_some() {
                use super::chat::clipboard::worker::{FULL, Lane, Task};
                match Task::start(Lane::Preview, self.picture_wake.clone(), move || {
                    pic.resident()
                        .and_then(|pic| {
                            super::pictures::inline(pic.bytes().unwrap(), super::pictures::preview_side(large))
                        })
                        .map(Arc::new)
                        .map_err(|err| super::pictures::reason(&err))
                }) {
                    Ok(task) => {
                        self.inline_previews.insert(key, task);
                    }
                    // The next visible paint can try again as queued jobs finish.
                    Err(FULL) => {}
                    Err(err) => {
                        self.failed.insert(key, err);
                    }
                }
                return None;
            }
            self.requested.insert(key);
            let _ = self.tx.send(Command::Picture(self.generation, key, pic));
        }
        None
    }
    pub fn open_picture(&self, id: ItemId, index: usize) {
        if let Some(pic) = self.reference(id, index) {
            if pic.digest().is_some() {
                let pic = pic.clone();
                let _ = std::thread::Builder::new()
                    .name("open-picture".into())
                    .spawn(move || super::pictures::open_bytes(pic.resident()?.bytes().unwrap(), true));
            } else {
                let _ = self.tx.send(Command::Open(self.generation, pic.clone()));
            }
        }
    }

    pub fn request_markdown(&mut self, file: NamedFile) {
        self.cancel_markdown();
        self.opening = None;
        if !self.allows(&file) {
            self.markdown = Some(Err(io::Error::other(REFUSED)));
            return;
        }
        let Some((events, wake)) = self.answers.clone() else { return };
        let (generation, ticket) = (self.generation, self.markdown_ticket);
        self.reading = Some(file.clone());
        links::read_in_time(
            move || documents::read(&file),
            move |answer| {
                let _ = events.send(Event::Markdown(generation, ticket, answer));
                wake();
            },
        );
    }

    pub(super) fn take_markdown(&mut self) -> Option<io::Result<Document>> {
        self.markdown.take()
    }

    pub(super) fn task_state(&self, task: &Task) -> TaskState {
        match task.status {
            TaskStatus::Pending => TaskState::Pending,
            TaskStatus::Completed => TaskState::Completed,
            // Its state was set in a turn a rewind replaced: Claude Code keeps the task, but the
            // work that set it in progress is off the branch, so it does not count as running
            // while the parent runs (it shows as "from a rewound turn"). A later change on the
            // active branch makes it the branch's again.
            TaskStatus::InProgress if task.rewound => TaskState::Inactive,
            TaskStatus::InProgress if matches!(self.parent, super::agent_status::Parent::Running(_)) => {
                TaskState::Running
            }
            TaskStatus::InProgress => TaskState::Inactive,
        }
    }

    fn refresh_running_tasks(&mut self) {
        self.running.tasks = self.tasks.iter().filter(|task| self.task_state(task) == TaskState::Running).count();
    }

    /// Fixtures that edit list rows directly bypass the transcript worker.
    #[cfg(test)]
    pub(super) fn recount(&mut self) {
        self.refresh_running_tasks();
        self.refresh_running_agents();
        self.refresh_running_shells();
    }

    fn refresh_running_agents(&mut self) {
        self.running.agents = self.agents.iter().filter(|a| self.agent_status(a).active()).count()
            + self.mcp_tasks.iter().filter(|t| self.mcp_running(t)).count()
            + self.workflows.iter().filter(|w| self.workflow_running(w)).count();
    }

    pub(super) fn refresh_running_shells(&mut self) {
        let mut total = 0;
        let mut monitors = 0;
        for shell in self.shells.iter().filter(|shell| self.shell_running(shell)) {
            total += 1;
            monitors += usize::from(shell.is_monitor());
        }
        self.running.shells = total;
        self.running.monitors = monitors;
        // While a subagent is selected its rows are the child's: the root's running monitors,
        // with the carried ones, are counted on their own (`goal::running_monitors`).
        self.running.root_monitors = if self.agent.is_some() {
            self.root_shells.iter().filter(|s| s.is_monitor() && self.shell_running(s)).count()
        } else {
            monitors
        };
    }

    /// A shell with no end recorded runs only while the Claude Code that started it can still
    /// report it: launched by this process, not by an earlier one of the session that ended
    /// without a word (a dev server, then an exit and a `/resume`), as for MCP tasks and workflow
    /// runs. Once the history before the tail is scanned (`Reader::scan_head`) such old launches
    /// are many (review of f21d7a2).
    pub fn shell_running(&self, shell: &claude_switch_core::transcript::BackgroundShell) -> bool {
        use super::agent_status::Parent;
        shell.status == ShellStatus::Running
            && !self.shell_parent_ended(shell)
            && (!shell.is_monitor() || shell.start_ms.is_some() && matches!(self.parent, Parent::Running(_)))
    }

    pub(super) fn shell_log(&self, shell: &BackgroundShell) -> Option<NamedFile> {
        self.shell_logs.named(&shell.id, &shell.output, self.session_id())
    }

    pub(super) fn shell_parent_ended(&self, shell: &BackgroundShell) -> bool {
        use super::agent_status::Parent;
        match self.parent {
            Parent::Exited => true,
            Parent::Running(start) => shell.start_ms.is_some_and(|at| at < start),
            Parent::Unverified => false,
        }
    }

    /// Ask for the agents of these runs to be read: the runs the panel shows expanded. Sent only
    /// when the set changed.
    pub(super) fn watch_workflows(&mut self, runs: BTreeSet<String>) {
        if self.watched != runs {
            self.watched.clone_from(&runs);
            let _ = self.tx.send(Command::Watch(runs));
        }
    }

    pub(super) fn request_shell_tail(&mut self, id: ItemId) {
        if self.tail_requested.insert(id) && self.tx.send(Command::ShellTail(self.generation, id)).is_err() {
            self.tail_requested.remove(&id);
        }
    }

    fn cancel_markdown(&mut self) {
        self.markdown_ticket = self.markdown_ticket.wrapping_add(1);
        self.markdown = None;
        self.reading = None;
    }
}

struct Worker {
    source: Source,
    cwd: PathBuf,
    initial_bytes: usize,
    root: Option<Reader>,
    child: Option<(String, Reader)>,
    session: Option<String>,
    generation: u64,
    chat: claude_switch_core::transcript::ChatInfo,
    refs: file_refs::FileRefs,
    shells: Vec<BackgroundShell>,
    /// The root's rows as last sent while a subagent is selected.
    root_shells: Vec<BackgroundShell>,
    monitor_expiry: Option<i64>,
    monitor_source: Option<crate::auto_handover::MonitorSource>,
    inherited_monitors: claude_switch_core::transcript::MonitorCarry,
    mcp_tasks: Vec<McpTask>,
    launched: Vec<Launched>,
    workflows: Vec<WorkflowRun>,
    /// The runs the panel has expanded, as last asked.
    watched: BTreeSet<String>,
    shell_logs: ShellLogs,
    /// How far the root reader had read when the window was last told.
    read_to: Option<Read>,
}

fn refs(item: &Item) -> &[Picture] {
    match &item.kind {
        ItemKind::Prompt { pictures, .. } | ItemKind::Tool { pictures, .. } => pictures,
        _ => &[],
    }
}

fn named_paths(item: &Item) -> Vec<String> {
    match &item.kind {
        ItemKind::Assistant { markdown, .. } => super::preview::markdown_names(markdown),
        ItemKind::Prompt { text, .. } | ItemKind::Notice { text, .. } => {
            links::detect(text).into_iter().map(|(_, name)| name).collect()
        }
        ItemKind::Tool { file_path, summary, card, .. } => {
            // A tool row links its file, and the folders its command and result name.
            let mut names: Vec<String> = file_path.iter().cloned().collect();
            let mut folders = |text: &str| {
                names.extend(links::detect(text).into_iter().map(|(_, n)| n).filter(|n| links::folder_shaped(n)));
            };
            folders(summary);
            if let Some(claude_switch_core::transcript::ToolCard::Shell { command, result }) = card {
                folders(command);
                result.iter().take(200).for_each(|line| folders(line));
            }
            names.dedup();
            names
        }
    }
}

impl Worker {
    fn settle_monitors(
        source: &mut Option<crate::auto_handover::MonitorSource>,
        inherited: &mut claude_switch_core::transcript::MonitorCarry,
    ) -> bool {
        let Some(carry) = source.as_ref().and_then(|source| source.settled()) else { return false };
        *inherited = carry;
        *source = None;
        true
    }

    /// A /clear can leave the process waiting for input before the new file exists.
    fn awaiting_transcript(&mut self) -> Option<Event> {
        let inherited = Self::settle_monitors(&mut self.monitor_source, &mut self.inherited_monitors);
        let now = claude_switch_core::usage::now_ms() as i64;
        if !inherited && self.monitor_expiry.is_none_or(|end| end > now) {
            return None;
        }
        let rows = self.inherited_monitors.unreported_rows(now);
        self.monitor_expiry = rows.iter().filter_map(BackgroundShell::monitor_expiry).min();
        self.shells.clone_from(&rows);
        Some(Event::AwaitingTranscript(rows))
    }
    fn run(&mut self, command: Command) -> io::Result<Option<Event>> {
        self.run_with(command, crate::worker_calls::fill)
    }

    fn run_with(
        &mut self,
        command: Command,
        mut fill: impl FnMut(&mut [McpTask], Option<&str>, bool),
    ) -> io::Result<Option<Event>> {
        if let Command::Inherit(source) = command {
            self.monitor_source = Some(source);
            return Ok(None);
        }
        let mut reset = false;
        let mut lists = Changes::default();
        let mut visible = Changes::default();
        let mut earlier_request = false;
        if self.root.is_none() {
            // Kept for the reader that opens later.
            if let Command::Watch(runs) = &command {
                self.watched.clone_from(runs);
            }
            if !matches!(command, Command::Poll) {
                return Ok(None);
            }
            fill(&mut [], self.session.as_deref(), false);
            let path = match &self.source {
                Source::File(path) | Source::Predicted(path) | Source::Demo(path) => path.clone(),
                Source::Discover { verified, .. } => {
                    let id = verified.get().ok_or_else(|| {
                        io::Error::other("Transcript not attached: session identity is unverified or ambiguous.")
                    })?;
                    let Some(path) = self.source.locate(id)? else {
                        return Ok(self.awaiting_transcript());
                    };
                    path
                }
            };
            let mut root = match Reader::open_tail_first(&path, self.initial_bytes, CHUNK) {
                Err(e) if matches!(self.source, Source::Predicted(_)) && e.kind() == io::ErrorKind::NotFound => {
                    return Ok(self.awaiting_transcript());
                }
                result => result?,
            };
            root.watch_workflows(self.watched.clone())?;
            self.root = Some(root);
            self.initial_bytes = CHUNK;
            self.session = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
            reset = true;
            lists.reset = true;
        }
        let root = self.root.as_mut().expect("reader opened");
        match command {
            Command::Poll if !reset => {
                lists = root.poll()?;
                if lists.reset
                    || self.child.as_ref().is_some_and(|(id, _)| lists.subagents_changed && !root.knows_agent(id))
                {
                    self.child = None;
                    reset = true;
                }
                if let Some((_, child)) = &mut self.child {
                    visible = child.poll()?;
                }
            }
            Command::Poll => {}
            Command::HeadScan => lists = root.scan_head_pending()?,
            Command::Watch(runs) => {
                if runs == self.watched {
                    return Ok(None);
                }
                root.watch_workflows(runs.clone())?;
                self.watched = runs;
                // The rows change without a transcript write: send them now.
                lists = Changes::default();
            }
            Command::Select(id) => {
                if id.as_deref() == self.child.as_ref().map(|(id, _)| id.as_str()) {
                    return Ok(None);
                }
                self.child = match id {
                    Some(id) => {
                        let child = root.open_subagent(&id, CHUNK)?;
                        Some((id, child))
                    }
                    None => None,
                };
                reset = true;
            }
            Command::Earlier(g) if g == self.generation => {
                let reader = self.child.as_mut().map(|(_, r)| r).unwrap_or(root);
                if !reader.has_earlier() {
                    return Ok(None);
                }
                earlier_request = true;
                let c = reader.earlier()?;
                if self.child.is_some() {
                    visible = c;
                } else {
                    lists = c;
                }
            }
            Command::Picture(g, key, pic) if g == self.generation => {
                let reader = self.child.as_mut().map(|(_, r)| r).unwrap_or(root);
                return Ok(Some(Event::Picture(g, key, super::pictures::preview(reader, &pic, key.large))));
            }
            Command::Open(g, pic) if g == self.generation => {
                let reader = self.child.as_mut().map(|(_, r)| r).unwrap_or(root);
                super::pictures::open(reader, &pic)?;
                return Ok(None);
            }
            Command::ShellTail(g, id) if g == self.generation => {
                let lines = self
                    .shells
                    .iter()
                    .find(|shell| shell.tool == id && shell.status == ShellStatus::Running)
                    .and_then(|shell| self.shell_logs.named(&shell.id, &shell.output, self.session.as_deref()))
                    .and_then(|file| documents::tail(&file).ok());
                return Ok(Some(Event::ShellTail(g, id, lines)));
            }
            _ => return Ok(None),
        }
        let reader = self.child.as_ref().map(|(_, r)| r).unwrap_or(root);
        let change = if self.child.is_some() { &visible } else { &lists };
        reset |= change.reset;
        if reset {
            self.generation += 1;
        }
        // A prompt after a rewind leaves the replaced turns off the branch: the items are shown
        // afresh, but the reader is the same, so the generation (history pages, pictures, recall)
        // stays.
        let rebuild = reset || change.branch_changed;
        let mut u = Update {
            reset: rebuild,
            earlier: reader.has_earlier(),
            loaded_earlier: earlier_request,
            agent: self.child.as_ref().map(|(id, _)| id.clone()),
            session: self.session.clone(),
            generation: self.generation,
            chat: root.chat(),
            read_to: self.child.is_none().then(|| Read { to: root.read_to(), through: root.read_through() }),
            ..Update::default()
        };
        let read_moved = std::mem::replace(&mut self.read_to, u.read_to) != u.read_to;
        let metadata_changed = self.chat != u.chat;
        self.chat.clone_from(&u.chat);
        if lists.reset || lists.tasks_changed {
            u.tasks = Some(root.tasks().to_vec());
        }
        if lists.reset || lists.subagents_changed {
            u.agents = Some(root.subagents().cloned().collect());
        }
        if rebuild {
            // A subagent's view lists its own files; the session's replaced writes are the root's.
            let replaced = if self.child.is_none() { root.replaced_writes() } else { Vec::new() };
            u.replaced = Some(file_refs::replaced(replaced, &self.cwd));
            u.items = reader.items().map(|(id, item)| (id, item.clone())).collect();
        } else {
            u.items =
                change.added.union(&change.updated).filter_map(|&id| Some((id, reader.item(id)?.clone()))).collect();
        }
        let saved = |id| match reader.item(id).map(|item| &item.kind) {
            Some(ItemKind::Tool { state: claude_switch_core::transcript::ToolState::Ok, .. }) => reader
                .result_details(id)
                .map(|result| result.saved_paths().map(str::to_owned).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        u.files = self.refs.update(rebuild, &u.items, &self.cwd, saved, file_refs::RECHECK);
        let ids = u.items.iter().map(|(id, _)| *id).chain(u.files.iter().map(|(id, _)| *id)).collect::<BTreeSet<_>>();
        u.outputs = ids
            .into_iter()
            .filter_map(|id| {
                Some((id, outputs::collect(id, reader.item(id)?, reader.result_details(id), self.refs.get(id))))
            })
            .collect();
        u.monitors_inherited = Self::settle_monitors(&mut self.monitor_source, &mut self.inherited_monitors);
        let now_ms = claude_switch_core::usage::now_ms() as i64;
        let background_dirty = rebuild
            || u.monitors_inherited
            || change.background_changed
            || self.monitor_expiry.is_some_and(|end| end <= now_ms)
            || u.items.iter().any(|(_, item)| matches!(&item.kind, ItemKind::Tool { .. }));
        if background_dirty {
            let shells = if self.child.is_none() {
                reader.background_shells_with_monitors(now_ms, &self.inherited_monitors)
            } else {
                reader.background_shells_at(now_ms)
            };
            self.monitor_expiry = shells.iter().filter_map(BackgroundShell::monitor_expiry).min();
            if rebuild || self.shells != shells {
                self.shells.clone_from(&shells);
                u.shells = Some(shells);
            }
            let launched = reader.launched();
            if rebuild || self.launched != launched {
                self.launched.clone_from(&launched);
                u.launched = Some(launched);
            }
        }
        // Check MCP tasks and retry pending worker-call writes on regular polls even when the
        // transcript itself is idle, so effort saved by another window replaces the bridge
        // fallback and a previously locked save does not wait until exit.
        if background_dirty || !self.mcp_tasks.is_empty() {
            // As for monitors: the open tasks of the session the process left (a handover in
            // place, `/clear`) are the main conversation's only.
            let mut tasks = if self.child.is_none() {
                reader.mcp_tasks_with(&self.inherited_monitors, now_ms)
            } else {
                reader.mcp_tasks()
            };
            // A task whose `run` call is not in this transcript (carried from the session left,
            // or known only from a `result` call) takes the call kept for its job. Record new
            // `run` calls only when the transcript changed (`background_dirty`); idle polls only
            // refresh displayed details and retry pending writes.
            fill(&mut tasks, self.session.as_deref(), background_dirty);
            // A task without its own start ends by time: look again then.
            let task_expiry = tasks.iter().filter_map(|t| t.expires_ms).min();
            self.monitor_expiry = self.monitor_expiry.into_iter().chain(task_expiry).min();
            if rebuild || self.mcp_tasks != tasks {
                self.mcp_tasks.clone_from(&tasks);
                u.mcp_tasks = Some(tasks);
            }
        } else {
            fill(&mut [], self.session.as_deref(), false);
        }
        if self.child.is_some()
            && (rebuild
                || u.monitors_inherited
                || lists.reset
                || lists.background_changed
                || !self.root_shells.is_empty())
        {
            let rows = root.background_shells_with_monitors(now_ms, &self.inherited_monitors);
            if rebuild || self.root_shells != rows {
                self.root_shells.clone_from(&rows);
                u.root_shells = Some(rows);
            }
        } else if self.child.is_none() && !self.root_shells.is_empty() {
            self.root_shells.clear();
            u.root_shells = Some(Vec::new());
        }
        // The runs' folders are read on every poll, so their rows are compared on every poll.
        let workflows = root.workflows();
        if rebuild || self.workflows != workflows {
            self.workflows.clone_from(&workflows);
            u.workflows = Some(workflows);
        }
        Ok((rebuild
            || u.monitors_inherited
            || earlier_request
            || metadata_changed
            || !u.items.is_empty()
            || !u.files.is_empty()
            || u.shells.is_some()
            || u.root_shells.is_some()
            || u.mcp_tasks.is_some()
            || u.launched.is_some()
            || u.workflows.is_some()
            || u.tasks.is_some()
            || u.agents.is_some())
        .then(|| Event::Update(Box::new(u)))
        .or_else(|| read_moved.then_some(Event::ReadTo(self.generation, self.read_to))))
    }
}

/// Where a branch at the message `item` cuts the transcript: at the end of that message's turn,
/// once the turn has ended, so that the copy ends where Claude Code can go on. A turn ends before
/// the next prompt typed at an idle input (a message sent while it ran goes on in it), and the
/// newest one at the record of its end (`end_turn`, no call pending, no prompt after it). The
/// message is a prompt of the user's or its turn's last answer. `None` for anything else, for a
/// turn still running, and when the copy would hold a tool call without its result (Claude Code
/// cannot go on from one).
pub(crate) fn branch_cut(
    items: &BTreeMap<ItemId, Item>,
    chat: &claude_switch_core::transcript::ChatInfo,
    item: ItemId,
) -> Option<claude_switch_core::branch::Cut> {
    branch_points(items, chat).find_map(|(id, cut)| (id == item).then_some(cut))
}

/// All safe message footers, in reverse order. The same pass serves layout and activation:
/// don't rescan every preceding call and every following answer once per message.
pub(super) fn branch_points<'a>(
    items: &'a BTreeMap<ItemId, Item>,
    chat: &claude_switch_core::transcript::ChatInfo,
) -> impl Iterator<Item = (ItemId, claude_switch_core::branch::Cut)> + 'a {
    use claude_switch_core::branch::Cut;
    use claude_switch_core::transcript::ChatPhase;
    let open = items
        .iter()
        .find_map(|(&id, i)| matches!(i.kind, ItemKind::Tool { state: ToolState::Running, .. }).then_some(id));
    let mut cut = chat.latest.and_then(|(at, phase)| {
        (phase == ChatPhase::EndTurn && chat.pending.is_none() && open.is_none_or(|id| id.offset > at))
            .then_some(Cut::After(at))
    });
    let mut answered = false;
    items.iter().rev().filter_map(move |(&id, item)| {
        let here = cut.filter(|c| !matches!(c, Cut::After(at) if *at < id.offset));
        let target = match item.kind {
            ItemKind::Prompt { synthetic: false, queued, .. } => {
                if !queued {
                    cut = open.is_none_or(|open| open >= id).then_some(Cut::Before(id.offset));
                    answered = false;
                } else if here.is_none() {
                    // A queued prompt after the newest end belongs to this still-running turn.
                    cut = None;
                }
                here
            }
            ItemKind::Assistant { .. } if !std::mem::replace(&mut answered, true) => here,
            _ => None,
        };
        target.map(|cut| (id, cut))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_core::transcript::ToolState;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn native_result_pictures_are_outputs_until_their_call_is_removed() {
        let id = ItemId { offset: 3, block: 0 };
        let mut model = Model::in_memory();
        let item = Item {
            timestamp: None,
            kind: ItemKind::Tool {
                id: "p".into(),
                name: "Read".into(),
                summary: "picture".into(),
                state: ToolState::Ok,
                file_path: None,
                duration_ms: Some(20),
                pictures: vec![Picture::inline("image/png", vec![1])],
                card: None,
                denial: None,
                subagent: None,
            },
        };
        let details = Arc::default();
        model.set_items([(id, item)]);
        model.native_details(&details);
        assert_eq!(model.outputs[&id].len(), 1);
        assert_eq!(model.output_list.len(), 1);
        model.remove_item(id);
        model.native_details(&details);
        assert!(model.output_list.is_empty());
    }

    #[test]
    fn a_tool_row_names_its_file_and_the_folders_its_command_and_result_print() {
        use claude_switch_core::transcript::ToolCard;
        let item = Item {
            timestamp: None,
            kind: ItemKind::Tool {
                id: "t".into(),
                name: "Bash".into(),
                summary: r#"ls "C:\shots\out\""#.into(),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: None,
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: r#"ls "C:\shots\out\""#.into(),
                    result: vec![r"Saved to C:/shots/out/a.png and C:\shots\other\".into()],
                }),
                denial: None,
            },
        };
        let names = named_paths(&item);
        assert!(names.contains(&r"C:\shots\out\".to_owned()), "{names:?}");
        assert!(names.contains(&r"C:\shots\other\".to_owned()), "{names:?}");
        assert!(!names.iter().any(|n| n.ends_with("a.png")), "a file in a result is not a folder: {names:?}");
    }

    #[test]
    fn a_tool_rows_folder_resolves_to_a_link_and_a_missing_one_does_not() {
        use claude_switch_core::transcript::ToolCard;
        let dir = crate::testing::Scratch::created("cs-tool-row-folder");
        std::fs::create_dir(dir.join("out")).unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        let there = format!("{}{sep}out{sep}", dir.display());
        let gone = format!("{}{sep}gone{sep}", dir.display());
        let item = Item {
            timestamp: None,
            kind: ItemKind::Tool {
                id: "t".into(),
                name: "Bash".into(),
                summary: format!("ls \"{there}\""),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: None,
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell { command: format!("ls \"{there}\""), result: vec![format!("not {gone}")] }),
                denial: None,
            },
        };
        let cwd = crate::testing::Scratch::created("cs-tool-row-cwd");
        let mut refs = file_refs::FileRefs::default();
        let (_, files) = refs
            .update(true, &[(ItemId { offset: 0, block: 0 }, item)], &cwd, |_| Vec::new(), file_refs::RECHECK)
            .remove(0);
        assert!(files.get(&there).is_some_and(|f| f.available() && !f.supports_default_app()), "{files:?}");
        assert!(!files.contains_key(&gone));
    }

    #[test]
    fn the_agents_badge_drops_when_the_transcript_reports_the_last_mcp_task_or_workflow_ended() {
        use claude_switch_core::transcript::{McpStatus, WorkflowEnd};
        let mut model = Model::new(Source::Demo(PathBuf::from("absent.jsonl")), ".".into(), || {});
        let (tx, rx) = mpsc::channel();
        model.rx = rx;
        let task = McpTask {
            tool: ItemId { offset: 1, block: 0 },
            id: "t1".into(),
            job: "job".into(),
            name: "server/tool".into(),
            worker_call: None,
            worker_launch: false,
            status: McpStatus::Running,
            start_ms: None,
            end_ms: None,
            summary: None,
            result: None,
            expires_ms: None,
        };
        let run = WorkflowRun {
            at: ItemId { offset: 2, block: 0 },
            call: None,
            task_id: "w1".into(),
            run_id: "r1".into(),
            name: "review".into(),
            description: String::new(),
            start_ms: None,
            end_ms: None,
            end: None,
            resumed: false,
            found: false,
            stalled: false,
            phases: Vec::new(),
        };
        let send = |model: &mut Model, tasks: Option<Vec<McpTask>>, runs: Option<Vec<WorkflowRun>>| {
            tx.send(Event::Update(Box::new(Update { mcp_tasks: tasks, workflows: runs, ..Update::default() })))
                .unwrap();
            model.collect();
            model.running.agents
        };
        assert_eq!(send(&mut model, Some(vec![task.clone()]), Some(vec![run.clone()])), 2);
        let ended = McpTask { status: McpStatus::Completed, ..task };
        assert_eq!(send(&mut model, Some(vec![ended]), None), 1, "the MCP task's end");
        let stalled = WorkflowRun { found: true, stalled: true, ..run.clone() };
        assert_eq!(send(&mut model, None, Some(vec![stalled])), 0, "a run whose folder went quiet");
        assert_eq!(send(&mut model, None, Some(vec![run.clone()])), 1, "written again: running again");
        let over = WorkflowRun { end: Some(WorkflowEnd::Completed), ..run };
        assert_eq!(send(&mut model, None, Some(vec![over])), 0, "the workflow's end");
    }

    #[test]
    fn only_a_failed_poll_ends_the_wait_for_carried_monitors() {
        let mut model = Model::new(Source::Demo(PathBuf::from("absent.jsonl")), ".".into(), || {});
        let (tx, rx) = mpsc::channel();
        model.rx = rx;
        model.awaiting_monitors = true;
        tx.send(Event::Error(Some("Could not open a picture".into()))).unwrap();
        model.collect();
        assert!(model.awaiting_monitors, "another command's error");
        tx.send(Event::PollFailed).unwrap();
        model.collect();
        assert!(!model.awaiting_monitors);
    }

    #[test]
    fn an_in_progress_task_from_a_rewound_turn_does_not_count_while_the_parent_runs() {
        let mut model = Model::new(Source::Demo(PathBuf::from("absent.jsonl")), ".".into(), || {});
        model.set_agent_parent(super::super::agent_status::Parent::Running(0));
        model.tasks = vec![
            Task { content: "Kept".into(), status: TaskStatus::InProgress, rewound: false },
            Task { content: "Replaced".into(), status: TaskStatus::InProgress, rewound: true },
        ];
        model.recount();
        assert_eq!(model.running.tasks, 1);
        assert_eq!(model.task_state(&model.tasks[1]), TaskState::Inactive);
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_project_slugs_turn_every_other_character_into_a_dash() {
        // As Claude Code names the folder on Linux: `/home/x/my.repo` is `-home-x-my-repo`.
        for (cwd, slug) in [
            ("/home/x/my.repo", "-home-x-my-repo"),
            ("/home/x/my.repo/", "-home-x-my-repo"),
            ("/home/x//my repo", "-home-x-my-repo"),
            (r"/home/x/a\b", "-home-x-a-b"),
            ("/", "-"),
        ] {
            assert_eq!(project_slug(Path::new(cwd)), slug, "{cwd}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_project_slugs_keep_roots_and_ignore_trailing_separators() {
        for (cwd, slug) in [
            (r"C:\Users\x\Documents\Sfera", "C--Users-x-Documents-Sfera"),
            (r"C:\Users\x\Documents\Sfera\", "C--Users-x-Documents-Sfera"),
            (r"\\?\C:\Users\x\Documents\Sfera\", "C--Users-x-Documents-Sfera"),
            (r"C:\", "C--"),
            // A real 2.1.335 run at `\\localhost\C$` wrote `"cwd":"\\localhost\C$\"` and the
            // folder `--localhost-C--` (2026-12-04): the share root keeps its separator.
            (r"\\localhost\C$", "--localhost-C--"),
            (r"\\localhost\C$\", "--localhost-C--"),
            (r"\\server\share", "--server-share-"),
            (r"\\?\UNC\server\share\", "--server-share-"),
            (r"\\server\share\work\", "--server-share-work"),
            (r"\\?\UNC\server\share\work\", "--server-share-work"),
        ] {
            assert_eq!(project_slug(Path::new(cwd)), slug, "{cwd}");
        }
    }

    #[test]
    fn adjacent_tools_group_including_agents_until_a_message_breaks_the_run() {
        let tool = |agent| ItemKind::Tool {
            id: String::new(),
            name: String::new(),
            summary: String::new(),
            file_path: None,
            state: ToolState::Ok,
            duration_ms: None,
            pictures: vec![],
            subagent: agent,
            card: None,
            denial: None,
        };
        let id = |offset| ItemId { offset, block: 0 };
        let items = [
            tool(None),
            tool(None),
            tool(Some("scout".into())),
            tool(None),
            ItemKind::Assistant { thought: false, markdown: "Done".into() },
            tool(None),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| (id(i as u64), Item { kind, timestamp: None }))
        .collect();
        assert_eq!(
            group(&items),
            [Group::Tools(vec![id(0), id(1), id(2), id(3)]), Group::One(id(4)), Group::Tools(vec![id(5)]),]
        );
    }

    #[test]
    fn scrolling_away_pauses_follow_until_latest_or_scroll_to_bottom() {
        let mut follow = Follow::default();
        assert!(follow.active());
        follow.scrolled(40.0, 68.0);
        assert!(!follow.active());
        follow.scrolled(120.0, 120.5);
        assert!(follow.active());
        follow.scrolled(0.0, 120.5);
        follow.latest();
        assert!(follow.active());
    }

    #[test]
    fn one_earlier_command_pages_the_selected_subagent_without_moving_the_parent() {
        let dir = crate::testing::Scratch::new("claude-switch-agent-history");
        let path = dir.join("s.jsonl");
        let agents = dir.join("s/subagents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(&path, "{\"type\":\"user\",\"message\":{\"content\":\"Parent\"}}\n").unwrap();
        let hidden = format!("{{\"type\":\"api-request-blob\",\"payload\":\"{}\"}}\n", "x".repeat(96 * 1024));
        let answer = "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"content\":\"Step\"}}\n";
        let history = (hidden + answer).repeat(36);
        fs::write(agents.join("agent-scout.jsonl"), history).unwrap();

        let (wake, events) = mpsc::channel();
        let mut model = Model::new(Source::File(path), dir.to_path_buf(), move || {
            let _ = wake.send(());
        });
        let collect = |model: &mut Model| {
            events.recv_timeout(Duration::from_secs(5)).unwrap();
            model.collect();
            assert_eq!(model.error, None);
        };
        model.poll();
        collect(&mut model);
        let parent = model.items.clone();
        assert_eq!(parent.len(), 1);
        model.select_agent(Some("scout"));
        collect(&mut model);
        assert_eq!(model.agent.as_deref(), Some("scout"));
        assert!(model.has_earlier);
        let generation = model.generation;
        let previous = model.items.clone();
        let version = model.earlier_version;

        model.earlier();
        collect(&mut model);
        assert_eq!(model.earlier_version, version + 1);
        assert_eq!(model.generation, generation);
        assert!(model.has_earlier && model.items.len() >= previous.len() + 20);
        assert!(previous.iter().all(|(id, item)| model.items.get(id) == Some(item)));
        model.select_agent(None);
        collect(&mut model);
        assert_eq!(model.items, parent);
    }

    #[test]
    fn discovery_uses_only_new_top_level_transcripts_in_the_encoded_folder() {
        let scratch = crate::testing::Scratch::new("claude-switch-discovery");
        let config = scratch.to_path_buf();
        let cwd = Path::new(r"C:\Work\rail yard");
        let dir = project(&config, cwd);
        assert_eq!(dir, config.join("projects").join("C--Work-rail-yard"));
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(discover(&dir, cwd, UNIX_EPOCH, id).unwrap(), None);
        fs::create_dir_all(dir.join("subagents")).unwrap();
        fs::write(dir.join("subagents/scout.jsonl"), b"{}\n").unwrap();
        fs::write(dir.join("note.txt"), b"").unwrap();
        let file = dir.join(format!("{id}.jsonl"));
        fs::write(&file, b"{}\n").unwrap();
        fs::write(dir.join("fedcba98-7654-3210-fedc-ba9876543210.jsonl"), b"{}\n").unwrap();
        let created = fs::metadata(&file).unwrap().created().unwrap();
        assert_eq!(discover(&dir, cwd, created, id).unwrap().as_ref(), Some(&file));
        assert_eq!(discover(&dir, cwd, created + Duration::from_secs(1), id).unwrap(), None);
        assert_eq!(discover(&dir, cwd, UNIX_EPOCH, "11234567-89ab-cdef-0123-456789abcdef").unwrap(), None);
        fs::write(&file, b"{\"cwd\":\"C:/Work/rail.yard\"}\n").unwrap();
        assert_eq!(discover(&dir, cwd, UNIX_EPOCH, id).unwrap(), None);
        fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_rewinds_next_prompt_drops_the_replaced_turns_and_keeps_the_generation() {
        let dir = crate::testing::unique("cs-model-rewind");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let line = |v: serde_json::Value| format!("{v}\n");
        let prompt = |uuid: &str, parent: Option<&str>, text: &str| {
            line(serde_json::json!({"type":"user","uuid":uuid,"parentUuid":parent,"message":{"content":text}}))
        };
        let answer = |uuid: &str, parent: &str, text: &str| {
            line(serde_json::json!({"type":"assistant","uuid":uuid,"parentUuid":parent,
                "message":{"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}}))
        };
        let two = prompt("u1", None, "one")
            + &answer("a1", "u1", "first")
            + &prompt("u2", Some("a1"), "two")
            + &answer("a2", "u2", "second");
        fs::write(&path, two).unwrap();
        let (wake, events) = std::sync::mpsc::channel();
        let mut model = Model::new(Source::File(path.clone()), dir.clone(), move || {
            let _ = wake.send(());
        });
        let texts = |model: &Model| -> Vec<String> {
            model
                .items
                .values()
                .filter_map(|item| match &item.kind {
                    ItemKind::Prompt { text, .. } => Some(format!("> {text}")),
                    ItemKind::Assistant { markdown, .. } => Some(markdown.clone()),
                    _ => None,
                })
                .collect()
        };
        let settle = |model: &mut Model, want: usize| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                model.poll();
                let _ = events.recv_timeout(Duration::from_millis(50));
                model.collect();
                if texts(model).len() == want {
                    break;
                }
            }
        };
        settle(&mut model, 4);
        assert_eq!(texts(&model), ["> one", "first", "> two", "second"]);
        let generation = model.generation;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, prompt("u3", Some("a1"), "two again").as_bytes()).unwrap();
        settle(&mut model, 3);
        assert_eq!(texts(&model), ["> one", "first", "> two again"]);
        assert_eq!(model.generation, generation, "the same reader: pages, pictures and recall go on");
        drop(model);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_idle_poll_picks_up_saved_worker_effort_and_retries_pending_writes() {
        use claude_switch_core::Roots;
        use claude_switch_core::bridge::{WorkerCall, calls::Calls};
        use claude_switch_core::marks::Marks;
        use serde_json::json;

        const S1: &str = "11111111-1111-4111-8111-111111111111";
        const S2: &str = "22222222-2222-4222-8222-222222222222";
        const S3: &str = "33333333-3333-4333-8333-333333333333";

        let dir = crate::testing::Scratch::created("cs-model-idle-worker-calls");
        let roots = Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        let bridge_dir = dir.join("bridge");
        fs::create_dir_all(&bridge_dir).unwrap();
        let mut marks = Marks::load(&roots).unwrap();
        assert!(marks.set_parent(S2, S1));
        marks.save(&roots).unwrap();

        fs::write(
            bridge_dir.join("job_ab_1-review.json"),
            r#"{"id":"job_ab_1-review","status":"running","label":"review","worker":"deep"}"#,
        )
        .unwrap();

        let make_worker = |path: PathBuf| Worker {
            source: Source::File(path),
            cwd: dir.to_path_buf(),
            initial_bytes: CHUNK,
            root: None,
            child: None,
            session: None,
            generation: 0,
            chat: Default::default(),
            refs: Default::default(),
            shells: Default::default(),
            root_shells: Default::default(),
            monitor_expiry: None,
            monitor_source: None,
            inherited_monitors: Default::default(),
            mcp_tasks: Default::default(),
            launched: Default::default(),
            workflows: Default::default(),
            watched: Default::default(),
            shell_logs: ShellLogs::new(&dir, &dir),
            read_to: None,
        };

        // 1. An idle pane showing the bridge fallback picks up saved effort once another window writes it.
        let s2_path = dir.join(format!("{S2}.jsonl"));
        let s2_lines = format!(
            "{}\n{}\n",
            json!({"type":"assistant","timestamp":"2026-12-04T10:00:00Z",
                "message":{"content":[{"id":"w1","type":"tool_use","name":"mcp__workers__result","input":{"jobs":["job_ab_1-review"],"wait_seconds":0}}]}}),
            json!({"type":"user","timestamp":"2026-12-04T10:00:01Z",
                "message":{"content":[{"type":"tool_result","tool_use_id":"w1","content":[{"type":"text","text":"job_ab_1-review still running 60s (limit 5400s, idle 1200s, 1200s with a tool in flight)"}]}]}})
        );
        fs::write(&s2_path, s2_lines).unwrap();

        let mut store = crate::worker_calls::Store::new(roots.clone());
        let mut worker = make_worker(s2_path);
        let first = worker
            .run_with(Command::Poll, |tasks, s, rec| store.fill(tasks, s, rec, std::slice::from_ref(&bridge_dir), 100))
            .unwrap();
        let Some(Event::Update(u)) = first else { panic!("expected initial update") };
        let initial_tasks = u.mcp_tasks.expect("initial mcp_tasks");
        assert_eq!(initial_tasks.len(), 1);
        assert_eq!(initial_tasks[0].worker_call.as_deref().and_then(|c| c.effort.as_deref()), None);

        // Another window saves the real call with effort.
        let saved_call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let mut other_calls = Calls::default();
        assert!(other_calls.remember(S1, "job_ab_1-review", &Arc::new(saved_call.clone()), 101));
        other_calls.save(&Calls::path(&roots)).unwrap();

        // Next ordinary poll with no transcript change must still update mcp_tasks.
        let idle = worker
            .run_with(Command::Poll, |tasks, s, rec| store.fill(tasks, s, rec, std::slice::from_ref(&bridge_dir), 102))
            .unwrap();
        let Some(Event::Update(u)) = idle else { panic!("idle poll should emit updated mcp_tasks") };
        let refreshed_tasks = u.mcp_tasks.expect("updated mcp_tasks");
        assert_eq!(refreshed_tasks[0].worker_call.as_deref(), Some(&saved_call));

        // 2. A blocked save is retried on the next idle poll (even on a pane with no MCP tasks).
        let s1_path = dir.join(format!("{S1}.jsonl"));
        let s1_lines = format!(
            "{}\n{}\n",
            json!({"type":"assistant","timestamp":"2026-12-04T10:00:00Z",
                "message":{"content":[{"id":"run","type":"tool_use","name":"mcp__workers__run","input":{"worker":"flash","effort":"medium","label":"tests","prompt":"p"}}]}}),
            json!({"type":"user","timestamp":"2026-12-04T10:00:01Z",
                "message":{"content":[{"type":"tool_result","tool_use_id":"run","content":[{"type":"text","text":"MCP tool \"workers/run\" started server-side task job_ab_2-tests. It was moved to the background as task k1 and keeps running on the server; you'll receive a notification with the result when it completes."}]}]}})
        );
        fs::write(&s1_path, s1_lines).unwrap();

        let s3_path = dir.join(format!("{S3}.jsonl"));
        fs::write(&s3_path, "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n").unwrap();
        let mut empty_worker = make_worker(s3_path);
        let _ = empty_worker
            .run_with(Command::Poll, |tasks, s, rec| store.fill(tasks, s, rec, std::slice::from_ref(&bridge_dir), 199))
            .unwrap();

        let calls_path = Calls::path(&roots);
        let lock = claude_switch_core::lock_app_file(&calls_path).unwrap();
        let mut writer_worker = make_worker(s1_path);
        let _ = writer_worker
            .run_with(Command::Poll, |tasks, s, rec| store.fill(tasks, s, rec, std::slice::from_ref(&bridge_dir), 200))
            .unwrap();
        assert!(store.has_pending(), "save was blocked by the lock and stays pending");
        assert!(Calls::load(&calls_path).get(S1, "job_ab_2-tests").is_none());

        drop(lock);
        // Ordinary idle poll on an already-loaded pane with no transcript change and no MCP tasks.
        let _ = empty_worker
            .run_with(Command::Poll, |tasks, s, rec| store.fill(tasks, s, rec, std::slice::from_ref(&bridge_dir), 201))
            .unwrap();
        assert!(!store.has_pending(), "idle poll retried and flushed the pending write");
        assert_eq!(
            Calls::load(&calls_path).get(S1, "job_ab_2-tests").as_deref().and_then(|c| c.effort.as_deref()),
            Some("medium")
        );
    }
}
