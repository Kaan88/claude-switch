//! A call that was cut off and has no result in the transcript: the transcript reads as a call
//! still pending (perhaps a permission question) while Claude Code is at its idle input.
//!
//! From a screen report (2026-11-29, Claude Code 2.1.332): a session that ended while a command
//! ran was resumed. Claude Code gives the call its "interrupted" result in memory and shows it as
//! "Interrupted · What should Claude do instead?", but writes it to the transcript only with the
//! next prompt. Chat read the idle input as ready, and at its own first key (when the screen no
//! longer counted as settled) fell back on the transcript: "Claude Code may be waiting for your
//! answer in the terminal." A command was refused with those words, and a message of several
//! lines or with a picture stopped between its paste and its Enter.
use super::ready_tests::Live;
use super::*;
use crate::view::chat::QUIET;
use crate::view::chat::question::screens::recorded::{
    BLOCKED_ONE, BLOCKED_ONE_CLOSED, BLOCKED_TYPED, MENU_MODEL, PERM_BASH, PERM_FETCH_CLIPPED, PLAIN_INTERRUPTED,
    PLAIN_PASTED_LINES, PLAIN_QUESTION, PLAIN_TYPED, RESUMED_INTERRUPTED, REWIND_ACTIONS_CODE_DOWN, WORKING_TOOL,
    recorded,
};
use crate::view::chat::terminal_card;

const SECOND: Duration = Duration::from_secs(1);
/// The report's transcript: its newest record is the call, with no result and no prompt in view.
const CALL: u64 = 1_320_252;
/// How long the report's screen had been silent.
const SILENT: Duration = Duration::from_millis(5_375);
const INTENTS: [Intent; 5] = [Intent::Slash, Intent::Override, Intent::Now, Intent::Draft, Intent::Interrupted];

/// The report's transcript tail, in a tab whose reader named its session: the window's tick
/// takes the transcript's word (`Chat::observe`) as in a live tab, and nothing of what Chat
/// knows about the call is set by hand.
fn cut_off() -> Live {
    let mut f = Live::new();
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.name_session("s-cut-off");
    pane.model.chat.prompt = None;
    pane.model.chat.latest = Some((CALL, ChatPhase::Active));
    pane.model.chat.pending = Some(CALL);
    f
}

/// The report's state: the resumed session's screen, silent for as long as the report says. The
/// tab's first look takes the call from the transcript; the idle input is ready from the start.
fn resumed(screen: &str) -> Live {
    let mut f = cut_off();
    f.show(screen);
    assert_eq!(f.pass(QUIET), (Gate::Ready, None), "the idle input is ready");
    assert_eq!(f.chat().pending.map(|(call, _)| call), Some(CALL), "the tick read the transcript");
    assert_eq!(f.pass(SILENT - QUIET), (Gate::Ready, None));
    assert_eq!(f.chat().call_over, Some(CALL), "the idle input showed the call to be over");
    f
}

/// Chat's keys went just now by the test's clock (the fixture's clock runs ahead of the real
/// one, which the keys are noted with): the screen is not settled until the CLI draws again.
fn keys_now(f: &mut Live) {
    let now = f.now;
    let chat = f.chat();
    chat.last_input = Some(now);
    chat.sent = chat.sent.map(|(epoch, _)| (epoch, now));
}

