use super::*;

#[test]
fn desktop_handoff_refuses_an_owner_change_indexed_before_reservation() {
    use std::io::Write as _;

    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-desktop-handoff-owner");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let approval = app.resume_approval(ID, "work", Some("u-work"));
    app.check_resume_approval(&approval).unwrap();
    let approval = DesktopApproval::new(approval);
    app.desktop_approval = Some(approval.clone());
    let work = claude_switch_core::account(&app.config, "work").unwrap().clone();
    let stamp = app.launch_profile_stamp(&work).unwrap();

    let path = app.sessions[app.by_id[ID]].file.clone();
    writeln!(
        std::fs::OpenOptions::new().append(true).open(&path).unwrap(),
        r#"{{"type":"session-owner","accountUuid":"u-new-owner"}}"#
    )
    .unwrap();
    let files =
        [(ID.into(), (path, app.grouping.transcript_stamps[ID], app.grouping.transcript_tails.get(ID).copied()))]
            .into();
    let activity = app.source.activity(&app.config, files, [ID.into()].into(), false);
    assert!(app.apply_activity(activity));
    assert_eq!(app.indexed_owner(ID), Some("u-new-owner"));
    assert_eq!(app.launch_profile_stamp(&work).unwrap(), stamp);

    let cwd = &app.sessions[app.by_id[ID]].cwd;
    let mut launch = claude_switch_core::launch::shell(cwd);
    launch.program = scratch.join("must-not-start");
    app.start_desktop_handoff(
        launch,
        Some(approval),
        "Started".into(),
        Some((work, stamp)),
        crate::run::native_program,
    );
    let deadline = Instant::now() + std::time::Duration::from_secs(8);
    while !app.take_desktop_job(Instant::now()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(app.info.as_ref().unwrap().message().contains("owner changed"));
    let reservation = app.source.reserve_now(&app.config, ID, "work").unwrap().unwrap();
    reservation.finish(false).unwrap();
}

#[test]
fn desktop_handoff_checks_the_owner_again_after_executable_verification() {
    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-desktop-owner-during-verification");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let approval = DesktopApproval::new(app.resume_approval(ID, "work", Some("u-work")));
    let work = claude_switch_core::account(&app.config, "work").unwrap().clone();
    let stamp = app.launch_profile_stamp(&work).unwrap();
    let mut launch = claude_switch_core::launch::shell(&scratch);
    launch.program = std::env::current_exe().unwrap();
    launch.args = vec!["--list".into()];
    let (verifying, started_verification) = std::sync::mpsc::channel();
    let (finish, finish_verification) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(8);
    app.start_desktop_handoff(launch, Some(approval), "Started".into(), Some((work, stamp)), move |program| {
        verifying.send(()).unwrap();
        finish_verification.recv_timeout(timeout).unwrap();
        crate::run::native_program(program)
    });

    started_verification.recv_timeout(timeout).unwrap();
    let session = &app.sessions[app.by_id[ID]];
    let mut transcript = std::fs::read_to_string(&session.file).unwrap();
    transcript.push_str("{\"type\":\"session-owner\",\"accountUuid\":\"u-new-owner\"}\n");
    std::fs::write(&session.file, transcript).unwrap();
    let scan = app.source.scan(&app.config, &mut claude_switch_core::sessions::ScanCache::default());
    app.apply_scan(scan);
    assert_eq!(app.indexed_owner(ID), Some("u-new-owner"));
    finish.send(()).unwrap();

    let deadline = Instant::now() + timeout;
    while !app.take_desktop_job(Instant::now()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(app.info.as_ref().unwrap().message().contains("owner changed"));
    app.source.reserve_now(&app.config, ID, "work").unwrap().unwrap().finish(false).unwrap();
}

#[test]
fn archive_row_explains_each_block_and_does_not_block_unarchiving() {
    for (pinned, running, hint) in
        [(false, false, ""), (true, false, "Pinned"), (false, true, "Running"), (true, true, "Pinned and running")]
    {
        let flags = crate::list::model::Flags { pinned, running, ..Default::default() };
        let item = archive_row_item(false, flags);
        assert_eq!(item.enabled, hint.is_empty());
        assert_eq!(item.hint, hint);
        let archived = archive_row_item(true, flags);
        assert_eq!(archived.id, UNARCHIVE_ROW);
        assert!(archived.enabled);
    }
}

#[test]
fn terminal_palette_uses_the_visible_verified_tab_not_the_identically_named_selected_session() {
    let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    app.sessions[1].title = app.sessions[0].title.clone();
    let selected = app.sessions[0].id.clone();
    let visible = app.sessions[1].id.clone();
    app.select(&selected);
    let tab = app.tabs.open(
        crate::tabs::NewTab {
            label: app.sessions[1].title.clone(),
            color: app.account_color("main"),
            session: Some(visible.clone()),
            account: Some("main".into()),
        },
        crate::term::Term::empty((80, 24)),
    );
    app.show_tab(tab);
    assert_eq!(app.selected.as_deref(), Some(selected.as_str()));
    assert_eq!(app.tabs.shown().unwrap().id, tab);
    app.command(Instant::now(), crate::compact_dialog::COMMAND, None);
    assert_eq!(app.compact_source(), Some((visible.as_str(), Some(tab))));
    app.dialog = None;
    app.tabs.get_mut(tab).unwrap().resume_id = None;
    app.command(Instant::now(), crate::compact_dialog::COMMAND, None);
    assert_eq!(app.compact_source(), None);
}

#[test]
fn demo_owner_launches_leave_the_existing_tab_untouched() {
    let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
    app.config.embedded_terminal = true;
    app.apply_scan(crate::demo::scan(&app.config));
    let i = app
        .sessions
        .iter()
        .position(|s| s.last_app == App::Cli && app.running.iter().all(|r| r.session_id != s.id))
        .unwrap();
    let id = app.sessions[i].id.clone();
    app.sessions[i].owner_uuid = Some("u-work".into());
    let tab = app.tabs.open(
        crate::tabs::NewTab { label: "Existing".into(), color: [0; 3], session: None, account: None },
        crate::term::Term::empty((80, 24)),
    );

    app.open_now(Instant::now(), &id, "work", App::Cli, true, true);
    assert_eq!(app.tabs.get(tab).unwrap().expected_owner, None);
    app.copy_now_then(Instant::now(), &id, "work", false, true, true);
    assert_eq!(app.tabs.get(tab).unwrap().expected_owner, None);
}

#[test]
fn ambiguous_desktop_delivery_does_not_claim_an_account() {
    assert_eq!(resume_status(App::Desktop, "Session", "Work"), "Asked the desktop app to open “Session” as Work");
}

#[test]
fn palette_entry_keeps_its_session_after_reordering_and_refuses_a_removed_id() {
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.open_palette();
    let (&entry, id) = st.palette_sessions.iter().next().unwrap();
    let id = id.clone();
    st.sessions.reverse();
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    assert_eq!(st.palette_session(entry), Some(id.as_str()));
    st.by_id.remove(&id);
    assert_eq!(st.palette_session(entry), None);
}

#[test]
fn one_confirmation_holds_whichever_warnings_apply() {
    assert_eq!(open_warning(None, false), None);
    assert_eq!(open_warning(Some("Cold cache."), false).as_deref(), Some("Cold cache."));
    assert_eq!(open_warning(None, true).as_deref(), Some(DESKTOP_WARNING));
    let both = open_warning(Some("Cold cache."), true).unwrap();
    assert!(both.starts_with("Cold cache.") && both.ends_with(DESKTOP_WARNING));
}

#[test]
fn a_desktop_session_opened_in_the_cli_asks_first_and_a_cli_one_does_not() {
    let mut s =
        crate::state::AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
    s.apply_scan(crate::demo::scan(&s.config));
    let running: Vec<String> = s.running.iter().map(|r| r.session_id.clone()).collect();
    let free = |want: App| {
        s.sessions
            .iter()
            .find(|x| x.last_app == want && x.desktop_id.is_none() == (want == App::Cli) && !running.contains(&x.id))
            .filter(|x| crate::demo::last_account(x) == "main")
            .map(|x| x.id.clone())
    };
    let (desk, cli) = (free(App::Desktop).unwrap(), free(App::Cli).unwrap());
    s.open(Instant::now(), &desk, "main".into(), App::Cli);
    match &s.dialog {
        Some(Dialog::Confirm { text, then: Pending::Open { .. }, .. }) => assert_eq!(text, DESKTOP_WARNING),
        _ => panic!("no desktop warning"),
    }
    s.dialog = None;
    s.open(Instant::now(), &cli, "main".into(), App::Cli);
    assert!(s.dialog.is_none());

    s.open(Instant::now(), &desk, "work".into(), App::Cli);
    match &s.dialog {
        Some(Dialog::Confirm { text, then: Pending::Open { id, account, app: App::Cli, .. }, .. }) => {
            assert_eq!((id, account.as_str()), (&desk, "work"));
            assert!(text.contains("full price") && text.ends_with(DESKTOP_WARNING));
        }
        _ => panic!("expected one confirmation containing both warnings"),
    }
    crate::dialogs::click(&mut s, Instant::now(), crate::dialogs::OK, 0.0);
    assert!(s.dialog.is_none(), "Continue does not open a second confirmation");

    s.open(Instant::now(), &desk, "main".into(), App::Desktop);
    assert!(s.dialog.is_none(), "the Desktop warning only applies when opening in the CLI");
    let i = s.by_id[&desk];
    s.sessions[i].desktop_id = None;
    s.sessions[i].desktop_account = None;
    s.open(Instant::now(), &desk, "main".into(), App::Cli);
    assert!(s.dialog.is_none(), "a Desktop entrypoint without a Desktop record is not a listing");

    // A copy of a running session is not refused.
    s.open_copy(Instant::now(), &running[0]);
    assert!(s.info.is_none());
    // Enter chooses the primary button: Cancel for closing, Continue for opening.
    assert!(!Pending::Quit.ok_is_primary() && !Pending::CloseTab(1).ok_is_primary());
    assert!(
        Pending::Copy {
            id: cli.clone(),
            account: "main".into(),
            delete: false,
            automatic: false,
            folder: None,
            approval: None
        }
        .ok_is_primary()
    );
}

#[test]
fn a_session_continued_in_another_folder_is_listed_there_and_stays_there_after_a_scan() {
    let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let (id, old) = (app.sessions[1].id.clone(), app.sessions[1].cwd.clone());
    let new = std::path::PathBuf::from(r"C:\work\moved-here");
    assert_ne!(old, new);
    assert!(app.set_session_folder(&id, &new));
    let cwd = |app: &AppState| app.sessions[app.by_id[&id]].cwd.clone();
    assert_eq!(cwd(&app), new);
    assert!(app.all_groups.iter().any(|g| g.cwd == new));
    // The next scan reads the transcript's first folder again; the mark wins.
    app.apply_scan(crate::demo::scan(&app.config));
    assert_eq!(cwd(&app), new);
    assert_eq!(app.marks.folder(&id), Some(r"C:\work\moved-here"));
}

#[test]
fn a_session_open_in_a_tab_is_not_moved() {
    let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let (id, old) = (app.sessions[1].id.clone(), app.sessions[1].cwd.clone());
    app.tabs.open(
        crate::tabs::NewTab { label: "Tab".into(), color: [0; 3], session: Some(id.clone()), account: None },
        crate::term::Term::empty((80, 24)),
    );
    let folder = std::env::temp_dir();
    app.continue_in_folder(std::time::Instant::now(), &id, &folder);
    assert_eq!(app.sessions[app.by_id[&id]].cwd, old);
    assert_eq!(app.marks.folder(&id), None);
}

#[test]
fn a_transcript_reached_through_a_junction_is_the_same_file() {
    let root = std::env::temp_dir().join(format!("cs-same-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let real = root.join("primary").join("projects");
    std::fs::create_dir_all(&real).unwrap();
    let file = real.join("0a1b2c3d-1111-4222-8333-444455556666.jsonl");
    std::fs::write(&file, b"{}\n").unwrap();
    std::fs::write(real.join("other.jsonl"), b"{}\n").unwrap();
    // A further account's `projects` folder, as `share::apply` links it.
    let linked = root.join("further").join("projects");
    std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
    #[cfg(windows)]
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&linked)
        .arg(&real)
        .output()
        .is_ok_and(|o| o.status.success());
    // Elsewhere `share` links with a symbolic link.
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&real, &linked).is_ok();
    assert!(made, "a junction can be made without elevation");
    let through = linked.join("0a1b2c3d-1111-4222-8333-444455556666.jsonl");
    assert_ne!(through.to_string_lossy().to_lowercase(), file.to_string_lossy().to_lowercase());
    assert!(super::same_file(&through, &file));
    assert!(!super::same_file(&linked.join("other.jsonl"), &file));
    // Paths that do not resolve compare as written, in any case.
    let gone = root.join("Gone.jsonl");
    assert!(super::same_file(&gone, &root.join("gone.JSONL")));
    // A junction goes as a folder, a symbolic link as a file.
    if cfg!(windows) { std::fs::remove_dir(&linked) } else { std::fs::remove_file(&linked) }.unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn open_as_has_one_heading_per_account_over_short_cli_and_desktop_rows() {
    let app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let n = app.config.accounts.len();
    let menu = Menu::new_marked(app.open_as_items(), 0.0, 0.0, false);
    assert!(n > 0);
    for (k, a) in app.config.accounts.iter().enumerate() {
        let at = k * 3;
        assert!(menu.is_heading(at));
        assert_eq!((menu.items[at].label.as_str(), menu.items[at].enabled), (a.name.as_str(), false));
        assert_eq!(menu.items[at + 1].label, "CLI");
        assert_eq!(menu.items[at + 1].id, OPEN_AS_BASE + k as u32 * 2);
        assert_eq!(menu.items[at + 2].label, "Desktop");
        assert_eq!(menu.items[at + 2].id, OPEN_AS_BASE + k as u32 * 2 + 1);
        assert!(!menu.is_heading(at + 1) && !menu.is_heading(at + 2));
    }
}

/// A demo window and a free session last used in the CLI as Main, its folder's default Main (owner, 2026-12-03: one-off JSON
/// openings).
fn json_once_app() -> (AppState, String) {
    let mut s = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
    s.apply_scan(crate::demo::scan(&s.config));
    let running: Vec<String> = s.running.iter().map(|r| r.session_id.clone()).collect();
    let id = s
        .sessions
        .iter()
        .find(|x| {
            x.last_app == App::Cli
                && x.desktop_id.is_none()
                && !running.contains(&x.id)
                && crate::demo::last_account(x) == "main"
                && s.folder_open(&x.cwd, x.last_app).0 == "main"
        })
        .map(|x| x.id.clone())
        .unwrap();
    s.select(&id);
    (s, id)
}

#[test]
fn a_double_click_opens_as_before_and_with_shift_in_json_mode() {
    assert_eq!(row_double_click(false), OPEN_LAST, "a plain double-click is unchanged");
    assert_eq!(row_double_click(true), OPEN_JSON);
}

#[test]
fn shift_double_click_opens_in_json_mode_as_the_folders_account_and_remembers_nothing() {
    let (mut s, id) = json_once_app();
    let cwd = s.sessions[s.by_id[&id]].cwd.clone();
    let before = s.folder_open(&cwd, App::Cli);
    let before = (before.0.to_owned(), before.1);
    s.command(Instant::now(), row_double_click(true), None);
    assert!(s.dialog.is_none() && s.info.is_none());
    assert!(s.toasts.find(|t| t.contains("in JSON mode as Main")).is_some());
    assert_eq!(s.streams.json_once, None, "the one-off ends with its launch");
    assert_eq!(s.config.chat.engine, None, "Settings › Chat is not touched");
    let after = s.folder_open(&cwd, App::Cli);
    assert_eq!((after.0.to_owned(), after.1), before, "nor the folder's default open");
}

#[test]
fn the_row_menu_switches_its_open_entries_to_json_mode_in_place_while_shift_is_held() {
    let (mut s, id) = json_once_app();
    s.row_menu(s.entry_of(&id).unwrap(), Rect::new(0.0, 0.0, 0.0, 0.0));
    let labels = |s: &AppState| -> Vec<(u32, String, bool)> {
        s.menu.as_ref().unwrap().1.items.iter().map(|i| (i.id, i.label.clone(), i.enabled)).collect()
    };
    let plain = labels(&s);
    assert!(plain.iter().all(|(_, l, _)| !l.contains("JSON")), "no separate JSON entry");
    s.row_menu_shift(true);
    let held = labels(&s);
    assert_eq!(held.len(), plain.len(), "entries switch in place, none is added");
    assert!(held.contains(&(OPEN_JSON_CLI, "Open in JSON mode".into(), true)));
    assert!(held.contains(&(OPEN_JSON_AS, "Open in JSON mode as…".into(), true)));
    assert!(held.iter().any(|(id, _, on)| *id == OPEN_DESKTOP && !on), "Desktop has no JSON meaning");
    s.row_menu_shift(false);
    assert_eq!(labels(&s), plain, "released: everything is back");
    s.row_menu_shift(true);
    s.command(Instant::now(), OPEN_JSON_AS, None);
    let (_, menu) = s.menu.take().unwrap();
    let work = menu.items.iter().find(|i| i.label == "Work").map(|i| i.id).unwrap();
    s.command(Instant::now(), work, None);
    // Main's session as Work: the same cold-cache question as "Open as…", then JSON mode.
    match &s.dialog {
        Some(Dialog::Confirm { text, then: Pending::OpenJson { approval }, .. }) => {
            assert_eq!((&approval.session, approval.account.as_str()), (&id, "work"));
            assert!(text.contains("full price"));
        }
        _ => panic!("expected the cold-cache question"),
    }
    crate::dialogs::click(&mut s, Instant::now(), crate::dialogs::OK, 0.0);
    assert!(s.toasts.find(|t| t.contains("in JSON mode as Work")).is_some());
}

#[test]
fn shift_drops_the_highlight_from_open_in_desktop_and_open_in_json_mode_keeps_the_account() {
    let (mut s, id) = json_once_app();
    s.row_menu(s.entry_of(&id).unwrap(), Rect::new(0.0, 0.0, 0.0, 0.0));
    let desktop = s.menu.as_ref().unwrap().1.items.iter().position(|i| i.id == OPEN_DESKTOP).unwrap();
    s.menu.as_mut().unwrap().1.hover = Some(desktop);
    s.row_menu_shift(true);
    assert_eq!(s.menu.as_ref().unwrap().1.hover, None, "a greyed-out row is not left chosen");
    s.menu = None;
    let account = s.current().slug.clone();
    s.command(Instant::now(), OPEN_JSON_CLI, None);
    let opened = s.toasts.find(|t| t.contains("JSON mode")).is_some()
        || matches!(&s.dialog, Some(Dialog::Confirm { then: Pending::OpenJson { approval }, .. }) if approval.account == account);
    assert!(opened, "Open in JSON mode opens as the current account");
}

#[test]
fn shift_double_click_on_a_session_open_in_a_tab_shows_that_tab_unchanged() {
    let (mut s, id) = json_once_app();
    let tab = s.tabs.open(
        crate::tabs::NewTab {
            label: "Open".into(),
            color: s.account_color("main"),
            session: Some(id.clone()),
            account: Some("main".into()),
        },
        crate::term::Term::empty((80, 24)),
    );
    s.show_sessions();
    s.select(&id);
    s.command(Instant::now(), row_double_click(true), None);
    assert_eq!(s.tabs.active, Some(tab));
    assert!(s.tabs.get(tab).unwrap().stream.is_none(), "a terminal tab stays a terminal");
    assert!(s.toasts.find(|t| t.contains("Already open in a tab")).is_some());
    assert!(s.toasts.find(|t| t.contains("JSON mode")).is_none());
}

fn gone_folder_app() -> (AppState, crate::testing::Scratch, String) {
    let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let scratch = crate::testing::Scratch::created("gone-folder");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(&roots.home).unwrap();
    app.source = crate::source::Source::Real(roots);
    let id = app.sessions[1].id.clone();
    let i = app.by_id[&id];
    app.sessions[i].cwd = scratch.join("gone");
    (app, scratch, id)
}

#[test]
fn a_copy_into_a_chosen_folder_leaves_the_original_alone() {
    let (mut app, scratch, id) = gone_folder_app();
    let original = app.sessions[app.by_id[&id]].clone();
    let then = || crate::dialogs::Pending::Copy {
        id: id.clone(),
        account: "main".into(),
        delete: false,
        automatic: false,
        folder: None,
        approval: None,
    };
    let mut session = original.clone();
    assert!(app.folder_gone(&mut session, then()).is_none(), "asks first");
    assert!(matches!(
        &app.dialog,
        Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::FolderGone(_), .. })
    ));
    app.dialog = None;
    let chosen = scratch.join("chosen");
    std::fs::create_dir_all(&chosen).unwrap();
    app.gone_folder_choice = Some((id.clone(), Some(chosen.clone())));
    let mut session = original.clone();
    assert_eq!(app.folder_gone(&mut session, then()), Some(Some(chosen.clone())));
    assert_eq!(session.cwd, chosen, "the copy starts there");
    assert_eq!(app.sessions[app.by_id[&id]].cwd, original.cwd, "the original keeps its folder");
    assert_eq!(app.marks.folder(&id), None);
    app.gone_folder_choice = Some((id.clone(), None));
    let mut session = original.clone();
    assert_eq!(app.folder_gone(&mut session, then()), Some(None));
    assert_eq!(session.cwd, app.source.home(), "the home folder is used for the copy, its delete and its default");
}

#[test]
fn a_folder_picked_for_another_session_is_dropped() {
    let (mut app, scratch, id) = gone_folder_app();
    let before = app.sessions[app.by_id[&id]].cwd.clone();
    let then = crate::dialogs::Pending::Open {
        id: id.clone(),
        account: "work".into(),
        app: App::Cli,
        automatic: false,
        folder: None,
        approval: None,
    };
    assert_eq!(pending_session(&then), Some(id.as_str()), "the opening keeps its session and account");
    app.session_folder_picked(Instant::now(), "someone-else".into(), scratch.join("x"), Some(then));
    assert!(app.gone_folder_choice.is_none() && app.dialog.is_none() && app.info.is_none());
    assert_eq!(app.sessions[app.by_id[&id]].cwd, before);
}

#[test]
fn a_refused_json_resume_saves_its_chosen_folder_only_after_a_successful_spawn() {
    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-json-failed-resume-folder");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let original = app.sessions[app.by_id[ID]].cwd.clone();
    std::fs::remove_dir(&original).unwrap();
    let chosen = scratch.join("chosen");
    std::fs::create_dir_all(&chosen).unwrap();
    let history = claude_switch_core::launch::history_file(app.source.roots().unwrap());
    std::fs::create_dir_all(history.parent().unwrap()).unwrap();
    std::fs::write(&history, "{").unwrap();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&chosen);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    app.gone_folder_choice = Some((ID.into(), Some(chosen.clone())));

    let now = Instant::now();
    app.open_now(now, ID, "work", App::Cli, false, false);
    assert!(app.streams.spawned.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("read launch history"));
    assert_eq!(app.sessions[app.by_id[ID]].cwd, original);
    let key = claude_switch_core::sessions::folder_key(&chosen);
    assert!(app.marks.folder(ID).is_none());
    assert!(app.marks.folder_default_parts(&key).is_none());

    std::fs::write(history, "{}").unwrap();
    assert!(app.start_stream_tab(app.tabs.active.unwrap(), now));
    assert_eq!(app.sessions[app.by_id[ID]].cwd, chosen);
    assert_eq!(app.marks.folder_default_parts(&key), Some((Some("work"), App::Cli)));
}

