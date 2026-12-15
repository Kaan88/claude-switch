//! The start-up update against a stand-in `claude` (a batch file answering `--version` and
//! `install <version>`) and a list served from a folder or a stand-in transport. The real Claude
//! Code is never run, installed or updated here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_app::update::Version;

use super::*;
use crate::source::Source;
use crate::testing::Scratch;
use crate::winfile::{RestoreTabs, WindowFile};

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

/// A stand-in program's file name: a batch file on Windows, a shell script elsewhere.
const PROGRAM: &str = if cfg!(windows) { "claude.cmd" } else { "claude" };

/// Writes a stand-in program at `path`: the batch `windows` text there, else the `sh` text (made
/// executable).
fn program_at(path: &Path, windows: &str, unix: &str) {
    if cfg!(windows) {
        std::fs::write(path, windows).unwrap();
    } else {
        std::fs::write(path, format!("#!/bin/sh\n{unix}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// The text of a stand-in that prints `line`.
fn says(line: &str) -> (String, String) {
    (format!("@echo {line}\r\n"), format!("echo '{line}'\n"))
}

/// A stand-in at `path` that prints `line`.
fn saying(path: &Path, line: &str) {
    let (windows, unix) = says(line);
    program_at(path, &windows, &unix);
}

/// A stand-in at `path` that waits about `secs` seconds, then prints `line`.
fn slow_saying(path: &Path, secs: u32, line: &str) {
    program_at(
        path,
        &format!("@ping -n {} 127.0.0.1 >nul\r\n@echo {line}\r\n", secs + 1),
        &format!("sleep {secs}\necho '{line}'\n"),
    );
}

/// A stand-in at `path` that fails with exit code 3.
fn failing(path: &Path) {
    program_at(path, "@exit /b 3\r\n", "exit 3\n");
}

/// A stand-in `claude` in `dir` ([`PROGRAM`]) that says `version`, records each call in
/// `calls.txt`, and installs by rewriting its version; a file `slow` makes the install wait,
/// `fail` makes it fail, `touch` makes it change the program's file, and `linger` makes it start a
/// process of its own (`linger`) that writes `late.txt` five seconds later (thirty with a file
/// `long`).
fn stand_in(dir: &Path, version: &str) -> PathBuf {
    let program = dir.join(PROGRAM);
    let windows = [
        "@echo off",
        ">>\"%~dp0calls.txt\" echo %*",
        "if \"%~1\"==\"--version\" goto version",
        "if \"%~1\"==\"install\" goto install",
        "exit /b 9",
        ":version",
        "type \"%~dp0version.txt\"",
        "exit /b 0",
        ":install",
        "echo Downloading %~2",
        // A process of its own the installer leaves running, holding the output's pipes.
        "if exist \"%~dp0linger\" start \"\" /b \"%~dp0linger.cmd\"",
        // Replacing the program: its file changes (same bytes, a new time).
        "if exist \"%~dp0touch\" pushd \"%~dp0\" & copy /b claude.cmd+,, >nul & popd",
        "if exist \"%~dp0slow\" ping -n 8 127.0.0.1 >nul",
        "if exist \"%~dp0fail\" goto fail",
        ">\"%~dp0version.txt\" echo %~2 (Claude Code)",
        "echo Installed %~2",
        "exit /b 0",
        ":fail",
        "echo Could not download %~2",
        "exit /b 1",
        "",
    ]
    .join("\r\n");
    let unix = r#"d=$(dirname "$0")
echo "$*" >>"$d/calls.txt"
case "$1" in
--version) cat "$d/version.txt"; exit 0 ;;
install)
    echo "Downloading $2"
    if [ -e "$d/linger" ]; then "$d/linger.sh" & fi
    if [ -e "$d/touch" ]; then touch "$0"; fi
    if [ -e "$d/slow" ]; then sleep 7; fi
    if [ -e "$d/fail" ]; then echo "Could not download $2"; exit 1; fi
    echo "$2 (Claude Code)" >"$d/version.txt"
    echo "Installed $2"
    exit 0 ;;
esac
exit 9
"#;
    program_at(&program, &windows, unix);
    let linger = [
        "@echo off",
        "if exist \"%~dp0long\" (ping -n 31 127.0.0.1 >nul) else (ping -n 6 127.0.0.1 >nul)",
        "echo late>\"%~dp0late.txt\"",
        "",
    ]
    .join("\r\n");
    let linger_unix = r#"d=$(dirname "$0")
if [ -e "$d/long" ]; then sleep 30; else sleep 5; fi
echo late >"$d/late.txt"
"#;
    program_at(&dir.join(if cfg!(windows) { "linger.cmd" } else { "linger.sh" }), &linger, linger_unix);
    let end = if cfg!(windows) { "\r\n" } else { "\n" };
    std::fs::write(dir.join("version.txt"), format!("{version} (Claude Code){end}")).unwrap();
    program
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls.txt"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// A folder serving `claude-code-ok.txt` with these versions.
fn served(dir: &Path, versions: &[&str]) -> String {
    let base = dir.join("mirror");
    std::fs::create_dir_all(&base).unwrap();
    let mut text = String::from("claude-code-ok: 1\nupdated: 2026-12-02\n");
    for v in versions {
        text.push_str(&format!("ok: {v}\n"));
    }
    std::fs::write(base.join(list::FILE), text).unwrap();
    base.display().to_string()
}

fn no_fetch() -> lookup::Fetch {
    Arc::new(|url, _| panic!("no address is asked here: {url}"))
}

fn seams(dir: &Path, program: Option<PathBuf>, running: Vec<String>) -> Seams {
    Seams {
        program,
        fetch: no_fetch(),
        running: Arc::new(move || running.clone()),
        remembered: Some(dir.join("claude-code-ok.json")),
        native: None,
        versions: None,
        version_limit: lookup::VERSION_LIMIT,
        own: None,
    }
}

fn ask(dir: &Path, base: String, program: Option<PathBuf>, fetch: lookup::Fetch, now_ms: u64) -> lookup::Ask {
    lookup::Ask {
        base,
        remembered: Some(dir.join("claude-code-ok.json")),
        program,
        own: None,
        own_version: None,
        native: None,
        versions: None,
        fetch,
        running: Arc::new(Vec::new),
        now_ms,
        limit: LOOKUP_LIMIT,
        version_limit: lookup::VERSION_LIMIT,
        cancel: Default::default(),
        install: true,
    }
}

/// Review of 0.1.21: a second window said "not checked" for a version while the first window's
/// lookup ran; the lookup's write of the file it read at its start dropped that, and the same
/// version was said again at the next start.
#[test]
fn the_lookup_keeps_a_version_another_window_said_while_it_ran() {
    let dir = Scratch::created("cs-cc-lookup-merge");
    let program = stand_in(&dir, "2.1.335");
    let base = served(&dir, &["2.1.333"]);
    let file = dir.join("claude-code-ok.json");
    let mut ask = ask(&dir, base, Some(program), no_fetch(), 10_000);
    ask.install = false;
    lookup::run(&ask, || {
        let mut other = list::Remembered::read(&file).unwrap_or_default();
        other.unchecked_said.push(v("2.1.340"));
        other.write(&file).unwrap();
    });
    let kept = list::Remembered::read(&file).unwrap();
    assert_eq!(kept.unchecked_said, [v("2.1.340")]);
    assert_eq!(kept.passed, [v("2.1.333")], "the lookup's own answer is written too");
}

#[test]
fn the_lookup_reads_the_list_and_the_version_and_remembers_both_for_the_next_start() {
    let dir = Scratch::created("cs-cc-lookup");
    let program = stand_in(&dir, "2.1.335");
    let base = served(&dir, &["2.1.333", "2.1.335"]);
    let mut listed = false;
    let answer = lookup::run(&ask(&dir, base.clone(), Some(program.clone()), no_fetch(), 10_000), || listed = true);
    assert!(listed);
    assert_eq!(answer.passed.unwrap(), [v("2.1.333"), v("2.1.335")]);
    assert!(answer.looked_up);
    assert_eq!(answer.installed.unwrap(), v("2.1.335"));
    assert_eq!(calls(&dir), ["--version"]);

    // A start an hour later with nothing to install asks neither the address nor the program
    // (still the same file).
    std::fs::remove_dir_all(dir.join("mirror")).unwrap();
    let later = lookup::run(&ask(&dir, base.clone(), Some(program.clone()), no_fetch(), 10_000 + 3_600_000), || {});
    assert_eq!(later.passed.unwrap(), [v("2.1.333"), v("2.1.335")]);
    assert!(!later.looked_up);
    assert_eq!(later.installed.unwrap(), v("2.1.335"));
    assert_eq!(calls(&dir).len(), 1, "the version was remembered");

    // Four hours later the address is asked again: it is gone, so the lookup fails, but what
    // was known is kept for the tabs' warning.
    let stale = lookup::run(&ask(&dir, base, Some(program), no_fetch(), 10_000 + 4 * 3_600_000), || {});
    assert!(stale.passed.unwrap_err().contains("could not be read"));
    assert_eq!(stale.known.passed, [v("2.1.333"), v("2.1.335")]);
}

#[test]
fn a_remembered_list_is_asked_again_before_an_install_and_a_withdrawn_version_is_not_installed() {
    let dir = Scratch::created("cs-cc-confirm");
    let program = stand_in(&dir, "2.1.333");
    let base = served(&dir, &["2.1.335"]);
    // Remembered with 2.1.335 while it was listed, and the lookup does not install by itself.
    let first = lookup::run(&ask(&dir, base.clone(), Some(program.clone()), no_fetch(), 10_000), || {});
    assert_eq!(first.passed.unwrap(), [v("2.1.335")]);
    // An hour later 2.1.335 has been withdrawn: the address is asked again, and only 2.1.333 counts.
    served(&dir, &["2.1.333"]);
    let later = lookup::run(&ask(&dir, base.clone(), Some(program.clone()), no_fetch(), 10_000 + 3_600_000), || {});
    assert!(later.looked_up, "asked again before an install");
    assert_eq!(later.passed.as_ref().unwrap(), &[v("2.1.333")]);
    assert_eq!(list::to_install(later.passed.as_ref().unwrap(), &v("2.1.333")), None);
    // When it cannot be asked, nothing is installed from the remembered list.
    let dir = Scratch::created("cs-cc-confirm-gone");
    let program = stand_in(&dir, "2.1.333");
    let base = served(&dir, &["2.1.335"]);
    let now_ms = claude_switch_core::usage::now_ms();
    lookup::run(&ask(&dir, base.clone(), Some(program.clone()), no_fetch(), now_ms), || {});
    std::fs::remove_dir_all(dir.join("mirror")).unwrap();
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = base;
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert!(!calls(&dir).iter().any(|c| c.starts_with("install")), "{:?}", calls(&dir));
    assert!(format!("{:?}", app.info).contains("could not be confirmed"));
}

#[test]
fn an_address_that_times_out_or_gives_no_list_is_a_reason_and_only_the_file_is_asked_for() {
    let dir = Scratch::created("cs-cc-fetch");
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    let timeout: lookup::Fetch = Arc::new(move |url, limit| {
        seen.lock().unwrap().push((url.to_owned(), limit));
        Err("Timeout".into())
    });
    let base = "https://updates.example/cs".to_owned();
    let answer = lookup::run(&ask(&dir, base.clone(), None, timeout, 1), || {});
    assert_eq!(answer.passed.unwrap_err(), "the update address did not answer in time");
    assert_eq!(answer.installed.unwrap_err(), lookup::NOT_FOUND);
    assert_eq!(*asked.lock().unwrap(), [("https://updates.example/cs/claude-code-ok.txt".to_owned(), LOOKUP_LIMIT)]);
    let page: lookup::Fetch = Arc::new(|_, _| Ok(b"<html>404</html>".to_vec()));
    let answer = lookup::run(&ask(&dir, base, None, page, 1), || {});
    assert!(answer.passed.unwrap_err().contains("list of checked versions"));
}

#[test]
fn the_installer_installs_exactly_the_version_and_checks_it_after() {
    let dir = Scratch::created("cs-cc-install");
    let program = stand_in(&dir, "2.1.333");
    let (job, _) = installing(&program, "2.1.335", Vec::new());
    let outcome = wait(|| job.take());
    assert_eq!(outcome, Outcome::Installed(v("2.1.335")));
    assert_eq!(calls(&dir), ["install 2.1.335", "--version"]);

    // An installer that fails says so with its last line.
    std::fs::write(dir.join("fail"), "").unwrap();
    let (job, _) = installing(&program, "2.1.340", Vec::new());
    let Outcome::Failed(why) = wait(|| job.take()) else { panic!("it failed") };
    assert!(
        why.starts_with("claude install 2.1.340 ended with") && why.ends_with("Could not download 2.1.340"),
        "{why}"
    );
}

/// The installer on a job, with these processes said to run when it is to start.
fn installing(program: &Path, version: &str, running: Vec<String>) -> (Job<Outcome>, Arc<install::Shared>) {
    let version = v(version);
    let plan = install::Plan {
        program: program.to_owned(),
        version: version.clone(),
        counting: Arc::new(move || Ok(vec![version.clone()])),
        running: Arc::new(move || running.clone()),
        stamp: list::Stamp::of(program),
        own: None,
        permit: Arc::new(Mutex::new(true)),
        settings_current: Arc::new(|| true),
    };
    let shared = Arc::new(install::Shared::default());
    let theirs = shared.clone();
    (Job::start(|| {}, move |cancel, progress| install::run(&plan, cancel, progress, &theirs)).unwrap(), shared)
}

#[test]
fn a_claude_code_started_since_the_windows_check_stops_the_installer_before_it_starts() {
    let dir = Scratch::created("cs-cc-late-busy");
    let program = stand_in(&dir, "2.1.333");
    let (job, _) = installing(&program, "2.1.335", vec!["process 9".into()]);
    assert_eq!(wait(|| job.take()), Outcome::Busy(vec!["process 9".into()]));
    assert!(calls(&dir).is_empty(), "the installer never ran");
}

#[test]
fn skip_ends_every_process_the_installer_started() {
    let dir = Scratch::created("cs-cc-tree");
    let program = stand_in(&dir, "2.1.333");
    std::fs::write(dir.join("slow"), "").unwrap();
    std::fs::write(dir.join("linger"), "").unwrap();
    let (job, _) = installing(&program, "2.1.335", Vec::new());
    wait(|| calls(&dir).iter().any(|c| c.starts_with("install")).then_some(()));
    std::thread::sleep(Duration::from_millis(500));
    job.cancel();
    assert_eq!(wait(|| job.take()), Outcome::Skipped);
    // The lingering process was in the installer's job: it never writes.
    std::thread::sleep(Duration::from_secs(6));
    assert!(!dir.join("late.txt").exists(), "a process the installer started outlived Skip");
    assert_eq!(std::fs::read_to_string(dir.join("version.txt")).unwrap().trim(), "2.1.333 (Claude Code)");
}

#[test]
fn once_the_installer_replaces_the_program_skip_is_gone_and_it_finishes() {
    let dir = Scratch::created("cs-cc-writing");
    let program = stand_in(&dir, "2.1.333");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(dir.join("touch"), "").unwrap();
    std::fs::write(dir.join("slow"), "").unwrap();
    let (job, shared) = installing(&program, "2.1.335", Vec::new());
    wait(|| shared.writing.load(std::sync::atomic::Ordering::Relaxed).then_some(()));
    job.cancel();
    assert_eq!(wait(|| job.take()), Outcome::Installed(v("2.1.335")), "not ended while replacing");
}

#[test]
fn a_process_the_installer_leaves_holding_its_output_does_not_hold_the_install() {
    let dir = Scratch::created("cs-cc-pipes");
    let program = stand_in(&dir, "2.1.333");
    std::fs::write(dir.join("linger"), "").unwrap();
    // It lingers 30 s: an install that waited for it would take that long, while a slow runner
    // (CI on 2026-12-03 took 5.1 s against a 5 s linger and a 4.5 s limit) stays far below.
    std::fs::write(dir.join("long"), "").unwrap();
    let started = Instant::now();
    let (job, _) = installing(&program, "2.1.335", Vec::new());
    assert_eq!(wait(|| job.take()), Outcome::Installed(v("2.1.335")));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}

fn wait<T>(mut take: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(t) = take() {
            return t;
        }
        assert!(Instant::now() < until, "it did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A demo window whose tabs reopen by themselves, with the sessions read and these seams.
fn window(seams: Seams) -> AppState {
    let prefs = WindowFile { restore_tabs: RestoreTabs::Always, ..Default::default() };
    let mut app = AppState::new(Source::Demo, Some(false), prefs);
    app.load_tab_restore();
    app.apply_scan(crate::demo::scan(&app.config));
    app.cc_update = CcUpdate::with_seams(seams);
    app
}

/// Wakes the window until the check lets go.
fn until_released(app: &mut AppState) {
    wait(|| {
        app.cc_update_tick(Instant::now());
        (!app.cc_update.holds()).then_some(())
    })
}

/// Hold the lookup's answer behind a dialog until the test changes the list or the settings.
fn ready_window(dir: &Path) -> AppState {
    let program = stand_in(dir, "2.1.333");
    let mut app = window(seams(dir, Some(program), Vec::new()));
    app.config.updates.base = served(dir, &["2.1.335"]);
    app.dialog = Some(Dialog::About);
    app.start_cc_update(Instant::now());
    wait(|| {
        app.cc_update_tick(Instant::now());
        matches!(app.cc_update.phase, Phase::Ready { .. }).then_some(())
    });
    app
}

#[test]
fn the_install_after_a_dialog_refuses_a_withdrawn_version_or_an_unreadable_list() {
    for (label, why) in [("withdrawn", "no longer a version"), ("offline", "could not be read now")] {
        let dir = Scratch::created(&format!("cs-cc-ready-{label}"));
        let mut app = ready_window(&dir);
        // Waiting for the dialog holds the tabs, but not handover requests (only the installer does).
        assert!(app.cc_update.holds() && !app.cc_update.changes_program());
        if label == "withdrawn" {
            served_text(&dir, "claude-code-ok: 1\nok: 2.1.335\nwithdrawn: 2.1.335\n");
        } else {
            std::fs::remove_file(dir.join("mirror").join(list::FILE)).unwrap();
        }
        app.dialog = None;
        until_released(&mut app);
        assert_eq!(calls(&dir), ["--version"]);
        assert!(shown(&app).contains(why), "{}", shown(&app));
        assert!(!app.tabs.list.is_empty());
        if label == "withdrawn" {
            let remembered = list::Remembered::read(&dir.join("claude-code-ok.json")).unwrap();
            assert_eq!(remembered.withdrawn, [v("2.1.335")]);
            assert!(app.cc_json_refusal(Some("2.1.335")).unwrap().contains("withdrawn"));
        }
    }
}

#[test]
fn changing_the_update_setting_or_address_discards_the_install_waiting_for_a_dialog() {
    for change_base in [false, true] {
        let dir = Scratch::created("cs-cc-ready-settings");
        let mut app = ready_window(&dir);
        if change_base {
            // Even if the new address lists the same version, the old answer is discarded.
            app.config.updates.base = served(&dir.join("other"), &["2.1.335"]);
        } else {
            app.config.updates.claude_code = false;
        }
        assert_eq!(app.cc_update_bar_text(Instant::now()).as_deref(), Some("Your tabs open after this dialog closes."));
        app.ask_new_session();
        assert_eq!(
            app.cc_update_bar_text(Instant::now()).as_deref(),
            Some("Your tabs and New session open after this dialog closes.")
        );
        app.dialog = None;
        until_released(&mut app);
        assert_eq!(calls(&dir), ["--version"]);
        assert!(app.info.is_none() && !app.tabs.list.is_empty());
    }
}

#[test]
fn the_install_after_a_dialog_runs_when_the_version_still_counts() {
    let dir = Scratch::created("cs-cc-ready-install");
    let mut app = ready_window(&dir);
    app.dialog = None;
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version", "install 2.1.335", "--version"]);
    assert_eq!(app.cc_update.installed, Some(v("2.1.335")));
    assert!(!app.tabs.list.is_empty());
}

#[test]
fn changing_the_address_before_the_lookup_answer_arrives_discards_it() {
    let dir = Scratch::created("cs-cc-answer-settings");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.start_cc_update(Instant::now());
    app.config.updates.base = served(&dir.join("other"), &["2.1.335"]);
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version"]);
    assert!(app.info.is_none() && !app.tabs.list.is_empty());
}

#[test]
fn the_tabs_wait_for_the_check_and_open_on_the_newer_passed_version_after_its_install() {
    let dir = Scratch::created("cs-cc-flow");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.333", "2.1.335"]);
    let now = Instant::now();
    app.start_cc_update(now);
    assert!(app.cc_update.holds());
    assert!(!app.restore_tabs_if_always(now), "the tabs wait");
    // New session meanwhile is queued, not refused, and not opened yet.
    app.ask_new_session();
    assert!(app.dialog.is_none());
    // The lookup ends: the install runs in its window.
    wait(|| {
        app.cc_update_tick(Instant::now());
        matches!(app.dialog, Some(Dialog::CcUpdate)).then_some(())
    });
    assert!(app.tabs.list.is_empty(), "no tab before the install ends");
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version", "install 2.1.335", "--version"]);
    assert_eq!(app.cc_update.installed, Some(v("2.1.335")));
    assert!(app.info.as_ref().is_some_and(|i| format!("{i:?}").contains("Claude Code 2.1.335 is installed")));
    assert!(!app.tabs.list.is_empty(), "the tabs opened after it");
    assert!(matches!(app.dialog, Some(Dialog::NewSession(_))), "the queued New session opened");
}

#[test]
fn nothing_is_installed_while_claude_code_runs_or_when_the_installed_one_is_as_new() {
    let dir = Scratch::created("cs-cc-busy");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program.clone()), vec!["process 42".into()]));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version"], "no install");
    assert!(app.info.as_ref().is_some_and(|i| format!("{i:?}").contains("Claude Code runs (process 42)")));
    assert!(!app.tabs.list.is_empty(), "the tabs opened on the installed version");

    // Never a downgrade: an installed version newer than every passed one stays, silently.
    let dir = Scratch::created("cs-cc-newer");
    let program = stand_in(&dir, "2.1.340");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.333", "2.1.335"]);
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version"]);
    assert!(app.info.is_none());
    assert_eq!(app.cc_update.newest(), Some(&v("2.1.335")));
}

#[test]
fn a_failed_lookup_opens_the_tabs_on_the_installed_version_and_says_why_once() {
    let dir = Scratch::created("cs-cc-fail");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = dir.join("no-such-mirror").display().to_string();
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    let info = format!("{:?}", app.info.as_ref().expect("said why"));
    assert!(info.contains("claude-code-ok.txt could not be read") && info.contains("2.1.333"), "{info}");
    assert!(!app.tabs.list.is_empty());
}

#[test]
fn an_address_that_does_not_answer_lets_the_tabs_open_after_five_seconds() {
    let dir = Scratch::created("cs-cc-slow");
    let mut s = seams(&dir, None, Vec::new());
    s.fetch = Arc::new(|_, _| {
        std::thread::sleep(Duration::from_secs(20));
        Err("late".into())
    });
    let mut app = window(s);
    app.config.updates.base = "https://slow.example/cs".into();
    let start = Instant::now();
    app.start_cc_update(start);
    assert!(!app.cc_update_tick(start + Duration::from_millis(4_900)) || app.cc_update.holds());
    assert!(app.cc_update.holds(), "still within the limit");
    app.cc_update_tick(start + LOOKUP_LIMIT);
    assert!(!app.cc_update.holds());
    assert!(format!("{:?}", app.info).contains("did not answer within 5 seconds"));
    assert!(!app.tabs.list.is_empty());
}

#[test]
fn a_listed_private_copy_check_can_outlast_the_plain_version_guard() {
    let dir = Scratch::created("cs-cc-hash-guard");
    let mut app = window(seams(&dir, None, Vec::new()));
    let ask = ask(&dir, "https://updates.example/cs".into(), None, no_fetch(), 0);
    let (reported, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let job = Job::start(
        || {},
        move |_, progress| {
            progress.report(1, 1);
            let _ = reported.send(());
            let _ = wait.recv();
            lookup::run(&ask, || {})
        },
    )
    .unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();

    let started = Instant::now();
    let version_limit = Duration::from_secs(15);
    let guard = lookup_guard(version_limit, true);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    app.cc_update.phase = Phase::Looking { job, started, listed: false, guard, cancel: cancel.clone() };
    app.cc_update_tick(started + lookup_guard(version_limit, false));
    assert!(app.cc_update.holds(), "still giving the installed copy time to verify");
    assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
    app.cc_update_tick(started + guard);
    assert!(!app.cc_update.holds(), "a stuck check still has a backstop");
    assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    drop(release);
}

#[test]
fn skip_this_time_ends_the_installer_and_opens_the_tabs_on_the_installed_version() {
    let dir = Scratch::created("cs-cc-skip");
    let program = stand_in(&dir, "2.1.333");
    std::fs::write(dir.join("slow"), "").unwrap();
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.start_cc_update(Instant::now());
    wait(|| {
        app.cc_update_tick(Instant::now());
        matches!(app.dialog, Some(Dialog::CcUpdate)).then_some(())
    });
    // Neither Enter nor Escape skips: only the button does.
    for key in [mdshared_ui::keys::KeyName::Enter, mdshared_ui::keys::KeyName::Escape] {
        crate::dialogs::key(&mut app, Instant::now(), &key, Default::default(), None);
        assert!(matches!(app.dialog, Some(Dialog::CcUpdate)));
        assert!(matches!(app.cc_update.phase, Phase::Installing { skipping: false, .. }));
    }
    assert!(app.cc_update.changes_program(), "handover requests wait for the installer");
    app.cc_update_click(SKIP);
    until_released(&mut app);
    assert!(!app.cc_update.changes_program());
    assert_eq!(std::fs::read_to_string(dir.join("version.txt")).unwrap().trim(), "2.1.333 (Claude Code)");
    assert_eq!(app.cc_update.installed, Some(v("2.1.333")));
    assert!(app.dialog.is_none() && !app.tabs.list.is_empty());
}

/// Waits for the read-only lookup (the start-up update off) to end and be taken in.
fn until_kept(app: &mut AppState) {
    wait(|| {
        app.take_cc_update(Instant::now());
        app.cc_update.kept.is_none().then_some(())
    })
}

/// The start-up update off: it does not run (even with a newer passed version, and never a
/// downgrade of a newer installed one), nothing waits for the lookup, and the tabs open on the
/// installed version at once.
#[test]
fn with_the_start_up_update_off_nothing_is_installed_or_held() {
    for (installed, label) in [("2.1.333", "older"), ("2.1.340", "newer")] {
        let dir = Scratch::created(&format!("cs-cc-keep-{label}"));
        let program = stand_in(&dir, installed);
        let mut app = window(seams(&dir, Some(program), vec!["process 42".into()]));
        app.config.updates.base = served(&dir, &["2.1.333", "2.1.335"]);
        app.config.updates.claude_code = false;
        app.start_cc_update(Instant::now());
        assert!(!app.cc_update.holds() && !app.updates_hold_start(), "nothing waits");
        assert!(app.restore_tabs_if_always(Instant::now()), "the tabs open at once");
        until_kept(&mut app);
        assert_eq!(calls(&dir), ["--version"], "read, never installed");
        assert!(!matches!(app.dialog, Some(Dialog::CcUpdate)));
        assert_eq!(app.cc_update.installed, Some(v(installed)));
        assert_eq!(app.cc_update.newest(), Some(&v("2.1.335")), "the passed versions are still known");
    }
}

/// A kept version the check has not passed is said once, across starts (remembered beside the
/// settings) and whether a tab or the start's lookup finds it; a passed one is not said; JSON mode
/// is not refused for it.
#[test]
fn a_kept_version_the_check_has_not_passed_is_said_once_per_version() {
    let dir = Scratch::created("cs-cc-keep-said");
    let program = stand_in(&dir, "2.1.340");
    let base = served(&dir, &["2.1.333", "2.1.335"]);
    let start = |dir: &Path| {
        let mut app = window(seams(dir, Some(program.clone()), Vec::new()));
        app.config.updates.base.clone_from(&base);
        app.config.updates.claude_code = false;
        app.start_cc_update(Instant::now());
        until_kept(&mut app);
        app
    };
    let mut app = start(&dir);
    let said = format!("{:?}", app.info.as_ref().expect("said"));
    assert!(said.contains("Claude Code 2.1.340 has not passed the compatibility check"), "{said}");
    assert!(said.contains("Nothing is blocked"), "{said}");
    assert!(app.cc_json_refusal(Some("2.1.340")).is_none(), "JSON mode is not refused");
    assert!(app.cc_json_refusal(None).is_some(), "a version must still be reported");
    // A tab on it later in this run: not said again.
    app.info = None;
    assert!(!app.cc_say_unchecked(&v("2.1.340")));
    assert!(app.info.is_none());
    // A passed version is never said; another unchecked one is, once.
    assert!(!app.cc_say_unchecked(&v("2.1.335")));
    assert!(app.cc_say_unchecked(&v("2.1.341")));
    assert!(!app.cc_say_unchecked(&v("2.1.341")));

    // The next start (a new window): nothing is said for either.
    let again = start(&dir);
    assert!(again.info.is_none(), "said once per version, not once per start");
    let mut again = again;
    assert!(!again.cc_say_unchecked(&v("2.1.341")));

    // With passed versions only, the kept notice is not said at all.
    let other = Scratch::created("cs-cc-keep-passed");
    let mut passed = window(seams(&other, None, Vec::new()));
    passed.config.updates.base = served(&other, &["2.1.335"]);
    passed.start_cc_update(Instant::now());
    until_released(&mut passed);
    assert!(passed.config.updates.claude_code && !passed.cc_say_unchecked(&v("2.1.340")));
}

/// No list known (never looked up, the address does not answer): whether the version passed is
/// not known, so nothing is said, and the next start with a list says it.
#[test]
fn a_kept_version_is_not_said_while_no_list_is_known() {
    let dir = Scratch::created("cs-cc-keep-unknown");
    let program = stand_in(&dir, "2.1.340");
    let mut app = window(seams(&dir, Some(program.clone()), Vec::new()));
    app.config.updates.base = dir.join("no-such-mirror").display().to_string();
    app.config.updates.claude_code = false;
    app.start_cc_update(Instant::now());
    until_kept(&mut app);
    assert!(app.info.is_none(), "a failed lookup is said in Settings only");
    assert!(app.cc_update.outcome.as_deref().is_some_and(|o| o.starts_with("Kept 2.1.340")));
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.config.updates.claude_code = false;
    app.start_cc_update(Instant::now());
    until_kept(&mut app);
    assert!(format!("{:?}", app.info).contains("Claude Code 2.1.340 has not passed"));
}

#[test]
fn reopen_pressed_while_the_check_runs_is_carried_out_after_it() {
    let dir = Scratch::created("cs-cc-reopen");
    let program = stand_in(&dir, "2.1.335");
    let mut app = AppState::new(Source::Demo, Some(false), WindowFile::default());
    app.load_tab_restore();
    app.apply_scan(crate::demo::scan(&app.config));
    app.cc_update = CcUpdate::with_seams(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.333", "2.1.335"]);
    app.start_cc_update(Instant::now());
    app.begin_tab_restore(Instant::now());
    assert!(app.tabs.list.is_empty(), "Reopen waits for the check");
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version"], "the installed one is the newest checked");
    assert!(!app.tabs.list.is_empty(), "and the tabs reopened after it");
}

#[test]
fn a_tabs_version_is_read_from_its_running_record_and_a_newer_unchecked_one_is_said_once() {
    let dir = Scratch::created("cs-cc-versions");
    let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
    let config = claude_switch_core::config::load(&roots);
    let me = std::process::id();
    let sessions = roots.primary_cli_dir().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let record = sessions.join(format!("{me}.json"));
    std::fs::write(
        &record,
        format!(
            r#"{{"pid":{me},"sessionId":"00000000-0000-4000-a000-000000000042","version":"2.1.340","kind":"interactive"}}"#
        ),
    )
    .unwrap();
    let scanned = claude_switch_core::running::scan(&roots, &config);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].version.as_deref(), Some("2.1.340"));
    std::fs::write(&record, format!(r#"{{"pid":{me},"sessionId":"00000000-0000-4000-a000-000000000042"}}"#)).unwrap();
    let scanned = claude_switch_core::running::scan(&roots, &config);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].version, None);

    let mut app = window(seams(&dir, None, Vec::new()));
    app.cc_update.checked.passed = vec![v("2.1.333"), v("2.1.335")];
    assert!(app.restore_tabs_if_always(Instant::now()));
    let tabs: Vec<(u64, String)> =
        app.tabs.list.iter().filter_map(|t| Some((t.id, t.resume_id.clone()?))).take(2).collect();
    assert_eq!(tabs.len(), 2);
    let versions = ["2.1.340", "2.1.335"];
    for (i, (_, session)) in tabs.iter().enumerate() {
        app.running.push(claude_switch_core::Running {
            session_id: session.clone(),
            pid: 4242 + i as u32,
            app: claude_switch_core::App::Cli,
            account: "main".into(),
            cwd: dir.to_path_buf(),
            version: Some(versions[i].into()),
        });
    }
    let first = app.tabs.get(tabs[0].0).unwrap();
    assert_eq!(app.cc_tab_version_tip(first).unwrap(), "Claude Code 2.1.340, newer than the checked 2.1.335");
    let second = app.tabs.get(tabs[1].0).unwrap();
    assert_eq!(app.cc_tab_version_tip(second).unwrap(), "Claude Code 2.1.335");
    assert_eq!(app.cc_tab_versions_line().unwrap(), "2.1.340 · 2.1.335");
    app.info = None;
    app.cc_warn_newer();
    assert!(format!("{:?}", app.info).contains("A tab runs Claude Code 2.1.340, newer than 2.1.335"));
    app.info = None;
    app.cc_warn_newer();
    assert!(app.info.is_none(), "once per version");
}

#[test]
fn a_running_program_is_the_native_one_by_its_file_not_by_how_its_path_is_spelled() {
    let dir = Scratch::created("cs-cc-identity");
    let bin = dir.join("bin");
    let versions = dir.join("versions");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&versions).unwrap();
    let native = bin.join(install::PROGRAM);
    std::fs::write(&native, "x").unwrap();
    std::fs::write(versions.join("2.1.333"), "x").unwrap();
    std::fs::write(dir.join("other.exe"), "x").unwrap();
    let programs = [native.clone()];
    // Another spelling of the same file: a `.` on the way (and on Windows, other case).
    let spelled = if cfg!(windows) {
        PathBuf::from(dir.display().to_string().to_uppercase()).join("bin").join(".").join("CLAUDE.EXE")
    } else {
        dir.join("bin").join(".").join(install::PROGRAM)
    };
    assert!(install::is_native(&spelled, &programs, &versions));
    assert!(install::is_native(&bin.join("..").join("versions").join("2.1.333"), &programs, &versions));
    // Not the same file though its name is (the desktop app's copy, elsewhere).
    assert!(!install::is_native(&dir.join("other.exe"), &programs, &versions));
    // A file whose name starts like the versions folder but is beside it.
    std::fs::write(dir.join("versions-old"), "x").unwrap();
    assert!(!install::is_native(&dir.join("versions-old"), &programs, &versions));
}

/// Seams with a native install at `dir/bin/claude.cmd` ([`PROGRAM`]) and kept versions in
/// `dir/versions`.
fn native_seams(dir: &Path, program: Option<PathBuf>) -> Seams {
    let mut s = seams(dir, program, Vec::new());
    s.native = Some(dir.join("bin").join(PROGRAM));
    s.versions = Some(dir.join("versions"));
    s
}

/// A kept version in `dir/versions` that answers `--version` with `says` (or fails, for `None`).
fn kept(dir: &Path, version: &str, says: Option<&str>) {
    std::fs::create_dir_all(dir.join("versions")).unwrap();
    let path = dir.join("versions").join(version);
    match says {
        Some(says) => saying(&path, &format!("{says} (Claude Code)")),
        None => failing(&path),
    }
}

#[test]
fn a_claude_first_on_the_path_that_is_not_the_native_install_is_not_updated_and_this_is_said_once() {
    let dir = Scratch::created("cs-cc-not-native");
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let program = stand_in(&elsewhere, "2.1.333");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    saying(&dir.join("bin").join(PROGRAM), "2.1.333 (Claude Code)");
    let base = served(&dir, &["2.1.335"]);
    for start in 0..2 {
        let mut app = window(native_seams(&dir, Some(program.clone())));
        app.config.updates.base = base.clone();
        app.start_cc_update(Instant::now());
        until_released(&mut app);
        assert!(!calls(&elsewhere).iter().any(|c| c.starts_with("install")), "never installed");
        let said = format!("{:?}", app.info).contains("is not Claude Code's native install");
        assert_eq!(said, start == 0, "said at the first start only");
        assert!(!app.tabs.list.is_empty());
    }
}

/// The names, times and sizes of the files in a folder: what "nothing touched" compares.
fn listing(dir: &Path) -> Vec<(String, u64, u64)> {
    let mut out: Vec<(String, u64, u64)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let meta = e.metadata().ok()?;
                    let ms = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
                    Some((e.file_name().to_string_lossy().into_owned(), ms, meta.len()))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

#[test]
fn a_working_native_program_not_on_the_path_is_read_directly_and_nothing_is_touched() {
    let dir = Scratch::created("cs-cc-off-path");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let native = stand_in(&bin, "2.1.335");
    kept(&dir, "2.1.333", Some("2.1.333"));
    let before = (listing(&bin), listing(&dir.join("versions")));
    // `~/.local/bin` is not on the PATH: no program; the native one is there and answers.
    let mut s = native_seams(&dir, None);
    s.native = Some(native.clone());
    let mut app = window(s);
    app.config.updates.base = served(&dir, &["2.1.333", "2.1.335"]);
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert_eq!(app.cc_update.installed, Some(v("2.1.335")), "read from the native program");
    assert!(app.info.is_none(), "nothing to say: {:?}", app.info);
    assert_eq!(calls(&bin), ["--version"]);
    std::fs::remove_file(bin.join("calls.txt")).unwrap();
    assert_eq!((listing(&bin), listing(&dir.join("versions"))), before, "nothing touched");
}

#[test]
fn a_program_whose_version_is_slow_or_fails_is_only_said_once_and_nothing_is_touched() {
    for tag in ["slow", "fails"] {
        let dir = Scratch::created(&format!("cs-cc-unreadable-{tag}"));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let native = bin.join(PROGRAM);
        if tag == "slow" {
            slow_saying(&native, 5, "2.1.335 (Claude Code)");
        } else {
            failing(&native);
        }
        // A kept version that would answer: it is not put in place by itself.
        kept(&dir, "2.1.335", Some("2.1.335"));
        let before = (listing(&bin), listing(&dir.join("versions")));
        let base = served(&dir, &["2.1.335"]);
        for start in 0..2 {
            let mut s = native_seams(&dir, Some(native.clone()));
            s.version_limit = Duration::from_secs(1);
            let mut app = window(s);
            app.config.updates.base = base.clone();
            app.start_cc_update(Instant::now());
            until_released(&mut app);
            let info = format!("{:?}", app.info);
            if start == 0 {
                assert!(info.contains("could not be read") && info.contains("nothing was changed"), "{tag}: {info}");
                assert!(info.contains(install::REINSTALL), "{tag}: {info}");
            } else {
                assert!(app.info.is_none(), "{tag}: said once: {info}");
            }
            assert!(!app.tabs.list.is_empty(), "{tag}: the tabs open");
        }
        assert_eq!((listing(&bin), listing(&dir.join("versions"))), before, "{tag}: nothing touched");
    }
}

/// A missing native program: `dir/bin` without its program, nothing on the PATH.
fn missing_window(dir: &Path, base: String) -> AppState {
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let mut app = window(native_seams(dir, None));
    app.config.updates.base = base;
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    app
}

/// The info bar's text, and its button if it has one.
fn shown(app: &AppState) -> String {
    format!("{:?}", app.info)
}

#[test]
fn a_missing_program_is_offered_back_only_from_a_list_read_now_and_only_put_back_when_asked() {
    let dir = Scratch::created("cs-cc-missing");
    kept(&dir, "2.1.333", Some("2.1.333"));
    kept(&dir, "2.1.335", Some("2.1.335"));
    // An earlier start remembered 2.1.335 as passed, within the three hours.
    let remembered = list::Remembered {
        base: served(&dir, &["2.1.333", "2.1.335"]),
        checked_ms: claude_switch_core::usage::now_ms(),
        passed: vec![v("2.1.333"), v("2.1.335")],
        ..Default::default()
    };
    remembered.write(&dir.join("claude-code-ok.json")).unwrap();
    // Since then 2.1.335 left the list: the address is asked now, and only 2.1.333 is offered.
    let base = served(&dir, &["2.1.333"]);
    let mut app = missing_window(&dir, base.clone());
    let info = shown(&app);
    assert!(info.contains("Put back Claude Code 2.1.333") && !info.contains("2.1.335"), "{info}");
    assert!(info.contains(install::REINSTALL), "{info}");
    let native = dir.join("bin").join(PROGRAM);
    assert!(!native.exists(), "nothing is put back by itself");
    assert!(!app.tabs.list.is_empty(), "the tabs open (as they can)");
    // Asked: it is put back, checked, and said; no trial copy is left.
    app.cc_put_back();
    wait(|| {
        app.cc_update_tick(Instant::now());
        app.cc_update.putting_back.is_none().then_some(())
    });
    assert_eq!(lookup::read_version(&native, lookup::VERSION_LIMIT).unwrap(), v("2.1.333"));
    assert!(shown(&app).contains("Claude Code 2.1.333 is in place again"), "{}", shown(&app));
    assert_eq!(listing(&dir.join("bin")).len(), 1, "{:?}", listing(&dir.join("bin")));

    // The address cannot be asked: the remembered list of the same address counts.
    let dir = Scratch::created("cs-cc-missing-offline");
    kept(&dir, "2.1.335", Some("2.1.335"));
    let base = served(&dir, &["2.1.335"]);
    let remembered =
        list::Remembered { base: base.clone(), checked_ms: 1, passed: vec![v("2.1.335")], ..Default::default() };
    remembered.write(&dir.join("claude-code-ok.json")).unwrap();
    std::fs::remove_dir_all(dir.join("mirror")).unwrap();
    let app = missing_window(&dir, base.clone());
    assert!(shown(&app).contains("Put back Claude Code 2.1.335"), "{}", shown(&app));
    // A version the list read now names as withdrawn is never offered, though it is kept.
    let gone = Scratch::created("cs-cc-missing-withdrawn");
    kept(&gone, "2.1.333", Some("2.1.333"));
    kept(&gone, "2.1.335", Some("2.1.335"));
    let base = served(&gone, &["2.1.333", "2.1.335"]);
    let list = "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.335\nwithdrawn: 2.1.335\n";
    std::fs::write(gone.join("mirror").join(list::FILE), list).unwrap();
    let app = missing_window(&gone, base);
    let info = shown(&app);
    assert!(info.contains("Put back Claude Code 2.1.333") && !info.contains("2.1.335"), "{info}");
    // ...nor one remembered from another address: only reinstalling is offered.
    let app = missing_window(&dir, dir.join("elsewhere").display().to_string());
    let info = shown(&app);
    assert!(!info.contains("Put back") && info.contains(install::REINSTALL), "{info}");
}

#[test]
fn putting_back_refuses_while_claude_code_runs_or_once_a_program_is_there_and_leaves_no_copy() {
    let dir = Scratch::created("cs-cc-put-back");
    kept(&dir, "2.1.335", Some("2.1.335"));
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let native = bin.join(PROGRAM);
    let versions = dir.join("versions");
    let busy: install::Running = Arc::new(|| vec!["process 7".into()]);
    let idle: install::Running = Arc::new(Vec::new);
    let counts: install::Counting = Arc::new(|| Ok(vec![v("2.1.335"), v("2.1.336")]));
    let why = install::put_back(&native, &versions, &v("2.1.335"), &busy, &counts, (&Mutex::new(true), &|| true))
        .unwrap_err();
    assert!(why.contains("Claude Code runs (process 7)"), "{why}");
    saying(&native, "2.1.333 (Claude Code)");
    let there = std::fs::read_to_string(&native).unwrap();
    let why = install::put_back(&native, &versions, &v("2.1.335"), &idle, &counts, (&Mutex::new(true), &|| true))
        .unwrap_err();
    assert!(why.contains("is there again"), "{why}");
    assert_eq!(std::fs::read_to_string(&native).unwrap(), there, "never replaced");
    // A kept copy that does not answer as its version: nothing is moved, the trial copy goes.
    std::fs::remove_file(&native).unwrap();
    kept(&dir, "2.1.336", Some("2.1.330"));
    let why = install::put_back(&native, &versions, &v("2.1.336"), &idle, &counts, (&Mutex::new(true), &|| true))
        .unwrap_err();
    assert!(why.contains("says it is 2.1.330"), "{why}");
    assert!(listing(&bin).is_empty(), "{:?}", listing(&bin));
    // At the click the list is read again: a version that no longer counts, or a list that cannot
    // be read, puts nothing back.
    let gone: install::Counting = Arc::new(|| Ok(vec![v("2.1.333")]));
    let why =
        install::put_back(&native, &versions, &v("2.1.335"), &idle, &gone, (&Mutex::new(true), &|| true)).unwrap_err();
    assert!(why.contains("2.1.335 is no longer a version the compatibility check passes"), "{why}");
    let offline: install::Counting = Arc::new(|| Err("the update address did not answer in time".into()));
    let why = install::put_back(&native, &versions, &v("2.1.335"), &idle, &offline, (&Mutex::new(true), &|| true))
        .unwrap_err();
    assert!(why.contains("could not be read now"), "{why}");
    assert!(listing(&bin).is_empty(), "{:?}", listing(&bin));
    // A link left to a version file that is gone: a link cannot be put in its place, so the
    // notice says what is wrong rather than offering a put-back that could never work.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("gone").join("2.1.300"), &native).unwrap();
        let why = install::put_back(&native, &versions, &v("2.1.335"), &idle, &counts, (&Mutex::new(true), &|| true))
            .unwrap_err();
        assert!(why.contains("a link to a program that is gone"), "{why}");
        assert!(std::fs::symlink_metadata(&native).unwrap().file_type().is_symlink(), "left alone");
        std::fs::remove_file(&native).unwrap();
    }
    // A program that comes while the copy is checked is never replaced: the kept copy, run from
    // beside the program, puts one there itself.
    program_at(
        &versions.join("2.1.337"),
        "@echo came meanwhile>\"%~dp0claude.cmd\"\r\n@echo 2.1.337 (Claude Code)\r\n",
        "echo 'came meanwhile' >\"$(dirname \"$0\")/claude\"\necho '2.1.337 (Claude Code)'\n",
    );
    let counts: install::Counting = Arc::new(|| Ok(vec![v("2.1.337")]));
    let why = install::put_back(&native, &versions, &v("2.1.337"), &idle, &counts, (&Mutex::new(true), &|| true))
        .unwrap_err();
    assert!(why.contains("is there again"), "{why}");
    assert_eq!(std::fs::read_to_string(&native).unwrap().trim(), "came meanwhile", "not replaced");
    assert_eq!(listing(&bin).len(), 1, "no trial copy left: {:?}", listing(&bin));
}

#[test]
fn putting_back_checks_settings_before_copying_and_again_before_linking() {
    let dir = Scratch::created("cs-cc-put-back-cancel");
    kept(&dir, "2.1.335", Some("2.1.335"));
    let bin = dir.join("bin");
    let native = bin.join(PROGRAM);
    let idle: install::Running = Arc::new(Vec::new);
    let counts: install::Counting = Arc::new(|| Ok(vec![v("2.1.335")]));
    for permitted_checks in [0, 1] {
        let checks = std::cell::Cell::new(0);
        let current = || {
            let n = checks.get();
            checks.set(n + 1);
            n < permitted_checks
        };
        let why = install::put_back(
            &native,
            &dir.join("versions"),
            &v("2.1.335"),
            &idle,
            &counts,
            (&Mutex::new(true), &current),
        )
        .unwrap_err();
        assert!(why.contains("settings changed"), "{why}");
        assert_eq!(checks.get(), permitted_checks + 1);
        assert!(!native.exists());
        if permitted_checks == 0 {
            assert!(!bin.exists());
        } else {
            assert!(listing(&bin).is_empty());
        }
    }
}

#[test]
fn an_install_is_refused_when_the_program_changed_since_the_starts_check() {
    let dir = Scratch::created("cs-cc-changed");
    let program = stand_in(&dir, "2.1.333");
    let plan = install::Plan {
        program: program.clone(),
        version: v("2.1.335"),
        running: Arc::new(Vec::new),
        counting: Arc::new(|| panic!("a changed program is refused before reading the list")),
        stamp: list::Stamp::of(&program),
        own: None,
        permit: Arc::new(Mutex::new(true)),
        settings_current: Arc::new(|| true),
    };
    // Claude Code replaced itself meanwhile (a newer one, say): installing 2.1.335 could downgrade.
    std::thread::sleep(Duration::from_millis(50));
    let text = std::fs::read_to_string(&program).unwrap();
    std::fs::write(&program, text + "\r\n").unwrap();
    let job =
        Job::start(|| {}, move |cancel, progress| install::run(&plan, cancel, progress, &Default::default())).unwrap();
    let Outcome::Failed(why) = wait(|| job.take()) else { panic!("refused") };
    assert!(why.contains("changed since this start's check"), "{why}");
    assert!(calls(&dir).is_empty(), "the installer never ran");
}

#[test]
fn the_lookups_limit_covers_the_lookup_only_and_a_given_up_lookup_writes_nothing() {
    // A remembered list is known at once, though the version takes two seconds.
    let dir = Scratch::created("cs-cc-listed");
    let slow = dir.join(PROGRAM);
    slow_saying(&slow, 2, "2.1.335 (Claude Code)");
    let base = served(&dir, &["2.1.335"]);
    let now_ms = claude_switch_core::usage::now_ms();
    list::Remembered { base: base.clone(), checked_ms: now_ms, passed: vec![v("2.1.335")], ..Default::default() }
        .write(&dir.join("claude-code-ok.json"))
        .unwrap();
    let started = Instant::now();
    let mut listed_at = None;
    let answer = lookup::run(&ask(&dir, base, Some(slow), no_fetch(), now_ms), || listed_at = Some(started.elapsed()));
    assert!(listed_at.unwrap() < Duration::from_millis(500), "{listed_at:?}");
    assert!(started.elapsed() >= Duration::from_millis(1_500), "the version was still read");
    assert_eq!(answer.installed.unwrap(), v("2.1.335"));

    // Given up while it ran: nothing is written.
    let dir = Scratch::created("cs-cc-cancel");
    let program = stand_in(&dir, "2.1.333");
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let theirs = cancel.clone();
    let late: lookup::Fetch = Arc::new(move |_, _| {
        theirs.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(b"claude-code-ok: 1\nok: 2.1.335\n".to_vec())
    });
    let mut a = ask(&dir, "https://updates.example/cs".into(), Some(program), late, now_ms);
    a.cancel = cancel;
    a.running = Arc::new(|| panic!("not looked at once given up"));
    let answer = lookup::run(&a, || {});
    assert!(answer.cancelled);
    assert!(!dir.join("claude-code-ok.json").exists(), "nothing written");
}

#[test]
fn a_new_session_asked_for_during_the_check_opens_after_the_tabs_once_nothing_is_over_the_window() {
    let dir = Scratch::created("cs-cc-after");
    let program = stand_in(&dir, "2.1.335");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.start_cc_update(Instant::now());
    app.ask_new_session();
    // Something is over the window when the check ends (a question of the restore, a dialog).
    app.dialog = Some(Dialog::About);
    until_released(&mut app);
    assert!(app.tabs.list.is_empty() && matches!(app.dialog, Some(Dialog::About)), "nothing opened under it");
    assert!(app.cc_update_deadline(Instant::now()).is_none(), "no timer polls while the dialog is open");
    app.cc_after_event(Instant::now());
    assert!(app.tabs.list.is_empty(), "an event while it is open opens nothing");
    // The event that closes the dialog.
    app.dialog = None;
    app.cc_after_event(Instant::now());
    assert!(!app.tabs.list.is_empty(), "the tabs first");
    assert!(matches!(app.dialog, Some(Dialog::NewSession(_))), "then New session, still asked for");
    app.dialog = None;
    app.cc_after_event(Instant::now());
    assert!(app.dialog.is_none(), "once");
}

#[test]
fn a_notice_of_the_update_waits_for_the_one_shown_and_none_is_lost() {
    let dir = Scratch::created("cs-cc-notices");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = dir.join("no-such-mirror").display().to_string();
    app.note("Something else", "Shown first.".into());
    app.cc_update.checked.passed = vec![v("2.1.333")];
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert!(format!("{:?}", app.info).contains("Shown first."), "not overwritten");
    app.cc_notice(Notice::Warn, "A second one", "Also kept.".into());
    app.info = None;
    app.cc_update_tick(Instant::now());
    assert!(format!("{:?}", app.info).contains("could not be read"), "{:?}", app.info);
    app.info = None;
    app.cc_update_tick(Instant::now());
    assert!(format!("{:?}", app.info).contains("Also kept."));
    app.info = None;
    app.cc_update_tick(Instant::now());
    assert!(app.info.is_none());
}

/// A list text in the mirror folder of `dir`.
fn served_text(dir: &Path, text: &str) -> String {
    let base = dir.join("mirror");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join(list::FILE), text).unwrap();
    base.display().to_string()
}

