use super::super::{Entry, READ_FAILS, decode, saved_id};
use super::*;
use crate::source::Source;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::winfile::RestoreTabs;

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

fn app_source(file: &std::path::Path) -> Source {
    // `file` is `<root>/claude-switch/terminal-tabs.json` (see `fixture`).
    let root = file.parent().unwrap().parent().unwrap().to_path_buf();
    Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root })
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
        offered: 0,
        unverified: false,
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
fn tabs_whose_programs_just_ended_stay_in_the_running_save() {
    // Windows shutting down ends the programs first; a save in the moments before Switch itself
    // is ended must still hold every tab in the strip.
    let mut tabs = crate::tabs::Tabs::default();
    let ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
    let new = NewTab { label: "t".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) };
    let tab = tabs.open(new, Term::empty((8, 4)));
    let t = tabs.get_mut(tab).unwrap();
    t.cwd = Some(std::env::temp_dir());
    // Its live record was gone at the last look, so only the id it was opened with is left.
    t.resume_id = None;
    t.term.ended = ended;
    let code =
        tabs.open(NewTab { label: "oc".into(), color: [0; 3], session: None, account: None }, Term::empty((8, 4)));
    let t = tabs.get_mut(code).unwrap();
    t.opencode = Some(std::env::temp_dir());
    t.term.ended = ended;
    let saved = rows(&tabs, true);
    assert_eq!(saved.iter().map(|r| (r.id.as_str(), r.opencode)).collect::<Vec<_>>(), [(A, false), ("", true)]);
    // The exit's own save, after its scan, keeps neither: no verified session, no running OpenCode.
    assert!(rows(&tabs, false).is_empty());
}

/// A tab with Chat's pane and no session yet.
fn new_conversation(app: &mut AppState) -> u64 {
    app.start_demo_session();
    let tab = app.tabs.active.unwrap();
    let t = app.tabs.get_mut(tab).unwrap();
    (t.resume_id, t.session, t.last_verified) = (None, None, None);
    t.account = Some("main".into());
    t.cwd = Some(std::env::temp_dir());
    tab
}

#[test]
fn a_new_conversation_with_a_draft_is_saved_for_its_draft_and_reopens_as_a_new_session() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    // Without a draft there is nothing to keep, in a tab or in a file.
    assert!(rows(&app.tabs, true).is_empty());
    assert!(decode(r#"[{"kind":"new","account":"main","folder":"C:/a","active":false}]"#).is_empty());
    let draft = crate::view::chat::Draft { text: "a long first message".into(), files: vec![], shell: false };
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(draft);
    // No session to resume: saved while the window runs for the draft alone.
    let saved = rows(&app.tabs, true);
    assert_eq!(saved.len(), 1);
    assert!(saved[0].fresh() && saved[0].id.is_empty() && saved[0].account == "main");
    assert_eq!(saved[0].draft.as_ref().unwrap().text, "a long first message");
    assert_eq!(rows(&app.tabs, false), saved, "the exit's save keeps it too");
    // Through the file and back; an older build skips the row (it has no id).
    let text = super::super::encode(saved.clone());
    assert!(text.contains(r#""kind":"new""#) && !text.contains(r#""id""#), "{text}");
    assert_eq!(Vec::from(decode(&text)), saved);
    // Offered again beside itself it is one row; with another draft it is another tab.
    assert_eq!(union(saved.clone(), saved.clone()).len(), 1);
    let mut other = saved[0].clone();
    other.draft.as_mut().unwrap().text.push_str(", continued");
    let both = union(saved.clone(), [other]);
    assert_eq!(both.len(), 2);
    assert_eq!(decode(&super::super::encode(both)).len(), 2);
    // A sign-in tab is never one.
    app.tabs.get_mut(tab).unwrap().signing_in = true;
    assert!(rows(&app.tabs, true).is_empty());
    // Reopening starts nothing in the demo and, as everywhere, sends nothing.
    app.restore.pending = decode(&text);
    app.apply_scan(crate::demo::scan(&app.config));
    let before = app.tabs.list.len();
    app.begin_tab_restore(Instant::now());
    assert!(app.restore.pending.is_empty());
    assert_eq!(app.tabs.list.len(), before);
}

#[test]
fn closing_keeps_an_unanswered_offer_and_a_crashed_first_windows_tabs_beside_the_open_ones() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-exit-union");
    let text = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &text).unwrap();
    app.restore.load_snapshot(&file).unwrap();
    app.restore.pending = decode(&text);
    // The offer is not answered; a new tab is opened and the window closed.
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    app.save_tab_restore().unwrap();
    let rows = decode(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(rows.iter().map(|r| (r.id.as_str(), r.active)).collect::<Vec<_>>(), [(B, true), (A, false)]);
    // Dismissed, it goes: the next close saves the open tab alone.
    app.dismiss_tab_restore();
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [B]);

    // A second window that took a crashed first window's place closes: the first's tabs stay.
    let Fixture { _scratch: _keep2, mut app, file } = fixture("cs-autosave-exit-carried");
    std::fs::write(&file, &text).unwrap();
    app.restore.second_window = true;
    open_tab(&mut app, B);
    CHANNEL_FREE.with(|free| free.set(true));
    let now = Instant::now();
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    CHANNEL_FREE.with(|free| free.set(false));
    assert!(!app.restore.second_window);
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [B, A]);
    // Also when it has no tab left of its own.
    app.tabs.list.clear();
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [A]);
    // One of them opened in this window and closed again is closed: it leaves the file.
    let reopened = open_tab(&mut app, A);
    app.autosave_tabs().unwrap();
    assert_eq!(saved(&file), [A], "once, now as this window's tab");
    app.tabs.list.retain(|t| t.id != reopened);
    assert!(app.autosave_tabs().unwrap());
    assert!(saved(&file).is_empty());
    // Dismissing forgets them too.
    let Fixture { _scratch: _keep3, mut app, file } = fixture("cs-autosave-exit-carried-dismiss");
    std::fs::write(&file, &text).unwrap();
    app.restore.second_window = true;
    CHANNEL_FREE.with(|free| free.set(true));
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    CHANNEL_FREE.with(|free| free.set(false));
    assert_eq!(saved(&file), [A]);
    app.dismiss_tab_restore();
    open_tab(&mut app, B);
    assert!(app.autosave_tabs().unwrap());
    assert_eq!(saved(&file), [B]);
}