fn message(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{text}\x1b[201~").into_bytes(), b"\r".to_vec()]
}

fn paste(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{}\x1b[201~", text.replace('\n', "\r")).into_bytes()]
}

/// The report's screen with `text` on its input and the cursor after it.
fn input_holding(text: &str) -> String {
    let empty = "\n\u{276f}\u{a0}\n";
    assert!(RESUMED_INTERRUPTED.contains(empty) && RESUMED_INTERRUPTED.starts_with("cursor 30 2\n"));
    RESUMED_INTERRUPTED.replacen(empty, &format!("\n\u{276f} {text}\n"), 1).replacen(
        "cursor 30 2",
        &format!("cursor 30 {}", 2 + text.chars().count()),
        1,
    )
}

/// The report's screen caught half drawn: the cursor still on the row under the input box.
fn half_drawn() -> String {
    RESUMED_INTERRUPTED.replacen("cursor 30 2", "cursor 32 5", 1)
}

fn over(f: &mut Live) -> bool {
    let tab = f.tab();
    let pane = tab.pane.as_ref().unwrap();
    pane.chat.call_is_over(&pane.model.chat, &tab.term.screen)
}

/// Send now on a held draft, or the explicit override where no prompt can be read.
fn force(f: &mut Live) {
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
}

#[test]
fn the_reports_screen_reads_as_an_idle_input_after_an_interruption() {
    let screen = recorded(RESUMED_INTERRUPTED);
    assert_eq!(screen::prompt(&screen).as_deref(), Some(""));
    assert!(screen::interrupted(&screen) && screen::at_input(&screen));
    assert!(!screen::working(&screen) && !screen::menu(&screen));
    assert!(!crate::attention::screen_permission_prompt(&screen));
    // The input counts with text on it, typed or pasted, and with a picture's marker.
    for fixture in [PLAIN_INTERRUPTED, PLAIN_TYPED, PLAIN_PASTED_LINES, BLOCKED_TYPED] {
        assert!(screen::at_input(&recorded(fixture)));
    }
    assert!(screen::at_input(&recorded(&input_holding("[Image #1] caption"))));
    assert!(!screen::at_input(&recorded(WORKING_TOOL)), "a working line is a turn");
}

#[test]
fn a_call_cut_off_before_its_result_does_not_stop_chat_at_the_idle_input() {
    // The report's resumed session, and an Esc whose result is not written yet.
    for screen in [RESUMED_INTERRUPTED, PLAIN_INTERRUPTED] {
        let mut f = resumed(screen);
        f.send("resume");
        assert_eq!(f.writes(), message("resume"));
        // The report's moment: the keys have gone, the CLI has not drawn yet, and the transcript
        // still ends with the call.
        keys_now(&mut f);
        let now = f.now;
        let tab = f.tab();
        assert!(!tab.pane.as_ref().unwrap().chat.screen_idle(&tab.term, now), "not settled yet");
        assert_eq!(f.pass(SECOND / 10), (Gate::Check, None), "its own keys are on their way: no question");
        assert_eq!(f.chat().reason, None, "nothing sends the user to the terminal");
        assert_eq!(terminal_card::cause(f.chat()), None);
        assert!(f.chat().editor.text.is_empty() && f.chat().error.is_none());
        // The turn shows; then Claude Code writes the call's result with the prompt.
        f.show(WORKING_TOOL);
        assert_eq!(f.pass(SECOND / 10), (Gate::Running, None));
        assert_eq!(f.chat().call_over, None, "a working line starts anew");
    }
}

#[test]
fn several_lines_go_at_the_idle_input_of_a_cut_off_call() {
    let mut f = resumed(RESUMED_INTERRUPTED);
    let text = "line one\nline two\nline three";
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    keys_now(&mut f);
    f.pass(SECOND / 10);
    assert_eq!(f.chat().error, None, "still waiting for the input to show the lines");
    // Claude Code shows them on its input: Enter goes.
    f.show(PLAIN_PASTED_LINES);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().error.is_none() && f.chat().staging.recovery.is_none());

    // A command, the override and a stop's take-back are not refused for the call either.
    let mut f = resumed(RESUMED_INTERRUPTED);
    let now = f.now;
    for intent in INTENTS {
        assert_eq!(blocked(f.tab(), now, intent), None, "{intent:?}");
    }
    // Text typed in the terminal holds a draft back as at any idle input: no question.
    f.show(PLAIN_TYPED);
    assert_eq!(f.pass(SECOND), (Gate::Check, None));
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(INPUT_HAS_TEXT));
}