#[test]
fn json_uses_the_published_list_and_remembered_withdrawals_even_with_updates_off() {
    let dir = Scratch::created("cs-json-checked");
    let base = served_text(&dir, "claude-code-ok: 1\nok: 2.1.334\nok: 2.1.335-beta.1\nwithdrawn: 2.1.333\n");
    let program = stand_in(&dir, "2.1.334");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base.clone_from(&base);
    app.config.updates.claude_code = true;
    // Use a non-native program so the check reads the list without installing anything.
    app.cc_update.seams.as_mut().unwrap().native = Some(dir.join("native.exe"));
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    let check = |app: &AppState| {
        assert!(app.cc_json_refusal(Some("2.1.334")).is_none());
        assert!(app.cc_json_refusal(Some("2.1.335-beta.1")).is_none());
        assert!(app.cc_json_refusal(Some("2.1.333")).unwrap().contains("withdrawn"));
        assert!(app.cc_json_refusal(Some("2.1.335")).unwrap().contains("not been checked"));
        assert!(app.cc_json_refusal(None).is_some());
    };
    check(&app);

    // A second window does not look anything up, but reads the remembered list.
    let mut offline = window(seams(&dir, None, Vec::new()));
    offline.config.updates.base.clone_from(&base);
    offline.restore.second_window = true;
    offline.start_cc_update(Instant::now());
    check(&offline);
    assert!(!offline.cc_update.holds());

    // The start-up update off: nothing is refused but a missing version.
    let mut kept = window(seams(&dir, None, Vec::new()));
    kept.config.updates.base = base;
    kept.config.updates.claude_code = false;
    kept.restore.second_window = true;
    kept.start_cc_update(Instant::now());
    for version in ["2.1.334", "2.1.333", "2.1.335"] {
        assert!(kept.cc_json_refusal(Some(version)).is_none(), "{version}");
    }
    assert!(kept.cc_json_refusal(None).is_some());
    // The update on again (another window's save merged in) refuses again, at once: what is
    // refused follows the settings as they are, not a copy taken when they last changed.
    kept.config.updates.claude_code = true;
    check(&kept);
}