#[test]
#[cfg(windows)]
fn switching_a_waiting_resume_keeps_the_chosen_folder_and_checks_the_owner() {
    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-waiting-folder-engine-switch");
    let (mut app, login) = crate::testing::owner_session(&scratch, ID);
    let old = app.sessions[app.by_id[ID]].cwd.clone();
    std::fs::remove_dir(&old).unwrap();
    let chosen = scratch.join("replacement");
    std::fs::create_dir_all(&chosen).unwrap();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    app.gone_folder_choice = Some((ID.into(), Some(chosen.clone())));
    let now = Instant::now();
    app.open_now(now, ID, "work", App::Cli, true, true);
    let tab = app.tabs.active.unwrap();
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == tab));
    dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
    assert!(app.move_for_layout(tab, false, now));
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().restore_chat_layout(false);

    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
    app.refresh_launch_profiles_for_test();
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(!app.wake_tab(tab, now), "a terminal wake must refuse the changed login too");
    assert!(app.tabs.get(tab).unwrap().term.pty.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("no longer signed in"));
    assert_eq!(app.sessions[app.by_id[ID]].cwd, old);

    std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-work"}}"#).unwrap();
    app.refresh_launch_profiles_for_test();
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.wake_tab(tab, now));
    assert!(app.tabs.get(tab).unwrap().term.pty.is_some());
    assert_eq!(crate::termapp::RESTORE_TEST_CWD.with(|cwd| cwd.take()), Some(chosen.clone()));
    assert_eq!(app.sessions[app.by_id[ID]].cwd, chosen);
}

