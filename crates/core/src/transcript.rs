//! Incremental, read-only views of Claude Code JSONL transcripts.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(crate) mod handover;

/// A native replacement is valid only where its writer expected to append it.
/// Older records without an offset still replay.
pub fn native_record_at(record: &serde_json::Value, offset: u64) -> bool {
    record["replacesAt"].as_u64().is_none_or(|at| at == offset)
}

const MAX_PICTURE: usize = 32 * 1024 * 1024;
pub(crate) const MAX_LINE: usize = 48 * 1024 * 1024;
/// The most of a session's history before its tail read for background work (`scan_head`).
const HEAD_SCAN: u64 = 64 * 1024 * 1024;
const MAX_SIDECAR: u64 = 1024 * 1024;
/// Allow for quiet stretches during a model response or tool call, but let an unrecorded exit age out.
const AGENT_FRESHNESS: Duration = Duration::from_secs(120);
const EARLIER_CHUNK: u64 = 256 * 1024;
const EARLIER_BYTES: u64 = 8 * 1024 * 1024;
const EARLIER_ITEMS: usize = 20;
const EARLIER_PROMPTS: usize = 3;
mod active;
pub(crate) use active::Branch;
pub use active::ConversationHistory;
mod background;
mod chat;
pub use background::{
    BackgroundCarry, BackgroundProgress, BackgroundShell, BackgroundWatch, BackgroundWork, LaunchKind, Launched,
    McpStatus, McpTask, MonitorCarry, ResultDetails, ShellKind, ShellStatus, UNSEEN_TASK_MS, is_mcp_start_result,
};
mod decode;
mod denial;
pub use denial::{Denial, DenialKind};
pub(crate) mod incoming;
mod local;
pub use local::escape_len;
mod memory;
mod native_tasks;
pub use memory::{Details, Memory};
mod notices;
pub use chat::{
    ChatInfo, Hunk, Patch, Phase as ChatPhase, PriorTurn, Question, QuestionOption, RenameConfirmation, ToolCard,
};
mod tail;
mod workflow;
mod workflow_reader;
use decode::*;
pub(crate) use decode::{LineKind, line_kind};
use tail::Tail;
use tail::bounded_line;
use workflow::is_agent_path;
pub use workflow::{
    AgentRun, PhaseMeta, WorkflowAgent, WorkflowEnd, WorkflowLaunch, WorkflowMeta, WorkflowPhase, WorkflowRun,
    parse_meta,
};

/// Stable across appends and history loads, but not across a reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ItemId {
    pub offset: u64,
    pub block: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub line_offset: u64,
    pub line_len: usize,
    pub media_type: String,
    pub base64_len: usize,
    generation: u64,
    block: usize,
    result_block: Option<usize>,
    // In-memory transcripts have no JSONL reader. Share the snapshot across
    // the outbox, transcript, draft and preview worker.
    inline: Option<std::sync::Arc<Inline>>,
}

// The digest is computed once, where the picture is acquired. Draws and
// autosave plans can compare or name large pictures without scanning them.
#[derive(Debug)]
struct Inline {
    digest: [u8; 32],
    data: Storage,
}

#[derive(Debug)]
enum Storage {
    Memory(Vec<u8>),
    Temporary(std::sync::Mutex<File>),
}

impl PartialEq for Inline {
    fn eq(&self, other: &Self) -> bool {
        // A storage change must reach the view so it releases the old bytes.
        self.digest == other.digest && std::mem::discriminant(&self.data) == std::mem::discriminant(&other.data)
    }
}
impl Eq for Inline {}

impl Picture {
    pub fn inline(media_type: &str, bytes: Vec<u8>) -> Self {
        Self {
            line_offset: 0,
            line_len: 0,
            media_type: media_type.to_owned(),
            base64_len: bytes.len().div_ceil(3) * 4,
            generation: 0,
            block: 0,
            result_block: None,
            inline: Some(std::sync::Arc::new(Inline {
                digest: ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref().try_into().unwrap(),
                data: Storage::Memory(bytes),
            })),
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match &self.inline.as_ref()?.data {
            Storage::Memory(bytes) => Some(bytes),
            Storage::Temporary(_) => None,
        }
    }

    pub fn digest(&self) -> Option<&[u8; 32]> {
        self.inline.as_ref().map(|i| &i.digest)
    }

    /// Move this reference to a private, delete-on-close file. Other owners
    /// (in particular a staged send) retain their own immutable snapshot.
    pub fn spill(&mut self, mut file: File) -> io::Result<()> {
        use std::io::Write;
        if let Some(bytes) = self.bytes() {
            // tempfile's Unix fallback can return an open file even when
            // unlink failed. Never write picture data to a file still named.
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) != 0 {
                return Err(io::Error::other("Picture spill file is still linked"));
            }
            file.write_all(bytes)?;
            self.inline = Some(std::sync::Arc::new(Inline {
                digest: *self.digest().unwrap(),
                data: Storage::Temporary(std::sync::Mutex::new(file)),
            }));
        }
        Ok(())
    }

    /// Called by preview or session workers, never by the painter.
    pub fn resident(&self) -> io::Result<Self> {
        use std::io::Seek;
        if let Some(inline) = &self.inline
            && let Storage::Temporary(file) = &inline.data
        {
            let mut file = file.lock().map_err(|_| io::Error::other("Picture unavailable"))?;
            file.rewind()?;
            let mut bytes = Vec::new();
            file.by_ref().take(self.base64_len as u64).read_to_end(&mut bytes)?;
            let picture = Self::inline(&self.media_type, bytes);
            if picture.digest() != self.digest() {
                return Err(io::Error::other("Picture data changed"));
            }
            return Ok(picture);
        }
        Ok(self.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Exit(i32),
    Ok,
    Failed,
}

/// The newest records of a transcript's tail: what the chat says, the final answer of its latest
/// ended turn (where and what), and the newest Stop hook feedback in that turn.
pub type TailTurn = (ChatInfo, Option<(u64, String)>, Option<u64>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Compaction,
    ApiError,
    /// Claude's readable thinking.
    Thought,
    HookError,
    /// A message a hook asked Claude Code to show (`systemMessage`).
    HookMessage,
    /// A hook refused the prompt.
    PromptBlocked,
    /// A Stop or SubagentStop hook's feedback ("Stop hook feedback:"): a blocking hook sent
    /// Claude back to work.
    StopHook,
    /// A Stop hook stopped Claude (`continue: false`; the summary's `preventedContinuation`),
    /// with its `stopReason`.
    HookStopped,
    Memory,
    /// The session recap shown on returning to the terminal.
    Recap,
    /// Another banner Claude Code marked as a warning.
    Info,
    /// Claude Code's own record of an Esc: "[Request interrupted by user]" (or "… for tool use").
    Interrupted,
    PeerMessage,
    MonitorEvent,
    TaskNotification,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Prompt {
        text: String,
        /// Claude Code writes the stream sender’s UUID on the user record.
        uuid: Option<String>,
        /// Where in `text` each long paste stands, in order: Claude Code recorded it inside
        /// `<pasted_content>` tags, which are taken out. Chat shows each as a card.
        pastes: Vec<std::ops::Range<usize>>,
        pictures: Vec<Picture>,
        synthetic: bool,
        /// Sent while a turn ran (a `queued_command` record): Claude Code hands it to the running
        /// turn, so it starts no turn (its rewind list shows it all the same).
        queued: bool,
    },
    Assistant {
        markdown: String,
        /// A thinking block's text, shown as an answer line when Claude Code shows thinking as
        /// updates. What Claude thought, not what it said: never read as the turn's answer (a
        /// goal's status line).
        thought: bool,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        file_path: Option<String>,
        state: ToolState,
        duration_ms: Option<u64>,
        pictures: Vec<Picture>,
        subagent: Option<String>,
        card: Option<ToolCard>,
        /// Claude Code refused the call (the user's No, a rule, auto mode): it never ran. Boxed:
        /// few calls are denied, and every item would carry the room.
        denial: Option<Box<Denial>>,
    },
    Notice {
        kind: NoticeKind,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub timestamp: Option<String>,
    pub kind: ItemKind,
}

pub fn timestamp_ms(timestamp: &str) -> Option<i64> {
    chat::clock_ms(timestamp)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub content: String,
    pub status: TaskStatus,
    /// Its current state was set in a turn a rewind replaced. Claude Code keeps such a task (its
    /// own task files still hold it after the rewind, recorded with 2.1.332), so Chat lists it too,
    /// marked.
    pub rewound: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subagent {
    pub id: String,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub model: Option<String>,
    /// The effort its newest reply was made at (`low` to `max`), from its own transcript.
    pub effort: Option<String>,
    /// Claude Code's colour for it (`red`, `blue`, `green`, `yellow`, `purple`, `orange`, `pink`,
    /// `cyan`), when its sidecar names one.
    pub color: Option<String>,
    /// How it ended and where that was read; `None` while nothing in the files says it ended
    /// (it may run, or have ended without a record: see [`AgentEnd`]).
    pub end: Option<(AgentEnd, EndSource)>,
    /// Its transcript was written recently and no loaded record says it ended. Rechecked on polls.
    pub recently_written: bool,
    /// The latest turn in its own transcript has a tool call without a matching result.
    pub tool_pending: bool,
    /// Newest still-unmatched call's time (a known lower bound for an undated call).
    pub pending_call_ms: Option<i64>,
    /// When its newest model call was sent, while no answer followed it (an `api-request`
    /// record with no later assistant or user record): the model may think for minutes without
    /// a write.
    pub request_ms: Option<i64>,
    pub spawn_depth: Option<u64>,
    pub tool_use_id: Option<String>,
    /// It stopped with background work of its own still running (its shells, monitors or agents)
    /// and may resume when that reports: the session's notice says so, or its own transcript
    /// ends with open launches. Then `end` is `None` (owner, 2026-12-01).
    pub waiting: bool,
    /// Where the wait comes from; `None` when it does not wait.
    pub wait_source: Option<WaitSource>,
    /// The end the wait took the place of (a result, sidecar, final answer): what the agent
    /// would have shown without it. The goal gate reads it so a wait changes nothing there.
    pub held_end: Option<(AgentEnd, EndSource)>,
    pub started_at: Option<String>,
    pub last_activity_at: Option<String>,
    pub tool_calls: usize,
    pub last_tool_summary: Option<String>,
}

/// What says a subagent waits on its own background work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitSource {
    /// The session's notification.
    Notice,
    /// Only its own transcript: launches left open after its final answer.
    OwnFile,
}

/// How a subagent's work ended. Claude Code 2.1.332 writes `finished: true` into the agent's
/// sidecar when it ends (also when it was stopped) and never `false`, so a running agent and one
/// whose end went unrecorded (a closed or crashed session) both have no end. The terminal's agent
/// list and recent writes to the agent's transcript can give further evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    Finished,
    /// Stopped by the user (the agent list's `x`, TaskStop) or by Claude Code.
    Stopped,
    /// Esc during its turn: its transcript, or its foreground call's result, says so.
    Interrupted,
    Failed,
}

/// Where an agent's end was read, the most direct first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndSource {
    /// The `<task-notification>` a background agent reports through.
    Notification,
    /// A successful TaskStop of an agent that waited on its own work (no notification follows).
    Stop,
    /// The result of the Agent call that ran it in the foreground.
    Result,
    /// Claude Code's `agent-<id>.meta.json` (`finished`, `stoppedByUser`, `sweptByStop`).
    Sidecar,
    /// The agent's own transcript ends with its final answer or an interruption.
    Transcript,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Drop all previously displayed IDs and picture references before applying this update.
    pub reset: bool,
    pub added: BTreeSet<ItemId>,
    /// Previously visible items only; an item added and updated in this batch is just `added`.
    pub updated: BTreeSet<ItemId>,
    pub tasks_changed: bool,
    pub subagents_changed: bool,
    pub background_changed: bool,
    /// Items left or joined the active branch (a prompt after a rewind): show `items()` afresh.
    pub branch_changed: bool,
}

pub struct Reader {
    tail: Tail,
    view: View,
    agents: BTreeMap<String, AgentFollow>,
    subagent_dir: Option<PathBuf>,
    /// The workflow runs' folders, followed. Their agents are not in `agents`: a workflow's agents
    /// appear only in its run's row.
    workflows: workflow::Runs,
    /// The history before the tail is still to be scanned for background work
    /// ([`Reader::scan_head_pending`]): set when the tail is read afresh (an open, a reset).
    head_pending: bool,
}

impl Reader {
    /// Open a session (or an agent transcript). The initial transcript read is bounded by `chunk_bytes`.
    /// A zero bound is allowed; historical loads have their own budget.
    pub fn open(path: impl AsRef<Path>, chunk_bytes: usize) -> io::Result<Self> {
        Self::open_with_initial(path, chunk_bytes, chunk_bytes)
    }

