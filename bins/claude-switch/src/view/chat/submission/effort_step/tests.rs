use super::*;
use crate::view::chat::question::screens::EffortPanel;
use crate::view::chat::question::screens::recorded::{
    EFFORT_PANEL_HIGH, EFFORT_PANEL_MEDIUM, EFFORT_PANEL_XHIGH, EFFORT_SESSION_SET, EFFORT_ULTRACODE_ON,
    EFFORT_ULTRACODE_PANEL, MENU_EFFORT, recorded,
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
    for other in ["/effort", "/effort ultracode", "/effort auto", "/efforts high", "/effort high now"] {
        assert_eq!(level_line(other), None, "{other}");
    }
    let set = "Set effort level to high (this session only): Comprehensive implementation with extensive";
    assert!(confirms(set, "high"));
    assert!(!confirms(set, "xhigh") && !confirms(&set.replace("high", "xhigh"), "high"));
    assert!(!confirms("Set effort level to high (saved as your default for new sessions): x", "high"));
    assert!(confirms("Kept effort level as medium", "medium"));
}

fn step(level: usize, now: Instant) -> EffortStep {
    EffortStep { level, stage: Stage::Opening, due: now + OPEN_WAIT, presses: 0, pressed: None, baseline: Vec::new() }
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
    assert_eq!(writes(tab), [RIGHT.to_vec()]);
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
    assert_eq!(writes(tab), [LEFT.to_vec()]);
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
    // No panel at all.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(EFFORT_ULTRACODE_ON);
    assert!(!advance(tab, now, true));
    assert!(advance(tab, now + OPEN_WAIT, true));
    assert!(writes(tab).is_empty());
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(NO_PANEL));
    // No reply after `s`.
    tab.pane.as_mut().unwrap().chat.effort_step = Some(step(2, now));
    tab.term.screen = recorded(EFFORT_PANEL_HIGH);
    advance(tab, now, true);
    tab.term.screen = recorded(EFFORT_ULTRACODE_ON);
    assert!(advance(tab, now + STEP_WAIT, true));
    assert_eq!(tab.pane.as_ref().unwrap().chat.error, Some(NOT_CONFIRMED));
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