fn side_files(file: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("terminal-tabs-window-"))
        .collect();
    names.sort();
    names
}

#[test]
fn a_second_windows_tabs_survive_a_crash_in_its_own_file_and_closing_it_removes_the_file() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-side");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.load_snapshot(&file).unwrap();
    app.restore.second_window = true;
    let now = Instant::now();
    // No tabs: no file.
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert!(side_files(&file).is_empty());
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first, "the first window's file is untouched");
    assert_eq!(side_files(&file).len(), 2, "its own file and the lock: {:?}", side_files(&file));
    // A first window starting meanwhile leaves a running window's file alone.
    let start = |mode: RestoreTabs| {
        let mut next = AppState::new(Source::Demo, None, Default::default());
        next.source = app_source(&file);
        next.win_file.restore_tabs = mode;
        next.autosave.inline = true;
        next.load_tab_restore();
        next
    };
    let other = start(RestoreTabs::Ask);
    assert_eq!(other.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    drop(other);

    // Closed: the file goes, as a second window's tabs are not kept when it is closed.
    app.autosave_closed();
    assert!(side_files(&file).is_empty());

    // Again, and this time it ends without closing (the PC froze): the file stays.
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert_eq!(side_files(&file).len(), 2);
    drop(app);
    // The next first window offers its tabs beside the first window's, each once.
    let mut next = start(RestoreTabs::Ask);
    let offered: Vec<_> = next.restore.pending.iter().map(|r| (r.id.as_str(), r.active)).collect();
    assert_eq!(offered, [(A, true), (B, false)]);
    // The file goes only once the saved tabs hold them.
    assert_eq!(side_files(&file).len(), 2);
    next.autosave.due = Some(now);
    next.autosave_tick(now);
    assert_eq!(saved(&file), [A, B]);
    assert!(side_files(&file).is_empty());
    drop(next);

    // With tabs never reopened, what an ended window left is only removed.
    let mut again = start(RestoreTabs::Ask);
    again.restore.second_window = true;
    again.restore.pending.clear();
    open_tab(&mut again, B);
    again.autosave.due = Some(now);
    again.autosave_tick(now);
    assert_eq!(side_files(&file).len(), 2);
    drop(again);
    let never = start(RestoreTabs::Never);
    assert!(never.restore.pending.is_empty());
    assert!(side_files(&file).is_empty());
}

