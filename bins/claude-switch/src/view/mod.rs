//! Session view integration with the window, terminal and splitter.

mod agent_card;
pub(crate) mod agent_status;
pub mod attach;
pub mod chat;
mod discovery;
mod documents;
mod draft_pictures;
mod links;
pub(crate) mod look;
pub(crate) mod message_box;
pub(crate) mod model;
pub mod opencode;
pub(crate) mod other_jobs;
mod outputs;
mod pasted;
mod pictures;
mod preview;
mod quote;
pub mod reader;
mod scroll;
mod segment;
mod shells;
mod text;
mod ui;
pub(crate) use ui::{ChatAnchor, Reading, motion::draw_chat_frame};
mod working;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use claude_switch_core::Launch;
use claude_switch_core::transcript::ItemId;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::Cx;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::splitter::{self, Axis, Hold, Splitter};
use mdshared_ui::theme::Palette;

use crate::state::{AppState, Msg, Target};
use crate::winfile::WindowFile;

const AXIS: Axis = Axis::Horizontal;
const POLL: Duration = Duration::from_millis(500);
pub(crate) const SESSION_CHANGED: &str =
    "Session changed in the terminal. Reopen the session to attach its transcript.";

fn enabled(preference: Option<bool>, width: f32) -> bool {
    preference.unwrap_or(width >= 1100.0)
}

pub struct Window {
    pub splitter: Splitter,
    /// The docked Markdown panel's width and reading width, shared by every pane.
    pub markdown: ui::Panel,
    area: Rect,
    pane_area: Rect,
    text_focus: bool,
    pub demo_permission: bool,
    pub demo_working: bool,
}

impl Window {
    pub fn new(prefs: &WindowFile) -> Self {
        let mut splitter = Splitter::new(Hold::B(440.0)).min(270.0, 330.0);
        if !prefs.session_split.is_empty() {
            splitter.apply_setting(prefs.session_split.split(';').next().unwrap_or_default());
        }
        Self {
            splitter,
            markdown: ui::Panel::from_settings(&prefs.markdown_split, &prefs.markdown_reading),
            area: Rect::default(),
            pane_area: Rect::default(),
            text_focus: false,
            demo_permission: false,
            demo_working: false,
        }
    }
}

/// What a pane knows about its session, from the live record and the transcript folder.
enum Identity {
    Attached(PathBuf),
    /// The record names a new session whose transcript the CLI has not written yet.
    Awaiting,
    Unverified,
}

type Wake = std::sync::Arc<dyn Fn() + Send + Sync>;

pub struct Pane {
    model: model::Model,
    wake: Wake,
    /// A new session this pane followed and the one it continues, for the Threads link.
    pub(crate) continued: Option<(String, String)>,
    /// A session this pane left for the one its transcript said the conversation goes on in
    /// (`continued-in`, as `/fork` writes), and that one: the live record may go on naming the first.
    left: Option<(String, String)>,
    pub chat: chat::Chat,
    pub(crate) transcript_source: model::Source,
    verified_path: Option<PathBuf>,
    /// Where the session's transcript ended when this tab's Claude Code process attached to it:
    /// its length when first verified, where a `/clear` or `/resume` in the same process found it,
    /// 0 for a new chat. What a process that is gone started before this point it will never
    /// report on (a goal waits only for MCP tasks from here on). A session this process had
    /// attached to before (`/resume` away and back) keeps its first point: see `attached`.
    attached_at: Option<u64>,
    /// Per session (lowercase id), the lowest point this tab's process attached to it at: its
    /// launch offset, or where it first verified or followed it. A `/resume` away and back in the
    /// same process would otherwise move the point past a background shell it still runs, read
    /// then as a gone process's (verification V2-N2, 2026-12-01). One pane per process: a
    /// relaunch makes a new pane, and this starts empty again.
    attached: std::collections::HashMap<String, u64>,
    /// Per session (lowercase id), from when a model call in it is this tab's process's (Unix ms):
    /// `i64::MIN` for the session it showed first or a new one it went on in (`/clear`), which are
    /// its own from its start; for an existing transcript it moved into (`/resume`), the last time
    /// the live record still named the session before, as the move came after that. An earlier
    /// call was another process's, which will never answer it (`Model::request_floor`). A
    /// `/resume` away and back keeps the first time.
    attached_ms: std::collections::HashMap<String, i64>,
    /// When the live record was last seen naming the session this pane reads (Unix ms): when that
    /// tab's own record was read, by an identity check or a running poll (`note_named`).
    named_ms: Option<i64>,
    /// Per session (lowercase id), the agent stops the terminal's list showed there
    /// (`Model::take_stops`), kept while the pane reads another session.
    stops: std::collections::HashMap<String, std::collections::BTreeMap<String, model::AgentSeen>>,
    /// The process was launched as a new chat (no session): the first session it shows is its
    /// own from the start, also when its first verified read comes late (round 2, V2-N2). Holds
    /// the launch time (Unix seconds): a session it `/resume`d before that read is not its own
    /// from the start, only from its first record at or after the launch (round 3, R3-N1).
    launched_new: Option<i64>,
    pub(crate) ui: ui::Ui,
    working: working::Working,
    cwd: PathBuf,
    next: Option<Instant>,
    /// When a hidden tab whose mark turns reads its records next (`chat::input`, `MARK_POLL`).
    mark_next: Option<Instant>,
    _demo: Option<crate::demo::Transcript>,
}

/// A transcript's length, measured the one way the goal and the gate both use: `None` for
/// anything that is not a plain file (a link, a folder, a file that is gone).
fn file_len(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then_some(meta.len())
}

/// Where a new chat's process starts in the transcript it shows first: the end of the last record
/// stamped before its launch (a second's slack, towards holding), so an old session it `/resume`d
/// is its own only from the launch on and a shell an earlier process left "running" there does
/// not read as live (round 3, R3-N1). Its own new session has no such record: 0, as for a file
/// that cannot be read.
fn own_from(path: &Path, launch: i64) -> u64 {
    own_from_chunked(path, launch, 64 * 1024)
}

/// Does this line carry a stamp before the launch (a second's slack)?
fn stamped_before(line: &[u8], launch: i64) -> bool {
    serde_json::from_slice::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v.get("timestamp")?.as_str().and_then(claude_switch_core::usage::timestamp))
        .is_some_and(|t| t < launch - 1)
}

