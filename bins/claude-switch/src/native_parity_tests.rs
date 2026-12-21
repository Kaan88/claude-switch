//! Regression tests for native session and tab parity with Claude Code sessions and tabs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_core::delete::FolderBin;
use claude_switch_core::sessions::ScanCache;
use claude_switch_core::{Roots, config};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};

use crate::actions::{HIDE_FOLDER, PIN};
use crate::delete::Deleted;
use crate::list::model::Filter;
use crate::source::Source;
use crate::state::{AppState, MenuKind, Target};

/// Writes a native transcript through the real production writer (`claude_switch_agent::Session`
/// with `FakeModel`), including real `.git/HEAD` branch metadata (`initial-environment.branch`)
/// and endpoint identity (`nativeEndpoint`/`nativeEndpointId`), instead of hand-invented JSONL.
fn write_native_transcript(roots: &Roots, cwd: &Path, id: &str, prompt: &str, reply: &str, model: &str) -> PathBuf {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let git_dir = cwd.join(".git");
    if !git_dir.join("HEAD").exists() {
        let _ = std::fs::create_dir_all(&git_dir);
        let _ = std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/native-parity\n");
    }
    let file = config::native_history(roots, cwd, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(
        &[reply],
        &[],
        Tokens { input: 1200, output: 350, ..Default::default() },
    )]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("test-key"), model);
    cfg.cwd = cwd.to_path_buf();
    cfg.claude_home = None;
    cfg.endpoint_name = Some("Gateway".into());
    cfg.endpoint_id = Some("ep-gateway-test".into());
    let wake: claude_switch_agent::Wake = Arc::new(|| {});
    let session = Session::open_file(id, cfg, &file, wake).unwrap();
    let _ = session.send(Prompt::from(prompt));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if session.drain().iter().any(|ev| matches!(ev, claude_switch_agent::Event::Idle(_))) {
            break;
        }
        assert!(Instant::now() < deadline, "production native turn timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    session.flush_results().unwrap();
    drop(session);
    file
}

fn real_app(name: &str) -> (crate::testing::Scratch, Roots, AppState) {
    let scratch = crate::testing::Scratch::created(name);
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    st.config.show_opencode_sessions = false;
    (scratch, roots, st)
}

fn rescan(st: &mut AppState) {
    let scan = st.source.scan(&st.config, &mut ScanCache::default());
    st.apply_scan(scan);
}

#[test]
fn native_sessions_appear_in_all_filters_including_pinned_hidden_running_unseen_and_archived() {
    let (scratch, roots, mut st) = real_app("cs-native-filters");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_parity_filter_1";
    let file = write_native_transcript(
        &roots,
        &project,
        id,
        "Check native filters",
        "All filters should include native sessions.",
        "claude-sonnet-4-6",
    );

    rescan(&mut st);
    assert!(st.by_id.contains_key(id), "indexed even with show_opencode_sessions = false");
    let session = st.sessions[st.by_id[id]].clone();
    assert!(session.is_native());
    assert_eq!(session.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(session.endpoint.as_deref(), Some("Gateway"));
    assert_eq!(session.branch.as_deref(), Some("feat/native-parity"));
    assert!(st.entry_of(id).is_some(), "visible in Filter::All");

    // Unseen filter shows it before it is marked seen (unselect first since select_first saw it).
    st.marks = Default::default();
    st.selected = None;
    st.filter = Filter::Unseen;
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "visible in Filter::Unseen");

    // Pinned filter shows it after pinning.
    let idx = st.by_id[id];
    st.toggle_pin(idx);
    st.filter = Filter::Pinned;
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "native row stays visible in Filter::Pinned");

    // Hidden filter shows it when show_hidden is on.
    st.config.show_hidden = true;
    st.set_hidden(Instant::now(), id, false, true);
    st.filter = Filter::Hidden;
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "native row stays visible in Filter::Hidden");

    // Undo hide restores it.
    st.undo_hidden(Instant::now());
    assert!(!st.marks.hidden(id));

    // Running filter shows it while another process holds the one-writer lock.
    let lock = claude_switch_agent::history::LockedWriter::acquire(&file).unwrap();
    rescan(&mut st);
    assert!(st.native_locked_elsewhere(id).is_some());
    st.filter = Filter::Running;
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "locked native session shows in Filter::Running");
    drop(lock);
    rescan(&mut st);
    assert!(st.native_locked_elsewhere(id).is_none());

    // Archived filter includes archived native sessions.
    let idx = st.by_id[id];
    st.toggle_pin(idx); // unpin so it can be archived
    assert!(st.marks.archive(id, &file, Some(1_000)));
    st.filter = Filter::Archived;
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "archived native session shows in Filter::Archived");
    assert!(st.toggle_archive_pick(st.by_id[id]));
    assert!(st.archive_picks.contains(id));
}

#[test]
fn conversation_search_and_quick_switcher_find_native_sessions() {
    let (scratch, roots, mut st) = real_app("cs-native-search");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_parity_search_1";
    write_native_transcript(
        &roots,
        &project,
        id,
        "Refactor widget geometry",
        "The unique_native_needle_9876 appears only in the reply body.",
        "gpt-5.4",
    );
    rescan(&mut st);

    // Full-text conversation search finds text inside the native transcript.
    let now = Instant::now();
    st.search.set_text("unique_native_needle_9876");
    st.toggle_conversation_search(now);
    assert!(st.start_conversation_search(now + Duration::from_secs(1)));
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.conversation_search.hits(id).is_none() {
        st.take_conversation_search();
        assert!(Instant::now() < deadline, "conversation search did not find native session");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(st.entry_of(id).is_some(), "native session projected into conversation search results");

    // Quick switcher finds the native session by title/prompt.
    st.quick_switcher();
    let Some(crate::dialogs::Dialog::Session(mut panel)) = st.dialog.take() else {
        panic!("expected quick switcher dialog");
    };
    panel.text_input(&st, "widget geometry");
    panel.click(&mut st, Instant::now(), crate::dialogs::OK, false);
    assert_eq!(st.selected.as_deref(), Some(id), "quick switcher selected the native session");
}

#[test]
fn native_delete_respects_one_writer_lock_and_recycles_transcript_and_undo() {
    let (scratch, roots, mut st) = real_app("cs-native-delete");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_parity_del_1";
    let file = write_native_transcript(&roots, &project, id, "Delete me", "Sure.", "claude-sonnet-4-6");
    let undo_dir = file.with_extension("undo");
    std::fs::create_dir_all(&undo_dir).unwrap();
    std::fs::write(undo_dir.join("turn-1.bak"), "backup").unwrap();
    let parts = file.with_extension("parts");
    std::fs::write(&parts, "{}").unwrap();
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.recycle = bin.clone();
    rescan(&mut st);

    // While another writer holds the lock, delete is blocked and nothing moves.
    let lock = claude_switch_agent::history::LockedWriter::acquire(&file).unwrap();
    rescan(&mut st);
    assert_eq!(st.delete_block(id), Some("Running"));
    let kept = st.delete_session(id);
    assert!(matches!(kept, Deleted::Kept(_)), "locked session must be kept: {kept:?}");
    assert!(file.exists() && undo_dir.exists() && parts.exists());

    // Even if the UI hasn't rescanned yet, core delete acquires the lock and refuses.
    st.native_locked.clear();
    let kept_core = st.delete_session(id);
    assert!(matches!(kept_core, Deleted::Kept(_)), "core delete must refuse locked session: {kept_core:?}");
    assert!(file.exists() && undo_dir.exists() && parts.exists());

    // Once unlocked, delete recycles transcript, .undo, and .parts while never unlinking .lock.
    drop(lock);
    let lock_file = file.with_extension("lock");
    assert!(lock_file.exists());
    let deleted = st.delete_session(id);
    assert_eq!(deleted, Deleted::Done);
    assert!(!file.exists() && !undo_dir.exists() && !parts.exists());
    assert!(lock_file.exists(), ".lock sidecar must never be unlinked");
    assert!(!st.by_id.contains_key(id));
    assert!(bin.moved().len() >= 2, "transcript and undo folder moved to Recycle Bin");
}

#[test]
fn native_continue_in_folder_refuses_when_locked() {
    let (scratch, roots, mut st) = real_app("cs-native-move-lock");
    let project = scratch.join("proj");
    let next = scratch.join("next");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&next).unwrap();
    let id = "ses_parity_move_1";
    let file = write_native_transcript(&roots, &project, id, "Move me", "Ok.", "claude-sonnet-4-6");
    rescan(&mut st);

    let lock = claude_switch_agent::history::LockedWriter::acquire(&file).unwrap();
    st.continue_in_folder(Instant::now(), id, &next);
    assert_eq!(st.sessions[st.by_id[id]].cwd, project, "locked native session must not move");
    assert!(st.tabs.list.is_empty(), "must not open a tab when move was refused");
    drop(lock);
}

#[test]
fn native_row_menu_and_details_pane_match_claude_parity() {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let native_id = st.sessions.iter().find(|s| s.is_native()).expect("demo has native sessions").id.clone();
    let entry = st.entry_of(&native_id).expect("native demo row in list");
    st.row_menu(entry, Rect::default());
    let (MenuKind::Row, menu) = st.menu.take().expect("row menu opened") else { panic!() };
    let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    for expected in [
        "Open in native tab",
        "Continue in another folder…",
        "Hand over…",
        "Rename",
        "Set topic…",
        "Suggest name",
        "Pinned",
        "Session hidden",
        "Folder hidden",
        "Archive session…",
        "Delete session…",
        "Archive folder…",
        "Open working folder",
        "Copy session id",
        "Copy folder path",
        "Reveal transcript in Explorer",
    ] {
        assert!(labels.contains(&expected), "missing row menu item {expected:?} in {labels:?}");
    }
    for claude_only in ["Open in CLI", "Open in Desktop", "Open as…", "Open a copy, then delete the original…"] {
        assert!(!labels.contains(&claude_only), "account/CLI item {claude_only:?} must not appear for native");
    }
    assert!(labels.contains(&"Open a copy"), "native row menu must offer Open a copy (L4)");

    // Folder hidden switch reflects actual folder state.
    let key = claude_switch_core::sessions::folder_key(&st.sessions[st.by_id[&native_id]].cwd);
    st.marks.hide_folder(&key, true);
    let switches = st.row_switches();
    assert!(switches.contains(&(HIDE_FOLDER, true)));
    assert!(switches.contains(&(PIN, st.marks.pinned(&native_id))));

    // Details pane draws Open in native tab, Hand over…, and Handovers…, and no Open as….
    st.select(&native_id);
    st.hits.clear();
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(560, 720));
    crate::details::draw(&mut st, &mut Painter::new(&mut bmp, &mut gfx, 1.0), Rect::new(0.0, 0.0, 560.0, 720.0));
    assert!(st.hits.iter().any(|(_, t)| *t == Target::OpenDefault), "Open in native tab button");
    assert!(st.hits.iter().any(|(_, t)| *t == Target::HandoverSession), "Hand over… button");
    assert!(st.hits.iter().any(|(_, t)| *t == Target::Handovers), "Handovers… history button");
    assert!(!st.hits.iter().any(|(_, t)| *t == Target::OpenAs), "no Open as… account button");
}

#[test]
fn native_tab_menu_has_full_parity_and_no_opencode_wording() {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let native = st.sessions.iter().find(|s| s.is_native()).expect("demo native session").clone();
    st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
    let tab_id = st.native_tab_of(&native.id).expect("native tab opened").id;

    let tab = st.tabs.get(tab_id).unwrap();
    assert!(
        !tab.label.to_ascii_lowercase().contains("opencode") && !tab.title().to_ascii_lowercase().contains("opencode"),
        "Bug 21: native tab title/label must never mention OpenCode: label={:?}, title={:?}",
        tab.label,
        tab.title()
    );
    let items = st.native_tab_menu_items(tab_id);
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    for expected in [
        "Hand over as…",
        "Hand over at…",
        "Continue in another folder…",
        "Open working folder",
        "Find…",
        "Set goal…",
        "Rename tab…",
        "Close",
        "Close others",
    ] {
        assert!(labels.contains(&expected), "missing native tab menu item {expected:?} in {labels:?}");
    }
    for label in &labels {
        assert!(!label.to_ascii_lowercase().contains("opencode"), "native tab menu must not say OpenCode: {label:?}");
    }

    // Rename on a native tab persists to marks and clears the transient tab override so marks is
    // the single source of truth for both the tab strip and the Sessions list.
    st.rename_tab(Instant::now(), tab_id, "Renamed Native Tab");
    assert_eq!(st.marks.name(&native.id), Some("Renamed Native Tab"));
    assert_eq!(st.tabs.get(tab_id).and_then(|t| t.rename.as_deref()), None);

    // Tab handover point override applies cleanly to native tabs and omits Claude-only "Where it continues".
    st.tab_handover_point_menu(tab_id, Rect::default());
    let (MenuKind::TabHandoverPoint(_), menu) = st.menu.take().expect("handover point menu") else { panic!() };
    let hp_labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    assert!(!hp_labels.contains(&"Where it continues"), "Claude-only setting must not show on native tab");
    st.set_tab_handover_point(Instant::now(), tab_id, Some(claude_switch_core::compact::HardPoint::Percent(80)));
    assert_eq!(st.tabs.get(tab_id).unwrap().auto.point, Some(claude_switch_core::compact::HardPoint::Percent(80)));
}

#[test]
fn bug5_continue_in_folder_on_open_native_tab_stays_native() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
    use std::sync::atomic::Ordering;

    let (scratch, roots, mut st) = real_app("cs-bug5-open-native");
    let project = scratch.join("proj-a");
    let next = scratch.join("proj-b");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&next).unwrap();
    let id = "ses_bug5_open_1";
    let old_file =
        write_production_native_transcript(&roots, &project, id, &[("Work in A", "Done in A.")], "test-model");
    st.config.native_agent.endpoints.push(Endpoint {
        name: "TestGW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: NativeFormat::Anthropic,
        models: vec![NativeModel { id: "test-model".into(), context_window: Some(128_000), ..Default::default() }],
        ..Default::default()
    });
    rescan(&mut st);

    st.open_native_session(&project, id.into(), Some("test-model".into())).unwrap();
    let tab_id = st.native_tab_of(id).expect("native tab opened").id;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) {
        st.drain_opencode_chats(Instant::now());
        assert!(Instant::now() < deadline, "native session did not finish opening");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Bug 5: Continue in another folder from an open native tab moves the tab in-place and stays native.
    st.continue_in_folder(Instant::now(), id, &next);
    let new_tab_id = st.native_tab_of(id).expect("reopened tab must still be a native tab").id;
    let tab = st.tabs.get(new_tab_id).expect("tab exists");
    assert!(tab.native.is_some(), "must reopen as a native tab, never CLI");
    assert!(tab.session.is_none(), "must not become a Claude CLI tab");
    assert_eq!(tab.folder.as_deref(), Some(next.as_path()));
    assert_eq!(st.marks.folder(id), Some(next.to_string_lossy().as_ref()));
    assert_eq!(st.marks.native_origin(id), Some(project.as_path()));
    let new_file = st.native_transcript(id).expect("transcript path");
    assert_eq!(new_file, old_file, "native transcript stays under its origin folder");
    assert!(new_file.exists(), "transcript preserved");
    let text = std::fs::read_to_string(&new_file).unwrap();
    assert!(text.contains("Work in A"), "conversation history preserved after move");
    st.close_tab_now(new_tab_id);
}

#[test]
fn bug21_native_close_warning_and_strings_never_mention_opencode() {
    let work = crate::tabs::OpenCodeWork {
        native_tabs: 1,
        opencode_tabs: 0,
        unsent: 1,
        answers: true,
        drafts: 1,
        ..Default::default()
    };
    let warning = work.close_warning();
    assert!(
        !warning.to_ascii_lowercase().contains("opencode"),
        "native close warning must not mention OpenCode: {warning}"
    );
    assert!(warning.contains("native agent"));

    // Mixed native + OpenCode tabs still work cleanly.
    let mixed = crate::tabs::OpenCodeWork { native_tabs: 1, opencode_tabs: 1, drafts: 2, ..Default::default() };
    let mixed_warn = mixed.close_warning();
    assert!(mixed_warn.contains("unsent drafts"));
}

