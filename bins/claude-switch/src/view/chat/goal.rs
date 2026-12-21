//! A goal Claude Switch keeps for a tab's session (`claude_switch_core::goal` has the rules).
//!
//! After a turn of the main session has ended, Switch sends one short reminder through the
//! composer's own send, so every check of the gate applies; it never writes to the terminal
//! itself, and never uses Claude Code's `/goal` or a hook. Here: what the window knows when it
//! asks whether a reminder may go, the send, the goal's controls, and what Chat and the tab show.
use std::time::{Duration, Instant};

use claude_switch_core::goal::{self, Facts, Goal, Over, Paused, Signal, Status, Step};
use claude_switch_core::transcript::{
    ChatPhase, ItemId, ItemKind, LaunchKind, Launched, McpStatus, NoticeKind, PriorTurn,
};
use mdshared_ui::gfx::Rect;
use mdshared_ui::menu::{Item, Menu};

use super::submission::{self, GoalOutcome, Intent};
use super::{Control, MenuMode, Reason};
use crate::dialogs::{self, NameFor};
use crate::state::{AppState, MenuKind, Target};
use crate::tabs::Tab;

/// How often a tab with a running goal is looked at while nothing else wakes the window.
pub(super) const POLL: Duration = Duration::from_secs(1);
/// A key in the terminal this recently: the user is typing there.
pub(super) const TYPING_HOLD: Duration = Duration::from_secs(3);

/// Direct per-job reader (`bridge::Watch`) for verified worker launches of active Claude goals.
/// Keeps the global Workers inventory out of the goal's correctness path and reads only Claude's
/// bridge state folders.
#[derive(Default)]
pub(crate) struct GoalJobWatch {
    watch: std::sync::Arc<std::sync::Mutex<claude_switch_core::bridge::Watch>>,
    reading: Option<mdshared_app::job::Job<()>>,
    #[cfg(test)]
    test_dirs: Option<Vec<std::path::PathBuf>>,
}

impl GoalJobWatch {
    pub(crate) fn poll(&mut self, ids: Vec<String>, wake: impl Fn() + Send + Sync + 'static) -> bool {
        if ids.is_empty() {
            self.clear();
            return false;
        }
        if self.reading.is_some() {
            return true;
        }
        let watch = self.watch.clone();
        #[cfg(test)]
        let test_dirs = self.test_dirs.clone();
        self.reading = mdshared_app::job::Job::start(wake, move |_, _| {
            #[cfg(test)]
            let dirs = test_dirs.unwrap_or_else(crate::bridge_folders::claude_dirs);
            #[cfg(not(test))]
            let dirs = crate::bridge_folders::claude_dirs();
            watch.lock().unwrap_or_else(|e| e.into_inner()).refresh(
                &ids,
                &dirs,
                claude_switch_core::bridge::process::owner_alive,
            );
        })
        .ok();
        self.reading.is_some()
    }

    pub(crate) fn clear(&mut self) {
        self.reading = None;
        self.watch.lock().unwrap_or_else(|e| e.into_inner()).refresh(&[], &[], |_, _| false);
    }

    pub(crate) fn take(&mut self) -> bool {
        let Some(job) = self.reading.as_ref().filter(|j| !j.running()) else { return false };
        let _ = job.take();
        self.reading = None;
        true
    }

    pub(crate) fn get(&self, id: &str) -> Option<claude_switch_core::bridge::Job> {
        self.watch.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn refresh_sync(
        &mut self,
        ids: &[String],
        dirs: &[std::path::PathBuf],
        alive: impl Fn(u32, u64) -> bool,
    ) {
        self.test_dirs = Some(dirs.to_vec());
        self.watch.lock().unwrap_or_else(|e| e.into_inner()).refresh(ids, dirs, alive);
    }
}

const WAIT_WINDOW: &str = "waiting until the window is restored and dialogs are closed";
const WAIT_HANDOVER: &str = "waiting for the handover";
const WAIT_RENAME: &str = "waiting for the session's new name to go first";
const WAIT_CHAT: &str = "waiting for the Chat view (this tab shows the terminal)";
const WAIT_AGENT: &str = "waiting until the subagent's conversation is closed";
const WAIT_DRAFT: &str = "waiting while the message box holds a draft";
const WAIT_SEND: &str = "waiting for another send to finish";
const WAIT_TYPING: &str = "waiting until you stop typing in the terminal";
const WAIT_ANSWER: &str = "waiting for your answer";
const WAIT_PROMPT: &str = "waiting for an idle Claude Code prompt";
const WAIT_CONTEXT: &str = "the context is full: make a handover to continue";
const WAIT_ROLLOVER: &str = "waiting for the handover";

/// The goal menu's entries (the chip's, and the same ids in the tab menu).
const EDIT: u32 = 0;
const TOGGLE: u32 = 1;
const CLEAR: u32 = 2;

/// How the goal's chip is inked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Running,
    Paused,
    Met,
}

/// What Chat shows for the goal, in the row over the toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Line {
    /// "Goal · 2 of 5".
    pub label: String,
    /// What it waits for or why it stopped, then the goal itself.
    pub detail: String,
    /// The one-click button beside the chip: "Pause" or "Resume"; none for a met goal.
    pub toggle: Option<&'static str>,
    pub tone: Tone,
}

pub(crate) fn local_hm(seconds: i64) -> String {
    let time = crate::local_clock::at(seconds);
    format!("{:02}:{:02}", time.hour, time.minute)
}

/// The wall clock now (Unix seconds), read afresh rather than derived from an `Instant`. Tests
/// run their own clock ahead of the real one: there the wall follows it.
#[cfg(not(test))]
pub(crate) fn wall_now(_now: Instant) -> i64 {
    (crate::list::now_ms() / 1000) as i64
}

/// Tests: a wall clock that moves exactly as their own clock does, from a fixed point.
#[cfg(test)]
pub(crate) fn wall_now(now: Instant) -> i64 {
    thread_local! {
        static ANCHOR: (Instant, i64) = {
            let real = Instant::now();
            (real.checked_sub(Duration::from_secs(3600)).unwrap_or(real), (crate::list::now_ms() / 1000) as i64 - 3600)
        };
    }
    ANCHOR.with(|&(at, wall)| wall + now.saturating_duration_since(at).as_secs() as i64)
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "04:19" today, "Sat 04:19" within the coming week, else "Dec 12 04:19".
fn when(at: mdshared_app::fmt::Civil, today: mdshared_app::fmt::Civil, days_ahead: i64) -> String {
    let hm = format!("{:02}:{:02}", at.hour, at.minute);
    if (at.year, at.month, at.day) == (today.year, today.month, today.day) {
        hm
    } else if (1..7).contains(&days_ahead) {
        format!("{} {hm}", WEEKDAYS[usize::from(at.weekday % 7)])
    } else {
        format!("{} {} {hm}", MONTHS[usize::from(at.month.clamp(1, 12) - 1)], at.day)
    }
}

/// The nudge's time in local time, with the weekday or date when it is not today.
pub(super) fn nudge_time(at: i64, wall: i64) -> String {
    // Only a time ahead gets a weekday: one already past (held, or yesterday's) gets its date.
    let days_ahead = if at >= wall { (at - wall) / 86_400 + 1 } else { -1 };
    when(crate::local_clock::at(at), crate::local_clock::at(wall), days_ahead)
}

/// What the goal line needs besides the goal: the wall clock now and the monitors that may wake
/// Claude (counted from the root conversation whatever is selected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watch {
    pub wall: i64,
    pub monitors: usize,
    /// A carried transcript's monitors are still being read (`awaiting_monitors`).
    pub awaiting: bool,
}

impl Watch {
    pub(crate) fn now(monitors: usize) -> Self {
        Self { wall: (crate::list::now_ms() / 1000) as i64, monitors, awaiting: false }
    }

    pub(crate) fn of(pane: Option<&crate::view::Pane>) -> Self {
        let mut watch = Self::now(pane.map_or(0, running_monitors));
        watch.awaiting = pane.is_some_and(|p| p.model.awaiting_monitors);
        watch
    }
}

pub(super) fn line(goal: &Goal, limit: u8, wait_minutes: u8, watch: Watch) -> Line {
    let monitors = watch.monitors;
    let at = |deadline: i64| nudge_time(deadline, watch.wall);
    let waiting = matches!(goal.status, Status::Waiting(_));
    let note = if waiting && monitors > 0 && goal.hold.is_none() {
        let noun = if monitors == 1 { "monitor" } else { "monitors" };
        Some(format!("Claude is waiting · {monitors} {noun} running"))
    } else if waiting && wait_minutes == 0 {
        Some("Claude is waiting · reminders off".into())
    } else if let Some(hold) = goal.waiting_held() {
        Some(format!("Claude is waiting · reminder due, held: {hold}"))
    } else if let Some(deadline) = goal.waiting_deadline(wait_minutes) {
        // While a carried transcript's monitors are still being read, `due` already uses the
        // monitors' two-hour ceiling: say that time.
        let deadline =
            if watch.awaiting { goal.waiting_monitored_deadline(wait_minutes).unwrap_or(deadline) } else { deadline };
        Some(format!("Claude is waiting · reminder at {}", at(deadline)))
    } else if waiting && let Some(deadline) = goal.background_deadline(wait_minutes) {
        Some(format!("Claude is waiting · reminder at {}", at(deadline)))
    } else if let (Some(deadline), Some(hold)) = (goal.background_deadline(wait_minutes), goal.state_note()) {
        Some(format!("{hold} · reminder at {}", at(deadline)))
    } else if let (true, 0, Some(hold)) = (goal.background_holding(), wait_minutes, goal.state_note()) {
        Some(format!("{hold} · reminders off"))
    } else {
        goal.state_note()
    };
    let detail = match note {
        Some(note) => format!("{note} · {}", goal.text),
        None => goal.text.clone(),
    };
    let (toggle, tone) = match goal.status {
        Status::Active | Status::Waiting(_) => (Some("Pause"), Tone::Running),
        Status::Paused(_) => (Some("Resume"), Tone::Paused),
        Status::Met => (None, Tone::Met),
    };
    Line { label: goal.label(limit), detail, toggle, tone }
}

/// The tab's tooltip for its goal mark.
pub(crate) fn tab_tip(goal: &Goal, limit: u8, wait_minutes: u8, watch: Watch) -> String {
    let line = line(goal, limit, wait_minutes, watch);
    format!("{} · {}", line.label, line.detail)
}

/// Open work a rollover ask for a new process waits for (its card then says it waits for
/// background work, not for the note).
pub(crate) fn rollover_ask_waits_for_jobs(tab: &crate::tabs::Tab) -> bool {
    work_hold(tab).is_some()
        || tab.pane.as_ref().is_some_and(|pane| {
            agents_running(pane) || live_shells(pane).next().is_some() || open_tasks(pane).next().is_some()
        })
}

/// Where the session's transcript ends now; what is recorded later is at or past it.
pub(crate) fn transcript_end(pane: &crate::view::Pane) -> u64 {
    pane.transcript_end()
        .unwrap_or_else(|| pane.model.items.keys().next_back().map_or(0, |id| id.offset.saturating_add(1)))
}

/// [`transcript_end`] and the transcript generation its offset belongs to.
pub(super) fn transcript_mark(pane: &crate::view::Pane) -> (u64, u64) {
    (transcript_end(pane), pane.model.chat.generation)
}

/// As [`transcript_end`], for setting or resuming a goal: the main session's file only. With a
/// subagent's conversation open the model holds that agent's records, whose offsets are another
/// file's: `None` then unless the session's own file can be measured.
fn main_end(pane: &crate::view::Pane) -> Option<u64> {
    pane.transcript_end().or_else(|| pane.model.agent.is_none().then(|| transcript_end(pane)))
}

