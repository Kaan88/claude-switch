//! The only composer PTY writes. Pictures are staged one at a time, with a screen check between keys.
pub(super) mod effort_step;
pub(super) mod mode;
pub(super) mod order;
mod report;
pub(in crate::view) mod screen;
mod stages;

use std::time::{Duration, Instant};

use claude_switch_core::goal;
use claude_switch_core::transcript::ChatInfo;

use super::{Chat, ChatPhase, Chip, Drawer, Gate, Reason, clipboard};
use crate::auto_handover::Cover;
use crate::{state::AppState, tabs::Tab};
#[cfg(test)]
pub(super) use report::reported_ultracode;
pub(super) use report::{CliReport, local_reports, ultracode_command};
use screen::{clean_prompt, idle_slash_prompt, new_image_marker, prompt};
pub(super) use stages::Staging;
pub(super) use stages::{CommandResult, GoalOutcome};
use stages::{
    CommandWait, Completion, EchoWait, EnterOnly, GoalPaste, LinesWait, Owned, OwnedStep, Reading, Recovery, Sent,
    Stamp, Takeback, can_confirm, can_withdraw, recovery_ready, rename_input, shown_exactly, shows_sent,
};

/// Claude Code reads the clipboard's picture through a helper process on Windows, which can take
/// seconds; the wait ends at once when anything else changes.
pub(super) const IMAGE_TIMEOUT: Duration = Duration::from_secs(20);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(20);
const PREPARE_TIMED_OUT: &str = "Chat timed out preparing a pasted picture. Draft kept.";
pub(super) const ECHO_TIMEOUT: Duration = Duration::from_secs(5);
/// The wait for several lines (or a paste marker) to show: `ECHO_TIMEOUT`, and one second more per
/// 10,000 UTF-16 units, up to 20 seconds, so that a long in-place handover pasted whole has the
/// time a terminal needs to take it.
pub(super) fn lines_timeout(text: &str) -> Duration {
    let extra = (text.encode_utf16().count() / 10_000).min(15) as u64;
    ECHO_TIMEOUT + Duration::from_secs(extra)
}
/// How long a slash command waits for the CLI's prompt to go quiet before it is refused.
const COMMAND_WAIT: Duration = Duration::from_secs(3);
/// How long one Ctrl+U may take to show, and how many a put-back message may need.
const TAKEBACK_STEP: Duration = Duration::from_secs(2);
const TAKEBACK_KEYS: u8 = 40;
const CLEAR_LINE: &[u8] = b"\x15";
const TAKEN_BACK: &str = "Stopped before Claude answered. Your message is back in the box.";
const TAKEN_BACK_PICTURE: &str =
    "Stopped before Claude answered. Your message is back in the box; paste any pictures again.";
const TAKEBACK_FAILED: &str =
    "Claude Code put your last message back on its input and Chat could not clear it. Clear it in the terminal.";
const TAKEBACK_HELD: &str = "Claude Code put your last message back on its input. Chat left it there, as the message \
     box holds a draft: send or clear it in the terminal, then send the draft.";
const TAKEBACK_OTHER: &str = "After the stop, Claude Code's input holds text that is not a message Chat sent. Send or \
     clear it in the terminal; a held draft goes once the input is empty.";
const TAKEBACK_ALIKE: &str = "Claude Code put a message back on its input, and Chat sent more than one that looks like it \
     there, so it left it alone. Send or clear it in the terminal; a held draft goes once the input is empty.";
const TAKEBACK_UNSURE: &str = "Stopped before Claude answered. Your message is back in the box, but Claude Code kept \
     drawing: check that its input is empty before you send.";
const IMAGE_KEY: &[u8] = b"\x1bv";
pub(super) const CHECK: &str = "Open the terminal to check";
/// A guarded `/clear` whose session changed since the handover was saved (`ClearGuard`).
pub(super) const CLEAR_CHANGED: &str = "The session changed after the handover was saved, so /clear was not sent.";
/// A guarded `/clear` whose handover stopped before its Enter.
pub(super) const CLEAR_STOPPED: &str = "The handover stopped, so its /clear was not entered.";
pub(super) const COMPACT_STOPPED: &str = "The compaction stopped, so its /compact was not entered.";
/// A guarded `/clear` with something of the user's in the box or typed since its keys.
pub(super) const CLEAR_INPUT: &str =
    "Something was typed or is waiting in the box, so the handover's /clear was not entered.";
pub(super) const COMPACT_INPUT: &str = "Something was typed or is waiting in the box, so /compact was not entered.";
pub(crate) const WITHHELD_INPUT: &str = "something was typed or left in the box before /clear was entered";
pub(crate) const WITHHELD_COMPACT_INPUT: &str = "something was typed or left in the box before /compact was entered";
/// For the handover's step (`Chat::clear_withheld`).
pub(crate) const WITHHELD_CHANGED: &str = "the old session changed after the handover was saved";
/// The transcript ended in a record still being written when `/clear` was to be typed.
pub(in crate::view::chat) const CLEAR_UNSETTLED: &str =
    "Claude Code is still writing the session's last record. The handover's /clear waits for it.";
pub(crate) const WITHHELD_NOT_TAKEN: &str = "Claude Code did not take /clear";
pub(crate) const WITHHELD_COMPACT_NOT_TAKEN: &str = "Claude Code did not take /compact";
/// The handover's `/clear` did not show on the input in time, so its Enter was never written.
/// Once Switch has taken exactly that line back off, the handover types it again
/// (`in_place::CLEAR_TRIES`): a busy screen (a subagent's output, a goal's line) can hold the echo.
pub(crate) const WITHHELD_NOT_SHOWN: &str = "Claude Code did not show /clear on its input line in time";
pub(crate) const WITHHELD_COMPACT_NOT_SHOWN: &str = "Claude Code did not show /compact on its input line in time";
/// Terminal input while the handover's `/clear` waited for its Enter: Switch let go of it.
pub(crate) const WITHHELD_TERMINAL: &str = "you typed in the terminal while the handover's /clear waited for its \
    Enter, so Switch did not enter it (if your own Enter ran it, the session was cleared without the handover)";
pub(crate) const WITHHELD_COMPACT_TERMINAL: &str = "you typed in the terminal while /compact waited for its Enter, \
    so Switch did not enter it";
/// Terminal input while Switch took back a `/clear` that Claude Code did not take after its Enter.
pub(crate) const WITHHELD_TERMINAL_NOT_TAKEN: &str = "Claude Code did not take /clear after its Enter, and you \
    typed in the terminal while Switch was taking it back off, so /clear may still be on the CLI input (if your own \
    Enter ran it, the session was cleared without the handover)";
pub(crate) const WITHHELD_COMPACT_TERMINAL_NOT_TAKEN: &str = "Claude Code did not take /compact after its Enter, and \
    you typed in the terminal while Switch was taking it back off, so /compact may still be on the CLI input";
/// Terminal input while Switch took back a `/clear` that never showed in time (no Enter of
/// Switch's was written; only the user's own Enter could have run it).
pub(crate) const WITHHELD_TERMINAL_NOT_SHOWN: &str = "/clear did not show on the CLI input in time, and you typed in the terminal while Switch was taking it back off, so /clear may still be on the CLI input (if your own Enter ran it, the session was cleared without the handover)";
pub(crate) const WITHHELD_COMPACT_TERMINAL_NOT_SHOWN: &str = "/compact did not show on the CLI input in time, and you typed in the terminal while Switch was taking it back off, so /compact may still be on the CLI input";
/// Terminal input while Switch took back a `/clear` whose Enter could not be written.
pub(crate) const WITHHELD_TERMINAL_ENTER_FAILED: &str = "the Enter for /clear could not be written to the \
    terminal, and you typed in the terminal while Switch was taking it back off, so /clear may still be on the CLI \
    input (if your own Enter ran it, the session was cleared without the handover)";
pub(crate) const WITHHELD_COMPACT_TERMINAL_ENTER_FAILED: &str = "the Enter for /compact could not be written to the \
    terminal, and you typed in the terminal while Switch was taking it back off, so /compact may still be on the CLI \
    input";
/// The Enter of `/clear` reported a failure, yet the input was found empty before any Ctrl+U.
pub(crate) const WITHHELD_ENTER_UNSURE: &str = "the Enter for /clear reported a failure, but the CLI input was \
    then empty, so /clear may have run (if it did, the session was cleared without the handover)";
pub(crate) const WITHHELD_COMPACT_ENTER_UNSURE: &str = "the Enter for /compact reported a failure, but the CLI input \
    was then empty, so /compact may have run";
pub(super) const CLEAR_MAY_HAVE_RUN: &str =
    "The Enter for the handover's /clear reported a failure, but the input is empty: /clear may have run.";
pub(super) const COMPACT_MAY_HAVE_RUN: &str =
    "The Enter for /compact reported a failure, but the input is empty: /compact may have run.";
/// The Enter of the handover's `/clear` could not be written.
pub(crate) const WITHHELD_ENTER_FAILED: &str =
    "the Enter for /clear could not be written to the terminal, so /clear was taken off the input again";
pub(crate) const WITHHELD_COMPACT_ENTER_FAILED: &str =
    "the Enter for /compact could not be written to the terminal, so /compact was taken off the input again";
pub(crate) const WITHHELD_CLEAR_LEFT: &str =
    "the Enter for /clear could not be written to the terminal, and /clear is still on the CLI input";
pub(crate) const WITHHELD_COMPACT_LEFT: &str =
    "the Enter for /compact could not be written to the terminal, and /compact is still on the CLI input";
/// In the box when the handover's `/clear` is left on the CLI input.
pub(super) const CLEAR_LEFT: &str =
    "The handover's /clear could not be entered and is still on the CLI input: clear it in the terminal.";
pub(super) const COMPACT_LEFT: &str =
    "/compact could not be entered and is still on the CLI input: clear it in the terminal.";
pub(super) const NO_QUIET_PROMPT: &str =
    "Claude Code's prompt is not ready, so nothing was sent. Wait a moment and try again.";
pub(super) const NOT_EMPTY: &str =
    "The input line in the terminal is not empty, so the message was not sent. Wait, or clear it in the terminal.";
/// Send now or Send anyway while no input line of Claude Code's can be found on the screen (a
/// panel such as `/skills` holds the keys, or the screen is being redrawn). Not the same as an
/// input that holds text: nothing is typed, and the draft waits for the empty input.
pub(super) const NO_INPUT_LINE: &str =
    "Chat can't find Claude Code's input line on the screen, so nothing was typed. The message waits for it.";
pub(super) const INPUT_HAS_TEXT: &str =
    "The CLI input line already contains text or an attachment. Check the terminal.";
/// Stop while a row offering Esc to apply the blocked calls' marks is on screen.
pub(super) const STOP_MARKS: &str = "Claude Code may be showing its list of blocked calls, where Esc approves \
    the marked calls. Chat does not press Esc there: stop or close the list in the terminal.";
pub(super) const MENU_OPEN: &str = "Close the CLI menu in the terminal before sending.";
pub(super) const ANSWER_LIKE: &str =
    "A message this short could answer a prompt of the running call: it waits for the call to end.";
pub(super) const BAD_TEXT: &str = "The draft has unsupported control characters.";

/// The refusal for a draft holding a control character the terminal cannot take as text, naming
/// the first one found ("U+000C"); `None` when there is none. Line breaks and tabs are text; a
/// CR is not (the editor's text has none, and one inside a paste could end it early). One text per character, kept for the life of the process (the box holds `&'static str`).
pub(super) fn control_refusal(text: &str) -> Option<&'static str> {
    use std::sync::Mutex;
    static TEXTS: Mutex<Vec<(char, &'static str)>> = Mutex::new(Vec::new());
    let c = text.chars().find(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))?;
    let mut texts = TEXTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, text)) = texts.iter().find(|(k, _)| *k == c) {
        return Some(text);
    }
    let text: &'static str = Box::leak(
        format!(
            "The draft holds a control character the terminal can’t take (U+{:04X}). Remove it, then send.",
            c as u32
        )
        .into_boxed_str(),
    );
    texts.push((c, text));
    Some(text)
}

/// Whether `error` is a refusal from [`control_refusal`] or [`BAD_TEXT`].
pub(super) fn control_error(error: &str) -> bool {
    error == BAD_TEXT || error.starts_with("The draft holds a control character")
}

/// A slash command followed by more lines (a skill and pasted notes): Claude Code takes it as
/// typed, the command with its argument over several lines. Chat sends it as a message, one
/// paste, so that the line breaks stay (owner, 2026-12-06).
pub(super) fn slash_with_lines(text: &str) -> bool {
    let text = text.trim();
    text.starts_with('/') && text.contains(['\r', '\n'])
}

const IMAGE_TIMEOUT_NOTICE: &str = "Claude Code did not show the picture in time, so the message was not sent. It may still hold the picture: check the terminal before sending again.";
const IMAGE_INTERRUPTED: &str = "Sending the picture was interrupted and the message was not sent. Your draft is kept; check the terminal, then send again.";
/// After Enter, how long a command Chat typed on its own may stay on the input before Chat takes
/// Enter for lost; and how long Chat follows it in all (the input may be under a prompt).
const ENTER_CONFIRM: Duration = Duration::from_secs(3);
const OWNED_LIMIT: Duration = Duration::from_secs(60);
const OWNED_PRESSES: u8 = 3;
pub(super) const OWNED_PENDING: &str = "Waiting for Claude Code to take the command Chat typed…";
pub(super) const COMMAND_WITHDRAWN: &str =
    "Claude Code did not take the command Chat typed, so Chat took it off its input again.";
pub(super) const COMMAND_LEFT: &str = "Claude Code did not take the command Chat typed, and Chat could not take it off \
    its input: clear it in the terminal.";
pub(super) const COMMAND_TIMEOUT: &str =
    "The command did not appear on the CLI input line. Check the terminal before retrying.";
pub(super) const COMMAND_INTERRUPTED: &str =
    "Command not submitted. Check the terminal for text left on its input line.";
const LINES_TIMEOUT: &str =
    "The message did not appear on the CLI input line, so Enter was not pressed. Check the terminal.";
const LINES_INTERRUPTED: &str = "Message not submitted. Check the terminal for text left on its input line.";
// Said for every message Switch sends by itself: a goal's reminder, the rollover's ask for the
// agent's note, a cleared goal's notice.
const GOAL_WITHDRAWING: &str = "Switch's message not sent. Waiting to take it off Claude Code's input.";
const GOAL_LEFT: &str = "Switch's message not sent. Check the terminal for text left on its input line.";
const ENTER_ONLY: &str = "Input is already in the CLI. Use Press Enter to submit without pasting again.";
const ENTER_WAIT: &str = "Claude Code has not confirmed the pasted text. Nothing was sent; Press Enter will not paste it again. Check the terminal.";
const NO_PASTE: &str =
    "This terminal cannot take a paste, so the message was not sent. Open the terminal and type it there.";
const ALTERNATE: &str = "The terminal is showing a full-screen view. Return to the CLI prompt first.";
pub(super) const FULLSCREEN: &str = "Claude Code is drawing its full-screen view, where Chat cannot send. Type \
    /tui default in the terminal, or turn on Settings › Claude tabs › Chat › Classic terminal view and open a new tab.";
pub(super) const NO_TRANSCRIPT: &str =
    "Waiting for Claude Code to write this chat's transcript. Check the terminal before sending again.";
const BUSY_CMD: &str = "A turn is running. Wait for it to finish before running this command.";
pub(super) const REMOVE_ATTACHMENTS: &str = "Remove attachments before running a slash command.";

/// A refusal that goes away when the last attachment is removed.
/// A command takes its attachments as paths after it: a pasted card has none, and would be
/// Claude Code's marker inside the command.
pub(super) const PASTE_IN_COMMAND: &str =
    "A command can’t take a pasted text card. Show it in the text field, or remove it.";

pub(super) fn attachment_error(error: &str) -> bool {
    error == REMOVE_ATTACHMENTS
        || error == PASTE_IN_COMMAND
        || error == LINE_TOO_LONG
        || error.starts_with("This command takes no attachments")
}

/// The command and the paths of its attachments together pass what one line may hold.
pub(super) const LINE_TOO_LONG: &str =
    "The command and its attachments' paths make a line that is too long. Remove some attachments.";

pub(super) const BAD_COMMAND: &str = "Choose a command or enter a single slash command without control characters.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Draft,
    Override,
    Now,
    Slash,
    Interrupted,
}

#[derive(PartialEq, Eq)]
enum SlashKind {
    User,
    Rename,
    Effort,
}