#[test]
fn a_frame_caught_half_drawn_does_not_end_a_send_between_its_paste_and_its_enter() {
    let torn = half_drawn();
    assert!(!screen::at_input(&recorded(&torn)), "the cursor is not in the input");
    let text = "line one\nline two\nline three";
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    keys_now(&mut f);
    f.show(&torn);
    f.pass(SECOND / 20);
    let chat = f.chat();
    assert!(chat.staging.lines.is_some() && chat.error.is_none() && chat.staging.recovery.is_none());
    assert!(f.writes().is_empty(), "no Enter until the input shows the lines");
    f.show(PLAIN_PASTED_LINES);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().error.is_none() && f.chat().staging.recovery.is_none());

    // A screen that stays unreadable is no frame caught half way: Claude Code may be waiting,
    // and the send ends with its notice as before.
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    keys_now(&mut f);
    f.show(&torn);
    assert_eq!(f.pass(SECOND), (Gate::Check, Some(Reason::Tool)));
    assert_eq!(f.chat().error, Some(LINES_INTERRUPTED));
    assert!(f.chat().staging.recovery.is_some() && f.writes().is_empty());

    // A permission prompt drawn between the paste and Enter gets no Enter (its default is Yes).
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    keys_now(&mut f);
    f.show(PERM_BASH);
    for _ in 0..3 {
        f.pass(SECOND / 10);
    }
    assert_eq!(f.chat().error, Some(LINES_INTERRUPTED));
    assert!(f.writes().is_empty(), "nothing typed into the permission prompt");
}

#[test]
fn a_command_goes_through_its_echo_to_enter_at_the_idle_input_of_a_cut_off_call() {
    let mut f = resumed(RESUMED_INTERRUPTED);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/permissions", false);
    assert_eq!(f.writes(), [b"/permissions".to_vec()]);
    keys_now(&mut f);
    f.pass(SECOND / 10);
    assert!(f.chat().error.is_none() && f.writes().is_empty(), "waiting for the input to show the command");
    f.show(BLOCKED_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().error.is_none() && f.chat().staging.recovery.is_none());
    // Its list opens and closes again: nothing more is written, and nothing is refused.
    f.show(BLOCKED_ONE);
    f.pass(SECOND);
    f.show(BLOCKED_ONE_CLOSED);
    f.pass(SECOND);
    assert!(f.writes().is_empty() && f.chat().error.is_none());
}

// The Windows clipboard lease and its Alt+V; off Windows a picture goes as a file.
#[cfg(windows)]
#[test]
fn a_picture_goes_at_the_idle_input_of_a_cut_off_call() {
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.chat().chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
    f.send("caption");
    assert_eq!(f.writes(), [IMAGE_KEY.to_vec()]);
    keys_now(&mut f);
    f.pass(SECOND / 10);
    assert!(f.chat().image_wait.is_some() && f.chat().error.is_none(), "waiting for the picture's marker");
    // Claude Code shows the marker on its input: the text goes, and Enter once it shows too.
    f.show(&input_holding("[Image #1]"));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), paste("caption"));
    keys_now(&mut f);
    f.pass(SECOND / 10);
    assert!(f.chat().staging.lines.is_some() && f.chat().error.is_none());
    f.show(&input_holding("[Image #1] caption"));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    let chat = f.chat();
    assert!(chat.error.is_none() && chat.staging.recovery.is_none() && chat.chips.is_empty());
}