#[test]
fn saved_tabs_that_cannot_be_read_are_never_written_over_and_are_offered_once_they_can_be() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-unread");
    // Another program holds the file (here: its place is a folder), so the start cannot read it.
    std::fs::create_dir_all(&file).unwrap();
    app.load_tab_restore();
    assert!(app.autosave.unread && app.restore.save_failed);
    let title = |app: &AppState| app.info.as_ref().map(|i| i.title().to_owned());
    assert_eq!(title(&app).as_deref(), Some(UNREAD_TITLE));
    app.info = None;
    // A tab is opened: nothing is written over the file that was not read; the tab is kept in
    // this window's own file instead, and the bar says that tabs are not being saved.
    open_tab(&mut app, B);
    let now = Instant::now();
    app.autosave.due = Some(now);
    assert!(app.autosave_tick(now));
    assert!(file.is_dir());
    assert_eq!(side_files(&file).len(), 2);
    assert_eq!(title(&app).as_deref(), Some(BLOCKED_TITLE));
    // Asked from the bar while it still cannot be read: said again, nothing changes.
    app.autosave_reread(now, true);
    assert!(app.autosave.unread);
    assert_eq!(title(&app).as_deref(), Some(UNREAD_TITLE));
    // The file can be read again: the next slow check reads it by itself, offers what it holds
    // and saves this window's tab beside it.
    std::fs::remove_dir(&file).unwrap();
    let text = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &text).unwrap();
    app.autosave.due = Some(now + SETTLE);
    app.autosave_tick(now + SETTLE);
    assert!(app.autosave.unread, "not before the slow check");
    app.autosave.due = Some(now + SAFETY);
    app.autosave_tick(now + SAFETY);
    assert!(!app.autosave.unread && !app.restore.save_failed);
    assert!(app.info.is_none(), "the notice goes");
    assert_eq!(app.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    assert_eq!(saved(&file), [B, A]);
    // Its own file is no longer needed once the saved tabs hold its tab.
    app.autosave.due = Some(now + SAFETY);
    app.autosave_tick(now + SAFETY);
    assert!(side_files(&file).is_empty());
}

#[test]
fn a_window_that_never_could_read_the_saved_tabs_leaves_its_own_at_its_close() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-unread-close");
    std::fs::create_dir_all(&file).unwrap();
    app.load_tab_restore();
    // Tabs are opened and the window is closed before any check ran: its file holds them.
    open_tab(&mut app, A);
    open_tab(&mut app, B);
    app.autosave_closed();
    drop(app);
    assert_eq!(side_files(&file).len(), 2);
    // The next start can read the saved tabs (none) and offers what that window left.
    std::fs::remove_dir(&file).unwrap();
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert_eq!(next.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A, B]);
}

#[test]
fn a_close_that_stopped_at_a_failed_save_does_not_end_the_saves_while_the_window_runs() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-after-exit-failure");
    open_tab(&mut app, A);
    assert!(app.autosave_tabs().unwrap());
    // The close failed at both files and the user went on working.
    app.restore.save_failed = true;
    app.restore.window_save_failed = true;
    open_tab(&mut app, B);
    app.win_file.w += 10.0;
    assert!(app.autosave_tabs().unwrap());
    assert!(app.autosave_window().unwrap());
    assert_eq!(saved(&file), [A, B]);
    // The close itself still passes at the second try, as its message says.
    assert!(app.restore.save_failed && app.restore.window_save_failed);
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
    assert_eq!(saved_id(t, false), None, "the exit's save keeps no unverified id");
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