pub(super) struct Queue {
    generation: u64,
    latest: Option<u64>,
    stop: Option<Stop>,
    /// Queued while a new chat's transcript was still to come: the reader starting on it is not
    /// another session.
    awaiting: bool,
    /// The tab's session when queued, if it had one: a draft never goes into another session
    /// (a `/resume` in the terminal meanwhile).
    session: Option<String>,
    /// Keep the requested gate when waiting for a clean input or for the clipboard permit.
    intent: Intent,
    prepared: Option<clipboard::QueuedPicture>,
}

struct Stop {
    stamp: Stamp,
    was_working: bool,
    was_interrupted: bool,
}

impl Queue {
    /// Send now was asked for and waits for an input that reads empty.
    pub(super) fn sends_now(&self) -> bool {
        self.intent == Intent::Now
    }

    fn completed(&self, info: &ChatInfo) -> bool {
        self.generation == info.generation
            && info.latest.is_some_and(|(at, phase)| phase == ChatPhase::EndTurn && Some(at) > self.latest)
    }

    fn interrupted(&self, tab: &Tab, now: Instant) -> bool {
        let Some(stop) = &self.stop else { return false };
        let pane = tab.pane.as_ref().unwrap();
        let screen = &tab.term.screen;
        stop.stamp.matches(tab)
            && pane.chat.output_epoch != stop.stamp.epoch
            && !busy_title(&tab.program_title)
            && (stop.was_working || !stop.was_interrupted && screen::interrupted(screen))
            && idle_slash_prompt(screen, pane.chat.quiet(now))
    }
}

pub(super) struct ImageWait {
    due: Instant,
    stamp: Stamp,
    clipboard: Option<clipboard::Lease>,
    markers: Vec<u32>,
    bytes: Vec<u8>,
    /// The text the input must show before Enter (`message_bytes`).
    expected: String,
    demo_text: String,
    into_turn: bool,
    step: ImageStep,
}

type Handoff = clipboard::worker::Task<clipboard::PreparedPicture>;
type Initial = (Intent, bool); // Original send gate and explicit permission to lose unsaved formats.

enum ImageStep {
    Prepare { task: Handoff, initial: Option<Initial> },
    Marker { next: Option<Handoff> },
}

impl ImageWait {
    fn preparing(&self) -> bool {
        matches!(self.step, ImageStep::Prepare { .. })
    }

    fn already_wrote(&self) -> bool {
        !matches!(self.step, ImageStep::Prepare { initial: Some(_), .. })
    }
}

pub(super) struct ClipboardOffer {
    intent: Intent,
    stamp: Stamp,
}

fn marker_text(ids: &[u32]) -> String {
    ids.iter().map(|id| format!("[Image #{id}]")).collect::<Vec<_>>().join(" ")
}

pub(super) fn busy_title(title: &str) -> bool {
    matches!(title, "Claude Code — Working" | "Claude Code — Running")
}

impl Chat {
    pub(super) fn locked(&self) -> bool {
        self.queue.is_some() || self.waiting().is_some() || self.enter_only()
    }

    /// True while Chat is working or has queued/staged sends (suppresses the idle handover offer).
    pub(crate) fn idle_busy(&self) -> bool {
        self.locked() || !self.outbox.is_empty() || self.last_gate == Some(Gate::Running)
    }

    pub(super) fn editor_locked(&self) -> bool {
        self.effort_step.is_none() && self.locked()
    }

    /// A draft queued behind the running turn, as Queue makes it.
    #[cfg(test)]
    pub(super) fn queue_draft(&mut self, generation: u64) {
        self.queue = Some(Queue {
            generation,
            latest: None,
            stop: None,
            awaiting: false,
            session: None,
            intent: Intent::Draft,
            prepared: None,
        });
    }

    pub(super) fn interrupt_submission(&mut self) {
        self.interrupt_card();
        self.interrupt_staging();
    }

    pub(super) fn interrupt_layout(&mut self) {
        self.interrupt_card();
        self.interrupt_staging_except_rename();
    }

    pub(super) fn interrupt_staging_except_rename(&mut self) {
        self.interrupt_staging_and_outbox(true, false);
    }

    /// As [`Chat::interrupt_staging_except_rename`] for a pointer report: an effort step that has
    /// not applied yet is not dropped with the panel perhaps open, it closes it with a checked Esc.
    pub(super) fn interrupt_staging_for_pointer(&mut self, now: Instant) {
        // While `/effort` is still being typed or entered, the ordinary interruption applies.
        let typing = self.staging.echo.is_some() || self.staging.command.is_some();
        let closing = !typing && self.effort_step.as_mut().is_some_and(|step| step.wind_down(now));
        self.interrupt_staging_and_outbox(true, closing);
    }

    /// Cancel is for a user operation, not for a rename that happens to be underway.
    pub(super) fn cancellable_wait(&self) -> bool {
        self.queue.is_some() || self.enter_only() || self.user_waiting().is_some()
    }

    pub(super) fn managed_rename_in_flight(&self) -> bool {
        self.staging.echo.as_ref().is_some_and(|s| s.rename) || self.staging.owned.as_ref().is_some_and(|s| s.rename)
    }

    pub(super) fn rename_withdrawing(&self) -> bool {
        self.staging.owned.as_ref().is_some_and(|s| s.rename && matches!(s.step, OwnedStep::Withdraw { .. }))
    }

    /// Terminal input that leaves card key sequences alone (a wheel report): what was staged for a
    /// send no longer knows the screen.
    pub(super) fn interrupt_staging(&mut self) {
        self.interrupt_staging_and_outbox(false, false);
    }

    fn interrupt_staging_and_outbox(&mut self, keep_rename: bool, keep_effort: bool) {
        if keep_effort {
            // `advance` ends the step and says why.
        } else if self.effort_step.take().is_some() || !self.outbox.is_empty() {
            self.refused("The terminal queue was interrupted. Check the terminal before sending again.", None);
        }
        self.interrupt_staging_kind(keep_rename);
        self.restore_outbox();
    }

    fn interrupt_staging_kind(&mut self, keep_rename: bool) {
        self.clear_clipboard_offer();
        // Whatever the CLI's input holds now may be the user's own.
        (self.staging.takeback, self.staging.command) = (None, None);
        let queued = self.queue.take().is_some();
        // A command Chat typed on its own is no longer followed (and never cleared): the input
        // may hold the user's own text now, or belong to another session.
        // After its Enter it most likely went; before (being withdrawn), it did not.
        if let Some(owned) = self
            .staging
            .owned
            .take_if(|owned| !keep_rename || !(owned.rename || owned.goal.is_some() || self.job_clear.is_some()))
        {
            self.staging.result = Some(match owned.step {
                OwnedStep::Entered => CommandResult::Unknown,
                // A rename says what it left as last read: never "press Enter" on a cut line.
                OwnedStep::Withdraw { .. } if owned.rename => owned.read.left(),
                OwnedStep::Withdraw { .. } => CommandResult::Left,
            });
            if owned.goal.is_some() {
                self.error = Some(GOAL_LEFT);
                self.staging.goal_outcome = Some(GoalOutcome::Failed);
            }
        }
        let echo = self.staging.echo.take_if(|wait| !keep_rename || !(wait.rename || self.job_clear.is_some()));
        let lines = self.staging.lines.take();
        let retry = self.staging.retry.take();
        if let Some(wait) = echo.as_ref().filter(|wait| wait.rename) {
            self.staging.result = Some(wait.read.left());
        }
        self.staging.unseen = None;
        self.staging.sent.clear();
        self.staging.stopped = false;
        if let Some(wait) = self.image_wait.take() {
            if wait.already_wrote() {
                self.staging.recovery = Some(Recovery::Picture(Stamp { epoch: self.output_epoch, ..wait.stamp }));
                self.error = Some(IMAGE_INTERRUPTED);
            } else {
                self.error = Some("Picture send cancelled before it reached Claude Code. Draft kept.");
            }
        } else if let Some(wait) = echo.filter(|wait| !wait.rename) {
            self.staging.recovery = Some(Recovery::Command(Stamp { epoch: self.output_epoch, ..wait.stamp }));
            self.error = Some(COMMAND_INTERRUPTED);
        } else if let Some(wait) = lines {
            let goal = wait.goal.is_some();
            if let Some(paste) = wait.goal.filter(|_| keep_rename) {
                self.withdraw_goal(wait.expected, wait.stamp, paste, Instant::now());
            } else {
                if goal {
                    self.editor.set(String::new());
                    self.editor.clear_history();
                    // Not entered. Said here, not read later from the box: a cleared recovery
                    // notice must not make it look sent.
                    self.staging.goal_outcome = Some(GoalOutcome::Failed);
                }
                self.staging.recovery =
                    Some(Recovery::Manual(Stamp { epoch: self.output_epoch, ..wait.stamp }, !wait.images.is_empty()));
                self.error = Some(if goal { GOAL_LEFT } else { LINES_INTERRUPTED });
            }
        } else if let Some(retry) = retry {
            self.staging.recovery =
                Some(Recovery::Manual(Stamp { epoch: self.output_epoch, ..retry.stamp }, !retry.images.is_empty()));
            self.error = self.recovery_notice();
        } else if queued {
            self.error = Some("Queue cancelled by terminal input or layout change. Draft kept.");
        } else if let Some(recovery) = self.staging.recovery {
            self.staging.recovery = Some(recovery.after_input(self.output_epoch));
        }
        self.retry = None;
        if self.slash {
            self.cli_report.touched_terminal = true;
        }
    }

    pub(super) fn cancel_goal_echo(&mut self, now: Instant) {
        if let Some(wait) = self.staging.lines.take_if(|wait| wait.goal.is_some()) {
            self.withdraw_goal(wait.expected, wait.stamp, wait.goal.unwrap(), now);
        }
    }

    fn withdraw_goal(&mut self, line: String, stamp: Stamp, paste: GoalPaste, now: Instant) {
        self.editor.set(String::new());
        self.editor.clear_history();
        self.staging.owned = Some(Owned {
            line,
            stamp,
            step: OwnedStep::Withdraw { presses: 0 },
            epoch: stamp.epoch,
            due: now,
            last: now + OWNED_LIMIT,
            seen: now,
            was_resting: false,
            rename: false,
            rows: Vec::new(),
            read: Reading::Other,
            goal: Some(paste),
        });
        self.refused(GOAL_WITHDRAWING, None);
    }

    pub(super) fn goal_echo_pending(&self) -> bool {
        self.staging.lines.as_ref().is_some_and(|wait| wait.goal.is_some())
    }

    pub(super) fn goal_withdrawing(&self) -> bool {
        self.staging.owned.as_ref().is_some_and(|owned| owned.goal.is_some())
    }

    pub(super) fn goal_retry_pending(&self) -> bool {
        self.staging.owned.as_ref().and_then(|owned| owned.goal.as_ref()).is_some_and(|paste| paste.retry_on_clean)
    }

    pub(super) fn take_goal_outcome(&mut self) -> Option<GoalOutcome> {
        self.staging.goal_outcome.take()
    }

    /// An ended process or a dropped rename must not leave an owned command blocking Chat.
    pub(super) fn clear_managed_rename(&mut self) -> bool {
        let echo = self.staging.echo.take_if(|wait| wait.rename).is_some();
        let owned = self.staging.owned.take_if(|owned| owned.rename).is_some();
        if echo || owned {
            self.staging.result = None;
        }
        echo || owned
    }

    pub(super) fn stop_waiting(&mut self) {
        if let Some(clear) = &self.job_clear
            && self.staging.echo.is_some()
        {
            // Cancel the job, retaining the echo only for checked withdrawal, never Enter.
            self.clear_withheld =
                Some(if clear.guard.compact_in_place { WITHHELD_COMPACT_NOT_TAKEN } else { WITHHELD_NOT_TAKEN });
            return;
        }
        if self.managed_rename_in_flight() && !self.cancellable_wait() {
            return;
        }
        // Only cancel this send. An effort behind it has its own Cancel action.
        self.interrupt_card();
        self.interrupt_staging_kind(true);
        if self.staging.recovery.is_none() && !self.goal_withdrawing() {
            self.error = None;
        }
    }

    pub(super) fn refused(&mut self, error: &'static str, retry: Option<Intent>) {
        self.error = Some(error);
        self.retry = retry;
    }

    pub(super) fn clear_clipboard_offer(&mut self) {
        self.clipboard_offer = None;
        if self.error == Some(clipboard::UNSAVED) {
            self.error = None;
        }
    }

    pub(super) fn submitted(&mut self) {
        self.just_sent = true;
        self.shell_mode = false;
        self.error = None;
        self.retry = None;
        self.queue = None;
        self.editor.set(String::new());
        self.editor.clear_history();
        self.commands.open = false;
        self.chips.clear();
        self.chip_page = 0;
        self.recall.end();
    }

    fn handoff_task(&mut self, index: usize) -> Result<Option<Handoff>, &'static str> {
        let Some(picture) = self.chips.iter().filter_map(Chip::picture).nth(index) else { return Ok(None) };
        #[cfg(test)]
        if let Some(task) = self.handoff_tasks.pop_front() {
            return Ok(Some(task));
        }
        if self.demo || self.scripted() {
            return Ok(None);
        }
        clipboard::prepare(picture, self.clipboard_wake.clone()).map(Some)
    }

    fn picture_lease(&self) -> Result<Option<clipboard::Lease>, clipboard::StartError> {
        #[cfg(test)]
        if self.picture_lease_busy {
            return Err(clipboard::StartError::Busy);
        }
        if self.demo || self.scripted() {
            return Ok(None);
        }
        clipboard::Lease::start(self.clipboard_restore.clone(), self.clipboard_wake.clone()).map(Some)
    }
}

/// A message a permission prompt or menu would take as its answer: one character, or a short
/// number (digits pick choices).
fn answer_like(text: &str) -> bool {
    let text = text.trim();
    text.chars().count() == 1 || !text.is_empty() && text.len() <= 3 && text.chars().all(|c| c.is_ascii_digit())
}

