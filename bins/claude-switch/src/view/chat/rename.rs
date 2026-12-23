//! A running process uses `/rename` through the slash gate, whether its tab is shown or not.
//! A new handover process instead gets its name at launch (`compact_open`).
use claude_switch_core::marks::{HandoverRename, Marks};
use claude_switch_core::transcript::{ChatInfo, RenameConfirmation};
use std::time::{Duration, Instant};

use super::submission::{self, CommandResult, Intent};
use crate::state::AppState;
use crate::tabs::{CliRename, Tab};

/// Attempts before Chat leaves the rename to the user.
const TRIES: u8 = 3;
const TYPING_HOLD: Duration = Duration::from_secs(3);
const NOTICE_WATCH: Duration = Duration::from_secs(30);
pub(super) const GAVE_UP: &str =
    "Claude Code did not take the session's new name. Type /rename and the name in the terminal to set it.";
/// The rename was not taken and its exact line was the last thing read on Claude Code's input,
/// where it holds every send from Chat. Said on the tab and in Chat.
const RENAME_LEFT: &str = "Claude Code did not take the session's new name, and Switch could not \
    take its /rename back off the input. In the terminal, press Enter on the /rename line to set the name, or \
    clear the line.";
/// Only the first rows of the rename's line are left on the input: Enter would set a cut name.
const RENAME_PARTIAL: &str = "Switch could take back only part of its /rename from Claude Code's input. \
    In the terminal, clear the rest of that line (do not press Enter on it), then type /rename and the name.";
/// Neither the rename's line nor part of it is on the input: nothing of Switch's holds Chat.
const RENAME_UNSURE: &str = "Switch could not confirm the session's new name: what Claude Code's input \
    shows did not read back as its /rename line. Check the terminal; if the name did not change, type /rename \
    and the name there.";
/// A name Switch could not read back on Claude Code's input once it wraps onto several rows.
const UNCHECKABLE: &str = "Switch cannot check this name on Claude Code's input: it has characters that \
    combine or join (decomposed accents, emoji variants or skin tones, flags, some scripts), or it is too long \
    for one row and has repeated or unusual spaces (no-break, ideographic) or a part without spaces wider than a \
    row. Type /rename and the name in the terminal to set it.";
const FIRST_TURN: &str = "Waiting for a completed turn in the new session.";
/// How long the new session's input must stay idle and quiet after its first record when no
/// record closed the turn (a compaction, a Claude Code that wrote no notice), before the rename
/// stops waiting for one. A turn that runs draws its working line well within this.
const FIRST_TURN_IDLE: Duration = Duration::from_secs(30);
const TRANSCRIPT: &str = "Waiting for the session transcript.";
/// A JSON tab's process runs another session than the one renamed: nothing is sent.
pub(crate) const OTHER_SESSION: &str = "Claude Code runs another session in this tab now; the name was not sent to it.";
const PAUSED: &str = "Waiting until the window is restored and dialogs are closed.";
const CHECKING: &str = "Waiting to verify the running session.";
const OTHER_KEYS: &str = "Waiting for another send or answer to finish.";
const WAIT_INPUT: &str = "Waiting for the terminal input to be empty.";
const TYPING: &str = "Waiting until you stop typing in the terminal.";
const PROMPT_WAIT: &str = "Waiting for Claude Code's prompt to be ready; the rename goes by itself.";
const WITHDRAWING: &str = "Waiting to take back the rename that Claude Code did not enter.";
const SENDING: &str = "Waiting for Claude Code to take the rename.";
const WAIT_REPLY: &str = "Waiting for Claude Code's rename reply.";
const NO_REPLY: &str = "Claude Code did not confirm the handover name in the transcript.";

/// One successful managed Enter. Never search past another input for a matching user command.
pub(super) struct AwaitReply {
    session: String,
    name: String,
    generation: u64,
    start: u64,
    end: Option<u64>,
    until: Instant,
}

impl AwaitReply {
    pub(super) fn new(request: &CliRename, generation: u64, start: u64, now: Instant) -> Self {
        Self {
            session: request.session.clone(),
            name: request.name.trim().to_owned(),
            generation,
            start,
            end: None,
            until: now + NOTICE_WATCH,
        }
    }

    pub(super) fn close_before_input(&mut self, end: Option<u64>) {
        self.end.get_or_insert(end.unwrap_or(self.start));
    }

    fn confirmed<'a>(&self, chat: &'a ChatInfo) -> Option<RenameConfirmation<'a>> {
        if chat.generation != self.generation {
            return None;
        }
        let r = chat.first_rename_since(self.start)?;
        (r.name == self.name && self.end.is_none_or(|end| r.command < end)).then_some(r)
    }
}

pub(super) fn line(name: &str) -> String {
    format!("/rename {}", name.trim())
}

fn settle_handover_rename(tab: &mut Tab, marks: &mut Marks, now: Instant) -> bool {
    let Some(pane) = &mut tab.pane else { return false };
    let Some(wait) = &pane.chat.handover_rename else { return false };
    if tab.cli_rename.is_some() {
        return false; // The slash gate still owns the input.
    }
    let same = tab.session.as_deref() == Some(&wait.session) && pane.pinned_id() == Some(&wait.session);
    let confirmed = if same { wait.confirmed(&pane.model.chat) } else { None };
    let saved = confirmed.is_some_and(|r| marks.confirm_handover_rename(&wait.session, HandoverRename::Terminal(r)));
    let confirmed = confirmed.is_some();
    if !confirmed && same && now < wait.until && tab.term.ended.is_none() {
        return false;
    }
    pane.chat.handover_rename = None;
    // A confirmed reply with no completed handover to keep it in (a rename restored after a crash
    // between /clear and the first message) still took: finish with no status.
    if tab.cli_rename_status == Some(WAIT_REPLY) || confirmed {
        tab.finish_cli_rename(now, (!confirmed && same).then_some(NO_REPLY));
    }
    saved
}

impl Tab {
    fn finish_cli_rename(&mut self, now: Instant, status: Option<&'static str>) {
        self.cli_rename = None;
        self.cli_rename_status = status;
        self.cli_rename_notice_floor = status.and_then(|_| {
            let pane = self.pane.as_ref()?;
            let chat = &pane.model.chat;
            let next = chat.latest.map_or(0, |(at, _)| at.saturating_add(1));
            Some((chat.generation, pane.transcript_end().unwrap_or(0).max(next), now + NOTICE_WATCH))
        });
    }

    pub(super) fn watches_rename_notice(&self, now: Instant) -> bool {
        self.cli_rename.is_none()
            && self.cli_rename_status.is_some()
            && self.term.ended.is_none()
            && self.cli_rename_notice_floor.is_some_and(|(_, _, until)| now < until)
    }

    pub(super) fn expire_rename_notice(&mut self) -> bool {
        if self.cli_rename.is_some() || self.pane.as_ref().is_some_and(|p| p.chat.handover_rename.is_some()) {
            return false;
        }
        let Some((generation, floor, _)) = self.cli_rename_notice_floor else { return false };
        let Some(pane) = &self.pane else { return false };
        let chat = &pane.model.chat;
        // A call the idle input showed to be over (cut off, its result never written) does not
        // keep the turn open: this only takes a notice away, and writes nothing.
        let pending = pane.chat.pending_call(chat, &self.term.screen).is_some();
        if chat.generation != generation
            || chat.latest.is_some_and(|(at, phase)| phase == super::ChatPhase::EndTurn && !pending && at >= floor)
        {
            self.cli_rename_status = None;
            self.cli_rename_notice_floor = None;
            return true;
        }
        false
    }
}

