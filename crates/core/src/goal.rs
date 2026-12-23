//! A goal Claude Switch keeps for a session: its text, the reminder Switch sends after a turn has
//! ended, Claude's status phrases, and the rules for when a reminder may go.
//!
//! Nothing here reads a file or writes to a terminal. The window gathers the [`Facts`] from the
//! transcript and its send gate, [`Goal::step`] decides, and the window sends. Claude Code's own
//! `/goal` and its hooks are never used.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

mod background;
mod waiting;
use background::{Backoff, Work};
pub use background::{FIRST as BACKGROUND_NUDGE_FIRST, JobOutcome, MAX as BACKGROUND_NUDGE_MAX};
use waiting::Waiting;
pub use waiting::{DEFAULT_MINUTES as DEFAULT_WAIT_MINUTES, MAX_MINUTES as MAX_WAIT_MINUTES};

/// The longest goal kept, in characters. It is one line: the reminder is typed on the CLI's input.
pub const MAX_CHARS: usize = 400;
/// Reminders in a row before the goal pauses by itself (Settings › Chat).
pub const DEFAULT_NUDGES: u8 = 5;
pub const MAX_NUDGES: u8 = 50;
/// How long the CLI's input may rest idle with no turn end on record before the goal pauses.
pub const RECORD_WAIT: Duration = Duration::from_secs(60);
/// How long a MET status waits for the screen to settle before it is taken all the same: a Stop
/// hook that runs longer than [`RECORD_WAIT`] (a test suite) may still send Claude back to work.
/// BLOCKED and WAITING are taken after [`RECORD_WAIT`].
pub const MET_SETTLE_WAIT: Duration = Duration::from_secs(5 * 60);
/// Reminders in all since the goal was set or resumed, as a multiple of the limit in a row: a
/// handover starts the count in a row again, so without this a goal that is never met would be
/// handed on for ever.
pub const TOTAL_FACTOR: u16 = 3;
/// A reminder taken back off a clear input (a card, an agent's view or new work came between its
/// paste and its Enter) goes again after this long; after [`WITHDRAWN_MAX`] in a row with none
/// entered the goal pauses, as the reminder cannot be sent.
pub const WITHDRAWN_WAIT: Duration = Duration::from_secs(15);
pub const WITHDRAWN_MAX: u8 = 5;

const NUDGE_HEAD: &str = "Continue toward the goal: ";
/// The status protocol, as the reminder and the handover's goal section state it. One line: the
/// reminder is typed on the CLI's input.
pub const STATUS_INSTRUCTION: &str = STATUS_TAIL;
const STATUS_TAIL: &str = "When the goal is met, you are blocked or need me, or you are only waiting for background \
     work or someone else, end this reply, and only this reply, with exactly one status line, alone and as the \
     very last line: GOAL STATUS: MET, or GOAL STATUS: BLOCKED - <why>, or GOAL STATUS: WAITING - <what for>. \
     Without that line, or with anything after it, Claude Switch reminds you again. Do not write the line in any \
     other reply.";
/// The tail of 0.1.9 to 0.3.1, which did not say "only this reply": still Switch's own reminder,
/// never the user's.
const EARLIER_TAIL: &str = "When the goal is met, you are blocked or need me, or you are only waiting for background \
     work or someone else, end your reply with exactly one status line, alone and as the very last line: GOAL \
     STATUS: MET, or GOAL STATUS: BLOCKED - <why>, or GOAL STATUS: WAITING - <what for>. Without that line, or with \
     anything after it, Claude Switch reminds you again.";
/// What goes in front of the user's next message once the goal is over (met, or cleared): the
/// reminders before it stay in the conversation and Claude goes on following them. One line. For a
/// cleared goal it goes alone once the session rests before the user writes (owner, 2026-12-01:
/// turns Claude starts by itself kept ending with a status line).
pub const OVER_NOTICE: &str =
    "[Claude Switch: the goal is over. Do not end your replies with a GOAL STATUS line any more.]";

/// `text` with the notice that the goal is over in front of it.
pub fn with_over_notice(text: &str) -> String {
    format!("{OVER_NOTICE}\n\n{text}")
}

/// `text` without the notice [`with_over_notice`] put in front of it: what the user wrote. Text
/// that does not start with the notice and a blank line is returned as it is.
pub fn without_over_notice(text: &str) -> &str {
    let Some(rest) = text.trim_start().strip_prefix(OVER_NOTICE) else { return text };
    ["\n\n", "\r\n\r\n"].iter().find_map(|gap| rest.strip_prefix(gap)).unwrap_or(text)
}

/// Earlier reminders' tails (before 0.1.9's status line): still Switch's own reminders, never
/// the user's messages.
const LEGACY_TAIL: &str = "When it is met, start a line with GOAL MET. If you are blocked or need me, start a line \
     with GOAL BLOCKED and say why.";
const LEGACY_WAITING: &str =
    "If you are only waiting for background work or someone else, start a line with GOAL WAITING.";
/// The longest reason kept from a BLOCKED status line.
const REASON_CHARS: usize = 200;

fn one_line(text: &str) -> String {
    let words: Vec<&str> =
        text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
    words.join(" ")
}

/// Whether [`clean`] would cut `text`.
pub fn too_long(text: &str) -> bool {
    one_line(text).chars().count() > MAX_CHARS
}

/// The goal as it is kept: one line, without control characters, at most [`MAX_CHARS`]. `None`
/// when nothing is left.
pub fn clean(text: &str) -> Option<String> {
    let line = one_line(text);
    let line: String = line.chars().take(MAX_CHARS).collect();
    let line = line.trim_end().to_owned();
    (!line.is_empty()).then_some(line)
}

/// The reminder sent after a turn: one line naming the goal and the status line to end with.
pub fn nudge(goal: &str) -> String {
    let goal = goal.trim();
    let stop = if goal.ends_with(['.', '!', '?', ':', ';']) { "" } else { "." };
    format!("{NUDGE_HEAD}{goal}{stop} {STATUS_TAIL}")
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `prompt` is a reminder Switch sent, for any goal and in any wording Switch has used (a
/// handover leaves them out of the user's prompts).
pub fn is_nudge(prompt: &str) -> bool {
    let text = squash(prompt);
    if waiting::is_prompt(&text) || background::is_prompt(&text) {
        return true;
    }
    if !text.starts_with(NUDGE_HEAD) {
        return false;
    }
    let legacy = text.strip_suffix(LEGACY_WAITING).unwrap_or(&text).trim_end();
    text.ends_with(STATUS_TAIL) || text.ends_with(EARLIER_TAIL) || legacy.ends_with(LEGACY_TAIL)
}

/// Whether `prompt` is the reminder for exactly `goal`, spacing aside.
pub fn is_nudge_for(prompt: &str, goal: &str) -> bool {
    squash(prompt) == squash(&nudge(goal))
}

/// What Claude said about the goal in an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Met,
    /// With the reason given.
    Blocked(String),
    Waiting(String),
}

/// The status line an answer (the turn's last text) ends with, if any. Only its last non-empty
/// line is read, and only when that line is outside code blocks (fenced or indented by four
/// spaces or a tab) and block quotes; no other line of the answer is ever read. So instructions
/// repeated back, recaps ("Last time I wrote: GOAL STATUS: MET"), checklists, headings and
/// negations anywhere else, and a status line followed by anything, say nothing. See
/// the reminder for the exact line.
pub fn signal(markdown: &str) -> Option<Signal> {
    let text = markdown.trim_end();
    let line = text.rsplit('\n').next()?;
    let signal = match line {
        "GOAL STATUS: MET" => Signal::Met,
        _ => {
            let (blocked, reason) = line
                .strip_prefix("GOAL STATUS: BLOCKED - ")
                .map(|s| (true, s))
                .or_else(|| line.strip_prefix("GOAL STATUS: WAITING - ").map(|s| (false, s)))?;
            let reason = reason.trim();
            if reason.is_empty() || ["<why>", "<what for>"].contains(&reason) {
                return None;
            }
            if blocked {
                let mut chars = reason.trim_end_matches('.').chars();
                let mut why: String = chars.by_ref().take(REASON_CHARS).collect();
                if why.is_empty() {
                    return None;
                }
                if chars.next().is_some() {
                    why.push('…');
                }
                Signal::Blocked(why)
            } else {
                Signal::Waiting(reason.to_owned())
            }
        }
    };
    // Ask Markdown only for a candidate.
    top_level_text(text, text.len() - line.len()).then_some(signal)
}

/// Whether the byte `at` of `text` lies in literal text of a top-level paragraph: a lazy
/// list/quote continuation, code example or HTML comment is not Claude speaking. Shared with the
/// rollover marker (`rollover::marker`).
pub(crate) fn top_level_text(text: &str, at: usize) -> bool {
    let mut depth = 0usize;
    let mut paragraph = false;
    for (event, span) in pulldown_cmark::Parser::new(text).into_offset_iter() {
        use pulldown_cmark::{Event, Tag};
        match event {
            Event::Start(Tag::Paragraph) if depth == 0 && span.contains(&at) => {
                // A multi-line inline code span or HTML comment can also live in a paragraph.
                // The protocol keyword itself must be literal text.
                paragraph = true;
                depth += 1;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Text(_) if paragraph && depth == 1 && span.contains(&at) => return true,
            _ => {}
        }
    }
    false
}

/// The section a handover gets for a session with a goal: the new chat learns the goal and the
/// status line before the first reminder.
pub fn handover_section(goal: &str) -> String {
    format!(
        "{HANDOVER_HEADING}\n\n> {}\n\nClaude Switch carries this goal into the new chat and, after a turn has \
         ended, asks to continue toward it. {STATUS_TAIL}\n",
        goal.trim()
    )
}

const HANDOVER_HEADING: &str = "## Goal kept by Claude Switch";

/// The goal a handover document names in its goal section (what the new session's first turn
/// was told), as [`clean`] keeps it; `None` without the section.
pub fn handover_goal(markdown: &str) -> Option<String> {
    let mut lines = markdown.lines().skip_while(|line| line.trim_end() != HANDOVER_HEADING).skip(1);
    let line = lines.find(|line| !line.trim().is_empty())?;
    clean(line.trim_start().strip_prefix('>')?)
}

/// What a handover told the session it continues in: the goal its document names, and its
/// first message (the document, or a request to read its file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handover {
    pub goal: Option<String>,
    pub prompt: String,
}

impl Handover {
    pub fn new(document: &str, prompt: String) -> Self {
        Self { goal: handover_goal(document), prompt }
    }
}

/// Whether a recorded prompt is `sent`, spacing aside (Claude Code may record line ends of a
/// pasted message differently).
pub fn same_prompt(recorded: &str, sent: &str) -> bool {
    squash(recorded) == squash(sent)
}

/// Why a goal is not sending reminders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paused {
    /// The user stopped a turn or chose Pause. (A message of the user's no longer pauses a goal:
    /// owner, 2026-12-02.)
    User,
    /// The limit of reminders in a row was reached.
    Limit,
    /// Claude said GOAL BLOCKED, with its reason.
    Blocked(String),
    /// Claude Switch was restarted, or the session was opened again: nothing is sent into a
    /// session by a window that was not told to in this run.
    Restored,
    /// The Claude Code process left this terminal.
    Exited,
    /// A reminder was typed but could not be entered.
    Failed,
    /// A Stop hook stopped Claude (`continue: false`), with its stop reason: the hook ended the
    /// work, so no reminder sends Claude back to it.
    HookStopped(String),
    /// The limit of reminders in all, across handovers, was reached.
    Total,
    /// Copied to a handover session while leaving this session's goal intact and paused.
    HandedOver,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    /// Claude said GOAL WAITING at this turn end.
    Waiting(u64),
    Paused(Paused),
    /// Claude said GOAL MET.
    Met,
}

/// Whether Claude has been told that the goal is over (the notice goes with the user's next
/// message, once).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Over {
    /// No goal has ended since the last one was set or taken up, or none was ever reminded.
    #[default]
    None,
    /// A reminded goal ended; the next message of the user's carries the notice.
    Pending(String),
    /// The notice went with a message.
    Told,
}

/// A goal kept for one session in one tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    waiting: Option<Waiting>,
    /// A timed reminder varies with its send time. Keep its exact wording for transcript matching.
    check_prompt: Option<String>,
    /// `check_prompt` is a background nudge: it counts in the streak as an ordinary reminder does.
    check_background: bool,
    /// The background nudge this look found due, while it is: what [`Goal::prepare_reminder`]
    /// stages. Set anew at every look.
    background_due: Option<String>,
    pub text: String,
    /// The session it belongs to. It follows that session through Switch's own handover only.
    pub session: String,
    pub status: Status,
    /// Reminders sent in a row since it was set, resumed or carried over.
    pub nudges: u8,
    /// Reminders sent in all since it was set or resumed, handovers included.
    pub total: u16,
    /// This session has received the status protocol, even before an edit or Resume.
    pub exposed: bool,
    /// Why no reminder goes right now, for the goal's line; `None` when a turn is simply running.
    pub hold: Option<&'static str>,
    /// Prompts recorded at or past this transcript offset are judged (the user's own count as the
    /// user's messages). `None` after a handover: the new session's first prompt is the handover itself, so
    /// judging starts with its first ended turn.
    floor: Option<u64>,
    /// While `floor` is `None`: the handover's first message, when its document named this
    /// goal's current text. Only that turn (the session's first prompt, that very message) may
    /// give a status before the goal's own reminder; a goal edited after the handover was
    /// written, or one it never named, has no such turn.
    handover: Option<String>,
    /// The newest message of the user's already taken into account (its offset): a message counts
    /// once, and while the goal is blocked only one recorded after the BLOCKED turn's end is the
    /// answer.
    heard: Option<u64>,
    /// While blocked: the BLOCKED turn's end. Only a message entered after it (its Enter went
    /// once the turn was over, not a message queued into that turn and released after it) is
    /// the answer.
    blocked_end: Option<u64>,
    /// The goal's first message (the reminder that tells the session the goal and the status
    /// line) has gone. Until it has, it is due at the first turn end after the goal was set, even
    /// while background work runs; only the reminders after it wait for that work.
    told: bool,
    /// Where the transcript ended when the last reminder went: the next one needs that reminder
    /// recorded at or past it, and a turn end after it.
    sent: Option<u64>,
    /// The last reminder's verified (transcript generation, prompt, end).
    reply: Option<(u64, u64, u64)>,
    /// The wait for the background work that holds the reminder now, and its back-off.
    backoff: Option<Backoff>,
    /// Only MCP tasks whose start is recorded at or past this offset hold a reminder. Set to where
    /// the current Claude Code process attached to the session (0 in a handover's new session),
    /// so a task started by a process that is gone, before a `/resume`, never holds it, while one
    /// started by the turn running when the goal was set does. It moves forward only on Resume of
    /// a goal read back after a restart (to where the current process attached); not on other
    /// Resumes, nor on a wake from WAITING.
    mcp_from: u64,
    /// Since when the input has rested idle without an eligible turn end.
    lost: Option<Instant>,
    /// Since when the status of the turn that ended at this offset has waited for the screen to
    /// settle. A wait for another turn's status starts afresh.
    unsettled: Option<(u64, Instant)>,
    /// When a reminder was last asked for: one whose turn fell out of the history kept goes again
    /// no sooner than [`RECORD_WAIT`] after it.
    last_send: Option<Instant>,
    /// Reminders taken back off a clear input in a row, and when the next may go.
    withdrawn: u8,
    retry_at: Option<Instant>,
    /// The transcript generation `floor`, `sent` and the other offsets were measured in; `None`
    /// until the first look. A rewritten transcript (a new generation) makes them meaningless.
    generation: Option<u64>,
}

