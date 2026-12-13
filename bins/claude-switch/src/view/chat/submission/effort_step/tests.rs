use super::*;
use crate::view::chat::question::screens::EffortPanel;
use crate::view::chat::question::screens::recorded::{
    EFFORT_PANEL_HIGH, EFFORT_PANEL_MEDIUM, EFFORT_PANEL_XHIGH, EFFORT_SESSION_SET, EFFORT_ULTRACODE_ON,
    EFFORT_ULTRACODE_PANEL, MENU_EFFORT, PLAIN_IDLE as PLAIN_NO_PANEL, recorded,
};

#[test]
fn the_panel_reads_where_its_marker_is_and_whether_it_offers_this_session_only() {
    let read = |fixture| effort_panel(&recorded(fixture));
    assert_eq!(read(EFFORT_PANEL_MEDIUM), Some(EffortPanel { at: 1, session_key: true }));
    assert_eq!(read(EFFORT_PANEL_HIGH), Some(EffortPanel { at: 2, session_key: true }));
    assert_eq!(read(EFFORT_PANEL_XHIGH), Some(EffortPanel { at: 3, session_key: true }));
    assert_eq!(read(MENU_EFFORT), Some(EffortPanel { at: 1, session_key: true }), "2.1.332's panel");
    // Ultracode toggled in the panel: Enter is "this session only" then, and `s` is not offered.
    assert_eq!(read(EFFORT_ULTRACODE_PANEL).map(|p| p.session_key), Some(false));
    assert_eq!(read(EFFORT_ULTRACODE_ON), None, "no panel");
    assert_eq!(read(EFFORT_SESSION_SET), None, "closed, its reply above the input");
}

#[test]
fn levels_from_the_box_and_claude_codes_replies_to_s() {
    assert_eq!(level_line("/effort high"), Some("high"));
    assert_eq!(level_line(" /effort XHigh "), Some("xhigh"));
    // Claude Code reads the name in any case and the words split on any whitespace.
    assert_eq!(level_line("/EFFORT\thigh"), Some("high"));
    assert_eq!(level_line("/Effort \u{a0}max\n"), Some("max"));
    for other in ["/effort", "/effort ultracode", "/effort auto", "/efforts high", "/effort high now"] {
        assert_eq!(level_line(other), None, "{other}");
    }
    let set = "Set effort level to high (this session only): Comprehensive implementation with extensive";
    assert!(confirms(set, "high"));
    assert!(!confirms(set, "xhigh") && !confirms(&set.replace("high", "xhigh"), "high"));
    assert!(!confirms("Set effort level to high (saved as your default for new sessions): x", "high"));
    assert!(confirms("Kept effort level as medium", "medium"));
}

/// A step whose `/effort` was typed and entered: the panel is waited for.
fn step(level: usize, now: Instant) -> EffortStep {
    EffortStep { level, stage: Stage::Opening, due: now + OPEN_WAIT, presses: 0, pressed: None, baseline: Vec::new() }
}

fn right(tab: &Tab) -> Vec<u8> {
    arrow(true, &tab.term.screen)
}

fn writes(tab: &mut Tab) -> Vec<Vec<u8>> {
    std::mem::take(&mut tab.pane.as_mut().unwrap().chat.writes)
}

#[test]
fn a_level_is_set_one_press_at_a_time_then_s_and_confirmed_by_claude_codes_reply() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    writes(tab);
    tab.term.screen = recorded(EFFORT_PANEL_MEDIUM);
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [right(tab)]);
    assert!(!advance(tab, now, true), "not again before the marker moved");
    assert!(writes(tab).is_empty());
    tab.term.screen = recorded(EFFORT_PANEL_HIGH);
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [SESSION.to_vec()], "at the level: this session only");
    assert!(tab.pane.as_ref().unwrap().chat.locked(), "the box waits meanwhile");
    tab.term.screen = recorded(EFFORT_SESSION_SET);
    assert!(advance(tab, now, true));
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.effort_step.is_none() && chat.error.is_none());
    assert_eq!(chat.cli_report.effort, Some("high"));
    // Down is Left.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(1, now));
    tab.term.screen = recorded(EFFORT_PANEL_XHIGH);
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [arrow(false, &tab.term.screen)]);
}

#[test]
fn a_panel_that_does_not_follow_is_closed_with_esc_and_nothing_is_applied() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    // The marker does not move in time.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(3, now));
    tab.term.screen = recorded(EFFORT_PANEL_MEDIUM);
    advance(tab, now, true);
    writes(tab);
    assert!(advance(tab, now + STEP_WAIT, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.effort_step.is_none());
    assert_eq!(chat.error, Some(NOT_MOVED));
    // No `s` offered: closed at once, never Enter (which would save the default).
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(EFFORT_ULTRACODE_PANEL);
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(NO_SESSION_KEY));
    // No panel at all, nor anything like one: nothing is pressed, and the notice says what is true.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(EFFORT_ULTRACODE_ON);
    assert!(!advance(tab, now, true));
    assert!(advance(tab, now + OPEN_WAIT, true));
    assert!(writes(tab).is_empty());
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE));
    // Something with the panel's footer Chat cannot read: closed with Esc.
    let rule = "─".repeat(100);
    let odd = format!(
        "cursor 5 2
{rule}
  Effort

  ←→ ▲ a slider drawn otherwise

  ←/→ to adjust · s to use this session only · Enter to save · Esc to cancel"
    );
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(&odd);
    assert!(advance(tab, now + OPEN_WAIT, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE_CLOSED));
    // No key may go (the window takes no writes): the panel is not left open, its Esc waits.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(3, now));
    tab.term.screen = recorded(EFFORT_ULTRACODE_PANEL);
    advance(tab, now, false);
    assert!(writes(tab).is_empty());
    assert!(tab.pane.as_ref().unwrap().chat.effort_step.is_some(), "closing");
    assert!(!advance(tab, now, false), "still no key may go");
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(NO_SESSION_KEY));
    // No reply after `s`.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(EFFORT_PANEL_HIGH);
    advance(tab, now, true);
    tab.term.screen = recorded(EFFORT_ULTRACODE_ON);
    assert!(advance(tab, now + STEP_WAIT, true));
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(NOT_CONFIRMED));
}