impl AppState {
    pub(super) fn cli_rename_tick(&mut self, now: Instant, may_write: bool) -> bool {
        let ids: Vec<_> = self
            .tabs
            .list
            .iter()
            .filter(|t| t.cli_rename.is_some() || t.pane.as_ref().is_some_and(|p| p.chat.handover_rename.is_some()))
            .map(|t| t.id)
            .collect();
        let mut changed = false;
        let mut saved = false;
        for id in ids {
            let before = self.tabs.get(id).and_then(|t| t.cli_rename_status);
            changed |= self.step_rename(id, now, may_write);
            if let Some(wait) = self.tabs.get(id).and_then(|t| t.pane.as_ref()?.chat.handover_rename.as_ref())
                && (self.running.iter().filter(|r| r.session_id.eq_ignore_ascii_case(&wait.session)).nth(1).is_some()
                    || self.tabs.list.iter().any(|t| {
                        t.id != id
                            && t.term.ended.is_none()
                            && t.session.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&wait.session))
                    }))
            {
                // Two writers share one transcript. Its records do not identify the PTY.
                let tab = self.tabs.get_mut(id).unwrap();
                tab.pane.as_mut().unwrap().chat.handover_rename = None;
                if tab.cli_rename_status == Some(WAIT_REPLY) {
                    tab.finish_cli_rename(now, Some(NO_REPLY));
                }
            }
            saved |= settle_handover_rename(self.tabs.get_mut(id).unwrap(), &mut self.marks, now);
            changed |= self.tabs.get(id).and_then(|t| t.cli_rename_status) != before;
        }
        if saved {
            self.save_handover_rename();
        }
        changed || saved
    }

    pub(crate) fn save_handover_rename(&mut self) {
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        self.save_marks();
    }

    /// One step for a tab's rename. True when the command started.
    fn step_rename(&mut self, id: u64, now: Instant, may_write: bool) -> bool {
        let terminal_has_keys = self.tabs.active == Some(id) && self.terminal_focused();
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(rename) = tab.cli_rename.clone() else { return false };
        tab.cli_rename_notice_floor = None;
        if tab.term.ended.is_some() {
            if let Some(pane) = &mut tab.pane {
                pane.chat.clear_managed_rename();
            }
            tab.finish_cli_rename(now, Some("Claude Code ended before the new name was confirmed."));
            return false;
        }
        // A session followed after `/clear` has no transcript (so no verified ID) until its first
        // message is written: wait for it rather than drop the rename.
        let awaiting = tab.session.is_none()
            && tab.pane.as_ref().is_some_and(|pane| {
                pane.chat.awaiting_transcript
                    && pane.pinned_id().is_some_and(|pin| pin.eq_ignore_ascii_case(&rename.session))
            });
        if awaiting {
            tab.cli_rename_status = Some(TRANSCRIPT);
            return false;
        }
        if tab.session.as_deref() != Some(rename.session.as_str()) {
            if let Some(pane) = &mut tab.pane {
                pane.chat.clear_managed_rename();
            }
            tab.finish_cli_rename(now, None); // Another session now runs here; never rename that one.
            return false;
        }
        if tab.stream.is_some() {
            // JSON mode: a request, not a typed `/rename` (docs/JSON-MODE.md, "Rename").
            // The early link queues the name before the first message. A JSON reply can arrive
            // immediately, so send once the completed handover can keep its confirmation.
            if rename.after_handover && tab.in_place.as_ref().is_some_and(|job| job.may_target(&rename.session)) {
                tab.cli_rename_status = Some("Waiting for the handover's first message.");
                return false;
            }
            // The process runs another session now (a reset the tab did not follow): never
            // rename that one, and say so rather than checking for ever.
            if !rename.after_handover
                && let Some(running) = tab.stream.as_ref().and_then(|st| st.session.session())
                && !running.eq_ignore_ascii_case(&rename.session)
            {
                tab.finish_cli_rename(now, Some(OTHER_SESSION));
                return false;
            }
            if super::stream::rename(tab, now, &rename) {
                tab.finish_cli_rename(now, None);
                return true;
            }
            tab.cli_rename_status = Some(CHECKING);
            return false;
        }
        let Some(pane) = tab.pane.as_mut() else {
            tab.cli_rename_status = Some(CHECKING);
            return false;
        };
        if rename.sent {
            let chat = &mut pane.chat;
            if chat.managed_rename_in_flight() {
                tab.cli_rename_status = Some(if !may_write {
                    PAUSED
                } else if chat.rename_withdrawing() {
                    if crate::attention::screen_permission_prompt(&tab.term.screen) {
                        super::Reason::Permission.label()
                    } else {
                        WITHDRAWING
                    }
                } else {
                    SENDING
                });
                return false;
            }
            let result = chat.staging.result.take();
            // Only the handover's own request settles its reply wait: a tab rename during it must
            // not clear it.
            if rename.after_handover && !matches!(result, Some(CommandResult::Taken | CommandResult::Unknown)) {
                chat.handover_rename = None;
            }
            let (next, status) = match result {
                Some(CommandResult::Taken) => {
                    let status = rename.after_handover.then_some(if chat.handover_rename.is_some() {
                        WAIT_REPLY
                    } else {
                        NO_REPLY
                    });
                    (None, status)
                }
                Some(CommandResult::Unknown) => (None, Some("Could not confirm the new name after terminal input.")),
                None => (Some(rename), Some(CHECKING)),
                Some(CommandResult::Withdrawn) if rename.tries + 1 < TRIES => {
                    (Some(CliRename { tries: rename.tries + 1, ..rename }), Some(SENDING))
                }
                Some(result @ (CommandResult::Left | CommandResult::Partial)) => {
                    // Switch's line, or what is left of it, sits on the input and holds Chat's
                    // sends: say so where they are refused too, until it leaves the input.
                    let notice = if result == CommandResult::Left { RENAME_LEFT } else { RENAME_PARTIAL };
                    (chat.error, chat.retry) = (Some(notice), None);
                    chat.rename_left = Some(line(&rename.name));
                    (None, Some(notice))
                }
                Some(CommandResult::Other) => (None, Some(RENAME_UNSURE)),
                Some(_) => (None, Some(GAVE_UP)),
            };
            if let Some(next) = next {
                tab.cli_rename = Some(CliRename { sent: false, ..next });
                tab.cli_rename_status = status;
            } else {
                tab.finish_cli_rename(now, status);
            }
            return false;
        }
        note_first_turn_idle(tab, now);
        let rename = tab.cli_rename.clone().unwrap();
        if let Some(reason) = wait_for(tab, &rename, now, may_write, terminal_has_keys) {
            tab.cli_rename_status = Some(reason);
            return false;
        }
        // Use the same slash gate as the chips; it is a property of this terminal, not the view.
        // Just as for a confirmed /clear, re-read the live records before any command text goes.
        self.pump_terms();
        let live = self.recheck_tab_identity(id);
        let terminal_has_keys = self.tabs.active == Some(id) && self.terminal_focused();
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        if live.as_deref() != Some(rename.session.as_str()) || tab.session != live {
            tab.cli_rename_status = Some(CHECKING);
            return false;
        }
        if let Some(reason) = wait_for(tab, &rename, now, may_write, terminal_has_keys) {
            tab.cli_rename_status = Some(reason);
            return false;
        }
        let line = line(&rename.name);
        if submission::slash_bytes(&line).is_none() {
            tab.finish_cli_rename(now, Some(GAVE_UP));
            return false;
        }
        if !checkable(&line, tab.term.screen.cols()) {
            // Never type a line Switch could neither enter nor take back.
            tab.finish_cli_rename(now, Some(UNCHECKABLE));
            return false;
        }
        tab.pane.as_mut().unwrap().chat.staging.result = None;
        Self::submit_rename(tab, now, &line);
        let following = tab.pane.as_ref().unwrap().chat.managed_rename_in_flight();
        tab.cli_rename.as_mut().unwrap().sent = following;
        tab.cli_rename_status = Some(if following { SENDING } else { CHECKING });
        following
    }

    /// Whether any tab still waits to send a `/rename` (the tick then polls).
    pub(super) fn cli_rename_waiting(&self) -> bool {
        self.tabs.list.iter().any(|tab| tab.cli_rename.is_some())
    }

    #[cfg(test)]
    pub(super) fn send_cli_rename(&mut self, now: Instant) -> bool {
        let ids: Vec<_> = self.tabs.list.iter().map(|t| t.id).collect();
        ids.into_iter().fold(false, |wrote, id| self.step_rename(id, now, true) | wrote)
    }
}

/// Switch can read `line` back on Claude Code's input: on one row as typed, or across rows when
/// Claude Code can only break it where `rename_echo` expects, at single plain spaces. A part
/// without spaces wider than a row's text is split in the middle with nothing dropped, so it
/// never reads back. Widths are display columns (a wide character takes two). Claude Code composes
/// what it is given (2.1.355: the Ångström sign comes back as the letter `Å`), so a name that is not
/// composed already would never read back either.
fn checkable(line: &str, cols: usize) -> bool {
    let text = submission::screen::input_text_width(cols);
    let width = mdshared_term::str_width;
    line.chars().all(cell_by_cell)
        && unicode_normalization::is_nfc(line)
        && (width(line) <= text
            || submission::screen::rename_rows_readable(line) && line.split(' ').all(|part| width(part) <= text))
}

