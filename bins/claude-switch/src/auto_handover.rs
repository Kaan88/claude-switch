//! Handover instead of Claude Code's own compaction (Settings › Handovers), in Claude Switch's
//! tabs only. While it is on, the CLI tabs Switch starts get `DISABLE_AUTO_COMPACT=1` (manual
//! `/compact` still works) and this watcher reads each such tab's transcript tail off the UI
//! thread, for as long as the tab runs (after the setting goes Off, it asks first).
//!
//! Once the context passes the threshold and the turn has ended, it asks first (the
//! handover dialog, opened for that tab) or makes the handover with the configured summarizer.
//! By default it then continues in place (`handover_in_place`): `/clear` in that tab, then the
//! handover as the new session's first message, both through the Chat view's gate and only if
//! the user sent nothing since the handover was made. With a new tab chosen it opens the new
//! chat in the same account instead. Either way the new session is linked to the old one
//! (handover provenance), never forked, and the old session is marked handed over.
mod landing;
use landing::Landing;
pub(crate) use landing::{LAND_AGAIN, WENT_ON};

use crate::handover_progress::{Card, Phase as HandoverPhase};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::compact::{self, AutoHandover, ContinueIn, HardPoint};
use claude_switch_core::transcript::{
    BackgroundCarry, BackgroundProgress, BackgroundWatch, BackgroundWork, ChatPhase as Phase, Reader,
};
use claude_switch_core::{Roots, Session};
use claude_switch_core::{records, rollover};
use mdshared_app::job::Job;
use mdshared_ui::host::Cx;

use crate::source::Source;
use crate::state::{AppState, Msg};

mod usage;

pub const ENV: (&str, &str) = ("DISABLE_AUTO_COMPACT", "1");
const POLL: Duration = Duration::from_secs(5);
const TAIL: usize = 512 * 1024;
const BACKGROUND_SCAN: Duration = Duration::from_secs(3);
const BACKGROUND_WAIT: Duration = Duration::from_secs(120);
/// The context window when nothing says otherwise, and the long-context one.
const WINDOW: u64 = 200_000;
const LONG_WINDOW: u64 = 1_000_000;
const MIN_COMPACT_WINDOW: u64 = 100_000;
/// The auto-compact window Claude Code uses by itself on models with a native 1M window (2.1.334
/// and later).
const AUTO_WINDOW: u64 = 400_000;
/// What Claude Code keeps free of its auto-compact window: it compacts near 367K of 400K and near
/// 967K of 1M.
const COMPACT_ROOM: u64 = 33_000;
/// The most of a window a handover waits for (see DESIGN.md).
pub const CLAUDE_PERCENT: u8 = 95;

/// The facts supplied by a pane. Preferences, dismissal and the chain belong to the tab.
pub(crate) struct IdleChat<'a> {
    pub session: &'a str,
    pub context: u64,
    /// `context` is an estimate, as only a native chat can give.
    pub estimated: bool,
    pub usage_ms: i64,
    pub ttl: Duration,
    pub ended: bool,
    pub busy: bool,
}

fn idle_notice(compact: bool) -> &'static str {
    if compact {
        "This tab's prompt cache has expired. Choose Compact here or Continue here above."
    } else {
        "This tab's prompt cache has expired: choose Hand over or Continue here above."
    }
}

/// Per tab: what the watcher knows and did.
#[derive(Default)]
pub struct TabAuto {
    /// Started with Claude Code's own compaction off; only these tabs are watched.
    pub managed: bool,
    /// Per-tab handover point override (`None` uses Settings › Handovers › "Hand over at").
    /// Carried across handovers, sleep/wake relaunches, and saved/restored tabs.
    pub point: Option<HardPoint>,
    /// Per-tab "Where it continues" override (`None` uses Settings › Handovers).
    /// Carried across handovers, sleep/wake relaunches, and saved/restored tabs.
    pub continue_in: Option<ContinueIn>,
    /// Where the turn that gave the kept note started: a user prompt recorded past it drops the
    /// note (hours of the user's own work must not end in a roll on an old note).
    pub(crate) note_turn: Option<u64>,
    /// When an ask that waits for open jobs was first seen waiting: its card's clock (the ask's
    /// own time restarts while the jobs run).
    pub(crate) ask_seen: Option<Instant>,
    stamp: Option<Stamp>,
    background: Option<Waiting>,
    attachment: Option<Attachment>,
    attachment_epoch: u64,
    background_cursor: BackgroundCursor,
    /// Asked or handed over for this session; never again for it.
    pub done: Option<String>,
    /// An automatic handover failed here: ask with the dialog from now on.
    pub ask: bool,
    /// The session's finished summary, and the tries to continue from it.
    landing: Landing,
    /// The rollovers started here, for the loop guard (`rollover::Chain`).
    pub(crate) chain: rollover::Chain,
    /// Where the agent's rollover note stands ([`rollover::Mode::Agent`]).
    pub(crate) note: Option<Note>,
    /// Started with the rollover hooks and rule (`rollover_hook`): the watcher leaves them hints.
    pub hooks: bool,
    /// The hints left for a session: the line's stage (1 at the window, 2 at the threshold), the
    /// Stop hook's ask, the force.
    told: Option<(String, u8)>,
    hook_ask: Option<String>,
    forced: Option<String>,
    /// The session whose stale hints were cleared at this tab's first look at it.
    hints_of: Option<String>,
    /// The sample the latest due handover was decided on, for the start log.
    decided: Option<Decided>,
    /// Told that the agent mode does not run here: the window is too small for its band.
    small_told: bool,
    /// Told that this tab still has Claude Code's own compaction ([`unwatched`]).
    unwatched_told: bool,
    /// An automatic in-place handover of this session waits, before its summary is paid for,
    /// for something only the tab shows (`AppState::in_place_blocker`): what, for the tab's mark,
    /// said once per reason (review C1, 2026-12-03).
    pub(crate) blocked: Option<(String, &'static str)>,
    /// The last automatic in-place handover of this session stopped only because the tab showed
    /// its terminal: the next one waits until the tab shows the Chat view again.
    pub(crate) chat_off: Option<String>,
    /// The user cancelled an automatic handover of this session: it is watched again, asking
    /// first, once its context grew [`rollover::REGROW`] past the first sample after (the base,
    /// `None` until seen).
    pub(crate) regrow: Option<(String, Option<u64>)>,
    /// The summary of an automatic in-place handover that stopped before `/clear` only for what
    /// its tab behind showed, saved: the next try continues with it while the session's transcript
    /// is still as it saw it, instead of paying for another.
    pub(crate) kept: Option<Kept>,
    /// `(session, usage_ms)` dismissed by "Continue here" (or accepted by "Hand over") for the
    /// cold-cache idle handover offer in this tab.
    pub(crate) idle_dismissed: Option<(String, i64)>,
    /// Last tail sample read off the UI thread for the idle handover offer (used when the tab is
    /// in terminal mode with its Session view hidden so `pane.model.chat` is not polled).
    pub(crate) idle_sample: Option<IdleSample>,
    /// `(session, floor)` of an in-place `/compact` that timed out after Enter: if a
    /// `compact_boundary` at or past `floor` arrives later, re-arm the watcher and clean up hooks.
    pub(crate) late_compact: Option<(String, u64)>,
}

/// Tail metadata read off the UI thread for the cold-cache idle handover offer.
#[derive(Clone, Debug)]
pub(crate) struct IdleSample {
    pub session: String,
    pub stamp: Stamp,
    pub context: Option<u64>,
    pub usage_ms: Option<i64>,
    pub cache_ttl: Option<Duration>,
    pub ended: bool,
}

/// A saved automatic summary kept for the next try in its tab (`TabAuto::kept`).
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    pub session: String,
    /// The session's transcript as the summary saw it.
    pub file: PathBuf,
    pub stamp: Stamp,
    pub saved: PathBuf,
    pub basis: u64,
    /// The old session's name and the continuation's.
    pub names: (String, String),
}

/// The agent's rollover note for one session ([`rollover::Mode::Agent`], owner 2026-12-01): at
/// the threshold without a marker Switch asks once for it, through the same send as a goal's
/// reminder, waits for that turn, and then rolls over with it on top of the handover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// To be asked (`rollover_ask_tick` sends it), at this share of the window. `since`: when the
    /// ask could first have gone; after [`ASK_WAIT`] without going, the rollover goes on without
    /// a note (review F5: Chat off, a draft left in the box, a dialog over the window).
    Ask { session: String, percent: u8, since: Instant },
    /// The ask is on Claude Code's input, waiting for its echo and Enter (the composer's staging
    /// says how it ended): entered, it is `Asked` from `from`; otherwise `Ask` again.
    Sending { session: String, percent: u8, since: Instant, from: u64 },
    /// Asked: the answer is the turn that starts at or past `from` in the transcript.
    Asked { session: String, from: u64, at: Instant },
    /// The note to put on top (`None`: the agent gave none, the handover goes as it is).
    Ready { session: String, note: Option<String>, elapsed: Option<Duration> },
}

impl Note {
    /// An unsolicited marker or hook answer has no observed start time.
    fn received(previous: Option<&Note>, sample: &Sample, note: Option<String>, now: Instant) -> Self {
        let elapsed = match previous.filter(|p| p.session() == sample.session && note.is_some()) {
            Some(Note::Asked { at, from, .. }) if sample.ended && sample.turn.is_some_and(|turn| turn >= *from) => {
                Some(now.saturating_duration_since(*at))
            }
            Some(Note::Ready { note: was, elapsed, .. }) if was == &note => *elapsed,
            _ => None,
        };
        Self::Ready { session: sample.session.clone(), note, elapsed }
    }
    pub(crate) fn session(&self) -> &str {
        match self {
            Note::Ask { session, .. }
            | Note::Sending { session, .. }
            | Note::Asked { session, .. }
            | Note::Ready { session, .. } => session,
        }
    }
}

/// How long an asked note may take before the rollover goes on without one.
const NOTE_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long the ask may wait to be sent, not counting a wait for background work (the rollover
/// would wait for that too), before the rollover goes on without a note.
pub(crate) const ASK_WAIT: Duration = Duration::from_secs(2 * 60);

type PollOutput = (Vec<(PathBuf, Sample, Limits)>, Option<(u64, IdleSample)>);

#[derive(Default)]
pub struct Watcher {
    job: Option<Job<PollOutput>>,
    next: Option<Instant>,
    making: Option<Making>,
    /// A summary written before its handover is due (`landing`).
    ahead: Option<landing::Ahead>,
    /// Each account's `settings.json` as `auto_handover_reached` last read it (the UI thread asks
    /// on every goal look at an ended turn).
    settings: std::cell::RefCell<std::collections::HashMap<PathBuf, crate::file_cache::FileCached<Settings>>>,
    /// Sessions whose automatic in-place handover stopped after its `/clear` may have run, in
    /// this window's life: in any tab (the original reopened in a new one, say) they are asked
    /// about with the dialog, never started again by themselves (owner, 2026-12-07: reopening
    /// the original started the same failed handover again at once, three times).
    pub(crate) stopped_after_clear: Vec<String>,
}

/// An account's `settings.json`, parsed (`Null` when it cannot be read).
type Settings = std::sync::Arc<serde_json::Value>;

fn read_account_settings(cli_dir: &std::path::Path) -> serde_json::Value {
    claude_switch_core::read_bounded(&cli_dir.join("settings.json"), 1 << 20)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .unwrap_or_default()
}

struct Making {
    card: Card,
    tab: u64,
    /// Chosen when the background gate admitted the handover. A later settings change must
    /// never turn a same-process handover with open jobs into a new process.
    in_place: bool,
    session: Session,
    from: String,
    account: String,
    stamp: Stamp,
    job: Job<Result<landing::End, landing::Failure>>,
    /// Finished while the tab's identity was being rechecked: held since then.
    held: Option<Instant>,
    /// The idle offer the user took, not a handover that started by itself.
    asked: bool,
    found: Arc<landing::Found>,
    /// The OpenCode model and why it failed, when Claude wrote this one instead: said and
    /// recorded once the job ends, never hidden.
    fell_back: Fallback,
}

type Fallback = std::sync::Arc<std::sync::Mutex<Option<(String, String)>>>;

/// Writes the summary of a handover's data, until cancelled ([`AppState::summary_writer`]).
type SummaryWriter = Box<dyn FnOnce(compact::Handover, &dyn Fn() -> bool) -> Result<String, String> + Send>;

/// The automatic handover's writers in order: the chosen OpenCode model, then Claude. A failure
/// of the first is said in the result's error if Claude fails too, and never hidden: Claude's
/// summary opens through the same review and safety steps as any other.
pub(crate) fn write_in_order(
    opencode: Option<Result<String, String>>,
    claude: Option<impl FnOnce() -> Result<String, String>>,
    cancelled: bool,
    fell_back: impl FnOnce(String),
) -> Result<String, String> {
    let first = match opencode {
        Some(Ok(text)) => return Ok(text),
        Some(Err(e)) if cancelled => return Err(e),
        Some(Err(e)) => Some(e),
        None => None,
    };
    match (claude, first) {
        (Some(write), None) => write(),
        (Some(write), Some(why)) => {
            fell_back(why.clone());
            write().map_err(|e| format!("OpenCode failed ({why}), and Claude failed too ({e})."))
        }
        (None, Some(why)) => Err(format!("OpenCode failed ({why}), and Claude Code's CLI was not found.")),
        (None, None) => Err("No handover writer is available.".into()),
    }
}

/// How long a finished summary waits for its tab's identity to settle.
const IDENTITY_HOLD: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Stamp(std::time::SystemTime, u64);

impl Stamp {
    /// A pending account fork must check the original stamp even after a restart.
    pub(crate) fn saved(self) -> serde_json::Value {
        serde_json::json!([self.0, self.1])
    }

    pub(crate) fn read_saved(value: &serde_json::Value) -> Option<Self> {
        let (time, bytes) = serde_json::from_value(value.clone()).ok()?;
        Some(Self(time, bytes))
    }

    /// The transcript as a summary read it: its first `len` bytes. [`covers`] then accepts the
    /// same length, or only bookkeeping appended past it.
    pub(crate) fn covered_to(len: u64) -> Self {
        Stamp(std::time::UNIX_EPOCH, len)
    }

    /// As [`Self::covered_to`], for a handover the session asked for itself (`/switch-compact`,
    /// Chat's Handover chip): the skill goes on writing after its summary was read (its tool
    /// call and result, removing its temp file, its closing line), so those trailing records count
    /// as covered too ([`covers_skill_tail`]); a user's own turn never does.
    pub(crate) fn skill_tail(len: u64) -> Self {
        Stamp(std::time::UNIX_EPOCH + SKILL_MARK, len)
    }

    pub(crate) fn allows_skill_tail(self) -> bool {
        self.0 == std::time::UNIX_EPOCH + SKILL_MARK
    }

    #[cfg(test)]
    pub(crate) fn covered_bytes(self) -> u64 {
        self.1
    }
}

/// Tells [`Stamp::skill_tail`] from [`Stamp::covered_to`]; no real file has this time (a whole
/// second: Windows keeps time in 100 ns steps, so a nanosecond would be lost).
const SKILL_MARK: Duration = Duration::from_secs(1);

/// Whether the transcript contains only the skill's own closing steps past the summary boundary.
pub(crate) fn covers_skill_tail(file: &std::path::Path, stamp: Stamp) -> bool {
    use claude_switch_core::sessions::Stamp as FileStamp;
    use std::io::{BufReader, Read as _};
    let len = stamp.1;
    let Ok(handle) = std::fs::File::open(file) else { return false };
    let Some(before) = FileStamp::of_file(&handle) else { return false };
    let Some(session) = file.file_stem().and_then(|stem| stem.to_str()) else { return false };
    let size = before.size();
    if size < len || size - len > COVER_READ || size > claude_switch_core::duplicates::MAX_TRANSCRIPT {
        return false;
    }
    records::skill_tail_covered(BufReader::new((&handle).take(size)), len, session)
        && FileStamp::of_file(&handle) == Some(before)
        && std::fs::File::open(file).ok().and_then(|f| FileStamp::of_file(&f)) == Some(before)
}

#[cfg(test)]
pub(crate) fn skill_tail_fixture(session: &str) -> String {
    use serde_json::json;
    let launch = format!("claude-switch compact --session {session} --open --background --focus-file /tmp/handover");
    let receipt = records::skill_handover_receipt("Work");
    let remove = "rm -- /tmp/handover";
    [
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"launch","name":"Bash","input":{"command":launch}}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"launch","content":receipt}]}}),
        json!({"type":"api-request-route"}),
        json!({"type":"call-started","toolUseId":"rm","name":"Bash","input":{"command":remove}}),
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"rm","name":"Bash","input":{"command":remove}}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"rm","content":""}]}}),
        json!({"type":"assistant","message":{"content":[{"type":"text","text":receipt}]}}),
        json!({"type":"system","subtype":"turn_duration"}),
        json!({"type":"cost-state"}),
    ]
    .iter()
    .map(|record| format!("{record}\n"))
    .collect()
}

pub(crate) fn stamp(file: &std::path::Path) -> Option<Stamp> {
    let meta = std::fs::metadata(file).ok()?;
    Some(Stamp(meta.modified().ok()?, meta.len()))
}

/// More appended than this since a summary is not read through; it counts as a change.
const COVER_READ: u64 = 8 * 1024 * 1024;

/// Whether `file` still holds no more conversation than a summary made at `stamp` covered: it is
/// unchanged, or only bookkeeping records were appended after the summary's offset. Anything
/// else counts as a change: a shorter file, the same size with a new modification time (it was
/// rewritten), a record not yet complete, one that does not parse, a user or assistant record, a
/// queued item, a compaction, a queued command, a kind Switch does not know.
///
/// The UI checks this several times a tick: what was read for a (file, summary) is remembered,
/// so each appended byte is parsed once, and a change, once found, stays one. A shrink or a
/// rewrite at the same size is caught only when a check lands between it and the next growth:
/// one that grew back meanwhile is read from the last offset as if it had only grown.
pub(crate) fn covers(file: &std::path::Path, sampled: Stamp) -> bool {
    coverage(file, sampled) == Cover::Yes
}

/// As `covers`, telling a change from a record still being written at the end of the file
/// (`Unsettled`): that one is a change for now only, so a caller that would stop for good on it
/// (or drop a paid summary) looks again a moment later instead.
pub(crate) fn coverage(file: &std::path::Path, sampled: Stamp) -> Cover {
    crate::keytrace::time("coverage", || coverage_untimed(file, sampled))
}

fn coverage_untimed(file: &std::path::Path, sampled: Stamp) -> Cover {
    let Some(now) = stamp(file) else { return Cover::Changed };
    let mut again = || {
        std::thread::sleep(PARTIAL_PAUSE);
        stamp(file)
    };
    with_covers(|read| read.check(file, sampled, now, &mut again)).unwrap_or(Cover::Changed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cover {
    Yes,
    /// Conversation was added, or the file was cut or written again: for good.
    Changed,
    /// The file ends in a record not yet complete: not covered now, read again once it is.
    Unsettled,
}

/// A record caught while Claude Code is still writing it is looked at again this many times, a
/// moment apart, before the check answers "changed" for now: every caller acts on that answer at
/// once (it drops a paid summary, or stops a handover for good), and a record is written in far
/// less than this. Once per state of the file, so a transcript left ending mid-record costs one
/// wait, not one a check.
const PARTIAL_TRIES: u32 = 4;
const PARTIAL_PAUSE: Duration = Duration::from_millis(10);

impl Covers {
    /// `again`: waits a moment and stats the file anew, for a record still being written.
    fn check(
        &mut self,
        file: &std::path::Path,
        sampled: Stamp,
        mut now: Stamp,
        again: &mut dyn FnMut() -> Option<Stamp>,
    ) -> Cover {
        let read = self;
        let key = (file.to_owned(), sampled);
        read.clock += 1;
        let clock = read.clock;
        let (last, still, waited) = match read.entries.get_mut(&key) {
            Some(entry) => {
                entry.used = clock;
                (entry.last, entry.still, entry.waited)
            }
            None => (sampled, true, None),
        };
        if !still {
            return Cover::Changed;
        }
        // A length-only stamp (`Stamp::covered_to`) has no time to compare: as long as it, the
        // file holds what the summary read (transcripts are only appended to).
        if now == last || last.0 == std::time::UNIX_EPOCH && now.1 == last.1 {
            return Cover::Yes;
        }
        // Not grown since the last read (shorter, or as long but written again), or grown past what
        // is read through: a change for good.
        let mut tries = 0;
        let result = loop {
            if now.1 <= last.1 || now.1 - sampled.1 > COVER_READ {
                break Cover::Changed;
            }
            if waited == Some(now) {
                return Cover::Unsettled;
            }
            if let Some(ok) = appended_bookkeeping(file, last.1, now.1) {
                break if ok { Cover::Yes } else { Cover::Changed };
            }
            // A record still being written (or bytes that could not be read): a change for now,
            // read again once complete. Wait a moment for it first, once per state of the file.
            if tries == PARTIAL_TRIES {
                break Cover::Unsettled;
            }
            tries += 1;
            let Some(next) = again() else { return Cover::Changed };
            now = next;
        };
        // Keep the last fully parsed offset, as well as the exact state already waited for.
        let partial = result == Cover::Unsettled;
        read.entries.insert(
            key,
            Covered {
                last: if partial { last } else { now },
                still: result != Cover::Changed,
                used: clock,
                waited: partial.then_some(now),
            },
        );
        // Summaries still in use are checked every tick, so the least recently checked go first.
        while read.entries.len() > COVERS_KEPT {
            let Some(oldest) = read.entries.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| key.clone())
            else {
                break;
            };
            read.entries.remove(&oldest);
        }
        result
    }
}

/// What `covers` read per (transcript, summary).
#[derive(Default)]
struct Covers {
    entries: std::collections::HashMap<(PathBuf, Stamp), Covered>,
    /// Counts checks: the order entries were last used in.
    clock: u64,
}

struct Covered {
    waited: Option<Stamp>,
    /// The file as last read through.
    last: Stamp,
    /// Whether it still covers the summary (false for good).
    still: bool,
    used: u64,
}

/// More (transcript, summary) pairs than are ever in use at once.
const COVERS_KEPT: usize = 64;

#[cfg(not(test))]
fn with_covers<R>(f: impl FnOnce(&mut Covers) -> R) -> Option<R> {
    static COVERS: Mutex<Option<Covers>> = Mutex::new(None);
    Some(f(COVERS.lock().ok()?.get_or_insert_with(Covers::default)))
}

/// Per test thread, so that one test's evictions do not reach another's entries.
#[cfg(test)]
fn with_covers<R>(f: impl FnOnce(&mut Covers) -> R) -> Option<R> {
    thread_local!(static COVERS: std::cell::RefCell<Covers> = std::cell::RefCell::default());
    Some(COVERS.with(|read| f(&mut read.borrow_mut())))
}

/// Forgets what `covers` read for summaries no longer in use: only those in `live` (made, held,
/// or waiting for their `/clear`) can still be checked.
pub(crate) fn forget_covers_except(live: &[(PathBuf, Stamp)]) {
    with_covers(|read| read.entries.retain(|(file, stamp), _| live.iter().any(|(f, s)| f == file && s == stamp)));
}

/// Whether the complete records in `file` from `from` to `to` are bookkeeping only; `None` while
/// the last one is not complete (or the bytes cannot be read).
fn appended_bookkeeping(file: &std::path::Path, from: u64, to: u64) -> Option<bool> {
    use std::io::{Read as _, Seek as _};
    let mut handle = std::fs::File::open(file).ok()?;
    let mut bytes = Vec::new();
    handle.seek(std::io::SeekFrom::Start(from)).ok()?;
    handle.take(to - from).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != to - from || bytes.last() != Some(&b'\n') {
        return None;
    }
    Some(bytes.split(|&b| b == b'\n').filter(|line| !line.iter().all(u8::is_ascii_whitespace)).all(|line| {
        serde_json::from_slice::<serde_json::Value>(line).is_ok_and(|record| records::leaves_conversation(&record))
    }))
}

/// The hold while the first reading of a transcript is not finished (review F34).
pub(crate) const SCANNING: &str = "Switch is still checking the transcript for background work";

#[derive(Clone, Copy, Debug)]
enum Background {
    Unchecked,
    Scanning,
    Incomplete,
    Clear,
    Open(BackgroundWork),
    Unreadable,
}

impl Background {
    fn carries_in_place(self) -> bool {
        matches!(self, Self::Open(_) | Self::Unreadable)
    }

    fn why(self) -> Option<&'static str> {
        match self {
            Self::Scanning => Some(SCANNING),
            Self::Incomplete => Some("The transcript ends in an incomplete message"),
            Self::Open(BackgroundWork::Agent) => Some("a background subagent is still running"),
            Self::Open(BackgroundWork::Shell) => Some("a background shell is still running"),
            Self::Open(BackgroundWork::Mcp) => Some("an MCP background task is still running"),
            Self::Open(BackgroundWork::Workflow) => Some("a background workflow is still running"),
            Self::Open(BackgroundWork::Task) => Some("a background task is still running"),
            Self::Unreadable => Some("Switch could not verify that background work has ended"),
            _ => None,
        }
    }
}

type BackgroundCursor = Arc<Mutex<Cursor>>;

/// The new transcript reader takes one snapshot after every left transcript has been
/// settled. Until then it retries on poll, including when another worker owns the cursor.
pub(crate) struct MonitorSource(BackgroundCursor);

impl MonitorSource {
    pub(crate) fn settled(&self) -> Option<claude_switch_core::transcript::MonitorCarry> {
        let mut cursor = self.0.try_lock().ok()?;
        let until = Instant::now() + Duration::from_millis(4);
        cursor.settle(&|| Instant::now() >= until).is_none().then(|| cursor.carry.monitors().clone())
    }
}

/// The scan of one attachment. When the tab's process leaves a session for another (`/clear`,
/// `/resume`, an in-place handover), the work it launched keeps running and reports into the
/// next one: the transcripts left behind are read to their end first, oldest first, and what is
/// still open there carries over. The list is flat (a later switch takes over the pending
/// entries) and the worker settles it on every poll, so it stays short.
#[derive(Default)]
pub(crate) struct Cursor {
    watch: Option<BackgroundWatch>,
    partial: Option<(Stamp, Instant)>,
    lefts: VecDeque<Left>,
    /// The open work of the left transcripts read so far.
    carry: BackgroundCarry,
    /// A left transcript could not be read: this attachment cannot be verified.
    uncertain: bool,
}

enum Left {
    /// The previous attachment's cursor, busy in the worker at the switch: taken over later.
    Cursor(BackgroundCursor),
    /// A left transcript. Its watch is opened at the switch, so that a later delete (Switch's
    /// own, after an in-place handover) does not stop it from being read to the end. `ready`:
    /// the watch already started from the work carried before it. `partial`: how far it was read
    /// and since when, while its last record has been seen still being written with no progress.
    Transcript {
        file: PathBuf,
        floor: u64,
        watch: Option<Box<BackgroundWatch>>,
        ready: bool,
        partial: Option<(u64, Instant)>,
    },
}

/// How long a left transcript may end in a record still being written before it counts as lost.
/// Claude Code writes a record at once; one left half written this long was cut off.
const PARTIAL_GRACE: Duration = Duration::from_secs(20);

impl Cursor {
    /// The cursor for a session the same process went on to from `left`.
    fn following(previous: &BackgroundCursor, left: &Attachment) -> Self {
        let mut next = Cursor::default();
        let mut taken = None;
        match previous.try_lock() {
            Ok(mut old) => {
                next.carry = std::mem::take(&mut old.carry);
                next.lefts = std::mem::take(&mut old.lefts);
                // Work from a transcript that was lost may still run and report here too.
                next.uncertain = old.uncertain;
                taken = old.watch.take();
            }
            Err(_) => next.lefts.push_back(Left::Cursor(previous.clone())),
        }
        if let Some(file) = &left.file {
            let taken = taken.filter(|watch| watch.matches(file, left.floor)).map(Box::new);
            let ready = taken.is_some();
            let watch = taken.or_else(|| BackgroundWatch::new(file, left.floor).ok().map(Box::new));
            next.lefts.push_back(Left::Transcript {
                file: file.clone(),
                floor: left.floor,
                watch,
                ready,
                partial: None,
            });
        }
        // The worker settles the list on every poll; only switches faster than that pile up.
        // Beyond the cap the oldest is dropped unread, so this attachment cannot be verified.
        while next.lefts.len() > MAX_LEFTS {
            next.lefts.pop_front();
            next.uncertain = true;
        }
        next
    }

    /// A left entry could not be read to its end: what it launched is unknown and may still run
    /// and report into this session and every later one of the process.
    fn lost_front(&mut self) {
        self.uncertain = true;
        self.lefts.pop_front();
    }

    /// Reads the left transcripts to their end. `Some(Scanning)` while that is not done.
    fn settle(&mut self, yield_now: &dyn Fn() -> bool) -> Option<Background> {
        while let Some(front) = self.lefts.front_mut() {
            match front {
                Left::Cursor(previous) => {
                    let previous = previous.clone();
                    let mut old = match previous.try_lock() {
                        Ok(old) => old,
                        Err(std::sync::TryLockError::WouldBlock) => return Some(Background::Scanning),
                        Err(_) => {
                            self.lost_front();
                            continue;
                        }
                    };
                    self.lefts.pop_front();
                    // It was first in line, so its carry is where this one starts.
                    self.carry = std::mem::take(&mut old.carry);
                    self.uncertain |= old.uncertain;
                    let watch = old.watch.take();
                    if let (Some(watch), Some(Left::Transcript { file, floor, watch: slot, ready, .. })) =
                        (watch, self.lefts.front_mut())
                        && !*ready
                        && watch.matches(file, *floor)
                    {
                        *slot = Some(Box::new(watch));
                        *ready = true;
                    }
                    for left in std::mem::take(&mut old.lefts).into_iter().rev() {
                        self.lefts.push_front(left);
                    }
                }
                Left::Transcript { file, floor, watch, ready, partial } => {
                    if watch.is_none() {
                        *watch = BackgroundWatch::new(file, *floor).ok().map(Box::new);
                    }
                    let Some(watch) = watch else {
                        self.lost_front();
                        continue;
                    };
                    if !std::mem::replace(ready, true) {
                        watch.inherit(self.carry.clone());
                    }
                    let polled = watch.poll(yield_now);
                    if matches!(polled, Ok(BackgroundProgress::Partial)) {
                        // The last record is still being written: read it again on the next poll.
                        // Only one with no progress for the whole grace counts as lost; a record
                        // read further since the last poll (or another one) starts it again.
                        let offset = watch.offset();
                        if partial.is_none_or(|(at, _)| at != offset) {
                            *partial = Some((offset, Instant::now()));
                        }
                        if partial.is_some_and(|(_, since)| since.elapsed() < PARTIAL_GRACE) {
                            return Some(Background::Scanning);
                        }
                    }
                    let read = match polled {
                        Ok(BackgroundProgress::Scanning) => return Some(Background::Scanning),
                        Ok(BackgroundProgress::Ready(_)) => true,
                        // Keep what it read; the rest of that transcript is unknown.
                        Ok(BackgroundProgress::Partial) | Err(_) => false,
                    };
                    self.carry = watch.carry();
                    if read {
                        self.lefts.pop_front();
                    } else {
                        self.lost_front();
                    }
                }
            }
        }
        None
    }
}

/// The most left transcripts an attachment keeps pending (each holds an open file).
const MAX_LEFTS: usize = 4;

/// Settles the left transcripts only, on every poll and whatever the tab's mode, so their files
/// close soon and a due scan finds them read.
fn settle_background(cursor: &BackgroundCursor, yield_now: &dyn Fn() -> bool) {
    if let Ok(mut cursor) = cursor.lock() {
        cursor.settle(yield_now);
    }
}

fn scan_background(
    cursor: &BackgroundCursor,
    file: &std::path::Path,
    floor: u64,
    yield_now: &dyn Fn() -> bool,
) -> Background {
    let Ok(mut cursor) = cursor.lock() else { return Background::Unreadable };
    scan_locked(&mut cursor, file, floor, yield_now)
}

fn scan_locked(cursor: &mut Cursor, file: &std::path::Path, floor: u64, yield_now: &dyn Fn() -> bool) -> Background {
    if let Some(scanning) = cursor.settle(yield_now) {
        return scanning;
    }
    if cursor.watch.as_ref().is_none_or(|watch| !watch.matches(file, floor)) {
        let Ok(watch) = BackgroundWatch::carrying(file, floor, cursor.carry.clone()) else {
            return Background::Unreadable;
        };
        cursor.watch = Some(watch);
        cursor.partial = None;
    }
    let polled = cursor.watch.as_mut().unwrap().poll(yield_now);
    if matches!(polled, Ok(BackgroundProgress::Partial)) {
        let Some(mark) = stamp(file) else { return Background::Unreadable };
        match cursor.partial {
            Some((was, since)) if was == mark => {
                if since.elapsed() >= PARTIAL_GRACE {
                    return Background::Incomplete;
                }
            }
            _ => cursor.partial = Some((mark, Instant::now())),
        }
    } else {
        cursor.partial = None;
    }
    match polled {
        Err(_) => Background::Unreadable,
        // The current transcript's last record is still being written: checked again next scan.
        Ok(BackgroundProgress::Scanning | BackgroundProgress::Partial) => Background::Scanning,
        Ok(_) if cursor.uncertain => Background::Unreadable,
        Ok(BackgroundProgress::Ready(Some(work))) => Background::Open(work),
        Ok(BackgroundProgress::Ready(None)) => Background::Clear,
    }
}

/// The session a tab's process is attached to: where its background scan starts (`floor`), where
/// rollover markers start counting (`marker_floor`, advanced after in-place `/compact` without
/// hiding background jobs launched before it), and its transcript once verified (what a later
/// switch carries from).
struct Attachment {
    session: String,
    floor: u64,
    marker_floor: u64,
    file: Option<PathBuf>,
}