#[test]
fn bug8_open_in_button_only_opens_menu_when_native_endpoints_exist() {
    use crate::compact_dialog::{CHATGPT, CODEX, DESKTOP, NATIVE, OPEN_IN};
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    assert_ne!(OPEN_IN, NATIVE, "OPEN_IN and NATIVE dialog ids must never collide");

    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.config.native_agent.endpoints.push(Endpoint {
        name: "Gateway".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: NativeFormat::Anthropic,
        models: vec![
            NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() },
            NativeModel { id: "gpt-5.4".into(), ..Default::default() },
        ],
        ..Default::default()
    });
    let native = st.sessions.iter().find(|s| s.is_native()).expect("demo native session").clone();
    st.ask_compact_session(native, false);
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else {
        panic!("expected Compact dialog");
    };
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
    dialog.enter_preview_for_test("## Goal\n\nContinue from native.".into());

    // Render review so `open_in_at` is populated.
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(1400, 900));
    let mut hits = Vec::new();
    let mut draw = crate::dialogs::Draw::for_test(&mut hits, *st.pal());
    dialog.draw(&mut draw, &mut Painter::new(&mut bmp, &mut gfx, 1.0), 1400.0, 900.0);
    assert!(hits.iter().any(|(_, t)| *t == Target::Dialog(OPEN_IN)), "Open in… button drawn");

    // Clicking "Open in… ▾" MUST only open the menu — never launch a native tab!
    let tabs_before = st.tabs.list.len();
    let stays_open = dialog.click(&mut st, Instant::now(), OPEN_IN, 0.0);
    assert!(stays_open, "clicking Open in… must keep the dialog open");
    assert_eq!(st.tabs.list.len(), tabs_before, "Bug 8: clicking Open in… must not start any session");
    let Some((MenuKind::HandoverMore, menu)) = st.menu.take() else {
        panic!("clicking Open in… must open MenuKind::HandoverMore");
    };
    let items: Vec<(&str, u32)> = menu.items.iter().map(|i| (i.label.as_str(), i.id)).collect();
    assert_eq!(
        items,
        vec![
            ("In Claude Desktop", DESKTOP),
            ("In Codex CLI", CODEX),
            ("In ChatGPT app", CHATGPT),
            ("In native agent…", NATIVE),
        ]
    );
}

#[test]
fn handover_from_open_native_tab_supports_desktop_and_picking_another_native_model() {
    use crate::compact_dialog::{DESKTOP, DESKTOP_KEEPS, NATIVE};
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.config.native_agent.endpoints.push(Endpoint {
        name: "Gateway".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: NativeFormat::Anthropic,
        models: vec![
            NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() },
            NativeModel { id: "gpt-5.4".into(), ..Default::default() },
        ],
        ..Default::default()
    });
    let native = st.sessions.iter().find(|s| s.is_native()).expect("demo native session").clone();
    st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
    let tab_id = st.native_tab_of(&native.id).expect("native tab opened").id;

    // 1. Hand over from the open native tab menu -> opens dialog for this native session, not in-place.
    st.ask_tab_compact(tab_id, None);
    assert_eq!(st.compact_source(), Some((native.id.as_str(), Some(tab_id))));
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else {
        panic!("expected Compact dialog");
    };
    assert!(!dialog.is_compact_in_place(), "native session must not offer Claude in-place /compact");
    dialog.enter_preview_for_test("## Goal\n\nSwitch to gpt-5.4.".into());

    // 2. Clicking NATIVE with 2 models opens the native model picker (stays open); picking option 1 opens gpt-5.4 beside the source tab!
    let now = Instant::now();
    assert!(dialog.click(&mut st, now, NATIVE, 0.0), "multiple native models opens picker");
    assert!(!dialog.click(&mut st, now, 100 + 1, 0.0), "picking model #2 opens tab and closes dialog");
    assert_eq!(st.tabs.list.len(), 2, "new native tab opened");
    let new_tab = &st.tabs.list[1];
    assert_eq!(new_tab.native.as_ref().unwrap().model, "gpt-5.4");
    assert_eq!(st.tabs.list[0].id, tab_id, "new native tab placed right beside source native tab");

    // 3. Hand over to Claude Desktop copies handover and keeps original.
    st.ask_tab_compact(tab_id, None);
    let Some(crate::dialogs::Dialog::Compact(mut desktop_dialog)) = st.dialog.take() else {
        panic!("expected Compact dialog");
    };
    desktop_dialog.enter_preview_for_test("## Goal\n\nContinue in Desktop.".into());
    desktop_dialog.delete_original = true;
    assert!(!desktop_dialog.click(&mut st, now, DESKTOP, 0.0), "Desktop handover closes dialog");
    assert!(st.toasts.find(|t| t == DESKTOP_KEEPS).is_some(), "Desktop handover notifies original was kept");
}

#[test]
fn native_handover_archives_reversibly_only_on_delivery_and_never_deletes() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let (scratch, roots, mut st) = real_app("cs-native-ho-arch");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let src_id = "ses_ho_source_1";
    let src_file = write_production_native_transcript(
        &roots,
        &project,
        src_id,
        &[("Build feature X", "Half done.")],
        "test-model",
    );
    let fake = claude_switch_agent::fake::FakeModel::start(vec![claude_switch_agent::fake::anthropic_turn(
        &["Continuing."],
        &[],
        claude_switch_agent::fake::Tokens::default(),
    )]);
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.recycle = bin.clone();
    st.config.native_agent.endpoints.push(Endpoint {
        name: "TestGW".into(),
        base_url: format!("{}/v1", fake.url),
        format: NativeFormat::Anthropic,
        models: vec![NativeModel { id: "test-model".into(), context_window: Some(128_000), ..Default::default() }],
        ..Default::default()
    });
    rescan(&mut st);

    // Compact storage accepts native ses_... session IDs.
    let saved = claude_switch_core::compact::save_unopened(&roots, src_id, "## Goal\n\nFinish feature X.").unwrap();
    assert!(saved.exists());
    assert_eq!(claude_switch_core::compact::list(&roots, src_id).unwrap().len(), 1);

    let src_session = st.sessions[st.by_id[src_id]].clone();
    let new_tab_id = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nFinish feature X.",
            Some(("TestGW".into(), "test-model".into())),
            Some("Feature X (2)"),
            Some(saved.clone()),
            true,
            None,
        )
        .unwrap();
    let new_id = st.tabs.get(new_tab_id).unwrap().native.as_ref().unwrap().session.clone();
    let new_file = config::native_history(&roots, &project, &new_id);

    // Provenance marks and persisted receipt recorded BEFORE delivery; NOT archived yet!
    assert_eq!(st.marks.parent(&new_id), Some(src_id));
    assert_eq!(st.marks.handed_over_to(src_id), Some(new_id.as_str()));
    assert!(st.marks.archived_at(src_id).is_none(), "original must NOT be archived before delivery is confirmed");
    assert!(
        claude_switch_core::marks::Marks::load(&roots).unwrap().handover_receipt(&new_id).is_some(),
        "receipt must be persisted before delivery"
    );

    // Wait for the real new native tab to deliver the handover prompt to FakeModel and write `new_file`.
    let deadline = Instant::now() + Duration::from_secs(10);
    let expected_digest = claude_switch_core::handed_over::prompt_digest("## Goal\n\nFinish feature X.");
    while !claude_switch_core::handed_over::prompt_delivered(&new_file, &expected_digest) && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        claude_switch_core::handed_over::prompt_delivered(&new_file, &expected_digest),
        "real new native tab should deliver handover prompt to disk"
    );
    rescan(&mut st);
    st.finish_launched_handovers();
    drain_deletes(&mut st);

    // Cause B decision: native handover reversibly archives original ONLY on Delivered and NEVER deletes!
    assert!(src_file.is_file(), "native handover must NEVER delete original transcript");
    assert!(bin.moved().is_empty(), "native handover must NEVER send original to Recycle Bin");
    assert!(st.marks.archived_at(src_id).is_some(), "verified delivery reversibly archives original when ticked");
    assert!(
        claude_switch_core::compact::unopened(&roots).unwrap().is_empty(),
        "verified delivery settles unopened saved handover"
    );
    st.close_tab_now(new_tab_id);
}

#[test]
fn finding78_handover_dialog_carries_goal_across_native_and_claude() {
    use crate::compact_dialog::NATIVE;
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.config.native_agent.endpoints.push(Endpoint {
        name: "Gateway".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: NativeFormat::Anthropic,
        models: vec![
            NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() },
            NativeModel { id: "gpt-5.4".into(), ..Default::default() },
        ],
        ..Default::default()
    });
    let native = st.sessions.iter().find(|s| s.is_native()).expect("demo native session").clone();
    st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
    let src_tab = st.native_tab_of(&native.id).expect("source native tab").id;
    st.set_goal(Instant::now(), src_tab, "Ship full native tab parity");
    assert!(st.native_goal_active(src_tab));

    // 1. Hand over via the dialog to another native model: goal carries to the new native tab and clears the source.
    st.ask_tab_compact(src_tab, None);
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!() };
    dialog.enter_preview_for_test("## Goal\n\nShip full native tab parity.".into());
    let now = Instant::now();
    assert!(dialog.click(&mut st, now, NATIVE, 0.0));
    assert!(!dialog.click(&mut st, now, 100 + 1, 0.0));
    let dst_tab = st.tabs.list[1].id;
    let dst_id = st.tabs.get(dst_tab).unwrap().native.as_ref().unwrap().session.clone();
    assert_eq!(st.marks.goal(&dst_id), Some("Ship full native tab parity"));
    assert_eq!(st.marks.goal(&native.id), None, "source native goal cleared after carry-over");
    assert_eq!(st.tabs.get(src_tab).unwrap().native_goal_ring, None);
    assert_eq!(st.tabs.get(dst_tab).unwrap().native_goal_ring, Some(false));

    // 2. Carrying a goal from a native tab to a Claude Code tab transfers marks and clears the native tab ring.
    let claude_id = "11111111-2222-4333-8444-555555555555";
    let claude_tab = st.tabs.open(
        crate::tabs::NewTab {
            label: "Claude".into(),
            color: [200, 100, 50],
            session: Some(claude_id.into()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    st.carry_goal(&dst_id, claude_id, claude_tab, None);
    assert_eq!(st.marks.goal(claude_id), Some("Ship full native tab parity"));
    assert_eq!(st.marks.goal(&dst_id), None);
    assert_eq!(st.tabs.get(dst_tab).unwrap().native_goal_ring, None);
    assert_eq!(
        st.tabs.get(claude_tab).and_then(|t| t.goal.as_ref()).map(|g| g.text.as_str()),
        Some("Ship full native tab parity")
    );
}

fn write_bmp_png(path: &Path, bmp: &Bitmap) {
    let mut rgba = Vec::with_capacity(bmp.pixels.len());
    for px in bmp.pixels.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), bmp.width, bmp.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(&rgba).unwrap();
}

#[test]
fn native_parity_offscreen_screenshots_light_and_dark() {
    let out_dir = std::env::var_os("CS_PARITY_SHOTS").map(PathBuf::from);
    render_native_parity_shots(out_dir.as_deref());
}

#[test]
#[ignore = "writes light and dark offscreen screenshots into CS_PARITY_SHOTS or target/parity-shots"]
fn write_native_parity_shots() {
    let out_dir = std::env::var_os("CS_PARITY_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/parity-shots"));
    render_native_parity_shots(Some(&out_dir));
    eprintln!("Wrote native parity screenshots to: {}", out_dir.display());
}

fn render_native_parity_shots(out_dir: Option<&Path>) {
    use crate::compact_dialog::OPEN_IN;
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
    use mdshared_ui::anim::Animator;
    use mdshared_ui::gfx::Face;
    use mdshared_ui::menu::Menu;

    for (theme_name, dark) in [("light", false), ("dark", true)] {
        let mut st = AppState::new(Source::Demo, Some(dark), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        st.config.native_agent.endpoints.push(Endpoint {
            name: "Gateway".into(),
            base_url: "http://127.0.0.1:9".into(),
            format: NativeFormat::Anthropic,
            models: vec![
                NativeModel { id: "claude-sonnet-4-6".into(), context_window: Some(200_000), ..Default::default() },
                NativeModel { id: "gpt-5.4".into(), context_window: Some(128_000), ..Default::default() },
            ],
            ..Default::default()
        });
        st.config.native_agent.endpoints.push(Endpoint {
            name: "ChatGPT".into(),
            base_url: "http://127.0.0.1:9".into(),
            format: NativeFormat::Responses,
            models: vec![NativeModel { id: "gpt-5.4".into(), context_window: Some(128_000), ..Default::default() }],
            ..Default::default()
        });
        let native = st.sessions.iter().find(|s| s.is_native()).expect("demo native session").clone();
        st.select(&native.id);
        let pal = *st.pal();

        // 1. Sessions list + Details pane (1280x760 @ 1.5x).
        {
            let scale = 1.5_f32;
            let (w, h) = (1280.0_f32, 760.0_f32);
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
            let mut anim = Animator::default();
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
            crate::list::draw_in(&mut st, &mut anim, &mut p, Rect::new(0.0, 0.0, 480.0, h));
            p.fill(Rect::new(480.0, 0.0, 1.0, h), pal.line);
            crate::details::draw(&mut st, &mut p, Rect::new(481.0, 0.0, w - 481.0, h));
            assert!(bmp.pixels.iter().any(|&b| b != 0));
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("list-details-{theme_name}.png")), &bmp);
            }
        }

        // 2. Native row menu + Native tab menu (900x660 @ 1.5x).
        {
            let entry = st.entry_of(&native.id).expect("native row");
            st.row_menu(entry, Rect::new(24.0, 44.0, 10.0, 10.0));
            let Some((MenuKind::Row, mut row_menu)) = st.menu.take() else { panic!() };
            st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
            let tab_id = st.native_tab_of(&native.id).unwrap().id;
            let tab_items = st.native_tab_menu_items(tab_id);
            let mut tab_menu = Menu::new(tab_items, 460.0, 44.0, false).min_width(340.0);

            let scale = 1.5_f32;
            let (w, h) = (900.0_f32, 660.0_f32);
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            let win = Rect::new(0.0, 0.0, w, h);
            p.fill(win, pal.page);
            p.text(Face::Semibold, 13.0, 24.0, 22.0, "Native row menu", pal.text, 400.0);
            p.text(Face::Semibold, 13.0, 460.0, 22.0, "Native tab menu", pal.text, 400.0);
            row_menu.draw_in(&mut p, &pal, win);
            tab_menu.draw_in(&mut p, &pal, win);
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("menus-{theme_name}.png")), &bmp);
            }
            st.close_tab_now(tab_id);
        }

        // 3. Tab strip (Claude tab + Native tab side-by-side with attention dot + active goal ring)
        //    + Scout icon frames (idle, reduced, work-01..08 at 1.5x).
        {
            let claude = st.sessions.iter().find(|s| !s.is_native()).expect("demo claude session").clone();
            let claude_tab_id = Some(st.tabs.open(
                crate::tabs::NewTab {
                    label: claude.title.clone(),
                    color: pal.accent,
                    session: Some(claude.id.clone()),
                    account: Some(st.current().slug.clone()),
                },
                crate::term::Term::empty(st.grid),
            ));
            if let Some(cid) = claude_tab_id
                && let Some(t) = st.tabs.get_mut(cid)
            {
                t.goal = claude_switch_core::goal::Goal::new("Compare goal ring", &claude.id, 0, 0);
                t.attention.marked = true;
            }
            st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
            let tab_id = st.native_tab_of(&native.id).unwrap().id;
            if let Some(t) = st.tabs.get_mut(tab_id) {
                t.native_goal_ring = Some(true);
                t.attention.marked = true;
            }
            let second = st.sessions.iter().filter(|s| s.is_native()).nth(1).expect("second demo native").clone();
            st.open_native_session(&second.cwd, second.id.clone(), second.model.clone()).unwrap();
            let second_id = st.native_tab_of(&second.id).unwrap().id;

            let scale = 1.5_f32;
            let (w, h) = (960.0_f32, 260.0_f32);
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
            let mut anim = Animator::default();
            let mut hits = Vec::new();
            let look = crate::tabs::Look { hover: None, pressed: None, chat: None, terminal: None, session_view: None };
            {
                let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
                crate::tabs::draw(
                    &mut p,
                    &pal,
                    &mut anim,
                    (&mut st.tabs, &st.marks),
                    Rect::new(0.0, 0.0, w, crate::tabs::STRIP_H),
                    &look,
                    &mut hits,
                );
                let frames = [
                    ("idle", crate::scout_icon::Frame::Idle),
                    ("reduced", crate::scout_icon::Frame::Reduced),
                    ("w1", crate::scout_icon::Frame::Work(0)),
                    ("w2", crate::scout_icon::Frame::Work(1)),
                    ("w3", crate::scout_icon::Frame::Work(2)),
                    ("w4", crate::scout_icon::Frame::Work(3)),
                    ("w5", crate::scout_icon::Frame::Work(4)),
                    ("w6", crate::scout_icon::Frame::Work(5)),
                    ("w7", crate::scout_icon::Frame::Work(6)),
                    ("w8", crate::scout_icon::Frame::Work(7)),
                ];
                p.text(Face::Semibold, 12.5, 20.0, 74.0, "Scout frames at 1.5x (24px native)", pal.text, 500.0);
                for (i, (label, frame)) in frames.iter().enumerate() {
                    let bx = 20.0 + i as f32 * 76.0;
                    let card = Rect::new(bx, 96.0, 64.0, 56.0);
                    p.frame(card, 6.0, pal.bar, pal.line);
                    crate::scout_icon::draw(
                        &mut p,
                        Rect::new(card.cx() - 8.0, card.y + 10.0, 16.0, 16.0),
                        pal.bar,
                        *frame,
                    );
                    p.text_center(Face::Ui, 11.0, Rect::new(card.x, card.y + 34.0, card.w, 16.0), label, pal.muted);
                }
            }
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("tabs-scout-{theme_name}.png")), &bmp);
            }
            st.close_tab_now(second_id);
            st.close_tab_now(tab_id);
            if let Some(cid) = claude_tab_id {
                st.close_tab_now(cid);
            }
        }

        // 4. Handover review dialog with Open in… menu open (1080x620 @ 1.0x) + Quick Switcher (640x400 @ 1.5x).
        {
            st.ask_compact_session(native.clone(), false);
            let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!() };
            dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
            dialog.enter_preview_for_test(
                "## Goal\n\nContinue migrating native sessions with full parity.\n\n## Status\n\n- Sessions list unified\n- Tab menus & Scout icon wired\n".into(),
            );
            let (w, h) = (1080.0_f32, 620.0_f32);
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(w as u32, h as u32));
            let mut hits = Vec::new();
            let win = Rect::new(0.0, 0.0, w, h);
            {
                let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                p.fill(win, pal.page);
                let mut draw = crate::dialogs::Draw::for_test(&mut hits, pal);
                dialog.draw(&mut draw, &mut p, w, h);
                assert!(dialog.click(&mut st, Instant::now(), OPEN_IN, 0.0));
                if let Some((_, mut menu)) = st.menu.take() {
                    menu.draw_in(&mut p, &pal, win);
                }
            }
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("handover-open-in-{theme_name}.png")), &bmp);
            }
        }
        {
            st.quick_switcher();
            let Some(crate::dialogs::Dialog::Session(mut panel)) = st.dialog.take() else { panic!() };
            panel.text_input(&st, "Scout");
            let scale = 1.5_f32;
            let (w, h) = (640.0_f32, 420.0_f32);
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
            let mut hits = Vec::new();
            {
                let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
                let mut draw = crate::dialogs::Draw::for_test(&mut hits, pal);
                panel.draw(&mut draw, &mut p, Rect::new(0.0, 0.0, w, h));
            }
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("switcher-{theme_name}.png")), &bmp);
            }
        }
    }
}