    /// A larger first read need not increase the budget after a replacement or reset.
    pub fn open_with_initial(path: impl AsRef<Path>, initial_bytes: usize, chunk_bytes: usize) -> io::Result<Self> {
        let mut reader = Self::open_tail_first(path, initial_bytes, chunk_bytes)?;
        reader.scan_head_pending()?;
        Ok(reader)
    }

    /// As [`open_with_initial`](Self::open_with_initial) with the history before the tail not yet
    /// scanned for background work: the window shows the tail at once, and its worker then calls
    /// [`scan_head_pending`](Self::scan_head_pending), which may take a while on a long session.
    pub fn open_tail_first(path: impl AsRef<Path>, initial_bytes: usize, chunk_bytes: usize) -> io::Result<Self> {
        let mut reader = Self::open_transcript(path.as_ref(), initial_bytes)?;
        reader.head_pending = !reader.view.is_agent;
        reader.tail.chunk = chunk_bytes;
        reader.refresh_agents(&mut Changes::default(), SystemTime::now())?;
        reader.refresh_workflows(&mut Changes::default())?;
        Ok(reader)
    }

    /// The history before the tail is still to be scanned (after an open with
    /// [`open_tail_first`](Self::open_tail_first), or a reset of a replaced file).
    pub fn head_pending(&self) -> bool {
        self.head_pending
    }

    /// Scans the history before the tail for background work when that is still to be done
    /// (`scan_head`), and settles the agents and workflow runs on what it found.
    pub fn scan_head_pending(&mut self) -> io::Result<Changes> {
        let mut changes = Changes::default();
        if !std::mem::take(&mut self.head_pending) {
            return Ok(changes);
        }
        self.scan_head()?;
        changes.background_changed = true;
        self.settle_agents(&mut changes);
        self.refresh_workflows(&mut changes)?;
        Ok(changes)
    }

    /// The records before the tail just read, for the background work alone: the launches of
    /// workflows, agents, shells and MCP tasks, their notices, stops and messages. A run launched
    /// long before the session's last 256 KB kept no row once the tab was read afresh (owner,
    /// 2026-12-02: a workflow launched 790 KB before the end of a 10 MB transcript vanished from
    /// the Agents page while it ran), and an agent's end notice that far back was not known. No
    /// conversation item is made; paging the same records in later finds the same work (each is
    /// kept by its place in the file). At most [`HEAD_SCAN`] bytes, the newest; only records that
    /// can carry such work are parsed.
    fn scan_head(&mut self) -> io::Result<()> {
        let head = self.tail.head();
        if head == 0 || self.view.is_agent {
            return Ok(());
        }
        let from = head.saturating_sub(HEAD_SCAN);
        let mut file = File::open(&self.tail.path)?;
        io::Seek::seek(&mut file, io::SeekFrom::Start(from))?;
        let mut reader = io::BufReader::with_capacity(256 * 1024, file.take(head - from));
        let (mut line, mut offset) = (Vec::new(), from);
        // Started inside a record: it is not whole, so it is skipped like an oversized one.
        let mut first = from != 0;
        loop {
            line.clear();
            let mut oversized = false;
            let (read, whole) = bounded_line(&mut reader, &mut line, &mut oversized, MAX_LINE)?;
            if read == 0 {
                break;
            }
            if whole && !oversized && !std::mem::take(&mut first) {
                self.view.background_line(offset, &line);
            }
            first = false;
            offset += read;
        }
        Ok(())
    }

    /// Only the bounded main transcript tail, with no subagent or sidecar reads.
    pub fn chat_tail(path: &Path, chunk_bytes: usize) -> io::Result<ChatInfo> {
        Ok(Self::open_transcript(path, chunk_bytes)?.chat())
    }

    /// As [`Self::chat_tail`], with the final text of the latest turn when that turn has ended
    /// (with its offset): the last answer text (not a thought) since the turn's prompt or
    /// delivery, which is the record that ended the turn, with no tool call or other answer after
    /// it. What the rollover watcher reads a marker from.
    pub fn chat_tail_answer(path: &Path, chunk_bytes: usize) -> io::Result<(ChatInfo, Option<(u64, String)>)> {
        Self::chat_tail_turn(path, chunk_bytes).map(|(info, answer, _)| (info, answer))
    }

    /// As [`chat_tail_answer`](Self::chat_tail_answer), with where the newest "Stop hook feedback"
    /// of the latest turn is recorded: a blocking Stop hook sent Claude back to work there. Claude
    /// Code writes that record after the answer it blocked and before the next one, and it does
    /// not move [`ChatInfo::latest`].
    pub fn chat_tail_turn(path: &Path, chunk_bytes: usize) -> io::Result<TailTurn> {
        let reader = Self::open_transcript(path, chunk_bytes)?;
        let info = reader.chat();
        let answer = reader.final_answer(&info);
        let from = info.prompt.max(info.delivery).map_or(0, |at| at.saturating_add(1));
        let fed_back = reader
            .items()
            .rev()
            .take_while(|(id, _)| id.offset >= from)
            .find(|(_, item)| matches!(item.kind, ItemKind::Notice { kind: NoticeKind::StopHook, .. }))
            .map(|(id, _)| id.offset);
        Ok((info, answer, fed_back))
    }

    fn final_answer(&self, info: &ChatInfo) -> Option<(u64, String)> {
        let (latest, phase) = info.latest?;
        if phase != ChatPhase::EndTurn || info.pending.is_some() || info.delivery.is_some_and(|d| d >= latest) {
            return None;
        }
        let from = info.prompt.max(info.delivery).map_or(0, |at| at.saturating_add(1));
        let in_turn = || self.items().filter(move |(id, _)| id.offset >= from && id.offset <= latest);
        let (id, text) = in_turn().rev().find_map(|(id, item)| match &item.kind {
            ItemKind::Assistant { markdown, thought: false } if !markdown.trim().is_empty() => Some((id, markdown)),
            _ => None,
        })?;
        let after = in_turn()
            .any(|(at, item)| at > id && matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Assistant { .. }));
        (id.offset == latest && info.ends_with(id) && !after).then(|| (id.offset, text.clone()))
    }

    fn open_transcript(path: &Path, chunk_bytes: usize) -> io::Result<Self> {
        let is_agent = is_agent_path(path);
        let subagent_dir = (!is_agent).then(|| path.with_extension("").join("subagents"));
        let mut reader = Self {
            tail: Tail::open(path, chunk_bytes)?,
            view: View { is_agent, ..View::default() },
            agents: BTreeMap::new(),
            subagent_dir,
            workflows: workflow::Runs::default(),
            head_pending: false,
        };
        reader.initial(&mut Changes::default())?;
        Ok(reader)
    }

    /// The items on the conversation's active branch, in transcript order.
    pub fn items(&self) -> impl DoubleEndedIterator<Item = (ItemId, &Item)> {
        self.view.items.iter().filter(|(id, _)| !self.view.active.hides(id.offset)).map(|(&id, item)| (id, item))
    }

    /// The session's background shells. One started in a turn a rewind replaced is left out once it
    /// is known to have ended; a rewind stops no process, so a running one stays (with Stop).
    pub fn background_shells(&self) -> Vec<BackgroundShell> {
        self.background_shells_at(crate::usage::now_ms() as i64)
    }

    /// As of this wall time in Unix milliseconds, including any finite monitor expiry.
    pub fn background_shells_at(&self, now_ms: i64) -> Vec<BackgroundShell> {
        let mut shells = self.view.background.shells(now_ms);
        shells.retain(|s| s.status == ShellStatus::Running || !self.view.active.hides(s.tool.offset));
        shells
    }