/// What the window knows when it asks whether a reminder may go.
#[derive(Clone, Debug, Default)]
pub struct Facts<'a> {
    /// Shared Chat setting. Zero disables waiting nudges.
    pub wait_minutes: u8,
    /// A Monitor can deliver a wake while a goal is WAITING.
    pub monitored: bool,
    /// Unix seconds when observed, and the WAITING answer's own timestamp when available.
    pub wall: i64,
    pub signal_time: Option<i64>,
    /// The session the tab verifiably runs; `None` while that is not known.
    pub session: Option<&'a str>,
    /// Switch's own handover is taking this tab from the goal's session to a new one.
    pub carrying: bool,
    /// The transcript has been read.
    pub loaded: bool,
    /// Latest complete records are not available yet; do not trust any cached status.
    pub unread: bool,
    /// Independent process-wide check (including work outside the visible transcript).
    pub work_hold: Option<&'static str>,
    /// `work_hold` is only the window's own first reading of the transcript, not work that runs
    /// (review F34): a long transcript is read in small slices, and that must not use up the wait.
    pub scanning: bool,
    pub generation: u64,
    /// Where the main session's transcript ends now (offsets of `generation`).
    pub transcript_end: u64,
    /// The CLI's screen has rested (no turn, card or keys on their way) for a short settle time,
    /// so no Stop hook or other step of the turn is still running: only then is a status taken
    /// from a turn that just ended.
    pub settled: bool,
    /// Why the screen has not settled (a bell, an unverified session, a full-screen view, a
    /// turn still running…), when it has not.
    pub unsettled: Option<&'static str>,
    /// A Stop hook stopped Claude at the end of the turn read now (after the goal's start): its
    /// stop reason.
    pub hook_stop: Option<String>,
    /// Claude Code recorded the user's Esc ("[Request interrupted by user]") in the turn read
    /// now, after the goal's last reminder (or its start): the user took the turn over.
    pub interrupted: bool,
    /// The newest prompt of the main session at or past [`Goal::judged_from`] that the user sent
    /// (not a reminder, not a slash command).
    pub user_prompt: Option<u64>,
    /// Where the transcript ended when [`user_prompt`](Self::user_prompt)'s Enter went, when the
    /// window knows it (a message Chat entered into a running turn, which Claude Code released
    /// later); `None`: at the prompt itself.
    pub user_entered: Option<u64>,
    /// The newest recorded reminder for this goal.
    pub nudge_prompt: Option<u64>,
    /// The main session's turn has ended with nothing pending: the offset of its end.
    pub ended: Option<u64>,
    /// The session has no record at all yet: a new chat nothing was sent in.
    pub empty: bool,
    /// The handover prompt has been recorded; only then can its first turn be missing an end.
    pub handover_started: bool,
    /// The turn that ended is the session's first, started by the handover's own first message
    /// ([`Goal::handover_prompt`]) and by nothing else. Slash commands typed at rest after it
    /// (Switch's `/rename`, `/model`) and their output may follow; `signal` is then that turn's.
    pub handover_turn: bool,
    /// What Claude's answers of the turn that ended say about the goal.
    pub signal: Option<Signal>,
    /// A delivery or new assistant text that can wake a waiting goal.
    pub wake: Option<u64>,
    /// The turn that ended was started by this goal's reminder for its current text, recorded
    /// at or past the goal's start. Only such a turn (or a handover's first) gives a status.
    pub reminder_answer: bool,
    /// The newest reminder's turn ended before a delivery started the turn read now: the
    /// reminder's offset (it must be [`nudge_prompt`](Self::nudge_prompt)), its turn's end, and
    /// that turn's status, read from its final text under the same rules as `signal`.
    pub earlier_signal: Option<(u64, u64, Signal)>,
    pub reminder_end: Option<u64>,
    pub reminder_history_unknown: bool,
    /// A background shell of the session is still running.
    pub background: bool,
    /// The terminal's agent list shows a subagent running.
    pub agents: bool,
    /// The background tasks still awaiting a notification (MCP tasks, workflows, background
    /// agents the terminal's list does not show): their IDs and the transcript offsets where they
    /// started.
    pub mcp: &'a [(&'a str, u64)],
    /// Verified worker jobs whose bridge state file has a recognized terminal outcome while the
    /// transcript's MCP task is still running (no `<task-notification>` arrived).
    pub finished_jobs: &'a [(&'a str, JobOutcome)],
    /// The send gate would take a message now: the CLI's input rests idle and nothing holds it.
    pub idle: bool,
    /// Why the send gate would not take a reminder now (a card waits, a draft, a queued send, a
    /// subagent's view, a handover on its way…).
    pub hold: Option<&'static str>,
    /// Reminders allowed in a row.
    pub limit: u8,
}

/// What [`Goal::step`] asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing to do, nothing changed.
    Wait,
    /// The goal's state changed (redraw; a met goal is forgotten on disk).
    Changed,
    /// Send the reminder now, then call [`Goal::sent`].
    Send,
    /// The tab runs another session: the goal is not this tab's any more.
    Gone,
}

/// A due waiting check that a Stop hook holds, for the goal line.
const HELD_BY_HOOK: &str = "a Stop hook";
const WAIT_BACKGROUND: &str = "waiting for background work to report";
const WAIT_MCP: &str = "waiting for background tasks to report";
const WAIT_RECORD: &str = "waiting for a turn end on record";
const WAIT_SETTLE: &str = "waiting for the turn to settle";
const WAIT_UNREAD: &str = "waiting for the latest transcript records";
const WAIT_RETRY: &str = "the reminder was taken back; sending it again shortly";
const WAIT_HANDOVER_MESSAGE: &str = "waiting for the handover's first message";

impl Goal {
    /// A goal set now, where the transcript ends at `end`. MCP tasks recorded at or past
    /// `mcp_from` (where the current process attached, or the running turn started) hold it.
    pub fn new(text: &str, session: &str, end: u64, mcp_from: u64) -> Option<Self> {
        Some(Self {
            waiting: None,
            check_prompt: None,
            check_background: false,
            background_due: None,
            text: clean(text)?,
            session: session.to_owned(),
            status: Status::Active,
            nudges: 0,
            total: 0,
            exposed: false,
            hold: None,
            floor: Some(end),
            handover: None,
            heard: None,
            blocked_end: None,
            told: false,
            sent: None,
            reply: None,
            backoff: None,
            mcp_from: mcp_from.min(end),
            lost: None,
            unsettled: None,
            last_send: None,
            withdrawn: 0,
            retry_at: None,
            generation: None,
        })
    }

    /// A goal read back for a session that was opened again: paused until the user resumes it.
    pub fn restored(text: &str, session: &str) -> Option<Self> {
        let mut goal = Self::new(text, session, 0, 0)?;
        goal.status = Status::Paused(Paused::Restored);
        // The session heard it in an earlier run: after Resume it waits for background work.
        goal.told = true;
        Some(goal)
    }

    /// The same goal in the session a handover continued in: the counter starts again, and a
    /// paused goal stays paused. A met goal is not carried.
    pub fn carried(&self, session: &str, handover: Option<&Handover>) -> Option<Self> {
        let told = handover.filter(|h| h.goal.as_deref() == Some(self.text.as_str())).map(|h| h.prompt.clone());
        (self.status != Status::Met).then(|| Self {
            waiting: None,
            check_prompt: None,
            check_background: false,
            background_due: None,
            text: self.text.clone(),
            session: session.to_owned(),
            // The handover itself starts a new conversation; old offsets don't carry over.
            status: if self.active() { Status::Active } else { self.status.clone() },
            nudges: 0,
            total: self.total,
            exposed: told.is_some(),
            hold: None,
            floor: None,
            heard: None,
            blocked_end: None,
            // A handover that named the goal told the new session; else its first reminder does.
            told: told.is_some(),
            handover: told,
            sent: None,
            reply: None,
            backoff: None,
            // A new conversation: every task in it is the goal's.
            mcp_from: 0,
            lost: None,
            unsettled: None,
            last_send: None,
            withdrawn: 0,
            retry_at: None,
            generation: None,
        })
    }

    pub fn active(&self) -> bool {
        matches!(self.status, Status::Active | Status::Waiting(_))
    }

    /// Blocked: a message of the user's is the answer that takes it up again, so the window keeps
    /// reading the transcript for one (it sends nothing).
    pub fn answerable(&self) -> bool {
        matches!(self.status, Status::Paused(Paused::Blocked(_)))
    }

    /// The offset from which the window looks for prompts; `None` when it need not look. A
    /// message of the user's already heard is not looked for again.
    pub fn judged_from(&self) -> Option<u64> {
        let floor = self.floor.map(|floor| self.heard.map_or(floor, |heard| floor.max(heard.saturating_add(1))));
        match (floor, self.sent) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// First possible record of the most recent reminder actually entered by Switch.
    pub fn last_enter(&self) -> Option<u64> {
        self.sent
    }

    /// The handover's first message, while its first turn may still give a status.
    pub fn handover_prompt(&self) -> Option<&str> {
        self.handover.as_deref().filter(|_| self.floor.is_none())
    }

    /// The offset from which Claude's answers are read for goal signals: what was
    /// said before the goal was set or resumed is not about it. `None` after a handover, whose
    /// first turn already knows the phrases.
    pub fn answers_from(&self) -> Option<u64> {
        match self.status {
            Status::Waiting(end) => Some(end.saturating_add(1).max(self.floor.unwrap_or(0))),
            _ => self.floor,
        }
    }

    /// The user's Pause, or a turn the user stopped.
    pub fn pause(&mut self) -> bool {
        let active = self.active();
        if active {
            self.waiting = None;
            self.status = Status::Paused(Paused::User);
            self.hold = None;
        }
        active
    }

    /// Pauses an active goal because a copy was handed over to a continuation session.
    pub fn pause_handed_over(&mut self) -> bool {
        let active = self.active();
        if active {
            self.waiting = None;
            self.status = Status::Paused(Paused::HandedOver);
            self.hold = None;
            self.lost = None;
            self.unsettled = None;
            self.backoff = None;
            self.retry_at = None;
        }
        active
    }

    /// The user's Resume: reminders start again from where the transcript ends now, with the
    /// counter at nought. Resume never declares an open task finished.
    pub fn resume(&mut self, end: u64, attached: Option<u64>) {
        self.waiting = None;
        self.check_prompt = None;
        if self.status == Status::Paused(Paused::Restored) {
            self.mcp_from = self.mcp_from.max(attached.unwrap_or(end).min(end));
        }
        self.backoff = None;
        self.background_due = None;
        self.check_background = false;
        self.status = Status::Active;
        self.nudges = 0;
        self.total = 0;
        self.withdrawn = 0;
        self.retry_at = None;
        self.hold = None;
        self.floor = Some(end);
        self.sent = None;
        self.reply = None;
        self.lost = None;
        self.unsettled = None;
    }

    /// The offsets this goal holds (where it was set, edited or resumed) were measured in the
    /// transcript's `generation`.
    pub fn measured_in(&mut self, generation: u64) {
        self.generation = Some(generation);
    }

    /// Whether the open MCP task `id`, whose start is recorded at `start`, holds this goal's
    /// reminder.
    pub fn holds_mcp(&self, _id: &str, start: u64) -> bool {
        start >= self.mcp_from
    }

    /// Edits keep the protocol already delivered in this session, the current wait and the
    /// user's messages already heard.
    pub fn replacing(mut self, old: &Goal) -> Self {
        if old.session.eq_ignore_ascii_case(&self.session) {
            self.exposed = old.exposed;
            self.heard = old.heard;
            // A goal whose first message went waits for background work with the edited text
            // too; one whose first message is still due keeps it due.
            self.told = old.told;
            self.backoff.clone_from(&old.backoff);
        }
        self
    }

    pub fn observed_reply_end(&self, generation: u64, prompt: u64) -> Option<u64> {
        self.reply.filter(|(recorded, at, _)| *recorded == generation && *at == prompt).map(|(_, _, end)| end)
    }

    /// The reminder went, where the transcript of `generation` ended at `end`.
    pub fn sent(&mut self, end: u64, generation: u64) {
        if self.generation.is_some_and(|known| known != generation) {
            // The goal's start was measured in a transcript since rewritten: it starts here, and
            // a message heard in the old reading means nothing in the new one.
            self.floor = Some(end);
            self.heard = None;
            self.reply = None;
        }
        self.generation = Some(generation);
        let background = self.background_due.take().is_some();
        if background {
            // A background nudge (`check_prompt` holds its words), also one that goes while
            // Claude said WAITING: the next one for the same work waits twice as long. It counts
            // in neither limit: work that still runs is no reminder nobody heeded (owner,
            // 2026-12-09: goals paused while agents and shells were still at work).
            self.status = Status::Active;
            self.waiting = None;
            if let Some(backoff) = &mut self.backoff {
                backoff.nudged();
            }
        } else if matches!(self.status, Status::Waiting(_)) {
            // A timed check on what Claude said it waits for: as a background nudge, in neither
            // limit; its own back-off spaces them.
            self.floor = Some(end);
            self.status = Status::Active;
            if let Some(waiting) = &mut self.waiting {
                waiting.count += 1;
            }
        } else {
            self.waiting = None;
            self.check_prompt = None;
            self.check_background = false;
            self.nudges = self.nudges.saturating_add(1);
            self.total = self.total.saturating_add(1);
            self.backoff = None;
        }
        self.withdrawn = 0;
        self.retry_at = None;
        self.exposed = true;
        self.told = true;
        self.sent = Some(end);
        self.reply = None;
        self.hold = None;
        self.lost = None;
        self.floor.get_or_insert(end);
    }

    /// The reminder was typed and could not be entered.
    pub fn failed(&mut self) {
        self.waiting = None;
        self.status = Status::Paused(Paused::Failed);
        self.hold = None;
    }

    /// The reminder was typed and taken back off a clear input before its Enter (a question, a
    /// permission prompt, an agent's view or new background work came in between): nothing went,
    /// so the goal goes on and sends it again after [`WITHDRAWN_WAIT`], once the gate allows.
    /// Only after [`WITHDRAWN_MAX`] in a row does it pause as [`Paused::Failed`].
    pub fn withdrawn(&mut self, now: Instant) {
        if !self.active() {
            return;
        }
        self.withdrawn = self.withdrawn.saturating_add(1);
        if self.withdrawn >= WITHDRAWN_MAX {
            self.failed();
        } else {
            self.retry_at = Some(now + WITHDRAWN_WAIT);
        }
    }

    /// The exact reminder that can own a turn. A timed check names the wait and its two local times.
    pub fn matches_reminder(&self, text: &str) -> bool {
        match &self.check_prompt {
            Some(prompt) => same_prompt(text, prompt),
            None => is_nudge_for(text, &self.text),
        }
    }

    /// Called immediately before staging, after the send gate accepts the reminder.
    /// `wall` is the real wall clock now (Unix seconds).
    pub fn prepare_reminder(&mut self, minutes: u8, wall: i64, clock: impl Fn(i64) -> String) -> String {
        if let Some(text) = self.background_due.clone().filter(|_| self.active()) {
            self.check_prompt = Some(text.clone());
            self.check_background = true;
            return text;
        }
        if matches!(self.status, Status::Waiting(_))
            && let Some(waiting) = &mut self.waiting
        {
            let text = waiting.prepare(minutes, wall, clock);
            self.check_prompt = Some(text.clone());
            self.check_background = false;
            return text;
        }
        nudge(&self.text)
    }

    pub fn waiting_deadline(&self, minutes: u8) -> Option<i64> {
        self.waiting
            .as_ref()
            .filter(|_| minutes != 0 && self.hold.is_none() && matches!(self.status, Status::Waiting(_)))
            .map(|w| w.deadline(minutes))
    }

    /// Rechecked while the terminal is waiting for the paste's echo, in case Settings changed.
    pub fn waiting_due(&self, minutes: u8, monitored: bool, wall: i64) -> bool {
        self.waiting.as_ref().is_some_and(|w| w.due(minutes, monitored, wall))
    }

    /// The waiting check is due but the send gate holds it: what holds it.
    pub fn waiting_held(&self) -> Option<&'static str> {
        self.waiting.as_ref().filter(|_| matches!(self.status, Status::Waiting(_))).and_then(|w| w.held)
    }

    /// The waiting check's deadline while a monitor runs (two hours after WAITING at the least).
    pub fn waiting_monitored_deadline(&self, minutes: u8) -> Option<i64> {
        self.waiting_deadline(minutes).and(self.waiting.as_ref()).map(|w| w.monitored_deadline(minutes))
    }

    /// The goal's first message is still to go: it is due at the first turn end even while
    /// background work runs (owner, 2026-12-02: a goal set during a turn waited for that work and
    /// never reached the agent). Sent once: [`Goal::sent`] ends it.
    pub fn first_due(&self) -> bool {
        !self.told && self.sent.is_none() && self.status == Status::Active
    }

    /// The reminder due now is a nudge about background work that has run long: like the first
    /// message, it goes while that work runs (the gate still holds it for a turn, a card or a
    /// draft). Set by the look that allowed it, until [`Goal::sent`] or the next look.
    pub fn background_due(&self) -> bool {
        self.background_due.is_some() && self.active()
    }

    /// The reminder due now may go while background work runs: the first message, or a nudge
    /// about that work.
    pub fn jobs_exempt(&self) -> bool {
        self.first_due() || self.background_due()
    }

    /// The goal holds for background work now (not for the gate, not sending), running or
    /// after Claude said WAITING.
    pub fn background_holding(&self) -> bool {
        self.backoff.as_ref().is_some_and(|b| b.holding) && self.hold.is_some() && self.active()
    }

    /// When the next nudge about the background work the goal holds for is due (Unix seconds),
    /// while it holds for that work, nudges are on (`minutes`, the setting, not 0) and the wall
    /// clock is known.
    pub fn background_deadline(&self, minutes: u8) -> Option<i64> {
        self.backoff.as_ref().filter(|_| minutes != 0 && self.background_holding()).and_then(Backoff::deadline)
    }