#[test]
fn an_effort_chosen_while_the_prompt_settles_types_effort_once_it_is_quiet() {
    // Review of 2026-12-02: the gate parked `/effort` for the settling prompt, the step's own lock
    // then refused it, and the step ended with no panel.
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    assert_eq!(f.chat().error, None);
    assert!(f.writes().is_empty(), "the prompt was just drawn: held");
    f.pass(std::time::Duration::from_secs(1));
    assert_eq!(f.writes(), [b"/effort".to_vec()], "{:?}", f.chat().error);
    assert_eq!(f.chat().error, None);
    let rule = "─".repeat(100);
    f.show(&format!(
        "cursor 1 9
{rule}
❯ /effort
{rule}
  ⏸ manual mode on"
    ));
    f.pass(std::time::Duration::from_secs(1));
    assert!(f.writes().iter().any(|w| w == b"\r"), "entered once the input line shows it");
    f.show(EFFORT_PANEL_MEDIUM);
    f.pass(std::time::Duration::from_secs(1));
    let screen = f.tab().term.screen.clone();
    assert_eq!(f.writes(), [arrow(true, &screen)]);
    assert_eq!(f.chat().error, None);
}

#[test]
fn an_effort_chosen_right_after_a_model_waits_for_the_models_command() {
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let second = std::time::Duration::from_secs(1);
    let rule = "─".repeat(100);
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(second);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/model sonnet", false);
    assert_eq!(f.writes(), [b"/model sonnet".to_vec()]);
    AppState::chat_effort(f.tab(), now, "high", false);
    assert_eq!(f.chat().error, None, "not refused: it waits");
    f.show(&format!(
        "cursor 1 15
{rule}
❯ /model sonnet
{rule}
  ⏸ manual mode on"
    ));
    f.pass(second);
    let written = f.writes();
    assert!(written.iter().any(|w| w == b"\r"), "{written:?}");
    assert!(!written.iter().any(|w| w == b"/effort"), "not before the model's command is through");
    f.show(&format!(
        "cursor 3 2
❯ /model sonnet
  ⎿  Set model to Sonnet 5.5 (this session only)
{rule}
❯ 
{rule}
  ⏸ manual mode on"
    ));
    let mut written = Vec::new();
    for _ in 0..6 {
        f.pass(second);
        written.extend(f.writes());
    }
    let now = f.now;
    let blocked = super::super::blocked(f.tab(), now, super::super::Intent::Slash);
    let waiting = f.chat().waiting();
    assert!(written.iter().any(|w| w == b"/effort"), "{written:?} {:?} {blocked:?} {waiting:?}", f.chat().error);
}

#[test]
fn the_effort_menu_and_a_level_from_the_box_open_the_panel_never_type_the_level() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    tab.pane.as_mut().unwrap().chat.last_output = Some(now - crate::view::chat::QUIET);
    writes(tab);
    AppState::chat_effort(tab, now, "high", false);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.effort_step.is_some(), "{:?}", chat.error);
    let written = writes(tab);
    assert!(written.iter().any(|w| w == b"/effort"), "{written:?}");
    assert!(!written.iter().any(|w| String::from_utf8_lossy(w).contains("high")), "the level is never typed");
}

#[test]
fn a_queued_effort_that_never_finds_a_free_prompt_says_why_and_types_nothing() {
    use crate::view::chat::question::screens::recorded::PLAIN_TYPED;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_TYPED);
    f.pass(std::time::Duration::from_secs(1));
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "low", false);
    f.pass(QUEUE_WAIT + std::time::Duration::from_secs(1));
    assert!(f.writes().is_empty());
    assert!(f.chat().effort_step.is_none());
    assert!(f.chat().error.is_some(), "the gate's reason");
}

#[test]
fn send_anyway_or_send_now_never_pastes_an_effort_level() {
    // Review of 2026-12-02: Override pasted `/effort <level>` as a message, which Claude Code would
    // run and save as the account's default.
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(std::time::Duration::from_secs(1));
    let now = f.now;
    f.chat().editor.set("/Effort\tHIGH".into());
    AppState::chat_send(f.tab(), now, true);
    assert_eq!(f.writes(), [b"/effort".to_vec()], "only the panel command");
    assert!(f.chat().effort_step.is_some(), "the panel's way instead");
    assert!(f.chat().editor.text.is_empty(), "taken from the box");
}