    /// Add the open monitors inherited from the previous session in this process.
    /// Reports in this reader name their task id even though their launch is elsewhere.
    pub fn background_shells_with_monitors(&self, now_ms: i64, carry: &MonitorCarry) -> Vec<BackgroundShell> {
        let mut shells = self.background_shells_at(now_ms);
        for shell in &mut shells {
            carry.reconcile(shell);
        }
        for row in carry.rows(now_ms, &self.view.background) {
            if !shells.iter().any(|s| s.id == row.id) {
                shells.push(row);
            }
        }
        // As the Reader's own rows: running first, then newest first. A carried row's tool id
        // comes from the earlier transcript, so among running rows it keeps its place by status.
        shells.sort_by_key(|s| s.status != ShellStatus::Running);
        shells
    }

    /// The session's background MCP tasks, as far as the transcript records them; as for shells,
    /// one from a replaced turn only while it runs.
    pub fn mcp_tasks(&self) -> Vec<McpTask> {
        self.mcp_tasks_with(&MonitorCarry::default(), crate::usage::now_ms() as i64)
    }

    /// As [`Reader::mcp_tasks`], with the open MCP tasks `carry` brings from the session the
    /// process left, and the worker jobs only a `result` call names; those end at the latest
    /// [`background::UNSEEN_TASK_MS`] after their last sign of life (`now_ms` decides).
    pub fn mcp_tasks_with(&self, carry: &MonitorCarry, now_ms: i64) -> Vec<McpTask> {
        let mut tasks = self.view.background.mcp_tasks_with(carry.mcp(), now_ms);
        tasks.retain(|t| t.status == McpStatus::Running || !self.view.active.hides(t.tool.offset));
        tasks
    }

    /// The agents and workflows a call's result moved to the background; as for shells, one from
    /// a replaced turn only while nothing says it is over.
    pub fn launched(&self) -> Vec<Launched> {
        let mut launched = self.view.background.launched();
        launched.retain(|t| t.open || !self.view.active.hides(t.at.offset));
        launched
    }

    pub fn result_details(&self, id: ItemId) -> Option<&ResultDetails> {
        let ItemKind::Tool { id: tool, .. } = &self.item(id)?.kind else { return None };
        self.view.results.get(tool).map(|(_, r)| &r.details)
    }

    pub fn chat(&self) -> ChatInfo {
        let mut info = self.view.chat.clone();
        info.sample = self.tail.sample();
        info.generation = self.view.generation;
        let newest = self.view.active.newest();
        info.continued_in =
            self.view.continued.as_ref().filter(|(at, _)| newest.is_none_or(|n| n < *at)).map(|(_, id)| id.clone());
        // A delivery can reveal a rewind before a new human prompt is recorded.
        if info.prompt.is_some_and(|at| self.view.active.hides(at)) {
            info.prompt = self.items().rev().find_map(|(id, item)| {
                matches!(item.kind, ItemKind::Prompt { synthetic: false, queued: false, .. }).then_some(id.offset)
            });
        }
        // A rewound message no longer counts as the latest typed one (none earlier is looked for).
        info.message_prompt = info.message_prompt.filter(|&at| !self.view.active.hides(at));
        info.latest = info.latest.filter(|(at, _)| !self.view.active.hides(*at));
        info.closed_at = info.closed_at.filter(|&at| !self.view.active.hides(at));
        info.delivery = info.delivery.filter(|at| !self.view.active.hides(*at));
        info.boundaries.retain(|at, _| !self.view.active.hides(*at));
        info.pending =
            self.items().rev().take_while(|(id, _)| info.prompt.is_none_or(|prompt| id.offset > prompt)).find_map(
                |(id, item)| matches!(item.kind, ItemKind::Tool { state: ToolState::Running, .. }).then_some(id.offset),
            );
        let polling = |(id, at): (&String, &u64)| {
            !self.view.results.contains_key(id)
                && info.prompt.is_none_or(|prompt| *at > prompt)
                && !self.view.active.hides(*at)
        };
        info.polling = self.view.polls.iter().any(polling);
        info
    }

    pub fn item(&self, id: ItemId) -> Option<&Item> {
        self.view.items.get(&id).filter(|_| !self.view.active.hides(id.offset))
    }

    /// The successful writes and edits of turns a rewind replaced (off the active branch, so not in
    /// [`items`](Self::items)). A rewind may leave their changes on disk ("Restore conversation"
    /// keeps the code, and the transcript does not say which was chosen), so the Files page still
    /// lists them, marked.
    pub fn replaced_writes(&self) -> Vec<(ItemId, Item)> {
        self.view
            .items
            .iter()
            .filter(|(id, item)| {
                self.view.active.hides(id.offset)
                    && matches!(&item.kind, ItemKind::Tool { name, state: ToolState::Ok, file_path: Some(_), .. }
                        if matches!(name.as_str(), "Write" | "Edit"))
            })
            .map(|(&id, item)| (id, item.clone()))
            .collect()
    }

    pub fn tasks(&self) -> &[Task] {
        &self.view.tasks
    }

    /// The session's subagents. One whose call is in a turn a rewind replaced is left out once its
    /// end is known ([`Subagent::end`], from a notification, its result, its sidecar or its own
    /// transcript); a rewind does not stop it, so one nothing says has ended (it may run) stays.
    pub fn subagents(&self) -> impl Iterator<Item = &Subagent> {
        let replaced = |info: &Subagent| {
            info.tool_use_id
                .as_ref()
                .and_then(|tool| self.view.tools.get(tool))
                .is_some_and(|at| self.view.active.hides(at.offset))
        };
        self.agents.values().map(|agent| &agent.info).filter(move |info| info.end.is_none() || !replaced(info))
    }

    pub fn open_subagent(&self, id: &str, chunk_bytes: usize) -> io::Result<Self> {
        if let Some(agent) = self.agents.get(id) {
            return Self::open(&agent.tail.path, chunk_bytes);
        }
        // An agent of a workflow run: its file is in the run's folder, and it is a subagent there
        // too (`is_agent_path`).
        let path = self.workflows.follows.values().find_map(|run| run.agent_path(id));
        Self::open(path.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?, chunk_bytes)
    }

    /// Whether `id` is a subagent of the session or an agent of one of its workflow runs.
    pub fn knows_agent(&self, id: &str) -> bool {
        self.agents.contains_key(id) || self.workflows.follows.values().any(|run| run.knows(id))
    }

    pub fn has_earlier(&self) -> bool {
        self.tail.has_earlier()
    }

    /// Where the records read so far end: every record that starts before it has been read
    /// (or lies in the history before the tail), and none after it.
    pub fn read_to(&self) -> u64 {
        self.tail.complete_to()
    }

    /// How far the file has been looked at: past [`Reader::read_to`] by a record still being
    /// written.
    pub fn read_through(&self) -> u64 {
        self.tail.offset()
    }

    /// Prepend a page of visible conversation, or as much as fits in the history read budget.
    pub fn earlier(&mut self) -> io::Result<Changes> {
        let mut changes = Changes::default();
        if self.tail.replaced()? {
            // The next poll refreshes agent statistics; they are not part of this bounded read.
            return self.reset();
        }
        let mut remaining = EARLIER_BYTES - tail::CHECKPOINT_BYTES;
        while remaining > 0 && self.tail.has_earlier() {
            let view = &mut self.view;
            remaining -= self
                .tail
                .earlier(remaining.min(EARLIER_CHUNK), |offset, line| view.line(offset, line, &mut changes))?;
            // Don't recompute the active branch until the unfiltered additions could fill a page.
            if view.history_page_ready(&changes, false) {
                view.finish_branch(&mut changes);
                if view.history_page_ready(&changes, true) {
                    break;
                }
            }
        }
        self.view.finish(&mut changes);
        self.settle_agents(&mut changes);
        Ok(changes)
    }

    /// Consume new complete lines, keeping a partial last line for the next call. If the initial
    /// byte window started inside that line, it belongs to `earlier()` once complete, unless a
    /// history load already recovered its prefix.
    pub fn poll(&mut self) -> io::Result<Changes> {
        let mut changes = if self.tail.replaced()? {
            self.reset()?
        } else {
            let mut changes = Changes::default();
            let view = &mut self.view;
            self.tail.append(|offset, line| view.line(offset, line, &mut changes))?;
            view.finish(&mut changes);
            changes
        };
        self.refresh_agents(&mut changes, SystemTime::now())?;
        self.refresh_workflows(&mut changes)?;
        Ok(changes)
    }

    pub fn load_picture(&mut self, picture: &Picture) -> io::Result<Vec<u8>> {
        if picture.generation != self.view.generation || self.tail.replaced()? {
            return Err(invalid_picture("stale picture reference"));
        }
        if picture.base64_len > MAX_PICTURE.div_ceil(3) * 4 {
            return Err(invalid_picture("picture exceeds 32 MiB"));
        }
        if picture.line_len > MAX_LINE {
            return Err(invalid_picture("containing line exceeds the transcript line limit"));
        }
        let line = self.tail.read(picture.line_offset, picture.line_len as u64)?;
        let value: Value = serde_json::from_slice(&line).map_err(|_| invalid_picture("invalid picture line"))?;
        // A message sent while a turn ran keeps its blocks in its queued_command attachment.
        let content =
            if value["type"] == "attachment" { &value["attachment"]["prompt"] } else { &value["message"]["content"] };
        let block = &content[picture.block];
        let block = match picture.result_block {
            Some(index) => &block["content"][index],
            None => block,
        };
        let (media, data) = image_source(block).ok_or_else(|| invalid_picture("missing picture block"))?;
        if media != picture.media_type || data.len() != picture.base64_len {
            return Err(invalid_picture("picture reference no longer matches"));
        }
        decode_base64(data.as_bytes(), MAX_PICTURE)
    }

    fn initial(&mut self, changes: &mut Changes) -> io::Result<()> {
        let view = &mut self.view;
        self.tail.initial(|offset, line| view.line(offset, line, changes))?;
        view.finish(changes);
        Ok(())
    }