/// Why a send of this kind cannot go now; `None` when it can.
pub(super) fn blocked(tab: &Tab, now: Instant, intent: Intent) -> Option<&'static str> {
    let pane = tab.pane.as_ref().unwrap();
    let chat = &pane.chat;
    let (gate, reason) = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    let modes = tab.term.screen.modes();
    if let Some(reason) = reason {
        return Some(reason.label());
    }
    if let Some(recovery) = chat.staging.recovery.filter(|recovery| !recovery_ready(tab, now, *recovery)) {
        return Some(recovery.notice());
    }
    if chat.staging.owned.is_some() {
        return Some(OWNED_PENDING);
    }
    if chat.awaiting_transcript && chat.first_sent {
        return Some(NO_TRANSCRIPT);
    }
    if modes.alt_screen {
        // A tab started without the classic renderer is most likely showing the CLI's own
        // fullscreen renderer; say how to leave it. Otherwise it is another full-screen view.
        return Some(if chat.classic_renderer { ALTERNATE } else { FULLSCREEN });
    }
    if !chat.demo && !modes.bracketed_paste {
        return Some(NO_PASTE);
    }
    if screen::menu(&tab.term.screen) {
        return Some(MENU_OPEN);
    }
    // The agent list has the keys (a pick that stopped, ↓ in the terminal): Enter would go to its
    // highlighted row, not send the message.
    if super::question::screens::list_has_keys(&tab.term.screen) {
        return Some(super::question::agent_send::LIST_HAS_KEYS);
    }
    // Claude Code shows an agent (its placeholder, or `main` not the filled row of its list), or
    // Chat left it on one and has not brought it back yet: what goes into its input goes there.
    if super::question::screens::agent_shown(&tab.term.screen) || chat.question.cli_agent.is_some() {
        return Some(super::question::agent_send::SHOWS_AGENT);
    }
    if pane.model.error.is_some() && !chat.demo {
        return Some(Reason::Identity.label());
    }
    if !chat.demo && matches!(intent, Intent::Draft | Intent::Override) {
        if prompt(&tab.term.screen).is_some_and(|row| !row.is_empty()) {
            return Some(INPUT_HAS_TEXT);
        }
        if intent == Intent::Draft && gate == Gate::Ready && !idle_slash_prompt(&tab.term.screen, chat.quiet(now)) {
            return Some(CHECK);
        }
    }
    // The transcript's pending call runs where the screen shows the turn working over an empty
    // input: Claude Code waits for no answer (a permission question has no input box and is read
    // above), so the refusal says a turn runs, not that Claude Code may wait in the terminal.
    let call_running = gate == Gate::Running && chat.call_running(&tab.term, now);
    // A call the screen showed to be over (interrupted, its result not written yet) holds nothing.
    let pending = chat.pending_call(&pane.model.chat, &tab.term.screen).is_some();
    match intent {
        Intent::Slash if pending && call_running => Some(BUSY_CMD),
        // The idle input (the gate reads Ready from the screen) while the pending call has not
        // been seen over yet: first seen under 750 ms ago, or since the last look at the screen
        // (`Chat::settle`). It may still draw its prompt, and the checks before Enter would stop
        // a message between its paste and its Enter, its text left on the CLI's input. The
        // command or draft waits for that moment instead (`CommandWait`, a held draft).
        Intent::Slash if pending && gate == Gate::Ready => Some(NO_QUIET_PROMPT),
        Intent::Interrupted if pending => Some(Reason::Tool.label()),
        Intent::Interrupted if !idle_slash_prompt(&tab.term.screen, chat.quiet(now)) => Some(CHECK),
        Intent::Draft if gate != Gate::Ready => Some(CHECK),
        Intent::Draft if pending => Some(CHECK),
        // A call the turn runs, which the screen shows running (its working line) and has for a
        // moment, waits for no answer: a message goes into Claude Code's queue as at any other
        // time of the turn. One just written may still ask for permission, and Override is for
        // an input no turn holds.
        // A prompt drawn the same instant would take a lone `1`, `2` or `y` as its answer.
        Intent::Now if pending && answer_like(&chat.editor.text) => Some(ANSWER_LIKE),
        Intent::Now if pending && !chat.call_running(&tab.term, now) => Some(Reason::Tool.label()),
        Intent::Override if pending && !call_running => Some(Reason::Tool.label()),
        Intent::Override if gate == Gate::Running => Some("A turn is running. Use Queue to send after it ends."),
        Intent::Override | Intent::Now if !chat.demo && prompt(&tab.term.screen).is_none() => Some(NO_INPUT_LINE),
        Intent::Override | Intent::Now if !chat.demo && !clean_prompt(&tab.term.screen) => Some(NOT_EMPTY),
        Intent::Slash if pending => Some(Reason::Tool.label()),
        // The transcript's running turn counts only while the screen shows one: a command's own
        // record stays the newest and Active when the turn before it had no `end_turn` (Claude
        // Code 2.1.332), while the CLI is plainly at rest. Over an idle input not yet quiet
        // (right after `/model`) the gate reads Running from the transcript alone: the command
        // waits for the input to rest (`CommandWait`), and a turn that shows meanwhile refuses it.
        Intent::Slash
            if gate == Gate::Running
                && (chat.demo
                    || screen::working(&tab.term.screen)
                    || busy_title(&tab.program_title)
                    || !idle_slash_prompt(&tab.term.screen, true))
                || pane.model.chat.latest.is_some_and(|(_, p)| p == ChatPhase::Active)
                    && screen::working(&tab.term.screen) =>
        {
            Some(BUSY_CMD)
        }
        Intent::Slash
            if !chat.demo && (gate == Gate::Running || !idle_slash_prompt(&tab.term.screen, chat.quiet(now))) =>
        {
            Some(NO_QUIET_PROMPT)
        }
        _ if !chat.demo && !screen::editor_cursor(&tab.term.screen, false) => Some(CHECK),
        _ => None,
    }
}

/// A running turn, a prompt still being drawn, and text already on the CLI's input can
/// clear without another click. Never clear someone else's terminal input to release a send.
fn draft_waits(intent: Intent, error: Option<&'static str>) -> bool {
    intent == Intent::Draft
        && matches!(error, Some(e) if e == CHECK || e == NO_TRANSCRIPT || e == INPUT_HAS_TEXT
            || e == Reason::Slash.label() || e == OWNED_PENDING || e == super::question::agent_send::SHOWS_AGENT
            || e == super::question::agent_send::LIST_HAS_KEYS)
}

fn queue_send(tab: &mut Tab, now: Instant, intent: Intent, prepared: Option<clipboard::QueuedPicture>) {
    let pane = tab.pane.as_mut().unwrap();
    let chat = &mut pane.chat;
    // A just-started call may still ask for permission. If it settles into a running call,
    // use Send now's checks rather than holding the draft until the whole turn ends.
    let young_call = intent == Intent::Draft
        && chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now).0 == Gate::Running
        && chat.pending_call(&pane.model.chat, &tab.term.screen).is_some()
        && !chat.call_running(&tab.term, now)
        && !chat.shell_mode
        && !slash_with_lines(&chat.editor.text)
        && clean_prompt(&tab.term.screen);
    let previous = chat.queue.take().and_then(|queue| queue.prepared);
    let session = tab.session.clone();
    chat.queue = Some(Queue {
        session,
        generation: pane.model.chat.generation,
        latest: pane.model.chat.latest.map(|x| x.0),
        stop: None,
        awaiting: chat.awaiting_transcript,
        intent: if young_call { Intent::Now } else { intent },
        prepared: prepared.or(previous),
    });
    chat.error = None;
    chat.retry = None;
}

/// A draft that could not go because of what the screen shows: kept as a screen report, except
/// while Chat drives Claude Code's effort panel, where the draft waits by design.
pub(super) fn report_blocked_draft(tab: &mut Tab, now: Instant, why: &str) {
    if tab.pane.as_ref().is_some_and(|p| p.chat.effort_step.is_some()) {
        return;
    }
    super::screen_report::save(tab, now, why);
}

