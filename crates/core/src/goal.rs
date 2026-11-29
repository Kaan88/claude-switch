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

/// The longest goal kept, in characters. It is one line: the reminder is typed on the CLI's input.
pub const MAX_CHARS: usize = 400;
/// Reminders in a row before the goal pauses by itself (Settings › Chat).
pub const DEFAULT_NUDGES: u8 = 5;
pub const MAX_NUDGES: u8 = 50;
/// How long background work holds a reminder back after a turn ends. A shell then releases the
/// hold; a subagent or MCP task still running pauses the goal.
pub const BACKGROUND_WAIT: Duration = Duration::from_secs(600);
/// How long the CLI's input may rest idle with no turn end on record before the goal pauses.
pub const RECORD_WAIT: Duration = Duration::from_secs(60);
/// Reminders in all since the goal was set or resumed, as a multiple of the limit in a row: a
/// handover starts the count in a row again, so without this a goal that is never met would be
/// handed on for ever.
pub const TOTAL_FACTOR: u16 = 3;

const NUDGE_HEAD: &str = "Continue toward the goal: ";
const OLD_TAIL: &str = "When it is met, start a line with GOAL MET. If you are blocked or need me, start a line \
     with GOAL BLOCKED and say why.";
const WAITING_INSTRUCTION: &str =
    "If you are only waiting for background work or someone else, start a line with GOAL WAITING.";
/// The longest reason kept from a GOAL BLOCKED line.
const REASON_CHARS: usize = 200;

/// The goal as it is kept: one line, without control characters, at most [`MAX_CHARS`]. `None`
/// when nothing is left.
pub fn clean(text: &str) -> Option<String> {
    let words: Vec<&str> =
        text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
    let line = words.join(" ");
    let line: String = line.chars().take(MAX_CHARS).collect();
    let line = line.trim_end().to_owned();
    (!line.is_empty()).then_some(line)
}

/// The reminder sent after a turn: one line naming the goal and the status phrases.
pub fn nudge(goal: &str) -> String {
    let goal = goal.trim();
    let stop = if goal.ends_with(['.', '!', '?', ':', ';']) { "" } else { "." };
    format!("{NUDGE_HEAD}{goal}{stop} {OLD_TAIL} {WAITING_INSTRUCTION}")
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `prompt` is a reminder Switch sent, for any goal (a handover leaves them out of the
/// user's prompts).
pub fn is_nudge(prompt: &str) -> bool {
    let text = squash(prompt);
    let text = text.strip_suffix(WAITING_INSTRUCTION).unwrap_or(&text).trim_end();
    text.starts_with(NUDGE_HEAD) && text.ends_with(OLD_TAIL)
}

/// Whether `prompt` is the reminder for exactly `goal`, spacing aside.
pub fn is_nudge_for(prompt: &str, goal: &str) -> bool {
    squash(prompt) == squash(&nudge(goal))
}

/// What Claude said about the goal in an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Met,
    /// With the reason given, when there is one.
    Blocked(String),
    Waiting,
}

/// The goal signal of an answer (the turn's last text). Code blocks and block quotes are left
/// out entirely; then two rules:
///
/// 1. **At the start of a line.** A line that starts with the phrase in capitals counts, Markdown
///    and list marks or an emoji before it aside (`**GOAL MET**`, `## GOAL MET`, `1. GOAL MET`,
///    `✅ GOAL MET`), unless what follows makes it a sentence about the phrase (see
///    [`line_signal`]). A table row (`|`) never counts. Of several such lines the last one wins.
/// 2. **One phrase only.** If the text names two or more different phrases anywhere (on one line
///    or several: lists, tables, paragraphs, inline code, quotation marks), it restates the
///    instruction and says nothing. One exception, since a missed pause costs more reminders and
///    a wrong one a click: a BLOCKED or WAITING line still counts when it names no other phrase
///    and no other phrase starts a line or sits in a table ("I will say GOAL MET when it is
///    done." and then a line "GOAL BLOCKED: no key"). A GOAL MET never does: a wrong MET
///    deletes the goal.
///
/// So repeating the instruction back ("GOAL MET / GOAL BLOCKED", a list of the three) ends
/// nothing.
pub fn signal(markdown: &str) -> Option<Signal> {
    let mut found = None;
    // Phrases named anywhere; those starting a line (counting or not) or in a table row; and
    // whether a line that counts names another phrase too.
    let (mut named, mut listed, mut crossed) = (0u8, 0u8, false);
    let mut fence: Option<(char, usize)> = None;
    // Under a list item an indented line is the item's own text, not a code block.
    let mut list = false;
    let mut lines = markdown.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let ticks = |c: char| trimmed.chars().take_while(|x| *x == c).count();
        let marker = ['`', '~'].into_iter().map(|c| (c, ticks(c))).find(|(_, n)| *n >= 3);
        match (fence, marker) {
            (Some((c, n)), Some((d, m))) if c == d && m >= n => {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            (None, Some(open)) => {
                fence = Some(open);
                continue;
            }
            (None, None) => {}
        }
        if trimmed.is_empty() {
            continue;
        }
        // Four spaces or a tab make a code block outside a list; `>` a quotation.
        let indented = line.starts_with("    ") || line.starts_with('\t');
        list = list_item(trimmed) || indented && list;
        if indented && !list || trimmed.starts_with('>') {
            continue;
        }
        let here = phrases_named(trimmed);
        named |= here;
        if trimmed.starts_with('|') {
            listed |= here;
            continue;
        }
        listed |= line_start(trimmed).map_or(0, |(bit, _)| bit);
        let Some((signal, rest)) = line_signal(trimmed) else { continue };
        crossed |= here.count_ones() > 1;
        found = Some(match signal {
            Signal::Blocked(_) => {
                let mut why = reason(rest);
                if why.is_empty()
                    && let Some(next) = lines.peek().map(|next| next.trim())
                    && !next.is_empty()
                    && !next.starts_with(['>', '|'])
                    && phrases_named(next) == 0
                {
                    why = reason(next);
                }
                Signal::Blocked(why)
            }
            signal => signal,
        });
    }
    if named.count_ones() <= 1 {
        return found;
    }
    // Two different phrases: a restatement of the instruction, unless the only listed phrase is
    // a pause given on a line of its own.
    found.filter(|signal| *signal != Signal::Met && listed.count_ones() == 1 && !crossed)
}

/// The phrase a line starts with: after a list number and any marks that are neither letters
/// nor quotation marks (`- `, `**`, `## `, `` ` ``, `✅ `).
fn line_start(line: &str) -> Option<(u8, &str)> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let line = match line[digits..].strip_prefix(['.', ')']) {
        Some(rest) if digits > 0 => rest,
        _ => line,
    };
    phrase_at(line.trim_start_matches(|c: char| !c.is_alphanumeric() && !quote(c)))
}