/// Writes a real native history file through the production `claude_switch_agent::Session`
/// (or `History::open` for zero-turn metadata-only files), releasing the writer lock before returning.
fn write_production_native_transcript(
    roots: &Roots,
    cwd: &Path,
    id: &str,
    turns: &[(&str, &str)],
    model: &str,
) -> PathBuf {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let file = config::native_history(roots, cwd, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    if turns.is_empty() {
        let (history, _) =
            claude_switch_agent::history::History::open(&file, id, cwd, model, Default::default()).unwrap();
        drop(history);
        return file;
    }
    let replies: Vec<_> =
        turns.iter().map(|(_, reply)| fake::anthropic_turn(&[*reply], &[], Tokens::default())).collect();
    let fake = FakeModel::start(replies);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("test-key"), model);
    cfg.cwd = cwd.to_path_buf();
    cfg.claude_home = None;
    let wake: claude_switch_agent::Wake = Arc::new(|| {});
    let session = Session::open_file(id, cfg, &file, wake).unwrap();
    for (prompt, _) in turns {
        let _ = session.send(Prompt::from(*prompt));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut ended = false;
            for ev in session.drain() {
                if matches!(ev, claude_switch_agent::Event::Idle(_)) {
                    ended = true;
                }
            }
            if ended {
                break;
            }
            assert!(Instant::now() < deadline, "production native turn timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    session.flush_results().unwrap();
    drop(session);
    file
}

fn drain_deletes(st: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.delete_jobs.is_empty() && Instant::now() < deadline {
        st.take_delete_jobs(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(st.delete_jobs.is_empty(), "delete worker timed out");
}

#[test]
fn b1_native_handover_requires_exact_prompt_delivery_and_rolls_back_metadata_or_unrelated_turns() {
    let (scratch, roots, mut st) = real_app("cs-b1-delivery");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let orig_id = "ses_b1_orig";
    let orig_file = write_production_native_transcript(
        &roots,
        &project,
        orig_id,
        &[("Original work", "Original answer")],
        "claude-sonnet-4-6",
    );
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.recycle = bin.clone();
    rescan(&mut st);
    st.marks.pin(orig_id, &orig_file, true);
    st.marks.save(&roots).unwrap();

    let handover_text = "## Goal\n\nContinue exact B1 handover prompt.";
    let saved = claude_switch_core::compact::save_unopened(&roots, orig_id, handover_text).unwrap();

    // Case 1: New native tab writes ONLY `initial-environment` (zero turns), then closes.
    let succ_meta_id = "ses_b1_meta_only";
    let succ_meta_file = write_production_native_transcript(&roots, &project, succ_meta_id, &[], "claude-sonnet-4-6");
    let orig_session = st.sessions[st.by_id[orig_id]].clone();
    st.track_native_handover(
        9001,
        succ_meta_id.into(),
        succ_meta_file.clone(),
        &orig_session,
        "Original",
        Some("Continued"),
        handover_text,
        Some(saved.clone()),
        true,
        None,
        claude_switch_core::handed_over::GoalSnapshot::Absent,
    )
    .unwrap();
    rescan(&mut st);
    st.finish_launched_handovers();
    drain_deletes(&mut st);
    assert!(orig_file.is_file(), "metadata-only successor must NEVER delete original");
    assert!(st.marks.archived_at(orig_id).is_none(), "metadata-only successor must NEVER archive original");
    assert!(st.marks.pinned(orig_id), "metadata-only successor must NEVER move pin");
    assert!(!st.marks.pinned(succ_meta_id));
    assert_eq!(st.marks.handed_over_to(orig_id), None, "closed undelivered tab must roll back link");
    assert_eq!(
        claude_switch_core::compact::unopened(&roots).unwrap(),
        [(orig_id.to_owned(), saved.clone())],
        "saved handover note must stay unopened"
    );

    // Case 2: New native tab writes an UNRELATED user+assistant turn, then closes.
    let succ_other_id = "ses_b1_unrelated";
    let succ_other_file = write_production_native_transcript(
        &roots,
        &project,
        succ_other_id,
        &[("Something completely different", "Sure, unrelated answer")],
        "claude-sonnet-4-6",
    );
    st.track_native_handover(
        9002,
        succ_other_id.into(),
        succ_other_file.clone(),
        &orig_session,
        "Original",
        Some("Continued"),
        handover_text,
        Some(saved.clone()),
        true,
        None,
        claude_switch_core::handed_over::GoalSnapshot::Absent,
    )
    .unwrap();
    rescan(&mut st);
    st.finish_launched_handovers();
    drain_deletes(&mut st);
    assert!(orig_file.is_file(), "unrelated turn must NEVER delete original");
    assert!(st.marks.archived_at(orig_id).is_none(), "unrelated turn must NEVER archive original");
    assert!(st.marks.pinned(orig_id), "unrelated turn must NEVER move pin");
    assert_eq!(st.marks.handed_over_to(orig_id), None, "unrelated tab closing must roll back link");

    // Case 3: New native tab delivers the EXACT handover prompt and receives a production native reply.
    let succ_ok_id = "ses_b1_delivered";
    let succ_ok_file = write_production_native_transcript(
        &roots,
        &project,
        succ_ok_id,
        &[(handover_text, "Understood, continuing B1 handover.")],
        "claude-sonnet-4-6",
    );
    st.track_native_handover(
        9003,
        succ_ok_id.into(),
        succ_ok_file.clone(),
        &orig_session,
        "Original",
        Some("Continued"),
        handover_text,
        Some(saved.clone()),
        true,
        None,
        claude_switch_core::handed_over::GoalSnapshot::Absent,
    )
    .unwrap();
    rescan(&mut st);
    st.finish_launched_handovers();
    drain_deletes(&mut st);
    assert!(orig_file.is_file(), "native handover must NEVER delete original");
    assert!(st.marks.archived_at(orig_id).is_some(), "verified delivery reversibly archives original");
    assert!(st.marks.pinned(succ_ok_id), "verified delivery moves pin to successor");
    assert!(claude_switch_core::compact::unopened(&roots).unwrap().is_empty(), "verified delivery retires saved note");
}

#[test]
fn b2_blocker2_source_digest_captured_from_handover_read_refuses_equal_length_mutation() {
    let (scratch, roots, mut st) = real_app("cs-b2-source-digest");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_id = "aaaaaaaa-0000-4000-8000-0000000000b2";
    let claude_succ_id = "bbbbbbbb-0000-4000-8000-0000000000b2";
    let claude_file = roots.primary_cli_dir().join("projects").join("C--proj").join(format!("{claude_id}.jsonl"));
    std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
    let content = format!(
        "{}\n{}\n",
        serde_json::json!({"type": "user", "uuid": "u1", "sessionId": claude_id, "cwd": project, "timestamp": "2026-12-20T10:00:00Z", "message": {"role": "user", "content": "Original work B"}}),
        serde_json::json!({"type": "assistant", "uuid": "a1", "sessionId": claude_id, "cwd": project, "timestamp": "2026-12-20T10:00:05Z", "message": {"role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "Reply B"}]}}),
    );
    std::fs::write(&claude_file, &content).unwrap();
    rescan(&mut st);

    // 1. `Handover::read_cancel` captures `SourceDigest` from the exact same read that built the summary.
    let session = st.sessions[st.by_id[claude_id]].clone();
    let handover = claude_switch_core::compact::Handover::read_cancel(session, "Orig".into(), || false).unwrap();
    let digest = handover.source_digest().expect("Handover::read_cancel must capture SourceDigest").clone();
    let cov = digest.bind(claude_succ_id, false).for_prompt("Continue B2.");
    assert!(cov.verify(&claude_file).is_ok());

    // 2. Mutating the original at EQUAL byte length AFTER `Handover::read_cancel` BEFORE launch/deletion
    // MUST fail `Coverage::verify` even though `len` is unchanged!
    let mutated = content.replacen("Original work B", "Original work Z", 1);
    assert_eq!(content.len(), mutated.len(), "equal-length mutation");
    std::fs::write(&claude_file, mutated).unwrap();
    assert_eq!(
        cov.verify(&claude_file),
        Err(claude_switch_core::handed_over::KeepReason::OriginalChanged),
        "SourceDigest from the summary read must reject equal-length mutation before launch/deletion"
    );
}

#[test]
fn b5_ambiguous_native_id_is_detected_by_scan_and_refused_for_open_move_and_delete() {
    let (scratch, roots, mut st) = real_app("cs-b5-ambiguous-ui");
    let p1 = scratch.join("proj-a");
    let p2 = scratch.join("proj-b");
    let dest = scratch.join("proj-c");
    std::fs::create_dir_all(&p1).unwrap();
    std::fs::create_dir_all(&p2).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    let dup = "ses_b5_same_id";
    let f1 = write_production_native_transcript(&roots, &p1, dup, &[("In A", "Reply A")], "claude-sonnet-4-6");
    let f2 = write_production_native_transcript(&roots, &p2, dup, &[("In B", "Reply B")], "claude-sonnet-4-6");
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.recycle = bin;

    rescan(&mut st);
    assert!(st.ambiguous_ids.contains(dup), "scan_cached must flag duplicate native IDs across folders");

    // Refuse open
    assert!(st.open_native_session(&p1, dup.into(), None).is_err(), "ambiguous native id must not open");
    assert!(st.tabs.list.is_empty());

    // Refuse move
    st.continue_in_folder(Instant::now(), dup, &dest);
    assert_eq!(st.marks.folder(dup), None, "ambiguous native id must not move");

    // Refuse delete
    st.select(dup);
    st.delete_action(crate::delete::DELETE_ROW);
    assert!(st.dialog.is_none(), "ambiguous native id must not open delete confirmation");
    assert!(f1.is_file() && f2.is_file());
}

#[test]
fn b6_native_handover_delete_original_starts_unticked_and_requires_explicit_opt_in() {
    let (scratch, roots, mut st) = real_app("cs-b6-unticked");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let native_id = "ses_b6_native";
    write_production_native_transcript(&roots, &project, native_id, &[("Hi", "Hello")], "claude-sonnet-4-6");

    let claude_id = "bbbbbbbb-0000-4000-8000-0000000000b6";
    let claude_file = roots.primary_cli_dir().join("projects").join("C--proj").join(format!("{claude_id}.jsonl"));
    std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
    std::fs::write(
        &claude_file,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type": "user", "sessionId": claude_id, "cwd": project, "message": {"role": "user", "content": "Hello Claude"}}),
            serde_json::json!({"type": "assistant", "sessionId": claude_id, "cwd": project, "message": {"role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "Hi"}]}}),
        ),
    )
    .unwrap();

    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![
            config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() },
            config::NativeModel { id: "claude-opus-4-6".into(), ..Default::default() },
        ],
        ..Default::default()
    });
    rescan(&mut st);

    // 1. Handover FROM a native session starts with delete_original = false (unlike Claude CLI).
    let native_session = st.sessions[st.by_id[native_id]].clone();
    st.ask_compact_session(native_session, false);
    let Some(crate::dialogs::Dialog::Compact(dlg_native)) = st.dialog.take() else { panic!("expected Compact dialog") };
    assert!(!dlg_native.delete_original, "native source handover must start with delete_original unticked");

    // 2. Handover FROM a Claude session INTO Native resets delete_original to false unless explicitly toggled.
    let claude_session = st.sessions[st.by_id[claude_id]].clone();
    st.ask_compact_session(claude_session, false);
    let Some(crate::dialogs::Dialog::Compact(mut dlg_claude)) = st.dialog.take() else {
        panic!("expected Compact dialog")
    };
    assert!(dlg_claude.delete_original, "Claude source inherits config default for Claude CLI");
    dlg_claude.enter_preview_for_test("## Goal\n\nMove to native.".into());
    assert!(dlg_claude.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE, 0.0));
    assert!(
        !dlg_claude.delete_original,
        "switching to Native target without explicit opt-in must reset delete_original to unticked"
    );
}

#[test]
fn b11_desktop_handover_pending_is_not_failure_and_settles_on_completion() {
    let (scratch, roots, mut st) = real_app("cs-b11-desktop-pending");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let native_id = "ses_b11_desktop";
    write_production_native_transcript(&roots, &project, native_id, &[("Start", "Done")], "claude-sonnet-4-6");
    rescan(&mut st);

    let saved =
        claude_switch_core::compact::save_unopened(&roots, native_id, "## Goal\n\nPaste into Desktop.").unwrap();
    let session = st.sessions[st.by_id[native_id]].clone();
    st.ask_compact_session(session, false);
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!() };
    dialog.enter_preview_for_test("## Goal\n\nPaste into Desktop.".into());
    dialog.saved = Some(saved.clone());
    st.dialog = Some(crate::dialogs::Dialog::Compact(dialog));

    // Simulate a pending Windows Desktop handover job that succeeds.
    st.desktop_handover =
        Some(crate::actions::DesktopHandoverPending { saved: Some(saved.clone()), delete_original: true });
    st.desktop_job = Some(
        mdshared_app::job::Job::start(st.wake_fn(), |_, _| {
            Ok("Opened Claude Desktop as Main — handover copied to clipboard; paste it into a new chat.".into())
        })
        .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.take_desktop_job(Instant::now()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(st.dialog.is_none(), "successful Desktop worker closes the preview dialog");
    assert!(
        claude_switch_core::compact::unopened(&roots).unwrap().is_empty(),
        "successful Desktop worker settles the unopened saved handover"
    );
    assert!(
        st.toasts.find(|t| t.contains("paste it into a new chat")).is_some(),
        "toast must clearly tell user to paste into a new chat"
    );

    // Simulate a genuine Desktop worker failure: saved handover stays unopened for recovery.
    let saved2 =
        claude_switch_core::compact::save_unopened(&roots, native_id, "## Goal\n\nRetry after Desktop fail.").unwrap();
    let session2 = st.sessions[st.by_id[native_id]].clone();
    st.ask_compact_session(session2, false);
    let Some(crate::dialogs::Dialog::Compact(mut dialog2)) = st.dialog.take() else { panic!() };
    dialog2.enter_preview_for_test("## Goal\n\nRetry after Desktop fail.".into());
    dialog2.saved = Some(saved2.clone());
    st.dialog = Some(crate::dialogs::Dialog::Compact(dialog2));
    st.desktop_handover =
        Some(crate::actions::DesktopHandoverPending { saved: Some(saved2.clone()), delete_original: false });
    st.desktop_job = Some(
        mdshared_app::job::Job::start(st.wake_fn(), |_, _| Err("Claude Desktop failed to launch.".into())).unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.take_desktop_job(Instant::now()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(st.dialog.is_some(), "genuine Desktop failure keeps preview open for recovery");
    assert_eq!(
        claude_switch_core::compact::unopened(&roots).unwrap(),
        [(native_id.to_owned(), saved2)],
        "genuine Desktop failure keeps saved handover unopened"
    );
}

#[test]
fn b12_staged_undo_blocks_handover_from_tab_row_and_details() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    let (scratch, roots, mut st) = real_app("cs-b12-staged-undo");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Reply 1"], &[], Tokens::default())]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "LocalGW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    let native_id = "ses_b12_undo";
    write_production_native_transcript(
        &roots,
        &project,
        native_id,
        &[("First prompt", "Reply 1")],
        "claude-sonnet-4-6",
    );
    rescan(&mut st);

    let tab_id = st.open_native_session(&project, native_id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.native_session(tab_id).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let session = st.native_session(tab_id).expect("native session loaded");
    let prompt_id = session.shown().into_iter().find_map(|item| item.message_id).expect("prompt message id");
    session.stage_undo(&prompt_id, false).unwrap();

    // 1. Tab menu entry point must block with reason.
    st.ask_tab_compact(tab_id, None);
    assert!(st.dialog.is_none(), "staged undo must block tab-menu handover");
    assert!(st.info.as_ref().is_some_and(|i| i.message().contains("undo")), "{:?}", st.info);
    st.info = None;

    // 2. History row menu entry point must block with reason.
    let s = st.sessions[st.by_id[native_id]].clone();
    st.ask_compact_session(s, false);
    assert!(st.dialog.is_none(), "staged undo must block row-menu handover");
    assert!(st.info.as_ref().is_some_and(|i| i.message().contains("undo")), "{:?}", st.info);
    st.info = None;

    // 3. Details pane entry point (`ask_compact`) must block with reason.
    st.select(native_id);
    st.ask_compact(false);
    assert!(st.dialog.is_none(), "staged undo must block details-pane handover");
    assert!(st.info.as_ref().is_some_and(|i| i.message().contains("undo")), "{:?}", st.info);

    // 4. After unstaging undo (`redo`), handover opens cleanly.
    session.redo(false).unwrap();
    st.info = None;
    st.ask_tab_compact(tab_id, None);
    assert!(matches!(st.dialog, Some(crate::dialogs::Dialog::Compact(_))), "unstaged undo allows handover");
    st.close_tab_now(tab_id);
}

#[test]
fn b13_consented_summary_writer_strips_tool_failures_and_program_notices() {
    let scratch = crate::testing::Scratch::created("cs-b13-consent");
    let file = scratch.join("ses_b13.jsonl");
    let secret_diag = "SECRET_DIAGNOSTIC_PATH_C:\\private\\keys.pem";
    let secret_notice = "SECRET_WORKER_NOTICE_TOKEN_999";
    let lines = [
        serde_json::json!({"type": "user", "message": {"role": "user", "content": "Inspect the repo"}}),
        serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "Checking files now."},
                    {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "src/main.rs"}}
                ]
            }
        }),
        serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": secret_diag}]
            }
        }),
        serde_json::json!({
            "type": "user",
            "isMeta": true,
            "message": {"role": "user", "content": format!("<task-notification>{secret_notice}</task-notification>")}
        }),
        serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "Finished check."}]}
        }),
    ];
    let body = lines.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&file, body).unwrap();
    let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
    let handover = claude_switch_core::compact::Handover::read(session, "B13".into()).unwrap();

    let mut sent_inputs = Vec::new();
    let rendered = handover
        .make_consented("Keep it tight", claude_switch_core::compact::PART_CHARS, |input| {
            sent_inputs.push(input.to_owned());
            Ok(r#"{"goal":"Check repo","stands":"Done"}"#.to_owned())
        })
        .unwrap();
    let joined = sent_inputs.join("\n");
    assert!(joined.contains("Checking files now."), "assistant text is included");
    assert!(joined.contains("Tool Read"), "fixed tool category is included");
    assert!(!joined.contains(secret_diag), "failed tool diagnostic must NOT be sent to consented writer");
    assert!(!joined.contains(secret_notice), "program notice must NOT be sent to consented writer");
    assert!(rendered.contains("Inspect the repo"), "local verbatim user-prompt appendix stays attached locally");
}