impl AppState {
    pub(super) fn chat_send(tab: &mut Tab, now: Instant, force: bool) {
        // Over a subagent's conversation the box sends to that agent.
        if super::question::agent_send::send(tab, now) {
            return;
        }
        let pane = tab.pane.as_ref().unwrap();
        let chat = &pane.chat;
        let running = || chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now).0 == Gate::Running;
        let intent = if chat.shell_mode || slash_with_lines(&chat.editor.text) {
            // A shell command, or a command over several lines, goes into an idle input only,
            // never into a running turn (Claude Code would queue it as a message).
            Intent::Draft
        } else if !force {
            // While a turn runs, a message goes into Claude Code's visibly empty input at once, as
            // Send now does and as typing in the terminal would: Claude Code hands it to the
            // running turn, and the box is free for the next one. Otherwise it is held.
            let empty = clean_prompt(&tab.term.screen);
            if chat.queue.is_none() && empty && running() && blocked(tab, now, Intent::Now).is_none() {
                Intent::Now
            } else {
                Intent::Draft
            }
        } else if chat.queue.is_some() && (chat.demo || clean_prompt(&tab.term.screen) || running()) {
            // Into the visibly empty input, also while a turn runs.
            Intent::Now
        } else {
            // Explicitly skip the quiet wait, never the empty-editor check.
            Intent::Override
        };
        Self::send_with_intent(tab, now, intent, false, None);
    }

    pub(super) fn send_without_clipboard_backup(tab: &mut Tab, now: Instant) {
        let pane = tab.pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        if chat.locked() || chat.error != Some(clipboard::UNSAVED) || pane.model.agent.is_some() {
            return;
        }
        let Some(offer) = chat.clipboard_offer.take() else { return };
        chat.clear_clipboard_offer();
        if offer.stamp.matches(tab) {
            Self::send_with_intent(tab, now, offer.intent, true, None);
        }
    }

    fn send_with_intent(
        tab: &mut Tab,
        now: Instant,
        intent: Intent,
        allow_clipboard_loss: bool,
        released: Option<Queue>,
    ) {
        if let Some(chat) = tab.pane.as_mut().map(|pane| &mut pane.chat)
            && chat.pasted()
            && (chat.shell_mode || chat.editor.text.trim_start().starts_with(['!', '/']))
        {
            if !chat.locked() && chat.shell_from_text() {
                return chat.refused(super::shell::BANG, None);
            }
            return chat.refused(PASTE_IN_COMMAND, None);
        }
        // `/effort <level>` is never pasted (Send anyway, Send now, a held draft let go): Claude Code
        // would save the level as the account's default. It goes for this session only, as the
        // effort menu's (owner, 2026-12-02).
        if tab.stream.is_none()
            && let Some(chat) = tab.pane.as_mut().map(|p| &mut p.chat).filter(|chat| !chat.shell_mode)
        {
            let line = chat.editor.text.clone();
            if let Some(why) = effort_refusal(chat, &line, true) {
                return chat.refused(why, None);
            }
            if let Some(level) = effort_step::level_line(&line) {
                return Self::chat_effort(tab, now, level, true);
            }
        }
        if tab.stream.is_some() {
            // A stream tab writes the message to Claude Code's stdin: no screen, no gate wait.
            return super::stream::send(tab, now);
        }
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if released.is_none() && chat.outbox.has_pending_send() && !chat.locked() {
            if !chat.editor.text.trim().is_empty() || !chat.chips.is_empty() {
                chat.enqueue_draft();
            }
            return;
        }
        clear_recovery(tab, now);
        let error = blocked(tab, now, intent);
        let drafted =
            tab.pane.as_ref().is_some_and(|p| !p.chat.editor.text.trim().is_empty() || !p.chat.chips.is_empty());
        if drafted && let Some(error) = error.filter(|e| super::screen_report::worth(e)) {
            report_blocked_draft(tab, now, error);
        }
        let stamp = Stamp::at(tab);
        // Into a running turn, as the gate reads it now: Send now also goes into an idle input (no
        // turn, or one that ended while the draft waited), which is an ordinary send.
        let into_turn = intent == Intent::Now && {
            let pane = tab.pane.as_ref().unwrap();
            pane.chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now).0 == Gate::Running
        };
        // The goal ended and Claude is not told yet: the notice goes in front of this message.
        let goal_over = matches!(&tab.goal_over, goal::Over::Pending(session) if super::goal::matches_session(tab, session))
            && !super::in_place::own_first_message(tab)
            && tab.pane.as_ref().is_some_and(|p| p.model.agent.is_none());
        let pane = tab.pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        if chat.waiting().is_some() || chat.enter_only() || chat.queue.is_some() && intent == Intent::Draft {
            return;
        }
        chat.clear_clipboard_offer();
        if chat.editor.text.trim().is_empty() && chat.chips.is_empty() {
            return;
        }
        if chat.chips.contains(&Chip::PictureFailed) {
            chat.refused("Remove or repaste the picture Chat couldn’t prepare.", None);
            return;
        }
        chat.recall.end();
        // Text set by code that starts with `!` would reach Claude Code as a shell command: say
        // so in the box first rather than send it as either.
        if chat.shell_from_text() {
            chat.refused(super::shell::BANG, None);
            return;
        }
        let shell_text;
        let text = if chat.shell_mode {
            if chat.editor.text.contains(['\r', '\n']) {
                chat.refused(super::shell::ONE_LINE, None);
                return;
            }
            if !chat.chips.is_empty() {
                chat.refused(REMOVE_ATTACHMENTS, None);
                return;
            }
            shell_text = format!("!{}", chat.editor.text);
            shell_text.as_str()
        } else {
            chat.editor.text.as_str()
        };
        let notice = goal_over
            && !chat.shell_mode
            && !chat.echo_first
            && !text.trim().is_empty()
            && !text.trim_start().starts_with('/');
        if let Some(why) = control_refusal(text) {
            chat.refused(why, None);
            return;
        }
        // A command over several lines takes no attachments: their paths or markers would go in
        // front of the command, and it would no longer be one.
        if !chat.shell_mode && slash_with_lines(text) && !chat.chips.is_empty() {
            chat.refused(REMOVE_ATTACHMENTS, None);
            return;
        }
        let draft = if chat.shell_mode { vec![super::pasted::Part::Typed(text)] } else { chat.parts() };
        let Some((bytes, expected)) = message_bytes(&chat.chips, &draft, notice) else {
            chat.refused(BAD_TEXT, None);
            return;
        };
        // A picture needs the visibly empty input for its marker, whoever asked for the send.
        let has_pictures = chat.chips.iter().any(|chip| chip.picture_bytes().is_some());
        let picture_waits = has_pictures
            && (error.is_none() || intent == Intent::Override && error == Some(NOT_EMPTY))
            && (chat.pictures_loading() || !chat.demo && !clean_prompt(&tab.term.screen));
        if draft_waits(intent, error) || picture_waits {
            queue_send(tab, now, intent, released.and_then(|queue| queue.prepared));
            return;
        }
        // Send now while the input does not read empty: it may be mid-redraw, or hold what was
        // typed in the terminal. The draft stays queued and goes by itself once it reads empty.
        if intent == Intent::Now
            && error == Some(NOT_EMPTY)
            && let Some(queue) = chat.queue.as_mut()
        {
            queue.intent = Intent::Now;
            chat.error = None;
            chat.retry = None;
            return;
        }
        // No input line found at all (a panel holds the keys, a redraw): nothing is typed, and
        // the draft waits for the empty input rather than stopping (screen report 2026-12-04).
        // It waits as a held draft does, for the quiet idle input and in this session only (the
        // queue is dropped when the session changes): Send now or Send anyway is not kept.
        if error == Some(NO_INPUT_LINE) {
            if let Some(queue) = chat.queue.as_mut() {
                queue.intent = Intent::Draft;
                chat.error = None;
                chat.retry = None;
            } else {
                queue_send(tab, now, Intent::Draft, released.and_then(|queue| queue.prepared));
            }
            return;
        }
        if let Some(error) = error {
            chat.refused(error, Some(intent));
            return;
        }
        let demo_text: String = chat.draft_text().chars().take(400).collect();
        if has_pictures {
            let clipboard = match chat.picture_lease() {
                Ok(clipboard) => clipboard,
                Err(clipboard::StartError::Busy) => {
                    // A restored queue keeps its prepared block, original intent, and stop
                    // stamp. No clipboard was changed; retry on a later Chat tick.
                    if let Some(queue) = released {
                        chat.queue = Some(queue);
                    } else if let Some(queue) = chat.queue.as_mut() {
                        queue.intent = intent;
                        chat.error = None;
                        chat.retry = None;
                    } else {
                        queue_send(tab, now, intent, None);
                    }
                    return;
                }
                Err(clipboard::StartError::Other(error)) => {
                    chat.queue = None;
                    return chat.refused(error, None);
                }
            };
            let prepared = released.or_else(|| chat.queue.take()).and_then(|queue| queue.prepared);
            let mut wait = ImageWait {
                due: now + IMAGE_TIMEOUT,
                stamp,
                clipboard,
                markers: Vec::new(),
                bytes,
                expected,
                demo_text,
                into_turn,
                step: ImageStep::Marker { next: None },
            };
            let initial = Some((intent, allow_clipboard_loss));
            if let Some(prepared) = prepared {
                stage_picture(tab, now, wait, Some(prepared.picture), initial);
                return;
            }
            match chat.handoff_task(0) {
                Ok(Some(task)) => {
                    wait.step = ImageStep::Prepare { task, initial };
                    wait.due = now + PREPARE_TIMEOUT;
                    chat.image_wait = Some(wait);
                    chat.error = None;
                    chat.retry = None;
                }
                Ok(None) => stage_picture(tab, now, wait, None, initial),
                Err(error) => chat.refused(error, None),
            }
        } else {
            // The whole message is kept (a queued bubble pairs with its record by it); the demo
            // shows the start of it.
            let text = if chat.demo { demo_text } else { chat.draft_text() };
            finish(tab, now, &bytes, &expected, Completion::Message(text), Vec::new(), into_turn);
        }
    }

    pub(crate) fn chat_stop(tab: &mut Tab, now: Instant) {
        if tab.stream.is_some() {
            // Stopping a turn is the user taking over, in a JSON tab too: a goal waits for Resume.
            if super::stream::stop(tab, now) {
                Self::goal_user_took_over(tab);
            }
            return;
        }
        // Stop is about Claude Code: a drawer showing a shell shows Claude's terminal again.
        tab.pane.as_mut().unwrap().chat.drawer_back_to_claude();
        let stamp = Stamp::at(tab);
        let pane = tab.pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        if chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now) != (Gate::Running, None)
            || !chat.can_stop(&pane.model.chat)
        {
            return;
        }
        // Esc while Claude Code shows an agent may stop that agent, not the turn; with the agent
        // list holding the keys it goes to the list.
        let screen = &tab.term.screen;
        if super::question::screens::agent_shown(screen) || chat.question.cli_agent.is_some() {
            chat.refused(super::question::agent_send::STOP_AGENT_SHOWN, None);
            return;
        }
        if super::question::screens::list_has_keys(screen) {
            chat.refused(super::question::agent_send::STOP_LIST_KEYS, None);
            return;
        }
        if super::question::screens::esc_may_apply_marks(screen) {
            chat.refused(STOP_MARKS, None);
            return;
        }
        let stop = Stop {
            stamp,
            was_working: busy_title(&tab.program_title) || screen::working(&tab.term.screen),
            was_interrupted: screen::interrupted(&tab.term.screen),
        };
        super::question::disarm_handover_read(chat, "the user stopped the turn");
        let stopped = pane.model.chat.prompt.map(|p| (pane.model.chat.generation, p));
        match write(tab, b"\x1b", "Stopped") {
            Ok(()) => {
                // Stopping a turn is the user taking over: a goal waits for Resume.
                Self::goal_user_took_over(tab);
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.stopped = stopped;
                chat.staging.stopped = true;
                if let Some(queue) = &mut chat.queue {
                    queue.stop = Some(stop);
                }
            }
            Err(error) => tab.pane.as_mut().unwrap().chat.refused(error, None),
        }
    }

    #[cfg(test)]
    pub(super) fn advance_submission(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
        Self::advance_submission_in_tab(tab, now, may_write, may_write, false, None)
    }

    /// `decided`: the gate's decision the tick just made, at `now`, with nothing changed since. The
    /// steps reuse it until one of them changes something, and then decide afresh.
    pub(super) fn advance_submission_in_tab(
        tab: &mut Tab,
        now: Instant,
        may_write: bool,
        may_rename: bool,
        only_minimized: bool,
        decided: Option<(Gate, Option<super::Reason>)>,
    ) -> bool {
        tab.pane.as_mut().unwrap().chat.tick_decision = decided;
        let changed = Self::advance_submission_steps(tab, now, may_write, may_rename, only_minimized);
        tab.pane.as_mut().unwrap().chat.tick_decision = None;
        settle_job_clear(tab) | changed
    }

    fn advance_submission_steps(
        tab: &mut Tab,
        now: Instant,
        may_write: bool,
        may_rename: bool,
        only_minimized: bool,
    ) -> bool {
        if super::in_place::own_first_message(tab) && super::in_place::first_target_changed(tab) {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            if chat.goal_echo_pending() {
                chat.cancel_goal_echo(now);
            } else {
                chat.interrupt_submission();
                chat.refused("The handover destination changed. Draft kept.", None);
            }
            return true;
        }
        let drop_rename = tab.term.ended.is_some()
            || tab.cli_rename.as_ref().is_none_or(|job| tab.session.as_deref() != Some(job.session.as_str()));
        let dropped = drop_rename && tab.pane.as_mut().unwrap().chat.clear_managed_rename();
        let changed = super::question::advance(tab, now, may_write)
            | mode::advance(tab, now)
            | order::advance(tab, now, may_write)
            | effort_step::advance(tab, now, may_write)
            | clear_recovery(tab, now)
            | dropped;
        if changed {
            // A step changed what the decision reads (a card, a key, a mode): decide afresh.
            tab.pane.as_mut().unwrap().chat.tick_decision = None;
        }
        if advance_image(tab, now, may_write) {
            return true;
        }
        // Only the handover's own text or clearance can use its window exception.
        // Ordinary questions, images and effort changes above keep their usual gate.
        let may_write = may_write
            || only_minimized && matches!(tab.auto.note, Some(crate::auto_handover::Note::Sending { .. }))
            || tab.in_place.as_ref().is_some_and(|job| {
                job.seen.unattended
                    && (super::in_place::own_first_message(tab)
                        || tab.pane.as_ref().is_some_and(|p| {
                            p.chat.job_clear.as_ref().is_some_and(|clear| clear.guard.job == job.token)
                        }))
            });
        tab.pane.as_mut().unwrap().chat.staging.hold_echo(now, may_write);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if let Some(wait) = &mut chat.staging.lines
            && chat.output_epoch != wait.stamp.epoch
            && let Some(paste) = &mut wait.goal
            && paste.marker.is_none()
        {
            paste.marker = screen::single_line_paste(&tab.term.screen);
        }
        let pane = tab.pane.as_ref().unwrap();
        let chat = &pane.chat;
        if let Some(wait) = &chat.staging.lines {
            let goal = wait.goal.is_some();
            let delivery = pane.model.chat.delivery > wait.stamp.delivery;
            // The screen may show the unsolicited turn before its delivery is on record.
            let maybe_delivery = delivery
                || screen::working(&tab.term.screen)
                || pane.model.chat.latest.map(|(at, _)| at) > wait.stamp.latest.map(|(at, _)| at);
            let marker = wait
                .goal
                .as_ref()
                .and_then(|paste| paste.marker.as_ref())
                .and_then(|seen| screen::single_line_paste(&tab.term.screen).filter(|current| current == seen));
            let goal_interrupted = wait.goal.as_ref().is_some_and(|paste| {
                !chat.enabled
                    || pane.model.chat.latest != wait.stamp.latest
                    || pane.model.chat.delivery != wait.stamp.delivery
                    || !super::goal::matches_session(tab, &paste.session)
                    || paste.for_goal
                        && tab
                            .goal
                            .as_ref()
                            .is_none_or(|g| !g.active() || paste.wait_for_jobs && super::goal::mcp_holds(pane, g))
                    || tab.in_place.is_some() && !super::in_place::own_first_message(tab)
                    || tab.cli_rename.is_some()
                    || pane.model.agent.is_some()
                    || super::goal::live_shells(pane).any(|s| !paste.shells.contains(&s.tool))
                    // A goal's first message, its nudge about background work that ran long, and a
                    // same-process rollover request can reach Enter with jobs already open. A new
                    // shell or a turn arriving still interrupts them.
                    || paste.wait_for_jobs
                        && (super::goal::agents_running(pane)
                            || super::goal::live_shells(pane).next().is_some()
                            // Records not read yet are no interruption: the Enter waits for them
                            // (within the echo's deadline) and the fresh records decide (review
                            // F33, 2026-12-01).
                            || super::goal::current_sample(pane) && super::goal::work_hold(tab).is_some())
                    || super::question::screens::list_has_keys(&tab.term.screen)
                    || super::question::screens::agent_shown(&tab.term.screen)
                    || chat.question.cli_agent.is_some()
            });
            let result = if goal_interrupted || !can_confirm(tab, now, wait.stamp, wait.into_turn) {
                Some(Err(LINES_INTERRUPTED))
            } else if (may_write || goal) && now >= wait.due {
                Some(Err(LINES_TIMEOUT))
            } else if may_write
                && chat.output_epoch != wait.stamp.epoch
                && (!goal || super::goal::current_sample(pane))
                && if wait.shell {
                    super::shell::shows(&tab.term.screen, &wait.expected)
                } else {
                    shows_sent(tab, &wait.expected, &wait.images, wait.into_turn) || marker.is_some()
                }
            {
                Some(Ok(()))
            } else {
                None
            };
            if let Some(result) = result {
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                let wait = chat.staging.lines.take().unwrap();
                match result {
                    Err(_) if goal => {
                        let mut paste = wait.goal.unwrap();
                        paste.retry_on_clean = maybe_delivery;
                        chat.withdraw_goal(wait.expected, wait.stamp, paste, now);
                    }
                    Err(error) => {
                        let stamp = Stamp { epoch: chat.output_epoch, ..wait.stamp };
                        chat.staging.recovery = Some(Recovery::Manual(stamp, !wait.images.is_empty()));
                        chat.refused(error, None);
                    }
                    Ok(()) => {
                        let input = EnterOnly {
                            stamp: wait.stamp,
                            expected: wait.expected,
                            completion: Completion::Message(wait.text),
                            images: wait.images,
                            into_turn: wait.into_turn,
                        };
                        let end = goal.then(|| super::goal::transcript_mark(tab.pane.as_ref().unwrap()));
                        let entered = submit_enter_kind(tab, input, false, now);
                        if let Some(paste) = wait.goal {
                            let chat = &mut tab.pane.as_mut().unwrap().chat;
                            if entered {
                                if paste.for_goal {
                                    if let Some(goal) = &mut tab.goal {
                                        goal.exposed = true;
                                    }
                                    tab.goal_sending = end;
                                }
                                chat.staging.goal_outcome = Some(GoalOutcome::Entered);
                                let sent = chat.staging.sent.last_mut().unwrap();
                                sent.goal = true;
                                sent.paste_marker = marker;
                            } else {
                                let line = chat.staging.retry.take().unwrap().expected;
                                chat.withdraw_goal(line, wait.stamp, paste, now);
                            }
                        }
                    }
                }
                return true;
            }
        }
        if let Some(wait) = &chat.staging.echo {
            let job = tab.in_place.as_ref().map(|job| (job.token, job.stage));
            // The handover's /clear with a record still being written at the transcript's end:
            // no change yet. Its Enter waits for the record, tick by tick, rather than the
            // handover stopping for good; the echo's own deadline still ends the wait.
            // Read once a tick: whether its own job still waits for it, and what the session's
            // transcript is to the summary now.
            let compact_job = chat.job_clear.as_ref().is_some_and(|clear| clear.guard.compact_in_place);
            let stopped_msg = if compact_job { COMPACT_STOPPED } else { CLEAR_STOPPED };
            let guard = chat.job_clear.as_ref().map(|clear| (clear.guard.waits(job), clear.guard.cover()));
            let unsettled = guard == Some((true, Cover::Unsettled));
            let result = if guard.is_some_and(|(waits, _)| !waits || chat.clear_withheld.is_some()) {
                Some(Err(stopped_msg))
            } else if wait.rename {
                // A tick can see a transient redraw, stale transcript state or a paused window
                // between the two keys. Check the actual echo before expiring this wait, even
                // on a late tick. On timeout, keep ownership for checked take-back.
                let echoed = chat.output_epoch != wait.stamp.epoch && screen::rename_echo(&tab.term.screen, &wait.line);
                if may_rename && echoed && pane.model.chat.pending.is_none() && rename_input(tab) {
                    Some(Ok(()))
                } else if may_rename && now >= wait.due {
                    Some(Err(COMMAND_TIMEOUT))
                } else {
                    None
                }
            } else if !can_confirm(tab, now, wait.stamp, false) {
                Some(Err(COMMAND_INTERRUPTED))
            } else if may_write && now >= wait.due {
                Some(Err(if unsettled { CLEAR_CHANGED } else { COMMAND_TIMEOUT }))
            } else if may_write
                && !unsettled
                && chat.output_epoch != wait.stamp.epoch
                && if guard.is_some() {
                    screen::exact_command(&tab.term.screen, &wait.line)
                } else {
                    shown_exactly(tab, &wait.line)
                }
            {
                Some(Ok(()))
            } else {
                None
            };
            if let Some(result) = result {
                let screen = &tab.term.screen;
                let shows = if wait.rename {
                    screen::rename_echo(screen, &wait.line)
                } else if guard.is_some() {
                    screen::exact_command(screen, &wait.line)
                } else {
                    shown_exactly(tab, &wait.line)
                };
                let (clean, hidden) = (clean_prompt(screen), prompt(screen).is_none());
                let readable = !hidden || screen::shows_some_input(screen);
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                let wait = chat.staging.echo.take().unwrap();
                // The last check before the Enter that runs the handover's /clear, in this same
                // tick: its own job still waits for it, the session is still covered, and nothing
                // of the user's is in the box or was typed or sent since its keys (a /clear under
                // it would leave the cleared session with the user's text and no handover).
                let result = match (&result, &chat.job_clear) {
                    (Ok(()), Some(clear)) if guard != Some((true, Cover::Yes)) => {
                        Err(if guard.is_some_and(|(waits, _)| waits) {
                            CLEAR_CHANGED
                        } else if clear.guard.compact_in_place {
                            COMPACT_STOPPED
                        } else {
                            CLEAR_STOPPED
                        })
                    }
                    (Ok(()), Some(clear))
                        if chat.has_draft() || chat.queue.is_some() || chat.input_since(clear.typed) =>
                    {
                        Err(if clear.guard.compact_in_place { COMPACT_INPUT } else { CLEAR_INPUT })
                    }
                    _ => result,
                };
                if let (Err(error), Some(clear)) = (&result, &chat.job_clear) {
                    let compact = clear.guard.compact_in_place;
                    chat.clear_withheld = Some(match *error {
                        CLEAR_CHANGED => WITHHELD_CHANGED,
                        CLEAR_INPUT | COMPACT_INPUT => {
                            if compact {
                                WITHHELD_COMPACT_INPUT
                            } else {
                                WITHHELD_INPUT
                            }
                        }
                        COMMAND_TIMEOUT => {
                            if compact {
                                WITHHELD_COMPACT_NOT_SHOWN
                            } else {
                                WITHHELD_NOT_SHOWN
                            }
                        }
                        _ => {
                            if compact {
                                WITHHELD_COMPACT_NOT_TAKEN
                            } else {
                                WITHHELD_NOT_TAKEN
                            }
                        }
                    });
                }
                match result {
                    // A command Chat typed on its own and did not enter: exactly its text comes off
                    // the input again, once the input can be read (a permission prompt drawn over
                    // it hides it; its card answers it meanwhile).
                    // (The demo has no CLI to take a command, nor anything to take off.)
                    Err(_) if wait.rename || !wait.from_editor && (shows || hidden) && !chat.demo => {
                        let epoch =
                            if wait.rename && !shows { wait.stamp.epoch } else { chat.output_epoch.wrapping_sub(1) };
                        let step = OwnedStep::Withdraw { presses: 0 };
                        let (due, last) = (now, now + OWNED_LIMIT);
                        let stamp = wait.stamp;
                        let seen = now;
                        chat.staging.owned = Some(Owned {
                            line: wait.line,
                            stamp,
                            step,
                            epoch,
                            due,
                            last,
                            seen,
                            was_resting: false,
                            rename: wait.rename,
                            rows: Vec::new(),
                            // What the input shows now; an input it cannot read keeps the last reading.
                            read: if shows {
                                Reading::Exact
                            } else if readable {
                                Reading::Other
                            } else {
                                wait.read
                            },
                            goal: None,
                        });
                        if !wait.rename {
                            chat.error = None;
                            chat.retry = None;
                        }
                    }
                    Err(error) if !wait.from_editor && clean => {
                        chat.staging.result = Some(CommandResult::Withdrawn);
                        chat.refused(error, None);
                    }
                    Err(error) => {
                        if !wait.from_editor {
                            chat.staging.result = Some(CommandResult::Left);
                        }
                        chat.staging.recovery =
                            Some(Recovery::Command(Stamp { epoch: chat.output_epoch, ..wait.stamp }));
                        chat.refused(error, None);
                    }
                    Ok(()) => {
                        let (line, from_editor, stamp, rename) =
                            (wait.line.clone(), wait.from_editor, wait.stamp, wait.rename);
                        let entered = submit_enter_kind(
                            tab,
                            EnterOnly {
                                stamp: wait.stamp,
                                expected: wait.line.clone(),
                                completion: Completion::Command { line: wait.line, from_editor },
                                images: Vec::new(),
                                into_turn: false,
                            },
                            rename,
                            now,
                        );
                        let chat = &mut tab.pane.as_mut().unwrap().chat;
                        let job_failed = !entered && chat.job_clear.as_ref().is_some_and(|clear| clear.enter_failed);
                        if !from_editor && entered && chat.demo {
                            // No CLI behind the demo to let go of it.
                            chat.staging.result = Some(CommandResult::Taken);
                        } else if !from_editor && (rename || entered || job_failed) {
                            // A failed managed Enter is withdrawn and retried, never left in the
                            // composer's manual Press Enter state. A handover's /clear whose Enter
                            // failed is withdrawn the same way (exactly its line, at rest), never
                            // left for a later Enter.
                            let retry = !entered;
                            let (step, epoch, due) = if retry {
                                (OwnedStep::Withdraw { presses: 0 }, chat.output_epoch.wrapping_sub(1), now)
                            } else {
                                (OwnedStep::Entered, chat.output_epoch, now + ENTER_CONFIRM)
                            };
                            let last = now + OWNED_LIMIT;
                            let seen = now;
                            chat.staging.owned = Some(Owned {
                                line,
                                stamp,
                                step,
                                epoch,
                                due,
                                last,
                                seen,
                                was_resting: false,
                                rename,
                                rows: Vec::new(),
                                // Its exact echo was just confirmed.
                                read: Reading::Exact,
                                goal: None,
                            });
                        }
                    }
                }
                return true;
            }
            if wait.rename {
                let screen = &tab.term.screen;
                if prompt(screen).is_some() || screen::shows_some_input(screen) {
                    let read = if screen::rename_echo(screen, &wait.line) { Reading::Exact } else { Reading::Other };
                    tab.pane.as_mut().unwrap().chat.staging.echo.as_mut().unwrap().read = read;
                }
            }
        }
        let pane = tab.pane.as_ref().unwrap();
        let chat = &pane.chat;
        if chat.queue.as_ref().is_some_and(|q| q.awaiting && q.generation != pane.model.chat.generation)
            && !chat.awaiting_transcript
        {
            // The new chat's transcript appeared: the queued draft follows it.
            let (generation, latest) = (pane.model.chat.generation, pane.model.chat.latest.map(|x| x.0));
            let queue = tab.pane.as_mut().unwrap().chat.queue.as_mut().unwrap();
            (queue.generation, queue.latest, queue.awaiting) = (generation, latest, false);
            return true;
        }
        if let Some(wait) = &chat.staging.command {
            let error = blocked(tab, now, Intent::Slash);
            if error.is_none() && may_write {
                let wait = tab.pane.as_mut().unwrap().chat.staging.command.take().unwrap();
                Self::submit_slash(tab, now, &wait.line, wait.from_editor);
                return true;
            }
            if now >= wait.due || error.is_some_and(|e| e != NO_QUIET_PROMPT) {
                if let Some(error) = error.filter(|e| super::screen_report::worth(e)) {
                    super::screen_report::save(tab, now, error);
                }
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.staging.command = None;
                chat.refused(error.unwrap_or(NO_QUIET_PROMPT), Some(Intent::Slash));
                return true;
            }
        }
        let chat = &tab.pane.as_ref().unwrap().chat;
        let write_owned = if chat.staging.owned.as_ref().is_some_and(|owned| {
            owned.rename || chat.job_clear.is_some() && matches!(owned.step, OwnedStep::Withdraw { .. })
        }) {
            may_rename
        } else {
            may_write
        };
        if follow_owned(tab, now, write_owned) || watch_unseen(tab, now) {
            return true;
        }
        if take_back(tab, now, may_write) {
            return true;
        }
        let pane = tab.pane.as_ref().unwrap();
        let chat = &pane.chat;
        if let Some(queue) = &chat.queue {
            if chat.identity_unverified
                || pane.model.error.is_some()
                || pane.model.chat.generation != queue.generation
                || queue.session.is_some() && tab.session != queue.session
                || chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now).0 == Gate::Ended
            {
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.queue = None;
                chat.refused("The session changed or ended. The queue was cancelled; draft kept.", None);
                return true;
            }
            let intent = if queue.interrupted(tab, now) { Intent::Interrupted } else { queue.intent };
            // The screen's idle input releases it as a newer completion does: the transcript may
            // never show one (an interrupted turn, a command, a resumed session).
            let idle = chat.screen_idle(&tab.term, now);
            // Never past keys of a card, a mode change or Ctrl+B still on their way: the draft
            // stays queued until they have gone (the send itself would refuse and drop the queue).
            if may_write
                && !chat.pictures_loading()
                && chat.waiting().is_none()
                && !chat.enter_only()
                && (matches!(intent, Intent::Interrupted | Intent::Now | Intent::Override)
                    || idle
                    || queue.completed(&pane.model.chat))
                && blocked(tab, now, intent).is_none()
                && (chat.demo || clean_prompt(&tab.term.screen))
            {
                let released = tab.pane.as_mut().unwrap().chat.queue.take();
                Self::send_with_intent(tab, now, intent, false, released);
                return changed || tab.pane.as_ref().unwrap().chat.queue.is_none();
            }
        }
        if chat.staging.retry.as_ref().is_some_and(|retry| !retry.stamp.matches(tab)) {
            tab.pane.as_mut().unwrap().chat.interrupt_submission();
            return true;
        }
        if let Some(intent) = chat.retry.filter(|_| !chat.managed_rename_in_flight()) {
            let error = blocked(tab, now, intent);
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            let updated = chat.error != error;
            chat.error = error;
            if error.is_none() {
                chat.retry = None;
            }
            return changed || updated;
        }
        changed
    }

    pub(super) fn submit_slash(tab: &mut Tab, now: Instant, line: &str, from_editor: bool) {
        Self::submit_slash_kind(tab, now, line, from_editor, SlashKind::User);
    }

    /// An automatic handover keeps its summary in memory until the slash gate is ready to stage.
    pub(super) fn in_place_clear_ready(tab: &Tab, now: Instant) -> bool {
        blocked(tab, now, Intent::Slash).is_none()
    }

    pub(super) fn submit_rename(tab: &mut Tab, now: Instant, line: &str) {
        Self::submit_slash_kind(tab, now, line, false, SlashKind::Rename);
    }

    fn submit_slash_kind(tab: &mut Tab, now: Instant, line: &str, from_editor: bool, kind: SlashKind) {
        let rename = kind == SlashKind::Rename;
        if tab.stream.is_some() {
            return super::stream::slash(tab, now, line, from_editor);
        }
        // A command followed by more lines, from the box and past its confirmation (`/compact`
        // with instructions): one paste that keeps the line breaks, into an idle input only.
        if kind == SlashKind::User && from_editor && slash_with_lines(line) {
            return Self::chat_send(tab, now, false);
        }
        if !rename {
            clear_recovery(tab, now);
        }
        let error = blocked(tab, now, Intent::Slash);
        // A command refused for a running turn while the screen reads idle, or for a screen Chat
        // could not read: worth a report (a prompt still settling is waited for first).
        let at_rest = error == Some(BUSY_CMD) && tab.pane.as_ref().is_some_and(|p| p.chat.screen_idle(&tab.term, now));
        let report = error
            .filter(|e| super::screen_report::worth(e) && *e != NO_QUIET_PROMPT)
            .or(at_rest.then_some("A turn is running (the screen reads idle)"));
        if let Some(why) = report.filter(|_| !rename) {
            super::screen_report::save(tab, now, why);
        }
        let stamp = Stamp::at(tab);
        let job = tab.in_place.as_ref().map(|job| (job.token, job.stage));
        let pane = tab.pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        if chat.locked() {
            if !rename {
                chat.refused("Cancel the queued or pending send before running a command.", None);
            }
            return;
        }
        if kind == SlashKind::User {
            chat.recall.end();
        }
        if from_editor && let Some(why) = attachment_refusal(chat, line) {
            chat.refused(why, None);
            return;
        }
        let Some(bytes) = slash_bytes(line) else {
            if !rename {
                chat.refused(BAD_COMMAND, None);
            }
            return;
        };
        // The handover's own /clear: only for this call (a /clear typed by the user has none).
        // It is never deferred to the gate's own later tick: the handover's step tries again,
        // with its checks, once the prompt is quiet.
        let guard = if kind == SlashKind::User { chat.clear_guard.take() } else { None };
        if kind == SlashKind::User
            && error == Some(NO_QUIET_PROMPT)
            && !chat.demo
            && chat.staging.command.is_none()
            && guard.is_none()
        {
            // The prompt may only be settling (a turn just ended, a key just went): the command
            // waits a moment for it and runs by itself.
            chat.staging.command = Some(CommandWait { due: now + COMMAND_WAIT, line: line.to_owned(), from_editor });
            chat.commands.open = false;
            chat.error = None;
            chat.retry = None;
            return;
        }
        if let Some(error) = error {
            if !rename {
                chat.refused(error, Some(Intent::Slash));
            }
            return;
        }
        if let Some(guard) = &guard
            && !guard.holds(job)
        {
            if guard.unsettled(job) {
                // A record still being written: nothing is typed, and the handover's step tries
                // again (it is no change until the record is read).
                chat.refused(CLEAR_UNSETTLED, None);
                return;
            }
            chat.clear_withheld = Some(WITHHELD_CHANGED);
            chat.refused(CLEAR_CHANGED, None);
            return;
        }
        // Attached files and pictures go after the command as its argument text. The pictures are
        // saved only now, once the command is really going out.
        let full;
        let (line, bytes) = if from_editor && !chat.chips.is_empty() {
            match attached_line(&chat.chips, line).and_then(|l| {
                let too_long = l.len() > 4096;
                slash_bytes(&l).map(|b| (l, b)).ok_or(if too_long { LINE_TOO_LONG } else { BAD_COMMAND })
            }) {
                Ok((l, b)) => {
                    full = l;
                    (full.as_str(), b)
                }
                Err(error) => {
                    chat.refused(error, None);
                    return;
                }
            }
        } else {
            (line, bytes)
        };
        pane.note_composer_input();
        if let Err(error) = write(tab, &bytes, line) {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            if rename {
                // Even a write that reports failure may have put the line on the input.
                chat.staging.owned = Some(Owned {
                    line: line.to_owned(),
                    stamp,
                    step: OwnedStep::Withdraw { presses: 0 },
                    epoch: stamp.epoch,
                    due: now,
                    last: now + OWNED_LIMIT,
                    seen: now,
                    was_resting: false,
                    rename,
                    rows: Vec::new(),
                    read: Reading::Other,
                    goal: None,
                });
            } else {
                chat.staging.recovery = Some(Recovery::Command(stamp));
                chat.refused(error, None);
            }
            return;
        }
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if !rename {
            if kind == SlashKind::User {
                chat.commands.open = false;
            }
            chat.error = None;
            chat.retry = None;
            chat.staging.unseen = None;
        }
        // The live-record recheck before a managed rename can take time; do not spend its
        // echo window before the command text has even gone to the PTY.
        let started = if rename { now.max(Instant::now()) } else { now };
        chat.staging.echo = Some(EchoWait {
            blocked: None,
            stamp,
            due: started + ECHO_TIMEOUT,
            line: line.to_owned(),
            from_editor,
            rename,
            read: Reading::Other,
        });
        if let Some(guard) = guard {
            chat.job_clear =
                Some(super::JobClear { guard, typed: Instant::now(), enter_failed: false, entered: false });
            chat.staging.result = None;
        }
    }

    pub(super) fn retry_enter(tab: &mut Tab, now: Instant) {
        // As Stop: the drawer shows Claude's terminal, where the Enter goes.
        tab.pane.as_mut().unwrap().chat.drawer_back_to_claude();
        if super::in_place::own_first_message(tab) && super::in_place::first_target_changed(tab) {
            tab.pane.as_mut().unwrap().chat.interrupt_submission();
            return;
        }
        let chat = &tab.pane.as_ref().unwrap().chat;
        let Some(retry) = &chat.staging.retry else { return };
        // A handover's /clear goes only while its own job still waits for it.
        let job = tab.in_place.as_ref().map(|job| (job.token, job.stage));
        if let Some(clear) = chat.job_clear.as_ref().filter(|clear| !clear.guard.holds(job)) {
            let msg = if clear.guard.compact_in_place { COMPACT_STOPPED } else { CLEAR_STOPPED };
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            (chat.staging.retry, chat.job_clear) = (None, None);
            chat.refused(msg, None);
            return;
        }
        if !can_confirm(tab, now, retry.stamp, retry.into_turn)
            || !shows_sent(tab, &retry.expected, &retry.images, false)
        {
            tab.pane.as_mut().unwrap().chat.refused(ENTER_WAIT, None);
            return;
        }
        let retry = tab.pane.as_mut().unwrap().chat.staging.retry.take().unwrap();
        submit_enter(tab, retry);
    }
}