#[test]
fn json_reads_the_remembered_list_again_before_refusing_and_drops_it_for_another_address() {
    let dir = Scratch::created("cs-json-reread");
    let base = served_text(
        &dir,
        "claude-code-ok: 1
ok: 2.1.334
",
    );
    // A window that started before any list was remembered.
    let mut early = window(seams(&dir, None, Vec::new()));
    early.config.updates.base.clone_from(&base);
    early.restore.second_window = true;
    early.start_cc_update(Instant::now());
    // Another window looks the list up and remembers it.
    let program = stand_in(&dir, "2.1.334");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base.clone_from(&base);
    app.config.updates.claude_code = true;
    app.cc_update.seams.as_mut().unwrap().native = Some(dir.join("native.exe"));
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert!(early.cc_json_refusal(Some("2.1.334")).is_none(), "read again before refusing");

    // A withdrawal this window knows is final, whatever the file says.
    let known = std::mem::take(&mut early.cc_update.checked);
    early.cc_update.checked.withdrawn.push(v("2.1.334"));
    assert!(early.cc_json_refusal(Some("2.1.334")).unwrap().contains("withdrawn"));
    early.cc_update.checked = known;

    // The address changes (here as another window's save merged in): the old list no longer counts.
    app.config.updates.base = "https://other.example/cs".into();
    app.cc_follow_base();
    assert!(app.cc_json_refusal(Some("2.1.334")).unwrap().contains("not been checked"));
    app.config.updates.base = base;
    app.cc_follow_base();
    assert!(app.cc_json_refusal(Some("2.1.334")).is_none());
}