#[test]
#[cfg(windows)]
fn one_off_json_home_choice_survives_switching_to_terminal() {
    const ID: &str = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::created("cs-waiting-home-engine-switch");
    let (mut app, _) = crate::testing::owner_session(&scratch, ID);
    let original = app.sessions[app.by_id[ID]].cwd.clone();
    let home = app.source.home();
    std::fs::remove_dir(&original).unwrap();
    app.config.embedded_terminal = true;
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));

    let now = Instant::now();
    app.open_json_now(now, ID, "work");
    let Some(Dialog::Confirm { then: Pending::FolderGone(then), .. }) = app.dialog.take() else {
        panic!("expected a folder choice for the missing project");
    };
    app.open_in_home_folder(now, *then);
    let tab = app.tabs.active.unwrap();
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == tab));
    dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
    assert!(app.streams.spawned.is_none());

    // The project came back, but the pending opening was approved for Home.
    std::fs::create_dir_all(&original).unwrap();
    assert!(app.move_for_layout(tab, false, now));
    app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().restore_chat_layout(false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.wake_tab(tab, now));
    assert_eq!(crate::termapp::RESTORE_TEST_CWD.with(|cwd| cwd.take()), Some(home));
    assert_eq!(app.sessions[app.by_id[ID]].cwd, original);
    assert!(app.marks.folder(ID).is_none());
}

