//! The window's tab identity without `/proc` walks or sleeps on its thread: `identify_tabs`
//! decides on the process list the running poll read, and `recheck_tab_identity` reads only the
//! tab's own records.

use std::path::Path;
use std::time::{Duration, Instant};

use super::process::{LISTS_READ, Snapshot};
use super::*;
use crate::tabs::NewTab;
use crate::term::Term;

const A: &str = "11111111-0000-0000-0000-000000000000";

fn lists_read() -> usize {
    LISTS_READ.with(std::cell::Cell::get)
}

/// A tab with a waiting process in `cwd` as account `main`, with a new session's pane that
/// finds its transcript under `cli` (written, so the pane can take the session as verified).
fn sleeping_tab(app: &mut AppState, cli: &Path, cwd: &Path) -> (u64, u32) {
    let mut launch = claude_switch_core::launch::shell(cwd);
    #[cfg(windows)]
    {
        launch.program =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        launch.args = vec!["/d".into(), "/k".into()];
    }
    #[cfg(not(windows))]
    {
        launch.program = "sleep".into();
        launch.args = vec!["30".into()];
    }
    let term = Term::spawn(&crate::term::command(&launch), (80, 24), || {}).unwrap();
    let new = NewTab { label: "Sfera".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = app.tabs.open(new, term);
    let transcript = crate::view::handover_transcript(cli, cwd, A);
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, b"{}\n").unwrap();
    let source = crate::view::model::Source::Discover {
        config: cli.to_owned(),
        cwd: cwd.to_owned(),
        started: std::time::UNIX_EPOCH,
        verified: Default::default(),
        beside: None,
    };
    let pane = app.new_session_pane(source, cwd.to_owned());
    let t = app.tabs.get_mut(tab).unwrap();
    t.cwd = Some(cwd.to_owned());
    t.pane = Some(pane);
    let pid = t.term.pty.as_ref().unwrap().pid();
    (tab, pid)
}

/// Claude Code's program name as the system's process list gives it.
const CLAUDE: &str = if cfg!(windows) { "claude.exe" } else { "claude" };

fn record(pid: u32, cwd: &Path) -> Running {
    Running { session_id: A.into(), pid, app: App::Cli, account: "main".into(), cwd: cwd.to_owned(), version: None }
}

#[test]
fn an_ended_tab_is_decided_on_the_polls_process_list_read_after_it_ended_and_never_reads_one() {
    let scratch = crate::testing::Scratch::created("cs-identity-poll-list");
    let cwd = scratch.to_path_buf();
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let (tab, pid) = sleeping_tab(&mut app, &scratch.join("cli"), &cwd);
    app.running = vec![record(pid, &cwd)];
    let before = Snapshot::of(&[(pid, 1, CLAUDE)], Instant::now());
    std::thread::sleep(Duration::from_millis(2));
    // Its terminal is taken as ended while its process runs on.
    app.tabs.get_mut(tab).unwrap().term.finish(mdshared_pty::Exit { code: Some(0), signal: None });
    assert!(app.tabs.get(tab).unwrap().lost_unsettled());
    assert!(app.wants_processes(), "the running poll is asked for the list");
    let reads = lists_read();

    // No list yet: nothing is let go, nothing identified.
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.end_checked, t.resume_id.as_deref()), (None, false, None));
    // A list read before it ended lists the process that ran in the terminal then: not used.
    app.restore.processes = Some(before);
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.end_checked), (None, false));

    // Read after it ended and listing it as a Claude Code: kept as lost, and identified.
    app.restore.processes = Some(Snapshot::of(&[(pid, 1, CLAUDE)], Instant::now()));
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.resume_id.as_deref()), (Some(pid), Some(A)));
    assert!(app.wants_processes(), "still looked at until its process is gone");

    // A later list without it: let go.
    app.restore.processes = Some(Snapshot::of(&[(1, 0, "init")], Instant::now()));
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.end_checked), (None, true));
    assert!(!t.lost_unsettled());
    assert_eq!(lists_read(), reads, "the window's thread read no process list");

    let _ = app.tabs.get(tab).unwrap().term.pty.as_ref().unwrap().kill();
    app.tabs.list.clear();
}

#[test]
fn the_running_poll_reads_the_process_list_only_when_asked() {
    let source = Source::Demo;
    let config = crate::demo::config();
    let asked = source.activity(&config, Default::default(), Default::default(), true);
    let list = asked.processes.expect("read when asked");
    assert!(list.processes.read() && list.processes.describe(std::process::id()).is_some());
    let reads = lists_read();
    assert!(source.activity(&config, Default::default(), Default::default(), false).processes.is_none());
    assert_eq!(lists_read(), reads);
    // What the poll read is what the window decides on next.
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_activity(crate::source::ActivityScan {
        running: Vec::new(),
        updates: Vec::new(),
        native_locked: Default::default(),
        processes: Some(list),
    });
    assert!(app.restore.processes.as_ref().is_some_and(|s| s.processes.read()));
}