#[test]
fn a_model_picked_just_before_goes_first_and_the_effort_after_it() {
    // Third review of 2026-12-02: the gate's own parked `/model` was refused by the queued step's
    // lock and its error cleared by the effort's success, a model change lost without a word.
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let second = std::time::Duration::from_secs(1);
    let rule = "─".repeat(100);
    let mut f = Live::new();
    f.show(PLAIN_IDLE); // A turn just ended: the prompt is settling.
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/model sonnet", false);
    assert!(f.writes().is_empty(), "parked by the gate for the settling prompt");
    AppState::chat_effort(f.tab(), now, "high", false);
    assert_eq!(f.chat().error, None);
    f.pass(second);
    assert_eq!(f.writes(), [b"/model sonnet".to_vec()], "the model goes first: {:?}", f.chat().error);
    assert_eq!(f.chat().error, None);
    f.show(&format!("cursor 1 15\n{rule}\n❯ /model sonnet\n{rule}\n  ⏸ manual mode on"));
    f.pass(second);
    let written = f.writes();
    assert!(written.iter().any(|w| w == b"\r") && !written.iter().any(|w| w == b"/effort"), "{written:?}");
    f.show(&format!(
        "cursor 3 2\n❯ /model sonnet\n  ⎿  Set model to Sonnet 5.5 (this session only)\n{rule}\n❯ \n{rule}\n  ⏸ manual mode on"
    ));
    let mut written = Vec::new();
    for _ in 0..6 {
        f.pass(second);
        written.extend(f.writes());
    }
    assert!(written.iter().any(|w| w == b"/effort"), "then the effort: {written:?} {:?}", f.chat().error);
    assert_eq!(f.chat().cli_report.model.as_deref(), Some("Sonnet 5.5"), "the model change was read, not lost");
}

#[test]
fn a_queued_message_goes_at_its_time_and_the_effort_after_it_never_failing_meanwhile() {
    use crate::view::chat::ChatPhase;
    use crate::view::chat::tests::{running, send_held};
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    running(tab, now);
    send_held(tab, now);
    assert!(tab.pane.as_ref().unwrap().chat.queue.is_some());
    writes(tab);
    AppState::chat_effort(tab, now, "high", false);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.queue.is_some() && chat.editor.text == "next", "the queued draft is left alone");
    // A long turn: the step waits behind the queue, no deadline runs out.
    let later = now + QUEUE_WAIT * 3;
    assert!(!AppState::advance_submission(tab, later, true));
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(!chat.outbox.is_empty() && chat.error.is_none(), "{:?}", chat.error);
    assert!(writes(tab).is_empty());
    // The turn ends: the message goes first.
    tab.pane.as_mut().unwrap().model.chat.latest = Some((120, ChatPhase::EndTurn));
    AppState::advance_submission(tab, later, true);
    let first = writes(tab);
    assert!(first.iter().any(|w| w == b"\r"), "the queued message went: {first:?}");
    assert!(!first.iter().any(|w| w == b"/effort"), "not before it");
    assert!(tab.pane.as_ref().unwrap().chat.queue.is_none());
    // Then the effort, once nothing else of the chat goes: the message's own turn over, as the
    // window's tick reads the gate (`advance_submission` alone does not).
    {
        let pane = tab.pane.as_mut().unwrap();
        pane.model.chat.prompt = Some(130);
        pane.model.chat.latest = Some((140, ChatPhase::EndTurn));
        pane.chat.last_gate = Some(crate::view::chat::Gate::Ready);
    }
    let mut then = Vec::new();
    for n in 1..6 {
        let at = later + std::time::Duration::from_secs(n);
        tab.pane.as_mut().unwrap().chat.last_output = Some(at - crate::view::chat::QUIET);
        AppState::advance_submission(tab, at, true);
        then.extend(writes(tab));
    }
    assert!(then.iter().any(|w| w == b"/effort"), "{then:?} {:?}", tab.pane.as_ref().unwrap().chat.error);
}

#[test]
fn a_queued_step_leaves_the_box_free_and_someone_elses_notice_in_place() {
    use crate::view::chat::question::screens::recorded::PLAIN_TYPED;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_TYPED); // Text on Claude Code's input: no command can go yet.
    f.pass(std::time::Duration::from_secs(1));
    f.chat().error = Some("Claude Code did not report a model change. Check the terminal.");
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    assert!(!f.chat().locked() && f.chat().waiting().is_none(), "the box takes typing");
    assert_eq!(f.chat().error, Some("Claude Code did not report a model change. Check the terminal."));
    f.chat().editor.insert("still typing");
    assert_eq!(f.chat().editor.text, "still typing");
}

#[test]
fn a_level_line_with_attachments_or_in_shell_mode_and_a_default_saving_word_never_go_as_text() {
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(std::time::Duration::from_secs(1));
    let now = f.now;
    // Attachments: refused as Send refuses them, nothing typed, the draft kept.
    f.chat().chips.push(crate::view::chat::Chip::Path("C:/notes.md".into()));
    f.chat().editor.set("/effort high".into());
    AppState::chat_send(f.tab(), now, true);
    assert!(f.writes().is_empty() && f.chat().effort_step.is_none());
    assert!(f.chat().error.is_some_and(|e| e.contains("attachment")), "{:?}", f.chat().error);
    assert_eq!(f.chat().editor.text, "/effort high");
    f.chat().chips.clear();
    // `/effort auto`, or any word the panel has no level for: it would save the default.
    for line in ["/effort auto", "/Effort  medium-ish"] {
        f.chat().error = None;
        f.chat().editor.set(line.into());
        AppState::chat_send(f.tab(), now, true);
        assert_eq!(f.chat().error, Some(SAVES_DEFAULT), "{line}");
        assert!(f.writes().is_empty());
        assert!(AppState::prepare_slash(f.tab(), now, line, true).is_none());
        assert_eq!(f.chat().error, Some(SAVES_DEFAULT));
        assert!(f.writes().is_empty() && f.chat().effort_step.is_none());
    }
    // Claude Code's own session switches are no default.
    assert!(
        !saves_default("/effort ultracode") && !saves_default("/effort ultracode off") && !saves_default("/effort")
    );
    // Shell mode: a shell line, never the panel's way.
    f.chat().error = None;
    f.chat().shell_mode = true;
    f.chat().editor.set("/effort high".into());
    AppState::chat_send(f.tab(), now, true);
    assert!(f.chat().effort_step.is_none());
}