/// From where MCP tasks hold a goal set now, with the transcript ending at `end`: where the
/// current process attached to the session, else the start of a turn that is still running,
/// else `end`. A task the running turn (or an earlier one of this process) started holds it.
fn mcp_point(pane: &crate::view::Pane, end: u64) -> u64 {
    let info = &pane.model.chat;
    let running = || {
        let ended = info.latest.is_some_and(|(at, phase)| {
            phase == ChatPhase::EndTurn && info.pending.is_none() && info.delivery.is_none_or(|d| d < at)
        });
        // The model holds a subagent's records while its conversation is open.
        (pane.model.agent.is_none() && !ended).then(|| info.prompt.max(info.delivery)).flatten()
    };
    pane.attached_at().or_else(running).unwrap_or(end).min(end)
}

const NOT_READ: &str = "The session's transcript is not read yet: close the subagent's conversation and try again.";

/// The session a goal set in this tab belongs to: the verified one, or the new chat the tab
/// followed Claude Code to and whose transcript is still to come.
fn goal_session(tab: &Tab) -> Option<String> {
    let pane = tab.pane.as_ref()?;
    let awaited = || {
        (pane.chat.awaiting_transcript && !pane.chat.identity_unverified)
            .then(|| pane.pinned_id().map(str::to_owned))
            .flatten()
    };
    tab.resume_id.clone().or_else(awaited)
}

/// The session the tab runs as far as it is known, for a goal that is already set: a tab that
/// went to a new chat (its transcript still to come) runs that one.
pub(super) fn current_session(tab: &Tab) -> Option<String> {
    goal_session(tab).or_else(|| tab.session.clone())
}

pub(super) fn matches_session(tab: &Tab, session: &str) -> bool {
    tab.session.as_deref().is_none_or(|current| current.eq_ignore_ascii_case(session))
        && goal_session(tab).is_some_and(|current| current.eq_ignore_ascii_case(session))
}

fn reads_as_answer(reason: Option<Reason>) -> bool {
    matches!(
        reason,
        Some(
            Reason::Question
                | Reason::QuestionTerminal
                | Reason::Approval
                | Reason::Menu
                | Reason::Permission
                | Reason::Tool
        )
    )
}

/// Why the composer's send would not take a reminder in this tab now. The same checks a typed
/// message meets, and the goal's own: it never goes around a draft, a queued send, a card, a
/// subagent's conversation or a handover.
pub(super) fn held(tab: &Tab, now: Instant, may_write: bool, handover: bool) -> Option<&'static str> {
    let pane = tab.pane.as_ref()?;
    let chat = &pane.chat;
    if !may_write {
        return Some(WAIT_WINDOW);
    }
    if handover {
        return Some(WAIT_HANDOVER);
    }
    if tab.cli_rename.is_some() || chat.managed_rename_in_flight() {
        return Some(WAIT_RENAME);
    }
    if !chat.enabled {
        return Some(WAIT_CHAT);
    }
    if chat.question.docked() || chat.question_notice().is_some() {
        return Some(WAIT_ANSWER);
    }
    if chat.has_draft() {
        return Some(WAIT_DRAFT);
    }
    if chat.submission_pending() || !chat.queued.is_empty() {
        return Some(WAIT_SEND);
    }
    if chat.last_terminal_input.is_some_and(|at| now.saturating_duration_since(at) < TYPING_HOLD) {
        return Some(WAIT_TYPING);
    }
    if let Some(st) = &tab.stream {
        // The stream has no terminal input line to inspect before sending a Switch message.
        let ready = st.waiting.is_none()
            && st.derived.is_none()
            && !chat.identity_unverified
            && !(chat.awaiting_transcript && chat.first_sent)
            && st.session.at_rest()
            && st.session.hold().is_none()
            && pane.model.error.is_none();
        return (!ready).then_some(WAIT_PROMPT);
    }
    let (gate, reason) = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    if reads_as_answer(reason) {
        return Some(WAIT_ANSWER);
    }
    if gate != super::Gate::Ready || submission::blocked(tab, now, Intent::Draft).is_some() {
        return Some(WAIT_PROMPT);
    }
    (!chat.demo && !chat.screen_idle(&tab.term, now)).then_some(WAIT_PROMPT)
}

/// No turn shows on the screen and nothing asks for an answer: the CLI's input is at rest (it
/// may still hold a line whose Enter was swallowed), and Chat has no keys on their way.
pub(super) fn rests(tab: &Tab, now: Instant) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    let chat = &pane.chat;
    if let Some(st) = &tab.stream {
        // A JSON tab rests when its session does: no turn, nothing sent unconfirmed, nothing asked.
        return st.waiting.is_none() && st.session.at_rest() && !chat.locked();
    }
    let (gate, reason) = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    reason.is_none()
        && matches!(gate, super::Gate::Ready | super::Gate::Check)
        && !matches!(tab.program_title.as_str(), "Claude Code — Working" | "Claude Code — Running")
        && (chat.screen_idle(&tab.term, now)
            || pane.model.chat.pending.is_none() && chat.screen_resting(&tab.term, now))
        && !chat.submission_pending()
}

/// Why the screen has not settled, in a few words (see [`settled`]).
fn unrest(tab: &Tab, now: Instant) -> &'static str {
    use super::Reason;
    let Some(pane) = tab.pane.as_ref() else { return "the tab has no terminal" };
    let chat = &pane.chat;
    let (gate, reason) = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    match reason {
        Some(Reason::Bell) => return "the terminal rang its bell; check the terminal",
        Some(Reason::Identity) => return "the session could not be verified; check the terminal",
        Some(Reason::Ended) => return "Claude Code has ended",
        Some(Reason::Slash) => return "a Claude Code command is shown in the terminal",
        Some(_) => return "Claude Code is waiting for an answer",
        None => {}
    }
    if tab.term.screen.modes().alt_screen {
        return "the terminal shows a full-screen view";
    }
    if chat.submission_pending() {
        return "a send is on its way";
    }
    if !chat.screen_resting(&tab.term, now) && !chat.screen_idle(&tab.term, now) && gate != super::Gate::Running {
        return "the Claude Code input is not at rest";
    }
    "the turn still shows as running"
}

/// How long the CLI's screen must rest before a status is taken from a turn that just ended: a
/// Stop hook may run after the turn's last record before it writes anything.
const SETTLE: Duration = Duration::from_secs(2);

/// What goes after the notice that the goal is over when it is sent alone.
const OVER_BODY: &str = "The user cleared the goal. Nothing to do for it; reply in one short line.";
const OVER_TRIES: u8 = 3;
const OVER_RETRY: Duration = Duration::from_secs(30);

/// The tab runs a resumed session that cannot be verified as `session` right now.
fn tab_resume_mismatch(state: &mut AppState, id: u64, session: &str) -> bool {
    state.tabs.get(id).is_some_and(|t| t.resume_id.is_some())
        && state.recheck_tab_identity(id).is_none_or(|live| !live.eq_ignore_ascii_case(session))
}

/// The CLI's input has rested, with no output or keys, for [`SETTLE`].
fn settled(tab: &Tab, now: Instant) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    let chat = &pane.chat;
    let quiet = |at: Option<Instant>| at.is_none_or(|at| now.saturating_duration_since(at) >= SETTLE);
    chat.demo || rests(tab, now) && quiet(chat.last_output) && quiet(chat.last_input)
}

/// What may follow a turn's end without the turn having gone on: a slash command typed at rest and
/// its output, a session recap, a loaded memory file, and a hook's error or message that did not
/// send Claude back (a Stop hook's non-blocking error, a `systemMessage`). A Stop hook's feedback,
/// its stop, an Esc, a prompt or delivery, a tool or an answer is not.
fn after_end(kind: &ItemKind) -> bool {
    local_command(kind)
        || matches!(
            kind,
            ItemKind::Notice {
                kind: NoticeKind::Recap | NoticeKind::Memory | NoticeKind::HookError | NoticeKind::HookMessage,
                ..
            }
        )
}

/// What the transcript says: the user's own newest prompt and the newest recorded reminder from
/// `from` on, the turn's end, and what Claude's answers of that turn say about the goal.
struct Read {
    user_prompt: Option<u64>,
    nudge_prompt: Option<u64>,
    ended: Option<u64>,
    empty: bool,
    signal: Option<Signal>,
    signal_time: Option<i64>,
    wake: Option<u64>,
    reminder_answer: bool,
    handover_turn: bool,
    earlier_signal: Option<(u64, u64, Signal)>,
    hook_stop: Option<String>,
    interrupted: bool,
    reminder_end: Option<u64>,
    reminder_history_unknown: bool,
}

/// A slash command's own record or its local output (`/rename`, `/model`, `/effort` typed at
/// rest): no message and no turn of Claude's.
fn local_command(kind: &ItemKind) -> bool {
    match kind {
        ItemKind::Prompt { text, synthetic: false, queued: false, .. } => text.trim_start().starts_with('/'),
        ItemKind::Tool { id, name, .. } => id.starts_with("local:") && name != "Shell",
        _ => false,
    }
}

