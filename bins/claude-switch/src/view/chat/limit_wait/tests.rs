//! The continue after a usage limit against the real gate (`ready_tests::Live`, recorded screens).
//! No limit notice was recorded: the notice's text is the older documented form with the reset as
//! Unix seconds, so the tests do not depend on the machine's zone. The parsing of every form is
//! tested in `claude_switch_core::limit`.
use std::time::Duration;

use claude_switch_core::transcript::{ChatPhase, Item, ItemId, ItemKind, NoticeKind};

use super::*;
use crate::view::chat::question::screens::recorded::{PLAIN_IDLE, WORKING_TOOL};
use crate::view::chat::submission::ready_tests::Live;

const SECOND: Duration = Duration::from_secs(1);
const OLD: &str = "aaaaaaaa-0000-4000-8000-000000000001";

fn live() -> Live {
    let mut f = Live::new();
    let id = f.tab().id;
    f.app.tabs.active = Some(id);
    f.tab().session = Some(OLD.into());
    f.tab().resume_id = Some(OLD.into());
    f.tab().pane.as_mut().unwrap().model.loaded = true;
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f
}

fn record(f: &mut Live, offset: u64, kind: ItemKind) {
    let item = Item { timestamp: None, kind };
    f.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset, block: 0 }, item);
}

fn prompt(f: &mut Live, offset: u64, text: &str) {
    record(f, offset, ItemKind::Prompt { text: text.into(), pictures: Vec::new(), synthetic: false, queued: false });
    let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
    info.prompt = Some(offset);
    info.latest = Some((offset + 1, ChatPhase::Active));
}

/// The turn ends on the limit at `offset`, the reset `in_secs` from now.
fn limited(f: &mut Live, offset: u64, in_secs: i64) -> i64 {
    let resets = goal::wall_now(f.now) + in_secs;
    let text = format!("Claude AI usage limit reached|{resets}");
    record(f, offset, ItemKind::Notice { kind: NoticeKind::ApiError, text });
    f.tab().pane.as_mut().unwrap().model.chat.latest = Some((offset, ChatPhase::EndTurn));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    resets
}

fn tick(f: &mut Live, time: Duration) -> bool {
    f.pass(time);
    let now = f.now;
    f.app.limit_tick(now, true).0
}

fn shown(f: &mut Live) -> Option<Line> {
    let now = f.now;
    line(f.tab(), goal::wall_now(now))
}

fn paste() -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{}\x1b[201~", limit::TEXT).into_bytes()]
}

fn input_holds(f: &mut Live, text: &str) {
    let now = f.now;
    let tab = f.tab();
    tab.term = crate::term::Term::empty((100, 40));
    tab.term.feed(&crate::view::chat::submission::screen::claude_wrapped_input(100, text));
    f.chat().output(now, true, false);
}

#[test]
fn the_continue_waits_for_the_reset_goes_once_on_its_echo_and_never_loops() {
    let mut f = live();
    let resets = limited(&mut f, 100, 600);
    let at = resets + limit::GRACE;
    let line = shown(&mut f).expect("the limit's line");
    assert_eq!((line.label.as_str(), line.toggle, line.tone), ("Usage limit", Some("Cancel"), Tone::Running));
    assert!(line.detail.starts_with("Continues by itself at "), "{}", line.detail);
    assert_eq!(tab_tip(f.tab()).map(|t| t.starts_with("Usage limit · Continues by itself at ")), Some(true));
    // Before the reset (and its grace) nothing goes, however often it looks.
    let (_, next) = f.app.limit_tick(f.now, true);
    assert!(next.is_some(), "it wakes for the reset");
    for _ in 0..5 {
        tick(&mut f, Duration::from_secs(100));
        assert!(f.writes().is_empty());
    }
    let wall = goal::wall_now(f.now);
    f.pass(Duration::from_secs((at - wall).max(0) as u64));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    f.app.limit_tick(now, true);
    assert_eq!(f.writes(), paste(), "the continue is pasted");
    tick(&mut f, SECOND / 10);
    assert!(f.writes().is_empty(), "no Enter before the input line shows it");
    input_holds(&mut f, limit::TEXT);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "entered on its echo");
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Reset · continue sent".to_owned()));
    // Its turn starts: the stop is over.
    prompt(&mut f, 200, limit::TEXT);
    f.show(WORKING_TOOL);
    assert!(shown(&mut f).is_none());
    // The limit hits again with nothing done: no second continue, ever.
    limited(&mut f, 300, 60);
    for _ in 0..5 {
        tick(&mut f, Duration::from_secs(600));
        assert!(f.writes().is_empty());
    }
    let line = shown(&mut f).unwrap();
    assert_eq!((line.toggle, line.tone), (None, Tone::Paused));
    assert!(line.detail.starts_with("Hit again"), "{}", line.detail);
}

