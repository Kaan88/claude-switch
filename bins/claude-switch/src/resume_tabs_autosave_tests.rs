use super::super::{Entry, decode, saved_id};
use super::*;
use crate::source::Source;
use crate::tabs::NewTab;
use crate::term::Term;

const A: &str = "11111111-0000-0000-0000-000000000000";
const B: &str = "22222222-0000-0000-0000-000000000000";

struct Fixture {
    _scratch: crate::testing::Scratch,
    app: AppState,
    file: std::path::PathBuf,
}

fn fixture(name: &str) -> Fixture {
    let scratch = crate::testing::Scratch::new(name);
    let root = scratch.to_path_buf();
    let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root });
    let file = path(&disk).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.source = disk;
    app.restore.load_snapshot(&file).unwrap();
    app.autosave.inline = true;
    Fixture { _scratch: scratch, app, file }
}

fn open_tab(app: &mut AppState, id: &str) -> u64 {
    let new = NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = app.tabs.open(new, Term::empty((8, 4)));
    let t = app.tabs.get_mut(tab).unwrap();
    t.resume_id = Some(id.into());
    t.cwd = Some(std::env::temp_dir());
    tab
}

fn saved(file: &std::path::Path) -> Vec<String> {
    decode(&std::fs::read_to_string(file).unwrap()).into_iter().map(|e| e.id).collect()
}

fn row(id: &str) -> Entry {
    Entry {
        id: id.into(),
        account: "main".into(),
        cwd: "C:/a".into(),
        active: false,
        chat: None,
        opencode: false,
        panes: None,
        draft: None,
        rename: None,
    }
}

#[test]
fn a_change_is_written_after_the_settle_time_and_the_exit_save_still_succeeds() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-change");
    let now = Instant::now();
    app.autosave_start(now);
    open_tab(&mut app, A);
    app.win_file.w += 10.0;
    app.autosave_soon(now);
    assert!(!app.autosave_tick(now + SETTLE / 2));
    assert!(!file.exists(), "not before the settle time");
    assert!(!app.autosave_tick(now + SETTLE));
    assert_eq!(saved(&file), [A]);
    assert_eq!(app.autosave.due, Some(now + SETTLE + SAFETY), "the slow check follows");
    // The slow check alone picks up a change no event announced.
    open_tab(&mut app, B);
    app.autosave_tick(now + SETTLE + SAFETY);
    assert_eq!(saved(&file), [A, B]);
    // window.ini followed too, and the exit's own save is not refused by the earlier writes.
    assert!(app.source.window_file().unwrap().is_file());
    app.tabs.list.remove(0);
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [B]);
}

#[test]
fn nothing_is_written_when_nothing_changed() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-same");
    // No file and no tabs: nothing to write.
    assert!(!app.autosave_tabs().unwrap());
    assert!(!file.exists());
    open_tab(&mut app, A);
    assert!(app.autosave_tabs().unwrap());
    assert!(!app.autosave_tabs().unwrap(), "the same snapshot is not written again");
    assert!(app.autosave_window().unwrap());
    assert!(!app.autosave_window().unwrap());
    app.win_file.w += 10.0;
    assert!(app.autosave_window().unwrap(), "a new size is written");
    assert!(!app.autosave_window().unwrap());
}

#[test]
fn the_write_runs_on_its_own_thread_one_at_a_time_and_a_synchronous_write_waits_for_it() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-thread");
    app.autosave.inline = false;
    let now = Instant::now();
    open_tab(&mut app, A);
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert!(app.autosave.writing.is_some(), "handed to the writer thread");
    // The exit's write waits for it, takes its text as the baseline, and is not refused.
    app.tabs.list.clear();
    app.save_tab_restore().unwrap();
    assert!(app.autosave.writing.is_none());
    assert!(saved(&file).is_empty());
}

#[test]
fn a_second_window_writes_no_tabs_and_no_window_ini() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-second");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.load_snapshot(&file).unwrap();
    app.restore.second_window = true;
    open_tab(&mut app, B);
    assert!(!app.autosave_tabs().unwrap());
    app.tabs.list.clear();
    assert!(!app.autosave_tabs().unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    // window.ini holds the first window's settings: a second window leaves it alone.
    app.win_file.chat_default = !app.win_file.chat_default;
    assert!(!app.autosave_window().unwrap());
    assert!(!app.source.window_file().unwrap().exists());
}