fn read(pane: &crate::view::Pane, goal: &Goal) -> Read {
    let info = &pane.model.chat;
    let items = &pane.model.items;
    let (mut user_prompt, mut nudge_prompt) = (None, None);
    if let Some(from) = goal.judged_from() {
        for (id, item) in items.range(ItemId { offset: from, block: 0 }..).rev() {
            let ItemKind::Prompt { text, synthetic: false, queued, .. } = &item.kind else { continue };
            if goal.matches_reminder(text) {
                // A queued reminder was handed to a turn something else started: it started none.
                if !*queued {
                    // One Enter can own only one starting prompt. If there are two since
                    // that Enter, the later copy is another message, even if byte-identical.
                    if goal.last_enter().is_some_and(|start| start <= id.offset)
                        && let Some(later) = nudge_prompt
                    {
                        user_prompt = user_prompt.max(Some(later));
                    }
                    nudge_prompt.get_or_insert(id.offset);
                }
            } else if !goal::is_nudge(text)
                && !text.trim_start().starts_with('/')
                // A shell line is no message to the goal (Claude Code records shell mode as its
                // own rows; a `!` prompt is kept out all the same).
                && !text.trim_start().starts_with('!')
                && !claude_switch_core::rollover::is_ask(text)
            {
                // A reminder for an earlier wording of the goal is Switch's too, as is the
                // rollover's ask for the agent's note (review F2: it paused the goal as the
                // user's own message). A slash command is no message: `/model`, or the `/rename`
                // Switch itself sends after a handover.
                user_prompt.get_or_insert(id.offset);
            }
        }
    }
    let ended = info.latest.and_then(|(at, phase)| {
        (phase == ChatPhase::EndTurn && info.pending.is_none() && info.delivery.is_none_or(|delivery| delivery < at))
            .then_some(at)
    });
    // Only the turn's last text, and only what was written since the goal was set or resumed:
    // an earlier turn's status line is not about a goal taken up after it, and "blocked on X, let
    // me look" in the middle of a turn that went on is not the turn's word.
    let boundary = info.prompt.max(info.delivery);
    let turn = boundary.map_or(0, |at| at.saturating_add(1)).max(goal.answers_from().unwrap_or(0));
    let range =
        |from, through| items.range(ItemId { offset: from, block: 0 }..=ItemId { offset: through, block: usize::MAX });
    // What Claude said: a thinking block's text, shown as an answer line in Claude Code's
    // "updates" display, is what it thought and never counts as said.
    let last_text = |from, through| {
        range(from, through).rev().find_map(|(id, item)| match &item.kind {
            ItemKind::Assistant { markdown, thought: false } if !markdown.trim().is_empty() => Some((*id, markdown)),
            _ => None,
        })
    };
    let last = info
        .latest
        .filter(|(latest, _)| *latest >= turn)
        .and_then(|(latest, _)| last_text(turn, latest))
        .map(|(id, text)| (id.offset, text));
    // The turn's word is its final text only, up to the record that ended it (`through`): no
    // record after the text's own (an answer of thinking alone leaves no text item, or a
    // thought), and no tool call, thought or other answer after it. A status line written before
    // a tool call is not the end of the turn.
    let final_text = |from: u64, through: u64| {
        let (id, text) = last_text(from, through)?;
        let after = range(id.offset, through)
            .any(|(at, item)| *at > id && matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Assistant { .. }));
        (id.offset == through && info.ends_with(id) && !after).then_some(text)
    };
    // Only the goal's own reminder's turn speaks for it: a turn whose starting prompt is the
    // reminder for the goal's current text, recorded at or past where the goal was set, edited
    // or resumed. A turn the user, a task notification, a peer or an older wording's reminder
    // started never gives a status (its end lets the next reminder go): it answered something
    // else. After a handover its first turn already knows the status line (`answers_from` is
    // `None` until it ends).
    // A slash command typed at rest after the reminder's turn ended (a `/model` or `/effort` in
    // the seconds its status waits for the screen) is no message and no turn, as after a
    // handover's first turn: the turn read is still the reminder's, up to its own end. That end
    // is on record before the first such command, no prompt of any kind sits inside the turn, no
    // delivery came after the reminder, and nothing follows the end but such commands, their
    // output and what may follow a turn's end. A command that started a turn of its own (its
    // answer follows it), or one typed while the turn ran, is not that.
    let rest_end = nudge_prompt
        .filter(|at| info.delivery.is_none_or(|delivery| delivery < *at))
        .zip(info.prompt)
        .filter(|(at, newest)| newest > at)
        .and_then(|(at, newest)| match info.turn_end_before(at, newest) {
            PriorTurn::Ended(end) => Some((at, end)),
            _ => None,
        })
        .filter(|(at, end)| {
            !range(at.saturating_add(1), *end).any(|(_, item)| matches!(item.kind, ItemKind::Prompt { .. }))
                && items
                    .range(ItemId { offset: end.saturating_add(1), block: 0 }..)
                    .all(|(_, item)| after_end(&item.kind))
        })
        .map(|(_, end)| end);
    // A slash command typed while the reminder's turn still ran (a `/model` in a long turn) runs
    // in the CLI by itself and only prints: its record (which Claude Code counts as the newest
    // prompt) and its output sit inside the turn, which goes on to its own end. That used to cost
    // one reminder (owner, 2026-12-01: fixed). The turn read is still the reminder's, up to its
    // own end, when every prompt inside it is such a command with its output right after its
    // record, no delivery came after the reminder, and the turn has ended; commands typed at rest
    // after that end may follow, as above. The end is the turn's final text, which `final_text`
    // checks is an end of its own. A command with no output on record (one still running, a
    // custom command that started a turn) is not that, nor is a message typed into the turn.
    let in_turn_end = nudge_prompt
        .filter(|at| ended.is_some() && info.delivery.is_none_or(|delivery| delivery < *at))
        .and_then(|at| {
            // The turn's own end: the last record that is not what may follow an end (commands
            // typed at rest after it, their output).
            let (end, _) = items.iter().rev().find(|(_, item)| !after_end(&item.kind))?;
            (end.offset > at).then_some((at, end.offset))
        })
        .filter(|(at, end)| {
            let mut inside = range(at.saturating_add(1), *end).peekable();
            let mut commands = 0;
            while let Some((_, item)) = inside.next() {
                if !matches!(item.kind, ItemKind::Prompt { .. }) {
                    continue;
                }
                let output = inside
                    .peek()
                    .is_some_and(|(_, next)| matches!(&next.kind, ItemKind::Tool { .. }) && local_command(&next.kind));
                if !local_command(&item.kind) || !output {
                    return false;
                }
                commands += 1;
            }
            commands > 0
        })
        .map(|(_, end)| end);
    let rest_end = rest_end.or(in_turn_end);
    let reminder_answer = nudge_prompt.is_some() && (nudge_prompt == boundary || rest_end.is_some());
    // The handover's own first turn: the turn that ended was started by the session's first and
    // only message, which is the handover's, and by no delivery. Not a notification's turn or one
    // the user started, which may be the first the goal sees (in a subagent's view, say).
    // A slash command typed at rest after that turn (Switch's own `/rename` after a handover in
    // place, a quick `/model`) is no message and no turn: its record and output do not move the
    // turn's end. That end is the last record that is not such a command, with no prompt of any
    // kind between the first message and it (a command that started a turn of its own has one).
    let handover_end = goal.handover_prompt().filter(|_| info.delivery.is_none()).and_then(|sent| {
        let mut prompts = items.iter().filter_map(|(id, item)| match &item.kind {
            ItemKind::Prompt { text, synthetic: false, .. } if !text.trim_start().starts_with('/') => {
                Some((id.offset, text))
            }
            _ => None,
        });
        let (first, text) = prompts.next()?;
        if !goal::same_prompt(text, sent) || prompts.next().is_some() {
            return None;
        }
        let (end, _) = items.iter().rev().find(|(_, item)| !after_end(&item.kind))?;
        let end = end.offset;
        if end <= first {
            return None;
        }
        // Local command output can be the newest EndTurn. In that case verify the
        // handover's own end against the journal, not just the last visible bubble.
        if ended != Some(end) && info.turn_end_before(first, info.prompt?) != PriorTurn::Ended(end) {
            return None;
        }
        let prompt_inside =
            range(first.saturating_add(1), end).any(|(_, item)| matches!(item.kind, ItemKind::Prompt { .. }));
        // The newest prompt Claude Code counted is that first message, or a command after its end.
        let newest = info.prompt.is_some_and(|at| {
            at == first
                || at > end && items.get(&ItemId { offset: at, block: 0 }).is_some_and(|i| local_command(&i.kind))
        });
        (end > first && !prompt_inside && newest).then_some((first, end))
    });
    let handover_turn = handover_end.is_some();
    let own_turn = goal.answers_from().is_some_and(|from| reminder_answer && nudge_prompt.is_some_and(|at| at >= from));
    let signal = match handover_end {
        Some((first, end)) => ended.and_then(|_| final_text(first.saturating_add(1), end)),
        // Nothing of the turn may follow its end: a Stop hook's feedback or summary, a tool, an
        // answer or an Esc after the status line mean the turn went on (or may yet), so no status.
        None => match rest_end.zip(nudge_prompt) {
            // Commands typed at rest follow the reminder's turn: its own text, up to its own end.
            Some((end, at)) => ended.filter(|_| own_turn).and_then(|_| final_text(at.saturating_add(1), end)),
            None => info
                .latest
                .filter(|(latest, _)| own_turn && *latest >= turn)
                .and(ended)
                .filter(|end| {
                    items
                        .range(ItemId { offset: end.saturating_add(1), block: 0 }..)
                        .all(|(_, item)| after_end(&item.kind))
                })
                .and_then(|end| final_text(turn, end)),
        },
    }
    .and_then(|text| goal::signal(text));
    // A later local command's output is not a wake. Nor is an answer to another Switch
    // reminder started after we went to sleep (e.g. one that was recorded late).
    let switch_turn = match (&goal.status, info.prompt) {
        (Status::Waiting(end), Some(prompt)) if prompt > *end && Some(prompt) == boundary => items
            .get(&ItemId { offset: prompt, block: 0 })
            .is_some_and(|item| matches!(&item.kind, ItemKind::Prompt { text, .. } if goal::is_nudge(text))),
        _ => false,
    };
    let wake = info.delivery.max(last.filter(|_| !switch_turn).map(|(at, _)| at));
    // The delivery that ended the reminder's turn is the first one after it, not the newest: when
    // two came before Switch read the transcript, the second one's turn is not the reminder's
    // (owner, 2026-12-01: two deliveries before the read used to cost one reminder).
    let over_before_delivery = nudge_prompt
        .zip(info.delivery)
        .filter(|(at, next)| at < next)
        .map(|(at, newest)| (at, info.delivery_after(at).filter(|first| *first <= newest).unwrap_or(newest)));
    let mut reminder_history_unknown = false;
    let prior_end = over_before_delivery.and_then(|(at, next)| match info.turn_end_before(at, next) {
        PriorTurn::Ended(end) => Some(end),
        PriorTurn::Missing => None,
        PriorTurn::Evicted => {
            let remembered = goal.observed_reply_end(info.generation, at).filter(|end| *end < next);
            reminder_history_unknown = remembered.is_none();
            remembered
        }
    });
    // The reminder's turn ended with a status before a delivery started the turn read now (a
    // task notification while a subagent's view was open, say): its own final text, up to its
    // own end, read only when that end is on record (not remembered or guessed), the reminder is
    // the goal's own for its current text at or past where answers count, no other prompt sits
    // inside the turn, and nothing but a delivery's own records follow its end (no Stop hook
    // continuation, tool, thought, Esc or other answer). The core checks the reminder against
    // what Switch entered.
    let earlier_signal = over_before_delivery
        .filter(|(at, _)| goal.answers_from().is_some_and(|from| *at >= from))
        .and_then(|(at, next)| match info.turn_end_before(at, next) {
            PriorTurn::Ended(end) => Some((at, next, end)),
            _ => None,
        })
        .filter(|(at, next, end)| {
            !range(at.saturating_add(1), *end).any(|(_, item)| matches!(item.kind, ItemKind::Prompt { .. }))
                && !items
                    .range(ItemId { offset: end.saturating_add(1), block: 0 }..ItemId { offset: *next, block: 0 })
                    .any(|(_, item)| !after_end(&item.kind))
        })
        .and_then(|(at, _, end)| Some((at, end, goal::signal(final_text(at.saturating_add(1), end)?)?)));
    if over_before_delivery.is_some() && prior_end.is_none() {
        // The delivery's end cannot substitute for the end of an interrupted reminder.
        nudge_prompt = None;
    }
    // A Stop hook stopped Claude in the turn read now (since the goal's start), also when only
    // commands typed at rest were recorded after the stop.
    let stopped = |item: &claude_switch_core::transcript::Item| match &item.kind {
        ItemKind::Notice { kind: NoticeKind::HookStopped, text } => Some(text.clone()),
        _ => None,
    };
    let hook_stop =
        items.range(ItemId { offset: turn, block: 0 }..).rev().find_map(|(_, item)| stopped(item)).or_else(|| {
            let (id, item) = items.iter().rev().find(|(_, item)| !after_end(&item.kind))?;
            stopped(item).filter(|_| id.offset >= goal.answers_from().unwrap_or(0))
        });
    // Claude Code's record of an Esc in the turn read now, after the goal's last reminder went (or
    // where it starts): the user cut the turn off in the terminal and takes over.
    let esc_from =
        boundary.map_or(0, |at| at.saturating_add(1)).max(goal.last_enter().max(goal.answers_from()).unwrap_or(0));
    let interrupted = items
        .range(ItemId { offset: esc_from, block: 0 }..)
        .any(|(_, item)| matches!(item.kind, ItemKind::Notice { kind: NoticeKind::Interrupted, .. }));
    let empty = info.latest.is_none() && boundary.is_none() && items.is_empty() && !pane.chat.first_sent;
    let reminder_end = prior_end.or(rest_end).or_else(|| ended.filter(|_| reminder_answer));
    let waiting_end = match (&earlier_signal, &signal) {
        (Some((_, end, Signal::Waiting(_))), _) => Some(*end),
        (_, Some(Signal::Waiting(_))) => handover_end.map(|(_, end)| end).or(rest_end).or(ended),
        _ => None,
    };
    let signal_time = waiting_end.and_then(|end| {
        range(end, end).find_map(|(_, item)| item.timestamp.as_deref().and_then(claude_switch_core::usage::timestamp))
    });
    Read {
        user_prompt,
        nudge_prompt,
        ended,
        empty,
        signal,
        signal_time,
        wake,
        reminder_answer,
        handover_turn,
        earlier_signal,
        hook_stop,
        interrupted,
        reminder_end,
        reminder_history_unknown,
    }
}