struct Waiting {
    session: String,
    work: Background,
    until: Instant,
    paused: bool,
}

/// The transcript scan found no open work, yet an agent of the tab waits on its own background
/// work (`Model::agent_holds`): a new process's handover waits for it as for a running agent. It
/// only ever turns `Clear` into `Open`, never the other way, and leaves an in-place handover (whose
/// process goes on and receives the reports) as it was: it can delay a handover, never start one.
fn with_waiting_agents(tab: &crate::tabs::Tab, background: Background, in_place: bool) -> Background {
    match background {
        Background::Clear if !in_place && tab.pane.as_ref().is_some_and(crate::view::chat::goal::agents_running) => {
            Background::Open(BackgroundWork::Agent)
        }
        other => other,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BackgroundGate {
    Clear,
    Wait,
    Paused(&'static str),
}

/// The context a cancelled automatic handover waits for: [`rollover::REGROW`] above `base`, but
/// never past halfway from the threshold `at` to the window, so it is always reached before the
/// window is full (review of M1), unless it was cancelled past that.
fn regrow_level(base: u64, window: u64, at: u64) -> u64 {
    let cap = at.max(at + window.saturating_sub(at) / 2);
    // Already past that level when it was cancelled: still only once it grew.
    let target = base.saturating_add(rollover::REGROW).min(cap.max(base.saturating_add(rollover::REGROW / 5)));
    // If the window is nearly full, require half the remaining room. There
    // must still be growth, even when Claude reported more than its window.
    if base < window { target.min(base + (window - base).div_ceil(2)) } else { target }
}

impl TabAuto {
    /// Whether a sample of `session` at `context` may be decided on: always, unless an automatic
    /// handover of it was cancelled and the context has not yet reached [`regrow_level`] above
    /// the lowest sample since the cancel (the base; review M1). The gate goes once passed, or
    /// when the context fell well below the base (compacted): the normal threshold applies then.
    pub(crate) fn regrown(&mut self, session: &str, context: u64, (window, at): (u64, u64)) -> bool {
        let Some((of, base)) = &mut self.regrow else { return true };
        if !of.eq_ignore_ascii_case(session) {
            self.regrow = None;
            return true;
        }
        let base = base.get_or_insert(context);
        if context.saturating_add(rollover::REGROW) < *base {
            self.regrow = None;
            return true;
        }
        *base = (*base).min(context);
        if context >= regrow_level(*base, window, at) {
            self.regrow = None;
            return true;
        }
        false
    }

    /// [`Self::regrown`] without changing anything, for the goal's checks: true while the
    /// watcher would skip this sample (the tab is not about to hand over then).
    pub(crate) fn held_by_regrow(&self, session: &str, context: u64, (window, at): (u64, u64)) -> bool {
        match &self.regrow {
            Some((of, base)) if of.eq_ignore_ascii_case(session) => match base {
                None => true,
                Some(base) if context.saturating_add(rollover::REGROW) < *base => false,
                Some(base) => context < regrow_level((*base).min(context), window, at),
            },
            _ => false,
        }
    }

    fn receive_note(&mut self, sample: &Sample, note: Option<String>, now: Instant) {
        // One note per handover: a short one that only says what changed goes under the one it
        // adds to.
        let note = match (&self.note, note) {
            (Some(Note::Ready { session, note: Some(was), .. }), Some(new)) if *session == sample.session => {
                Some(rollover::add_note(was, &new))
            }
            (_, note) => note,
        };
        self.note = Some(Note::received(self.note.as_ref(), sample, note, now));
        self.note_turn = sample.answer_at;
    }

    fn has_note(&self, session: &str) -> bool {
        matches!(&self.note, Some(Note::Ready { session: of, note: Some(_), .. }) if of == session)
    }
    /// This tab's handover point: its own override if set, else the global setting.
    pub fn effective_point(&self, global: HardPoint) -> HardPoint {
        self.point.unwrap_or(global)
    }

    /// This tab's "Where it continues" choice: its own override if set, else the global setting.
    pub fn effective_continue_in(&self, global: ContinueIn) -> ContinueIn {
        self.continue_in.unwrap_or(global)
    }

    /// Sets or clears (`None` = use the setting) this tab's handover point override.
    /// Re-arms polling and window hints so the new threshold takes effect immediately.
    pub fn set_point(&mut self, point: Option<HardPoint>) {
        if self.point != point {
            self.point = point;
            self.stamp = None;
            self.told = None;
            self.small_told = false;
        }
    }

    /// Sets or clears (`None` = use the setting) this tab's "Where it continues" override.
    /// Does not reset in-flight handover or hint state; callers that change the tab's effective
    /// destination invoke `AppState::on_tab_destination_changed`.
    pub fn set_continue_in(&mut self, continue_in: Option<ContinueIn>) {
        self.continue_in = continue_in;
    }

    /// Re-arms polling and hook state after the tab's effective destination changed.
    /// Resets `forced` alongside removing the Force hook file so a hard-limit turn is still
    /// stopped on the next poll if it remains over the limit.
    pub(crate) fn on_destination_changed(&mut self) {
        self.stamp = None;
        self.told = None;
        self.hook_ask = None;
        self.forced = None;
        self.kept = None;
        self.background = None;
        self.blocked = None;
        self.late_compact = None;
    }

    #[cfg(test)]
    pub(crate) fn set_stamp_and_told_for_test(&mut self, session: &str, size: u64, stage: u8) {
        self.stamp = Some(Stamp::covered_to(size));
        self.told = Some((session.to_owned(), stage));
    }

    #[cfg(test)]
    pub(crate) fn has_stamp_for_test(&self) -> bool {
        self.stamp.is_some()
    }

    #[cfg(test)]
    pub(crate) fn told_stage_for_test(&self) -> Option<u8> {
        self.told.as_ref().map(|(_, s)| *s)
    }

    /// Re-arms the watcher for the same session after an in-place `/compact` finishes.
    /// Advances only `marker_floor` so earlier rollover markers are ignored while pre-compact
    /// background jobs remain tracked by `floor` / `background_cursor`.
    pub(crate) fn rearm_after_compact(&mut self, session: &str, floor: u64, post_context: Option<u64>) {
        if self.done.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(session)) {
            self.done = None;
        }
        self.stamp = None;
        self.background = None;
        self.blocked = None;
        self.told = None;
        self.hook_ask = None;
        self.forced = None;
        self.note = None;
        self.note_turn = None;
        self.late_compact = None;
        if let Some(at) = self.attachment.as_mut().filter(|at| at.session.eq_ignore_ascii_case(session)) {
            at.marker_floor = at.marker_floor.max(floor);
        }
        self.chain.rearm_same_session(session, post_context);
        self.regrow = Some((session.to_owned(), post_context));
    }

    /// The state for a new Claude Code process in the same tab (a sleeping tab woken): all of
    /// it fresh, except what is told once per tab and the per-tab handover overrides, which
    /// stay (verification V1-N5, 2026-12-01: the small-window notice came again at every wake).
    pub(crate) fn relaunched(&self, managed: bool, hooks: bool) -> TabAuto {
        TabAuto {
            managed,
            point: self.point,
            continue_in: self.continue_in,
            hooks,
            small_told: self.small_told,
            unwatched_told: self.unwatched_told,
            ..Default::default()
        }
    }

    /// Takes the cached decided sample for `session`, if it belongs to `session`.
    pub(crate) fn take_decided(&mut self, session: &str) -> Option<Decided> {
        self.decided.take().filter(|d| d.session.eq_ignore_ascii_case(session))
    }

    /// The same incremental journal as automatic handover. On the UI thread a busy
    /// worker or an unfinished scan means wait, never assume the process is clear.
    pub(crate) fn goal_background(&self, file: Option<&std::path::Path>, awaiting: bool) -> Option<&'static str> {
        let until = Instant::now() + Duration::from_millis(4);
        let yield_now = || Instant::now() >= until;
        let Ok(mut cursor) = self.background_cursor.try_lock() else { return Background::Scanning.why() };
        if let Some(file) = file {
            let floor = self.attachment.as_ref().map_or(0, |a| a.floor);
            return scan_locked(&mut cursor, file, floor, &yield_now).why();
        }
        if awaiting {
            if let Some(state) = cursor.settle(&yield_now) {
                return state.why();
            }
            if cursor.uncertain {
                return Background::Unreadable.why();
            }
            return cursor.carry.open().and_then(|work| Background::Open(work).why());
        }
        None
    }
    /// Attaches the tab to `session`, with its verified transcript `file` once known. `follows`:
    /// the same process went on from the attached session (`/clear`, `/resume`, an in-place
    /// handover), so the work it launched there carries into this attachment.
    pub(crate) fn attach(
        &mut self,
        session: &str,
        floor: impl FnOnce() -> u64,
        file: Option<&std::path::Path>,
        follows: bool,
    ) -> Option<MonitorSource> {
        if let Some(at) = self.attachment.as_mut().filter(|at| at.session == session) {
            if let Some(file) = file {
                at.file = Some(file.to_owned());
            }
            return None;
        }
        let inherits = follows && self.attachment.is_some();
        let cursor = match &self.attachment {
            Some(left) if follows => Cursor::following(&self.background_cursor, left),
            _ => Cursor::default(),
        };
        let file = file.map(ToOwned::to_owned);
        let floor = floor();
        self.attachment = Some(Attachment { session: session.to_owned(), floor, marker_floor: floor, file });
        self.attachment_epoch = self.attachment_epoch.wrapping_add(1);
        self.stamp = None;
        self.background = None;
        if matches!(&self.note, Some(Note::Ready { session: of, .. }) if of != session) {
            self.note = None;
            self.note_turn = None;
        }
        // An in-flight poll for the session we left must not update the new cursor.
        self.background_cursor = Arc::new(Mutex::new(cursor));
        inherits.then(|| MonitorSource(self.background_cursor.clone()))
    }

    /// Left transcripts still to be read (a busy cursor is the worker's, already on it).
    fn settling(&self) -> bool {
        self.background_cursor.try_lock().is_ok_and(|cursor| !cursor.lefts.is_empty())
    }

    /// The left transcripts still to be read, for tests.
    #[cfg(test)]
    pub(crate) fn carries_from(&self) -> Vec<PathBuf> {
        let cursor = self.background_cursor.lock().unwrap();
        cursor
            .lefts
            .iter()
            .filter_map(|left| match left {
                Left::Transcript { file, .. } => Some(file.clone()),
                Left::Cursor(_) => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn in_place_background_ready(&mut self, session: &str, file: &std::path::Path, now: Instant) -> bool {
        let work = scan_background(&self.background_cursor, file, self.floor(session), &|| false);
        self.wait_for_background(session, work, true, now) == BackgroundGate::Clear
    }

    /// Read the session's transcript again at the next poll, also when it did not change.
    pub(crate) fn stamp_again(&mut self) {
        self.stamp = None;
    }

    fn floor(&self, session: &str) -> u64 {
        self.attachment.as_ref().filter(|at| at.session == session).map_or(0, |at| at.floor)
    }

    fn marker_floor(&self, session: &str) -> u64 {
        self.attachment.as_ref().filter(|at| at.session == session).map_or(0, |at| at.marker_floor)
    }

    /// What the tab's mark says about an automatic handover of `session` that waits: for open
    /// background work (`background_status`), or for something only the tab shows (`blocked`).
    pub fn waiting_status(&self, session: Option<&str>) -> Option<(&'static str, &'static str)> {
        self.background_status(session)
            .or_else(|| {
                let (of, why) = self.blocked.as_ref()?;
                session.is_some_and(|s| s.eq_ignore_ascii_case(of)).then_some(("Automatic handover waiting", *why))
            })
            .or_else(|| self.landing_status(session))
    }

    pub fn background_status(&self, session: Option<&str>) -> Option<(&'static str, &'static str)> {
        self.background.as_ref().filter(|w| Some(w.session.as_str()) == session).and_then(|w| {
            Some((if w.paused { "Automatic handover paused" } else { "Automatic handover waiting" }, w.work.why()?))
        })
    }

    /// Never age a task into "finished". At the deadline tell the user once, then keep watching
    /// for a change without repeatedly checking an unchanged transcript or consuming the handover.
    fn wait_for_background(
        &mut self,
        session: &str,
        background: Background,
        same_process: bool,
        now: Instant,
    ) -> BackgroundGate {
        if matches!(background, Background::Unchecked) {
            self.stamp = None;
            return BackgroundGate::Wait;
        }
        if matches!(background, Background::Scanning) {
            self.stamp = None;
        }
        let jobs_may_report = same_process && background.carries_in_place();
        let Some(why) = background.why().filter(|_| !jobs_may_report) else {
            self.background = None;
            return BackgroundGate::Clear;
        };
        if self.background_status(Some(session)).is_none() {
            self.background = Some(Waiting {
                session: session.to_owned(),
                work: background,
                until: now + BACKGROUND_WAIT,
                paused: false,
            });
        }
        let waiting = self.background.as_mut().unwrap();
        waiting.work = background;
        if now >= waiting.until && !std::mem::replace(&mut waiting.paused, true) {
            BackgroundGate::Paused(why)
        } else {
            BackgroundGate::Wait
        }
    }
}

#[derive(Debug)]
struct Sample {
    tab: u64,
    session: String,
    stamp: Stamp,
    context: u64,
    model: Option<String>,
    ended: bool,
    background: Background,
    note_received: bool,
    attachment_epoch: u64,
    /// Agent mode only: the ended turn's final text, and where the latest turn started.
    answer: Option<String>,
    answer_at: Option<u64>,
    turn: Option<u64>,
    /// Agent mode only: where the latest user prompt is recorded.
    prompt: Option<u64>,
    /// Agent mode only: that final text came after a Stop hook's feedback in the same turn (the
    /// answer to a blocking Stop hook, such as the rollover's ask).
    hook_answered: bool,
    /// Agent mode only: read as running only because a Stop hook's feedback is the latest record
    /// (looked at again at each poll, as it may never be followed: see [`SENT_BACK_WAIT`]).
    sent_back: bool,
    /// The summary kept on disk ([`landing::kept`]); `None` when it was not looked for.
    summary: Option<std::io::Result<Option<(compact::Finished, bool)>>>,
}

/// Whether the model runs with a 1M window without a `[1m]` suffix (Claude Code's model docs:
/// Fable, Sonnet 5 and later, Haiku 5.5 and later, Opus 4.7 and later).
fn long_by_default(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    if model.contains("fable") {
        return true;
    }
    let version = |family: &str| -> Option<(u32, u32)> {
        let rest = model.split_once(&format!("{family}-"))?.1;
        let mut parts = rest.split(['-', '.', '[']).map(|p| p.parse::<u32>().ok());
        let major = parts.next()??;
        // A date-like tail (20250929) is not a minor version.
        let minor = parts.next().flatten().filter(|m| *m < 100).unwrap_or(0);
        Some((major, minor))
    };
    version("sonnet").is_some_and(|v| v.0 >= 5)
        || version("haiku").is_some_and(|v| v >= (5, 5))
        || version("opus").is_some_and(|v| v >= (4, 7))
}

/// The auto-compact window: a configured one, else [`AUTO_WINDOW`] for long-by-default models
/// (`CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` keeps theirs at 1M), else the model's context window (1M for
/// `[1m]` models; 200K with 1M context turned off; 1M once the context is past the ordinary
/// window, which it otherwise cannot be).
pub fn window(model: Option<&str>, context: u64, limits: &Limits) -> u64 {
    compaction_window(model, context, limits).max(context).min(LONG_WINDOW)
}

/// [`window`] as it is set or by default. A context past it (compaction is off in these tabs) does
/// not raise it: the point and the hard limit would move on with the turn that runs past them.
fn compaction_window(model: Option<&str>, context: u64, limits: &Limits) -> u64 {
    let long = model.is_some_and(|m| m.to_ascii_lowercase().contains("[1m]") || long_by_default(m));
    // A transcript can omit the [1m] opt-in. The guess is only for unconfigured windows.
    let cap = if limits.no_long && context <= WINDOW { WINDOW } else { LONG_WINDOW };
    let model_window = if long || context > WINDOW { cap } else { WINDOW };
    let auto = (limits.percent.is_none() && model.is_some_and(long_by_default)).then_some(AUTO_WINDOW);
    let set = limits.window.filter(|&w| w >= MIN_COMPACT_WINDOW).or(auto);
    set.map_or(model_window, |w| w.min(cap))
}

/// The model's whole context window: 1M for `[1m]` and long-by-default models (unless 1M context
/// is turned off and the context is within the ordinary window), else 200K, and 1M once the
/// context is past 200K. Claude Code's compaction window (`autoCompactWindow`) plays no part:
/// the owner's percentage counts from this (owner, 2026-12-01, "make it simple": 40 % of the
/// 400K compaction window, 160K, was too early and said nowhere).
///
/// A configured compaction window above 200K is the same evidence [`window`] takes: Claude Code
/// can compact there only with a long context, so a transcript whose model omits `[1m]` (Sonnet
/// 4.6 with a 400K `autoCompactWindow`, say) counts from 1M, not 200K (review of 48f632d).
pub fn model_window(model: Option<&str>, context: u64, limits: &Limits) -> u64 {
    let long = model.is_some_and(|m| m.to_ascii_lowercase().contains("[1m]") || long_by_default(m));
    let configured_long = limits.window.is_some_and(|w| w > WINDOW);
    let cap = if limits.no_long && context <= WINDOW { WINDOW } else { LONG_WINDOW };
    if long || configured_long || context > WINDOW { cap } else { WINDOW }
}

/// The scale the hard point is shown against and the point on it: a token count ([`HardPoint`],
/// the default) or a percentage of the model's whole context ([`model_window`]), or Claude Code's
/// own point on its compaction window ([`window`], [`threshold`]). A token count is capped at
/// Claude Code's share of the model's window, which a smaller model would never reach.
pub fn point(model: Option<&str>, context: u64, limits: &Limits, set: HardPoint) -> (u64, u64) {
    match set {
        HardPoint::Tokens(tokens) => {
            let window = model_window(model, context, limits);
            (window, tokens.min(window * u64::from(CLAUDE_PERCENT) / 100))
        }
        HardPoint::Percent(p) => {
            let window = model_window(model, context, limits);
            (window, window * u64::from(p) / 100)
        }
        HardPoint::Claude => {
            let at = threshold(compaction_window(model, context, limits), None, limits.percent);
            (window(model, context, limits), at)
        }
    }
}

/// The token counts offered in Settings › Handovers › "Hand over at" and the per-tab menu.
pub(crate) const TOKEN_STEPS: [u64; 10] =
    [150_000, 200_000, 250_000, 300_000, 400_000, 500_000, 600_000, 700_000, 800_000, 1_000_000];
/// The percentages of the model's context offered in Settings › Handovers and the per-tab menu.
pub(crate) const AUTO_STEPS: [u8; 6] = [25, 30, 40, 50, 60, 70];

/// The handover point choices: token counts, percentages of the model's context, then Claude
/// Code's own point; any extra saved point not among them is inserted in order.
pub(crate) fn point_choices(extras: impl IntoIterator<Item = HardPoint>) -> Vec<HardPoint> {
    let mut steps: Vec<_> = TOKEN_STEPS
        .map(HardPoint::Tokens)
        .into_iter()
        .chain(AUTO_STEPS.map(HardPoint::Percent))
        .chain([HardPoint::Claude])
        .collect();
    for saved in extras {
        if !steps.contains(&saved) {
            let at = steps
                .iter()
                .position(|step| match (step, saved) {
                    (HardPoint::Tokens(a), HardPoint::Tokens(b)) => *a > b,
                    (HardPoint::Percent(a), HardPoint::Percent(b)) => *a > b,
                    (HardPoint::Percent(_) | HardPoint::Claude, HardPoint::Tokens(_)) => true,
                    (HardPoint::Claude, HardPoint::Percent(_)) => true,
                    _ => false,
                })
                .unwrap_or(steps.len());
            steps.insert(at, saved);
        }
    }
    steps
}

/// Full label for a handover point choice in Settings › Handovers.
pub(crate) fn point_choice_label(point: HardPoint) -> String {
    match point {
        HardPoint::Tokens(t) => format!("{} tokens", tokens_label(t)),
        HardPoint::Percent(p) => format!("{p}% of the tab's model context"),
        HardPoint::Claude => "Just before Claude Code would compact".to_owned(),
    }
}

/// Short label for a handover point in compact places (chips, hints, tooltips): "400K", "40%",
/// "Claude".
pub(crate) fn point_short_label(point: HardPoint) -> String {
    match point {
        HardPoint::Tokens(t) => tokens_label(t),
        HardPoint::Percent(p) => format!("{p}%"),
        HardPoint::Claude => "Claude".to_owned(),
    }
}

/// A token count as the settings and notices say it: 400K, 1M, 1.5M.
pub fn tokens_label(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(100_000) {
        let tenths = tokens / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else {
        format!("{}K", (tokens + 500) / 1000)
    }
}

/// A model as people say it: `claude-opus-5-5` is Opus 5.5, `claude-sonnet-4-6[1m]` Sonnet 4.6.
pub fn model_label(model: &str) -> String {
    let key = model_key(model);
    let Some(rest) = key.strip_prefix("claude-") else { return model.to_owned() };
    let mut parts = rest.split('-');
    let Some(family) = parts.next().filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_alphabetic())) else {
        return model.to_owned();
    };
    let version: Vec<&str> = parts.take_while(|p| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit())).collect();
    let mut name = family[..1].to_ascii_uppercase() + &family[1..];
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.join("."));
    }
    name
}

/// What a percentage in a notice counts from.
pub fn scale_words(set: HardPoint) -> &'static str {
    match set {
        HardPoint::Claude => "of Claude Code's compaction window",
        _ => "of the model's context",
    }
}

/// "set 40% of Opus 5.5's 1M = 400K": the hard point as the log and the notices name it, with
/// the setting that decided it.
pub fn point_label(model: Option<&str>, window: u64, at: u64, set: HardPoint) -> String {
    let of_model = || model.map_or_else(|| "the model's".to_owned(), |m| format!("{}'s", model_label(m)));
    match set {
        HardPoint::Tokens(tokens) if tokens > at => format!(
            "set {}, capped at {} of {} {}",
            tokens_label(tokens),
            tokens_label(at),
            of_model(),
            tokens_label(window)
        ),
        HardPoint::Tokens(_) => format!("set {} of {} {}", tokens_label(at), of_model(), tokens_label(window)),
        HardPoint::Percent(p) => format!("set {p}% of {} {} = {}", of_model(), tokens_label(window), tokens_label(at)),
        HardPoint::Claude => format!("Claude Code's point, {} of {}", tokens_label(at), tokens_label(window)),
    }
}

/// The context size that triggers a handover: the owner's percentage, else Claude Code's own
/// point (its percentage override only lowers it, as in Claude Code).
pub fn threshold(window: u64, set: Option<u8>, claude_override: Option<u8>) -> u64 {
    let share = |percent: u8| window * u64::from(percent) / 100;
    if let Some(set) = set {
        return share(set);
    }
    let claude = claude_override.filter(|p| (1..=100).contains(p)).map_or(CLAUDE_PERCENT, |p| p.min(CLAUDE_PERCENT));
    share(claude).min(window.saturating_sub(COMPACT_ROOM))
}

/// What Claude Code is told about compaction for an account, as far as Switch can read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub percent: Option<u8>,
    pub window: Option<u64>,
    pub no_long: bool,
}

fn tokens(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let (digits, scale) = match text.strip_suffix('k') {
        Some(d) => (d, 1_000),
        None => text.strip_suffix('m').map_or((text.as_str(), 1), |d| (d, 1_000_000)),
    };
    let n = digits.trim().parse::<f64>().ok()? * f64::from(scale);
    (n >= 1.0 && n.round() <= 9_007_199_254_740_991.0).then(|| (n.round() as u64).max(MIN_COMPACT_WINDOW))
}

/// Claude Code 2.1.332's boolean env parser: lowercase and JavaScript `trim()`, then an allowlist.
fn env_enabled(text: &str) -> bool {
    let text = text.trim_matches(|c: char| c == '\u{feff}' || c != '\u{85}' && c.is_whitespace());
    ["1", "true", "yes", "on"].iter().any(|value| text.eq_ignore_ascii_case(value))
}

/// Claude Code compares canonical identities, not a substring of the settings key. Normalize
/// the model spellings visible in transcripts without guessing aliases that depend on provider
/// or account routing.
fn model_key(model: &str) -> String {
    use regex_automata::meta::Regex;
    use std::sync::LazyLock;

    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:[a-z-]+\.)?anthropic\.)?",
            r"(claude-(?:(?:opus|sonnet|haiku|fable|mythos)-\d{1,2}(?:[-.]\d{1,2})?",
            r"|3-(?:[57]-)?(?:opus|sonnet|haiku)))",
            r"(?:-fast|-latest)?(?:-v\d{1,3}@\d{8}|[-@]\d{8})?(?:-v\d{1,3}(?::\d{1,3})?)?$",
        ))
        .expect("canonical Claude model spelling")
    });
    let model = model.to_ascii_lowercase();
    let model = model.strip_suffix("[1m]").unwrap_or(&model);
    let plain = model.rsplit('/').next().unwrap_or(model);
    let mut found = ID.create_captures();
    ID.captures(plain, &mut found);
    let Some(span) = found.get_group(1) else { return model.to_owned() };
    match &plain[span] {
        "claude-opus-4" => "claude-opus-4-0".to_owned(),
        "claude-sonnet-4" => "claude-sonnet-4-0".to_owned(),
        base => base.replace('.', "-"),
    }
}

/// Claude Code's settings key resolves aliases before canonicalizing. We can see the account's
/// default-model env overrides and the built-ins on the Anthropic API (2.1.354 and later), not
/// live provider routing.
fn alias_key(model: &str, var: &impl Fn(&str) -> Option<String>) -> String {
    let normalized = model.trim().to_ascii_lowercase();
    let alias = normalized.strip_suffix("[1m]").unwrap_or(&normalized);
    let (env, default) = match alias {
        "opus" | "best" => ("ANTHROPIC_DEFAULT_OPUS_MODEL", "claude-opus-5-6"),
        "sonnet" | "opusplan" => ("ANTHROPIC_DEFAULT_SONNET_MODEL", "claude-sonnet-5-6"),
        "haiku" => ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "claude-haiku-5-5"),
        "fable" => ("ANTHROPIC_DEFAULT_FABLE_MODEL", "claude-fable-5-2"),
        _ => return model_key(model),
    };
    model_key(var(env).as_deref().unwrap_or(default))
}