/// The phrases as bits, by the word after `GOAL`.
const PHRASES: [(&str, u8); 3] = [("MET", 1), ("BLOCKED", 2), ("WAITING", 4)];

/// The phrase at the very start of `text` (`GOAL`, white space, the word, then no letter, digit
/// or quotation mark: not `GOAL METRICS`), and the text after it.
fn phrase_at(text: &str) -> Option<(u8, &str)> {
    let rest = text.strip_prefix("GOAL")?;
    let word = rest.trim_start_matches(char::is_whitespace);
    if word.len() == rest.len() {
        return None;
    }
    PHRASES.iter().find_map(|(name, bit)| {
        let after = word.strip_prefix(name)?;
        (!after.starts_with(|c: char| c.is_alphanumeric() || quote(c))).then_some((*bit, after))
    })
}

/// Every phrase `line` names anywhere on it, as bits: "NOT GOAL MET", `` `GOAL BLOCKED` ``, a
/// phrase in quotation marks or a table cell all count.
fn phrases_named(line: &str) -> u8 {
    let mut bits = 0;
    let mut before = None::<char>;
    for (at, c) in line.char_indices() {
        if c == 'G' && before.is_none_or(|b| !b.is_alphanumeric()) {
            bits |= phrase_at(&line[at..]).map_or(0, |(bit, _)| bit);
        }
        before = Some(c);
    }
    bits
}

fn quote(c: char) -> bool {
    "\"'“”‘’«»<>".contains(c)
}

fn reason(text: &str) -> String {
    let text = text.trim_matches(|c: char| c.is_whitespace() || "*_`:.,;!—–-".contains(c));
    let text = text.strip_prefix("because ").unwrap_or(text);
    let mut reason: String = squash(text).chars().take(REASON_CHARS).collect();
    if text.chars().count() > REASON_CHARS {
        reason.push('…');
    }
    reason
}

/// `- text`, `* text`, `+ text`, `1. text`, `2) text`.
fn list_item(line: &str) -> bool {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let rest = match line[digits..].strip_prefix(['.', ')']) {
        Some(rest) if digits > 0 => rest,
        _ => line.strip_prefix(['-', '*', '+']).unwrap_or(""),
    };
    rest.starts_with([' ', '\t'])
}

/// Words that, directly after the phrase, make the line a sentence about it ("GOAL MET means
/// done", "`GOAL MET` would end the reminders", "GOAL BLOCKED if I need you").
const ABOUT: &[&str] = &[
    "is", "means", "would", "should", "can", "could", "will", "was", "are", "isn't", "doesn't", "does", "may", "must",
    "vs", "criteria", "to", "at", "as", "when", "if", "once", "unless", "and", "or",
];
/// After GOAL MET and a colon, dash or bracket (not a full stop), words that still make it a
/// condition or a description: "GOAL MET: when everything passes", "**GOAL MET** — means done".
/// A wrong MET deletes the goal; BLOCKED and WAITING take any reason after punctuation.
const MET_CONDITION: &[&str] = &["if", "when", "once", "unless", "would", "means"];

/// The phrase at the start of `line` and the rest of the line, when it counts. What decides is
/// what follows the phrase, closing Markdown marks (`**`, `_`, `` ` ``) and spaces aside:
///
/// - nothing, or a reason after punctuation (`:`, `—`, `(`, `;`, `.`): it counts;
/// - `?` before any word: a question about the phrase;
/// - directly a word from [`ABOUT`]: a sentence about the phrase;
/// - directly any other word: a reason ("GOAL BLOCKED due to…", "GOAL WAITING for the build").
///
/// GOAL MET is held to more: a word directly after it must start with a capital or a digit
/// ("**GOAL MET** All tests pass", not "`GOAL MET` ends the reminders"), and after a colon, dash
/// or bracket a word from [`MET_CONDITION`] makes it a condition ("GOAL MET — when…").
fn line_signal(line: &str) -> Option<(Signal, &str)> {
    if line.starts_with('|') {
        return None;
    }
    let (bit, rest) = line_start(line)?;
    let signal = match bit {
        1 => Signal::Met,
        2 => Signal::Blocked(String::new()),
        _ => Signal::Waiting,
    };
    let tail = rest.trim_start_matches(|c: char| c.is_whitespace() || "*_`~".contains(c));
    let (punctuation, after) = tail.split_at(tail.find(char::is_alphanumeric).unwrap_or(tail.len()));
    if punctuation.contains('?') {
        return None;
    }
    let word = after.split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’')).next().unwrap_or("");
    let word = word.replace('’', "'");
    let any = |words: &[&str]| words.iter().any(|w| word.eq_ignore_ascii_case(w));
    let stands = if after.is_empty() {
        true
    } else if punctuation.is_empty() {
        !any(ABOUT) && (signal != Signal::Met || after.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit()))
    } else {
        signal != Signal::Met || punctuation.contains(['.', '!']) || !any(MET_CONDITION)
    };
    stands.then_some((signal, rest))
}

/// The section a handover gets for a session with a goal: the new chat learns the goal and the
/// status phrases before the first reminder.
pub fn handover_section(goal: &str) -> String {
    format!(
        "## Goal kept by Claude Switch\n\n> {}\n\nClaude Switch carries this goal into the new chat and, after a \
         turn has ended, asks to continue toward it. {OLD_TAIL} {WAITING_INSTRUCTION}\n",
        goal.trim()
    )
}

/// Why a goal is not sending reminders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paused {
    /// The user sent a message, stopped a turn or chose Pause.
    User,
    /// The limit of reminders in a row was reached.
    Limit,
    /// Claude said GOAL BLOCKED, with its reason.
    Blocked(String),
    /// Claude Switch was restarted, or the session was opened again: nothing is sent into a
    /// session by a window that was not told to in this run.
    Restored,
    /// A reminder was typed but could not be entered.
    Failed,
    /// No eligible turn end was recorded while the input rested idle.
    Lost,
    /// The reminder's turn fell out of the bounded transcript history before it was verified.
    History,
    /// A subagent still ran when the wait for background work was over: nothing is typed while
    /// an agent may ask for permission.
    Agents,
    /// An MCP background task did not report within the wait.
    Mcp,
    /// The limit of reminders in all, across handovers, was reached.
    Total,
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