/// What became of the handover's own `/clear`, once the gate recorded it: taken (or, after terminal
/// input following its Enter, most likely taken) ends the tracking; withdrawn, left, or gone with
/// nothing in flight (terminal input before its Enter) is a `/clear` not taken, for the step.
/// Only a `/clear` taken back exactly off the input keeps [`WITHHELD_NOT_SHOWN`] (typed again).
fn not_shown_is_final(chat: &mut Chat) {
    if chat.clear_withheld == Some(WITHHELD_NOT_SHOWN) {
        chat.clear_withheld = Some(WITHHELD_NOT_TAKEN);
    } else if chat.clear_withheld == Some(WITHHELD_COMPACT_NOT_SHOWN) {
        chat.clear_withheld = Some(WITHHELD_COMPACT_NOT_TAKEN);
    }
}

fn settle_job_clear(tab: &mut Tab) -> bool {
    let Some(pane) = tab.pane.as_mut() else { return false };
    let chat = &mut pane.chat;
    let Some(clear) = &chat.job_clear else {
        return false;
    };
    let compact = clear.guard.compact_in_place;
    let enter_failed = clear.enter_failed;
    let staging = &chat.staging;
    let in_flight = staging.echo.is_some() || staging.owned.is_some() || staging.retry.is_some();
    let not_taken = if compact { WITHHELD_COMPACT_NOT_TAKEN } else { WITHHELD_NOT_TAKEN };
    match staging.result {
        // Not taken back cleanly: a command that never showed is no longer one to type again.
        Some(CommandResult::Taken | CommandResult::Unknown) => not_shown_is_final(chat),
        Some(CommandResult::Withdrawn) if enter_failed => {
            chat.clear_withheld.get_or_insert(if compact {
                WITHHELD_COMPACT_ENTER_FAILED
            } else {
                WITHHELD_ENTER_FAILED
            });
        }
        Some(CommandResult::Left) if enter_failed => {
            if chat.clear_withheld.is_none() {
                chat.refused(if compact { COMPACT_LEFT } else { CLEAR_LEFT }, None);
            }
            chat.clear_withheld.get_or_insert(if compact { WITHHELD_COMPACT_LEFT } else { WITHHELD_CLEAR_LEFT });
        }
        Some(CommandResult::Withdrawn) => {
            chat.clear_withheld.get_or_insert(not_taken);
        }
        Some(CommandResult::Left | CommandResult::Partial | CommandResult::Other) => {
            not_shown_is_final(chat);
            chat.clear_withheld.get_or_insert(not_taken);
        }
        None if !in_flight => {
            chat.clear_withheld.get_or_insert(not_taken);
        }
        None => return false,
    }
    chat.job_clear = None;
    true
}

impl Chat {
    /// The box shows a refusal the gate checks again by itself (`retry`) and clears once it no
    /// longer holds. Any other notice stays until the user acts: nothing to wait for.
    pub(in crate::view::chat) fn gate_retries(&self) -> bool {
        self.error.is_some() && self.retry.is_some()
    }

    /// Why the handover stops when the user types in the terminal now, while its own command is
    /// typed and not taken: waiting for its echo or its Enter, or being taken back off the input
    /// (after an Enter Claude Code did not take, or one that could not be written).
    pub(in crate::view::chat) fn job_clear_terminal_reason(&self) -> Option<&'static str> {
        let clear = self.job_clear.as_ref()?;
        let compact = clear.guard.compact_in_place;
        if self.staging.echo.is_some() || self.staging.retry.is_some() {
            return Some(if compact { WITHHELD_COMPACT_TERMINAL } else { WITHHELD_TERMINAL });
        }
        let owned = self.staging.owned.as_ref()?;
        matches!(owned.step, OwnedStep::Withdraw { .. }).then_some(if clear.enter_failed {
            if compact { WITHHELD_COMPACT_TERMINAL_ENTER_FAILED } else { WITHHELD_TERMINAL_ENTER_FAILED }
        } else if clear.entered {
            if compact { WITHHELD_COMPACT_TERMINAL_NOT_TAKEN } else { WITHHELD_TERMINAL_NOT_TAKEN }
        } else if compact {
            WITHHELD_COMPACT_TERMINAL_NOT_SHOWN
        } else {
            WITHHELD_TERMINAL_NOT_SHOWN
        })
    }

    /// The summary the handover's own `/clear` is guarded by, while the gate has it.
    pub(crate) fn job_clear_basis(
        &self,
    ) -> impl Iterator<Item = (std::path::PathBuf, crate::auto_handover::Stamp)> + '_ {
        let guards = self.job_clear.as_ref().map(|clear| &clear.guard).into_iter().chain(self.clear_guard.as_ref());
        guards.filter_map(|guard| guard.basis.clone())
    }

    /// The handover is over: a command of its still waiting for a press of Enter (after a failed
    /// write) is dropped; one still in the gate's hands checks the job itself and is withheld.
    pub(in crate::view::chat) fn end_job_clear(&mut self) {
        self.clear_withheld = None;
        let Some(clear) = &self.job_clear else { return };
        if self.staging.echo.is_some() || self.staging.owned.is_some() {
            return;
        }
        let msg = if clear.guard.compact_in_place { COMPACT_STOPPED } else { CLEAR_STOPPED };
        if self.staging.retry.take().is_some() {
            self.refused(msg, None);
        }
        self.job_clear = None;
    }

    /// The handover's own `/compact` already completed (`compact_boundary` arrived in the JSONL):
    /// drop its finished command confirmation and slash flag so the post-compaction continue
    /// message (or the user's next message) is not blocked by our own finished `/compact`.
    pub(crate) fn finish_job_compact(&mut self, job: u64) {
        let own = self.job_clear.as_ref().is_some_and(|c| c.guard.compact_in_place && c.guard.job == job && c.entered);
        if own {
            self.job_clear = None;
            self.clear_withheld = None;
            self.staging.owned.take_if(|o| !o.rename && o.goal.is_none() && o.line == "/compact");
            self.staging.unseen.take_if(|line| line == "/compact");
        }
        self.slash = false;
        self.cli_report.tracking = false;
    }
}