/// The terminal's agent list shows a subagent running: Claude Code starts a turn by itself when
/// it reports, and it may ask for permission at any moment.
/// The final text of the main session's latest ended turn as Chat has it (none while a subagent's
/// conversation is open), with its transcript offset, for the rollover marker.
fn rollover_answer(pane: &crate::view::Pane) -> Option<(u64, &str)> {
    if pane.model.agent.is_some() {
        return None;
    }
    let info = &pane.model.chat;
    let items = &pane.model.items;
    let (latest, phase) = info.latest?;
    if phase != ChatPhase::EndTurn || info.pending.is_some() || info.delivery.is_some_and(|d| d >= latest) {
        return None;
    }
    let from = info.prompt.max(info.delivery).map_or(0, |at| at.saturating_add(1));
    let range = || items.range(ItemId { offset: from, block: 0 }..=ItemId { offset: latest, block: usize::MAX });
    let (id, text) = range().rev().find_map(|(id, item)| match &item.kind {
        ItemKind::Assistant { markdown, thought: false } if !markdown.trim().is_empty() => Some((*id, markdown)),
        _ => None,
    })?;
    let after =
        range().any(|(at, item)| *at > id && matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Assistant { .. }));
    (id.offset == latest && info.ends_with(id) && !after).then_some((id.offset, text.as_str()))
}

/// An agent runs or waits on its own background work (`Model::agent_holds`).
pub(crate) fn agents_running(pane: &crate::view::Pane) -> bool {
    pane.model.agents.iter().any(|agent| pane.model.agent_holds(agent))
}

/// Whether a launched agent or workflow still awaits its report: `Some(true)` while nothing
/// says it is over, `Some(false)` once a notification or a stop named it (or the agent's files or
/// the terminal's list say it ended), `None` for an agent the terminal's list shows running,
/// which the goal holds for as a running subagent instead.
fn launched_open(model: &crate::view::model::Model, task: &Launched) -> Option<bool> {
    use crate::view::agent_status::State;
    if !task.open {
        return Some(false);
    }
    let agent = (task.kind == LaunchKind::Agent).then(|| model.agents.iter().find(|a| a.id == task.id)).flatten();
    match agent.map(|agent| (model.recorded_agent_status(agent).state, agent)) {
        Some((State::Running, _)) => None,
        // A live wait holds through `agents_running`; here an end the wait took the place of ended
        // the launch, and without one nothing did.
        Some((State::Waiting, agent)) => Some(agent.held_end.is_none()),
        Some((State::Finished | State::Stopped, _)) => Some(false),
        Some((State::Unknown, _)) | None => Some(true),
    }
}

/// The background tasks still awaiting their report, with their IDs and where they are recorded
/// (the goal only waits for tasks started since its point): the MCP tasks, and the workflows and
/// background agents whose launch is on record with nothing naming them since. The terminal's
/// agent list does not show a workflow, and may not show an agent (a list it cannot read).
fn open_tasks(pane: &crate::view::Pane) -> impl Iterator<Item = (&str, u64)> {
    let model = &pane.model;
    let mcp = model
        .mcp_tasks
        .iter()
        .filter(|task| task.status == McpStatus::Running)
        .map(|task| (task.id.as_str(), task.tool.offset));
    let launched = model
        .launched
        .iter()
        .filter(move |task| launched_open(model, task) == Some(true))
        .map(|task| (task.id.as_str(), task.at.offset));
    mcp.chain(launched)
}

/// The background shells that may still report: running as far as the records go, and launched
/// by the process the tab runs (from where it attached on). A shell a process that is gone started
/// (before a `/resume`, or a dev server killed with its tab) never gets an end record, and would
/// otherwise hold every reminder and keep the tab awake for good (review F17, 2026-12-01).
pub(super) fn live_shells(
    pane: &crate::view::Pane,
) -> impl Iterator<Item = &claude_switch_core::transcript::BackgroundShell> {
    let from = pane.attached_at().unwrap_or(0);
    pane.model.shells.iter().filter(move |s| !s.is_monitor() && s.tool.offset >= from && pane.model.shell_running(s))
}

/// Background work the tab's mark turns for (`Tab::busy`): a subagent, a background shell or
/// monitor, an MCP task or a launch that has not reported, each only while the Claude Code the tab
/// runs can still report it. [`background_hold`] stays wider for sleep, a move and the goal: an
/// unfinished task from before a resume or a restart holds those, as its end is not known, but it
/// never turns the star (the side panel says "Unknown" or "Not reported").
pub(crate) fn mark_background(pane: &crate::view::Pane) -> bool {
    let model = &pane.model;
    let from = pane.attached_at().unwrap_or(0);
    // The root conversation's monitors whatever is selected, bounded as `live_shells` is.
    let roots = if model.agent.is_some() { &model.root_shells } else { &model.shells };
    agents_running(pane)
        || live_shells(pane).next().is_some()
        || roots.iter().any(|s| s.is_monitor() && s.tool.offset >= from && model.shell_running(s))
        || model.mcp_tasks.iter().any(|task| task.tool.offset >= from && model.mcp_running(task))
        || model.launched.iter().any(|task| {
            task.at.offset >= from && model.live_parent_since(task.start_ms) && launched_open(model, task) == Some(true)
        })
}

/// Counted from the root conversation whatever is selected: a monitor there may wake Claude while
/// a subagent is shown.
pub(crate) fn running_monitors(pane: &crate::view::Pane) -> usize {
    pane.model.running.root_monitors
}

pub(super) fn monitor_may_wake(pane: &crate::view::Pane) -> bool {
    pane.model.awaiting_monitors || running_monitors(pane) > 0
}

pub(super) fn mcp_holds(pane: &crate::view::Pane, goal: &Goal) -> bool {
    open_tasks(pane).any(|(id, start)| goal.holds_mcp(id, start))
}

pub(super) fn current_sample(pane: &crate::view::Pane) -> bool {
    let Some(path) = pane.verified_transcript() else {
        return pane.chat.awaiting_transcript || pane.chat.demo || pane.chat.scripted();
    };
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| Some((m.len(), m.modified().ok()?)))
        .is_some_and(|sample| Some(sample) == pane.model.chat.sample)
}

pub(super) fn work_hold(tab: &Tab) -> Option<&'static str> {
    let pane = tab.pane.as_ref()?;
    if !current_sample(pane) {
        return Some("waiting for the latest transcript records");
    }
    tab.auto.goal_background(pane.verified_transcript(), pane.chat.awaiting_transcript)
}

/// Why the tab's Claude Code is not at rest, for Switch to free its memory (`tab_memory`); `None`
/// when nothing runs, waits or is on its way. The same facts a goal's reminder waits for: no turn
/// on the screen and nothing asking for an answer, no send or rename on its way, no subagent,
/// background shell, MCP task, workflow or background agent still to report, and the transcript
/// read to its end. `strict` (sleeping, which ends the process) also wants a visibly empty input
/// line: text typed there lives only in that process.
pub(crate) fn unrest_for_memory(tab: &Tab, now: Instant, strict: bool) -> Option<&'static str> {
    let Some(pane) = tab.pane.as_ref() else { return Some("not a Claude tab") };
    let chat = &pane.chat;
    if chat.demo || tab.memory.asleep().is_some() || !tab.term.running() && !chat.scripted() {
        return Some("Claude Code does not run");
    }
    if tab.in_place.is_some() {
        return Some("a handover continues in this tab");
    }
    if tab.cli_rename.is_some() || chat.managed_rename_in_flight() {
        return Some("a rename is on its way");
    }
    if tab.goal_sending.is_some() || chat.submission_pending() || !chat.queued.is_empty() {
        return Some("a send is on its way");
    }
    if chat.question.docked() || chat.question_notice().is_some() {
        return Some("Claude Code waits for an answer");
    }
    if pane.model.agent.is_some() {
        return Some("a subagent's conversation is open");
    }
    if pane.model.error.is_some() || !pane.model.loaded {
        return Some("the transcript is not read");
    }
    // A JSON-mode tab's rest is its session's (`stream_tab`); it has no screen or input line.
    if let Some(st) = &tab.stream {
        if st.waiting.is_some() {
            return Some("Claude Code has not started");
        }
        if st.session.asks().next().is_some() {
            return Some("Claude Code waits for an answer");
        }
        if !st.session.at_rest() {
            return Some("a turn runs");
        }
    }
    if pane.model.chat.pending.is_some() || tab.stream.is_none() && !rests(tab, now) {
        return Some("a turn runs");
    }
    if strict && tab.stream.is_none() && !chat.screen_idle(&tab.term, now) {
        return Some("the Claude Code input is not empty");
    }
    if let Some(work) = background_hold(pane) {
        return Some(work);
    }
    if strict && (monitor_may_wake(pane) || wakes_itself(pane)) {
        return Some("a loop, timer or monitor may still wake it");
    }
    if strict && set_in_process(pane) {
        return Some("a model, effort or folder was set in this session");
    }
    work_hold(tab)
}

/// Background work the session still runs: a subagent, a background shell, a task that has not
/// reported. Sleep, a move and a JSON tab's rewind wait for it.
pub(crate) fn background_hold(pane: &crate::view::Pane) -> Option<&'static str> {
    if agents_running(pane) {
        return Some("a subagent runs");
    }
    if live_shells(pane).next().is_some() {
        return Some("a background shell runs");
    }
    if open_tasks(pane).next().is_some() {
        return Some("a background task has not reported");
    }
    None
}

/// [`background_hold`] without the running turn's own subagents: what a Stop of the turn would
/// not end (a backgrounded agent, a shell, a task). The terminal switch's dialog offers Stop
/// unless this holds.
pub(crate) fn backgrounded_hold(pane: &crate::view::Pane) -> Option<&'static str> {
    let model = &pane.model;
    let backgrounded = |id: &str| model.launched.iter().any(|t| t.kind == LaunchKind::Agent && t.id == id);
    if model.agents.iter().any(|agent| backgrounded(&agent.id) && model.agent_holds(agent)) {
        return Some("a subagent runs");
    }
    if live_shells(pane).next().is_some() {
        return Some("a background shell runs");
    }
    if open_tasks(pane).next().is_some() {
        return Some("a background task has not reported");
    }
    None
}

/// Reads a hidden tab's transcript for `tab_memory` (review F16): the progress loop leaves a tab
/// alone once it is hidden and has no work, goal or notice, so its model kept saying that the
/// turn it was left in still ran and its transcript sample stayed old: it was never idle, never
/// trimmed, never slept. Each look takes what the last one asked for and asks again; the answer
/// comes with the next look, 30 seconds on, early enough for minutes of idle time.
///
/// What it collects the shown tab's own read no longer sees as new, so a `continued-in` record
/// (`/fork`) is followed here, as that read follows it (review V3-N4). True when one was.
pub(crate) fn refresh_for_memory(tab: &mut Tab, now: Instant) -> bool {
    let Some(pane) = tab.pane.as_mut() else { return false };
    if pane.verified_transcript().is_none() && !pane.chat.awaiting_transcript {
        // Nothing of a session to read (a demo tab, or one not started).
        return false;
    }
    let collected = pane.model.collect();
    if collected && let Some(st) = &tab.stream {
        super::mcp_warning::on_model(pane, st, &mut tab.mcp_warned);
    }
    if pane.model.error.is_some() {
        pane.chat.invalidate(&pane.model.chat);
    } else if pane.model.session_id().is_some() {
        pane.chat.observe(&pane.model.chat, now);
    }
    pane.model.poll();
    collected && tab.follow_continuation()
}

/// What sleeping types to end Claude Code gently (review F46).
const EXIT: &str = "/exit";
/// Claude Code's key that empties its input line.
const CLEAR_LINE: &[u8] = b"\x15";

/// What came of sleeping's `/exit` (`tab_memory`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    /// Typed on the empty input; the epoch of the screen it was typed on.
    Typed(u64),
    /// Not typed: the input is not Claude Code's idle, empty one now. The tab stays awake.
    Held,
    /// The tab has no program to ask.
    NotRunning,
}

