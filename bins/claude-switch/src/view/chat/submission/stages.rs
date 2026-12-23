use std::time::Instant;

use super::super::question::screens;
use super::{COMMAND_INTERRUPTED, Chat, IMAGE_INTERRUPTED, Tab, busy_title, clean_prompt, screen};

#[derive(Clone, Copy)]
pub(super) struct Stamp {
    pub epoch: u64,
    pub(super) generation: u64,
    pub(super) prompt: Option<u64>,
    pub(super) latest: Option<(u64, super::ChatPhase)>,
    pub(super) delivery: Option<u64>,
}

impl Stamp {
    pub fn at(tab: &Tab) -> Self {
        let pane = tab.pane.as_ref().unwrap();
        Self {
            epoch: pane.chat.output_epoch,
            generation: pane.model.chat.generation,
            prompt: pane.model.chat.prompt,
            latest: pane.model.chat.latest,
            delivery: pane.model.chat.delivery,
        }
    }

    pub fn matches(self, tab: &Tab) -> bool {
        let next = Self::at(tab);
        self.generation == next.generation && self.prompt == next.prompt
    }
}

pub(super) enum Completion {
    Message(String),
    Command { line: String, from_editor: bool },
}

pub(super) struct EchoWait {
    pub blocked: Option<Instant>,
    pub stamp: Stamp,
    pub due: Instant,
    pub line: String,
    pub from_editor: bool,
    pub rename: bool,
    /// A rename's line as last read on the input (`Exact` or `Other`), for terminal input that
    /// ends the wait.
    pub read: Reading,
}

/// What the input last showed of a rename Chat typed, read at rest or not: its exact line, the
/// first rows of its line as last read exactly (what a Ctrl+U that clears only the cursor's row
/// leaves), or neither. Unread inputs (a prompt over it) keep the last reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Reading {
    Exact,
    FirstRows,
    #[default]
    Other,
}

impl Reading {
    /// What a rename that stopped being followed leaves, by this reading.
    pub(super) fn left(self) -> CommandResult {
        match self {
            Reading::Exact => CommandResult::Left,
            Reading::FirstRows => CommandResult::Partial,
            Reading::Other => CommandResult::Other,
        }
    }
}

/// A command Chat typed on its own (a button's, a handover's `/clear`, a `/rename`), followed
/// after its keys until Claude Code took it; else exactly its text is taken off the input again.
pub(super) struct Owned {
    pub line: String,
    /// The session and prompt the keys went to: a Ctrl+U goes only while they are the same.
    pub stamp: Stamp,
    pub step: OwnedStep,
    /// The output epoch of the last key: a reading of the screen counts once it is newer.
    pub epoch: u64,
    /// The step's own deadline (`Entered`), and the latest moment for the whole of it.
    pub due: Instant,
    pub last: Instant,
    /// When it was last looked at: time a turn runs meanwhile does not count against `last`.
    pub seen: Instant,
    /// For a rename, only intervals between at-rest input samples count against `last`.
    pub was_resting: bool,
    /// Switch's queued session name pauses its deadline while an interaction hides its input.
    pub rename: bool,
    /// A rename's rows as last read exactly on the input (`screen::rename_layout`): what is left
    /// of them after a Ctrl+U that clears only the cursor's row is still its own.
    pub rows: Vec<String>,
    /// A rename's input as last read.
    pub read: Reading,
    pub goal: Option<GoalPaste>,
}

pub(super) struct GoalPaste {
    pub session: String,
    /// A goal's reminder (it reports to the tab's goal); false for Switch's other own message,
    /// the rollover's ask, which no goal counts or waits for (review F2, 2026-12-01).
    pub for_goal: bool,
    /// Whether an already running background job interrupts this paste before Enter.
    pub wait_for_jobs: bool,
    /// Shell launches the goal already waited out before allowing this paste.
    pub shells: std::collections::BTreeSet<claude_switch_core::transcript::ItemId>,
    /// The first fresh marker seen during echo, never inferred during withdrawal.
    pub marker: Option<String>,
    pub retry_on_clean: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnedStep {
    /// Enter went: the input must let go of the line.
    Entered,
    /// The line is to be taken off the input (Ctrl+U), only while the input shows exactly it.
    Withdraw { presses: u8 },
}

/// What became of a goal reminder Chat pasted. Only `Entered` counts it as sent: an outcome the
/// staging did not record (an echo cut short by terminal input, say) is never inferred from the
/// box's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view::chat) enum GoalOutcome {
    /// Enter went on its fresh echo.
    Entered,
    /// Not entered: a delivery won the input and the reminder was taken off it again. It does not
    /// count, and the goal tries again when the gate allows.
    Recovered,
    /// Not entered: something came between its paste and its Enter (a question, a permission
    /// prompt, an agent's view, new background work) and it was taken off a clear input. It does
    /// not count; the goal sends it again a little later (`Goal::withdrawn`).
    Withdrawn,
    /// Not entered, and maybe left on the input, or no longer followed.
    Failed,
}

