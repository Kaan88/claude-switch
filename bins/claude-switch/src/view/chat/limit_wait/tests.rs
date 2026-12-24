//! The continue after a usage limit against the real gate (`ready_tests::Live`, recorded screens).
//! No limit notice was recorded: most notices here use the older documented form with the reset
//! as Unix seconds, so the tests do not depend on the machine's zone; one uses a clock time with a
//! real timestamp. The parsing of every form is tested in `claude_switch_core::limit`.
use std::time::Duration;

use claude_switch_core::transcript::{ChatPhase, Item, ItemId, ItemKind, NoticeKind};

use super::*;
use crate::view::chat::question::screens::recorded::{PLAIN_IDLE, WORKING_TOOL};
use crate::view::chat::submission::ready_tests::Live;

const SECOND: Duration = Duration::from_secs(1);
const OLD: &str = "aaaaaaaa-0000-4000-8000-000000000001";

/// A tab at an idle prompt, the setting on and Claude Code's own continue off.
fn live() -> Live {
    let mut f = Live::new();
    let id = f.tab().id;
    f.app.tabs.active = Some(id);
    f.app.config.chat.continue_after_limit = true;
    f.tab().session = Some(OLD.into());
    f.tab().resume_id = Some(OLD.into());
    f.tab().pane.as_mut().unwrap().model.loaded = true;
    claude_code_off(&mut f);
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f
}

/// Claude Code's own setting read as off, for good.
fn claude_code_off(f: &mut Live) {
    f.tab().limit.claude_code = Some((i64::MAX / 4, false));
}

fn record_at(f: &mut Live, offset: u64, kind: ItemKind, timestamp: Option<String>) {
    let item = Item { timestamp, kind };
    f.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset, block: 0 }, item);
}

fn record(f: &mut Live, offset: u64, kind: ItemKind) {
    record_at(f, offset, kind, None);
}

fn prompt(f: &mut Live, offset: u64, text: &str) {
    record(
        f,
        offset,
        ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        },
    );
    let info = &mut f.tab().pane.as_mut().unwrap().model.chat;
    info.prompt = Some(offset);
    info.latest = Some((offset + 1, ChatPhase::Active));
}

fn notice(f: &mut Live, offset: u64, text: String, timestamp: Option<String>) {
    record_at(f, offset, ItemKind::Notice { kind: NoticeKind::ApiError, text }, timestamp);
    f.tab().pane.as_mut().unwrap().model.chat.latest = Some((offset, ChatPhase::EndTurn));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
}

/// The turn ends on the limit at `offset`, the reset `in_secs` from now; the window looks once.
fn limited(f: &mut Live, offset: u64, in_secs: i64) -> i64 {
    let resets = goal::wall_now(f.now) + in_secs;
    notice(f, offset, format!("Claude AI usage limit reached|{resets}"), None);
    let now = f.now;
    f.app.limit_tick(now, true);
    resets
}

fn tick(f: &mut Live, time: Duration) -> bool {
    f.pass(time);
    let now = f.now;
    f.app.limit_tick(now, true).0
}

fn shown(f: &mut Live) -> Option<Line> {
    let wall = goal::wall_now(f.now);
    let id = f.tab().id;
    let tab = f.app.tabs.get(id).unwrap();
    f.app.limit_line(tab, wall)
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

/// Up to `at` at the window's real cadence: it looks only when the tick asked to be woken, until
/// the wake would be at or past `at`; then the clock moves to `at`, the prompt idle.
fn past(f: &mut Live, at: i64) {
    loop {
        let now = f.now;
        let (_, next) = f.app.limit_tick(now, true);
        let wall = goal::wall_now(now);
        match next.map(|n| n.saturating_duration_since(now)) {
            Some(gap) if wall + (gap.as_secs() as i64) < at => {
                f.pass(gap.max(SECOND));
            }
            _ => break,
        }
    }
    let wall = goal::wall_now(f.now);
    f.pass(Duration::from_secs((at - wall).max(0) as u64));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
}

/// The continue was pasted, then entered on its echo.
fn continued(f: &mut Live) {
    assert_eq!(f.writes(), paste(), "the continue is pasted");
    tick(f, SECOND / 10);
    assert!(f.writes().is_empty(), "no Enter before the input line shows it");
    input_holds(f, limit::TEXT);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "entered on its echo");
}