#[test]
fn a_permission_prompt_a_question_or_a_menu_still_stops_chat_after_the_call_was_seen_over() {
    // Even for the very call the idle input showed to be over: the screen's prompt wins.
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.show(PERM_BASH);
    let (gate, reason) = f.pass(SECOND);
    assert_eq!(gate, Gate::Check);
    assert!(matches!(reason, Some(Reason::Permission | Reason::Approval)), "{reason:?}");
    assert!(!over(&mut f), "the call counts again");
    f.send("hello");
    for _ in 0..3 {
        f.pass(SECOND);
    }
    assert!(f.writes().is_empty(), "nothing typed into the permission prompt");
    let now = f.now;
    for intent in [Intent::Slash, Intent::Override, Intent::Now, Intent::Draft] {
        assert!(blocked(f.tab(), now, intent).is_some(), "{intent:?}");
    }

    let mut f = resumed(RESUMED_INTERRUPTED);
    f.show(PLAIN_QUESTION);
    let (gate, reason) = f.pass(SECOND);
    assert_eq!(gate, Gate::Check);
    assert!(matches!(reason, Some(Reason::Question | Reason::QuestionTerminal)), "{reason:?}");
    f.send("hello");
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "nothing typed into the question");

    for (name, screen) in [("a menu", MENU_MODEL), ("the Recently blocked list", BLOCKED_ONE)] {
        // With its card, and with "Answer menus from the chat" off (no card: the terminal).
        for cards in [true, false] {
            let mut f = resumed(RESUMED_INTERRUPTED);
            f.app.config.chat.answer_menus = cards;
            f.show(screen);
            let (gate, reason) = f.pass(SECOND);
            // The Recently blocked list is held as a menu whether or not a card answers it.
            let expected = if cards || screen == BLOCKED_ONE { Reason::Menu } else { Reason::Tool };
            assert_eq!((gate, reason), (Gate::Check, Some(expected)), "{name}, cards {cards}");
            f.send("hello");
            f.pass(SECOND);
            assert!(f.writes().is_empty(), "{name}, cards {cards}: nothing typed into it");
            let now = f.now;
            for intent in [Intent::Slash, Intent::Override, Intent::Now, Intent::Draft] {
                assert!(blocked(f.tab(), now, intent).is_some(), "{name}, cards {cards}: {intent:?}");
            }
        }
    }
}

#[test]
fn a_prompt_a_question_or_a_menu_drops_what_the_idle_input_showed() {
    for (name, screen) in [
        ("a permission prompt", PERM_BASH),
        ("a question", PLAIN_QUESTION),
        ("a menu", MENU_MODEL),
        ("the Recently blocked list", BLOCKED_ONE),
    ] {
        for cards in [true, false] {
            let mut f = resumed(RESUMED_INTERRUPTED);
            f.app.config.chat.answer_menus = cards;
            f.show(screen);
            f.pass(SECOND / 10);
            assert_eq!(f.chat().call_over, None, "{name}, cards {cards}");
            // The input shows again: the call is pending until the input has read idle anew, and
            // a draft or a command waits for that rather than going at once.
            f.show(RESUMED_INTERRUPTED);
            assert_eq!(f.pass(QUIET / 2).0, Gate::Running, "{name}, cards {cards}");
            assert!(!over(&mut f), "{name}, cards {cards}");
            let now = f.now;
            assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(CHECK), "{name}, cards {cards}");
            assert!(blocked(f.tab(), now, Intent::Override).is_some(), "{name}, cards {cards}");
            assert_eq!(f.pass(QUIET), (Gate::Ready, None), "{name}, cards {cards}");
            assert_eq!(f.chat().call_over, Some(CALL), "{name}, cards {cards}");
        }
    }
}

