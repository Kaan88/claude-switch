//! Stream tabs: a Claude tab whose Chat speaks Claude Code's JSON mode over pipes instead of
//! typing into a terminal (docs/JSON-MODE.md). Opt-in: only with Settings › Chat › "Chat talks to
//! Claude Code" on "Directly (JSON)", in the Chat layout, or for one opening the user asked for
//! (Shift+double-click, "Open in JSON mode as…": [`JsonOnce`]). With the setting off and no such
//! opening nothing here runs and every tab is as before.
//!
//! The tab's `term` is empty; `Term::program` is the stream process, so every "the tab's program
//! runs" check holds. What Chat shows and may do comes from [`Session`]; the conversation stays
//! the transcript's, read as for any tab.
//!
//! A stream tab can exist before its process: a restored tab starts when it is first shown
//! (owner, Q8), and a folder Claude Code does not trust yet waits for Switch's own question
//! (owner, Q3), because `-p` skips Claude Code's.

use crate::dialogs::{Dialog, Pending};
use crate::resume_tabs::ResumeApproval;
use crate::state::AppState;
use crate::tabs::NewTab;
use crate::term::Term;
use claude_switch_core::config::ChatEngine;
use claude_switch_core::{Launch, Place, Refusal};
use claude_switch_stream::child::{Child, Link, Spawn};
use claude_switch_stream::log::Log;
use claude_switch_stream::session::Session;
use claude_switch_stream::{caps, wire};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a clean end may take before what is left is ended (docs/JSON-MODE.md, "Ending").
pub const LEAVE_WAIT: Duration = Duration::from_secs(8);
/// How often a tab whose turn is over looks again while its terminal switch waits.
pub const SWITCH_WAIT_STEP: Duration = Duration::from_secs(5);
/// A waiting switch of the shown tab holds while a key came this recently.
pub const SWITCH_TYPING: Duration = Duration::from_secs(3);
/// How long a layout notice shows.
pub const LAYOUT_NOTICE: Duration = Duration::from_secs(4);
/// A hidden tab's layout notice: kept until the tab is shown, then [`LAYOUT_NOTICE`].
pub const HIDDEN_NOTICE: Duration = Duration::from_secs(24 * 3600);
/// After the process is gone, how long the window waits for the reader to hand over the last
/// lines it wrote before taking the end (a program it started can hold stdout open for ever).
pub const EXIT_DRAIN: Duration = Duration::from_secs(2);
/// How long Switch, its window closed, waits at quit for its JSON tabs' processes to be gone:
/// the clean end's wait, then the hang rule (docs/JSON-MODE.md, "Ending").
pub const QUIT_WAIT: Duration = Duration::from_secs(12);
/// After a reset, how long the new transcript may exist without naming the old session in its
/// `derived-from` record before the tab stops sending.
pub const DERIVED_WAIT: Duration = Duration::from_secs(10);
/// How much of a transcript's head is read for its `derived-from` record.
const DERIVED_HEAD: u64 = 256 * 1024;

pub(crate) const TRUST_TITLE: &str = "Start Claude Code in this folder?";
pub(crate) const MARKS_READ_ONLY: &str = "the marks file cannot be written";
pub(crate) const NOT_STARTED: &str =
    "Claude Code has not started in this folder. Press Send to be asked again; the message stays here.";

/// Which engine a saved tab ran in (`engine` in `terminal-tabs.json`, docs/JSON-MODE.md
/// "Settings"). A row without it follows the setting and its layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedEngine {
    Json,
    Terminal,
}

impl SavedEngine {
    pub fn key(self) -> &'static str {
        match self {
            SavedEngine::Json => "json",
            SavedEngine::Terminal => "terminal",
        }
    }

    pub fn read(v: &serde_json::Value) -> Option<SavedEngine> {
        match v.as_str()? {
            "json" => Some(SavedEngine::Json),
            "terminal" => Some(SavedEngine::Terminal),
            _ => None,
        }
    }

    /// What a saved row says about the tab's engine: JSON for a stream tab, nothing for any other,
    /// so that the saved tabs of a window with JSON mode off are written as before. A row without
    /// it follows the setting and its saved layout (a terminal-layout row stays a terminal). A tab
    /// opened in JSON mode for one opening only ([`StreamTab::once`]) is saved without it: it
    /// reopens in whatever the setting says (owner, 2026-12-03).
    pub fn of(tab: &crate::tabs::Tab) -> Option<SavedEngine> {
        tab.stream.as_ref().filter(|st| !st.once).map(|_| SavedEngine::Json)
    }
}

/// A restored tab about to be opened: what its saved row says about its engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Restoring {
    /// The saved layout (`chat`); `None` for a row from before the field.
    pub chat: Option<bool>,
    pub engine: Option<SavedEngine>,
}

/// A session opened in JSON mode for this opening only, whatever Settings › Chat says
/// (Shift+double-click, "Open in JSON mode as…"; owner, 2026-12-03): how far it got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonOnce {
    /// Asked for; the next tab opened is to be a JSON tab.
    Asked,
    /// It opened as a JSON tab.
    Opened,
    /// It opened through the terminal, for this reason.
    Terminal(&'static str),
}

/// The window's stream-tab state that is not a tab's.
#[derive(Default)]
pub struct Streams {
    pub(crate) mcp: crate::view::chat::mcp_warning::Knowledge,
    /// Set by the tab restore around its launch: the next stream tab opens asleep, to start when
    /// first shown, and follows the saved row's engine.
    pub restoring: Option<Restoring>,
    /// Set around the launch of a one-off JSON opening: the next tab opened is a JSON tab in the
    /// Chat layout, whatever the setting and the default layout say.
    pub json_once: Option<JsonOnce>,
    /// Tests start stream tabs over this instead of a process.
    #[cfg(test)]
    pub fake: Option<Arc<claude_switch_stream::fake::Fake>>,
    /// What the last start over `fake` would have run.
    #[cfg(test)]
    pub spawned: Option<Spawn>,
}

/// Claude Code without a terminal does not wait for claude.ai connectors (artifacts among them)
/// before its first request, and a JSON tab's turns then had none of their tools (owner,
/// 2026-12-04; seen 2.1.336: `MCP_CONNECTION_NONBLOCKING` unset means "do not wait"). Told to wait
/// (at most `MCP_CONNECT_TIMEOUT_MS`, 5 s by default) unless the launch or the user's environment
/// already says otherwise.
pub(crate) const CONNECTORS_WAIT: (&str, &str) = ("MCP_CONNECTION_NONBLOCKING", "0");

pub(crate) fn json_env(
    env: impl IntoIterator<Item = (String, String)>,
    inherited: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut env: Vec<_> = env.into_iter().collect();
    let (name, value) = CONNECTORS_WAIT;
    if !inherited(name) && !env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
        env.push((name.into(), value.into()));
    }
    env
}

/// What a waiting tab's process starts with: its launch, and next-prompt suggestions as
/// Settings › Chat says at the start (owner, Q7), not as it said when the tab was made (a
/// restored tab can wait for hours before it is shown).
pub(crate) fn spawn_now(spawn: &Spawn, suggestions: bool) -> Spawn {
    use claude_switch_core::launch::{PROMPT_SUGGESTIONS_FLAG, PROMPT_SUGGESTIONS_VAR};
    let mut spawn = spawn.clone();
    if suggestions && !spawn.args.iter().any(|a| a == PROMPT_SUGGESTIONS_FLAG) {
        spawn.args.push(PROMPT_SUGGESTIONS_FLAG.to_owned());
        spawn.env.push((PROMPT_SUGGESTIONS_VAR.0.to_owned(), PROMPT_SUGGESTIONS_VAR.1.to_owned()));
    }
    spawn
}