/// `own_from` reading from the end in chunks of `chunk` bytes and stopping at the last record
/// stamped before the launch, so a very large old session is not read whole on the window thread
/// (round 5, R4-N1). The answer is the one a read from the start would give.
fn own_from_chunked(path: &Path, launch: i64, chunk: usize) -> u64 {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return 0 };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return 0 };
    let chunk = chunk.max(1) as u64;
    // `tail`: the front of the oldest, not yet whole line read so far.
    let mut tail: Vec<u8> = Vec::new();
    let mut pos = len;
    while pos > 0 {
        let take = chunk.min(pos);
        pos -= take;
        let mut buf = vec![0u8; take as usize];
        if file.seek(SeekFrom::Start(pos)).and_then(|_| file.read_exact(&mut buf)).is_err() {
            return 0;
        }
        buf.extend_from_slice(&tail);
        // Whole lines start after the first newline, or at the file's start.
        let first = if pos == 0 { 0 } else { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) };
        let mut start = first;
        let mut lines = Vec::new();
        for line in buf[first..].split_inclusive(|&b| b == b'\n') {
            lines.push((start, line));
            start += line.len();
        }
        for (at, line) in lines.into_iter().rev() {
            if stamped_before(line, launch) {
                return pos + (at + line.len()) as u64;
            }
        }
        buf.truncate(first);
        tail = buf;
    }
    0
}

impl Pane {
    /// Use the MCP task's launch item, even when the result has its own row.
    pub(crate) fn show_worker_call(&mut self, job: &str) -> bool {
        if self.model.agent.is_some() {
            return false;
        }
        let Some(task) = self.model.mcp_tasks.iter().find(|task| task.job == job && chat::side::worker_job(task))
        else {
            return false;
        };
        self.model.items.contains_key(&task.tool) && self.ui.jump_to_tool(&self.model, task.tool)
    }

    /// Tests: the agents as the transcript lists them.
    #[cfg(test)]
    pub(crate) fn agents_mut(&mut self) -> &mut Vec<claude_switch_core::transcript::Subagent> {
        &mut self.model.agents
    }

    /// The session's working folder.
    pub(crate) fn folder(&self) -> &std::path::Path {
        &self.cwd
    }