/// Which of the messages Chat sent the input shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PutBack {
    /// This one of `Staging::sent`.
    Sent(usize),
    /// Several that are not the same message.
    Alike,
    /// None.
    Other,
}

/// Reads which sent message the input shows. That a message is there is enough for its Enter, not to
/// clear it and give a text back in its place: Claude Code draws only the first part of a joined
/// emoji and one marker for any long paste, so two different messages can look the same. One that
/// reads exactly as typed is no better proof (`👩` is drawn for `👩` and for `👩‍💻`).
fn put_back(tab: &Tab) -> PutBack {
    let screen = &tab.term.screen;
    let sent = &tab.pane.as_ref().unwrap().chat.staging.sent;
    let shown = |sent: &Sent| {
        if sent.images.is_empty() {
            shown_exactly(tab, &sent.expected)
                || sent.paste_marker.as_ref().is_some_and(|marker| prompt(screen).as_ref() == Some(marker))
        } else {
            screen::shows_picture_input(
                screen,
                &sent.images,
                &sent.expected,
                sent.expected.contains(['\r', '\n']) || sent.expected.contains(screen::PASTES_APART),
            )
        }
    };
    let mut found = sent.iter().enumerate().rev().filter(|(_, sent)| shown(sent));
    let Some((index, last)) = found.next() else { return PutBack::Other };
    if found.all(|(_, other)| (&other.expected, &other.text, other.goal) == (&last.expected, &last.text, last.goal)) {
        PutBack::Sent(index)
    } else {
        PutBack::Alike
    }
}

/// Interrupted before any answer, Claude Code takes the turn out of the conversation and puts the
/// prompt back on its input (2.1.332), where it would block every later send. While that input
/// shows exactly the message Chat last submitted, with no turn running and nothing else typed
/// into the terminal since, Chat empties it with Ctrl+U (one line per key, each after the screen
/// showed the one before) and gives the text back to the message box. Only an empty box with no
/// attachments and no held draft takes it back: otherwise the message stays on the CLI input,
/// with a notice, so that no text is ever cleared without a place to go. So does one that another
/// message sent in the same turn looks like ([`put_back`]).
fn take_back(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    let pane = tab.pane.as_ref().unwrap();
    let chat = &pane.chat;
    let screen = &tab.term.screen;
    if chat.staging.sent.is_empty() {
        return false;
    }
    let resting = chat.screen_resting(&tab.term, now);
    let Some(step) = &chat.staging.takeback else {
        let settled = may_write && chat.waiting().is_none() && !chat.enter_only() && resting && !clean_prompt(screen);
        if !settled {
            return false;
        }
        let index = match put_back(tab) {
            PutBack::Sent(index) => index,
            // Something else rests on the input after a stop: the next send would wait for it
            // without a word.
            PutBack::Other if !chat.staging.stopped => return false,
            left => {
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.staging.sent.clear();
                chat.staging.stopped = false;
                chat.refused(if left == PutBack::Alike { TAKEBACK_ALIKE } else { TAKEBACK_OTHER }, None);
                return true;
            }
        };
        let box_free = !chat.has_draft() && chat.queue.is_none();
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if let Some(id) = chat.staging.sent[index].paste_id {
            chat.cancel_terminal_paste(id);
        }
        if box_free {
            let epoch = chat.output_epoch.wrapping_sub(1);
            chat.staging.takeback = Some(Takeback { epoch, presses: 0, due: now + TAKEBACK_STEP, clean: None, index });
        } else {
            // The message stays where the user can see it, and the box keeps its draft (a held
            // one is let go when the user types in the terminal, and stays in the box).
            chat.staging.sent.clear();
            chat.staging.stopped = false;
            chat.refused(TAKEBACK_HELD, None);
        }
        return true;
    };
    if clean_prompt(screen) {
        // The input reads empty. Settled (quiet), that is so. With output still coming (a turn
        // that starts by itself, a redraw) one reading may be a screen caught half way, with
        // part of the message still on the input: it counts once a second reading of newer
        // output, both after the last Ctrl+U's, reads empty too.
        let epoch = chat.output_epoch;
        let fresh = epoch != step.epoch;
        let confirmed = chat.quiet(now) || fresh && step.clean.is_some_and(|first| first != epoch);
        if confirmed {
            give_back(&mut tab.pane.as_mut().unwrap().chat, false);
            return true;
        }
        if now >= step.due {
            // No Enter went with the keys, so the message was not sent: it comes back to the
            // box rather than nowhere, with a word to check what the CLI input still holds.
            give_back(&mut tab.pane.as_mut().unwrap().chat, true);
            return true;
        }
        if fresh && step.clean.is_none() {
            tab.pane.as_mut().unwrap().chat.staging.takeback.as_mut().unwrap().clean = Some(epoch);
        }
        return false;
    }
    if step.clean.is_some() {
        // Not two readings in a row.
        tab.pane.as_mut().unwrap().chat.staging.takeback.as_mut().unwrap().clean = None;
    }
    let chat = &tab.pane.as_ref().unwrap().chat;
    let Some(step) = &chat.staging.takeback else { return false };
    let sent = &chat.staging.sent[step.index];
    if sent.goal {
        let pane = tab.pane.as_ref().unwrap();
        let decision = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
        let ours = shown_exactly(tab, &sent.expected)
            || sent.paste_marker.as_ref().is_some_and(|marker| prompt(screen).as_ref() == Some(marker));
        if !ours || decision.1.is_some() || decision.0 == Gate::Running {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.staging.takeback = None;
            chat.staging.sent.clear();
            chat.refused(GOAL_LEFT, None);
            return true;
        }
    }
    let input = prompt(screen).is_some() || screen::shows_some_input(screen);
    if step.presses >= TAKEBACK_KEYS || now >= step.due || screen::working(screen) || !input {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.staging.takeback = None;
        chat.staging.sent.clear();
        chat.refused(TAKEBACK_FAILED, None);
        return true;
    }
    if !may_write || chat.output_epoch == step.epoch {
        return false;
    }
    let (presses, index) = (step.presses + 1, step.index);
    tab.pane.as_mut().unwrap().note_composer_input();
    let written = write(tab, CLEAR_LINE, "");
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    match written {
        Ok(()) => {
            chat.staging.takeback =
                Some(Takeback { epoch: chat.output_epoch, presses, due: now + TAKEBACK_STEP, clean: None, index })
        }
        Err(error) => {
            chat.staging.takeback = None;
            chat.staging.sent.clear();
            chat.refused(error, None);
        }
    }
    true
}

/// A command Chat typed on its own, after its keys. Entered: taken once the input lets go of it
/// (another text at rest, or an empty input); still exactly on the input after `ENTER_CONFIRM`,
/// Enter was lost and the line is withdrawn. An input Chat cannot read (a panel the command
/// opened, a prompt a card answers) is waited for until `OWNED_LIMIT`: the line still read there
/// is left (said), else the command ran and following ends without a word (said after all should
/// the input later show exactly the line at rest: `watch_unseen`).
/// Withdrawn: Ctrl+U, one press at a time, only while the input shows exactly the line at rest and
/// the gate would let a key go (`can_withdraw`), until it reads empty; time a turn runs does not
/// count against the limit. Text of anyone else's on the input is never cleared; terminal input
/// ends the following (`interrupt_staging`; after Enter the result is unknown). A command
/// that does not run ends Claude Code's command tracking with it, and the box says what happened.
fn follow_owned(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    let pane = tab.pane.as_ref().unwrap();
    let chat = &pane.chat;
    let Some(owned) = &chat.staging.owned else { return false };
    let screen = &tab.term.screen;
    let fresh = chat.output_epoch != owned.epoch;
    let readable = prompt(screen).is_some();
    let goal = owned.goal.is_some();
    let retry_on_clean = owned.goal.as_ref().is_some_and(|paste| paste.retry_on_clean)
        && pane.model.chat.delivery > owned.stamp.delivery;
    let layout = if owned.rename { screen::rename_layout(screen, &owned.line) } else { None };
    let exactly = if chat.job_clear.is_some() {
        screen::exact_command(screen, &owned.line)
    } else if owned.rename {
        layout.is_some()
    } else {
        shown_exactly(tab, &owned.line)
            || owned
                .goal
                .as_ref()
                .and_then(|paste| paste.marker.as_ref())
                .is_some_and(|seen| screen::single_line_paste(screen).as_ref() == Some(seen))
    };
    // What a Ctrl+U that clears only the cursor's row leaves of a wrapped rename: still its own.
    let prefix = owned.rename && !exactly && screen::rename_prefix(screen, &owned.rows);
    let resting = chat.screen_resting(&tab.term, now);
    let rename = owned.rename;
    let at_rest = if rename {
        may_write && resting && rename_input(tab)
    } else {
        goal && may_write && chat.enabled && resting && (readable || exactly) && !busy_title(&tab.program_title)
    };
    let managed = rename || goal;
    if managed {
        let owned = tab.pane.as_mut().unwrap().chat.staging.owned.as_mut().unwrap();
        if let Some(rows) = layout {
            owned.rows = rows;
        }
        if readable || screen::shows_some_input(&tab.term.screen) {
            owned.read = if exactly {
                Reading::Exact
            } else if prefix {
                Reading::FirstRows
            } else {
                Reading::Other
            };
        }
        if !at_rest || !owned.was_resting {
            owned.last += now.saturating_duration_since(owned.seen);
        }
        (owned.seen, owned.was_resting) = (now, at_rest);
    }
    let pane = tab.pane.as_ref().unwrap();
    let owned = pane.chat.staging.owned.as_ref().unwrap();
    let end = |tab: &mut Tab, result: CommandResult, notice: Option<&'static str>| {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.staging.owned = None;
        // What a rename leaves, as last read: its exact line, its first rows, or neither.
        let result = match result {
            CommandResult::Left if rename && !exactly => {
                if prefix {
                    CommandResult::Partial
                } else {
                    CommandResult::Other
                }
            }
            result => result,
        };
        if !goal {
            chat.staging.result = Some(result);
        }
        if goal {
            // Taken off a clear input, the reminder simply goes again: only one that may be left on
            // the input stops the goal and says so.
            chat.staging.goal_outcome = Some(match result {
                CommandResult::Withdrawn if retry_on_clean => GoalOutcome::Recovered,
                CommandResult::Withdrawn => GoalOutcome::Withdrawn,
                _ => GoalOutcome::Failed,
            });
            if result == CommandResult::Withdrawn {
                chat.error = None;
            } else {
                chat.refused(GOAL_LEFT, None);
            }
        } else if !rename && result != CommandResult::Taken {
            // Nothing of it runs: the command's tracking would wait for an input that never
            // empties by itself.
            chat.slash = false;
            chat.cli_report.tracking = false;
        }
        if let Some(notice) = notice.filter(|_| !managed) {
            chat.refused(notice, None);
        }
        true
    };
    if owned.goal.as_ref().is_some_and(|paste| {
        !super::goal::matches_session(tab, &paste.session)
            || pane.model.chat.generation != owned.stamp.generation
            || pane.chat.identity_unverified
            || tab.term.ended.is_some()
            || !(pane.chat.scripted() || tab.term.running())
    }) {
        return end(tab, CommandResult::Left, None);
    }
    match owned.step {
        OwnedStep::Entered => {
            // One reading caught half way through a redraw is not enough: the input at rest, or
            // read empty.
            if fresh
                && (rename && at_rest && clean_prompt(screen)
                    || !rename && readable && !exactly && (resting || clean_prompt(screen)))
            {
                return end(tab, CommandResult::Taken, None);
            }
            if rename && at_rest && fresh && !exactly {
                return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
            }
            if !owned.rename && now >= owned.last {
                if exactly {
                    return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
                }
                // The line was not read on the input: a command that opens a panel (`/config`,
                // `/mcp`, a bare `/model`) hides it, and ran. Following ends without a word,
                // unless the input later shows exactly the line at rest (`watch_unseen`).
                let line = owned.line.clone();
                end(tab, CommandResult::Taken, None);
                tab.pane.as_mut().unwrap().chat.staging.unseen = Some(line);
                return true;
            }
            if now < owned.due || !(exactly && if rename { at_rest } else { resting }) {
                return false;
            }
            // Enter did not take: the line comes off again.
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            let owned = chat.staging.owned.as_mut().unwrap();
            owned.step = OwnedStep::Withdraw { presses: 0 };
            owned.epoch = chat.output_epoch.wrapping_sub(1);
            owned.seen = now;
            true
        }
        OwnedStep::Withdraw { presses } => {
            // A turn that runs holds the Ctrl+U back (`can_withdraw`): its time does not count
            // against the limit, so the line still comes off once the turn is over.
            let running = screen::working(screen)
                || busy_title(&tab.program_title)
                || !owned.rename && pane.chat.pending_call(&pane.model.chat, screen).is_some();
            if running {
                if !managed {
                    let chat = &mut tab.pane.as_mut().unwrap().chat;
                    let owned = chat.staging.owned.as_mut().unwrap();
                    owned.last += now.saturating_duration_since(owned.seen);
                    owned.seen = owned.seen.max(now);
                }
                return false;
            }
            tab.pane.as_mut().unwrap().chat.staging.owned.as_mut().unwrap().seen = now;
            let pane = tab.pane.as_ref().unwrap();
            let chat = &pane.chat;
            let Some(owned) = &chat.staging.owned else { return false };
            let own = exactly || prefix;
            // A wrapped rename may take a press per row should Ctrl+U clear only the cursor's row.
            let limit = if rename {
                let extra = owned.rows.len().saturating_sub(1);
                OWNED_PRESSES.saturating_add(u8::try_from(extra).unwrap_or(u8::MAX))
            } else {
                OWNED_PRESSES
            };
            if clean_prompt(screen)
                && (rename && fresh && at_rest || goal && fresh && resting || !managed && (fresh || presses == 0))
            {
                // The handover's command whose Enter reported a failure, gone before any Ctrl+U:
                // not taken off by Switch, so it may have run.
                if presses == 0
                    && let Some(clear) = chat.job_clear.as_ref().filter(|clear| clear.enter_failed)
                {
                    let (withheld, notice) = if clear.guard.compact_in_place {
                        (WITHHELD_COMPACT_ENTER_UNSURE, COMPACT_MAY_HAVE_RUN)
                    } else {
                        (WITHHELD_ENTER_UNSURE, CLEAR_MAY_HAVE_RUN)
                    };
                    tab.pane.as_mut().unwrap().chat.clear_withheld = Some(withheld);
                    return end(tab, CommandResult::Withdrawn, Some(notice));
                }
                return end(tab, CommandResult::Withdrawn, Some(COMMAND_WITHDRAWN));
            }
            if !managed && (now >= owned.last || presses >= OWNED_PRESSES) {
                return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
            }
            if rename && at_rest && (now >= owned.last && (!own || presses > 0) || presses >= limit && now >= owned.due)
            {
                return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
            }
            if goal && at_rest && (now >= owned.last || presses >= OWNED_PRESSES && now >= owned.due) {
                return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
            }
            // A rename too long for one row is read across its rows (`rename_layout`): any other
            // input of several rows is neither its line nor what Ctrl+U left of it.
            let shown = readable || rename && screen::shows_some_input(screen);
            if shown && !own && !clean_prompt(screen) && fresh && (!managed || if rename { at_rest } else { resting }) {
                // Someone else's text: never cleared.
                return end(tab, CommandResult::Left, Some(COMMAND_LEFT));
            }
            // A stale transcript call need not prevent taking back our own exact line, but a
            // visible interaction, an unverified session or the agent list having the keys does.
            let ready = if rename {
                at_rest && presses < limit && now >= owned.due && (presses == 0 || fresh)
            } else if goal {
                // A goal's paste: the same checks, and the gate would let a key go.
                fresh
                    && presses < OWNED_PRESSES
                    && now >= owned.due
                    && may_write
                    && exactly
                    && resting
                    && pane.model.chat.generation == owned.stamp.generation
                    && pane.model.error.is_none()
                    && !chat.identity_unverified
                    && tab.term.ended.is_none()
                    && (chat.scripted() || tab.term.running())
                    && screen.modes().bracketed_paste
                    && chat.question_notice().is_none()
                    && !super::question::screens::list_has_keys(screen)
                    && !super::question::screens::agent_shown(screen)
                    && chat.question.cli_agent.is_none()
                    && chat.enabled
                    && !screen::menu(screen)
                    && chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now).1.is_none()
            } else {
                may_write && fresh && resting && can_withdraw(tab, now, owned.stamp)
            };
            if !ready || !own {
                return false;
            }
            tab.pane.as_mut().unwrap().note_composer_input();
            let written = write(tab, CLEAR_LINE, "");
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            match written {
                Ok(()) => {
                    let owned = chat.staging.owned.as_mut().unwrap();
                    owned.step = OwnedStep::Withdraw { presses: presses.saturating_add(1) };
                    owned.epoch = chat.output_epoch;
                    owned.due = now + TAKEBACK_STEP;
                    true
                }
                Err(_) => end(tab, CommandResult::Left, Some(COMMAND_LEFT)),
            }
        }
    }
}