#[test]
fn an_offer_ignored_run_after_run_stays_small_instead_of_growing_with_every_run() {
    let Fixture { _scratch: _keep, app, file } = fixture("cs-offer-ignored");
    drop(app);
    let folder = std::env::temp_dir();
    // What an earlier run left: a session, an OpenCode tab and a new conversation's draft.
    let draft = crate::view::chat::Draft { text: "typed and not sent".into(), files: vec![], shell: false };
    let fresh = Entry { id: String::new(), draft: Some(draft), ..row(A) };
    std::fs::write(&file, super::super::encode([row(A), Entry::opencode(folder.clone(), false), fresh])).unwrap();
    let id = |run: usize, n: usize| format!("{:08x}-0000-0000-0000-00000000000{n}", run + 1);
    let mut offered = Vec::new();
    for run in 0..30 {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = app_source(&file);
        app.autosave.inline = true;
        app.load_tab_restore();
        app.scanned = true;
        offered.push(app.restore.pending.len());
        // The offer is left unanswered: two sessions and an OpenCode tab are opened instead,
        let (one, two) = (id(run, 1), id(run, 2));
        open_tab(&mut app, &one);
        open_tab(&mut app, &two);
        let new = NewTab { label: "oc".into(), color: [0; 3], session: None, account: None };
        let code = app.tabs.open(new, Term::empty((8, 4)));
        app.tabs.get_mut(code).unwrap().opencode = Some(folder.clone());
        // saved while the window runs and again, the same, when it closes.
        assert!(app.autosave_tabs().unwrap());
        let running = std::fs::read_to_string(&file).unwrap();
        app.save_tab_restore().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), running, "run {run}");
    }
    // The first runs still offer what the earlier run left; after three ignored offers a row is
    // gone, so from then on the offer is the tabs of the last three runs and no more.
    assert_eq!(offered[..4], [3, 5, 7, 7]);
    assert!(offered[4..].iter().all(|&n| n == 7), "{offered:?}");
    let text = std::fs::read_to_string(&file).unwrap();
    let rows = decode(&text);
    assert_eq!(rows.len(), 9, "{text}");
    assert_eq!(rows.iter().filter(|r| r.opencode).count(), 1, "one OpenCode tab for the folder");
    assert!(!rows.iter().any(|r| r.fresh() || r.id == A), "what was ignored three times has left");
    let counts: Vec<u8> = rows.iter().map(|r| r.offered).collect();
    assert_eq!(counts, [0, 0, 0, 1, 1, 2, 2, 3, 3], "the open tabs first, then the older the later");
}