#[test]
fn a_list_in_which_nothing_counts_is_read_and_installs_nothing_without_a_failure() {
    let dir = Scratch::created("cs-cc-all-withdrawn");
    let program = stand_in(&dir, "2.1.333");
    let mut app = window(seams(&dir, Some(program), Vec::new()));
    app.config.updates.base = served_text(&dir, "claude-code-ok: 1\nok: 2.1.335\nwithdrawn: 2.1.335\n");
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert_eq!(calls(&dir), ["--version"], "nothing installed");
    assert!(app.info.is_none(), "no failure said: {:?}", app.info);
    assert_eq!(app.cc_update.outcome.as_deref(), Some("No checked version counts now."));
    let remembered = list::Remembered::read(&dir.join("claude-code-ok.json")).unwrap();
    assert_eq!((remembered.passed.len(), remembered.withdrawn.clone()), (0, vec![v("2.1.335")]));
}

#[test]
fn a_version_withdrawn_in_any_list_read_from_the_address_is_never_offered_or_installed() {
    let dir = Scratch::created("cs-cc-seen-withdrawn");
    kept(&dir, "2.1.333", Some("2.1.333"));
    kept(&dir, "2.1.335", Some("2.1.335"));
    let base = served_text(&dir, "claude-code-ok: 1\nok: 2.1.333\nwithdrawn: 2.1.335\n");
    // A start with the program there reads the withdrawal.
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let native = dir.join("bin").join(PROGRAM);
    saying(&native, "2.1.333 (Claude Code)");
    let mut app = window(native_seams(&dir, Some(native.clone())));
    app.config.updates.base = base.clone();
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    // Later the list names it as passed again (an older list came back): it does not count.
    served_text(&dir, "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.335\n");
    std::fs::remove_file(&native).unwrap();
    let app = missing_window(&dir, base.clone());
    let info = shown(&app);
    assert!(info.contains("Put back Claude Code 2.1.333") && !info.contains("2.1.335"), "{info}");
    // With the program there, it is not installed either.
    saying(&native, "2.1.333 (Claude Code)");
    let mut app = window(native_seams(&dir, Some(native.clone())));
    app.config.updates.base = base;
    app.start_cc_update(Instant::now());
    until_released(&mut app);
    assert_eq!(app.cc_update.newest(), Some(&v("2.1.333")));
    assert!(app.info.is_none(), "{:?}", app.info);
}