/// A command taken for run while the input could not be read: once the input can be read at
/// rest, it showing exactly the line means the command never ran. Said, and its tracking ends.
fn watch_unseen(tab: &mut Tab, now: Instant) -> bool {
    let chat = &tab.pane.as_ref().unwrap().chat;
    let Some(line) = &chat.staging.unseen else { return false };
    if chat.staging.owned.is_some() || prompt(&tab.term.screen).is_none() || !chat.screen_resting(&tab.term, now) {
        return false;
    }
    let left = shown_exactly(tab, line);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.staging.unseen = None;
    if left {
        chat.staging.result = Some(CommandResult::Left);
        chat.slash = false;
        chat.cli_report.tracking = false;
        chat.refused(COMMAND_LEFT, None);
    }
    left
}

/// The take-back is over: the message goes back to the box (in front of anything there, which
/// the locked composer should never hold), with a word to check the terminal when the CLI input
/// could not be read as empty for sure.
fn give_back(chat: &mut Chat, unsure: bool) {
    let index = chat.staging.takeback.take().map_or(0, |step| step.index);
    let sent = chat.staging.sent.swap_remove(index);
    chat.staging.sent.clear();
    chat.staging.stopped = false;
    chat.queue = None;
    if sent.goal {
        chat.error = unsure.then_some(GOAL_LEFT);
        chat.retry = None;
        return;
    }
    let mut text = sent.text;
    if !chat.editor.text.is_empty() {
        text.push_str("\n\n");
    }
    chat.editor.swap(0..0, &text);
    chat.editor.move_to(0, false);
    chat.error = Some(match (unsure, !sent.images.is_empty()) {
        (true, _) => TAKEBACK_UNSURE,
        (false, true) => TAKEN_BACK_PICTURE,
        (false, false) => TAKEN_BACK,
    });
    chat.retry = None;
}

fn clear_recovery(tab: &mut Tab, now: Instant) -> bool {
    let Some(recovery) = tab.pane.as_ref().unwrap().chat.staging.recovery else { return false };
    if !recovery_ready(tab, now, recovery) {
        return false;
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.staging.recovery = None;
    chat.error = None;
    chat.retry = None;
    true
}

pub(super) fn slash_bytes(line: &str) -> Option<Vec<u8>> {
    let name = line.strip_prefix('/')?.split_ascii_whitespace().next()?;
    if line.as_bytes().get(1).is_none_or(u8::is_ascii_whitespace)
        || !super::commands::valid_name(name)
        || line.len() > 4096
        || line.chars().any(char::is_control)
    {
        return None;
    }
    // Never include Enter: the next stage must see this exact text in the live input row.
    Some(line.as_bytes().to_vec())
}

const NO_PICTURE_FILE: &str = "Chat couldn’t save a pasted picture as a file. Remove it or try again.";
const NO_ATTACH_PATH: &str = "Chat can’t pass these attachments to a command. Remove them or rename the files.";
const PICTURE_LOADING: &str = "Wait for the picture to finish loading before running a command.";

/// Why a slash command in the box cannot take the attached files and pictures, if it cannot: it is
/// one of Claude Code's own commands (the argument would change what it does) or a picture is not
/// ready. Skills, plugin and custom commands take them as text after the command.
pub(super) fn attachment_refusal(chat: &Chat, line: &str) -> Option<&'static str> {
    if chat.pasted() {
        return Some(PASTE_IN_COMMAND);
    }
    let chips = &chat.chips;
    if chips.is_empty() {
        return None;
    }
    let name = line.trim().strip_prefix('/').and_then(|s| s.split_ascii_whitespace().next()).unwrap_or("");
    if super::commands::is_cli_command(name) {
        return Some(no_attachments(name));
    }
    chips.iter().find_map(|chip| match chip {
        Chip::Loading(_) => Some(PICTURE_LOADING),
        Chip::PictureFailed => Some("Remove or repaste the picture Chat couldn’t prepare."),
        _ => None,
    })
}

/// "This command takes no attachments: /name would use them as its argument." One text per
/// built-in name, kept for the life of the process (the box holds `&'static str`).
fn no_attachments(name: &str) -> &'static str {
    use std::sync::Mutex;
    static TEXTS: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());
    let name = name.to_ascii_lowercase();
    let mut texts = TEXTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, text)) = texts.iter().find(|(n, _)| *n == name) {
        return text;
    }
    let text: &'static str = Box::leak(
        format!("This command takes no attachments: /{name} would use them as its argument.").into_boxed_str(),
    );
    texts.push((name, text));
    text
}

/// The command with the attached files after it, a pasted picture first saved as a file.
fn attached_line(chips: &[Chip], line: &str) -> Result<String, &'static str> {
    let mut paths = Vec::new();
    for chip in chips {
        match chip {
            Chip::Path(path) => paths.push(path.clone()),
            Chip::Clipboard(picture) => {
                let png = picture.to_png().ok_or(NO_PICTURE_FILE)?;
                paths.push(super::super::attach::save_picture(&png).map_err(|_| NO_PICTURE_FILE)?);
            }
            Chip::Loading(_) | Chip::PictureFailed => return Err(PICTURE_LOADING),
        }
    }
    // A path that cannot be passed (a quote, a control character, not UTF-8) must not be dropped
    // without a word while the others go (2026-12-01 review).
    if paths.iter().any(|p| super::super::attach::paths(std::slice::from_ref(p)).is_empty()) {
        return Err(NO_ATTACH_PATH);
    }
    let paths = super::super::attach::paths(&paths);
    if paths.is_empty() {
        return Err(NO_ATTACH_PATH);
    }
    Ok(format!("{} {paths}", line.trim_end()))
}

/// Built-in commands that only change settings or show a panel and never start a model turn. Any
/// other command (skills, plugins, custom prompts, unknown names) is taken to start one.
const LOCAL_COMMANDS: [&str; 22] = [
    "model",
    "effort",
    "help",
    "context",
    "cost",
    "usage",
    "status",
    "config",
    "tui",
    "permissions",
    "mcp",
    "theme",
    "doctor",
    "login",
    "logout",
    "add-dir",
    "agents",
    "hooks",
    "memory",
    "output-style",
    "vim",
    "exit",
];

fn local_command(line: &str) -> bool {
    let name = line.strip_prefix('/').and_then(|s| s.split_ascii_whitespace().next()).unwrap_or("");
    LOCAL_COMMANDS.iter().any(|c| name.eq_ignore_ascii_case(c))
}

/// A message of plain text (a subagent's box, which takes no cards): its bytes.
pub(super) fn send_bytes(chips: &[Chip], text: &str) -> Option<Vec<u8>> {
    message_bytes(chips, &[super::pasted::Part::Typed(text)], false).map(|(bytes, _)| bytes)
}

