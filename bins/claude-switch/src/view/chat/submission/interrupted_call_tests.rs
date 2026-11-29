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
    BLOCKED_ONE, MENU_MODEL, PERM_BASH, PLAIN_INTERRUPTED, PLAIN_PASTED_LINES, PLAIN_QUESTION, PLAIN_TYPED,
    RESUMED_INTERRUPTED, WORKING_TOOL, recorded,
};
use crate::view::chat::terminal_card;

const SECOND: Duration = Duration::from_secs(1);
/// The report's transcript: its newest record is the call, with no result and no prompt in view.
const CALL: u64 = 1_320_252;
/// How long the report's screen had been silent.
const SILENT: Duration = Duration::from_millis(5_375);

/// The report's transcript tail, read when the tab opened.
fn cut_off() -> Live {
    let mut f = Live::new();
    let now = f.now;
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.chat.prompt = None;
    pane.model.chat.latest = Some((CALL, ChatPhase::Active));
    pane.model.chat.pending = Some(CALL);
    pane.chat.pending = Some((CALL, now));
    f
}

/// The report's state: the resumed session's screen, silent for as long as the report says.
fn resumed(screen: &str) -> Live {
    let mut f = cut_off();
    f.show(screen);
    assert_eq!(f.pass(SILENT), (Gate::Ready, None), "the idle input is ready");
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

#[test]
fn the_reports_screen_reads_as_an_idle_input_after_an_interruption() {
    let screen = recorded(RESUMED_INTERRUPTED);
    assert_eq!(screen::prompt(&screen).as_deref(), Some(""));
    assert!(screen::interrupted(&screen) && screen::at_input(&screen));
    assert!(!screen::working(&screen) && !screen::menu(&screen));
    assert!(!crate::attention::screen_permission_prompt(&screen));
}

#[test]
fn a_call_cut_off_before_its_result_does_not_stop_chat_at_the_idle_input() {
    // The report's resumed session, and an Esc whose result is not written yet.
    for screen in [RESUMED_INTERRUPTED, PLAIN_INTERRUPTED] {
        let mut f = resumed(screen);
        assert_eq!(f.chat().call_over, Some(CALL));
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
fn several_lines_and_a_command_go_at_the_idle_input_of_a_cut_off_call() {
    let mut f = resumed(RESUMED_INTERRUPTED);
    let text = "line one\nline two\nline three";
    f.send(text);
    assert_eq!(f.writes(), [format!("\x1b[200~{}\x1b[201~", text.replace('\n', "\r")).into_bytes()]);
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
    for intent in [Intent::Slash, Intent::Override, Intent::Interrupted, Intent::Draft] {
        assert_eq!(blocked(f.tab(), now, intent), None, "{intent:?}");
    }
    // Text typed in the terminal holds a draft back as at any idle input: no question.
    f.show(PLAIN_TYPED);
    assert_eq!(f.pass(SECOND), (Gate::Check, None));
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(INPUT_HAS_TEXT));
}

#[test]
fn a_permission_prompt_a_question_or_a_menu_still_stops_chat_after_the_call_was_seen_over() {
    // Even for the very call the idle input showed to be over: the screen's prompt wins.
    let mut f = resumed(RESUMED_INTERRUPTED);
    f.show(PERM_BASH);
    let (gate, reason) = f.pass(SECOND);
    assert_eq!(gate, Gate::Check);
    assert!(matches!(reason, Some(Reason::Permission | Reason::Approval)), "{reason:?}");
    let tab = f.tab();
    let pane = tab.pane.as_ref().unwrap();
    assert!(!pane.chat.call_is_over(&pane.model.chat, &tab.term.screen), "the call counts again");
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
            let expected = if cards { Reason::Menu } else { Reason::Tool };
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
    assert_eq!(f.pass(SILENT), (Gate::Check, Some(Reason::Tool)));
    assert_eq!(f.chat().call_over, None);

    // A call just written may still draw its permission prompt: the idle input is ready for the
    // moment (as before), but the call is not taken for over.
    let mut f = cut_off();
    f.show(RESUMED_INTERRUPTED);
    f.pass(SILENT);
    let now = f.now;
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.chat.pending = Some(CALL + 50);
    pane.chat.observe(&pane.model.chat.clone(), now);
    assert_eq!(pane.chat.call_over, None, "another call is not the one seen over");
    assert_eq!(pane.chat.pending, Some((CALL + 50, now)));
    f.pass(QUIET / 2);
    assert_eq!(f.chat().call_over, None, "known for less than the quiet time");
    f.pass(QUIET);
    assert_eq!(f.chat().call_over, Some(CALL + 50), "still idle once it has been known that long");

    // Another transcript's offsets are not the same calls.
    let mut info = f.tab().pane.as_ref().unwrap().model.chat.clone();
    info.generation = 7;
    let now = f.now;
    f.chat().observe(&info, now);
    assert_eq!(f.chat().call_over, None);
}