    /// What a branch at the message `item` copies: the transcript the reader reads (its file and
    /// the session id it verified) and where to cut it (`Model::branch_cut`). Why not, otherwise.
    pub(crate) fn branch_plan(
        &self,
        item: ItemId,
    ) -> Result<(PathBuf, String, claude_switch_core::branch::Cut), &'static str> {
        if self.model.agent.is_some() {
            return Err("Branch works in the session's own conversation, not in a subagent's.");
        }
        let cut = self.model.branch_cut(item).ok_or("Branch works at the end of a turn that has ended.")?;
        let id = self.model.session_id().ok_or("The session is not verified yet. Try again in a moment.")?;
        let path = self.verified_path.clone().ok_or("The session's transcript is not read yet.")?;
        let named = path.file_stem().is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case(id));
        if !named {
            return Err("The transcript Chat reads is not this session's.");
        }
        Ok((path, id.to_owned(), cut))
    }

    fn transcript_end(&self) -> Option<u64> {
        if self.chat.awaiting_transcript {
            // No file yet: everything the CLI writes to it later is newer than this input.
            return Some(0);
        }
        file_len(self.verified_path.as_ref()?)
    }

    /// The tab stops showing: what Chat's last layout showed was seen (`view::ui::unread`).
    pub(crate) fn unread_left(&mut self, now: i64) {
        self.ui.tab_left(now);
    }

    /// The tab shows again. A hidden tab's transcript is read only now and then
    /// (`goal::refresh_for_memory`), so what was written while away is what lies before the
    /// file's end now: some of it may be read already, the next poll brings the rest. Not in a
    /// subagent's conversation, whose entries are places in another file.
    pub(crate) fn unread_shown(&mut self) {
        let end =
            self.transcript_end().filter(|_| self.model.agent.is_none()).map(|offset| ItemId { offset, block: 0 });
        self.ui.tab_shown(&self.model, end);
    }

    pub(crate) fn note_terminal_input(&mut self) {
        self.chat.invalidate_input(&self.model.chat, self.transcript_end());
    }

    /// A wheel report to the program: input, but not one that stops Chat's card key sequences.
    pub(crate) fn note_terminal_wheel(&mut self) {
        self.chat.invalidate_pointer_input(&self.model.chat, self.transcript_end());
    }

    fn note_composer_input(&mut self) {
        self.chat.watermark_input(&self.model.chat, self.transcript_end());
    }

    /// Keys of a message going into the running turn: Claude Code records it as part of that turn
    /// (a `queued_command`), never as a new prompt, so the turn stays the one the transcript shows
    /// (Stop, the gate); only the input's time is noted.
    fn note_composer_input_into_turn(&mut self, into_turn: bool) {
        if into_turn {
            self.chat.note_input();
        } else {
            self.note_composer_input();
        }
    }
    pub fn restore_chat_layout(&mut self, chat: bool) {
        self.chat.enabled = chat;
        self.ui.set_chat(chat);
    }

    pub(crate) fn pinned_id(&self) -> Option<&str> {
        match &self.transcript_source {
            model::Source::File(path) | model::Source::Predicted(path) | model::Source::Demo(path) => {
                path.file_stem()?.to_str()
            }
            model::Source::Discover { verified, .. } => verified.get().map(String::as_str),
        }
    }

    /// What the live record's `id` proves for this pane's source; pins it when it is new.
    fn resolve(&self, id: &str) -> Identity {
        let id = self.pinned_id().unwrap_or(id).to_owned();
        match self.transcript_source.probe(&id) {
            model::Probe::Found(path) if self.transcript_source.pin(&id) => Identity::Attached(path),
            model::Probe::Missing(_) if self.transcript_source.pin(&id) => Identity::Awaiting,
            _ => Identity::Unverified,
        }
    }

    /// The same process now names `id` (`/clear`, `/resume`, compaction): read that session
    /// instead. Refused when the first message was sent for a transcript that never appeared,
    /// or when `id`'s transcript exists but is not this tab's (another folder, invalid ID).
    fn follow(&mut self, id: &str, handover: bool) -> bool {
        if self.chat.awaiting_transcript && self.chat.first_sent {
            return false;
        }
        // Following any session ends a mapping from a `continued-in` (set again by that follow).
        self.left = None;
        let Some(source) = self.transcript_source.follow(&self.cwd, id) else { return false };
        // Only a session this tab had attached and verified is a parent: not one it was refused
        // for, nor a new chat whose transcript was never written.
        let verified = self.verified_path.is_some() && !self.chat.identity_unverified;
        let previous = self.pinned_id().filter(|_| verified).map(str::to_owned);
        let (end, attached, since) = match source.probe(id) {
            model::Probe::Found(path) => (
                std::fs::symlink_metadata(&path).map_or(u64::MAX, |m| m.len()),
                file_len(&path),
                self.named_ms.unwrap_or(i64::MIN),
            ),
            // A session the CLI has yet to write (`/clear`, compaction) continues this one; an
            // existing transcript (`/resume`) is another conversation and is not linked.
            model::Probe::Missing(_) => {
                self.continued = previous.map(|old| (id.to_owned(), old));
                (0, Some(0), i64::MIN)
            }
            model::Probe::Rejected => return false,
        };
        self.attached_ms.entry(id.to_ascii_lowercase()).or_insert(since);
        let wake = self.wake.clone();
        let knowledge = self.model.mcp_knowledge.clone();
        if let Some(old) = self.pinned_id().map(str::to_ascii_lowercase) {
            let stops = self.model.take_stops();
            self.stops.insert(old, stops);
        }
        self.model =
            model::Model::after(source.clone(), self.cwd.clone(), self.model.generation, handover, move || wake());
        self.model.mcp_knowledge = knowledge;
        if let Some(stops) = self.stops.remove(&id.to_ascii_lowercase()) {
            self.model.keep_stops(stops);
        }
        self.transcript_source = source;
        self.verified_path = None;
        self.attached_at = self.attach_point(id, attached);
        self.chat.followed(&self.model.chat, end);
        true
    }

    /// A stream tab's session became `id` after a reset (`/clear`): read that session's
    /// transcript from now on (`view::chat::stream`). Whether it was followed.
    pub(crate) fn follow_reset(&mut self, id: &str) -> bool {
        self.follow(id, false)
    }

    pub(super) fn turn_ended(&mut self) {
        if !self.model.loaded
            && let Some(id) = self.pinned_id()
            && let model::Probe::Missing(path) = self.transcript_source.probe(id)
        {
            self.model.missing_notice = Some(format!("Transcript not found: {}", path.display()));
        }
        self.model.poll();
    }

    /// The session the live record's `found` stands for: the one this pane went on in when the
    /// record still names the session the transcript left (`continued-in`).
    /// The live record named `found`: once it names anything but the session left (the one gone on
    /// in, as the record catches up, or a third), the mapping is done with, so a later return to
    /// the old session (`/resume`) is followed as any other.
    pub(crate) fn note_live_record(&mut self, found: Option<&str>) {
        if let (Some((old, _)), Some(id)) = (&self.left, found)
            && !id.eq_ignore_ascii_case(old)
        {
            self.left = None;
        }
    }

    pub(crate) fn live_session(&self, found: Option<&str>) -> Option<String> {
        let left = self.left.as_ref().filter(|(old, _)| found.is_some_and(|id| id.eq_ignore_ascii_case(old)));
        left.map(|(_, new)| new.clone())
    }

    /// Follows the session this pane's own, verified transcript says the conversation goes on in
    /// (Claude Code's `continued-in` record, written last by `/fork`), as it follows the live
    /// record. Its id, when followed.
    pub(crate) fn follow_continuation(&mut self) -> Option<String> {
        let next = self.model.chat.continued_in.clone()?;
        let old = self.pinned_id()?.to_owned();
        let own = self.model.session_id().is_some_and(|id| id.eq_ignore_ascii_case(&old));
        if !own || next.eq_ignore_ascii_case(&old) || self.verified_path.is_none() || self.chat.identity_unverified {
            return None;
        }
        if !self.follow(&next, false) {
            return None;
        }
        self.left = Some((old, next.clone()));
        Some(next)
    }

    pub(crate) fn update_identity(&mut self, found: Option<&str>, handover: bool) -> bool {
        let mismatch = self.pinned_id().zip(found).is_some_and(|(pin, id)| !pin.eq_ignore_ascii_case(id));
        let followed = mismatch && found.is_some_and(|id| self.follow(id, handover));
        let refused = mismatch && !followed;
        let identity = found.filter(|_| !refused).map_or(Identity::Unverified, |id| self.resolve(id));
        let (path, awaiting) = match identity {
            Identity::Attached(path) => (Some(path), false),
            Identity::Awaiting => (None, true),
            Identity::Unverified => (None, false),
        };
        let unverified = path.is_none() && !awaiting;
        if self.attached_at.is_none() {
            // The first sight of this session in this process (a `follow` sets it itself).
            let at = match &path {
                Some(path)
                    if self.attached.is_empty()
                        && let Some(launch) = self.launched_new =>
                {
                    Some(own_from(path, launch))
                }
                Some(path) => file_len(path),
                None => awaiting.then_some(0),
            };
            self.attached_at = match self.pinned_id().map(str::to_owned) {
                Some(id) => {
                    self.attached_ms.entry(id.to_ascii_lowercase()).or_insert(i64::MIN);
                    self.attach_point(&id, at)
                }
                None => at,
            };
        }
        let changed = followed
            || self.chat.identity_unverified != unverified
            || self.chat.awaiting_transcript != awaiting
            || (refused && self.model.error.as_deref() != Some(SESSION_CHANGED));
        if self.chat.identity_unverified != unverified {
            self.chat.invalidate(&self.model.chat);
        }
        self.verified_path = path;
        self.chat.identity_unverified = unverified;
        self.chat.awaiting_transcript = awaiting;
        if refused {
            self.model.error = Some(SESSION_CHANGED.into());
        } else if !unverified && self.model.error.as_deref() == Some(SESSION_CHANGED) {
            self.model.error = None;
        }
        changed
    }

    fn sync_parent(&mut self, term: &crate::term::Term) -> bool {
        use agent_status::Parent;
        let running = term.running();
        let parent = if term.ended.is_some() || (term.pty.is_some() && !running) {
            Parent::Exited
        } else if (self.verified_transcript().is_some() || self.chat.awaiting_transcript) && running {
            Parent::Running(term.started_ms)
        } else {
            Parent::Unverified
        };
        // A `/resume` into a session another process left a model call open in does not make that
        // call this process's. Only that evidence: the background work a `/resume` carries into
        // the session keeps the process's start.
        let floor = self.pinned_id().and_then(|id| self.attached_ms.get(&id.to_ascii_lowercase()));
        let floor = self.model.set_request_floor(floor.copied().unwrap_or(i64::MIN));
        self.model.set_agent_parent(parent) | floor
    }

    /// The live record still named the session this pane reads when it was read at `at` (Unix
    /// ms): the newest such read counts.
    pub(crate) fn note_named(&mut self, at: i64) {
        self.named_ms = Some(self.named_ms.map_or(at, |was| was.max(at)));
    }

    pub(crate) fn running_worker_job_ids(&self, goal: &claude_switch_core::goal::Goal) -> Vec<String> {
        self.model
            .mcp_tasks
            .iter()
            .filter(|m| {
                m.status == claude_switch_core::transcript::McpStatus::Running
                    && m.worker_launch
                    && goal.holds_mcp(&m.id, m.tool.offset)
            })
            .map(|m| m.job.clone())
            .collect()
    }

    /// Tests: see `named_ms`.
    #[cfg(test)]
    pub(crate) fn named_ms(&self) -> Option<i64> {
        self.named_ms
    }

    /// Tests outside the view: a background shell as the records give it, running or ended.
    #[cfg(test)]
    pub(crate) fn set_background_shell(&mut self, id: &str, running: bool) {
        use claude_switch_core::transcript::{BackgroundShell, ItemId, ShellKind, ShellStatus};
        let status = if running { ShellStatus::Running } else { ShellStatus::Finished(Some(0)) };
        match self.model.shells.iter_mut().find(|s| s.id == id) {
            Some(shell) => shell.status = status,
            None => self.model.shells.push(BackgroundShell {
                kind: ShellKind::Command,
                tool: ItemId { offset: u64::MAX / 2, block: 0 },
                id: id.into(),
                command: id.into(),
                output: String::new(),
                status,
                start_ms: None,
                end_ms: None,
            }),
        }
        self.model.recount();
    }

    /// Tests outside the view: a background monitor, running, started at `start_ms`.
    #[cfg(test)]
    pub(crate) fn push_monitor(&mut self, id: &str, start_ms: i64) {
        use claude_switch_core::transcript::{BackgroundShell, ItemId, ShellKind, ShellStatus};
        self.model.shells.push(BackgroundShell {
            kind: ShellKind::Monitor { expires_ms: None },
            tool: ItemId { offset: u64::MAX / 2, block: 0 },
            id: id.into(),
            command: id.into(),
            output: String::new(),
            status: ShellStatus::Running,
            start_ms: Some(start_ms),
            end_ms: None,
        });
        self.model.recount();
    }

    /// Tests outside the view: an MCP task and a background agent's launch with no end recorded,
    /// both started at `start_ms`.
    #[cfg(test)]
    pub(crate) fn push_open_tasks(&mut self, start_ms: Option<i64>) {
        use claude_switch_core::transcript::{ItemId, LaunchKind, Launched, McpStatus, McpTask};
        let tool = ItemId { offset: u64::MAX / 2, block: 0 };
        self.model.mcp_tasks.push(McpTask {
            tool,
            id: "task".into(),
            job: "job".into(),
            name: "workers/run".into(),
            worker_call: None,
            worker_launch: false,
            status: McpStatus::Running,
            start_ms,
            end_ms: None,
            summary: None,
            result: None,
            expires_ms: None,
        });
        self.model.launched.push(Launched {
            at: tool,
            id: "agent".into(),
            kind: LaunchKind::Agent,
            open: true,
            workflow: None,
            start_ms,
            end: None,
        });
        self.model.recount();
    }

    /// Tests outside the view: the Claude Code process the tab runs started at this time (Unix
    /// ms), or `None` once it exited.
    #[cfg(test)]
    pub(crate) fn set_process(&mut self, started: Option<i64>) {
        use agent_status::Parent;
        self.model.set_agent_parent(started.map_or(Parent::Exited, Parent::Running));
    }

    /// See [`Pane::attached_at`]: `None` until the session is verified.
    pub(crate) fn attached_at(&self) -> Option<u64> {
        self.attached_at
    }

    /// The process was started on `session`'s transcript when it was `offset` long: what is past
    /// that is this process's, also what it writes before the first verified read (V2-N2).
    pub(crate) fn launched_at(&mut self, session: &str, offset: u64) {
        self.attach_point(session, Some(offset));
    }

    /// The process was started as a new chat, on no session: see `launched_new`.
    pub(crate) fn launched_new(&mut self) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.launched_new = Some(i64::try_from(now).unwrap_or(i64::MAX));
    }

    /// `at`, or the lower point this process attached to `id` at before (`attached`).
    fn attach_point(&mut self, id: &str, at: Option<u64>) -> Option<u64> {
        let at = at?;
        let point = self.attached.entry(id.to_ascii_lowercase()).or_insert(at);
        *point = (*point).min(at);
        Some(*point)
    }

    pub(crate) fn verified_transcript(&self) -> Option<&Path> {
        self.verified_path.as_deref()
    }

    pub(crate) fn chat_info(&self) -> &claude_switch_core::transcript::ChatInfo {
        &self.model.chat
    }

    #[cfg(test)]
    pub(crate) fn chat_info_mut(&mut self) -> &mut claude_switch_core::transcript::ChatInfo {
        &mut self.model.chat
    }

    /// Where the transcript of `id`, the session this pane is pinned to, is or will be written:
    /// its verified file, else the file Claude Code is awaited to write (after `/clear`, in the
    /// project folder of the folder it runs in, or beside the session it came from).
    pub(crate) fn transcript_of(&self, id: &str) -> Option<PathBuf> {
        if !self.pinned_id().is_some_and(|pin| pin.eq_ignore_ascii_case(id)) {
            return None;
        }
        match self.transcript_source.probe(id) {
            model::Probe::Found(path) | model::Probe::Missing(path) => Some(path),
            model::Probe::Rejected => None,
        }
    }

    /// Length before launching a known resume, not after its process has already written.
    pub(crate) fn launch_transcript_offset(&self) -> u64 {
        self.transcript_source.find_file().and_then(|file| std::fs::metadata(file).ok()).map_or(0, |meta| meta.len())
    }
}

