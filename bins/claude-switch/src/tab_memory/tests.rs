//! The idle time and the trim itself. Which tabs count as idle is tested against the real gate in
//! `view::chat::goal`'s tests.
use super::*;

const MINUTE: Duration = Duration::from_secs(60);

#[cfg(windows)]
#[test]
fn opening_as_work_in_terminal_binds_its_login_for_both_wake_engines() {
    use claude_switch_core::{App, accounts::LiveUuid, config::ChatEngine};

    for json in [false, true] {
        const ID: &str = "11111111-0000-0000-0000-000000000000";
        let scratch = crate::testing::Scratch::created("wake-explicit-work-login");
        let (mut app, login) = crate::testing::owner_session(&scratch, ID);
        app.config.embedded_terminal = true;
        crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
        app.open_now(Instant::now(), ID, "work", App::Cli, false, false);
        let id = app.tabs.active.unwrap();
        let tab = app.tabs.get_mut(id).unwrap();
        assert!(tab.term.pty.is_some() && tab.stream.is_none() && tab.expected_owner.is_none());
        assert_eq!(tab.resume_approval.as_ref().unwrap().login, LiveUuid::Known(Some("u-work".into())));
        tab.term = crate::term::Term::empty((80, 24));
        tab.memory.put_asleep_for_move(ID.into(), "work".into(), None);
        tab.pane.as_mut().unwrap().restore_chat_layout(json);
        if json {
            app.config.chat.engine = Some(ChatEngine::Json);
            app.config.chat.trust(&app.sessions[app.by_id[ID]].cwd);
            app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        } else {
            crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
        }
        std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
        assert!(!app.wake_tab(id, Instant::now()), "the changed profile is read on a worker");
        app.settle_profile_jobs(Instant::now());
        assert!(!app.wake_tab(id, Instant::now()));
        crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
        assert!(app.tabs.get(id).unwrap().term.pty.is_none());
        assert!(app.streams.spawned.is_none());
        assert!(app.info.as_ref().unwrap().message().contains("approved login"));
    }
}

#[cfg(windows)]
#[test]
fn a_brand_new_waiting_json_tab_moves_to_terminal_without_resuming() {
    use claude_switch_core::{App, config::ChatEngine};

    const OTHER: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-new-json-terminal-first-start");
    let (mut app, _) = crate::testing::owner_session(&scratch, OTHER);
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(ChatEngine::Json);
    let cwd = app.sessions[app.by_id[OTHER]].cwd.clone();
    let mut launch = app.source.new_session(&app.config, "work", App::Cli, &cwd).unwrap();
    let named = crate::compact_open::session_id().unwrap();
    launch.args.extend(["--session-id".into(), named.clone(), "--model".into(), "sonnet".into()]);
    let id = app.open_tab(&launch, None, Some("work")).unwrap();
    let tab = app.tabs.get_mut(id).unwrap();
    let session = tab.session.clone().unwrap();
    assert_eq!(session, named);
    assert!(tab.waiting_to_resume() && !app.by_id.contains_key(&session));
    let draft = crate::view::chat::Draft { text: "First message".into(), ..Default::default() };
    tab.pane.as_mut().unwrap().chat.restore_draft(draft.clone());
    tab.pane.as_mut().unwrap().chat.add_test_picture();

    let now = Instant::now();
    crate::dialogs::click(&mut app, now, crate::dialogs::CANCEL, 0.0);
    assert!(app.move_for_layout(id, false, now));
    assert_eq!(app.tabs.get(id).unwrap().memory.asleep().unwrap().fresh_launch.as_deref(), Some(&launch));
    app.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().restore_chat_layout(false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.wake_tab(id, now));
    let tab = app.tabs.get(id).unwrap();
    assert!(tab.term.pty.is_some() && tab.memory.asleep().is_none());
    assert_eq!(tab.session.as_deref(), Some(session.as_str()));
    let pane = tab.pane.as_ref().unwrap();
    assert!(
        matches!(&pane.transcript_source, crate::view::model::Source::Predicted(path) if path.ends_with(format!("{session}.jsonl")))
    );
    assert_eq!(pane.chat.draft(), Some(draft));
    assert!(pane.chat.holds_pictures());
    assert_eq!(crate::termapp::RESTORE_TEST_CWD.with(|setting| setting.take()), Some(cwd));
    assert!(!claude_switch_core::launch::history_file(app.source.roots().unwrap()).exists());
}