#[test]
fn a_second_window_whose_first_ended_takes_its_place_and_keeps_its_tabs() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-promote");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    open_tab(&mut app, B);
    let now = Instant::now();
    // The first window still holds the channel: nothing changes and nothing is written.
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert!(app.restore.second_window);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    // It ended without closing: within the next slow check this window claims the channel.
    CHANNEL_FREE.with(|free| free.set(true));
    app.autosave.due = Some(now + SETTLE);
    app.autosave_tick(now + SETTLE);
    assert!(app.restore.second_window, "not tried again before the slow check");
    app.autosave.due = Some(now + SAFETY);
    app.autosave_tick(now + SAFETY);
    CHANNEL_FREE.with(|free| free.set(false));
    assert!(!app.restore.second_window);
    // Its own tab is saved, and the first window's beside it, still the active one.
    let rows = decode(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [B, A]);
    assert_eq!(rows.iter().filter(|r| r.active).count(), 1);
}

#[test]
fn a_snapshot_another_window_wrote_blocks_the_autosave_with_a_lasting_hint_until_taken_over() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-conflict");
    open_tab(&mut app, A);
    assert!(app.autosave_tabs().unwrap());
    let other = r#"[{"id":"33333333-0000-0000-0000-000000000000","account":"main","folder":"C:/c","active":true}]"#;
    std::fs::write(&file, other).unwrap();
    open_tab(&mut app, B);
    assert!(app.autosave_tabs().is_err());
    assert!(app.autosave.blocked);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), other);
    // The hint shows, and comes back once the bar is free; nothing is written meanwhile.
    let now = Instant::now();
    app.autosave.due = Some(now);
    assert!(app.autosave_tick(now));
    let title = |app: &AppState| app.info.as_ref().map(|i| format!("{i:?}"));
    assert!(title(&app).is_some_and(|t| t.contains(BLOCKED_TITLE)));
    app.info = None;
    app.autosave.due = Some(now);
    assert!(app.autosave_tick(now));
    assert!(title(&app).is_some_and(|t| t.contains(BLOCKED_TITLE)));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), other);
    // Taken over: this window's tabs replace the other window's, and the hint goes.
    app.autosave_take_over(now);
    app.autosave_tick(now);
    assert_eq!(saved(&file), [A, B]);
    assert!(!app.autosave.blocked);
    assert!(app.info.is_none());
}

#[test]
fn a_failed_write_is_reported_once_backs_off_and_is_reported_again_after_a_success() {
    let Fixture { _scratch: scratch, mut app, .. } = fixture("cs-autosave-fail");
    // window.ini's place is a folder: every write fails.
    let ini = app.source.window_file().unwrap();
    std::fs::create_dir_all(&ini).unwrap();
    let now = Instant::now();
    app.win_file.w += 10.0;
    app.autosave.due = Some(now);
    assert!(app.autosave_tick(now), "reported");
    app.info = None;
    // Not tried again before the back-off; tried after it, and not reported a second time.
    let retry = app.autosave.window_retry.at.unwrap();
    assert!(retry >= now + BACKOFF);
    app.autosave.due = Some(now + SETTLE);
    assert!(!app.autosave_tick(now + SETTLE));
    assert_eq!(app.autosave.window_retry.failures, 1);
    app.autosave.due = Some(retry);
    assert!(!app.autosave_tick(retry));
    assert_eq!(app.autosave.window_retry.failures, 2);
    assert!(app.autosave.window_retry.at.unwrap() >= retry + BACKOFF * 2, "the wait doubles");
    assert!(app.info.is_none());
    // Repaired: the next write succeeds and a later failure is reported again.
    std::fs::remove_dir(&ini).unwrap();
    let later = app.autosave.window_retry.at.unwrap();
    app.autosave.due = Some(later);
    app.autosave_tick(later);
    assert!(ini.is_file());
    assert_eq!(app.autosave.window_retry.failures, 0);
    std::fs::remove_file(&ini).unwrap();
    std::fs::create_dir_all(&ini).unwrap();
    app.win_file.w += 10.0;
    app.autosave.due = Some(later);
    assert!(app.autosave_tick(later), "reported again");
    drop(scratch);
}