    /// For a window's tests that begin after the goal's first message: marks it gone without
    /// sending it. Nothing in the app calls it.
    #[doc(hidden)]
    pub fn assume_told(&mut self) {
        self.told = true;
    }

    /// "Goal · 2 of 5", "Goal paused · 2 of 5", "Goal blocked", "Goal met".
    pub fn label(&self, limit: u8) -> String {
        let count = format!("{} of {}", self.nudges.min(limit), limit);
        match &self.status {
            Status::Active => format!("Goal · {count}"),
            Status::Waiting(_) => "Goal · waiting".into(),
            Status::Met => "Goal met".into(),
            Status::Paused(Paused::Blocked(_)) => "Goal blocked".into(),
            Status::Paused(Paused::Limit) => format!("Goal paused · {count}"),
            Status::Paused(Paused::Total) => format!("Goal paused · {} in all", self.total),
            Status::Paused(_) => "Goal paused".into(),
        }
    }

    /// What the goal waits for or why it stopped, in a few words; `None` while a turn runs.
    pub fn state_note(&self) -> Option<String> {
        match &self.status {
            Status::Active => self.hold.map(str::to_owned),
            Status::Waiting(_) => Some("Claude is waiting; reminders resume after a new turn".into()),
            Status::Met => Some("Claude said the goal is met".into()),
            Status::Paused(Paused::User) => Some("you paused it or stopped a turn".into()),
            Status::Paused(Paused::Limit) => Some("the limit of reminders in a row was reached".into()),
            Status::Paused(Paused::Blocked(why)) if why.is_empty() => Some("Claude said it is blocked".into()),
            Status::Paused(Paused::Blocked(why)) => Some(format!("Claude: {why}")),
            Status::Paused(Paused::Restored) => Some("not resumed since this session was opened".into()),
            Status::Paused(Paused::Exited) => Some("Claude Code exited".into()),
            Status::Paused(Paused::Failed) => Some("the reminder could not be sent".into()),
            Status::Paused(Paused::Total) => Some("the limit of reminders across handovers was reached".into()),
            Status::Paused(Paused::HookStopped(why)) => Some(format!("a Stop hook stopped Claude: {why}")),
            Status::Paused(Paused::HandedOver) => Some("copied to the handover session".into()),
        }
    }

    /// One look at the tab. Order: the session, the user's own message (it answers a blocked
    /// goal and starts the count in a row again), the turn's end, what Claude said, the limit,
    /// then what holds a send back.
    pub fn step(&mut self, facts: &Facts<'_>, now: Instant) -> Step {
        let before = (self.status.clone(), self.hold, self.nudges, self.waiting_held());
        let mut step = self.decide(facts, now);
        if step == Step::Send && self.retry_at.is_some_and(|at| now < at) {
            self.hold = Some(WAIT_RETRY);
            step = Step::Wait;
        }
        if step == Step::Send {
            self.last_send = Some(now);
        }
        if !self.active() {
            self.waiting = None;
        }
        let after = (self.status.clone(), self.hold, self.nudges, self.waiting_held());
        if step == Step::Wait && before != after { Step::Changed } else { step }
    }

    fn decide(&mut self, f: &Facts<'_>, now: Instant) -> Step {
        self.background_due = None;
        if let Some(backoff) = &mut self.backoff {
            backoff.holding = false;
        }
        if f.carrying {
            self.lost = None;
            self.hold = Some("waiting for the handover");
            return Step::Wait;
        }
        match f.session {
            Some(session) if !session.eq_ignore_ascii_case(&self.session) => return Step::Gone,
            Some(_) if f.unread && self.active() => {
                // The records read so far may lack the turn's last word: hold, for as long as it
                // takes. A large transcript is read in slices, and one a running turn or
                // background shell keeps writing to is behind its file at many looks; neither is
                // a reason to pause (owner, 2026-12-09: "1 shell running · Goal paused"). No
                // other wait runs on meanwhile: the records read next decide afresh.
                self.hold = Some(WAIT_UNREAD);
                self.lost = None;
                return Step::Wait;
            }
            Some(_) if f.loaded => {}
            _ => {
                self.lost = None;
                return Step::Wait;
            }
        }
        match self.generation {
            Some(known) if known != f.generation => self.rewritten(f.generation, f.transcript_end),
            Some(_) => {}
            None => self.generation = Some(f.generation),
        }
        // A message of the user's own, not heard before (owner, 2026-12-02: it no longer pauses the
        // goal). It answers a blocked goal, which takes the reminders up again as Resume does,
        // from where the transcript ends now; the first reminder goes after that message's turn.
        // A running goal goes on, its count in a row starting again (the limit is for reminders
        // nobody answered). Stop and Pause still pause.
        let message = f
            .user_prompt
            .filter(|at| self.floor.is_some_and(|floor| *at >= floor) && self.heard.is_none_or(|heard| *at > heard));
        // A message queued into the BLOCKED turn and released after it was written before the
        // user read BLOCKED: heard, but no answer (review of `round3`, 2026-12-02).
        let entered = |at: u64| f.user_entered.unwrap_or(at);
        let answer = |at: u64| self.blocked_end.is_none_or(|end| entered(at) > end);
        if let Some(at) = message {
            if matches!(self.status, Status::Paused(Paused::Blocked(_))) && !answer(at) {
                self.heard = Some(at);
            } else if matches!(self.status, Status::Paused(Paused::Blocked(_))) {
                self.resume(f.transcript_end.max(at), None);
                self.heard = Some(at);
                // The facts of this look were gathered for a goal that sends nothing (no gate,
                // no background work, no rest): the next look decides with all of them.
                return Step::Wait;
            } else if self.active() {
                self.nudges = 0;
                self.waiting = None;
            }
            self.heard = Some(at);
        }
        if !self.active() {
            self.hold = None;
            return Step::Wait;
        }
        self.hold = None;
        let mcp: BTreeSet<(&str, u64)> = f.mcp.iter().copied().filter(|(id, at)| self.holds_mcp(id, *at)).collect();
        if let (Some(sent), Some(prompt), Some(end)) = (self.sent, f.nudge_prompt, f.reminder_end)
            && sent <= prompt
            && prompt < end
        {
            self.reply = Some((f.generation, prompt, end));
        }
        // The reminder's own turn ended with a status, but a delivery started another turn before
        // it was read: the same rules as for a turn that ended last (the reminder for this text,
        // entered by Switch since the goal was set, edited or resumed, started it; the window took
        // its final text up to its own end, before the delivery). Never in a WAITING sleep, whose
        // answer is behind the floor.
        if let Some((prompt, end, signal)) = &f.earlier_signal
            && self.status == Status::Active
            && f.nudge_prompt == Some(*prompt)
            && self.sent.is_some_and(|sent| sent <= *prompt)
            && self.answers_from().is_some_and(|from| *prompt >= from)
            && *prompt < *end
        {
            self.accept_signal(signal, *end, true, f);
            if !self.active() {
                return Step::Wait;
            }
        }
        // What holds a due waiting check is read afresh at every look, whatever path it takes.
        if let Some(waiting) = &mut self.waiting {
            waiting.held = None;
        }
        if let Status::Waiting(end) = self.status {
            if f.wake.max(f.user_prompt).is_none_or(|at| at <= end) {
                let work = Self::work(f, &mcp);
                if !work.is_empty() {
                    // Claude said WAITING while background work runs: the timed check waits for
                    // that work, and the nudges about it go on by their schedule (owner,
                    // 2026-12-03: it must not go silent for ever), continuing the back-off.
                    self.hold = Some(WAIT_BACKGROUND);
                    if self.background_wait(&work, &mcp, end, f, now)
                        && f.ended.is_some()
                        && f.idle
                        && f.hook_stop.is_none()
                    {
                        if let Some(hold) = f.hold {
                            self.hold = Some(hold);
                            return Step::Wait;
                        }
                        self.hold = None;
                        return Step::Send;
                    }
                    self.background_due = None;
                    return Step::Wait;
                }
                self.backoff = None;
                let due = self.waiting_due(f.wait_minutes, f.monitored, f.wall) && f.ended.is_some() && f.idle;
                if let Some(waiting) = &mut self.waiting {
                    waiting.held = f.hold.or(f.hook_stop.as_ref().map(|_| HELD_BY_HOOK)).filter(|_| due);
                }
                if due && f.hold.is_none() && f.hook_stop.is_none() {
                    return Step::Send;
                }
                return Step::Wait;
            }
            self.waiting = None;
            self.status = Status::Active;
        }
        // A Stop hook stopped Claude: the hook ended the work, so the goal pauses and says so
        // rather than sending Claude back to it.
        if let Some(why) = &f.hook_stop {
            self.status = Status::Paused(Paused::HookStopped(why.clone()));
            self.hold = None;
            return Step::Wait;
        }
        let ended = match (f.ended, self.sent) {
            // The last reminder must be on record, and its turn over.
            (Some(end), Some(sent)) => f.nudge_prompt.filter(|at| *at >= sent && end > *at).map(|_| end),
            (Some(end), None) => Some(end),
            // A new chat with nothing in it: the reminder is its first message. Not after a
            // handover, whose own first message is still on its way.
            (None, None) if f.empty && self.floor.is_some() => Some(0),
            (None, _) => None,
        };
        let end = match ended {
            Some(end) => end,
            None => {
                // Missing or interrupted turn, before or after the first reminder, or the
                // handover's first message not on record yet.
                self.unsettled = None;
                if f.interrupted {
                    // The user pressed Esc in the terminal and cut the turn off: as Chat's Stop,
                    // the user takes over and the goal pauses (DESIGN.md). Only a reminder lost
                    // without an Esc goes again below.
                    self.pause();
                    self.lost = None;
                    return Step::Wait;
                }
                let handover = self.floor.is_none() && !f.handover_started;
                if !f.idle {
                    // A turn runs: nothing to say.
                    self.hold = handover.then_some(WAIT_HANDOVER_MESSAGE);
                    self.lost = None;
                    return Step::Wait;
                }
                self.hold = Some(if handover { WAIT_HANDOVER_MESSAGE } else { WAIT_RECORD });
                // The input has rested idle a while with no turn end on record (the reminder was
                // lost, Claude Code took it into a turn something else started, or its turn fell
                // out of the history kept): no reason to stop the goal. It goes on as after a
                // turn that ended without a status: the reminder goes again, in the count in a
                // row, so the limit still bounds it. Through 0.1.20 this paused the goal. A turn out
                // of the history kept needs no rest, but never goes within [`RECORD_WAIT`] of the
                // last send: until the new reminder is on record the history still looks unknown.
                let history = self.sent.is_some()
                    && f.reminder_history_unknown
                    && self.last_send.is_none_or(|at| now.saturating_duration_since(at) >= RECORD_WAIT);
                let since = *self.lost.get_or_insert(now);
                if !history && now.saturating_duration_since(since) < RECORD_WAIT {
                    return Step::Wait;
                }
                self.sent = None;
                f.transcript_end
            }
        };
        self.lost = None;
        // The handover's first turn knows the status line (the handover told it); after that, only
        // a turn the goal's own reminder started speaks for the goal.
        let handover_turn = self.handover_prompt().is_some() && f.handover_turn;
        // Only a reminder Switch entered for this text (at or past the floor: `sent` is reset on
        // set, edit and Resume) starts a turn that speaks for the goal; a copy of the reminder's
        // words typed by hand before Switch entered one does not.
        // A message of the user's at or after the reminder (typed into its turn, or a second copy
        // of its words) makes the turn that ended not the reminder's alone: no status. (Until
        // 2026-12-02 that message paused the goal before anything was read.)
        // Only a message inside the reminder's turn (not one after its end, even one released from
        // the queue then).
        let interrupted = f
            .user_prompt
            .zip(f.nudge_prompt)
            .is_some_and(|(user, nudge)| user >= nudge && f.ended.is_none_or(|end| user < end));
        let own = f.reminder_answer && self.sent.is_some() && !interrupted;
        if f.signal.is_some() && (own || handover_turn) && !f.settled {
            // A status from a turn that just ended: taken only once the screen has rested, so a
            // Stop hook still running (before it wrote anything) can go on first. The records
            // are read again then. Not for ever: after a while it is taken all the same (owner,
            // 2026-12-08: a goal answered MET paused instead, and none ever ended). MET waits
            // longer: a Stop hook running a test suite may still send Claude back, and a met goal
            // is forgotten. The status is read afresh at each look, so it is taken only if it
            // still stands then.
            let since = match self.unsettled {
                Some((at, since)) if at == end => since,
                _ => now,
            };
            self.unsettled = Some((end, since));
            let wait = if f.signal == Some(Signal::Met) { MET_SETTLE_WAIT } else { RECORD_WAIT };
            if now.saturating_duration_since(since) < wait {
                self.hold = Some(f.unsettled.unwrap_or(WAIT_SETTLE));
                return Step::Wait;
            }
        }
        self.unsettled = None;
        if self.floor.is_none() {
            // After a handover: its first turn has ended; the user's messages count from here.
            self.floor = Some(end);
            self.handover = None;
        }
        if let Some(signal) = f.signal.as_ref().filter(|_| own || handover_turn) {
            self.accept_signal(signal, end, f.reminder_answer, f);
            return Step::Wait;
        }
        // An ended turn without WAITING starts the next wait afresh.
        self.waiting = None;
        let work = Self::work(f, &mcp);
        // The limits bound ordinary reminders nobody answered; while work runs the goal holds for
        // it instead (owner, 2026-12-09: goals paused while agents were still at work).
        if work.is_empty() {
            if self.nudges >= f.limit.max(1) {
                self.status = Status::Paused(Paused::Limit);
                return Step::Wait;
            }
            if self.total >= u16::from(f.limit.max(1)) * TOTAL_FACTOR {
                self.status = Status::Paused(Paused::Total);
                return Step::Wait;
            }
        }
        // The first message tells the session the goal: it goes at this turn end whatever runs in
        // the background (a turn's work, a task notification's turn, shells, agents, MCP tasks and
        // workflows). The gate below still holds it for a card, a draft or a turn on the screen.
        // A first reading of a long transcript is no work: it still holds.
        if self.first_due() {
            self.backoff = None;
            if f.scanning && f.work_hold.is_some() {
                self.hold = f.work_hold;
                return Step::Wait;
            }
            if let Some(hold) = f.hold {
                self.hold = Some(hold);
                return Step::Wait;
            }
            return Step::Send;
        }
        if !work.is_empty() {
            // Background work holds the reminder; after a while one nudge goes, and the next for
            // the same work after twice the wait (owner, 2026-12-03: pausing on long background
            // work defeated the purpose of a goal).
            if !self.background_wait(&work, &mcp, end, f, now) {
                self.hold = Some(if mcp.is_empty() { f.work_hold.unwrap_or(WAIT_BACKGROUND) } else { WAIT_MCP });
                return Step::Wait;
            }
        } else {
            self.backoff = None;
        }
        if let Some(hold) = f.hold {
            self.hold = Some(hold);
            return Step::Wait;
        }
        Step::Send
    }