#[test]
fn waking_an_owner_selected_tab_refuses_a_changed_login() {
    use crate::stream_tab::{Restoring, SavedEngine};
    use claude_switch_core::{App, config::ChatEngine};
    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("wake-owner-mismatch");
    let (mut app, login) = crate::testing::owner_session(&scratch, ID);
    let session = app.sessions[app.by_id[ID]].clone();
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(ChatEngine::Json);
    app.config.chat.trust(&session.cwd);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let launch = app.prepare_resume_for_owner(&session, "work", App::Cli, Some("u-work")).unwrap();
    app.streams.restoring = Some(Restoring { chat: Some(true), engine: Some(SavedEngine::Json) });
    let id = app.open_tab(&launch, Some(ID), Some("work")).unwrap();
    let approved = app.resume_approval(ID, "work", Some("u-work"));
    let tab = app.tabs.get_mut(id).unwrap();
    tab.expected_owner = Some("u-work".into());
    tab.resume_approval = Some(approved);
    tab.memory.put_asleep_for_move(ID.into(), "work".into(), None);

    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
    app.refresh_launch_profiles_for_test();
    for moving in [false, true] {
        let asleep = app.tabs.get_mut(id).unwrap().memory.asleep.as_mut().unwrap();
        asleep.moving = moving;
        asleep.reported = false;
        app.info = None;
        assert!(!app.wake_tab(id, Instant::now()));
        assert!(app.tabs.get(id).unwrap().memory.asleep().is_some());
        assert!(app.streams.spawned.is_none());
        let info = app.info.as_ref().expect("the wake was refused");
        assert_eq!(info.title(), "Could not wake the tab");
        assert!(info.message().contains("Work") && info.message().contains("no longer signed in"));
    }
}

#[cfg(windows)]
#[test]
fn moving_to_json_accepts_the_first_matching_owner_while_waiting_for_trust() {
    use crate::dialogs::{self, Dialog, Pending};
    use claude_switch_core::{App, config::ChatEngine};

    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("json-wake-owner-during-trust");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let session = app.sessions[app.by_id[ID]].clone();
    let user = serde_json::json!({"type":"user", "cwd":session.cwd, "entrypoint":"cli",
        "message":{"role":"user","content":"first"}});
    std::fs::write(&session.file, format!("{user}\n")).unwrap();
    let mut cache = claude_switch_core::sessions::ScanCache::default();
    app.apply_scan(app.source.scan(&app.config, &mut cache));
    assert_eq!(app.indexed_owner(ID), None);

    app.config.embedded_terminal = true;
    app.win_file.chat_default = false;
    let now = Instant::now();
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    app.open_now(now, ID, "work", App::Cli, false, false);
    let id = app.tabs.active.unwrap();
    let tab = app.tabs.get_mut(id).unwrap();
    assert!(tab.term.pty.is_some() && tab.stream.is_none());
    assert_eq!(tab.resume_approval.as_ref().unwrap().transcript_owner, None);
    // The terminal has left cleanly and the move is ready to wake in Chat.
    tab.term = crate::term::Term::empty((80, 24));
    tab.memory.put_asleep_for_move(ID.into(), "work".into(), None);
    tab.pane.as_mut().unwrap().restore_chat_layout(true);
    app.config.chat.engine = Some(ChatEngine::Json);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let history = claude_switch_core::launch::history_file(app.source.roots().unwrap());
    let at = claude_switch_core::usage::now_ms().saturating_sub(21_000);
    std::fs::write(history, serde_json::json!({(ID): {"account": "work", "at": at}}).to_string()).unwrap();

    assert!(app.wake_tab(id, now));
    let tab = app.tabs.get(id).unwrap();
    assert!(tab.memory.asleep().is_none());
    assert!(tab.stream.as_ref().unwrap().waiting.as_ref().unwrap().wake.is_some());
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(tab), .. }) if tab == id));
    assert!(app.streams.spawned.is_none());

    std::fs::write(&session.file, format!("{user}\n{{\"type\":\"session-owner\",\"accountUuid\":\"u-work\"}}\n"))
        .unwrap();
    app.apply_scan(app.source.scan(&app.config, &mut cache));
    assert_eq!(app.indexed_owner(ID), Some("u-work"));
    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    assert!(app.streams.spawned.is_some());
    let tab = app.tabs.get(id).unwrap();
    assert!(tab.memory.asleep().is_none() && tab.term.program.is_some());
    assert_eq!(tab.resume_approval.as_ref().unwrap().transcript_owner.as_deref(), Some("u-work"));
}

#[test]
fn moving_to_json_retries_automatically_after_the_reservation_cooldown() {
    use crate::stream_tab::{Restoring, SavedEngine};
    use claude_switch_core::{App, config::ChatEngine, launch};

    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("json-wake-cooldown");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let session = app.sessions[app.by_id[ID]].clone();
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(ChatEngine::Json);
    app.config.chat.trust(&session.cwd);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let resume = app.prepare_resume(&session, "work", App::Cli).unwrap();
    app.streams.restoring = Some(Restoring { chat: Some(true), engine: Some(SavedEngine::Json) });
    let id = app.open_tab(&resume, Some(ID), Some("work")).unwrap();
    let tab = app.tabs.get_mut(id).unwrap();
    tab.stream = None;
    tab.memory.put_asleep_for_move(ID.into(), "work".into(), None);
    let draft = crate::view::chat::Draft { text: "Keep this through the retry".into(), ..Default::default() };
    tab.pane.as_mut().unwrap().chat.restore_draft(draft.clone());
    let roots = app.source.roots().unwrap();
    launch::reserve_now(roots, &app.config, ID, "work").unwrap().finish(true).unwrap();
    let history = launch::history_file(roots);

    let now = Instant::now();
    assert!(!app.wake_tab(id, now));
    assert!(app.tabs.get(id).unwrap().memory.asleep().is_some());
    assert!(app.streams.spawned.is_none());
    assert!(!app.wake_wanted(now), "the ordinary wake backoff still applies");

    app.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().chat.add_test_picture();
    assert!(!app.wake_wanted(now + Duration::from_secs(3)), "the launch record is still recent");
    assert!(app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.holds_pictures());

    let at = claude_switch_core::usage::now_ms().saturating_sub(21_000);
    std::fs::write(history, serde_json::json!({(ID): {"account": "work", "at": at}}).to_string()).unwrap();
    assert!(app.wake_wanted(now + Duration::from_secs(7)));
    let tab = app.tabs.get(id).unwrap();
    assert!(tab.memory.asleep().is_none() && tab.term.program.is_some());
    assert_eq!(tab.pane.as_ref().unwrap().chat.draft(), Some(draft));
    assert!(tab.pane.as_ref().unwrap().chat.holds_pictures());
}