#[cfg(unix)]
#[test]
fn a_recheck_reads_only_the_tabs_own_records_without_waiting_and_merges_them() {
    let scratch = crate::testing::Scratch::created("cs-identity-recheck");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let cwd = scratch.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut app = AppState::new(Source::Real(roots), None, Default::default());
    let cli = app.config.accounts[0].cli_dir.clone();
    assert_eq!(app.config.accounts[0].slug, "main");
    let (tab, pid) = sleeping_tab(&mut app, &cli, &cwd);
    let sessions = cli.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    // Another live process's record, half written: a full scan cannot finish, and would wait for it.
    let me = std::process::id();
    std::fs::write(sessions.join(format!("{me}.json")), "{\"pid\":").unwrap();
    // The tab's own record.
    let own = serde_json::json!({"pid": pid, "sessionId": A, "cwd": cwd, "entrypoint": "cli"}).to_string();
    std::fs::write(sessions.join(format!("{pid}.json")), &own).unwrap();
    let other = Running {
        session_id: "other".into(),
        pid: 7,
        app: App::Cli,
        account: "main".into(),
        cwd: cwd.clone(),
        version: None,
    };
    app.running = vec![other.clone()];
    let reads = lists_read();

    let started = Instant::now();
    assert_eq!(app.recheck_tab_identity(tab).as_deref(), Some(A));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(lists_read(), reads, "no process list read on the window's thread");
    assert_eq!(app.running, [other, record(pid, &cwd)], "the tab's record merged in, the rest kept");

    // The tab's own record cannot be read: it cannot be told.
    std::fs::write(sessions.join(format!("{pid}.json")), "{").unwrap();
    assert_eq!(app.recheck_tab_identity(tab), None);

    let _ = app.tabs.get(tab).unwrap().term.pty.as_ref().unwrap().kill();
    app.tabs.list.clear();
}

#[test]
fn merged_records_replace_those_of_the_same_processes_in_a_scans_order() {
    let at = |id: &str, pid, account: &str| Running {
        session_id: id.into(),
        pid,
        app: App::Cli,
        account: account.into(),
        cwd: Default::default(),
        version: None,
    };
    let mut running = vec![at("a", 3, "main"), at("old", 5, "main"), at("w", 1, "work")];
    super::merge_running(&mut running, &[5, 9], vec![at("new", 5, "main"), at("x", 9, "alt")]);
    let got: Vec<&str> = running.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(got, ["x", "a", "new", "w"]);
    super::merge_running(&mut running, &[5], Vec::new());
    assert!(!running.iter().any(|r| r.pid == 5), "a record that is gone is let go");
}

/// Re-check of 79b6a388 (2026-12-17): a running poll that finds the records unchanged dates a
/// tab's session as named only from the tab's own process's record. Another process naming the
/// session the tab's own record no longer names does not.
#[test]
fn an_unchanged_poll_dates_only_a_tab_whose_own_record_names_its_session() {
    let scratch = crate::testing::Scratch::created("cs-identity-unchanged");
    let cwd = scratch.to_path_buf();
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let cli = scratch.join("cli");
    let (tab, pid) = sleeping_tab(&mut app, &cli, &cwd);
    let transcript = crate::view::handover_transcript(&cli, &cwd, A);
    let pane = app.new_session_pane(crate::view::model::Source::File(transcript), cwd.clone());
    app.tabs.get_mut(tab).unwrap().pane = Some(pane);
    let named = |app: &AppState| app.tabs.get(tab).unwrap().pane.as_ref().unwrap().named_ms();
    let poll = |app: &mut AppState, running: Vec<Running>| {
        app.apply_activity(crate::source::ActivityScan {
            running,
            updates: Vec::new(),
            native_locked: Default::default(),
            processes: None,
        })
    };
    let other = Running { pid: pid + 100_000, ..record(pid, &cwd) };
    app.running = vec![other.clone()];
    app.running_ids = [A.to_owned()].into();
    poll(&mut app, vec![other.clone()]);
    assert_eq!(named(&app), None, "another process names the session, not this tab's");
    let own = vec![other, record(pid, &cwd)];
    app.running = own.clone();
    let before = claude_switch_core::usage::now_ms() as i64;
    poll(&mut app, own);
    assert!(named(&app).is_some_and(|at| at >= before), "its own record, read by this poll");

    let _ = app.tabs.get(tab).unwrap().term.pty.as_ref().unwrap().kill();
    app.tabs.list.clear();
}

/// Re-check of 79b6a388 (2026-12-17): a synchronous read of the records is dated from when it
/// started, not from when it returned.
#[test]
fn a_synchronous_read_is_dated_from_its_start() {
    let before = claude_switch_core::usage::now_ms() as i64;
    let ((), at) = super::timed(|| std::thread::sleep(Duration::from_millis(60)));
    let after = claude_switch_core::usage::now_ms() as i64;
    assert!(at >= before && at <= after - 50, "{before} {at} {after}");
}

/// Re-check of a2bc7d4c (2026-12-17): rereading one tab's records (a rename or an identity check
/// in that tab) leaves when every other process's record was read as it was, so re-identifying
/// the other tabs from the merged records does not make their stale identity look fresh.
#[test]
fn a_record_read_for_another_process_leaves_this_ones_read_time() {
    let at = |id: &str, pid| Running {
        session_id: id.into(),
        pid,
        app: App::Cli,
        account: "main".into(),
        cwd: Default::default(),
        version: None,
    };
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.running = vec![at("a", 5), at("b", 9)];
    app.note_running_seen(None, 100);
    super::merge_running(&mut app.running, &[9], vec![at("b2", 9)]);
    app.note_running_seen(Some(&[9]), 200);
    let seen = |id, pid: u32| super::live_seen(&app.running, &app.running_seen, id, |p| p == pid);
    assert_eq!(seen("a", 5), Some(100), "the other tab's record keeps its read time");
    assert_eq!(seen("b2", 9), Some(200));
    assert_eq!(seen("a", 9), None, "another process's record says nothing of this tab");
    super::merge_running(&mut app.running, &[5], Vec::new());
    app.note_running_seen(Some(&[5]), 300);
    assert!(!app.running_seen.contains_key(&5), "a record that is gone is let go");
}