#[test]
fn the_offer_leaves_out_rows_ignored_before_for_its_limit_and_rows_whose_session_is_gone() {
    use super::super::offer::{OFFER_CAP, OFFERS_MAX, bound};
    let numbered = |n: usize, offered: u8| Entry { offered, ..row(&format!("{n:08x}-0000-0000-0000-000000000000")) };
    // Tabs that were open when a window last ended are all offered, however many.
    let open: Vec<Entry> = (0..OFFER_CAP + 10).map(|n| numbered(n, 0)).collect();
    assert_eq!(bound(open.clone()), open);
    // Rows ignored before make room, the oldest (the last) first; one ignored often enough is
    // not offered at all.
    let mut rows: Vec<Entry> = (0..5).map(|n| numbered(n, 0)).collect();
    rows.extend((5..40).map(|n| numbered(n, 1)));
    rows.push(numbered(40, OFFERS_MAX));
    rows.push(numbered(41, 0));
    let kept = bound(rows.clone());
    assert_eq!(kept.len(), OFFER_CAP);
    assert_eq!(kept[..OFFER_CAP - 1], rows[..OFFER_CAP - 1], "the newest stay, in their order");
    assert_eq!(kept.last(), Some(&numbered(41, 0)), "a tab that was open is never left out");
    // The count goes through the file; an open tab is written without one.
    let text = super::super::encode([numbered(1, 2), numbered(2, 0)]);
    assert!(text.contains(r#""offered":2"#) && text.matches("offered").count() == 1, "{text}");
    assert_eq!(decode(&text).iter().map(|r| r.offered).collect::<Vec<_>>(), [2, 0]);
    // An OpenCode tab of a folder that is open again is the same tab.
    let folder = std::env::temp_dir();
    let code = Entry::opencode(folder.clone(), false);
    assert_eq!(union(vec![code.clone()], [code.clone(), row(A), row(A)]).len(), 2);
    assert_eq!(union(vec![code.clone(), code.clone()], []).len(), 2, "two open tabs stay two");

    // A session deleted since leaves the offer after a scan. A scan that found nothing proves
    // nothing, and a row with a draft stays for its text.
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let draft = crate::view::chat::Draft { text: "kept".into(), files: vec![], shell: false };
    let with_draft = Entry { draft: Some(draft), ..row(B) };
    app.restore.pending = [row(A), with_draft.clone()].into();
    app.apply_scan(Default::default());
    assert_eq!(app.restore.pending.len(), 2);
    app.apply_scan(crate::demo::scan(&app.config));
    assert_eq!(app.restore.pending, std::slice::from_ref(&with_draft));
    let known = Entry { id: app.sessions[0].id.clone(), ..row(A) };
    app.restore.pending = [known.clone(), row(A), code.clone(), with_draft.clone()].into();
    app.prune_tab_offer();
    assert_eq!(app.restore.pending, [known, code, with_draft]);
}

#[test]
fn a_second_window_closed_moments_after_the_first_ended_keeps_the_first_windows_tabs() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-exit-inherit");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    // Its start could not read the saved tabs either.
    app.autosave.unread = true;
    app.restore.save_failed = true;
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    // The first window ended without closing, and this one is closed before a slow check took
    // its place: the exit claims the channel and comes through here, then saves.
    app.inherit_tab_restore();
    assert!(!app.restore.second_window);
    assert!(!app.autosave.unread && !app.restore.save_failed, "read now: it saves like a first window");
    app.save_tab_restore().unwrap();
    let rows = decode(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(rows.iter().map(|r| (r.id.as_str(), r.active)).collect::<Vec<_>>(), [(B, true), (A, false)]);
    // The saves while it runs on (the close was cancelled) keep them too.
    let third = "33333333-0000-0000-0000-000000000000";
    open_tab(&mut app, third);
    assert!(app.autosave_tabs().unwrap());
    assert_eq!(saved(&file), [B, third, A]);

    // With no tab of its own it leaves the file as the first window wrote it.
    let Fixture { _scratch: _keep2, mut app, file } = fixture("cs-autosave-exit-inherit-empty");
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    app.inherit_tab_restore();
    app.save_tab_restore().unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
}

#[test]
fn a_claim_whose_read_fails_makes_a_first_window_that_writes_nothing_until_it_can_read() {
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-claim-unread");
    // The file cannot be read (its place is a folder), and it is tried again before that counts.
    std::fs::create_dir_all(&file).unwrap();
    app.restore.second_window = true;
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    app.inherit_tab_restore();
    // The channel is held, so this is the first window: never a second one for good.
    assert!(!app.restore.second_window);
    assert!(app.autosave.unread && app.restore.save_failed && app.autosave.carry_when_read);
    // Nothing is written over the file; the tab is kept in the window's own file.
    let now = Instant::now();
    app.autosave.due = Some(now);
    assert!(app.autosave_tick(now), "the bar says that tabs are not being saved");
    assert!(file.is_dir());
    assert_eq!(side_files(&file).len(), 2);
    // Once the file can be read its rows are kept beside this window's tab, not offered.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, &first).unwrap();
    app.autosave.due = Some(now + SAFETY);
    app.autosave_tick(now + SAFETY);
    assert!(!app.autosave.unread && !app.restore.save_failed && !app.autosave.carry_when_read);
    assert!(app.restore.pending.is_empty());
    assert_eq!(app.autosave.carried().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    assert_eq!(saved(&file), [B, A]);

    // A read that fails once and then works (another program let go of the file) is a plain claim.
    let Fixture { _scratch: _keep2, mut app, file } = fixture("cs-autosave-claim-retry");
    std::fs::create_dir_all(&file).unwrap();
    app.restore.second_window = true;
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, &first).unwrap();
    // The first read fails by a fault hook (no timing), the second works.
    READ_FAILS.with(|n| n.set(1));
    app.inherit_tab_restore();
    assert!(!app.restore.second_window && !app.autosave.unread && !app.autosave.carry_when_read);
    assert_eq!(app.autosave.carried().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    assert_eq!(READ_FAILS.with(|n| n.get()), 0);

    // Three reads that fail are all that is tried: a readable file is still left unread for now.
    let Fixture { _scratch: _keep3, mut app, file } = fixture("cs-autosave-claim-three");
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    READ_FAILS.with(|n| n.set(3));
    app.inherit_tab_restore();
    assert!(!app.restore.second_window && app.autosave.unread && app.autosave.carry_when_read);
    assert_eq!(READ_FAILS.with(|n| n.get()), 0);
    let now = Instant::now();
    app.autosave_reread(now, false);
    assert!(!app.autosave.unread);
    assert_eq!(app.autosave.carried().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
}

#[test]
fn the_exit_of_a_second_window_after_the_first_ended_saves_through_the_one_wiring() {
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    let free = |on: bool| CHANNEL_FREE.with(|free| free.set(on));
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-exit-saves");
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    let tab = open_tab(&mut app, B);
    app.tabs.active = Some(tab);
    // The first window still holds the channel: the exit writes nothing of the tabs.
    assert!(app.exit_saves().is_ok());
    assert!(app.restore.second_window);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    // It has gone: this window takes its place and saves its tabs with the first window's beside.
    free(true);
    assert!(app.exit_saves().is_ok());
    free(false);
    assert!(!app.restore.second_window);
    assert_eq!(saved(&file), [B, A]);
    assert!(app.source.window_file().unwrap().is_file(), "window.ini is written first");

    // window.ini that cannot be written stops the close once; the next try goes on.
    let Fixture { _scratch: _keep2, mut app, file } = fixture("cs-autosave-exit-window-fails");
    std::fs::create_dir_all(app.source.window_file().unwrap()).unwrap();
    open_tab(&mut app, A);
    assert!(matches!(app.exit_saves(), Err(crate::app::ExitStop::Window(_))));
    assert!(app.restore.window_save_failed && !file.exists(), "the tabs are not reached");
    assert!(app.exit_saves().is_ok());
    assert_eq!(saved(&file), [A]);

    // Saved tabs that cannot be read when the claim is made: the exit goes on, writes nothing
    // over the file and leaves its tabs in the window's own file for the next start.
    let Fixture { _scratch: _keep3, mut app, file } = fixture("cs-autosave-exit-unread");
    std::fs::create_dir_all(&file).unwrap();
    app.restore.second_window = true;
    open_tab(&mut app, B);
    free(true);
    assert!(app.exit_saves().is_ok());
    free(false);
    app.autosave_closed();
    assert!(file.is_dir());
    assert_eq!(side_files(&file).len(), 2, "its tabs stay in its file");
}

#[test]
fn a_failed_reopen_never_drops_a_draft_silently() {
    let draft = |text: &str| crate::view::chat::Draft { text: text.into(), files: vec![], shell: false };
    // A session that is gone: kept as a new conversation in its folder with the draft.
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let gone = Entry { draft: Some(draft("typed, not sent")), active: true, ..row(A) };
    let plain = Entry { cwd: std::env::temp_dir(), ..row(B) };
    app.restore.pending = [gone.clone(), plain].into();
    app.begin_tab_restore(Instant::now());
    assert_eq!(app.restore.kept.len(), 1, "a row without a draft is not kept");
    let kept = &app.restore.kept[0];
    assert!(kept.fresh() && kept.draft == Some(draft("typed, not sent")) && kept.account == "main");
    let rows = app.rows_to_save(Vec::new());
    assert_eq!(rows, std::slice::from_ref(kept), "saved beside the open tabs");
    let text = super::super::encode(rows);
    assert!(text.contains(r#""kind":"new""#) && text.contains("typed, not sent"), "{text}");
    // Dismissing the offer is what lets it go.
    app.dismiss_tab_restore();
    assert!(app.rows_to_save(Vec::new()).is_empty());

    // A new conversation that cannot be started (no such account): kept as it was, in the file
    // that the next check writes, and offered again at the next start.
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-kept-draft");
    let fresh = Entry { id: String::new(), account: "nobody".into(), draft: Some(draft("first message")), ..row(A) };
    app.restore.pending = [fresh.clone()].into();
    app.scanned = true;
    app.begin_tab_restore(Instant::now());
    assert_eq!(app.restore.kept, std::slice::from_ref(&fresh));
    assert!(app.restore.pending.is_empty() && app.tabs.list.is_empty());
    assert!(app.autosave_tabs().unwrap());
    let rows = decode(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(rows, std::slice::from_ref(&fresh));
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert_eq!(next.restore.pending, [fresh]);

    // One that is open in another tab gives its draft to that tab's empty box.
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.tabs.get_mut(tab).unwrap().session = Some(A.into());
    let open = Entry { draft: Some(draft("older text")), ..row(A) };
    assert!(app.keep_draft(&open, super::super::ALREADY_OPEN));
    assert_eq!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.draft(), Some(draft("older text")));
    assert!(app.restore.kept.is_empty());

    // The box is not empty: the older draft goes after what is there, a blank line between.
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.tabs.get_mut(tab).unwrap().session = Some(A.into());
    box_of(&mut app, tab).restore_draft(draft("newer text"));
    let open = Entry { draft: Some(draft("older text")), ..row(A) };
    assert!(app.keep_draft(&open, super::super::ALREADY_OPEN));
    assert_eq!(box_of(&mut app, tab).draft(), Some(draft("newer text\n\nolder text")));
    assert!(app.restore.kept.is_empty());
    // A box that cannot take it (a shell command in it) keeps the row as a new conversation.
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.tabs.get_mut(tab).unwrap().session = Some(A.into());
    let shell = crate::view::chat::Draft { text: "ls".into(), files: vec![], shell: true };
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(shell.clone());
    assert!(app.keep_draft(&open, super::super::ALREADY_OPEN));
    assert_eq!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.draft(), Some(shell));
    assert_eq!(app.restore.kept.len(), 1);
    assert!(app.restore.kept[0].fresh() && app.restore.kept[0].draft == open.draft);
}

#[test]
fn a_tab_that_opens_without_a_message_box_keeps_the_draft() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let new = NewTab { label: "t".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) };
    let tab = app.tabs.open(new, Term::empty((8, 4)));
    assert!(app.tabs.get(tab).unwrap().pane.is_none());
    let draft = crate::view::chat::Draft { text: "typed".into(), files: vec![], shell: false };
    let item = Entry { draft: Some(draft.clone()), ..row(A) };
    app.restore_tab_extras(tab, &item);
    assert_eq!(app.restore.kept.len(), 1);
    let kept = &app.restore.kept[0];
    assert!(kept.fresh() && kept.draft == Some(draft), "a new conversation row: no open tab can shadow it");
    assert!(app.restore.failures.iter().any(|f| f.contains("draft is kept")));
    // Without a draft nothing is kept.
    app.restore.kept.clear();
    app.restore_tab_extras(tab, &row(A));
    assert!(app.restore.kept.is_empty());
}

#[test]
fn a_new_conversation_row_reopens_with_its_draft_active_and_layout() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "back in the box".into(), files: vec![], shell: false };
    let item = Entry { id: String::new(), draft: Some(draft.clone()), chat: Some(true), active: true, ..row(A) };
    app.fresh_opened(tab, &item);
    assert_eq!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.draft(), Some(draft));
    assert_eq!(app.restore.active, Some(tab));
}

