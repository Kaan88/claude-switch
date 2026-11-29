//! A goal Claude Switch keeps for a session: its text, the reminder Switch sends after a turn has
//! ended, the two phrases Claude ends it with, and the rules for when a reminder may go.
//!
//! Nothing here reads a file or writes to a terminal. The window gathers the [`Facts`] from the
//! transcript and its send gate, [`Goal::step`] decides, and the window sends. Claude Code's own
//! `/goal` and its hooks are never used.

use std::time::{Duration, Instant};

/// The longest goal kept, in characters. It is one line: the reminder is typed on the CLI's input.
pub const MAX_CHARS: usize = 400;
/// Reminders in a row before the goal pauses by itself (Settings › Chat).
pub const DEFAULT_NUDGES: u8 = 5;
pub const MAX_NUDGES: u8 = 50;
/// How long background work (subagents, background shells) holds a reminder back after a turn
/// ended. Claude Code starts a turn by itself when such work reports; work that never ends (a
/// server left running) must not hold the goal for good.
pub const BACKGROUND_WAIT: Duration = Duration::from_secs(600);
/// How long the CLI's input may rest idle after a reminder with no turn end on record for it
/// (the Enter was swallowed, or the turn was cut off) before the goal says so and pauses.
pub const RECORD_WAIT: Duration = Duration::from_secs(60);
/// Reminders in all since the goal was set or resumed, as a multiple of the limit in a row: a
/// handover starts the count in a row again, so without this a goal that is never met would be
/// handed on for ever.
pub const TOTAL_FACTOR: u16 = 3;

const NUDGE_HEAD: &str = "Continue toward the goal: ";
const NUDGE_TAIL: &str = "When it is met, start a line with GOAL MET. If you are blocked or need me, start a line \
     with GOAL BLOCKED and say why.";
const MET: &str = "GOAL MET";
const BLOCKED: &str = "GOAL BLOCKED";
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