fn settings_window(
    settings: &serde_json::Value,
    model: Option<&str>,
    var: &impl Fn(&str) -> Option<String>,
) -> Option<u64> {
    // The bundle's settings schema discards sub-minimum values (unlike the env parser).
    let usable = |v: &serde_json::Value| {
        let n = v.as_f64()?;
        (n.fract() == 0.0 && (MIN_COMPACT_WINDOW as f64..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
    };
    let per_model = model.and_then(|model| {
        let map = settings["modelSettings"].as_object()?;
        let window = |entry: &serde_json::Value| match &entry["autoCompactWindow"] {
            v if v.as_str() == Some("auto") => Some(None),
            v => usable(v).map(Some),
        };
        let key = alias_key(model, var);
        // Prefer a literal transcript ID before the canonical key and other matching spellings.
        map.get(model)
            .and_then(window)
            .or_else(|| map.get(&key).and_then(window))
            .or_else(|| map.iter().filter(|(name, _)| alias_key(name, var) == key).find_map(|(_, entry)| window(entry)))
    });
    // Per-model "auto" deliberately masks the account's top-level window.
    per_model.unwrap_or_else(|| usable(&settings["autoCompactWindow"]))
}

/// `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and
/// `CLAUDE_CODE_DISABLE_1M_CONTEXT` from the account's `settings.json` `env` or Switch's own
/// environment (which its launches inherit), then per-model and top-level `autoCompactWindow`
/// in that file. A per-session `/autocompact` or `--autocompact` is not visible to Switch.
pub fn account_limits(cli_dir: &std::path::Path, model: Option<&str>) -> Limits {
    limits_in(&read_account_settings(cli_dir), model)
}

/// [`account_limits`] from the account's settings as read.
fn limits_in(settings: &serde_json::Value, model: Option<&str>) -> Limits {
    let var = |name: &str| settings["env"][name].as_str().map(str::to_owned).or_else(|| std::env::var(name).ok());
    Limits {
        percent: var("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE")
            .and_then(|p| p.trim().parse::<u8>().ok())
            .filter(|p| (1..=100).contains(p)),
        window: var("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
            .as_deref()
            .and_then(tokens)
            .or_else(|| settings_window(settings, model, &var)),
        no_long: var("CLAUDE_CODE_DISABLE_1M_CONTEXT").as_deref().is_some_and(env_enabled),
    }
}

/// One line per handover started, whatever started it, in `handover-starts.log` beside
/// config.json: when, how (`automatic`, `automatic, asks first`, `dialog`, `command`, `background
/// command`, with "from Claude Code" when the command ran in a Claude Code shell, as the plugin's
/// skill and Chat's Handover chip do), which session, the context the transcript holds now
/// against its window and threshold, and whether its turn had ended. Handover files do not say
/// what made them, and early handovers were reported that the automatic path cannot make (owner,
/// 2026-12-01). The log is started again once it passes 256 KiB. Nothing of the conversation is
/// written.
pub(crate) fn log_handover(
    roots: &Roots,
    how: &str,
    session: &Session,
    cli_dir: Option<&std::path::Path>,
    set: HardPoint,
) {
    write_start_log(roots, &handover_line(how, &session.id, read(&session.file), cli_dir, set));
}

/// The numbers of the sample an automatic start was decided on, for its line in the start log:
/// read again at log time they would show a later, correct state, not the one that fired (F25).
#[derive(Clone, Debug)]
pub(crate) struct Decided {
    background_wait: Option<Duration>,
    session: String,
    context: u64,
    window: u64,
    at: u64,
    ended: bool,
    model: Option<String>,
    /// The context was at the hard limit.
    hard: bool,
}

/// An automatic start's line, with the numbers it was decided on.
pub(crate) fn log_decided(roots: &Roots, how: &str, decided: &Decided, set: HardPoint) {
    write_start_log(roots, &decided_line(how, decided, set));
}

fn decided_line(how: &str, d: &Decided, set: HardPoint) -> String {
    let label = point_label(d.model.as_deref(), d.window, d.at, set);
    let percent = d.context * 100 / d.window.max(1);
    let turn = if d.ended { "ended" } else { "running" };
    format!(
        "{how} session={} context={} ({percent}% of {}) threshold={} ({label}) turn={turn} model={}",
        d.session,
        d.context,
        d.window,
        d.at,
        d.model.as_deref().unwrap_or("unknown")
    )
}

fn write_start_log(roots: &Roots, line: &str) {
    use std::io::Write;
    let Some(dir) = roots.config_file().parent().map(std::path::Path::to_owned) else { return };
    let path = dir.join("handover-starts.log");
    let fresh = std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024);
    let file = std::fs::OpenOptions::new().create(true).append(!fresh).write(true).truncate(fresh).open(&path);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut file) = file {
        let _ = writeln!(file, "{secs} {line}");
    }
}

fn handover_line(
    how: &str,
    session: &str,
    sample: Option<(u64, Option<String>, bool)>,
    cli_dir: Option<&std::path::Path>,
    set: HardPoint,
) -> String {
    let Some((context, model, ended)) = sample else {
        let label = match set {
            HardPoint::Tokens(t) => tokens_label(t),
            HardPoint::Percent(p) => format!("{p}%"),
            HardPoint::Claude => "Claude Code's point".to_owned(),
        };
        return format!("{how} session={session} context=unread threshold={label}");
    };
    let limits = cli_dir.map(|dir| account_limits(dir, model.as_deref())).unwrap_or_default();
    let (window, at) = point(model.as_deref(), context, &limits, set);
    decided_line(
        how,
        &Decided { session: session.to_owned(), context, window, at, ended, model, background_wait: None, hard: false },
        set,
    )
}

/// Whether this sample calls for a handover now.
/// Only tabs started with compaction off are sampled, so this holds whatever the setting is now:
/// such a tab has nothing else to keep its context in bounds (Off then asks, as Ask first).
/// What is due for this sample (`rollover::decide`); in the fixed mode the threshold alone.
#[cfg(test)]
fn decision(
    sample: &Sample,
    prefs: &compact::Preferences,
    limits: &Limits,
    chain: &rollover::Chain,
    now: Instant,
) -> rollover::Decision {
    decision_for(sample, prefs.trigger, prefs.auto_point, limits, chain, now)
}

fn decision_for(
    sample: &Sample,
    trigger: rollover::Mode,
    set: HardPoint,
    limits: &Limits,
    chain: &rollover::Chain,
    now: Instant,
) -> rollover::Decision {
    let band = sample_band_for(sample, set, limits);
    let facts = rollover::Facts {
        // A window too small for the band runs the fixed rule (owner, 2026-12-01).
        mode: rollover::effective(trigger, &band),
        session: &sample.session,
        context: sample.context,
        band,
        ended: sample.ended,
        text: sample.answer.as_deref(),
        note_received: sample.note_received,
    };
    rollover::decide(&facts, chain, now)
}

#[cfg(test)]
fn sample_band(sample: &Sample, prefs: &compact::Preferences, limits: &Limits) -> rollover::Band {
    sample_band_for(sample, prefs.auto_point, limits)
}

fn sample_band_for(sample: &Sample, set: HardPoint, limits: &Limits) -> rollover::Band {
    band_for(sample.model.as_deref(), sample.context, set, limits)
}

/// The points for a context of `model`: for the watcher and for a goal's look alike.
fn band_for(model: Option<&str>, context: u64, set: HardPoint, limits: &Limits) -> rollover::Band {
    let (window, at) = point(model, context, limits, set);
    let mut band = rollover::band(window, at);
    if set == HardPoint::Claude {
        // Claude Code's own compaction is off in these tabs: past its point there is room up to
        // the model's window, not only up to the compaction window.
        band.force = rollover::band(model_window(model, context, limits), at).force;
    }
    band
}

/// The hints a tab started with the rollover hooks gets from this sample: the line at the window
/// and again at the threshold, the Stop hook's ask for the note while a turn runs past the
/// threshold, and the force at the hard limit; each once per session. A toast when it forces.
///
/// The ask and the force only where the rollover runs by itself (`automatic`): asking first
/// opens the dialog, and an agent told to stop would have stopped for nothing (review F65). The
/// window line waits until a session that followed a rollover has grown (`rollover::Chain`), as
/// its marker does (F63). Never a force while the note is asked for or written: that turn is the
/// note (F3); and a force no tool call took is taken back once the turn ended, so it does not
/// stop the next one.
fn leave_hints(
    tab: &mut crate::tabs::Tab,
    sample: &Sample,
    band: &rollover::Band,
    decided: &rollover::Decision,
    (dir, automatic, new_tab, compact_in_place): (&std::path::Path, bool, bool, bool),
) -> Option<String> {
    use crate::rollover_hook::{forget, leave, withdraw};
    use rollover::Hint;
    let session = sample.session.as_str();
    let auto = &mut tab.auto;
    if auto.hints_of.as_deref() != Some(session) {
        // The first look at this session in this tab: whatever an earlier process left for it
        // (a tab closed or put to sleep with a hint waiting) is stale (review F67).
        forget(dir, session);
        auto.hints_of = Some(session.to_owned());
    }
    if !auto.chain.may_continue(session, Instant::now()) {
        forget(dir, session);
        auto.hook_ask = None;
        auto.forced = None;
        auto.told = None;
        return None;
    }
    let stage = if sample.context >= band.at {
        2
    } else if sample.context >= band.open && auto.chain.grown(session, sample.context) {
        1
    } else {
        0
    };
    let told = auto.told.as_ref().filter(|(s, _)| s == session).map_or(0, |(_, n)| *n);
    if !sample.note_received && stage > told {
        let line = if compact_in_place {
            rollover::compact_hook_line(sample.context, band)
        } else {
            rollover::hook_line(sample.context, band, new_tab)
        };
        if leave(dir, session, Hint::Line, &line).is_ok() {
            auto.told = Some((session.to_owned(), stage));
        }
    }
    // With the summary and the note in, a turn past the hard limit is stopped: nothing is missing.
    // One that still writes the note is not.
    let ready = auto.landing.is_of(session)
        && auto.landing.finished.is_some()
        && matches!(&auto.note, Some(Note::Ready { session: of, .. }) if of.eq_ignore_ascii_case(session));
    let noted = !ready && auto.note.as_ref().is_some_and(|n| n.session().eq_ignore_ascii_case(session));
    if sample.ended || !automatic {
        withdraw(dir, session, Hint::Force);
        // Taken back, the force is free again: a later turn past the hard limit (the rollover
        // failed and the session went on) is stopped too (verification V1-N3, 2026-12-01).
        if auto.forced.as_deref() == Some(session) {
            auto.forced = None;
        }
    }
    if !automatic {
        withdraw(dir, session, Hint::Ask);
        auto.hook_ask = None;
        return None;
    }
    let percent = (sample.context * 100 / band.window.max(1)).min(100);
    if compact_in_place {
        withdraw(dir, session, Hint::Ask);
        auto.hook_ask = None;
    } else if stage == 2
        && !sample.ended
        && auto.hook_ask.as_deref() != Some(session)
        && auto.forced.as_deref() != Some(session)
        && auto.note.is_none()
        && leave(dir, session, Hint::Ask, &if new_tab { percent.to_string() } else { format!("{percent} in-place") })
            .is_ok()
    {
        auto.hook_ask = Some(session.to_owned());
    }
    // The Stop hook's ask was taken: the turn now writes the note.
    let writing = !compact_in_place
        && auto.hook_ask.as_deref() == Some(session)
        && !crate::rollover_hook::waiting(dir, session, Hint::Ask);
    if let rollover::Decision::Force { percent } = decided
        && !noted
        && !writing
        && auto.forced.as_deref() != Some(session)
        && leave(dir, session, Hint::Force, "").is_ok()
    {
        auto.forced = Some(session.to_owned());
        // The note is asked for the usual way once the turn has stopped (the Stop hook does not
        // run after a hook's stop).
        withdraw(dir, session, Hint::Ask);
        auto.hook_ask = None;
        return Some(if ready {
            format!(
                "Automatic handover: the context is at {percent}% and the turn runs on. Switch stops it after its next tool call, then hands over."
            )
        } else if compact_in_place {
            format!(
                "Automatic compaction: the context is at {percent}% and the turn runs on. Switch stops it after its next tool call, then compacts in place."
            )
        } else {
            format!(
                "Automatic handover: the context is at {percent}% and the turn runs on. Switch stops it after its next tool call, then asks for the agent's note."
            )
        });
    }
    None
}

/// A note asked for or waited for no longer belongs to a rollover that is due: the context fell
/// below the window (`/compact`, a larger window, a higher threshold), or the handover no longer
/// runs by itself, or the tab now compacts in place. Otherwise the goal would hold on it for good
/// (review F62). True when dropped.
fn drop_stale_note(
    tab: &mut crate::tabs::Tab,
    sample: &Sample,
    decided: &rollover::Decision,
    band: &rollover::Band,
    (automatic, compact_in_place, now): (bool, bool, Instant),
) -> bool {
    let stale = compact_in_place
        || !automatic
        || !band.has_room()
        || *decided == rollover::Decision::Wait && sample.context < band.open;
    stale && tab.drop_rollover_note(now)
}

/// A kept note that a message the user typed (not a slash command) has overtaken: a turn started
/// after the note's own. Only a note the agent wrote; a "no note" (the ask timed out) never is,
/// or the ask would go again for ever.
fn overtaken(tab: &crate::tabs::Tab, sample: &Sample) -> bool {
    matches!(&tab.auto.note, Some(Note::Ready { session, note: Some(_), .. }) if *session == sample.session)
        && tab.auto.note_turn.zip(sample.prompt).is_some_and(|(note, prompt)| prompt > note)
}

/// The notice, once per tab, that the agent mode is chosen but this tab's window is too small for
/// it, so it rolls over at the fixed point (owner, 2026-12-01).
fn small_window_notice(tab: &mut crate::tabs::Tab, mode: rollover::Mode, band: &rollover::Band) -> Option<String> {
    let small = mode == rollover::Mode::Agent && !band.has_room();
    (small && !std::mem::replace(&mut tab.auto.small_told, true)).then(|| rollover::SMALL_WINDOW.to_owned())
}

/// Whether this sample calls for a handover now, as a percentage of the window.
#[cfg(test)]
fn due(sample: &Sample, prefs: &compact::Preferences, limits: &Limits) -> Option<u8> {
    match decision(sample, prefs, limits, &rollover::Chain::default(), Instant::now()) {
        rollover::Decision::Roll { percent, .. } => Some(percent),
        _ => None,
    }
}

fn read(file: &std::path::Path) -> Option<(u64, Option<String>, bool)> {
    let chat = Reader::chat_tail(file, TAIL).ok()?;
    let ended = chat.pending.is_none() && chat.latest.is_some_and(|(_, phase)| phase == Phase::EndTurn);
    Some((chat.effective_context()?, chat.model, ended))
}

/// As [`read`], with what the agent mode needs: the ended turn's final text when it lies past
/// `floor` (where this process attached), where the latest turn started, and whether that text
/// answered a Stop hook's feedback.
struct Answered {
    context: u64,
    model: Option<String>,
    ended: bool,
    answer: Option<String>,
    answer_at: Option<u64>,
    turn: Option<u64>,
    /// Where the latest user prompt is recorded.
    prompt: Option<u64>,
    hook_answered: bool,
    sent_back: bool,
}

/// How long a Stop hook's feedback that is the transcript's last word keeps the turn running: a
/// turn that died right there (Esc after the hook blocked, an API error) writes nothing more, and
/// would otherwise hold the rollover until the next turn (verification V1-N2, 2026-12-01). The
/// same wait as an asked note's.
const SENT_BACK_WAIT: Duration = NOTE_WAIT;

fn read_answer(file: &std::path::Path, floor: u64) -> Option<Answered> {
    let (chat, answer, fed_back) = Reader::chat_tail_turn(file, TAIL).ok()?;
    let quiet = std::fs::metadata(file)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= SENT_BACK_WAIT));
    answered(chat, answer, fed_back, floor, quiet)
}

fn answered(
    chat: claude_switch_core::transcript::ChatInfo,
    answer: Option<(u64, String)>,
    fed_back: Option<u64>,
    floor: u64,
    quiet: bool,
) -> Option<Answered> {
    // A turn the force stopped (`continue: false`) ends with Claude Code's notice, not `end_turn`.
    // A Stop hook's feedback after the turn's last record sent Claude back to work: the turn
    // runs on although no record of it is written yet (review F18: the rollover's ask in the
    // Stop hook, read as answered by the answer it blocked). Unless nothing was written for
    // `SENT_BACK_WAIT`: then the turn died there, and it ended as its last answer did (V1-N2).
    let sent_back = !quiet && fed_back.is_some_and(|fed| chat.latest.is_some_and(|(at, _)| fed > at));
    let ended = chat.pending.is_none() && chat.turn_closed() && !sent_back;
    let answer = answer.filter(|_| !sent_back);
    let hook_answered = answer.as_ref().zip(fed_back).is_some_and(|((at, _), fed)| *at > fed);
    let answer = answer.filter(|(at, _)| *at >= floor);
    let answer_at = answer.as_ref().map(|(at, _)| *at);
    let answer = answer.map(|(_, text)| text);
    let turn = chat.prompt.max(chat.delivery);
    let prompt = chat.message_prompt;
    Some(Answered {
        context: chat.effective_context()?,
        model: chat.model,
        ended,
        answer,
        answer_at,
        turn,
        prompt,
        hook_answered,
        sent_back,
    })
}

/// What a decision means for the tab now: the percentage when the handover is due (as the fixed
/// rule's), and whether the note's state changed. In the agent mode a marker brings its note; at
/// the threshold without one the agent is asked once (only where the handover would run by
/// itself: asking first opens the dialog at once, as before), and the handover waits for that
/// turn, or [`NOTE_WAIT`]; the loop guard asks first.
fn rollover_due(
    tab: &mut crate::tabs::Tab,
    sample: &Sample,
    decided: rollover::Decision,
    (automatic, hook_asked): (bool, bool),
    now: Instant,
) -> (Option<u8>, bool) {
    use rollover::Decision;
    let session = sample.session.clone();
    match decided {
        Decision::Wait | Decision::Force { .. } => (None, false),
        Decision::Roll { percent, note } => {
            // Only a note that will be used is kept: a kept note holds the goal.
            if automatic && note.is_some() {
                tab.auto.receive_note(sample, note, now);
            }
            (Some(percent), false)
        }
        Decision::AskUser { percent } => {
            tab.auto.ask = true;
            (Some(percent), false)
        }
        Decision::AskNote { percent } if !automatic => (Some(percent), false),
        Decision::AskNote { percent } => match tab.auto.note.clone() {
            Some(Note::Ready { .. }) => (Some(percent), false),
            // The Stop hook asked within the turn that ended: its answer is the note.
            None if hook_asked && sample.ended => {
                // Its note is taken: should the session go on (a failed rollover), a later
                // threshold may ask again and force again (verification V1-N3).
                let marked = sample.answer.as_deref().and_then(rollover::marker);
                if marked.is_none() && matches!(sample.background, Background::Scanning | Background::Unchecked) {
                    // Not known yet whether work is open: look again, the hook's ask still pending.
                    tab.auto.stamp = None;
                    return (None, false);
                }
                tab.auto.hook_ask = None;
                // Unreadable is treated as open: it may never become readable, so it is not waited on.
                if marked.is_none() && matches!(sample.background, Background::Open(_) | Background::Unreadable) {
                    // While work is open an unmarked answer ("waiting for X") is no note: it would
                    // never be asked for again. Ask the usual way instead.
                    tab.auto.note = Some(Note::Ask { session, percent, since: now });
                    return (None, true);
                }
                let note = match marked {
                    Some(m) => m.note,
                    None => sample.answer.as_deref().and_then(rollover::note),
                };
                tab.auto.receive_note(sample, note, now);
                (Some(percent), true)
            }
            Some(Note::Asked { from, at, .. }) => {
                let answered = sample.ended && sample.turn.is_some_and(|turn| turn >= from);
                if answered || now >= at + NOTE_WAIT {
                    // An answer without the marker is still the note that was asked for.
                    let note = sample
                        .answer
                        .as_deref()
                        .filter(|_| answered)
                        .and_then(|text| rollover::marker(text).map_or_else(|| rollover::note(text), |m| m.note));
                    tab.auto.receive_note(sample, note, now);
                    (Some(percent), true)
                } else {
                    // Looked at again at the next poll, also when the transcript stays as it is.
                    tab.auto.stamp = None;
                    (None, false)
                }
            }
            // Sent by `rollover_ask_tick`, which also ends the wait after `ASK_WAIT`.
            Some(Note::Ask { .. } | Note::Sending { .. }) => (None, false),
            None => {
                // A Stop-hook ask whose answer was not recognised is over once its turn ended: the
                // note is asked the usual way, and a later ask or force stays free (verification
                // round 2, V1-N3).
                if sample.ended {
                    tab.auto.hook_ask = None;
                }
                tab.auto.note = Some(Note::Ask { session, percent, since: now });
                (None, true)
            }
        },
    }
}

/// Whether a rollover of `session` in this tab continues in the same process: the one answer
/// the hook's line and ask, the composer's ask and its card all use (the standing rule given at
/// launch cannot follow a later change). A demo pane stands for a running process.
pub(crate) fn rollover_in_place(global: ContinueIn, tab: &crate::tabs::Tab, session: &str) -> bool {
    tab.effective_continue_in(global) != ContinueIn::NewTab
        && (tab.can_continue_in_place(session)
            || tab.pane.as_ref().is_some_and(|p| p.chat.is_demo()) && tab.resume_id.as_deref() == Some(session))
}

/// Whether a rollover of `session` in this tab compacts in place (`/compact`, keeping the session
/// ID) instead of `/clear` + handover note.
pub(crate) fn rollover_compact_in_place(global: ContinueIn, tab: &crate::tabs::Tab, session: &str) -> bool {
    tab.effective_continue_in(global) == ContinueIn::SameSession && rollover_in_place(global, tab, session)
}

/// The tab's program runs (a demo pane stands for one, as in the in-place steps).
fn runs(tab: &crate::tabs::Tab) -> bool {
    tab.term.running() || tab.pane.as_ref().is_some_and(|pane| pane.chat.is_demo())
}

/// A Claude tab that runs with Claude Code's own compaction on. While the setting is on every
/// Claude tab Switch starts gets `DISABLE_AUTO_COMPACT` ([`AppState::auto_handover_env`]), so such
/// a tab started before it was turned on, and only a new process can change that: Claude Code
/// reads the variable when it starts. The toolkit tab of 2026-12-01 (session `eb8eeca8`) was one:
/// resumed at 22:58 and never restarted, it reached 367,490 of its 400,000-token window after the
/// first automatic handovers of the evening (23:06) and Claude Code compacted it by itself.
fn unwatched(tab: &crate::tabs::Tab) -> bool {
    !tab.auto.managed && !tab.signing_in && tab.pane.is_some() && tab.term.running()
}

/// Raises the notice in each [`unwatched`] tab not told yet; true when one was.
fn tell_unwatched_in(tabs: &mut [crate::tabs::Tab]) -> bool {
    let mut told = false;
    for tab in tabs.iter_mut().filter(|tab| unwatched(tab)) {
        if !std::mem::replace(&mut tab.auto.unwatched_told, true)
            && let Some(pane) = tab.pane.as_mut()
        {
            pane.chat.unwatched = true;
            told = true;
        }
    }
    told
}

/// Takes the notice back from every tab (the setting went Off: Claude Code's own compaction is what
/// it asks for then), and lets each be told again. True when one showed it.
fn untell_unwatched_in(tabs: &mut [crate::tabs::Tab]) -> bool {
    let mut taken = false;
    for tab in tabs.iter_mut() {
        tab.auto.unwatched_told = false;
        if let Some(pane) = tab.pane.as_mut() {
            taken |= std::mem::take(&mut pane.chat.unwatched);
        }
    }
    taken
}

/// A tab whose current session is watched: started with compaction off, running, verified, and
/// not yet asked or handed over for this session.
/// Whether the watcher scans a due sample for background work: whenever handovers run by
/// themselves. As `auto_can_run`, Claude writes when no OpenCode model was approved, so no
/// provider consent is needed; without the scan every sample stayed `Unchecked` and the handover
/// waited for good (release review of 0.1.17, 1).
fn scans_background(prefs: &compact::Preferences) -> bool {
    prefs.auto == AutoHandover::Automatic
}

fn watching(tab: &crate::tabs::Tab) -> bool {
    tab.auto.managed
        && tab.term.running()
        && tab.resume_id.is_some()
        && tab.auto.done != tab.resume_id
        && tab.in_place.is_none()
}

impl AppState {
    /// The launch environment for a Claude tab while the feature is on.
    pub fn auto_handover_env(&self, launch: &mut claude_switch_core::Launch) -> bool {
        let on = self.config.compact.auto != AutoHandover::Off && !self.source.is_demo();
        if on {
            launch.env.insert(ENV.0.into(), ENV.1.into());
        }
        on
    }

    /// The rollover hooks and rule for a Claude tab started with compaction off in the agent
    /// mode (`rollover_hook`). True when they were added.
    pub fn rollover_hooks_env(&self, launch: &mut claude_switch_core::Launch) -> bool {
        let Source::Real(roots) = &self.source else { return false };
        if self.config.compact.trigger != rollover::Mode::Agent {
            return false;
        }
        let (Some(dir), Ok(exe)) = (crate::rollover_hook::state_dir(roots), crate::switch_update::lasting_program())
        else {
            return false;
        };
        crate::rollover_hook::add_to_launch(launch, &dir, &exe)
    }

    /// Takes back every rollover hint left for `session` (a tab with the hooks starts, resumes or
    /// closes it): a hint left for an earlier process would stop or ask the next one (F67).
    pub(crate) fn forget_rollover_hints(&self, session: &str) {
        if let Source::Real(roots) = &self.source
            && let Some(dir) = crate::rollover_hook::state_dir(roots)
        {
            crate::rollover_hook::forget(&dir, session);
        }
    }

    /// Every automatic summary that can still be checked against its transcript: the one being
    /// made or held, and each in-place job's (unsaved, saved, or guarding its `/clear`).
    fn summaries_in_use(&self) -> Vec<(PathBuf, Stamp)> {
        let mut live: Vec<_> =
            self.compact.auto.making.iter().map(|making| (making.session.file.clone(), making.stamp)).collect();
        for tab in &self.tabs.list {
            if let Some(job) = &tab.in_place {
                live.extend(job.pending_auto.iter().map(|pending| (pending.file.clone(), pending.stamp)));
                live.extend(job.auto_basis.clone());
            }
            if let Some(pane) = &tab.pane {
                live.extend(pane.chat.job_clear_basis());
            }
        }
        live
    }

    pub fn auto_handover_tick(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = cx.now();
        self.take_ahead(now);
        self.forget_landed();
        for tab in &mut self.tabs.list {
            if let Some(session) = tab.resume_id.as_deref()
                && let Some(pane) = tab.pane.as_ref()
                && pane.verified_transcript().is_some()
                && let Some(context) = pane.chat_info().effective_context()
            {
                tab.auto.chain.observe(session, context);
            }
        }
        if self.take_auto_samples(now) | self.tell_unwatched() {
            cx.request_redraw_all();
        }
        if let Some(at) = self.take_auto_handover(now) {
            cx.wake_at(at);
        }
        forget_covers_except(&self.summaries_in_use());
        // Tabs started with compaction off stay watched even after the setting goes Off.
        let watched = self.tabs.list.iter().any(watching);
        let settling: Vec<_> =
            self.tabs.list.iter().filter(|t| t.auto.settling()).map(|t| t.auto.background_cursor.clone()).collect();
        let has_settling = !settling.is_empty();
        let idle_target = self.idle_sample_target();
        if !watched && !has_settling && idle_target.is_none() || self.source.is_demo() {
            return;
        }
        if self.compact.auto.job.is_none() && self.compact.auto.next.is_none_or(|at| at <= now) {
            let prefs = self.config.compact.clone();
            let can_auto = scans_background(&prefs);
            let watch: Vec<_> = self
                .tabs
                .list
                .iter()
                .filter(|t| watching(t))
                .filter_map(|t| {
                    let file = t.pane.as_ref()?.verified_transcript()?.to_owned();
                    let session = t.resume_id.clone()?;
                    let elapsed =
                        t.auto.background.as_ref().is_some_and(|w| w.session == session && !w.paused && w.until <= now);
                    let can_continue_here = t.auto.background.as_ref().is_some_and(|w| w.work.carries_in_place())
                        && t.effective_continue_in(prefs.continue_in()) != ContinueIn::NewTab
                        && t.can_continue_in_place(&session);
                    let old = if elapsed || can_continue_here { None } else { t.auto.stamp };
                    let cli_dir = t
                        .account
                        .as_deref()
                        .and_then(|a| claude_switch_core::account(&self.config, a).ok())
                        .map(|a| a.cli_dir.clone());
                    let background =
                        (can_auto && !t.auto.ask).then(|| (t.auto.background_cursor.clone(), t.auto.floor(&session)));
                    let floor = t.auto.marker_floor(&session);
                    let agent = (t.auto.chain.clone(), t.auto.has_note(&session));
                    let set = t.auto.effective_point(prefs.auto_point);
                    let recall = match &self.source {
                        Source::Real(roots)
                            if self.auto_can_run(t.id)
                                && t.auto.may_recall(&session)
                                && !rollover_compact_in_place(prefs.continue_in(), t, &session)
                                && self.marks.handed_over_to(&session).is_none() =>
                        {
                            let source = self.by_id.get(&session).and_then(|&i| self.sessions.get(i)).cloned();
                            source.map(|source| (roots.clone(), Session { file: file.clone(), ..source }))
                        }
                        _ => None,
                    };
                    let agent = (agent, set, recall);
                    Some((t.id, session, file, old, cli_dir, background, t.auto.attachment_epoch, floor, agent))
                })
                .collect();
            self.compact.auto.next = Some(now + POLL);
            self.compact.auto.job = Job::start(self.wake_fn(), move |cancel, _| {
                // Left transcripts first, for every managed tab (Automatic or not, watched or
                // not): they are read once and their files closed.
                for cursor in &settling {
                    let until = Instant::now() + BACKGROUND_SCAN;
                    settle_background(cursor, &|| cancel.cancelled() || Instant::now() >= until);
                }
                let samples = watch
                    .into_iter()
                    .take_while(|_| !cancel.cancelled())
                    .filter_map(|(tab, session, file, old, cli_dir, background, attachment_epoch, floor, agent)| {
                        let ((chain, note_received), set, recall) = agent;
                        let sampled = stamp(&file)?;
                        if Some(sampled) == old {
                            return None;
                        }
                        // Here, off the window's thread, so the handover dialog's look at the
                        // session's agent reads only what was added since (review M4).
                        let _ = claude_switch_core::sessions::agent_setting(&file);
                        let Answered {
                            context,
                            model,
                            ended,
                            answer,
                            answer_at,
                            turn,
                            prompt,
                            hook_answered,
                            sent_back,
                        } = if prefs.trigger == rollover::Mode::Agent {
                            read_answer(&file, floor)?
                        } else {
                            let (context, model, ended) = read(&file)?;
                            Answered {
                                context,
                                model,
                                ended,
                                answer: None,
                                answer_at: None,
                                turn: None,
                                prompt: None,
                                hook_answered: false,
                                sent_back: false,
                            }
                        };
                        let mut sample = Sample {
                            tab,
                            session,
                            stamp: sampled,
                            context,
                            model,
                            ended,
                            background: Background::Unchecked,
                            note_received,
                            attachment_epoch,
                            answer,
                            answer_at,
                            turn,
                            prompt,
                            hook_answered,
                            sent_back,
                            summary: None,
                        };
                        let limits = cli_dir
                            .as_deref()
                            .map(|dir| account_limits(dir, sample.model.as_deref()))
                            .unwrap_or_default();
                        if let Some((roots, source)) = recall
                            && sample.context >= sample_band_for(&sample, set, &limits).open
                        {
                            sample.summary = Some(landing::kept(&roots, &source, &|| cancel.cancelled()));
                        }
                        let now = Instant::now();
                        let due = !matches!(
                            decision_for(&sample, prefs.trigger, set, &limits, &chain, now),
                            rollover::Decision::Wait | rollover::Decision::Force { .. }
                        );
                        if let Some((cursor, floor)) = background
                            && due
                        {
                            let until = Instant::now() + BACKGROUND_SCAN;
                            sample.background = scan_background(&cursor, &file, floor, &|| {
                                cancel.cancelled() || Instant::now() >= until
                            });
                        }
                        // Keep the expensive recall even if the tail changed. Only the
                        // summary is reusable, subject to full validation at delivery.
                        (sample.summary.is_some() || stamp(&file) == Some(sampled)).then_some((file, sample, limits))
                    })
                    .collect();
                let idle = idle_target.filter(|_| !cancel.cancelled()).and_then(|(tab, session, file, old)| {
                    let sampled = stamp(&file)?;
                    if Some(sampled) == old {
                        return None;
                    }
                    let chat = Reader::chat_tail(&file, TAIL).ok()?;
                    let context = chat.effective_context();
                    let usage_ms = chat.usage_ms;
                    let ended = chat.pending.is_none() && chat.turn_closed();
                    (stamp(&file) == Some(sampled)).then_some((
                        tab,
                        IdleSample { session, stamp: sampled, context, usage_ms, cache_ttl: chat.cache_ttl, ended },
                    ))
                });
                (samples, idle)
            })
            .ok();
        }
        if (watched || has_settling)
            && let Some(at) = self.compact.auto.next
        {
            cx.wake_at(at.max(now + Duration::from_millis(50)));
        }
    }

    /// Says once in each tab that still has Claude Code's own compaction while the setting is on
    /// ([`unwatched`]) that it is not watched and needs a restart; with the setting Off, takes the
    /// notice back and lets it be said again when the setting comes on. True when a tab changed.
    pub(crate) fn tell_unwatched(&mut self) -> bool {
        // The demo starts no tab with the variable: none of its tabs is watched.
        if self.source.is_demo() {
            return false;
        }
        if self.config.compact.auto == AutoHandover::Off {
            return untell_unwatched_in(&mut self.tabs.list);
        }
        tell_unwatched_in(&mut self.tabs.list)
    }

    /// Once, for a handover point saved by a version before it counted from the model's whole
    /// context (0.1.12); a point chosen in Settings since marks itself told (`scale_told`). It
    /// says what the same number means now, and what it meant (owner, 2026-12-02: "keep their
    /// meaning sensible after the change or migrate in a way that says so"). The number itself is
    /// left as it is.
    pub fn tell_handover_scale(&mut self) {
        let prefs = &self.config.compact;
        let Some(set) = prefs.auto_point.percent().filter(|_| prefs.auto != AutoHandover::Off && !prefs.scale_told)
        else {
            return;
        };
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let model = "claude-opus-5-5";
        let limits = account_limits(&self.current().cli_dir, Some(model));
        let (window, at) = point(Some(model), 0, &limits, HardPoint::Percent(set));
        let before = limits
            .window
            .map(|w| {
                format!(
                    " Before, it was {set}% of the {} compaction window set for Claude Code, {}.",
                    tokens_label(w),
                    tokens_label(w * u64::from(set) / 100)
                )
            })
            .unwrap_or_default();
        let text = format!(
            "Your {set}% now counts from the model's whole context: for {} that is {} of {}.{before}",
            model_label(model),
            tokens_label(at),
            tokens_label(window)
        );
        match claude_switch_core::config::update_compact(&roots, |prefs| {
            prefs.scale_told = true;
            Ok(())
        }) {
            Ok(prefs) => {
                self.config.compact = prefs;
                self.note("Automatic handover counts from the model's context", text);
            }
            Err(e) => self.error("Could not save the handover settings", e.to_string()),
        }
    }

    /// An automatic summary of `session` is being made (or held for its tab) that still covers
    /// the session. One the session has moved past (a record of the conversation came after its
    /// sample: a skill run in that session that asked for a handover wrote one) is dropped when
    /// it finishes: it holds back no handover asked for meanwhile, which drops it at once
    /// (`auto_give_way`) rather than being refused and paid for a third time (review round 2, H1).
    pub(crate) fn auto_making_of(&self, session: &str) -> bool {
        self.compact.auto.making.as_ref().is_some_and(|making| {
            making.session.id.eq_ignore_ascii_case(session) && covers(&making.session.file, making.stamp)
        })
    }

    /// A handover of `session` asked for (the dialog, `/switch-compact`, `compact --open`) goes
    /// on: an automatic summary of it still being made, which the session has moved past
    /// (`auto_making_of` let the request through), is cancelled, its card says why, and its tab
    /// samples again. One that still covers the session is left alone.
    pub(crate) fn auto_give_way(&mut self, session: &str) {
        self.cancel_ahead(None, Some(session));
        let moved_past =
            |m: &mut Making| m.session.id.eq_ignore_ascii_case(session) && !covers(&m.session.file, m.stamp);
        let Some(Making { tab, job, card, session: of, found, .. }) = self.compact.auto.making.take_if(moved_past)
        else {
            return;
        };
        job.cancel();
        if let Some(t) = self.tabs.get_mut(tab) {
            t.handover_card = Some(card);
            t.auto.landing.of(&of.id).cancelled(&found.paid);
        }
        self.stop_handover_card(
            tab,
            "The session changed while its automatic summary was made, and a handover was asked for: that one goes on instead.",
        );
        self.auto_retry(tab, &of.id);
    }

    /// Called whenever tab `id`'s effective "Where it continues" destination changed (per-tab
    /// override or global Settings). Cancels any in-flight handover on this tab (summary writing,
    /// waiting on background/note, or `/clear`/`/compact` not yet entered), clears stale hook
    /// files, and re-arms the watcher for the new choice without downgrading to ask-first.
    pub(crate) fn on_tab_destination_changed(&mut self, id: u64, now: Instant) {
        const CANCEL_MSG: &str = "Cancelled: you changed where it continues.";
        let (session, was_waiting) = match self.tabs.get_mut(id) {
            Some(tab) => {
                let waiting = tab.auto.background.is_some() || tab.auto.note.is_some();
                tab.auto.on_destination_changed();
                tab.drop_rollover_note(now);
                (tab.resume_id.clone(), waiting)
            }
            None => return,
        };
        if let Some(session) = session {
            self.forget_rollover_hints(&session);
        }
        let mut cancelled_any = false;
        self.cancel_ahead(Some(id), None);
        if let Some(Making { tab, job, mut card, session: of, found, .. }) =
            self.compact.auto.making.take_if(|m| m.tab == id)
        {
            job.cancel();
            card.stop(CANCEL_MSG);
            if let Some(t) = self.tabs.get_mut(tab) {
                t.handover_card = Some(card);
                t.auto.landing.of(&of.id).cancelled(&found.paid);
            }
            self.auto_retry(tab, &of.id);
            self.toast(CANCEL_MSG.into(), now);
            cancelled_any = true;
        }
        let cancellable_in_place = self.tabs.get(id).and_then(|t| t.in_place.as_ref()).is_some_and(|job| {
            job.stage == crate::handover_in_place::Stage::Clear
                || job.stage == crate::handover_in_place::Stage::Follow && !job.seen.clear_entered
        });
        if cancellable_in_place {
            self.in_place_failed(id, crate::handover_progress::DESTINATION_CHANGED);
            cancelled_any = true;
        }
        if was_waiting && !cancelled_any {
            self.toast(CANCEL_MSG.into(), now);
        }
    }

    /// An automatic handover for this tab is being written.
    pub(crate) fn auto_handover_making(&self, tab: u64) -> bool {
        self.compact.auto.making.as_ref().is_some_and(|making| making.tab == tab)
    }

    /// Whether a tab started with Claude Code's compaction off has reached the handover point,
    /// by the context size (and model) its Chat view last read. Such a tab has nothing else to
    /// keep its context in bounds, so nothing Switch sends by itself (a goal's reminder) goes
    /// past it: the handover, asked for or automatic, comes first, whatever was already asked.
    pub(crate) fn auto_handover_reached(&self, tab: &crate::tabs::Tab, context: u64, model: Option<&str>) -> bool {
        if !tab.auto.managed || tab.term.ended.is_some() {
            return false;
        }
        let limits = self.cached_limits(tab, model);
        let set = tab.auto.effective_point(self.config.compact.auto_point);
        let points = point(model, context, &limits, set);
        // A cancelled one is not looked at until the context grew: not about to hand over.
        context >= points.1 && !tab.resume_id.as_deref().is_some_and(|s| tab.auto.held_by_regrow(s, context, points))
    }

    /// Whether the main session's latest ended turn (`answer`, with its transcript offset) carries
    /// the rollover marker the watcher will take, in the agent mode, for a session not yet rolled
    /// over or asked about: the goal then holds at once rather than nudging before the watcher's
    /// next look. The watcher's own conditions: inside the window, past the point this process
    /// attached, and grown since a rollover (review F63: otherwise the goal holds on a marker
    /// that never rolls over).
    pub(crate) fn auto_rollover_marked(
        &self,
        tab: &crate::tabs::Tab,
        context: u64,
        model: Option<&str>,
        answer: Option<(u64, &str)>,
    ) -> bool {
        let Some((at, answer)) = answer else { return false };
        let Some(session) = tab.resume_id.as_deref() else { return false };
        if self.config.compact.trigger != rollover::Mode::Agent
            || !tab.auto.managed
            || tab.term.ended.is_some()
            || tab.auto.done.as_deref() == Some(session)
            || at < tab.auto.marker_floor(session)
            || !tab.auto.chain.grown(session, context)
            || rollover::marker(answer).is_none()
        {
            return false;
        }
        let limits = self.cached_limits(tab, model);
        let set = tab.auto.effective_point(self.config.compact.auto_point);
        let band = band_for(model, context, set, &limits);
        if tab.auto.held_by_regrow(session, context, (band.window, band.at)) {
            return false; // The watcher skips this sample after a cancel (review of M1).
        }
        // A window too small for the band runs the fixed rule: no marker counts there.
        band.has_room() && context >= band.open
    }