impl AppState {
    /// Tells the chats of the tab left and the tab shown, once per switch, at the first frame
    /// that shows another tab (`view::ui::unread`): a comparison per frame, nothing more. A tab
    /// shown and left again between two frames was never on screen, and is not told.
    pub(crate) fn note_shown_tab(&mut self) {
        let shown = self.tabs.shown_id();
        let Some(left) = self.unread_tab.replace(shown) else {
            // The window's first frame: what any tab holds now was never seen here.
            return;
        };
        if left == shown {
            return;
        }
        let now = (crate::list::now_ms() / 1000) as i64;
        if let Some(tab) = self.tabs.get_mut(left) {
            if let Some(pane) = &mut tab.pane {
                pane.unread_left(now);
            }
            if let Some(chat) = &mut tab.opencode_chat {
                chat.shown_changed(false, now);
            }
        }
        if let Some(tab) = self.tabs.get_mut(shown) {
            if let Some(pane) = &mut tab.pane {
                pane.unread_shown();
            }
            if let Some(chat) = &mut tab.opencode_chat {
                chat.shown_changed(true, now);
            }
        }
    }

    pub(crate) fn scroll_wake_due(&mut self, now: Instant) -> bool {
        if !self.session_visible(self.session_view.area.w) {
            return false;
        }
        self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()).is_some_and(|pane| {
            let scroll = pane.ui.scroll_tick(now);
            let side = pane.chat.details.visibility.expire(now);
            scroll || side || pane.ui.cut_deadline.is_some_and(|d| d <= now)
        })
    }
    pub fn session_visible(&self, width: f32) -> bool {
        self.tabs.shown().is_some_and(|tab| tab.pane.is_some())
            && (self.chat_active() || self.session_width_enabled(width))
    }

    pub fn session_width_enabled(&self, width: f32) -> bool {
        enabled(self.win_file.session_view, width)
    }

    pub fn toggle_session_view(&mut self) {
        if !self.chat_active() && self.tabs.shown().is_some_and(|tab| tab.pane.is_some()) {
            self.win_file.session_view = Some(!self.session_visible(self.session_view.area.w));
            self.session_view.text_focus = false;
            // A scrollbar drag in the panel ends with the view that held it.
            if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
                pane.chat.details.hide_scrollbar();
            }
            self.save_window();
        }
    }

    fn shown_pane(&mut self, width: f32) -> Option<&mut Pane> {
        if !self.session_visible(width) {
            return None;
        }
        self.tabs.shown_mut()?.pane.as_mut()
    }

    pub fn start_demo_session(&mut self) {
        if !self.source.is_demo() || !self.tabs.is_empty() {
            return;
        }
        let demo = match crate::demo::Transcript::new_details() {
            Ok(demo) => demo,
            Err(e) => {
                self.error("Could not start the demo transcript", e.to_string());
                return;
            }
        };
        let mut terminal = crate::term::Term::empty(self.grid);
        terminal.feed(
            concat!(
                "\x1b[1mClaude Code · demo\x1b[0m\r\n",
                "\x1b[2mSynthetic session · no CLI process\x1b[0m\r\n\r\n",
                "> Make a north ridge pocket guide.\r\n\r\n",
                "  The demo is waiting for a decision about field-notes.md.\r\n",
                "  Chat keeps your draft and blocks both Send buttons while waiting.\r\n",
                "\x1b[?2004h",
                "\x1b[?25l",
            )
            .as_bytes(),
        );
        let preview = self.config.appearance.backdrop != "off";
        let permission = self.session_view.demo_permission;
        if self.session_view.demo_working {
            terminal.feed("\r\n✻ Shimmying… (53m 37s · ↓ 27.1k tokens)\r\n  esc to interrupt".as_bytes());
        }
        if permission {
            terminal.feed("\r\nDo you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\nEsc to cancel".as_bytes());
        }
        if preview && !permission {
            terminal.feed(b"\x1b[44m Explicit background \x1b[0m\r\nSelected text\r\nCursor: \x1b[?25h");
            let line = terminal.screen.screen_start() + 8;
            let mut selection = mdshared_term::Selection::start(
                &terminal.screen,
                mdshared_term::Point::new(line, 0),
                mdshared_term::SelectionKind::Stream,
                1,
            );
            selection.extend(&terminal.screen, mdshared_term::Point::new(line, 12));
            terminal.selection = Some(selection);
        }
        let account = self.current().slug.clone();
        let id = self.tabs.open(
            crate::tabs::NewTab {
                label: "Field guide · Demo".into(),
                color: self.account_color(&account),
                session: Some("field-guide".into()),
                account: Some(account),
            },
            terminal,
        );
        let mut pane = self.new_session_pane(model::Source::Demo(demo.path().to_owned()), demo.cwd().to_owned());
        pane._demo = Some(demo);
        pane.verified_path = pane.transcript_source.find_file();
        pane.chat = chat::Chat::demo();
        if permission {
            pane.chat.seed_permission_demo();
        } else if preview {
            pane.chat.open_drawer();
        }
        pane.ui.chat_conversation(&mut pane.model);
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.pane = Some(pane);
        }
        if let Some(args) = self.debug_stream.take()
            && let Err(e) = self.demo_stream_tab(id, &args)
        {
            self.error("Could not start fake-claude", e.to_string());
        }
        if self.debug_list {
            self.show_sessions();
        }
    }

    pub fn pane_for_launch(&self, launch: &Launch, session: Option<&str>, account: Option<&str>) -> Option<Pane> {
        if launch.args.first().is_some_and(|arg| arg == "--session-id") {
            let (id, account) = (session?, account?);
            let path = crate::compact_open::transcript_path(&self.config, launch, account, id)?;
            return Some(self.new_session_pane(model::Source::Predicted(path), launch.cwd.clone()?));
        }
        if !session_launch(launch) {
            return None;
        }
        let cwd = launch.cwd.clone()?;
        let source = if let Some(id) = session {
            model::Source::File(self.sessions.get(*self.by_id.get(id)?)?.file.clone())
        } else {
            let account = claude_switch_core::account(&self.config, account?).ok()?;
            model::Source::Discover {
                config: account.cli_dir.clone(),
                cwd: cwd.clone(),
                started: SystemTime::now(),
                verified: Default::default(),
                beside: None,
            }
        };
        Some(self.new_session_pane(source, cwd))
    }

    pub(crate) fn new_session_pane(&self, source: model::Source, cwd: PathBuf) -> Pane {
        let proxy = self.proxy.clone();
        let wake: Wake = std::sync::Arc::new(move || {
            if let Some(proxy) = &proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(Msg::SessionView);
            }
        });
        let mut model = model::Model::new(source.clone(), cwd.clone(), {
            let wake = wake.clone();
            move || wake()
        });
        model.mcp_knowledge = self.streams.mcp.clone();
        let mut chat = chat::Chat::default();
        let proxy = self.proxy.clone();
        chat.set_clipboard_wake(std::sync::Arc::new(move || {
            if let Some(proxy) = &proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(Msg::ChatClipboard);
            }
        }));
        chat.identity_unverified = true;
        chat.enabled = self.win_file.chat_default;
        let mut ui = ui::Ui::default();
        ui.set_chat(chat.enabled);
        ui.set_panel(self.session_view.markdown);
        ui.set_pastes(std::sync::Arc::clone(&self.sent_pastes));
        Pane {
            model,
            wake,
            continued: None,
            left: None,
            transcript_source: source,
            verified_path: None,
            attached_at: None,
            attached: Default::default(),
            attached_ms: Default::default(),
            named_ms: None,
            stops: Default::default(),
            launched_new: None,
            ui,
            working: Default::default(),
            cwd,
            next: None,
            mark_next: None,
            _demo: None,
            chat,
        }
    }

    /// Where the Session view or Chat goes in `area`, and what is left to the terminal. Layout
    /// only: the tick (`session_tick`) runs from the events, messages and wakes that come before
    /// a frame, never from a draw, where a redraw it asked for would start the next frame at once
    /// (owner's approval of the CPU review, 2026-12-01).
    pub fn layout_session_view(&mut self, area: Rect) -> Rect {
        self.session_view.area = area;
        if self.chat_active() {
            return self.layout_chat(area);
        }
        if self.session_visible(area.w) {
            let (terminal, _, pane) = self.session_view.splitter.rects(area, AXIS);
            self.session_view.pane_area = pane;
            terminal
        } else {
            self.session_view.pane_area = Rect::default();
            area
        }
    }

    pub fn session_tick(&mut self, cx: &mut Cx<'_, Msg>, output: bool) {
        self.typing.last_tick = Some(cx.now());
        if cx.window().is_minimized() == Some(true) {
            self.chat_input_tick(cx);
            return;
        }
        let width = cx.size().0;
        let now = cx.now();
        if !self.session_visible(width) {
            self.chat_input_tick(cx);
            return;
        }
        let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) else {
            self.chat_input_tick(cx);
            return;
        };
        if output || pane.next.is_none_or(|at| at <= now) {
            // The workflow runs shown open have their agents read, and only those.
            pane.model.watch_workflows(pane.chat.details.visible_workflows.iter().cloned().collect());
            pane.model.poll();
            if !pane.ui.overlay_open()
                && let Some(area) = pane.chat.agent_timer_area(pane.ui.detail_side(), self.session_view.pane_area)
            {
                cx.request_redraw(area);
            }
            // Chat's panel lists the shells among its sections; the Session view on their page.
            let shells = if pane.chat.enabled {
                pane.chat.detail_side() == Some(chat::Side::Shells)
            } else {
                pane.ui.detail_side() == Some(chat::Side::Shells)
            };
            if shells && !pane.ui.overlay_open() {
                for &id in pane.chat.details.visible_shells.iter().take(6) {
                    pane.model.request_shell_tail(id);
                }
                if pane.model.running.shells > 0 {
                    if pane.chat.enabled {
                        cx.request_redraw_all();
                    } else {
                        cx.request_redraw(self.session_view.pane_area);
                    }
                }
            }
            pane.next = Some(now + POLL);
        }
        if let Some(next) = pane.next {
            cx.wake_at(next);
        }
        self.session_ready(cx);
    }

    pub fn session_ready(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.session_visible(cx.size().0) || cx.window().is_minimized() == Some(true) {
            self.chat_input_tick(cx);
            return;
        }
        let area = self.session_view.pane_area;
        // Messages sent with cards are paired with the transcript's records of them, and kept
        // (`chat::pasted`): every conversation view reads the same record.
        let Some((collected, session, paired)) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()).map(|pane| {
            let collected = pane.model.collect();
            let session = pane.pinned_id().map(str::to_owned);
            pane.chat.pair_pastes(&pane.model, session.as_deref());
            let paired = pane.chat.take_paired_pastes();
            (collected, session, paired)
        }) else {
            self.chat_input_tick(cx);
            return;
        };
        let recorded = self.record_pastes(session.as_deref(), paired);
        let Some(tab) = self.tabs.shown_mut() else {
            self.chat_input_tick(cx);
            return;
        };
        let Some(pane) = &mut tab.pane else {
            self.chat_input_tick(cx);
            return;
        };
        if collected && let Some(st) = &tab.stream {
            chat::mcp_warning::on_model(pane, st, &mut tab.mcp_warned);
        }
        if pane.sync_parent(&tab.term) || collected || recorded {
            if pane.chat.enabled || pane.ui.overlay_open() || area.w <= 0.0 {
                cx.request_redraw_all();
            } else {
                cx.request_redraw(area);
            }
            if collected && tab.follow_continuation() {
                self.see_shown();
                self.rebuild_view();
                cx.request_redraw_all();
            }
        }
        self.chat_input_tick(cx);
        self.update_working(cx);
    }

    pub fn draw_session_view(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, area: Rect, pal: &Palette) {
        let rects = self.session_view.splitter.rects(area, AXIS);
        let mouse = self.background_pointer();
        let hot = self.session_view.splitter.hit(area, AXIS, mouse.0, mouse.1);
        let motion = cx.anim().animates();
        let tab = self.tabs.active.unwrap_or(0);
        let hover = self.hover;
        let details_active = self.nothing_over() && !self.picture_overlay() && !self.usage.popup.open;
        let mut hits = Vec::new();
        let diff = look::Diff::from_ansi(&self.term_colours.0.ansi);
        let scheme = self.term_colours.0;
        let mut details_motion = None;
        if let Some(pane) = self.shown_pane(area.w) {
            pane.ui.set_find_hidden(true);
            pane.ui.set_diff_colours(diff);
            pane.ui.set_terminal_colours(scheme);
            pane.chat.details.refresh_all(&pane.model, &pane.cwd);
            let files = pane.chat.details.file_count(&pane.model);
            pane.ui.set_file_count(files);
            pane.ui.draw(p, pal, rects.2, &mut pane.model, mouse, cx.now(), motion);
            if let Some(deadline) = pane.ui.scroll_deadline() {
                cx.wake_at(deadline);
            }
            if let Some(side) = pane.ui.detail_side() {
                let area = pane.ui.session_details_area(rects.2);
                pane.chat.details.panels = false;
                hits = pane.chat.details.draw(
                    p,
                    pal,
                    chat::side::Frame {
                        tab,
                        area,
                        side,
                        sections: false,
                        now: cx.now(),
                        motion,
                        diff,
                        model: &pane.model,
                        cwd: &pane.cwd,
                        hover: hover.filter(|_| details_active),
                    },
                );
                if let Some(deadline) = pane.chat.details.visibility.deadline() {
                    cx.wake_at(deadline);
                    if motion {
                        details_motion = Some(area);
                    }
                }
            } else {
                pane.chat.details.hide_scrollbar();
                pane.chat.details.visible_shells.clear();
                pane.chat.details.visible_workflows.clear();
            }
            if pane.ui.animating() && motion {
                self.animation.regions.push(rects.2);
            }
            splitter::draw(p, pal, rects, AXIS, hot);
            self.hits.push((rects.1, Target::Splitter));
        }
        self.animation.regions.extend(details_motion);
        if details_active {
            self.hits.extend(hits);
        }
    }

    pub fn draw_session_overlay(&mut self, p: &mut Painter, pal: &Palette, window: Rect) {
        if self.picture_overlay() {
            self.animation.overlay(ui::Ui::overlay_bounds(window));
        }
        let mouse = self.picture_pointer();
        let radius = crate::windowlook::Cards::for_frame(self, p).decoration(10.0);
        if let Some(reader) = self.shown_reader() {
            reader.draw_overlay(p, pal, window, mouse, radius);
        }
        if let Some(pane) = self.shown_pane(window.w) {
            pane.ui.draw_overlay(p, pal, window, &pane.model, mouse, radius);
        }
    }

    pub fn picture_overlay(&self) -> bool {
        let details = !self.terminal_shown()
            && !self.tabs.workers_shown()
            && self.details_reader.as_ref().is_some_and(|r| r.overlay_open() && self.selected.as_ref() == Some(&r.id));
        details
            || self.session_visible(self.session_view.area.w)
                && self.tabs.shown().and_then(|tab| tab.pane.as_ref()).is_some_and(|pane| pane.ui.overlay_open())
    }

    fn sync_drawer_focus(&mut self) {
        if self.session_view.text_focus && self.chat_active() && !self.chat_takes_input() {
            self.clear_session_text_focus();
        }
    }

    pub fn session_key(&mut self, width: f32, name: &KeyName, mods: Mods) -> bool {
        // Automatic drawer opens can also transfer focus between key events.
        self.sync_drawer_focus();
        // The details conversation has the keys it was clicked for only while the Sessions page
        // keeps the keyboard there: once Tab, Ctrl+F or typing moved it, the reader lets go.
        let list = self.focus == crate::state::Focus::List;
        if let Some(reader) = self.shown_reader() {
            if !list && !reader.overlay_open() {
                reader.blur();
                return false;
            }
            return reader.key(name, mods);
        }
        (self.session_view.text_focus || self.picture_overlay())
            && self.shown_pane(width).is_some_and(|pane| {
                (!pane.chat.control_has_keys() || pane.ui.overlay_open()) && pane.ui.key(name, mods)
            })
    }

    pub fn clear_session_text_focus(&mut self) {
        if let Some(reader) = &mut self.details_reader {
            reader.blur();
        }
        self.session_view.text_focus = false;
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.ui.blur();
        }
    }

    pub fn session_press(&mut self, width: f32, mods: mdshared_ui::keys::Mods, x: f32, y: f32, clicks: u32) -> bool {
        if let Some(reader) = self.shown_reader() {
            if reader.press(x, y, clicks, mods) {
                self.pressed = None;
                self.focus = crate::state::Focus::List;
                return true;
            }
            return false;
        }
        let overlay = self.picture_overlay();
        if !overlay
            && !self.chat_active()
            && self.session_visible(width)
            && let Some(target) = self.hits.iter().rev().find_map(|(r, t)| {
                (r.contains(x, y) && matches!(t, Target::Chat(chat::Control::Detail(_)))).then_some(*t)
            })
        {
            self.pressed = Some(target);
            return true;
        }
        if !overlay && !self.chat_active() && self.session_visible(width) {
            let split = &mut self.session_view.splitter;
            let area = self.session_view.area;
            if split.hit(area, AXIS, x, y) {
                if clicks == 2 {
                    split.reset();
                    self.save_window();
                } else {
                    split.press(area, AXIS, x, y);
                }
                return true;
            }
        }
        let over = overlay || self.session_view.pane_area.contains(x, y);
        if over {
            self.pressed = None;
        }
        if over {
            self.session_view.text_focus = true;
        } else {
            self.clear_session_text_focus();
        }
        if over && let Some(pane) = self.shown_pane(width) {
            if pane.ui.press(x, y, clicks, mods, &mut pane.model) {
                let cwd = pane.cwd.clone();
                self.attach_picker(Some(&cwd), false);
            }
            return true;
        }
        false
    }

    pub fn session_release(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32) -> bool {
        if self.session_view.splitter.release() {
            self.save_window();
            return true;
        }
        if !self.nothing_over() {
            return false;
        }
        let mods = cx.mods();
        if let Some(reader) = self.shown_reader() {
            return reader.release(x, y, mods);
        }
        let Some(pane) = self.shown_pane(cx.size().0) else { return false };
        let previous = pane.ui.detail_side();
        let action = pane.ui.release(x, y, cx.mods(), &mut pane.model);
        if previous != pane.ui.detail_side() {
            pane.chat.details.reset_scroll();
            pane.chat.details.visible_shells.clear();
            pane.chat.details.visible_workflows.clear();
        }
        if let Some(panel) = pane.ui.take_panel_change() {
            self.share_markdown_panel(panel);
        }
        match action {
            ui::Release::ViewChild(_) | ui::Release::RunningWork(_) | ui::Release::Miss => false,
            ui::Release::Handled => true,
            ui::Release::ClipboardError(error) => {
                self.toast(error.into(), cx.now());
                true
            }
            ui::Release::Stop(turn) => {
                self.stop_conversation(cx, Some(turn));
                true
            }
            ui::Release::Shell(id) => {
                self.select_shell(Some(id));
                true
            }
            ui::Release::ShellList => {
                self.select_shell(None);
                true
            }
            ui::Release::Rewind(item) => {
                // The right-click menu's "Rewind to here…": the same start and checks.
                if let Some(tab) = self.tabs.active {
                    self.term_woke(cx);
                    self.rewind_from_menu(tab, item, cx.now());
                    self.arm_chat_tick(cx);
                }
                true
            }
            ui::Release::Branch(item) => {
                if let Some(tab) = self.tabs.active {
                    self.branch_at(cx.now(), tab, item);
                }
                true
            }
            ui::Release::Copy(_) | ui::Release::OpenLink(_) => true,
        }
    }

    /// The window lost focus with the button down: the divider, a scrollbar thumb or a text
    /// selection in hand ends where it got to, and a divider that moved is kept as a release
    /// keeps it.
    pub fn session_pointer_lost(&mut self) {
        self.tab_pointer_lost(self.tabs.active);
    }

    /// What the mouse holds in tab `id` (`None` for Sessions and Workers) ends where it got to, as
    /// the tab leaves the front with the button down (Ctrl+Tab): the release goes to the tab shown
    /// then, or to none.
    pub(crate) fn tab_pointer_lost(&mut self, id: Option<u64>) {
        if let Some(reader) = &mut self.details_reader {
            reader.pointer_lost();
        }
        // A card's field and the find bar have the same name in every tab: the drag would go on in
        // the next one's.
        self.field_mouse.cancel();
        // Back in this tab with the button still down, the release would act on what was pressed
        // before. A press on the window's own controls, such as the tab clicked, goes on.
        let before = self.mouse_presses.len();
        self.mouse_presses.retain(|(_, owner)| !owner.in_tab(id));
        if self.mouse_presses.len() != before {
            self.pressed = None;
            self.chat_press_subject = None;
        }
        self.list_bar.cancel();
        // Both: `|` and not `||`.
        if self.session_view.splitter.release() | self.splitter.release() {
            self.save_window();
        }
        let Some(tab) = id.and_then(|id| self.tabs.get_mut(id)) else { return };
        tab.panes.drag = None;
        tab.term.stop_pointer();
        for (_, term) in &mut tab.panes.extra {
            term.stop_pointer();
        }
        let panel = tab.pane.as_mut().and_then(|pane| {
            pane.chat.end_drag(None);
            pane.ui.pointer_lost();
            pane.ui.take_panel_change()
        });
        if let Some(panel) = panel {
            self.share_markdown_panel(panel);
        }
    }

    /// One pane's Markdown panel width or reading width, for every pane and the next run.
    fn share_markdown_panel(&mut self, panel: ui::Panel) {
        self.session_view.markdown = panel;
        for pane in self.tabs.list.iter_mut().filter_map(|tab| tab.pane.as_mut()) {
            pane.ui.set_panel(panel);
        }
        self.save_window();
    }

    pub fn session_move(&mut self, x: f32, y: f32) -> Option<bool> {
        let area = self.session_view.area;
        if !self.picture_overlay() && self.session_view.splitter.dragging() {
            return Some(self.session_view.splitter.drag(area, AXIS, x, y));
        }
        if !self.splitter.dragging()
            && let Some(reader) = self.shown_reader()
        {
            let changed = reader.moved(x, y);
            return (changed || reader.owns_pointer(x, y)).then_some(changed);
        }
        if let Some(pane) = self.shown_pane(area.w) {
            let changed = pane.ui.moved(x, y);
            return (changed || pane.ui.owns_pointer(x, y)).then_some(changed);
        }
        None
    }

    pub fn session_pointer_cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        if self.tabs.workers_shown() {
            return None;
        }
        if !self.terminal_shown() {
            let reader = self.details_reader.as_ref().filter(|r| self.selected.as_ref() == Some(&r.id))?;
            return reader.pointer_cursor(x, y);
        }
        let area = self.session_view.area;
        if !self.session_visible(area.w) {
            return None;
        }
        if !self.chat_active() && !self.picture_overlay() && self.session_view.splitter.hit(area, AXIS, x, y) {
            return Some(Cursor::ResizeEw);
        }
        self.tabs.shown()?.pane.as_ref()?.ui.pointer_cursor(x, y)
    }

    /// The address a link under the pointer in one of the user's own messages goes to, and where
    /// its tooltip points (`Ui::sent_link_at`).
    pub fn sent_link_tip(&self, x: f32, y: f32) -> Option<(String, mdshared_ui::gfx::Rect)> {
        if self.tabs.workers_shown() || !self.terminal_shown() || self.picture_overlay() {
            return None;
        }
        if !self.session_visible(self.session_view.area.w) {
            return None;
        }
        let ui = &self.tabs.shown()?.pane.as_ref()?.ui;
        let (link, anchor) = ui.sent_link_at(x, y)?;
        Some((link.to_owned(), anchor))
    }

    pub fn session_pointer_left(&mut self) {
        self.mouse = (-1.0, -1.0);
        if let Some(reader) = self.shown_reader() {
            reader.pointer_left();
        }
        let width = self.session_view.area.w;
        if let Some(pane) = self.shown_pane(width) {
            // Re-evaluate hover on re-entry rather than leaving a hot button behind.
            pane.ui.pointer_left();
        }
    }

    pub fn session_wheel(&mut self, width: f32, x: f32, y: f32, dy: f32, precise: bool) -> bool {
        (self.picture_overlay() || self.session_view.pane_area.contains(x, y))
            && self.shown_pane(width).is_some_and(|pane| {
                if pane.ui.detail_side().is_some() && !pane.ui.overlay_open() {
                    pane.chat.details.wheel(dy);
                } else {
                    pane.ui.wheel_input(x, y, dy, precise);
                }
                true
            })
    }
}