/// A goal kept for one session in one tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub text: String,
    /// The session it belongs to. It follows that session through Switch's own handover only.
    pub session: String,
    pub status: Status,
    /// Reminders sent in a row since it was set, resumed or carried over.
    pub nudges: u8,
    /// Reminders sent in all since it was set or resumed, handovers included.
    pub total: u16,
    /// Why no reminder goes right now, for the goal's line; `None` when a turn is simply running.
    pub hold: Option<&'static str>,
    /// Prompts recorded at or past this transcript offset are judged (the user's own pause the
    /// goal). `None` after a handover: the new session's first prompt is the handover itself, so
    /// judging starts with its first ended turn.
    floor: Option<u64>,
    /// Where the transcript ended when the last reminder went: the next one needs that reminder
    /// recorded at or past it, and a turn end after it.
    sent: Option<u64>,
    /// The last reminder's verified (transcript generation, prompt, end).
    reply: Option<(u64, u64, u64)>,
    /// Which turn end built-in background work is holding a reminder for, and since when.
    background: Option<(u64, Instant)>,
    /// The open MCP tasks being waited on, and since when the set last changed.
    mcp_wait: Option<(BTreeSet<String>, Instant)>,
    /// Only MCP tasks whose start is recorded at or past this offset hold a reminder: where the
    /// transcript ended when the goal was set or resumed (0 in a handover's new session). A task
    /// started earlier (before a `/resume`, by a process that is gone, or one the user resumed
    /// past) never holds it. Unlike `floor`, a wake from WAITING does not move it.
    mcp_from: u64,
    /// Since when the input has rested idle without an eligible turn end.
    lost: Option<Instant>,
}

/// What the window knows when it asks whether a reminder may go.
#[derive(Clone, Debug, Default)]
pub struct Facts<'a> {
    /// The session the tab verifiably runs; `None` while that is not known.
    pub session: Option<&'a str>,
    /// Switch's own handover is taking this tab from the goal's session to a new one.
    pub carrying: bool,
    /// The transcript has been read.
    pub loaded: bool,
    pub generation: u64,
    /// The newest prompt of the main session at or past [`Goal::judged_from`] that the user sent
    /// (not a reminder, not a slash command).
    pub user_prompt: Option<u64>,
    /// The newest recorded reminder for this goal.
    pub nudge_prompt: Option<u64>,
    /// The main session's turn has ended with nothing pending: the offset of its end.
    pub ended: Option<u64>,
    /// The session has no record at all yet: a new chat nothing was sent in.
    pub empty: bool,
    /// The handover prompt has been recorded; only then can its first turn be missing an end.
    pub handover_started: bool,
    /// What Claude's answers of the turn that ended say about the goal.
    pub signal: Option<Signal>,
    /// A delivery or new assistant text that can wake a waiting goal.
    pub wake: Option<u64>,
    /// The last reminder is the prompt of the turn that gave `signal`, not an earlier turn.
    pub reminder_answer: bool,
    /// The reminder's final signal, if a newer delivery arrived in the same transcript read.
    pub earlier_signal: Option<(u64, Signal)>,
    pub reminder_end: Option<u64>,
    pub reminder_history_unknown: bool,
    /// A background shell of the session is still running.
    pub background: bool,
    /// The terminal's agent list shows a subagent running.
    pub agents: bool,
    /// The MCP background tasks still awaiting a notification: their IDs and the transcript
    /// offsets of the calls that started them.
    pub mcp: &'a [(&'a str, u64)],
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

const WAIT_BACKGROUND: &str = "waiting for background work to report";
const WAIT_MCP: &str = "waiting for MCP background tasks to report";
const WAIT_RECORD: &str = "waiting for a turn end on record";

impl Goal {
    /// A goal set now, where the transcript ends at `end`.
    pub fn new(text: &str, session: &str, end: u64) -> Option<Self> {
        Some(Self {
            text: clean(text)?,
            session: session.to_owned(),
            status: Status::Active,
            nudges: 0,
            total: 0,
            hold: None,
            floor: Some(end),
            sent: None,
            reply: None,
            background: None,
            mcp_wait: None,
            mcp_from: end,
            lost: None,
        })
    }

    /// A goal read back for a session that was opened again: paused until the user resumes it.
    pub fn restored(text: &str, session: &str) -> Option<Self> {
        let mut goal = Self::new(text, session, 0)?;
        goal.status = Status::Paused(Paused::Restored);
        Some(goal)
    }

    /// The same goal in the session a handover continued in: the counter starts again, and a
    /// paused goal stays paused. A met goal is not carried.
    pub fn carried(&self, session: &str) -> Option<Self> {
        (self.status != Status::Met).then(|| Self {
            text: self.text.clone(),
            session: session.to_owned(),
            // The handover itself starts a new conversation; old offsets don't carry over.
            status: if self.active() { Status::Active } else { self.status.clone() },
            nudges: 0,
            total: self.total,
            hold: None,
            floor: None,
            sent: None,
            reply: None,
            background: None,
            mcp_wait: None,
            // A new conversation: every task in it is the goal's.
            mcp_from: 0,
            lost: None,
        })
    }

    pub fn active(&self) -> bool {
        matches!(self.status, Status::Active | Status::Waiting(_))
    }