#[test]
fn idle_time_starts_again_with_a_record_a_key_or_any_unrest_and_trims_once_each_time() {
    let t0 = Instant::now();
    let mut rest = Rest::default();
    let idle = |mark: u64, input: Option<Instant>| Some(((mark, 1), input));
    assert_eq!(rest.look(idle(10, None), t0), Duration::ZERO);
    assert_eq!(rest.look(idle(10, None), t0 + 4 * MINUTE), 4 * MINUTE);
    assert!(!rest.due_trim(4 * MINUTE));
    let idle_for = rest.look(idle(10, None), t0 + 5 * MINUTE);
    assert!(rest.due_trim(idle_for), "five minutes idle");
    let idle_for = rest.look(idle(10, None), t0 + 9 * MINUTE);
    assert!(!rest.due_trim(idle_for), "once per idle time");

    // A new record: the time starts again, and so does the trim.
    assert_eq!(rest.look(idle(11, None), t0 + 10 * MINUTE), Duration::ZERO);
    let idle_for = rest.look(idle(11, None), t0 + 15 * MINUTE);
    assert!(rest.due_trim(idle_for));

    // A key that went to Claude Code after the idle time began.
    let typed = Some(t0 + 16 * MINUTE);
    assert_eq!(rest.look(idle(11, typed), t0 + 17 * MINUTE), Duration::ZERO);
    assert_eq!(rest.look(idle(11, typed), t0 + 18 * MINUTE), MINUTE, "an old key does not count again");

    // Shown, or busy, for one look.
    assert_eq!(rest.look(None, t0 + 30 * MINUTE), Duration::ZERO);
    assert_eq!(rest.look(idle(11, typed), t0 + 31 * MINUTE), Duration::ZERO);
}

/// Starts `cmd.exe`, which starts `ping` under it and waits for it: a tree of two.
#[cfg(windows)]
fn tree_of_two() -> std::process::Child {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    std::process::Command::new(system.join("cmd.exe"))
        .args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[cfg(windows)]
#[test]
fn the_whole_process_tree_is_trimmed_and_keeps_running() {
    let mut child = tree_of_two();
    let root = child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = |pid| win::started(pid);
    while crate::resume_tabs::process::Processes::current().tree(root, started).len() < 2 {
        assert!(Instant::now() < deadline, "ping did not start under cmd");
        std::thread::sleep(Duration::from_millis(50));
    }
    let trimmed = trim_tree(root);
    // Windows may start a console host under cmd too.
    assert!(trimmed.processes >= 2, "cmd and the ping under it: {trimmed:?}");
    assert!(trimmed.before > 0 && trimmed.after < trimmed.before, "{trimmed:?}");
    assert!(child.try_wait().unwrap().is_none(), "nothing is ended");
    assert_eq!(trim_tree(u32::MAX - 1), Trimmed::default(), "a process that is gone: nothing");
    let _ = child.kill();
    let _ = child.wait();
}

/// The effect on a process the size of a Claude Code: Node holding 600 MB it touched once. Run
/// with `--ignored --nocapture`; prints the working sets before and after.
#[cfg(windows)]
#[test]
#[ignore = "measures, needs node on PATH"]
fn measure_a_node_process_holding_600_mb() {
    let script = "const a=[];for(let i=0;i<600;i++){const b=Buffer.alloc(1<<20,1);a.push(b)}\
                  console.log('ready');setTimeout(()=>{},60000)";
    let mut child = std::process::Command::new("node")
        .args(["-e", script])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node on PATH");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.as_mut().unwrap()), &mut line).unwrap();
    let trimmed = trim_tree(child.id());
    let mb = |bytes: u64| bytes / (1 << 20);
    println!(
        "{} process(es): working set {} MB before, {} MB after",
        trimmed.processes,
        mb(trimmed.before),
        mb(trimmed.after)
    );
    let _ = child.kill();
    let _ = child.wait();
    assert!(trimmed.after * 10 < trimmed.before, "{trimmed:?}");
}
