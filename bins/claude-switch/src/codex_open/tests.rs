use super::*;
use crate::source::Source;
use crate::winfile::WindowFile;

fn demo() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(true), WindowFile::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st
}

#[test]
fn codex_starts_in_the_folder_with_the_note_after_the_options() {
    let folder = std::env::temp_dir().join("cs-codex folder");
    let program = Path::new("C:/tools/codex.exe");
    let l = codex_launch(program, &folder, Some("--looks like an option"));
    assert_eq!(l.program, program);
    assert_eq!(l.cwd.as_deref(), Some(folder.as_path()), "started in the session's folder");
    assert_eq!(
        l.args,
        ["--cd".to_owned(), folder.to_string_lossy().into_owned(), "--".into(), "--looks like an option".into()]
    );
    assert_eq!(l.label, "Codex · cs-codex folder");
    assert!(l.env_remove.iter().any(|k| k == "CLAUDE_CONFIG_DIR"), "no Claude account leaks in");
    let fresh = codex_launch(program, &folder, None);
    assert_eq!(fresh.args, ["--cd".to_owned(), folder.to_string_lossy().into_owned()], "a new session: no prompt");
    assert_eq!(fresh.cwd.as_deref(), Some(folder.as_path()));
    assert!(fresh.env_remove.iter().any(|k| k == "CLAUDE_CONFIG_DIR"), "no Claude account leaks in");
    assert!(!fresh.env.keys().any(|k| k.starts_with("CODEX_")), "no Codex overrides: the owner's own config applies");
}

#[test]
fn new_codex_tab_asks_for_a_folder_only_and_opens_a_tab_that_is_no_claude_session() {
    let mut st = demo();
    st.command(std::time::Instant::now(), crate::actions::NEW_CODEX, None);
    assert!(matches!(st.dialog, Some(crate::dialogs::Dialog::NewSession(_))));
    let folder = st.sessions[0].cwd.clone();
    crate::dialogs::text_input(&mut st, &folder.to_string_lossy());
    crate::dialogs::click(&mut st, std::time::Instant::now(), crate::dialogs::OK, 0.0);
    assert!(st.dialog.is_none(), "{:?}", st.info.as_ref().map(|i| i.message().to_owned()));
    let tab = st.tabs.shown().expect("the new tab is shown");
    assert!(tab.codex, "a Codex tab");
    assert_eq!(tab.folder.as_deref(), Some(folder.as_path()), "its folder is kept once, in Tab::folder");
    assert!(tab.opencode.is_none());
    assert!(tab.session.is_none() && tab.account.is_none() && tab.pane.is_none() && tab.cwd.is_none());
    assert!(tab.label.starts_with("Codex · "));
    assert!(tab.term.screen.row_text(0).contains("new session"), "no first prompt");
}

#[test]
fn the_chatgpt_link_carries_the_note_and_the_folder_encoded() {
    let url = chatgpt_url(Path::new(r"\\?\C:\work\my repo"), "## Goal\nFix & go? 100%");
    assert_eq!(url, "codex://new?prompt=%23%23%20Goal%0AFix%20%26%20go%3F%20100%25&path=C%3A%5Cwork%5Cmy%20repo");
    let note = "## Goal\nSee transcript C:/Users/me/.claude/projects/x/abc.jsonl\n";
    let (url, whole) = chatgpt_link(Path::new("C:/w"), note, Path::new("C:/h/note.md")).unwrap();
    assert!(url.contains("abc.jsonl"), "the transcript link is passed as written");
    assert!(whole);
    assert_eq!(chatgpt_toast(whole), CHATGPT_OPENED);
    // A verbatim network path is the plain `\\server\share` form.
    let url = chatgpt_url(Path::new(r"\\?\UNC\server\share\repo"), "x");
    assert!(url.ends_with("&path=%5C%5Cserver%5Cshare%5Crepo"), "{url}");
}

#[test]
fn a_long_note_asks_the_chat_to_read_the_saved_file() {
    let note = format!("## Goal\n{}", "word ".repeat(1_000));
    let (url, whole) = chatgpt_link(Path::new("C:/w"), &note, Path::new("C:/h/note.md")).unwrap();
    assert!(url.len() <= URL_MAX);
    assert!(url.contains("note.md") && url.contains("Read%20the%20handover%20file"), "{url}");
    assert!(!whole);
    assert_eq!(chatgpt_toast(whole), CHATGPT_OPENED_FILE, "the toast says the file is asked for");
    assert!(chatgpt_link(Path::new("C:/w"), "/compact", Path::new("x.md")).is_err(), "a command is refused");
}