    /// The offset from which the window looks for prompts; `None` when it need not look.
    pub fn judged_from(&self) -> Option<u64> {
        match (self.floor, self.sent) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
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

    /// The user's Pause, a turn the user stopped, or a message the user sent.
    pub fn pause(&mut self) -> bool {
        let active = self.active();
        if active {
            self.status = Status::Paused(Paused::User);
            self.hold = None;
        }
        active
    }

    /// The user's Resume: reminders start again from where the transcript ends now, with the
    /// counter at nought. Also takes a met goal up again. MCP tasks still open now no longer hold
    /// it, whatever it was paused for; tasks started from here on do.
    pub fn resume(&mut self, end: u64) {
        self.mcp_from = end;
        self.status = Status::Active;
        self.nudges = 0;
        self.total = 0;
        self.hold = None;
        self.floor = Some(end);
        self.sent = None;
        self.reply = None;
        self.background = None;
        self.mcp_wait = None;
        self.lost = None;
    }

    /// Whether an open MCP task whose start is recorded at `start` holds this goal's reminder.
    pub fn holds_mcp(&self, start: u64) -> bool {
        start >= self.mcp_from
    }

    pub fn observed_reply_end(&self, generation: u64, prompt: u64) -> Option<u64> {
        self.reply.filter(|(recorded, at, _)| *recorded == generation && *at == prompt).map(|(_, _, end)| end)
    }

    /// The reminder went, where the transcript ended at `end`.
    pub fn sent(&mut self, end: u64) {
        self.nudges = self.nudges.saturating_add(1);
        self.total = self.total.saturating_add(1);
        self.sent = Some(end);
        self.reply = None;
        self.hold = None;
        self.background = None;
        self.mcp_wait = None;
        self.lost = None;
        self.floor.get_or_insert(end);
    }

    /// The reminder was typed and could not be entered.
    pub fn failed(&mut self) {
        self.status = Status::Paused(Paused::Failed);
        self.hold = None;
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
            Status::Paused(Paused::User) => Some("you took over".into()),
            Status::Paused(Paused::Limit) => Some("the limit of reminders in a row was reached".into()),
            Status::Paused(Paused::Blocked(why)) if why.is_empty() => Some("Claude said it is blocked".into()),
            Status::Paused(Paused::Blocked(why)) => Some(format!("Claude: {why}")),
            Status::Paused(Paused::Restored) => Some("not resumed since this session was opened".into()),
            Status::Paused(Paused::Failed) => Some("the reminder could not be sent".into()),
            Status::Paused(Paused::Lost) if self.sent.is_some() => {
                Some("the last reminder started no turn that ended".into())
            }
            Status::Paused(Paused::Lost) => Some("the last turn has no end on record".into()),
            Status::Paused(Paused::History) => {
                Some("the last reminder's turn could not be verified in recent history".into())
            }
            Status::Paused(Paused::Agents) => Some("a subagent is still running: resume when it has reported".into()),
            Status::Paused(Paused::Mcp) => {
                Some("an MCP background task has not reported; Resume skips the tasks still open".into())
            }
            Status::Paused(Paused::Total) => Some("the limit of reminders across handovers was reached".into()),
        }
    }

    /// One look at the tab. Order: the session, the user's own message, the turn's end, what
    /// Claude said, the limit, then what holds a send back.
    pub fn step(&mut self, facts: &Facts<'_>, now: Instant) -> Step {
        let before = (self.status.clone(), self.hold, self.nudges);
        let step = self.decide(facts, now);
        if step == Step::Wait && before != (self.status.clone(), self.hold, self.nudges) { Step::Changed } else { step }
    }