#[test]
fn a_list_that_does_not_read_is_not_stood_in_for_by_the_remembered_one() {
    let dir = Scratch::created("cs-cc-refused");
    kept(&dir, "2.1.335", Some("2.1.335"));
    let base = served_text(&dir, "<html>Not Found</html>");
    list::Remembered { base: base.clone(), checked_ms: 1, passed: vec![v("2.1.335")], ..Default::default() }
        .write(&dir.join("claude-code-ok.json"))
        .unwrap();
    let app = missing_window(&dir, base);
    let info = shown(&app);
    assert!(!info.contains("Put back") && info.contains(install::REINSTALL), "{info}");
}

#[test]
fn a_tabs_version_is_read_again_while_its_record_is_not_written_yet() {
    let dir = Scratch::created("cs-cc-record-late");
    let mut app = AppState::new(
        Source::Demo,
        Some(false),
        WindowFile { restore_tabs: RestoreTabs::Always, ..Default::default() },
    );
    app.load_tab_restore();
    app.apply_scan(crate::demo::scan(&app.config));
    assert!(app.restore_tabs_if_always(Instant::now()));
    let session = app.tabs.list.iter().find_map(|t| t.resume_id.clone()).unwrap();
    let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
    let cli = roots.primary_cli_dir();
    app.source = Source::Real(roots);
    app.config.accounts[0].cli_dir = cli.clone();
    let me = std::process::id();
    app.running.push(claude_switch_core::Running {
        session_id: session.clone(),
        pid: me,
        app: claude_switch_core::App::Cli,
        account: app.config.accounts[0].slug.clone(),
        cwd: dir.to_path_buf(),
        version: None,
    });
    app.cc_note_versions();
    let tab = app.tabs.list.iter().find(|t| t.resume_id.is_some()).unwrap().id;
    assert_eq!(app.cc_tab_version(app.tabs.get(tab).unwrap()), None, "not written yet");
    // Claude Code writes its record a moment later: the next running scan brings the version in.
    std::fs::create_dir_all(cli.join("sessions")).unwrap();
    std::fs::write(
        cli.join("sessions").join(format!("{me}.json")),
        format!(r#"{{"pid":{me},"sessionId":"{session}","version":"2.1.335"}}"#),
    )
    .unwrap();
    app.running = app.source.running(&app.config);
    app.cc_note_versions();
    assert_eq!(app.cc_tab_version(app.tabs.get(tab).unwrap()), Some(v("2.1.335")));
}

fn own_seams(dir: &Path, download: own::Download) -> Seams {
    let mut s = seams(dir, None, Vec::new());
    s.own = Some(OwnSeam { target: own::Own { home: dir.join("own") }, download });
    s
}

fn fake_release(version: &Version, path: &Path, _: &dyn Fn() -> bool) -> Result<(), String> {
    saying(path, &format!("{version} (Claude Code)"));
    own::record_for_test(path, version)
}

fn own_window(dir: &Path, version: &str, download: own::Download) -> AppState {
    let _ = std::fs::remove_file(dir.join("claude-code-ok.json"));
    let mut app = window(own_seams(dir, download));
    app.config.updates.own_copy = true;
    app.config.updates.base = served(dir, &[version]);
    app.start_cc_update(Instant::now());
    app
}

fn current(target: &own::Own) -> PathBuf {
    target.program(&target.snapshot().unwrap().current.unwrap())
}

#[test]
fn own_install_publishes_only_a_verified_release_and_keeps_the_previous_good_copy() {
    let dir = Scratch::created("cs-cc-own-copy");
    let system_dir = dir.join("system");
    std::fs::create_dir(&system_dir).unwrap();
    let system = stand_in(&system_dir, "2.1.333");
    let system_bytes = std::fs::read(&system).unwrap();
    let target = own::Own { home: dir.join("own") };

    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    assert_eq!(app.cc_update.installed, Some(v("2.1.335")));
    let first = current(&target);

    let mut app = own_window(&dir, "2.1.335", Arc::new(|_, _, _| panic!("already installed")));
    until_released(&mut app);
    assert_eq!(app.cc_update.outcome.as_deref(), Some("Switch's copy is the newest checked."));

    for failed in [false, true] {
        let mut app = own_window(
            &dir,
            "2.1.340",
            Arc::new(move |version, staged, _| {
                assert_ne!(staged, current(&own::Own { home: staged.ancestors().nth(3).unwrap().to_owned() }));
                saying(staged, "2.1.339 (Claude Code)");
                if failed { Err("stand-in download failed".into()) } else { own::record_for_test(staged, version) }
            }),
        );
        until_released(&mut app);
        assert_eq!(app.cc_update.installed, Some(v("2.1.335")));
        assert_eq!(current(&target), first);
        assert_eq!(std::fs::read_dir(target.versions()).unwrap().count(), 1);
        let notice = format!("{:?}", app.info);
        assert!(
            notice.contains(if failed { "stand-in download failed" } else { "reported 2.1.339, expected 2.1.340" }),
            "{notice}"
        );
    }

    let mut app = own_window(&dir, "2.1.340", Arc::new(fake_release));
    until_released(&mut app);
    let second = current(&target);
    assert_ne!(first, second);
    assert_eq!(own::verify_version(&first, &v("2.1.335"), lookup::VERSION_LIMIT), Ok(v("2.1.335")));
    assert_eq!(app.cc_update.installed, Some(v("2.1.340")));

    let mut app = own_window(&dir, "2.1.341", Arc::new(fake_release));
    until_released(&mut app);
    assert!(second.is_file());
    assert_eq!(std::fs::read(&system).unwrap(), system_bytes);
    assert!(calls(&system_dir).is_empty());
}

#[test]
fn a_private_copy_hash_timeout_allows_a_fresh_launch_check_without_downloading() {
    let dir = Scratch::created("cs-cc-own-retry-hash");
    let target = own::Own { home: dir.join("own") };
    let version = v("2.1.335");
    let stage = target.stage().unwrap();
    let program = own::Own::staged_program(&stage);
    program_at(
        &program,
        "@echo ran>executed.txt\r\n@echo 2.1.335 (Claude Code)\r\n",
        "echo ran > executed.txt\necho '2.1.335 (Claude Code)'\n",
    );
    own::record_for_test(&program, &version).unwrap();
    target.publish(&target.snapshot().unwrap(), false, stage, &version).unwrap();
    let marker = program.with_file_name("executed.txt");
    own::time_out_hash_once(program.clone());

    let downloads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts = downloads.clone();
    let mut app = own_window(
        &dir,
        "2.1.335",
        Arc::new(move |version, program, cancel| {
            attempts.fetch_add(1, Ordering::Relaxed);
            fake_release(version, program, cancel)
        }),
    );
    until_released(&mut app);
    assert_eq!(app.cc_update.outcome.as_deref(), Some(own::HASH_TIMEOUT));
    assert_eq!(current(&target), program);
    assert!(!marker.exists(), "timing out never executes the private copy");

    own::follow(Some(target.clone()), true);
    let result = own::program_for_worker(Path::new("claude")).unwrap();
    let guard = own::guard_spawn(&program);
    own::follow(None, false);
    assert_eq!(result.unwrap(), program);
    guard.unwrap();
    assert!(marker.is_file(), "a fresh verification ran the same executable");
    assert_eq!(downloads.load(Ordering::Relaxed), 0);
}

#[test]
fn modified_private_executable_is_never_probed_and_startup_repairs_it() {
    let dir = Scratch::created("cs-cc-own-tamper");
    let target = own::Own { home: dir.join("own") };
    let write = |path: &Path, flag: u8| {
        program_at(
            path,
            &format!("@if {flag}==1 echo ran>executed.txt\r\n@echo 2.1.335 (Claude Code)\r\n"),
            &format!("if [ {flag} = 1 ]; then echo ran > executed.txt; fi\necho '2.1.335 (Claude Code)'\n"),
        );
    };
    let mut app = own_window(
        &dir,
        "2.1.335",
        Arc::new(move |version, path, _| {
            write(path, 0);
            own::record_for_test(path, version)
        }),
    );
    until_released(&mut app);
    let old = current(&target);
    let marker = old.with_file_name("executed.txt");
    assert!(!marker.exists());
    own::follow(Some(target.clone()), true);
    assert_eq!(own::program_for_worker(Path::new("claude")).unwrap().unwrap(), old);
    let before = std::fs::metadata(&old).unwrap();
    write(&old, 1);
    std::fs::File::options().write(true).open(&old).unwrap().set_modified(before.modified().unwrap()).unwrap();
    assert_eq!(std::fs::metadata(&old).unwrap().len(), before.len());
    assert!(own::guard_spawn(&old).is_err(), "the previous verification no longer authorizes the path");
    let error = own::program_for_worker(Path::new("claude")).unwrap().unwrap_err().to_string();
    assert!(error.contains("SHA-256"), "{error}");
    assert!(!marker.exists(), "the replacement was not run even though it prints the expected version");
    own::follow(None, false);

    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    assert_ne!(current(&target), old, "a hash mismatch repairs even the same release version");
    assert_eq!(app.cc_update.installed, Some(v("2.1.335")));
    assert!(!marker.exists());
}

#[test]
fn changing_the_copy_setting_during_lookup_cancels_even_if_changed_back() {
    let dir = Scratch::created("cs-cc-own-change-mode");
    let program = stand_in(&dir, "2.1.333");
    let mut seams = own_seams(&dir, Arc::new(|_, _, _| panic!("cancelled")));
    // A fake system candidate makes any re-selection of the install target observable.
    seams.program = Some(program);
    let (started, entered) = std::sync::mpsc::channel();
    let (proceed, gate) = std::sync::mpsc::channel();
    let gate = Mutex::new(gate);
    seams.fetch = Arc::new(move |_, _| {
        started.send(()).unwrap();
        gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(b"claude-code-ok: 1\nok: 2.1.340\n".to_vec())
    });
    let mut app = window(seams);
    app.config.updates.own_copy = true;
    app.config.updates.base = "https://example.test".into();
    app.start_cc_update(Instant::now());
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    for enabled in [false, true] {
        app.config.updates.own_copy = enabled;
        app.cc_follow_base();
    }
    proceed.send(()).unwrap();
    until_released(&mut app);
    assert_eq!(app.cc_update.outcome.as_deref(), Some("Not updated: the update settings changed."));
    assert!(!dir.join("own").exists());
    assert!(calls(&dir).iter().all(|call| call == "--version"));
}

#[test]
fn changing_the_setting_during_staging_leaves_the_current_copy_selected() {
    let dir = Scratch::created("cs-cc-own-cancel-stage");
    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    let target = own::Own { home: dir.join("own") };
    let before = current(&target);
    let (started, entered) = std::sync::mpsc::channel();
    let (proceed, gate) = std::sync::mpsc::channel();
    let gate = Mutex::new(gate);
    let mut app = own_window(
        &dir,
        "2.1.340",
        Arc::new(move |version, path, cancelled| {
            fake_release(version, path, cancelled)?;
            started.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(cancelled());
            Ok(())
        }),
    );
    wait(|| {
        app.cc_update_tick(Instant::now());
        entered.try_recv().ok()
    });
    app.config.updates.own_copy = false;
    app.cc_follow_base();
    proceed.send(()).unwrap();
    until_released(&mut app);
    assert_eq!(current(&target), before);
    assert_eq!(std::fs::read_dir(target.versions()).unwrap().count(), 1);
}

#[test]
fn a_missing_or_broken_own_copy_refuses_launches_with_a_reinstall_hint() {
    let dir = Scratch::created("cs-cc-own-missing");
    let target = own::Own { home: dir.join("own") };
    let mut app = window(own_seams(&dir, Arc::new(|_, _, _| panic!("update disabled"))));
    app.config.updates.base = served(&dir, &["2.1.335"]);
    app.config.updates.claude_code = false;
    app.start_cc_update(Instant::now());
    until_kept(&mut app);
    assert!(app.cc_update.outcome.as_deref().is_some_and(|outcome| outcome.contains(own::REINSTALL)));
    assert!(!target.home.exists());

    own::follow(Some(target.clone()), true);
    let launch = || {
        wait(|| match crate::run::native_program(Path::new("claude")) {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
            other => Some(other),
        })
    };
    let error = launch().unwrap_err().to_string();
    assert!(error.contains("missing") && error.contains(own::REINSTALL), "{error}");
    let preselected = dir.join("system").join(install::PROGRAM);
    let pre_err = wait(|| match crate::run::native_program(&preselected) {
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
        other => Some(other),
    })
    .unwrap_err()
    .to_string();
    assert!(pre_err.contains(own::REINSTALL), "{pre_err}");

    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    let program = current(&target);
    own::follow(Some(target.clone()), true);
    assert_eq!(launch().unwrap(), program);
    let delayed = claude_switch_stream::child::Spawn {
        program: preselected,
        exec_program: None,
        args: Vec::new(),
        cwd: None,
        env: vec![("DISABLE_AUTOUPDATER".into(), "0".into())],
        env_remove: Vec::new(),
    };
    let resolved = wait(|| match crate::stream_tab::resolve_spawn(delayed.clone(), || {}) {
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
        other => Some(other),
    })
    .unwrap();
    assert_eq!(resolved.program, program);
    assert_eq!(resolved.env, [("DISABLE_AUTOUPDATER".into(), "1".into())]);
    assert!(own::is_own(&program));
    assert!(own::program_for(Path::new("node")).is_none());
    saying(&program, "2.1.334 (Claude Code)");
    let error = launch().unwrap_err().to_string();
    assert!(error.contains("SHA-256") && error.contains(own::REINSTALL), "{error}");
    own::follow(Some(target), false);
    assert!(own::is_own(&program), "an already selected private path still disables self-updates");
    assert!(own::program_for(Path::new("claude")).is_none());
    own::follow(None, false);
}

#[test]
fn an_offline_broken_active_copy_falls_back_to_a_verified_non_withdrawn_previous_release() {
    let dir = Scratch::created("cs-cc-own-previous-fallback");
    let target = own::Own { home: dir.join("own") };
    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    let previous = current(&target);

    let mut app = own_window(&dir, "2.1.336", Arc::new(fake_release));
    until_released(&mut app);
    let active = current(&target);
    assert_ne!(active, previous);

    // Remove the active binary and start offline so reinstalling is unavailable.
    std::fs::remove_file(&active).unwrap();
    let mut offline = window(own_seams(&dir, Arc::new(|_, _, _| panic!("offline"))));
    offline.config.updates.base = "https://offline.invalid/releases".into();
    offline.cc_update.seams.as_mut().unwrap().fetch = Arc::new(|_, _| Err("offline".into()));
    offline.start_cc_update(Instant::now());
    until_released(&mut offline);

    own::follow(Some(target.clone()), true);
    let chosen = own::program_for_worker(Path::new("claude")).unwrap().unwrap();
    assert_eq!(chosen, previous, "verified non-withdrawn previous release should be offered offline");
    let guard = own::guard_spawn(&chosen).unwrap();
    assert!(guard.is_some());
    drop(guard);

    // The window-thread async path resolves the same verified previous release off-thread.
    let woken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wake_flag = woken.clone();
    let first = own::program_for_with_wake(
        Path::new("claude"),
        Some(Box::new(move || wake_flag.store(true, std::sync::atomic::Ordering::SeqCst))),
        None,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(first.kind(), std::io::ErrorKind::WouldBlock);
    assert!(own::verification_pending(&first).is_some());
    let async_chosen = wait(|| match own::program_for(Path::new("claude")).unwrap() {
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
        other => Some(other),
    })
    .unwrap();
    assert_eq!(async_chosen, previous);
    assert!(woken.load(std::sync::atomic::Ordering::SeqCst));

    // A tampered previous release must never be accepted.
    saying(&previous, "2.1.335 (Claude Code) tampered");
    let err = own::program_for_worker(Path::new("claude")).unwrap().unwrap_err().to_string();
    assert!(err.contains(own::REINSTALL), "{err}");
    own::follow(None, false);
}

#[test]
fn a_withdrawn_previous_release_is_never_used_as_an_offline_fallback() {
    let dir = Scratch::created("cs-cc-own-previous-withdrawn");
    let target = own::Own { home: dir.join("own") };
    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    let previous = current(&target);

    let mut app = own_window(&dir, "2.1.336", Arc::new(fake_release));
    until_released(&mut app);
    let active = current(&target);
    assert_ne!(active, previous);

    // Record 2.1.335 as withdrawn in the remembered list and remove the active binary.
    let remembered_path = dir.join("claude-code-ok.json");
    let mut remembered = list::Remembered::default();
    remembered.took(
        "https://example.invalid/releases",
        1_000,
        &list::List { passed: vec![v("2.1.336")], withdrawn: vec![v("2.1.335")] },
    );
    remembered.write(&remembered_path).unwrap();
    std::fs::remove_file(&active).unwrap();

    own::follow_with_checked(
        Some(target),
        true,
        own::CheckedContext {
            base: "https://example.invalid/releases".into(),
            remembered: Some(remembered_path),
            withdrawn: vec![v("2.1.335")],
        },
    );
    let err = own::program_for_worker(Path::new("claude")).unwrap().unwrap_err().to_string();
    assert!(err.contains("withdrawn") && err.contains(own::REINSTALL), "{err}");
    own::follow(None, false);
}

/// A window's `claude` follows the setting from its start and at once when it changes, and
/// only for a real source.
#[test]
fn a_windows_claude_follows_the_own_copy_setting() {
    let dir = Scratch::created("cs-cc-own-follow");
    let roots = claude_switch_core::Roots { home: dir.to_path_buf(), appdata: dir.to_path_buf() };
    let mut config = claude_switch_core::config::load(&roots);
    config.updates.own_copy = true;
    claude_switch_core::config::save(&roots, &config).unwrap();
    let mut app = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let target = own::Own::at(&roots);
    assert!(target.home.starts_with(roots.config_file().parent().unwrap()));
    assert_eq!(own::in_use(), Some(target));
    app.config.updates.own_copy = false;
    app.cc_follow_base();
    assert_eq!(own::in_use(), None);
}

#[test]
fn a_reused_pid_never_credits_another_sessions_version_to_a_tab() {
    let dir = Scratch::created("cs-cc-reused-pid");
    let mut app = AppState::new(
        Source::Demo,
        Some(false),
        WindowFile { restore_tabs: RestoreTabs::Always, ..Default::default() },
    );
    app.load_tab_restore();
    app.apply_scan(crate::demo::scan(&app.config));
    assert!(app.restore_tabs_if_always(Instant::now()));
    let tabs: Vec<(u64, String)> =
        app.tabs.list.iter().filter_map(|t| Some((t.id, t.resume_id.clone()?))).take(2).collect();
    assert_eq!(tabs.len(), 2);
    let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
    let cli = roots.primary_cli_dir();
    app.source = Source::Real(roots);
    app.config.accounts[0].cli_dir = cli.clone();
    let pid = 4242;

    // 1. Re-reading the file on disk by pid would see another session's newer record written after
    //    pid reuse; the version must come from the record already read for tab 0.
    std::fs::create_dir_all(cli.join("sessions")).unwrap();
    std::fs::write(
        cli.join("sessions").join(format!("{pid}.json")),
        format!(r#"{{"pid":{pid},"sessionId":"{}","version":"2.1.399"}}"#, tabs[1].1),
    )
    .unwrap();
    app.running = vec![claude_switch_core::Running {
        session_id: tabs[0].1.clone(),
        pid,
        app: claude_switch_core::App::Cli,
        account: app.config.accounts[0].slug.clone(),
        cwd: dir.to_path_buf(),
        version: Some("2.1.340".into()),
    }];
    app.cc_note_versions();
    assert_eq!(app.cc_tab_version(app.tabs.get(tabs[0].0).unwrap()), Some(v("2.1.340")));
    assert_eq!(app.cc_tab_version(app.tabs.get(tabs[1].0).unwrap()), None);

    // 2. Tab 0 ends and tab 1 starts on the same reused pid before the next poll: tab 1 gets its
    //    own version (not tab 0's cached version for that pid).
    app.running = vec![claude_switch_core::Running {
        session_id: tabs[1].1.clone(),
        pid,
        app: claude_switch_core::App::Cli,
        account: app.config.accounts[0].slug.clone(),
        cwd: dir.to_path_buf(),
        version: Some("2.1.335".into()),
    }];
    app.cc_note_versions();
    assert_eq!(app.cc_tab_version(app.tabs.get(tabs[0].0).unwrap()), None);
    assert_eq!(app.cc_tab_version(app.tabs.get(tabs[1].0).unwrap()), Some(v("2.1.335")));

    // 3. Same reused pid without a version yet: tab 1 has no version, never an earlier tab's.
    app.running[0].version = None;
    app.cc_note_versions();
    assert_eq!(app.cc_tab_version(app.tabs.get(tabs[1].0).unwrap()), None);
}

#[test]
fn json_refusal_checks_disk_withdrawals_before_in_memory_passed_and_recorded() {
    let dir = Scratch::created("cs-cc-disk-withdrawal");
    let remembered_path = dir.join("claude-code-ok.json");
    let base = "https://updates.example/cs";
    let recorded = claude_switch_stream::caps::RECORDED[0];
    let recorded_v = v(recorded);
    let in_memory_v = v("2.1.340");

    let mut initial = list::Remembered::default();
    initial.took(base, 1_000, &list::List { passed: vec![in_memory_v.clone()], withdrawn: vec![] });
    initial.write(&remembered_path).unwrap();

    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.config.updates.base = base.into();
    app.config.updates.claude_code = true;
    app.cc_update = CcUpdate::with_seams(seams(&dir, None, Vec::new()));
    app.cc_read_checked();
    assert!(app.cc_json_refusal(Some("2.1.340")).is_none());
    assert!(app.cc_json_refusal(Some(recorded)).is_none());

    // Another window writes a withdrawal for both the in-memory passed version and a RECORDED one.
    let mut updated = list::Remembered::default();
    updated.took(base, 2_000, &list::List { passed: vec![], withdrawn: vec![in_memory_v, recorded_v] });
    updated.write(&remembered_path).unwrap();

    let refused_passed = app.cc_json_refusal(Some("2.1.340")).expect("in-memory passed must be refused");
    assert!(refused_passed.contains("withdrawn"), "{refused_passed}");
    let refused_recorded = app.cc_json_refusal(Some(recorded)).expect("RECORDED version must be refused");
    assert!(refused_recorded.contains("withdrawn"), "{refused_recorded}");
}

#[test]
fn lookup_merges_withdrawals_written_by_another_window() {
    let dir = Scratch::created("cs-cc-merge-withdrawal");
    let remembered_path = dir.join("claude-code-ok.json");
    let base = "https://updates.example/cs";

    let mut initial = list::Remembered::default();
    initial.took(base, 1_000, &list::List { passed: vec![v("2.1.335")], withdrawn: vec![] });
    initial.write(&remembered_path).unwrap();

    let race_path = remembered_path.clone();
    let ask = lookup::Ask {
        base: base.into(),
        remembered: Some(remembered_path.clone()),
        program: None,
        own: None,
        own_version: None,
        native: None,
        versions: None,
        fetch: Arc::new(move |_, _| {
            // Another window withdraws 2.1.335 while this lookup is fetching an older/cached list.
            let mut other = list::Remembered::read(&race_path).unwrap_or_default();
            other.took(base, 2_000, &list::List { passed: vec![v("2.1.340")], withdrawn: vec![v("2.1.335")] });
            other.write(&race_path).unwrap();
            Ok(b"claude-code-ok: 1\nok: 2.1.335\nok: 2.1.340\n".to_vec())
        }),
        running: Arc::new(Vec::new),
        now_ms: 1_000 + list::FRESH_MS + 10,
        limit: LOOKUP_LIMIT,
        version_limit: Duration::from_secs(2),
        cancel: Arc::new(AtomicBool::new(false)),
        install: false,
    };

    let answer = lookup::run(&ask, || {});
    assert!(answer.known.withdrawn.contains(&v("2.1.335")), "answer.known={:?}", answer.known);
    assert!(!answer.known.passed.contains(&v("2.1.335")), "answer.known={:?}", answer.known);
    let saved = list::Remembered::read(&remembered_path).unwrap();
    assert!(saved.withdrawn.contains(&v("2.1.335")), "saved={saved:?}");
    assert!(!saved.passed.contains(&v("2.1.335")), "saved={saved:?}");
}

#[test]
fn verified_own_selection_carries_through_second_lookup_without_would_block() {
    let dir = Scratch::created("cs-cc-own-carry-selection");
    let target = own::Own { home: dir.join("own") };
    let mut app = own_window(&dir, "2.1.335", Arc::new(fake_release));
    until_released(&mut app);
    let expected = current(&target);
    own::follow(Some(target.clone()), true);

    // First selection (as in handover prep or CLI worker handoff): resolves and removes from SELECTIONS.
    let selected = wait(|| match own::program_for(Path::new("claude")).unwrap() {
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
        other => Some(other),
    })
    .unwrap();
    assert_eq!(selected, expected);

    // Second lookup with the carried verified path (as in tab_launch) must succeed immediately,
    // never returning WouldBlock, and guard_spawn must accept the pinned binary.
    let carried = own::program_for_with_wake(&selected, None, None).unwrap().unwrap();
    assert_eq!(carried, expected);
    assert!(own::guard_spawn(&carried).unwrap().is_some());

    // Tampering with the binary invalidates the carried selection and guard_spawn refuses it.
    saying(&selected, "2.1.334 (Claude Code)");
    assert!(own::guard_spawn(&selected).is_err());
    own::follow(None, false);
}