    /// What background work holds the reminder: the goal's open tasks `mcp` and the facts.
    fn work<'a>(f: &Facts<'a>, mcp: &BTreeSet<(&'a str, u64)>) -> Work<'a> {
        Work {
            tasks: mcp.iter().copied().collect(),
            finished_jobs: f.finished_jobs,
            agents: f.agents,
            shells: f.background,
            process: f.work_hold.is_some(),
        }
    }

    /// The wait for `work` after the turn that ended at `end`: whether its nudge is due now (its
    /// words are then kept for the send). Never with nudges off (the setting at 0: owner,
    /// 2026-12-03), when the goal holds silently while the work runs. The first reading of a
    /// long transcript alone uses up no wait (review F34).
    fn background_wait(
        &mut self,
        work: &Work<'_>,
        mcp: &BTreeSet<(&str, u64)>,
        end: u64,
        f: &Facts<'_>,
        now: Instant,
    ) -> bool {
        if mcp.is_empty() && work.finished_jobs.is_empty() && f.scanning && !f.background && !f.agents {
            return false;
        }
        let mut backoff = Backoff::at(self.backoff.take(), work, end, now, f.wall);
        let due = f.wait_minutes != 0 && backoff.due(now);
        backoff.holding = !due;
        if due {
            self.background_due = Some(work.text(backoff.minutes(now)));
        }
        self.backoff = Some(backoff);
        due
    }

    /// The transcript was rewritten (a new generation): every offset kept is meaningless. The goal
    /// counts from `end` as if resumed there, and the last reminder is treated as gone, so it is
    /// sent again rather than waited for or read.
    fn rewritten(&mut self, generation: u64, end: u64) {
        self.generation = Some(generation);
        self.floor = Some(end);
        self.handover = None;
        self.heard = None;
        self.blocked_end = None;
        self.sent = None;
        self.reply = None;
        self.lost = None;
        self.unsettled = None;
        self.mcp_from = self.mcp_from.min(end);
        // MCP tasks are known by their start's offset, which belonged to the old reading.
        self.backoff = None;
        if let Status::Waiting(_) = self.status {
            // Anything recorded from here on wakes it.
            self.status = Status::Waiting(end.saturating_sub(1));
        }
    }

    fn accept_signal(&mut self, signal: &Signal, end: u64, reminder_answer: bool, f: &Facts<'_>) {
        // A status ends the wait for background work, what comes next decides afresh; but a
        // WAITING answer while the work runs carries its back-off on.
        if !matches!(signal, Signal::Waiting(_)) {
            self.backoff = None;
        }
        self.status = match signal {
            Signal::Met => Status::Met,
            Signal::Blocked(why) => {
                // Only a message entered after this turn answers it.
                self.heard = self.heard.max(Some(end));
                self.blocked_end = Some(end);
                Status::Paused(Paused::Blocked(why.clone()))
            }
            Signal::Waiting(reason) => {
                let previous = self.waiting.take();
                // An ordinary reminder answered WAITING leaves the streak alone; background nudges
                // and timed checks never counted in it.
                if self.sent.take().is_some() && reminder_answer && self.check_prompt.is_none() {
                    self.nudges = self.nudges.saturating_sub(1);
                }
                // The reminder has its answer. Only records after it can wake this wait.
                self.floor = Some(end.saturating_add(1).max(self.floor.unwrap_or(0)));
                if f.wake.max(f.user_prompt).is_some_and(|at| at > end) {
                    Status::Active
                } else {
                    // Waiting is no stall, however many timed checks it takes: they go on by their
                    // back-off (at most two hours apart) until something wakes the goal. Through
                    // 0.1.20 the goal paused after six.
                    self.waiting = Some(Waiting::new(reason, f.wall, f.signal_time, previous));
                    Status::Waiting(end)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const T: &str = "bbbbbbbb-0000-4000-8000-000000000002";

    fn facts<'a>() -> Facts<'a> {
        Facts { session: Some(S), loaded: true, limit: 5, settled: true, wait_minutes: 30, ..Facts::default() }
    }

    #[test]
    fn review_only_the_literal_protocol_in_plain_prose_is_a_status() {
        for line in [
            "*GOAL STATUS: MET",
            "GOAL STATUS: MET___!",
            "GOAL STATUS: WAITING -",
            "GOAL STATUS: WAITING",
            "<!-- example\nGOAL STATUS: MET",
            "- sample:\n  GOAL STATUS: MET",
            "```\n    ```\nGOAL STATUS: MET",
            " \tGOAL STATUS: BLOCKED - example",
        ] {
            assert_eq!(signal(line), None, "{line:?}");
        }
    }

    #[test]
    fn review_only_the_background_nudge_goes_into_open_work_and_resume_does_not_skip_its_wait() {
        for shell in [true, false] {
            let now = Instant::now();
            let (mut g, mut f) = (goal(), facts());
            f.ended = Some(150);
            f.background = shell;
            if !shell {
                f.mcp = &[("fixture", 120)];
            }
            g.step(&f, now);
            assert!(!g.background_due() && !g.jobs_exempt());
            assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
            assert!(g.active() && g.background_due() && g.jobs_exempt());
            let text = g.prepare_reminder(30, f.wall, |_| String::new());
            assert!(is_nudge(&text) && g.matches_reminder(&text) && !is_nudge_for(&text, &g.text), "{text}");
            g.resume(200, Some(0));
            assert!(!g.background_due());
            assert_ne!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send, "Resume starts the wait again");
        }
    }

    /// A goal set where the transcript ends at 100, as one whose first message has gone (the
    /// session knows it): what holds its reminders is what holds every reminder after the first.
    fn goal() -> Goal {
        let mut goal = fresh();
        goal.told = true;
        goal
    }

    /// A goal just set: its first message is still due.
    fn fresh() -> Goal {
        Goal::new("Make the tile cache tests pass", S, 100, 100).unwrap()
    }

    #[test]
    fn the_first_message_goes_at_the_first_turn_end_whatever_runs_in_the_background_and_only_once() {
        let now = Instant::now();
        // Set while a turn runs that started a shell, an agent and an MCP task.
        let (mut g, mut f) = (fresh(), facts());
        assert!(g.first_due());
        f.background = true;
        f.agents = true;
        f.mcp = &[("job", 120)];
        f.work_hold = Some("a background shell runs");
        assert_eq!(g.step(&f, now), Step::Wait, "not while the turn runs");
        // The turn ends: the first message goes, but never past the gate.
        f.ended = Some(150);
        f.hold = Some("waiting for your answer");
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some("waiting for your answer"));
        f.hold = None;
        assert_eq!(g.step(&f, now), Step::Send);
        g.sent(151, 0);
        assert!(!g.first_due(), "sent once");
        f.nudge_prompt = Some(151);
        f.ended = None;
        assert_eq!(g.step(&f, now), Step::Wait);
        // Its turn ends: the next reminder waits for the background work, then nudges about it.
        f.ended = Some(300);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some("waiting for background tasks to report"));
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
        assert!(g.background_due() && !g.first_due());
        // Resume does not make it a first message again.
        g.resume(400, None);
        f.ended = Some(500);
        f.nudge_prompt = None;
        assert_ne!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
        // The window's first reading of a long transcript is no work, and it still holds.
        let (mut g, mut f) = (fresh(), facts());
        f.ended = Some(150);
        f.work_hold = Some("reading the transcript");
        f.scanning = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some("reading the transcript"));
    }

    #[test]
    fn who_has_been_told_a_restored_goal_an_edit_and_a_handover() {
        // Read back after a restart: the session heard it before.
        let mut restored = Goal::restored("Ship it", S).unwrap();
        restored.resume(10, None);
        assert!(!restored.first_due());
        // An edit keeps what the goal before it had.
        let mut old = fresh();
        assert!(Goal::new("Ship it", S, 120, 100).unwrap().replacing(&old).first_due());
        old.sent(130, 0);
        assert!(!Goal::new("Ship it", S, 140, 100).unwrap().replacing(&old).first_due());
        // A handover that named it told the new session; one that did not leaves it due.
        let section = handover_section("Make the tile cache tests pass");
        let named = Handover::new(&section, "the handover".into());
        assert!(!fresh().carried(T, Some(&named)).unwrap().first_due());
        assert!(fresh().carried(T, None).unwrap().first_due());
        // A paused or met goal has nothing due.
        let mut paused = fresh();
        paused.pause();
        assert!(!paused.first_due());
    }

    /// A turn ends at `end`, the gate is free: the reminder goes and is recorded at `end + 1`.
    fn round(goal: &mut Goal, f: &mut Facts<'_>, end: u64, now: Instant) -> Step {
        f.ended = Some(end);
        let step = goal.step(f, now);
        if step == Step::Send {
            goal.sent(end + 1, 0);
            f.nudge_prompt = Some(end + 1);
            f.ended = None;
        }
        step
    }

    #[test]
    fn the_goal_is_one_clean_line_and_the_reminder_names_it_and_the_status_line() {
        assert_eq!(clean("  Ship\n the\tfix \u{7} now  ").as_deref(), Some("Ship the fix now"));
        assert_eq!(clean(" \n\t "), None);
        assert_eq!(clean(&"word ".repeat(200)).unwrap().chars().count(), MAX_CHARS - 1, "cut, without the space");
        let text = nudge("Ship the fix");
        assert_eq!(
            text,
            "Continue toward the goal: Ship the fix. When the goal is met, you are blocked or need me, or you are \
             only waiting for background work or someone else, end this reply, and only this reply, with exactly \
             one status line, alone and as the very last line: GOAL STATUS: MET, or GOAL STATUS: BLOCKED - <why>, \
             or GOAL STATUS: WAITING - <what for>. Without that line, or with anything after it, Claude Switch \
             reminds you again. Do not write the line in any other reply."
        );
        assert!(!text.contains('\n') && text.is_ascii());
        assert!(nudge("Is it done?").starts_with("Continue toward the goal: Is it done? When"));
        assert!(is_nudge(&text) && is_nudge_for(&text, "Ship the fix") && !is_nudge_for(&text, "Ship"));
        assert!(is_nudge_for(&text.replace(" When", "\n  When"), " Ship the fix "), "spacing aside");
        assert!(!is_nudge("Continue toward the goal: mine, typed by hand"));
        assert!(!is_nudge("Please continue."));
        // The wording of 0.1.9 to 0.3.1 and the notice that the goal is over.
        assert!(is_nudge(&format!("{NUDGE_HEAD}Old goal. {EARLIER_TAIL}")));
        assert!(text.contains("only this reply"));
        assert!(!is_nudge(&with_over_notice("hello")) && signal(OVER_NOTICE).is_none());
        assert!(!OVER_NOTICE.contains('\n'));
        // Reminders in the wordings before the status line are still Switch's own.
        assert!(is_nudge(&format!("{NUDGE_HEAD}Old goal. {LEGACY_TAIL}")));
        assert!(is_nudge(&format!("{NUDGE_HEAD}Old goal. {LEGACY_TAIL} {LEGACY_WAITING}")));
        // The reminder quoted back says nothing: its last line is not a status line.
        assert_eq!(signal(&text), None);
    }

    #[test]
    fn a_status_line_counts_only_as_the_very_last_line_of_the_answer() {
        let blocked = |why: &str| Some(Signal::Blocked(why.into()));
        for text in [
            "GOAL STATUS: MET",
            "All 41 tests pass.\n\nGOAL STATUS: MET",
            "GOAL STATUS: MET   ",
            "Done.\n\nGOAL STATUS: MET\n\n\n",
            // A fence closes on its own line; a blank line ends a quotation.
            "```\n```text\ncode\n```\n\nGOAL STATUS: MET",
            "```rust\nfn f() {}\n```\nGOAL STATUS: MET",
            "> I was told to end with the status.\n\nGOAL STATUS: MET",
            // A change of mind: the last line is the answer.
            "GOAL STATUS: BLOCKED - no key\n\nFound it in the vault.\n\nGOAL STATUS: MET",
            // Restatements, recaps and checklists before it are never read.
            "When it is met I write GOAL STATUS: MET, else GOAL STATUS: BLOCKED.\n\n- [ ] docs\n\nGOAL STATUS: MET",
        ] {
            assert_eq!(signal(text), Some(Signal::Met), "{text:?}");
        }
        for (text, why) in [
            ("GOAL STATUS: BLOCKED - need the password.", "need the password"),
            ("GOAL STATUS: BLOCKED - which design?", "which design?"),
            ("GOAL STATUS: MET\n\nGOAL STATUS: BLOCKED - flaky test", "flaky test"),
        ] {
            assert_eq!(signal(text), blocked(why), "{text:?}");
        }
        let long = format!("GOAL STATUS: BLOCKED - {}", "x".repeat(400));
        let Some(Signal::Blocked(why)) = signal(&long) else { panic!("blocked") };
        assert_eq!(why.chars().count(), REASON_CHARS + 1, "cut, with an ellipsis");
        for text in [
            "GOAL STATUS: WAITING - CI run 4812",
            "GOAL STATUS: BLOCKED - no key\n\nGOAL STATUS: WAITING - fetching it",
        ] {
            assert_eq!(signal(text), Some(Signal::Waiting(text.rsplit_once(" - ").unwrap().1.into())), "{text:?}");
        }
    }

    #[test]
    fn anything_but_an_exact_status_line_last_says_nothing() {
        for text in [
            "",
            "All done.",
            // Something after MET, a question, a negation, another value.
            "GOAL STATUS: MET — Not yet",
            "GOAL STATUS: MET - all 41 tests pass",
            "GOAL STATUS: MET when the tests pass",
            "GOAL STATUS: MET?",
            "GOAL STATUS: MET (almost)",
            "GOAL STATUS: NOT MET",
            "GOAL STATUS: not met yet",
            "GOAL STATUS: METRICS",
            "GOAL STATUS: DONE",
            "GOAL STATUS:",
            "GOAL STATUSES: MET",
            "GOALSTATUS: MET",
            "GOAL STATUS MET",
            // BLOCKED needs a reason after a separator; WAITING a separator before one.
            "GOAL STATUS: BLOCKED",
            "GOAL STATUS: BLOCKED.",
            "GOAL STATUS: BLOCKED —",
            "GOAL STATUS: BLOCKED?",
            "GOAL STATUS: BLOCKED need the password",
            "GOAL STATUS: WAITING for CI",
            "GOAL STATUS: WAITING?",
            // Not the line alone: a word, list marker, heading, emoji, checklist or table first.
            "Last time I wrote: GOAL STATUS: MET",
            "Not GOAL STATUS: MET",
            "I will end with GOAL STATUS: MET once the tests pass.",
            "- GOAL STATUS: MET",
            "1. GOAL STATUS: MET",
            "- [x] GOAL STATUS: MET",
            "## GOAL STATUS: MET",
            "✅ GOAL STATUS: MET",
            "| GOAL STATUS: MET |",
            "\"GOAL STATUS: MET\"",
            // A code block or a quotation.
            "> GOAL STATUS: MET",
            "    GOAL STATUS: MET",
            "\tGOAL STATUS: MET",
            "```\nGOAL STATUS: MET\n```",
            "```\nGOAL STATUS: MET",
            "~~~text\nGOAL STATUS: BLOCKED - no key\n~~~",
            "GOAL STATUS: MET\n\n```\ncargo test\n```",
            // A line of the block that begins like a fence does not close it.
            "```\n```text\nGOAL STATUS: MET",
            "~~~~\n~~~\nGOAL STATUS: MET",
            // A text line right after a quotation continues it (lazy continuation).
            "> Last time I said:\nGOAL STATUS: MET",
            "> one\n> two\nGOAL STATUS: BLOCKED - quoted",
            // The status line followed by anything.
            "GOAL STATUS: MET\nOne more thing: the docs are not updated.",
            "GOAL STATUS: MET\n\nLet me know if you want more.",
            "GOAL STATUS: BLOCKED - no key\n\nWhich vault should I use?",
            "GOAL STATUS: WAITING - CI\n> quoted",
            // The phrases of earlier versions mean nothing now.
            "GOAL MET",
            "**GOAL MET**",
            "✅ GOAL MET",
            "GOAL BLOCKED: the API key is missing.",
            "GOAL WAITING — once the build finishes I'll verify",
            // Restatements, lists, tables and descriptions of the protocol.
            "GOAL STATUS: MET / GOAL STATUS: BLOCKED / GOAL STATUS: WAITING",
            "**GOAL STATUS: MET**, **GOAL STATUS: BLOCKED** or **GOAL STATUS: WAITING** as needed",
            "GOAL STATUS: MET (when all tests pass), else GOAL STATUS: BLOCKED",
            "1. **GOAL STATUS: MET**\n   when everything passes\n2. **GOAL STATUS: BLOCKED**\n   if I need you\n3. \
             **GOAL STATUS: WAITING**\n   while background work runs",
            "- **GOAL STATUS: MET** — when the tests pass\n- **GOAL STATUS: BLOCKED** — if I need you",
            "| Status | Use |\n|---|---|\n| GOAL STATUS: MET | done |",
            "GOAL STATUS: MET means done",
            "`GOAL STATUS: MET` would end the reminders",
            "GOAL STATUS: BLOCKED should be used when something is missing",
            "GOAL STATUS: MET is not reached yet: two tests fail.",
        ] {
            assert_eq!(signal(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_goal_set_at_an_idle_prompt_reminds_at_once_and_then_after_each_of_its_own_turns() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(g.step(&f, now), Step::Wait, "a turn is running");
        assert_eq!(round(&mut g, &mut f, 90, now), Step::Send, "the turn that ran when it was set has ended");
        assert_eq!((g.nudges, g.label(5).as_str()), (1, "Goal · 1 of 5"));
        // The old end is not the reminder's turn: nothing until that turn is on record and over.
        f.ended = Some(90);
        f.nudge_prompt = None;
        assert_eq!(g.step(&f, now), Step::Wait, "the reminder is not recorded yet");
        f.nudge_prompt = Some(95);
        assert_eq!(g.step(&f, now), Step::Wait, "an end before the reminder is the old turn's");
        f.ended = None;
        assert_eq!(g.step(&f, now), Step::Wait, "its turn runs");
        assert_eq!(round(&mut g, &mut f, 200, now), Step::Send);
        assert_eq!(g.nudges, 2);
    }

    #[test]
    fn a_new_chat_with_nothing_in_it_gets_the_reminder_as_its_first_message() {
        let now = Instant::now();
        let mut g = Goal::new("Port the parser", S, 0, 0).unwrap();
        let mut f = facts();
        f.empty = true;
        assert_eq!(g.step(&f, now), Step::Send);
        // After a handover the new session's own first message is still on its way.
        let mut carried = goal().carried(T, None).unwrap();
        f.session = Some(T);
        f.idle = true;
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!(carried.hold, Some("waiting for the handover's first message"));
        f.empty = false;
        f.handover_started = true;
        assert_eq!(carried.step(&f, now + RECORD_WAIT / 2), Step::Changed);
        assert_eq!(carried.hold, Some(WAIT_RECORD));
        // Its turn never ends on record: the goal goes on with its reminder rather than pausing.
        assert_eq!(carried.step(&f, now + RECORD_WAIT * 3), Step::Send);
        assert_eq!(carried.status, Status::Active);
    }

    #[test]
    fn it_stops_by_itself_on_met_on_blocked_and_at_the_limit() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.label(5).as_str()), (Status::Met, "Goal met"));
        assert_eq!(g.step(&f, now), Step::Wait, "nothing more");

        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("no key".into()));
        f.reminder_answer = true;
        f.limit = 50;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Blocked("no key".into())));
        assert_eq!(g.state_note().as_deref(), Some("Claude: no key"));
        f.signal = None;
        f.ended = Some(400);
        assert_eq!(g.step(&f, now), Step::Wait, "nothing overrules BLOCKED but the user's Resume");

        let (mut g, mut f) = (goal(), facts());
        f.limit = 3;
        for turn in 1..=3 {
            assert_eq!(round(&mut g, &mut f, turn * 100 + 50, now), Step::Send, "reminder {turn}");
        }
        f.ended = Some(900);
        assert_eq!(g.step(&f, now), Step::Changed, "the third reminder's turn ended: no fourth");
        assert_eq!((g.status.clone(), g.label(3).as_str()), (Status::Paused(Paused::Limit), "Goal paused · 3 of 3"));
        g.resume(901, None);
        assert_eq!((g.nudges, g.step(&f, now)), (0, Step::Send), "Resume starts the count again");
    }

    #[test]
    fn a_status_counts_only_from_the_goals_own_reminders_turn_or_a_handovers_first() {
        let now = Instant::now();
        // Before the first reminder (a turn the user or a notification started), and after it
        // from a turn the reminder did not start: never a status, the next reminder goes.
        for status in [Signal::Met, Signal::Blocked("x".into()), Signal::Waiting("the worker".into())] {
            let (mut g, mut f) = (goal(), facts());
            f.ended = Some(150);
            f.signal = Some(status.clone());
            assert_eq!(g.step(&f, now), Step::Send, "{status:?} before the first reminder");
            g.sent(151, 0);
            f.nudge_prompt = Some(151);
            f.ended = Some(300);
            assert_eq!(g.step(&f, now), Step::Send, "{status:?} from another turn");
            assert!(g.active());
        }
        // The handover's first turn knows the status line; the turn after it does not count
        // unless the reminder started it.
        let told = Handover::new(&handover_section(&goal().text), "the handover".into());
        let mut carried = goal().carried(T, Some(&told)).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(40);
        f.handover_turn = true;
        assert_eq!(carried.step(&f, now), Step::Send);
        f.handover_turn = false;
        carried.sent(41, 0);
        f.nudge_prompt = Some(41);
        f.ended = Some(90);
        f.signal = Some(Signal::Met);
        assert_eq!(carried.step(&f, now), Step::Send, "not the reminder's turn");
        f.reminder_answer = true;
        carried.sent(91, 0);
        f.nudge_prompt = Some(91);
        f.ended = Some(140);
        carried.step(&f, now);
        assert_eq!(carried.status, Status::Met);
    }

    #[test]
    fn met_or_blocked_is_read_before_the_limit_and_even_before_the_first_reminder() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 1;
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Met, "not 'paused at the limit'");
        // A handover told the new chat the status line: its first turn may already use it.
        let told = Handover::new(&handover_section(&goal().text), "the handover".into());
        let mut carried = goal().carried(T, Some(&told)).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(40);
        f.handover_turn = true;
        f.signal = Some(Signal::Blocked(String::new()));
        carried.step(&f, now);
        assert_eq!(carried.status, Status::Paused(Paused::Blocked(String::new())));
    }

    #[test]
    fn only_the_handovers_own_first_turn_for_the_goal_it_names_gives_a_status_before_a_reminder() {
        let now = Instant::now();
        let section = handover_section(&goal().text);
        assert_eq!(
            handover_goal(&format!("## Goal\n\n> x\n\n{section}\n## Files\n")).as_deref(),
            Some(goal().text.as_str())
        );
        assert_eq!(handover_goal("## Goal\n\n> Port the parser\n"), None, "the summary's own goal is not it");
        let first_turn = |goal: Goal, handover_turn: bool| {
            let mut f = facts();
            f.session = Some(T);
            f.ended = Some(40);
            f.handover_turn = handover_turn;
            f.signal = Some(Signal::Met);
            let mut goal = goal;
            let step = goal.step(&f, now);
            (step, goal.status)
        };
        let told = Handover::new(&section, "the handover".into());
        // Edited while the handover was waiting: the document names the old wording.
        let mut edited = goal();
        edited.text = "Make the tile cache tests pass, then the docs".into();
        assert_eq!(first_turn(edited.carried(T, Some(&told)).unwrap(), true), (Step::Send, Status::Active));
        // A handover without a goal section (the goal was set after it was written).
        let untold = Handover::new("## Goal\n\n> something\n", "the handover".into());
        assert_eq!(first_turn(goal().carried(T, Some(&untold)).unwrap(), true), (Step::Send, Status::Active));
        assert_eq!(first_turn(goal().carried(T, None).unwrap(), true), (Step::Send, Status::Active));
        // The first turn the goal sees is not the handover's (a notification's, the user's).
        assert_eq!(first_turn(goal().carried(T, Some(&told)).unwrap(), false), (Step::Send, Status::Active));
        // The handover's own turn, for the goal it names.
        assert_eq!(first_turn(goal().carried(T, Some(&told)).unwrap(), true), (Step::Changed, Status::Met));
        // The exception ends with that turn.
        let mut carried = goal().carried(T, Some(&told)).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(40);
        assert_eq!(carried.step(&f, now), Step::Send);
        assert_eq!(carried.handover_prompt(), None);
    }

    #[test]
    fn the_users_own_copy_of_the_reminder_never_gives_a_status() {
        let now = Instant::now();
        // Before Switch sent any reminder, a turn started by the same words the user typed.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.nudge_prompt = Some(120);
        f.reminder_answer = true;
        f.signal = Some(Signal::Met);
        assert_eq!(g.step(&f, now), Step::Send);
        assert!(g.active());
    }

    #[test]
    fn the_users_own_message_never_pauses_it_and_starts_the_count_in_a_row_again() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        assert_eq!(round(&mut g, &mut f, 160, now), Step::Send);
        assert_eq!(g.nudges, 2);
        // Recorded before the goal was set: not judged.
        f.user_prompt = Some(99);
        assert_eq!(g.step(&f, now), Step::Wait);
        assert_eq!(g.nudges, 2);
        // A message of the user's (typed while the reminder's turn ran, or at rest): the goal
        // goes on, and the reminders in a row count again from nought.
        f.user_prompt = Some(180);
        f.ended = None;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Active, 0, 2));
        assert_eq!(g.judged_from(), Some(161), "the last reminder is still looked for");
        // Its turn ends: the next reminder goes, once.
        f.ended = Some(400);
        assert_eq!(g.step(&f, now), Step::Send);
        g.sent(401, 0);
        f.nudge_prompt = Some(401);
        f.ended = None;
        assert_eq!(g.step(&f, now), Step::Wait, "the same message is heard once");
        assert_eq!(g.nudges, 1);
        // Stop or Pause still pauses; it does nothing to a goal that is not running, and a
        // message does not take a paused goal up again.
        assert!(g.pause() && !g.pause());
        assert_eq!(g.state_note().as_deref(), Some("you paused it or stopped a turn"));
        f.user_prompt = Some(500);
        f.ended = Some(600);
        assert_eq!(g.step(&f, now), Step::Wait);
        assert_eq!(g.status, Status::Paused(Paused::User));
        // Resume is one call.
        g.resume(601, None);
        assert_eq!(g.judged_from(), Some(601));
        f.user_prompt = None;
        assert_eq!((g.nudges, g.step(&f, now)), (0, Step::Send));
    }

    #[test]
    fn a_message_queued_into_the_blocked_turn_is_not_its_answer() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("which database?".into()));
        f.reminder_answer = true;
        g.step(&f, now);
        assert!(g.answerable());
        f.signal = None;
        f.reminder_answer = false;
        // Entered at 200, while the BLOCKED turn ran; Claude Code released it after that turn.
        f.user_prompt = Some(320);
        f.user_entered = Some(200);
        f.ended = Some(400);
        f.transcript_end = 400;
        g.step(&f, now);
        assert!(g.answerable(), "written before BLOCKED was read: no answer");
        assert_eq!(g.step(&f, now), Step::Wait, "and heard once");
        // A message entered after the BLOCKED turn ended is the answer.
        f.user_prompt = Some(420);
        f.user_entered = None;
        f.ended = None;
        f.transcript_end = 430;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Active);
        // So is one Chat queued after that end (into the next turn).
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("x".into()));
        f.reminder_answer = true;
        g.step(&f, now);
        f.signal = None;
        f.reminder_answer = false;
        f.user_prompt = Some(500);
        f.user_entered = Some(310);
        f.ended = None;
        g.step(&f, now);
        assert_eq!(g.status, Status::Active);
    }

    #[test]
    fn a_message_after_the_reminders_turn_ended_leaves_its_status_and_a_new_reading_forgets_what_was_heard() {
        let now = Instant::now();
        // The reminder at 151, its turn ended MET at 300; a message at 350 came after that end.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.user_prompt = Some(350);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Met);
        // A reminder entered in a rewritten transcript: what was heard in the old one is
        // forgotten, so a message there counts.
        let (mut g, mut f) = (goal(), facts());
        g.measured_in(0);
        f.user_prompt = Some(500);
        g.step(&f, now);
        assert_eq!(g.judged_from(), Some(501), "heard: not looked for again");
        g.sent(40, 3);
        g.nudges = 3;
        f.generation = 3;
        f.user_prompt = Some(60);
        f.nudge_prompt = Some(41);
        g.step(&f, now);
        assert_eq!(g.nudges, 0, "the message at 60 of the new reading is heard");
    }

    #[test]
    fn a_message_typed_into_the_reminders_turn_takes_its_status_away_but_not_the_goal() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        // The reminder at 151; the user wrote into its turn at 170; the turn ends MET.
        f.user_prompt = Some(170);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        assert_eq!(g.step(&f, now), Step::Send, "no status: one more reminder instead");
        assert_eq!((g.status.clone(), g.nudges), (Status::Active, 0));
        // A message before the reminder takes nothing away.
        let (mut g, mut f) = (goal(), facts());
        f.user_prompt = Some(120);
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Met);
    }

    #[test]
    fn a_message_to_a_blocked_goal_is_the_answer_and_takes_the_reminders_up_again() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        // A message heard before the reminder's turn ended BLOCKED is no answer.
        f.user_prompt = Some(120);
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("which database?".into()));
        f.reminder_answer = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Blocked("which database?".into())));
        f.signal = None;
        f.reminder_answer = false;
        assert_eq!(g.step(&f, now), Step::Wait);
        assert!(!g.active(), "blocked until the user answers");
        // The answer, recorded after the BLOCKED turn: running again, counted from nought, and
        // nothing goes while its turn runs.
        f.user_prompt = Some(320);
        f.ended = None;
        f.transcript_end = 330;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Active, 0, 0));
        assert_eq!(g.step(&f, now), Step::Wait);
        // Its turn ends: the first reminder goes; what that turn says is not the goal's status.
        f.ended = Some(500);
        f.signal = Some(Signal::Met);
        assert_eq!(g.step(&f, now), Step::Send);
        assert_eq!(g.status, Status::Active);
        // The answer's turn already over when it is first seen: the look that takes the goal up
        // again sends nothing (its facts were gathered for a goal that sends nothing); the next
        // one does.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("which database?".into()));
        f.reminder_answer = true;
        g.step(&f, now);
        assert!(!g.active());
        f.signal = None;
        f.reminder_answer = false;
        f.user_prompt = Some(320);
        f.ended = Some(400);
        f.transcript_end = 400;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Active);
        assert_eq!(g.step(&f, now), Step::Send);
        // Other pauses are not answered by a message: Pause, the limit, a reminder that failed.
        for paused in [Paused::User, Paused::Limit, Paused::Failed] {
            let (mut g, mut f) = (goal(), facts());
            g.status = Status::Paused(paused.clone());
            f.user_prompt = Some(320);
            f.ended = Some(500);
            assert_eq!(g.step(&f, now), Step::Wait);
            assert_eq!(g.status, Status::Paused(paused));
        }
    }

    #[test]
    fn nothing_is_sent_while_the_gate_holds_and_background_work_holds_until_its_nudge() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.hold = Some("waiting for your answer to Claude's question");
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.state_note().as_deref(), Some("waiting for your answer to Claude's question"));
        assert_eq!(g.step(&f, now), Step::Wait, "still held, nothing new to draw");
        f.hold = None;
        f.background = true;
        f.wall = 1_000_000;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_BACKGROUND));
        assert_eq!(g.state_note().as_deref(), Some(WAIT_BACKGROUND), "nothing says paused or resume");
        assert_eq!(g.background_deadline(30), Some(1_000_000 + 20 * 60));
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST - Duration::from_secs(1)), Step::Wait);
        // Due: never over a card, a turn or a draft; it waits for the gate and keeps its words.
        for hold in ["waiting for your answer to Claude's question", "a turn is running", "a draft is in the box"] {
            f.hold = Some(hold);
            assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST + Duration::from_secs(60)), Step::Changed);
            assert_eq!(g.hold, Some(hold));
            assert!(g.active() && g.background_deadline(30).is_none());
        }
        f.hold = None;
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST + Duration::from_secs(60)), Step::Send);
        let text = g.prepare_reminder(30, f.wall, |_| String::new());
        assert_eq!(
            text,
            "[Claude Switch: the goal has waited 21 minutes for background work: a background shell is still running. Check on it, go on with other work toward the goal, or end with GOAL STATUS: WAITING - <what for> if you can only wait.]"
        );
        assert_eq!(g.nudges, 0, "only `sent` counts");
        // The work reports before the nudge went: an ordinary reminder goes, never paused.
        f.background = false;
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST * 2), Step::Send);
        assert!(!g.background_due());
        assert!(is_nudge_for(&g.prepare_reminder(30, f.wall, |_| String::new()), &g.text));
    }

    /// One background nudge sent and its turn over, ending at `end`.
    fn nudge_round(g: &mut Goal, f: &mut Facts<'_>, end: u64, now: Instant) {
        assert_eq!(g.step(f, now), Step::Send, "due at {end}");
        let text = g.prepare_reminder(30, f.wall, |_| String::new());
        assert!(g.background_due() && g.matches_reminder(&text));
        g.sent(end - 9, 0);
        f.nudge_prompt = Some(end - 9);
        f.reminder_answer = true;
        f.ended = None;
        assert_eq!(g.step(f, now), Step::Wait, "never into its own turn");
        f.ended = Some(end);
    }

    #[test]
    fn long_background_work_nudges_at_20_40_80_120_120_minutes_and_starts_over_when_it_changes() {
        let start = Instant::now();
        let minute = Duration::from_secs(60);
        let (mut g, mut f) = (goal(), facts());
        f.limit = 50;
        f.ended = Some(150);
        f.mcp = &[("job-7f3a", 120)];
        assert_eq!(g.step(&f, start), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
        let mut now = start;
        let mut end = 200;
        for (i, gap) in [20, 40, 80, 120, 120].into_iter().enumerate() {
            assert_eq!(
                g.step(&f, now + minute * gap - Duration::from_secs(1)),
                Step::Wait,
                "nudge {i}: not before {gap}"
            );
            assert_eq!(g.status, Status::Active, "never paused");
            now += minute * gap;
            nudge_round(&mut g, &mut f, end, now);
            assert_eq!((g.nudges, g.total), (0, 0), "nudge {i}: in neither limit");
            // Its turn took a minute; the next gap counts from its end.
            now += minute;
            assert_eq!(g.step(&f, now), Step::Changed);
            assert_eq!(g.hold, Some(WAIT_MCP));
            end += 100;
        }
        // The text names the task and the whole wait.
        assert_eq!(g.step(&f, now + minute * 120), Step::Send);
        assert!(g.prepare_reminder(30, f.wall, |_| String::new()).starts_with(
            "[Claude Switch: the goal has waited 505 minutes for background work: background task job-7f3a has not reported."
        ));
        // Another task starts: the back-off starts over, 20 minutes from the change.
        f.mcp = &[("job-7f3a", 120), ("job-2", 640)];
        assert_eq!(g.step(&f, now + minute * 121), Step::Changed);
        assert_eq!(g.step(&f, now + minute * 140), Step::Wait);
        assert_eq!(g.step(&f, now + minute * 141), Step::Send);
        // A task reports: the same.
        f.mcp = &[("job-2", 640)];
        assert_eq!(g.step(&f, now + minute * 142), Step::Changed);
        assert_eq!(g.step(&f, now + minute * 161), Step::Wait);
        assert_eq!(g.step(&f, now + minute * 162), Step::Send);
        nudge_round(&mut g, &mut f, end, now + minute * 162);
        // A turn other than the nudge's own runs in between (a delivery, a message): the same.
        assert_eq!(g.step(&f, now + minute * 163), Step::Changed);
        assert_eq!(g.step(&f, now + minute * 202), Step::Wait, "40 after the nudge's own turn");
        f.ended = Some(end + 50);
        f.reminder_answer = false;
        assert_eq!(g.step(&f, now + minute * 202), Step::Wait);
        assert_eq!(g.step(&f, now + minute * 221), Step::Wait);
        assert_eq!(g.step(&f, now + minute * 222), Step::Send, "20 after the other turn");
    }

    #[test]
    fn background_nudges_cover_agents_shells_and_the_process_check_and_never_pause() {
        let now = Instant::now();
        for (agents, shells, process, what) in [
            (true, false, false, "a subagent is still running"),
            (false, true, false, "a background shell is still running"),
            (true, true, false, "a subagent is still running, a background shell is still running"),
            (false, false, true, "background work is still running"),
        ] {
            let (mut g, mut f) = (goal(), facts());
            f.ended = Some(150);
            f.agents = agents;
            f.background = shells;
            f.work_hold = process.then_some("a background job of the process runs");
            assert_eq!(g.step(&f, now), Step::Changed);
            assert_eq!(g.hold, Some(f.work_hold.unwrap_or(WAIT_BACKGROUND)));
            assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send, "{what}");
            let text = g.prepare_reminder(30, f.wall, |_| String::new());
            assert!(text.contains(&format!("20 minutes for background work: {what}. Check on it")), "{text}");
        }
        // Unanswered nudges while an agent runs are in neither limit (owner, 2026-12-09: goals
        // paused while agents were still at work), and limits reached before do not stop them:
        // the goal holds for the work.
        let (mut g, mut f) = (goal(), facts());
        f.limit = 2;
        f.ended = Some(150);
        f.agents = true;
        g.nudges = 2;
        g.total = 15;
        g.step(&f, now);
        let mut at = now;
        for (round, end) in (200..1000).step_by(100).enumerate() {
            at += BACKGROUND_NUDGE_MAX;
            nudge_round(&mut g, &mut f, end, at);
            g.step(&f, at);
            assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Active, 2, 15), "round {round}");
        }
        // The work ends: the limit reached applies at the next turn end.
        f.agents = false;
        f.ended = Some(2000);
        g.step(&f, at);
        assert_eq!(g.status, Status::Paused(Paused::Limit));
    }

    #[test]
    fn a_background_nudge_answered_waiting_leaves_the_streak_alone_and_the_schedule_goes_on() {
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("job", 120)];
        g.step(&f, now);
        let t1 = now + BACKGROUND_NUDGE_FIRST;
        nudge_round(&mut g, &mut f, 200, t1);
        f.idle = true;
        assert_eq!(g.nudges, 0, "a background nudge is in neither limit");
        f.signal = Some(Signal::Waiting("the job".into()));
        assert_eq!(g.step(&f, t1 + minute), Step::Changed);
        assert_eq!((g.status.clone(), g.nudges), (Status::Waiting(200), 0));
        // The job runs on: the timed check waits for it, and the next nudge goes when the
        // schedule says, 40 minutes after that turn (the back-off goes on, not from 20 again).
        f.signal = None;
        assert_ne!(g.step(&f, t1 + minute * 2), Step::Send);
        assert_eq!(g.hold, Some(WAIT_BACKGROUND));
        assert!(g.background_holding() && g.background_deadline(30).is_none(), "wall clock unknown");
        assert_eq!(g.step(&f, t1 + minute * 41), Step::Wait);
        assert!(!g.background_due());
        // Never over the gate.
        f.hold = Some("a draft");
        assert_eq!(g.step(&f, t1 + minute * 42), Step::Changed);
        assert_eq!((g.status.clone(), g.hold), (Status::Waiting(200), Some("a draft")));
        f.hold = None;
        assert_eq!(g.step(&f, t1 + minute * 42), Step::Send);
        assert!(g.background_due() && g.jobs_exempt());
        let text = g.prepare_reminder(30, f.wall, |_| String::new());
        assert!(
            text.starts_with("[Claude Switch: the goal has waited 62 minutes for background work: background task job")
        );
        assert!(g.matches_reminder(&text));
        g.sent(290, 0);
        assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Active, 0, 0), "in neither limit");
        // Its turn ends WAITING again: the next gap is 80 minutes.
        f.nudge_prompt = Some(291);
        f.ended = Some(300);
        f.signal = Some(Signal::Waiting("the job".into()));
        let t2 = t1 + minute * 45;
        assert_eq!(g.step(&f, t2), Step::Changed);
        assert_eq!((g.status.clone(), g.nudges), (Status::Waiting(300), 0));
        f.signal = None;
        g.step(&f, t2);
        assert_ne!(g.step(&f, t2 + minute * 79), Step::Send);
        assert_eq!(g.step(&f, t2 + minute * 80), Step::Send);
        // The job reports first instead: the ordinary waiting rule applies, its check after the
        // setting's 30 minutes from the WAITING answer.
        f.mcp = &[];
        f.wall = 20 * 60;
        assert_ne!(g.step(&f, t2 + minute * 20), Step::Send);
        f.wall = 30 * 60;
        assert_eq!(g.step(&f, t2 + minute * 30), Step::Send);
        assert!(!g.background_due());
        assert!(g.prepare_reminder(30, f.wall, |_| "04:00".into()).starts_with("[Claude Switch: at 04:00 you said"));
    }

    #[test]
    fn with_nudges_off_the_goal_holds_silently_for_background_work_and_never_pauses() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.wait_minutes = 0;
        f.wall = 1_000_000;
        f.ended = Some(150);
        f.idle = true;
        f.mcp = &[("job", 120)];
        assert_eq!(g.step(&f, now), Step::Changed);
        for later in [BACKGROUND_NUDGE_FIRST, BACKGROUND_NUDGE_MAX, BACKGROUND_NUDGE_MAX * 10] {
            assert_eq!(g.step(&f, now + later), Step::Wait);
            assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(WAIT_MCP)));
            assert!(!g.background_due() && g.background_holding());
            assert_eq!(g.background_deadline(0), None);
        }
        // Turned on again: the wait already run counts.
        f.wait_minutes = 30;
        assert_eq!(g.background_deadline(30), Some(1_000_000 + 20 * 60));
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_MAX * 10), Step::Send);
        // Off after a WAITING answer while the work runs: nothing either.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("job", 120)];
        g.step(&f, now);
        nudge_round(&mut g, &mut f, 200, now + BACKGROUND_NUDGE_FIRST);
        f.idle = true;
        f.signal = Some(Signal::Waiting("the job".into()));
        g.step(&f, now + BACKGROUND_NUDGE_FIRST);
        assert_eq!(g.status, Status::Waiting(200));
        f.signal = None;
        f.wait_minutes = 0;
        assert_ne!(g.step(&f, now + BACKGROUND_NUDGE_MAX * 10), Step::Send);
        assert_eq!((g.status.clone(), g.hold), (Status::Waiting(200), Some(WAIT_BACKGROUND)));
    }

    #[test]
    fn a_first_scan_that_is_still_reading_does_not_use_up_the_background_wait() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.work_hold = Some("checking");
        f.scanning = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_MAX * 3), Step::Wait);
        assert_eq!(g.status, Status::Active, "never paused for a scan");
        f.scanning = false;
        f.work_hold = None;
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_MAX * 3), Step::Send);
    }

    #[test]
    fn a_running_agent_after_the_wait_gets_a_nudge_never_under_its_permission_card() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.background = true;
        f.agents = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        // The agent's permission prompt shows as a card: the gate holds the nudge.
        f.hold = Some("waiting for your answer to a permission prompt");
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Changed);
        assert_eq!((g.status.clone(), g.hold), (Status::Active, f.hold));
        f.hold = None;
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
    }

    /// Through 0.1.20 a reminder with no turn end on record paused the goal as lost after a
    /// minute's idle input: it is now sent again (in the count in a row).
    #[test]
    fn a_reminder_with_no_turn_end_on_record_is_sent_again_after_the_input_rested_idle_for_a_minute() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        assert!(g.sent.is_some());
        // The Enter was swallowed: the old end is still the newest record, the input is idle.
        f.nudge_prompt = None;
        f.ended = Some(150);
        f.idle = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_RECORD));
        // A turn that shows (not idle) starts the wait again.
        f.idle = false;
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Changed);
        f.idle = true;
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Changed);
        assert_eq!(g.step(&f, now + RECORD_WAIT * 2 - Duration::from_secs(1)), Step::Wait);
        assert_eq!(g.step(&f, now + RECORD_WAIT * 2), Step::Send);
        assert_eq!((g.status.clone(), g.nudges), (Status::Active, 1));
        g.sent(151, 0);
        assert_eq!(g.nudges, 2, "the limit in a row still bounds it");
        // Recorded but cut off with no end and no Esc on record (Claude Code took it into a
        // turn something else started) is the same.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.idle = true;
        g.step(&f, now);
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Send);
        assert!(g.active());
    }

    /// Esc in the terminal that cuts the reminder's turn off is the user taking over, as Chat's
    /// Stop (DESIGN.md): the goal pauses and sends nothing (review of 0.1.21: it typed the
    /// reminder again a minute later).
    #[test]
    fn esc_in_the_terminal_pauses_the_goal_instead_of_sending_again() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.idle = true;
        f.interrupted = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::User));
        for minutes in 1..10 {
            assert_eq!(g.step(&f, now + RECORD_WAIT * minutes), Step::Wait);
        }
        // A turn still running when the Esc is recorded pauses too, once the turn shows as cut.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.interrupted = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Paused(Paused::User));
    }

    #[test]
    fn an_idle_incomplete_turn_before_the_first_reminder_also_has_a_bounded_hold() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(g.step(&f, now + RECORD_WAIT * 10), Step::Wait, "a running turn is not a lost one");
        f.idle = true;
        assert_eq!(g.step(&f, now + RECORD_WAIT * 20), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_RECORD));
        assert_eq!(g.step(&f, now + RECORD_WAIT * 21), Step::Send);
        assert!(g.active());
        assert_eq!(g.total, 0);
    }

    #[test]
    fn waiting_refunds_the_streak_but_repeated_wait_and_wake_stops_at_the_total_cap() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 1;
        for i in 1..=TOTAL_FACTOR {
            let end = u64::from(i) * 100;
            assert_eq!(round(&mut g, &mut f, end, now), Step::Send);
            f.ended = Some(end + 10);
            f.wake = f.ended;
            f.signal = Some(Signal::Waiting("the worker".into()));
            f.reminder_answer = true;
            assert_eq!(g.step(&f, now), Step::Changed);
            assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Waiting(end + 10), 0, i));
            assert_eq!(g.step(&f, now), Step::Wait);
            f.wake = Some(end + 30);
            f.ended = None;
            f.signal = None;
            assert_eq!(g.step(&f, now), Step::Changed, "the delivery is still running");
        }
        assert_eq!(round(&mut g, &mut f, 450, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Total));
    }

    const WALL0: i64 = 4 * 3600 + 14 * 60;

    /// The facts at `t`, with the wall clock moved as far from `WALL0` as `t` is from `start`.
    fn at<'b, 'a>(f: &'b mut Facts<'a>, start: Instant, t: Instant) -> &'b Facts<'a> {
        f.wall = WALL0 + t.saturating_duration_since(start).as_secs() as i64;
        f
    }

    fn waiting_goal(now: Instant, reason: &str) -> (Goal, Facts<'static>) {
        let start = now;
        let (mut g, mut f) = (goal(), facts());
        f.wait_minutes = 30;
        f.wall = WALL0;
        f.idle = true;
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(200);
        f.signal = Some(Signal::Waiting(reason.into()));
        f.reminder_answer = true;
        assert_eq!(g.step(at(&mut f, start, now), now), Step::Changed);
        (g, f)
    }

    #[test]
    fn a_waiting_check_has_its_own_prompt_deadline_and_gate() {
        let now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI on batch PR #210, about 40 minutes");
        let due = now + Duration::from_secs(45 * 60);
        assert_eq!(
            g.step(at(&mut f, start, due - Duration::from_millis(1)), due - Duration::from_millis(1)),
            Step::Wait
        );
        f.wait_minutes = 0;
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Wait);
        f.wait_minutes = 30;
        f.hold = Some("a draft");
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Changed, "the line learns what holds it");
        assert_eq!(g.waiting_held(), Some("a draft"));
        f.hold = None;
        f.hook_stop = Some("tests failed".into());
        g.step(at(&mut f, start, due), due);
        assert_eq!(g.waiting_held(), Some(HELD_BY_HOOK), "a Stop hook holds it too");
        f.hook_stop = None;
        f.hold = Some("a draft");
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Changed);
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Wait);
        f.hold = None;
        for work in 0..4 {
            f.background = work == 0;
            f.agents = work == 1;
            f.mcp = if work == 2 { &[("workflow", 110)] } else { &[] };
            f.work_hold = (work == 3).then_some("scanning");
            assert_ne!(
                g.step(at(&mut f, start, due + Duration::from_secs(600)), due + Duration::from_secs(600)),
                Step::Send
            );
            assert_eq!(g.status, Status::Waiting(200));
        }
        f.work_hold = None;
        assert_eq!(
            g.step(at(&mut f, start, due + Duration::from_secs(600)), due + Duration::from_secs(600)),
            Step::Send
        );
        let text = g.prepare_reminder(30, f.wall, |s| format!("{:02}:{:02}", s / 3600, s / 60 % 60));
        assert_eq!(
            text,
            "[Claude Switch: at 04:14 you said you were waiting for: CI on batch PR #210, about 40 minutes. It is now 05:09. Check on it, carry on if it is done, and end with a GOAL STATUS line.]"
        );
        assert!(is_nudge(&text) && g.matches_reminder(&text));
        assert!(!g.matches_reminder(&text.replace("05:09", "05:08")));
        g.sent(201, 0);
        assert_eq!((g.nudges, g.total), (0, 1), "a timed check is in neither limit");
    }

    #[test]
    fn monitor_ceiling_restarts_at_the_new_waiting_and_respects_off_and_other_work() {
        let now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI");
        f.monitored = true;
        let due = now + Duration::from_secs(7200);
        assert_eq!(g.step(at(&mut f, start, due - Duration::from_secs(1)), due - Duration::from_secs(1)), Step::Wait);
        f.wait_minutes = 0;
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Wait);
        f.wait_minutes = 30;
        f.agents = true;
        assert_ne!(g.step(at(&mut f, start, due), due), Step::Send);
        f.agents = false;
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Send);
        g.prepare_reminder(30, f.wall, |_| "10:00".into());
        g.sent(201, 0);
        let reply = due + Duration::from_secs(3 * 3600);
        f.ended = Some(202);
        f.nudge_prompt = Some(201);
        f.signal = Some(Signal::Waiting("CI in 1 minute".into()));
        assert_eq!(g.step(at(&mut f, start, reply), reply), Step::Changed);
        assert_eq!(g.step(at(&mut f, start, reply), reply), Step::Wait);
        let again = reply + Duration::from_secs(7200);
        assert_eq!(
            g.step(at(&mut f, start, again - Duration::from_secs(1)), again - Duration::from_secs(1)),
            Step::Wait
        );
        assert_eq!(g.step(at(&mut f, start, again), again), Step::Send);
        f.monitored = false;
        assert_eq!(g.waiting_deadline(30), Some(WALL0 + 5 * 3600 + 6 * 60), "from the new WAITING");
    }

    #[test]
    fn a_monitor_cannot_advance_a_long_estimate_or_configured_nudge() {
        let now = Instant::now();
        let start = now;
        for (reason, minutes, due_minutes) in [("CI in 4 hours", 30, 245), ("CI", 240, 240)] {
            let (mut g, mut f) = waiting_goal(now, reason);
            f.wait_minutes = minutes;
            f.monitored = true;
            let due = now + Duration::from_secs(due_minutes * 60);
            assert_eq!(
                g.step(at(&mut f, start, now + Duration::from_secs(7200)), now + Duration::from_secs(7200)),
                Step::Wait
            );
            assert_eq!(
                g.step(at(&mut f, start, due - Duration::from_secs(1)), due - Duration::from_secs(1)),
                Step::Wait
            );
            assert_eq!(g.step(at(&mut f, start, due), due), Step::Send);
        }
    }

    /// Through 0.1.20 the goal paused after six timed checks ("still waiting"); waiting is no stall,
    /// and the checks go on, at most two hours apart.
    #[test]
    fn repeated_checks_use_the_new_estimate_or_double_and_never_pause() {
        let mut now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI");
        for (index, delay) in [30, 60, 25, 50, 100, 120, 120, 120, 120, 120].into_iter().enumerate() {
            now += Duration::from_secs(delay * 60);
            assert_eq!(
                g.step(at(&mut f, start, now - Duration::from_secs(1)), now - Duration::from_secs(1)),
                Step::Wait,
                "check {index}"
            );
            assert_eq!(g.step(at(&mut f, start, now), now), Step::Send, "check {index}");
            g.prepare_reminder(30, f.wall, |s| s.to_string());
            let prompt = f.ended.unwrap() + 1;
            g.sent(prompt, 0);
            f.nudge_prompt = Some(prompt);
            f.ended = Some(prompt + 1);
            f.signal = Some(Signal::Waiting(if index == 1 { "20 minutes" } else { "CI" }.into()));
            assert_eq!(g.step(at(&mut f, start, now), now), Step::Changed);
            assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Waiting(prompt + 1), 0, 1));
        }
    }

    #[test]
    fn activity_and_a_new_conversation_forget_the_wait_and_its_backoff() {
        let now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI");
        let due = now + Duration::from_secs(1800);
        assert_eq!(g.step(at(&mut f, start, due), due), Step::Send);
        g.prepare_reminder(30, f.wall, |s| s.to_string());
        g.sent(201, 0);
        f.nudge_prompt = Some(201);
        f.ended = Some(220);
        g.step(at(&mut f, start, due), due);
        assert_eq!(g.waiting_deadline(30), Some(f.wall + 3600));
        for user in [true, false] {
            let (mut resumed, mut activity) = (g.clone(), f.clone());
            if user {
                activity.user_prompt = Some(230);
            } else {
                activity.wake = Some(230);
            }
            activity.ended = None;
            activity.idle = false;
            resumed.step(at(&mut activity, start, due), due);
            assert_eq!(resumed.status, Status::Active);
            assert!(resumed.waiting.is_none());
        }
        let carried = g.carried(T, None).unwrap();
        assert!(carried.waiting.is_none() && carried.check_prompt.is_none());
        assert_eq!(carried.status, Status::Active);
        assert!(Goal::new("edited", S, 221, 0).unwrap().replacing(&g).waiting.is_none());
        assert!(g.pause() && g.waiting.is_none());
    }

    /// Owner, 2026-12-04 and 2026-12-09: while workers ran for hours the goal nudged, Claude
    /// answered WAITING each time, and the goal paused ("15 in all") though nothing was left
    /// unheeded. Nudges about work that still runs count in neither limit: the goal goes on for
    /// as long as the work runs.
    #[test]
    fn nudges_about_live_work_answered_waiting_never_pause_the_goal() {
        let mut now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 1;
        f.ended = Some(150);
        f.idle = true;
        f.mcp = &[("kjob", 120)];
        g.step(&f, now);
        for round in 1..=60u64 {
            now += BACKGROUND_NUDGE_MAX;
            f.signal = None;
            let end = 200 + round * 100;
            assert_eq!(g.step(&f, now), Step::Send, "round {round}: {:?}", g.status);
            let text = g.prepare_reminder(30, f.wall, |_| String::new());
            assert!(g.background_due() && g.matches_reminder(&text));
            g.sent(end - 9, 0);
            f.nudge_prompt = Some(end - 9);
            f.reminder_answer = true;
            f.ended = Some(end);
            f.signal = Some(Signal::Waiting("the worker".into()));
            g.step(&f, now);
            assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Waiting(end), 0, 0), "round {round}");
            // The next look after its turn starts the next gap (at most two hours).
            f.signal = None;
            g.step(&f, now);
        }
    }

    /// The same nudges about running shells or agents, answered without a status: still in
    /// neither limit, so the goal holds for the work however long it runs.
    #[test]
    fn nudges_about_running_shells_and_agents_without_a_status_never_pause_the_goal() {
        let mut now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 1;
        f.ended = Some(150);
        f.idle = true;
        f.background = true;
        f.agents = true;
        f.work_hold = Some("a background shell runs");
        g.step(&f, now);
        for round in 1..=40u64 {
            now += BACKGROUND_NUDGE_MAX;
            let end = 200 + round * 100;
            assert_eq!(g.step(&f, now), Step::Send, "round {round}: {:?}", g.status);
            g.prepare_reminder(30, f.wall, |_| String::new());
            g.sent(end - 9, 0);
            f.nudge_prompt = Some(end - 9);
            f.reminder_answer = true;
            f.ended = Some(end);
            assert!(matches!(g.step(&f, now), Step::Wait | Step::Changed));
            assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Active, 0, 0), "round {round}");
        }
    }

    #[test]
    fn a_nudge_answered_waiting_after_the_work_reported_counts_in_neither_limit() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("kjob", 120)];
        g.step(&f, now);
        nudge_round(&mut g, &mut f, 200, now + BACKGROUND_NUDGE_FIRST);
        // The job reported while the nudge's turn ran: nothing runs when WAITING is said.
        f.mcp = &[];
        f.signal = Some(Signal::Waiting("someone".into()));
        g.step(&f, now + BACKGROUND_NUDGE_FIRST);
        assert_eq!((g.status.clone(), g.nudges, g.total), (Status::Waiting(200), 0, 0));
    }

    #[test]
    fn waiting_while_work_runs_never_pauses_as_still_waiting() {
        let mut now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI");
        for index in 0..8u16 {
            now += Duration::from_secs(120 * 60);
            assert_eq!(g.step(at(&mut f, start, now), now), Step::Send, "check {index}");
            g.prepare_reminder(30, f.wall, |s| s.to_string());
            let prompt = f.ended.unwrap() + 1;
            g.sent(prompt, 0);
            f.nudge_prompt = Some(prompt);
            f.ended = Some(prompt + 1);
            f.signal = Some(Signal::Waiting("CI".into()));
            // Each answer names work that was started since and still runs.
            f.mcp = &[("kci", 150)];
            assert_eq!(g.step(at(&mut f, start, now), now), Step::Changed);
            assert_eq!(g.status, Status::Waiting(prompt + 1), "check {index}");
            // It reported: the timed checks go on.
            f.mcp = &[];
            f.signal = None;
        }
    }

    /// Owner, 2026-12-04: an agent's report must count as activity and end the WAITING sleep.
    #[test]
    fn waiting_then_a_report_wakes_the_goal_and_its_turn_end_lets_the_reminder_go() {
        let now = Instant::now();
        let (mut g, mut f) = waiting_goal(now, "the reviewer agent");
        f.signal = None;
        assert_eq!(g.step(&f, now), Step::Wait);
        // The task notification starts a turn of its own (a delivery at 260).
        f.wake = Some(260);
        f.ended = None;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Active);
        f.ended = Some(300);
        f.nudge_prompt = None;
        f.reminder_answer = false;
        assert_eq!(g.step(&f, now), Step::Send, "the work goes on at the report's turn end");
        assert!(g.prepare_reminder(30, f.wall, |_| String::new()).starts_with(NUDGE_HEAD));
    }

    #[test]
    fn the_total_limit_never_stops_waiting_checks() {
        let now = Instant::now();
        let start = now;
        let (mut g, mut f) = waiting_goal(now, "CI");
        f.limit = 1;
        g.total = TOTAL_FACTOR;
        assert_eq!(
            g.step(at(&mut f, start, now + Duration::from_secs(1800)), now + Duration::from_secs(1800)),
            Step::Send
        );
        assert_eq!(g.status, Status::Waiting(200));
    }

    #[test]
    fn open_mcp_tasks_hold_across_turns_then_nudge_and_release_when_all_report() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("a", 120)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
        assert_eq!(g.total, 0, "only `sent` counts");
        g.resume(201, None);
        assert_eq!(g.step(&f, now), Step::Changed, "Resume still waits");
        f.mcp = &[];
        assert_eq!(g.step(&f, now), Step::Send);
        assert!(!g.background_due());
    }

    #[test]
    fn mcp_tasks_hold_it_from_where_the_process_attached_including_after_resume() {
        let now = Instant::now();
        // Set at 100 while the process attached at 60: a task the running turn started at 80
        // holds it; one from before the process attached (before a `/resume`) does not.
        // (After its first message, which goes whatever runs.)
        let mut g = Goal::new("Make the tile cache tests pass", S, 100, 60).unwrap();
        g.told = true;
        let mut f = facts();
        f.ended = Some(150);
        f.mcp = &[("old", 40), ("running-turn", 80)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
        f.mcp = &[("old", 40)];
        assert_eq!(g.step(&f, now), Step::Send);
        // The attach point is never past the transcript's end.
        let g = Goal::new("Make the tile cache tests pass", S, 100, 500).unwrap();
        assert!(g.holds_mcp("k", 100) && !g.holds_mcp("k", 99));
        // Resume after the user's own pause: a task the user's turn just started still holds it.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("users-turn", 120)];
        g.pause();
        g.resume(160, None);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP), "Resume after the user's pause");
        // Resume from blocked, the limit, or a met goal taken up again: the same.
        for status in [Status::Paused(Paused::Blocked("x".into())), Status::Paused(Paused::Limit), Status::Met] {
            let mut g = goal();
            g.status = status;
            g.resume(160, Some(150));
            assert!(g.holds_mcp("k", 120), "{:?}", g.status);
        }
        // Editing a restored goal takes the new measurement.
        let mut restored = Goal::restored("x", S).unwrap();
        restored.resume(300, None);
        let edited = Goal::new("y", S, 400, 250).unwrap().replacing(&restored);
        assert!(edited.holds_mcp("since-attach", 250) && !edited.holds_mcp("before-attach", 249));
        // A goal read back after a restart: one Resume, and tasks since the process attached hold.
        let mut g = Goal::restored("Make the tile cache tests pass", S).unwrap();
        g.resume(500, Some(450));
        f.ended = Some(600);
        f.mcp = &[("before-the-process", 400)];
        assert_eq!(g.step(&f, now), Step::Send);
        f.mcp = &[("this-process", 470)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
        let mut g = Goal::restored("Make the tile cache tests pass", S).unwrap();
        g.resume(500, None);
        assert!(!g.holds_mcp("k", 470) && g.holds_mcp("k", 500), "attach point unknown: the end");
        // A handover's new session: every task in it is the goal's (once the handover told it the
        // goal; told nothing, the new session gets the first message whatever runs).
        let named = Handover::new(&handover_section("Make the tile cache tests pass"), "the handover".into());
        let mut carried = goal().carried(T, Some(&named)).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(60);
        f.mcp = &[("new", 0)];
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!(carried.hold, Some(WAIT_MCP));
        assert_eq!(goal().carried(T, None).unwrap().step(&f, now), Step::Send);
        // A wake from WAITING moves the floor for answers, not the MCP start point.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Waiting("the worker".into()));
        f.reminder_answer = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Waiting(300));
        f.signal = None;
        f.wake = Some(400);
        f.ended = Some(410);
        f.mcp = &[("during-the-reminder", 200)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
    }

    #[test]
    fn the_wait_for_mcp_tasks_starts_over_when_one_comes_or_goes_and_an_edit_keeps_it() {
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("stuck", 110)];
        g.step(&f, now);
        assert_eq!(g.hold, Some(WAIT_MCP));
        // Another task starts during a turn, and reports after it: each change starts over.
        f.ended = None;
        f.mcp = &[("b", 160), ("stuck", 110)];
        g.step(&f, now + minute * 3);
        f.ended = Some(200);
        g.step(&f, now + minute * 4);
        f.mcp = &[("stuck", 110)];
        g.step(&f, now + minute * 9);
        assert_eq!(g.step(&f, now + minute * 28), Step::Wait);
        assert_eq!(g.hold, Some(WAIT_MCP));
        assert_eq!(g.step(&f, now + minute * 29), Step::Send);
        // Editing an active wait keeps its clock.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("slow", 110)];
        g.step(&f, now);
        let mut edited = Goal::new("edited", S, 160, 0).unwrap().replacing(&g);
        assert_eq!(edited.step(&f, now + minute * 19), Step::Changed);
        assert_eq!(edited.step(&f, now + minute * 20), Step::Send);
        // A task with the same ID and another start is another task: the wait starts over.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("a", 110)];
        g.step(&f, now);
        f.mcp = &[("a", 120)];
        g.step(&f, now + minute * 9);
        assert_eq!(g.step(&f, now + minute * 20), Step::Wait, "another task: its own twenty minutes");
        assert_eq!(g.step(&f, now + minute * 29), Step::Send);
    }

    #[test]
    fn a_reminders_status_read_after_a_delivery_counts_only_for_the_current_reminder() {
        let now = Instant::now();
        // The reminder at 151 ended at 200 with BLOCKED; a task notification started a turn at 250
        // before the goal read it. The turn read now is the notification's.
        let setup = || {
            let (mut g, mut f) = (goal(), facts());
            assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
            f.wake = Some(250);
            (g, f)
        };
        for (signal, status) in [
            (Signal::Met, Status::Met),
            (Signal::Blocked("need the API key".into()), Status::Paused(Paused::Blocked("need the API key".into()))),
        ] {
            let (mut g, mut f) = setup();
            f.earlier_signal = Some((151, 200, signal.clone()));
            assert_eq!(g.step(&f, now), Step::Changed, "{signal:?}, the notification's turn still running");
            assert_eq!(g.status, status);
        }
        // WAITING: asleep at the reminder's end, woken at once by the delivery after it, and the
        // reminder in a row is refunded; the next reminder goes once the delivery's turn ends.
        let (mut g, mut f) = setup();
        f.earlier_signal = Some((151, 200, Signal::Waiting("the worker".into())));
        f.ended = Some(300);
        assert_eq!(g.step(&f, now), Step::Send);
        assert_eq!((g.nudges, g.answers_from()), (0, Some(201)));
        // Never from a reminder that is not the newest one recorded, nor one recorded before the
        // last reminder went (an older wording's or a stale one), nor with no reminder recorded,
        // nor with the end before the reminder.
        for (nudge, earlier) in
            [(Some(151), (140, 200)), (Some(160), (151, 200)), (None, (151, 200)), (Some(151), (151, 140))]
        {
            let (mut g, mut f) = setup();
            f.nudge_prompt = nudge;
            f.earlier_signal = Some((earlier.0, earlier.1, Signal::Met));
            g.step(&f, now);
            assert_eq!(g.status, Status::Active, "{nudge:?} {earlier:?}");
        }
        let (mut g, mut f) = setup();
        g.sent(170, 0);
        f.earlier_signal = Some((151, 200, Signal::Met));
        g.step(&f, now);
        assert_eq!(g.status, Status::Active, "a reminder sent after it");
        // Switch entered none since the goal was set: the user typed the reminder's words.
        let mut g = goal();
        let mut f = facts();
        f.nudge_prompt = Some(151);
        f.earlier_signal = Some((151, 200, Signal::Met));
        f.ended = Some(300);
        assert_eq!(g.step(&f, now), Step::Send);
        assert_eq!(g.status, Status::Active);
        // Recorded before the goal's start.
        let mut g = Goal::new("Make the tile cache tests pass", S, 160, 160).unwrap();
        g.sent(150, 0);
        let mut f = facts();
        f.nudge_prompt = Some(151);
        f.earlier_signal = Some((151, 200, Signal::Met));
        g.step(&f, now);
        assert_eq!(g.status, Status::Active, "recorded before the goal's start");
        // Edited after the reminder went: the new goal has entered no reminder of its own yet.
        let (old, mut f) = setup();
        let mut g = Goal::new("Fix test A, then B", S, 160, 160).unwrap().replacing(&old);
        f.earlier_signal = Some((151, 200, Signal::Met));
        g.step(&f, now);
        assert_eq!(g.status, Status::Active, "a reminder for the wording before the edit");
        // Resumed after it: the same.
        let (mut g, mut f) = setup();
        g.pause();
        g.resume(260, None);
        f.earlier_signal = Some((151, 200, Signal::Met));
        g.step(&f, now);
        assert_eq!(g.status, Status::Active, "a reminder from before Resume");
        // Asleep in WAITING: the answer behind the floor is never applied again.
        let (mut g, mut f) = setup();
        f.earlier_signal = Some((151, 200, Signal::Waiting("the worker".into())));
        f.wake = None;
        g.step(&f, now);
        assert_eq!(g.status, Status::Waiting(200));
        f.earlier_signal = Some((151, 200, Signal::Met));
        g.step(&f, now);
        assert_eq!(g.status, Status::Waiting(200));
    }

    #[test]
    fn a_status_waits_until_the_screen_has_settled() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        f.settled = false;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(WAIT_SETTLE)), "no status and no reminder");
        // A Stop hook wrote its feedback meanwhile: the window reads no status any more.
        f.signal = None;
        f.settled = true;
        assert_eq!(g.step(&f, now), Step::Send);
        // A handover's first turn waits too, and keeps its exception while it waits.
        let mut carried = goal().carried(T, Some(&Handover { goal: Some(goal().text), prompt: "h".into() })).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.handover_started = true;
        f.handover_turn = true;
        f.ended = Some(60);
        f.signal = Some(Signal::Met);
        f.settled = false;
        carried.step(&f, now);
        assert_eq!(carried.hold, Some(WAIT_SETTLE));
        assert!(carried.handover_prompt().is_some());
        f.settled = true;
        carried.step(&f, now);
        assert_eq!(carried.status, Status::Met);
    }

    /// Owner, 2026-12-08: a goal answered MET paused instead of ending, and none ever ended. A
    /// status whose screen never settles (the bell, an unreadable screen) is held a minute (MET
    /// five: a Stop hook running tests may still send Claude back), then taken all the same: MET
    /// ends the goal, BLOCKED stops it for the user, WAITING sleeps.
    #[test]
    fn a_status_that_never_settles_is_taken_after_the_wait() {
        let now = Instant::now();
        let why = "the terminal rang its bell; check the terminal";
        for (signal, status) in [
            (Signal::Met, Status::Met),
            (Signal::Blocked("the key".into()), Status::Paused(Paused::Blocked("the key".into()))),
            (Signal::Waiting("CI".into()), Status::Waiting(300)),
        ] {
            let (mut g, mut f) = (goal(), facts());
            assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
            f.ended = Some(300);
            f.signal = Some(signal);
            f.reminder_answer = true;
            f.idle = true;
            f.settled = false;
            f.unsettled = Some(why);
            let wait = if status == Status::Met { MET_SETTLE_WAIT } else { RECORD_WAIT };
            g.step(&f, now);
            assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(why)));
            assert_eq!(g.step(&f, now + RECORD_WAIT - Duration::from_secs(1)), Step::Wait);
            if status == Status::Met {
                assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Wait, "MET is not taken after a minute");
            }
            assert_eq!(g.step(&f, now + wait - Duration::from_secs(1)), Step::Wait);
            assert_eq!(g.step(&f, now + wait), Step::Changed);
            assert_eq!(g.status, status);
        }
        // Settling in between starts the wait again.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        f.settled = false;
        g.step(&f, now);
        f.signal = None;
        f.settled = true;
        f.limit = 50;
        g.step(&f, now + RECORD_WAIT / 2);
        g.sent(301, 0);
        f.nudge_prompt = Some(302);
        f.ended = Some(400);
        f.signal = Some(Signal::Met);
        f.settled = false;
        g.step(&f, now + RECORD_WAIT);
        assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(WAIT_SETTLE)));
        g.step(&f, now + RECORD_WAIT * 2);
        assert_eq!(g.status, Status::Active);
        g.step(&f, now + RECORD_WAIT + MET_SETTLE_WAIT);
        assert_eq!(g.status, Status::Met);
    }

    /// Owner, 2026-12-09 ("1 shell running · Goal paused"): a transcript read behind its file
    /// (a large one read in slices, or one a running turn or background shell keeps writing to)
    /// holds the goal for as long as it takes, and an old look that was behind never pauses a
    /// later one. The turn's MET, read once the records catch up, ends the goal.
    #[test]
    fn a_transcript_read_behind_its_file_holds_the_goal_and_never_pauses_it() {
        let mut now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.background = true;
        // A long turn with a shell running: behind at some looks, caught up at others.
        for minute in 0..180u64 {
            now += Duration::from_secs(60);
            f.unread = minute % 3 == 0;
            g.step(&f, now);
            assert_eq!(g.status, Status::Active, "minute {minute}");
            assert_eq!(g.hold, f.unread.then_some(WAIT_UNREAD), "minute {minute}");
        }
        // Behind for an hour on end (a slow read of a large file): still held.
        f.unread = true;
        for minute in 0..60u64 {
            g.step(&f, now + Duration::from_secs(60 * minute));
            assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(WAIT_UNREAD)));
        }
        now += Duration::from_secs(3600);
        // The turn ends with MET while the screen cannot be read and the records are behind.
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        f.idle = true;
        f.settled = false;
        f.unsettled = Some("the screen could not be read");
        g.step(&f, now);
        assert_eq!(g.status, Status::Active);
        // The records catch up; a blip behind again changes nothing.
        f.unread = false;
        g.step(&f, now + Duration::from_secs(5));
        f.unread = true;
        g.step(&f, now + RECORD_WAIT);
        assert_eq!(g.status, Status::Active);
        f.unread = false;
        g.step(&f, now + Duration::from_secs(5) + MET_SETTLE_WAIT);
        assert_eq!(g.status, Status::Met);
    }

    /// An earlier wait on an unsettled screen does not carry over to a later turn: each turn's
    /// status gets its own wait, so a stale timer never takes (or drops) a status at once.
    #[test]
    fn the_settle_wait_is_per_turn() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 50;
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.reminder_answer = true;
        f.signal = Some(Signal::Met);
        f.settled = false;
        g.step(&f, now);
        // A Stop hook sent Claude back: a new turn runs, then ends with MET much later.
        f.signal = None;
        f.ended = None;
        g.step(&f, now + Duration::from_secs(10));
        f.ended = Some(500);
        f.signal = Some(Signal::Met);
        g.step(&f, now + RECORD_WAIT * 30);
        assert_eq!((g.status.clone(), g.hold), (Status::Active, Some(WAIT_SETTLE)), "a wait of its own");
        g.step(&f, now + RECORD_WAIT * 30 + MET_SETTLE_WAIT);
        assert_eq!(g.status, Status::Met);
    }

    #[test]
    fn a_stop_hook_that_stopped_claude_pauses_the_goal_instead_of_sending_it_back() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        f.hook_stop = Some("Out of budget".into());
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::HookStopped("Out of budget".into())));
        assert_eq!(g.state_note().as_deref(), Some("a Stop hook stopped Claude: Out of budget"));
        // A message of the user's no longer pauses it: the hook's stop still does.
        let (mut g, mut f) = (goal(), facts());
        f.user_prompt = Some(200);
        f.hook_stop = Some("x".into());
        f.ended = Some(300);
        g.step(&f, now);
        assert_eq!(g.status, Status::Paused(Paused::HookStopped("x".into())));
    }

    #[test]
    fn a_rewritten_transcript_forgets_the_mcp_tasks_known_by_old_offsets() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("stuck", 120)];
        g.step(&f, now);
        assert_eq!(g.step(&f, now + BACKGROUND_NUDGE_FIRST), Step::Send);
        g.resume(160, None);
        assert!(g.holds_mcp("stuck", 120));
        f.generation = 1;
        f.transcript_end = 90;
        f.mcp = &[("other", 120)];
        g.step(&f, now + BACKGROUND_NUDGE_FIRST);
        assert!(g.holds_mcp("stuck", 120), "its offset belonged to the old reading");
        assert_eq!(g.hold, Some(WAIT_MCP), "and a task seen there starts its own wait");
    }

    #[test]
    fn a_rewritten_transcript_drops_the_reminder_and_the_start_and_the_reminder_goes_again() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        // A new generation: old offsets mean nothing. What reads as the reminder's MET there is
        // not taken, a prompt before the new end is not the user's, and the reminder goes again.
        f.generation = 1;
        f.transcript_end = 500;
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.reminder_answer = true;
        f.user_prompt = Some(400);
        assert_eq!(g.step(&f, now), Step::Send);
        assert_eq!((g.status.clone(), g.answers_from()), (Status::Active, Some(500)));
        // A user's prompt after the new start is heard: the goal goes on, counting from nought.
        f.user_prompt = Some(510);
        g.step(&f, now);
        assert_eq!((g.status.clone(), g.nudges), (Status::Active, 0));
        // A reminder entered in another generation than the goal's start moves the start there.
        let mut g = goal();
        g.measured_in(0);
        g.sent(40, 3);
        assert_eq!(g.answers_from(), Some(40));
        // Asleep in WAITING: anything recorded in the new generation wakes it.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Waiting("the worker".into()));
        f.reminder_answer = true;
        g.step(&f, now);
        assert_eq!(g.status, Status::Waiting(300));
        f = facts();
        f.generation = 1;
        f.transcript_end = 80;
        g.step(&f, now);
        assert_eq!(g.status, Status::Waiting(79));
        f.wake = Some(80);
        f.ended = Some(90);
        assert_eq!(g.step(&f, now), Step::Send);
    }

    /// A reminder Claude Code only queued into another turn (a notification's), or one lost:
    /// no turn of its own ends. After a minute's idle input it is sent again, every time, and that
    /// other turn's MET is not taken (the reminder did not start it). Through 0.1.20 the second
    /// time paused the goal as lost; the limit in a row still bounds it.
    #[test]
    fn a_reminder_with_no_turn_of_its_own_is_sent_again_within_the_limit() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 3;
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.nudge_prompt = None;
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        f.idle = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_RECORD));
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Send);
        assert!(g.active());
        g.sent(301, 0);
        assert_eq!((g.nudges, g.status.clone()), (2, Status::Active));
        f.ended = Some(400);
        g.step(&f, now + RECORD_WAIT);
        assert_eq!(g.step(&f, now + RECORD_WAIT * 2), Step::Send);
        g.sent(401, 0);
        f.ended = Some(500);
        g.step(&f, now + RECORD_WAIT * 2);
        g.step(&f, now + RECORD_WAIT * 3);
        assert_eq!(g.status, Status::Paused(Paused::Limit));
        // While a turn runs it only holds.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.nudge_prompt = None;
        f.ended = Some(300);
        f.idle = false;
        for minutes in 0..120 {
            g.step(&f, now + Duration::from_secs(60 * minutes));
            assert!(g.active() && g.hold.is_none());
        }
    }

    /// The last reminder's turn fell out of the history kept: sent again without the rest, not
    /// paused, but no sooner than a minute after the last send.
    #[test]
    fn a_reminder_whose_turn_is_not_in_the_history_kept_is_sent_again() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.nudge_prompt = None;
        f.ended = Some(300);
        f.idle = true;
        f.reminder_history_unknown = true;
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Send);
        assert!(g.active());
        // Until the new reminder is on record the history still looks unknown: never sent again
        // within a minute of the last send (review of 0.1.21: four sends in four seconds).
        g.sent(301, 0);
        for secs in [1, 4, 30, 59] {
            assert_ne!(g.step(&f, now + RECORD_WAIT + Duration::from_secs(secs)), Step::Send, "{secs} s");
        }
        assert_eq!(g.step(&f, now + RECORD_WAIT * 2), Step::Send);
        assert_eq!(g.nudges, 2);
    }

    /// A reminder taken back off a clear input (a question, a permission prompt, an agent's view
    /// or new background work came between its paste and its Enter) went nowhere: the goal goes on
    /// and sends it again after a short wait. Through 0.1.20 that paused it as failed at once; only
    /// [`WITHDRAWN_MAX`] in a row still do.
    #[test]
    fn a_reminder_taken_back_before_its_enter_is_sent_again_shortly() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.idle = true;
        let mut at = now;
        for attempt in 1..WITHDRAWN_MAX {
            assert_eq!(g.step(&f, at), Step::Send, "attempt {attempt}");
            g.withdrawn(at);
            assert!(g.active());
            assert_eq!(g.step(&f, at + WITHDRAWN_WAIT - Duration::from_secs(1)), Step::Changed);
            assert_eq!(g.hold, Some(WAIT_RETRY));
            at += WITHDRAWN_WAIT;
        }
        assert_eq!(g.step(&f, at), Step::Send);
        g.withdrawn(at);
        assert_eq!(g.status, Status::Paused(Paused::Failed));
        // One that went starts the count again.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.idle = true;
        for _ in 1..WITHDRAWN_MAX {
            g.withdrawn(now);
        }
        assert_eq!(g.step(&f, now + WITHDRAWN_WAIT), Step::Send);
        g.sent(151, 0);
        g.withdrawn(now + WITHDRAWN_WAIT);
        assert!(g.active());
        // A paused goal takes nothing back.
        let mut g = goal();
        assert!(g.pause());
        g.withdrawn(now);
        assert_eq!(g.status, Status::Paused(Paused::User));
    }

    #[test]
    fn the_count_in_all_goes_on_through_handovers_and_stops_at_three_times_the_limit() {
        let now = Instant::now();
        let mut g = goal();
        let mut f = facts();
        f.limit = 2;
        let mut sessions = [S, T].into_iter().cycle();
        let mut end = 100;
        for sent in 1..=6u16 {
            if g.nudges == 2 {
                // A handover: the count in a row starts again, the count in all does not.
                let session = sessions.next().unwrap();
                g = g.carried(session, None).unwrap();
                f = Facts { session: Some(session), loaded: true, limit: 2, settled: true, ..Facts::default() };
                if session == S {
                    sessions.next();
                }
            }
            end += 100;
            assert_eq!(round(&mut g, &mut f, end, now), Step::Send, "reminder {sent}");
            assert_eq!(g.total, sent);
        }
        let session = if g.session == S { T } else { S };
        let mut g = g.carried(session, None).unwrap();
        let mut f = Facts { session: Some(session), loaded: true, limit: 2, settled: true, ..Facts::default() };
        f.ended = Some(end + 100);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.label(2).as_str()), (Status::Paused(Paused::Total), "Goal paused · 6 in all"));
        g.resume(end + 101, None);
        assert_eq!((g.total, g.step(&f, now)), (0, Step::Send));
    }

    #[test]
    fn answers_are_read_from_where_the_goal_was_set_or_resumed() {
        let mut g = goal();
        assert_eq!(g.answers_from(), Some(100));
        g.resume(700, None);
        assert_eq!(g.answers_from(), Some(700));
        assert_eq!(g.carried(T, None).unwrap().answers_from(), None, "a handover's first turn knows the phrases");
    }

    #[test]
    fn the_goal_belongs_to_its_session_and_follows_it_through_switchs_handover_only() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.session = None;
        assert_eq!(g.step(&f, now), Step::Wait, "not verified yet: nothing is sent, nothing is dropped");
        f.session = Some(T);
        assert_eq!(g.step(&f, now), Step::Gone, "/clear or /resume by hand: not this tab's goal any more");
        // Switch's own handover: frozen while it moves the tab, then carried.
        f.carrying = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some("waiting for the handover"));
        g.nudges = 4;
        let mut carried = g.carried(T, None).unwrap();
        assert_eq!((carried.session.as_str(), carried.nudges, carried.active()), (T, 0, true));
        f.carrying = false;
        // The handover is the new session's first prompt: it does not count as the user taking over.
        f.user_prompt = Some(0);
        f.ended = None;
        f.handover_started = true;
        assert_eq!(carried.step(&f, now), Step::Wait, "the handover's first turn runs");
        f.ended = Some(60);
        assert_eq!(carried.step(&f, now), Step::Send);
        carried.sent(61, 0);
        f.nudge_prompt = Some(61);
        f.user_prompt = Some(70);
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!((carried.status.clone(), carried.nudges), (Status::Active, 0), "a message after that turn counts");
        // A paused goal is carried paused; a met one is not carried.
        carried.pause();
        assert_eq!(carried.carried(S, None).unwrap().status, Status::Paused(Paused::User));
        g.status = Status::Met;
        assert!(g.carried(T, None).is_none());
    }

    #[test]
    fn a_goal_read_back_after_a_restart_is_paused_until_resumed() {
        let now = Instant::now();
        let mut g = Goal::restored("Make the tile cache tests pass", S).unwrap();
        let mut f = facts();
        f.ended = Some(700);
        assert_eq!(g.step(&f, now), Step::Wait);
        assert_eq!((g.status.clone(), g.label(5).as_str()), (Status::Paused(Paused::Restored), "Goal paused"));
        g.resume(701, None);
        assert_eq!(g.step(&f, now), Step::Send);
        assert!(Goal::restored(" \n", S).is_none());
    }

    #[test]
    fn a_reminder_that_could_not_be_entered_pauses_and_the_handover_section_names_the_goal() {
        let mut g = goal();
        g.failed();
        assert_eq!(g.status, Status::Paused(Paused::Failed));
        let section = handover_section("Ship the fix");
        assert!(section.starts_with("## Goal kept by Claude Switch\n\n> Ship the fix\n"), "{section}");
        assert!(section.ends_with(&format!("{STATUS_TAIL}\n")), "{section}");
    }
}