    fn cached_limits(&self, tab: &crate::tabs::Tab, model: Option<&str>) -> Limits {
        tab.account
            .as_deref()
            .and_then(|a| claude_switch_core::account(&self.config, a).ok())
            .map(|a| {
                let path = a.cli_dir.join("settings.json");
                let settings = self.compact.auto.settings.borrow_mut().entry(a.cli_dir.clone()).or_default().get(
                    &path,
                    Instant::now(),
                    || std::sync::Arc::new(read_account_settings(&a.cli_dir)),
                );
                limits_in(&settings, model)
            })
            .unwrap_or_default()
    }

    fn take_auto_samples(&mut self, now: Instant) -> bool {
        if !self.compact.auto.job.as_ref().is_some_and(|job| !job.running()) {
            return false;
        }
        let (samples, idle) = self.compact.auto.job.take().and_then(|job| job.take()).unwrap_or_default();
        let mut changed = self.apply_auto_samples(now, samples);
        if let Some((tab_id, sample)) = idle
            && let Some(tab) = self.tabs.get_mut(tab_id)
            && tab.resume_id.as_deref() == Some(sample.session.as_str())
        {
            if let Some(context) = sample.context {
                tab.auto.chain.observe(&sample.session, context);
            }
            tab.auto.idle_sample = Some(sample);
            changed = true;
        }
        changed
    }

    fn apply_auto_samples(&mut self, now: Instant, samples: Vec<(PathBuf, Sample, Limits)>) -> bool {
        let hint_dir = match &self.source {
            Source::Real(roots) => crate::rollover_hook::state_dir(roots),
            Source::Demo => None,
        };
        let mut toasts = Vec::new();
        let mut near = Vec::new();
        let mut changed = false;
        for (file, mut sample, limits) in samples {
            if self.compact.auto.stopped_after_clear.iter().any(|s| s.eq_ignore_ascii_case(&sample.session))
                && let Some(tab) = self.tabs.get_mut(sample.tab)
            {
                tab.auto.ask = true;
            }
            let automatic = self.auto_can_run(sample.tab);
            // An account out of usage cannot answer the ask for a note either.
            let out_of_usage = automatic && self.tab_out_of_usage(sample.tab);
            let Some(tab) = self.tabs.get_mut(sample.tab) else { continue };
            if !watching(tab)
                || tab.resume_id.as_deref() != Some(sample.session.as_str())
                || tab.auto.attachment_epoch != sample.attachment_epoch
                || tab.pane.as_ref().and_then(|p| p.verified_transcript()) != Some(file.as_path())
            {
                continue;
            }
            if stamp(&file) != Some(sample.stamp) {
                if let Some(Ok(Some(kept))) = sample.summary.take() {
                    tab.auto.recall_finished(&sample.session, Ok(Some(kept)), false);
                }
                tab.auto.stamp_again();
                continue;
            }
            let global_continue = self.config.compact.continue_in();
            let in_place = rollover_in_place(global_continue, tab, &sample.session);
            let compact_in_place = rollover_compact_in_place(global_continue, tab, &sample.session);
            let status = tab.auto.background_status(Some(&sample.session));
            tab.auto.stamp = Some(sample.stamp);
            let set = tab.auto.effective_point(self.config.compact.auto_point);
            let band = sample_band_for(&sample, set, &limits);
            // Decided per sample from the same window as the trigger, so a model change counts.
            let agent = rollover::effective(self.config.compact.trigger, &band) == rollover::Mode::Agent;
            toasts.extend(small_window_notice(tab, self.config.compact.trigger, &band));
            tab.auto.chain.observe(&sample.session, sample.context);
            let points = point(sample.model.as_deref(), sample.context, &limits, set);
            if !tab.auto.regrown(&sample.session, sample.context, points) {
                continue;
            }
            if tab.auto.note.as_ref().is_some_and(|n| !n.session().eq_ignore_ascii_case(&sample.session)) {
                tab.drop_rollover_note(now);
            }
            let lands = automatic && !out_of_usage && !compact_in_place && sample.context >= band.open;
            if !lands {
                tab.auto.landing.of(&sample.session).why = None;
            } else if let Some(kept) = sample.summary.take()
                && !tab.auto.recall_finished(&sample.session, kept, sample.context >= band.at)
            {
                tab.auto.stamp = None;
                continue;
            }
            // Before anything reads the note: an overtaken one is gone for this sample's decision.
            if overtaken(tab, &sample) {
                changed |= tab.drop_rollover_note(now);
            }
            sample.note_received = automatic && tab.auto.has_note(&sample.session);
            let decided = decision_for(&sample, self.config.compact.trigger, set, &limits, &tab.auto.chain, now);
            changed |= drop_stale_note(tab, &sample, &decided, &band, (automatic, compact_in_place, now));
            if let Some(dir) = hint_dir.as_deref().filter(|_| (!agent || out_of_usage) && tab.auto.hooks) {
                // Launched with the hooks, now on a window too small: they stay silent.
                crate::rollover_hook::forget(dir, &sample.session);
            }
            let hints = hint_dir.as_deref().filter(|_| agent && !out_of_usage && tab.auto.hooks);
            if let Some(dir) = hints {
                toasts.extend(leave_hints(
                    tab,
                    &sample,
                    &band,
                    &decided,
                    (dir, automatic, !in_place, compact_in_place),
                ));
            }
            // The Stop hook took its ask, and the turn that ended answered its feedback.
            let hook_asked = !compact_in_place
                && sample.hook_answered
                && hints.is_some_and(|dir| {
                    tab.auto.hook_ask.as_deref() == Some(sample.session.as_str())
                        && !crate::rollover_hook::waiting(dir, &sample.session, rollover::Hint::Ask)
                });
            let (due, asked) = if compact_in_place || out_of_usage {
                match decided {
                    rollover::Decision::Roll { percent, .. } | rollover::Decision::AskNote { percent } => {
                        (Some(percent), false)
                    }
                    rollover::Decision::AskUser { percent } => {
                        tab.auto.ask = true;
                        (Some(percent), false)
                    }
                    rollover::Decision::Wait | rollover::Decision::Force { .. } => (None, false),
                }
            } else {
                rollover_due(tab, &sample, decided, (automatic, hook_asked), now)
            };
            if let Some(dir) = hints
                && matches!(tab.auto.note, Some(Note::Ask { .. } | Note::Ready { .. }))
            {
                // Asked through the send: the Stop hook must not ask again.
                crate::rollover_hook::withdraw(dir, &sample.session, rollover::Hint::Ask);
                if matches!(tab.auto.note, Some(Note::Ready { .. })) {
                    crate::rollover_hook::withdraw(dir, &sample.session, rollover::Hint::Line);
                }
            }
            changed |= asked;
            if lands
                && due.is_none()
                && tab.auto.chain.may_continue(&sample.session, now)
                && tab.auto.chain.grown(&sample.session, sample.context)
            {
                near.push((sample.tab, sample.session.clone()));
            }
            if let Some(percent) = due {
                let waited = tab
                    .auto
                    .background
                    .as_ref()
                    .filter(|w| w.session == sample.session)
                    .map(|w| now.saturating_duration_since(w.until - BACKGROUND_WAIT));
                // Compact in place keeps the process and session, so it does not wait on background jobs.
                let decide = if automatic && !compact_in_place {
                    let background = with_waiting_agents(tab, sample.background, in_place);
                    tab.auto.wait_for_background(&sample.session, background, in_place, now)
                } else {
                    tab.auto.background = None;
                    BackgroundGate::Clear
                };
                changed |= status != tab.auto.background_status(Some(&sample.session));
                let tab = self.tabs.get_mut(sample.tab).unwrap();
                tab.auto.decided = Some(Decided {
                    background_wait: waited.filter(|_| matches!(sample.background, Background::Clear)),
                    session: sample.session.clone(),
                    context: sample.context,
                    window: band.window,
                    at: band.at,
                    ended: sample.ended,
                    model: sample.model.clone(),
                    hard: sample.context >= band.force,
                });
                match decide {
                    BackgroundGate::Clear => {
                        self.auto_handover_due(sample.tab, &sample.session, percent, in_place);
                        changed = true;
                    }
                    BackgroundGate::Paused(why) => self
                        .toast(format!("Automatic handover paused: {why}. Use Hand over… to continue manually."), now),
                    BackgroundGate::Wait => {}
                }
            } else {
                // A turn running meanwhile (a job's report starts one) changes nothing: the wait and
                // its pause clock go on, rather than starting again at every report.
                if sample.ended && (!sample.note_received || tab.auto.note.is_none()) {
                    changed |= tab.auto.background.take().is_some();
                }
                // No longer due (a `/compact`, a higher threshold): nothing waits any more.
                changed |= tab.auto.blocked.take().is_some();
                if sample.sent_back {
                    // Read again at the next poll even if nothing is written: a turn that died
                    // after the hook's feedback ends the wait only by the clock (V1-N2).
                    tab.auto.stamp = None;
                }
            }
        }
        for toast in toasts {
            self.toast(toast, now);
        }
        for (tab, session) in near {
            self.write_ahead(tab, &session, now);
        }
        changed
    }

    fn wants_auto(&self, tab: u64) -> bool {
        self.config.compact.auto == AutoHandover::Automatic && self.tabs.get(tab).is_some_and(|t| !t.auto.ask)
    }

    pub(crate) fn rollover_card(&self, tab: &crate::tabs::Tab, id: &str) -> Option<Card> {
        if let Some(making) = &self.compact.auto.making
            && making.tab == tab.id
            && making.session.id == id
        {
            let mut card = making.card.clone();
            if making.held.is_some() {
                card.waiting = Some("Waiting to verify the summary against the session");
            }
            return Some(card);
        }
        if (tab.auto.background.is_none() && tab.auto.note.is_none()) || !watching(tab) || !self.auto_can_run(tab.id) {
            return None;
        }
        if let Some(w) = &tab.auto.background
            && w.session == id
        {
            // While Switch only scans, nothing is known to run: the card says it checks.
            let phase =
                if matches!(w.work, Background::Scanning) { HandoverPhase::Scan } else { HandoverPhase::Background };
            let mut card = Card::new(id, phase, w.until - BACKGROUND_WAIT);
            if let Some(Note::Ready { session, note: Some(_), elapsed }) = &tab.auto.note
                && session == id
            {
                card.done.push((HandoverPhase::Note, *elapsed));
            }
            card.waiting = match w.work {
                // Paused with open work: say which work, not the card's own label again.
                Background::Open(_) => w.work.why().filter(|_| w.paused),
                // The phase already says it checks.
                Background::Scanning => None,
                other => other.why(),
            };
            return Some(card);
        }
        match tab.auto.note.as_ref().filter(|note| note.session() == id)? {
            // A new process's ask waits for open jobs first: the card says so.
            Note::Ask { since, .. }
                if !rollover_in_place(self.config.compact.continue_in(), tab, id)
                    && crate::view::chat::goal::rollover_ask_waits_for_jobs(tab) =>
            {
                Some(Card::new(id, HandoverPhase::Background, tab.auto.ask_seen.unwrap_or(*since)))
            }
            Note::Ask { since, .. } | Note::Sending { since, .. } => Some(Card::new(id, HandoverPhase::Note, *since)),
            Note::Asked { at, .. } => Some(Card::new(id, HandoverPhase::Note, *at)),
            Note::Ready { .. } => None,
        }
    }

    /// Claude writes when no OpenCode writer was chosen (on the user's own plan, no consent to
    /// give), so an automatic handover can always run once it is wanted.
    fn auto_can_run(&self, tab: u64) -> bool {
        self.wants_auto(tab)
    }

    pub(crate) fn auto_handover_due(&mut self, tab: u64, session: &str, percent: u8, in_place: bool) {
        let wanted = self.wants_auto(tab);
        let automatic = self.auto_can_run(tab);
        let manual = self.compact.jobs.of(session).is_some()
            || matches!(&self.dialog, Some(crate::dialogs::Dialog::Compact(d)) if d.session_id() == session);
        // A handover of the session continuing in a tab, or offered in a message box, would
        // refuse this one once its summary is paid for (`auto_blocked`): it waits instead, and is
        // not paid for meanwhile (review round 2, H2).
        if self.compact.auto.making.is_some()
            || manual
            || !automatic && (self.dialog.is_some() || !self.nothing_over())
            || self.handover_continuing(session).is_some()
        {
            // Read it again at the next poll, even if the transcript does not change meanwhile.
            if let Some(t) = self.tabs.get_mut(tab) {
                t.auto.stamp = None;
            }
            return;
        }
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let Some((account, source)) =
            t.account.clone().zip(self.by_id.get(session).and_then(|&i| self.sessions.get(i)).cloned())
        else {
            t.auto.stamp = None;
            return;
        };
        if self.due_out_of_usage(tab, session, automatic) {
            return;
        }
        // Before a summary is paid for: an in-place handover would only wait at `/clear` for what
        // the tab alone shows (a draft, a subagent's view, its terminal), and in a tab behind the
        // user would not see why (review C1, 2026-12-03). It waits here instead, saying so.
        if automatic
            && in_place
            && let Some(why) = self.in_place_blocker(tab, session)
        {
            self.auto_wait_blocked(tab, session, why);
            return;
        }
        let compact_in_place = in_place
            && self
                .tabs
                .get(tab)
                .is_some_and(|t| rollover_compact_in_place(self.config.compact.continue_in(), t, session));
        if automatic && !compact_in_place && !self.landing_due(tab, session, Instant::now()) {
            return;
        }
        let Some(t) = self.tabs.get_mut(tab) else { return };
        (t.auto.blocked, t.auto.chat_off) = (None, None);
        t.auto.done = Some(session.to_owned());
        t.auto.background = None;
        if let Source::Real(roots) = &self.source
            && let Some(dir) = crate::rollover_hook::state_dir(roots)
        {
            crate::rollover_hook::forget(&dir, session);
        }
        if automatic && compact_in_place {
            let Some(t) = self.tabs.get_mut(tab) else { return };
            t.auto.note = None;
            t.auto.kept = None;
            t.auto.chain.rolled(session, Instant::now());
            if let Err(why) =
                self.start_compact_in_place(tab, &source, "automatic, compact in place", true, Some(percent))
            {
                self.auto_failed(tab, session, &why);
            }
            return;
        }
        let Some(t) = self.tabs.get_mut(tab) else { return };
        // A summary kept from a try that stopped only for what the tab showed: continued with,
        // if the session is still as it saw it; a session that moved on gets a new one.
        let kept = t.auto.kept.take().filter(|k| k.session.eq_ignore_ascii_case(session));
        if automatic
            && in_place
            && let Some(kept) = kept.filter(|k| covers(&k.file, k.stamp))
            && let Ok(text) = std::fs::read_to_string(&kept.saved)
        {
            t.auto.note = None;
            return self.continue_kept(tab, &source, kept, &text);
        }
        if automatic {
            t.auto.chain.rolled(session, Instant::now());
            let Some(sampled) = t.auto.stamp else { return self.auto_retry(tab, session) };
            self.start_auto_handover(tab, source, account, Some(percent), sampled, in_place);
        } else {
            // Asked about with the dialog: no note is asked for or kept for it (F62).
            t.auto.note = None;
            let set = t.auto.effective_point(self.config.compact.auto_point);
            let decided = t.auto.decided.take().filter(|d| d.session.eq_ignore_ascii_case(session));
            if let Source::Real(roots) = &self.source {
                const HOW: &str = "automatic, asks first";
                match &decided {
                    Some(decided) => log_decided(roots, HOW, decided, set),
                    None => {
                        let cli_dir =
                            claude_switch_core::account(&self.config, &account).ok().map(|a| a.cli_dir.clone());
                        log_handover(roots, HOW, &source, cli_dir.as_deref(), set);
                    }
                }
            }
            self.ask_tab_compact(tab, Some(&account));
            let scale = scale_words(set);
            let notice = if compact_in_place {
                format!("The context is at {percent}% {scale}. Compact this session in place to continue.")
            } else {
                let why = if wanted { " Approve a summary model once to let it run by itself." } else { "" };
                format!("The context is at {percent}% {scale}. Make a handover to continue in a new chat.{why}")
            };
            self.compact_notice(notice);
        }
    }