/// What became of the last command Chat typed on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view::chat) enum CommandResult {
    /// Claude Code took it: the input let go of it after Enter.
    Taken,
    /// It was not entered, and nothing of it is left on the input.
    Withdrawn,
    /// It may be left on the input (the input shows other text, or could not be read). For a
    /// rename: its exact line was the last thing read there.
    Left,
    /// A rename's first rows are left on the input: the start of its line, not all of it.
    Partial,
    /// A rename's line is not on the input, which shows other text or could not be read: whether
    /// Claude Code took it is not known.
    Other,
    /// Following stopped after its Enter (terminal input, another session): most likely taken,
    /// but nobody saw it go.
    Unknown,
}

/// A pasted message waiting to show on the input before Enter.
pub(super) struct LinesWait {
    pub blocked: Option<Instant>,
    pub stamp: Stamp,
    pub due: Instant,
    pub expected: String,
    pub text: String,
    pub images: Vec<u32>,
    pub into_turn: bool,
    /// Unattended goal reminder pasted from a verified empty idle prompt.
    pub goal: Option<GoalPaste>,
    /// A command for Claude Code's shell mode: the input shows it as `! command`.
    pub shell: bool,
}

pub(super) struct EnterOnly {
    pub stamp: Stamp,
    pub expected: String,
    pub completion: Completion,
    pub images: Vec<u32>,
    pub into_turn: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Recovery {
    Picture(Stamp),
    Command(Stamp),
    Manual(Stamp, bool),
}

impl Recovery {
    fn stamp(self) -> Stamp {
        match self {
            Self::Picture(stamp) | Self::Command(stamp) | Self::Manual(stamp, _) => stamp,
        }
    }

    pub fn after_input(self, epoch: u64) -> Self {
        let stamp = Stamp { epoch, ..self.stamp() };
        match self {
            Self::Picture(_) => Self::Picture(stamp),
            Self::Command(_) => Self::Command(stamp),
            Self::Manual(_, picture) => Self::Manual(stamp, picture),
        }
    }

    pub fn notice(self) -> &'static str {
        match self {
            Self::Picture(_) => IMAGE_INTERRUPTED,
            Self::Command(_) => COMMAND_INTERRUPTED,
            Self::Manual(_, true) => {
                "Nothing was sent: the CLI may hold pictures or pasted text. Check the terminal, then send again."
            }
            Self::Manual(_, false) => "Text may still be on the CLI input line. Check the terminal before sending.",
        }
    }
}

/// The message Chat last submitted, kept until the CLI's input shows idle again or the terminal
/// gets other input: interrupted before any answer, Claude Code puts it back on its input.
pub(super) struct Sent {
    /// The expected text, separate from any image markers.
    pub expected: String,
    /// The draft's text.
    pub text: String,
    pub images: Vec<u32>,
    /// A goal reminder is never returned to the user as a draft.
    pub goal: bool,
    pub paste_marker: Option<String>,
    pub paste_id: Option<u64>,
}

/// The CLI's input being emptied of a message it put back: one Ctrl+U at a time, each after
/// newer output than the one before.
pub(super) struct Takeback {
    pub epoch: u64,
    pub presses: u8,
    pub due: Instant,
    /// Which of the sent messages the input shows.
    pub index: usize,
    /// The output epoch of a first reading of the input as empty while output still came: a
    /// second one of newer output confirms it.
    pub clean: Option<u64>,
}

/// A slash command held for a moment because the CLI's prompt was not quiet yet.
pub(super) struct CommandWait {
    pub due: Instant,
    pub line: String,
    pub from_editor: bool,
}

#[derive(Default)]
pub(in crate::view::chat) struct Staging {
    pub(super) echo: Option<EchoWait>,
    pub(super) lines: Option<LinesWait>,
    pub(super) retry: Option<EnterOnly>,
    pub(super) recovery: Option<Recovery>,
    /// The messages Chat submitted since the last one sent at an idle input (those sent while
    /// its turn ran follow it): any of them may be the one Claude Code puts back after a Stop.
    pub(super) sent: Vec<Sent>,
    /// Stop went since the last of them: text left on the input that is none of them is said.
    pub(super) stopped: bool,
    pub(super) takeback: Option<Takeback>,
    pub(super) command: Option<CommandWait>,
    /// A command Chat typed on its own, followed until Claude Code took it or it is withdrawn.
    pub(super) owned: Option<Owned>,
    /// What became of the goal reminder Chat last pasted, set where its staging ends and taken
    /// by the goal (`None` while it is on its way, or when nothing says it went).
    pub(super) goal_outcome: Option<GoalOutcome>,
    /// A command whose following ended while the input could not be read (taken for run): should
    /// the input later show exactly its line at rest, the box says so.
    pub(super) unseen: Option<String>,
    /// What became of the last such command (for the one who asked for it, a `/rename`).
    pub(in crate::view::chat) result: Option<CommandResult>,
}