#[test]
fn the_continue_waits_for_the_reset_goes_once_on_its_echo_and_never_loops() {
    let mut f = live();
    let resets = limited(&mut f, 100, 600);
    let line = shown(&mut f).expect("the limit's line");
    assert_eq!((line.label.as_str(), line.toggle, line.tone), (LABEL, Some(CANCEL), Tone::Running));
    assert!(line.detail.starts_with("Continues by itself at "), "{}", line.detail);
    let id = f.tab().id;
    let tip = f.app.limit_tab_tip(f.app.tabs.get(id).unwrap());
    assert_eq!(tip.map(|t| t.starts_with("Usage limit · Continues by itself at ")), Some(true));
    let (_, next) = f.app.limit_tick(f.now, true);
    assert!(next.is_some(), "it wakes for the reset");
    for _ in 0..5 {
        tick(&mut f, Duration::from_secs(20));
        assert!(f.writes().is_empty(), "nothing before the reset");
    }
    past(&mut f, resets + limit::GRACE);
    let now = f.now;
    f.app.limit_tick(now, true);
    continued(&mut f);
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Reset · continue sent".to_owned()));
    // Its turn starts: the stop is over.
    prompt(&mut f, 200, limit::TEXT);
    f.show(WORKING_TOOL);
    assert!(shown(&mut f).is_none());
    // The limit hits again with nothing done: no second continue, ever.
    limited(&mut f, 300, 60);
    for _ in 0..5 {
        tick(&mut f, Duration::from_secs(20));
    }
    tick(&mut f, Duration::from_secs(600));
    assert!(f.writes().is_empty());
    let line = shown(&mut f).unwrap();
    assert_eq!((line.toggle, line.tone), (None, Tone::Paused));
    assert!(line.detail.starts_with("Hit again"), "{}", line.detail);
}

#[test]
fn the_setting_off_shows_and_sends_nothing() {
    let mut f = live();
    f.app.config.chat.continue_after_limit = false;
    let resets = limited(&mut f, 100, 60);
    assert!(shown(&mut f).is_none());
    past(&mut f, resets + limit::GRACE);
    tick(&mut f, SECOND);
    assert!(f.writes().is_empty());
    // Positive control: on, the same stop (read before its reset) goes.
    let mut f = live();
    let resets = limited(&mut f, 100, 60);
    past(&mut f, resets + limit::GRACE);
    tick(&mut f, SECOND);
    assert_eq!(f.writes(), paste());
}

#[test]
fn a_draft_or_typing_holds_the_continue_and_cancel_stops_it() {
    let mut f = live();
    let resets = limited(&mut f, 100, 20);
    past(&mut f, resets + limit::GRACE);
    f.chat().editor.set("my own half-written message".into());
    tick(&mut f, SECOND);
    assert!(f.writes().is_empty(), "a draft is never replaced");
    assert_eq!(f.chat().editor.text, "my own half-written message");
    f.chat().editor.set(String::new());
    let now = f.now;
    f.chat().last_terminal_input = Some(now);
    f.app.limit_tick(now, true);
    assert!(f.writes().is_empty(), "keys in the terminal a moment ago");
    f.pass(Duration::from_secs(10));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    f.app.limit_tick(now, false);
    assert!(f.writes().is_empty(), "a dialog over the window");
    // Positive control: free again, it goes.
    let now = f.now;
    f.app.limit_tick(now, true);
    assert_eq!(f.writes(), paste());
    // Another stop, cancelled: it never goes for this stop.
    let mut f = live();
    limited(&mut f, 100, 20);
    let id = f.tab().id;
    f.app.limit_button(id, CANCEL);
    for _ in 0..10 {
        tick(&mut f, Duration::from_secs(20));
    }
    assert!(f.writes().is_empty());
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Not continued by itself (cancelled)".to_owned()));
}