#[test]
fn an_unverified_refusal_after_settling_offers_check_again_for_the_same_opening() {
    let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let intent = OpenIntent {
        id: app.sessions[0].id.clone(),
        account: "work".into(),
        app: App::Cli,
        json: false,
        folder: None,
        automatic: false,
        approval: None,
    };
    app.opening = Some((intent.clone(), true));
    app.refused_unverified(Refusal::Unverified("The record of running process 7 could not be read.".into()));
    assert_eq!(app.check_again.as_ref(), Some(&intent));
    assert!(app.info.is_some());
    app.error("Something else", "x".into());
    assert!(app.check_again.is_none(), "a new notice ends Check again");
    // No opening noted: a plain refusal, nothing to run again.
    app.refused_unverified(Refusal::Unverified("x".into()));
    assert!(app.check_again.is_none());
}

#[test]
fn sign_in_after_a_refusal_names_the_account_by_slug_not_by_name() {
    let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let mut twin = app.config.accounts[0].clone();
    twin.slug = "twin".into();
    twin.primary = false;
    let name = twin.name.clone();
    app.config.accounts.push(twin);
    app.refused("Not opened", Refusal::NotLoggedIn(name, "twin".into()));
    let Some(crate::dialogs::Dialog::Confirm { then: Pending::SignIn { slug }, .. }) = &app.dialog else {
        panic!("sign-in question")
    };
    assert_eq!(slug, "twin", "the refused account, not the first of that name");
}