    fn reset(&mut self) -> io::Result<Changes> {
        self.tail = Tail::open(&self.tail.path, self.tail.chunk)?;
        self.view = View { is_agent: self.view.is_agent, generation: self.view.generation + 1, ..View::default() };
        self.agents.clear();
        self.workflows.follows.clear();
        let mut changes = Changes { reset: true, ..Changes::default() };
        self.initial(&mut changes)?;
        // The history before the new tail is scanned too, after the tail is delivered.
        self.head_pending = !self.view.is_agent;
        Ok(changes)
    }

    fn refresh_agents(&mut self, changes: &mut Changes, now: SystemTime) -> io::Result<()> {
        let Some(dir) = &self.subagent_dir else { return Ok(()) };
        let entries = match fs::read_dir(dir) {
            Ok(entries) => Some(entries),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        let mut seen = BTreeSet::new();
        let nested = nested_ends(&self.agents);
        for entry in entries.into_iter().flatten() {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_prefix("agent-")).and_then(|s| s.strip_suffix(".jsonl"))
            else {
                continue;
            };
            if id.is_empty() || !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            if !self.agents.contains_key(id) {
                let tail = match Tail::open(&path, 0) {
                    Ok(tail) => tail,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                };
                self.agents.insert(id.to_owned(), AgentFollow::new(tail, id));
                changes.subagents_changed = true;
            }
            seen.insert(id.to_owned());
            let agent = self.agents.get_mut(id).expect("agent was inserted");
            let before = agent.info.clone();
            if agent.tail.replaced()? {
                *agent = AgentFollow::new(Tail::open(&path, 0)?, id);
            }
            // The sidecar is read again only when it changed (this runs on every poll of the shown
            // tab, for every agent the session ever had).
            let sidecar = path.with_extension("meta.json");
            let stamp = sidecar_stamp(&sidecar, now);
            if stamp.is_none() || stamp != agent.sidecar_stamp {
                let meta = read_sidecar(&sidecar)?;
                agent.info.agent_type = string(&meta["agentType"]);
                agent.info.description = string(&meta["description"]);
                agent.info.model = string(&meta["model"]);
                agent.info.color = string(&meta["color"]);
                agent.sidecar_end = sidecar_end(&meta);
                agent.info.spawn_depth = meta["spawnDepth"].as_u64();
                agent.info.tool_use_id = string(&meta["toolUseId"]);
                agent.sidecar_stamp = stamp;
            }
            let (info, end, turn_ended) = (&mut agent.info, &mut agent.transcript_end, &mut agent.turn_ended);
            let floor_ms = agent.read_floor_ms;
            let mut appended = false;
            let complete = agent.tail.append_until(
                || false,
                |_, line| {
                    if let Some(line) = line {
                        agent_line(info, end, turn_ended, &mut agent.calls, floor_ms, line);
                        agent.sidechain.line(line);
                        appended = true;
                    }
                },
            )?;
            // Don't date the first half of an undated record by a later poll of its second half.
            if complete {
                agent.read_floor_ms = epoch_ms(now);
            }
            if appended {
                agent.info.tool_pending = agent.calls.pending();
                agent.info.pending_call_ms = agent.calls.newest_pending_ms();
                agent.info.request_ms = agent.calls.request_ms();
            }
            agent.settle(&self.view, nested.get(id).copied());
            agent.info.recently_written = agent.info.end.is_none()
                && agent
                    .tail
                    .modified()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age < AGENT_FRESHNESS);
            changes.subagents_changed |= before != agent.info;
        }
        let count = self.agents.len();
        self.agents.retain(|id, _| seen.contains(id));
        changes.subagents_changed |= count != self.agents.len();
        if changes.subagents_changed {
            let links = self
                .agents
                .values()
                .filter_map(|agent| Some((agent.info.tool_use_id.clone()?, agent.info.id.clone())))
                .collect();
            self.view.set_links(links, changes);
        }
        self.settle_agents(changes);
        Ok(())
    }

    /// The agents' ends again, after the session's own records changed (a notification, a result).
    fn settle_agents(&mut self, changes: &mut Changes) {
        let nested = nested_ends(&self.agents);
        for agent in self.agents.values_mut() {
            let key = |a: &Subagent| (a.end, a.waiting, a.held_end, a.wait_source);
            let before = key(&agent.info);
            agent.settle(&self.view, nested.get(&agent.info.id).copied());
            changes.subagents_changed |= before != key(&agent.info);
            if agent.info.end.is_some() {
                agent.info.recently_written = false;
            }
        }
    }
}

struct AgentFollow {
    tail: Tail,
    info: Subagent,
    sidecar_end: Option<AgentEnd>,
    /// The sidecar's length and write time when it was last read.
    sidecar_stamp: Option<(u64, SystemTime)>,
    /// What the newest record of the agent's own transcript says: its final answer, an Esc, or
    /// nothing (it was mid-step).
    transcript_end: Option<AgentEnd>,
    /// Its newest record is a tool result that ends the turn (a hand-back with no text after it).
    turn_ended: bool,
    calls: decode::AgentCalls,
    /// Background work its own transcript started and nothing in it has closed.
    sidechain: background::Sidechain,
    /// Undated records existed no earlier than file creation, or the poll before their append.
    read_floor_ms: Option<i64>,
}

fn epoch_ms(time: SystemTime) -> Option<i64> {
    time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_millis().try_into().ok()
}

impl AgentFollow {
    fn new(tail: Tail, id: &str) -> Self {
        let info = Subagent { id: id.into(), ..Subagent::default() };
        let read_floor_ms = tail.created().and_then(epoch_ms);
        Self {
            tail,
            info,
            read_floor_ms,
            sidecar_end: None,
            sidecar_stamp: None,
            transcript_end: None,
            turn_ended: false,
            calls: decode::AgentCalls::default(),
            sidechain: background::Sidechain::default(),
        }
    }

    /// Its end and whether it waits, from the files read so far. A wait takes the place of an end
    /// the agent's own files give (its result, sidecar, final answer), never of a later
    /// notification or stop.
    /// `nested` is the end another agent's file gives it: the notice an agent that launched it got.
    fn settle(&mut self, view: &View, nested: Option<AgentEnd>) {
        let stopped = self.transcript_end == Some(AgentEnd::Finished) || self.turn_ended;
        // Only while its own newest record is still its final answer or hand-back: a notice in
        // another file cannot be ordered against this file's records, so work after it wins.
        let nested = nested.filter(|_| stopped);
        // A waiting notice written after the end notice it came before is no wait once the
        // agent's own file shows nothing after that end (its newest dated record is older).
        let id = self.info.id.as_str();
        let last_ms = self.info.last_activity_at.as_deref().and_then(timestamp_ms);
        let skip_late =
            stopped && view.background.late_wait(id).zip(last_ms).is_some_and(|(end_ms, last)| last <= end_ms);
        // Claude Code marks the sidecar finished when the agent starts to wait, so once the notice
        // is known and the agent's file shows it working again, that mark is no end.
        // So is a SendMessage after its end notice, once its own file shows the message taken up.
        let resumed = (view.background.agent_waiting(id, skip_late) || view.background.agent_revived(id)) && !stopped;
        let end = self.end(view, resumed, nested, skip_late);
        // The notice says it may resume on its own: it counts only while the agent's own newest
        // record is still its final answer. Once its file shows it working again it falls through
        // to the running evidence, and `end` ignores an end the notice overtook.
        // A sidecar stop mark can only have been written after the agent stopped (a finish mark
        // is also written when it waits), so it ends a wait the notice alone still claims.
        let session = view.background.agent_waiting(&self.info.id, skip_late)
            && stopped
            && self.sidecar_end != Some(AgentEnd::Stopped);
        // Without the session's notice, open launches in its own file count after its final
        // answer, unless something firmer (a notification, a result, its sidecar) ended it.
        let own = self.sidechain.open()
            && !view.background.agent_stopped(&self.info.id)
            && (matches!(end, Some((AgentEnd::Finished, EndSource::Transcript))) || (end.is_none() && self.turn_ended))
            && stopped;
        self.info.waiting = session || own;
        self.info.wait_source = if session {
            Some(WaitSource::Notice)
        } else if own {
            Some(WaitSource::OwnFile)
        } else {
            None
        };
        self.info.end = if self.info.waiting { None } else { end };
        self.info.held_end = if self.info.waiting { end } else { None };
    }

    /// The session's notification first (a background agent's own report), then the one another
    /// agent's file holds for it (an agent's agent), then its foreground call's result, then the
    /// sidecar, then the end of its own transcript.
    fn end(
        &self,
        view: &View,
        resumed: bool,
        nested: Option<AgentEnd>,
        skip_late: bool,
    ) -> Option<(AgentEnd, EndSource)> {
        let result = || view.agent_results.get(self.info.tool_use_id.as_deref()?).map(|(_, end)| *end);
        view.background
            .agent_end(&self.info.id, skip_late)
            .or(nested.map(|end| (end, EndSource::Notification)))
            .or_else(|| result().map(|end| (end, EndSource::Result)))
            .or(self
                .sidecar_end
                .filter(|end| !(resumed && *end == AgentEnd::Finished))
                .map(|end| (end, EndSource::Sidecar)))
            .or(self.transcript_end.map(|end| (end, EndSource::Transcript)))
    }
}

/// The ends each agent's own file holds for the agents it launched, by agent id.
fn nested_ends(agents: &BTreeMap<String, AgentFollow>) -> BTreeMap<String, AgentEnd> {
    let mut ends = BTreeMap::new();
    for (parent, agent) in agents {
        for (id, end) in agent.sidechain.agent_ends().filter(|(id, _)| id != parent && agents.contains_key(*id)) {
            ends.entry(id.to_owned()).or_insert(end);
        }
    }
    ends
}

/// Claude Code writes `stoppedByUser`, `sweptByStop` and `finished` only as `true`.
fn sidecar_end(meta: &Value) -> Option<AgentEnd> {
    if meta["stoppedByUser"] == true || meta["sweptByStop"] == true {
        Some(AgentEnd::Stopped)
    } else {
        (meta["finished"] == true).then_some(AgentEnd::Finished)
    }
}