#[test]
fn a_restart_neither_sends_a_past_reset_nor_forgets_a_cancel() {
    // First read already past its reset (a restart, an old session): a Continue button, no send.
    let mut f = live();
    let resets = goal::wall_now(f.now) - 3600;
    notice(&mut f, 100, format!("Claude AI usage limit reached|{resets}"), None);
    tick(&mut f, SECOND);
    tick(&mut f, Duration::from_secs(20));
    assert!(f.writes().is_empty(), "never by itself");
    let line = shown(&mut f).unwrap();
    assert_eq!((line.detail.as_str(), line.toggle), ("Reset", Some(CONTINUE)));
    let id = f.tab().id;
    f.app.limit_button(id, CONTINUE);
    tick(&mut f, SECOND);
    assert_eq!(f.writes(), paste(), "the user's click lets it go");
    // A cancel is kept for the session across a restart (a new tracker, the same marks).
    let mut f = live();
    limited(&mut f, 100, 20);
    let id = f.tab().id;
    f.app.limit_button(id, CANCEL);
    tick(&mut f, SECOND);
    f.tab().limit = Default::default();
    claude_code_off(&mut f);
    // Seen again before its reset, as if restarted at once.
    tick(&mut f, SECOND);
    for _ in 0..10 {
        tick(&mut f, Duration::from_secs(20));
    }
    assert!(f.writes().is_empty());
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Not continued by itself (cancelled)".to_owned()));
    // As is a continue that went: after a restart the limit hitting again is not continued.
    let mut f = live();
    let resets = limited(&mut f, 100, 10);
    past(&mut f, resets + limit::GRACE);
    tick(&mut f, SECOND);
    continued(&mut f);
    tick(&mut f, SECOND);
    // Its turn never started; restarted past the time it could go again: a button, no send.
    f.tab().limit = Default::default();
    claude_code_off(&mut f);
    tick(&mut f, Duration::from_secs(limit::RETRY as u64));
    assert!(f.writes().is_empty(), "a restored continue does not go again by itself");
    let line = shown(&mut f).unwrap();
    assert_eq!((line.detail.as_str(), line.toggle), ("Reset", Some(CONTINUE)));
    limited(&mut f, 300, 10);
    for _ in 0..10 {
        tick(&mut f, Duration::from_secs(20));
    }
    assert!(f.writes().is_empty());
    assert!(shown(&mut f).unwrap().detail.starts_with("Hit again"));
}

#[test]
fn claude_codes_own_continuation_or_another_error_is_no_stop() {
    let mut f = live();
    limited(&mut f, 100, 0);
    assert!(stop(f.tab()).is_some());
    // Claude Code continued by itself: its record starts a turn and shows nothing.
    f.tab().pane.as_mut().unwrap().model.chat.delivery = Some(150);
    assert!(stop(f.tab()).is_none());
    tick(&mut f, Duration::from_secs(600));
    assert!(f.writes().is_empty());
    // An overloaded server is no usage limit.
    let mut f = live();
    record(&mut f, 100, ItemKind::Notice { kind: NoticeKind::ApiError, text: "API Error: 529 Overloaded".into() });
    assert!(stop(f.tab()).is_none());
    // The limit without a time Switch can read, or a clock time with no timestamp: held, never sent.
    for (offset, text) in [(200, "Claude usage limit reached"), (300, "5-hour limit reached · resets 3pm")] {
        record(&mut f, offset, ItemKind::Notice { kind: NoticeKind::ApiError, text: text.into() });
        assert_eq!(stop(f.tab()).map(|s| s.resets), Some(None), "{text}");
        tick(&mut f, Duration::from_secs(600));
        assert!(f.writes().is_empty());
        let wall = goal::wall_now(f.now);
        let id = f.tab().id;
        assert_eq!(f.app.limit_hold(f.app.tabs.get(id).unwrap(), wall), Some(HOLD_STOPPED));
        let line = shown(&mut f).unwrap();
        assert_eq!((line.toggle, line.detail.as_str()), (None, "The reset time could not be read · continue by hand"));
    }
}

#[test]
fn claude_codes_own_continue_on_means_switch_shows_it_then_offers_continue() {
    let mut f = live();
    f.tab().limit.claude_code = Some((i64::MAX / 4, true));
    let resets = limited(&mut f, 100, 60);
    assert!(shown(&mut f).unwrap().detail.starts_with("Claude Code continues by itself after "));
    past(&mut f, resets + limit::GRACE);
    tick(&mut f, Duration::from_secs(20));
    assert!(f.writes().is_empty());
    // No turn long after the reset: Claude Code did not continue. A button, still no send.
    past(&mut f, resets + limit::CLAUDE_CODE_FALLBACK);
    tick(&mut f, SECOND);
    assert!(f.writes().is_empty());
    let line = shown(&mut f).unwrap();
    assert_eq!((line.detail.as_str(), line.toggle), ("Reset", Some(CONTINUE)));
}