pub(crate) fn resolve_spawn(mut spawn: Spawn, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Spawn> {
    use crate::cc_update::own;
    if let Some(program) = own::program_for_with_wake(&spawn.program, Some(Box::new(wake)), None) {
        spawn.program = program?;
        let (name, value) = own::NO_SELF_UPDATE;
        spawn.env.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        spawn.env.push((name.into(), value.into()));
    } else {
        spawn.program = crate::run::native_program(&spawn.program)?;
    }
    Ok(spawn)
}

/// What starts a stream tab that has not started yet.
pub struct Waiting {
    pub spawn: Spawn,
    /// The folder Claude Code runs in, for the trust question.
    pub folder: PathBuf,
    /// The question was asked (or the start failed) and nothing starts it by itself: Send asks
    /// again.
    pub asked: bool,
    /// The session this tab must reserve at spawn time when resuming.
    resume: Option<String>,
    /// The original launch to use if this new conversation is moved before starting.
    terminal_launch: Option<Launch>,
    account: Option<String>,
    /// Verification or running-record settling is in progress on a worker.
    pause: Option<StreamPause>,
    profile_pending: bool,
    settled: bool,
    /// Retry state for a wake whose spawn may still be refused.
    pub(crate) wake: Option<crate::tab_memory::Asleep>,
    /// The replacement pane is installed only once the new process is running.
    relaunch: Option<StreamRelaunch>,
    /// Resolved folder and directory identity shown in the open trust confirmation dialog.
    trust_asked: Option<(PathBuf, Option<claude_switch_core::FileId>)>,
    /// Resolved folder and directory identity confirmed by the user for this waiting launch.
    trusted_dir: Option<(PathBuf, claude_switch_core::FileId)>,
}

enum StreamPause {
    Version(crate::cc_update::own::VerificationPending),
    Records(mdshared_app::job::Job<()>),
}

struct StreamRelaunch {
    pane: crate::view::Pane,
    managed: bool,
    hooks: bool,
    offset: u64,
}

/// After a reset: the new session's transcript must name the old one in `derived-from`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derived {
    pub old: String,
    pub new: String,
    pub since: Instant,
    /// When the new transcript was first seen with lines: the wait for its record counts from
    /// then, not from the reset (review, 2026-12-03: a first message sent more than 10 s after
    /// `/clear` found the file just made and stopped the tab at once).
    pub lines_since: Option<Instant>,
}

impl Derived {
    /// What the new transcript says of the old session: `Some(true)` when its `derived-from`
    /// names it, `Some(false)` when it names another, or the file has had lines for
    /// [`DERIVED_WAIT`] without the record; `None` while it cannot tell yet.
    pub fn verdict(&mut self, record: Option<Vec<String>>, has_lines: bool, now: Instant) -> Option<bool> {
        match record {
            Some(ids) => Some(ids.iter().any(|id| id.eq_ignore_ascii_case(&self.old))),
            None if has_lines => {
                let since = *self.lines_since.get_or_insert(now);
                (now.duration_since(since) >= DERIVED_WAIT).then_some(false)
            }
            None => None,
        }
    }
}

pub struct StreamTab {
    /// A live launch seen before the process has named its version.
    pub(crate) mcp_support_pending: bool,
    pub(crate) switch_when_idle: bool,
    pub link: Arc<dyn Link + Sync>,
    pub session: Session,
    pub log: Log,
    closed_requests: Option<PathBuf>,
    /// A launch's first message (a handover's), written once the process answered `initialize`.
    pub first: Option<String>,
    /// The process's end was seen and handled.
    pub ended: bool,
    /// The thread that ends the process (a closed tab's, or every tab's at quit) was started.
    end_started: bool,
    /// The hang rule's kill was asked for: once per tab (review, 2026-12-03: a kill that does not
    /// wait left the process running a moment, and each drain asked again, each time with a
    /// thread that lists and ends windowless programs).
    kill_sent: bool,
    /// When the process was first seen gone while its stdout had not reached its end.
    pub exit_seen: Option<Instant>,
    /// stdin was closed at this moment: past [`LEAVE_WAIT`] the rest is ended.
    pub leaving: Option<Instant>,
    /// When the session's timers are next looked at without news from the process.
    pub next_check: Option<Instant>,
    /// Not started yet, and what starts it.
    pub waiting: Option<Box<Waiting>>,
    /// A reset's new session, not yet confirmed by its transcript.
    pub derived: Option<Derived>,
    /// The session whose owner record this tab wrote (once per session).
    pub owner_recorded: Option<String>,
    /// The command list last given to Chat's picker (`init.slash_commands`).
    pub offered: Vec<String>,
    /// `/plan <text>` asked for plan mode: the request's id, the line as typed (back into the box
    /// on a refusal) and the text, sent once Claude Code accepted the mode.
    pub plan_then: Option<(String, String, String)>,
    /// Claude Code's next-prompt suggestions are shown (Settings › Chat; the process was started
    /// with them on, and the setting is still on).
    pub suggestions: bool,
    /// Opened in JSON mode for this opening only ([`JsonOnce`]): the saved tab does not say
    /// `json`, so a restart, a wake or a relaunch follows the setting. A wake builds a new
    /// `StreamTab`, which is not one.
    pub once: bool,
}

impl StreamTab {
    /// Session id this deferred stream tab will resume when activated, if any.
    pub(crate) fn waiting_resume_id(&self) -> Option<&str> {
        self.waiting.as_ref().and_then(|w| w.resume.as_deref())
    }
}

/// The link of a tab whose process has not started: nothing runs, nothing arrives.
struct NotStarted;

impl Link for NotStarted {
    fn send(&self, _: wire::Outgoing) {}
    fn drain(&self) -> Vec<wire::Incoming> {
        Vec::new()
    }
    fn has_news(&self) -> bool {
        false
    }
    fn pid(&self) -> Option<u32> {
        None
    }
    fn running(&self) -> bool {
        false
    }
    fn exit_code(&self) -> Option<i32> {
        None
    }
    fn leave(&self) {}
    fn kill(&self) {}
    fn stderr(&self) -> String {
        String::new()
    }
}

impl StreamTab {
    /// A tab whose process runs over `link` already (tests, and the demo's `--demo-stream`).
    pub fn new(link: Arc<dyn Link + Sync>, id: Option<String>, first: Option<String>) -> StreamTab {
        StreamTab {
            mcp_support_pending: false,
            switch_when_idle: false,
            link,
            session: Session::new(id),
            log: Log::default(),
            closed_requests: None,
            first,
            ended: false,
            end_started: false,
            kill_sent: false,
            exit_seen: None,
            leaving: None,
            next_check: None,
            waiting: None,
            derived: None,
            owner_recorded: None,
            offered: Vec::new(),
            plan_then: None,
            suggestions: false,
            once: false,
        }
    }

    /// A tab whose process starts later ([`AppState::start_stream_tab`]).
    pub fn waiting(
        spawn: Spawn,
        folder: PathBuf,
        id: Option<String>,
        first: Option<String>,
        account: Option<&str>,
    ) -> StreamTab {
        StreamTab {
            mcp_support_pending: false,
            switch_when_idle: false,
            link: Arc::new(NotStarted),
            session: Session::waiting(id),
            log: Log::default(),
            closed_requests: None,
            first,
            ended: false,
            end_started: false,
            kill_sent: false,
            exit_seen: None,
            leaving: None,
            next_check: None,
            waiting: Some(Box::new(Waiting {
                spawn,
                folder,
                asked: false,
                resume: None,
                terminal_launch: None,
                account: account.map(str::to_owned),
                pause: None,
                profile_pending: false,
                settled: false,
                wake: None,
                relaunch: None,
                trust_asked: None,
                trusted_dir: None,
            })),
            derived: None,
            owner_recorded: None,
            offered: Vec::new(),
            plan_then: None,
            suggestions: false,
            once: false,
        }
    }

    /// The process runs over `link` from now on: `initialize` goes out.
    pub fn begin(&mut self, link: Arc<dyn Link + Sync>, now: Instant) {
        self.link = link;
        self.waiting = None;
        self.session.start(now);
        self.flush();
    }

    /// Writes what the session has for the process, and notes each line in the protocol log.
    /// Nothing is written before the process started: it stays in the session's outbox.
    pub fn flush(&mut self) {
        if self.waiting.is_some() {
            return;
        }
        for out in self.session.take_outbox() {
            let bytes = wire::encode(&out).len();
            self.log.outgoing(&out, bytes);
            self.link.send(out);
        }
    }

    /// Closes stdin after a Stop; what is still running past [`LEAVE_WAIT`] is ended by
    /// [`StreamTab::poll_leave`].
    pub fn leave(&mut self, now: Instant) {
        if self.leaving.is_none() {
            if self.session.stop(now).is_some() {
                self.flush();
            }
            // A request left unanswered keeps Claude Code from leaving (Stage 0): deny them.
            let declined = self.session.decline_on_close();
            self.flush();
            // After an identity loss the session the request came from is not known: no marker
            // under the tab's own id, which would never be shown.
            if declined
                && !self.session.identity_lost()
                && let Some(path) = closed_request(self.closed_requests.as_deref(), self.session.session())
            {
                let saved = std::fs::create_dir_all(path.parent().expect("marker directory"))
                    .and_then(|_| std::fs::File::create_new(path));
                if let Err(e) = saved
                    && e.kind() != io::ErrorKind::AlreadyExists
                {
                    eprintln!("Could not save the closed request notice: {e}");
                }
            }
            self.session.leave();
            self.link.leave();
            self.leaving = Some(now);
        }
    }