#[test]
fn an_esc_the_screen_refuses_says_to_press_it_in_the_terminal() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    // The panel's frame on the alternate screen: Chat writes no key there.
    let rule = "─".repeat(100);
    let odd = format!(
        "cursor 4 2\n@modes paste alt\n{rule}\n  Effort\n\n  ←/→ to adjust · s to use this session only · Enter to save · Esc to cancel"
    );
    tab.term.screen = recorded(&odd);
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    writes(tab);
    assert!(advance(tab, now + OPEN_WAIT, true));
    assert!(writes(tab).is_empty());
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(ESC_REFUSED));
}

#[test]
fn effort_then_message_during_a_turn_run_in_order_even_after_switching_tabs() {
    use crate::view::chat::question::screens::recorded::{PLAIN_IDLE, WORKING_TOOL};
    use crate::view::chat::submission::ready_tests::Live;
    let second = Duration::from_secs(1);
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(second);
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    f.send("use the new effort");
    assert!(f.writes().is_empty());
    assert!(f.chat().editor.text.is_empty());
    assert!(AppState::has_chat_work(f.tab()));
    f.app.tabs.active = None;
    f.show(PLAIN_IDLE);
    f.pass(second);
    assert_eq!(f.writes(), [b"/effort".to_vec()]);
    let rule = "─".repeat(100);
    f.show(&format!("cursor 1 9\n{rule}\n❯ /effort\n{rule}\n  ⏸ manual mode on"));
    f.pass(second);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.show(EFFORT_PANEL_HIGH);
    f.pass(second);
    assert_eq!(f.writes(), [SESSION.to_vec()]);
    assert_ne!(f.chat().cli_report.effort, Some("high"));
    f.show(EFFORT_SESSION_SET);
    f.pass(second);
    assert_eq!(f.chat().cli_report.effort, Some("high"));
    for _ in 0..3 {
        f.pass(second);
    }
    assert_eq!(f.writes(), [b"\x1b[200~use the new effort\x1b[201~".to_vec(), b"\r".to_vec()]);
}

#[test]
fn the_effort_waits_for_typing_and_keeps_the_next_key_during_echo_and_in_the_panel() {
    use crate::view::chat::goal::TYPING_HOLD;
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    use mdshared_ui::keys::Mods;
    let second = Duration::from_secs(1);
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(second);
    let now = f.now;
    f.chat().editor.set("draft".into());
    AppState::chat_effort(f.tab(), now, "high", false);
    f.pass(QUEUE_WAIT * 2);
    assert!(f.writes().is_empty());
    let now = f.now;
    f.chat().editor.set(String::new());
    f.chat().typed_at = Some(now);
    f.chat().commands.open = true;
    f.pass(TYPING_HOLD - second);
    assert!(f.writes().is_empty());
    f.pass(second);
    assert_eq!(f.writes(), [b"/effort".to_vec()]);
    assert!(f.chat().commands.open);
    let type_key = |f: &mut Live, text: &str| {
        let pane = f.tab().pane.as_mut().unwrap();
        assert!(pane.chat.editor_key(&pane.model, None, Mods::default(), Some(text)));
    };
    type_key(&mut f, "a");
    let rule = "─".repeat(100);
    f.show(&format!("cursor 1 9\n{rule}\n❯ /effort\n{rule}\n  ⏸ manual mode on"));
    f.pass(second);
    f.show(EFFORT_PANEL_HIGH);
    f.pass(second);
    assert!(f.chat().question.menu.is_none(), "no panel card takes the composer's keys");
    type_key(&mut f, "b");
    f.show(EFFORT_SESSION_SET);
    f.pass(second);
    assert_eq!(f.chat().editor.text, "ab");
    assert_eq!(f.writes(), [b"\r".to_vec(), SESSION.to_vec()]);
}

#[test]
fn a_picker_choice_with_attachments_is_shown_and_cancelled_without_touching_the_draft() {
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    let now = f.now;
    f.chat().chips.push(crate::view::chat::Chip::Path("C:/notes.md".into()));
    f.chat().commands.open = true;
    AppState::prepare_slash(f.tab(), now, "/effort high", false);
    assert!(f.chat().commands.open && f.chat().error.is_none());
    let bubbles = f.chat().queued_shown().pending;
    let [(id, label, true)] = &bubbles[..] else { panic!("{bubbles:?}") };
    assert_eq!(label, "Effort: high (this session)");
    f.chat().outbox.cancel(*id);
    assert!(!AppState::has_chat_work(f.tab()));
    assert_eq!(f.chat().chips.len(), 1);
    f.chat().chips.clear();
    f.pass(QUEUE_WAIT * 2);
    assert!(f.writes().is_empty());
}