impl Staging {
    /// The five seconds Claude Code has to show what Chat typed do not pass while the window
    /// takes no writes (minimized, a dialog or menu over it): the Enter could not go then
    /// anyway, and giving up would leave the text on the input (after a handover's `/clear`,
    /// the handover itself, with the session already cleared). A managed `/rename` keeps its
    /// own rule (it is withdrawn and tried again).
    pub(super) fn hold_echo(&mut self, now: Instant, may_write: bool) {
        let hold = |due: &mut Instant, blocked: &mut Option<Instant>| {
            if !may_write {
                blocked.get_or_insert(now);
            } else if let Some(since) = blocked.take() {
                *due += now.saturating_duration_since(since);
            }
        };
        // A goal's paste expires even while blocked. Each ordinary wait owns its own clock.
        if let Some(wait) = self.lines.as_mut().filter(|wait| wait.goal.is_none()) {
            hold(&mut wait.due, &mut wait.blocked);
        }
        if let Some(wait) = self.echo.as_mut().filter(|wait| !wait.rename) {
            hold(&mut wait.due, &mut wait.blocked);
        }
    }
}

impl Chat {
    pub(in crate::view::chat) fn waiting(&self) -> Option<&'static str> {
        self.waiting_kind(true)
    }

    pub(in crate::view::chat) fn user_waiting(&self) -> Option<&'static str> {
        self.waiting_kind(false)
    }

    fn waiting_kind(&self, include_rename: bool) -> Option<&'static str> {
        if self.staging.echo.as_ref().is_some_and(|echo| include_rename || !echo.rename) {
            Some("Waiting for Claude Code to show the command on its input line…")
        } else if self.staging.lines.is_some() {
            Some("Waiting for Claude Code to show the message on its input line…")
        } else if let Some(wait) = &self.image_wait {
            Some(if wait.preparing() {
                "Preparing pasted pictures…"
            } else {
                "Waiting for Claude Code to confirm the pasted pictures…"
            })
        } else if self.staging.takeback.is_some() {
            Some("Taking your message back from Claude Code's input…")
        } else if self.staging.command.is_some() {
            Some("Waiting for Claude Code's prompt to run the command…")
        } else if self.mode_step.is_some() {
            // Part of the chat's work, so it also ends in a hidden tab.
            Some("Waiting for Claude Code to change the permission mode…")
        } else if let Some(step) = &self.effort_step {
            Some(step.notice())
        } else {
            self.question_notice()
        }
    }

    /// The last message's turn is over or under way for good: nothing to take back.
    pub(in crate::view::chat) fn forget_sent(&mut self) {
        if self.staging.takeback.is_none() {
            self.staging.sent.clear();
            self.staging.stopped = false;
        }
    }

    /// A slash command's keys are on their way or followed: waiting for its prompt, its echo, or
    /// (one Chat typed on its own) for Claude Code to take it.
    pub(in crate::view::chat) fn command_in_flight(&self) -> bool {
        self.staging.command.is_some() || self.staging.echo.is_some() || self.staging.owned.is_some()
    }

    pub(crate) fn enter_only(&self) -> bool {
        self.staging.retry.is_some()
    }

    pub(in crate::view::chat) fn recovery_notice(&self) -> Option<&'static str> {
        self.staging.recovery.map(Recovery::notice)
    }

    pub(in crate::view::chat) fn quiet(&self, now: Instant) -> bool {
        self.last_output.is_some_and(|at| now.saturating_duration_since(at) >= crate::view::chat::QUIET)
    }
}

pub(super) fn recovery_ready(tab: &Tab, now: Instant, recovery: Recovery) -> bool {
    let chat = &tab.pane.as_ref().unwrap().chat;
    // A freshly rendered clean row after the wait (or a direct terminal key) is required.
    // The same empty screen snapshot that preceded the first write is not clearance.
    chat.output_epoch != recovery.stamp().epoch
        && chat.quiet(now)
        && clean_prompt(&tab.term.screen)
        && !screen::working(&tab.term.screen)
        && !busy_title(&tab.program_title)
        && chat.pending_call(&tab.pane.as_ref().unwrap().model.chat, &tab.term.screen).is_none()
        && !chat.identity_unverified
        && !chat.bell
        && !chat.slash
}