    /// Ends what is left once the clean end took too long: Claude Code, then what it started
    /// that has no window.
    pub fn poll_leave(&mut self, now: Instant) {
        if !self.kill_sent && self.leaving.is_some_and(|at| now.duration_since(at) >= LEAVE_WAIT) && self.link.running()
        {
            self.kill_sent = true;
            self.link.kill();
        }
    }

    /// The process is gone and every line it wrote was read: its end can be taken. A gone
    /// process whose stdout has not reached its end yet gets [`EXIT_DRAIN`] for its last lines
    /// (review, 2026-12-03: the process's own wake came first, and a message it had already
    /// taken went back into the box). `closed` is read before the drain that precedes this call.
    pub fn gone(&mut self, closed: bool, now: Instant) -> bool {
        if self.link.running() {
            return false;
        }
        let since = *self.exit_seen.get_or_insert(now);
        closed || now.duration_since(since) >= EXIT_DRAIN
    }
}

impl StreamTab {
    /// Ends the process as a closed tab's: Stop, deny what is asked, close stdin, and end what is
    /// left after [`LEAVE_WAIT`] (a background shell or an unanswered request keeps Claude Code
    /// from leaving; Stage 0), on a thread that quitting Switch waits for
    /// (`claude_switch_stream::child::ending`), so that quitting never leaves Claude Code and its
    /// shells running unseen (review, 2026-12-03). Once.
    pub fn end(&mut self) {
        if self.ended || self.waiting.is_some() || self.end_started {
            return;
        }
        self.end_started = true;
        self.leave(Instant::now());
        let link = self.link.clone();
        claude_switch_stream::child::ending::spawn("claude stream end", move || {
            let end = Instant::now() + LEAVE_WAIT;
            while Instant::now() < end && link.running() {
                std::thread::sleep(Duration::from_millis(100));
            }
            if link.running() {
                link.kill_and_wait();
            }
        });
    }
}

impl Drop for StreamTab {
    /// The tab was closed (closing asks first while a turn runs, as for any running tab), or the
    /// window is going: [`StreamTab::end`].
    fn drop(&mut self) {
        self.end();
    }
}

/// A launch made for a Claude Code session in a tab (new or `--resume`), as `view::session_launch`.
/// Also a launch that names its new session itself (`--session-id`: a handover's new session) and a
/// fork (`--resume <original> --fork-session --session-id <copy>`).
fn session_launch(l: &Launch) -> bool {
    l.place == Place::Terminal
        && l.program == Path::new("claude")
        && !claude_switch_core::launch::is_login(l)
        && (l.args.is_empty() || l.args.first().is_some_and(|a| a == "--resume" || a == "--session-id"))
}

/// The value after `flag` in a launch's arguments.
fn flag_value(l: &Launch, flag: &str) -> Option<String> {
    l.args.iter().position(|a| a == flag).and_then(|i| l.args.get(i + 1)).cloned()
}

/// The sessions a transcript's `derived-from` record names, from the head of the file; `None`
/// while the file or the record is not there.
pub(crate) fn derived_from(path: &Path) -> Option<Vec<String>> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(DERIVED_HEAD).read_to_end(&mut head).ok()?;
    let text = String::from_utf8_lossy(&head);
    // Only whole lines: the last one may still be being written.
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    whole.lines().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        (v["type"] == "derived-from").then_some(())?;
        let ids = v["sessions"]
            .as_array()?
            .iter()
            .filter_map(|s| s.get("id").or_else(|| s.get("sessionId")).and_then(|id| id.as_str()))
            .map(str::to_owned)
            .collect();
        Some(ids)
    })
}

/// Whether a transcript holds any whole line yet.
fn has_lines(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

fn closed_request(dir: Option<&Path>, session: Option<&str>) -> Option<PathBuf> {
    let id = session?;
    claude_switch_core::launch::validate_session_id(id).ok()?;
    Some(dir?.join(id))
}

/// A closed-request marker older than this is dropped at the first start of a run: its session
/// was not opened again in that time.
const CLOSED_REQUEST_KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

/// Drops the markers in `dir` last written before `now - CLOSED_REQUEST_KEEP`.
fn prune_closed_requests(dir: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > CLOSED_REQUEST_KEEP));
        if old && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

impl AppState {
    fn closed_requests(&self) -> Option<PathBuf> {
        let crate::source::Source::Real(roots) = &self.source else { return None };
        let dir = roots.config_file().with_file_name("closed-requests");
        static PRUNED: std::sync::Once = std::sync::Once::new();
        PRUNED.call_once(|| prune_closed_requests(&dir, std::time::SystemTime::now()));
        Some(dir)
    }

    /// A deleted session's closed-request marker goes with it.
    pub(crate) fn forget_closed_request(&self, session: &str) {
        if let Some(path) = closed_request(self.closed_requests().as_deref(), Some(session)) {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(crate) fn show_closed_request(&mut self, id: u64) {
        let dir = self.closed_requests();
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if let Some(pane) = tab.pane.as_mut()
            && let Some(path) = closed_request(dir.as_deref(), tab.resume_id.as_deref())
            && std::fs::remove_file(path).is_ok()
        {
            let notice = "The pending request was declined because the tab was closed.";
            pane.chat.stream_notice(notice);
            if !pane.chat.enabled {
                self.toast(notice.into(), Instant::now());
            }
        }
    }
    /// Whether `l` opens as a stream tab: the setting chose JSON, it is a Claude Code session in a
    /// tab that opens in the Chat layout, a restored row did not run in the terminal, and the marks
    /// file can be written (the mark keeps a JSON-born session in the list).
    pub(crate) fn stream_wanted(&self, l: &Launch, account: Option<&str>, restoring: Option<Restoring>) -> bool {
        self.stream_refused(l, account, restoring, false).is_none()
    }

    /// Why `l` does not open as a stream tab; `None` when it does. `once`: a one-off JSON opening
    /// ([`JsonOnce`]), which needs neither the setting on JSON nor the Chat layout as default.
    fn stream_refused(
        &self,
        l: &Launch,
        account: Option<&str>,
        restoring: Option<Restoring>,
        once: bool,
    ) -> Option<&'static str> {
        let crate::source::Source::Real(_) = &self.source else { return Some("the demo runs no Claude Code") };
        if !once && self.config.chat.engine() != ChatEngine::Json {
            return Some("Settings › Chat talks to Claude Code through the terminal");
        }
        if !session_launch(l) {
            return Some("this launch is not a Claude Code session");
        }
        if self.marks_read_only {
            return Some(MARKS_READ_ONLY);
        }
        let restoring = restoring.unwrap_or_default();
        if !once
            && (restoring.engine == Some(SavedEngine::Terminal)
                || !restoring.chat.unwrap_or(self.win_file.chat_default))
        {
            return Some("the tab opens in the Terminal layout");
        }
        if account.is_none() || l.cwd.is_none() {
            return Some("the session has no account or folder");
        }
        None
    }

    /// Claude Code does not trust `folder` for `account`, and the user has not answered Switch's
    /// question for it.
    fn stream_needs_trust(&self, account: &str, folder: &Path) -> bool {
        if self.config.chat.trusts(folder) {
            return false;
        }
        let Ok(account) = claude_switch_core::account(&self.config, account) else { return true };
        !self.profile_trusts(account, folder).unwrap_or(false)
    }

    /// Opens `l` as a stream tab when [`AppState::stream_wanted`]; `None` otherwise (the caller
    /// opens a terminal tab as before).
    pub(crate) fn try_open_stream_tab(
        &mut self,
        l: &Launch,
        session: Option<&str>,
        account: Option<&str>,
        approval: Option<&ResumeApproval>,
    ) -> Option<io::Result<u64>> {
        let restoring = self.streams.restoring.take();
        let once = restoring.is_none() && self.streams.json_once == Some(JsonOnce::Asked);
        if let Some(why) = self.stream_refused(l, account, restoring, once) {
            if once {
                self.streams.json_once = Some(JsonOnce::Terminal(why));
            }
            return None;
        }
        if once {
            self.streams.json_once = Some(JsonOnce::Opened);
        }
        let opened = self.open_stream_tab(l, session, account, approval, restoring.is_some(), once);
        self.sync_duplicates_dialog();
        Some(opened)
    }

    fn open_stream_tab(
        &mut self,
        l: &Launch,
        session: Option<&str>,
        account: Option<&str>,
        approval: Option<&ResumeApproval>,
        restored: bool,
        once: bool,
    ) -> io::Result<u64> {
        let mut built = self.build_stream(l, session, account)?;
        if once {
            // A one-off JSON tab is a Chat tab whatever layout new tabs open in: the layout decides
            // the engine.
            built.pane.restore_chat_layout(true);
            built.stream.once = true;
        }
        let color = account.map_or(self.pal().muted, |a| self.account_color(a));
        let new = NewTab {
            label: built.label.clone(),
            color,
            session: Some(built.id.clone()),
            account: account.map(str::to_owned),
        };
        let approved =
            approval.cloned().or_else(|| account.map(|account| self.resume_approval(&built.id, account, None)));
        let approved = approved.map(|mut approval| {
            if approval.session.is_empty() {
                approval.session.clone_from(&built.id);
            }
            approval
        });
        let tab_id = self.tabs.open(new, Term::empty(self.grid));
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.resume_approval = approved;
            tab.expected_owner = tab.resume_approval.as_ref().and_then(|a| a.owner.clone());
            tab.cwd = built.cwd.clone();
            tab.folder = built.cwd.clone();
            tab.pane = Some(built.pane);
            tab.stream = Some(built.stream);
            let (managed, hooks, offset, resumed) = built.auto;
            tab.auto.managed = managed;
            tab.auto.hooks = hooks;
            if resumed {
                tab.auto.attach(&built.id, || offset, None, false);
            }
        }
        // A restored tab starts when first shown (owner, Q8); one the user opened starts now.
        if !restored {
            self.start_stream_tab(tab_id, Instant::now());
        }
        self.see_shown();
        Ok(tab_id)
    }