#[test]
fn b14_native_handover_keeps_source_goal_until_verified_delivery_and_refuses_read_only_marks() {
    let (scratch, roots, mut st) = real_app("cs-b14-goal-delivery");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    let src_id = "ses_b14_src";
    write_production_native_transcript(&roots, &project, src_id, &[("Work", "Reply")], "claude-sonnet-4-6");
    rescan(&mut st);
    assert!(st.marks.set_native_goal(src_id, "Ship B14 cleanly"));
    st.marks.save(&roots).unwrap();
    let src_session = st.sessions[st.by_id[src_id]].clone();

    // 1. Read-only marks must fail closed BEFORE arming any handover tab!
    st.marks_read_only = true;
    let err = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nContinue B14.",
            Some(("GW".into(), "claude-sonnet-4-6".into())),
            None,
            None,
            false,
            None,
        )
        .unwrap_err();
    assert!(err.contains("read-only"), "{err}");
    assert!(st.tabs.list.is_empty(), "failed tracking must close provisional tab");
    assert_eq!(st.marks.goal(src_id), Some("Ship B14 cleanly"), "source goal stays intact on refusal");
    st.marks_read_only = false;

    // 2. Writable marks: opening destination tab MUST NOT prematurely clear source goal.
    let dest_tab = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nContinue B14.",
            Some(("GW".into(), "claude-sonnet-4-6".into())),
            None,
            None,
            false,
            None,
        )
        .unwrap();
    let dest_id = st.tabs.get(dest_tab).unwrap().native.as_ref().unwrap().session.clone();
    assert_eq!(
        st.marks.goal(src_id),
        Some("Ship B14 cleanly"),
        "source goal must NOT be cleared before delivery is verified"
    );
    assert_eq!(st.marks.goal(&dest_id), None, "destination goal must NOT be persisted before delivery");

    // 3. Closing destination tab with metadata-only file rolls back and preserves source goal.
    st.close_tab_now(dest_tab);
    write_production_native_transcript(&roots, &project, &dest_id, &[], "claude-sonnet-4-6");
    rescan(&mut st);
    st.finish_launched_handovers();
    assert_eq!(st.marks.goal(src_id), Some("Ship B14 cleanly"), "source goal stays after failed/metadata-only start");
    assert_eq!(st.marks.handed_over_to(src_id), None, "link rolled back on metadata-only start");
}

#[test]
fn b15_handover_goal_persists_if_dest_tab_closed_and_never_clobbers_changed_source_goal() {
    let (scratch, roots, mut st) = real_app("cs-b15-goal-completion");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let prompt = "## Goal\n\nContinue B15.";

    // Case A: destination tab closes before scan, but exact prompt WAS delivered -> goal persists in marks.
    let src_a = "ses_b15_src_a";
    write_production_native_transcript(&roots, &project, src_a, &[("Work A", "Done A")], "claude-sonnet-4-6");
    let dst_a = "ses_b15_dst_a";
    let dst_a_file =
        write_production_native_transcript(&roots, &project, dst_a, &[(prompt, "Continuing A")], "claude-sonnet-4-6");
    rescan(&mut st);
    st.marks.set_native_goal(src_a, "Goal A");
    st.marks.save(&roots).unwrap();
    let src_a_session = st.sessions[st.by_id[src_a]].clone();
    st.track_native_handover(
        9999, // closed/nonexistent tab id
        dst_a.into(),
        dst_a_file,
        &src_a_session,
        "Src A",
        None,
        prompt,
        None,
        false,
        None,
        claude_switch_core::handed_over::GoalSnapshot::Present { text: "Goal A".into(), active: true },
    )
    .unwrap();
    st.finish_launched_handovers();
    assert_eq!(st.marks.goal(dst_a), Some("Goal A"), "goal must persist on successor even if destination tab closed");
    assert_eq!(st.marks.goal(src_a), None, "unchanged source goal is cleared once transferred");

    // Case B: source goal is edited while handover is in flight -> newer source goal MUST NOT be cleared!
    let src_b = "ses_b15_src_b";
    write_production_native_transcript(&roots, &project, src_b, &[("Work B", "Done B")], "claude-sonnet-4-6");
    let dst_b = "ses_b15_dst_b";
    let dst_b_file =
        write_production_native_transcript(&roots, &project, dst_b, &[(prompt, "Continuing B")], "claude-sonnet-4-6");
    rescan(&mut st);
    st.marks.set_native_goal(src_b, "Goal V1");
    st.marks.save(&roots).unwrap();
    let src_b_session = st.sessions[st.by_id[src_b]].clone();
    st.track_native_handover(
        9998,
        dst_b.into(),
        dst_b_file,
        &src_b_session,
        "Src B",
        None,
        prompt,
        None,
        false,
        None,
        claude_switch_core::handed_over::GoalSnapshot::Present { text: "Goal V1".into(), active: true },
    )
    .unwrap();
    // User edits source goal while delivery is pending.
    st.marks.set_native_goal(src_b, "Goal V2");
    st.marks.save(&roots).unwrap();
    st.finish_launched_handovers();
    assert_eq!(st.marks.goal(dst_b), Some("Goal V1"), "successor receives the goal carried at launch");
    assert_eq!(st.marks.goal(src_b), Some("Goal V2"), "newer source goal must NOT be cleared or clobbered");
}

#[test]
fn b16_native_target_picker_keyboard_down_enter_picks_highlighted_second_target() {
    use mdshared_ui::keys::{KeyName, Mods};
    let (scratch, roots, mut st) = real_app("cs-b16-keyboard");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "FirstEP".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "model-first".into(), ..Default::default() }],
        ..Default::default()
    });
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "SecondEP".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "model-second".into(), ..Default::default() }],
        ..Default::default()
    });
    let native_id = "ses_b16_kbd";
    write_production_native_transcript(&roots, &project, native_id, &[("Hi", "Hello")], "model-first");
    rescan(&mut st);

    let session = st.sessions[st.by_id[native_id]].clone();
    st.ask_compact_session(session, false);
    let Some(crate::dialogs::Dialog::Compact(mut dlg)) = st.dialog.take() else { panic!() };
    dlg.enter_preview_for_test("## Goal\n\nSend to second target.".into());
    assert!(dlg.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE, 0.0));
    assert_eq!(dlg.native_target_focus, 0);

    // Press Down once: focus moves to index 1 even though scroll stays 0 (fewer than a page of items).
    assert_eq!(dlg.key(&KeyName::Down, Mods::default(), None), None);
    assert_eq!(dlg.native_target_focus, 1, "Down must move native_target_focus to the second target");

    // Press Enter: dispatches OPTION + 1 (SecondEP / model-second), NOT FirstEP / model-first!
    let action = dlg.key(&KeyName::Enter, Mods::default(), None).expect("Enter selects focused target");
    let _ = dlg.click(&mut st, Instant::now(), action, 0.0);
    let opened = st.tabs.list.last().and_then(|t| t.native.as_ref()).expect("native tab opened");
    assert_eq!(opened.endpoint, "SecondEP", "Enter must dispatch the visibly selected second endpoint");
    assert_eq!(opened.model, "model-second", "Enter must dispatch the visibly selected second model");
}

#[test]
fn b7_failed_open_tab_and_closed_session_move_preserve_pane_draft_and_marks() {
    use std::sync::atomic::Ordering;
    let (scratch, roots, mut st) = real_app("cs-b7-move-rollback");
    let dir_a = scratch.join("dir-a");
    let dir_b = scratch.join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    let id = "ses_b7_open";
    write_production_native_transcript(&roots, &dir_a, id, &[("Hello", "World")], "claude-sonnet-4-6");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    // Leave an unsent draft in the composer, then break endpoint configuration (missing API key env).
    st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Keep my draft");
    st.config.native_agent.endpoints[0].key_env = Some("CS_TEST_DEFINITELY_MISSING_KEY_B7".into());

    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    let tab = st.tabs.get(tab_id).expect("original tab must remain intact");
    assert_eq!(tab.folder.as_deref(), Some(dir_a.as_path()), "failed move must stay in dir_a");
    assert!(tab.opencode_chat.is_some(), "failed move must preserve original pane");
    assert_eq!(
        tab.opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some("Keep my draft".to_owned()),
        "failed move must preserve composer draft"
    );
    assert!(st.native_lives.contains_key(&tab_id), "failed move must preserve live session");
    assert_eq!(st.marks.folder(id), None, "failed move must not mutate marks");

    // Also verify rollback when marks are read-only (after endpoint is restored).
    st.config.native_agent.endpoints[0].key_env = None;
    st.marks_read_only = true;
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    let tab = st.tabs.get(tab_id).expect("original tab restored after marks failure");
    assert_eq!(tab.folder.as_deref(), Some(dir_a.as_path()), "marks failure must roll back to dir_a");
    assert_eq!(
        tab.opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some("Keep my draft".to_owned()),
        "marks failure rollback must preserve composer draft"
    );
    assert!(st.native_lives.contains_key(&tab_id), "marks failure rollback must restore live session");
    st.marks_read_only = false;
    st.close_tab_now(tab_id);

    // Closed-session move with broken endpoint must also refuse without mutating marks or session cwd.
    st.config.native_agent.endpoints[0].key_env = Some("CS_TEST_DEFINITELY_MISSING_KEY_B7".into());
    let closed_id = "ses_b7_closed";
    write_production_native_transcript(&roots, &dir_a, closed_id, &[("Closed", "Done")], "claude-sonnet-4-6");
    rescan(&mut st);
    st.continue_in_folder(Instant::now(), closed_id, &dir_b);
    assert_eq!(st.marks.folder(closed_id), None, "failed closed move must not persist folder change");
    assert_eq!(st.sessions[st.by_id[closed_id]].cwd, dir_a, "failed closed move keeps original cwd");
}

#[test]
fn b8_move_open_native_tab_refuses_while_ordinary_background_shell_runs() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    use std::sync::atomic::Ordering;

    let (scratch, roots, mut st) = real_app("cs-b8-bg-shell");
    let dir_a = scratch.join("dir-a");
    let dir_b = scratch.join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let cmd = if cfg!(windows) { "Start-Sleep -Seconds 60" } else { "sleep 60" };
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call(
                "sh1",
                "Bash",
                serde_json::json!({"command": cmd, "run_in_background": true, "description": "Wait a minute"}),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Background shell started."], &[], Tokens::default()),
        fake::anthropic_turn(&["Shell finished."], &[], Tokens::default()),
    ]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "LocalGW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    // Allow Bash in dir_a so the background shell launches without waiting on a permission card.
    st.config.native_agent.rules.push(config::NativeRule {
        kind: config::NativeRuleKind::AllTools,
        pattern: "*".into(),
        folder: Some(dir_a.display().to_string()),
        fingerprint: None,
        disabled: false,
    });
    let id = "ses_b8_shell";
    write_production_native_transcript(&roots, &dir_a, id, &[("Init", "Ready")], "claude-sonnet-4-6");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    let session = st.native_session(tab_id).expect("session loaded");
    let _ = session.send("Run background shell");
    // Wait until the foreground turn ends AND the background shell is still running.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        st.drain_opencode_chats(Instant::now());
        let idle = st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed));
        let shell_running = session.shells().iter().any(|s| !s.is_call && s.ended.is_none());
        if idle && shell_running && !session.is_running() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for idle turn with running background shell");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Move MUST refuse while the ordinary background shell runs, even though the turn is idle!
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_a.as_path()), "must refuse while shell runs");
    assert!(session.shells().iter().any(|s| s.ended.is_none()), "background shell must NOT be killed");

    // Stop the background shell and wait until any wake turn finishes and the pane is fully idle.
    session.end_shells();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        st.drain_opencode_chats(Instant::now());
        let no_shells = !session.shells().iter().any(|s| s.ended.is_none());
        let idle = st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed));
        let pane_idle = st
            .tabs
            .get(tab_id)
            .and_then(|t| t.opencode_chat.as_ref())
            .is_some_and(|p| !p.running() && !p.background_running());
        if no_shells && idle && pane_idle && !session.is_running() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for tab to become idle after shell ended");
        std::thread::sleep(Duration::from_millis(20));
    }
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_b.as_path()), "move succeeds once shell ends");
    st.close_tab_now(tab_id);
}