#[test]
fn a_settled_opening_waits_while_a_dialog_is_over_the_window_and_keeps_its_folder() {
    let mut app = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let id = app.sessions[0].id.clone();
    let folder = Some(PathBuf::from(r"C:\chosen"));
    let intent = OpenIntent {
        id: id.clone(),
        account: "main".into(),
        app: App::Cli,
        json: false,
        folder: Some(folder),
        automatic: false,
        approval: None,
    };
    app.dialog = Some(Dialog::About);
    app.open_settled(Instant::now(), intent.clone());
    assert_eq!(app.held_open.front(), Some(&intent), "held, nothing opened under the dialog");
    let second = OpenIntent { id: app.sessions[1].id.clone(), ..intent.clone() };
    app.open_settled(Instant::now(), second.clone());
    app.open_settled(Instant::now(), intent.clone());
    assert_eq!(app.held_open, [intent.clone(), second], "a second one waits too, each once, in order");
    assert!(!app.release_held_open(Instant::now()), "still under the dialog");
    app.dialog = None;
    // Reopened with the folder already chosen: the choice is handed to the opening, not asked.
    app.gone_folder_choice = None;
    app.reopen(Instant::now(), intent, false);
    assert!(app.gone_folder_choice.is_none(), "the opening took the choice made before");
    assert!(!matches!(app.dialog, Some(Dialog::Confirm { .. })), "the folder question is not asked again");
    app.held_open.clear();
    app.held_open.push_back(OpenIntent {
        id,
        account: "main".into(),
        app: App::Cli,
        json: false,
        folder: None,
        automatic: false,
        approval: None,
    });
    assert!(app.release_held_open(Instant::now()));
    assert!(app.held_open.is_empty());
}

#[test]
fn agents_other_jobs_can_scan_and_return_to_sessions_without_any_chat() {
    let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
    app.workers = crate::worker_details::WorkerDetails::demo();
    app.main_menu(Rect::default());
    let (_, menu) = app.menu.take().unwrap();
    let item = menu.items.iter().find(|item| item.label == "Agents › Other jobs").expect("jobs without a chat");
    app.command(Instant::now(), item.id, None);
    assert!(app.tabs.workers_shown());
    assert!(!app.tabs.strip_shown());
    let start = Instant::now();
    while !app.workers.scanned {
        assert!(start.elapsed().as_secs() < 10, "opening Other jobs starts a scan");
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.take_workers();
    }
    assert!(app.workers.jobs.iter().any(|job| job.pending()));
    app.workers_activate(crate::state::Target::WorkerBack);
    assert!(app.tabs.is_empty() && !app.tabs.workers_shown());
}