/// The tab runs a program sleeping can ask to leave (a test's scripted screen counts).
pub(crate) fn exit_runs(tab: &Tab) -> bool {
    tab.term.running() || tab.pane.as_ref().is_some_and(|pane| pane.chat.scripted())
}

/// Nothing but Claude Code's own input at rest is on the screen, for one of sleeping's keys
/// (review V3-N1: they went straight to the terminal, unread). The same checks as the gate's
/// keys: no turn on the screen or in the records, nothing asking (Chat's question, a dialog, a
/// menu, a list or panel with keys, the approval dialog), nothing of Switch's on its way to the
/// input, the keyboard not in the drawer, and the screen quiet since the last output and key.
fn exit_keys_may_go(tab: &Tab, now: Instant) -> bool {
    use super::question::screens;
    use super::submission::screen;
    let Some(pane) = tab.pane.as_ref() else { return false };
    let (chat, term) = (&pane.chat, &tab.term);
    let s = &term.screen;
    !chat.demo
        && exit_runs(tab)
        && tab.in_place.is_none()
        && tab.cli_rename.is_none()
        && tab.goal_sending.is_none()
        && !chat.submission_pending()
        && !chat.managed_rename_in_flight()
        && chat.queued.is_empty()
        && !chat.question.docked()
        && chat.question_notice().is_none()
        && chat.question.cli_agent.is_none()
        && !chat.drawer_has_keyboard()
        && pane.model.chat.pending.is_none()
        && !submission::busy_title(&tab.program_title)
        && chat.screen_resting(term, now)
        && !screen::menu(s)
        && !screens::list_has_keys(s)
        && !screens::agent_shown(s)
        && !screens::permission_like(s)
        && screens::blocked_seen(s).is_none()
}

/// Types `/exit` for sleeping, only on Claude Code's idle, empty input as read now and through
/// the gate's own write (which reads the screen again); no Enter yet ([`exit_enter`]).
pub(crate) fn exit_type(tab: &mut Tab, now: Instant) -> Exit {
    if !exit_runs(tab) {
        return Exit::NotRunning;
    }
    let idle = tab.pane.as_ref().is_some_and(|pane| pane.chat.screen_idle(&tab.term, now));
    if !idle || !exit_keys_may_go(tab, now) || unrest_for_memory(tab, now, true).is_some() {
        return Exit::Held;
    }
    let epoch = tab.pane.as_ref().map_or(0, |pane| pane.chat.output_epoch);
    match submission::write(tab, EXIT.as_bytes(), EXIT) {
        Ok(()) => Exit::Typed(epoch),
        Err(_) => Exit::Held,
    }
}

/// The Enter for sleeping's `/exit`, typed at `since` on the screen of `epoch`: written only when
/// the screen has been drawn since and its input reads exactly `/exit` with the cursor after it,
/// nothing was typed since, and the keys may go ([`exit_keys_may_go`]). True when it went.
pub(crate) fn exit_enter(tab: &mut Tab, now: Instant, epoch: u64, since: Instant) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    let ready = pane.chat.output_epoch != epoch
        && !pane.chat.input_since(since)
        && super::submission::screen::exact_command(&tab.term.screen, EXIT)
        && exit_keys_may_go(tab, now);
    ready && submission::write(tab, b"\r", "").is_ok()
}

/// A key went to Claude Code from the terminal or Chat after sleeping typed its `/exit` at `since`.
pub(crate) fn exit_keys_since(tab: &Tab, since: Instant) -> bool {
    tab.pane.as_ref().is_some_and(|pane| pane.chat.input_since(since))
}

/// Sleeping's `/exit`, typed at `since`, still reads exactly so on the input with nothing typed
/// since: it is still sleeping's to take back.
pub(crate) fn exit_still_typed(tab: &Tab, since: Instant) -> bool {
    !exit_keys_since(tab, since) && super::submission::screen::exact_command(&tab.term.screen, EXIT)
}

/// Sleeping gives up its `/exit` before the Enter: the line is emptied only while it still reads
/// exactly `/exit`, nothing was typed since and a key may go; anything else on it is left as it
/// is (it is someone's). True when the line was emptied.
pub(crate) fn exit_take_back(tab: &mut Tab, now: Instant, since: Instant) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    let ours = !pane.chat.input_since(since)
        && super::submission::screen::exact_command(&tab.term.screen, EXIT)
        && exit_keys_may_go(tab, now);
    ours && submission::write(tab, CLEAR_LINE, "").is_ok()
}

/// Tools that can start a later turn. Sleep conservatively checks their calls in the
/// current attachment as well as monitors carried from a previous session.
const SELF_WAKING: [&str; 4] = ["ScheduleWakeup", "CronCreate", "Monitor", "RemoteTrigger"];

/// The process the tab runs called one of [`SELF_WAKING`] (as far as the loaded records go: those
/// since it attached to the session; an earlier process's ended with it).
fn wakes_itself(pane: &crate::view::Pane) -> bool {
    let from = ItemId { offset: pane.attached_at().unwrap_or(0), block: 0 };
    pane.model
        .items
        .range(from..)
        .any(|(_, item)| matches!(&item.kind, ItemKind::Tool { name, .. } if SELF_WAKING.contains(&name.as_str())))
}

/// Commands whose choice may live only in the process: a wake would resume with the default model
/// or effort (a silent change, not just more prompts) or without the added folder (verification
/// of review F23, "partly").
const SET_IN_PROCESS: [&str; 3] = ["/model", "/effort", "/add-dir"];

/// The process the tab runs was given one of [`SET_IN_PROCESS`] (as far as the loaded records go:
/// those since it attached to the session): it is never ended to save memory.
fn set_in_process(pane: &crate::view::Pane) -> bool {
    let from = ItemId { offset: pane.attached_at().unwrap_or(0), block: 0 };
    pane.model.items.range(from..).any(|(_, item)| match &item.kind {
        ItemKind::Prompt { text, synthetic: false, .. } => {
            text.split_whitespace().next().is_some_and(|word| SET_IN_PROCESS.contains(&word))
        }
        _ => false,
    })
}

/// What says a Claude tab was used, for `tab_memory`'s idle time: where its transcript ends (any
/// new record moves it) and the last key that went to Claude Code from Chat or the terminal.
pub(crate) fn activity(tab: &Tab) -> Option<((u64, u64), Option<Instant>)> {
    let pane = tab.pane.as_ref()?;
    let input = pane.chat.last_input.max(pane.chat.last_terminal_input);
    Some((transcript_mark(pane), input))
}

impl Tab {
    /// The rollover's ask for the agent's note is to be sent or on its way: the tab is then looked
    /// at while it is hidden too, as for a goal (review F5: a hidden tab's records were not read,
    /// so the ask never went).
    pub(super) fn rollover_watches(&self) -> bool {
        use crate::auto_handover::Note;
        self.pane.is_some()
            && self.term.ended.is_none()
            && matches!(self.auto.note, Some(Note::Ask { .. } | Note::Sending { .. }))
    }

    /// Drops the tab's rollover note. An ask still on Claude Code's input, waiting for its echo,
    /// is taken back, so a note no longer wanted gets no Enter (verification V1-N4, 2026-12-01).
    /// True when there was a note.
    pub(crate) fn drop_rollover_note(&mut self, now: Instant) -> bool {
        use crate::auto_handover::Note;
        let Some(note) = self.auto.note.take() else { return false };
        self.auto.note_turn = None;
        self.auto.ask_seen = None;
        if matches!(note, Note::Sending { .. })
            && let Some(pane) = self.pane.as_mut()
        {
            pane.chat.cancel_goal_echo(now);
        }
        true
    }

    /// A goal that may still send: the tab is then looked at while it is hidden too.
    pub(super) fn goal_watches(&self) -> bool {
        self.pane.is_some()
            && self.term.ended.is_none()
            && (self.goal.as_ref().is_some_and(Goal::active) || self.goal_over_may_go())
    }

    /// A cleared goal's notice that may still go alone (`goal_over_send`): no goal in the tab (a
    /// met one is told with the user's next message only), tries left, and the tab still runs the
    /// session that heard the goal. A pending notice that cannot go alone waits for the user's
    /// next message without keeping the tab watched, polled and awake (review F31, 2026-12-01).
    pub(crate) fn goal_over_may_go(&self) -> bool {
        let Over::Pending(session) = &self.goal_over else { return false };
        self.goal.is_none()
            && self.goal_over_tried.is_none_or(|(_, tries)| tries < OVER_TRIES)
            && matches_session(self, session)
    }
}

impl AppState {
    /// One look at every tab's goal. True when something changed that shows.
    pub(super) fn goal_tick(&mut self, now: Instant, window_allows_writes: bool) -> bool {
        let ids: Vec<u64> = self.tabs.list.iter().filter(|t| t.pane.is_some()).map(|t| t.id).collect();
        let mut changed = false;
        for id in ids {
            changed |= self.goal_restore(id);
            match self.goal_step(id, now, window_allows_writes) {
                Step::Wait => {}
                Step::Changed => {
                    self.goal_settled(id);
                    changed = true;
                }
                Step::Gone => {
                    // The goal stays with its session (in marks): opened again, it is there, paused.
                    if let Some(tab) = self.tabs.get_mut(id) {
                        tab.goal = None;
                    }
                    changed = true;
                }
                Step::Send => changed |= self.goal_send(id, now, window_allows_writes),
            }
            changed |= self.goal_over_send(id, now, window_allows_writes);
        }
        changed
    }

    /// Whether the goals are to be looked at now: their second is up, or one has something on its
    /// way (a reminder waiting for its echo or Enter, a cleared goal's notice) whose next step must
    /// not wait for it. Setting, clearing, pausing or carrying a goal makes it due at once.
    pub(super) fn goal_due(&self, now: Instant) -> bool {
        self.goal_next.is_none_or(|at| at <= now)
            || self.tabs.list.iter().any(|t| t.goal_sending.is_some() || t.goal_over_may_go())
    }

    /// Whether a goal may still send (the tick then polls).
    pub(super) fn goal_waiting(&self) -> bool {
        self.tabs.list.iter().any(Tab::goal_watches)
    }

    /// A session opened again (a restart, a resume) has its goal back, paused: nothing is sent
    /// into a session by a window that was not told to in this run.
    fn goal_restore(&mut self, id: u64) -> bool {
        let Some(tab) = self.tabs.get(id).filter(|t| t.goal.is_none() && t.pane.is_some()) else { return false };
        let Some(session) = tab.resume_id.clone() else { return false };
        let Some(goal) = self.marks.goal(&session).and_then(|text| Goal::restored(text, &session)) else {
            return false;
        };
        self.tabs.get_mut(id).unwrap().goal = Some(goal);
        true
    }