    fn start_auto_handover(
        &mut self,
        tab: u64,
        session: Session,
        account: String,
        percent: Option<u8>,
        sampled: Stamp,
        in_place: bool,
    ) {
        let Source::Real(roots) = &self.source else { return };
        let roots: Roots = roots.clone();
        let Some(t) = self.tabs.get_mut(tab) else { return };
        // A late report can invalidate this summary. A retry still has the note that triggered it.
        // For an idle offer (`percent.is_none()`), we never ask the cold session for a note: only a
        // note that already exists is used; otherwise the handover is built from the transcript alone.
        let (note, elapsed) = match &t.auto.note {
            Some(Note::Ready { session: of, note, elapsed }) if of.eq_ignore_ascii_case(&session.id) => {
                (note.clone(), *elapsed)
            }
            _ => (None, None),
        };
        // An agent that gave no note is not asked for one again at every try.
        if note.is_none() && !matches!(&t.auto.note, Some(Note::Ready { .. })) {
            t.auto.note = None;
        }
        let decided = t.auto.decided.take().filter(|d| d.session.eq_ignore_ascii_case(&session.id));
        let how = match (percent.is_some(), note.is_some()) {
            (true, true) => "automatic, with the agent's handover note",
            (true, false) => "automatic",
            (false, true) => "idle offer, with the agent's handover note",
            (false, false) => "idle offer",
        };
        let set = t.auto.effective_point(self.config.compact.auto_point);
        match &decided {
            Some(decided) => log_decided(&roots, how, decided, set),
            None => {
                let cli_dir = claude_switch_core::account(&self.config, &account).ok().map(|a| a.cli_dir.clone());
                log_handover(&roots, how, &session, cli_dir.as_deref(), set);
            }
        }
        let mut card = Card::new(&session.id, HandoverPhase::Summary, Instant::now());
        card.percent = percent;
        if note.is_some() {
            card.done.push((HandoverPhase::Note, elapsed));
        }
        let hard = decided.as_ref().is_some_and(|d| d.hard);
        if let Some(wait) = decided.and_then(|d| d.background_wait) {
            card.done.push((HandoverPhase::Background, Some(wait)));
        }
        let (writer, fell_back) = self.summary_writer(&roots, &account);
        let from = self.title_of(&session).to_owned();
        let goal = self.marks.goal(&session.id).map(str::to_owned);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let brief = t.auto.landing.of(&session.id).brief(session.clone(), from.clone(), goal, note.clone(), hard);
        // An idle offer the user took is written now, whatever failed before.
        let note_at = t.auto.note_turn;
        let brief = landing::Brief { may_pay: brief.may_pay || percent.is_none(), note_at, ..brief };
        let ready = brief.finished.is_some();
        let found = Arc::new(landing::Found::default());
        let finding = found.clone();
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            let cancelled = || cancel.cancelled();
            // Read here, off the window's thread: the new tab's agent is then known (review M4).
            let _ = claude_switch_core::sessions::agent_setting(&brief.session.file);
            landing::make(&brief, Some(&roots), |data| writer(data, &cancelled), &finding, &cancelled)
        });
        match job {
            Ok(job) => {
                let toast = match (percent, note.is_some()) {
                    (Some(percent), true) => {
                        format!("Context at {percent}%: automatic handover with the agent's note, making it…")
                    }
                    (Some(percent), false) => format!("Context at {percent}%: making a handover for a new chat…"),
                    (None, _) => "Making a handover from the transcript for a fresh session…".into(),
                };
                self.compact.auto.making = Some(Making {
                    card,
                    tab,
                    in_place,
                    session,
                    from,
                    account,
                    stamp: sampled,
                    job,
                    held: None,
                    found,
                    asked: percent.is_none(),
                    fell_back,
                });
                // With the summary there already it is a matter of seconds, and may be tried often.
                if !ready {
                    self.toast(toast, Instant::now());
                }
            }
            Err(_) => {
                if let Some(t) = self.tabs.get_mut(tab) {
                    t.handover_card = Some(card);
                }
                self.auto_failed(tab, &session.id, "Could not start the handover worker.");
            }
        }
    }

    /// What writes a summary for a tab of `account`, on a worker: the chosen writer first, then Claude
    /// (`helpers::handover_order`), without the local context, which each try adds anew.
    fn summary_writer(&self, roots: &Roots, account: &str) -> (SummaryWriter, Fallback) {
        let order = self.config.helpers.handover_order(&self.config.compact);
        let opencode_model = order.iter().find_map(|w| match w {
            claude_switch_core::helpers::Writer::OpenCode(model) => Some(model.clone()),
            claude_switch_core::helpers::Writer::Claude => None,
        });
        // The account the tab runs as writes (a transcript's folder cannot say: linked `projects`).
        let owners: Vec<_> = claude_switch_core::helpers::writer_accounts(&self.config, Some(account), account)
            .into_iter()
            .cloned()
            .collect();
        let fell_back = Fallback::default();
        let (noted, prefs, roots) = (fell_back.clone(), self.config.compact.clone(), roots.clone());
        let write = move |data: compact::Handover, cancelled: &dyn Fn() -> bool| {
            let focus = data.chosen_focus(&prefs).1;
            let data = data.defer_context();
            let opencode =
                opencode_model.as_deref().and_then(|model| Some((crate::compact_runner::opencode().ok()?, model)));
            let first = opencode
                .as_ref()
                .map(|(program, model)| crate::compact_runner::make(&roots, program, model, &data, &focus, cancelled));
            let model = opencode.as_ref().map(|(_, model)| (*model).to_owned()).unwrap_or_default();
            let claude_fallback = || {
                let program = crate::compact_runner::claude()?;
                crate::compact_runner::make_with_claude(&program, &owners, &data, &focus, cancelled)
            };
            write_in_order(first, Some(claude_fallback), cancelled(), |why| {
                *noted.lock().unwrap_or_else(|e| e.into_inner()) = Some((model, why))
            })
        };
        (Box::new(write), fell_back)
    }

    /// OpenCode failed and Claude was asked: said, and recorded so the next one goes to Claude at
    /// once instead of waiting on that model again.
    fn say_fell_back(&mut self, fell_back: &Fallback) {
        let fell_back = fell_back.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((model, why)) = fell_back {
            self.warn(
                "OpenCode did not write the handover",
                format!("{model} failed ({why}). Claude wrote it instead; Settings › Handovers can test it again."),
            );
            self.record_helper_run(model, Err(why));
        }
    }

    /// An automatic in-place handover of `session` waits for `why`, something only the tab shows:
    /// nothing is paid for meanwhile, the sample is read again at the next poll, the tab's mark
    /// says what it waits for, and a notice says so once per reason (a toast in the tab in front,
    /// a notice naming the session for a tab behind).
    fn auto_wait_blocked(&mut self, tab: u64, session: &str, why: &'static str) {
        let behind = self.tabs.active != Some(tab);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        t.auto.stamp = None;
        let new = t.auto.blocked.as_ref().is_none_or(|(of, was)| !of.eq_ignore_ascii_case(session) || *was != why);
        t.auto.blocked = Some((session.to_owned(), why));
        if !new {
            return;
        }
        self.log_not_landed(tab, session, why, Instant::now());
        let name = self.by_id.get(session).and_then(|&i| self.sessions.get(i)).map(|s| self.title_of(s).to_owned());
        if behind {
            let name = name.unwrap_or_else(|| "a tab".into());
            self.warn(
                "Automatic handover waiting",
                format!(
                    "The automatic handover of \"{name}\" waits in its tab: {why}. Nothing is paid for until then."
                ),
            );
        } else {
            self.toast(format!("Automatic handover waiting: {why}."), Instant::now());
        }
    }

    /// An automatic in-place handover stopped before `/clear` only for something its tab behind
    /// showed (`blocked`): the tab is watched again, automatically, and the next one waits for
    /// that before it is paid for, rather than asking with the dialog from then on (review C1).
    pub(crate) fn auto_wait_after_blocker(&mut self, tab: u64, session: &str, why: &'static str, chat_off: bool) {
        self.auto_retry(tab, session);
        if let Some(t) = self.tabs.get_mut(tab) {
            t.auto.blocked = Some((session.to_owned(), why));
            if chat_off {
                t.auto.chat_off = Some(session.to_owned());
            }
        }
    }

    /// Continues in place with a summary kept from an earlier try (`Kept`), checked before
    /// `/clear` against the transcript as that summary saw it, as a saved automatic one is.
    fn continue_kept(&mut self, tab: u64, session: &Session, kept: Kept, text: &str) {
        let Kept { file, stamp, saved, basis, names, .. } = kept;
        match self.continue_in_place(tab, session, names, text, (saved, basis)) {
            Ok(()) => {
                if let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
                    job.auto_basis = Some((file, stamp));
                    job.reused = true;
                }
                self.toast(
                    "Automatic handover: continuing with the handover made before, nothing paid again.".into(),
                    Instant::now(),
                );
            }
            Err(why) => self.auto_failed(
                tab,
                &session.id,
                &format!("The handover made before could not continue in its tab ({}).", why.trim_end_matches('.')),
            ),
        }
    }

    /// An automatic handover did not happen: say why and ask with the dialog next time, since the
    /// tab still runs with Claude Code's compaction off.
    fn auto_failed(&mut self, tab: u64, session: &str, why: &str) {
        self.log_not_landed(tab, session, why, Instant::now());
        if self.failed_out_of_usage(tab, session, why) {
            return;
        }
        self.auto_ask_again(tab, session);
        let text = format!("{why} Compaction stays off in this tab, so Switch asks with the handover dialog instead.");
        self.stop_handover_card(tab, &text);
        self.warn("Automatic handover failed", text);
    }

    /// The user cancelled an automatic handover of `session`: watch it again, asking first, but
    /// only once its context has grown (`TabAuto::regrown`), so the dialog does not pop at once.
    pub(crate) fn auto_rearm_after_cancel(&mut self, tab: u64, session: &str) {
        self.auto_ask_again(tab, session);
        if let Some(t) = self.tabs.get_mut(tab) {
            let context = t
                .pane
                .as_ref()
                .filter(|_| t.resume_id.as_deref() == Some(session))
                .and_then(|p| p.chat_info().effective_context());
            t.auto.regrow = Some((session.to_owned(), context));
        }
    }

    /// Watch `session` in `tab` again, asking first, once its context has grown: a handover
    /// that started for it is never started or offered again at the same context (the log of
    /// 2026-12-04 showed the dialog four times in four minutes at 248K).
    pub(crate) fn auto_ask_again(&mut self, tab: u64, session: &str) {
        if let Some(t) = self.tabs.get_mut(tab)
            && t.auto.done.as_deref() == Some(session)
        {
            t.auto.ask = true;
            if t.auto.has_note(session) {
                t.auto.note = None;
            }
        }
        self.auto_retry(tab, session);
        self.auto_hold_until_grown(tab, session);
    }

    /// The next start for `session` waits until its context has grown ([`TabAuto::regrown`]):
    /// a summary dropped or a handover stopped is not followed at once by another (the log of
    /// 2026-12-04 showed three automatic starts of one session in eight minutes).
    fn auto_hold_until_grown(&mut self, tab: u64, session: &str) {
        if let Some(t) = self.tabs.get_mut(tab)
            && t.auto.done.is_none()
            && !t.auto.regrow.as_ref().is_some_and(|(of, _)| of.eq_ignore_ascii_case(session))
        {
            t.auto.regrow = Some((session.to_owned(), None));
        }
    }

    pub(crate) fn auto_retry(&mut self, tab: u64, session: &str) {
        if let Some(t) = self.tabs.get_mut(tab)
            && t.auto.done.as_deref() == Some(session)
        {
            t.auto.done = None;
            t.auto.stamp = None;
        }
    }

    /// At exit a finished result may not yet belong to a tab. Keep it for review without
    /// running the normal completion handler, which would start a handover.
    pub(crate) fn keep_finished_auto_on_exit(&mut self) {
        if let Some(making) = self.compact.auto.making.take_if(|m| !m.job.running())
            && let Some(Ok(landing::End::Ready(done))) = making.job.take()
            && coverage(&making.session.file, done.stamp) != Cover::Changed
        {
            self.compact.unsaved.push((making.session.id, done.text));
        }
    }

    /// The finished automatic summary, if any. While its tab's identity is being rechecked (the
    /// tab has no session ID meanwhile) it is held, up to [`IDENTITY_HOLD`]: the time to look again.
    pub(crate) fn take_auto_handover(&mut self, now: Instant) -> Option<Instant> {
        let making = self.compact.auto.making.as_mut().filter(|m| !m.job.running())?;
        let unverified = self.tabs.get(making.tab).is_some_and(|t| {
            runs(t) && t.in_place.is_none() && t.pane.as_ref().is_some_and(|p| p.chat.identity_unverified)
        });
        if unverified {
            let since = *making.held.get_or_insert(now);
            if now < since + IDENTITY_HOLD {
                return Some((now + POLL).min(since + IDENTITY_HOLD));
            }
        }
        let Making { tab, in_place, session, from, account, job, card, found, asked, fell_back, .. } =
            self.compact.auto.making.take()?;
        self.say_fell_back(&fell_back);
        let end = job.take().unwrap_or_else(|| Err("The handover worker stopped.".to_owned().into()));
        let Some(t) = self.tabs.get_mut(tab) else {
            // Closed meanwhile: a handover that is ready stays in the list. One that is not has its
            // summary on disk, for when the session is opened again.
            match end {
                Ok(landing::End::Ready(done)) => self.auto_kept(tab, &session.id, "the tab was closed", &done.text),
                Ok(_) => self.log_not_landed(tab, &session.id, "the tab was closed", now),
                Err(e) => self.log_not_landed(tab, &session.id, &format!("the tab was closed; {}", e.why), now),
            }
            return None;
        };
        t.handover_card = Some(card);
        // An idle offer the user took: a failure is said at once, not tried again by itself.
        if let (true, Err(failure)) = (asked, &end) {
            self.auto_failed(tab, &session.id, &failure.why);
            return None;
        }
        // Written since: the summary stays, and the next try adds what came in.
        let done = self.landing_ended(tab, &session.id, &found, end).filter(|done| {
            let covered = covers(&session.file, done.stamp);
            if !covered {
                self.auto_land_again(tab, &session.id, WENT_ON, LAND_AGAIN);
            }
            covered
        });
        let Some(landing::Done { text, stamp: sampled, .. }) = done else {
            // It is tried again: a "stopped" card could stay for good if the handover is no longer due.
            // One that is asked about from now on keeps the card that says so.
            if let Some(t) = self.tabs.get_mut(tab).filter(|t| !t.auto.ask) {
                t.handover_card = None;
            }
            if asked {
                // The chat is in use again, and below its point nothing tries again by itself.
                if let Some(t) = self.tabs.get_mut(tab) {
                    t.auto.landing.of(&session.id).why = None;
                }
                self.warn(
                    "The chat went on",
                    "It was used while its handover was made, so it stays here. The summary is kept for the next handover."
                        .into(),
                );
            }
            return None;
        };
        if let Some(card) = self.tabs.get_mut(tab).and_then(|t| t.handover_card.as_mut()) {
            card.advance(HandoverPhase::Save, now);
        }
        if let Some(why) = self.auto_blocked(tab, &session.id) {
            self.auto_kept(tab, &session.id, why, &text);
            return None;
        }
        let result =
            self.open_auto_handover((tab, in_place, asked), &session, (&from, &account), &text, sampled.1, sampled);
        match result {
            Ok(true) => {}
            Ok(false) => {
                if let Some(t) = self.tabs.get_mut(tab) {
                    t.handover_card = None;
                    t.auto.note = None;
                    t.auto.landing = Landing::default();
                }
                // The old tab stays open: after a restart it must not go on from the same summary.
                if let Source::Real(roots) = &self.source {
                    compact::Finished::forget(roots, &session.id);
                }
                self.toast("Handed over: the new chat continues from a summary.".into(), Instant::now());
            }
            Err(e) => self.auto_failed(tab, &session.id, &e),
        }
        None
    }

    /// A finished automatic summary of `session` (as at `sampled`) for `tab`, for tests.
    #[cfg(test)]
    pub(crate) fn finished_auto_summary(&mut self, tab: u64, session: Session, text: &str, sampled: Stamp) {
        let text = text.to_owned();
        let job = Job::start(
            || {},
            move |_, _| {
                let done = landing::Done { text, stamp: sampled, finished: None, fell_back: None };
                Ok(landing::End::Ready(Box::new(done)))
            },
        )
        .unwrap();
        while job.running() {
            std::thread::sleep(Duration::from_millis(2));
        }
        let card = Card::new(&session.id, HandoverPhase::Summary, Instant::now());
        let (from, account) = (session.title.clone(), "main".to_owned());
        self.compact.auto.making = Some(Making {
            card,
            tab,
            in_place: self.tabs.get(tab).is_some_and(|t| {
                t.effective_continue_in(self.config.compact.continue_in()) != ContinueIn::NewTab
                    && t.can_continue_in_place(&session.id)
            }),
            session,
            from,
            account,
            stamp: sampled,
            job,
            held: None,
            found: Default::default(),
            asked: false,
            fell_back: Default::default(),
        });
    }

    /// An automatic summary of `session` (as at `sampled`) for `tab` still being made: its worker
    /// waits until it is cancelled. For tests.
    #[cfg(test)]
    pub(crate) fn making_auto_summary(&mut self, tab: u64, session: Session, sampled: Stamp) {
        let job = Job::start(
            || {},
            move |cancel, _| {
                while !cancel.cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(landing::End::Moved(None))
            },
        )
        .unwrap();
        let card = Card::new(&session.id, HandoverPhase::Summary, Instant::now());
        let (from, account) = (session.title.clone(), "main".to_owned());
        self.compact.auto.making = Some(Making {
            card,
            tab,
            in_place: true,
            session,
            from,
            account,
            stamp: sampled,
            job,
            held: None,
            found: Default::default(),
            asked: false,
            fell_back: Default::default(),
        });
    }

    #[cfg(test)]
    pub(crate) fn auto_summary_pending(&self) -> bool {
        self.compact.auto.making.is_some()
    }

    #[cfg(test)]
    pub(crate) fn auto_lands_later(&self, tab: u64) -> Option<&'static str> {
        self.tabs.get(tab)?.auto.landing.why
    }

    /// `body` as the finished summary of `file` as it is now, for the next try. For tests.
    #[cfg(test)]
    pub(crate) fn keep_summary(&mut self, tab: u64, session: &str, file: &std::path::Path, body: &str) {
        let finished = landing::finished_for_test(session, file, body);
        self.tabs.get_mut(tab).unwrap().auto.landing.of(session).finished = Some(finished);
    }

    /// A try with `body` as the finished summary of `file` as it is now (`None`: the one kept
    /// from before), run to its end. For tests.
    #[cfg(test)]
    pub(crate) fn try_landing(&mut self, tab: u64, session: &Session, body: Option<&str>) {
        let sampled = stamp(&session.file).unwrap();
        self.tabs.get_mut(tab).unwrap().auto.done = Some(session.id.clone());
        if let Some(body) = body {
            self.keep_summary(tab, &session.id, &session.file, body);
        }
        self.start_auto_handover(tab, session.clone(), "main".into(), Some(40), sampled, true);
        while self.compact.auto.making.as_ref().is_some_and(|m| m.job.running()) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Continues in place, or, if that cannot start (the tab's identity recheck failed, marks
    /// are read-only, the tab closed), keeps the paid summary while it covers the session.
    pub(crate) fn auto_in_place_or_keep(
        &mut self,
        tab: u64,
        session: &Session,
        names: (String, String),
        text: &str,
        (basis, sampled): (u64, Stamp),
    ) {
        if let Err(why) = self.continue_auto_in_place(tab, session, names, text, basis, sampled) {
            let why = format!("it could not continue in that tab ({})", why.trim_end_matches('.'));
            if covers(&session.file, sampled) {
                self.auto_kept(tab, &session.id, &why, text);
            } else {
                self.auto_land_again(tab, &session.id, WENT_ON, LAND_AGAIN);
            }
        }
    }

    /// The left-transcript cursors the worker would settle now, for tests.
    #[cfg(test)]
    pub(crate) fn settling_tabs(&self) -> usize {
        self.tabs.list.iter().filter(|t| t.auto.managed && t.auto.settling()).count()
    }

    /// Why a finished summary of an unchanged session cannot go on in its tab, if it cannot.
    fn auto_blocked(&self, tab: u64, session: &str) -> Option<&'static str> {
        let Some(t) = self.tabs.get(tab) else { return Some("the tab was closed") };
        if !runs(t) {
            Some("the tab's program ended")
        } else if t.pane.as_ref().is_some_and(|p| p.chat.identity_unverified) {
            Some("the tab's session could not be verified")
        } else if t.resume_id.as_deref() != Some(session) {
            Some("the tab went on to another session")
        } else if t.in_place.is_some() {
            Some("another handover is continuing in that tab")
        } else if self.handover_continuing(session).is_some() {
            Some("a handover of this session is already continuing in its tab")
        } else {
            None
        }
    }

    /// A paid summary that still covers its session but cannot go on: saved, named, and the tab
    /// asks next time.
    fn auto_kept(&mut self, tab: u64, session: &str, why: &str, text: &str) {
        self.log_not_landed(tab, session, why, Instant::now());
        self.auto_ask_again(tab, session);
        let saved = match &self.source {
            Source::Real(roots) => compact::save(roots, session, text).map_err(|e| e.to_string()),
            _ => Err("there is no handover folder".into()),
        };
        let text = match saved {
            Ok(file) => {
                if let Some(card) = self.tabs.get_mut(tab).and_then(|t| t.handover_card.as_mut())
                    && card.current == HandoverPhase::Save
                    && card.failure.is_none()
                {
                    card.advance(HandoverPhase::Fresh, Instant::now());
                }
                crate::handover_in_place::failure_text(why, &file)
            }
            Err(e) => {
                self.compact.unsaved.push((session.into(), text.into()));
                crate::handover_in_place::failure_text(
                    &format!("{why}, and the handover could not be saved: {e}; Switch will retry the save on exit"),
                    std::path::Path::new(""),
                )
            }
        };
        self.stop_handover_card(tab, &text);
        self.warn("Automatic handover did not continue", text);
    }

    fn open_auto_handover(
        &mut self,
        (source_tab, in_place, asked): (u64, bool, bool),
        session: &Session,
        (from, account): (&str, &str),
        text: &str,
        basis: u64,
        sampled: Stamp,
    ) -> Result<bool, String> {
        let Source::Real(roots) = &self.source else { return Err("Demo".into()) };
        let roots = roots.clone();
        crate::compact_open::validate_prompt(text)?;
        let name = crate::compact_open::names::suggest(from);
        // In place by default: the same tab and process continue (`handover_in_place`).
        if in_place {
            self.auto_in_place_or_keep(source_tab, session, (from.to_owned(), name), text, (basis, sampled));
            if let Some(job) = self
                .tabs
                .get_mut(source_tab)
                .and_then(|t| t.in_place.as_mut())
                .filter(|job| job.from_session == session.id)
            {
                job.seen.user_requested = asked;
            }
            return Ok(true);
        }
        let saved = compact::save_unopened(&roots, &session.id, text)
            .map_err(|e| format!("Could not keep the handover: {e}"))?;
        let percent = self.tabs.get_mut(source_tab).and_then(|t| t.handover_card.as_mut()).and_then(|card| {
            card.advance(HandoverPhase::Fresh, Instant::now());
            card.percent
        });
        // As a manual handover: the session's own agent first, then the Settings default.
        let own = claude_switch_core::sessions::agent_setting(&session.file);
        let found = || {
            claude_switch_core::account(&self.config, account)
                .map(|target| crate::compact_dialog::agents::discover(&roots, target, &session.cwd, || false))
                .unwrap_or_default()
        };
        let (agent, _) = crate::compact_dialog::agents::pick(
            None,
            own.as_deref(),
            self.config.compact.default_agent.as_deref(),
            found,
            account,
        );
        let _ = sampled;
        self.open_handover_when_ready(
            Instant::now(),
            crate::compact_open::HandoverOpen {
                session: session.clone(),
                names: (from.to_owned(), name),
                account: account.to_owned(),
                text: text.to_owned(),
                saved,
                agent,
                percent,
                json_once: false,
                delete_original: None,
                expected_marks: None,
                coverage_basis: Some((basis, false)),
                source_digest: None,
            },
        )?;
        // Automatic handovers keep the original at handover time so the successor can read its
        // transcript; periodic cleanup recycles it once the successor ends or hands over again
        // (owner, 2026-12-14).
        Ok(false)
    }

    /// Shown live tab whose transcript should be sampled off the UI thread for the idle handover
    /// offer (e.g. a terminal tab whose Session view is hidden so `pane.model.chat` is not polled).
    fn idle_sample_target(&self) -> Option<(u64, String, PathBuf, Option<Stamp>)> {
        if !self.config.compact.idle_offer || !self.terminal_shown() {
            return None;
        }
        let tab = self.tabs.shown()?;
        if !runs(tab) || tab.signing_in || tab.in_place.is_some() {
            return None;
        }
        let session = tab.resume_id.clone()?;
        let pane = tab.pane.as_ref()?;
        let file = pane.verified_transcript()?.to_owned();
        // When Chat or Session view is actively polling, `pane.chat_info()` already stays current.
        if pane.chat.enabled && pane.chat_info().usage_ms.is_some() {
            return None;
        }
        let old = tab.auto.idle_sample.as_ref().filter(|s| s.session == session).map(|s| s.stamp);
        Some((tab.id, session, file, old))
    }

    /// Whether `tab` should offer a handover after a long idle at `(now, now_ms)`.
    pub(crate) fn tab_idle_offer(
        &self,
        tab: &crate::tabs::Tab,
        now: Instant,
        now_ms: i64,
    ) -> Option<rollover::IdleOffer> {
        let sample = self.idle_chat(tab)?;
        let dismissed = tab.auto.idle_dismissed.as_ref().map(|(s, ms)| (s.as_str(), *ms));
        let facts = rollover::IdleFacts {
            enabled: self.config.compact.idle_offer,
            threshold: self.config.compact.idle_tokens,
            session: sample.session,
            context: sample.context,
            estimated: sample.estimated,
            usage_ms: sample.usage_ms,
            now_ms,
            ttl: sample.ttl,
            ended: sample.ended,
            busy: sample.busy,
            dismissed,
        };
        rollover::idle_offer(&facts, &tab.auto.chain, now)
    }

    fn idle_chat<'a>(&self, tab: &'a crate::tabs::Tab) -> Option<IdleChat<'a>> {
        if !self.config.compact.idle_offer || self.source.is_demo() {
            return None;
        }
        if tab.native.is_some() { self.native_idle_sample(tab) } else { self.claude_idle_sample(tab) }
    }

    // Wake the window at cache expiry even if automatic compaction is off. The timer
    // only requests a redraw. The bar rechecks all facts, including the wall clock.
    pub(crate) fn idle_offer_deadline(&self, now: Instant) -> Option<Instant> {
        let sample = self.idle_chat(self.tabs.shown()?)?;
        let due = sample.usage_ms.checked_add(i64::try_from(sample.ttl.as_millis()).ok()?)?;
        let remaining = u64::try_from(due).ok()?.checked_sub(claude_switch_core::usage::now_ms())?;
        now.checked_add(Duration::from_millis(remaining))
    }

    fn claude_idle_sample<'a>(&self, tab: &'a crate::tabs::Tab) -> Option<IdleChat<'a>> {
        if !runs(tab) || tab.signing_in {
            return None;
        }
        let session = tab.resume_id.as_deref()?;
        let pane = tab.pane.as_ref()?;
        let chat_info = pane.chat_info();
        let from_chat = chat_info.effective_context().zip(chat_info.usage_ms).map(|(context, usage_ms)| {
            (context, usage_ms, chat_info.cache_ttl, chat_info.pending.is_none() && chat_info.turn_closed())
        });
        let from_sample = tab
            .auto
            .idle_sample
            .as_ref()
            .filter(|s| s.session.eq_ignore_ascii_case(session))
            .and_then(|s| s.context.zip(s.usage_ms).map(|(c, ms)| (c, ms, s.cache_ttl, s.ended)));
        let (context, usage_ms, cache_ttl, ended) = match (from_chat, from_sample) {
            (Some(a), Some(b)) => {
                if a.1 >= b.1 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        let busy = tab.in_place.is_some()
            || self.auto_handover_making(tab.id)
            // Its summary is being written ahead: the offer comes once it is there, to go with it.
            || self.compact.auto.ahead.as_ref().is_some_and(|a| a.session.eq_ignore_ascii_case(session))
            || self.handover_continuing(session).is_some()
            || self.compact.jobs.of(session).is_some()
            || tab.auto.note.as_ref().is_some_and(|n| !matches!(n, Note::Ready { .. }))
            || pane.chat.idle_busy()
            || tab.stream.as_ref().is_some_and(|st| !st.session.at_rest() || st.session.hold().is_some());
        Some(IdleChat {
            session,
            context,
            estimated: false,
            usage_ms,
            ttl: cache_ttl.unwrap_or(rollover::CACHE_TTL_1H),
            ended,
            busy,
        })
    }

    fn idle_compacts_here(&self, id: u64, session: &str) -> bool {
        self.tabs.get(id).is_some_and(|t| {
            t.native.is_some() || rollover_compact_in_place(self.config.compact.continue_in(), t, session)
        })
    }

    pub(crate) fn idle_send_notice(&self, now: Instant) -> Option<&'static str> {
        let (id, offer) = self.shown_idle_offer(now)?;
        Some(idle_notice(self.idle_compacts_here(id, &offer.session)))
    }

    /// The idle handover offer for the currently shown tab, if any.
    pub(crate) fn shown_idle_offer(&self, now: Instant) -> Option<(u64, rollover::IdleOffer)> {
        if !self.terminal_shown() {
            return None;
        }
        let tab = self.tabs.shown()?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())?;
        self.tab_idle_offer(tab, now, now_ms).map(|offer| (tab.id, offer))
    }

    /// "Continue here" on the idle handover offer: dismiss it for this idle period.
    pub(crate) fn dismiss_idle_offer(&mut self, now: Instant) {
        let Some((tab_id, offer)) = self.shown_idle_offer(now) else { return };
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.auto.idle_dismissed = Some((offer.session, offer.usage_ms));
            if let Some(pane) = tab.opencode_chat.as_mut() {
                pane.set_idle_notice(None);
            }
        }
    }

    /// "Hand over" on the idle handover offer: starts Switch's in-place handover using the
    /// transcript alone (or an already-recorded note), never sending a request to the cold session.
    pub(crate) fn accept_idle_offer(&mut self, now: Instant) {
        let Some((tab_id, offer)) = self.shown_idle_offer(now) else { return };
        if self.tabs.get(tab_id).is_some_and(|t| t.native.is_some()) {
            self.dismiss_idle_offer(now);
            self.ask_native_compaction(tab_id);
            return;
        }
        if self.compact.auto.making.is_some()
            || self.handover_continuing(&offer.session).is_some()
            || self.compact.jobs.of(&offer.session).is_some()
        {
            self.toast("A handover is already in progress.".into(), now);
            return;
        }
        if self.idle_out_of_usage(now, tab_id, (&offer.session, offer.usage_ms)) {
            return;
        }
        let Some(tab) = self.tabs.get(tab_id) else { return };
        let global_continue = self.config.compact.continue_in();
        let in_place = rollover_in_place(global_continue, tab, &offer.session);
        let compact_in_place = rollover_compact_in_place(global_continue, tab, &offer.session);
        if in_place && let Some(why) = self.in_place_blocker(tab_id, &offer.session) {
            self.toast(format!("Cannot start handover yet: {why}."), now);
            return;
        }
        let Some(account) = tab.account.clone() else { return };
        let Some(source) = self.by_id.get(&offer.session).and_then(|&i| self.sessions.get(i)).cloned() else {
            self.toast("Could not find this session's transcript for handover.".into(), now);
            return;
        };
        let Some(sampled) = stamp(&source.file) else {
            self.toast("Could not read this session's transcript for handover.".into(), now);
            return;
        };
        if let Some(t) = self.tabs.get_mut(tab_id) {
            t.auto.idle_dismissed = Some((offer.session.clone(), offer.usage_ms));
            t.auto.done = Some(offer.session.clone());
            t.auto.background = None;
            t.auto.blocked = None;
            t.auto.chain.rolled(&offer.session, now);
        }
        if let Source::Real(roots) = &self.source
            && let Some(dir) = crate::rollover_hook::state_dir(roots)
        {
            crate::rollover_hook::forget(&dir, &offer.session);
        }
        if compact_in_place {
            if let Err(why) = self.start_compact_in_place(tab_id, &source, "idle offer, compact in place", true, None) {
                self.auto_failed(tab_id, &offer.session, &why);
            }
            return;
        }
        self.start_auto_handover(tab_id, source, account, None, sampled, in_place);
    }

    /// Draws the non-modal cold-cache handover offer bar at the top of the shown tab, if due.
    pub(crate) fn draw_idle_handover_bar(
        &mut self,
        p: &mut mdshared_ui::gfx::Painter,
        top: f32,
        w: f32,
        now: Instant,
    ) -> f32 {
        use mdshared_ui::gfx::Rect;
        use mdshared_ui::infobar::{ActionKind, Hit, InfoBar, Look, Severity, draw_infobar_with};
        const IDLE_ACCEPT: u32 = 1;
        const IDLE_DISMISS: u32 = 2;
        let shown = self.shown_idle_offer(now);
        if let Some(pane) = self.tabs.shown_mut().filter(|t| t.native.is_some()).and_then(|t| t.opencode_chat.as_mut())
        {
            pane.set_idle_notice(shown.as_ref().map(|_| idle_notice(true)));
        }
        let Some((tab_id, offer)) = shown else { return top };
        let compact_in_place = self.idle_compacts_here(tab_id, &offer.session);
        let text = if compact_in_place {
            rollover::idle_compact_offer_text(&offer)
        } else {
            rollover::idle_offer_text(&offer)
        };
        let accept = if compact_in_place { "Compact here" } else { "Hand over" };
        let bar = InfoBar::new(Severity::Info, "", text)
            .closable(false)
            .inline_actions(true)
            .action_with(IDLE_ACCEPT, accept, ActionKind::Accent)
            .action_with(IDLE_DISMISS, "Continue here", ActionKind::Subtle);
        let bw = (w - 16.0).max(0.0);
        let r = Rect::new(8.0, top + 8.0, bw, bar.height(p, bw));
        let pal = *self.pal();
        if !self.chat_active() && !self.opencode_chat_active() {
            let s = self.terminal_scheme();
            p.fill(Rect::new(0.0, top, w, r.bottom() + 8.0 - top), s.background);
        }
        let hover = match self.hover {
            Some(crate::state::Target::IdleHandoverAccept) => Some(Hit::Action(IDLE_ACCEPT)),
            Some(crate::state::Target::IdleHandoverDismiss) => Some(Hit::Action(IDLE_DISMISS)),
            _ => None,
        };
        draw_infobar_with(p, &pal, r, &bar, Look { hover, ..Look::default() });
        let parts = bar.parts(p, r);
        for (id, rr) in parts.actions {
            let target = if id == IDLE_ACCEPT {
                crate::state::Target::IdleHandoverAccept
            } else {
                crate::state::Target::IdleHandoverDismiss
            };
            self.hits.push((rr, target));
        }
        r.bottom() + 8.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_started_before_automatic_handover_says_once_that_claude_code_still_compacts_it() {
        use std::sync::Arc;

        use claude_switch_stream::child::Link;
        use claude_switch_stream::fake::Fake;

        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let root = crate::testing::unique("cs-unwatched");
        let open = |st: &mut AppState, managed: bool, running: bool| {
            let mut term = Term::empty((8, 4));
            if running {
                let link: Arc<dyn Link + Sync> = Arc::new(Fake::new());
                term.program = Some(link);
            }
            let new = NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
            let id = st.tabs.open(new, term);
            let pane = st.new_session_pane(crate::view::model::Source::File(root.join("t.jsonl")), root.clone());
            let tab = st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            tab.auto.managed = managed;
            id
        };
        let old = open(&mut st, false, true);
        let watched = open(&mut st, true, true);
        let ended = open(&mut st, false, false);
        st.config.compact.auto = AutoHandover::Automatic;
        assert!(!st.tell_unwatched(), "never in the demo, whose tabs all run without the variable");
        assert!(tell_unwatched_in(&mut st.tabs.list));
        let notice = |st: &AppState, id: u64| st.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.unwatched;
        assert!(notice(&st, old), "the tab Claude Code still compacts says so");
        assert!(!notice(&st, watched) && !notice(&st, ended));
        // Once: dismissed, it does not come back, and a woken process of the tab keeps it told.
        st.tabs.get_mut(old).unwrap().pane.as_mut().unwrap().chat.unwatched = false;
        assert!(!tell_unwatched_in(&mut st.tabs.list));
        assert!(!notice(&st, old));
        let tab = st.tabs.get_mut(old).unwrap();
        tab.auto = tab.auto.relaunched(false, false);
        assert!(!tell_unwatched_in(&mut st.tabs.list));
        // The setting goes Off: the notice is taken back, and said again once it is on again.
        st.tabs.get_mut(old).unwrap().pane.as_mut().unwrap().chat.unwatched = true;
        assert!(untell_unwatched_in(&mut st.tabs.list));
        assert!(!notice(&st, old));
        assert!(tell_unwatched_in(&mut st.tabs.list), "told again after the setting came back");
        assert!(notice(&st, old));
        // A JSON tab runs through its program link, as these tabs do: it is told the same way.
        assert!(st.tabs.get(old).unwrap().term.program.is_some());
    }

    #[test]
    fn a_cancelled_automatic_handover_waits_for_the_context_to_grow() {
        let big = (1_000_000, 800_000);
        let mut auto = TabAuto { regrow: Some(("s".into(), None)), ..Default::default() };
        assert!(auto.held_by_regrow("s", 150_000, big), "just cancelled");
        assert!(!auto.regrown("s", 150_000, big), "the first sample sets the base");
        assert!(!auto.regrown("S", 150_000 + rollover::REGROW - 1, big));
        assert!(auto.held_by_regrow("s", 150_000 + rollover::REGROW - 1, big));
        assert!(auto.regrown("s", 150_000 + rollover::REGROW, big), "grown: decided on again");
        assert!(auto.regrow.is_none() && auto.regrown("s", 1, big));
        let mut auto = TabAuto { regrow: Some(("s".into(), Some(10))), ..Default::default() };
        assert!(auto.regrown("other", 10, big), "another session is not held");
        // A small window near its threshold: the level stays below the window.
        let small = (200_000, 190_000);
        let mut auto = TabAuto { regrow: Some(("s".into(), None)), ..Default::default() };
        assert!(!auto.regrown("s", 190_000, small));
        assert!(auto.regrown("s", 195_000, small), "reached before the window is full");
        // Cancelled past that level (review F11): not again at the same context.
        let mut auto = TabAuto { regrow: Some(("s".into(), None)), ..Default::default() };
        assert!(!auto.regrown("s", 410_000, (410_000, 367_000)));
        assert!(!auto.regrown("s", 410_000, (410_000, 367_000)) && auto.regrow.is_some());
        assert!(auto.regrown("s", 414_000, (414_000, 367_000)));
        // Compacted after the cancel: the normal threshold applies again.
        let mut auto = TabAuto { regrow: Some(("s".into(), Some(400_000))), ..Default::default() };
        assert!(!auto.held_by_regrow("s", 50_000, big));
        assert!(auto.regrown("s", 50_000, big) && auto.regrow.is_none());
    }

    #[test]
    fn a_tab_held_after_a_cancel_is_not_about_to_hand_over_in_either_mode() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.config.compact.auto_point = HardPoint::Percent(60);
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        {
            let t = st.tabs.get_mut(tab).unwrap();
            t.auto.managed = true;
            t.resume_id = Some("s".into());
        }
        let model = None; // A 200K window: the threshold at 120K, room for the band.
        let context = 125_000;
        let text = format!("Step 3 is next; the tests pass so far.\n{}", rollover::MARKER);
        let answer = Some((u64::MAX, text.as_str()));
        for mode in [rollover::Mode::Fixed, rollover::Mode::Agent] {
            st.config.compact.trigger = mode;
            st.tabs.get_mut(tab).unwrap().auto.regrow = None;
            let t = st.tabs.get(tab).unwrap();
            let before =
                (st.auto_handover_reached(t, context, model), st.auto_rollover_marked(t, context, model, answer));
            st.tabs.get_mut(tab).unwrap().auto.regrow = Some(("s".into(), Some(context)));
            let t = st.tabs.get(tab).unwrap();
            assert!(!st.auto_handover_reached(t, context, model), "{mode:?}: held, not reached");
            assert!(!st.auto_rollover_marked(t, context, model, answer), "{mode:?}: held, no marker counts");
            assert!(before.0, "{mode:?}: reached without the gate");
            if mode == rollover::Mode::Agent {
                assert!(before.1, "agent: the marker counts without the gate");
            }
        }
    }

    #[test]
    fn ask_first_opens_the_handover_dialog_for_that_tab_once_per_session() {
        use crate::{dialogs::Dialog, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.get_mut(tab).unwrap().auto.managed = true;
        st.config.compact.auto = AutoHandover::Ask;
        st.dialog = Some(Dialog::About);
        st.auto_handover_due(tab, &session, 91, false);
        assert!(matches!(st.dialog, Some(Dialog::About)), "never over another dialog");
        assert_eq!(st.tabs.get(tab).unwrap().auto.done, None, "asked again later");
        st.dialog = None;
        st.auto_handover_due(tab, &session, 91, false);
        assert_eq!(st.compact_source(), Some((session.as_str(), Some(tab))));
        let Some(Dialog::Compact(dialog)) = &st.dialog else { panic!("handover dialog") };
        assert!(dialog.notice_text().is_some_and(|t| t.contains("91%")));
        let t = st.tabs.get(tab).unwrap();
        assert_eq!(t.auto.done, t.resume_id, "not again for this session");
        st.tabs.get_mut(tab).unwrap().resume_id = Some("another".into());
        let t = st.tabs.get(tab).unwrap();
        assert_ne!(t.auto.done, t.resume_id, "a new session in the tab is watched again");
    }

    #[test]
    fn only_switch_started_claude_tabs_get_compaction_off_while_on() {
        let mut st = AppState::new(
            Source::Real(Roots {
                home: crate::testing::native("C:/none").into(),
                appdata: crate::testing::native("C:/none").into(),
            }),
            None,
            Default::default(),
        );
        let mut launch = claude_switch_core::launch::shell(std::path::Path::new("C:/"));
        assert!(!st.auto_handover_env(&mut launch));
        assert!(!launch.env.contains_key(ENV.0));
        st.config.compact.auto = AutoHandover::Automatic;
        assert!(st.auto_handover_env(&mut launch));
        assert_eq!(launch.env.get(ENV.0).map(String::as_str), Some("1"));
    }

    #[test]
    fn a_cancel_near_capacity_can_be_rearmed_before_the_window_runs_out() {
        let mut auto = TabAuto { regrow: Some(("s".into(), Some(198_000))), ..Default::default() };
        assert!(!auto.regrown("s", 198_000, (200_000, 190_000)));
        assert!(auto.regrown("s", 199_500, (200_000, 190_000)));
    }

    fn sample(context: u64, ended: bool) -> Sample {
        Sample {
            tab: 1,
            session: "s".into(),
            stamp: Stamp(std::time::UNIX_EPOCH, 1),
            context,
            model: Some("claude-opus".into()),
            ended,
            background: Background::Unchecked,
            note_received: false,
            attachment_epoch: 0,
            answer: None,
            answer_at: None,
            turn: None,
            prompt: None,
            hook_answered: false,
            sent_back: false,
            summary: None,
        }
    }

    #[test]
    fn a_hook_answer_without_the_marker_is_no_note_while_work_is_open() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let ask = rollover::Decision::AskNote { percent: 80 };
        let now = Instant::now();
        let open = Background::Open(BackgroundWork::Shell);
        for (background, answer, ready) in [
            (open, "Waiting for the CI shell.", false),
            (open, &format!("Done so far.\n\n{}", rollover::MARKER)[..], true),
            (Background::Clear, "Done so far, next the docs.", true),
        ] {
            tab.auto.note = None;
            let s = Sample { background, answer: Some(answer.into()), turn: Some(5), ..sample(480_000, true) };
            let (due, changed) = rollover_due(tab, &s, ask.clone(), (true, true), now);
            assert!(changed);
            assert_eq!(due.is_some(), ready, "{answer}");
            assert_eq!(matches!(tab.auto.note, Some(Note::Ready { .. })), ready, "{answer}");
            assert_eq!(matches!(tab.auto.note, Some(Note::Ask { .. })), !ready, "{answer}");
        }
    }

    #[test]
    fn a_kept_note_is_dropped_once_a_user_prompt_starts_a_later_turn() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let prefs = compact::Preferences {
            auto: AutoHandover::Automatic,
            trigger: rollover::Mode::Agent,
            auto_point: HardPoint::Percent(50),
            ..Default::default()
        };
        let now = Instant::now();
        let noted = Sample {
            turn: Some(100),
            answer_at: Some(101),
            prompt: Some(100),
            answer: Some("Note".into()),
            ..sample(190_000, true)
        };
        tab.auto.receive_note(&noted, Some("Note".into()), now);
        for (prompt, dropped) in [(Some(100), false), (None, false), (Some(150), true)] {
            let later = Sample { turn: Some(200), prompt, answer: Some("Done.".into()), ..sample(190_000, true) };
            assert_eq!(overtaken(tab, &later), dropped, "{prompt:?}");
            if dropped {
                // Dropped before the sample is decided: no roll on the old note, the note is asked.
                assert!(tab.drop_rollover_note(now));
                let mut later = later;
                later.note_received = tab.auto.has_note("s");
                let decided = decision(&later, &prefs, &Limits::default(), &tab.auto.chain, now);
                assert!(matches!(decided, rollover::Decision::AskNote { .. }), "{decided:?}");
                assert_eq!(tab.auto.note_turn, None);
            }
        }
        // "No note" (the ask timed out) is never overtaken, or the ask would go again for ever.
        tab.auto.note = Some(Note::Ready { session: "s".into(), note: None, elapsed: None });
        tab.auto.note_turn = Some(100);
        assert!(!overtaken(tab, &Sample { prompt: Some(500), ..sample(190_000, true) }));
    }

    #[test]
    fn an_overtaken_note_is_dropped_before_the_sample_is_decided() {
        use crate::{tabs::NewTab, term::Term};
        let scratch = crate::testing::Scratch::created("rollover-overtaken");
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let file = scratch.join(format!("{session}.jsonl"));
        std::fs::write(&file, "").unwrap();
        let pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_owned());
        let mut term = Term::empty((80, 24));
        term.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let id = st.tabs.open(new, term);
        let tab = st.tabs.get_mut(id).unwrap();
        tab.pane = Some(pane);
        tab.auto.managed = true;
        tab.auto.attach(&session, || 0, Some(&file), false);
        tab.apply_live_identity(Some(&session));
        let prefs = &mut st.config.compact;
        prefs.auto = AutoHandover::Automatic;
        prefs.trigger = rollover::Mode::Agent;
        prefs.auto_point = HardPoint::Percent(50);
        prefs.model = "test/summary".into();
        prefs.consents.insert("test".into());
        // The agent's note, from the turn at 100; then the user typed a message at 150.
        let tab = st.tabs.get_mut(id).unwrap();
        let noted = Sample {
            session: session.clone(),
            turn: Some(100),
            answer_at: Some(101),
            prompt: Some(100),
            ..sample(95_000, true)
        };
        tab.auto.receive_note(&noted, Some("First note".into()), Instant::now());
        let auto = &tab.auto;
        let later = Sample {
            session: session.clone(),
            tab: id,
            stamp: stamp(&file).unwrap(),
            attachment_epoch: auto.attachment_epoch,
            answer: Some("Did what you asked.".into()),
            turn: Some(150),
            prompt: Some(150),
            background: Background::Clear,
            ..sample(100_000, true)
        };
        st.apply_auto_samples(Instant::now(), vec![(file.clone(), later, Limits::default())]);
        let tab = st.tabs.get(id).unwrap();
        assert!(matches!(tab.auto.note, Some(Note::Ask { .. })), "{:?}", tab.auto.note);
        assert!(tab.auto.done.is_none() && !st.auto_summary_pending(), "no handover on the old note");
    }

    /// Owner, 2026-12-07: a session whose automatic handover stopped after `/clear` asks in a
    /// reopened tab, whose own state is fresh, instead of starting the handover again.
    #[test]
    fn a_reopened_tab_asks_for_a_session_whose_handover_stopped_after_clear() {
        use crate::{tabs::NewTab, term::Term};
        let scratch = crate::testing::Scratch::created("rollover-stopped-after-clear");
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let file = scratch.join(format!("{session}.jsonl"));
        std::fs::write(&file, "").unwrap();
        let pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_owned());
        let mut term = Term::empty((80, 24));
        term.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let id = st.tabs.open(new, term);
        let tab = st.tabs.get_mut(id).unwrap();
        tab.pane = Some(pane);
        tab.auto.managed = true;
        tab.auto.attach(&session, || 0, Some(&file), false);
        tab.apply_live_identity(Some(&session));
        assert!(!tab.auto.ask, "a fresh tab");
        st.compact.auto.stopped_after_clear.push(session.to_uppercase());
        let auto = &st.tabs.get(id).unwrap().auto;
        let sample = Sample {
            session: session.clone(),
            tab: id,
            stamp: stamp(&file).unwrap(),
            attachment_epoch: auto.attachment_epoch,
            ..sample(100_000, true)
        };
        st.apply_auto_samples(Instant::now(), vec![(file.clone(), sample, Limits::default())]);
        assert!(st.tabs.get(id).unwrap().auto.ask, "asks, as the stopped tab did");
    }

    #[test]
    fn a_hook_answer_waits_while_switch_does_not_know_yet_whether_work_is_open() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.auto.hook_ask = Some("s".into());
        let s = Sample {
            background: Background::Scanning,
            answer: Some("Waiting for CI.".into()),
            ..sample(480_000, true)
        };
        let ask = rollover::Decision::AskNote { percent: 80 };
        assert_eq!(rollover_due(tab, &s, ask, (true, true), Instant::now()), (None, false));
        assert!(tab.auto.note.is_none() && tab.auto.hook_ask.is_some(), "the hook's ask is not used up");
    }

    #[test]
    fn automatic_handover_uses_the_note_and_waits_only_for_a_different_process() {
        use crate::{tabs::NewTab, term::Term};
        use rollover::Mode;
        let scratch = crate::testing::Scratch::created("rollover-open-agent");
        for (new_tab, mode, lost_left, consented) in [
            (false, Mode::Agent, false, true),
            (false, Mode::Agent, true, true),
            (false, Mode::Fixed, false, true),
            (true, Mode::Agent, false, true),
            (true, Mode::Fixed, false, true),
            // No OpenCode model approved: Claude writes, and the handover still starts.
            (false, Mode::Agent, false, false),
            (false, Mode::Fixed, false, false),
            (true, Mode::Agent, false, false),
            (true, Mode::Fixed, false, false),
        ] {
            let mut st = AppState::new(Source::Demo, Some(false), Default::default());
            st.apply_scan(crate::demo::scan(&st.config));
            let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
            let file = scratch.join(format!("{session}.jsonl"));
            std::fs::write(&file, launch("call", "agent")).unwrap();
            let pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_owned());
            let mut term = Term::empty((80, 24));
            term.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
            let new = NewTab {
                label: "t".into(),
                color: [0; 3],
                session: Some(session.clone()),
                account: Some("main".into()),
            };
            let id = st.tabs.open(new, term);
            let tab = st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            tab.auto.managed = true;
            if lost_left {
                tab.auto.attach("left", || 0, Some(&scratch.join("gone.jsonl")), false);
            }
            tab.auto.attach(&session, || 0, Some(&file), lost_left);
            tab.apply_live_identity(Some(&session));
            let prefs = &mut st.config.compact;
            prefs.auto = AutoHandover::Automatic;
            prefs.new_tab = new_tab;
            prefs.trigger = mode;
            prefs.auto_point = HardPoint::Percent(50);
            if consented {
                prefs.model = "test/summary".into();
                prefs.consents.insert("test".into());
            }
            assert!(scans_background(prefs), "the watcher scans for background work");
            // The agent marks an early break inside the window. Fixed mode reaches the hard point.
            let context = if mode == Mode::Agent { 95_000 } else { 100_000 };
            let poll = |st: &mut AppState, ended, answer: &str| {
                assert!(scans_background(&st.config.compact));
                let auto = &st.tabs.get(id).unwrap().auto;
                let sample = Sample {
                    session: session.clone(),
                    tab: id,
                    stamp: stamp(&file).unwrap(),
                    attachment_epoch: auto.attachment_epoch,
                    answer: Some(answer.into()),
                    background: scan_background(&auto.background_cursor, &file, 0, &|| false),
                    ..sample(context, ended)
                };
                st.apply_auto_samples(Instant::now(), vec![(file.clone(), sample, Limits::default())]);
            };
            let ready = if mode == Mode::Agent { "First note\n\nROLLOVER: READY" } else { "Turn finished" };
            poll(&mut st, false, ready);
            assert!(st.tabs.get(id).unwrap().auto.done.is_none());
            poll(&mut st, true, ready);
            if new_tab {
                let tab = st.tabs.get(id).unwrap();
                let card = st.rollover_card(tab, &session).unwrap();
                assert_eq!(card.current.label(), "Waiting for background work");
                let agent = mode == Mode::Agent;
                assert_eq!(card.done, if agent { vec![(HandoverPhase::Note, None)] } else { vec![] });
                assert!(tab.auto.done.is_none());
                // A job's report starts a turn: the wait and its clock go on through it.
                poll(&mut st, false, "");
                assert_eq!(st.rollover_card(st.tabs.get(id).unwrap(), &session).unwrap().since, card.since);
                poll(&mut st, true, "One job reported.");
                let tab = st.tabs.get(id).unwrap();
                assert!(tab.auto.done.is_none());
                if agent {
                    assert!(matches!(&tab.auto.note, Some(Note::Ready { note: Some(n), .. }) if n == "First note"));
                }
                assert_eq!(st.rollover_card(tab, &session).unwrap().since, card.since);
                let updated = if agent { "Updated note\n\nROLLOVER: READY" } else { "Turn finished" };
                poll(&mut st, true, updated);
                append(&file, &done("agent", "call"));
                poll(&mut st, true, if agent { "Last job reported." } else { "Turn finished" });
                let auto = &st.tabs.get(id).unwrap().auto;
                if agent {
                    assert!(matches!(&auto.note, Some(Note::Ready { note: Some(n), .. }) if n == "Updated note"));
                }
                assert!(auto.decided.as_ref().unwrap().background_wait.is_some());
            }
            assert_eq!(
                st.tabs.get(id).unwrap().auto.done.as_ref(),
                Some(&session),
                "{mode:?}, new tab {new_tab}, lost left {lost_left}, consented {consented}"
            );
        }
    }

    /// TODO 2462: a waiting agent delays a new process's handover as a running one does, and
    /// never starts, repeats or clears one.
    #[test]
    fn a_waiting_agent_only_delays_the_handover() {
        use crate::{tabs::NewTab, term::Term};
        use claude_switch_core::transcript::Subagent;
        let scratch = crate::testing::Scratch::created("rollover-waiting-agent");
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let file = scratch.join(format!("{session}.jsonl"));
        std::fs::write(&file, "").unwrap();
        let pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_owned());
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((80, 24)));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.pane = Some(pane);
        let kind = |b: Background| format!("{b:?}");
        let all = [
            Background::Unchecked,
            Background::Scanning,
            Background::Clear,
            Background::Open(BackgroundWork::Shell),
            Background::Unreadable,
        ];
        // No agent: nothing changes.
        for b in all {
            assert_eq!(kind(with_waiting_agents(tab, b, false)), kind(b));
        }
        let waiting = Subagent { id: "w".into(), waiting: true, recently_written: true, ..Subagent::default() };
        tab.pane.as_mut().unwrap().agents_mut().push(waiting);
        // Only Clear turns into open work, and only for a new process.
        for b in all {
            let want = if matches!(b, Background::Clear) { Background::Open(BackgroundWork::Agent) } else { b };
            assert_eq!(kind(with_waiting_agents(tab, b, false)), kind(want));
            assert_eq!(kind(with_waiting_agents(tab, b, true)), kind(b), "in place: as it was");
        }
        let now = Instant::now();
        let gate = |tab: &mut crate::tabs::Tab, at: Instant| {
            let b = with_waiting_agents(tab, Background::Clear, false);
            tab.auto.wait_for_background(&session, b, false, at)
        };
        assert_eq!(gate(tab, now), BackgroundGate::Wait);
        assert!(matches!(gate(tab, now + BACKGROUND_WAIT), BackgroundGate::Paused(_)), "told once at the deadline");
        assert_eq!(gate(tab, now + BACKGROUND_WAIT * 3), BackgroundGate::Wait, "then waits on, never clears");
        // Its end lets the handover go on.
        let agents = tab.pane.as_mut().unwrap().agents_mut();
        agents[0].waiting = false;
        agents[0].end = Some((
            claude_switch_core::transcript::AgentEnd::Finished,
            claude_switch_core::transcript::EndSource::Notification,
        ));
        assert_eq!(gate(tab, now + BACKGROUND_WAIT * 4), BackgroundGate::Clear);
    }

    #[test]
    fn the_background_card_says_it_checks_while_scanning_and_names_the_work_when_paused() {
        use crate::{tabs::NewTab, term::Term};
        let scratch = crate::testing::Scratch::created("rollover-card-scan");
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let file = scratch.join(format!("{session}.jsonl"));
        std::fs::write(&file, "").unwrap();
        let pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_owned());
        let mut term = Term::empty((80, 24));
        term.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let id = st.tabs.open(new, term);
        let tab = st.tabs.get_mut(id).unwrap();
        tab.pane = Some(pane);
        tab.auto.managed = true;
        tab.auto.attach(&session, || 0, Some(&file), false);
        tab.apply_live_identity(Some(&session));
        let prefs = &mut st.config.compact;
        prefs.auto = AutoHandover::Automatic;
        prefs.model = "test/summary".into();
        prefs.consents.insert("test".into());
        let until = Instant::now() + BACKGROUND_WAIT;
        let set = |st: &mut AppState, work, paused| {
            st.tabs.get_mut(id).unwrap().auto.background =
                Some(Waiting { session: session.clone(), work, until, paused });
            let card = st.rollover_card(st.tabs.get(id).unwrap(), &session).unwrap();
            (card.current.label(), card.waiting)
        };
        assert_eq!(set(&mut st, Background::Scanning, false), ("Checking for background work", None));
        // The note's check and its time go on the card while it waits for the work.
        let elapsed = Some(Duration::from_secs(7));
        st.tabs.get_mut(id).unwrap().auto.note =
            Some(Note::Ready { session: session.clone(), note: Some("Next: docs.".into()), elapsed });
        set(&mut st, Background::Open(BackgroundWork::Shell), false);
        let card = st.rollover_card(st.tabs.get(id).unwrap(), &session).unwrap();
        assert_eq!(card.done, [(HandoverPhase::Note, elapsed)]);
        assert_eq!(card.done[0].0.finished(), "Received the agent’s handover note");
        st.tabs.get_mut(id).unwrap().auto.note = None;
        assert_eq!(set(&mut st, Background::Open(BackgroundWork::Shell), false), ("Waiting for background work", None));
        assert_eq!(
            set(&mut st, Background::Open(BackgroundWork::Shell), true),
            ("Waiting for background work", Some("a background shell is still running"))
        );
    }

    #[test]
    fn hooked_tabs_get_the_line_at_the_window_and_threshold_the_ask_and_the_force_once_each() {
        use crate::rollover_hook::waiting;
        use crate::{tabs::NewTab, term::Term};
        use rollover::{Decision, Hint};
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000a1";
        let dir = std::env::temp_dir().join(format!("cs-rollover-hints-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let band = rollover::band(1_000_000, 400_000);
        let at = |context, ended| Sample { session: S.into(), ..sample(context, ended) };
        let hint = |tab: &mut crate::tabs::Tab, s: &Sample, d: Decision| {
            leave_hints(tab, s, &band, &d, (&dir, true, false, false))
        };
        assert_eq!(hint(tab, &at(350_000, false), Decision::Wait), None);
        assert!(!waiting(&dir, S, Hint::Line), "below the window");
        hint(tab, &at(370_000, false), Decision::Wait);
        assert!(waiting(&dir, S, Hint::Line));
        crate::rollover_hook::withdraw(&dir, S, Hint::Line);
        hint(tab, &at(380_000, false), Decision::Wait);
        assert!(!waiting(&dir, S, Hint::Line), "once in the window");
        hint(tab, &at(400_000, false), Decision::Wait);
        assert!(waiting(&dir, S, Hint::Line), "again at the threshold");
        assert!(waiting(&dir, S, Hint::Ask), "the Stop hook asks while the turn runs");
        let toast = hint(tab, &at(440_000, false), Decision::Force { percent: 44 });
        assert!(
            toast.is_some_and(|t| t.starts_with("Automatic handover:") && !t.contains("  ")),
            "one space between words"
        );
        assert!(waiting(&dir, S, Hint::Force));
        assert!(!waiting(&dir, S, Hint::Ask), "after a force the note is asked the usual way");
        assert_eq!(hint(tab, &at(450_000, false), Decision::Force { percent: 45 }), None, "forced once");
        assert!(!waiting(&dir, S, Hint::Ask) && tab.auto.hook_ask.is_none(), "and not asked by the hook after it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review F3, F63, F65 and F67 (2026-12-01).
    #[test]
    fn hints_never_stop_the_note_follow_the_turn_end_wait_for_growth_and_for_automatic() {
        use crate::rollover_hook::{leave, waiting};
        use crate::{tabs::NewTab, term::Term};
        use rollover::{Decision, Hint};
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000b1";
        const T: &str = "aaaaaaaa-0000-4000-8000-0000000000b2";
        let dir = std::env::temp_dir().join(format!("cs-rollover-hints2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let band = rollover::band(1_000_000, 400_000);
        let at = |session: &str, context, ended| Sample { session: session.into(), ..sample(context, ended) };
        let hint = |tab: &mut crate::tabs::Tab, s: &Sample, d: Decision, automatic: bool| {
            leave_hints(tab, s, &band, &d, (&dir, automatic, false, false))
        };
        // A force an earlier process of the session left is gone at the first look (F67).
        leave(&dir, S, Hint::Force, "").unwrap();
        hint(tab, &at(S, 350_000, false), Decision::Wait, true);
        assert!(!waiting(&dir, S, Hint::Force));
        // The turn that writes the asked-for note is never stopped (F3).
        tab.auto.note = Some(Note::Asked { session: S.into(), from: 0, at: Instant::now() });
        assert_eq!(hint(tab, &at(S, 440_000, false), Decision::Force { percent: 44 }, true), None);
        assert!(!waiting(&dir, S, Hint::Force));
        // Nor once its summary was written ahead. With both in, a turn that runs on is stopped.
        std::fs::write(dir.join("s.jsonl"), "{}\n").unwrap();
        let finished = landing::finished_for_test(S, &dir.join("s.jsonl"), "## Goal");
        tab.auto.landing.of(S).finished = Some(finished);
        assert_eq!(hint(tab, &at(S, 441_000, false), Decision::Force { percent: 44 }, true), None);
        tab.auto.note = Some(Note::Ready { session: S.into(), note: Some("Next: merge.".into()), elapsed: None });
        let said = hint(tab, &at(S, 442_000, false), Decision::Force { percent: 44 }, true).unwrap();
        assert!(said.contains("then hands over") && waiting(&dir, S, Hint::Force), "{said}");
        hint(tab, &at(S, 443_000, true), Decision::AskNote { percent: 44 }, true);
        tab.auto.landing = Landing::default();
        // A force no tool call took is taken back once the turn ended: it stops no later turn.
        tab.auto.note = None;
        assert!(hint(tab, &at(S, 445_000, false), Decision::Force { percent: 44 }, true).is_some());
        assert!(waiting(&dir, S, Hint::Force));
        hint(tab, &at(S, 446_000, true), Decision::AskNote { percent: 44 }, true);
        assert!(!waiting(&dir, S, Hint::Force));
        // Taken back, it is free again: a later turn past the limit is stopped too (V1-N3).
        assert!(hint(tab, &at(S, 447_000, false), Decision::Force { percent: 44 }, true).is_some());
        assert!(waiting(&dir, S, Hint::Force));
        hint(tab, &at(S, 448_000, true), Decision::AskNote { percent: 44 }, true);
        // Asking first: the window line, but neither the Stop hook's ask nor the force (F65).
        let mut chain = rollover::Chain::default();
        chain.rolled(S, Instant::now());
        chain.observe(T, 375_000);
        tab.auto.chain = chain;
        hint(tab, &at(T, 400_000, false), Decision::Wait, false);
        assert!(waiting(&dir, T, Hint::Line) && !waiting(&dir, T, Hint::Ask));
        assert_eq!(hint(tab, &at(T, 440_000, false), Decision::Force { percent: 44 }, false), None);
        assert!(!waiting(&dir, T, Hint::Force));
        // After a rollover the window's line waits until the session has grown, as its marker does
        // (F63).
        const U: &str = "aaaaaaaa-0000-4000-8000-0000000000b3";
        tab.auto.chain.rolled(T, Instant::now());
        tab.auto.chain.observe(U, 370_000);
        hint(tab, &at(U, 380_000, false), Decision::Wait, true);
        assert!(!waiting(&dir, U, Hint::Line), "not grown yet");
        hint(tab, &at(U, 390_000, false), Decision::Wait, true);
        // The third rapid session needs the user's decision before spending
        // any more work on a note or sending a Stop-hook instruction.
        hint(tab, &at(U, 450_000, false), Decision::Wait, true);
        assert!(!waiting(&dir, U, Hint::Line) && !waiting(&dir, U, Hint::Ask) && !waiting(&dir, U, Hint::Force));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review F18: the Stop hook's feedback after the turn's answer sends Claude back; the note is
    /// the answer that follows it.
    #[test]
    fn a_stop_hooks_feedback_reopens_the_turn_and_only_the_answer_after_it_answers_the_hook() {
        let chat = |latest| {
            let mut chat = claude_switch_core::transcript::ChatInfo::default();
            (chat.prompt, chat.latest, chat.context) = (Some(10), Some((latest, Phase::EndTurn)), Some(410_000));
            chat
        };
        let blocked = answered(chat(100), Some((100, "Done.".into())), Some(120), 0, false).unwrap();
        assert!(!blocked.ended && blocked.answer.is_none() && !blocked.hook_answered, "sent back");
        assert!(blocked.sent_back, "looked at again at each poll");
        // Nothing written since the feedback for `SENT_BACK_WAIT`: the turn died there (V1-N2).
        let died = answered(chat(100), Some((100, "Done.".into())), Some(120), 0, true).unwrap();
        assert!(died.ended && !died.sent_back && !died.hook_answered, "the blocked answer is no note");
        let note = answered(
            chat(200),
            Some((
                200,
                "Note.

ROLLOVER: READY"
                    .into(),
            )),
            Some(120),
            0,
            false,
        )
        .unwrap();
        assert!(note.ended && note.hook_answered && note.answer.is_some());
        let plain = answered(chat(100), Some((100, "Done.".into())), None, 0, false).unwrap();
        assert!(plain.ended && !plain.hook_answered);
    }

    /// Owner, 2026-12-01: a window that leaves the band no room runs the fixed rule (no ask, no
    /// note, no hints), with one notice per tab; a model change is seen at the next sample.
    #[test]
    fn a_window_too_small_for_the_band_runs_the_fixed_rule_and_says_so_once() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let prefs = compact::Preferences {
            auto: AutoHandover::Automatic,
            trigger: rollover::Mode::Agent,
            ..Default::default()
        };
        let now = Instant::now();
        let chain = rollover::Chain::default();
        // 200K window, the default threshold: rolls over at 190K like the fixed mode, no ask.
        let small = Sample { answer: Some("Done.".into()), turn: Some(10), ..sample(190_000, true) };
        assert_eq!(
            decision(&small, &prefs, &Limits::default(), &chain, now),
            rollover::Decision::Roll { percent: 95, note: None }
        );
        let running = sample(199_000, false);
        assert_eq!(decision(&running, &prefs, &Limits::default(), &chain, now), rollover::Decision::Wait, "no force");
        let band = sample_band(&small, &prefs, &Limits::default());
        assert_eq!(small_window_notice(tab, prefs.trigger, &band).as_deref(), Some(rollover::SMALL_WINDOW));
        assert_eq!(small_window_notice(tab, prefs.trigger, &band), None, "once per tab");
        // A note left from a larger window is dropped.
        tab.auto.note = Some(Note::Asked { session: "s".into(), from: 0, at: now });
        assert!(drop_stale_note(tab, &small, &rollover::Decision::Wait, &band, (true, false, Instant::now())));
        // The same tab on a 1M model: the agent mode runs.
        let large = Sample { model: Some("claude-opus-4-6[1m]".into()), context: 950_000, ..small };
        assert_eq!(
            decision(&large, &prefs, &Limits::default(), &chain, now),
            rollover::Decision::AskNote { percent: 95 }
        );
        // The fixed mode never gets the notice.
        tab.auto.small_told = false;
        assert_eq!(small_window_notice(tab, rollover::Mode::Fixed, &band), None);
    }

    /// Verification V1-N5: a woken tab (a new process, the watcher's state fresh) is not told
    /// again that its window is too small for the agent mode.
    #[test]
    fn the_small_window_notice_stays_told_when_the_tab_wakes() {
        let mut tab = TabAuto { done: Some("s".into()), ..Default::default() };
        tab.small_told = true;
        let woken = tab.relaunched(true, false);
        assert!(woken.small_told && woken.managed && !woken.hooks && woken.done.is_none());
        assert!(!TabAuto::default().relaunched(false, false).small_told);
    }

    /// Review F62: a note no longer due is dropped, so the goal does not hold on it.
    #[test]
    fn a_note_is_dropped_below_the_window_or_once_the_handover_asks_first() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let band = rollover::band(1_000_000, 400_000);
        let asked = || Some(Note::Asked { session: "s".into(), from: 0, at: Instant::now() });
        let wait = rollover::Decision::Wait;
        tab.auto.note = asked();
        assert!(
            !drop_stale_note(tab, &sample(380_000, false), &wait, &band, (true, false, Instant::now())),
            "a running turn"
        );
        assert!(
            drop_stale_note(tab, &sample(200_000, true), &wait, &band, (true, false, Instant::now())),
            "after a /compact"
        );
        tab.auto.note = asked();
        let due = rollover::Decision::AskNote { percent: 41 };
        assert!(!drop_stale_note(tab, &sample(410_000, true), &due, &band, (true, false, Instant::now())));
        assert!(
            drop_stale_note(tab, &sample(410_000, true), &due, &band, (false, false, Instant::now())),
            "asks first now"
        );
        tab.auto.note = asked();
        assert!(
            drop_stale_note(tab, &sample(410_000, true), &due, &band, (true, true, Instant::now())),
            "switched to compact in place"
        );
        assert_eq!(tab.auto.note, None);
    }

    #[test]
    fn agent_mode_asks_once_for_the_note_waits_for_that_turn_and_keeps_it() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        // A threshold of half the 200K window leaves the band room (at 95% it would not).
        let prefs = compact::Preferences {
            auto: AutoHandover::Automatic,
            trigger: rollover::Mode::Agent,
            auto_point: HardPoint::Percent(50),
            ..Default::default()
        };
        let now = Instant::now();
        let at =
            |answer: &str, turn: u64| Sample { answer: Some(answer.into()), turn: Some(turn), ..sample(190_000, true) };
        let tab = st.tabs.get_mut(id).unwrap();
        let step = |tab: &mut crate::tabs::Tab, s: &Sample, automatic: bool, now: Instant| {
            let decided = decision(s, &prefs, &Limits::default(), &tab.auto.chain, now);
            rollover_due(tab, s, decided, (automatic, false), now)
        };
        // Asking first: the dialog at once, no note asked for.
        assert_eq!(step(tab, &at("Done.", 10), false, now), (Some(95), false));
        assert_eq!(tab.auto.note, None);
        // At the threshold without a marker: asked once, and nothing is due meanwhile.
        assert_eq!(step(tab, &at("Done.", 10), true, now), (None, true));
        assert_eq!(tab.auto.note, Some(Note::Ask { session: "s".into(), percent: 95, since: now }));
        assert_eq!(step(tab, &at("Done.", 10), true, now), (None, false), "asked once");
        tab.auto.note = Some(Note::Asked { session: "s".into(), from: 500, at: now });
        assert_eq!(step(tab, &at("Done.", 10), true, now), (None, false), "the turn before the ask is no answer");
        // Its answer is the note, with the marker or without.
        assert_eq!(step(tab, &at("Parser done; next the writer.", 600), true, now), (Some(95), true));
        assert_eq!(
            tab.auto.note,
            Some(Note::Ready {
                session: "s".into(),
                note: Some("Parser done; next the writer.".into()),
                elapsed: Some(Duration::ZERO)
            })
        );
        tab.auto.note = Some(Note::Asked { session: "s".into(), from: 500, at: now });
        assert_eq!(
            step(
                tab,
                &at(
                    "Writer next.

ROLLOVER: READY",
                    600
                ),
                true,
                now
            ),
            (Some(95), false)
        );
        assert_eq!(
            tab.auto.note,
            Some(Note::Ready { session: "s".into(), note: Some("Writer next.".into()), elapsed: Some(Duration::ZERO) })
        );
        // No answer in time: on without a note.
        tab.auto.note = Some(Note::Asked { session: "s".into(), from: 500, at: now });
        assert_eq!(
            step(tab, &Sample { ended: false, ..at("x", 600) }, true, now + NOTE_WAIT),
            (None, false),
            "running"
        );
        assert_eq!(step(tab, &at("Done.", 10), true, now + NOTE_WAIT), (Some(95), true));
        assert_eq!(tab.auto.note, Some(Note::Ready { session: "s".into(), note: None, elapsed: None }));
        // A marker inside the window (90% of the threshold) brings it forward, with the note.
        tab.auto.note = None;
        let early = Sample {
            context: 172_000,
            ..at(
                "Half done.

ROLLOVER: READY",
                700,
            )
        };
        assert_eq!(step(tab, &early, true, now), (Some(86), false));
        assert_eq!(
            tab.auto.note,
            Some(Note::Ready { session: "s".into(), note: Some("Half done.".into()), elapsed: None })
        );
        // Below the window it says nothing.
        tab.auto.note = None;
        assert_eq!(step(tab, &Sample { context: 80_000, ..early }, true, now), (None, false));
    }

    /// Verification V1-N3: the Stop hook's ask, once its note was taken, no longer reads as being
    /// written, so a session that goes on (a failed rollover) can be asked and forced again.
    #[test]
    fn the_hooks_ask_is_let_go_once_its_note_was_taken() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.auto.hook_ask = Some("s".into());
        let answered = Sample {
            answer: Some("Writer next.".into()),
            turn: Some(10),
            hook_answered: true,
            background: Background::Clear,
            ..sample(410_000, true)
        };
        let due = rollover::Decision::AskNote { percent: 41 };
        assert_eq!(rollover_due(tab, &answered, due, (true, true), Instant::now()), (Some(41), true));
        assert_eq!(
            tab.auto.note,
            Some(Note::Ready { session: "s".into(), note: Some("Writer next.".into()), elapsed: None })
        );
        assert_eq!(tab.auto.hook_ask, None);
    }

    /// Verification round 2, V1-N3: a Stop-hook ask whose answer was not recognised is let go too.
    #[test]
    fn the_hooks_ask_is_let_go_when_its_answer_was_not_recognised() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.auto.hook_ask = Some("s".into());
        let ended = Sample { answer: Some("Something else.".into()), turn: Some(10), ..sample(410_000, true) };
        let due = rollover::Decision::AskNote { percent: 41 };
        assert_eq!(rollover_due(tab, &ended, due, (true, false), Instant::now()), (None, true));
        assert!(matches!(tab.auto.note, Some(Note::Ask { .. })));
        assert_eq!(tab.auto.hook_ask, None);
    }

    #[test]
    fn the_start_log_says_how_with_the_context_against_window_and_threshold() {
        let line =
            handover_line("command from Claude Code", "s1", Some((150_000, None, false)), None, HardPoint::Percent(80));
        assert_eq!(
            line,
            "command from Claude Code session=s1 context=150000 (75% of 200000) threshold=160000 (set 80% of the model's 200K = 160K) turn=running model=unknown"
        );
        let line = handover_line(
            "automatic",
            "s2",
            Some((420_000, Some("claude-opus-5-5".into()), true)),
            None,
            HardPoint::Claude,
        );
        assert!(line.starts_with("automatic session=s2 context=420000 ("));
        assert!(line.contains("turn=ended model=claude-opus-5-5"));
        assert_eq!(
            handover_line("dialog", "s3", None, None, HardPoint::Tokens(250_000)),
            "dialog session=s3 context=unread threshold=250K"
        );
        assert!(line.contains("(Claude Code's point, 367K of 420K)"));
        // An automatic start logs the sample it was decided on, not a later read (review F25).
        let decided = Decided {
            background_wait: None,
            session: "s4".into(),
            context: 380_000,
            window: 1_000_000,
            at: 400_000,
            ended: true,
            model: Some("claude-opus-5-5".into()),
            hard: false,
        };
        assert_eq!(
            decided_line("automatic", &decided, HardPoint::Percent(40)),
            "automatic session=s4 context=380000 (38% of 1000000) threshold=400000 (set 40% of Opus 5.5's 1M = 400K) turn=ended model=claude-opus-5-5"
        );
    }

    /// "Make it simple" (owner, 2026-12-01): the percentage counts from the model's whole context,
    /// not from Claude Code's compaction window. The owner's 40 % with a 400K `autoCompactWindow`
    /// for Opus 5.5 was 160K; it is now 400K. With no percentage set, Claude Code's own point.
    #[test]
    fn the_percentage_counts_from_the_models_whole_context() {
        let configured = Limits { window: Some(400_000), percent: None, no_long: false };
        let opus = Some("claude-opus-5-5");
        assert_eq!(point(opus, 10_000, &configured, HardPoint::Percent(40)), (1_000_000, 400_000));
        // A 400K compaction window proves a long context where the transcript omits `[1m]`.
        assert_eq!(point(Some("claude-sonnet-4-6"), 10_000, &configured, HardPoint::Percent(40)), (1_000_000, 400_000));
        assert_eq!(
            point(Some("claude-sonnet-4-6"), 10_000, &Limits::default(), HardPoint::Percent(40)),
            (200_000, 80_000)
        );
        let small = Limits { window: Some(150_000), ..Limits::default() };
        assert_eq!(
            point(Some("claude-sonnet-4-6"), 10_000, &small, HardPoint::Percent(40)).0,
            200_000,
            "a smaller window proves nothing"
        );
        let off = Limits { window: Some(400_000), no_long: true, ..Limits::default() };
        assert_eq!(
            point(Some("claude-sonnet-4-6"), 10_000, &off, HardPoint::Percent(40)).0,
            200_000,
            "1M context turned off"
        );
        assert_eq!(point(opus, 10_000, &configured, HardPoint::Claude), (400_000, 367_000), "Claude Code's own point");
        let short = Limits { no_long: true, ..Limits::default() };
        assert_eq!(point(opus, 10_000, &short, HardPoint::Percent(40)).1, 80_000, "1M context turned off");
        assert_eq!(point(opus, 300_000, &short, HardPoint::Percent(40)).1, 400_000, "but already past 200K");
        // The owner's settings as they are: due at 400K, no longer at 160K.
        let prefs = compact::Preferences {
            auto: AutoHandover::Automatic,
            auto_point: HardPoint::Percent(40),
            trigger: rollover::Mode::Fixed,
            ..Default::default()
        };
        let opus_sample = |context| Sample { model: Some("claude-opus-5-5".into()), ..sample(context, true) };
        assert_eq!(due(&opus_sample(160_000), &prefs, &configured), None);
        assert_eq!(due(&opus_sample(400_000), &prefs, &configured), Some(40));
        assert_eq!(point_label(opus, 1_000_000, 400_000, HardPoint::Percent(40)), "set 40% of Opus 5.5's 1M = 400K");
        assert_eq!(model_label("claude-sonnet-4-6[1m]"), "Sonnet 4.6");
        assert_eq!(model_label("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(model_label("gpt-5"), "gpt-5");
        assert_eq!(
            (tokens_label(1_500_000), tokens_label(80_000), tokens_label(367_490)),
            ("1.5M".into(), "80K".into(), "367K".into())
        );
    }

    #[test]
    fn a_point_set_before_the_new_scale_is_explained_once_and_kept_as_it_was() {
        let scratch = crate::testing::Scratch::new("cs-handover-scale");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let owner = serde_json::json!({"compact": {"auto": {"mode": "automatic", "percent": 40, "trigger": "fixed"}}});
        std::fs::write(roots.config_file(), owner.to_string()).unwrap();
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.source = Source::Real(roots.clone());
        st.config.compact = claude_switch_core::config::load(&roots).compact;
        assert_eq!((st.config.compact.auto_point, st.config.compact.scale_told), (HardPoint::Percent(40), false));
        st.tell_handover_scale();
        let told = format!("{:?}", st.info.take().expect("told"));
        assert!(told.contains("400K of 1M"), "{told}");
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(roots.config_file()).unwrap()).unwrap();
        assert_eq!(saved["compact"]["auto"]["percent"], 40, "the owner's number is kept");
        assert_eq!(saved["compact"]["auto"]["trigger"], "fixed");
        assert_eq!(saved["compact"]["auto"]["mode"], "automatic");
        assert_eq!(saved["compact"]["auto"]["scaleTold"], true);
        st.tell_handover_scale();
        assert!(st.info.is_none(), "once");
    }

    /// The faults of 2026-12-04/05 (handover-starts.log): the owner's 25 % was dropped as out of
    /// range and Claude Code's point (380K of a 400K compaction window) took over, an earlier
    /// "soft point" (20 %, when quiet) started handovers from 200K while agents still ran, and
    /// the default was too late. Now: 250K tokens by default, the set point read as set, and
    /// nothing before it.
    /// Release review of 0.1.17, 2: /switch-compact goes on writing after its summary was read
    /// (its tool call and result, removing its temp file, its closing line); that tail does not
    /// keep the original, a user's own turn does.
    #[test]
    fn a_skills_own_tail_is_covered_and_a_user_turn_is_not() {
        let dir = crate::testing::Scratch::created("skill-tail");
        let session = "11111111-1111-4111-8111-111111111111";
        let file = dir.join(format!("{session}.jsonl"));
        let line = |v: serde_json::Value| format!("{v}\n");
        let prefix = line(serde_json::json!({"type":"user","message":{"content":"/switch-compact"}}));
        let basis = prefix.len() as u64;
        let mut text = prefix + &skill_tail_fixture(session);
        std::fs::write(&file, &text).unwrap();
        assert!(covers_skill_tail(&file, Stamp::skill_tail(basis)));
        assert!(Stamp::skill_tail(basis).allows_skill_tail() && !Stamp::covered_to(basis).allows_skill_tail());
        assert!(!covers(&file, Stamp::covered_to(basis)), "the ordinary check keeps it");
        text.push_str(&line(serde_json::json!({"type": "user", "message": {"content": "one more thing"}})));
        std::fs::write(&file, &text).unwrap();
        assert!(!covers_skill_tail(&file, Stamp::skill_tail(basis)), "a user's own turn");
        let text = text.lines().take(text.lines().count() - 1).collect::<Vec<_>>().join("\n") + "\n";
        let continued = text + &line(serde_json::json!({"type":"assistant","message":{"content":"more work"}}));
        std::fs::write(&file, continued).unwrap();
        assert!(!covers_skill_tail(&file, Stamp::skill_tail(basis)), "further work after the closing answer");
        assert!(!scans_background(&compact::Preferences::default()), "off: no scan");
    }

    #[test]
    fn the_default_is_250k_tokens_and_nothing_starts_before_the_set_point() {
        let configured = Limits { window: Some(400_000), percent: None, no_long: false };
        let opus = Some("claude-opus-5-5");
        let tokens = compact::Preferences::default().auto_point;
        assert_eq!(tokens, HardPoint::Tokens(250_000));
        assert_eq!(point(opus, 10_000, &configured, tokens), (1_000_000, 250_000));
        assert_eq!(point(Some("claude-sonnet-4-5"), 10_000, &Limits::default(), tokens), (200_000, 190_000), "capped");
        assert_eq!(point_label(opus, 1_000_000, 250_000, tokens), "set 250K of Opus 5.5's 1M");
        assert_eq!(
            point_label(Some("claude-sonnet-4-5"), 200_000, 190_000, tokens),
            "set 250K, capped at 190K of Sonnet 4.5's 200K"
        );
        // What the owner's file holds now (percent null, soft 20, quiet 10, agent trigger).
        let owner: serde_json::Value = serde_json::json!({"auto": {"mode": "automatic", "percent": null,
            "trigger": "agent", "soft": 20, "quietMinutes": 10, "scaleTold": true}});
        let prefs = compact::Preferences::read(&owner);
        assert_eq!(prefs.auto_point, tokens);
        let at = |context, ended| {
            let s = Sample { model: Some("claude-opus-5-5".into()), ..sample(context, ended) };
            decision(&s, &prefs, &configured, &rollover::Chain::default(), Instant::now())
        };
        for context in [200_000, 206_863, 249_999] {
            assert!(!matches!(at(context, true), rollover::Decision::Roll { .. }), "{context}: never before the point");
        }
        assert!(!matches!(at(260_000, false), rollover::Decision::Roll { .. }), "a running turn ends first");
        // The owner's 25 % set by hand counts.
        let mut quarter = prefs.clone();
        quarter.auto_point = HardPoint::Percent(25);
        quarter.trigger = rollover::Mode::Fixed;
        let s = |context| Sample { model: Some("claude-opus-5-5".into()), ..sample(context, true) };
        assert_eq!(due(&s(249_999), &quarter, &configured), None);
        assert_eq!(due(&s(250_000), &quarter, &configured), Some(25));
    }

    #[test]
    fn window_follows_the_model_the_settings_and_the_observed_context() {
        let none = Limits::default();
        assert_eq!(window(Some("claude-sonnet-4-5-20250929"), 10, &none), WINDOW);
        assert_eq!(window(Some("claude-opus-4-6"), 10, &none), WINDOW);
        assert_eq!(window(Some("claude-sonnet-4-6[1m]"), 10, &none), LONG_WINDOW);
        for long in ["claude-opus-4-7", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"]
        {
            assert_eq!(window(Some(long), 10, &none), AUTO_WINDOW, "{long}");
            assert_eq!(model_window(Some(long), 10, &none), LONG_WINDOW, "{long}");
        }
        // As Claude Code's docs give them (2.1.354): near 367K by itself, near 967K of a 1M window
        // (this side of it, so that the next turn fits), and 1M again with a percentage set.
        let opus = Some("claude-opus-5-6");
        assert_eq!(point(opus, 10, &none, HardPoint::Claude), (400_000, 367_000));
        let million = Limits { window: Some(1_000_000), ..Default::default() };
        assert_eq!(point(opus, 10, &million, HardPoint::Claude), (1_000_000, 950_000));
        let half = Limits { percent: Some(50), ..Default::default() };
        assert_eq!(point(opus, 10, &half, HardPoint::Claude), (1_000_000, 500_000));
        // A chat already past it is due, not left until 1M.
        assert!(point(opus, 450_000, &none, HardPoint::Claude).1 < 450_000);
        assert_eq!(window(Some("claude-haiku-4-5-20251001"), 10, &none), WINDOW);
        let short = Limits { no_long: true, ..Default::default() };
        assert_eq!(window(Some("claude-opus-5-5"), 10, &short), WINDOW);
        assert_eq!(window(None, WINDOW + 1, &short), LONG_WINDOW, "the context proves the window");
        let set = Limits { window: Some(400_000), ..Default::default() };
        assert_eq!(window(Some("claude-opus-5-5"), 10, &set), 400_000);
        let tiny = Limits { window: Some(5), ..Default::default() };
        assert_eq!(window(None, 10, &tiny), WINDOW, "an implausible configured window is ignored");
        assert_eq!(
            [tokens("500k"), tokens("1M"), tokens("250000"), tokens("x")],
            [Some(500_000), Some(1_000_000), Some(250_000), None]
        );
    }

    #[test]
    fn threshold_prefers_the_owner_then_claude_codes_override_then_its_default() {
        assert_eq!(threshold(200_000, Some(60), Some(80)), 120_000);
        assert_eq!(threshold(200_000, None, Some(80)), 160_000);
        assert_eq!(threshold(200_000, None, Some(100)), threshold(200_000, None, None), "an override only lowers");
        assert_eq!(threshold(200_000, None, None), 167_000);
        assert_eq!(threshold(200_000, None, Some(0)), 167_000);
    }

    #[test]
    fn claude_codes_own_point_leaves_the_agent_mode_room_up_to_the_models_window() {
        let prefs = compact::Preferences { auto_point: HardPoint::Claude, ..Default::default() };
        let opus = Sample { model: Some("claude-opus-5-6".into()), ..sample(300_000, true) };
        let band = sample_band(&opus, &prefs, &Limits::default());
        assert_eq!((band.window, band.at, band.force), (400_000, 367_000, 403_700));
        assert!(band.has_room());
        let small = Sample { model: Some("claude-sonnet-4-6".into()), ..sample(100_000, true) };
        assert!(!sample_band(&small, &prefs, &Limits::default()).has_room());
        // A turn that runs on past the point does not push the hard limit ahead of itself.
        for context in [403_699, 410_000, 500_000, 900_000] {
            let running = Sample { model: opus.model.clone(), ..sample(context, false) };
            let band = sample_band(&running, &prefs, &Limits::default());
            assert_eq!((band.at, band.force), (367_000, 403_700), "{context}");
            let decided = decision(&running, &prefs, &Limits::default(), &rollover::Chain::default(), Instant::now());
            assert_eq!(matches!(decided, rollover::Decision::Force { .. }), context >= 403_700, "{context}");
        }
    }

    /// A summary written ahead and one for the idle offer would both be paid for.
    #[test]
    fn no_idle_offer_while_the_sessions_summary_is_being_written_ahead() {
        use crate::{tabs::NewTab, term::Term};
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000d1";
        let scratch = crate::testing::Scratch::created("cs-idle-ahead");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let mut st = AppState::new(Source::Real(roots), Some(false), Default::default());
        st.config.compact.idle_offer = true;
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let pane =
            st.new_session_pane(crate::view::model::Source::File(scratch.join("s.jsonl")), scratch.to_path_buf());
        let tab = st.tabs.get_mut(id).unwrap();
        (tab.pane, tab.resume_id) = (Some(pane), Some(S.into()));
        tab.term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        tab.auto.idle_sample = Some(IdleSample {
            session: S.into(),
            stamp: Stamp(std::time::UNIX_EPOCH, 1),
            context: Some(240_000),
            usage_ms: Some(0),
            cache_ttl: None,
            ended: true,
        });
        let offered = |st: &AppState| st.tab_idle_offer(st.tabs.get(id).unwrap(), Instant::now(), 10_800_000).is_some();
        assert!(offered(&st));
        let job = Job::start(st.wake_fn(), |_, _| Ok(None)).unwrap();
        let ahead = landing::Ahead {
            account: "main".into(),
            tab: id,
            session: S.into(),
            job,
            found: Default::default(),
            fell_back: Default::default(),
        };
        st.compact.auto.ahead = Some(ahead);
        assert!(!offered(&st));
        st.compact.auto.ahead = None;
        assert!(offered(&st), "it comes once the summary is there");
    }

    #[test]
    fn the_end_of_a_try_keeps_only_what_can_still_be_used_and_asks_when_it_cannot_go_on() {
        use crate::{tabs::NewTab, term::Term};
        const S: &str = "9c43a701-c0d3-4305-bee8-237fb748723e";
        let scratch = crate::testing::Scratch::created("landing-ended");
        let file = scratch.join("s.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let mut st = AppState::new(Source::Real(roots), Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let finished = landing::finished_for_test(S, &file, "## Goal");
        // A summary written ahead while the tab's session is being checked again (review M3).
        let tab = st.tabs.get_mut(id).unwrap();
        tab.auto.landing.of(S);
        tab.resume_id = None;
        let ready = finished.clone();
        let job = Job::start(|| {}, move |_, _| Ok(Some(ready))).unwrap();
        while job.running() {
            std::thread::sleep(Duration::from_millis(2));
        }
        let (found, fell_back) = Default::default();
        st.compact.auto.ahead =
            Some(landing::Ahead { tab: id, account: "main".into(), session: S.into(), job, found, fell_back });
        st.take_ahead(Instant::now());
        fn auto(st: &mut AppState, id: u64) -> &mut TabAuto {
            &mut st.tabs.get_mut(id).unwrap().auto
        }
        assert!(auto(&mut st, id).keeps_summary(S));
        // One with undone work goes, and with it the note that tells of it; one outgrown stays.
        let note = || Some(Note::Ready { session: S.into(), note: Some("Next: merge.".into()), elapsed: None });
        for (why, stays) in
            [("too much came in since the summary; a new one is written after a pause", true), ("undone", false)]
        {
            auto(&mut st, id).landing.of(S).finished = Some(finished.clone());
            auto(&mut st, id).note = note();
            let found = landing::Found::default();
            found.note_gone.store(!stays, std::sync::atomic::Ordering::Relaxed);
            assert!(st.landing_ended(id, S, &found, Ok(landing::End::Later(why))).is_none());
            assert_eq!((auto(&mut st, id).keeps_summary(S), auto(&mut st, id).has_note(S)), (stays, stays), "{why}");
        }
        // A failure that may pass is tried again; one that cannot is asked about.
        for ask in [false, true] {
            auto(&mut st, id).done = Some(S.into());
            let failure = landing::Failure { why: "Could not read the transcript.".into(), ask };
            assert!(st.landing_ended(id, S, &Default::default(), Err(failure)).is_none());
            assert_eq!(auto(&mut st, id).ask, ask);
            assert_eq!(auto(&mut st, id).landing.why.is_some(), !ask);
        }
    }
    #[test]
    fn aliases_name_the_models_claude_code_gives_them_now() {
        let none = |_: &str| None;
        for (alias, model) in [
            ("opus", "claude-opus-5-6"),
            ("best", "claude-opus-5-6"),
            ("sonnet[1m]", "claude-sonnet-5-6"),
            ("opusplan", "claude-sonnet-5-6"),
            ("haiku", "claude-haiku-5-5"),
            ("fable", "claude-fable-5-2"),
        ] {
            assert_eq!(alias_key(alias, &none), model, "{alias}");
        }
        let pinned = |name: &str| (name == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "claude-opus-5-5".to_owned());
        assert_eq!(alias_key("opus", &pinned), "claude-opus-5-5");
    }

    #[test]
    fn a_full_context_is_due_and_claude_codes_error_is_not_taken_for_the_note() {
        let scratch = crate::testing::Scratch::created("cs-auto-full");
        let file = scratch.join("s.jsonl");
        let records = [
            serde_json::json!({"type":"user","message":{"role":"user","content":"Go on."}}),
            serde_json::json!({"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-6",
                "stop_reason":"end_turn","usage":{"input_tokens":998_000,"output_tokens":10},
                "content":[{"type":"text","text":"Working."}]}}),
            serde_json::json!({"type":"user","origin":{"kind":"task-notification"},
                "message":{"role":"user","content":"Job 7 ended."}}),
            serde_json::json!({"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant",
                "model":"<synthetic>","stop_reason":"stop_sequence",
                "content":[{"type":"text","text":"Prompt is too long"}]}}),
        ];
        std::fs::write(&file, records.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        let read = read_answer(&file, 0).unwrap();
        assert!(read.ended && read.context >= 998_000, "{} {}", read.ended, read.context);
        assert_eq!(read.answer, None);
        let full = Sample { note_received: true, model: read.model, ..sample(read.context, read.ended) };
        let prefs = compact::Preferences { trigger: rollover::Mode::Agent, ..Default::default() };
        let decided = decision(&full, &prefs, &Limits::default(), &rollover::Chain::default(), Instant::now());
        assert!(matches!(decided, rollover::Decision::Roll { .. }), "{decided:?}");
    }

    #[test]
    fn a_short_later_note_goes_under_the_one_it_adds_to() {
        let mut auto = TabAuto::default();
        let (now, full) = (Instant::now(), "Branch, jobs and next step. ".repeat(20));
        for (note, whole) in [(full.as_str(), false), ("Job 7 is blocked.", true), ("Job 7 is blocked.", true)] {
            auto.receive_note(&sample(1, true), Some(note.into()), now);
            let Some(Note::Ready { note: Some(kept), .. }) = &auto.note else { panic!() };
            assert!(kept.starts_with(full.trim()) && kept.matches("Job 7 is blocked.").count() == usize::from(whole));
        }
        auto.receive_note(&sample(1, true), Some("Another branch and other jobs. ".repeat(20)), now);
        let Some(Note::Ready { note: Some(kept), .. }) = &auto.note else { panic!() };
        assert!(!kept.contains("Job 7"), "a new complete note replaces them");
    }

    #[test]
    fn due_only_after_the_turn_ended_past_the_threshold_and_while_on() {
        let none = Limits::default();
        let mut prefs = compact::Preferences {
            auto: AutoHandover::Ask,
            auto_point: HardPoint::Percent(50),
            trigger: rollover::Mode::Fixed,
            ..Default::default()
        };
        assert_eq!(due(&sample(99_999, true), &prefs, &none), None);
        assert_eq!(due(&sample(100_000, false), &prefs, &none), None, "never during a turn");
        assert_eq!(due(&sample(100_000, true), &prefs, &none), Some(50));
        prefs.auto = AutoHandover::Off;
        assert_eq!(
            due(&sample(190_000, true), &prefs, &none),
            Some(95),
            "a tab started with compaction off still asks"
        );
    }

    #[test]
    fn background_wait_pauses_once_at_the_deadline_without_consuming_the_handover() {
        let mut auto = TabAuto::default();
        let now = Instant::now();
        let mcp = Background::Open(BackgroundWork::Mcp);
        let shell = Background::Open(BackgroundWork::Shell);
        assert_eq!(auto.wait_for_background("old", mcp, false, now), BackgroundGate::Wait);
        assert_eq!(auto.background_status(Some("old")), Some(("Automatic handover waiting", mcp.why().unwrap())));
        assert_eq!(auto.background_status(Some("next")), None);
        assert_eq!(auto.done, None);

        let almost = now + BACKGROUND_WAIT - Duration::from_secs(1);
        assert_eq!(auto.wait_for_background("old", shell, false, almost), BackgroundGate::Wait);
        let until = now + BACKGROUND_WAIT;
        assert_eq!(auto.wait_for_background("old", shell, false, until), BackgroundGate::Paused(shell.why().unwrap()));
        assert_eq!(auto.background_status(Some("old")), Some(("Automatic handover paused", shell.why().unwrap())));
        assert_eq!(
            auto.wait_for_background("old", shell, false, until + POLL),
            BackgroundGate::Wait,
            "no repeat notice"
        );
        assert_eq!(
            auto.wait_for_background("old", Background::Clear, false, until + POLL * 2),
            BackgroundGate::Clear,
            "a late notification still allows automatic handover"
        );
        assert_eq!(auto.background_status(Some("old")), None);
        assert_eq!(auto.done, None);
    }

    #[test]
    fn a_tab_preserves_its_prelaunch_offset_and_discards_the_previous_sessions_cursor() {
        let mut auto = TabAuto::default();
        auto.attach("old", || 123, None, false);
        let cursor = auto.background_cursor.clone();
        let old_epoch = auto.attachment_epoch;
        let file = std::path::Path::new("C:/nowhere/old.jsonl");
        auto.attach("old", || panic!("rechecking identity must not advance the launch boundary"), Some(file), true);
        assert_eq!(auto.floor("old"), 123);
        assert_eq!(auto.attachment.as_ref().unwrap().file.as_deref(), Some(file), "the file comes with the floor");
        assert!(Arc::ptr_eq(&auto.background_cursor, &cursor));
        auto.attach("new", || 987, None, false);
        assert!(auto.carries_from().is_empty(), "another process: nothing carried");
        assert_eq!((auto.floor("new"), auto.floor("old")), (987, 0));
        assert!(!Arc::ptr_eq(&auto.background_cursor, &cursor));
        assert_ne!(auto.attachment_epoch, old_epoch);
    }

    fn launch(tool: &str, agent: &str) -> String {
        use serde_json::json;
        [
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":tool,"name":"Agent",
                "input":{"run_in_background":true}}]}}),
            json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":agent},
                "message":{"content":[{"type":"tool_result","tool_use_id":tool,"content":"Async agent launched"}]}}),
        ]
        .iter()
        .map(|r| format!("{r}\n"))
        .collect()
    }

    fn done(agent: &str, tool: &str) -> String {
        let text = format!(
            "<task-notification>\n<task-id>{agent}</task-id>\n<tool-use-id>{tool}</tool-use-id>\n<status>completed</status>\n</task-notification>"
        );
        format!(
            "{}\n",
            serde_json::json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":text}})
        )
    }

    fn append(file: &std::path::Path, text: &str) {
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn background_work_left_running_by_a_clear_holds_the_session_that_follows() {
        let folder = crate::testing::Scratch::created("cs-auto-carry");
        let [a, b, c] = ["a", "b", "c"].map(|name| folder.join(format!("{name}.jsonl")));
        std::fs::write(&a, launch("toolu_a", "agent-a")).unwrap();
        std::fs::write(&b, "").unwrap();
        let mut auto = TabAuto::default();
        auto.attach("a", || 0, Some(&a), false);
        // A was never scanned (it stayed under the threshold) before /clear.
        auto.attach("b", || 0, None, true);
        assert_eq!(auto.carries_from(), std::slice::from_ref(&a));
        auto.attach("b", || 0, Some(&b), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &b, 0, &|| true), Background::Scanning), "A first");
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Open(BackgroundWork::Agent)));
        assert!(auto.carries_from().is_empty(), "read once, then carried");

        // Another /clear: what is still open carries again, and the reports close it there.
        append(&b, &(launch("toolu_b", "agent-b") + &done("agent-a", "toolu_a")));
        std::fs::write(&c, "").unwrap();
        auto.attach("c", || 0, Some(&c), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &c, 0, &|| false), Background::Open(BackgroundWork::Agent)));
        append(&c, &done("agent-b", "toolu_b"));
        assert!(matches!(scan_background(&cursor, &c, 0, &|| false), Background::Clear));
    }

    #[test]
    fn several_clears_stay_one_flat_list_that_the_worker_settles_and_a_lost_file_blocks_the_rest_of_the_process() {
        let folder = crate::testing::Scratch::created("cs-auto-carry-flat");
        let files: Vec<_> = (0..5).map(|n| folder.join(format!("s{n}.jsonl"))).collect();
        std::fs::write(&files[0], launch("toolu_0", "agent-0")).unwrap();
        for file in &files[1..] {
            std::fs::write(file, "").unwrap();
        }
        let mut auto = TabAuto::default();
        auto.attach("s0", || 0, Some(&files[0]), false);
        // Several /clears under the threshold: no scan in between, the list stays flat.
        for (n, file) in files.iter().enumerate().skip(1).take(3) {
            auto.attach(&format!("s{n}"), || 0, Some(file), true);
        }
        assert_eq!(auto.carries_from(), files[..3]);
        // The worker reads them on its polls even before the session is due.
        assert!(auto.settling());
        settle_background(&auto.background_cursor, &|| false);
        assert!(!auto.settling() && auto.carries_from().is_empty());
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &files[3], 0, &|| false), Background::Open(BackgroundWork::Agent)));

        // Switch deletes the left transcript after an in-place handover: it was opened at the
        // switch, so it is still read to its end.
        append(&files[3], &launch("toolu_3", "agent-3"));
        auto.attach("s4", || 0, Some(&files[4]), true);
        std::fs::remove_file(&files[3]).unwrap();
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &files[4], 0, &|| false), Background::Open(BackgroundWork::Agent)));
        append(&files[4], &(done("agent-0", "toolu_0") + &done("agent-3", "toolu_3")));
        assert!(matches!(scan_background(&cursor, &files[4], 0, &|| false), Background::Clear));

        // A left transcript gone before the switch: what it launched is unknown and may report
        // into every later session of the process, so they all stay unverified.
        let (gone, next, last) = (folder.join("gone.jsonl"), folder.join("next.jsonl"), folder.join("last.jsonl"));
        std::fs::write(&next, launch("toolu_n", "agent-n")).unwrap();
        std::fs::write(&last, "").unwrap();
        auto.attach("gone", || 0, Some(&gone), false);
        auto.attach("next", || 0, Some(&next), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &next, 0, &|| false), Background::Unreadable));
        auto.attach("last", || 0, Some(&last), true);
        let cursor = auto.background_cursor.clone();
        append(&last, &done("agent-n", "toolu_n"));
        assert!(matches!(scan_background(&cursor, &last, 0, &|| false), Background::Unreadable), "still unknown");
        // Only a new process starts afresh.
        let fresh = folder.join("fresh.jsonl");
        std::fs::write(&fresh, "").unwrap();
        auto.attach("fresh", || 0, Some(&fresh), false);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &fresh, 0, &|| false), Background::Clear));
    }

    #[test]
    fn a_cursor_busy_in_the_worker_at_the_switch_is_taken_over_later_with_its_progress() {
        let folder = crate::testing::Scratch::created("cs-auto-carry-busy");
        let (a, b, c) = (folder.join("a.jsonl"), folder.join("b.jsonl"), folder.join("c.jsonl"));
        std::fs::write(&a, launch("toolu_a", "agent-a")).unwrap();
        std::fs::write(&b, launch("toolu_b", "agent-b")).unwrap();
        std::fs::write(&c, "").unwrap();
        let mut auto = TabAuto::default();
        auto.attach("a", || 0, Some(&a), false);
        auto.attach("b", || 0, Some(&b), true);
        let busy = auto.background_cursor.clone();
        assert!(matches!(scan_background(&busy, &b, 0, &|| false), Background::Open(BackgroundWork::Agent)));
        append(&b, &done("agent-a", "toolu_a"));
        {
            let _held = busy.lock().unwrap(); // A poll for B is in flight at the switch.
            auto.attach("c", || 0, Some(&c), true);
        }
        assert!(auto.settling());
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &c, 0, &|| false), Background::Open(BackgroundWork::Agent)));
        append(&c, &done("agent-b", "toolu_b"));
        assert!(matches!(scan_background(&cursor, &c, 0, &|| false), Background::Clear), "B's own and A's closed");
    }

    #[test]
    fn only_conversation_appended_after_a_summary_counts_as_a_change() {
        let folder = crate::testing::Scratch::created("cs-auto-covers");
        let file = folder.join("s.jsonl");
        let reset = || {
            std::fs::write(&file, "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n").unwrap();
            stamp(&file).unwrap()
        };
        let sampled = reset();
        assert!(covers(&file, sampled), "unchanged");
        // What the owner's transcripts show Claude Code appending while idle.
        for record in [
            r#"{"type":"last-prompt","lastPrompt":"x"}"#,
            r#"{"type":"cost-state","costUSD":1}"#,
            r#"{"type":"system","subtype":"stop_hook_summary"}"#,
            r#"{"type":"system","subtype":"turn_duration"}"#,
            r#"{"type":"system","subtype":"away_summary","content":"While you were away"}"#,
            r#"{"type":"custom-title","customTitle":"t"}"#,
            r#"{"type":"file-history-snapshot","snapshot":{}}"#,
            r#"{"type":"attachment","attachment":{"type":"prompt_snapshot"}}"#,
            r#"{"type":"attachment","attachment":{"type":"environment"}}"#,
            r#"{"type":"attachment","attachment":{"type":"date"}}"#,
            r#"{"type":"attachment","attachment":{"type":"model"}}"#,
            r#"{"type":"attachment","attachment":{"type":"total_tokens_reminder"}}"#,
            r#"{"type":"queue-operation","operation":"remove"}"#,
            r#"{"type":"api-request-route","provider":"p","credential":"c"}"#,
            r#"{"type":"repl-mode","replMode":true}"#,
        ] {
            append(&file, &format!("{record}\n"));
            assert!(covers(&file, sampled), "{record}");
        }
        // Read incrementally per (file, summary): another summary of the same file has its own
        // offset, and a change, once seen, stays one.
        let later = stamp(&file).unwrap();
        append(&file, "{\"type\":\"user\",\"message\":{\"content\":\"next\"}}\n");
        assert!(!covers(&file, sampled) && !covers(&file, later));
        append(&file, "{\"type\":\"last-prompt\"}\n");
        assert!(!covers(&file, sampled), "still a change");
        let latest = stamp(&file).unwrap();
        assert!(covers(&file, latest));
        for record in [
            r#"{"type":"user","message":{"content":"next"}}"#,
            r#"{"type":"assistant","message":{"content":"more"}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>"}"#,
            r#"{"type":"system","subtype":"compact_boundary"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"x"}}"#,
            r#"{"type":"attachment","attachment":{"type":"file"}}"#,
            r#"{"type":"attachment","attachment":{"type":"new_attachment"}}"#,
            r#"{"type":"last-prompt","rewound":true,"cutUuid":"u"}"#,
            r#"{"type":"something-new"}"#,
            r#"{"type":"call-started","toolUseId":"t","name":"Bash","input":{}}"#,
            r#"{"type":"file-history-delta","messageId":"m","backup":{}}"#,
            r#"{"no":"type"}"#,
            "not json",
        ] {
            let sampled = reset();
            append(&file, &format!("{{\"type\":\"last-prompt\"}}\n{record}\n"));
            assert!(!covers(&file, sampled), "{record}");
        }
        let sampled = reset();
        append(&file, "{\"type\":\"last-prompt\"");
        assert!(!covers(&file, sampled), "a record still being written");
        let sampled = reset();
        std::fs::write(&file, "").unwrap();
        assert!(!covers(&file, sampled), "shorter");
        std::fs::remove_file(&file).unwrap();
        assert!(!covers(&file, sampled), "gone");
    }

    #[test]
    fn two_unfinished_transcripts_each_wait_only_once() {
        let folder = crate::testing::Scratch::created("cs-auto-two-partials");
        let mut cache = Covers::default();
        let files = ["one", "two"].map(|name| {
            let path = folder.join(name);
            std::fs::write(&path, "{}\n").unwrap();
            let basis = stamp(&path).unwrap();
            append(&path, "{\"type\"");
            (path, basis)
        });
        let mut looks = 0;
        for _ in 0..2 {
            for (file, basis) in &files {
                let now = stamp(file).unwrap();
                assert_eq!(
                    cache.check(file, *basis, now, &mut || {
                        looks += 1;
                        Some(now)
                    }),
                    Cover::Unsettled
                );
            }
        }
        assert_eq!(looks, 2 * PARTIAL_TRIES);
    }

    #[test]
    fn a_record_caught_half_written_is_looked_at_again_before_it_counts_as_a_change() {
        let folder = crate::testing::Scratch::created("cs-auto-covers-partial");
        let file = folder.join("s.jsonl");
        std::fs::write(&file, "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n").unwrap();
        let sampled = stamp(&file).unwrap();
        // Claude Code is in the middle of writing a bookkeeping record when the check lands:
        // every caller acts on "changed" at once (a paid summary is dropped, a handover stops).
        append(&file, "{\"type\":\"last-prompt\"");
        let mut read = Covers::default();
        let mut looks = 0;
        let mut finish = || {
            looks += 1;
            append(&file, ",\"lastPrompt\":\"x\"}\n");
            stamp(&file)
        };
        let looked = read.check(&file, sampled, stamp(&file).unwrap(), &mut finish);
        assert_eq!(looked, Cover::Yes, "complete a moment later");
        assert_eq!(looks, 1);

        // Conversation is still a change, however it was caught.
        append(&file, "{\"type\":\"user\"");
        let mut finish = || {
            append(&file, ",\"message\":{\"content\":\"next\"}}\n");
            stamp(&file)
        };
        assert_eq!(read.check(&file, sampled, stamp(&file).unwrap(), &mut finish), Cover::Changed);

        // A file left ending mid-record (a crash) is waited for once, not at every check.
        std::fs::write(&file, "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n").unwrap();
        let sampled = stamp(&file).unwrap();
        append(&file, "{\"type\":\"last-prompt\"");
        let now = stamp(&file).unwrap();
        let mut read = Covers::default();
        let mut looks = 0;
        let mut same = || {
            looks += 1;
            stamp(&file)
        };
        assert_eq!(read.check(&file, sampled, now, &mut same), Cover::Unsettled, "a change for now only");
        assert_eq!(read.check(&file, sampled, now, &mut same), Cover::Unsettled);
        assert_eq!(looks, PARTIAL_TRIES, "the second check does not wait again");
        // Read again once the record is complete.
        append(&file, "}\n");
        assert_eq!(read.check(&file, sampled, stamp(&file).unwrap(), &mut || unreachable!()), Cover::Yes);
    }

    #[test]
    fn a_left_transcript_ending_in_a_record_still_being_written_is_read_again_not_lost() {
        let folder = crate::testing::Scratch::created("cs-auto-carry-partial");
        let [a, b] = ["a", "b"].map(|name| folder.join(format!("{name}.jsonl")));
        let half = "{\"type\":\"system\",\"subtype\":\"turn_dura";
        std::fs::write(&a, launch("toolu_a", "agent-a") + half).unwrap();
        std::fs::write(&b, "").unwrap();
        let mut auto = TabAuto::default();
        auto.attach("a", || 0, Some(&a), false);
        auto.attach("b", || 0, Some(&b), true);
        let cursor = auto.background_cursor.clone();
        // Claude Code is still writing A's last record: still checking, not lost.
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Scanning));
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Scanning));
        append(&a, "tion\"}\n");
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Open(BackgroundWork::Agent)));
        append(&b, &done("agent-a", "toolu_a"));
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Clear), "verified, not lost");
        // A later session of the process is not marked unverified either.
        let c = folder.join("c.jsonl");
        std::fs::write(&c, "").unwrap();
        auto.attach("c", || 0, Some(&c), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &c, 0, &|| false), Background::Clear));

        // A record that never completes within the grace: then the file counts as lost.
        std::fs::write(&a, launch("toolu_a", "agent-a") + half).unwrap();
        let mut auto = TabAuto::default();
        auto.attach("a", || 0, Some(&a), false);
        auto.attach("b", || 0, Some(&b), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Scanning));
        let expire = || {
            for left in &mut cursor.lock().unwrap().lefts {
                if let Left::Transcript { partial: Some((_, since)), .. } = left {
                    *since = Instant::now().checked_sub(PARTIAL_GRACE).unwrap();
                }
            }
        };
        // Read further since the last poll (the record grew, or another began): the grace starts
        // again, so two half-written states 20 seconds apart are not a lost file.
        expire();
        append(&a, "tion\"}\n{\"type\":\"last-pro");
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Scanning));
        // No progress for the whole grace: lost.
        expire();
        assert!(matches!(scan_background(&cursor, &b, 0, &|| false), Background::Unreadable));
        assert!(auto.carries_from().is_empty() && cursor.lock().unwrap().uncertain);
    }

    #[test]
    fn a_stored_change_is_kept_while_its_summary_is_in_use_and_forgotten_once_it_ends() {
        let folder = crate::testing::Scratch::created("cs-auto-covers-kept");
        let file = folder.join("s.jsonl");
        let base = "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n";
        let bookkeeping = "{\"type\":\"last-prompt\"}\n";
        std::fs::write(&file, base).unwrap();
        let sampled = stamp(&file).unwrap();
        append(&file, bookkeeping);
        assert!(covers(&file, sampled));
        std::fs::write(&file, "").unwrap();
        assert!(!covers(&file, sampled), "shrank: stored");
        // Many more summaries than are kept are checked meanwhile; this one is checked every tick
        // too, as a summary in use is.
        for n in 0..(COVERS_KEPT + 10) {
            let other = folder.join(format!("o{n}.jsonl"));
            std::fs::write(&other, base).unwrap();
            let at = stamp(&other).unwrap();
            append(&other, bookkeeping);
            assert!(covers(&other, at));
            assert!(!covers(&file, sampled));
        }
        // Grown back to what was read, ending in bookkeeping: still the change it was.
        std::fs::write(&file, format!("{base}{bookkeeping}")).unwrap();
        assert!(!covers(&file, sampled), "not forgotten while in use");
        forget_covers_except(&[(file.clone(), sampled)]);
        assert!(!covers(&file, sampled), "kept while its summary is in use");
        // Its summary ended: forgotten (a summary not in use is never checked again).
        forget_covers_except(&[]);
        assert!(covers(&file, sampled), "read afresh from the summary's offset");
    }

    #[test]
    fn a_rewrite_of_the_same_size_or_a_shrink_is_a_change_for_good() {
        let folder = crate::testing::Scratch::created("cs-auto-covers-rewrite");
        let file = folder.join("s.jsonl");
        let touch = |at: std::time::SystemTime| {
            std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_modified(at).unwrap();
        };
        let base = "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n";
        let later = |stamp: Stamp| stamp.0 + Duration::from_secs(5);

        // The same size with a new modification time, nothing read for it yet: rewritten.
        std::fs::write(&file, base).unwrap();
        let sampled = stamp(&file).unwrap();
        std::fs::write(&file, base.replace("done", "gone")).unwrap();
        touch(later(sampled));
        assert_eq!(stamp(&file).unwrap().1, sampled.1);
        assert!(!covers(&file, sampled), "rewritten in place");
        std::fs::write(&file, base).unwrap();
        touch(sampled.0);
        assert!(!covers(&file, sampled), "still a change, though it looks as sampled again");

        // The same, after bookkeeping was read: rewritten since that read.
        std::fs::write(&file, base).unwrap();
        touch(sampled.0 - Duration::from_secs(60));
        let sampled = stamp(&file).unwrap();
        append(&file, "{\"type\":\"last-prompt\"}\n");
        assert!(covers(&file, sampled));
        let read = stamp(&file).unwrap();
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("done", "gone")).unwrap();
        touch(later(read));
        assert!(!covers(&file, sampled), "the same size as read, written again");

        // A shrink is stored: growing back past the old offset with bookkeeping does not cover.
        std::fs::write(&file, base).unwrap();
        touch(sampled.0 - Duration::from_secs(120));
        let sampled = stamp(&file).unwrap();
        append(&file, "{\"type\":\"last-prompt\"}\n");
        assert!(covers(&file, sampled));
        let through = stamp(&file).unwrap().1 as usize;
        std::fs::write(&file, "").unwrap();
        assert!(!covers(&file, sampled), "shorter");
        // A new conversation exactly as long as what was read, then a bookkeeping record.
        let empty = "{\"type\":\"user\",\"message\":{\"content\":\"\"}}\n".len();
        let user = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{}\"}}}}\n", "x".repeat(through - empty));
        assert_eq!(user.len(), through);
        std::fs::write(&file, format!("{user}{{\"type\":\"last-prompt\"}}\n")).unwrap();
        assert!(!covers(&file, sampled), "grown again after a shrink");
    }

    #[test]
    fn left_transcripts_settle_in_any_mode_stay_few_and_a_lost_one_leaves_the_rest_unverified() {
        use crate::{tabs::NewTab, term::Term};
        let folder = crate::testing::Scratch::created("cs-auto-carry-cap");
        let files: Vec<_> = (0..8).map(|n| folder.join(format!("s{n}.jsonl"))).collect();
        for file in &files {
            std::fs::write(file, "").unwrap();
        }
        // A managed tab in Ask first (no automatic handover): its left transcripts are still settled.
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.config.compact.auto = AutoHandover::Ask;
        let new = NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        let auto = &mut st.tabs.get_mut(tab).unwrap().auto;
        auto.managed = true;
        auto.attach("s0", || 0, Some(&files[0]), false);
        auto.attach("s1", || 0, Some(&files[1]), true);
        assert_eq!(st.settling_tabs(), 1, "whatever the mode, watched or not");
        let cursor = st.tabs.get(tab).unwrap().auto.background_cursor.clone();
        settle_background(&cursor, &|| false);
        assert_eq!(st.settling_tabs(), 0, "read once; its file closed");

        // Switches faster than the worker: at most MAX_LEFTS pending, and the attachment that
        // lost the oldest cannot be verified.
        let auto = &mut st.tabs.get_mut(tab).unwrap().auto;
        for (n, file) in files.iter().enumerate().skip(2) {
            auto.attach(&format!("s{n}"), || 0, Some(file), true);
        }
        assert_eq!(auto.carries_from().len(), MAX_LEFTS);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &files[7], 0, &|| false), Background::Unreadable));

        // A lost entry anywhere in the list, not only the last: this attachment is unverified.
        let (gone, kept, now) = (folder.join("gone.jsonl"), folder.join("kept.jsonl"), folder.join("now.jsonl"));
        std::fs::write(&kept, "").unwrap();
        std::fs::write(&now, "").unwrap();
        let mut auto = TabAuto::default();
        auto.attach("gone", || 0, Some(&gone), false);
        auto.attach("kept", || 0, Some(&kept), true);
        auto.attach("now", || 0, Some(&now), true);
        assert_eq!(auto.carries_from(), [gone.clone(), kept.clone()].as_slice());
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &now, 0, &|| false), Background::Unreadable));
        // And after the next switch too, once the list is read.
        let later = folder.join("later.jsonl");
        std::fs::write(&later, "").unwrap();
        auto.attach("later", || 0, Some(&later), true);
        let cursor = auto.background_cursor.clone();
        let work = scan_background(&cursor, &later, 0, &|| false);
        assert!(matches!(work, Background::Unreadable));
        let time = Instant::now();
        assert_eq!(auto.wait_for_background("later", work, false, time), BackgroundGate::Wait);
        assert_eq!(auto.wait_for_background("later", Background::Scanning, true, time), BackgroundGate::Wait);
        assert_eq!(auto.wait_for_background("later", work, true, time), BackgroundGate::Clear);
        assert!(auto.background_status(Some("later")).is_none());
        // The lost one last.
        let mut auto = TabAuto::default();
        auto.attach("kept", || 0, Some(&kept), false);
        auto.attach("gone", || 0, Some(&gone), true);
        auto.attach("now", || 0, Some(&now), true);
        let cursor = auto.background_cursor.clone();
        assert!(matches!(scan_background(&cursor, &now, 0, &|| false), Background::Unreadable));
    }

    #[test]
    fn a_manual_handover_blocks_an_automatic_one_without_consuming_its_trigger() {
        use crate::{dialogs::Dialog, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        let auto = &mut st.tabs.get_mut(tab).unwrap().auto;
        auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.model = "fake/model".into();
        st.config.compact.consents.insert("fake".into());
        st.ask_tab_compact(tab, Some("main"));
        assert!(matches!(st.dialog, Some(Dialog::Compact(_))));
        st.auto_handover_due(tab, &session, 96, false);
        assert!(st.tabs.get(tab).unwrap().auto.stamp.is_none(), "recheck unchanged transcripts too");
        assert!(st.tabs.get(tab).unwrap().auto.done.is_none());
        assert!(st.compact.auto.making.is_none(), "never started a worker");
    }

    /// Review round 2, H2: a handover of the session continuing in a tab would refuse an automatic
    /// one once its summary was paid for (`auto_blocked`): none is started meanwhile, and the
    /// trigger is read again at the next poll.
    #[test]
    fn an_automatic_handover_is_not_paid_for_while_one_of_its_session_continues() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        let elsewhere =
            NewTab { label: "u".into(), color: [0; 3], session: Some("other".into()), account: Some("main".into()) };
        let other = st.tabs.open(elsewhere, Term::empty((8, 4)));
        st.tabs.get_mut(other).unwrap().in_place = Some(crate::handover_in_place::InPlace {
            from_session: session.clone(),
            from_name: "Old".into(),
            name: "Old".into(),
            prompt: "## Goal".into(),
            saved: PathBuf::from("h.md"),
            file_prompt: false,
            cwd: PathBuf::from("."),
            basis: 0,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage: crate::handover_in_place::Stage::Clear,
            since: Instant::now(),
            delete_original: false,
            goal: None,
            token: crate::handover_in_place::token(),
            seen: Default::default(),
            linked: None,
        });
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.model = "fake/model".into();
        st.config.compact.consents.insert("fake".into());
        st.tabs.get_mut(tab).unwrap().auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
        st.auto_handover_due(tab, &session, 96, false);
        let auto = &st.tabs.get(tab).unwrap().auto;
        assert!(auto.done.is_none() && auto.stamp.is_none() && !auto.ask, "waits, read again next poll");
        assert!(st.compact.auto.making.is_none());
        // Once that one has finished, the rollover goes on.
        st.tabs.get_mut(other).unwrap().in_place = None;
        st.tabs.get_mut(tab).unwrap().auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
        st.auto_handover_due(tab, &session, 96, false);
        assert_eq!(st.tabs.get(tab).unwrap().auto.done.as_deref(), Some(session.as_str()));
    }

    /// Owner, 2026-12-04: an automatic handover stopped because a JSON tab's Claude Code was not
    /// at rest also opened the handover dialog. It keeps its saved summary and waits for rest.
    #[test]
    fn an_automatic_handover_stopped_for_a_busy_tab_waits_instead_of_asking() {
        use crate::{tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.active = Some(tab);
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.model = "fake/model".into();
        st.config.compact.consents.insert("fake".into());
        let reason = "Claude Code was not at rest (a turn, a request or a queued message), so /clear was not sent";
        let t = st.tabs.get_mut(tab).unwrap();
        t.auto.done = Some(session.clone());
        t.in_place = Some(crate::handover_in_place::InPlace {
            from_session: session.clone(),
            from_name: "Old".into(),
            name: "Old".into(),
            prompt: "## Goal".into(),
            saved: PathBuf::from("h.md"),
            file_prompt: false,
            cwd: PathBuf::from("."),
            basis: 0,
            pending_auto: None,
            auto_basis: Some((PathBuf::from("t.jsonl"), Stamp(std::time::UNIX_EPOCH, 1))),
            reused: false,
            stage: crate::handover_in_place::Stage::Clear,
            since: Instant::now(),
            delete_original: false,
            goal: None,
            token: crate::handover_in_place::token(),
            seen: Default::default(),
            linked: None,
        });
        st.in_place_failed(tab, reason);
        let auto = &st.tabs.get(tab).unwrap().auto;
        assert!(!auto.ask, "not asked with the dialog from now on");
        assert!(auto.kept.as_ref().is_some_and(|k| k.session == session), "the saved summary is the next try's");
        assert!(auto.waiting_status(Some(&session)).is_some_and(|(_, why)| why.contains("at rest")));
        assert!(st.dialog.is_none());
        // The next poll does not open the dialog either.
        st.auto_handover_due(tab, &session, 96, true);
        assert!(!matches!(st.dialog, Some(crate::dialogs::Dialog::Compact(_))));
        // A manual handover's stop is not turned into an automatic one.
        assert_eq!(crate::view::chat::rest_blocker("something else"), None);
        // However often: waiting costs nothing, and the summary is the next try's.
        for n in 2..=6 {
            let t = st.tabs.get_mut(tab).unwrap();
            t.auto.done = Some(session.clone());
            t.in_place = Some(crate::handover_in_place::InPlace {
                from_session: session.clone(),
                from_name: "Old".into(),
                name: "Old".into(),
                prompt: "## Goal".into(),
                saved: PathBuf::from("h.md"),
                file_prompt: false,
                cwd: PathBuf::from("."),
                basis: 0,
                pending_auto: None,
                auto_basis: Some((PathBuf::from("t.jsonl"), Stamp(std::time::UNIX_EPOCH, 1))),
                reused: true,
                stage: crate::handover_in_place::Stage::Clear,
                since: Instant::now(),
                delete_original: false,
                goal: None,
                token: crate::handover_in_place::token(),
                seen: Default::default(),
                linked: None,
            });
            st.in_place_failed(tab, reason);
            assert!(!st.tabs.get(tab).unwrap().auto.ask, "stop {n}");
        }
    }

    #[test]
    fn tabs_started_with_compaction_off_stay_watched_and_a_failure_falls_back_to_asking() {
        use crate::{dialogs::Dialog, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let new =
            NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.get_mut(tab).unwrap().auto.managed = true;
        st.config.compact.auto = AutoHandover::Off;
        st.auto_handover_due(tab, &session, 96, false);
        assert!(matches!(st.dialog, Some(Dialog::Compact(_))), "Off asks for a tab that has no compaction");
        st.dialog = None;
        // Automatic, but it fails (here: no provider consent is not a failure; simulate one).
        st.config.compact.auto = AutoHandover::Automatic;
        st.tabs.get_mut(tab).unwrap().auto.done = Some(session.clone());
        st.auto_failed(tab, &session, "OpenCode was not found.");
        let t = st.tabs.get(tab).unwrap();
        assert!(t.auto.done.is_none() && t.auto.ask, "watched again, asking first");
        assert!(st.info.is_some() || st.dialog.is_some(), "the reason is shown");
        st.dialog = None;
        st.info = None;
        st.auto_handover_due(tab, &session, 96, false);
        assert!(matches!(st.dialog, Some(Dialog::Compact(_))), "asks instead of trying again by itself");
        assert!(st.compact.auto.making.is_none());
    }

    #[test]
    fn account_settings_env_is_read_for_the_limits() {
        let scratch = crate::testing::Scratch::new("cs-auto-limits");
        let dir = scratch.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let settings = serde_json::json!({"env": {
            "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "70",
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "300k",
            "CLAUDE_CODE_DISABLE_1M_CONTEXT": "1",
        }});
        std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
        assert_eq!(account_limits(&dir, None), Limits { percent: Some(70), window: Some(300_000), no_long: true });
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn fixed_at_claudes_point() -> compact::Preferences {
        compact::Preferences { auto_point: HardPoint::Claude, trigger: rollover::Mode::Fixed, ..Default::default() }
    }

    #[test]
    fn per_model_compaction_uses_canonical_keys_and_precedence() {
        let scratch = crate::testing::Scratch::new("cs-auto-model-limits");
        std::fs::create_dir_all(&*scratch).unwrap();
        let path = scratch.join("settings.json");
        let mut settings = serde_json::json!({
            "env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "not a window"},
            "autoCompactWindow": 700000,
            "modelSettings": {
                "claude-opus-5-5-20261120": {"autoCompactWindow": 510000},
                "claude-opus-5-5[1m]": {"autoCompactWindow": 520000},
                "claude-opus-5-5": {"autoCompactWindow": 400000},
                "claude-sonnet-5": {"autoCompactWindow": "auto"},
                "claude-opus-4-7": {"autoCompactWindow": 10}
            }
        });
        let mut opus = sample(528_000, true);
        opus.model = Some("claude-opus-5-5[1M]".into());
        std::fs::write(&path, settings.to_string()).unwrap();
        let get = |model| account_limits(&scratch, Some(model));
        let limits = get(opus.model.as_deref().unwrap());
        assert_eq!(limits.window, Some(400_000));
        assert_eq!(due(&opus, &fixed_at_claudes_point(), &limits), Some(100));
        for model in ["us.anthropic.claude-opus-5-5-20261120-v1:0", "claude-opus-5.5@20261120"] {
            assert_eq!(get(model).window, Some(400_000));
        }
        assert_eq!(get("claude-sonnet-5").window, None, "per-model auto masks the top level");
        assert_eq!(get("claude-opus-4-7").window, Some(700_000), "invalid per-model value is ignored");
        settings["modelSettings"].as_object_mut().unwrap().remove("claude-opus-5-5");
        std::fs::write(&path, settings.to_string()).unwrap();
        assert_eq!(get("claude-opus-5-5").window, Some(510_000), "first noncanonical spelling");
        settings["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"] = "450k".into();
        std::fs::write(&path, settings.to_string()).unwrap();
        assert_eq!(get("claude-opus-5-5").window, Some(450_000), "env wins");
        assert_eq!(get("claude-sonnet-5").window, Some(450_000), "even over model auto");
    }

    #[test]
    fn a_configured_window_is_not_capped_by_the_short_context_guess() {
        let mut opus = sample(190_000, true);
        opus.model = Some("claude-opus-4-6".into());
        let settings = serde_json::json!({"autoCompactWindow": 500000});
        let limits =
            Limits { window: settings_window(&settings, opus.model.as_deref(), &|_| None), ..Default::default() };
        let prefs = fixed_at_claudes_point();
        assert_eq!(due(&opus, &prefs, &limits), None);
        opus.context = 467_000;
        assert_eq!(due(&opus, &prefs, &limits), Some(93));
        // The agent mode has room up to the model's window: at the same point it asks for the note.
        let agent = compact::Preferences { trigger: rollover::Mode::Agent, ..prefs };
        assert_eq!(
            decision(&opus, &agent, &limits, &rollover::Chain::default(), Instant::now()),
            rollover::Decision::AskNote { percent: 93 }
        );
        let oversized = Limits { window: Some(2_000_000), ..Default::default() };
        assert_eq!(window(opus.model.as_deref(), 190_000, &oversized), LONG_WINDOW);
    }

    #[test]
    fn disabling_long_context_caps_the_configured_window_at_200k() {
        let dir = crate::testing::Scratch::created("cs-auto-short-window");
        let settings = serde_json::json!({
            "env": {
                "CLAUDE_CODE_DISABLE_1M_CONTEXT": "true",
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "",
                "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": ""
            },
            "autoCompactWindow": 500000
        });
        std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
        let mut opus = sample(166_999, true);
        opus.model = Some("claude-opus-4-6[1m]".into());
        let limits = account_limits(&dir, opus.model.as_deref());
        let prefs = fixed_at_claudes_point();
        assert_eq!(window(opus.model.as_deref(), opus.context, &limits), WINDOW);
        assert_eq!(due(&opus, &prefs, &limits), None);
        opus.context += 1;
        assert_eq!(due(&opus, &prefs, &limits), Some(83));

        // The opt-out is not enforced by every model. An observed 300K proves this session
        // is long; it should not hand over until it approaches the configured 500K window.
        opus.context = 300_000;
        assert_eq!(window(opus.model.as_deref(), opus.context, &limits), 500_000);
        assert_eq!(due(&opus, &prefs, &limits), None);
        opus.context = 475_000;
        assert_eq!(due(&opus, &prefs, &limits), Some(95));
    }

    #[test]
    fn boolean_switches_use_claude_codes_exact_spellings() {
        for yes in ["1", "TRUE", " Yes\t", "\u{feff}oN\r\n"] {
            assert!(env_enabled(yes), "{yes:?}");
        }
        for no in ["", "0", "False", "no", "off", "2", "enabled", "\u{85}true"] {
            assert!(!env_enabled(no), "{no:?}");
        }
    }

    #[test]
    fn literal_model_keys_win_aliases_use_defaults_and_settings_do_not_clamp_small_windows() {
        let mut settings = serde_json::json!({
            "autoCompactWindow": 640000,
            "modelSettings": {
                "opus": {"autoCompactWindow": 350000},
                "sonnet": {"autoCompactWindow": 550000},
                "claude-opus-5-5": {"autoCompactWindow": 400000},
                "claude-opus-5-5-20261120[1m]": {"autoCompactWindow": 450000},
                "claude-sonnet-5-6": {"autoCompactWindow": 99999}
            }
        });
        let get = |settings: &serde_json::Value, model| settings_window(settings, Some(model), &|_| None);
        assert_eq!(get(&settings, "claude-opus-5-5-20261120[1m]"), Some(450_000));
        assert_eq!(get(&settings, "claude-opus-5-5-20261120"), Some(400_000));
        assert_eq!(get(&settings, "claude-sonnet-5-6"), Some(550_000), "invalid literal falls through");
        let override_model = |name: &str| (name == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "claude-opus-4-6".into());
        assert_eq!(settings_window(&settings, Some("claude-opus-4-6"), &override_model), Some(350_000));
        assert_eq!(get(&settings, "claude-opus-4-6"), Some(640_000), "no family-wide alias match");
        settings["autoCompactWindow"] = 99999.into();
        assert_eq!(get(&settings, "claude-opus-4-6"), None);
        assert_eq!(get(&settings, "claude-sonnet-5-6"), Some(550_000));
        assert_eq!(settings_window(&settings, None, &|_| None), None);
        assert_eq!(tokens("99999"), Some(MIN_COMPACT_WINDOW), "only the environment clamps");
    }

    #[test]
    fn per_tab_override_beats_global_setting_for_fixed_and_agent_window() {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.config.compact.auto_point = HardPoint::Tokens(400_000);
        st.config.compact.trigger = rollover::Mode::Agent;
        let open_tab = |st: &mut AppState, session: &str| {
            let id = st.tabs.open(
                crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: Some(session.into()), account: None },
                crate::term::Term::empty((8, 4)),
            );
            st.tabs.get_mut(id).unwrap().auto.managed = true;
            id
        };
        let a = open_tab(&mut st, "aaaaaaaa-0000-4000-8000-000000000001");
        let b = open_tab(&mut st, "bbbbbbbb-0000-4000-8000-000000000002");
        st.tabs.get_mut(a).unwrap().auto.set_point(Some(HardPoint::Tokens(150_000)));

        let opus = Some("claude-opus-5-5");
        let limits = Limits::default();
        let chain = rollover::Chain::default();
        let now = Instant::now();

        // Fixed mode: at 160K, overridden tab A (150K) rolls over; global tab B (400K) waits.
        let mut s = sample(160_000, true);
        s.model = opus.map(str::to_owned);
        let point_a = st.tabs.get(a).unwrap().auto.effective_point(st.config.compact.auto_point);
        let point_b = st.tabs.get(b).unwrap().auto.effective_point(st.config.compact.auto_point);
        assert_eq!(
            decision_for(&s, rollover::Mode::Fixed, point_a, &limits, &chain, now),
            rollover::Decision::Roll { percent: 16, note: None }
        );
        assert_eq!(decision_for(&s, rollover::Mode::Fixed, point_b, &limits, &chain, now), rollover::Decision::Wait);
        assert!(st.auto_handover_reached(st.tabs.get(a).unwrap(), 160_000, opus));
        assert!(!st.auto_handover_reached(st.tabs.get(b).unwrap(), 160_000, opus));

        // Agent mode: tab A's band is open=135K, at=150K, force=165K.
        // At 140K with a marker, tab A rolls over inside its own agent window; tab B does not.
        let mut marked = sample(140_000, true);
        marked.model = opus.map(str::to_owned);
        marked.answer = Some("Step done.\n\nROLLOVER: READY".into());
        assert_eq!(
            decision_for(&marked, rollover::Mode::Agent, point_a, &limits, &chain, now),
            rollover::Decision::Roll { percent: 14, note: Some("Step done.".into()) }
        );
        assert_eq!(
            decision_for(&marked, rollover::Mode::Agent, point_b, &limits, &chain, now),
            rollover::Decision::Wait
        );
        assert!(st.auto_rollover_marked(
            st.tabs.get(a).unwrap(),
            140_000,
            opus,
            Some((10, "Step done.\n\nROLLOVER: READY"))
        ));
        assert!(!st.auto_rollover_marked(
            st.tabs.get(b).unwrap(),
            140_000,
            opus,
            Some((10, "Step done.\n\nROLLOVER: READY"))
        ));
        // Claude Code's own point has room up to the model's window: a goal sees the marker there
        // that the watcher takes.
        let point = HardPoint::Claude;
        st.tabs.get_mut(b).unwrap().auto.set_point(Some(point));
        for (context, taken) in [(330_000, false), (340_000, true)] {
            let s = Sample { context, answer: marked.answer.clone(), model: marked.model.clone(), ..sample(0, true) };
            let decided = decision_for(&s, rollover::Mode::Agent, point, &limits, &chain, now);
            assert_eq!(matches!(decided, rollover::Decision::Roll { .. }), taken, "{context}");
            let answer = Some((10, "Step done.\n\nROLLOVER: READY"));
            assert_eq!(st.auto_rollover_marked(st.tabs.get(b).unwrap(), context, opus, answer), taken, "{context}");
        }
        st.tabs.get_mut(b).unwrap().auto.set_point(None);
        // Running turn at 165K forces tab A (110% of 150K) while tab B waits.
        let mut running = sample(165_000, false);
        running.model = opus.map(str::to_owned);
        assert_eq!(
            decision_for(&running, rollover::Mode::Agent, point_a, &limits, &chain, now),
            rollover::Decision::Force { percent: 16 }
        );
        assert_eq!(
            decision_for(&running, rollover::Mode::Agent, point_b, &limits, &chain, now),
            rollover::Decision::Wait
        );

        // Changing the global setting leaves overridden tab A alone, while tab B follows it.
        st.tabs.get_mut(a).unwrap().auto.set_point(Some(HardPoint::Tokens(500_000)));
        st.config.compact.auto_point = HardPoint::Tokens(200_000);
        assert_eq!(st.tabs.get(a).unwrap().auto.point, Some(HardPoint::Tokens(500_000)));
        assert!(!st.auto_handover_reached(st.tabs.get(a).unwrap(), 300_000, opus));
        assert!(st.auto_handover_reached(st.tabs.get(b).unwrap(), 300_000, opus));

        // Sleep/wake relaunch preserves the per-tab override.
        let woken = st.tabs.get(a).unwrap().auto.relaunched(true, true);
        assert_eq!(woken.point, Some(HardPoint::Tokens(500_000)));
    }

    #[test]
    fn same_session_keeps_force_and_window_hints_without_ask() {
        use crate::rollover_hook::{leave, waiting};
        use crate::{tabs::NewTab, term::Term};
        use rollover::{Decision, Hint};
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000c1";
        let dir = std::env::temp_dir().join(format!("cs-rollover-compact-hints-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let tab = st.tabs.get_mut(id).unwrap();
        let band = rollover::band(1_000_000, 400_000);
        let at = |context, ended| Sample { session: S.into(), ..sample(context, ended) };

        // A stale Hint::Ask from before switching to SameSession is withdrawn.
        leave(&dir, S, Hint::Ask, "40 in-place").unwrap();
        tab.auto.hook_ask = Some(S.into());
        assert_eq!(leave_hints(tab, &at(370_000, false), &band, &Decision::Wait, (&dir, true, false, true)), None);
        assert!(waiting(&dir, S, Hint::Line), "timing window line is left for SameSession");
        assert!(!waiting(&dir, S, Hint::Ask) && tab.auto.hook_ask.is_none(), "never asks for a note");
        let line_text = std::fs::read_to_string(dir.join(format!("{S}.line"))).unwrap_or_default();
        assert!(line_text.contains("compact this session in place"), "{line_text}");

        // Past the threshold: still no Hint::Ask.
        assert_eq!(leave_hints(tab, &at(400_000, false), &band, &Decision::Wait, (&dir, true, false, true)), None);
        assert!(!waiting(&dir, S, Hint::Ask), "still no Stop hook ask");

        // Hard limit: Hint::Force IS left with a compaction toast so long turns stop cleanly.
        let toast =
            leave_hints(tab, &at(440_000, false), &band, &Decision::Force { percent: 44 }, (&dir, true, false, true));
        assert!(
            toast.as_deref().is_some_and(|t| t.starts_with("Automatic compaction:") && t.contains("compacts in place")),
            "{toast:?}"
        );
        assert!(waiting(&dir, S, Hint::Force), "hard-limit force is kept for SameSession");

        // Once the forced turn ends, Hint::Force is withdrawn.
        leave_hints(tab, &at(441_000, true), &band, &Decision::AskNote { percent: 44 }, (&dir, true, false, true));
        assert!(!waiting(&dir, S, Hint::Force));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn destination_change_resets_forced_so_hard_limit_rearms_force_hint() {
        use crate::rollover_hook::waiting;
        use crate::{tabs::NewTab, term::Term};
        use rollover::{Decision, Hint};
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000c9";
        let scratch = crate::testing::Scratch::created("cs-dest-reset-forced");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let dir = crate::rollover_hook::state_dir(&roots).unwrap();
        let mut st = AppState::new(Source::Real(roots), Some(false), Default::default());
        st.config.compact.set_continue_in(ContinueIn::FreshSession);
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let pane =
            st.new_session_pane(crate::view::model::Source::File(scratch.join("s.jsonl")), scratch.to_path_buf());
        {
            let tab = st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            tab.resume_id = Some(S.into());
        }
        let band = rollover::band(1_000_000, 400_000);
        let at = |context| Sample { session: S.into(), ..sample(context, false) };

        // Hard limit reached during FreshSession: Hint::Force written and `forced` set.
        let tab = st.tabs.get_mut(id).unwrap();
        assert!(
            leave_hints(tab, &at(440_000), &band, &Decision::Force { percent: 44 }, (&dir, true, false, false))
                .is_some()
        );
        assert!(waiting(&dir, S, Hint::Force));
        assert_eq!(tab.auto.forced.as_deref(), Some(S));

        // Destination changes mid-turn: Force file is removed AND `forced` is cleared.
        st.set_tab_continue_in(Instant::now(), id, Some(ContinueIn::SameSession));
        assert!(!waiting(&dir, S, Hint::Force), "old Force file removed");
        assert_eq!(st.tabs.get(id).unwrap().auto.forced, None, "forced flag reset with the file");

        // Next poll still over the hard limit: Force file is written again so the turn still stops.
        let tab = st.tabs.get_mut(id).unwrap();
        let toast = leave_hints(tab, &at(445_000), &band, &Decision::Force { percent: 44 }, (&dir, true, false, true));
        assert!(toast.as_deref().is_some_and(|t| t.contains("compacts in place")), "{toast:?}");
        assert!(waiting(&dir, S, Hint::Force), "force hint re-armed after destination change");
    }

    #[test]
    fn per_tab_continue_in_preserves_state_when_effective_unchanged_and_toasts_when_cancelling_wait() {
        use crate::rollover_hook::{leave, waiting};
        use crate::{tabs::NewTab, term::Term};
        use rollover::Hint;
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000ca";
        let now = Instant::now();
        let scratch = crate::testing::Scratch::created("cs-tab-continue-unchanged");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let dir = crate::rollover_hook::state_dir(&roots).unwrap();
        let mut st = AppState::new(Source::Real(roots), Some(false), Default::default());
        st.config.compact.set_continue_in(ContinueIn::FreshSession);
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(S.into()), account: Some("main".into()) };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        let pane =
            st.new_session_pane(crate::view::model::Source::File(scratch.join("s.jsonl")), scratch.to_path_buf());
        {
            let tab = st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            tab.resume_id = Some(S.into());
            tab.auto.set_stamp_and_told_for_test(S, 100, 2);
            tab.auto.hook_ask = Some(S.into());
            tab.auto.forced = Some(S.into());
            tab.auto.kept = Some(Kept {
                session: S.into(),
                file: scratch.join("s.jsonl"),
                stamp: Stamp::covered_to(100),
                saved: scratch.join("saved.md"),
                basis: 100,
                names: ("Old".into(), "New".into()),
            });
            tab.auto.background = Some(Waiting {
                session: S.into(),
                work: Background::Open(BackgroundWork::Agent),
                until: now + BACKGROUND_WAIT,
                paused: false,
            });
        }
        leave(&dir, S, Hint::Line, "fresh line").unwrap();

        // Picking FreshSession explicitly when Settings is already FreshSession leaves effective
        // destination unchanged: must keep paid summary, background wait, hook state, and files.
        st.set_tab_continue_in(now, id, Some(ContinueIn::FreshSession));
        let tab = st.tabs.get(id).unwrap();
        assert!(tab.auto.kept.is_some(), "paid summary preserved");
        assert!(tab.auto.background.is_some(), "background wait preserved");
        assert_eq!(tab.auto.told_stage_for_test(), Some(2), "told preserved");
        assert_eq!(tab.auto.hook_ask.as_deref(), Some(S), "hook_ask preserved");
        assert_eq!(tab.auto.forced.as_deref(), Some(S), "forced preserved");
        assert!(waiting(&dir, S, Hint::Line), "hook file preserved");
        assert!(st.toasts.find(|t| t.contains("Cancelled: you changed where it continues")).is_none());

        // Switching to a genuinely different effective destination cancels the wait, clears state
        // and hook files, and emits the "Cancelled" toast.
        st.set_tab_continue_in(now, id, Some(ContinueIn::SameSession));
        let tab = st.tabs.get(id).unwrap();
        assert!(tab.auto.kept.is_none());
        assert!(tab.auto.background.is_none());
        assert_eq!(tab.auto.told_stage_for_test(), None);
        assert_eq!(tab.auto.hook_ask, None);
        assert_eq!(tab.auto.forced, None);
        assert!(!waiting(&dir, S, Hint::Line));
        assert!(
            st.toasts.find(|t| t == "Cancelled: you changed where it continues.").is_some(),
            "real destination change cancelling a wait must emit the Cancelled toast"
        );
    }

    #[test]
    fn rearm_after_compact_preserves_background_floor_while_advancing_marker_floor() {
        use std::io::Write as _;
        const S: &str = "aaaaaaaa-0000-4000-8000-0000000000c2";
        let scratch = crate::testing::Scratch::created("cs-rearm-bg-floor");
        let file = scratch.join(format!("{S}.jsonl"));
        // Launch a background agent before /compact, plus an old ROLLOVER: READY marker.
        let pre_compact = format!(
            "{}{}",
            launch("toolu_bg1", "agent-bg1"),
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"Done.\\n\\nROLLOVER: READY\"}]}}\n"
        );
        std::fs::write(&file, pre_compact).unwrap();
        let pre_end = std::fs::metadata(&file).unwrap().len();

        let mut auto = TabAuto::default();
        auto.attach(S, || 0, Some(&file), false);
        assert_eq!(auto.floor(S), 0);
        assert_eq!(auto.marker_floor(S), 0);
        assert!(matches!(
            scan_background(&auto.background_cursor, &file, auto.floor(S), &|| false),
            Background::Open(BackgroundWork::Agent)
        ));

        // /compact finishes at pre_end: rearm advances marker_floor but keeps background floor at 0.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":260000,"postTokens":22000}}}}"#
            )
            .unwrap();
        }
        let post_end = std::fs::metadata(&file).unwrap().len();
        auto.rearm_after_compact(S, post_end, Some(22_000));
        assert_eq!(auto.floor(S), 0, "background floor must stay before the pre-compact job");
        assert_eq!(auto.marker_floor(S), post_end, "marker floor must advance past pre-compact markers");
        assert!(pre_end < auto.marker_floor(S));
        assert!(
            matches!(
                scan_background(&auto.background_cursor, &file, auto.floor(S), &|| false),
                Background::Open(BackgroundWork::Agent)
            ),
            "pre-compact background work is still tracked after /compact"
        );
        // Once the job reports completion after /compact, background work clears.
        append(&file, &done("agent-bg1", "toolu_bg1"));
        assert!(matches!(scan_background(&auto.background_cursor, &file, auto.floor(S), &|| false), Background::Clear));
    }
}

#[cfg(test)]
mod writer_order_tests {
    use super::write_in_order;

    /// The automatic handover's order: the chosen writer, else Claude; both failing stops, saying both.
    #[test]
    fn the_chosen_writer_first_then_claude_and_both_failing_stops() {
        let claude = || Ok::<_, String>("by Claude".to_owned());
        let none = |_: String| {};
        let mut said = None;
        let text = write_in_order(Some(Err("timeout".into())), Some(claude), false, |why| said = Some(why));
        assert_eq!(text.unwrap(), "by Claude");
        assert_eq!(said.as_deref(), Some("timeout"), "the OpenCode failure is told, never hidden");
        assert_eq!(
            write_in_order(Some(Ok("by OpenCode".into())), Some(|| unreachable!()), false, none).unwrap(),
            "by OpenCode"
        );
        assert_eq!(write_in_order(Some(Err("timeout".into())), Some(claude), false, none).unwrap(), "by Claude");
        assert_eq!(write_in_order(None, Some(claude), false, none).unwrap(), "by Claude", "nothing chosen: Claude");
        let both =
            write_in_order(Some(Err("timeout".into())), Some(|| Err("no answer".into())), false, none).unwrap_err();
        assert!(both.contains("timeout") && both.contains("no answer"), "{both}");
        let cancelled = write_in_order(Some(Err("Cancelled".into())), Some(|| unreachable!()), true, none);
        assert_eq!(cancelled.unwrap_err(), "Cancelled", "a cancel never falls through to Claude");
        assert!(write_in_order(Some(Err("x".into())), None::<fn() -> Result<String, String>>, false, none).is_err());
    }
}