/// A sidecar's length and write time, or `None` (read it again) when it has none or was written
/// so recently that a second write of the same length could still share its time.
fn sidecar_stamp(path: &Path, now: SystemTime) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let settled = now.duration_since(modified).is_ok_and(|age| age >= SIDECAR_SETTLED);
    settled.then_some((meta.len(), modified))
}

/// How old a sidecar's write time must be before an unchanged stamp means an unchanged file.
const SIDECAR_SETTLED: Duration = Duration::from_secs(2);

fn read_sidecar(path: &Path) -> io::Result<Value> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SIDECAR + 1).read_to_end(&mut bytes)?;
    Ok(if bytes.len() as u64 > MAX_SIDECAR {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    })
}

#[derive(Default)]
struct View {
    is_agent: bool,
    generation: u64,
    items: BTreeMap<ItemId, Item>,
    tools: HashMap<String, ItemId>,
    results: HashMap<String, (ItemId, ToolResult)>,
    links: HashMap<String, String>,
    plans: BTreeMap<ItemId, Plan>,
    tasks: Vec<Task>,
    plans_dirty: bool,
    /// Native TaskCreate/TaskUpdate calls by their row, and every tool result's outcome by tool
    /// use id, replayed in transcript order (history can be paged in after newer records).
    native_calls: BTreeMap<ItemId, (String, native_tasks::Call)>,
    native_results: HashMap<String, (ItemId, native_tasks::Outcome)>,
    chat: ChatInfo,
    /// The active branch, so a rewind's replaced turns are not shown.
    active: active::Active,
    /// The newest `continued-in` record: its offset and the session it names.
    continued: Option<(u64, String)>,
    background: background::Background,
    /// How foreground Agent calls ended, by tool use id: from their results.
    agent_results: HashMap<String, (ItemId, AgentEnd)>,
    /// The newest slash command, for the output record that follows it.
    last_command: Option<(u64, String)>,
    /// The newest shell-mode row, which its output record fills.
    last_shell: Option<ItemId>,
    /// Code Mode's `Poll` calls, by tool use id: they only wait for a script, so they have no row.
    polls: HashMap<String, u64>,
}

struct ToolResult {
    state: ToolState,
    denial: Option<Denial>,
    ended_ms: Option<i64>,
    pictures: Vec<Picture>,
    lines: Vec<String>,
    /// An edit's recorded patch, when the record holds this one result.
    patch: Vec<chat::Hunk>,
    details: ResultDetails,
}

impl View {
    fn background_tool(&mut self, tool: &str, item: ItemId, name: &str, input: &Value, timestamp: Option<&str>) {
        self.background.tool(tool, item, name, input, timestamp);
        if name.starts_with("mcp__")
            && let Some((at, result)) = self.results.get(tool)
            && result.state == ToolState::Ok
        {
            self.background.mcp_started(tool, *at, &result.details);
        }
        if (crate::bridge::is_worker_result_tool(name) || crate::bridge::is_worker_cancel_tool(name))
            && let Some((_, result)) = self.results.get(tool)
        {
            self.background.waited(tool, &result.details, result.state == ToolState::Ok);
        }
    }

    /// A record before the tail, for the background state alone (`Reader::scan_head`): what
    /// [`View::line`] tells `background` of it, and nothing else.
    fn background_line(&mut self, offset: u64, line: &[u8]) {
        let Some(kind) = decode::line_kind(line) else { return };
        // Only records that can name background work are parsed: a call, a result, a notice
        // (attachments are mostly large context records; a queued notice is the one that counts).
        let has = |word: &[u8]| line.windows(word.len()).any(|w| w == word);
        let worth = match kind {
            LineKind::Assistant => has(b"\"tool_use\""),
            LineKind::Attachment => has(b"queued_command"),
            LineKind::User | LineKind::System => has(b"tool_result") || has(b"task"),
        };
        if !worth {
            return;
        }
        let Some((kind, value)) = message_line_with_meta(line) else { return };
        if flag(&value, "isSidechain") {
            return;
        }
        let id = |block| ItemId { offset, block };
        let timestamp = value["timestamp"].as_str();
        if matches!(kind, LineKind::User | LineKind::System | LineKind::Attachment) {
            let payload = incoming::task_payload(kind, &value);
            if self.background.notification(id(0), &value, payload) {
                return;
            }
        }
        let content = &value["message"]["content"];
        match kind {
            LineKind::User => {
                let results: Vec<(usize, &Value)> =
                    blocks(content).enumerate().filter(|(_, b)| b["type"] == "tool_result").collect();
                let structured = if results.len() == 1 { &value["toolUseResult"] } else { &Value::Null };
                for (i, block) in results {
                    let Some(tool) = block["tool_use_id"].as_str() else { continue };
                    let state = if flag(block, "is_error") { ToolState::Failed } else { ToolState::Ok };
                    let details = ResultDetails {
                        text: background::bounded_text(&block["content"]),
                        timestamp: timestamp.filter(|s| s.len() <= 64).map(str::to_owned),
                    };
                    let ok = state == ToolState::Ok;
                    if let Some(start) = ok.then(|| background::start(&block["content"], structured)).flatten() {
                        self.background.moved(tool, start);
                    }
                    self.background.result(tool, id(i), &details, structured, ok);
                    let lines = chat::result_lines(&block["content"]);
                    if let Some(end) = self.background.agent_result(tool, &lines, structured, state) {
                        self.agent_results.insert(tool.into(), (id(i), end));
                    }
                }
            }
            LineKind::Assistant => {
                for (i, block) in blocks(content).enumerate() {
                    if let Some((tool, name, input)) = tool_use(block) {
                        self.background_tool(tool, id(i), name, input, timestamp);
                    }
                }
            }
            LineKind::System | LineKind::Attachment => {}
        }
    }

    fn line(&mut self, offset: u64, line: &[u8], changes: &mut Changes) {
        let line_kind = decode::line_kind(line);
        // Most attachments are large context records; parse only the kinds that are shown. Each
        // line is parsed once: those not parsed further give the active branch their links alone.
        if line_kind.is_none() || line_kind == Some(LineKind::Attachment) && !notices::shown_attachment(line) {
            // A `continued-in` record has no links; anything else may (progress, attachments).
            if !self.is_agent && !(line_kind.is_none() && self.continued_in(offset, line)) {
                self.active.line(offset, line);
            }
            return;
        }
        let Some((kind, value)) = message_line_with_meta(line) else { return };
        self.record(offset, kind, value, line.len(), changes);
    }