#[test]
fn progress_precedes_a_refusal_and_its_retry_survives_the_panel_command() {
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::{Intent, ready_tests::Live};
    let second = Duration::from_secs(1);
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(second);
    f.chat().refused("An earlier send was refused", Some(Intent::Draft));
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    assert_eq!(f.chat().retry, Some(Intent::Draft));
    assert!(f.chat().notice(&Default::default()).unwrap().starts_with("Setting the effort"));
    let rule = "─".repeat(100);
    f.show(&format!("cursor 1 9\n{rule}\n❯ /effort\n{rule}\n  ⏸ manual mode on"));
    f.pass(second);
    assert_eq!(f.chat().retry, Some(Intent::Draft), "the Enter kept the retry too");
    f.show(EFFORT_PANEL_HIGH);
    f.pass(second);
    f.show(EFFORT_SESSION_SET);
    for _ in 0..4 {
        f.pass(second);
    }
    assert_eq!((f.chat().error, f.chat().retry), (None, None));

    f.chat().editor.set("/effort high".into());
    f.chat().refused(NO_ATTACHMENTS, None);
    let now = f.now;
    AppState::prepare_slash(f.tab(), now, "/effort high", true);
    assert_eq!(f.chat().error, None, "Enter retires the line's own earlier refusal");
}

#[test]
fn following_an_owned_command_does_not_use_up_the_efforts_gate_deadline() {
    use crate::view::chat::question::screens::recorded::{PLAIN_IDLE, PLAIN_TYPED};
    use crate::view::chat::submission::{owned_entered, ready_tests::Live};
    let mut f = Live::new();
    f.show(PLAIN_TYPED);
    let now = f.now;
    owned_entered(f.tab(), now, "/model sonnet");
    AppState::chat_effort(f.tab(), now, "high", false);
    f.pass(QUEUE_WAIT * 3);
    assert!(f.writes().is_empty() && !f.chat().outbox.is_empty());
    assert_eq!(f.chat().error, None);
    f.show(PLAIN_IDLE);
    for _ in 0..3 {
        f.pass(Duration::from_secs(1));
    }
    assert_eq!(f.writes(), [b"/effort".to_vec()]);
}

#[test]
fn commands_from_the_picker_and_box_and_a_typed_level_wait_behind_the_open_panel() {
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    let now = f.now;
    f.chat().effort_step = Some(step(2, now));
    f.show(EFFORT_PANEL_HIGH);
    AppState::prepare_slash(f.tab(), now, "/model sonnet", false);
    assert_eq!(f.chat().error, None);
    f.chat().editor.set("/context".into());
    AppState::prepare_slash(f.tab(), now, "/context", true);
    assert_eq!(f.chat().error, None);
    assert!(f.chat().editor.text.is_empty());
    f.send("/effort medium");
    assert!(f.chat().editor.text.is_empty());
    let labels: Vec<_> = f.chat().outbox.bubbles().into_iter().map(|(_, text, _)| text).collect();
    assert_eq!(labels, ["/model sonnet", "Draft: /context", "Effort: medium (this session)"]);
    assert!(f.writes().is_empty());
    f.pass(Duration::from_secs(1));
    assert_eq!(f.writes(), [SESSION.to_vec()]);
    f.show(EFFORT_SESSION_SET);
    for _ in 0..3 {
        f.pass(Duration::from_secs(1));
    }
    assert_eq!(f.writes(), [b"/model sonnet".to_vec()]);
}

#[test]
fn interruption_returns_drafts_and_menu_commands_apart_and_leaves_the_box_alone() {
    use crate::view::chat::{Chip, submission::ready_tests::Live};
    let mut f = Live::new();
    let now = f.now;
    f.chat().editor.set("first".into());
    AppState::chat_effort(f.tab(), now, "high", false);
    f.chat().chips.push(Chip::Path("first.md".into()));
    AppState::chat_send(f.tab(), now, false);
    AppState::prepare_slash(f.tab(), now, "/model sonnet", false);
    f.chat().shell_mode = true;
    f.send("pwd");
    f.chat().editor.set("still typing".into());
    f.chat().chips.push(Chip::Path("last.md".into()));

    f.chat().interrupt_layout();
    // Review D4: the box's own draft is left as it was, and nothing is joined into one text (a
    // command joined to a draft would go as one slash line): each waits apart, unsent.
    assert_eq!(f.chat().editor.text, "still typing");
    assert_eq!(f.chat().chips, [Chip::Path("last.md".into())]);
    assert!(!f.chat().shell_mode);
    let unsent: Vec<_> = f.chat().outbox.bubbles().into_iter().map(|(_, label, _)| label).collect();
    assert_eq!(unsent, ["Unsent draft: first", "Unsent draft: /model sonnet", "Unsent draft: pwd"]);
    assert!(!f.chat().submission_pending(), "none of them is on its way");
    // A relaunch (waking from sleep) and the saved tabs keep them too, apart (review of D4).
    let saved = f.chat().draft().expect("kept with the box");
    assert_eq!((saved.text.as_str(), saved.unsent.len()), ("still typing", 3));
    assert_eq!(saved.unsent[0].files, [std::path::PathBuf::from("first.md")]);
    assert!(saved.unsent[2].shell);
    let mut fresh = crate::view::chat::Chat::default();
    assert!(fresh.restore_draft(saved));
    let woken: Vec<_> = fresh.outbox.bubbles().into_iter().map(|(_, label, _)| label).collect();
    assert_eq!((fresh.editor.text.as_str(), &woken), ("still typing", &unsent));
    // Each comes into the box once it is empty, with its own attachments and shell mode.
    let next = |f: &mut Live| {
        f.chat().editor.set(String::new());
        f.chat().chips.clear();
        f.chat().shell_mode = false;
        f.pass(std::time::Duration::from_secs(1));
        (f.chat().editor.text.clone(), std::mem::take(&mut f.chat().chips), f.chat().shell_mode)
    };
    assert_eq!(next(&mut f), ("first".into(), vec![Chip::Path("first.md".into())], false));
    assert_eq!(next(&mut f), ("/model sonnet".into(), vec![], false));
    assert_eq!(next(&mut f), ("pwd".into(), vec![], true));
    assert!(f.chat().outbox.is_empty());
    assert!(f.writes().is_empty());
}