#[test]
fn a_prompt_chat_cannot_read_under_an_earlier_prompts_echo_is_not_the_input() {
    // A permission prompt too tall for the terminal to show its footer, and the rewind list's
    // choices with the highlight on a numbered row: no card reads either, and the cursor
    // readers take the echoed prompt above (or the highlighted choice) for an input.
    for (name, screen) in [("a clipped permission prompt", PERM_FETCH_CLIPPED), ("rewind", REWIND_ACTIONS_CODE_DOWN)] {
        let shown = recorded(screen);
        assert!(screen::prompt(&shown).is_some() || screen::shows_some_input(&shown), "{name}: read as an input");
        assert!(!screen::at_input(&shown), "{name}: no input box");
        for cards in [true, false] {
            let mut f = resumed(RESUMED_INTERRUPTED);
            f.app.config.chat.answer_menus = cards;
            f.show(screen);
            let (gate, reason) = f.pass(SECOND);
            assert_eq!(gate, Gate::Check, "{name}, cards {cards}");
            assert!(reason.is_some(), "{name}, cards {cards}: Claude Code may be waiting");
            assert!(!over(&mut f), "{name}, cards {cards}: the call counts again");
            let now = f.now;
            for intent in INTENTS {
                assert!(blocked(f.tab(), now, intent).is_some(), "{name}, cards {cards}: {intent:?}");
            }
            // Neither a draft nor Send now on it (the explicit override) types into the prompt.
            f.send("hello");
            f.pass(SECOND);
            force(&mut f);
            for _ in 0..3 {
                f.pass(SECOND);
            }
            assert!(f.writes().is_empty(), "{name}, cards {cards}: nothing typed into it");
        }
    }
}

#[test]
fn a_pending_call_counts_again_where_the_screen_does_not_show_the_idle_input() {
    // A screen Chat cannot read in the input's place: the transcript's word counts again, and
    // Claude Code may be waiting.
    let unread = "cursor 3 0\n● Bash(mkdir probe)\n  ⎿  Waiting…\n\n Something Chat has no card for\n";
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.show(unread);
    assert_eq!(f.pass(SECOND), (Gate::Check, Some(Reason::Tool)));
    let now = f.now;
    assert!(blocked(f.tab(), now, Intent::Override).is_some());

    // A call that was never seen at an idle input: silent with no working line, it may wait.
    let mut f = cut_off();
    f.show(unread);
    f.pass(QUIET);
    assert_eq!(f.pass(SILENT), (Gate::Check, Some(Reason::Tool)));
    assert_eq!(f.chat().call_over, None);
}

#[test]
fn a_call_just_seen_holds_a_draft_and_a_command_until_the_idle_input_shows_it_over() {
    // The first look at a tab (one restored and never shown before): the idle input is ready,
    // but the call is not taken for over yet (one just written may still draw its prompt).
    let young = || {
        let mut f = cut_off();
        f.show(RESUMED_INTERRUPTED);
        assert_eq!(f.pass(SILENT), (Gate::Ready, None));
        assert_eq!(f.chat().call_over, None, "known for less than the quiet time");
        f
    };
    let mut f = young();
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(CHECK));
    assert_eq!(blocked(f.tab(), now, Intent::Slash), Some(NO_QUIET_PROMPT));
    // A draft is held, not pasted ahead of an Enter that would then be refused.
    let text = "line one\nline two\nline three";
    f.send(text);
    assert!(f.chat().queue.is_some() && f.chat().error.is_none() && f.writes().is_empty());
    f.pass(QUIET / 2);
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
    f.pass(QUIET);
    assert_eq!(f.chat().call_over, Some(CALL));
    assert_eq!(f.writes(), paste(text));
    assert!(f.chat().queue.is_none() && f.chat().error.is_none());
    f.show(PLAIN_PASTED_LINES);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // One line too: it does not go while the call may still draw its prompt.
    let mut f = young();
    f.send("resume");
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
    f.pass(QUIET);
    assert_eq!(f.writes(), message("resume"));

    // A command waits the same moment and runs by itself.
    let mut f = young();
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/permissions", false);
    assert!(f.chat().staging.command.is_some() && f.chat().error.is_none() && f.writes().is_empty());
    f.pass(QUIET);
    assert_eq!(f.writes(), [b"/permissions".to_vec()]);
    assert!(f.chat().staging.command.is_none() && f.chat().error.is_none());

    // The call draws its prompt after all: the draft stays held and nothing reaches the prompt.
    let mut f = young();
    f.send("resume");
    f.show(PERM_BASH);
    for _ in 0..3 {
        f.pass(SECOND);
    }
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
}