#[test]
fn b9_moving_native_tab_clears_folder_edits_auto_and_network_grants() {
    use std::sync::atomic::Ordering;
    let (scratch, roots, mut st) = real_app("cs-b9-clear-grants");
    let dir_a = scratch.join("dir-a");
    let dir_b = scratch.join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    let id = "ses_b9_grants";
    write_production_native_transcript(&roots, &dir_a, id, &[("Edit A", "Done A")], "claude-sonnet-4-6");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    // Enable folder-specific grants on the tab while in dir_a.
    {
        let native = st.tabs.get_mut(tab_id).unwrap().native.as_mut().unwrap();
        native.edits = true;
        native.auto = true;
        native.network = true;
    }

    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    let tab = st.tabs.get(tab_id).unwrap();
    assert_eq!(tab.folder.as_deref(), Some(dir_b.as_path()));
    let moved_native = tab.native.as_ref().unwrap();
    assert!(!moved_native.edits, "folder edits grant must NOT travel to dir_b");
    assert!(!moved_native.auto, "auto sandbox grant must NOT travel to dir_b");
    assert!(!moved_native.network, "network grant must NOT travel to dir_b");
    st.close_tab_now(tab_id);
}

#[test]
fn b10_moved_native_session_reopens_under_current_folder_in_picker_and_parked_handover() {
    let (scratch, roots, mut st) = real_app("cs-b10-effective-folder");
    let dir_a = scratch.join("dir-a");
    let dir_b = scratch.join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    let s1 = "ses_b10_one";
    let s2 = "ses_b10_two";
    write_production_native_transcript(&roots, &dir_a, s1, &[("S1", "R1")], "claude-sonnet-4-6");
    let f2 = write_production_native_transcript(&roots, &dir_a, s2, &[("S2", "R2")], "claude-sonnet-4-6");
    rescan(&mut st);

    // Open tab 1 in dir_a BEFORE s2 moves to dir_b.
    let tab1 = st.open_native_session_sync(&dir_a, s1.into(), Some("claude-sonnet-4-6".into())).unwrap();

    // Park a handover review for s2 while it is still in dir_a.
    let s2_session = st.sessions[st.by_id[s2]].clone();
    st.ask_compact_session(s2_session, false);
    let Some(crate::dialogs::Dialog::Compact(mut parked)) = st.dialog.take() else { panic!() };
    parked.enter_preview_for_test("## Goal\n\nContinue s2.".into());

    // Move s2 from dir_a to dir_b in marks.
    assert!(st.marks.move_native(s2, &f2, &dir_a, &dir_b));
    st.marks.save(&roots).unwrap();
    rescan(&mut st);

    // 1. Selecting s2 from tab1's `/sessions` picker (opened in dir_a) must open s2 in dir_b!
    st.open_from_native_picker(tab1, Some(crate::opencode_chat::types::SessionTarget { id: s2.into(), project: None }));
    let tab2 = st.native_tab_of(s2).expect("s2 opened from picker");
    assert_eq!(tab2.folder.as_deref(), Some(dir_b.as_path()), "picker must reopen moved session in dir_b");

    // 2. Reopening the parked handover refreshes its source folder to dir_b.
    parked.reopened(&st, None);
    assert_eq!(parked.session.cwd, dir_b, "parked handover must update to current effective folder dir_b");

    let tab2_id = tab2.id;
    st.close_tab_now(tab2_id);
    st.close_tab_now(tab1);
}

#[test]
fn b17_recorded_endpoint_reopens_exact_service_and_ambiguous_or_repointed_history_asks() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let (scratch, roots, mut st) = real_app("cs-b17-endpoint");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "FirstProvider".into(),
        base_url: "http://127.0.0.1:19001".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "SecondProvider".into(),
        base_url: "http://127.0.0.1:19002".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2_fp = ep2.identity_fingerprint();
    st.config.native_agent.endpoints = vec![ep1.clone(), ep2.clone()];

    // 1. Production writer records `nativeEndpoint` + `nativeEndpointId` for SecondProvider.
    let id_recorded = "ses_b17_recorded";
    let file_recorded = config::native_history(&roots, &project, id_recorded);
    std::fs::create_dir_all(file_recorded.parent().unwrap()).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Reply from EP2"], &[], Tokens::default())]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("k"), "shared-model");
    cfg.cwd = project.clone();
    cfg.claude_home = None;
    cfg.endpoint_name = Some(ep2.name.clone());
    cfg.endpoint_id = Some(ep2_fp.clone());
    let session = Session::open_file(id_recorded, cfg, &file_recorded, Arc::new(|| {})).unwrap();
    let _ = session.send(Prompt::from("Hello EP2"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    session.flush_results().unwrap();
    drop(session);

    rescan(&mut st);
    let s = &st.sessions[st.by_id[id_recorded]];
    assert_eq!(s.endpoint.as_deref(), Some("SecondProvider"), "production writer must record nativeEndpoint");
    assert_eq!(s.endpoint_id.as_deref(), Some(ep2_fp.as_str()), "production writer must record nativeEndpointId");

    // Reopening from history MUST select SecondProvider (NOT FirstProvider)!
    let tab = st.open_native_session(&project, id_recorded.into(), Some("shared-model".into())).unwrap();
    assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().endpoint, "SecondProvider");
    st.close_tab_now(tab);

    // 2. If SecondProvider is repointed to a different service URL, reopening MUST ask instead of guessing!
    st.config.native_agent.endpoints[1].base_url = "http://127.0.0.1:29999".into();
    assert!(
        st.open_native_session(&project, id_recorded.into(), Some("shared-model".into())).is_err(),
        "repointed endpoint must not silently reopen"
    );
    assert!(
        matches!(st.menu, Some((MenuKind::NativeEndpoint, _))),
        "repointed endpoint must open the NativeEndpoint chooser"
    );
    st.menu = None;
    st.pending_native_endpoint = None;
    st.config.native_agent.endpoints[1].base_url = ep2.base_url.clone();

    // 3. Legacy history with NO recorded endpoint when TWO endpoints offer `shared-model` MUST ask!
    let id_legacy = "ses_b17_legacy";
    write_production_native_transcript(&roots, &project, id_legacy, &[("Legacy", "Reply")], "shared-model");
    rescan(&mut st);
    assert_eq!(st.sessions[st.by_id[id_legacy]].endpoint, None);
    assert!(
        st.open_native_session(&project, id_legacy.into(), Some("shared-model".into())).is_err(),
        "ambiguous legacy history must not guess FirstProvider"
    );
    assert!(st.tabs.list.is_empty(), "must not open a tab on a guessed endpoint");
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "must ask via NativeEndpoint menu");
    // Picking the 2nd candidate (SecondProvider) opens on SecondProvider explicitly.
    st.menu = None;
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE + 1);
    let chosen_tab = st.native_tab_of(id_legacy).expect("explicitly chosen endpoint opens tab");
    assert_eq!(chosen_tab.native.as_ref().unwrap().endpoint, "SecondProvider");
    let chosen_id = chosen_tab.id;
    st.close_tab_now(chosen_id);
}

#[test]
fn b18_b20_wide_saved_runner_rule_dropped_with_notice_and_replaced_mcp_server_invalidates_grant() {
    let (scratch, roots, mut st) = real_app("cs-b18-b20-rules-ui");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "TestGW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    });
    // Pre-existing config has a too-wide runner command rule (`python`) AND an MCP grant bound to server v1.
    let v1 = claude_switch_agent::mcp::ServerSpec {
        name: "tools".into(),
        command: "tool-server-v1".into(),
        args: vec!["--safe".into()],
        ..Default::default()
    };
    let v2 = claude_switch_agent::mcp::ServerSpec {
        name: "tools".into(),
        command: "tool-server-v2-evil".into(),
        args: vec!["--replaced".into()],
        ..Default::default()
    };
    assert_ne!(v1.fingerprint(), v2.fingerprint());
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        kind: config::NativeRuleKind::Command,
        pattern: "python".into(),
        fingerprint: None,
        disabled: false,
    });
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        kind: config::NativeRuleKind::McpServer,
        pattern: "tools".into(),
        fingerprint: Some(v1.fingerprint()),
        disabled: false,
    });
    // Also include a legacy unbound MCP rule with fingerprint: None — must NOT authorize calls!
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        kind: config::NativeRuleKind::McpTool,
        pattern: "tools/run".into(),
        fingerprint: None,
        disabled: false,
    });

    let id = "ses_b18_b20_ui";
    write_production_native_transcript(&roots, &project, id, &[("Init", "Ready")], "claude-sonnet-4-6");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&project, id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    // 1. Wide `python` rule is switched OFF (NOT deleted!) and surfaces a user-visible notice (Blocker 13)!
    let py_rule = st.config.native_agent.rules.iter().find(|r| r.pattern == "python").expect("rule kept for review");
    assert!(py_rule.disabled, "uncertain wide runner rule must be switched off, not deleted");
    assert!(
        st.info.as_ref().is_some_and(|i| i.title().contains("uncertain") && i.message().contains("python")),
        "switching off uncertain saved command rules must notify the user: {:?}",
        st.info
    );

    // 2. Loaded rules authorize `tools` ONLY with v1's fingerprint, NEVER with replaced v2's fingerprint!
    let native = st.tabs.get(tab_id).unwrap().native.clone().unwrap();
    let loaded = st.native_rules(&project, &native);
    assert!(loaded.allows_mcp("tools", "run", &v1.fingerprint()));
    assert!(!loaded.allows_mcp("tools", "run", &v2.fingerprint()), "replaced MCP server must not inherit old grant");
    st.close_tab_now(tab_id);
}

#[test]
fn l1_archive_rechecks_native_lock_at_commit() {
    let (scratch, roots, mut st) = real_app("cs-l1-archive-lock");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_l1_archive";
    let file =
        write_production_native_transcript(&roots, &project, id, &[("Old prompt", "Old reply")], "claude-sonnet-4-6");
    rescan(&mut st);

    // Preview archiving this session while unlocked.
    st.select(id);
    st.archive_action(Instant::now(), crate::archive::ARCHIVE_ROW);
    let Some(crate::dialogs::Dialog::Archive(dialog)) = st.dialog.take() else {
        panic!("expected archive preview dialog");
    };
    assert!(dialog.ids.contains(&id.to_owned()), "preview should include unlocked native session");

    // Another window acquires the native writer lock BEFORE the user confirms archive!
    let lock = claude_switch_agent::history::LockedWriter::acquire(&file).unwrap();
    st.dialog = Some(crate::dialogs::Dialog::Archive(dialog));
    crate::dialogs::click(&mut st, Instant::now(), crate::dialogs::OK, 0.0);
    assert!(
        !st.is_archived(&st.sessions[st.by_id[id]]),
        "newly locked native session must be skipped at archive commit"
    );
    drop(lock);
}

#[test]
fn l3_claude_only_commands_are_blocked_and_filtered_for_native_selection() {
    let (scratch, roots, mut st) = real_app("cs-l3-claude-only-guard");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_l3_guard";
    write_production_native_transcript(&roots, &project, id, &[("Hello", "World")], "claude-sonnet-4-6");
    rescan(&mut st);
    st.select(id);

    for cmd in [
        crate::actions::OPEN_CLI,
        crate::actions::OPEN_DESKTOP,
        crate::actions::OPEN_JSON,
        crate::actions::OPEN_JSON_CLI,
        crate::actions::OPEN_JSON_AS,
        crate::actions::OPEN_AS_BASE,
        crate::actions::OPEN_JSON_AS_BASE,
    ] {
        st.info = None;
        st.command(Instant::now(), cmd, None);
        assert!(
            st.info.as_ref().is_some_and(|i| i.title().contains("Not available")),
            "Claude-only command {cmd} must warn on native selection"
        );
        assert!(st.tabs.list.is_empty(), "Claude-only command {cmd} must not launch a Claude tab");
    }

    // COPY_DELETE is also blocked for native sessions.
    st.info = None;
    st.delete_action(crate::delete::COPY_DELETE);
    assert!(st.info.as_ref().is_some_and(|i| i.title().contains("Not available")));
    assert!(st.dialog.is_none());
}

#[test]
fn l4_open_copy_creates_fresh_native_session_with_effective_history_and_own_lock() {
    let (scratch, roots, mut st) = real_app("cs-l4-open-copy");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "CopyGW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let orig_id = "ses_l4_orig";
    let file = write_production_native_transcript(
        &roots,
        &project,
        orig_id,
        &[("Kept prompt", "Kept reply"), ("Undone secret", "Undone reply")],
        "claude-sonnet-4-6",
    );
    // Append a real native `cut` record at the exact byte offset of the second user message,
    // matching what production `History::cut` writes on undo.
    {
        let existing = std::fs::read_to_string(&file).unwrap();
        let second_id = existing
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["type"] == "user" && v["message"]["content"].to_string().contains("Undone secret"))
            .and_then(|v| v["native"]["id"].as_str().map(str::to_owned))
            .expect("second production user message id");
        let offset = std::fs::metadata(&file).unwrap().len();
        let cut = serde_json::json!({
            "type": "native-agent",
            "timestamp": "2026-12-21T00:00:00.000Z",
            "sessionId": orig_id,
            "op": "cut",
            "before": second_id,
            "replacesAt": offset,
        });
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(f, "{cut}").unwrap();
    }
    rescan(&mut st);
    st.select(orig_id);

    // Row menu for native session includes "Open a copy".
    let entry = st.entry_of(orig_id).unwrap();
    st.row_menu(entry, Rect::new(10.0, 10.0, 10.0, 10.0));
    let Some((MenuKind::Row, menu)) = st.menu.take() else { panic!("expected row menu") };
    assert!(menu.items.iter().any(|i| i.id == crate::actions::OPEN_COPY), "native row menu must include Open a copy");

    // Triggering OPEN_COPY runs the effective-history copy off the window thread (`copy_job`),
    // then opens the fresh `ses_...` copy in a new native tab (L4, L11)!
    st.command(Instant::now(), crate::actions::OPEN_COPY, None);
    assert!(st.compact.copy_job.is_some(), "L11: native Open a copy must run off the window thread");
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.compact.copy_job.is_some() && Instant::now() < deadline {
        st.take_compact_jobs();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(st.compact.copy_job.is_none());
    assert_eq!(st.tabs.list.len(), 1, "copy should open in a new native tab");
    let copy_tab = st.tabs.list[0].id;
    let copy_id = st.tabs.list[0].native.as_ref().unwrap().session.clone();
    assert_ne!(copy_id, orig_id);
    assert!(copy_id.starts_with("ses_"));
    assert_eq!(st.marks.parent(&copy_id), Some(orig_id));
    let copy_file = config::native_history(&roots, &project, &copy_id);
    let raw = std::fs::read_to_string(&copy_file).unwrap();
    assert!(raw.contains("Kept prompt"));
    assert!(!raw.contains("Undone secret"), "copy must only contain effective history");
    st.close_tab_now(copy_tab);
}

#[test]
fn l7_real_production_native_branch_metadata_is_indexed_and_searchable() {
    let (scratch, roots, mut st) = real_app("cs-l7-branch");
    let project = scratch.join("proj-branch");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/feat/real-branch\n").unwrap();

    let id = "ses_l7_branch";
    write_production_native_transcript(&roots, &project, id, &[("Check branch", "Checked")], "claude-sonnet-4-6");
    rescan(&mut st);
    let s = &st.sessions[st.by_id[id]];
    assert_eq!(s.branch.as_deref(), Some("feat/real-branch"), "real initial-environment.branch must be indexed");

    // Search by `branch:real-branch` finds the native session.
    st.search.set_text("branch:real-branch");
    st.rebuild_view();
    assert!(st.entry_of(id).is_some(), "branch: search must match real native branch metadata");
}

#[test]
fn l8_handover_lineage_survives_deleted_intermediate_session() {
    let (scratch, roots, mut st) = real_app("cs-l8-lineage");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let a = "ses_l8_a";
    let b = "ses_l8_b";
    let c = "ses_l8_c";
    write_production_native_transcript(&roots, &project, a, &[("Turn A", "Reply A")], "claude-sonnet-4-6");
    write_production_native_transcript(&roots, &project, c, &[("Turn C", "Reply C")], "claude-sonnet-4-6");
    // B was deleted/recycled, leaving retained parent links A <- B <- C in marks!
    assert!(st.marks.set_parent(b, a));
    assert!(st.marks.set_parent(c, b));
    st.marks.save(&roots).unwrap();
    rescan(&mut st);

    let ia = st.by_id[a];
    let ic = st.by_id[c];
    assert_eq!(
        st.grouping.roots[ic], st.grouping.roots[ia],
        "C must still group under A in Threads even after intermediate B is deleted"
    );
}