#[test]
fn a_session_tab_is_never_saved_as_a_new_conversation_row() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "typed".into(), files: vec![], shell: false };
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(draft);
    // A session it was opened with, not verified (the exit's scan did not confirm it).
    app.tabs.get_mut(tab).unwrap().session = Some(A.into());
    // Saved under that id, marked unverified, with its draft: the text is never lost.
    let exit = rows(&app.tabs, false);
    assert_eq!((exit.len(), exit[0].id.as_str(), exit[0].unverified), (1, A, true));
    assert_eq!(exit[0].draft.as_ref().unwrap().text, "typed");
    assert!(!exit[0].fresh());
    let text = super::super::encode(exit.clone());
    assert!(text.contains(r#""unverified":true"#) && !text.contains("\"kind\":\"new\""), "{text}");
    assert_eq!(Vec::from(decode(&text)), exit, "through the file and back");
    assert!(!super::super::encode(rows(&app.tabs, true)).contains("unverified"), "the running save has none");
    // The same for one that was moved on by `/clear` and has no transcript yet.
    let t = app.tabs.get_mut(tab).unwrap();
    (t.session, t.last_verified) = (None, Some(A.into()));
    assert_eq!(rows(&app.tabs, false).iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    // A tab that never had one is a new conversation, as before.
    app.tabs.get_mut(tab).unwrap().last_verified = None;
    assert!(rows(&app.tabs, false)[0].fresh());
}

#[test]
fn the_text_an_in_place_handover_stages_is_not_the_tabs_draft() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.tabs.get_mut(tab).unwrap().resume_id = Some(A.into());
    let job = |stage, prompt: &str| crate::handover_in_place::InPlace {
        from_session: A.into(),
        from_name: "Old".into(),
        name: "Old".into(),
        prompt: prompt.into(),
        saved: std::path::PathBuf::from("h.md"),
        file_prompt: false,
        cwd: std::path::PathBuf::from("."),
        basis: 0,
        pending_auto: None,
        auto_basis: None,
        stage,
        since: Instant::now(),
        delete_original: false,
        goal: None,
        token: crate::handover_in_place::token(),
        seen: Default::default(),
        linked: None,
    };
    let text = "## Goal\n\nKeep going.";
    let staged = crate::view::chat::Draft { text: text.into(), files: vec![], shell: false };
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(staged);
    let draft = |app: &AppState| rows(&app.tabs, true)[0].draft.clone();
    assert!(draft(&app).is_some(), "without a handover it is the user's text");
    app.tabs.get_mut(tab).unwrap().in_place = Some(job(crate::handover_in_place::Stage::Sending, text));
    assert_eq!(rows(&app.tabs, true).len(), 1, "the tab is saved");
    assert_eq!(draft(&app), None, "the staged first message is not a draft");
    // Another text in the box while a handover runs is the user's own.
    app.tabs.get_mut(tab).unwrap().in_place = Some(job(crate::handover_in_place::Stage::Sending, "other"));
    assert!(draft(&app).is_some());
    app.tabs.get_mut(tab).unwrap().in_place = Some(job(crate::handover_in_place::Stage::Clear, text));
    assert!(draft(&app).is_some(), "before the message is staged it is the user's");
}

#[test]
fn an_ended_tab_leaves_the_running_save_after_a_minute() {
    let mut tabs = crate::tabs::Tabs::default();
    let exit = mdshared_pty::Exit { code: Some(0), signal: None };
    let new = NewTab { label: "t".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) };
    let tab = tabs.open(new, Term::empty((8, 4)));
    let t = tabs.get_mut(tab).unwrap();
    t.cwd = Some(std::env::temp_dir());
    t.term.finish(exit);
    assert!(t.term.ended_at.is_some(), "the end is dated");
    let code =
        tabs.open(NewTab { label: "oc".into(), color: [0; 3], session: None, account: None }, Term::empty((8, 4)));
    let t = tabs.get_mut(code).unwrap();
    t.opencode = Some(std::env::temp_dir());
    t.term.finish(exit);
    assert_eq!(rows(&tabs, true).len(), 2, "just ended: kept for a Windows shutdown");
    let long_ago = Instant::now().checked_sub(Duration::from_secs(61)).expect("the clock has run for a minute");
    tabs.get_mut(code).unwrap().term.ended_at = Some(long_ago);
    assert_eq!(rows(&tabs, true).iter().map(|r| r.opencode).collect::<Vec<_>>(), [false]);
    tabs.get_mut(tab).unwrap().term.ended_at = Some(long_ago);
    assert!(rows(&tabs, true).is_empty());
}