/// `c` takes its own cells on the terminal, read back as itself: not a mark that combines with
/// the character before it (a name in decomposed form), a zero-width space or joiner, a
/// variation selector (the emoji form of `❤️`), an emoji skin tone, a flag's half or a tag.
/// Claude Code and the terminal can then disagree on the cells, and the line never reads back.
/// The terminal keeps such marks with their character, but drops some of what is invisible, and
/// Windows' console counts a skin tone or a joined emoji wider than the terminal does.
/// Scripts whose letters take such marks as a rule (Hebrew and Arabic points, the Indic and
/// Southeast Asian scripts) are refused as a whole: some of their marks take a cell of their own.
/// So is a symbol behind which Claude Code draws a blank of its own.
fn cell_by_cell(c: char) -> bool {
    const REFUSED: &[(u32, u32)] = &[
        (0x0300, 0x036F),   // combining diacritical marks
        (0x0483, 0x0489),   // Cyrillic combining marks
        (0x0591, 0x05C7),   // Hebrew points
        (0x0610, 0x061A),   // Arabic marks
        (0x064B, 0x065F),   // Arabic vowel marks
        (0x0670, 0x0670),   // Arabic superscript alef
        (0x06D6, 0x06ED),   // Arabic Koranic marks
        (0x0900, 0x0DFF),   // Indic scripts
        (0x0E00, 0x0FFF),   // Thai, Lao, Tibetan
        (0x1000, 0x109F),   // Myanmar
        (0x1160, 0x11FF),   // Hangul jamo that combine
        (0x1780, 0x17FF),   // Khmer
        (0x1AB0, 0x1AFF),   // combining marks, extended
        (0x1DC0, 0x1DFF),   // combining marks, supplement
        (0x200B, 0x200F),   // zero-width space, joiners, direction marks
        (0x202A, 0x202E),   // direction embedding
        (0x2060, 0x206F),   // word joiner, invisible operators
        (0x20D0, 0x20FF),   // combining marks for symbols (keycaps)
        (0xD7B0, 0xD7FF),   // Hangul jamo, extended
        (0xFE00, 0xFE0F),   // variation selectors
        (0xFE20, 0xFE2F),   // combining half marks
        (0xFEFF, 0xFEFF),   // zero-width no-break space
        (0x1F1E6, 0x1F1FF), // regional indicators (flags)
        (0x1F3FB, 0x1F3FF), // emoji skin tones
        (0xE0000, 0xE007F), // tags
        (0xE0100, 0xE01EF), // variation selectors, supplement
    ];
    let code = u32::from(c);
    !c.is_control()
        && mdshared_term::char_width(c) > 0
        && !submission::screen::gets_a_blank(c)
        && !REFUSED.iter().any(|&(lo, hi)| (lo..=hi).contains(&code))
}

impl Tab {
    /// A composer notice that Switch's `/rename` (or part of it) is left on the input goes once the
    /// input, at rest, no longer shows it: read empty, or showing other text.
    pub(super) fn release_rename_left(&mut self, now: Instant) -> bool {
        let Some(pane) = self.pane.as_mut() else { return false };
        let Some(line) = pane.chat.rename_left.clone() else { return false };
        let screen = &self.term.screen;
        let gone = self.term.ended.is_some()
            || pane.chat.screen_resting(&self.term, now) && !submission::screen::shows_rename_start(screen, &line);
        if !gone {
            return false;
        }
        let chat = &mut pane.chat;
        chat.rename_left = None;
        if chat.error.is_some_and(|error| error == RENAME_LEFT || error == RENAME_PARTIAL) {
            chat.error = None;
        }
        true
    }
}

/// The handover's first turn is over: its newest record closed it (`end_turn`, Claude Code's
/// interrupt notice, an API error such as a usage limit), or the input has been idle and quiet
/// for `FIRST_TURN_IDLE` since the session's first record ([`note_first_turn_idle`]).
fn first_turn_over(tab: &Tab, rename: &CliRename, now: Instant) -> bool {
    tab.pane.as_ref().is_some_and(|pane| pane.model.chat.turn_closed())
        || rename.idle_since.is_some_and(|since| now.saturating_duration_since(since) >= FIRST_TURN_IDLE)
}

/// Keep the fallback's start: the first moment of an unbroken idle, quiet input with no running
/// call, after the new session's first record. Anything else starts it again.
fn note_first_turn_idle(tab: &mut Tab, now: Instant) {
    let Some(rename) = tab.cli_rename.as_mut().filter(|rename| rename.after_handover) else { return };
    let idle = tab.pane.as_ref().is_some_and(|pane| {
        let info = &pane.model.chat;
        pane.model.loaded
            && info.latest.is_some()
            // The `/clear` Claude Code can write into the new session is not the handover's prompt.
            && !(info.prompt.is_some() && info.prompt == info.local_clear)
            && info.pending.is_none()
            && !submission::busy_title(&tab.program_title)
            && pane.chat.screen_idle(&tab.term, now)
    });
    rename.idle_since = if idle { Some(rename.idle_since.unwrap_or(now)) } else { None };
}