    /// What holds a goal's reminder in tab `id` now, from everything the window knows: the gate
    /// (`held`, with whether the window may write to this tab), a handover of the goal's session
    /// being made, the rollover's ask, and a full context. `goal_step` and, right before it types,
    /// `goal_send` ask the same (review of `round3`, 2026-12-02: the send asked the gate alone).
    fn goal_hold(&self, id: u64, now: Instant, window_allows_writes: bool) -> Option<&'static str> {
        let shown = self.tabs.active == Some(id);
        let tab = self.tabs.get(id)?;
        let (goal, pane) = (tab.goal.as_ref()?, tab.pane.as_ref()?);
        let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
        let handover = tab.in_place.is_some()
            || self.auto_handover_making(id)
            || self
                .compact
                .jobs
                .of(&goal.session)
                .is_some_and(|job| !matches!(job.state, crate::handover_jobs::State::Failed(_)));
        // The automatic handover waits for an ended turn too: it goes first, so a goal never keeps
        // a tab from being handed over. Asked last: it reads the account's settings.
        let info = &pane.model.chat;
        let context_full = || {
            let context = info.context.filter(|_| !info.compacted);
            context.is_some_and(|context| self.auto_handover_reached(tab, context, info.model.as_deref()))
        };
        // The agent asked for a rollover (its marker, inside the window), or its note is being
        // asked for: the goal holds at once, before the watcher's next look.
        let rollover = || {
            let context = info.context.filter(|_| !info.compacted);
            tab.auto.note.as_ref().is_some_and(|n| n.session().eq_ignore_ascii_case(&goal.session))
                || context.is_some_and(|context| {
                    self.auto_rollover_marked(tab, context, info.model.as_deref(), rollover_answer(pane))
                })
        };
        held(tab, now, may_write, handover)
            .or_else(|| self.limit_hold(tab, wall_now(now)))
            .or_else(|| rollover().then_some(WAIT_ROLLOVER))
            .or_else(|| context_full().then_some(WAIT_CONTEXT))
    }

    fn goal_step(&mut self, id: u64, now: Instant, window_allows_writes: bool) -> Step {
        let shown = self.tabs.active == Some(id);
        let limit = self.config.chat.goal_nudges;
        let Some(tab) = self.tabs.get_mut(id) else { return Step::Wait };
        let (Some(goal), Some(pane)) = (&mut tab.goal, &mut tab.pane) else {
            tab.goal_sending = None;
            return Step::Wait;
        };
        if !shown {
            pane.sync_parent(&tab.term);
        }
        // A reminder is on the CLI's input and the gate waits to see it there before Enter.
        if let Some((end, generation)) = tab.goal_sending {
            let chat = &mut pane.chat;
            // Its echo is awaited, or it is being taken back off the input (a question, a
            // permission prompt or an agent's view came in between): its outcome decides, for as
            // long as that takes. Through 0.1.20 a withdrawal still on its way paused the goal.
            if chat.goal_echo_pending() || chat.goal_withdrawing() {
                return Step::Wait;
            }
            tab.goal_sending = None;
            match chat.take_goal_outcome() {
                Some(GoalOutcome::Entered) => {
                    goal.sent(end, generation);
                    super::limit_wait::goal_reminded(tab, wall_now(now));
                }
                // A delivery won the input. The unsent reminder does not count, and the normal
                // turn and gate checks decide when to stage it again.
                Some(GoalOutcome::Recovered) => {}
                // Taken off a clear input: it goes again a little later.
                Some(GoalOutcome::Withdrawn) => goal.withdrawn(now),
                // Not entered, or nothing says it was (a withdrawal still on its way): never
                // counted from what the box happens to show.
                Some(GoalOutcome::Failed) | None => {
                    if goal.active() {
                        goal.failed();
                    }
                }
            }
            return Step::Changed;
        }
        // Chat's messages entered into a running turn, paired with the prompts they were recorded as
        // (a message queued into a BLOCKED turn is not its answer).
        if let Some(pane) = &mut tab.pane {
            let session = pane.pinned_id().map(str::to_owned);
            pane.chat.pair_entered(&pane.model, session.as_deref());
        }
        let Some(tab) = self.tabs.get(id) else { return Step::Wait };
        let (Some(goal), Some(pane)) = (&tab.goal, &tab.pane) else { return Step::Wait };
        let carrying = tab.in_place.as_ref().is_some_and(|job| job.from_session.eq_ignore_ascii_case(&goal.session));
        let session = current_session(tab);
        let mut facts = Facts {
            session: session.as_deref(),
            carrying,
            limit,
            wait_minutes: self.config.chat.goal_wait_minutes,
            ..Facts::default()
        };
        // A subagent's conversation is open: the model holds that agent's records, not the
        // session's, and the box sends to the agent. Nothing is read or sent meanwhile.
        let agent_view = pane.model.agent.is_some();
        // A blocked goal is read too: a message of the user's is its answer (it sends nothing).
        if !agent_view && !carrying && tab.term.ended.is_none() && (goal.active() || goal.answerable()) {
            facts.unread = !current_sample(pane)
                || pane.model.error.is_some()
                || (!pane.model.loaded && !pane.chat.awaiting_transcript);
            facts.loaded = pane.model.error.is_none() && (pane.model.loaded || pane.chat.awaiting_transcript);
            facts.generation = pane.model.chat.generation;
            facts.transcript_end = transcript_end(pane);
            facts.settled = settled(tab, now);
            facts.unsettled = (!facts.settled).then(|| unrest(tab, now));
            let read = read(pane, goal);
            facts.wall = wall_now(now);
            facts.signal_time = read.signal_time;
            facts.user_prompt = read.user_prompt;
            facts.user_entered =
                read.user_prompt.and_then(|at| pane.chat.entered_at(pane.pinned_id(), pane.model.chat.generation, at));
            facts.nudge_prompt = read.nudge_prompt;
            facts.ended = read.ended;
            facts.empty = read.empty;
            facts.handover_started = pane.model.chat.prompt.is_some();
            facts.signal = read.signal;
            facts.wake = read.wake;
            facts.monitored = monitor_may_wake(pane);
            facts.reminder_answer = read.reminder_answer;
            facts.handover_turn = read.handover_turn;
            facts.earlier_signal = read.earlier_signal;
            facts.hook_stop = read.hook_stop;
            facts.interrupted = read.interrupted;
            facts.reminder_end = read.reminder_end;
            facts.reminder_history_unknown = read.reminder_history_unknown;
            let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
            facts.idle = goal.active() && may_write && rests(tab, now);
            // Also at an idle input with no turn end on record: the goal goes on from there
            // after a while, and then the gate's holds and the background work decide as ever.
            if goal.active() && (read.ended.is_some() || read.empty || facts.idle) {
                facts.agents = agents_running(pane);
                facts.background = live_shells(pane).next().is_some();
                facts.work_hold = work_hold(tab);
                facts.scanning = facts.work_hold == Some(crate::auto_handover::SCANNING);
                facts.hold = self.goal_hold(id, now, window_allows_writes);
            }
        }
        let finished_owned: Vec<(String, goal::JobOutcome)> = if facts.loaded {
            pane.model
                .mcp_tasks
                .iter()
                .filter(|task| {
                    task.status == McpStatus::Running
                        && task.worker_launch
                        && goal.holds_mcp(&task.id, task.tool.offset)
                })
                .filter_map(|task| {
                    let job = self.goal_jobs.get(&task.job)?;
                    if !task.matches_bridge_job(&job) {
                        return None;
                    }
                    let outcome = goal::JobOutcome::from_job(&job)?;
                    Some((task.job.clone(), outcome))
                })
                .collect()
        } else {
            Vec::new()
        };
        let finished_refs: Vec<(&str, goal::JobOutcome)> =
            finished_owned.iter().map(|(id, outcome)| (id.as_str(), *outcome)).collect();
        let tab = self.tabs.get_mut(id).unwrap();
        let (Some(goal), Some(pane)) = (&mut tab.goal, &tab.pane) else { return Step::Wait };
        let mcp = if facts.loaded { open_tasks(pane).collect::<Vec<_>>() } else { Vec::new() };
        facts.mcp = &mcp;
        facts.finished_jobs = &finished_refs;
        if !carrying && facts.session.is_some_and(|s| !s.eq_ignore_ascii_case(&goal.session)) {
            return Step::Gone;
        }
        if tab.term.ended.is_some() && goal.active() {
            goal.status = Status::Paused(goal::Paused::Exited);
            goal.hold = None;
            return Step::Changed;
        }
        if agent_view && goal.active() && !carrying {
            goal.step(&facts, now); // No main-session sample: stop timing a missing end.
            let changed = goal.hold.replace(WAIT_AGENT) != Some(WAIT_AGENT);
            return if changed { Step::Changed } else { Step::Wait };
        }
        goal.step(&facts, now)
    }

    /// After a change of state: a met goal is forgotten on disk (it is still shown in the tab).
    fn goal_settled(&mut self, id: u64) {
        let Some(goal) = self.tabs.get(id).and_then(|t| t.goal.as_ref()) else { return };
        if goal.status == Status::Met {
            let session = goal.session.clone();
            // Claude is told with the user's next message, once (until a goal is set or taken up again).
            if let Some(tab) = self.tabs.get_mut(id)
                && tab.goal_over == Over::None
            {
                tab.goal_over = Over::Pending(session.clone());
                tab.goal_over_tried = None;
            }
            self.goal_persist(&session, None);
        }
    }

    /// The goal was cleared and Claude was not told yet: it goes on ending its
    /// replies with a status line, and the turns it starts by itself (a background task's
    /// report) or that are typed in the terminal never carry the notice that goes in front of the
    /// user's next Chat message. So once the session rests the notice goes alone (owner,
    /// 2026-12-01: it kept replying WAITING, BLOCKED and MET after the goal was cleared). A met
    /// goal still waits for the user's next message: Claude ended it itself, and a turn of its own
    /// after every met goal would cost more than it saves. The same checks as a reminder; at most
    /// `OVER_TRIES` times, `OVER_RETRY` apart. True when the tab's state changed.
    fn goal_over_send(&mut self, id: u64, now: Instant, window_allows_writes: bool) -> bool {
        let Some(tab) = self.tabs.get(id) else { return false };
        let Over::Pending(session) = &tab.goal_over else { return false };
        let session = session.clone();
        let tried = tab.goal_over_tried;
        if !tab.goal_over_may_go()
            || tab.goal_sending.is_some()
            || tried.is_some_and(|(at, _)| now.saturating_duration_since(at) < OVER_RETRY)
            || self.goal_over_held(id, &session, now, window_allows_writes)
        {
            return false;
        }
        self.pump_terms();
        // What the pump brought (a turn of its own starting, a prompt drawn) is looked at again,
        // as for a reminder (review F30, 2026-12-01).
        if tab_resume_mismatch(self, id, &session) || self.goal_over_held(id, &session, now, window_allows_writes) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        tab.goal_over_tried = Some((now, tried.map_or(1, |(_, n)| n + 1)));
        let pane = tab.pane.as_mut().unwrap();
        let before = (pane.chat.error, pane.chat.retry);
        // With `echo_first` the send adds no notice of its own; it marks it told at the Enter of
        // a line that starts with it (`submission`). Staged as Switch's own paste, as the
        // rollover's ask is: a failed echo takes it back off Claude Code's input, the window's
        // pauses do not hold its deadline, a new goal cancels it, and it reports to no goal
        // (review F10, 2026-12-01).
        pane.chat.editor.set(goal::with_over_notice(OVER_BODY));
        pane.chat.echo_first = true;
        pane.chat.own_paste = Some((session, true));
        Self::chat_send(tab, now, false);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.echo_first = false;
        chat.own_paste = None;
        if chat.goal_echo_pending() {
            // On Claude Code's input: told at its Enter (`submission`), else taken back off it
            // and tried again later.
            return true;
        }
        if chat.queue.is_some() {
            // Held by the gate after all: taken back, so nothing of Switch's waits in the box.
            chat.stop_waiting();
        }
        if chat.goal_withdrawing() {
            return true;
        }
        // Told already (the demo), or not taken: nothing of Switch's stays in the box.
        chat.editor.set(String::new());
        chat.editor.clear_history();
        (chat.error, chat.retry) = before;
        true
    }

    /// Why the cleared goal's notice may not go alone now: what holds a reminder (the session not
    /// at rest, a draft, a card, open work, a handover being written or due, the rollover) and its
    /// own paste still on its way (review F32, 2026-12-01).
    fn goal_over_held(&self, id: u64, session: &str, now: Instant, window_allows_writes: bool) -> bool {
        let shown = self.tabs.active == Some(id);
        let Some(tab) = self.tabs.get(id) else { return true };
        let Some(pane) = &tab.pane else { return true };
        let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
        let handover = tab.in_place.is_some()
            || self.auto_handover_making(id)
            || self
                .compact
                .jobs
                .of(session)
                .is_some_and(|job| !matches!(job.state, crate::handover_jobs::State::Failed(_)));
        let info = &pane.model.chat;
        let context = info.context.filter(|_| !info.compacted);
        pane.model.agent.is_some()
            || pane.chat.goal_echo_pending()
            || pane.chat.goal_withdrawing()
            || !current_sample(pane)
            || info.pending.is_some()
            || !rests(tab, now)
            || held(tab, now, may_write, handover).is_some()
            // What the paste's own checks would take as an interruption is waited out first.
            || work_hold(tab).is_some()
            || agents_running(pane)
            || live_shells(pane).next().is_some()
            || tab.auto.note.as_ref().is_some_and(|note| note.session().eq_ignore_ascii_case(session))
            || context.is_some_and(|context| self.auto_handover_reached(tab, context, info.model.as_deref()))
    }

    /// The agent's rollover note is to be asked for (`auto_handover::Note::Ask`): sent once the
    /// session rests, and for a new process only after its background jobs finish. A terminal
    /// request is followed until its Enter goes (`Note::Sending`).
    pub(crate) fn rollover_ask_tick(&mut self, now: Instant, window_allows_writes: bool) -> bool {
        use crate::auto_handover::Note;
        if self.config.compact.trigger != claude_switch_core::rollover::Mode::Agent {
            // Switched back to the threshold meanwhile: nothing is asked.
            for tab in &mut self.tabs.list {
                tab.drop_rollover_note(now);
            }
            return false;
        }
        let asks: Vec<u64> = self.tabs.list.iter().filter(|t| t.rollover_watches()).map(|t| t.id).collect();
        let global_continue = self.config.compact.continue_in();
        let mut changed = false;
        for id in asks {
            if self.tabs.get(id).is_some_and(|t| {
                t.effective_continue_in(global_continue) == claude_switch_core::compact::ContinueIn::SameSession
            }) {
                if let Some(tab) = self.tabs.get_mut(id) {
                    changed |= tab.drop_rollover_note(now);
                }
                continue;
            }
            changed |= match self.tabs.get(id).and_then(|t| t.auto.note.as_ref()) {
                Some(Note::Sending { .. }) => self.rollover_sending(id, now),
                _ => self.rollover_ask(id, now, window_allows_writes),
            };
        }
        changed
    }

    /// A note is still to be asked for, or its ask is on its way, in some tab (the tick then polls).
    pub(super) fn rollover_asking(&self) -> bool {
        self.tabs.list.iter().any(Tab::rollover_watches)
    }

    /// The ask is on Claude Code's input: once the staging is over, entered means asked (the
    /// answer is the turn from `from` on); anything else means to be asked again. Decided from the
    /// staging's own outcome, never from what the box shows (review F1).
    fn rollover_sending(&mut self, id: u64, now: Instant) -> bool {
        use crate::auto_handover::Note;
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(Note::Sending { session, percent, since, from }) = tab.auto.note.clone() else { return false };
        let Some(pane) = tab.pane.as_mut() else { return false };
        let chat = &mut pane.chat;
        if chat.goal_echo_pending() || chat.goal_retry_pending() {
            return false;
        }
        let entered = chat.take_goal_outcome() == Some(GoalOutcome::Entered);
        tab.auto.note = Some(if entered {
            Note::Asked { session, from, at: now }
        } else {
            // Not entered (or nothing says it was): asked again once the session rests.
            Note::Ask { session, percent, since }
        });
        if entered {
            self.toast(format!("Context at {percent}%: automatic handover, asking the agent for its note…"), now);
        }
        true
    }

    fn rollover_ask(&mut self, id: u64, now: Instant, window_allows_writes: bool) -> bool {
        use crate::auto_handover::{ASK_WAIT, Note};
        let shown = self.tabs.active == Some(id);
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(Note::Ask { session, percent, since }) = tab.auto.note.clone() else { return false };
        // The same mode the hook's line and ask name (`auto_handover`): a new process also when
        // this tab cannot continue in place.
        let new_tab = !crate::auto_handover::rollover_in_place(self.config.compact.continue_in(), tab, &session);
        if now >= since + ASK_WAIT {
            // It could not be sent in time (Chat off, a draft left in the box, the window busy):
            // the rollover goes on without a note, as the fixed mode would have (review F5).
            tab.auto.note = Some(Note::Ready { session, note: None, elapsed: None });
            tab.auto.note_turn = None;
            tab.auto.stamp_again();
            return true;
        }
        if tab.resume_id.as_deref().is_none_or(|s| !s.eq_ignore_ascii_case(&session)) {
            return false;
        }
        let Some(pane) = &tab.pane else { return false };
        // The ask belongs in the main conversation. Only a new process must also wait for jobs.
        if pane.model.agent.is_some() || new_tab && rollover_ask_waits_for_jobs(tab) {
            // `ASK_WAIT` counts from the jobs' end, as before: a job longer than it must not end
            // the ask with no note. The card keeps the time the wait was first seen.
            tab.auto.ask_seen.get_or_insert(since);
            tab.auto.note = Some(Note::Ask { session, percent, since: now });
            return false;
        }
        tab.auto.ask_seen = None;
        let tab = self.tabs.get(id).unwrap();
        let pane = tab.pane.as_ref().unwrap();
        let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
        if tab.goal_sending.is_some()
            || tab.in_place.is_some()
            || !current_sample(pane)
            || pane.model.chat.pending.is_some()
            || !rests(tab, now)
            || held(tab, now, may_write, false).is_some()
            || self.auto_handover_making(id)
        {
            return false;
        }
        self.pump_terms();
        if tab_resume_mismatch(self, id, &session) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let pane = tab.pane.as_mut().unwrap();
        let from = transcript_end(pane);
        let text = claude_switch_core::rollover::ask(percent, new_tab);
        if tab.stream.is_some() {
            if !super::stream::say_text(tab, now, text) {
                return false;
            }
            tab.auto.note = Some(Note::Asked { session, from, at: now });
            return true;
        }
        let before = (pane.chat.error, pane.chat.retry);
        pane.chat.editor.set(text);
        // Staged and withdrawn as a goal's reminder is, but reporting to no goal (review F2).
        pane.chat.echo_first = true;
        pane.chat.own_paste = Some((session.clone(), new_tab));
        Self::chat_send(tab, now, false);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.echo_first = false;
        chat.own_paste = None;
        if chat.demo && chat.error.is_none() && chat.editor.text.is_empty() {
            // The demo has no CLI to show it.
            tab.auto.note = Some(Note::Asked { session, from, at: now });
            self.toast(format!("Context at {percent}%: automatic handover, asking the agent for its note…"), now);
            return true;
        }
        if chat.goal_echo_pending() {
            tab.auto.note = Some(Note::Sending { session, percent, since, from });
            return true;
        }
        if chat.queue.is_some() {
            // Held by the gate after all: taken back, so nothing of Switch's waits in the box.
            chat.stop_waiting();
        }
        if chat.goal_withdrawing() {
            // Being taken off Claude Code's input; asked again once that is over.
            return true;
        }
        // Not taken: nothing of Switch's stays in the box; asked again at the next look.
        chat.editor.set(String::new());
        chat.editor.clear_history();
        (chat.error, chat.retry) = before;
        false
    }

    /// Sends the reminder with the composer's own send. True when the tab's state changed.
    fn goal_send(&mut self, id: u64, now: Instant, window_allows_writes: bool) -> bool {
        // As for every send Chat makes by itself: the newest screen and the live records first.
        self.pump_terms();
        let Some(tab) = self.tabs.get(id) else { return false };
        let Some(goal) = &tab.goal else { return false };
        let session = goal.session.clone();
        if tab.resume_id.is_some()
            && self.recheck_tab_identity(id).is_none_or(|live| !live.eq_ignore_ascii_case(&session))
        {
            return false; // Not verified as the goal's session right now: looked at again next tick.
        }
        let hold = self.goal_hold(id, now, window_allows_writes);
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        // The goal's first message goes while background work runs (owner, 2026-12-02), and so
        // does the nudge about work that ran long (owner, 2026-12-03); the other reminders wait
        // for that work.
        let exempt = tab.goal.as_ref().is_some_and(Goal::jobs_exempt);
        // Either way the latest records must have been read: a turn a background report started
        // since the goal's step looked is seen there before the screen shows it (review C4).
        let stale = tab.pane.as_ref().is_none_or(|pane| !current_sample(pane));
        if !matches_session(tab, &session)
            || hold.is_some()
            || stale
            || !exempt && work_hold(tab).is_some()
            || tab.pane.as_ref().is_none_or(|p| {
                p.model.agent.is_some()
                    || !exempt
                        && (agents_running(p)
                            || live_shells(p).next().is_some()
                            || tab.goal.as_ref().is_some_and(|g| mcp_holds(p, g)))
            })
        {
            return false;
        }
        let text =
            tab.goal.as_mut().unwrap().prepare_reminder(self.config.chat.goal_wait_minutes, wall_now(now), local_hm);
        let pane = tab.pane.as_mut().unwrap();
        let (end, generation) = transcript_mark(pane);
        if tab.stream.is_some() {
            // JSON mode: the reminder is one message, written once, confirmed by its uuid; there is
            // no input line to see it on. The box (empty: `held` waits for a draft) is not used.
            if super::stream::say_text(tab, now, text) {
                tab.goal.as_mut().unwrap().sent(end, generation);
                super::limit_wait::goal_reminded(tab, wall_now(now));
                return true;
            }
            return false;
        }
        let before = (pane.chat.error, pane.chat.retry);
        pane.chat.editor.set(text);
        // Enter only once the input line shows the reminder: a permission prompt or a menu drawn
        // between the paste and Enter (a background agent's, say) never gets the Enter.
        pane.chat.echo_first = true;
        Self::chat_send(tab, now, false);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.echo_first = false;
        if chat.demo && chat.error.is_none() && chat.editor.text.is_empty() {
            // The demo has no CLI to show it.
            tab.goal.as_mut().unwrap().sent(end, generation);
            return true;
        }
        if chat.goal_echo_pending() {
            tab.goal_sending = Some((end, generation));
            return true;
        }
        if chat.queue.is_some() {
            // Held by the gate after all: taken back, so nothing of the goal's waits in the box.
            chat.stop_waiting();
        }
        if chat.goal_withdrawing() {
            tab.goal.as_mut().unwrap().failed();
            return true;
        }
        chat.editor.set(String::new());
        chat.editor.clear_history();
        (chat.error, chat.retry) = before;
        false
    }

    /// Keeps or forgets the goal's text for its session. While `marks.json` is read-only in this
    /// window nothing is saved, but this window's own marks change all the same: a goal cleared
    /// here must not be read back from them as a paused one.
    fn goal_persist(&mut self, session: &str, text: Option<&str>) {
        let changed = match text {
            Some(text) => self.marks.set_goal(session, text),
            None => self.marks.clear_goal(session),
        };
        if changed && !self.marks_read_only {
            self.save_marks();
        }
    }

    /// The dialog that sets or edits a tab's goal. Returns `true` when the dialog opened.
    pub(crate) fn goal_dialog(&mut self, id: u64) -> bool {
        if let Some(text) = self.native_goal(id) {
            self.dialog = Some(dialogs::name_dialog(
                if text.is_empty() { "Set goal" } else { "Edit goal" },
                &text,
                NameFor::Goal(id),
            ));
            return true;
        }
        let Some(tab) = self.tabs.get(id) else { return false };
        if goal_session(tab).is_none() {
            self.toast("A goal needs a Claude session this tab is verified to run.".into(), Instant::now());
            return false;
        }
        let text = tab.goal.as_ref().map_or("", |goal| goal.text.as_str());
        self.dialog =
            Some(dialogs::name_dialog(if text.is_empty() { "Set goal" } else { "Edit goal" }, text, NameFor::Goal(id)));
        true
    }

    /// Sets the tab's goal (blank text clears it). It starts running, with the counter at nought.
    pub(crate) fn set_goal(&mut self, now: Instant, id: u64, text: &str) {
        if self.native_goal(id).is_some() {
            let _ = self.set_native_goal(id, text);
            return;
        }
        self.goal_next = None;
        if goal::clean(text).is_none() {
            return self.clear_goal(id);
        }
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(session) = goal_session(tab) else { return };
        let Some(pane) = &tab.pane else { return };
        let Some(end) = main_end(pane) else { return self.toast(NOT_READ.into(), now) };
        let Some(mut goal) = Goal::new(text, &session, end, mcp_point(pane, end)) else { return };
        if pane.model.agent.is_none() {
            goal.measured_in(pane.model.chat.generation);
        }
        // An edit keeps the session's delivered protocol and open-task wait times.
        let goal = match &tab.goal {
            Some(old) => goal.replacing(old),
            None => goal,
        };
        tab.pane.as_mut().unwrap().chat.cancel_goal_echo(now);
        let text = goal.text.clone();
        tab.goal = Some(goal);
        tab.goal_over = Over::None;
        // A reminder of the goal before, still on its way, is not this goal's.
        tab.goal_sending = None;
        self.goal_persist(&session, Some(&text));
        self.toast("Goal set: Switch asks Claude to continue toward it after each turn.".into(), now);
    }

    pub(crate) fn clear_goal(&mut self, id: u64) {
        if self.native_goal(id).is_some() {
            let _ = self.set_native_goal(id, "");
            return;
        }
        self.goal_next = None;
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(goal) = tab.goal.take() else { return };
        // A goal that was never reminded left nothing to take back; a met one is told already or pending.
        if goal.exposed && tab.goal_over == Over::None {
            tab.goal_over = Over::Pending(goal.session.clone());
            tab.goal_over_tried = None;
        }
        if let Some(pane) = &mut tab.pane {
            pane.chat.cancel_goal_echo(Instant::now());
        }
        tab.goal_sending = None;
        self.goal_persist(&goal.session, None);
    }

    /// Pause, or Resume (which also takes a met goal up again).
    pub(crate) fn toggle_goal(&mut self, id: u64) {
        if self.native_goal(id).is_some() {
            return self.native_goal_action(id, TOGGLE);
        }
        self.goal_next = None;
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let (Some(goal), Some(pane)) = (&mut tab.goal, &mut tab.pane) else { return };
        if goal.pause() {
            pane.chat.cancel_goal_echo(Instant::now());
            tab.goal_sending = None;
            return;
        }
        // A met goal was forgotten on disk: taken up again, it is kept again.
        let met = goal.status == Status::Met;
        let Some(end) = main_end(pane) else { return self.toast(NOT_READ.into(), Instant::now()) };
        goal.resume(end, pane.attached_at());
        tab.goal_over = Over::None;
        if pane.model.agent.is_none() {
            goal.measured_in(pane.model.chat.generation);
        }
        let (session, text) = (goal.session.clone(), goal.text.clone());
        if met {
            self.goal_persist(&session, Some(&text));
        }
    }

    /// Stop on a turn is the user taking over: the goal pauses until Resume. (A message of the
    /// user's own does not pause it: owner, 2026-12-02.)
    pub(super) fn goal_user_took_over(tab: &mut Tab) {
        if let Some(goal) = &mut tab.goal {
            goal.pause();
        }
        if let Some(pane) = &mut tab.pane {
            pane.chat.cancel_goal_echo(Instant::now());
        }
        tab.goal_sending = None;
    }

    /// Switch's own handover took a Claude session on as `new`: in the tab `to`, the goal goes on
    /// there with its counter at nought, and the old session no longer has it.
    /// `handover` is what the handover told the new session: only a goal whose text its document
    /// names may take a status from that session's first turn.
    pub(crate) fn carry_goal(&mut self, old: &str, new: &str, to: u64, handover: Option<&goal::Handover>) {
        self.goal_next = None;
        let same = |goal: &Goal| goal.session.eq_ignore_ascii_case(old);
        let kept = self.tabs.list.iter().find_map(|tab| tab.goal.as_ref().filter(|goal| same(goal)).cloned());
        let carried = match kept {
            Some(goal) => goal.carried(new, handover),
            // No tab had it (the session was handed over from the list or the command line).
            None => self.marks.goal(old).and_then(|text| Goal::restored(text, new)),
        };
        for tab in &mut self.tabs.list {
            if tab.goal.as_ref().is_some_and(same) {
                tab.goal = None;
            }
        }
        // A goal set for the destination while the handover ran wins over the carried one.
        let mut text = carried.as_ref().map(|goal| goal.text.clone());
        if let Some(tab) = self.tabs.get_mut(to).filter(|_| carried.is_some())
            && tab.goal.is_none()
        {
            tab.goal = carried;
            tab.goal_over = Over::None;
            tab.goal_sending = None;
        } else if self.tabs.get(to).is_some_and(|tab| tab.goal.is_some()) {
            text = None;
        }
        // This window's marks change even when they cannot be saved (see `goal_persist`).
        let cleared = self.marks.clear_goal(old);
        if (text.is_some_and(|text| self.marks.set_goal(new, &text)) | cleared) && !self.marks_read_only {
            self.save_marks();
        }
    }

    /// Handover with a native session on either side: called when the destination's first prompt
    /// is accepted by its send gate. If the destination already has a goal, neither session is
    /// touched. Otherwise, if the original has an active goal, the destination gets a copy and in
    /// the same step the original's goal is paused (never cleared) with a note.
    pub(crate) fn copy_active_goal_on_handover(
        &mut self,
        source_id: &str,
        dest_id: &str,
        dest_tab: Option<u64>,
        handover: Option<&goal::Handover>,
        same_tab_active_goal: Option<&str>,
    ) {
        let dest_has_goal = self.marks.goal(dest_id).is_some_and(|g| !g.is_empty())
            || dest_tab.is_some_and(|tid| {
                self.tabs.get(tid).is_some_and(|t| t.goal.is_some())
                    || self.native_goal(tid).is_some_and(|g| !g.is_empty())
            });
        if dest_has_goal {
            return;
        }

        // Source must currently have an ACTIVE goal (or an active goal captured from the same tab
        // immediately before `continue_native_here` replaced it).
        let src_native_tab = self.native_tab_of(source_id).map(|t| t.id);
        let src_claude_tab = self
            .tabs
            .list
            .iter()
            .find(|t| t.goal.as_ref().is_some_and(|g| g.session.eq_ignore_ascii_case(source_id)))
            .map(|t| t.id);

        let active_text = if let Some(tid) = src_native_tab {
            self.native_goal_active(tid).then(|| self.native_goal(tid)).flatten().filter(|g| !g.is_empty())
        } else if let Some(tid) = src_claude_tab {
            self.tabs
                .get(tid)
                .and_then(|t| t.goal.as_ref())
                .filter(|g| g.active() && !g.text.is_empty())
                .map(|g| g.text.clone())
        } else {
            same_tab_active_goal.filter(|g| !g.trim().is_empty()).map(str::to_owned)
        };
        let Some(goal_text) = active_text else {
            return;
        };

        // Install a copy onto the destination first; only pause the original if that succeeds.
        let dest_is_native = claude_switch_core::native_lock::valid_native_id(dest_id)
            || dest_tab.is_some_and(|tid| self.tabs.get(tid).is_some_and(|t| t.native.is_some()));
        let copied = if dest_is_native {
            match dest_tab {
                Some(tid) => self.copy_active_goal_to_native_tab(tid, &goal_text),
                None => {
                    let changed = self.marks.set_native_goal(dest_id, &goal_text);
                    if changed && !self.marks_read_only {
                        self.save_marks();
                    }
                    changed
                }
            }
        } else {
            let carried = Goal::new(&goal_text, dest_id, 0, 0).and_then(|g| g.carried(dest_id, handover));
            if let Some(carried_goal) = carried {
                if let Some(tid) = dest_tab
                    && let Some(tab) = self.tabs.get_mut(tid)
                    && tab.goal.is_none()
                {
                    tab.goal = Some(carried_goal);
                    tab.goal_over = Over::None;
                    tab.goal_sending = None;
                }
                if self.marks.set_goal(dest_id, &goal_text) && !self.marks_read_only {
                    self.save_marks();
                }
                true
            } else {
                false
            }
        };
        if !copied {
            return;
        }

        // In the same step, pause the original's goal with a note (NEVER clear it).
        self.goal_next = None;
        if let Some(tid) = src_native_tab {
            self.pause_native_tab_goal(tid, "Copied to the handover session");
        } else if let Some(tid) = src_claude_tab
            && let Some(tab) = self.tabs.get_mut(tid)
        {
            if let Some(goal) = tab.goal.as_mut() {
                goal.pause_handed_over();
            }
            if let Some(pane) = tab.pane.as_mut() {
                pane.chat.cancel_goal_echo(Instant::now());
            }
            tab.goal_sending = None;
        }
    }

    fn goal_items(&self, id: u64) -> Vec<Item<u32>> {
        let goal = self.tabs.get(id).and_then(|tab| tab.goal.as_ref());
        let native = self.native_goal(id);
        let paused = native.is_some() && !self.native_goal_active(id);
        let exists = goal.is_some() || native.is_some_and(|t| !t.is_empty());
        let exhausted = paused && self.native_goal_exhausted(id);
        let toggle = match goal.map(|goal| &goal.status) {
            _ if exhausted => "Resume goal with fresh budget",
            _ if self.native_goal_active(id) => "Pause goal",
            Some(Status::Active | Status::Waiting(_)) => "Pause goal",
            Some(Status::Paused(Paused::Blocked(_))) => "Resume goal (no longer blocked)",
            Some(Status::Met) => "Take goal up again",
            _ => "Resume goal",
        };
        vec![
            Item::new(EDIT, if exists { "Edit goal…" } else { "Set goal…" }),
            Item::new(
                if exhausted {
                    crate::native_chat::goal::FRESH
                } else if paused {
                    crate::native_chat::goal::RESUME
                } else {
                    TOGGLE
                },
                toggle,
            )
            .enabled(exists),
            Item::new(if paused { crate::native_chat::goal::END_PAUSED } else { CLEAR }, "Clear goal").enabled(exists),
        ]
    }

    /// The tab menu's goal entries, with ids from `base`.
    pub(crate) fn goal_tab_items(&self, id: u64, base: u32) -> Vec<Item<u32>> {
        let native = self.native_goal(id);
        let can =
            native.is_some() || self.tabs.get(id).is_some_and(|tab| tab.goal.is_some() || goal_session(tab).is_some());
        let goal = native.is_some_and(|t| !t.is_empty()) || self.tabs.get(id).is_some_and(|tab| tab.goal.is_some());
        let mut items = self.goal_items(id);
        // Without a goal the menu has the one entry that sets it.
        items.truncate(if goal { items.len() } else { 1 });
        for item in &mut items {
            item.id += base;
            item.enabled &= can;
        }
        items
    }

    /// A goal entry chosen in a menu: `item` counts from the first entry.
    pub(crate) fn goal_chosen(&mut self, id: u64, item: u32) {
        if item != EDIT && self.native_goal(id).is_some() {
            return self.native_goal_action(id, item);
        }
        match item {
            EDIT => {
                let _ = self.goal_dialog(id);
            }
            TOGGLE => self.toggle_goal(id),
            CLEAR => self.clear_goal(id),
            _ => {}
        }
    }

    /// The chip's menu in Chat.
    pub(super) fn goal_menu(&mut self) {
        let Some(tab) = self.tabs.shown() else { return };
        let id = tab.id;
        let anchor = self.hits.iter().find_map(|(r, t)| (*t == Target::Chat(Control::Goal)).then_some(*r));
        let Some(anchor): Option<Rect> = anchor else { return };
        let items = self.goal_items(id);
        self.menu = Some((MenuKind::Chat(id, MenuMode::Goal), Menu::new(items, 0.0, 0.0, false).around(anchor)));
    }
}

#[cfg(test)]
mod tests;