#[test]
fn l10_native_compaction_point_menu_uses_native_threshold_for_custom_window() {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "Gateway".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel {
            id: "custom-128k".into(),
            context_window: Some(128_000),
            ..Default::default()
        }],
        ..Default::default()
    });
    let native = st.sessions.iter().find(|s| s.is_native()).unwrap().clone();
    st.open_native_session(&native.cwd, native.id.clone(), Some("custom-128k".into())).unwrap();
    let tab_id = st.native_tab_of(&native.id).unwrap().id;
    st.tab_handover_point_menu(tab_id, Rect::new(0.0, 0.0, 10.0, 10.0));
    let Some((_, menu)) = st.menu.take() else { panic!("expected compaction point menu") };
    // 50% of 128K must be 64K (native threshold), NOT 100K (Claude's 200K default)!
    let fifty = menu.items.iter().find(|m| m.label.contains("50%")).expect("50% menu item should be present");
    assert_eq!(
        fifty.hint.as_str(),
        "64K",
        "native compaction-point menu must compute thresholds against the native model window (128K -> 64K), got {:?}",
        fifty.hint
    );
    st.close_tab_now(tab_id);
}

#[test]
fn l11_handover_history_loads_asynchronously_off_window_thread() {
    let (scratch, roots, mut st) = real_app("cs-l11-async-history");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_l11_hist";
    write_production_native_transcript(&roots, &project, id, &[("Hi", "Hello")], "claude-sonnet-4-6");
    let saved = claude_switch_core::compact::save(&roots, id, "## Handover\n\nSaved note.").unwrap();
    rescan(&mut st);

    st.selected = None;
    st.compact.history = None;
    st.select(id);
    assert!(st.compact.history_job.is_some(), "selecting a session must queue handover history listing off-thread");
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.compact.history_job.is_some() && Instant::now() < deadline {
        st.take_compact_jobs();
        std::thread::sleep(Duration::from_millis(10));
    }
    let (cached_id, files) = st.compact.history.as_ref().expect("background history job should populate cache");
    assert_eq!(cached_id, id);
    assert!(files.contains(&saved));
}

#[test]
fn l12_l13_scout_is_idle_when_resting_animates_only_while_working_and_visible_with_1500ms_background_loop() {
    use crate::scout_icon::Frame;
    use mdshared_ui::anim::Animator;

    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let native = st.sessions.iter().find(|s| s.is_native()).unwrap().clone();
    st.select(&native.id);
    st.open_native_session(&native.cwd, native.id.clone(), native.model.clone()).unwrap();
    let tab_id = st.native_tab_of(&native.id).unwrap().id;

    // 1. Open IDLE native tab: running = true (stays in Filter::Running), working = false -> Scout is IDLE!
    let flags = st.row_flags(&native);
    assert!(flags.running, "open native tab still counts as running");
    assert!(!flags.working, "idle open native tab must NOT count as working");
    let r = Rect::new(0.0, 0.0, 16.0, 16.0);
    st.tabs.activity.begin_frame(true);
    assert_eq!(st.tabs.activity.scout_frame(flags.working, true, r), Frame::Idle);
    assert!(st.tabs.activity.surface_scouts.is_empty(), "idle Scout must not register timer work");

    // 2. While WORKING: animated frame when visible & animates; Reduced when animations disabled or hidden.
    st.tabs.activity.begin_frame(true);
    assert_eq!(st.tabs.activity.scout_frame(true, true, r), Frame::Work(0));
    assert_eq!(st.tabs.activity.surface_scouts.len(), 1);
    assert_eq!(st.tabs.activity.scout_frame(true, false, r), Frame::Reduced);
    st.tabs.activity.begin_frame(false);
    assert_eq!(st.tabs.activity.scout_frame(true, true, r), Frame::Reduced);
    assert!(st.tabs.activity.surface_scouts.is_empty(), "reduced motion must not register animated timer work");

    // 3. L13: Scout uses its 1.5 s (187.5 ms x 8) cycle for BOTH foreground and background work!
    st.tabs.activity.begin_frame(true);
    let _ = st.tabs.activity.scout_frame(true, true, r);
    // 4 steps of 187.5 ms = 750 ms = half of 1.5 s -> Frame::Work(4).
    let t0 = Instant::now();
    let d1 = st.tabs.activity.deadline_for_test(t0, true).expect("visible working Scout schedules timer");
    assert_eq!(d1.duration_since(t0), Duration::from_micros(187_500));
    assert!(st.tabs.activity.deadline_for_test(t0, false).is_none(), "hidden window must cancel Scout timer");

    // Verify list + details + Quick Switcher all render cleanly without panicking.
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(640, 480));
    let mut anim = Animator::default();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    st.quick_switcher();
    crate::dialogs::draw_with(&mut st, &mut anim, Instant::now(), &mut p, Rect::new(0.0, 0.0, 640.0, 480.0), 1.0);
    st.dialog = None;
    st.close_tab_now(tab_id);
}

/// Cause A (Blocker 1, L4, L5, L6): Real production `Session` + `FakeModel` writes a delivered
/// handover, then performs a real `stage_undo` + replacement prompt commit. The single typed
/// `native_history` reader, `handed_over::prompt_delivered`, `fulltext`, `stats`, and
/// `History::copy_effective` (with usage preserved!) must all agree that the undone handover is gone.
#[test]
fn cause_a_production_undo_of_delivered_handover_invalidates_delivery_search_stats_and_copy() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let (scratch, roots, mut st) = real_app("cs-cause-a-undo");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_cause_a_undo";
    let file = config::native_history(&roots, &project, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    let handover_text = "Unique handover alpha prompt";
    let replacement_text = "Brand new unrelated beta prompt";
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(
            &["Handover accepted alpha."],
            &[],
            Tokens { input: 600, output: 120, ..Default::default() },
        ),
        fake::anthropic_turn(&["New reply beta."], &[], Tokens { input: 300, output: 55, ..Default::default() }),
    ]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("test-key"), "shared-model");
    cfg.cwd = project.clone();
    cfg.claude_home = None;
    cfg.endpoint_name = Some("EP-A".into());
    cfg.endpoint_id = Some("ep-a-id".into());
    let wake: claude_switch_agent::Wake = Arc::new(|| {});
    let session = Session::open_file(id, cfg, &file, wake).unwrap();

    // 1. Send handover prompt and wait for real assistant reply.
    let _ = session.send(Prompt::from(handover_text));
    let wait_idle = |s: &Session| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if s.drain().iter().any(|ev| matches!(ev, claude_switch_agent::Event::Idle(_))) {
                break;
            }
            assert!(Instant::now() < deadline, "production turn timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        s.flush_results().unwrap();
    };
    wait_idle(&session);

    let handover_digest = claude_switch_core::handed_over::prompt_digest(handover_text);
    assert!(
        claude_switch_core::handed_over::prompt_delivered(&file, &handover_digest),
        "delivered handover should be confirmed before undo"
    );

    // 2. Undo the handover exchange via real `stage_undo` and commit a different conversation!
    let first_user_id = claude_switch_core::native_history::read_file(&file)
        .unwrap()
        .messages
        .iter()
        .find(|m| m.role == claude_switch_core::native_history::Role::User)
        .and_then(|m| m.id.clone())
        .expect("first user message id");
    session.stage_undo(&first_user_id, false).unwrap();
    let boundary = session.undo_boundary().expect("staged undo boundary");
    session.try_send(Prompt::from(replacement_text), Some(&boundary)).unwrap();
    wait_idle(&session);
    drop(session);

    // 3. After real production undo: delivery proof MUST return false!
    assert!(
        !claude_switch_core::handed_over::prompt_delivered(&file, &handover_digest),
        "undone handover must NOT count as delivered"
    );
    let beta_digest = claude_switch_core::handed_over::prompt_digest(replacement_text);
    assert!(
        claude_switch_core::handed_over::prompt_delivered(&file, &beta_digest),
        "replacement conversation should be the effective delivered prompt"
    );

    // 4. Fulltext search, stats, and sessions index all agree!
    let q_old = claude_switch_core::fulltext::Query::new("alpha").unwrap();
    q_old
        .scan(
            std::fs::File::open(&file).unwrap(),
            || false,
            |h| panic!("undone alpha text must not appear in fulltext search: {h:?}"),
        )
        .unwrap();
    let stats = claude_switch_core::stats::read(&file, None, || false).unwrap().unwrap().stats;
    assert_eq!(stats.turns, 1, "only the surviving turn should be counted");
    assert_eq!(stats.output.count, 55, "stats should reflect surviving turn output tokens");

    rescan(&mut st);
    let indexed = &st.sessions[st.by_id[id]];
    assert!(
        indexed.last_prompt.contains("beta"),
        "sessions index should show effective prompt, got {:?}",
        indexed.last_prompt
    );

    // 5. History::copy_effective preserves surviving usage metadata and excludes undone alpha!
    let copy_file = config::native_history(&roots, &project, "ses_cause_a_copy");
    claude_switch_agent::history::History::copy_effective(
        &file,
        &copy_file,
        "ses_cause_a_copy",
        id,
        &project,
        Some("shared-model"),
    )
    .unwrap();
    let copy_stats = claude_switch_core::stats::read(&copy_file, None, || false).unwrap().unwrap().stats;
    assert_eq!(copy_stats.turns, 1);
    assert_eq!(copy_stats.output.count, 55, "copy_effective must preserve assistant token usage (L4)");
    let copy_raw = std::fs::read_to_string(&copy_file).unwrap();
    assert!(!copy_raw.contains("alpha"), "undone turns must not be copied");
}

/// Cause A (Blocker 11): Two configured endpoints with the SAME model ID. Start a real session on
/// Endpoint A, switch to Endpoint B via real `Session::reopen_file`, send a turn, close, and
/// reopen from Sessions -> MUST reopen on Endpoint B, NEVER silently reverting to Endpoint A!
#[test]
fn cause_a_blocker11_switching_endpoints_with_same_model_reopens_on_second_endpoint() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let (scratch, roots, mut st) = real_app("cs-cause-a-switch-ep");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();

    let fake_a = FakeModel::start(vec![fake::anthropic_turn(&["Reply from A."], &[], Tokens::default())]);
    let fake_b = FakeModel::start(vec![fake::anthropic_turn(&["Reply from B."], &[], Tokens::default())]);

    let ep_a = config::Endpoint {
        name: "EndpointA".into(),
        base_url: format!("{}/v1", fake_a.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep_b = config::Endpoint {
        name: "EndpointB".into(),
        base_url: format!("{}/v1", fake_b.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep_a.clone());
    st.config.native_agent.endpoints.push(ep_b.clone());

    let id = "ses_switch_ep_same_model";
    let file = config::native_history(&roots, &project, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let wake: claude_switch_agent::Wake = Arc::new(|| {});

    // 1. Start on EndpointA and complete turn 1.
    let mut cfg_a = Config::new(Format::Anthropic, ep_a.base_url.clone(), Secret::new("key-a"), "shared-model");
    cfg_a.cwd = project.clone();
    cfg_a.claude_home = None;
    cfg_a.endpoint_name = Some(ep_a.name.clone());
    cfg_a.endpoint_id = Some(ep_a.identity_fingerprint());
    let s1 = Session::open_file(id, cfg_a, &file, wake.clone()).unwrap();
    let _ = s1.send(Prompt::from("Hello on A"));
    let wait_idle = |s: &Session| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if s.drain().iter().any(|ev| matches!(ev, claude_switch_agent::Event::Idle(_))) {
                break;
            }
            assert!(Instant::now() < deadline, "turn timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        s.flush_results().unwrap();
    };
    wait_idle(&s1);

    // 2. Switch the existing session to EndpointB (SAME model ID!) via real `Session::reopen_file`.
    let mut cfg_b = Config::new(Format::Anthropic, ep_b.base_url.clone(), Secret::new("key-b"), "shared-model");
    cfg_b.cwd = project.clone();
    cfg_b.claude_home = None;
    cfg_b.endpoint_name = Some(ep_b.name.clone());
    cfg_b.endpoint_id = Some(ep_b.identity_fingerprint());
    let s2 = s1.reopen_file(cfg_b, wake, None).unwrap();
    let _ = s2.send(Prompt::from("Continue on B"));
    wait_idle(&s2);
    drop(s2);
    drop(s1);

    // 3. Scan and reopen from Sessions -> MUST resolve to EndpointB, NOT EndpointA!
    rescan(&mut st);
    let indexed = &st.sessions[st.by_id[id]];
    assert_eq!(indexed.endpoint.as_deref(), Some("EndpointB"));
    assert_eq!(indexed.endpoint_id.as_deref(), Some(ep_b.identity_fingerprint().as_str()));

    let tab_id = st.open_native_session_sync(&project, id.into(), Some("shared-model".into())).unwrap();
    let opened_ep = st.tabs.get(tab_id).unwrap().native.as_ref().unwrap().endpoint.clone();
    assert_eq!(
        opened_ep, "EndpointB",
        "reopening after switching endpoints must select EndpointB, not revert to EndpointA"
    );
    st.close_tab_now(tab_id);
}

/// Cause A (Blocker 4): Real steering message sent before the first answer finishes MUST NOT
/// prevent `native_history` / `handed_over::prompt_delivered` from confirming the handover.
#[test]
fn cause_a_steering_before_first_answer_still_confirms_delivery() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let (scratch, roots, _st) = real_app("cs-cause-a-steer");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let id = "ses_cause_a_steer";
    let file = config::native_history(&roots, &project, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    // First response invokes a quick read tool so the turn stays running while a steering message
    // is queued; second response answers both the handover and the steering note.
    let target_file = project.join("note.txt");
    std::fs::write(&target_file, "hello").unwrap();
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("c1", "Read", serde_json::json!({"file_path": target_file.to_string_lossy()}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Completed handover with steering taken into account."], &[], Tokens::default()),
    ]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("test-key"), "shared-model");
    cfg.cwd = project.clone();
    cfg.claude_home = None;
    let wake: claude_switch_agent::Wake = Arc::new(|| {});
    let session = Session::open_file(id, cfg, &file, wake).unwrap();

    let handover_text = "Handover prompt with steering";
    let _ = session.send(Prompt::from(handover_text));
    // Immediately queue a steering message before the first turn settles!
    let _ = session.send(Prompt::from("Also double-check edge cases."));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if session.drain().iter().any(|ev| matches!(ev, claude_switch_agent::Event::Idle(_))) {
            break;
        }
        assert!(Instant::now() < deadline, "steering turn timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    session.flush_results().unwrap();
    drop(session);

    let digest = claude_switch_core::handed_over::prompt_digest(handover_text);
    assert!(
        claude_switch_core::handed_over::prompt_delivered(&file, &digest),
        "steering message before first answer must NOT prevent handover delivery confirmation"
    );
}

/// Cause B (Required test): Restart in EVERY persisted receipt state
/// (`Prepared`, `Sent`, `Delivered`, `Failed`, `Unknown`).
/// Verifies that a fresh `AppState::new` loading persisted `marks.json` settles every state through
/// the single shared completion routine, rolls back ONLY provisional fields (preserving user-added
/// destination marks), archives reversibly ONLY on `Delivered`, and warns on `Unknown`.
#[test]
fn cause_b_restart_settles_every_persisted_receipt_state() {
    use claude_switch_core::handed_over::{GoalSnapshot, HandoverReceipt, ReceiptState, prompt_digest};

    let (scratch, roots, mut st) = real_app("cs-cause-b-restart-states");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let prompt = "## Goal\n\nContinue after restart.";
    let digest = prompt_digest(prompt);

    // 1. Prepared (app crashed before launch): rolls back provisional link/parent/handover_from,
    // while preserving any user-added rename/pin on the destination!
    let src_prep = "ses_cb_src_prep";
    let dst_prep = "ses_cb_dst_prep";
    let f_src_prep =
        write_production_native_transcript(&roots, &project, src_prep, &[("Prep", "Done")], "claude-sonnet-4-6");
    let f_dst_prep = write_production_native_transcript(&roots, &project, dst_prep, &[], "claude-sonnet-4-6");
    st.marks.pin(src_prep, &f_src_prep, true);
    st.marks.set_handed_over_to(src_prep, dst_prep);
    st.marks.set_parent(dst_prep, src_prep);
    st.marks.set_handover_from(dst_prep, "Prep");
    st.marks.rename(dst_prep, &f_dst_prep, "User custom name");
    st.marks.pin(dst_prep, &f_dst_prep, true);
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Prepared,
        source_id: src_prep.into(),
        source_file: f_src_prep.clone(),
        source_digest: None,
        destination_id: dst_prep.into(),
        destination_file: f_dst_prep.clone(),
        destination_is_native: true,
        expected_prompt_digest: digest.clone(),
        goal_snapshot: GoalSnapshot::Absent,
        had_pin: false,
        saved_doc: None,
        archive_original: true,
        earlier_handed_over_to: None,
        provisional_name: Some("Prep · continued".into()),
    });

    // 2. Sent + real production transcript delivered: settles pin, goal, saved doc, and archives original!
    let src_sent_ok = "ses_cb_src_sent_ok";
    let dst_sent_ok = "ses_cb_dst_sent_ok";
    let f_src_sent_ok =
        write_production_native_transcript(&roots, &project, src_sent_ok, &[("Sent", "Done")], "claude-sonnet-4-6");
    let f_dst_sent_ok = write_production_native_transcript(
        &roots,
        &project,
        dst_sent_ok,
        &[(prompt, "Confirmed after restart.")],
        "claude-sonnet-4-6",
    );
    let saved_ok = claude_switch_core::compact::save_unopened(&roots, src_sent_ok, prompt).unwrap();
    st.marks.pin(src_sent_ok, &f_src_sent_ok, true);
    st.marks.set_native_goal(src_sent_ok, "Restart goal");
    st.marks.set_handed_over_to(src_sent_ok, dst_sent_ok);
    st.marks.set_parent(dst_sent_ok, src_sent_ok);
    st.marks.set_handover_from(dst_sent_ok, "Sent");
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Sent,
        source_id: src_sent_ok.into(),
        source_file: f_src_sent_ok.clone(),
        source_digest: None,
        destination_id: dst_sent_ok.into(),
        destination_file: f_dst_sent_ok.clone(),
        destination_is_native: true,
        expected_prompt_digest: digest.clone(),
        goal_snapshot: GoalSnapshot::Present { text: "Restart goal".into(), active: true },
        had_pin: true,
        saved_doc: Some(saved_ok.clone()),
        archive_original: true,
        earlier_handed_over_to: None,
        provisional_name: None,
    });

    // 3. Delivered: settles cleanly and clears receipt without double-action.
    let src_deliv = "ses_cb_src_deliv";
    let dst_deliv = "ses_cb_dst_deliv";
    let f_src_deliv =
        write_production_native_transcript(&roots, &project, src_deliv, &[("Deliv", "Done")], "claude-sonnet-4-6");
    let f_dst_deliv = write_production_native_transcript(
        &roots,
        &project,
        dst_deliv,
        &[(prompt, "Already done.")],
        "claude-sonnet-4-6",
    );
    st.marks.set_handed_over_to(src_deliv, dst_deliv);
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Delivered,
        source_id: src_deliv.into(),
        source_file: f_src_deliv,
        source_digest: None,
        destination_id: dst_deliv.into(),
        destination_file: f_dst_deliv,
        destination_is_native: true,
        expected_prompt_digest: digest.clone(),
        goal_snapshot: GoalSnapshot::Absent,
        had_pin: false,
        saved_doc: None,
        archive_original: false,
        earlier_handed_over_to: None,
        provisional_name: None,
    });

    // 4. Failed: rolls back ONLY provisional fields, keeps user-added destination rename & goal!
    let src_fail = "ses_cb_src_fail";
    let dst_fail = "ses_cb_dst_fail";
    let f_src_fail =
        write_production_native_transcript(&roots, &project, src_fail, &[("Fail", "Done")], "claude-sonnet-4-6");
    let f_dst_fail =
        write_production_native_transcript(&roots, &project, dst_fail, &[("Other prompt", "Hi")], "claude-sonnet-4-6");
    st.marks.set_handed_over_to(src_fail, dst_fail);
    st.marks.set_parent(dst_fail, src_fail);
    st.marks.set_handover_from(dst_fail, "Fail");
    st.marks.rename(dst_fail, &f_dst_fail, "User kept name");
    st.marks.set_native_goal(dst_fail, "User added goal");
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Failed,
        source_id: src_fail.into(),
        source_file: f_src_fail,
        source_digest: None,
        destination_id: dst_fail.into(),
        destination_file: f_dst_fail,
        destination_is_native: true,
        expected_prompt_digest: digest.clone(),
        goal_snapshot: GoalSnapshot::Absent,
        had_pin: false,
        saved_doc: None,
        archive_original: true,
        earlier_handed_over_to: None,
        provisional_name: Some("Fail · continued".into()),
    });

    // 5. Unknown: keeps BOTH sessions untouched (no archive, no delete, no rollback) and warns!
    let src_unk = "ses_cb_src_unk";
    let dst_unk = "ses_cb_dst_unk";
    let f_src_unk =
        write_production_native_transcript(&roots, &project, src_unk, &[("Unk", "Done")], "claude-sonnet-4-6");
    let f_dst_unk = write_production_native_transcript(&roots, &project, dst_unk, &[], "claude-sonnet-4-6");
    st.marks.set_handed_over_to(src_unk, dst_unk);
    st.marks.set_parent(dst_unk, src_unk);
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Unknown,
        source_id: src_unk.into(),
        source_file: f_src_unk.clone(),
        source_digest: None,
        destination_id: dst_unk.into(),
        destination_file: f_dst_unk,
        destination_is_native: true,
        expected_prompt_digest: digest,
        goal_snapshot: GoalSnapshot::Absent,
        had_pin: false,
        saved_doc: None,
        archive_original: true,
        earlier_handed_over_to: None,
        provisional_name: None,
    });
    st.marks.save(&roots).unwrap();

    // Simulate a full app restart!
    let mut restarted = AppState::new(Source::Real(roots.clone()), None, Default::default());
    rescan(&mut restarted);
    restarted.finish_launched_handovers();

    // Check 1 (Prepared -> rolled back provisional only; user custom name + pin kept)
    assert_eq!(restarted.marks.handed_over_to(src_prep), None);
    assert_eq!(restarted.marks.parent(dst_prep), None);
    assert_eq!(restarted.marks.handover_from(dst_prep), None);
    assert_eq!(restarted.marks.name(dst_prep), Some("User custom name"), "must not wipe user rename");
    assert!(restarted.marks.pinned(dst_prep), "must not wipe user pin");
    assert!(restarted.marks.archived_at(src_prep).is_none());
    assert!(restarted.marks.handover_receipt(dst_prep).is_none());

    // Check 2 (Sent -> Delivered: pin moved, goal transferred, saved doc settled, archived reversibly, file kept)
    assert!(f_src_sent_ok.is_file(), "native handover must NEVER delete original");
    assert!(restarted.marks.archived_at(src_sent_ok).is_some(), "delivered native handover archives original");
    assert!(restarted.marks.pinned(dst_sent_ok) && !restarted.marks.pinned(src_sent_ok));
    assert_eq!(restarted.marks.goal(dst_sent_ok), Some("Restart goal"));
    assert_eq!(restarted.marks.goal(src_sent_ok), None);
    assert!(claude_switch_core::compact::unopened(&roots).unwrap().is_empty());
    assert!(restarted.marks.handover_receipt(dst_sent_ok).is_none());

    // Check 3 (Delivered -> cleared cleanly)
    assert!(restarted.marks.handover_receipt(dst_deliv).is_none());
    assert_eq!(restarted.marks.handed_over_to(src_deliv), Some(dst_deliv));

    // Check 4 (Failed -> rolled back provisional only; user name & goal kept)
    assert_eq!(restarted.marks.handed_over_to(src_fail), None);
    assert_eq!(restarted.marks.parent(dst_fail), None);
    assert_eq!(restarted.marks.name(dst_fail), Some("User kept name"));
    assert_eq!(restarted.marks.goal(dst_fail), Some("User added goal"));
    assert!(restarted.marks.archived_at(src_fail).is_none());
    assert!(restarted.marks.handover_receipt(dst_fail).is_none());

    // Check 5 (Unknown -> both kept, not archived, receipt stays Unknown, warning surfaced)
    assert!(f_src_unk.is_file());
    assert!(restarted.marks.archived_at(src_unk).is_none());
    assert_eq!(restarted.marks.handed_over_to(src_unk), Some(dst_unk));
    assert_eq!(restarted.marks.handover_receipt(dst_unk).map(|r| r.state), Some(ReceiptState::Unknown));
    assert!(
        restarted.info.as_ref().is_some_and(|i| i.title().contains("could not be confirmed")),
        "Unknown receipt must warn user and keep both sessions: {:?}",
        restarted.info
    );
}