    /// A JSON-mode tab's wake, or a move from the terminal: `l` resumes `session` in tab `id` as a
    /// stream tab when the tab's layout is Chat and the setting is on; `None` otherwise (the
    /// caller relaunches a terminal).
    pub(crate) fn try_relaunch_stream_tab(
        &mut self,
        id: u64,
        l: &Launch,
        session: &str,
        account: &str,
    ) -> Option<io::Result<()>> {
        let chat = self.tabs.get(id).and_then(|t| t.pane.as_ref()).map(|p| p.chat.enabled);
        if !self.stream_wanted(l, Some(account), Some(Restoring { chat, engine: None })) {
            return None;
        }
        Some(self.relaunch_stream_tab(id, l, session, account))
    }

    fn relaunch_stream_tab(&mut self, id: u64, l: &Launch, session: &str, account: &str) -> io::Result<()> {
        let mut built = self.build_stream(l, Some(session), Some(account))?;
        let Some(tab) = self.tabs.get_mut(id) else { return Ok(()) };
        let (managed, hooks, offset, _) = built.auto;
        if let Some(waiting) = built.stream.waiting.as_mut() {
            waiting.wake = tab.memory.take_asleep();
            waiting.relaunch = Some(StreamRelaunch { pane: built.pane, managed, hooks, offset });
        }
        tab.stream = Some(built.stream);
        self.start_stream_tab(id, Instant::now());
        Ok(())
    }

    /// What a stream tab for `l` needs: its session's id (Switch's own for a new one), the pane
    /// on its transcript, the not-yet-started stream, the label and folder; the list mark set.
    fn build_stream(&mut self, l: &Launch, session: Option<&str>, account: Option<&str>) -> io::Result<Built> {
        // The session the process will run: one the launch names (a fork's copy, a handover's new
        // session), the one it resumes, or one Switch chooses now, so the tab knows its transcript
        // at once.
        let given = flag_value(l, "--session-id");
        let resumed = flag_value(l, "--resume").filter(|_| given.is_none());
        let id = match given.clone().or(resumed.clone()).or(session.map(str::to_owned)) {
            Some(id) => id,
            None => crate::compact_open::session_id().map_err(io::Error::other)?,
        };
        let (mut stream, first) = claude_switch_core::launch::stream(l.clone(), &caps::flags_for(None), &id)
            .map_err(|e| io::Error::other(e.to_string()))?;
        // Automatic handover watches a JSON tab as a terminal one: Claude Code's own compaction
        // off, and the rollover hooks in the agent mode (Stage 0: hooks from `--settings` run).
        let managed = self.auto_handover_env(&mut stream);
        let hooks = managed && self.rollover_hooks_env(&mut stream);
        // Next-prompt suggestions are decided when the process starts (`spawn_now`), from the
        // setting then.
        if hooks {
            self.forget_rollover_hints(&id);
        }
        let named = Launch { args: vec!["--session-id".into(), id.clone()], ..l.clone() };
        let mut pane = if resumed.is_some() {
            self.pane_for_launch(l, Some(&id), account)
        } else {
            self.pane_for_launch(&named, Some(&id), account)
        }
        .ok_or_else(|| io::Error::other("the session's transcript was not found"))?;
        let offset = if resumed.is_some() { pane.launch_transcript_offset() } else { 0 };
        pane.launched_at(&id, offset);
        pane.chat.set_starting_effort(crate::view::chat::effort::starting(&stream, &self.source.home()));
        pane.chat.set_starting_model(crate::view::chat::effort::starting_model(&stream, &self.source.home()));
        let resolved_cwd = stream
            .cwd
            .as_deref()
            .and_then(claude_switch_core::config::resolve_trust_dir)
            .or_else(|| stream.cwd.clone());
        let spawn = Spawn {
            program: stream.program.clone(),
            exec_program: None,
            args: stream.args.clone(),
            cwd: resolved_cwd.clone(),
            env: stream.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            env_remove: claude_switch_core::launch::child_removals(&stream).collect(),
        };
        // The mark that keeps a JSON-born session in the list (its transcript says `sdk-cli`).
        let file = match &resumed {
            Some(s) => self.by_id.get(s).and_then(|&i| self.sessions.get(i)).map(|s| s.file.clone()),
            None => account.and_then(|a| crate::compact_open::transcript_path(&self.config, &named, a, &id)),
        };
        self.mark_opened_in_tab(&id, file.as_deref());
        let folder = resolved_cwd.clone().unwrap_or_default();
        let mut tab = StreamTab::waiting(spawn, folder, Some(id.clone()), first, account);
        let auto = (managed, hooks, offset, resumed.is_some());
        if let Some(waiting) = tab.waiting.as_mut() {
            waiting.terminal_launch = resumed.is_none().then(|| l.clone());
            waiting.resume = resumed;
        }
        Ok(Built { stream: tab, id, pane, label: stream.label.clone(), cwd: resolved_cwd, auto })
    }

    /// Read any news that arrived between drawing a button and pressing it.
    fn read_before_switch(&mut self, id: u64, now: Instant) {
        let shown = self.tabs.active == Some(id);
        if let Some(tab) = self.tabs.get_mut(id)
            && tab.memory.asleep().is_none()
            && tab.stream.as_ref().is_some_and(|st| st.link.has_news())
        {
            let result = crate::view::chat::stream::drain(
                tab,
                now,
                shown,
                shown && self.window_focused,
                &self.cc_update,
                !self.config.updates.claude_code,
            );
            if result.record_rename(&mut self.marks) {
                self.save_handover_rename();
            }
            self.streams.mcp.clear_supported(&mut self.tabs.list);
        }
    }