#[test]
fn files_left_aside_are_offered_while_the_saved_tabs_cannot_be_read_and_once_each() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-orphans-unread");
    // A window that ended without closing left its tabs, and its lock is free.
    let left = file.with_file_name("terminal-tabs-window-7-1.json");
    std::fs::write(&left, super::super::encode([row(B)])).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-7-1.json.lock"), "").unwrap();
    // The saved tabs cannot be read.
    std::fs::create_dir_all(&file).unwrap();
    app.load_tab_restore();
    assert!(app.autosave.unread);
    assert_eq!(app.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [B]);
    // Looked at again, the file is held by this window: no second row for it.
    app.offer_loaded();
    assert_eq!(app.restore.pending.len(), 1);
    // The saved tabs can be read, and hold the same tab and another: each once, theirs first.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, super::super::encode([row(A), row(B)])).unwrap();
    let now = Instant::now();
    app.autosave_reread(now, true);
    assert!(!app.autosave.unread);
    assert_eq!(app.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A, B]);
    // The file left aside goes only once the saved tabs hold its rows.
    assert!(left.exists());
    open_tab(&mut app, "33333333-0000-0000-0000-000000000000");
    app.autosave.due = Some(now);
    app.autosave_tick(now);
    assert!(!left.exists());
    assert_eq!(saved(&file).len(), 3);
}

#[test]
fn an_unverified_row_resumes_its_session_with_the_draft_or_keeps_the_draft_as_a_new_conversation() {
    let draft = crate::view::chat::Draft { text: "typed before the exit".into(), files: vec![], shell: false };
    let unverified = |id: &str| Entry { draft: Some(draft.clone()), unverified: true, ..row(id) };
    // The session exists: the tab that reopens gets the draft in its box.
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.restore_tab_extras(tab, &unverified(A));
    assert_eq!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.draft(), Some(draft.clone()));
    assert!(app.restore.kept.is_empty());
    // The session is gone: kept as a new conversation in its folder, not marked.
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    app.restore.pending = [unverified(A)].into();
    app.begin_tab_restore(Instant::now());
    let kept = &app.restore.kept;
    assert_eq!(kept.len(), 1);
    assert!(kept[0].fresh() && !kept[0].unverified && kept[0].draft == Some(draft));
    assert!(app.rows_to_save(Vec::new())[0].fresh());
}

fn box_of(app: &mut AppState, tab: u64) -> &mut crate::view::chat::Chat {
    &mut app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat
}