/// A scratch folder, removed at the end.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn claude_codes_setting_is_read_from_the_projects_files() {
    let dir = Scratch(std::env::temp_dir().join(format!(
        "cs-limit-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    )));
    let claude = dir.0.join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let mut f = live();
    f.tab().cwd = Some(dir.0.clone());
    let id = f.tab().id;
    let read = |f: &mut Live, wall: i64| {
        f.tab().limit.claude_code = None;
        f.app.refresh_claude_code(id, wall);
        f.tab().limit.claude_code.map(|(_, on)| on)
    };
    let wall = goal::wall_now(f.now);
    std::fs::write(claude.join("settings.json"), r#"{"autoContinueAtUsageLimit": false}"#).unwrap();
    assert_eq!(read(&mut f, wall), Some(false), "the project's shared settings");
    std::fs::write(claude.join("settings.local.json"), r#"{"autoContinueAtUsageLimit": true}"#).unwrap();
    assert_eq!(read(&mut f, wall), Some(true), "local over shared");
    std::fs::write(claude.join("settings.local.json"), "{}").unwrap();
    std::fs::remove_file(claude.join("settings.json")).unwrap();
    assert_eq!(read(&mut f, wall), Some(true), "nothing set: Claude Code's default");
    // Read again only after its age.
    std::fs::write(claude.join("settings.local.json"), r#"{"autoContinueAtUsageLimit": false}"#).unwrap();
    f.app.refresh_claude_code(id, wall + 1);
    assert_eq!(f.tab().limit.claude_code.map(|(_, on)| on), Some(true));
    f.app.refresh_claude_code(id, wall + 60);
    assert_eq!(f.tab().limit.claude_code.map(|(_, on)| on), Some(false));
}

#[test]
fn the_rows_button_acts_on_the_row_as_painted() {
    let mut f = live();
    let (now, id) = (f.now, f.tab().id);
    f.app.set_goal(now, id, "Make the tile cache tests pass");
    limited(&mut f, 100, 600);
    // The limit's row was painted: its Cancel never pauses the goal.
    let wall = goal::wall_now(f.now);
    let line = f.app.limit_line(f.app.tabs.get(id).unwrap(), wall);
    f.chat().goal_line = line;
    f.app.goal_row_click();
    assert!(f.tab().goal.as_ref().unwrap().active(), "the goal runs on");
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Not continued by itself (cancelled)".to_owned()));
    // A late click on a row painted with no button does nothing at all.
    let painted = shown(&mut f);
    f.chat().goal_line = painted;
    f.app.goal_row_click();
    assert!(f.tab().goal.as_ref().unwrap().active());
    // Positive control: the goal's own row toggles the goal.
    let goal = f.tab().goal.clone().unwrap();
    f.chat().goal_line = Some(goal::line(&goal, 5, 30, goal::Watch::now(0)));
    f.app.goal_row_click();
    assert!(!f.tab().goal.as_ref().unwrap().active(), "paused");
}

#[test]
fn a_clock_time_with_the_notices_own_timestamp_is_read_in_local_time() {
    let mut f = live();
    let wall = goal::wall_now(f.now);
    let local = crate::local_clock::at(wall + 600);
    let utc = mdshared_app::fmt::Civil::from_unix(wall, 0);
    let stamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
    );
    let text = format!("You've hit your limit · resets {:02}:{:02} (local time)", local.hour, local.minute);
    notice(&mut f, 100, text, Some(stamp));
    let resets = stop(f.tab()).and_then(|s| s.resets).expect("read");
    assert!((wall + 540..=wall + 600).contains(&resets), "{resets} vs {wall}");
}

#[test]
fn a_hidden_tab_is_read_while_a_continue_is_pending() {
    let mut f = live();
    limited(&mut f, 100, 600);
    f.app.tabs.active = None;
    f.tab().pane.as_mut().unwrap().next = None;
    let now = f.now;
    f.app.progress_chat_tabs(now, true);
    assert!(f.tab().pane.as_ref().unwrap().next.is_some(), "read, and paced");
    // Positive control: with the setting off the hidden tab is not read.
    let mut f = live();
    limited(&mut f, 100, 600);
    f.app.config.chat.continue_after_limit = false;
    f.tab().limit.watch = false;
    f.app.tabs.active = None;
    f.tab().pane.as_mut().unwrap().next = None;
    let now = f.now;
    f.app.progress_chat_tabs(now, true);
    assert!(f.tab().pane.as_ref().unwrap().next.is_none());
}

#[test]
fn a_hidden_tab_is_watched_while_a_continue_is_pending_or_its_turn_runs() {
    let mut f = live();
    let on = true;
    assert!(!watches(f.tab(), on), "an idle tab with nothing pending");
    prompt(&mut f, 50, "work");
    assert!(watches(f.tab(), on), "a running turn may stop on the limit");
    assert!(!watches(f.tab(), false), "not with the setting off");
    limited(&mut f, 100, 600);
    assert!(watches(f.tab(), on), "a continue pending");
    let id = f.tab().id;
    f.app.limit_button(id, CANCEL);
    tick(&mut f, SECOND);
    assert!(!watches(f.tab(), on), "nothing pending after a cancel");
}

#[test]
fn a_running_goal_holds_its_reminder_until_the_reset_and_counts_only_a_reminder_that_went() {
    let mut f = live();
    let (now, id) = (f.now, f.tab().id);
    f.app.set_goal(now, id, "Make the tile cache tests pass");
    f.tab().goal.as_mut().unwrap().assume_told();
    let resets = limited(&mut f, 100, 100);
    for _ in 0..5 {
        f.pass(Duration::from_secs(20));
        let now = f.now;
        f.app.limit_tick(now, true);
        f.app.goal_tick(now, true);
        assert!(f.writes().is_empty(), "no reminder into the limit");
    }
    assert!(shown(&mut f).unwrap().detail.ends_with("the goal's reminder goes then"));
    past(&mut f, resets + limit::GRACE);
    // A draft holds the goal's reminder: nothing went, so nothing is counted, however long.
    f.chat().editor.set("my draft".into());
    for _ in 0..30 {
        let now = f.now;
        f.app.limit_tick(now, true);
        f.app.goal_tick(now, true);
        f.pass(Duration::from_secs(20));
    }
    assert!(f.writes().is_empty());
    assert_eq!(f.tab().limit.sent_key(), None, "no try counted");
    assert_eq!(shown(&mut f).map(|l| l.detail), Some("Reset · the goal's reminder goes next".to_owned()));
    f.chat().editor.set(String::new());
    let now = f.now;
    f.app.limit_tick(now, true);
    assert!(f.writes().is_empty(), "Switch's own continue is not sent beside the goal");
    f.app.goal_tick(now, true);
    let writes = f.writes();
    assert_eq!(writes.len(), 1, "the goal's reminder is the continue");
    assert!(!String::from_utf8_lossy(&writes[0]).contains(limit::TEXT));
}

/// What the handover asks before it tries anything on the tab's account.
#[test]
fn a_tab_stopped_on_its_accounts_limit_is_out_of_usage_until_it_answers_again() {
    use claude_switch_core::usage::{Limit, Reading, now_ms};
    let mut f = live();
    let id = f.tab().id;
    f.tab().account = Some("main".into());
    f.app.usage.set_reading("main", None);
    assert!(!f.app.tab_out_of_usage(id));
    let resets = (now_ms() / 1000) as i64 + 600;
    notice(&mut f, 100, format!("Claude AI usage limit reached|{resets}"), None);
    assert!(f.app.tab_out_of_usage(id));
    assert!(!account_stopped(f.app.tabs.get(id).unwrap(), resets), "it has reset");
    prompt(&mut f, 200, "go on");
    assert!(!f.app.tab_out_of_usage(id), "a turn started since");
    // A full week read before the tab's last answer: the account still answers (extra usage).
    let read_at = now_ms();
    let limits = vec![Limit::legacy("seven_day", 100.0, Some(resets))];
    f.app.usage.set_reading("main", Some(Reading { read_at, limits, breakdown: Vec::new(), extra: false }));
    assert!(f.app.tab_out_of_usage(id));
    f.tab().pane.as_mut().unwrap().model.chat.usage_ms = Some(read_at as i64 + 1);
    assert!(!f.app.tab_out_of_usage(id));
}