/// Review D3: a draft sent with Send anyway or Send now while an effort was ahead waits in the
/// queue; released later, it goes through the ordinary send's checks for the screen then, not the
/// override judged on the screen it was sent from.
#[test]
fn a_draft_forced_behind_an_effort_is_released_with_the_checks_for_the_screen_then() {
    use crate::view::chat::submission::{Intent, ready_tests::Live};
    let mut f = Live::new();
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    f.chat().editor.set("go anyway".into());
    AppState::chat_send(f.tab(), now, true);
    let bubbles = f.chat().outbox.bubbles();
    let [(effort, _, true), (_, draft, true)] = &bubbles[..] else { panic!("{bubbles:?}") };
    assert_eq!(draft, "Draft: go anyway");
    f.chat().outbox.cancel(*effort);
    assert!(super::super::order::advance(f.tab(), now, true), "released");
    let intent = f.chat().queue.as_ref().map(|queue| queue.intent);
    assert!(intent == Some(Intent::Draft), "an ordinary send's checks, not the override");
}

fn idle_with_cancelled_draft() -> crate::view::chat::submission::ready_tests::Live {
    use crate::view::chat::question::screens::recorded::PLAIN_IDLE;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(Duration::from_secs(1));
    let now = f.now;
    f.chat().editor.set("keep me".into());
    AppState::chat_effort(f.tab(), now, "high", false);
    AppState::chat_send(f.tab(), now, false);
    for (id, _, _) in f.chat().outbox.bubbles() {
        f.chat().outbox.cancel(id);
    }
    assert!(!f.chat().outbox.is_empty() && !f.chat().submission_pending());
    f
}

#[test]
fn a_cancelled_draft_waiting_for_the_box_is_not_a_pending_send() {
    let mut f = idle_with_cancelled_draft();
    f.send("send this instead");
    assert_eq!(f.writes(), [b"\x1b[200~send this instead\x1b[201~".to_vec(), b"\r".to_vec()]);
    f.pass(Duration::from_secs(1));
    assert_eq!(f.chat().editor.text, "keep me");
    assert_eq!(f.chat().editor.caret, "keep me".len());
    assert!(f.chat().outbox.is_empty());
}

#[test]
fn a_cancelled_draft_does_not_delay_a_user_command_or_session_effort() {
    for (line, expected) in [("/model sonnet", "/model sonnet"), ("/effort high", "/effort")] {
        let mut f = idle_with_cancelled_draft();
        let now = f.now;
        AppState::prepare_slash(f.tab(), now, line, false);
        assert_eq!(f.writes(), [expected.as_bytes()], "{line}");
        f.chat().interrupt_layout();
        assert_eq!(f.chat().editor.text, "keep me");
    }
}

#[test]
fn a_failed_effort_returns_later_text_and_attachments_without_sending_at_the_old_level() {
    use crate::view::chat::Chip;
    use crate::view::chat::question::screens::recorded::PLAIN_TYPED;
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.show(PLAIN_TYPED);
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    f.chat().chips.push(Chip::Path("notes.md".into()));
    f.send("needs high");
    f.pass(QUEUE_WAIT * 2);
    assert!(f.chat().error.is_some());
    f.pass(Duration::from_secs(1));
    assert_eq!(f.chat().editor.text, "needs high");
    assert_eq!(f.chat().chips, [Chip::Path("notes.md".into())]);
    assert!(f.writes().is_empty());
}

/// Review of D4: a picture that lives in memory only, in a draft waiting in the queue, counts as
/// the box's own does: the tab does not sleep and lose it.
#[test]
fn a_picture_in_a_queued_draft_keeps_the_tab_from_losing_it() {
    use crate::view::chat::{Chip, clipboard::Picture, submission::ready_tests::Live};
    let mut f = Live::new();
    let now = f.now;
    AppState::chat_effort(f.tab(), now, "high", false);
    f.chat().editor.set("look at this".into());
    f.chat().chips.push(Chip::Clipboard(Picture::sample(42)));
    AppState::chat_send(f.tab(), now, false);
    assert!(f.chat().chips.is_empty() && f.chat().editor.text.is_empty(), "queued behind the effort");
    assert!(f.chat().holds_pictures());
}

#[test]
fn a_wheel_report_during_the_step_closes_the_open_panel_with_a_checked_esc() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    tab.term.screen = recorded(EFFORT_PANEL_MEDIUM);
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    writes(tab);
    let info = claude_switch_core::transcript::ChatInfo::default();
    tab.pane.as_mut().unwrap().chat.invalidate_pointer_input(&info, None);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.effort_step.is_some(), "the step is not dropped with the panel open");
    // The window takes no writes now: it waits, and the box says it is closing.
    assert!(!advance(tab, now, false));
    assert_eq!(
        tab.pane.as_ref().unwrap().chat.effort_step.as_ref().unwrap().notice(),
        "Closing Claude Code's effort panel…"
    );
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.effort_step.is_none());
    assert_eq!(chat.error, Some(INTERRUPTED_CLOSED));
    // Once `s` went, the reply decides: a wheel report does not turn it into a close.
    let mut applying = step(2, now);
    applying.stage = Stage::Applying;
    tab.pane.as_mut().unwrap().chat.effort_step = Some(applying);
    tab.pane.as_mut().unwrap().chat.invalidate_pointer_input(&info, None);
    assert!(tab.pane.as_ref().unwrap().chat.effort_step.is_none());
}