#[test]
fn another_call_another_transcript_or_a_followed_session_drops_what_the_idle_input_showed() {
    // Another call: not the one seen over, and known only since the tick that read it.
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.tab().pane.as_mut().unwrap().model.chat.pending = Some(CALL + 50);
    f.pass(QUIET / 2);
    let now = f.now;
    assert_eq!(f.chat().call_over, None, "another call is not the one seen over");
    assert_eq!(f.chat().pending, Some((CALL + 50, now)));
    assert!(!over(&mut f));
    f.pass(QUIET / 2);
    assert_eq!(f.chat().call_over, None, "known for less than the quiet time");
    f.pass(QUIET);
    assert_eq!(f.chat().call_over, Some(CALL + 50), "still idle once it has been known that long");

    // The call gets its result (Claude Code writes it with the next prompt): nothing is noted.
    let mut f = resumed(RESUMED_INTERRUPTED);
    {
        let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
        (info.prompt, info.latest, info.pending) = (Some(CALL + 200), Some((CALL + 200, ChatPhase::Active)), None);
    }
    f.pass(SECOND / 10);
    assert_eq!((f.chat().call_over, f.chat().pending), (None, None));

    // Another transcript's offsets are not the same calls, though the numbers are.
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.tab().pane.as_mut().unwrap().model.chat.generation = 7;
    f.pass(SECOND / 10);
    let now = f.now;
    assert_eq!(f.chat().call_over, None);
    assert_eq!(f.chat().pending, Some((CALL, now)), "read anew");

    // The tab follows another session of the same process.
    let mut f = resumed(RESUMED_INTERRUPTED);
    let info = f.tab().pane.as_ref().unwrap().model.chat.clone();
    f.chat().followed(&info, 0);
    assert_eq!((f.chat().call_over, f.chat().pending), (None, None));
    assert!(!over(&mut f));
}

#[test]
fn a_call_seen_over_does_not_hold_the_shell_manager_or_a_rename_notice() {
    // A turn that ended with a call whose result was never written: the transcript's newest
    // record is the end of the turn, and the call still reads as pending.
    let orphan = || {
        let mut f = cut_off();
        f.tab().pane.as_mut().unwrap().model.chat.latest = Some((CALL + 10, ChatPhase::EndTurn));
        f.show(RESUMED_INTERRUPTED);
        f.pass(QUIET);
        f
    };
    let holds = |f: &mut Live| {
        let tab = f.tab();
        let pane = tab.pane.as_ref().unwrap();
        crate::view::shells::turn_holds(&pane.chat, &pane.model.chat, &tab.term.screen, &tab.program_title)
    };
    let notice = |f: &mut Live| {
        let now = f.now;
        let tab = f.tab();
        tab.cli_rename_status = Some("A notice");
        tab.cli_rename_notice_floor = Some((0, CALL + 5, now + SECOND * 30));
    };

    // Not yet seen over: it holds both.
    let mut f = orphan();
    assert_eq!(f.chat().call_over, None);
    notice(&mut f);
    assert!(holds(&mut f) && !f.tab().expire_rename_notice());
    // Seen over at the idle input: neither.
    f.pass(QUIET);
    assert_eq!(f.chat().call_over, Some(CALL));
    assert!(!holds(&mut f));
    notice(&mut f);
    assert!(f.tab().expire_rename_notice() && f.tab().cli_rename_status.is_none());
    // A prompt in the input's place: the call counts again.
    f.show(PERM_BASH);
    notice(&mut f);
    assert!(holds(&mut f) && !f.tab().expire_rename_notice());

    // A turn the transcript shows running holds the shell manager whatever the call: the report's
    // transcript ends with the call itself.
    let mut f = resumed(RESUMED_INTERRUPTED);
    assert!(holds(&mut f));
}