/// A message's bytes as the user wrote it, and the text the input must show before Enter:
/// Ultracode is Claude Code's own session switch (`/effort ultracode`), so nothing is added to
/// the text for it. The draft goes in the order it holds it: what was typed as one bracketed
/// paste (line breaks stay in one message), and each long paste as a bracketed paste of its own
/// where its mark stands, exactly as it was pasted. Claude Code shows each as its marker and
/// records it in tags of its own. In `expected` a separator stands before and after each paste
/// (`screen::PASTES_APART`).
pub(super) fn message_bytes(
    chips: &[Chip],
    draft: &[super::pasted::Part<'_>],
    notice: bool,
) -> Option<(Vec<u8>, String)> {
    let (mut expected, mut text) = (String::new(), String::new());
    let mut pastes = 0;
    for part in draft {
        match part {
            super::pasted::Part::Typed(typed) => {
                if control_refusal(typed).is_some() {
                    return None;
                }
                expected.push_str(typed);
                text.push_str(typed);
            }
            super::pasted::Part::Paste(paste) => {
                if control_refusal(&paste.text).is_some() {
                    return None;
                }
                pastes += 1;
                expected.push_str(screen::PASTES_APART);
                expected.push_str(&paste.text);
                expected.push_str(screen::PASTES_APART);
                text.push_str(&paste.text);
            }
        }
    }
    let paths: Vec<_> = chips
        .iter()
        .filter_map(|chip| match chip {
            Chip::Path(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    let paths = super::super::attach::paths(&paths);
    if control_refusal(&paths).is_some() {
        return None;
    }
    if !paths.is_empty() {
        if text.is_empty() {
            expected = paths.clone();
        } else {
            expected.insert_str(0, &format!("{paths} "));
        }
        text.insert_str(0, &paths);
    }
    if notice {
        let notice = goal::with_over_notice("");
        expected.insert_str(0, &notice);
        text.insert_str(0, &notice);
    }
    if text.is_empty() && pastes == 0 && !chips.iter().any(|chip| chip.picture_bytes().is_some()) {
        return None;
    }
    let mut bytes = Vec::new();
    for part in expected.split(screen::PASTES_APART).filter(|part| !part.is_empty()) {
        // Controls that could terminate the frame were refused above. Keep its body verbatim.
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(part.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
    }
    Some((bytes, expected))
}

fn advance_image(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    enum Advance {
        Failed(&'static str),
        Ready(Result<clipboard::PreparedPicture, &'static str>, Option<Initial>),
        Marker(u32),
    }

    let chat = &tab.pane.as_ref().unwrap().chat;
    let Some(wait) = &chat.image_wait else { return false };
    let screen = &tab.term.screen;
    let wrote = wait.already_wrote();
    let veto = !wait.stamp.matches(tab)
        || wrote
            && (!can_confirm(tab, now, wait.stamp, wait.into_turn)
                || wait.clipboard.as_ref().is_some_and(|clipboard| !clipboard.unchanged()));
    let step = if veto {
        Some(Advance::Failed(if wrote {
            IMAGE_INTERRUPTED
        } else {
            "Picture send interrupted before Alt+V. Draft kept."
        }))
    } else if now >= wait.due {
        Some(Advance::Failed(if wait.preparing() { PREPARE_TIMED_OUT } else { IMAGE_TIMEOUT_NOTICE }))
    } else if !may_write {
        None
    } else {
        match &wait.step {
            ImageStep::Prepare { task, initial } => task.take().map(|result| Advance::Ready(result, *initial)),
            ImageStep::Marker { .. } if chat.output_epoch != wait.stamp.epoch => {
                new_image_marker(screen, &wait.markers).map(Advance::Marker)
            }
            ImageStep::Marker { .. } => None,
        }
    };
    let Some(step) = step else { return false };
    let mut wait = tab.pane.as_mut().unwrap().chat.image_wait.take().unwrap();
    match step {
        Advance::Failed(error) | Advance::Ready(Err(error), _) => {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            fail_image(chat, &wait, wrote, error);
        }
        Advance::Ready(Ok(picture), Some(initial)) => {
            let (intent, _) = initial;
            let error = blocked(tab, now, intent);
            let picture_waits = (error.is_none() || intent == Intent::Override && error == Some(NOT_EMPTY))
                && !tab.pane.as_ref().unwrap().chat.demo
                && !clean_prompt(&tab.term.screen);
            if draft_waits(intent, error)
                || picture_waits
                || intent == Intent::Now && error == Some(NOT_EMPTY)
                || error == Some(NO_INPUT_LINE)
            {
                // Nothing was written. Release the clipboard permit and keep the first prepared
                // picture if there is room. Like any queued send, it needs fresh clipboard consent.
                drop(wait);
                let intent = if error == Some(NO_INPUT_LINE) { Intent::Draft } else { intent };
                queue_send(tab, now, intent, clipboard::QueuedPicture::keep(picture));
            } else if let Some(error) = error {
                tab.pane.as_mut().unwrap().chat.refused(error, Some(intent));
            } else if can_confirm(tab, now, wait.stamp, wait.into_turn) {
                stage_picture(tab, now, wait, Some(picture), Some(initial));
            } else {
                tab.pane.as_mut().unwrap().chat.refused("Picture send interrupted before Alt+V. Draft kept.", None);
            }
        }
        Advance::Ready(Ok(picture), None) => {
            // After Alt+V, only the exact confirmed attachment prefix is safe to continue.
            let error = (!screen::shows_image_markers(&tab.term.screen, &wait.markers)).then_some(IMAGE_INTERRUPTED);
            if let Some(error) = error {
                fail_image(&mut tab.pane.as_mut().unwrap().chat, &wait, true, error);
            } else {
                stage_picture(tab, now, wait, Some(picture), None);
            }
        }
        Advance::Marker(marker) => {
            wait.markers.push(marker);
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            if chat.chips.iter().filter_map(Chip::picture).nth(wait.markers.len()).is_none() {
                wait.clipboard = None;
                let text = if wait.demo_text.is_empty() { "[Picture]".into() } else { wait.demo_text };
                finish(tab, now, &wait.bytes, &wait.expected, Completion::Message(text), wait.markers, wait.into_turn);
            } else if let ImageStep::Marker { next: Some(task) } = wait.step {
                match task.take() {
                    Some(Ok(picture)) => {
                        // This very reading confirmed the full prefix; no stale snapshot is used.
                        wait.step = ImageStep::Marker { next: None };
                        stage_picture(tab, now, wait, Some(picture), None);
                    }
                    Some(Err(error)) => {
                        wait.step = ImageStep::Marker { next: None };
                        fail_image(chat, &wait, true, error);
                    }
                    None => {
                        wait.step = ImageStep::Prepare { task, initial: None };
                        wait.due = now + PREPARE_TIMEOUT;
                        chat.image_wait = Some(wait);
                    }
                }
            } else {
                // Demo and scripted tests without workers supply their own marker echoes.
                stage_picture(tab, now, wait, None, None);
            }
        }
    }
    true
}

fn fail_image(chat: &mut Chat, wait: &ImageWait, wrote: bool, error: &'static str) {
    if wrote {
        chat.staging.recovery = Some(Recovery::Picture(Stamp { epoch: chat.output_epoch, ..wait.stamp }));
    }
    chat.refused(error, None);
}

fn stage_picture(
    tab: &mut Tab,
    now: Instant,
    mut wait: ImageWait,
    prepared: Option<clipboard::PreparedPicture>,
    initial: Option<Initial>,
) {
    let pane = tab.pane.as_mut().unwrap();
    let chat = &mut pane.chat;
    let allow_loss = initial.is_some_and(|(_, allowed)| allowed);
    // Off Windows the prepared picture carries its own key (its path, pasted); on Windows, and
    // in the demo, Alt+V takes it from the clipboard.
    let key = prepared.as_ref().and_then(clipboard::PreparedPicture::paste).unwrap_or(IMAGE_KEY).to_vec();
    let showing = if let Some(clipboard) = &mut wait.clipboard {
        clipboard
            .show(prepared.expect("native clipboard uses the handoff worker"), allow_loss)
            .and_then(|()| clipboard.unchanged().then_some(()).ok_or(clipboard::ShowError::Other(IMAGE_INTERRUPTED)))
    } else {
        #[cfg(test)]
        if chat.fail_clipboard_backup && initial.is_some() && !allow_loss {
            return offer_clipboard_loss(chat, wait.stamp, initial);
        }
        Ok(())
    };
    match showing {
        Ok(()) => {}
        Err(clipboard::ShowError::Unsaved) => {
            return offer_clipboard_loss(chat, wait.stamp, initial);
        }
        Err(clipboard::ShowError::Other(error)) => {
            return fail_image(chat, &wait, !wait.markers.is_empty(), error);
        }
    }
    // Only one picture is prepared ahead. Start its decode before giving Claude Code this key.
    let next = match chat.handoff_task(wait.markers.len() + 1) {
        Ok(next) => next,
        Err(error) => return fail_image(chat, &wait, !wait.markers.is_empty(), error),
    };
    wait.step = ImageStep::Marker { next };
    wait.stamp.epoch = chat.output_epoch;
    wait.due = if wait.clipboard.is_some() { Instant::now() } else { now } + IMAGE_TIMEOUT;
    let (stamp, into_turn) = (wait.stamp, wait.into_turn);
    chat.error = None;
    chat.retry = None;
    chat.image_wait = Some(wait);
    if let Err(error) = write(tab, &key, "") {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.image_wait = None;
        chat.staging.recovery = Some(Recovery::Picture(stamp));
        chat.refused(error, None);
    }
    tab.pane.as_mut().unwrap().note_composer_input_into_turn(into_turn);
}

fn offer_clipboard_loss(chat: &mut Chat, stamp: Stamp, initial: Option<Initial>) {
    let (intent, _) = initial.expect("only the first picture can need a backup");
    chat.clipboard_offer = Some(ClipboardOffer { intent, stamp });
    chat.refused(clipboard::UNSAVED, None);
}

#[allow(clippy::too_many_arguments)] // what was written, what the input must show, and how it ends
fn finish(
    tab: &mut Tab,
    now: Instant,
    paste: &[u8],
    shown: &str,
    completion: Completion,
    images: Vec<u32>,
    into_turn: bool,
) {
    let stamp = Stamp::at(tab);
    let echo_first = std::mem::take(&mut tab.pane.as_mut().unwrap().chat.echo_first);
    let own = tab.pane.as_mut().unwrap().chat.own_paste.take().filter(|_| echo_first);
    // A message of Switch's own that is no reminder (the rollover's ask) is never made the goal's:
    // its Enter would count as a reminder and its prompt pause the goal (review F2).
    let session = match own {
        Some((session, wait_for_jobs)) => Some((session, false, wait_for_jobs)),
        None => tab.goal.as_ref().filter(|_| echo_first).map(|goal| (goal.session.clone(), true, !goal.jobs_exempt())),
    };
    let goal = session.map(|(session, for_goal, wait_for_jobs)| GoalPaste {
        session,
        for_goal,
        wait_for_jobs,
        shells: super::goal::live_shells(tab.pane.as_ref().unwrap()).map(|s| s.tool).collect(),
        marker: None,
        retry_on_clean: false,
    });
    if goal.is_some() {
        tab.pane.as_mut().unwrap().chat.staging.goal_outcome = None;
    }
    let picture = !images.is_empty();
    // Keep the same expected bytes for transcript pairing. Echo checks compare the rendering.
    let expected = shown.to_owned();
    let demo_echo;
    let echo = if tab.pane.as_ref().unwrap().chat.demo {
        let shown = screen::as_shown(&expected).replace("\r\n", "\n").replace('\r', "\n").replace('\t', " ");
        demo_echo = if picture { format!("{} {shown}", marker_text(&images)) } else { shown };
        &demo_echo
    } else {
        &expected
    };
    tab.pane.as_mut().unwrap().note_composer_input_into_turn(into_turn);
    if !paste.is_empty()
        && let Err(error) = write(tab, paste, echo)
    {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.queue = None;
        if let Some(paste) = goal.filter(|_| !chat.demo) {
            return chat.withdraw_goal(expected, stamp, paste, now);
        }
        chat.staging.recovery = Some(Recovery::Manual(stamp, picture));
        chat.refused(error, None);
        return;
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    // Into a running turn, a permission prompt or a menu may be drawn between the paste and Enter
    // (its default is Yes): Enter goes only once the input line shows the text. So it does for
    // several lines (or the CLI's paste marker), and for a message Chat sends by itself, which
    // nobody watches go (`echo_first`). The demo has no CLI to show it.
    let into_turn = into_turn && !chat.demo;
    let shell = chat.shell_mode && !chat.demo && matches!(completion, Completion::Message(_));
    let needs_echo = !paste.is_empty() && !chat.demo && (picture || into_turn || echo_first);
    if expected.contains(['\r', '\n']) || expected.contains(screen::PASTES_APART) || needs_echo || shell {
        let Completion::Message(text) = completion else { unreachable!("commands are one line") };
        chat.error = None;
        chat.retry = None;
        let due = now + lines_timeout(&expected);
        chat.staging.lines =
            Some(LinesWait { stamp, due, blocked: None, expected, text, images, into_turn, shell, goal });
        return;
    }
    submit_enter(tab, EnterOnly { stamp, expected, completion, images, into_turn });
}

fn submit_enter(tab: &mut Tab, input: EnterOnly) {
    submit_enter_kind(tab, input, false, Instant::now());
}

/// `now` is the tick's time: a rename's reply wait is measured against it (`settle_handover_rename`).
fn submit_enter_kind(tab: &mut Tab, input: EnterOnly, rename: bool, now: Instant) -> bool {
    let (demo_text, command) = match &input.completion {
        Completion::Message(text) => (text.as_str(), None),
        Completion::Command { line, .. } => (line.as_str(), Some(line.as_str())),
    };
    let baseline = command.filter(|_| !rename).map(|_| local_reports(&tab.term.screen));
    let pane = tab.pane.as_mut().unwrap();
    pane.note_composer_input_into_turn(input.into_turn);
    // A fast CLI may append the prompt as soon as Enter is written.
    let floor = if matches!(input.completion, Completion::Message(_)) { super::goal::transcript_end(pane) } else { 0 };
    if write(tab, b"\r", demo_text).is_err() {
        if !rename {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.queue = None;
            let own_clear = matches!(
                &input.completion,
                Completion::Command { line, from_editor: false } if line == "/clear" || line == "/compact"
            );
            if let Some(clear) = chat.job_clear.as_mut().filter(|_| own_clear) {
                // The handover's /clear: no Press Enter for it later. The caller takes the line
                // back off; `settle_job_clear` says what became of it.
                clear.enter_failed = true;
                chat.error = None;
                chat.retry = None;
            } else {
                chat.staging.retry = Some(input);
                chat.refused(ENTER_ONLY, None);
            }
        }
        return false;
    }
    // The in-place handover's own first message, sent by its step: only this Enter ends its job
    // as handed over, and only it can arm the one-time Read of its saved file.
    if matches!(&tab.goal_over, goal::Over::Pending(session) if super::goal::matches_session(tab, session))
        && input.expected.strip_prefix(goal::OVER_NOTICE).is_some_and(|rest| rest.starts_with("\n\n"))
    {
        tab.goal_over = goal::Over::Told;
    }
    let own = matches!(input.completion, Completion::Message(_)) && super::in_place::own_first_message(tab);
    // Whose it is: the tab's running job's, or a stopped one's offered in the box. Both can be
    // there at once (a handover started while an offer waits): the offer's text, sent, must not
    // count as the other job's Enter (review C5, 2026-12-03).
    let text = tab.pane.as_ref().map_or("", |pane| pane.chat.editor.text.as_str());
    let job_own = own && tab.in_place.as_ref().is_some_and(|job| job.is_prompt(text));
    if matches!(command, Some("/clear" | "/compact"))
        && let Some(job) = &mut tab.in_place
        && tab.pane.as_ref().and_then(|p| p.chat.job_clear.as_ref()).is_some_and(|clear| clear.guard.job == job.token)
    {
        job.seen.clear_entered = true;
        if job.seen.compact_in_place {
            // Terminal input after this may be a message Claude Code queues behind `/compact`.
            job.seen.compact_entered = Some(Instant::now());
        }
        if let Some(clear) = tab.pane.as_mut().and_then(|p| p.chat.job_clear.as_mut()) {
            clear.entered = true;
        }
    }
    let first_read = if job_own && !input.into_turn { super::in_place::FirstRead::submitted(tab) } else { None };
    if job_own && let Some(job) = &mut tab.in_place {
        job.seen.entered = true;
    } else if own && let Some(offer) = &mut tab.handover_offer {
        // A stopped handover's first message, offered in the box and sent by the user as it is:
        // it finishes as the handover (`Offer`).
        offer.entered = true;
    }
    let pane = tab.pane.as_mut().unwrap();
    let generation = pane.model.chat.generation;
    let session = pane.pinned_id().map(str::to_owned);
    let chat = &mut pane.chat;
    super::question::disarm_handover_read(chat, "another message or command was submitted");
    chat.handover_read = first_read;
    chat.note_sent();
    match input.completion {
        Completion::Message(_) => {
            chat.first_sent |= chat.awaiting_transcript;
            // With its long pastes where their marks stood, as the transcript will have the
            // message; where each was pasted is kept for the transcript's record of it.
            let expected = input.expected;
            let (sent, pastes) = super::pasted::sent(&expected)
                .unwrap_or_else(|| (goal::without_over_notice(&expected).to_owned(), Vec::new()));
            // Use the transmitted text (including file paths) for transcript matching,
            // and the original draft for restoring a plain message to the composer.
            let text = if pastes.is_empty() { chat.draft_text() } else { sent.clone() };
            let paste_id = if chat.shell_mode {
                None
            } else {
                chat.note_pastes(
                    sent,
                    pastes,
                    session.as_deref(),
                    generation,
                    floor,
                    super::pasted::PasteSource::Terminal,
                )
            };
            if input.into_turn {
                // Into a running turn Claude Code queues it: Chat shows it waiting until the
                // transcript has it.
                chat.note_queued(text.clone(), !input.images.is_empty(), session.as_deref(), generation, floor);
            }
            // One sent at an idle input starts a turn: those before it are done with.
            if !input.into_turn {
                chat.staging.sent.clear();
            }
            chat.staging.sent.push(Sent {
                expected,
                text,
                images: input.images,
                goal: false,
                paste_marker: None,
                paste_id,
            });
            chat.staging.stopped = false;
            chat.submitted();
        }
        Completion::Command { line, from_editor } => {
            // A command that may start a model turn counts as the new chat's first send.
            chat.first_sent |= chat.awaiting_transcript && !local_command(&line);
            if rename {
                if let Some(request) = tab.cli_rename.as_ref().filter(|r| r.after_handover)
                    && session.as_deref() == Some(&request.session)
                    && line == super::rename::line(&request.name)
                    && let Some(start) = chat.input_floor.filter(|&at| at != u64::MAX)
                {
                    // watermark_input measured the verified transcript immediately BEFORE this Enter.
                    chat.handover_rename = Some(super::rename::AwaitReply::new(request, generation, start, now));
                }
                // Managed renames report only on the tab. Their owned stage guards other sends.
                return true;
            }
            chat.cli_report.begin(baseline.unwrap_or_default(), chat.output_epoch, chat.demo, chat.input_floor, &line);
            if from_editor {
                chat.submitted();
            } else if chat.effort_step.is_none() {
                chat.error = None;
                chat.retry = None;
            }
            chat.slash = !chat.demo;
            chat.suppressed = None;
            chat.react(chat.slash.then_some(Reason::Slash));
            if chat.demo {
                chat.drawer = Drawer::Manual;
            }
        }
    }
    true
}

/// Why `/effort …` from Chat's box (not in shell mode, a terminal tab) cannot go as it is: a level
/// with attachments (as Send refuses them), or a word the panel has no level for, which Claude
/// Code would save as the account's default.
pub(in crate::view::chat) fn effort_refusal(chat: &Chat, line: &str, from_editor: bool) -> Option<&'static str> {
    if from_editor && effort_step::level_line(line).is_some() && !chat.chips.is_empty() {
        return Some(attachment_refusal(chat, line).unwrap_or(effort_step::NO_ATTACHMENTS));
    }
    effort_step::saves_default(line).then_some(effort_step::SAVES_DEFAULT)
}

pub(super) fn write(tab: &mut Tab, bytes: &[u8], demo_text: &str) -> Result<(), &'static str> {
    // No composer key, staged or otherwise, belongs to the approval/retry dialog.
    if let Some(seen) = super::question::screens::blocked_seen(&tab.term.screen) {
        return Err(Reason::blocked(seen).label());
    }
    if bytes == b"\x1b" && super::question::screens::esc_may_apply_marks(&tab.term.screen) {
        return Err(STOP_MARKS);
    }
    let screen = &tab.term.screen;
    let chat = &tab.pane.as_ref().unwrap().chat;
    if !chat.demo {
        let editor = screen::editor_cursor(screen, false) || chat.shell_mode && screen::editor_cursor(screen, true);
        if !editor
            || screen.modes().alt_screen
            || screen::menu(screen)
            || super::question::screens::list_has_keys(screen)
            || super::question::screens::agent_shown(screen)
            || chat.question.cli_agent.is_some()
        {
            return Err(CHECK);
        }
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    #[cfg(test)]
    {
        chat.writes.push(bytes.to_vec());
        if bytes.starts_with(b"\x1b[200~") && std::mem::take(&mut chat.fail_paste_once) {
            return Err("Simulated paste write failure");
        }
        if bytes == b"\r" && std::mem::take(&mut chat.fail_enter_once) {
            return Err("Simulated Enter write failure");
        }
        if bytes == CLEAR_LINE && std::mem::take(&mut chat.fail_clear_once) {
            return Err("Simulated Ctrl+U write failure");
        }
    }
    if chat.demo {
        if bytes == IMAGE_KEY {
            let mut ids = chat.image_wait.as_ref().unwrap().markers.clone();
            ids.push(ids.last().copied().unwrap_or(0) + 1);
            tab.term.feed(format!("\r\n❯ {}", marker_text(&ids)).as_bytes());
            chat.output_epoch = chat.output_epoch.wrapping_add(1);
        } else if bytes.starts_with(b"/") {
            tab.term.feed(format!("\r\n❯ {demo_text}").as_bytes());
            chat.output_epoch = chat.output_epoch.wrapping_add(1);
        } else if bytes.starts_with(b"\x1b[200~") && demo_text.contains('\n') {
            // The demo shows a pasted message of several lines as the CLI's input would.
            tab.term.feed(format!("\r\n❯ {}", demo_text.replace('\n', "\r\n  ")).as_bytes());
            chat.output_epoch = chat.output_epoch.wrapping_add(1);
        } else if !bytes.starts_with(b"\x1b[200~") {
            let demo_text: String = demo_text.chars().filter(|c| !c.is_control() || *c == '\n').collect();
            tab.term.feed(
                format!("\r\n> {}\r\n[Demo input — no process started]\r\n", demo_text.replace('\n', "\r\n"))
                    .as_bytes(),
            );
            chat.demo_progress = true;
        }
    } else if !chat.scripted() {
        let pty =
            tab.term.pty.as_ref().filter(|p| tab.term.ended.is_none() && p.running()).ok_or("The session ended.")?;
        pty.write(bytes).map_err(|_| "The terminal write failed. Check the drawer before retrying.")?;
    }
    tab.term.scroll = 0;
    tab.term.selection = None;
    Ok(())
}

/// The next stage deadline still ahead. One already past is never armed again: its stage acts on
/// it at the next tick, which the pending work's poll brings anyway, and re-arming an instant
/// that has gone would wake the window at once, over and over.
pub(super) fn stage_deadline(chat: &Chat, now: Instant) -> Option<Instant> {
    [
        chat.image_wait.as_ref().map(|wait| wait.due),
        chat.staging.echo.as_ref().map(|wait| wait.due),
        chat.staging.lines.as_ref().map(|wait| wait.due),
        chat.staging.command.as_ref().map(|wait| wait.due),
        chat.staging.takeback.as_ref().map(|step| step.due),
        chat.staging.owned.as_ref().map(|owned| owned.due.max(now + Duration::from_millis(250)).min(owned.last)),
        chat.question.deadline(),
        chat.mode_deadline(),
        chat.effort_step.as_ref().map(effort_step::EffortStep::due),
    ]
    .into_iter()
    .flatten()
    .filter(|due| *due > now)
    .min()
}

/// Tests: a command Chat typed on its own whose Enter just went, followed until Claude Code takes it.
#[cfg(test)]
pub(in crate::view::chat) fn owned_entered(tab: &mut Tab, now: Instant, line: &str) {
    let stamp = Stamp::at(tab);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let (epoch, due, last) = (chat.output_epoch, now + ENTER_CONFIRM, now + OWNED_LIMIT);
    let (line, step, seen) = (line.to_owned(), OwnedStep::Entered, now);
    let (rows, read) = (Vec::new(), Reading::Other);
    chat.staging.owned = Some(Owned {
        line,
        stamp,
        step,
        epoch,
        due,
        last,
        seen,
        was_resting: false,
        rename: false,
        rows,
        read,
        goal: None,
    });
}

#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod interrupted_call_tests;
#[cfg(test)]
pub(in crate::view::chat) mod ready_tests;
#[cfg(test)]
mod running_call_tests;
#[cfg(test)]
mod tests;