pub(super) fn can_confirm(tab: &Tab, now: Instant, stamp: Stamp, into_turn: bool) -> bool {
    confirms(tab, now, stamp, into_turn, false)
}

/// As [`can_confirm`], for a Ctrl+U that takes a command Chat typed on its own off the input: the
/// command's own tracking (`Reason::Slash`, set once its Enter went) does not stop it.
pub(super) fn can_withdraw(tab: &Tab, now: Instant, stamp: Stamp) -> bool {
    confirms(tab, now, stamp, false, true)
}

/// A managed rename already owns its input. Unlike a new send, its safety does not depend on
/// an empty prompt, a transcript prompt offset that can move as the reader catches up, or an old
/// Chat notice. A screen interaction or ambiguous session still precludes any key.
pub(super) fn rename_input(tab: &Tab) -> bool {
    let pane = tab.pane.as_ref().unwrap();
    let chat = &pane.chat;
    let screen = &tab.term.screen;
    pane.model.error.is_none()
        && !chat.identity_unverified
        && tab
            .cli_rename
            .as_ref()
            .is_some_and(|job| tab.session.as_deref() == Some(job.session.as_str()) && tab.resume_id == tab.session)
        && tab.term.ended.is_none()
        && (chat.demo || chat.scripted() || tab.term.running())
        && !screen.modes().alt_screen
        && (chat.demo || screen.modes().bracketed_paste)
        && !busy_title(&tab.program_title)
        && !screen::working(screen)
        && chat.question_notice().is_none()
        && !screens::list_has_keys(screen)
        && !screens::agent_shown(screen)
        && chat.question.cli_agent.is_none()
        && !screen::menu(screen)
        && !screens::permission_like(screen)
}

fn confirms(tab: &Tab, now: Instant, stamp: Stamp, into_turn: bool, slash: bool) -> bool {
    let pane = tab.pane.as_ref().unwrap();
    let modes = tab.term.screen.modes();
    let (gate, reason) = pane.chat.tick_decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    stamp.matches(tab)
        && pane.model.error.is_none()
        && (reason.is_none() || slash && reason == Some(super::Reason::Slash))
        && gate != super::Gate::Ended
        && !modes.alt_screen
        && (pane.chat.demo || modes.bracketed_paste)
        // A call the running turn records meanwhile is the turn's: it does not stop a message
        // going into it (a permission prompt, a menu or the alternate screen still do). Nor
        // does a call the idle input showed to be over, also in a frame whose input cannot be
        // read (caught half drawn): every key that follows waits for the input to show what
        // Chat wrote, and a prompt, question or menu drops that note (`Chat::settle`).
        && (into_turn || pane.model.chat.pending.is_none() || pane.chat.noted_over(&pane.model.chat))
        && !screens::list_has_keys(&tab.term.screen)
        && !screens::agent_shown(&tab.term.screen)
        && pane.chat.question.cli_agent.is_none()
        && !screen::menu(&tab.term.screen)
        && (into_turn || !(busy_title(&tab.program_title) || screen::working(&tab.term.screen)))
}

/// Before Enter, the input must show both the confirmed pictures and the text. Claude Code may
/// collapse the text to a paste marker, including a long single line going into a running turn.
pub(super) fn shows_sent(tab: &Tab, expected: &str, images: &[u32], allow_single_line_marker: bool) -> bool {
    if !tab.pane.as_ref().is_some_and(|p| p.chat.demo) && !screen::editor_cursor(&tab.term.screen, false) {
        return false;
    }
    if images.is_empty() {
        shown_exactly(tab, expected) || allow_single_line_marker && screen::shows_lines(&tab.term.screen, expected)
    } else {
        screen::shows_picture_input(&tab.term.screen, images, expected, true)
    }
}

/// The input shows `expected` and nothing else, as Claude Code draws it: of accents and joined emoji
/// only what it draws is compared (`screen::as_drawn`), in a message and in a slash command's words
/// alike, else the Enter would wait for an echo that cannot come. What must be exactly that text asks
/// `screen::rename_echo` or `screen::exact_command`.
pub(super) fn shown_exactly(tab: &Tab, expected: &str) -> bool {
    if expected.contains(['\r', '\n']) || expected.contains(screen::PASTES_APART) {
        return screen::shows_lines(&tab.term.screen, expected);
    }
    // The screen leaves out trailing whitespace and wraps lines wider than the terminal.
    let expected = expected.trim();
    let matches = |text| screen::shows_line(&tab.term.screen, text);
    matches(expected) || expected.contains('\t') && matches(&expected.replace('\t', " "))
}
