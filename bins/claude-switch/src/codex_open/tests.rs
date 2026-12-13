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
    let tab = st.continue_in_codex(&session, "## Goal\nCarry on", Path::new("demo-handover.md")).unwrap().unwrap();
    let ids: Vec<_> = st.tabs.list.iter().map(|t| t.id).collect();
    let at = ids.iter().position(|&id| id == claude).unwrap();
    assert_eq!(ids[at + 1], tab, "next to the source session's tab");
    assert!(st.tabs.get(tab).unwrap().label.starts_with("Codex · "));
    let handover = st.tabs.get(tab).unwrap();
    assert!(handover.codex && handover.folder.as_deref() == Some(session.cwd.as_path()), "a Codex tab like any other");
    assert!(handover.term.screen.row_text(0).contains("handover as the first prompt"));
    assert_eq!(format!("{:?}", st.marks), marks);
    assert!(st.by_id.contains_key(&session.id), "the original stays");
    let (url, whole) = st.continue_in_chatgpt(&session, "## Goal\nCarry on", Path::new("demo-handover.md")).unwrap();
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
    assert_eq!(codex_launch(program, &typed, None).cwd, Some(folder.to_path_buf()), "cleaned to one spelling");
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

#[test]
fn a_codex_tab_is_prepared_and_started_off_the_window_thread_and_failures_report_back() {
    let scratch = crate::testing::Scratch::created("cs-codex-open");
    let folder = crate::testing::Scratch::created("cs-codex-folder");
    let mut st = real(&scratch);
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
    assert_eq!(pending, None, "real opens run on a background thread");
    assert!(t0.elapsed() < std::time::Duration::from_secs(2), "the window did not wait for the worker");
    assert_ne!(started_rx.recv().unwrap(), window, "the lookup ran on another thread");
    assert!(!st.take_codex_openings(), "nothing to take while the worker runs");
    assert!(st.tabs.list.is_empty() && st.info.is_none());
    release.send(()).unwrap();
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings());
    assert!(st.codex_openings.is_empty());
    let error = st.info.as_ref().expect("the failure reached the window");
    assert_eq!(error.title(), "Could not open Codex");
    assert!(error.message().contains("Codex CLI not found on PATH"), "{}", error.message());
    assert!(st.tabs.list.is_empty(), "no tab for a failed start");
    assert!(!st.take_codex_openings(), "taken once");
}

#[test]
fn a_missing_folder_is_checked_off_the_window_thread_and_reported_back() {
    let scratch = crate::testing::Scratch::created("cs-codex-missing");
    let mut st = real(&scratch);
    let missing = scratch.join("nowhere");
    let t0 = std::time::Instant::now();
    assert_eq!(st.open_codex_tab(&missing, None).unwrap(), None);
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings());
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
    st.codex_openings.push(Opening { job, beside_session: Some(session.id.clone()) });
    settled(|| st.codex_openings.iter().all(|o| !o.job.running()));
    assert!(st.take_codex_openings());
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