    fn record(&mut self, offset: u64, kind: LineKind, value: Value, line_len: usize, changes: &mut Changes) {
        if flag(&value, "isSidechain") && !self.is_agent {
            return;
        }
        // A call that a Code Mode script made: it has a row and a result, but is no step of the turn
        // (no token counts, the model `<synthetic>`) and can come after the turn's end.
        let virtual_call = flag(&value, "isVirtual");
        let task_payload = incoming::task_payload(kind, &value);
        let (incoming_user, notice) = incoming::delivery(kind, &value, task_payload);
        if !self.is_agent {
            self.active.value(offset, &value, incoming_user, notice.is_some());
        }
        let timestamp = value["timestamp"].as_str();
        let id = |block| ItemId { offset, block };
        let background = matches!(kind, LineKind::User | LineKind::System | LineKind::Attachment)
            && self.background.notification(id(0), &value, task_payload);
        changes.background_changed |= background;
        // Unlike a queued attachment or a transcript-only copy, this delivery starts a turn.
        // Track its boundary without making it a composer prompt or gate signal. So do the
        // other turns nobody typed: a wake-up Claude scheduled, Claude Code's own continuation
        // (a usage limit that reset, a sleep, a restart) and a host's or its own notice. Their
        // records are mostly Claude Code's own (`isMeta`) and show nothing, but each starts a
        // turn that is not the answer to the prompt before it. 2.1.332's bundle names scheduled,
        // task_notification, auto_continuation, peer, host_synthetic and system as the turn
        // origins that are not the user's. `turnOrigin` is on a turn's first record, and on the
        // summary of a compaction made inside the turn, which starts none.
        let starts_turn = match value["turnOrigin"].as_str() {
            Some("peer" | "task_notification" | "scheduled" | "auto_continuation" | "host_synthetic" | "system") => {
                kind == LineKind::User && !flag(&value, "isCompactSummary")
            }
            _ => false,
        };
        if starts_turn && !flag(&value, "queueTranscriptOnly") {
            self.chat.delivery = self.chat.delivery.max(Some(offset));
            self.chat.boundary(offset, chat::TurnBoundary::Delivery);
        }
        if let Some((kind, text)) = notice {
            self.add(id(0), timestamp, ItemKind::Notice { kind, text }, changes);
            return;
        }
        if incoming_user || background {
            return;
        }
        if matches!(kind, LineKind::User | LineKind::System) {
            // A slash command's reply, whether Chat or the terminal sent the command.
            let content = &value["message"]["content"];
            let texts = [content, &value["content"]].into_iter().flat_map(|c| {
                c.as_str()
                    .into_iter()
                    .chain(blocks(c).filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()))
            });
            let texts: Vec<&str> = texts.collect();
            let mut output = false;
            for text in texts.iter().filter(|t| t.contains("<local-command-stdout>")) {
                self.chat.local_output(offset, text);
                output = true;
            }
            if output {
                self.chat.command_done(offset);
            } else if kind == LineKind::User
                && !flag(&value, "isMeta")
                && texts.iter().any(|t| t.trim_start().starts_with("<command-name>"))
            {
                self.chat.command_started(offset);
            }
            if self.local_record(offset, timestamp, value["uuid"].as_str(), &texts, changes) {
                return;
            }
        }
        if kind == LineKind::System && value["subtype"] == "compact_boundary" {
            self.chat.compaction(offset, Some(&value["compactMetadata"]));
        } else if flag(&value, "isCompactSummary") {
            self.chat.compaction(offset, None);
        }
        if flag(&value, "isMeta") {
            if kind == LineKind::User
                && let Some((kind, text)) = notices::meta(&value)
            {
                self.add(id(0), timestamp, ItemKind::Notice { kind, text }, changes);
            }
            return;
        }
        let content = &value["message"]["content"];
        if flag(&value, "isCompactSummary") || flag(&value, "isApiErrorMessage") {
            self.chat.observe(offset, ChatPhase::Unknown);
            let kind = if flag(&value, "isCompactSummary") { NoticeKind::Compaction } else { NoticeKind::ApiError };
            if kind == NoticeKind::ApiError {
                // The turn is over: Claude Code waits at its input with the error shown.
                self.chat.close(offset);
            }
            let text = [content, &value["content"], &value["message"], &value["error"], &value["error"]["message"]]
                .into_iter()
                .map(message_text)
                .find(|text| !text.is_empty());
            if let Some(text) = text {
                self.add(id(0), timestamp, ItemKind::Notice { kind, text }, changes);
            }
            return;
        }
        let picture = |block, result_block, value| {
            let (media, data) = image_source(value)?;
            Some(Picture {
                inline: None,
                line_offset: offset,
                line_len,
                media_type: media.into(),
                base64_len: data.len(),
                generation: self.generation,
                block,
                result_block,
            })
        };
        match kind {
            LineKind::User => {
                let mut texts = Vec::new();
                let mut pictures = Vec::new();
                let mut results = Vec::new();
                if let Some(text) = content.as_str().and_then(prompt_value) {
                    texts.push(text);
                }
                for (i, block) in blocks(content).enumerate() {
                    match block["type"].as_str() {
                        Some("text") => texts.extend(block["text"].as_str().and_then(prompt_value)),
                        Some("image") => pictures.extend(picture(i, None, block)),
                        Some("tool_result") => {
                            if let Some(tool) = block["tool_use_id"].as_str() {
                                let state = if flag(block, "is_error") { ToolState::Failed } else { ToolState::Ok };
                                let pictures = blocks(&block["content"])
                                    .enumerate()
                                    .filter_map(|(j, block)| picture(i, Some(j), block))
                                    .collect();
                                let lines = chat::result_lines(&block["content"]);
                                let ended_ms = timestamp.and_then(chat::clock_ms);
                                let details = ResultDetails {
                                    text: background::bounded_text(&block["content"]),
                                    timestamp: timestamp.filter(|s| s.len() <= 64).map(str::to_owned),
                                };
                                let denial = denial::from_record(&value, block);
                                let patch = Vec::new();
                                let result = ToolResult { state, denial, ended_ms, pictures, lines, patch, details };
                                results.push((tool, id(i), result));
                            }
                        }
                        _ => (),
                    }
                }
                for outcome in native_tasks::outcomes(content, &value["toolUseResult"]) {
                    let known = self.tools.get(&outcome.tool).and_then(|at| self.items.get(at));
                    let task =
                        |item: &Item| matches!(&item.kind, ItemKind::Tool { name, .. } if name.starts_with("Task"));
                    if known.is_some_and(|item| !task(item)) {
                        continue;
                    }
                    self.plans_dirty |= known.is_some();
                    self.native_results.insert(outcome.tool.clone(), (id(0), outcome));
                }
                // Claude Code's own words for an Esc, written as a user text: not the user's prompt,
                // and no new turn (Claude Code 2.1.332, `recorder compat`'s `queued-esc`).
                if let Some(at) = texts.iter().position(|t| interrupted(t)) {
                    let text = texts.remove(at).trim().trim_matches(['[', ']']).to_owned();
                    self.add(id(0), timestamp, ItemKind::Notice { kind: NoticeKind::Interrupted, text }, changes);
                    if texts.is_empty() && pictures.is_empty() {
                        self.chat.observe(offset, ChatPhase::Active);
                        // Nothing typed with the Esc: the turn is over (a new prompt moves `latest`).
                        self.chat.close(offset);
                    }
                }
                if !texts.is_empty() || !pictures.is_empty() {
                    let synthetic = flag(&value, "isMeta");
                    if !synthetic {
                        if content.as_str().is_some_and(local_clear) {
                            self.chat.local_clear = Some(self.chat.local_clear.map_or(offset, |old| old.max(offset)));
                        }
                        self.chat.prompt = Some(self.chat.prompt.map_or(offset, |old| old.max(offset)));
                        if !content.as_str().is_some_and(|raw| raw.trim_start().starts_with("<command-name>")) {
                            self.chat.message_prompt =
                                Some(self.chat.message_prompt.map_or(offset, |old| old.max(offset)));
                        }
                        self.chat.observe(offset, ChatPhase::Active);
                    }
                    let (text, pastes) = prompt_join(&texts, PasteEnvelope::User);
                    self.add(
                        id(0),
                        timestamp,
                        ItemKind::Prompt {
                            text,
                            uuid: value["uuid"].as_str().map(str::to_owned),
                            pastes,
                            pictures,
                            synthetic,
                            queued: false,
                        },
                        changes,
                    );
                }
                if !results.is_empty() && !virtual_call {
                    self.chat.observe(offset, ChatPhase::Active);
                }
                let structured = if results.len() == 1 { &value["toolUseResult"] } else { &Value::Null };
                // The record's denial is about its one result: with several, none can be named.
                let lone = results.len() == 1;
                for (tool, at, mut result) in results {
                    if !lone {
                        result.denial = None;
                    } else if result.state == ToolState::Ok {
                        // The record's structured result is about its one result too.
                        result.patch = chat::patch(structured);
                    }
                    if self.results.get(tool).is_none_or(|(previous, _)| *previous < at) {
                        // The command was moved to the background while it ran: the notice is
                        // in the result's own text, after what the command had printed.
                        let moved = (result.state == ToolState::Ok)
                            .then(|| &content[at.block]["content"])
                            .and_then(|content| background::start(content, structured));
                        if let Some(start) = moved {
                            self.background.moved(tool, start);
                        }
                        self.background.result(tool, at, &result.details, structured, result.state == ToolState::Ok);
                        if let Some(end) = self.background.agent_result(tool, &result.lines, structured, result.state) {
                            self.agent_results.insert(tool.into(), (at, end));
                        }
                        changes.background_changed = true;
                        self.results.insert(tool.into(), (at, result));
                        self.update_tool(tool, changes);
                        if let Some(&item) = self.tools.get(tool).filter(|id| !changes.added.contains(id)) {
                            changes.updated.insert(item);
                        }
                    }
                }
            }
            LineKind::Assistant => {
                if !virtual_call {
                    self.chat.usage(offset, &value);
                }
                let phase = match value["message"]["stop_reason"].as_str() {
                    Some("end_turn") if !blocks(content).any(|b| b["type"] == "tool_use") => ChatPhase::EndTurn,
                    Some("tool_use") => ChatPhase::Active,
                    _ => ChatPhase::Unknown,
                };
                if !virtual_call {
                    self.chat.observe(offset, phase);
                }
                if phase == ChatPhase::EndTurn {
                    let last = if content.is_string() {
                        Some(0)
                    } else {
                        content.as_array().and_then(|blocks| blocks.len().checked_sub(1))
                    };
                    self.chat.boundary(offset, chat::TurnBoundary::AssistantEnd(last));
                }
                if let Some(markdown) = content.as_str().filter(|s| !s.is_empty()) {
                    self.add(
                        id(0),
                        timestamp,
                        ItemKind::Assistant { thought: false, markdown: markdown.into() },
                        changes,
                    );
                }
                // With thinking shown as updates, Claude Code shows a thinking block's text as an answer
                // line ("· summary"): it is what Claude says to the user, often the only answer to a
                // message sent while a turn ran.
                let updates = value["thinkingDisplay"] == "updates";
                for (i, block) in blocks(content).enumerate() {
                    if let Some(text) = notices::thought(block) {
                        let kind = if updates {
                            ItemKind::Assistant { thought: true, markdown: text }
                        } else {
                            ItemKind::Notice { kind: NoticeKind::Thought, text }
                        };
                        self.add(id(i), timestamp, kind, changes);
                    } else if block["type"] == "text" {
                        if let Some(text) = block["text"].as_str().filter(|s| !s.is_empty()) {
                            self.add(
                                id(i),
                                timestamp,
                                ItemKind::Assistant { thought: false, markdown: text.into() },
                                changes,
                            );
                        }
                    } else if let Some((tool, _, _)) = tool_use(block).filter(|(_, name, _)| *name == "Poll") {
                        self.polls.insert(tool.into(), offset);
                    } else if let Some((tool, name, input)) = tool_use(block) {
                        let item = ItemKind::Tool {
                            id: tool.into(),
                            name: name.into(),
                            summary: tool_summary(name, input),
                            file_path: tool_path(name, input).filter(|p| p.len() <= 4096).map(str::to_owned),
                            state: ToolState::Running,
                            duration_ms: None,
                            pictures: Vec::new(),
                            subagent: None,
                            card: ToolCard::from_input(name, input),
                            denial: None,
                        };
                        self.add(id(i), timestamp, item, changes);
                        self.tools.insert(tool.into(), id(i));
                        self.background_tool(tool, id(i), name, input, timestamp);
                        self.update_tool(tool, changes);
                        if let Some(plan) = Plan::parse(name, input) {
                            self.plans.insert(id(i), plan);
                            self.plans_dirty = true;
                        }
                        if let Some(call) = native_tasks::Call::parse(name, input) {
                            self.native_calls.insert(id(i), (tool.into(), call));
                            self.plans_dirty = true;
                        }
                    }
                }
            }
            LineKind::System => {
                if let Some((kind, text)) = notices::system(&value) {
                    self.add(id(0), timestamp, ItemKind::Notice { kind, text }, changes);
                }
            }
            LineKind::Attachment => {
                let attachment = &value["attachment"];
                if let Some(prompt) = queued_prompt(attachment, self.is_agent) {
                    // A message the user sent while a turn ran: Claude Code records it only here and
                    // hands it to Claude inside the running turn, so it starts no turn of its own.
                    let mut texts = Vec::new();
                    let mut pictures = Vec::new();
                    texts.extend(prompt.as_str().and_then(prompt_value));
                    for (i, block) in blocks(prompt).enumerate() {
                        match block["type"].as_str() {
                            Some("text") => texts.extend(block["text"].as_str().and_then(prompt_value)),
                            Some("image") => pictures.extend(picture(i, None, block)),
                            _ => (),
                        }
                    }
                    if !texts.is_empty() || !pictures.is_empty() {
                        self.chat.observe(offset, ChatPhase::Active);
                        let (text, pastes) = prompt_join(&texts, PasteEnvelope::Queued);
                        let item = ItemKind::Prompt {
                            text,
                            uuid: value["uuid"].as_str().map(str::to_owned),
                            pastes,
                            pictures,
                            synthetic: false,
                            queued: true,
                        };
                        self.add(id(0), timestamp, item, changes);
                    }
                } else if let Some((kind, text)) = notices::attachment(attachment) {
                    if attachment["type"] == "hook_stopped_continuation" {
                        // The turn is over: Claude Code waits at its input (as after an API error).
                        self.chat.observe(offset, ChatPhase::Unknown);
                        self.chat.close(offset);
                    }
                    self.add(id(0), timestamp, ItemKind::Notice { kind, text }, changes);
                }
            }
        }
    }

    /// Claude Code's record that the conversation goes on in another session (written last in the
    /// transcript a session left, seen right after a `/fork` from 2.1.325 and once from 2.1.332).
    /// True when the line is such a record, whatever it names.
    fn continued_in(&mut self, offset: u64, line: &[u8]) -> bool {
        if !line.windows(14).any(|w| w == b"\"continued-in\"") {
            return false;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return false };
        if value["type"] != "continued-in" {
            return false;
        }
        if let Some(id) = value["continuedInSessionId"].as_str()
            && crate::launch::validate_session_id(id).is_ok()
            && self.continued.as_ref().is_none_or(|(at, _)| *at < offset)
        {
            self.continued = Some((offset, id.to_owned()));
        }
        true
    }

    /// Command output and shell mode as finished rows; true when the record was one of them. The CLI
    /// may write a shell command and its output as two text blocks of one record, so every block is read.
    fn local_record(
        &mut self,
        offset: u64,
        timestamp: Option<&str>,
        uuid: Option<&str>,
        texts: &[&str],
        changes: &mut Changes,
    ) -> bool {
        let mut found = false;
        for (block, text) in texts.iter().enumerate() {
            let id = ItemId { offset, block };
            if let Some(command) =
                text.trim_start().strip_prefix("<command-name>").and_then(|s| s.split_once("</command-name>"))
            {
                let args = text.split_once("<command-args>").and_then(|(_, s)| s.split_once("</command-args>"));
                let args = args.map_or("", |(a, _)| a.trim());
                let line = [command.0.trim(), args].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                if command.0.trim() == "/rename" {
                    self.chat.rename_started(offset);
                }
                self.last_command = Some((offset, line));
                return false;
            }
            let Some(record) = local::parse(text) else {
                // A command that printed nothing (a menu closed without a choice): its name must not
                // label the next command's output.
                if text.trim_start().starts_with("<local-command-std") {
                    self.last_command = None;
                }
                continue;
            };
            found = true;
            let key = format!("local:{offset}:{block}");
            match record {
                local::Local::Output { text, ansi, failed } => {
                    let command = self.last_command.take();
                    if let Some((at, line)) = &command
                        && let Some(name) = line.strip_prefix("/rename ")
                        && let Some(uuid) = uuid.filter(|u| crate::launch::validate_session_id(u).is_ok())
                        && *at < offset
                        && !failed
                        && texts.len() == 1
                        && local::rename_reply(texts[block], name)
                    {
                        self.chat.rename_confirmed(*at, id, name, uuid);
                    }
                    let name = command.map_or_else(|| "Command output".to_owned(), |(_, line)| one_line(&line));
                    let item = local::item(key, &name, String::new(), text, ansi, failed);
                    self.add(id, timestamp, item, changes);
                }
                local::Local::Shell(input) => {
                    let item = local::item(key, "Shell", format!("! {input}"), String::new(), None, false);
                    self.add(id, timestamp, item, changes);
                    self.last_shell = Some(id);
                }
                local::Local::ShellOutput { text, ansi, failed } => match self.last_shell.take() {
                    Some(shell) if self.items.contains_key(&shell) => {
                        if let Some(Item { kind: ItemKind::Tool { card, state, .. }, .. }) = self.items.get_mut(&shell)
                        {
                            *card = Some(ToolCard::Output { text, ansi });
                            *state = if failed { ToolState::Failed } else { ToolState::Ok };
                        }
                        if !changes.added.contains(&shell) {
                            changes.updated.insert(shell);
                        }
                    }
                    _ => {
                        let item = local::item(key, "Shell", String::new(), text, ansi, failed);
                        self.add(id, timestamp, item, changes);
                    }
                },
            }
        }
        found
    }

    fn add(&mut self, id: ItemId, timestamp: Option<&str>, kind: ItemKind, changes: &mut Changes) {
        self.items.insert(id, Item { timestamp: timestamp.map(str::to_owned), kind });
        changes.added.insert(id);
    }

    fn update_tool(&mut self, tool: &str, changes: &mut Changes) {
        let Some(&id) = self.tools.get(tool) else { return };
        let Some(Item { kind: ItemKind::Tool { state, duration_ms, pictures, subagent, card, denial, .. }, timestamp }) =
            self.items.get_mut(&id)
        else {
            return;
        };
        let result = self.results.get(tool).map(|(_, result)| result);
        let new_state = result.map_or(ToolState::Running, |r| r.state);
        let new_duration = timestamp
            .as_deref()
            .and_then(chat::clock_ms)
            .zip(result.and_then(|r| r.ended_ms))
            .and_then(|(start, end)| u64::try_from(end - start).ok());
        let new_pictures = result.map_or(&[][..], |r| r.pictures.as_slice());
        let new_agent = self.links.get(tool);
        let new_denial = result.and_then(|r| r.denial.as_ref());
        let changed_result = if let Some(ToolCard::Shell { result: lines, .. }) = card {
            let new = result.map_or(&[][..], |r| r.lines.as_slice());
            if *lines != new {
                *lines = new.to_vec();
                true
            } else {
                false
            }
        } else if let Some(ToolCard::Edit { patch, .. }) = card {
            let new = result.map_or(&[][..], |r| r.patch.as_slice());
            if patch.as_deref().map_or(&[][..], |p| p.hunks.as_slice()) != new {
                *patch = (!new.is_empty()).then(|| Box::new(chat::Patch { hunks: new.to_vec() }));
                true
            } else {
                false
            }
        } else {
            false
        };
        if *state != new_state
            || *duration_ms != new_duration
            || *pictures != new_pictures
            || subagent.as_ref() != new_agent
            || denial.as_deref() != new_denial
            || changed_result
        {
            *state = new_state;
            *denial = new_denial.cloned().map(Box::new);
            *duration_ms = new_duration;
            *pictures = new_pictures.to_vec();
            *subagent = new_agent.cloned();
            if !changes.added.contains(&id) {
                changes.updated.insert(id);
            }
        }
    }

    fn set_links(&mut self, links: HashMap<String, String>, changes: &mut Changes) {
        let old = std::mem::replace(&mut self.links, links);
        let changed: Vec<_> =
            old.keys().chain(self.links.keys()).filter(|key| old.get(*key) != self.links.get(*key)).cloned().collect();
        for tool in changed {
            self.update_tool(&tool, changes);
        }
    }

    fn history_page_ready(&self, changes: &Changes, active_only: bool) -> bool {
        let (mut items, mut prompts) = (0, 0);
        for id in &changes.added {
            if active_only && self.active.hides(id.offset) {
                continue;
            }
            items += 1;
            prompts += usize::from(matches!(self.items[id].kind, ItemKind::Prompt { synthetic: false, .. }));
            if items >= EARLIER_ITEMS || prompts >= EARLIER_PROMPTS {
                return true;
            }
        }
        false
    }

    fn finish_branch(&mut self, changes: &mut Changes) {
        if self.active.finish() {
            changes.branch_changed = true;
            // The pages read the branch too: the plan again, the agents and shells afresh.
            self.plans_dirty = true;
            changes.subagents_changed = true;
            changes.background_changed = true;
        }
    }

    fn finish(&mut self, changes: &mut Changes) {
        self.finish_branch(changes);
        if changes.branch_changed {
            changes.added.retain(|id| !self.active.hides(id.offset));
            changes.updated.retain(|id| !self.active.hides(id.offset));
        }
        if !std::mem::take(&mut self.plans_dirty) {
            return;
        }
        // A later snapshot supersedes all earlier snapshots and actions, including paged-in history.
        // A rewind's replaced turns count too: Claude Code keeps the tasks they made (recorded for
        // native tasks; assumed for a TodoWrite plan, not recorded), marked as from a rewound turn.
        let active = &self.active;
        let mut plans = self.plans.iter().rev();
        let mut actions = Vec::new();
        let mut tasks = loop {
            match plans.next() {
                Some((at, Plan::Snapshot(tasks))) => {
                    let rewound = active.hides(at.offset);
                    break tasks.iter().cloned().map(|task| Task { rewound, ..task }).collect();
                }
                Some((_, action)) => actions.push(action),
                None => break Vec::new(),
            }
        };
        for action in actions.into_iter().rev() {
            action.apply(&mut tasks);
        }
        // Native tasks replace the plan's list when they changed after its last update, as in a
        // handover.
        if let Some((native, at)) = self.native_tasks()
            && self.plans.keys().next_back().is_none_or(|plan| *plan < at)
        {
            tasks = native;
        }
        if self.tasks != tasks {
            self.tasks = tasks;
            changes.tasks_changed = true;
        }
    }
}