    fn terminal_hold(&self, id: u64, now: Instant) -> Option<&'static str> {
        let why = self.sleep_hold(id, now)?;
        let tab = self.tabs.get(id)?;
        // A turn can mask a second hold. Say why Stop alone would not free the tab.
        if stop_turn(tab, why).is_some()
            && let Some(pane) = &tab.pane
        {
            return crate::view::chat::goal::backgrounded_hold(pane)
                .or_else(|| tab.auto.goal_background(pane.verified_transcript(), pane.chat.awaiting_transcript))
                .or(Some(why));
        }
        Some(why)
    }

    pub(crate) fn layout_may_move(&mut self, id: u64, now: Instant) -> bool {
        self.read_before_switch(id, now);
        let Some(tab) = self.tabs.get(id) else { return true };
        if tab.memory.asleep().is_some() || tab.stream.as_ref().is_none_or(|st| st.waiting.is_some()) {
            return true;
        }
        let Some(why) = self.terminal_hold(id, now) else { return true };
        self.offer_terminal_switch(id, why, now);
        false
    }

    fn offer_terminal_switch(&mut self, id: u64, why: &'static str, now: Instant) {
        if may_wait(why) {
            let turn = self.tabs.get(id).and_then(|t| stop_turn(t, why));
            self.dialog = Some(Dialog::Confirm {
                title: "Switch to the terminal?".into(),
                text: format!("Cannot switch yet: {why}."),
                ok: if turn.is_some() || why == "a turn runs" {
                    "Switch when the turn ends"
                } else {
                    "Switch when ready"
                }
                .into(),
                then: Pending::SwitchTerminal { tab: id, turn },
            });
        } else {
            self.layout_notice(id, why, true, now);
        }
    }

    fn layout_notice(&mut self, id: u64, why: &'static str, terminal: bool, now: Instant) {
        // A hidden tab (a waiting switch given up) keeps it until shown: its four seconds start
        // then (`progress_chat_tabs`).
        let shown = self.tabs.active == Some(id);
        if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.pane.as_mut()) {
            let until = if shown { now + LAYOUT_NOTICE } else { now + HIDDEN_NOTICE };
            pane.chat.layout_notice = Some((not_moved(why, terminal), until));
        }
    }

    pub(crate) fn confirm_terminal_switch(&mut self, id: u64, stop: Option<Instant>, now: Instant) {
        self.read_before_switch(id, now);
        if let Some(asked) = stop
            && let Some(why) = self.terminal_hold(id, now)
            && self.tabs.get(id).and_then(|t| stop_turn(t, why)) != Some(asked)
        {
            // A different turn or new background work needs a fresh choice.
            self.offer_terminal_switch(id, why, now);
            return;
        }
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(st) = tab.stream.as_mut() else { return };
        st.switch_when_idle = true;
        if stop.is_some() && st.session.turn().map(|turn| turn.began) == stop {
            Self::chat_stop(tab, now);
        }
        self.try_terminal_switch(id, now);
    }

    fn try_terminal_switch(&mut self, id: u64, now: Instant) -> bool {
        match self.sleep_hold(id, now) {
            None => self.apply_chat_layout(id, false, now),
            Some(why) if !may_wait(why) => {
                if let Some(st) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()) {
                    st.switch_when_idle = false;
                }
                self.layout_notice(id, why, true, now);
                true
            }
            _ => false,
        }
    }

    /// Tab `id` is switching to `chat`: its session follows into the engine the layout
    /// asks for (docs/JSON-MODE.md, "Terminal view and Chat together"). A move is a sleep and a
    /// wake: the old process ends cleanly (stdin closed, or `/exit` typed at the idle input), and
    /// once it is gone the tab wakes in the other engine, never two processes at once. A terminal
    /// tab that is not at rest stays on the terminal, with Chat over it as before, and says why.
    pub(crate) fn move_for_layout(&mut self, id: u64, chat: bool, now: Instant) -> bool {
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        if tab.memory.asleep().is_some() || tab.pane.is_none() {
            return true;
        }
        if !chat {
            let Some(st) = tab.stream.as_mut() else { return true };
            if let Some(waiting) = &mut st.waiting {
                // Never started: the tab wakes as a terminal at once.
                let launch = waiting.terminal_launch.take();
                st.ended = true;
                tab.stream = None;
                if let (Some(session), Some(account)) = (tab.resume_id.clone(), tab.account.clone()) {
                    tab.memory.put_asleep_for_move(session, account, launch);
                }
            } else if !self.sleep_tab_as(id, now, true) {
                return false;
            }
            self.memory_look = Some(now);
            return true;
        }
        let terminal_session = tab.stream.is_none()
            && tab.term.pty.is_some()
            && tab.term.running()
            && !tab.signing_in
            && tab.opencode.is_none()
            && tab.resume_id.is_some();
        if !terminal_session
            || self.source.is_demo()
            || self.config.chat.engine() != ChatEngine::Json
            || self.marks_read_only
        {
            return true;
        }
        let why = match self.sleep_hold(id, now) {
            Some(why) => Some(why),
            None if !self.sleep_tab_as(id, now, true) => Some("the Claude Code input is not empty"),
            None => None,
        };
        match why {
            Some(why) => {
                self.layout_notice(id, why, false, now);
            }
            None => self.memory_look = Some(now),
        }
        true
    }

    fn mark_opened_in_tab(&mut self, id: &str, file: Option<&Path>) {
        if self.marks_read_only {
            return;
        }
        let file = file.unwrap_or(Path::new(""));
        if !self.marks.opened_in_tab(id) && self.marks.set_opened_in_tab(id, file) {
            self.save_marks();
        }
    }

    /// Starts a stream tab that has not started: after Switch's own trust question when Claude
    /// Code does not trust the folder. Whether it started.
    pub(crate) fn start_stream_tab(&mut self, id: u64, now: Instant) -> bool {
        let Some(account) =
            self.tabs.get(id).and_then(|tab| tab.stream.as_ref()?.waiting.as_ref().and(tab.account.clone()))
        else {
            return false;
        };
        if !self.profiles_ready(Some(&account)) {
            if let Some(waiting) = self.tabs.get_mut(id).and_then(|tab| tab.stream.as_mut()?.waiting.as_mut()) {
                waiting.profile_pending = true;
                waiting.asked = false;
            }
            return false;
        }
        let Some(tab) = self.tabs.get(id) else { return false };
        let Some(st) = tab.stream.as_ref() else { return false };
        let Some(waiting) = st.waiting.as_ref() else { return false };
        if waiting.pause.is_some() {
            return false;
        }
        let folder = waiting.folder.clone();
        let Some(real_folder) = claude_switch_core::config::resolve_trust_dir(&folder) else {
            self.set_waiting_asked(id, Some(START_FAILED));
            self.warn(
                "Claude Code could not be started",
                format!("The working folder {} does not exist or could not be resolved.", folder.display()),
            );
            return false;
        };
        let dir_id = claude_switch_core::dir_id(&real_folder);
        let identity_changed = waiting
            .trusted_dir
            .as_ref()
            .is_some_and(|(trusted_path, trusted_id)| *trusted_path != real_folder || dir_id != Some(*trusted_id));
        if identity_changed || self.stream_needs_trust(&account, &real_folder) {
            if self.dialog.is_some() {
                // Another question is open: this one is asked once that one is answered.
                return false;
            }
            if let Some(w) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()) {
                w.trusted_dir = None;
                w.trust_asked = Some((real_folder.clone(), dir_id));
            }
            let shown = real_folder.display();
            self.dialog = Some(Dialog::Confirm {
                title: TRUST_TITLE.into(),
                text: format!(
                    "Claude Code has not been told to trust {shown}. Its project settings, hooks and MCP servers will run."
                ),
                ok: "Start".into(),
                then: Pending::TrustFolder(id),
            });
            self.set_waiting_asked(id, None);
            return false;
        }
        let suggestions = self.config.chat.prompt_suggestions;
        let mut spawn = match self.prepare_stream_spawn(waiting, suggestions) {
            Ok(spawn) => spawn,
            Err(error) => {
                if let Some(probe) = crate::cc_update::own::verification_pending(&error) {
                    self.pause_stream_start(id, StreamPause::Version(probe));
                } else {
                    self.set_waiting_asked(id, Some(START_FAILED));
                    self.warn("Claude Code could not be started", error.to_string());
                }
                return false;
            }
        };
        spawn.cwd = Some(real_folder.clone());
        let Some(session) = waiting.resume.as_deref().or(tab.session.as_deref()) else { return false };
        let reservation =
            match self.reserve_tab_resume(tab, session, waiting.account.as_deref(), waiting.resume.is_some()) {
                Ok(reservation) => reservation,
                Err(refusal) => {
                    if matches!(refusal, Refusal::Unverified(_))
                        && !waiting.settled
                        && let Some(pause) = self.settle_restore_records()
                    {
                        self.pause_stream_start(id, StreamPause::Records(pause));
                    } else if let Some(wake) =
                        self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()?.wake.take())
                    {
                        self.requeue_stream_wake(id, wake, now, refusal);
                    } else {
                        self.set_waiting_asked(id, Some(START_FAILED));
                        self.error("Could not start JSON mode", refusal.to_string());
                    }
                    return false;
                }
            };
        // Re-verify the resolved destination and its directory identity immediately before spawn.
        let still_same = dir_id.is_some()
            && claude_switch_core::config::resolve_trust_dir(&real_folder).as_ref() == Some(&real_folder)
            && claude_switch_core::dir_id(&real_folder) == dir_id;
        if !still_same {
            if let Some(reservation) = reservation {
                let _ = reservation.finish(false);
            }
            if let Some(w) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()) {
                w.trusted_dir = None;
                w.trust_asked = None;
            }
            return self.start_stream_tab(id, now);
        }
        let spawned = self.spawn_stream(spawn);
        if let Some(reservation) = reservation
            && let Err(error) = reservation.finish(spawned.is_ok())
        {
            self.error("Could not finish the launch record", error.to_string());
        }
        let closed_requests = self.closed_requests();
        let grid = self.grid;
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        match spawned {
            Ok(link) => {
                if let Some(approval) = &mut tab.resume_approval {
                    approval.copy_started();
                }
                if let Some(StreamRelaunch { mut pane, managed, hooks, offset }) =
                    tab.stream.as_mut().and_then(|s| s.waiting.as_mut()?.relaunch.take())
                {
                    if let Some(old) = &mut tab.pane {
                        pane.restore_chat_layout(old.chat.enabled);
                        pane.chat.take_composer_from(&mut old.chat);
                    }
                    tab.pane = Some(pane);
                    tab.term = Term::empty(grid);
                    tab.program_title.clear();
                    tab.auto = tab.auto.relaunched(managed, hooks);
                    if let Some(session) = tab.resume_id.as_deref() {
                        tab.auto.attach(session, || offset, None, false);
                    }
                    tab.attention.clear_transcript();
                }
                tab.term.program = Some(link.clone());
                tab.term.started_ms = claude_switch_core::usage::now_ms() as i64;
                if let Some(st) = tab.stream.as_mut() {
                    st.suggestions = suggestions;
                    st.closed_requests = closed_requests;
                    st.begin(link, now);
                }
                // A version refusal is about the process that was refused, not this one: until
                // its Ready it would hide the end notice and keep the old words (review, 2026-12-04).
                if let Some(pane) = tab.pane.as_mut() {
                    pane.chat.clear_json_refusal();
                }
                if let Some(folders) = tab.open_folders.take() {
                    self.finish_open_folders(&account, folders);
                }
                self.show_closed_request(id);
                true
            }
            Err(e) => {
                self.set_waiting_asked(id, Some(START_FAILED));
                self.warn("Claude Code could not be started", e.to_string());
                false
            }
        }
    }

    fn pause_stream_start(&mut self, id: u64, pause: StreamPause) {
        if let Some(waiting) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()) {
            waiting.settled |= matches!(pause, StreamPause::Records(_));
            waiting.pause = Some(pause);
        }
    }

    fn set_waiting_asked(&mut self, id: u64, notice: Option<&'static str>) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if let Some(waiting) = tab.stream.as_mut().and_then(|st| st.waiting.as_mut()) {
            waiting.asked = true;
            waiting.profile_pending = false;
            waiting.pause = None;
            waiting.settled = false;
        }
        if let (Some(notice), Some(pane)) = (notice, tab.pane.as_mut()) {
            pane.chat.stream_notice(notice);
        }
    }

    fn prepare_stream_spawn(&self, waiting: &Waiting, suggestions: bool) -> io::Result<Spawn> {
        let mut spawn = spawn_now(&waiting.spawn, suggestions);
        spawn.env = json_env(spawn.env, |name| std::env::var_os(name).is_some());
        #[cfg(test)]
        if self.streams.fake.is_some() {
            return Ok(spawn);
        }
        resolve_spawn(spawn, self.stream_wake())
    }

    fn spawn_stream(&mut self, mut spawn: Spawn) -> io::Result<Arc<dyn Link + Sync>> {
        #[cfg(test)]
        if let Some(fake) = &self.streams.fake {
            let fake = fake.clone();
            self.streams.spawned = Some(spawn);
            return Ok(fake);
        }
        let guard = crate::cc_update::own::guard_spawn(&spawn.program)?;
        if let Some(exec) = guard.as_ref().and_then(|g| g.exec_path()) {
            spawn.exec_program = Some(exec.to_owned());
        }
        let child = Child::spawn(&spawn, Arc::new(self.stream_wake()))?;
        drop(guard);
        Ok(Arc::new(child))
    }

    /// The answer to Switch's trust question for a stream tab's folder.
    pub(crate) fn confirm_stream_trust(&mut self, id: u64, start: bool) {
        let state = self
            .tabs
            .get_mut(id)
            .and_then(|t| t.stream.as_mut())
            .and_then(|st| st.waiting.as_mut())
            .map(|w| (w.folder.clone(), w.trust_asked.take()));
        let Some((folder, asked)) = state else { return };
        if !start {
            self.set_waiting_asked(id, Some(NOT_STARTED));
            return;
        }
        let Some(real_folder) = claude_switch_core::config::resolve_trust_dir(&folder) else {
            self.set_waiting_asked(id, Some(START_FAILED));
            self.warn(
                "Claude Code could not be started",
                format!("The working folder {} does not exist or could not be resolved.", folder.display()),
            );
            return;
        };
        let now_id = claude_switch_core::dir_id(&real_folder);
        let matches_asked = match (asked, now_id) {
            (Some((asked_path, Some(asked_id))), Some(now_id)) => asked_path == real_folder && asked_id == now_id,
            _ => false,
        };
        if !matches_asked {
            // The target folder or its directory identity changed while the dialog was open: ask again.
            if let Some(w) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()) {
                w.trusted_dir = None;
            }
            self.start_stream_tab(id, Instant::now());
            return;
        }
        if self.config.chat.trust(&real_folder) {
            self.save_config();
        }
        if let Some(w) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()?.waiting.as_mut()) {
            w.folder = real_folder.clone();
            w.spawn.cwd = Some(real_folder.clone());
            w.trusted_dir = now_id.map(|dir_id| (real_folder, dir_id));
        }
        self.start_stream_tab(id, Instant::now());
    }

    /// Every stream tab, shown or hidden: what its process wrote, fed to its session, and what
    /// that means for Chat. Off the key path: it runs on the stream's own wakes and the Chat tick,
    /// never because a key was pressed. Whether to redraw.
    pub(crate) fn drain_stream_tabs(&mut self, now: Instant) -> bool {
        // The shown tab starts if it has not (a restored tab, owner Q8), unless the user already
        // answered no to the trust question or the start failed: then Send asks again.
        let mut redraw = self.continue_paused_restore(now);
        let active = self.tabs.active;
        let profiles_busy = self.launch_profiles.busy();
        let ready: Vec<_> = self
            .tabs
            .list
            .iter_mut()
            .filter_map(|tab| {
                let waiting = tab.stream.as_mut()?.waiting.as_mut()?;
                if waiting.profile_pending && profiles_busy {
                    return None;
                }
                waiting.profile_pending = false;
                let shown = Some(tab.id) == active;
                match &waiting.pause {
                    Some(StreamPause::Version(probe)) if probe.finished() => {
                        let timeout = probe.timeout();
                        waiting.pause = None;
                        (shown || timeout.is_some()).then_some((tab.id, timeout))
                    }
                    Some(StreamPause::Records(job)) if job.take().is_some() || !job.running() => {
                        waiting.pause = None;
                        shown.then_some((tab.id, None))
                    }
                    None if shown && !waiting.asked => Some((tab.id, None)),
                    _ => None,
                }
            })
            .collect();
        for (id, timeout) in ready {
            if let Some(why) = timeout {
                self.set_waiting_asked(id, Some(START_FAILED));
                self.warn("Claude Code could not be started", why.into());
                redraw = true;
            } else {
                redraw |= self.start_stream_tab(id, now) || self.dialog.is_some() || self.info.is_some();
            }
        }
        let attended = self.window_focused;
        let mut drained = Vec::new();
        let mut renamed = false;
        // A tab going to sleep or moving is followed by `finish_leaving`, not read here: its end is
        // not "Claude Code ended".
        let live = |t: &&mut crate::tabs::Tab| {
            t.memory.asleep().is_none() && t.stream.as_ref().is_some_and(|st| st.waiting.is_none())
        };
        for tab in self.tabs.list.iter_mut().filter(live) {
            // Only when the process wrote something, or once a second for the session's timers:
            // a key that runs this tick finds no news and touches nothing here.
            let st = tab.stream.as_mut().expect("filtered");
            if st.session.title.as_deref().is_none_or(|t| t.trim().is_empty())
                && let Some(id) = st.session.session()
                && let Some(session) = self
                    .by_id
                    .get(id)
                    .map(|&i| &self.sessions[i])
                    .or_else(|| tab.attention.transcript().filter(|s| s.id == id))
                && !session.title.is_empty()
                && tab.program_title != session.title
            {
                tab.program_title.clone_from(&session.title);
                redraw = true;
            }
            if !st.link.has_news() && st.next_check.is_some_and(|at| now < at) {
                continue;
            }
            st.next_check = Some(now + Duration::from_secs(1));
            let shown = Some(tab.id) == active;
            let was_working = tab.working(shown);
            let result = crate::view::chat::stream::drain(
                tab,
                now,
                shown,
                attended && shown,
                &self.cc_update,
                !self.config.updates.claude_code,
            );
            // A switch waiting for background work after the turn: its end comes as news, so
            // the transcript is looked at less often (review, 2026-12-04).
            if let Some(st) = tab.stream.as_mut().filter(|st| st.switch_when_idle && st.session.at_rest()) {
                st.next_check = Some(now + SWITCH_WAIT_STEP);
            }
            redraw |= result.redraw || was_working != tab.working(shown);
            renamed |= result.record_rename(&mut self.marks);
            drained.push(tab.id);
        }
        if renamed {
            self.save_handover_rename();
        }
        if !drained.is_empty() {
            redraw |= self.streams.mcp.clear_supported(&mut self.tabs.list);
        }
        redraw |= self.stream_identity(now, &drained);
        for id in drained {
            // The open question loses its Stop button if background work started.
            if let Some(Dialog::Confirm { then: Pending::SwitchTerminal { tab, turn }, text, .. }) = &self.dialog
                && *tab == id
            {
                let (turn, text) = (*turn, text.clone());
                match self.terminal_hold(id, now) {
                    // Nothing holds it any more (the turn ended while the dialog was open): the
                    // switch it was asked for happens, and the dialog that said "not yet" goes.
                    None => {
                        self.dialog = None;
                        self.try_terminal_switch(id, now);
                        redraw = true;
                    }
                    Some(why) => {
                        let stop = self.tabs.get(id).and_then(|t| stop_turn(t, why));
                        if stop.is_some() != turn.is_some() || !text.contains(why) {
                            self.dialog = None;
                            self.offer_terminal_switch(id, why, now);
                            redraw = true;
                        }
                    }
                }
            }
            if let Some(tab) = self.tabs.get_mut(id)
                && let Some(st) = tab.stream.as_ref().filter(|st| st.switch_when_idle)
            {
                if st.session.at_rest() && crate::view::chat::goal::refresh_for_memory(tab, now) {
                    self.rebuild_view();
                    redraw = true;
                }
                // Not under the user's fingers: the shown tab moves once typing has paused.
                let typing = Some(id) == active
                    && self.typing.last_key.is_some_and(|at| now.saturating_duration_since(at) < SWITCH_TYPING);
                if !typing {
                    redraw |= self.try_terminal_switch(id, now) && Some(id) == active;
                }
            }
        }
        redraw
    }

    /// The wake a stream tab's reader thread sends (once per batch of lines, until they are read).
    pub(crate) fn stream_wake(&self) -> impl Fn() + Send + Sync + 'static {
        let proxy = self.proxy.clone();
        move || {
            if let Some(p) = &proxy
                && let Ok(p) = p.lock()
            {
                p.send(crate::state::Msg::Stream);
            }
        }
    }

    /// `--demo-stream ARGS` (with `--demo`, for measuring typing under a stream): the demo tab
    /// becomes a JSON tab over `fake-claude ARGS`, the test stand-in from the folder of this
    /// program (built with the stream crate's `fake` feature, never packaged).
    pub(crate) fn demo_stream_tab(&mut self, id: u64, args: &str) -> io::Result<()> {
        let program = std::env::current_exe()?.with_file_name("fake-claude.exe");
        let spawn = Spawn {
            program,
            exec_program: None,
            args: args.split_whitespace().map(str::to_owned).collect(),
            cwd: Some(std::env::temp_dir()),
            env: Vec::new(),
            env_remove: Vec::new(),
        };
        let link: Arc<dyn Link + Sync> = Arc::new(Child::spawn(&spawn, Arc::new(self.stream_wake()))?);
        let tab = self.tabs.get_mut(id).ok_or_else(|| io::Error::other("no demo tab"))?;
        tab.term.program = Some(link.clone());
        // fake-claude's lines name this session.
        tab.stream = Some(StreamTab::new(link, Some("00000000-0000-4000-8000-0000000000aa".into()), None));
        Ok(())
    }

    /// A stream tab's process wrote something. Read at once when nobody is typing; while keys come,
    /// read at the tick put off until after their frame, as terminal output is (`typing`): the
    /// stream never runs on a key, nor between a key and its frame.
    pub(crate) fn stream_woke(&mut self, cx: &mut mdshared_ui::host::Cx<'_, crate::state::Msg>) {
        let now = cx.now();
        if self.typing.recent(now) {
            self.defer_tick(cx, false);
            return;
        }
        if crate::keytrace::time("stream", || self.drain_stream_tabs(now)) {
            cx.request_redraw_all();
        }
        if let Some(at) = self.stream_wake_at() {
            cx.wake_at(at.max(now));
        }
        if let Some(at) = self.memory_look {
            cx.wake_at(at.max(now));
        }
        // A request or a turn's end raises attention (toast, tray) as a bell does.
        self.attention_tick(cx);
    }

    /// When a stream tab needs its timers looked at without news from its process.
    pub(crate) fn stream_wake_at(&self) -> Option<Instant> {
        self.tabs
            .list
            .iter()
            .filter(|t| t.memory.asleep().is_none())
            .filter_map(|t| t.stream.as_ref())
            .filter(|st| {
                st.waiting.is_none()
                    && !st.ended
                    && (!st.session.at_rest()
                        || st.switch_when_idle
                        || st.derived.is_some()
                        || st.leaving.is_some()
                        || st.exit_seen.is_some())
            })
            .filter_map(|st| st.next_check)
            .min()
    }

    /// What the window keeps about a stream tab's session: the owner record once the stream named
    /// the tab's session, and after a reset the new session's `derived-from` check, then its parent
    /// link and list mark (docs/JSON-MODE.md, "Identity"). Whether anything shown changed.
    fn stream_identity(&mut self, now: Instant, drained: &[u64]) -> bool {
        let crate::source::Source::Real(roots) = &self.source else { return false };
        let roots = roots.clone();
        let mut changed = false;
        let mut links = Vec::new();
        for tab in self.tabs.list.iter_mut().filter(|t| drained.contains(&t.id)) {
            // The tab's session is the one Switch launched (or a reset's, once confirmed): the pane
            // takes it as verified once its transcript exists, as the live record makes a terminal
            // tab's (`identify_tabs`, which looks only at terminals). A saved tab needs it.
            if tab.needs_identity()
                && tab.stream.as_ref().is_some_and(|st| st.derived.is_none() && !st.session.identity_lost())
                && let Some(id) = tab.stream.as_ref().and_then(|st| st.session.session()).map(str::to_owned)
            {
                changed |= tab.apply_live_identity(Some(&id));
            }
            let (Some(st), Some(account), Some(cwd)) = (tab.stream.as_mut(), tab.account.clone(), tab.cwd.clone())
            else {
                continue;
            };
            if let Some(named) = st.session.named.clone()
                && st.owner_recorded.as_deref() != Some(&named)
                && tab.resume_id.as_deref() == Some(&named)
                && st.derived.is_none()
            {
                // Noted only once written: a lock held by another window is tried again next time.
                if claude_switch_core::launch::record_verified_owner(&roots, &named, &account).is_ok() {
                    st.owner_recorded = Some(named.clone());
                }
            }
            let Some(derived) = st.derived.as_mut() else { continue };
            let Ok(acct) = claude_switch_core::account(&self.config, &account) else { continue };
            let path = crate::view::handover_transcript(&acct.cli_dir, &cwd, &derived.new);
            // A transcript with lines but no record past the wait does not come from the old
            // session; no transcript yet proves nothing either way.
            let verdict = derived.verdict(derived_from(&path), has_lines(&path), now);
            let derived = derived.clone();
            match verdict {
                Some(true) => {
                    st.derived = None;
                    changed |= tab.apply_live_identity(Some(&derived.new));
                    links.push((derived.new, derived.old, path));
                }
                Some(false) => {
                    st.derived = None;
                    st.session.lose_identity();
                    if let Some(pane) = tab.pane.as_mut() {
                        pane.chat.stream_notice(crate::view::chat::stream::IDENTITY);
                    }
                    changed = true;
                }
                None => {}
            }
        }
        if !self.marks_read_only && !links.is_empty() {
            let mut any = false;
            for (new, old, path) in &links {
                any |= self.marks.set_parent(new, old);
                any |= self.marks.set_opened_in_tab(new, path);
            }
            if any {
                self.save_marks();
            }
        }
        changed
    }

    /// Copies a stream tab's protocol log (directions, types, ids and sizes; never content).
    pub(crate) fn copy_protocol_log(&self, id: u64) -> bool {
        let Some(st) = self.tabs.get(id).and_then(|t| t.stream.as_ref()) else { return false };
        mdshared_ui::platform::set_clipboard_text(&st.log.text());
        true
    }
}