#[test]
fn the_demo_opens_a_codex_tab_beside_the_source_and_records_nothing() {
    let mut st = demo();
    let session = st.sessions[3].clone();
    let marks = format!("{:?}", st.marks);
    let claude = st.tabs.open(
        crate::tabs::NewTab {
            label: "source".into(),
            color: [1, 2, 3],
            session: Some(session.id.clone()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    st.tabs.open(
        crate::tabs::NewTab { label: "other".into(), color: [1, 2, 3], session: None, account: None },
        crate::term::Term::empty(st.grid),
    );
    let CodexStart::Demo(tab) =
        st.continue_in_codex(&session, "## Goal\nCarry on", Path::new("demo-handover.md")).unwrap()
    else {
        panic!("demo opens immediately");
    };
    let ids: Vec<_> = st.tabs.list.iter().map(|t| t.id).collect();
    let at = ids.iter().position(|&id| id == claude).unwrap();
    assert_eq!(ids[at + 1], tab, "next to the source session's tab");
    assert!(st.tabs.get(tab).unwrap().label.starts_with("Codex · "));
    let handover = st.tabs.get(tab).unwrap();
    assert!(handover.codex && handover.folder.as_deref() == Some(session.cwd.as_path()), "a Codex tab like any other");
    assert!(handover.term.screen.row_text(0).contains("handover as the first prompt"));
    assert_eq!(format!("{:?}", st.marks), marks);
    assert!(st.by_id.contains_key(&session.id), "the original stays");
    let (url, whole) =
        st.continue_in_chatgpt(&session, "## Goal\nCarry on", Path::new("demo-handover.md"), None).unwrap();
    assert!(whole);
    assert!(url.starts_with("codex://new?prompt=%23%23%20Goal"));
}

#[test]
fn an_npm_install_runs_its_native_codex_or_stays_hidden() {
    let dir = std::env::temp_dir().join(format!("cs-npm-codex-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(npm_codex(&dir), None, "no shim");
    std::fs::write(dir.join("codex.cmd"), "").unwrap();
    assert_eq!(npm_codex(&dir), None, "a shim without the native binary stays hidden");
    let triple = if cfg!(target_arch = "aarch64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" };
    let platform = if cfg!(target_arch = "aarch64") { "codex-win32-arm64" } else { "codex-win32-x64" };
    let exe = dir
        .join("node_modules/@openai/codex/node_modules/@openai")
        .join(platform)
        .join("vendor")
        .join(triple)
        .join("bin/codex.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "").unwrap();
    assert_eq!(npm_codex(&dir), Some(exe));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_relative_folder_is_one_absolute_path_for_the_process_and_for_cd() {
    let program = Path::new("C:/tools/codex.exe");
    let l = codex_launch(program, Path::new("project"), None);
    let folder = l.cwd.as_deref().expect("a process folder");
    // Codex CLI reads a relative `--cd` against its own working folder, so passing `project` to
    // both `cwd` and `--cd` would apply it twice (`project/project`).
    assert!(folder.is_absolute(), "{}", folder.display());
    assert!(folder.ends_with("project"), "{}", folder.display());
    assert_eq!(l.args, ["--cd".to_owned(), folder.to_string_lossy().into_owned()], "the same one path as --cd");
    assert_eq!(l.label, "Codex · project");
    let typed = Path::new(".").join("project").join("..").join("project");
    let collapsed = codex_launch(program, &typed, None);
    let collapsed_cwd = collapsed.cwd.as_deref().expect("a process folder");
    assert!(collapsed_cwd.is_absolute(), "{}", collapsed_cwd.display());
    assert_eq!(
        collapsed.args,
        ["--cd".to_owned(), collapsed_cwd.to_string_lossy().into_owned()],
        "cwd and --cd match on every platform"
    );
    #[cfg(windows)]
    assert_eq!(collapsed_cwd, folder, "Windows collapses `..` lexically to one spelling");
    let given = std::env::temp_dir().join("cs-codex folder");
    assert_eq!(codex_launch(program, &given, None).cwd.as_deref(), Some(given.as_path()), "an absolute one is kept");
}

/// A window reading a scratch home as if real.
fn real(scratch: &Path) -> AppState {
    let mut st = demo();
    st.source = Source::Real(claude_switch_core::Roots { home: scratch.to_path_buf(), appdata: scratch.to_path_buf() });
    st
}

/// Waits until `done`, failing after a while.
fn settled(done: impl Fn() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < end, "the opening did not settle");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Pushes a synthetic background opening as if started right now with the current shown tab.
fn push_opening(st: &mut AppState, job: Job<Result<Option<Started>, String>>, beside_session: Option<String>) -> u64 {
    st.codex_opening_seq += 1;
    let id = st.codex_opening_seq;
    let origin_tab = st.tabs.shown_id();
    let tab_gen = st.tabs.selection_gen();
    st.codex_openings.push(Opening { id, job, beside_session, origin_tab, tab_gen, review: None });
    id
}

#[test]
fn a_codex_tab_is_prepared_and_started_off_the_window_thread_and_failures_report_back() {
    let scratch = crate::testing::Scratch::created("cs-codex-open");
    let folder = crate::testing::Scratch::created("cs-codex-folder");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let window = std::thread::current().id();
    let t0 = std::time::Instant::now();
    let pending = st
        .start_codex_tab(&folder, None, None, None, move || {
            started_tx.send(std::thread::current().id()).unwrap();
            // Stands for a slow PATH search or a hanging share.
            let _ = wait.recv();
            None
        })
        .unwrap();
    assert!(matches!(pending, CodexStart::Queued(_)), "real opens run on a background thread");
    assert!(t0.elapsed() < std::time::Duration::from_secs(2), "the window did not wait for the worker");
    assert_ne!(started_rx.recv().unwrap(), window, "the lookup ran on another thread");
    assert!(!st.take_codex_openings(now), "nothing to take while the worker runs");
    assert!(st.tabs.list.is_empty() && st.info.is_none());
    release.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    assert!(st.codex_openings.is_empty());
    let error = st.info.as_ref().expect("the failure reached the window");
    assert_eq!(error.title(), "Could not open Codex");
    assert!(error.message().contains("Codex CLI not found on PATH"), "{}", error.message());
    assert!(st.tabs.list.is_empty(), "no tab for a failed start");
    assert!(!st.take_codex_openings(now), "taken once");
}

#[test]
fn a_missing_folder_is_checked_off_the_window_thread_and_reported_back() {
    let scratch = crate::testing::Scratch::created("cs-codex-missing");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let missing = scratch.join("nowhere");
    let t0 = std::time::Instant::now();
    assert_eq!(st.open_codex_tab(&missing, None).unwrap(), None);
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    let error = st.info.as_ref().expect("the failure is reported");
    assert_eq!(error.title(), "Could not open Codex");
    assert!(error.message().contains("is not an available folder"), "{}", error.message());
    assert!(st.tabs.list.is_empty());
}

#[test]
fn a_background_codex_tab_attaches_with_its_folder_beside_the_handovers_source() {
    let scratch = crate::testing::Scratch::created("cs-codex-attach");
    let folder = crate::testing::Scratch::created("cs-codex-folder-ok");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let session = st.sessions[3].clone();
    let claude = st.tabs.open(
        crate::tabs::NewTab {
            label: "source".into(),
            color: [1, 2, 3],
            session: Some(session.id.clone()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    st.tabs.open(
        crate::tabs::NewTab { label: "other".into(), color: [1, 2, 3], session: None, account: None },
        crate::term::Term::empty(st.grid),
    );
    let grid = st.grid;
    let started = Started { folder: folder.to_path_buf(), label: codex_label(&folder), term: Term::empty(grid) };
    let job = Job::start(|| {}, move |_, _| Ok(Some(started))).unwrap();
    push_opening(&mut st, job, Some(session.id.clone()));
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    let tab = st.tabs.shown().expect("the new tab is shown");
    assert!(tab.codex);
    assert_eq!(tab.folder.as_deref(), Some(&*folder), "kept once, in Tab::folder");
    assert!(tab.opencode.is_none());
    assert!(tab.session.is_none() && tab.account.is_none() && tab.pane.is_none() && tab.cwd.is_none());
    assert!(tab.label.starts_with("Codex · "));
    let ids: Vec<_> = st.tabs.list.iter().map(|t| t.id).collect();
    let at = ids.iter().position(|&id| id == claude).unwrap();
    assert_eq!(ids[at + 1], tab.id, "placed next to the source session's tab");
}

#[test]
fn take_codex_openings_collects_a_finished_job_while_running_is_still_true() {
    let scratch = crate::testing::Scratch::created("cs-codex-wake-race");
    let folder = crate::testing::Scratch::created("cs-codex-wake-folder");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let (woken_tx, woken_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let grid = st.grid;
    let started = Started { folder: folder.to_path_buf(), label: codex_label(&folder), term: Term::empty(grid) };
    // `Job::Ending::drop` writes the result, invokes `wake`, and only THEN clears `running`.
    // Holding `wake` at a channel reproduces the exact window where `running()` is still true.
    let job = Job::start(
        move || {
            let _ = woken_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
        },
        move |_, _| Ok(Some(started)),
    )
    .unwrap();
    push_opening(&mut st, job, None);
    woken_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("final wake fired");
    assert!(st.codex_openings[0].job.running(), "reproduced the window before running clears");
    assert!(st.take_codex_openings(now), "take() collects the finished opening despite running == true");
    assert!(st.codex_openings.is_empty());
    assert!(st.tabs.shown().is_some_and(|t| t.codex));
    release_tx.send(()).unwrap();
}

#[test]
fn early_pty_output_before_attach_is_drained_and_not_lost_to_coalesced_wakes() {
    let scratch = crate::testing::Scratch::created("cs-codex-early-pty");
    let folder = crate::testing::Scratch::created("cs-codex-early-folder");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wake_count = wakes.clone();
    #[cfg(windows)]
    let cmd = {
        let comspec = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("cmd.exe"))
            .unwrap_or_else(|| PathBuf::from("cmd.exe"));
        mdshared_pty::Command::new(comspec).args(["/d", "/c", "echo CODEX_EARLY_WAKE"]).cwd(&*folder)
    };
    #[cfg(not(windows))]
    let cmd = mdshared_pty::Command::new("/bin/sh").args(["-c", "echo CODEX_EARLY_WAKE"]).cwd(&*folder);
    let term = Term::spawn(&cmd, st.grid, move || {
        wake_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })
    .expect("spawn tiny command in PTY");
    // Wait until the PTY has already sent its coalesced wake (and the child wrote its banner)
    // BEFORE the tab is attached to `st.tabs`.
    settled(|| wakes.load(std::sync::atomic::Ordering::SeqCst) > 0);
    // Give the short echo command a moment so its bytes are buffered in the PTY before attach.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while term.pty.as_ref().is_some_and(mdshared_pty::Pty::running) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let started = Started { folder: folder.to_path_buf(), label: codex_label(&folder), term };
    let job = Job::start(|| {}, move |_, _| Ok(Some(started))).unwrap();
    push_opening(&mut st, job, None);
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    let tab = st.tabs.shown().expect("tab attached");
    let screen: String = (0..tab.term.screen.rows()).map(|r| tab.term.screen.row_text(r)).collect();
    assert!(screen.contains("CODEX_EARLY_WAKE"), "early PTY output was drained on attach: {screen:?}");
}

#[test]
fn a_slow_codex_opening_does_not_steal_focus_after_tab_switch_or_newer_opening() {
    let scratch = crate::testing::Scratch::created("cs-codex-focus");
    let folder = crate::testing::Scratch::created("cs-codex-focus-folder");
    let mut st = real(&scratch);
    let now = std::time::Instant::now();
    let a = st.tabs.open(
        crate::tabs::NewTab { label: "A".into(), color: [1, 2, 3], session: None, account: None },
        Term::empty(st.grid),
    );
    let b = st.tabs.open(
        crate::tabs::NewTab { label: "B".into(), color: [1, 2, 3], session: None, account: None },
        Term::empty(st.grid),
    );
    st.show_tab(a);

    // 1. User switches from A to B while opening #1 is in flight -> attaches in background.
    let (rel1, wait1) = std::sync::mpsc::channel::<()>();
    let started1 = Started { folder: folder.to_path_buf(), label: "Codex · one".into(), term: Term::empty(st.grid) };
    let job1 = Job::start(
        || {},
        move |_, _| {
            let _ = wait1.recv();
            Ok(Some(started1))
        },
    )
    .unwrap();
    push_opening(&mut st, job1, None);
    st.show_tab(b);
    rel1.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.active, Some(b), "switching tabs keeps focus on B");
    assert!(st.tabs.list.iter().any(|t| t.codex && t.label == "Codex · one"), "tab attached in background");

    // 2. User switches away and back before completion -> still does not steal focus.
    let (rel2, wait2) = std::sync::mpsc::channel::<()>();
    let started2 = Started { folder: folder.to_path_buf(), label: "Codex · two".into(), term: Term::empty(st.grid) };
    let job2 = Job::start(
        || {},
        move |_, _| {
            let _ = wait2.recv();
            Ok(Some(started2))
        },
    )
    .unwrap();
    push_opening(&mut st, job2, None);
    st.show_tab(a);
    st.show_tab(b);
    rel2.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.active, Some(b), "switching away and back still attaches in background");

    // 3. Opening #3 then newer opening #4: #3 finishes first -> background; #4 finishes -> focuses.
    let (rel3, wait3) = std::sync::mpsc::channel::<()>();
    let (rel4, wait4) = std::sync::mpsc::channel::<()>();
    let started3 = Started { folder: folder.to_path_buf(), label: "Codex · three".into(), term: Term::empty(st.grid) };
    let started4 = Started { folder: folder.to_path_buf(), label: "Codex · four".into(), term: Term::empty(st.grid) };
    let job3 = Job::start(
        || {},
        move |_, _| {
            let _ = wait3.recv();
            Ok(Some(started3))
        },
    )
    .unwrap();
    let job4 = Job::start(
        || {},
        move |_, _| {
            let _ = wait4.recv();
            Ok(Some(started4))
        },
    )
    .unwrap();
    push_opening(&mut st, job3, None);
    push_opening(&mut st, job4, None);
    rel3.send(()).unwrap();
    settled(|| !st.codex_openings[0].job.running());
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.active, Some(b), "older opening #3 yields to newer pending opening #4");
    rel4.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.shown().map(|t| t.label.as_str()), Some("Codex · four"), "newest opening takes focus");

    // 4. Reverse order: newer #6 finishes and focuses, then slower #5 finishes in background.
    let (rel5, wait5) = std::sync::mpsc::channel::<()>();
    let (rel6, wait6) = std::sync::mpsc::channel::<()>();
    let started5 = Started { folder: folder.to_path_buf(), label: "Codex · five".into(), term: Term::empty(st.grid) };
    let started6 = Started { folder: folder.to_path_buf(), label: "Codex · six".into(), term: Term::empty(st.grid) };
    let job5 = Job::start(
        || {},
        move |_, _| {
            let _ = wait5.recv();
            Ok(Some(started5))
        },
    )
    .unwrap();
    let job6 = Job::start(
        || {},
        move |_, _| {
            let _ = wait6.recv();
            Ok(Some(started6))
        },
    )
    .unwrap();
    push_opening(&mut st, job5, None);
    push_opening(&mut st, job6, None);
    rel6.send(()).unwrap();
    settled(|| !st.codex_openings[1].job.running());
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.shown().map(|t| t.label.as_str()), Some("Codex · six"), "faster newer #6 takes focus");
    rel5.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings(now));
    assert_eq!(st.tabs.shown().map(|t| t.label.as_str()), Some("Codex · six"), "slower older #5 stays in background");
    assert!(st.tabs.list.iter().any(|t| t.label == "Codex · five"));
}

#[test]
fn poll_job_retries_take_after_running_turns_false() {
    use crate::state::{PollJob, poll_job_with};
    // Worker finishes between the first empty `take()` and `!running()`: second `take()` saves it.
    let mut calls = 0;
    let outcome = poll_job_with(
        || {
            calls += 1;
            (calls == 2).then_some(42u32)
        },
        || false,
    );
    assert_eq!(outcome, PollJob::Done(42));
    assert_eq!(calls, 2);

    // Truly panicked (empty before and after `!running()`).
    let mut calls = 0;
    let panicked: PollJob<u32> = poll_job_with(
        || {
            calls += 1;
            None
        },
        || false,
    );
    assert_eq!(panicked, PollJob::Panicked);
    assert_eq!(calls, 2);

    // Still running: stops after one `take()`.
    let mut calls = 0;
    let pending: PollJob<u32> = poll_job_with(
        || {
            calls += 1;
            None
        },
        || true,
    );
    assert_eq!(pending, PollJob::Pending);
    assert_eq!(calls, 1);

    // Result already present on first `take()`: never asks `running()`.
    let ready = poll_job_with(|| Some(7u32), || panic!("should not check running"));
    assert_eq!(ready, PollJob::Done(7));
}