impl View {
    /// The native task list and where it last changed, when it ever did.
    fn native_tasks(&self) -> Option<(Vec<Task>, ItemId)> {
        enum Event<'a> {
            Call(&'a str, &'a native_tasks::Call),
            /// A result, and whether its call is in a turn a rewind replaced.
            Outcome(&'a native_tasks::Outcome, bool),
        }
        // Every branch's calls: Claude Code's task list keeps what a replaced turn did.
        let mut events = Vec::new();
        for (at, (tool, call)) in &self.native_calls {
            events.push((*at, Event::Call(tool, call)));
            if let Some((when, outcome)) = self.native_results.get(tool) {
                events.push((*when, Event::Outcome(outcome, self.active.hides(at.offset))));
            }
        }
        events.sort_by_key(|(at, event)| (*at, matches!(event, Event::Outcome(..))));
        let mut tasks = native_tasks::Tasks::default();
        let mut latest = None;
        for (at, event) in events {
            match event {
                Event::Call(tool, call) => tasks.pend(tool, call.clone()),
                Event::Outcome(outcome, rewound) => {
                    if tasks.outcome(outcome.clone(), rewound) {
                        latest = Some(at);
                    }
                }
            }
        }
        latest.map(|at| (tasks.finish(), at))
    }
}

fn flag(value: &Value, name: &str) -> bool {
    value[name].as_bool().unwrap_or(false)
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn blocks(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn message_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.into();
    }
    blocks(value)
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The content of a message the user typed while a turn ran (`queued_command`, `commandMode:
/// "prompt"`, `origin.kind: "human"`; recorded from Claude Code 2.1.332). Background task
/// notifications and messages from other sessions use the same record and are not prompts.
///
/// A message the user sent to a running subagent (its conversation shown, the "· 1 queued" on its
/// row) waits in Claude Code's memory and is written into the agent's own transcript when it is
/// handed in at the agent's next step, as a `queued_command` without `commandMode` (2.1.332's
/// bundle; `recorder compat`'s `agent-message`): in an agent's transcript that is a prompt too.
pub(crate) fn queued_prompt(attachment: &Value, agent: bool) -> Option<&Value> {
    claude_cli_compat::queued_prompt(attachment, agent)
}

/// A prompt's text as recorded, when it is one (see `prompt_text`). A long paste is recorded wrapped
/// as `<pasted_content id="N">\n…\n</pasted_content id="N">` (2.1.332, `recorder compat`'s
/// `queued-text`). A matched wrapper also identifies a prompt surrounded by user-written markup.
fn prompt_value(text: &str) -> Option<&str> {
    // What Switch put in front of the message is not the user's text.
    let text = crate::goal::without_over_notice(text);
    if !crate::prompt_clean::internal_prefix(text.trim_start()) && paste_wrappers(text).next().is_some() {
        return Some(text);
    }
    prompt_text(text)
}

#[derive(Clone, Copy)]
pub(crate) enum PasteEnvelope {
    User,
    Queued,
}

/// Removes only Claude Code’s newline-delimited paste wrappers, keeping their contents intact.
pub(crate) fn unwrap_pastes(text: &str, envelope: PasteEnvelope) -> std::borrow::Cow<'_, str> {
    if paste_wrappers(text).next().is_none() {
        return text.into();
    }
    split_pastes(text, envelope).0.into()
}