    fn decide(&mut self, f: &Facts<'_>, now: Instant) -> Step {
        if f.carrying {
            self.lost = None;
            self.hold = Some("waiting for the handover");
            return Step::Wait;
        }
        match f.session {
            Some(session) if !session.eq_ignore_ascii_case(&self.session) => return Step::Gone,
            Some(_) if f.loaded => {}
            _ => {
                self.lost = None;
                return Step::Wait;
            }
        }
        if !self.active() {
            self.hold = None;
            return Step::Wait;
        }
        // The user's own message always wins, whatever else is true.
        if self.floor.is_some_and(|floor| f.user_prompt.is_some_and(|at| at >= floor)) {
            self.pause();
            return Step::Wait;
        }
        self.hold = None;
        let mcp: BTreeSet<&str> = f.mcp.iter().filter(|(_, at)| self.holds_mcp(*at)).map(|(id, _)| *id).collect();
        if mcp.is_empty() {
            self.mcp_wait = None;
        } else if let Some((previous, since)) = &mut self.mcp_wait
            && !previous.iter().map(String::as_str).eq(mcp.iter().copied())
        {
            *previous = mcp.iter().map(|id| (*id).to_owned()).collect();
            *since = now;
        }
        if let (Some(sent), Some(prompt), Some(end)) = (self.sent, f.nudge_prompt, f.reminder_end)
            && sent <= prompt
            && prompt < end
        {
            self.reply = Some((f.generation, prompt, end));
        }
        if let Some((end, signal)) = &f.earlier_signal
            && self.sent.is_some_and(|sent| f.nudge_prompt.is_some_and(|prompt| sent <= prompt && prompt < *end))
        {
            self.accept_signal(signal, *end, true);
            if !self.active() {
                return Step::Wait;
            }
        }
        if let Status::Waiting(end) = self.status {
            if f.wake.is_none_or(|at| at <= end) {
                return Step::Wait;
            }
            self.status = Status::Active;
            // Never apply the answer that put us to sleep again, even after a local command.
            self.floor = Some(end.saturating_add(1).max(self.floor.unwrap_or(0)));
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
        let Some(end) = ended else {
            if self.floor.is_none() && !f.handover_started {
                self.hold = Some("waiting for the handover's first message");
                self.lost = None;
                return Step::Wait;
            }
            // Missing or interrupted turn, before or after the first reminder.
            if f.idle {
                if self.sent.is_some() && f.reminder_history_unknown {
                    self.status = Status::Paused(Paused::History);
                    return Step::Wait;
                }
                self.hold = Some(WAIT_RECORD);
                let since = *self.lost.get_or_insert(now);
                if now.saturating_duration_since(since) >= RECORD_WAIT {
                    self.status = Status::Paused(Paused::Lost);
                    self.hold = None;
                }
            } else {
                self.lost = None;
            }
            return Step::Wait;
        };
        self.lost = None;
        if self.floor.is_none() {
            // After a handover: its first turn has ended; the user's messages count from here.
            self.floor = Some(end);
        }
        if let Some(signal) = &f.signal {
            self.accept_signal(signal, end, f.reminder_answer);
            return Step::Wait;
        }
        if self.nudges >= f.limit.max(1) {
            self.status = Status::Paused(Paused::Limit);
            return Step::Wait;
        }
        if self.total >= u16::from(f.limit.max(1)) * TOTAL_FACTOR {
            self.status = Status::Paused(Paused::Total);
            return Step::Wait;
        }
        if !mcp.is_empty() {
            let (_, since) = self.mcp_wait.get_or_insert_with(|| (mcp.into_iter().map(str::to_owned).collect(), now));
            if now.saturating_duration_since(*since) >= BACKGROUND_WAIT {
                self.status = Status::Paused(Paused::Mcp);
            } else {
                self.hold = Some(WAIT_MCP);
            }
            return Step::Wait;
        }
        if f.background || f.agents {
            let since = self.background.filter(|(at, _)| *at == end).map_or(now, |(_, since)| since);
            self.background = Some((end, since));
            if now.saturating_duration_since(since) < BACKGROUND_WAIT {
                self.hold = Some(WAIT_BACKGROUND);
                return Step::Wait;
            }
            if f.agents {
                self.status = Status::Paused(Paused::Agents);
                return Step::Wait;
            }
        } else {
            self.background = None;
        }
        if let Some(hold) = f.hold {
            self.hold = Some(hold);
            return Step::Wait;
        }
        Step::Send
    }

    fn accept_signal(&mut self, signal: &Signal, end: u64, reminder_answer: bool) {
        self.status = match signal {
            Signal::Met => Status::Met,
            Signal::Blocked(why) => Status::Paused(Paused::Blocked(why.clone())),
            Signal::Waiting => {
                if self.sent.take().is_some() && reminder_answer {
                    self.nudges = self.nudges.saturating_sub(1);
                }
                Status::Waiting(end)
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
        Facts { session: Some(S), loaded: true, limit: 5, ..Facts::default() }
    }

    fn goal() -> Goal {
        Goal::new("Make the tile cache tests pass", S, 100).unwrap()
    }

    /// A turn ends at `end`, the gate is free: the reminder goes and is recorded at `end + 1`.
    fn round(goal: &mut Goal, f: &mut Facts<'_>, end: u64, now: Instant) -> Step {
        f.ended = Some(end);
        let step = goal.step(f, now);
        if step == Step::Send {
            goal.sent(end + 1);
            f.nudge_prompt = Some(end + 1);
            f.ended = None;
        }
        step
    }

    #[test]
    fn the_goal_is_one_clean_line_and_the_reminder_names_it_and_the_three_signals() {
        assert_eq!(clean("  Ship\n the\tfix \u{7} now  ").as_deref(), Some("Ship the fix now"));
        assert_eq!(clean(" \n\t "), None);
        assert_eq!(clean(&"word ".repeat(200)).unwrap().chars().count(), MAX_CHARS - 1, "cut, without the space");
        let text = nudge("Ship the fix");
        assert_eq!(
            text,
            "Continue toward the goal: Ship the fix. When it is met, start a line with GOAL MET. If you are blocked \
             or need me, start a line with GOAL BLOCKED and say why. If you are only waiting for background work or \
             someone else, start a line with GOAL WAITING."
        );
        assert!(!text.contains('\n'));
        assert!(nudge("Is it done?").starts_with("Continue toward the goal: Is it done? When"));
        assert!(is_nudge(&text) && is_nudge_for(&text, "Ship the fix") && !is_nudge_for(&text, "Ship"));
        assert!(is_nudge_for(&text.replace(" When", "\n  When"), " Ship the fix "), "spacing aside");
        assert!(!is_nudge("Continue toward the goal: mine, typed by hand"));
        assert!(!is_nudge("Please continue."));
        assert!(is_nudge(&format!("{NUDGE_HEAD}Old goal. {OLD_TAIL}")), "older reminders are still Switch's");
    }

    #[test]
    fn goal_met_counts_at_the_start_of_a_line_whatever_the_markdown() {
        for text in [
            "GOAL MET",
            "GOAL MET.",
            "GOAL MET — all 41 tests pass",
            "**GOAL MET**",
            "**GOAL MET.** All tests pass.",
            "## GOAL MET",
            "- GOAL MET: everything is in.",
            "**GOAL MET** All 41 tests pass.",
            "GOAL MET ✔",
            "GOAL MET 🎯 shipped",
            "- The suite is green.\n    GOAL MET",
            "1. Done\n\n    **GOAL MET**",
            "1. GOAL MET",
            "✅ GOAL MET — the suite is green",
            "All 41 tests pass now.\n\n`GOAL MET`\n",
            "  GOAL  MET!",
            "_GOAL MET_ (see the log above)",
        ] {
            assert_eq!(signal(text), Some(Signal::Met), "{text}");
        }
    }

    #[test]
    fn quoting_the_instruction_back_or_writing_about_the_phrase_ends_nothing() {
        for text in [
            "I will say GOAL MET when the tests pass.",
            "When it is met, start a line with GOAL MET. Understood.",
            "> GOAL MET",
            "> When it is met, start a line with\n> GOAL MET",
            "```\nGOAL MET\n```",
            "~~~text\nGOAL BLOCKED: no\n~~~",
            "    GOAL MET",
            "\"GOAL MET\" is what I will write at the end.",
            "GOAL MET is not reached yet: two tests fail.",
            "GOAL MET?",
            "GOAL METRICS are in the table.",
            "Goal met.",
            "goal met",
            "NOT GOAL MET",
            "GOAL BLOCKEDX",
            "- GOAL BLOCKED if I need you",
            "GOAL BLOCKED and say why",
            "GOAL BLOCKED?",
            "GOAL BLOCKED when something is missing",
            "- **GOAL MET** when the tests pass\n- **GOAL BLOCKED** if I need you",
            "- **GOAL MET** — when the tests pass",
            "GOAL MET: when everything passes",
            "GOAL MET (when all tests pass)",
            "`GOAL MET` would end the reminders",
            "**GOAL MET** means done",
            "**GOAL WAITING** will release us",
            "- `GOAL WAITING` to pause",
            "GOAL WAITING at the beginning of a line",
            "GOAL WAITING as a status",
            "> GOAL WAITING",
            "\"GOAL WAITING\"",
            "```\nGOAL WAITING\n```",
            "GOAL WAITING: ?",
            "GOAL WAITINGROOM",
            "Some text.\n\n    GOAL BLOCKED: no",
            "The line `GOAL BLOCKED` would stop the reminders.",
            "",
        ] {
            assert_eq!(signal(text), None, "{text}");
        }
    }

    #[test]
    fn goal_blocked_carries_its_reason_and_the_last_phrase_of_an_answer_wins() {
        let blocked = |why: &str| Some(Signal::Blocked(why.into()));
        assert_eq!(signal("GOAL BLOCKED: the API key is missing."), blocked("the API key is missing"));
        assert_eq!(signal("**GOAL BLOCKED** — I need the staging password"), blocked("I need the staging password"));
        assert_eq!(signal("GOAL BLOCKED because the build needs network"), blocked("the build needs network"));
        assert_eq!(signal("GOAL BLOCKED\n\nWhich of the two designs do you want?"), blocked(""));
        assert_eq!(
            signal("GOAL BLOCKED\nWhich of the two designs do you want?"),
            blocked("Which of the two designs do you want?")
        );
        assert_eq!(signal("### GOAL BLOCKED"), blocked(""));
        assert_eq!(signal("GOAL BLOCKED on the fixture server"), blocked("on the fixture server"));
        assert_eq!(signal("GOAL BLOCKED by a missing key"), blocked("by a missing key"));
        assert_eq!(signal("**GOAL BLOCKED** I need the password"), blocked("I need the password"));
        assert_eq!(signal("GOAL BLOCKED."), blocked(""));
        for (line, why) in [
            ("GOAL BLOCKED (need the staging password)", "(need the staging password)"),
            ("GOAL BLOCKED; I need a choice", "I need a choice"),
            ("GOAL BLOCKED I need you to choose", "I need you to choose"),
            ("GOAL BLOCKED due to networking", "due to networking"),
            ("GOAL BLOCKED until access returns", "until access returns"),
            ("GOAL BLOCKED waiting for access", "waiting for access"),
            ("GOAL BLOCKED pending approval", "pending approval"),
        ] {
            assert_eq!(signal(line), blocked(why), "{line}");
        }
        let long = format!("GOAL BLOCKED: {}", "x".repeat(400));
        let Some(Signal::Blocked(why)) = signal(&long) else { panic!("blocked") };
        assert_eq!(why.chars().count(), REASON_CHARS + 1, "cut, with an ellipsis");
        // The same phrase twice: the last line wins.
        assert_eq!(signal("GOAL BLOCKED: no key\n\nStill no key.\n\nGOAL BLOCKED: no vault"), blocked("no vault"));
        // Two different phrases say nothing, even a change of mind in one answer: the next
        // reminder asks again (a missed signal costs a reminder, a wrong MET the goal).
        for text in [
            "GOAL BLOCKED: no key\n\nFound it in the vault.\n\nGOAL MET",
            "GOAL MET\n\nWait, one test is flaky.\n\nGOAL BLOCKED: flaky test",
            "GOAL BLOCKED: no key\n\n**GOAL WAITING** — a teammate is fetching it",
        ] {
            assert_eq!(signal(text), None, "{text}");
        }
        assert_eq!(signal("GOAL WAITING for the build"), Some(Signal::Waiting));
    }

    #[test]
    fn punctuation_distinguishes_a_reason_from_a_sentence_about_the_phrase() {
        for (line, why) in [
            ("GOAL BLOCKED: not able to push, no credentials", "not able to push, no credentials"),
            ("GOAL BLOCKED: To continue I need the API key", "To continue I need the API key"),
            ("GOAL BLOCKED — at this point I need your decision", "at this point I need your decision"),
        ] {
            assert_eq!(signal(line), Some(Signal::Blocked(why.into())));
        }
        for line in [
            "GOAL MET. Not committed, as you asked.",
            "GOAL MET — as of commit abc all 41 pass",
            "GOAL MET! If you want details",
        ] {
            assert_eq!(signal(line), Some(Signal::Met), "{line}");
        }
        for line in [
            "GOAL WAITING — once the build finishes I'll verify",
            "GOAL WAITING: will resume when the notification arrives",
        ] {
            assert_eq!(signal(line), Some(Signal::Waiting), "{line}");
        }
        for line in ["GOAL MET: once the tests pass", "GOAL WAITING once this is in the background"] {
            assert_eq!(signal(line), None, "{line}");
        }
    }

    #[test]
    fn neighboring_different_statuses_tables_and_status_descriptions_are_not_answers() {
        for text in [
            "- **GOAL MET** — the goal is reached\n- **GOAL BLOCKED** — blocked or need you\n- **GOAL WAITING** — only waiting for background work",
            "1. GOAL MET — done\n\n2. GOAL WAITING — will resume",
            "GOAL BLOCKED: no key\n**GOAL WAITING** — a teammate is fetching it",
            "GOAL BLOCKED should be used when needed\nGOAL WAITING: only waiting",
            "| GOAL WAITING | background work |",
            "**GOAL MET** criteria:",
            "GOAL WAITING isn't appropriate here",
            "GOAL WAITING isn’t appropriate here",
        ] {
            assert_eq!(signal(text), None, "{text}");
        }
        for word in
            ["should", "can", "could", "was", "are", "isn't", "doesn't", "does", "may", "must", "vs", "criteria"]
        {
            assert_eq!(signal(&format!("**GOAL BLOCKED** {word} be used when in doubt")), None, "{word}");
        }
        assert_eq!(
            signal("GOAL BLOCKED need a key\nGOAL BLOCKED couldn’t read staging"),
            Some(Signal::Blocked("couldn’t read staging".into()))
        );
        assert_eq!(
            signal("GOAL MET\n\nAn example:\n- GOAL BLOCKED — blocked\n- GOAL WAITING — waiting"),
            None,
            "other phrases named after it make the whole text a restatement"
        );
        assert_eq!(
            signal("> start a line with GOAL MET or GOAL BLOCKED\n\n```\nGOAL WAITING\n```\n\nGOAL BLOCKED: no key"),
            Some(Signal::Blocked("no key".into())),
            "block quotes and code blocks name nothing"
        );
    }

    #[test]
    fn restatements_of_the_three_phrases_say_nothing_in_any_layout() {
        for text in [
            "GOAL MET / GOAL BLOCKED / GOAL WAITING",
            "**GOAL MET**, **GOAL BLOCKED** or **GOAL WAITING** as needed",
            "GOAL MET (when all tests pass), else GOAL BLOCKED",
            "1. **GOAL MET**\n   when everything passes\n2. **GOAL BLOCKED**\n   if I need you\n3. **GOAL WAITING**\n   \
             while background work runs",
            "**GOAL MET** — reached\n\n**GOAL BLOCKED** — need you\n\n**GOAL WAITING** — only waiting for background \
             work",
            "- **GOAL MET** — when the tests pass\n- **GOAL BLOCKED** — if I need you",
            "- **GOAL BLOCKED** — if I need you\n\nSome words between.\n\n- **GOAL MET** — when the tests pass",
            "| Status | Use |\n|---|---|\n| GOAL MET | done |\n\nGOAL BLOCKED: need you",
            "GOAL MET\n\nI won't write `GOAL BLOCKED` this time.",
            "| GOAL WAITING | background work |",
            "GOAL MET?",
            "GOAL MET means done",
            "`GOAL MET` would end the reminders",
            "GOAL BLOCKED should be used when something is missing",
            "`GOAL MET` ends the reminders",
            "GOAL MET all done, it seems",
            // MET has no exception: another phrase anywhere makes it a restatement.
            "I would write GOAL BLOCKED if I were stuck.\n\nGOAL MET",
            // The line that would count names another phrase.
            "GOAL BLOCKED: I can't reach GOAL MET without the key",
            "I say GOAL MET once done.\n\nGOAL BLOCKED: no key, or GOAL WAITING",
        ] {
            assert_eq!(signal(text), None, "{text}");
        }
        // A pause on a line of its own after a sentence naming another phrase still counts.
        assert_eq!(
            signal("I will say GOAL MET when it is done.\n\nGOAL BLOCKED: the server needs a password."),
            Some(Signal::Blocked("the server needs a password".into()))
        );
        assert_eq!(
            signal("I'll write GOAL MET or GOAL BLOCKED later.\n\n**GOAL WAITING** — the build runs"),
            Some(Signal::Waiting)
        );
    }

    #[test]
    fn a_single_phrase_with_a_reason_counts() {
        let blocked = |why: &str| Some(Signal::Blocked(why.into()));
        for (text, why) in [
            ("GOAL BLOCKED: would need admin rights to push", "would need admin rights to push"),
            (
                "GOAL BLOCKED — if you can share the staging password I'll finish",
                "if you can share the staging password I'll finish",
            ),
            ("GOAL BLOCKED: not able to push, no credentials", "not able to push, no credentials"),
            ("GOAL BLOCKED (need the staging password)", "(need the staging password)"),
            ("GOAL BLOCKED; I need the staging password", "I need the staging password"),
            ("GOAL BLOCKED I need you to choose", "I need you to choose"),
            ("GOAL BLOCKED due to a missing key", "due to a missing key"),
            ("GOAL BLOCKED: To continue I need the API key", "To continue I need the API key"),
            // A single-phrase conditional reads as blocked: a pause the user resumes in one
            // click is cheaper than reminders that keep coming.
            ("GOAL BLOCKED (if I need you)", "(if I need you)"),
            ("GOAL BLOCKED: if I need you", "if I need you"),
            ("- **GOAL BLOCKED** — if I need you", "if I need you"),
            ("GOAL BLOCKED — WOULD be used if I needed help", "WOULD be used if I needed help"),
        ] {
            assert_eq!(signal(text), blocked(why), "{text}");
        }
        for text in [
            "GOAL MET — all 41 tests pass",
            "**GOAL MET** All tests pass",
            "GOAL MET. Not committed, as you asked.",
            "GOAL MET — as of commit abc all 41 pass",
            "✅ GOAL MET",
            "- Ran the suite.\n  - All 41 pass.\n    GOAL MET",
            "1. Fixed the cache.\n   GOAL MET",
            "GOAL MET 41/41",
        ] {
            assert_eq!(signal(text), Some(Signal::Met), "{text}");
        }
        for text in [
            "GOAL WAITING — once the build finishes I'll verify",
            "GOAL WAITING: will resume when the notification arrives",
            "GOAL WAITING: WHEN the work is in the background",
            "GOAL WAITING for the build",
        ] {
            assert_eq!(signal(text), Some(Signal::Waiting), "{text}");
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
        let mut g = Goal::new("Port the parser", S, 0).unwrap();
        let mut f = facts();
        f.empty = true;
        assert_eq!(g.step(&f, now), Step::Send);
        // After a handover the new session's own first message is still on its way.
        let mut carried = goal().carried(T).unwrap();
        f.session = Some(T);
        f.idle = true;
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!(carried.step(&f, now + RECORD_WAIT * 2), Step::Wait);
        assert_eq!(carried.hold, Some("waiting for the handover's first message"));
        f.empty = false;
        f.handover_started = true;
        assert_eq!(carried.step(&f, now + RECORD_WAIT * 2), Step::Changed);
        assert_eq!(carried.hold, Some(WAIT_RECORD));
        carried.step(&f, now + RECORD_WAIT * 3);
        assert_eq!(carried.status, Status::Paused(Paused::Lost));
    }

    #[test]
    fn it_stops_by_itself_on_met_on_blocked_and_at_the_limit() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.label(5).as_str()), (Status::Met, "Goal met"));
        assert_eq!(g.step(&f, now), Step::Wait, "nothing more");

        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Blocked("no key".into()));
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
        g.resume(901);
        assert_eq!((g.nudges, g.step(&f, now)), (0, Step::Send), "Resume starts the count again");
    }