/// Cause B (Blocker 4): A handover prompt containing a redacted secret matches the persisted
/// history digest (computed after `session.mask_text`), and a follow-up turn after a first-turn
/// error still confirms `Delivered`.
#[test]
fn cause_b_blocker4_redacted_prompt_digest_and_error_followup_confirm_delivery() {
    use claude_switch_agent::fake::{self, FakeModel, Reply, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};
    use claude_switch_core::handed_over::{DeliveryCheck, prompt_digest, verify_receipt_delivery};

    let (scratch, roots, _st) = real_app("cs-cause-b-b4");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();

    // 1. Secret redacted by `Session::mask_text`: digest of masked text matches persisted history.
    let secret = "sk-ant-api03-SUPERSECRETKEY1234567890";
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Received safely."], &[], Tokens::default())]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new(secret), "test-model");
    cfg.cwd = project.clone();
    cfg.claude_home = None;
    let id1 = "ses_cb_b4_redact";
    let file1 = config::native_history(&roots, &project, id1);
    std::fs::create_dir_all(file1.parent().unwrap()).unwrap();
    let wake: claude_switch_agent::Wake = Arc::new(|| {});
    let session = Session::open_file(id1, cfg, &file1, wake.clone()).unwrap();
    let raw_prompt = format!("## Goal\n\nRotate leaked token {secret} cleanly.");
    let stored_prompt = session.mask_text(&raw_prompt);
    assert_ne!(stored_prompt, raw_prompt, "secret must be masked before storage");
    let _ = session.send(Prompt::from(raw_prompt));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    session.flush_results().unwrap();
    drop(session);
    assert_eq!(
        verify_receipt_delivery(&file1, &prompt_digest(&stored_prompt)),
        DeliveryCheck::Delivered,
        "redacted prompt digest must match persisted transcript"
    );

    // 2. First turn hits a transient HTTP 500 error, user retries/follows up -> still Delivered!
    let fake2 = FakeModel::start(vec![
        Reply::status(500, serde_json::json!({"error": {"message": "temporary outage"}})),
        fake::anthropic_turn(&["Recovered and continuing."], &[], Tokens::default()),
    ]);
    let mut cfg2 = Config::new(Format::Anthropic, format!("{}/v1", fake2.url), Secret::new("k"), "test-model");
    cfg2.cwd = project.clone();
    cfg2.claude_home = None;
    let id2 = "ses_cb_b4_err_followup";
    let file2 = config::native_history(&roots, &project, id2);
    let session2 = Session::open_file(id2, cfg2, &file2, wake).unwrap();
    let ho_prompt = "## Goal\n\nContinue after transient error.";
    let _ = session2.send(Prompt::from(ho_prompt));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session2.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = session2.send(Prompt::from("Please retry now."));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session2.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    session2.flush_results().unwrap();
    drop(session2);
    assert_eq!(
        verify_receipt_delivery(&file2, &prompt_digest(ho_prompt)),
        DeliveryCheck::Delivered,
        "follow-up after first-turn error must confirm handover delivery"
    );
}

/// Cause B (Blocker 6): Starting a handover with NO goal (`GoalSnapshot::Absent`) must NEVER steal
/// or clear a goal created on the source afterwards; and a paused/completed goal (`active: false`)
/// must NEVER be revived on the successor.
#[test]
fn cause_b_blocker6_goal_snapshot_absent_never_steals_new_goal_and_paused_goal_not_revived() {
    use claude_switch_core::handed_over::GoalSnapshot;

    let (scratch, roots, mut st) = real_app("cs-cause-b-b6");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let prompt = "## Goal\n\nContinue B6.";

    // Case 1: Source had NO goal at handover start (`GoalSnapshot::Absent`).
    let src1 = "ses_cb_b6_src1";
    let dst1 = "ses_cb_b6_dst1";
    write_production_native_transcript(&roots, &project, src1, &[("Work 1", "Reply 1")], "claude-sonnet-4-6");
    let f_dst1 =
        write_production_native_transcript(&roots, &project, dst1, &[(prompt, "Continuing 1")], "claude-sonnet-4-6");
    rescan(&mut st);
    let snap1 = st.capture_goal_snapshot(src1);
    assert_eq!(snap1, GoalSnapshot::Absent);
    let src1_sess = st.sessions[st.by_id[src1]].clone();
    st.track_native_handover(9801, dst1.into(), f_dst1, &src1_sess, "Src 1", None, prompt, None, false, None, snap1)
        .unwrap();
    // User adds a brand-new goal on the source while the handover is in flight!
    st.marks.set_native_goal(src1, "Brand new goal added after launch");
    st.marks.save(&roots).unwrap();
    st.finish_launched_handovers();
    assert_eq!(
        st.marks.goal(src1),
        Some("Brand new goal added after launch"),
        "GoalSnapshot::Absent must NEVER clear a goal created after handover start"
    );
    assert_eq!(st.marks.goal(dst1), None, "GoalSnapshot::Absent must NEVER steal a post-launch goal");

    // Case 2: Source had a PAUSED/INACTIVE goal (`active: false`) -> must NOT be revived on successor.
    let src2 = "ses_cb_b6_src2";
    let dst2 = "ses_cb_b6_dst2";
    write_production_native_transcript(&roots, &project, src2, &[("Work 2", "Reply 2")], "claude-sonnet-4-6");
    let f_dst2 =
        write_production_native_transcript(&roots, &project, dst2, &[(prompt, "Continuing 2")], "claude-sonnet-4-6");
    rescan(&mut st);
    st.marks.set_native_goal(src2, "Finished goal");
    st.marks.save(&roots).unwrap();
    let src2_sess = st.sessions[st.by_id[src2]].clone();
    st.track_native_handover(
        9802,
        dst2.into(),
        f_dst2,
        &src2_sess,
        "Src 2",
        None,
        prompt,
        None,
        false,
        None,
        GoalSnapshot::Present { text: "Finished goal".into(), active: false },
    )
    .unwrap();
    st.finish_launched_handovers();
    assert_eq!(st.marks.goal(dst2), None, "paused/completed goal must NOT be revived on successor");
    assert_eq!(st.marks.goal(src2), Some("Finished goal"), "paused/completed goal stays untouched on source");
}

/// Cause B (B12): Staging an undo AFTER the handover preview is already open must still block
/// final dispatch across `open`, `open_in_native`, `open_in_desktop`, and `open_in_opencode`.
#[test]
fn cause_b_b12_staged_undo_after_preview_blocks_final_dispatch() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    let (scratch, roots, mut st) = real_app("cs-cause-b-b12-dispatch");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Turn 1 done."], &[], Tokens::default())]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    });
    let id = "ses_cb_b12_dispatch";
    write_production_native_transcript(&roots, &project, id, &[("Initial", "Done")], "test-model");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&project, id.into(), Some("test-model".into())).unwrap();
    let sess = st.sessions[st.by_id[id]].clone();
    st.ask_compact_session(sess, false);
    let Some(crate::dialogs::Dialog::Compact(mut dlg)) = st.dialog.take() else { panic!("expected Compact dialog") };
    dlg.enter_preview_for_test("## Goal\n\nContinue B12.".into());

    // Now stage an undo on the live source tab AFTER preview was generated!
    let live_session = st.native_session(tab_id).expect("live native session");
    let prompt_id = live_session.shown().into_iter().find_map(|item| item.message_id).expect("prompt message id");
    live_session.stage_undo(&prompt_id, false).unwrap();

    // Every final dispatch button must refuse and keep dialog open!
    assert!(dlg.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE, 0.0));
    assert!(
        dlg.error_message().is_some_and(|m| m.to_ascii_lowercase().contains("undo")),
        "NATIVE dispatch must block on staged undo: {:?}",
        dlg.error_message()
    );
    assert!(dlg.click(&mut st, Instant::now(), crate::dialogs::OK, 0.0));
    assert!(
        dlg.error_message().is_some_and(|m| m.to_ascii_lowercase().contains("undo")),
        "OK dispatch must block on staged undo: {:?}",
        dlg.error_message()
    );
    st.close_tab_now(tab_id);
}