/// A prompt's blocks as one text, a line break between them, with the paste tags taken out; and
/// where in that text each paste's own text stands (owner, 2026-12-13: a paste shows as a card).
pub(crate) fn prompt_join<S: AsRef<str>>(
    blocks: &[S],
    envelope: PasteEnvelope,
) -> (String, Vec<std::ops::Range<usize>>) {
    let mut text = String::new();
    let mut pastes = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        let start = text.len();
        let (plain, ranges) = split_pastes(block.as_ref(), envelope);
        text.push_str(&plain);
        pastes.extend(ranges.into_iter().map(|r| r.start + start..r.end + start));
    }
    (text, pastes)
}

/// Outermost wrappers with matching IDs. Track repeated IDs as a stack, so an entire nested
/// wrapper inside a paste stays part of the pasted text.
pub(crate) fn paste_wrappers(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    paste_pairs(text, "<", "\n</", "\n")
}

pub(crate) fn literal_paste_tags(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut offset = 0;
    text.split_inclusive(['\r', '\n']).flat_map(move |line| {
        let start = offset;
        offset += line.len();
        paste_pairs(line, "<", "</", "").map(move |(span, _)| start + span.start..start + span.end)
    })
}

fn paste_pairs<'a>(
    text: &'a str,
    open: &str,
    close: &str,
    delimiter: &str,
) -> impl Iterator<Item = (std::ops::Range<usize>, &'a str)> {
    const TAG: &str = "pasted_content id=\"";
    let mut openings = HashMap::<&str, Vec<usize>>::new();
    let mut pairs = Vec::new();
    for (at, _) in text.match_indices(TAG) {
        let start = at + TAG.len();
        let Some((id, tail)) = text[start..].split_once('"') else { continue };
        if !valid_paste_id(id) {
            continue;
        }
        let end = start + id.len() + 2;
        let Some(tail) = tail.strip_prefix('>') else { continue };
        if text[..at].ends_with(open) && tail.starts_with(delimiter) {
            openings.entry(id).or_default().push(pairs.len());
            pairs.push((at - open.len(), end + delimiter.len(), None));
        } else if text[..at].ends_with(close)
            && let Some(index) = openings.get_mut(id).and_then(Vec::pop)
        {
            let body_end = at - close.len();
            if pairs[index].1 <= body_end {
                pairs[index].2 = Some((body_end, end));
            }
        }
    }
    let mut end = 0;
    pairs.into_iter().filter_map(move |(open_at, body_start, closed)| {
        let (body_end, close_end) = closed?;
        if open_at < end {
            return None;
        }
        end = close_end;
        Some((open_at..close_end, &text[body_start..body_end]))
    })
}

/// Removes matched wrappers and records the byte range of each paste in the result.
pub(crate) fn split_pastes(text: &str, envelope: PasteEnvelope) -> (String, Vec<std::ops::Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut ranges = Vec::new();
    let mut at = 0;
    for (wrapper, body) in paste_wrappers(text) {
        // Ordinary user records enclose each expanded marker in two LF before it and one
        // after it. Queued records have no added outer newlines.
        let before = &text[at..wrapper.start];
        let after = &text[wrapper.end..];
        if matches!(envelope, PasteEnvelope::User)
            && let Some(prefix) = before.strip_suffix("\n\n").filter(|_| after.starts_with('\n'))
        {
            out.push_str(prefix);
            at = wrapper.end + 1;
        } else {
            out.push_str(before);
            at = wrapper.end;
        }
        ranges.push(out.len()..out.len() + body.len());
        out.push_str(body);
    }
    out.push_str(&text[at..]);
    (out, ranges)
}

/// Claude Code's record of an Esc: `[Request interrupted by user]`, `… for tool use]`.
fn interrupted(text: &str) -> bool {
    matches!(text.trim(), "[Request interrupted by user]" | "[Request interrupted by user for tool use]")
}

pub(crate) fn local_clear(text: &str) -> bool {
    text.trim_start().starts_with("<command-name>/clear</command-name>")
        && text
            .split_once("<command-args>")
            .is_some_and(|(_, args)| args.split_once("</command-args>").is_some_and(|(args, _)| args.trim().is_empty()))
}

pub(crate) fn prompt_text(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    if let Some(command) = trimmed.strip_prefix("<command-name>").and_then(|s| s.split_once("</command-name>")) {
        return command.0.trim().starts_with('/').then(|| command.0.trim());
    }
    (!trimmed.is_empty() && (!trimmed.starts_with('<') || leading_literal_paste_tag(trimmed))).then_some(text)
}

/// A one-line paste-shaped literal can be human text without being a CLI envelope.
fn leading_literal_paste_tag(text: &str) -> bool {
    if !text.starts_with("<pasted_content id=\"") {
        return false;
    }
    let line = text.split(['\r', '\n']).next().unwrap_or_default();
    literal_paste_tags(line).next().is_some_and(|span| span.start == 0)
}

fn valid_paste_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn tool_use(block: &Value) -> Option<(&str, &str, &Value)> {
    (block["type"] == "tool_use").then_some(())?;
    Some((block["id"].as_str()?, block["name"].as_str()?, block.get("input").filter(|input| input.is_object())?))
}

/// The one line a tool row shows for a call (also the native agent's, `B/native_chat`).
pub fn tool_summary(name: &str, input: &Value) -> String {
    if let Some((server, tool)) = name.strip_prefix("mcp__").and_then(|s| s.split_once("__")) {
        return one_line(&format!("{server} / {tool}"));
    }
    let keys: &[&str] = match name {
        "Bash" | "PowerShell" => &["command"],
        "Read" | "Write" | "Edit" => &["file_path", "path"],
        "Grep" | "Glob" => &["pattern"],
        "Agent" | "Task" | "REPL" => &["description"],
        "WebSearch" | "WebResearch" => &["query"],
        "WebFetch" => &["url"],
        "Skill" => &["skill"],
        _ => &[],
    };
    one_line(keys.iter().find_map(|key| input[*key].as_str()).unwrap_or(name))
}

/// The file a call works on, when its tool has one.
pub fn tool_path<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    match name {
        // Handover permission checks use this field as evidence for the Claude Code Read.
        // An informal `path` can be summarized for display but cannot stand for `file_path`.
        "Read" => input["file_path"].as_str(),
        "Write" | "Edit" => input["file_path"].as_str().or_else(|| input["path"].as_str()),
        "NotebookEdit" => input["notebook_path"].as_str(),
        _ => None,
    }
}

fn one_line(text: &str) -> String {
    text.split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `type` and `uuid` of one transcript record, read without building it: a prompt with
/// pictures can be megabytes, and only these two are wanted (a rewind's ids). `None` when the
/// line is not a record.
pub fn record_head(line: &[u8]) -> Option<(String, Option<String>)> {
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(rename = "type")]
        kind: Option<String>,
        uuid: Option<String>,
    }
    let head: Head = serde_json::from_slice(line).ok()?;
    Some((head.kind?, head.uuid))
}

#[cfg(test)]
#[test]
fn a_records_head_is_read_past_a_large_picture() {
    let picture = "A".repeat(4 << 20);
    let line = format!(
        "{{\"parentUuid\":null,\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"image\",\"source\":{{\"data\":\"{picture}\"}}}}]}},\"uuid\":\"u1\",\"n\":1.5e400}}
"
    );
    assert_eq!(record_head(line.as_bytes()), Some(("user".to_owned(), Some("u1".to_owned()))));
    assert_eq!(record_head(b"{\"type\":\"mode\"}"), Some(("mode".to_owned(), None)));
    assert_eq!(record_head(b"not json"), None);
}

#[cfg(test)]
mod active_pages_tests;
#[cfg(test)]
mod active_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod waiting_tests;
#[cfg(test)]
mod workflow_tests;