#[test]
fn a_draft_or_typing_holds_the_continue_and_cancel_stops_it() {
    let mut f = live();
    limited(&mut f, 100, 0);
    f.chat().editor.set("my own half-written message".into());
    tick(&mut f, Duration::from_secs(limit::GRACE as u64 + 1));
    assert!(f.writes().is_empty(), "a draft is never replaced");
    assert_eq!(f.chat().editor.text, "my own half-written message");
    f.chat().editor.set(String::new());
    let now = f.now;
    f.chat().last_terminal_input = Some(now);
    let now = f.now;
    f.app.limit_tick(now, true);
    assert!(f.writes().is_empty(), "keys in the terminal a moment ago");
    // A dialog over the window.
    f.pass(Duration::from_secs(10));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    f.app.limit_tick(now, false);
    assert!(f.writes().is_empty());
    // Cancelled: it never goes for this stop.
    let id = f.tab().id;
    assert!(f.app.cancel_limit(id));
    assert!(!f.app.cancel_limit(id), "once");
    tick(&mut f, Duration::from_secs(3600));
    assert!(f.writes().is_empty());
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Not continued by itself (cancelled)".to_owned()));
}

#[test]
fn claude_codes_own_continuation_or_another_error_is_no_stop() {
    let mut f = live();
    limited(&mut f, 100, 0);
    assert!(stop(f.tab()).is_some());
    // Claude Code continued by itself: its record starts a turn and shows nothing.
    f.tab().pane.as_mut().unwrap().model.chat.delivery = Some(150);
    assert!(stop(f.tab()).is_none());
    tick(&mut f, Duration::from_secs(3600));
    assert!(f.writes().is_empty());
    // An overloaded server is no usage limit.
    let mut f = live();
    record(&mut f, 100, ItemKind::Notice { kind: NoticeKind::ApiError, text: "API Error: 529 Overloaded".into() });
    assert!(stop(f.tab()).is_none());
    // The limit without a time Switch can read: held, never sent.
    record(&mut f, 200, ItemKind::Notice { kind: NoticeKind::ApiError, text: "Claude usage limit reached".into() });
    assert_eq!(stop(f.tab()).map(|s| s.resets), Some(None));
    tick(&mut f, Duration::from_secs(3600));
    assert!(f.writes().is_empty());
    let wall = goal::wall_now(f.now);
    assert_eq!(hold(f.tab(), wall), Some(HOLD_STOPPED));
    let line = shown(&mut f).unwrap();
    assert_eq!((line.toggle, line.detail.as_str()), (None, "The reset time could not be read · continue by hand"));
}

#[test]
fn a_running_goal_holds_its_reminder_until_the_reset_and_then_reminds() {
    let mut f = live();
    let (now, id) = (f.now, f.tab().id);
    f.app.set_goal(now, id, "Make the tile cache tests pass");
    f.tab().goal.as_mut().unwrap().assume_told();
    limited(&mut f, 100, 600);
    for _ in 0..5 {
        f.pass(Duration::from_secs(60));
        let now = f.now;
        f.app.limit_tick(now, true);
        f.app.goal_tick(now, true);
        assert!(f.writes().is_empty(), "no reminder into the limit");
    }
    assert!(shown(&mut f).unwrap().detail.ends_with("the goal's reminder goes then"));
    f.pass(Duration::from_secs(600));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    f.app.limit_tick(now, true);
    assert!(f.writes().is_empty(), "Switch's own continue is not sent beside the goal");
    f.app.goal_tick(now, true);
    let writes = f.writes();
    assert_eq!(writes.len(), 1, "the goal's reminder is the continue");
    assert!(!String::from_utf8_lossy(&writes[0]).contains(limit::TEXT));
}