#[test]
fn the_box_stays_editable_while_the_panel_is_driven_but_not_behind_a_queued_send() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.effort_step = Some(step(2, now));
    assert!(chat.locked() && !chat.editor_locked(), "the panel owns the terminal, not the box");
    chat.effort_step = None;
    chat.queue_draft(1);
    assert!(chat.locked() && chat.editor_locked(), "a queued send locks the box");
}

#[test]
fn a_draft_blocked_by_the_panel_saves_no_screen_report_but_one_blocked_otherwise_does() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    tab.pane.as_mut().unwrap().chat.demo = false;
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    crate::view::chat::submission::report_blocked_draft(tab, now, crate::view::chat::submission::MENU_OPEN);
    assert!(tab.pane.as_ref().unwrap().chat.last_report.is_none(), "expected wait: nothing to keep");
    tab.pane.as_mut().unwrap().chat.effort_step = None;
    crate::view::chat::submission::report_blocked_draft(tab, now, crate::view::chat::submission::MENU_OPEN);
    assert!(tab.pane.as_ref().unwrap().chat.last_report.is_some(), "the control: no step, a report");
}

#[test]
fn a_wheel_report_before_the_panel_has_drawn_waits_for_it_then_closes_it() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let info = claude_switch_core::transcript::ChatInfo::default();
    tab.term.screen = recorded(PLAIN_NO_PANEL);
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    writes(tab);
    tab.pane.as_mut().unwrap().chat.invalidate_pointer_input(&info, None);
    assert!(tab.pane.as_ref().unwrap().chat.effort_step.is_some());
    assert!(!advance(tab, now, true), "no panel yet: wait for it");
    assert!(writes(tab).is_empty());
    tab.term.screen = recorded(EFFORT_PANEL_MEDIUM);
    assert!(advance(tab, now, true));
    assert_eq!(writes(tab), [ESC.to_vec()], "it drew: closed with Esc");
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(INTERRUPTED_CLOSED));
    // A panel that never draws ends at the deadline and says to check the terminal.
    tab.term.screen = recorded(PLAIN_NO_PANEL);
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.pane.as_mut().unwrap().chat.invalidate_pointer_input(&info, None);
    assert!(advance(tab, Instant::now() + OPEN_WAIT * 2, true));
    assert!(writes(tab).is_empty());
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE));
}

#[test]
fn a_wheel_report_while_effort_is_still_being_typed_keeps_the_commands_interruption() {
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let info = claude_switch_core::transcript::ChatInfo::default();
    let stamp = crate::view::chat::submission::stages::Stamp::at(tab);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.effort_step = Some(step(2, now));
    chat.staging.echo = Some(crate::view::chat::submission::stages::EchoWait {
        blocked: None,
        stamp,
        due: now,
        line: "/effort".into(),
        from_editor: false,
        rename: false,
        read: Default::default(),
    });
    chat.invalidate_pointer_input(&info, None);
    assert!(chat.effort_step.is_none(), "the ordinary interruption took it");
}

fn unsent_draft(text: &str) -> crate::view::chat::Draft {
    crate::view::chat::Draft { text: text.into(), files: Vec::new(), shell: false, unsent: Vec::new() }
}

#[test]
fn an_unsent_draft_behind_an_effort_waits_until_the_effort_ends() {
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    let now = f.now;
    // [Effort, unsent draft, message]: the effort is running, the draft is next.
    f.chat().outbox.restore_unsent(vec![unsent_draft("restored")]);
    f.chat().effort_step = Some(step(2, now));
    f.chat().editor.set("message".into());
    f.chat().enqueue_draft();
    let labels: Vec<_> = f.chat().outbox.bubbles().into_iter().map(|(_, text, _)| text).collect();
    assert_eq!(labels, ["Unsent draft: restored", "Draft: message"]);
    assert!(!crate::view::chat::submission::order::advance(f.tab(), now, true));
    assert!(f.chat().editor.text.is_empty(), "not into the box while the effort runs");
    f.chat().effort_step = None;
    assert!(crate::view::chat::submission::order::advance(f.tab(), now, true));
    assert_eq!(f.chat().editor.text, "restored");
}

#[test]
fn an_unsent_draft_waits_for_a_page_history_is_loading() {
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    let now = f.now;
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.has_earlier = true;
    // Up in an empty box with no prompt loaded asks for an earlier page.
    assert!(pane.chat.recall_key(&pane.model, &mdshared_ui::keys::KeyName::Up));
    assert!(pane.chat.recall.waiting());
    f.chat().outbox.restore_unsent(vec![unsent_draft("restored")]);
    assert!(!crate::view::chat::submission::order::advance(f.tab(), now, true));
    assert!(f.chat().editor.text.is_empty());
    f.chat().recall.cancel_load();
    assert!(crate::view::chat::submission::order::advance(f.tab(), now, true));
    assert_eq!(f.chat().editor.text, "restored");
}