pub(crate) const START_FAILED: &str = "Claude Code could not be started. Press Send to try again.";

fn stop_turn(tab: &crate::tabs::Tab, why: &str) -> Option<Instant> {
    let st = tab.stream.as_ref()?;
    if !matches!(why, "a turn runs" | "Claude Code waits for an answer" | "a send is on its way")
        || st.session.stopping()
    {
        return None;
    }
    st.session.turn().map(|turn| turn.began)
}

fn may_wait(why: &str) -> bool {
    !matches!(
        why,
        "a model, effort or folder was set in this session"
            | "a loop, timer or monitor may still wake it"
            | "not a session tab"
            | "not a Claude tab"
            | "Claude Code does not run"
            | "Claude Code named another session"
            | "a picture waits in the message box"
            | "a permission mode is set"
            | "a subagent's conversation is open"
    )
}

/// A stream tab about to be opened or woken: what [`AppState::build_stream`] made.
struct Built {
    id: String,
    pane: crate::view::Pane,
    stream: StreamTab,
    label: String,
    cwd: Option<PathBuf>,
    /// Watched by automatic handover, with the rollover hooks; the transcript's length at the
    /// launch, and whether it resumes a session.
    auto: (bool, bool, u64, bool),
}

/// What a JSON-mode process had set that its successor must start with: the permission mode
/// (`acceptEdits`, `plan`, `auto`; the default is the flag left out, and no other mode is carried).
/// The model and effort are not carried yet: a session that set them refuses to move instead
/// (`unrest_for_memory`, "a model, effort or folder was set in this session").
#[cfg(test)]
pub(crate) fn not_moved_for_test(why: &str, to_terminal: bool) -> &'static str {
    not_moved(why, to_terminal)
}

