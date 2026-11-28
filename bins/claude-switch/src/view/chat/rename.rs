//! A running process uses `/rename` through the slash gate, whether its tab is shown or not.
//! A new handover process instead gets its name at launch (`compact_open`).
use std::time::Instant;

use super::submission::{self, COMMAND_LEFT, COMMAND_WITHDRAWN, CommandResult, Intent};
use crate::state::AppState;
use crate::tabs::{CliRename, Tab};

/// Attempts before Chat leaves the rename to the user.
const TRIES: u8 = 3;
pub(super) const GAVE_UP: &str =
    "Claude Code did not take the session's new name. Type /rename and the name in the terminal to set it.";
const FIRST_TURN: &str = "Waiting for the handover's first turn.";
const TRANSCRIPT: &str = "Waiting for the session transcript.";
const PAUSED: &str = "Waiting until the window is restored and dialogs are closed.";
const CHECKING: &str = "Waiting to verify the running session.";
const OTHER_KEYS: &str = "Waiting for another send or answer to finish.";
const WAIT_INPUT: &str = "Waiting for the terminal input to be empty.";
const WITHDRAWING: &str = "Waiting to take back the rename that Claude Code did not enter.";
const SENDING: &str = "Waiting for Claude Code to take the rename.";

pub(super) fn line(name: &str) -> String {
    format!("/rename {}", name.trim())
}

impl AppState {
    pub(super) fn cli_rename_tick(&mut self, now: Instant, may_write: bool) -> bool {
        let ids: Vec<_> = self.tabs.list.iter().filter(|t| t.cli_rename.is_some()).map(|t| t.id).collect();
        let mut changed = false;
        for id in ids {
            let before = self.tabs.get(id).and_then(|t| t.cli_rename_status);
            changed |= self.step_rename(id, now, may_write);
            changed |= self.tabs.get(id).and_then(|t| t.cli_rename_status) != before;
        }
        changed
    }

    /// One step for a tab's rename. True when the command started.
    fn step_rename(&mut self, id: u64, now: Instant, may_write: bool) -> bool {
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(rename) = tab.cli_rename.clone() else { return false };
        if tab.term.ended.is_some() {
            tab.cli_rename = None;
            tab.cli_rename_status = Some("Claude Code ended before the new name was confirmed.");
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
            tab.cli_rename = None; // Another session now runs here; never rename that one.
            tab.cli_rename_status = None;
            return false;
        }
        let Some(pane) = tab.pane.as_mut() else {
            tab.cli_rename_status = Some(CHECKING);
            return false;
        };
        if rename.sent {
            let chat = &mut pane.chat;
            if chat.command_in_flight() {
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
            let (next, status) = match chat.staging.result.take() {
                Some(CommandResult::Taken) => (None, None),
                Some(CommandResult::Unknown) => (None, Some("Could not confirm the new name after terminal input.")),
                None => (Some(rename), Some(CHECKING)),
                Some(CommandResult::Withdrawn) if rename.tries + 1 < TRIES => {
                    if chat.error == Some(COMMAND_WITHDRAWN) {
                        chat.error = None;
                    }
                    (Some(CliRename { tries: rename.tries + 1, ..rename }), Some(SENDING))
                }
                Some(result) => {
                    let notice = if result == CommandResult::Left { COMMAND_LEFT } else { GAVE_UP };
                    chat.error = Some(notice);
                    chat.retry = None;
                    (None, Some(notice))
                }
            };
            tab.cli_rename = next.map(|r| CliRename { sent: false, ..r });
            tab.cli_rename_status = status;
            return false;
        }
        if let Some(reason) = wait_for(tab, &rename, now, may_write) {
            tab.cli_rename_status = Some(reason);
            return false;
        }
        // Use the same slash gate as the chips; it is a property of this terminal, not the view.
        // Just as for a confirmed /clear, re-read the live records before any command text goes.
        self.pump_terms();
        let live = self.recheck_tab_identity(id);
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        if live.as_deref() != Some(rename.session.as_str()) || tab.session != live {
            tab.cli_rename_status = Some(CHECKING);
            return false;
        }
        if let Some(reason) = wait_for(tab, &rename, now, may_write) {
            tab.cli_rename_status = Some(reason);
            return false;
        }
        let line = line(&rename.name);
        if submission::slash_bytes(&line).is_none() {
            tab.cli_rename = None;
            tab.cli_rename_status = Some(GAVE_UP);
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

fn wait_for(tab: &Tab, rename: &CliRename, now: Instant, may_write: bool) -> Option<&'static str> {
    let pane = tab.pane.as_ref()?;
    let chat = &pane.chat;
    if !pane.model.loaded {
        return Some(TRANSCRIPT);
    }
    // Once a first turn has ended its prompt can already be outside the loaded tail.
    if rename.after_handover
        && pane.model.chat.prompt.is_none()
        && !pane.model.chat.latest.is_some_and(|(_, phase)| phase == super::ChatPhase::EndTurn)
    {
        return Some(FIRST_TURN);
    }
    if !may_write {
        return Some(PAUSED);
    }
    if chat.locked() || chat.command_in_flight() {
        return Some(OTHER_KEYS);
    }
    let screen = &tab.term.screen;
    if !chat.demo && !submission::screen::clean_prompt(screen) && submission::screen::shows_some_input(screen) {
        return Some(WAIT_INPUT);
    }
    submission::blocked(tab, now, Intent::Slash)
        .or_else(|| (!chat.demo && !chat.screen_idle(&tab.term, now)).then_some(submission::NO_QUIET_PROMPT))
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
        tab.term.feed(format!("\x1b[?2004h\u{276f} {text}").as_bytes());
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
    use std::time::Duration;
    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_rename_waits_for_the_sessions_first_prompt_then_is_followed_until_taken() {
        let mut f = live();
        let model = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (model.prompt, model.latest) = (None, None);
        f.tab().cli_rename = Some(CliRename::after_handover("s-1", "Notes"));
        assert!(!tick(&mut f, SECOND));
        assert!(f.writes().is_empty(), "not before Chat has read the session's first prompt");
        f.tab().pane.as_mut().unwrap().model.chat.prompt = Some(10);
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
        // Live drives its own synthetic transcript snapshot; don't poll its placeholder path.
        let next = f.now + SECOND * 60;
        f.tab().pane.as_mut().unwrap().next = Some(next);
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
        let sent = tick(&mut f, SECOND);
        assert!(sent, "{:?}", f.tab().cli_rename_status);
        assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
        input_holds(&mut f, "/rename Notes");
        tick(&mut f, SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        input_holds(&mut f, "");
        tick(&mut f, SECOND);
        assert_eq!(f.chat().editor.text, "My own draft");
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
        assert_eq!(f.chat().error, Some(GAVE_UP), "the box says to rename in the terminal");
        assert!(!f.chat().locked() && !f.chat().command_in_flight());
        assert!(!tick(&mut f, SECOND * 5));
        assert!(f.writes().is_empty(), "nothing more is typed");
    }
}