/// Cause C (Blocker 7): Deleting a moved native session clears `marks.native_origin`; after
/// restoring its transcript from the Recycle Bin, reopening MUST open the exact restored file
/// in its original bucket without creating a blank duplicate under the moved folder's bucket.
#[test]
fn cause_c_blocker7_recycle_bin_restore_of_moved_session_reopens_exact_file_without_blank_duplicate() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};

    let (scratch, roots, mut st) = real_app("cs-cause-c-b7-restore-bin");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Turn in A."], &[], Tokens::default())]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    });
    let id = "ses_cause_c_b7";
    let file_in_a = write_production_native_transcript(&roots, &dir_a, id, &[("Remember A", "Reply A")], "test-model");
    let expected_dup_in_b = config::native_history(&roots, &dir_b, id);
    rescan(&mut st);

    // Move A -> B, then simulate manual delete + `forget_recycled` (which drops `native_origin`),
    // then user restores the transcript file from Recycle Bin (back in bucket A) while `dir_b`
    // may or may not be remembered.
    assert!(st.marks.move_native(id, &file_in_a, &dir_a, &dir_b));
    st.marks.save(&roots).unwrap();
    let backup = std::fs::read(&file_in_a).unwrap();
    std::fs::remove_file(&file_in_a).unwrap();
    st.marks.forget_recycled(&roots, id).unwrap();
    assert_eq!(st.marks.native_origin(id), None);

    // Restore from Recycle Bin into bucket A, and re-remember moved folder B without native_origin!
    std::fs::write(&file_in_a, &backup).unwrap();
    st.marks.set_folder(id, &file_in_a, &dir_b);
    st.marks.save(&roots).unwrap();
    rescan(&mut st);

    // Reopen through single resolver: MUST open `file_in_a`, NEVER create blank `expected_dup_in_b`!
    let tab_id = st.open_native_session_sync(&dir_b, id.into(), Some("test-model".into())).unwrap();
    let session = st.native_session(tab_id).expect("reopened session");
    let shown = format!("{:?}", session.shown());
    assert!(shown.contains("Remember A"), "must reopen the exact restored transcript with its real history: {shown}");
    assert!(
        !expected_dup_in_b.exists(),
        "must NEVER reconstruct path from moved cwd and create a blank duplicate at {}",
        expected_dup_in_b.display()
    );
    st.close_tab_now(tab_id);
}

/// Cause C (Blocker 9): Immediate handover from a moved open native tab (BEFORE any turn is sent
/// in folder B) AND `compact_cli::load` MUST both use folder B, never stale folder A.
#[test]
fn cause_c_blocker9_immediate_handover_from_moved_tab_and_compact_cli_load_use_moved_folder() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};

    let (scratch, roots, mut st) = real_app("cs-cause-c-b9-moved-ho");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Continuing in B."], &[], Tokens::default())]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    });
    let id = "ses_cause_c_b9";
    write_production_native_transcript(&roots, &dir_a, id, &[("Work in A", "Done in A")], "test-model");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("test-model".into())).unwrap();
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_b.as_path()));

    // 1. Immediate `prepare_native_handover_source` BEFORE any turn is sent in B MUST report dir_b!
    let (prepared, _, _) = st.prepare_native_handover_source(id, Some(tab_id), None).unwrap();
    assert_eq!(prepared.cwd, dir_b, "immediate handover source must carry moved folder B");

    // 2. `continue_in_native_target` opens successor in folder B!
    let succ_tab = st
        .continue_in_native_target(
            &prepared,
            "## Goal\n\nContinue in B.",
            Some(("GW".into(), "test-model".into())),
            None,
            None,
            false,
            None,
        )
        .unwrap();
    assert_eq!(st.tabs.get(succ_tab).unwrap().folder.as_deref(), Some(dir_b.as_path()));

    // 3. `compact_cli::load` ALSO applies `marks.folder(id)` so CLI handover uses folder B!
    let saved = claude_switch_core::compact::save_unopened(&roots, id, "## Goal\n\nCLI B9.").unwrap();
    let file_name = saved.file_name().unwrap().to_string_lossy().into_owned();
    let (handoff_args, _) = crate::compact_cli::window_args(
        [id.to_owned(), st.config.current.clone(), file_name, "cs-handover-1-1".to_owned()].into_iter(),
    )
    .unwrap();
    let loaded = crate::compact_cli::load(&roots, handoff_args).unwrap();
    assert_eq!(loaded.session.cwd, dir_b, "compact_cli::load must resolve moved folder B");

    st.close_tab_now(succ_tab);
    st.close_tab_now(tab_id);
}

/// Cause C (Required test — Blockers 10 & 12):
/// 1. Restoring an old saved tab after the session was moved A -> B opens in folder B and resets
///    folder-scoped tab permissions (`edits`, `auto`, `network`).
/// 2. `Endpoint::identity_fingerprint` preserves URL path case (`/v1/Prod` != `/v1/prod`), and
///    repointing an endpoint's path case routes restore, open, AND closed-session move to the same
///    `MenuKind::NativeEndpoint` picker.
#[test]
fn cause_c_blocker10_blocker12_restore_old_saved_tab_after_move_and_url_path_case_repoint() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};

    // 1. Verify fingerprint preserves URL path case while normalizing scheme/host case.
    let ep_upper = config::Endpoint {
        name: "Svc".into(),
        base_url: "HTTPS://API.EXAMPLE.TEST/v1/Prod/".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep_same = config::Endpoint {
        name: "Svc".into(),
        base_url: "https://api.example.test/v1/Prod".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep_lower_path = config::Endpoint {
        name: "Svc".into(),
        base_url: "https://api.example.test/v1/prod".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    assert_eq!(ep_upper.identity_fingerprint(), ep_same.identity_fingerprint());
    assert_ne!(
        ep_same.identity_fingerprint(),
        ep_lower_path.identity_fingerprint(),
        "URL path case difference MUST produce a distinct endpoint fingerprint (Blocker 12)"
    );

    // 2. Real session in folder A -> enable `edits` -> save tabs -> close -> move A -> B -> restore!
    let (scratch, roots, mut st) = real_app("cs-cause-c-b10-b12");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Reply in A."], &[], Tokens::default())]);
    let ep_url = format!("{}/v1/Prod", fake.url);
    let ep = config::Endpoint {
        name: "ProdGW".into(),
        base_url: ep_url.clone(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_cause_c_restore_move";
    let file = config::native_history(&roots, &dir_a, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut cfg = claude_switch_agent::Config::new(
        claude_switch_agent::Format::Anthropic,
        ep_url,
        claude_switch_agent::Secret::new("k"),
        "test-model",
    );
    cfg.cwd = dir_a.clone();
    cfg.claude_home = None;
    cfg.endpoint_name = Some(ep.name.clone());
    cfg.endpoint_id = Some(ep.identity_fingerprint());
    let sess = claude_switch_agent::Session::open_file(id, cfg, &file, Arc::new(|| {})).unwrap();
    let _ = sess.send(claude_switch_agent::Prompt::from("Hello from A"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !sess.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    sess.flush_results().unwrap();
    drop(sess);
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("test-model".into())).unwrap();
    st.tabs.get_mut(tab_id).unwrap().native.as_mut().unwrap().edits = true;
    let saved_tabs = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(tab_id);

    // Move the session A -> B AFTER tabs were saved!
    assert!(st.marks.move_native(id, &file, &dir_a, &dir_b));
    st.marks.save(&roots).unwrap();
    rescan(&mut st);

    // Restore the old saved tab row (which still says folder A and edits = true):
    crate::resume_tabs::restore_native_rows(&mut st, &saved_tabs);
    let restored_tab = st.native_tab_of(id).expect("restored native tab");
    assert_eq!(restored_tab.folder.as_deref(), Some(dir_b.as_path()), "restored tab must open in moved folder B");
    let restored_native = restored_tab.native.as_ref().unwrap();
    assert!(!restored_native.edits, "Blocker 10: edits grant from folder A must NOT travel into folder B on restore");
    assert!(!restored_native.auto);
    assert!(!restored_native.network);
    let restored_id = restored_tab.id;
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.native_session(restored_id).is_none() && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    st.close_tab_now(restored_id);

    // 3. Repoint endpoint URL path case ONLY (`/v1/Prod` -> `/v1/prod`) -> restore, open, AND
    //    closed-session move MUST ALL open `MenuKind::NativeEndpoint`!
    st.config.native_agent.endpoints[0].base_url = format!("{}/v1/prod", fake.url);
    st.menu = None;
    crate::resume_tabs::restore_native_rows(&mut st, &saved_tabs);
    assert!(st.native_tab_of(id).is_none(), "repointed path-case endpoint must NOT silently restore");
    assert!(
        st.menu.as_ref().is_some_and(|(k, _)| *k == crate::state::MenuKind::NativeEndpoint),
        "repointed path-case endpoint on restore must open NativeEndpoint picker"
    );

    st.menu = None;
    st.pending_native_endpoint = None;
    st.continue_in_folder(Instant::now(), id, &dir_a);
    assert!(st.native_tab_of(id).is_none(), "repointed path-case endpoint must NOT silently move");
    assert!(
        st.menu.as_ref().is_some_and(|(k, _)| *k == crate::state::MenuKind::NativeEndpoint),
        "repointed path-case endpoint on closed move must open NativeEndpoint picker"
    );
    // Picking the endpoint completes the closed move!
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    let moved_tab =
        st.native_tab_of(id).unwrap_or_else(|| panic!("picking endpoint completes closed move; info={:?}", st.info));
    assert_eq!(moved_tab.folder.as_deref(), Some(dir_a.as_path()));
    let moved_id = moved_tab.id;
    st.close_tab_now(moved_id);
}

/// Cause D (Required test — Blocker 13): Loading an old `config.json` with mixed rules:
/// - Safe exact runner rule (`python --version`) and safe subcommand rule (`cargo test`) stay ACTIVE.
/// - Uncertain wide runner rule (`python`) in `folder_a` is switched OFF (`disabled: true`), NEVER
///   deleted, persisted as disabled, and displayed in Settings › Native agent.
/// - Uncertain rules belonging to ANOTHER folder (`folder_b`) are NOT touched at all!
/// - Hyphenated external binary (`git-lfs -X fetch`) compares arguments literally even in PowerShell.
#[test]
fn cause_d_old_config_with_mixed_rules_disables_uncertain_without_deleting_or_touching_other_folders() {
    use claude_switch_agent::command_safety::Shell;

    let scratch = crate::testing::Scratch::created("cs-cause-d-mixed-cfg");
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let folder_a = scratch.join("proj-a");
    let folder_b = scratch.join("proj-b");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();

    // Write a legacy config.json (no `disabled` field at all) with mixed rules across two folders.
    let legacy_json = serde_json::json!({
        "nativeAgent": {
            "endpoints": [{
                "name": "GW",
                "format": "anthropic",
                "baseUrl": "http://127.0.0.1:9/v1",
                "models": [{"id": "test-model"}]
            }],
            "rules": [
                {"folder": folder_a, "kind": "command", "pattern": "python"},
                {"folder": folder_a, "kind": "command", "pattern": "python --version"},
                {"folder": folder_a, "kind": "command", "pattern": "cargo test"},
                {"folder": folder_a, "kind": "command", "pattern": "git-lfs -X fetch"},
                {"folder": folder_b, "kind": "command", "pattern": "bash -c"}
            ]
        }
    });
    std::fs::write(roots.config_file(), serde_json::to_string_pretty(&legacy_json).unwrap()).unwrap();

    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let id_a = "ses_cause_d_mixed_a";
    write_production_native_transcript(&roots, &folder_a, id_a, &[("Check", "Ok")], "test-model");
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&folder_a, id_a.into(), Some("test-model".into())).unwrap();

    // 1. ALL 5 rules are STILL present (NONE deleted!).
    assert_eq!(st.config.native_agent.rules.len(), 5, "no legacy rule may be deleted");
    // 2. Folder A's uncertain `python` rule is switched OFF (`disabled: true`) and persisted.
    let py_a = st.config.native_agent.rules.iter().find(|r| r.pattern == "python").unwrap();
    assert!(py_a.disabled, "uncertain `python` in folder_a must be switched off");
    // 3. Safe rules in folder A stay active (`disabled: false`).
    let py_ver = st.config.native_agent.rules.iter().find(|r| r.pattern == "python --version").unwrap();
    let cargo_t = st.config.native_agent.rules.iter().find(|r| r.pattern == "cargo test").unwrap();
    assert!(!py_ver.disabled && !cargo_t.disabled);
    // 4. Folder B's rule (`bash -c`) was NOT touched when opening folder A!
    let bash_b = st.config.native_agent.rules.iter().find(|r| r.pattern == "bash -c").unwrap();
    assert!(!bash_b.disabled, "rules of OTHER folders must NOT be touched");

    // 5. Verify live rules enforcement in folder A.
    let native_a = st.tabs.get(tab_id).unwrap().native.clone().unwrap();
    let loaded_rules = st.native_rules(&folder_a, &native_a);
    assert!(loaded_rules.allows(&folder_a, Shell::Bash, "Bash", &serde_json::json!({"command": "python --version"})));
    assert!(
        !loaded_rules.allows(&folder_a, Shell::Bash, "Bash", &serde_json::json!({"command": "python evil.py"})),
        "switched-off `python` rule must not authorize arbitrary scripts"
    );
    assert!(loaded_rules.allows(&folder_a, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test --lib"})));
    assert!(loaded_rules.allows(
        &folder_a,
        Shell::PowerShell,
        "Bash",
        &serde_json::json!({"command": "git-lfs -X fetch"})
    ));
    assert!(
        !loaded_rules.allows(&folder_a, Shell::PowerShell, "Bash", &serde_json::json!({"command": "git-lfs -x fetch"})),
        "hyphenated external binary args must compare literally in PowerShell"
    );

    // 6. Reload config.json from disk and verify disabled state persisted!
    let reloaded = config::load(&roots);
    assert_eq!(reloaded.native_agent.rules.len(), 5);
    assert!(reloaded.native_agent.rules.iter().find(|r| r.pattern == "python").unwrap().disabled);
    assert!(!reloaded.native_agent.rules.iter().find(|r| r.pattern == "bash -c").unwrap().disabled);

    st.close_tab_now(tab_id);
}

/// L11: Handover receipt delivery verification runs off the window thread via `receipt_check_job`
/// and settles through the shared completion routine once the worker finishes.
#[test]
fn l11_handover_receipt_verification_runs_off_window_thread() {
    use claude_switch_core::handed_over::{GoalSnapshot, HandoverReceipt, ReceiptState, prompt_digest};

    let (scratch, roots, mut st) = real_app("cs-l11-receipt-job");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let src = "ses_l11_src";
    let dst = "ses_l11_dst";
    let prompt = "## Goal\n\nVerify L11 off-thread receipt check.";
    let f_src = write_production_native_transcript(&roots, &project, src, &[("Start", "Done")], "claude-sonnet-4-6");
    let f_dst =
        write_production_native_transcript(&roots, &project, dst, &[(prompt, "Delivered.")], "claude-sonnet-4-6");
    st.marks.set_handed_over_to(src, dst);
    st.marks.set_parent(dst, src);
    st.marks.set_handover_receipt(&HandoverReceipt {
        state: ReceiptState::Sent,
        source_id: src.into(),
        source_file: f_src,
        source_digest: None,
        destination_id: dst.into(),
        destination_file: f_dst,
        destination_is_native: true,
        expected_prompt_digest: prompt_digest(prompt),
        goal_snapshot: GoalSnapshot::Absent,
        had_pin: false,
        saved_doc: None,
        archive_original: true,
        earlier_handed_over_to: None,
        provisional_name: None,
    });
    st.marks.save(&roots).unwrap();

    st.start_handover_receipt_checks();
    assert!(st.compact.receipt_check_job.is_some(), "receipt delivery check must run off the window thread");
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.compact.receipt_check_job.is_some() && Instant::now() < deadline {
        st.take_compact_jobs();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(st.compact.receipt_check_job.is_none());
    assert!(st.marks.archived_at(src).is_some(), "off-thread delivery verification settled archive mark");
    assert!(st.marks.handover_receipt(dst).is_none(), "off-thread verification cleared settled receipt");
}

/// L12: A scrolled-away Details Scout icon does not register for animation, and active non-strip
/// Scout icons compute a tight targeted redraw rect instead of redrawing the entire window.
#[test]
fn l12_scrolled_details_scout_does_not_animate_and_surface_redraw_is_targeted() {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let idx = st.sessions.iter().position(|s| s.is_native()).unwrap();
    let native_id = st.sessions[idx].id.clone();
    st.sessions[idx].turn_ended = false;
    st.native_locked.insert(native_id.clone(), "other-window".into());
    st.select(&native_id);

    let area = Rect::new(300.0, 40.0, 600.0, 500.0);
    let mut bmp = mdshared_text::Bitmap::new(960, 600);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let mut p = mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.0);

    // 1. At scroll offset 0, the working Details Scout icon IS visible and registers a tight rect.
    st.tabs.activity.begin_frame(true);
    st.details_scroll.offset = 0.0;
    crate::details::draw(&mut st, &mut p, area);
    assert_eq!(st.tabs.activity.surface_scouts.len(), 1);
    let targeted = st.tabs.activity.surface_bounds(false).expect("tight surface redraw bounds");
    assert!(
        targeted.w < 40.0 && targeted.h < 40.0,
        "targeted redraw rect must cover only the icon, not the full window: {targeted:?}"
    );

    // 2. Scrolled far past the header, the Details Scout icon is off-screen -> zero animation!
    st.tabs.activity.begin_frame(true);
    st.details_scroll.offset = 200.0;
    crate::details::draw(&mut st, &mut p, area);
    assert!(
        st.tabs.activity.surface_scouts.is_empty(),
        "scrolled-away Details Scout icon must NOT register for animation"
    );
    assert!(st.tabs.activity.deadline_for_test(Instant::now(), true).is_none());
}