pub fn handover_transcript(config: &std::path::Path, cwd: &std::path::Path, id: &str) -> PathBuf {
    model::project(config, cwd).join(format!("{id}.jsonl"))
}

fn session_launch(launch: &Launch) -> bool {
    launch.place == claude_switch_core::Place::Terminal
        && launch.program == std::path::Path::new("claude")
        && (launch.args.is_empty() || launch.args.first().is_some_and(|arg| arg == "--resume"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_from_reads_from_the_end_and_agrees_with_a_read_from_the_start() {
        fn whole(text: &[u8], launch: i64) -> u64 {
            let (mut at, mut end) = (0, 0);
            for line in text.split_inclusive(|&b| b == b'\n') {
                end += line.len() as u64;
                if stamped_before(line, launch) {
                    at = end;
                }
            }
            at
        }
        let launch = 1_800_000_000;
        let old = "2026-12-01T10:00:00.000Z";
        let new = "2027-06-01T10:00:00.000Z";
        let root = crate::testing::Scratch::created("own-from");
        let file = root.join("s.jsonl");
        let line = |stamp: &str, pad: usize| format!("{{\"timestamp\":\"{stamp}\",\"x\":\"{}\"}}\n", "é".repeat(pad));
        let cases = [
            // Old records, then new ones, with lines of different lengths.
            [line(old, 3), line(old, 40), line(new, 7), line(new, 1)].concat(),
            // No record before the launch at all.
            [line(new, 5), line(new, 30)].concat(),
            // Old record last, and no final newline.
            [line(new, 2), line(old, 60)].concat().trim_end().to_owned(),
            // Lines that are not records.
            ["not json\n".into(), line(old, 9), "{}\n".into(), line(new, 4)].concat(),
            String::new(),
        ];
        for text in &cases {
            std::fs::write(&file, text).unwrap();
            let want = whole(text.as_bytes(), launch);
            for chunk in [1, 2, 3, 7, 16, 50, 64, 1000, 64 * 1024] {
                assert_eq!(own_from_chunked(&file, launch, chunk), want, "chunk {chunk} over {text:?}");
            }
            assert_eq!(own_from(&file, launch), want);
        }
        assert_eq!(whole(cases[0].as_bytes(), launch), (line(old, 3).len() + line(old, 40).len()) as u64);
        assert_eq!(own_from(&root.join("gone.jsonl"), launch), 0);
    }

    #[test]
    fn the_attach_point_measures_only_a_plain_file() {
        let root = crate::testing::Scratch::created("file-len");
        let file = root.join("session.jsonl");
        std::fs::write(&file, b"{}\n{}\n").unwrap();
        assert_eq!(file_len(&file), Some(6));
        assert_eq!(file_len(&root), None, "a folder has no transcript length");
        assert_eq!(file_len(&root.join("gone.jsonl")), None);
    }

    #[test]
    fn the_width_default_is_inclusive_and_explicit_choices_win() {
        assert!(!enabled(None, 1099.0));
        assert!(enabled(None, 1100.0));
        assert!(enabled(Some(true), 760.0));
        assert!(!enabled(Some(false), 1800.0));
    }

    #[test]
    fn only_interactive_claude_launches_have_a_session_view() {
        use claude_switch_core::Place;
        let mut launch = Launch {
            program: "claude".into(),
            args: vec![],
            cwd: None,
            env: Default::default(),
            env_remove: vec![],
            place: Place::Terminal,
            label: String::new(),
        };
        assert!(session_launch(&launch));
        launch.args = ["--resume", "session"].map(str::to_owned).into();
        assert!(session_launch(&launch));
        launch.args.push("--fork-session".into());
        assert!(session_launch(&launch));
        launch.args = ["auth", "login"].map(str::to_owned).into();
        assert!(!session_launch(&launch));
        launch.args.clear();
        launch.place = Place::Detached;
        assert!(!session_launch(&launch));
        launch.place = Place::Terminal;
        launch.program = "cmd.exe".into();
        assert!(!session_launch(&launch));
    }
}