fn wait_for(
    tab: &Tab,
    rename: &CliRename,
    now: Instant,
    may_write: bool,
    terminal_has_keys: bool,
) -> Option<&'static str> {
    let pane = tab.pane.as_ref()?;
    let chat = &pane.chat;
    if !pane.model.loaded {
        return Some(TRANSCRIPT);
    }
    // Claude Code records the first prompt before its new turn has drawn the working line.
    // An empty input then looks idle. Wait for a closed turn as well as the idle screen: a
    // closed turn can be in the loaded tail even when its prompt is no longer in it.
    if rename.after_handover && !first_turn_over(tab, rename, now) {
        return Some(FIRST_TURN);
    }
    if !may_write {
        return Some(PAUSED);
    }
    if chat.submission_pending() {
        return Some(OTHER_KEYS);
    }
    if terminal_has_keys
        && tab.focused_pane() == crate::panes::MAIN
        && chat.last_terminal_input.is_some_and(|at| now.saturating_duration_since(at) < TYPING_HOLD)
    {
        return Some(TYPING);
    }
    let screen = &tab.term.screen;
    if !chat.demo && !submission::screen::clean_prompt(screen) && submission::screen::shows_some_input(screen) {
        return Some(WAIT_INPUT);
    }
    submission::blocked(tab, now, Intent::Slash)
        .or_else(|| (!chat.demo && !chat.screen_idle(&tab.term, now)).then_some(PROMPT_WAIT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{source::Source, tabs::NewTab, term::Term};

    #[test]
    fn the_rename_is_one_valid_slash_command_for_the_gate() {
        let line = line("  Toolkit review 😺 ");
        assert_eq!(line, "/rename Toolkit review 😺");
        assert!(super::super::submission::slash_bytes(&line).is_some());
    }

    #[test]
    fn a_pending_rename_waits_for_chat_and_is_dropped_when_the_session_changes() {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "tab".into(), color: [0; 3], session: Some("s-1".into()), account: None };
        let id = st.tabs.open(new, Term::empty((40, 8)));
        st.tabs.get_mut(id).unwrap().cli_rename = Some(crate::tabs::CliRename::new("s-1", "toolkit"));
        let now = Instant::now();
        assert!(!st.send_cli_rename(now), "no Chat view in a plain tab: nothing is typed");
        assert!(st.tabs.get(id).unwrap().cli_rename.is_some(), "still waiting");
        st.tabs.get_mut(id).unwrap().session = Some("s-2".into());
        assert!(!st.send_cli_rename(now));
        assert!(st.tabs.get(id).unwrap().cli_rename.is_none(), "never renames another session");
    }

    /// The CLI's input at rest holding `text`, drawn now.
    fn input_holds(f: &mut Live, text: &str) {
        let now = f.now;
        let tab = f.tab();
        tab.term = Term::empty((100, 40));
        tab.term.feed(&super::super::submission::screen::claude_wrapped_input(100, text));
        f.chat().output(now, true, false);
    }

    fn live() -> Live {
        let mut f = Live::new();
        let id = f.tab().id;
        f.app.tabs.active = Some(id);
        f.tab().session = Some("s-1".into());
        f.tab().resume_id = Some("s-1".into());
        f.tab().pane.as_mut().unwrap().model.loaded = true;
        input_holds(&mut f, "");
        f.pass(SECOND);
        f
    }

    /// The window's tick: the gate's stages, then the rename's own step.
    fn tick(f: &mut Live, time: Duration) -> bool {
        f.pass(time);
        let now = f.now;
        f.app.send_cli_rename(now)
    }

    use super::super::submission::ready_tests::Live;
    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn only_the_handovers_own_enter_and_reply_move_to_the_divider() {
        use claude_switch_core::transcript::Reader;
        use serde_json::json;
        use std::io::Write;

        const OLD: &str = "aaaaaaaa-0000-4000-8000-000000000001";
        const NEW: &str = "bbbbbbbb-0000-4000-8000-000000000002";
        const NAME: &str = "Class-Compass";
        const CANDIDATE: &str = "cccccccc-0000-4000-8000-000000000003";
        const OK: &str = "<local-command-stdout>Session renamed to: Class-Compass</local-command-stdout>";
        let command = json!({"type":"user","message":{"content":"<command-name>/rename</command-name><command-args>Class-Compass</command-args>"}});
        let pair = |reply: &str, uuid: &str| {
            format!("{}\n{}\n", command, json!({"type":"user","uuid":uuid,"message":{"content":reply}}))
        };
        for (reply, user_first, confirmed) in [
            (OK, false, true),
            (OK, true, false),
            ("<local-command-stdout>Rename refused</local-command-stdout>", false, false),
            ("<local-command-stderr>Session renamed to: Class-Compass</local-command-stderr>", false, false),
            ("<local-command-stdout>Session renamed to: Class-Compass II</local-command-stdout>", false, false),
            ("", false, false),
        ] {
            let scratch = crate::testing::Scratch::created("handover-rename");
            let path = scratch.join(format!("{NEW}.jsonl"));
            std::fs::write(&path, pair(OK, "dddddddd-0000-4000-8000-000000000004")).unwrap();
            let mut f = live();
            let tab = f.tab();
            tab.session = Some(NEW.into());
            tab.resume_id = tab.session.clone();
            let pane = tab.pane.as_mut().unwrap();
            pane.transcript_source = crate::view::model::Source::File(path.clone());
            pane.verified_path = Some(path.clone());
            f.app.marks.set_parent(NEW, OLD);
            f.app.marks.complete_handover(NEW, OLD, Some(46));
            f.app.by_id.insert(OLD.into(), 7);
            f.tab().cli_rename = Some(CliRename::after_handover(NEW, NAME));
            assert!(tick(&mut f, SECOND));
            assert_eq!(f.writes(), [line(NAME).into_bytes()]);
            input_holds(&mut f, &line(NAME));
            tick(&mut f, SECOND / 10);
            assert_eq!(f.writes(), [b"\r".to_vec()]);
            input_holds(&mut f, "");
            tick(&mut f, SECOND);
            assert_eq!(f.tab().cli_rename_status, Some(WAIT_REPLY));
            let start = std::fs::metadata(&path).unwrap().len();
            let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            if user_first {
                // No managed reply: the next identical command was typed in the terminal.
                f.tab().pane.as_mut().unwrap().note_terminal_input();
            }
            if reply.is_empty() {
                writeln!(log, "{command}").unwrap();
            } else {
                write!(log, "{}", pair(reply, CANDIDATE)).unwrap();
            }
            // A Chat send before the reader polls must leave its own identical pair visible.
            f.tab().pane.as_mut().unwrap().note_composer_input();
            write!(log, "{}", pair(OK, "eeeeeeee-0000-4000-8000-000000000005")).unwrap();
            let reader = Reader::open(&path, 65536).unwrap();
            let pane = f.tab().pane.as_mut().unwrap();
            pane.model.items = reader.items().map(|(id, item)| (id, item.clone())).collect();
            pane.model.chat = reader.chat();
            let now = f.now;
            f.app.cli_rename_tick(now, true);
            f.app.layout_chat(mdshared_ui::gfx::Rect::new(0., 0., 900., 600.));
            let cut = &f.tab().pane.as_ref().unwrap().ui.cut;
            let divider = cut.divider.as_ref().unwrap();
            assert_eq!(divider.name.as_deref(), confirmed.then_some(NAME));
            assert_eq!(
                (divider.heading.as_str(), divider.source.as_str(), divider.open),
                ("Handed over at 46%", "aaaaaaaa", Some(7))
            );
            assert_eq!(cut.hidden.map(|ids| ids[0].offset), confirmed.then_some(start));
            if confirmed {
                assert!(
                    matches!(f.app.marks.handover_rename(NEW), Some(HandoverRename::Terminal(r)) if r.uuid == CANDIDATE)
                );
                assert!(f.tab().cli_rename_status.is_none());
                let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
                f.app.marks.save(&roots).unwrap();
                f.app.marks = Marks::load(&roots).unwrap();
                assert!(
                    matches!(f.app.marks.handover_rename(NEW), Some(HandoverRename::Terminal(r)) if r.uuid == CANDIDATE)
                );
                // A replacement transcript can reuse the exact positions, names and replies.
                // Its different record UUID keeps the command visible.
                let replaced =
                    std::fs::read_to_string(&path).unwrap().replace(CANDIDATE, "ffffffff-0000-4000-8000-000000000006");
                std::fs::write(&path, replaced).unwrap();
                f.tab().pane.as_mut().unwrap().model.chat = Reader::open(&path, 65536).unwrap().chat();
                f.app.layout_chat(mdshared_ui::gfx::Rect::new(0., 0., 900., 600.));
                assert!(f.tab().pane.as_ref().unwrap().ui.cut.hidden.is_none());
            } else {
                f.app.cli_rename_tick(now + NOTICE_WATCH, true);
                assert_eq!(f.tab().cli_rename_status, Some(NO_REPLY));
            }
        }
    }
    #[test]
    fn a_confirmed_reply_with_no_completed_handover_finishes_quietly() {
        use claude_switch_core::transcript::Reader;
        use serde_json::json;
        use std::io::Write;

        const NEW: &str = "bbbbbbbb-0000-4000-8000-000000000002";
        const NAME: &str = "Class-Compass";
        let command = json!({"type":"user","message":{"content":"<command-name>/rename</command-name><command-args>Class-Compass</command-args>"}});
        let reply = json!({"type":"user","uuid":"cccccccc-0000-4000-8000-000000000003","message":{"content":
            "<local-command-stdout>Session renamed to: Class-Compass</local-command-stdout>"}});
        let scratch = crate::testing::Scratch::created("handover-rename-restored");
        let path = scratch.join(format!("{NEW}.jsonl"));
        std::fs::write(&path, "").unwrap();
        let mut f = live();
        let tab = f.tab();
        tab.session = Some(NEW.into());
        tab.resume_id = tab.session.clone();
        let pane = tab.pane.as_mut().unwrap();
        pane.transcript_source = crate::view::model::Source::File(path.clone());
        pane.verified_path = Some(path.clone());
        // Restored from terminal-tabs.json: the marks never got the completed handover.
        f.tab().cli_rename = Some(CliRename::after_handover(NEW, NAME));
        assert!(tick(&mut f, SECOND));
        input_holds(&mut f, &line(NAME));
        tick(&mut f, SECOND / 10);
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert_eq!(f.tab().cli_rename_status, Some(WAIT_REPLY));
        let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(log, "{command}\n{reply}").unwrap();
        let reader = Reader::open(&path, 65536).unwrap();
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.items = reader.items().map(|(id, item)| (id, item.clone())).collect();
        pane.model.chat = reader.chat();
        let now = f.now;
        f.app.cli_rename_tick(now, true);
        assert!(f.tab().pane.as_ref().unwrap().chat.handover_rename.is_none());
        assert_eq!(f.tab().cli_rename_status, None, "the name took; nothing to keep it in");
        assert!(f.app.marks.handover_rename(NEW).is_none());
    }

    // The live input and adjacent status rows from screen reports 1795901921359, 1795902032054,
    // 1795909444877 and 1795913699040. Cursor, width, wraps and SGR are unchanged.
    const MDPLAY: &str = include_str!("question/fixtures/rename_mdplay_agents.ansi");
    const MDPLAY_WORKING: &str = include_str!("question/fixtures/rename_mdplay_working.ansi");
    const SPRAWL: &str = include_str!("question/fixtures/rename_sprawl.ansi");
    const CONTINUATION: &str = include_str!("question/fixtures/rename_continuation_agents.ansi");

    fn empty_report(f: &mut Live, fixture: &str) {
        use super::super::question::screens::recorded::recorded;
        let mut screen = recorded(fixture);
        // Only erase the typed line after the input mark, leaving its rules and status intact.
        screen.feed(format!("\x1b[{};3H\x1b[K", screen.cursor().row + 1).as_bytes());
        f.draw(&super::super::screen_report::ansi(&screen));
    }

    fn start_reported_rename(f: &mut Live, fixture: &str, name: &str, title: &str) {
        f.tab().program_title = title.into();
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", name));
        empty_report(f, fixture);
        assert!(tick(f, SECOND));
        assert_eq!(f.writes(), [line(name).into_bytes()]);
    }

    #[test]
    fn the_reported_renames_enter_on_their_exact_echo_even_on_a_late_tick() {
        for (fixture, name, title, prompt, end, quiet) in [
            (MDPLAY, "mdplay", "◑ mdplay", 4408, 646663, 54),
            (SPRAWL, "sprawl", "✳ sprawl", 3421, 564020, 43),
            (CONTINUATION, "Claude-switch", "◐ Claude-switch", 3605, 970377, 92),
        ] {
            let mut f = live();
            let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
            info.prompt = Some(prompt);
            info.latest = Some((end, super::super::ChatPhase::EndTurn));
            start_reported_rename(&mut f, fixture, name, title);
            f.draw(fixture);
            tick(&mut f, SECOND * quiet);
            assert_eq!(f.writes(), [b"\r".to_vec()], "{name}: do not discard a late but exact echo");
            tick(&mut f, SECOND / 10);
            assert!(f.writes().is_empty(), "{name}: never a second Enter on the same echo");
            empty_report(&mut f, fixture);
            tick(&mut f, SECOND);
            assert!(f.tab().cli_rename.is_none() && !f.chat().command_in_flight());
            assert!(f.writes().is_empty());
        }
    }

    #[test]
    fn the_working_report_holds_enter_and_same_session_transcript_rereads_do_not_orphan_the_echo() {
        let mut f = live();
        start_reported_rename(&mut f, MDPLAY, "mdplay", "◑ mdplay");
        f.draw(MDPLAY_WORKING);
        let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
        info.prompt = Some(654_507);
        info.latest = Some((701_452, super::super::ChatPhase::Active));
        info.generation += 1;
        tick(&mut f, SECOND);
        assert!(f.writes().is_empty(), "even an exact echo gets no key while the main turn is working");
        f.draw(MDPLAY);
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\r".to_vec()], "the same verified session still owns this line");
        empty_report(&mut f, MDPLAY);
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none());
    }

    #[test]
    fn a_reported_rename_survives_a_paused_window_and_a_stale_pending_call_then_retries_after_takeback() {
        let mut f = live();
        start_reported_rename(&mut f, CONTINUATION, "Claude-switch", "◐ Claude-switch");
        f.draw(CONTINUATION);
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(20);
        f.now += SECOND * 92;
        let now = f.now;
        f.app.progress_chat_tabs(now, false);
        assert!(f.writes().is_empty(), "no keys in a paused window");
        tick(&mut f, SECOND);
        assert!(f.chat().rename_withdrawing(), "the pending call still vetoes Enter");
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()], "only take back the exact visible line");
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        empty_report(&mut f, CONTINUATION);
        tick(&mut f, SECOND);
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Claude-switch".to_vec()]);
        f.draw(CONTINUATION);
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        empty_report(&mut f, CONTINUATION);
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none() && f.writes().is_empty());
    }

    #[test]
    fn a_rename_never_enters_or_clears_a_different_line_in_a_reported_layout() {
        let mut f = live();
        start_reported_rename(&mut f, SPRAWL, "sprawl", "✳ sprawl");
        f.draw(&SPRAWL.replace("msprawl", "mSprawl"));
        tick(&mut f, SECOND * 6);
        tick(&mut f, SECOND);
        assert!(f.writes().is_empty());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_UNSURE));
        assert!(f.chat().error.is_none(), "the line on the input is not Switch's");
    }

    #[test]
    fn a_rename_waits_for_the_sessions_first_completion_then_is_followed_until_taken() {
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (None, None);
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        assert!(!tick(&mut f, SECOND));
        assert!(f.writes().is_empty(), "not before Chat has read the session's first prompt");
        // The first prompt reached the transcript before Claude Code drew its working line.
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (Some(10), Some((10, super::super::ChatPhase::Active)));
        assert!(!tick(&mut f, SECOND));
        assert!(f.writes().is_empty(), "an empty prompt just before the first turn starts is not ready");
        f.tab().pane.as_mut().unwrap().model.chat.latest = Some((20, super::super::ChatPhase::EndTurn));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
        input_holds(&mut f, "/rename Notes");
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        assert!(f.tab().cli_rename.as_ref().is_some_and(|r| r.sent), "followed");
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none(), "taken");
        assert!(f.chat().error.is_none() && f.writes().is_empty());
    }

    #[test]
    fn a_handovers_rename_keeps_waiting_and_can_use_a_completed_turn_without_a_prompt_in_the_tail() {
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (None, None);
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        assert!(!tick(&mut f, SECOND * 180));
        assert!(f.writes().is_empty() && f.tab().cli_rename.is_some(), "no deadline while waiting");
        assert_eq!(f.tab().cli_rename_status, Some(FIRST_TURN));
        f.tab().pane.as_mut().unwrap().model.chat.latest = Some((200, super::super::ChatPhase::EndTurn));
        assert!(tick(&mut f, SECOND));
    }

    #[test]
    fn a_handovers_first_turn_that_ends_in_an_api_error_or_an_interrupt_releases_the_rename() {
        use super::super::ChatPhase::{Active, Unknown};
        // A usage limit or an overloaded server is recorded as an API error notice with no
        // `end_turn` (phase Unknown); Esc as Claude Code's interrupt notice (phase Active).
        for (how, phase) in [("API error", Unknown), ("interrupt", Active)] {
            let mut f = live();
            let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
            (model.prompt, model.latest) = (Some(10), Some((10, Active)));
            f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
            assert!(!tick(&mut f, SECOND), "{how}");
            assert_eq!(f.tab().cli_rename_status, Some(FIRST_TURN), "{how}");
            let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
            (model.latest, model.closed_at) = (Some((20, phase)), Some(20));
            assert!(tick(&mut f, SECOND), "{how}");
            assert_eq!(f.writes(), [b"/rename Notes".to_vec()], "{how}");
        }
    }

    #[test]
    fn a_closed_first_turn_still_needs_the_idle_quiet_input() {
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest, model.closed_at) =
            (Some(10), Some((20, super::super::ChatPhase::Unknown)), Some(20));
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        input_holds(&mut f, "typed by the user");
        assert!(!tick(&mut f, SECOND * 5));
        assert_eq!(f.tab().cli_rename_status, Some(WAIT_INPUT));
        assert!(f.writes().is_empty());
    }

    #[test]
    fn a_first_turn_without_a_closing_record_releases_after_an_unbroken_idle_input() {
        let mut f = live();
        // A compaction is recorded as Unknown and closes nothing.
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (Some(10), Some((12, super::super::ChatPhase::Unknown)));
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        assert!(!tick(&mut f, FIRST_TURN_IDLE - SECOND * 2));
        assert_eq!(f.tab().cli_rename_status, Some(FIRST_TURN));
        // A running call breaks the idle stretch: it starts again.
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(15);
        assert!(!tick(&mut f, SECOND));
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        assert!(!tick(&mut f, SECOND));
        assert!(!tick(&mut f, FIRST_TURN_IDLE - SECOND * 2));
        assert!(f.writes().is_empty(), "the idle stretch began again after the call");
        assert!(tick(&mut f, SECOND * 2));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
    }

    #[test]
    fn the_clear_record_at_the_head_of_the_new_session_is_not_the_handovers_first_prompt() {
        // Claude Code can write `/clear` into the new session before any message. Chat reads it
        // as a prompt, which used to end the wait at once: the name was typed while the
        // handover's own turn had yet to start, and stayed on the input.
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.local_clear, model.latest) = (Some(0), Some(0), None);
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        assert!(!tick(&mut f, SECOND * 30));
        assert!(f.writes().is_empty(), "only /clear is recorded: the handover's turn has not begun");
        assert_eq!(f.tab().cli_rename_status, Some(FIRST_TURN));
        // The handover's own prompt, and its turn closed.
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest, model.closed_at) =
            (Some(10), Some((20, super::super::ChatPhase::EndTurn)), Some(20));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
    }

    #[test]
    fn the_idle_fallback_needs_a_record_of_the_new_session() {
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (None, None);
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        for _ in 0..4 {
            assert!(!tick(&mut f, FIRST_TURN_IDLE));
        }
        assert!(f.writes().is_empty());
        assert_eq!(f.tab().cli_rename_status, Some(FIRST_TURN));
    }

    /// The CLI's input at rest holding `text` as Claude Code wraps a line too long for one row of
    /// an 80-column terminal, drawn now.
    fn input_wraps(f: &mut Live, text: &str) {
        let now = f.now;
        let tab = f.tab();
        tab.term = Term::empty((80, 20));
        tab.term.feed(&super::super::submission::screen::claude_wrapped_input(80, text));
        f.chat().output(now, true, false);
    }

    const LONG: &str = "Continue the handover of the tile cache and the flaky test fixes after review";

    #[test]
    fn a_rename_too_long_for_one_row_is_entered_on_its_wrapped_echo() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        let typed = line(LONG);
        assert!(typed.len() > 80);
        assert_eq!(f.writes(), [typed.clone().into_bytes()]);
        input_wraps(&mut f, &typed);
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none() && f.tab().cli_rename_status.is_none());
        assert!(f.writes().is_empty() && f.chat().error.is_none());
    }

    #[test]
    fn a_wrapped_rename_that_is_not_taken_comes_off_and_goes_again() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        let typed = line(LONG);
        f.writes();
        input_wraps(&mut f, &typed);
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        tick(&mut f, SECOND * 4);
        input_wraps(&mut f, &typed);
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()], "its own wrapped line comes off");
        input_holds(&mut f, "");
        assert!(!tick(&mut f, SECOND));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [typed.into_bytes()], "and is typed again");
    }

    #[test]
    fn a_wrapped_line_that_is_not_the_rename_gets_no_key_and_no_enter_advice() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        f.writes();
        // Claude Code shows something else of several rows (one space lost in the name).
        input_wraps(&mut f, &line(LONG).replace("cache and", "cacheand"));
        for _ in 0..10 {
            tick(&mut f, SECOND);
        }
        assert!(f.writes().is_empty(), "no Enter and no Ctrl+U on a line that is not exactly ours");
        assert!(f.tab().cli_rename.is_none() && !f.chat().command_in_flight());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_UNSURE), "never told to press Enter on other text");
        assert!(f.chat().error.is_none(), "nothing of Switch's holds Chat's sends");
    }

    #[test]
    fn a_long_name_with_repeated_spaces_is_never_typed() {
        let mut f = live();
        let name = format!("{LONG}  and  some  more");
        f.tab().cli_rename = Some(CliRename::new("s-1", name));
        assert!(!tick(&mut f, SECOND));
        assert!(f.writes().is_empty());
        assert!(f.tab().cli_rename.is_none());
        assert_eq!(f.tab().cli_rename_status, Some(UNCHECKABLE));
        // A short one still reads on one row as typed.
        f.tab().cli_rename = Some(CliRename::new("s-1", "Project  Notes"));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Project  Notes".to_vec()]);
    }

    #[test]
    fn names_that_cannot_be_read_back_across_rows_are_never_typed() {
        let cjk = "長い名前".repeat(14);
        let path = format!("C:/work/{}", "deeply-nested-folder".repeat(6));
        let tail = "and a long enough tail of words to wrap ".repeat(3);
        let spaced = |space: char| format!("Project{space}Notes {tail}");
        let groups = [
            vec![cjk.clone(), format!("{cjk} {tail}")],
            vec![path.clone(), format!("{tail}{path}")],
            vec![spaced('\u{3000}'), spaced('\u{a0}'), spaced(' ').replacen(' ', "  ", 1)],
        ];
        for names in groups {
            let mut f = live();
            for name in names {
                f.tab().cli_rename = Some(CliRename::new("s-1", name.clone()));
                assert!(!tick(&mut f, SECOND), "{name}");
                assert!(f.writes().is_empty(), "{name}");
                assert_eq!(f.tab().cli_rename_status, Some(UNCHECKABLE), "{name}");
            }
        }
        // On one row anything reads back as typed; across rows, words no wider than a row do.
        assert!(checkable("/rename 長い名前  x", 100));
        assert!(checkable(&line(LONG), 80));
        assert!(!checkable(&line(&"長".repeat(40)), 80), "80 columns of one run");
        assert!(!checkable(&line(&"長".repeat(37)), 80), "74 columns: a later row surely holds only 73");
        assert!(checkable(&line(&"長".repeat(36)), 80), "72 columns surely fit a later row");
    }

    #[test]
    fn a_wrapped_rename_whose_take_back_clears_one_row_at_a_time_keeps_pressing_its_own_rows() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        let typed = line(LONG);
        f.writes();
        input_wraps(&mut f, &typed);
        let rows = super::super::submission::screen::line_rows(&f.tab().term.screen).unwrap();
        assert_eq!(rows.len(), 2);
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        tick(&mut f, SECOND * 4);
        input_wraps(&mut f, &typed);
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()]);
        // Ctrl+U cleared only the cursor's row: the first row is left, still Switch's own.
        input_wraps(&mut f, &rows[0]);
        tick(&mut f, SECOND * 2);
        assert_eq!(f.writes(), [b"\x15".to_vec()], "what is left of its own line comes off too");
        input_holds(&mut f, "");
        assert!(!tick(&mut f, SECOND));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [typed.into_bytes()], "and the rename goes again");
    }

    #[test]
    fn a_prefix_that_does_not_come_off_is_left_with_a_word_not_to_press_enter() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        let typed = line(LONG);
        f.writes();
        input_wraps(&mut f, &typed);
        let rows = super::super::submission::screen::line_rows(&f.tab().term.screen).unwrap();
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        tick(&mut f, SECOND * 4);
        input_wraps(&mut f, &typed);
        let mut presses = 0;
        for _ in 0..20 {
            tick(&mut f, SECOND);
            presses += f.writes().len();
            input_wraps(&mut f, &rows[0]);
        }
        assert_eq!(presses, 3 + rows.len() - 1, "bounded by the row count");
        tick(&mut f, SECOND * 70);
        assert!(f.tab().cli_rename.is_none());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_PARTIAL));
        assert_eq!(f.chat().error, Some(RENAME_PARTIAL), "never told to press Enter on a cut name");
    }

    #[test]
    fn a_rename_on_a_full_row_with_the_cursor_on_an_empty_row_is_still_its_own() {
        // `/rename ` and a name that fill the first row to its last column.
        let name = "x".repeat(40 - 2 - "/rename ".len());
        let typed = line(&name);
        let mut screen = mdshared_term::Screen::new(40, 8, 0);
        let rule = "─".repeat(40);
        screen.feed(format!("{rule}\r\n❯\u{a0}{typed}\r\n  \r\n{rule}\x1b[3;3H").as_bytes());
        assert!(super::super::submission::screen::rename_echo(&screen, &typed));
        assert!(!super::super::submission::screen::rename_echo(&screen, &format!("{typed}x")));
    }

    #[test]
    fn the_notice_of_a_left_rename_goes_once_the_input_at_rest_no_longer_shows_it() {
        for after in ["", "the user's own text"] {
            let mut f = withdrawing();
            f.chat().fail_clear_once = true;
            tick(&mut f, SECOND);
            assert_eq!(f.writes(), [b"\x15".to_vec()], "the Ctrl+U that failed");
            assert_eq!(f.chat().error, Some(RENAME_LEFT), "the exact line was last read");
            input_holds(&mut f, "/rename Notes");
            tick(&mut f, SECOND);
            assert_eq!(f.chat().error, Some(RENAME_LEFT), "still there");
            input_holds(&mut f, after);
            tick(&mut f, SECOND);
            assert!(f.chat().error.is_none(), "{after:?}");
            assert!(f.writes().is_empty());
        }
    }

    #[test]
    fn other_text_after_enter_is_no_rename_left_and_tells_nobody_to_press_enter() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        input_holds(&mut f, "/rename Notes");
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"/rename Notes".to_vec(), b"\r".to_vec()]);
        input_holds(&mut f, "something the user typed");
        tick(&mut f, SECOND);
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none() && f.writes().is_empty());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_UNSURE));
        assert!(f.chat().error.is_none(), "nothing of Switch's holds Chat's sends");
    }

    #[test]
    fn an_arrow_key_during_take_back_reports_what_was_last_read_there() {
        // A press of ↑ in the terminal ends the following whatever it leaves on the input.
        let key = |f: &mut Live| f.tab().pane.as_mut().unwrap().note_terminal_input();
        // Only the first rows were left by a Ctrl+U that cleared the cursor's row.
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", LONG));
        assert!(tick(&mut f, SECOND));
        let typed = line(LONG);
        f.writes();
        input_wraps(&mut f, &typed);
        let rows = super::super::submission::screen::line_rows(&f.tab().term.screen).unwrap();
        tick(&mut f, SECOND / 10);
        tick(&mut f, SECOND * 4);
        input_wraps(&mut f, &typed);
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\r".to_vec(), b"\x15".to_vec()]);
        input_wraps(&mut f, &rows[0]);
        tick(&mut f, SECOND / 2);
        key(&mut f);
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none() && f.writes().is_empty());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_PARTIAL), "never Enter on a cut name");
        assert_eq!(f.chat().error, Some(RENAME_PARTIAL));

        // Its exact line was last read: Enter on it is right.
        let mut f = withdrawing();
        tick(&mut f, SECOND / 2);
        key(&mut f);
        tick(&mut f, SECOND);
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_LEFT));
        assert_eq!(f.chat().error, Some(RENAME_LEFT));

        // Other text was last read: nothing is said to press, nothing holds Chat.
        let mut f = withdrawing();
        input_holds(&mut f, "something else");
        tick(&mut f, SECOND / 2);
        key(&mut f);
        tick(&mut f, SECOND);
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_UNSURE));
        assert!(f.chat().error.is_none());
    }

    #[test]
    fn a_key_before_the_renames_echo_showed_is_no_left_line() {
        for (echoed, status) in [(false, RENAME_UNSURE), (true, RENAME_LEFT)] {
            let mut f = live();
            f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
            assert!(tick(&mut f, SECOND));
            f.writes();
            // The window is paused: no Enter goes, but the echo is read.
            if echoed {
                input_holds(&mut f, "/rename Notes");
            }
            let now = f.now;
            f.app.progress_chat_tabs(now, false);
            f.tab().pane.as_mut().unwrap().note_terminal_input();
            tick(&mut f, SECOND);
            assert!(f.tab().cli_rename.is_none() && f.writes().is_empty(), "{echoed}");
            assert_eq!(f.tab().cli_rename_status, Some(status), "{echoed}");
        }
    }

    #[test]
    fn an_echo_wait_that_times_out_on_other_text_keeps_no_exact_reading() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        f.writes();
        // Its echo was read while the window was paused, then the input changed in the terminal.
        input_holds(&mut f, "/rename Notes");
        let now = f.now;
        f.app.progress_chat_tabs(now, false);
        input_holds(&mut f, "something else");
        // The wait times out on that other text, and a key ends the following at once.
        f.now += SECOND * 30;
        let now = f.now;
        f.app.progress_chat_tabs(now, true);
        f.tab().pane.as_mut().unwrap().note_terminal_input();
        tick(&mut f, SECOND);
        assert!(f.tab().cli_rename.is_none() && f.writes().is_empty());
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_UNSURE), "the input read now is not the rename");
        assert!(f.chat().error.is_none());
    }

    #[test]
    fn names_that_do_not_read_back_cell_by_cell_are_never_typed() {
        for name in [
            "Cafe\u{301} notes",
            "Love \u{2764}\u{fe0f}",
            "Thumbs \u{1f44d}\u{1f3fd}",
            "Dev \u{1f468}\u{200d}\u{1f4bb}",
            "Flag \u{1f1f9}\u{1f1f7}",
            "Zero\u{200b}width",
            "\u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947}",
            // Claude Code 2.1.355 composes what it is given: the Ångström sign becomes the letter Å, a
            // compatibility ideograph the ordinary one. Behind the finger it draws a second blank.
            "10 \u{212b} gap",
            "\u{fa19}\u{793e}",
            "my \u{261d} list",
            "\u{270c}ok",
        ] {
            let mut f = live();
            f.tab().cli_rename = Some(CliRename::new("s-1", name));
            assert!(!tick(&mut f, SECOND), "{name}");
            assert!(f.writes().is_empty(), "{name}");
            assert_eq!(f.tab().cli_rename_status, Some(UNCHECKABLE), "{name}");
        }
        // Typed into Claude Code 2.1.355, these read back as they are.
        for name in [
            "Café notes",
            "Toolkit review \u{1f63a}",
            "長い名前",
            "\u{ff76}\u{ff9e}\u{ff72}\u{ff84}\u{ff9e}",
            "\u{1100}\u{1100}x",
            "\u{a98f}\u{a983}x",
            "my \u{2764} list",
        ] {
            let mut f = live();
            f.tab().cli_rename = Some(CliRename::new("s-1", name));
            assert!(tick(&mut f, SECOND), "{name}");
        }
    }

    /// Every character a name may have takes its own cells and reads back, whatever stands
    /// before it. This is about the toolkit's terminal and its widths only: what Claude Code makes
    /// of a name is in `names_that_do_not_read_back_cell_by_cell_are_never_typed`.
    #[test]
    fn every_character_a_name_may_have_reads_back_from_the_terminal() {
        let accepted: Vec<char> = ('\0'..=char::MAX).filter(|c| cell_by_cell(*c)).collect();
        assert!(accepted.len() > 100_000);
        for part in accepted.chunks(60) {
            let name = format!("x{}x", part.iter().collect::<String>());
            let mut screen = mdshared_term::Screen::new(130, 1, 0);
            screen.feed(name.as_bytes());
            assert_eq!(screen.row_text(0), name, "{}", name.escape_unicode());
            let cells: usize = name.chars().map(|c| usize::from(mdshared_term::char_width(c))).sum();
            assert_eq!((screen.cursor().col, mdshared_term::str_width(&name)), (cells, cells));
        }
        for refused in ['\u{301}', '\u{200b}', '\u{200d}', '\u{fe0f}', '\u{1f3fd}', '\u{ad}', '\u{61c}', '\u{202e}'] {
            assert!(!cell_by_cell(refused), "{}", refused.escape_unicode());
        }
    }

    #[test]
    fn a_tab_rename_does_not_wait_for_a_first_prompt() {
        let mut f = live();
        f.tab().pane.as_mut().unwrap().model.chat.prompt = None;
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
    }

    #[test]
    fn terminal_input_after_the_renames_enter_drops_it_without_claiming_it_failed() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
        input_holds(&mut f, "/rename Notes");
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [vec![13u8]], "Enter");
        // A key in the terminal right after Enter.
        f.chat().interrupt_staging();
        assert!(!tick(&mut f, SECOND / 10));
        assert!(f.tab().cli_rename.is_none(), "not typed again over what the user did");
        assert!(f.chat().error.is_none(), "no word that Claude Code did not take it");
        assert!(f.writes().is_empty());
    }

    #[test]
    fn a_hidden_terminal_tab_renames_without_clearing_a_draft_or_waiting_on_a_notice() {
        let mut f = live();
        let id = f.tab().id;
        f.app.tabs.active = None;
        f.chat().enabled = false;
        f.chat().error = Some("An earlier notice");
        f.chat().editor.set("My own draft".into());
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        input_holds(&mut f, "Something already on the input");
        assert!(!tick(&mut f, SECOND));
        assert_eq!(f.tab().cli_rename_status, Some(WAIT_INPUT));
        assert!(f.writes().is_empty());
        input_holds(&mut f, "");
        f.pass(SECOND);
        f.chat().retry = Some(Intent::Draft);
        let now = f.now;
        let sent = f.app.send_cli_rename(now);
        assert!(sent, "{:?}", f.tab().cli_rename_status);
        assert_eq!((f.chat().error, f.chat().retry), (Some("An earlier notice"), Some(Intent::Draft)));
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
        input_holds(&mut f, "/rename Notes");
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        assert_eq!((f.chat().error, f.chat().retry), (Some("An earlier notice"), Some(Intent::Draft)));
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert_eq!(f.chat().editor.text, "My own draft");
        assert_eq!((f.chat().error, f.chat().retry), (Some("An earlier notice"), Some(Intent::Draft)));
        assert!(f.app.tabs.active != Some(id) && !f.chat().enabled);
        assert!(f.tab().cli_rename_status.is_none() && !f.app.cli_rename_waiting());
    }

    #[test]
    fn a_rename_hidden_by_a_permission_prompt_after_typing_is_withdrawn_even_after_the_old_deadline() {
        use super::super::question::screens::recorded::PERM_READ_OUTSIDE;
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "toolkit"));
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename toolkit".to_vec()]);
        f.show(PERM_READ_OUTSIDE);
        tick(&mut f, SECOND / 10);
        assert!(f.app.set_shown_tab_chat(false), "layout changes cannot abandon staged text");
        tick(&mut f, SECOND * 61);
        assert!(f.writes().is_empty(), "no Enter or Ctrl+U into the permission prompt");
        assert!(f.tab().cli_rename.is_some() && f.chat().rename_withdrawing());
        // A late transcript sample moves the prompt offset and still thinks the Read is pending.
        // The screen is now back at a quiet, unmistakable input holding our exact line.
        let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (info.prompt, info.pending) = (Some(35), Some(36));
        input_holds(&mut f, "/rename toolkit");
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()]);
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert!(tick(&mut f, SECOND));
        assert_eq!(f.writes(), [b"/rename toolkit".to_vec()], "retried after the old input was cleared");
    }

    #[test]
    fn a_failed_rename_enter_is_taken_back_without_a_manual_enter_step() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        f.writes();
        input_holds(&mut f, "/rename Notes");
        f.chat().fail_enter_once = true;
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        assert!(!f.chat().enter_only());
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()], "withdrawn even without newer output after the failed Enter");
    }

    #[test]
    fn a_rename_that_is_not_taken_comes_off_the_input_goes_again_and_is_given_up_with_a_word() {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        for attempt in 0..TRIES {
            assert!(tick(&mut f, SECOND), "attempt {attempt}");
            assert_eq!(f.writes(), [b"/rename Notes".to_vec()], "attempt {attempt}");
            input_holds(&mut f, "/rename Notes");
            tick(&mut f, SECOND / 10);
            assert_eq!(f.writes(), [b"\r".to_vec()]);
            // Claude Code does not take it: the line stays.
            tick(&mut f, SECOND * 4);
            input_holds(&mut f, "/rename Notes");
            tick(&mut f, SECOND);
            assert_eq!(f.writes(), [b"\x15".to_vec()], "exactly the line comes off");
            input_holds(&mut f, "");
            assert!(!tick(&mut f, SECOND));
        }
        assert!(f.tab().cli_rename.is_none(), "given up after {TRIES} attempts");
        assert_eq!(f.tab().cli_rename_status, Some(GAVE_UP), "the tab offers the manual fallback");
        assert!(f.chat().error.is_none());
        assert!(!f.chat().locked() && !f.chat().command_in_flight());
        assert!(!tick(&mut f, SECOND * 5));
        assert!(f.writes().is_empty(), "nothing more is typed");
    }

    #[test]
    fn terminal_typing_has_priority_in_terminal_view_and_in_the_focused_drawer() {
        for enabled in [false, true] {
            let mut f = live();
            f.app.window_focused = true;
            f.chat().enabled = enabled;
            f.chat().drawer = super::super::Drawer::Manual;
            f.chat().drawer_focus = true;
            f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
            let now = f.now;
            f.chat().last_terminal_input = Some(now);
            assert!(!tick(&mut f, SECOND));
            assert_eq!(f.tab().cli_rename_status, Some(TYPING));
            assert!(f.writes().is_empty());
            assert!(tick(&mut f, TYPING_HOLD));
            assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
        }
    }

    fn withdrawing() -> Live {
        let mut f = live();
        f.tab().cli_rename = Some(CliRename::new("s-1", "Notes"));
        assert!(tick(&mut f, SECOND));
        f.writes();
        input_holds(&mut f, "/rename Notes");
        f.chat().fail_enter_once = true;
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        assert!(f.chat().rename_withdrawing());
        f
    }

    #[test]
    fn unchanged_input_caps_takeback_with_or_without_repaints() {
        for repaint in [false, true] {
            let mut f = withdrawing();
            for _ in 0..10 {
                if repaint {
                    input_holds(&mut f, "/rename Notes");
                }
                tick(&mut f, SECOND);
            }
            let presses = f.writes();
            if repaint {
                assert!(presses.len() > 1 && presses.len() < 10, "{presses:?}");
            } else {
                assert_eq!(presses, [b"\x15".to_vec()], "no second key without fresh output");
                assert!(f.chat().rename_withdrawing());
                tick(&mut f, SECOND * 61);
                assert!(f.writes().is_empty());
            }
            assert_eq!(f.tab().cli_rename_status, Some(RENAME_LEFT));
            assert!(!f.chat().command_in_flight() && !AppState::has_chat_work(f.tab()));
        }
    }

    #[test]
    fn a_failed_clear_or_ended_or_dropped_rename_does_not_leave_owned_staging() {
        for how in ["failed clear", "ended", "dropped"] {
            let mut f = withdrawing();
            match how {
                "failed clear" => f.chat().fail_clear_once = true,
                "ended" => {
                    f.tab().term.ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
                }
                _ => f.tab().cli_rename = None,
            }
            tick(&mut f, SECOND);
            assert!(f.tab().cli_rename.is_none(), "{how}");
            assert!(!f.chat().command_in_flight() && !AppState::has_chat_work(f.tab()), "{how}");
            if how == "failed clear" {
                assert_eq!(f.tab().cli_rename_status, Some(RENAME_LEFT));
                assert_eq!(f.writes(), [b"\x15".to_vec()]);
            } else {
                assert!(f.writes().is_empty(), "{how}");
            }
        }
    }

    #[test]
    fn layout_cancel_and_wheel_preserve_only_the_rename_stage() {
        for action in ["layout", "cancel", "wheel"] {
            let mut f = withdrawing();
            let generation = f.tab().pane.as_ref().unwrap().model.chat.generation;
            f.chat().editor.set("Keep the draft".into());
            assert!(!f.chat().cancellable_wait(), "rename alone has no Cancel button");
            f.chat().queue_draft(generation);
            assert!(f.chat().cancellable_wait(), "the queued draft can still be cancelled");
            match action {
                "layout" => assert!(f.app.set_shown_tab_chat(false)),
                "cancel" => f.chat().stop_waiting(),
                _ => f.tab().pane.as_mut().unwrap().note_terminal_wheel(),
            }
            assert!(f.chat().queue.is_none(), "{action}");
            assert!(f.chat().rename_withdrawing(), "{action}");
            assert_eq!(f.chat().editor.text, "Keep the draft");
            tick(&mut f, SECOND);
            assert_eq!(f.writes(), [b"\x15".to_vec()]);
        }
    }

    #[test]
    fn drawer_focus_allows_rename_withdrawal_but_not_queue_release() {
        let mut f = withdrawing();
        f.chat().drawer = super::super::Drawer::Manual;
        f.chat().drawer_focus = true;
        let generation = f.tab().pane.as_ref().unwrap().model.chat.generation;
        f.chat().editor.set("Queued draft".into());
        f.chat().queue_draft(generation);
        tick(&mut f, SECOND);
        assert_eq!(f.writes(), [b"\x15".to_vec()]);
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        tick(&mut f, SECOND);
        assert!(f.chat().queue.is_some());
        assert!(f.writes().is_empty());
    }

    #[test]
    fn a_final_notice_does_not_poll_for_submission_and_clears_only_after_a_new_turn_ends() {
        let mut f = withdrawing();
        f.chat().fail_clear_once = true;
        tick(&mut f, SECOND);
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_LEFT));
        let now = f.now;
        assert!(!AppState::has_chat_work(f.tab()) && f.tab().watches_rename_notice(now));
        assert!(!f.tab().expire_rename_notice(), "old completion is not the next turn");
        f.turn();
        assert!(!f.tab().expire_rename_notice(), "the new turn is still running");
        f.tab().pane.as_mut().unwrap().model.chat.latest = Some((500, super::super::ChatPhase::EndTurn));
        assert!(f.tab().expire_rename_notice());
        assert!(f.tab().cli_rename_status.is_none() && !f.tab().watches_rename_notice(now));
    }

    #[test]
    fn an_idle_hidden_tab_stops_polling_for_its_rename_notice() {
        let mut f = withdrawing();
        f.chat().fail_clear_once = true;
        tick(&mut f, SECOND);
        let id = f.tab().id;
        let now = f.now;
        assert!(f.tab().watches_rename_notice(now));
        f.app.tabs.active = None;
        f.chat().enabled = false;
        let next = Some(now + SECOND);
        f.tab().pane.as_mut().unwrap().next = next;

        f.pass(NOTICE_WATCH);
        let now = f.now;
        assert!(!f.tab().watches_rename_notice(now));
        assert_eq!(f.tab().pane.as_ref().unwrap().next, next, "no hidden poll");
        assert_eq!(f.tab().cli_rename_status, Some(RENAME_LEFT), "the notice itself has not expired");

        // A later ordinary transcript sample on the shown tab still clears the notice.
        f.app.tabs.active = Some(id);
        f.tab().pane.as_mut().unwrap().model.chat.latest = Some((500, super::super::ChatPhase::EndTurn));
        f.pass(SECOND);
        assert!(f.tab().cli_rename_status.is_none() && f.tab().cli_rename_notice_floor.is_none());
    }
}