#[test]
fn a_typed_command_with_only_unsent_drafts_waiting_goes_at_once() {
    use crate::view::chat::submission::ready_tests::Live;
    let mut f = Live::new();
    f.chat().editor.set("/mcp".into());
    f.chat().outbox.restore_unsent(vec![unsent_draft("restored")]);
    f.show(PLAIN_NO_PANEL);
    f.pass(crate::view::chat::QUIET);
    let now = f.now;
    assert!(AppState::prepare_slash(f.tab(), now, "/mcp", true).is_none());
    assert_eq!(f.chat().error, None);
    assert_eq!(f.writes(), [b"/mcp".to_vec()], "typed at once, not queued behind a draft that never sends");
    let labels: Vec<_> = f.chat().outbox.bubbles().into_iter().map(|(_, text, _)| text).collect();
    assert_eq!(labels, ["Unsent draft: restored"]);
}

#[test]
fn effort_cleanup_does_not_press_esc_on_a_permission_prompt_with_effort_words() {
    use crate::view::chat::question::screens::recorded::MENU_MODEL;
    let rule = "─".repeat(100);
    let dash = "╌".repeat(100);
    let bash_words = format!(
        "cursor 18 1\n{rule}\n Bash command\n Run the command\n\n{dash}\n echo \"←/→ to adjust · s to use this session only · enter to save · esc to cancel\"\n{dash}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n tab to amend · esc to cancel"
    );
    let bash_2_1_340 = bash_words.replace("tab to amend · esc to cancel", "Tab to amend · Esc to cancel");
    let bash_full_panel = format!(
        "cursor 22 1\n{rule}\n Bash command\n Print the effort panel fixture\n\n{dash}\n Effort\n ──────────▲───────────────────────────────\n low     medium     high     xhigh      max\n ←/→ to adjust · s to use this session only · enter to save · esc to cancel\n{dash}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n tab to amend · esc to cancel"
    );
    let idle_quoted = format!(
        "cursor 8 2\n Effort\n ──────────▲───────────────────────────────\n low     medium     high     xhigh      max\n ←/→ to adjust · s to use this session only · enter to save · esc to cancel\n{rule}\n❯ \n{rule}\n  ⏸ manual mode on"
    );
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    for (name, raw) in [
        ("bash with effort footer words", bash_words.as_str()),
        ("bash 2.1.340 footer", bash_2_1_340.as_str()),
        ("bash with full effort panel text", bash_full_panel.as_str()),
        ("idle prompt under quoted effort panel", idle_quoted.as_str()),
        ("model picker", MENU_MODEL),
    ] {
        let screen = recorded(raw);
        assert_eq!(effort_panel(&screen), None, "{name}");
        assert!(!effort_panel_shown(&screen), "{name}");
        tab.term.screen = screen;
        tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
        writes(tab);
        assert!(advance(tab, now + OPEN_WAIT, true), "{name}");
        assert!(writes(tab).is_empty(), "{name}: Esc must not be pressed");
        assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE), "{name}");
    }
    // Control: an unreadable 2.1.341+ Effort panel with its own title and lower-case footer is closed.
    let odd_lower = format!(
        "cursor 5 2\n{rule}\n  Effort\n\n  ←→ ▲ a slider drawn otherwise\n\n  ←/→ to adjust · enter to use this session only · esc to cancel"
    );
    tab.term.screen = recorded(&odd_lower);
    assert!(effort_panel_shown(&tab.term.screen));
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    writes(tab);
    assert!(advance(tab, now + OPEN_WAIT, true));
    assert_eq!(writes(tab), [ESC.to_vec()]);
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE_CLOSED));
}

#[test]
fn removing_the_top_rule_from_the_effort_panel_writes_no_keys() {
    let rule = "─".repeat(100);
    let short_rule = "─".repeat(40);
    let no_rule = "cursor 5 2\n  Effort\n\n  ←→ ▲ a slider drawn otherwise\n\n  ←/→ to adjust · s to use this session only · Enter to save · Esc to cancel";
    let blank_between = format!(
        "cursor 6 2\n{rule}\n\n  Effort\n\n  ←→ ▲ a slider drawn otherwise\n\n  ←/→ to adjust · s to use this session only · Enter to save · Esc to cancel"
    );
    let with_short_rule = format!(
        "cursor 6 2\n{short_rule}\n  Effort\n\n  ←→ ▲ a slider drawn otherwise\n\n  ←/→ to adjust · s to use this session only · Enter to save · Esc to cancel"
    );
    // Strip the full-width top rule from a real recorded Effort panel.
    let recorded_without_rule: String = EFFORT_PANEL_MEDIUM
        .lines()
        .map(|line| if line.contains("──────────") && !line.contains('▲') { "" } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(recorded_without_rule, EFFORT_PANEL_MEDIUM);
    let mut app = crate::view::chat::tests::demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    for (name, raw) in [
        ("unreadable panel without rule", no_rule),
        ("blank row between rule and title", blank_between.as_str()),
        ("short rule above title", with_short_rule.as_str()),
        ("recorded panel without rule", recorded_without_rule.as_str()),
    ] {
        let screen = recorded(raw);
        assert_eq!(effort_panel(&screen), None, "{name}");
        assert!(!effort_panel_shown(&screen), "{name}");
        tab.term.screen = screen;
        tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
        writes(tab);
        assert!(!advance(tab, now, true), "{name}: no key before deadline");
        assert!(advance(tab, now + OPEN_WAIT, true), "{name}");
        assert!(writes(tab).is_empty(), "{name}: zero key writes without top rule");
        assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(UNREADABLE), "{name}");
    }
}