#[test]
fn an_unanswered_offer_and_the_tabs_opened_meanwhile_are_both_saved() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-offer");
    let text = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &text).unwrap();
    app.restore.load_snapshot(&file).unwrap();
    app.restore.pending = decode(&text);
    // Offered, not answered: nothing new, nothing written.
    assert!(!app.autosave_tabs().unwrap());
    // A new tab is saved beside the offered one, which stays offered.
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    assert!(app.autosave_tabs().unwrap());
    let rows = decode(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [B, A]);
    assert_eq!(rows.iter().filter(|r| r.active).map(|r| r.id.as_str()).collect::<Vec<_>>(), [B]);
    assert_eq!(app.restore.pending.len(), 1);
    // The same session open and offered is saved once.
    open_tab(&mut app, A);
    assert!(app.autosave_tabs().unwrap());
    assert_eq!(saved(&file), [B, A]);
}

#[test]
fn a_restore_in_progress_keeps_what_is_still_to_come_beside_the_tabs_open_so_far() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-restore");
    let text = super::super::encode([row(A), row(B)]);
    std::fs::write(&file, &text).unwrap();
    app.restore.load_snapshot(&file).unwrap();
    app.restore.pending = decode(&text);
    assert!(!app.autosave_tabs().unwrap());
    // A reopened and B waiting for its question: the file still holds both.
    open_tab(&mut app, A);
    app.restore.pending.pop_front();
    app.restore.waiting = app.restore.pending.pop_front();
    app.autosave_tabs().unwrap();
    assert_eq!(saved(&file), [A, B]);
    // Finished without B (cancelled): the open tabs alone.
    app.restore.waiting = None;
    assert!(app.autosave_tabs().unwrap());
    assert_eq!(saved(&file), [A]);
}

#[test]
fn never_clears_the_saved_tabs_once() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-never");
    open_tab(&mut app, A);
    assert!(app.autosave_tabs().unwrap());
    app.win_file.restore_tabs = RestoreTabs::Never;
    assert!(app.autosave_tabs().unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
    assert!(!app.autosave_tabs().unwrap());
}

#[test]
fn a_tab_whose_program_is_not_running_keeps_no_launched_id() {
    let mut tabs = crate::tabs::Tabs::default();
    let new = NewTab { label: "t".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) };
    let tab = tabs.open(new, Term::empty((8, 4)));
    let t = tabs.get_mut(tab).unwrap();
    t.cwd = Some(std::env::temp_dir());
    t.resume_id = None;
    // Not running (no program): no claim to keep, as at exit.
    assert!(rows(&tabs, true).is_empty());
    assert!(rows(&tabs, false).is_empty());
}

#[test]
fn after_clear_a_running_tab_is_saved_as_its_last_verified_session_until_the_new_one_is() {
    let mut tabs = crate::tabs::Tabs::default();
    let new = NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = tabs.open(new, Term::empty((8, 4)));
    let t = tabs.get_mut(tab).unwrap();
    // `/clear` moved it to a session whose transcript is not written yet.
    t.resume_id = None;
    t.last_verified = Some(A.into());
    assert_eq!(saved_id(t, true).map(String::as_str), Some(A));
    assert_eq!(saved_id(t, false), None, "an ended program keeps no claim");
    // Verified: the new one.
    t.resume_id = Some(B.into());
    assert_eq!(saved_id(t, true).map(String::as_str), Some(B));
}

#[test]
fn folded_folders_and_the_chat_drawer_height_follow_into_window_ini_and_back() {
    let Fixture { _scratch: _keep, mut app, .. } = fixture("cs-autosave-folds");
    let now = Instant::now();
    app.autosave_start(now);
    assert!(!app.autosave_window().unwrap(), "nothing changed yet");
    app.collapsed.insert("c:/work/one".into());
    app.win_file.chat_drawer = Some(220.0);
    assert!(app.autosave_window().unwrap(), "a fold is a change");
    assert!(!app.autosave_window().unwrap());
    let read = crate::winfile::load(app.source.window_file().as_deref());
    assert_eq!(read.collapsed, ["c:/work/one"]);
    assert_eq!(read.chat_drawer, Some(220.0));
    // The next run starts with that folder folded.
    let next = AppState::new(Source::Demo, None, read);
    assert!(next.collapsed.contains("c:/work/one"));
}