    #[test]
    fn met_or_blocked_is_read_before_the_limit_and_even_before_the_first_reminder() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.limit = 1;
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Met);
        g.step(&f, now);
        assert_eq!(g.status, Status::Met, "not 'paused at the limit'");
        // A handover told the new chat the phrases: its first turn may already use them.
        let mut carried = goal().carried(T).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(40);
        f.signal = Some(Signal::Blocked(String::new()));
        carried.step(&f, now);
        assert_eq!(carried.status, Status::Paused(Paused::Blocked(String::new())));
    }

    #[test]
    fn the_users_own_message_pauses_it_and_resume_is_one_call() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        // Recorded before the goal was set: not judged.
        f.user_prompt = Some(99);
        assert_eq!(g.step(&f, now), Step::Wait);
        f.user_prompt = Some(180);
        f.ended = Some(400);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::User));
        assert_eq!(g.step(&f, now), Step::Wait, "paused: a turn end sends nothing");
        // Resume judges from here on: the message that paused it does not pause it again.
        g.resume(401);
        assert_eq!(g.judged_from(), Some(401));
        f.user_prompt = None;
        assert_eq!((g.nudges, g.step(&f, now)), (0, Step::Send));
        // Stop or Pause is the same pause; it does nothing to a goal that is not running.
        assert!(g.pause() && !g.pause());
    }

    #[test]
    fn nothing_is_sent_while_the_gate_holds_and_background_work_holds_for_a_bounded_time() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.hold = Some("waiting for your answer to Claude's question");
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.state_note().as_deref(), Some("waiting for your answer to Claude's question"));
        assert_eq!(g.step(&f, now), Step::Wait, "still held, nothing new to draw");
        f.hold = None;
        f.background = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_BACKGROUND));
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT - Duration::from_secs(1)), Step::Wait);
        // Work that never reports (a server left running) does not hold the goal for good.
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT), Step::Send);
        // The wait is per turn end: a new end starts it again.
        f.ended = Some(500);
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_BACKGROUND));
        f.background = false;
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT), Step::Send);
        assert_eq!(g.nudges, 0, "only `sent` counts");
    }

    #[test]
    fn a_running_agent_after_the_wait_pauses_instead_of_typing_under_its_permission_prompt() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.background = true;
        f.agents = true;
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Agents));
        assert!(g.state_note().unwrap().starts_with("a subagent is still running"));
    }

    #[test]
    fn a_reminder_with_no_turn_end_on_record_pauses_after_the_input_rested_idle_for_a_minute() {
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
        assert_eq!(g.step(&f, now + RECORD_WAIT * 2), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Lost));
        // Recorded but cut off with no end (Esc in the terminal) is the same.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.idle = true;
        g.step(&f, now);
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Lost));
    }

    #[test]
    fn an_idle_incomplete_turn_before_the_first_reminder_also_has_a_bounded_hold() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(g.step(&f, now + RECORD_WAIT * 10), Step::Wait, "a running turn is not a lost one");
        f.idle = true;
        assert_eq!(g.step(&f, now + RECORD_WAIT * 20), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_RECORD));
        assert_eq!(g.step(&f, now + RECORD_WAIT * 21), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Lost));
        assert_eq!(g.state_note().as_deref(), Some("the last turn has no end on record"));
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
            f.signal = Some(Signal::Waiting);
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

    #[test]
    fn a_delivery_does_not_override_the_reminders_met_or_blocked_answer() {
        let now = Instant::now();
        for (signal, status) in [
            (Signal::Met, Status::Met),
            (Signal::Blocked("need access".into()), Status::Paused(Paused::Blocked("need access".into()))),
        ] {
            let (mut g, mut f) = (goal(), facts());
            assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
            f.earlier_signal = Some((200, signal));
            f.wake = Some(250);
            f.ended = Some(300);
            assert_eq!(g.step(&f, now), Step::Changed);
            assert_eq!(g.status, status);
        }
    }

    #[test]
    fn open_mcp_tasks_time_out_across_turns_without_sending_and_release_when_all_report() {
        let now = Instant::now();
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("a", 120)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP));
        f.ended = Some(200);
        assert_eq!(g.step(&f, now + BACKGROUND_WAIT), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Mcp));
        assert_eq!(g.total, 0);
        g.resume(201);
        assert_eq!(g.step(&f, now), Step::Send, "Resume skips the task still open");
        f.mcp = &[("a", 120), ("b", 210)];
        assert_eq!(g.step(&f, now), Step::Changed, "a task started after Resume holds it");
        f.mcp = &[("a", 120)];
        assert_eq!(g.step(&f, now), Step::Send);
    }

    #[test]
    fn only_mcp_tasks_started_since_the_goal_was_set_or_resumed_hold_it() {
        let now = Instant::now();
        // A task started before the goal (say before a `/resume`) that never reports: no wait.
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("old", 40), ("set-at-the-floor", 100)];
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!(g.hold, Some(WAIT_MCP), "a task recorded at the floor is the goal's");
        f.mcp = &[("old", 40)];
        assert_eq!(g.step(&f, now), Step::Send);
        // Any Resume skips what is still open then, not only a resume from an MCP pause; one
        // Resume of a goal read back after a restart is enough.
        let mut g = Goal::restored("Make the tile cache tests pass", S).unwrap();
        g.resume(500);
        f.ended = Some(600);
        f.mcp = &[("before-resume", 480)];
        assert_eq!(g.step(&f, now), Step::Send);
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("k", 120)];
        g.pause();
        g.resume(160);
        assert_eq!(g.step(&f, now), Step::Send, "Resume after the user's pause");
        // A handover's new session: every task in it is the goal's.
        let mut carried = goal().carried(T).unwrap();
        let mut f = facts();
        f.session = Some(T);
        f.ended = Some(60);
        f.mcp = &[("new", 0)];
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!(carried.hold, Some(WAIT_MCP));
        // A wake from WAITING moves the floor for answers, not the MCP start point.
        let (mut g, mut f) = (goal(), facts());
        assert_eq!(round(&mut g, &mut f, 150, now), Step::Send);
        f.ended = Some(300);
        f.signal = Some(Signal::Waiting);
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
    fn mcp_hold_restarts_when_a_task_starts_or_reports_even_during_another_turn() {
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        let (mut g, mut f) = (goal(), facts());
        f.ended = Some(150);
        f.mcp = &[("a", 110)];
        g.step(&f, now);
        f.ended = None;
        f.mcp = &[("b", 160), ("a", 110)];
        g.step(&f, now + minute * 8);
        f.ended = Some(200);
        f.mcp = &[("b", 160)];
        g.step(&f, now + minute * 9);
        assert_eq!(g.step(&f, now + minute * 10), Step::Wait);
        assert_eq!(g.hold, Some(WAIT_MCP));
        assert_eq!(g.step(&f, now + minute * 19), Step::Changed);
        assert_eq!(g.status, Status::Paused(Paused::Mcp));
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
                g = g.carried(session).unwrap();
                f = Facts { session: Some(session), loaded: true, limit: 2, ..Facts::default() };
                if session == S {
                    sessions.next();
                }
            }
            end += 100;
            assert_eq!(round(&mut g, &mut f, end, now), Step::Send, "reminder {sent}");
            assert_eq!(g.total, sent);
        }
        let session = if g.session == S { T } else { S };
        let mut g = g.carried(session).unwrap();
        let mut f = Facts { session: Some(session), loaded: true, limit: 2, ..Facts::default() };
        f.ended = Some(end + 100);
        assert_eq!(g.step(&f, now), Step::Changed);
        assert_eq!((g.status.clone(), g.label(2).as_str()), (Status::Paused(Paused::Total), "Goal paused · 6 in all"));
        g.resume(end + 101);
        assert_eq!((g.total, g.step(&f, now)), (0, Step::Send));
    }

    #[test]
    fn answers_are_read_from_where_the_goal_was_set_or_resumed() {
        let mut g = goal();
        assert_eq!(g.answers_from(), Some(100));
        g.resume(700);
        assert_eq!(g.answers_from(), Some(700));
        assert_eq!(g.carried(T).unwrap().answers_from(), None, "a handover's first turn knows the phrases");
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
        let mut carried = g.carried(T).unwrap();
        assert_eq!((carried.session.as_str(), carried.nudges, carried.active()), (T, 0, true));
        f.carrying = false;
        // The handover is the new session's first prompt: it does not count as the user taking over.
        f.user_prompt = Some(0);
        f.ended = None;
        f.handover_started = true;
        assert_eq!(carried.step(&f, now), Step::Wait, "the handover's first turn runs");
        f.ended = Some(60);
        assert_eq!(carried.step(&f, now), Step::Send);
        carried.sent(61);
        f.nudge_prompt = Some(61);
        f.user_prompt = Some(70);
        assert_eq!(carried.step(&f, now), Step::Changed);
        assert_eq!(carried.status, Status::Paused(Paused::User), "a message after that turn does");
        // A paused goal is carried paused; a met one is not carried.
        assert_eq!(carried.carried(S).unwrap().status, Status::Paused(Paused::User));
        g.status = Status::Met;
        assert!(g.carried(T).is_none());
    }

    #[test]
    fn a_goal_read_back_after_a_restart_is_paused_until_resumed() {
        let now = Instant::now();
        let mut g = Goal::restored("Make the tile cache tests pass", S).unwrap();
        let mut f = facts();
        f.ended = Some(700);
        assert_eq!(g.step(&f, now), Step::Wait);
        assert_eq!((g.status.clone(), g.label(5).as_str()), (Status::Paused(Paused::Restored), "Goal paused"));
        g.resume(701);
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
        assert!(section.contains("GOAL MET") && section.contains("GOAL BLOCKED"));
    }
}