pub(crate) fn carried(session: &Session) -> Vec<String> {
    match session.mode.as_deref() {
        Some(mode @ ("acceptEdits" | "plan" | "auto")) => vec!["--permission-mode".into(), mode.into()],
        _ => Vec::new(),
    }
}

macro_rules! not_moved {
    ($($why:literal),* $(,)?) => {
        /// Why a move did not happen, as the tab says it: to the terminal (a JSON tab keeps
        /// Chat), or to JSON mode (a terminal tab keeps Chat over the terminal).
        fn not_moved(why: &str, to_terminal: bool) -> &'static str {
            match why {
                $($why => if to_terminal {
                    concat!("Not moved to the terminal: ", $why, ".")
                } else {
                    concat!("Chat stays on the terminal for this tab: ", $why, ".")
                },)*
                _ if to_terminal => "Not moved to the terminal: Claude Code is not at rest. Switch the layout again once it is.",
                _ => "Chat stays on the terminal for this tab: Claude Code is not at rest. Switch the layout again once it is.",
            }
        }
    };
}

not_moved!(
    "a turn runs",
    "Claude Code waits for an answer",
    "a send is on its way",
    "a rename is on its way",
    "a handover continues in this tab",
    "a handover is being written",
    "a goal may still send",
    "a subagent runs",
    "a subagent's conversation is open",
    "a background shell runs",
    "a background task has not reported",
    "a loop, timer or monitor may still wake it",
    "a model, effort or folder was set in this session",
    "a picture waits in the message box",
    "a permission mode is set",
    "its session is not verified",
    "Claude Code named another session",
    "Claude Code does not run",
    "not a session tab",
    "the transcript is not read",
    "the Claude Code input is not empty",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_closed_request_markers_are_pruned_and_new_ones_kept() {
        let dir = std::env::temp_dir().join(format!("cs-closed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "").unwrap();
        let now = std::time::SystemTime::now();
        prune_closed_requests(&dir, now);
        assert!(dir.join("a").exists(), "new: kept");
        prune_closed_requests(&dir, now + CLOSED_REQUEST_KEEP + Duration::from_secs(60));
        assert!(!dir.join("a").exists(), "older than the keep: dropped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn derived_from_reads_whole_lines_and_both_spellings() {
        let dir = std::env::temp_dir().join(format!("cs-derived-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        assert_eq!(derived_from(&path), None, "no file");
        std::fs::write(&path, "{\"type\":\"mode\"}\n{\"type\":\"derived-from\",\"sessions\":[{\"id\":\"old\"").unwrap();
        assert_eq!(derived_from(&path), None, "the record is not whole yet");
        std::fs::write(
            &path,
            "{\"type\":\"mode\"}\n{\"type\":\"derived-from\",\"sessions\":[{\"id\":\"old\",\"via\":\"clear\"}]}\n",
        )
        .unwrap();
        assert_eq!(derived_from(&path), Some(vec!["old".to_owned()]));
        std::fs::write(
            &path,
            "{\"type\":\"derived-from\",\"sessions\":[{\"sessionId\":\"a\"},{\"sessionId\":\"b\"}]}\n",
        )
        .unwrap();
        assert_eq!(derived_from(&path), Some(vec!["a".to_owned(), "b".to_owned()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wait for the new transcript's `derived-from` record counts from when it first has
    /// lines, not from the reset: a first message sent long after `/clear` found the file just
    /// made, before its record, and stopped the tab for good (review, 2026-12-03).
    #[test]
    fn the_derived_from_wait_counts_from_the_first_lines() {
        let reset = Instant::now();
        let mut d = Derived { old: "old".into(), new: "new".into(), since: reset, lines_since: None };
        assert_eq!(d.verdict(None, false, reset + Duration::from_secs(60)), None, "no lines yet: nothing to tell");
        let first = reset + Duration::from_secs(60);
        assert_eq!(d.verdict(None, true, first), None, "lines, the record may still come");
        assert_eq!(d.verdict(None, true, first + DERIVED_WAIT / 2), None);
        assert_eq!(d.verdict(Some(vec!["OLD".into()]), true, first + DERIVED_WAIT / 2), Some(true));
        assert_eq!(d.verdict(None, true, first + DERIVED_WAIT), Some(false), "lines and no record past the wait");
        assert_eq!(d.verdict(Some(vec!["other".into()]), true, first), Some(false));
    }

    /// Ending a tab (closed, or every tab at quit) closes stdin on a thread that quitting waits
    /// for, and only once (review, 2026-12-03: at quit the thread died with Switch, and a Claude
    /// Code that did not leave by itself stayed running unseen).
    #[test]
    fn ending_a_tab_is_waited_for_at_quit_and_happens_once() {
        let fake = Arc::new(claude_switch_stream::fake::Fake::new());
        let link: Arc<dyn Link + Sync> = fake.clone();
        let mut st = StreamTab::new(link, Some("s1".into()), None);
        st.end();
        assert!(fake.was_left(), "stdin closed");
        assert!(claude_switch_stream::child::ending::wait(Duration::from_secs(5)), "the end thread is done");
        assert!(!fake.was_killed(), "it left by itself: nothing is ended");
        fake.take_sent();
        st.end();
        drop(st);
        assert!(fake.take_sent().is_empty(), "once");
    }

    #[test]
    fn a_saved_engine_reads_back_and_a_tab_knows_its_own() {
        for e in [SavedEngine::Json, SavedEngine::Terminal] {
            assert_eq!(SavedEngine::read(&serde_json::json!(e.key())), Some(e));
        }
        assert_eq!(SavedEngine::read(&serde_json::json!("other")), None);
        assert_eq!(SavedEngine::read(&serde_json::Value::Null), None);
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn launch(args: &[&str]) -> Launch {
        Launch {
            program: "claude".into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: Some(std::env::temp_dir()),
            env: Default::default(),
            env_remove: Vec::new(),
            place: Place::Terminal,
            label: String::new(),
        }
    }

    #[test]
    fn new_resumed_forked_and_handed_over_sessions_can_open_in_json_mode() {
        for args in [
            &[][..],
            &["--resume", "a"],
            &["--resume", "a", "--fork-session", "--session-id", "b"],
            &["--session-id", "c", "--", "Read the handover"],
        ] {
            assert!(session_launch(&launch(args)), "{args:?}");
        }
        assert!(!session_launch(&launch(&["auth", "login"])), "a sign-in stays a terminal");
        let fork = launch(&["--resume", "a", "--fork-session", "--session-id", "b"]);
        assert_eq!(flag_value(&fork, "--session-id").as_deref(), Some("b"), "a fork runs its copy");
        assert_eq!(flag_value(&launch(&["--resume"]), "--resume"), None);
    }

    #[test]
    fn a_json_tab_waits_for_claude_ai_connectors_unless_told_otherwise() {
        let wait = (CONNECTORS_WAIT.0.to_owned(), CONNECTORS_WAIT.1.to_owned());
        let own = ("CLAUDE_CONFIG_DIR".to_owned(), "C:/x".to_owned());
        assert_eq!(json_env([own.clone()], |_| false), [own.clone(), wait]);
        // The launch's own value, or the user's environment, stays as it is.
        let set = ("mcp_connection_nonblocking".to_owned(), "1".to_owned());
        assert_eq!(json_env([set.clone()], |_| false), [set]);
        assert_eq!(json_env([own.clone()], |name| name == CONNECTORS_WAIT.0), [own]);
    }
}