/// The reminder sent after a turn: one short line naming the goal and the two ways to end it.
pub fn nudge(goal: &str) -> String {
    let goal = goal.trim();
    let stop = if goal.ends_with(['.', '!', '?', ':', ';']) { "" } else { "." };
    format!("{NUDGE_HEAD}{goal}{stop} {NUDGE_TAIL}")
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `prompt` is a reminder Switch sent, for any goal (a handover leaves them out of the
/// user's prompts).
pub fn is_nudge(prompt: &str) -> bool {
    let text = squash(prompt);
    text.starts_with(NUDGE_HEAD) && text.ends_with(&squash(NUDGE_TAIL))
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
}

/// The last GOAL MET or GOAL BLOCKED of an answer. The phrase counts only in capitals at the
/// start of a line, Markdown marks aside (`**GOAL MET**`, `## GOAL MET`, `- GOAL MET.`, `✅ GOAL
/// MET`): never inside a sentence, a quotation, a block quote or a code block, so repeating the
/// instruction back ("I will say GOAL MET when…") ends nothing. What may follow the phrase is in
/// [`line_signal`].
pub fn signal(markdown: &str) -> Option<Signal> {
    let mut found = None;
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
        let item = list_item(trimmed);
        list = item || indented && list;
        if indented && !list || trimmed.starts_with('>') {
            continue;
        }
        let Some((signal, rest)) = line_signal(trimmed) else { continue };
        found = Some(match signal {
            Signal::Met => Signal::Met,
            Signal::Blocked(_) => {
                let mut reason = reason(rest);
                if reason.is_empty()
                    && let Some(next) = lines.peek().map(|next| next.trim())
                    && !next.is_empty()
                    && line_signal(next).is_none()
                {
                    reason = self::reason(next);
                }
                Signal::Blocked(reason)
            }
        });
    }
    found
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

/// Words that make the line a sentence about the phrase ("GOAL MET when the tests pass").
const ABOUT: [&str; 8] = ["if", "when", "once", "and", "or", "is", "not", "unless"];
/// Words a reason for GOAL BLOCKED may start with, with no punctuation before it.
const REASON: [&str; 3] = ["because", "by", "on"];

/// The phrase at the start of `line`, and what follows it on the line. After the phrase:
/// nothing; closing Markdown marks and then any text that is not a sentence about the phrase
/// (`**GOAL MET** All tests pass.`); for GOAL MET anything that is not a letter, a digit or a
/// question mark (`GOAL MET ✔`, `GOAL MET — done`); for GOAL BLOCKED only `:`, a dash, a full
/// stop, a comma, `!`, or a reason starting with "because", "by" or "on". So "GOAL MET is not
/// reached yet", "GOAL BLOCKED if I need you", "GOAL BLOCKED and say why" and either with a
/// question mark are not it.
fn line_signal(line: &str) -> Option<(Signal, &str)> {
    // A list number, then any marks that are neither letters nor quotation marks.
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let line = match line[digits..].strip_prefix(['.', ')']) {
        Some(rest) if digits > 0 => rest,
        _ => line,
    };
    let quote = |c: char| "\"'“”‘’«»<>".contains(c);
    let line = line.trim_start_matches(|c: char| !c.is_alphanumeric() && !quote(c));
    let after = |phrase: &str| {
        let mut words = phrase.split(' ');
        let rest = line.strip_prefix(words.next()?)?;
        let rest = rest.strip_prefix(|c: char| c.is_whitespace())?.trim_start();
        rest.strip_prefix(words.next()?)
    };
    let (blocked, rest) = match after(BLOCKED) {
        Some(rest) => (true, rest),
        None => (false, after(MET)?),
    };
    // A longer word (METRICS, BLOCKEDX) is something else.
    if rest.starts_with(char::is_alphanumeric) {
        return None;
    }
    let unmarked = rest.trim_start_matches(['*', '_', '`', '~']);
    let marks = unmarked.len() != rest.len();
    let tail = unmarked.trim_start();
    let word = tail.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("").to_lowercase();
    let wordy = tail.starts_with(char::is_alphanumeric);
    let about = tail.starts_with('?') || ABOUT.contains(&word.as_str());
    let stands = tail.is_empty()
        || marks && !about
        || if blocked {
            tail.starts_with([':', '—', '–', '-', '.', ',', '!']) || REASON.contains(&word.as_str())
        } else {
            !wordy && !about
        };
    stands.then(|| (if blocked { Signal::Blocked(String::new()) } else { Signal::Met }, rest))
}

/// The section a handover gets for a session with a goal: the new chat learns the goal and the
/// two phrases before the first reminder.
pub fn handover_section(goal: &str) -> String {
    format!(
        "## Goal kept by Claude Switch\n\n> {}\n\nClaude Switch carries this goal into the new chat and, after a \
         turn has ended, asks to continue toward it. {NUDGE_TAIL}\n",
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
    /// A reminder was typed but could not be entered; the composer says what to do.
    Failed,
    /// A reminder went, but no turn end was recorded for it while the input rested idle: the
    /// Enter was swallowed, or the turn was cut off.
    Lost,
    /// A subagent still ran when the wait for background work was over: nothing is typed while
    /// an agent may ask for permission.
    Agents,
    /// The limit of reminders in all, across handovers, was reached.
    Total,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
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
    /// The turn end background work was first seen to hold a reminder for, and when.
    background: Option<(u64, Instant)>,
    /// Since when the input has rested idle with no turn end on record for the last reminder.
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
    /// The newest prompt of the main session at or past [`Goal::judged_from`] that the user sent
    /// (not a reminder, not a slash command).
    pub user_prompt: Option<u64>,
    /// The newest recorded reminder for this goal.
    pub nudge_prompt: Option<u64>,
    /// The main session's turn has ended with nothing pending: the offset of its end.
    pub ended: Option<u64>,
    /// The session has no record at all yet: a new chat nothing was sent in.
    pub empty: bool,
    /// What Claude's answers of the turn that ended say about the goal.
    pub signal: Option<Signal>,
    /// Subagents or background shells of the session still run.
    pub background: bool,
    /// The terminal's agent list shows a subagent running.
    pub agents: bool,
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
            background: None,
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
            status: self.status.clone(),
            nudges: 0,
            total: self.total,
            hold: None,
            floor: None,
            sent: None,
            background: None,
            lost: None,
        })
    }

    pub fn active(&self) -> bool {
        self.status == Status::Active
    }

    /// The offset from which the window looks for prompts; `None` when it need not look.
    pub fn judged_from(&self) -> Option<u64> {
        match (self.floor, self.sent) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The offset from which Claude's answers are read for GOAL MET and GOAL BLOCKED: what was
    /// said before the goal was set or resumed is not about it. `None` after a handover, whose
    /// first turn already knows the phrases.
    pub fn answers_from(&self) -> Option<u64> {
        self.floor
    }

    /// A reminder is on its way or its turn has not ended on record.
    pub fn awaits_turn(&self) -> bool {
        self.active() && self.sent.is_some()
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
    /// counter at nought. Also takes a met goal up again.
    pub fn resume(&mut self, end: u64) {
        self.status = Status::Active;
        self.nudges = 0;
        self.total = 0;
        self.hold = None;
        self.floor = Some(end);
        self.sent = None;
        self.background = None;
        self.lost = None;
    }

    /// The reminder went, where the transcript ended at `end`.
    pub fn sent(&mut self, end: u64) {
        self.nudges = self.nudges.saturating_add(1);
        self.total = self.total.saturating_add(1);
        self.sent = Some(end);
        self.hold = None;
        self.background = None;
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
            Status::Met => Some("Claude said the goal is met".into()),
            Status::Paused(Paused::User) => Some("you took over".into()),
            Status::Paused(Paused::Limit) => Some("the limit of reminders in a row was reached".into()),
            Status::Paused(Paused::Blocked(why)) if why.is_empty() => Some("Claude said it is blocked".into()),
            Status::Paused(Paused::Blocked(why)) => Some(format!("Claude: {why}")),
            Status::Paused(Paused::Restored) => Some("not resumed since this session was opened".into()),
            Status::Paused(Paused::Failed) => Some("the reminder could not be sent".into()),
            Status::Paused(Paused::Lost) => Some("the last reminder started no turn that ended".into()),
            Status::Paused(Paused::Agents) => Some("a subagent is still running: resume when it has reported".into()),
            Status::Paused(Paused::Total) => Some("the limit of reminders across handovers was reached".into()),
        }
    }

    /// One look at the tab. Order: the session, the user's own message, the turn's end, what
    /// Claude said, the limit, then what holds a send back.
    pub fn step(&mut self, facts: &Facts<'_>, now: Instant) -> Step {
        let before = (self.status.clone(), self.hold);
        let step = self.decide(facts, now);
        if step == Step::Wait && before != (self.status.clone(), self.hold) { Step::Changed } else { step }
    }

    fn decide(&mut self, f: &Facts<'_>, now: Instant) -> Step {
        if f.carrying {
            self.hold = Some("waiting for the handover");
            return Step::Wait;
        }
        match f.session {
            Some(session) if !session.eq_ignore_ascii_case(&self.session) => return Step::Gone,
            Some(_) if f.loaded => {}
            _ => return Step::Wait,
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
            // A reminder went and the input rests idle, yet no turn end is on record for it.
            if self.sent.is_some() && f.idle {
                let since = *self.lost.get_or_insert(now);
                if now.saturating_duration_since(since) >= RECORD_WAIT {
                    self.status = Status::Paused(Paused::Lost);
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
        match &f.signal {
            Some(Signal::Met) => {
                self.status = Status::Met;
                return Step::Wait;
            }
            Some(Signal::Blocked(why)) => {
                self.status = Status::Paused(Paused::Blocked(why.clone()));
                return Step::Wait;
            }
            None => {}
        }
        if self.nudges >= f.limit.max(1) {
            self.status = Status::Paused(Paused::Limit);
            return Step::Wait;
        }
        if self.total >= u16::from(f.limit.max(1)) * TOTAL_FACTOR {
            self.status = Status::Paused(Paused::Total);
            return Step::Wait;
        }
        if f.background {
            let since = match self.background {
                Some((at, since)) if at == end => since,
                _ => now,
            };
            self.background = Some((end, since));
            if now.saturating_duration_since(since) < BACKGROUND_WAIT {
                self.hold = Some(WAIT_BACKGROUND);
                return Step::Wait;
            }
            // A running agent may draw a permission prompt at any moment: nothing is typed.
            if f.agents {
                self.status = Status::Paused(Paused::Agents);
                return Step::Wait;
            }
        }
        if let Some(hold) = f.hold {
            self.hold = Some(hold);
            return Step::Wait;
        }
        Step::Send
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
    fn the_goal_is_one_clean_line_and_the_reminder_names_it_and_the_two_ways_out() {
        assert_eq!(clean("  Ship\n the\tfix \u{7} now  ").as_deref(), Some("Ship the fix now"));
        assert_eq!(clean(" \n\t "), None);
        assert_eq!(clean(&"word ".repeat(200)).unwrap().chars().count(), MAX_CHARS - 1, "cut, without the space");
        let text = nudge("Ship the fix");
        assert_eq!(
            text,
            "Continue toward the goal: Ship the fix. When it is met, start a line with GOAL MET. If you are blocked \
             or need me, start a line with GOAL BLOCKED and say why."
        );
        assert!(!text.contains('\n') && text.len() < 200);
        assert!(nudge("Is it done?").starts_with("Continue toward the goal: Is it done? When"));
        assert!(is_nudge(&text) && is_nudge_for(&text, "Ship the fix") && !is_nudge_for(&text, "Ship"));
        assert!(is_nudge_for(&text.replace(" When", "\n  When"), " Ship the fix "), "spacing aside");
        assert!(!is_nudge("Continue toward the goal: mine, typed by hand"));
        assert!(!is_nudge("Please continue."));
    }

    #[test]
    fn goal_met_counts_at_the_start_of_a_line_whatever_the_markdown() {
        for text in [
            "GOAL MET",
            "GOAL MET.",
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
        let long = format!("GOAL BLOCKED: {}", "x".repeat(400));
        let Some(Signal::Blocked(why)) = signal(&long) else { panic!("blocked") };
        assert_eq!(why.chars().count(), REASON_CHARS + 1, "cut, with an ellipsis");
        // Blocked first, then solved in the same answer; and the other way round.
        assert_eq!(signal("GOAL BLOCKED: no key\n\nFound it in the vault.\n\nGOAL MET"), Some(Signal::Met));
        assert_eq!(signal("GOAL MET\n\nWait, one test is flaky.\n\nGOAL BLOCKED: flaky test"), blocked("flaky test"));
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
        assert_eq!(carried.step(&f, now), Step::Wait);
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
        assert!(g.awaits_turn());
        // The Enter was swallowed: the old end is still the newest record, the input is idle.
        f.nudge_prompt = None;
        f.ended = Some(150);
        f.idle = true;
        assert_eq!(g.step(&f, now), Step::Wait);
        // A turn that shows (not idle) starts the wait again.
        f.idle = false;
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Wait);
        f.idle = true;
        assert_eq!(g.step(&f, now + RECORD_WAIT), Step::Wait);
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
