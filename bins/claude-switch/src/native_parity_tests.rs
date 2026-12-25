//! Regression tests for native session and tab parity with Claude Code sessions and tabs.

use crate::native_chat_tab::NativeMode;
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
    st.drain_native_open_jobs();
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
    let head = st.notice(st.tabs.get(tab_id).unwrap()).0;
    assert_eq!(head, "Renamed Native Tab", "the head of its notifications");

    // Tab handover point override applies cleanly to native tabs and omits Claude-only "Where it continues".
    st.tab_handover_point_menu(tab_id, Rect::default());
    let (MenuKind::TabHandoverPoint(_), menu) = st.menu.take().expect("handover point menu") else { panic!() };
    let hp_labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    assert!(!hp_labels.contains(&"Where it continues"), "Claude-only setting must not show on native tab");
    st.set_tab_handover_point(Instant::now(), tab_id, Some(claude_switch_core::compact::HardPoint::Percent(80)));
    assert_eq!(st.tabs.get(tab_id).unwrap().auto.point, Some(claude_switch_core::compact::HardPoint::Percent(80)));
}

#[test]
fn a_native_copy_shows_only_a_name_the_user_gave_in_its_notices() {
    for given in [None, Some("My garden")] {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let source = st.sessions.iter().find(|s| s.is_native()).unwrap().clone();
        st.marks.rename(&source.id, &source.file, "");
        let project = st.session_place(&source.id).unwrap();
        assert_ne!(project, source.title);
        st.marks.rename(&source.id, &source.file, given.unwrap_or_default());
        st.copy_native_session(Instant::now(), &source.id);
        let copy = st.sessions[0].id.clone();
        assert_ne!(copy, source.id);
        assert!(st.marks.name(&copy).unwrap().ends_with(" · copy"));
        let place = given.map_or(project, |name| format!("{name} · copy"));
        assert_eq!(st.session_place(&copy), Some(place));
    }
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
    st.config.native_agent.endpoints.push(Endpoint {
        name: "TestGW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: NativeFormat::Anthropic,
        models: vec![NativeModel {
            id: "test-model".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    });
    let old_file = write_production_native_transcript_for(
        &roots,
        &project,
        id,
        &[("Work in A", "Done in A.")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&project, id.into(), Some("test-model".into())).unwrap();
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
fn choosing_a_handover_destination_does_not_open_a_tab() {
    use crate::compact_dialog::{CHATGPT, CODEX_DESTINATION, NATIVE_DESTINATION, NATIVE_MODEL, SWITCH_APP};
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
    st.ask_compact_session(native, false);
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else {
        panic!("expected Compact dialog");
    };
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
    dialog.enter_preview_for_test("## Goal\n\nContinue from native.".into());

    // The available destinations and sharing action have independent hits.
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(1400, 900));
    let mut hits = Vec::new();
    let mut draw = crate::dialogs::Draw::for_test(&mut hits, *st.pal());
    dialog.draw(&mut draw, &mut Painter::new(&mut bmp, &mut gfx, 1.0), 1400.0, 900.0);
    for id in [CODEX_DESTINATION, NATIVE_DESTINATION, CHATGPT, SWITCH_APP] {
        assert!(hits.iter().any(|(_, t)| *t == Target::Dialog(id)), "missing {id}");
    }
    let tabs = st.tabs.list.len();
    let now = Instant::now();
    assert!(dialog.click(&mut st, now, NATIVE_DESTINATION, 0.0));
    assert!(dialog.click(&mut st, now, NATIVE_MODEL, 0.0));
    assert!(dialog.click(&mut st, now, 101, 0.0));
    assert_eq!(st.tabs.list.len(), tabs, "nothing starts until Continue");
}

#[test]
fn handover_from_open_native_tab_supports_desktop_and_picking_another_native_model() {
    use crate::compact_dialog::{DESKTOP, DESKTOP_KEEPS, NATIVE_DESTINATION, NATIVE_MODEL};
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

    // 2. Pick a native model, then continue in a new tab beside the source.
    let now = Instant::now();
    assert!(dialog.click(&mut st, now, NATIVE_DESTINATION, 0.0));
    assert!(dialog.click(&mut st, now, NATIVE_MODEL, 0.0));
    assert!(dialog.click(&mut st, now, 101, 0.0));
    assert!(!dialog.click(&mut st, now, crate::dialogs::OK, 0.0));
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
fn cold_chatgpt_handover_keeps_its_send_and_goal() {
    cold_handover("success");
}

#[test]
fn cold_chatgpt_handover_closed_before_loading_keeps_the_note() {
    cold_handover("closed");
}

#[test]
fn cold_chatgpt_handover_failed_open_keeps_the_note() {
    cold_handover("failed");
}

fn cold_handover(case: &str) {
    use claude_switch_agent::fake::{self, FakeModel, Reply};
    use claude_switch_core::{
        config::{Endpoint, NativeFormat, NativeModel},
        secret,
    };
    let (scratch, roots, mut st) = real_app("cs-cold-handover");
    st.autosave_start(Instant::now());
    let folder = scratch.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let (_source_release, source_gate) = std::sync::mpsc::channel();
    let source = FakeModel::start(vec![Reply::Gate(
        source_gate,
        Box::new(fake::anthropic_turn(&["Working"], &[], Default::default())),
    )]);
    let (_release, gate) = std::sync::mpsc::channel();
    let target = FakeModel::start(vec![Reply::Gate(
        gate,
        Box::new(fake::responses_turn(&["Received"], &[], Default::default())),
    )]);
    let name = secret::testing::Keys::new(&roots).endpoint("handover");
    let model = NativeModel {
        id: "test-model".into(),
        window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
        ..Default::default()
    };
    let ep = Endpoint {
        name: "Source".into(),
        base_url: format!("{}/v1", source.url),
        format: NativeFormat::Anthropic,
        models: vec![model.clone()],
        ..Default::default()
    };
    let src = "ses_cold_handover";
    write_production_native_transcript_for(&roots, &folder, src, &[("Start", "Working")], &model.id, Some(&ep));
    st.config.native_agent.endpoints.push(ep);
    rescan(&mut st);
    let old = st.open_native_session_sync(&folder, src.into(), Some(model.id.clone())).unwrap();
    st.set_native_mode(old, NativeMode::Edits);
    st.set_goal(Instant::now(), old, "Finish the work");
    let session = st.sessions[st.by_id[src]].clone();
    let text = "Transfer exactly once";
    let note = claude_switch_core::compact::save_unopened(&roots, src, text).unwrap();
    if case != "failed" {
        crate::chatgpt_login::tests::save_account(&roots, &name);
    }
    st.config.native_agent.endpoints.push(Endpoint {
        name: name.clone(),
        base_url: target.url.clone(),
        format: NativeFormat::Responses,
        models: vec![model.clone()],
        chatgpt: true,
        ..Default::default()
    });
    let (tab, dest, pending) = crate::chatgpt_login::tests::during_loading(&name, || {
        let tab = st
            .continue_in_native_target(&session, text, Some((name.clone(), model.id)), None, Some(note.clone()))
            .unwrap();
        let dest = st.tabs.get(tab).unwrap().native_opening.clone().unwrap();
        if case == "closed" {
            st.close_tab_now(tab);
        }
        st.drain_opencode_chats(Instant::now());
        st.check_native_points(Instant::now());
        let pending = st.compact.pending_native_handovers.contains_key(&dest);
        (tab, dest, pending)
    });
    st.drain_native_open_jobs();
    if case != "failed" {
        secret::remove_long(&roots, &config::chatgpt_secret(&name)).unwrap();
    }
    st.check_native_points(Instant::now());
    if case != "success" {
        assert!(st.tabs.get(tab).is_none());
        assert!(!st.compact.pending_native_handovers.contains_key(&dest));
        assert!(!claude_switch_core::compact::unopened(&roots).unwrap().is_empty());
        assert!(note.exists() && st.native_goal_active(old));
        assert!(target.requests().is_empty());
        return;
    }
    assert!(pending, "the opening destination was treated as closed");
    assert!(st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().handover_id().is_some(), "armed send lost");
    let deadline = Instant::now() + Duration::from_secs(20);
    while target.requests().is_empty() || st.compact.pending_native_handovers.contains_key(&dest) {
        st.drain_opencode_chats(Instant::now());
        st.autosave_drain();
        st.check_native_points(Instant::now());
        assert!(Instant::now() < deadline, "handover not sent");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(target.requests().len(), 1);
    assert_eq!(target.requests()[0].json().to_string().matches(text).count(), 1);
    assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().mode, NativeMode::Edits);
    assert_eq!(st.marks.goal(&dest), Some("Finish the work"));
    assert!(!st.native_goal_active(old));
    assert!(claude_switch_core::compact::unopened(&roots).unwrap().is_empty());
}

#[test]
fn native_handover_archives_reversibly_only_on_delivery_and_never_deletes() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let (scratch, roots, mut st) = real_app("cs-native-ho-arch");
    st.autosave_start(Instant::now());
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let src_id = "ses_ho_source_1";
    // The source's goal round gets no answer until the test ends: an answered one goes to the goal
    // reviewer, and a review that pauses the goal before the handover is taken leaves none to copy.
    let held = std::sync::Mutex::new(Vec::new());
    let fake = claude_switch_agent::fake::FakeModel::start_dynamic(move |request| {
        let reply = claude_switch_agent::fake::anthropic_turn(
            &["Continuing."],
            &[],
            claude_switch_agent::fake::Tokens::default(),
        );
        if !request.json()["messages"].to_string().contains("Build feature X") {
            return reply;
        }
        let (release, gate) = std::sync::mpsc::channel();
        held.lock().unwrap().push(release);
        claude_switch_agent::fake::Reply::Gate(gate, Box::new(reply))
    });
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.recycle = bin.clone();
    st.config.native_agent.endpoints.push(Endpoint {
        name: "TestGW".into(),
        base_url: format!("{}/v1", fake.url),
        format: NativeFormat::Anthropic,
        models: vec![NativeModel {
            id: "test-model".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    });
    let src_file = write_production_native_transcript_for(
        &roots,
        &project,
        src_id,
        &[("Build feature X", "Half done.")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
    rescan(&mut st);

    // Compact storage accepts native ses_... session IDs.
    let saved = claude_switch_core::compact::save_unopened(&roots, src_id, "## Goal\n\nFinish feature X.").unwrap();
    assert!(saved.exists());
    assert_eq!(claude_switch_core::compact::list(&roots, src_id).unwrap().len(), 1);

    // Pin the original to verify native handovers NEVER move pins, delete, or auto-archive.
    st.marks.pin(src_id, &src_file, true);
    st.marks.save(&roots).unwrap();

    // Open source native tab with an active goal so we drive the real send-gate goal copy path.
    let src_tab_id = st.open_native_session_sync(&project, src_id.into(), Some("test-model".into())).unwrap();
    st.set_goal(Instant::now(), src_tab_id, "Finish feature X");
    assert!(st.native_goal_active(src_tab_id));

    // Handover dialog for a native source shows NO archive or delete checkbox.
    let src_session = st.sessions[st.by_id[src_id]].clone();
    st.ask_tab_compact(src_tab_id, None);
    let Some(crate::dialogs::Dialog::Compact(mut preview_dlg)) = st.dialog.take() else { panic!() };
    preview_dlg.enter_preview_for_test("## Goal\n\nFinish feature X.".into());
    {
        let mut bmp = Bitmap::new(960, 640);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let pal = *st.pal();
        let mut hits = Vec::new();
        let mut d = crate::dialogs::Draw::for_test(&mut hits, pal);
        preview_dlg.draw(&mut d, &mut p, 960.0, 640.0);
        assert!(
            !hits.iter().any(|(_, t)| *t == crate::state::Target::Dialog(crate::compact_dialog::DELETE_ORIGINAL)),
            "native handover dialog must show no archive or delete box"
        );
    }

    let new_tab_id = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nFinish feature X.",
            Some(("TestGW".into(), "test-model".into())),
            Some("Feature X (2)"),
            Some(saved.clone()),
        )
        .unwrap();
    let new_id = st.tabs.get(new_tab_id).unwrap().native.as_ref().unwrap().session.clone();
    let new_file = config::native_history(&roots, &project, &new_id);

    // Linked in both directions; original unchanged (no archive, no delete, no moved pin).
    assert_eq!(st.marks.parent(&new_id), Some(src_id));
    assert_eq!(st.marks.handed_over_to(src_id), Some(new_id.as_str()));
    assert!(st.marks.pinned(src_id) && !st.marks.pinned(&new_id), "native handover must NEVER move pin");
    assert!(st.marks.archived_at(src_id).is_none(), "native handover must NEVER auto-archive");
    assert!(!st.handover_archive_ready(&src_session), "Archive must not be offered before destination answers");

    // Drive the real new native tab through its checkpoint autosave, send gate, and FakeModel reply.
    // Pump until delivery, handover settlement, and turn idle are all reached, retaining the
    // successful delivery observation instead of making a second unsynchronised read (review-5 §3).
    let deadline = Instant::now() + Duration::from_secs(10);
    let expected_digest = claude_switch_core::handed_over::prompt_digest("## Goal\n\nFinish feature X.");
    let mut delivered = false;
    while Instant::now() < deadline {
        let now = Instant::now();
        st.drain_opencode_chats(now);
        st.autosave_drain();
        st.check_native_points(now);
        if !delivered && claude_switch_core::handed_over::prompt_delivered(&new_file, &expected_digest) {
            delivered = true;
        }
        let settled = !st.compact.pending_native_handovers.contains_key(&new_id);
        let idle = !st.native_session(new_tab_id).is_some_and(|s| s.is_running());
        if delivered && settled && idle {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(delivered, "real new native tab should deliver handover prompt to disk");

    // Send gate accepted first prompt: destination received a copy of the active goal and the
    // original's goal was PAUSED (never cleared) with a note; saved handover note settled.
    assert_eq!(st.marks.goal(&new_id), Some("Finish feature X"), "destination must get a copy of active goal");
    assert_eq!(st.marks.goal(src_id), Some("Finish feature X"), "original goal must NEVER be cleared");
    assert!(!st.native_goal_active(src_tab_id), "original goal must be paused after copy");
    assert_eq!(
        st.native_goal_note(src_tab_id).as_deref(),
        Some("Copied to the handover session"),
        "original paused goal must carry a note"
    );
    assert!(
        claude_switch_core::compact::unopened(&roots).unwrap().is_empty(),
        "accepted first prompt settles unopened saved handover"
    );

    // Original still exists, still pinned, still NOT archived automatically!
    assert!(src_file.is_file(), "native handover must NEVER delete original transcript");
    assert!(bin.moved().is_empty(), "native handover must NEVER send original to Recycle Bin");
    assert!(st.marks.pinned(src_id) && !st.marks.pinned(&new_id), "pin must stay on original");
    assert!(st.marks.archived_at(src_id).is_none(), "original must NEVER be auto-archived");

    // Once unpinned and closed (eligible for ordinary archive), pump rescan until both sessions
    // are indexed stably and archive readiness is observed.
    st.close_tab_now(src_tab_id);
    st.marks.pin(src_id, &src_file, false);
    st.marks.save(&roots).unwrap();
    let archive_deadline = Instant::now() + Duration::from_secs(10);
    let mut updated_src = None;
    while Instant::now() < archive_deadline {
        let now = Instant::now();
        st.drain_opencode_chats(now);
        st.check_native_points(now);
        rescan(&mut st);
        st.finish_launched_handovers();
        drain_deletes(&mut st);
        if let Some(&idx) = st.by_id.get(src_id) {
            let candidate = st.sessions[idx].clone();
            if st.handover_archive_ready(&candidate) {
                updated_src = Some(candidate);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let updated_src = updated_src.expect("Archive action must be offered once destination has really answered");
    assert!(src_file.is_file(), "native handover must NEVER delete original transcript");
    assert!(bin.moved().is_empty(), "native handover must NEVER send original to Recycle Bin");
    assert!(st.marks.archived_at(src_id).is_none(), "original must NEVER be auto-archived");
    assert!(st.handover_archive_ready(&updated_src));
    st.select(src_id);
    st.rebuild_view();
    {
        let mut bmp = Bitmap::new(960, 640);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        st.hits.clear();
        crate::details::draw(&mut st, &mut p, Rect::new(320.0, 40.0, 620.0, 560.0));
        assert!(
            st.hits.iter().any(|(_, t)| *t == crate::state::Target::ArchiveSelected),
            "Details must offer plain Archive button once destination answered"
        );
        st.hits.clear();
        crate::list::draw_in(
            &mut st,
            &mut mdshared_ui::anim::Animator::new(),
            &mut p,
            Rect::new(0.0, 40.0, 320.0, 560.0),
        );
        assert!(
            st.hits.iter().any(|(_, t)| matches!(t, crate::state::Target::ArchiveHandover(_))),
            "Original row must offer plain Archive action once destination answered"
        );
    }
    // Clicking ordinary Archive opens the ordinary ArchiveDialog for this session.
    st.archive_action(Instant::now(), crate::archive::ARCHIVE_ROW);
    assert!(matches!(st.dialog, Some(crate::dialogs::Dialog::Archive(_))));
    st.dialog = None;
    st.close_tab_now(new_tab_id);
}

#[test]
fn finding78_handover_dialog_carries_goal_across_native_and_claude() {
    use crate::compact_dialog::{NATIVE_DESTINATION, NATIVE_MODEL};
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

    // 1. Hand over via the dialog to another native model: goal is NOT touched until destination's
    // send gate accepts its first prompt, then destination gets a copy and original is PAUSED.
    st.ask_tab_compact(src_tab, None);
    let Some(crate::dialogs::Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!() };
    dialog.enter_preview_for_test("## Goal\n\nShip full native tab parity.".into());
    let now = Instant::now();
    assert!(dialog.click(&mut st, now, NATIVE_DESTINATION, 0.0));
    assert!(dialog.click(&mut st, now, NATIVE_MODEL, 0.0));
    assert!(dialog.click(&mut st, now, 101, 0.0));
    assert!(!dialog.click(&mut st, now, crate::dialogs::OK, 0.0));
    let dst_tab = st.tabs.list[1].id;
    let dst_id = st.tabs.get(dst_tab).unwrap().native.as_ref().unwrap().session.clone();
    // Drive the demo pane so its send gate accepts the armed handover prompt.
    let deadline = Instant::now() + Duration::from_secs(3);
    while st.marks.goal(&dst_id).is_none() && Instant::now() < deadline {
        let now = Instant::now();
        st.drain_opencode_chats(now);
        st.check_native_points(now);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(st.marks.goal(&dst_id), Some("Ship full native tab parity"));
    assert_eq!(
        st.marks.goal(&native.id),
        Some("Ship full native tab parity"),
        "original goal must be paused, not cleared"
    );
    assert!(!st.native_goal_active(src_tab), "original goal must be paused");
    assert_eq!(st.tabs.get(src_tab).unwrap().native_goal_ring, Some(false));

    // 2. If the destination ALREADY has a goal, NEITHER destination nor source is touched!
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
    st.marks.set_goal(claude_id, "Existing destination goal");
    st.copy_active_goal_on_handover(&dst_id, claude_id, Some(claude_tab), None, None);
    assert_eq!(st.marks.goal(claude_id), Some("Existing destination goal"), "destination goal must stay untouched");
    assert!(st.native_goal_active(dst_tab), "source goal must stay active when destination already has a goal");

    // 3. When destination has NO goal, copying from native to Claude copies active goal and pauses native.
    st.marks.clear_goal(claude_id);
    st.copy_active_goal_on_handover(&dst_id, claude_id, Some(claude_tab), None, None);
    assert_eq!(st.marks.goal(claude_id), Some("Ship full native tab parity"));
    assert_eq!(st.marks.goal(&dst_id), Some("Ship full native tab parity"), "native goal kept, paused");
    assert!(!st.native_goal_active(dst_tab));
    assert_eq!(
        st.tabs.get(claude_tab).and_then(|t| t.goal.as_ref()).map(|g| (g.text.as_str(), g.active())),
        Some(("Ship full native tab parity", true))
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
    use crate::compact_dialog::NATIVE_DESTINATION;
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
                NativeModel {
                    id: "claude-sonnet-4-6".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
                    ..Default::default()
                },
                NativeModel {
                    id: "gpt-5.4".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        st.config.native_agent.endpoints.push(Endpoint {
            name: "ChatGPT".into(),
            base_url: "http://127.0.0.1:9".into(),
            format: NativeFormat::Responses,
            models: vec![NativeModel {
                id: "gpt-5.4".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
                ..Default::default()
            }],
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

        // 4. Handover review with Native selected (1080x620 @ 1.0x) + Quick Switcher (640x400 @ 1.5x).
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
                assert!(dialog.click(&mut st, Instant::now(), NATIVE_DESTINATION, 0.0));
                dialog.draw(&mut draw, &mut p, w, h);
            }
            if let Some(dir) = &out_dir {
                write_bmp_png(&dir.join(format!("handover-native-{theme_name}.png")), &bmp);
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
/// Pass `Some(ep)` to record `nativeEndpoint` + `nativeEndpointId` just like live Switch does, or
/// `None` to simulate a legacy transcript without endpoint identity.
fn write_production_native_transcript_for(
    roots: &Roots,
    cwd: &Path,
    id: &str,
    turns: &[(&str, &str)],
    model: &str,
    ep: Option<&config::Endpoint>,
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
    if let Some(ep) = ep {
        cfg.endpoint_name = Some(ep.name.clone());
        cfg.endpoint_id = Some(ep.identity_fingerprint());
    }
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

fn write_production_native_transcript(
    roots: &Roots,
    cwd: &Path,
    id: &str,
    turns: &[(&str, &str)],
    model: &str,
) -> PathBuf {
    write_production_native_transcript_for(roots, cwd, id, turns, model, None)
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
    assert!(st.open_native_session_sync(&p1, dup.into(), None).is_err(), "ambiguous native id must not open");
    assert!(st.tabs.list.is_empty());

    // Refuse move
    st.continue_in_folder(Instant::now(), dup, &dest);
    st.drain_native_open_jobs();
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

    // 2. Native does not offer deletion even if Claude CLI is set to delete.
    let claude_session = st.sessions[st.by_id[claude_id]].clone();
    st.ask_compact_session(claude_session, false);
    let Some(crate::dialogs::Dialog::Compact(mut dlg_claude)) = st.dialog.take() else {
        panic!("expected Compact dialog")
    };
    assert!(dlg_claude.delete_original, "Claude source inherits config default for Claude CLI");
    dlg_claude.enter_preview_for_test("## Goal\n\nMove to native.".into());
    assert!(dlg_claude.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE_DESTINATION, 0.0));
    let mut hits = Vec::new();
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(680, 607));
    let mut draw = crate::dialogs::Draw::for_test(&mut hits, *st.pal());
    dlg_claude.draw(&mut draw, &mut Painter::new(&mut bmp, &mut gfx, 1.0), 680.0, 607.0);
    assert!(!hits.iter().any(|(_, t)| *t == Target::Dialog(crate::compact_dialog::DELETE_ORIGINAL)));
    assert!(dlg_claude.delete_original, "the Claude CLI choice stays while it is not applicable");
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

    // Simulate a pending Windows Desktop handover job that succeeds.
    dialog.hand_to_desktop(&mut st, "Main");
    st.dialog = Some(crate::dialogs::Dialog::Compact(dialog));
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
    dialog2.hand_to_desktop(&mut st, "Main");
    st.dialog = Some(crate::dialogs::Dialog::Compact(dialog2));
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
    write_production_native_transcript_for(
        &roots,
        &project,
        native_id,
        &[("First prompt", "Reply 1")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&project, native_id.into(), Some("claude-sonnet-4-6".into())).unwrap();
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
fn b14_native_handover_refuses_read_only_marks_and_keeps_original_untouched() {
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
        )
        .unwrap_err();
    assert!(err.contains("read-only"), "{err}");
    assert!(st.tabs.list.is_empty(), "failed tracking must close provisional tab");
    assert_eq!(st.marks.goal(src_id), Some("Ship B14 cleanly"), "source goal stays intact on refusal");
    st.marks_read_only = false;

    // 2. Writable marks: opening destination tab links both sessions and touches NOTHING on original.
    let dest_tab = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nContinue B14.",
            Some(("GW".into(), "claude-sonnet-4-6".into())),
            None,
            None,
        )
        .unwrap();
    let dest_id = st.tabs.get(dest_tab).unwrap().native.as_ref().unwrap().session.clone();
    assert_eq!(st.marks.goal(src_id), Some("Ship B14 cleanly"), "source goal stays intact");
    assert_eq!(st.marks.goal(&dest_id), None, "destination gets no goal before send gate accepts");
    assert_eq!(st.marks.handed_over_to(src_id), Some(dest_id.as_str()));
    assert_eq!(st.marks.parent(&dest_id), Some(src_id));
    st.close_tab_now(dest_tab);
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
    assert!(dlg.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE_DESTINATION, 0.0));
    assert!(dlg.click(&mut st, Instant::now(), crate::compact_dialog::NATIVE_MODEL, 0.0));
    assert_eq!(dlg.native_target_focus, 0);

    // Press Down once: focus moves to index 1 even though scroll stays 0 (fewer than a page of items).
    assert_eq!(dlg.key(&KeyName::Down, Mods::default(), None), None);
    assert_eq!(dlg.native_target_focus, 1, "Down must move native_target_focus to the second target");

    // Press Enter: dispatches OPTION + 1 (SecondEP / model-second), NOT FirstEP / model-first!
    let action = dlg.key(&KeyName::Enter, Mods::default(), None).expect("Enter selects focused target");
    assert!(dlg.click(&mut st, Instant::now(), action, 0.0));
    assert!(!dlg.click(&mut st, Instant::now(), crate::dialogs::OK, 0.0));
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
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Hello", "World")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        closed_id,
        &[("Closed", "Done")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
    rescan(&mut st);
    st.continue_in_folder(Instant::now(), closed_id, &dir_b);
    st.drain_native_open_jobs();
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
        folder_id: config::permission_folder_key(&dir_a),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    });
    let id = "ses_b8_shell";
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Init", "Ready")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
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

/// A subagent cut off by a crash has a start and no end in the file: it does not run, so it does
/// not keep the tab in its folder.
#[test]
fn a_subagent_cut_off_by_a_crash_does_not_block_another_folder() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    use claude_switch_agent::subagents::ChildState;
    use claude_switch_agent::{Config, Format, Secret, Session};
    use std::sync::atomic::Ordering;
    let (scratch, roots, mut st) = real_app("cs-cut-off-folder");
    let (dir_a, dir_b) = (scratch.join("dir-a"), scratch.join("dir-b"));
    for dir in [&dir_a, &dir_b] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let ep = config::Endpoint {
        name: "GW".into(),
        base_url: "http://127.0.0.1:9".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "claude-sonnet-4-6".into(), ..Default::default() }],
        ..Default::default()
    };
    let id = "ses_cut_off";
    let file = config::native_history(&roots, &dir_a, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", serde_json::json!({"description": "Look", "prompt": "go"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["child"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let mut cfg =
        Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("test-key"), "claude-sonnet-4-6");
    cfg.cwd = dir_a.clone();
    cfg.claude_home = None;
    cfg.endpoint_name = Some(ep.name.clone());
    cfg.endpoint_id = Some(ep.identity_fingerprint());
    let session = Session::open_file(id, cfg, &file, Arc::new(|| {})).unwrap();
    session.send("Go");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline, "the turn timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    session.flush_results().unwrap();
    drop(session);
    // As the crash leaves it: the record of the end is not there.
    let text = std::fs::read_to_string(&file).unwrap();
    let ended = |line: &&str| line.contains("\"native-child\"") && line.contains("\"state\":");
    assert_eq!(text.lines().filter(ended).count(), 1);
    let kept: String = text.lines().filter(|l| !ended(l)).map(|l| format!("{l}\n")).collect();
    std::fs::write(&file, kept).unwrap();

    st.config.native_agent.endpoints.push(ep);
    rescan(&mut st);
    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("claude-sonnet-4-6".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    let children = st.native_session(tab_id).unwrap().children();
    assert!(children.len() == 1 && children[0].state == ChildState::Stopped && children[0].ended_ms.is_none());
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_b.as_path()));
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
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Edit A", "Done A")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
        native.mode = NativeMode::Edits;
        native.network = true;
    }

    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    let tab = st.tabs.get(tab_id).unwrap();
    assert_eq!(tab.folder.as_deref(), Some(dir_b.as_path()));
    let moved_native = tab.native.as_ref().unwrap();
    assert_eq!(moved_native.mode, NativeMode::Ask, "folder edits grant must NOT travel to dir_b");
    assert_eq!(NativeMode::Sandbox.in_another_folder(), NativeMode::Ask, "auto sandbox grant must NOT travel");
    // What is not about the folder does.
    assert_eq!(NativeMode::Open.in_another_folder(), NativeMode::Open);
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
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        s1,
        &[("S1", "R1")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
    let f2 = write_production_native_transcript_for(
        &roots,
        &dir_a,
        s2,
        &[("S2", "R2")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    st.drain_native_open_jobs();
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
    let tab = st.open_native_session_sync(&project, id_recorded.into(), Some("shared-model".into())).unwrap();
    assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().endpoint, "SecondProvider");
    st.close_tab_now(tab);

    // 2. If SecondProvider is repointed to a different service URL, reopening MUST ask instead of guessing!
    st.config.native_agent.endpoints[1].base_url = "http://127.0.0.1:29999".into();
    assert!(
        st.open_native_session_sync(&project, id_recorded.into(), Some("shared-model".into())).is_err(),
        "repointed endpoint must not silently reopen"
    );
    assert!(
        matches!(st.menu, Some((MenuKind::NativeEndpoint, _))),
        "repointed endpoint must open the NativeEndpoint chooser"
    );
    st.menu = None;
    st.pending_native_endpoints.clear();
    st.config.native_agent.endpoints[1].base_url = ep2.base_url.clone();

    // 3. Legacy history with NO recorded endpoint when TWO endpoints offer `shared-model` MUST ask!
    let id_legacy = "ses_b17_legacy";
    write_production_native_transcript(&roots, &project, id_legacy, &[("Legacy", "Reply")], "shared-model");
    rescan(&mut st);
    assert_eq!(st.sessions[st.by_id[id_legacy]].endpoint, None);
    assert!(
        st.open_native_session_sync(&project, id_legacy.into(), Some("shared-model".into())).is_err(),
        "ambiguous legacy history must not guess FirstProvider"
    );
    assert!(st.tabs.list.is_empty(), "must not open a tab on a guessed endpoint");
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "must ask via NativeEndpoint menu");
    // Picking the 2nd candidate (SecondProvider) opens on SecondProvider explicitly.
    st.menu = None;
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE + 1);
    st.drain_native_open_jobs();
    let chosen_tab = st.native_tab_of(id_legacy).expect("explicitly chosen endpoint opens tab");
    assert_eq!(chosen_tab.native.as_ref().unwrap().endpoint, "SecondProvider");
    let chosen_id = chosen_tab.id;
    st.close_tab_now(chosen_id);
}

/// Finding: the question where an old chat goes on named gateway models without their backend,
/// offered floating aliases, and had no faster versions, unlike the tab's own picker.
#[test]
fn an_old_chat_without_its_endpoint_is_offered_the_models_of_the_picker() {
    let (scratch, roots, mut st) = real_app("cs-old-chat-choices");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    // Names of its own: the key store is the user's, and may have a key for a "Gateway".
    let keys = claude_switch_core::secret::testing::Keys::new(&roots);
    let [gateway, plan, second] = ["gateway", "plan", "second"].map(|name| keys.endpoint(name));
    st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
    for (endpoint, name) in st.config.native_agent.endpoints.iter_mut().zip([&gateway, &plan]) {
        endpoint.name.clone_from(name);
    }
    let ask = |st: &mut AppState, id: &str, model: &str| {
        write_production_native_transcript(&roots, &project, id, &[("Legacy", "Reply")], model);
        rescan(st);
        assert!(st.open_native_session_sync(&project, id.into(), Some(model.into())).is_err(), "{id}: it asks");
        let Some((MenuKind::NativeEndpoint, menu)) = st.menu.take() else { panic!("{id}: no question") };
        menu.items[1..].iter().map(|item| item.label.clone()).collect::<Vec<_>>()
    };
    let offered = ask(&mut st, "ses_old_gone", "a-model-that-is-gone");
    assert_eq!(
        offered,
        [
            format!("{gateway} · claude-opus-4-8 · Claude"),
            format!("{gateway} · gpt-6-luna · Codex"),
            format!("{plan} · gpt-6.2-sol"),
            format!("{plan} · gpt-6.2-sol-fast · 2x speed, increased usage"),
        ]
    );
    // What is picked is what the row says.
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE + 1);
    st.drain_native_open_jobs();
    let why = st.info.as_ref().map(|i| i.message().to_owned());
    let tab = st.native_tab_of("ses_old_gone").unwrap_or_else(|| panic!("not opened: {why:?}"));
    let (id, native) = (tab.id, tab.native.clone().unwrap());
    assert_eq!((native.endpoint.as_str(), native.model.as_str()), (gateway.as_str(), "gpt-6-luna"));
    st.close_tab_now(id);

    // The chat's own model stays offered where it is listed, a floating alias too.
    let mut other = st.config.native_agent.endpoints[0].clone();
    other.name.clone_from(&second);
    other.base_url = "http://localhost:10".into();
    st.config.native_agent.endpoints.push(other);
    let offered = ask(&mut st, "ses_old_alias", "opus");
    assert_eq!(offered, [format!("{gateway} · opus · Claude"), format!("{second} · opus · Claude")]);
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
    let proj_fid = config::permission_folder_key(&project);
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        folder_id: proj_fid.clone(),
        kind: config::NativeRuleKind::Command,
        pattern: "python".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    });
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        folder_id: proj_fid.clone(),
        kind: config::NativeRuleKind::McpServer,
        pattern: "tools".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: Some(v1.fingerprint()),
        disabled: false,
    });
    // Also include a legacy unbound MCP rule with fingerprint: None — must NOT authorize calls!
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.display().to_string()),
        folder_id: proj_fid,
        kind: config::NativeRuleKind::McpTool,
        pattern: "tools/run".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    });

    let id = "ses_b18_b20_ui";
    write_production_native_transcript_for(
        &roots,
        &project,
        id,
        &[("Init", "Ready")],
        "claude-sonnet-4-6",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    let file = write_production_native_transcript_for(
        &roots,
        &project,
        orig_id,
        &[("Kept prompt", "Kept reply"), ("Undone secret", "Undone reply")],
        "claude-sonnet-4-6",
        Some(&ep),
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
    st.drain_native_open_jobs();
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
            window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    });
    let idx = st.sessions.iter().position(|s| s.is_native()).unwrap();
    st.sessions[idx].model = Some("custom-128k".into());
    let native = st.sessions[idx].clone();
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
    write_production_native_transcript_for(
        &roots,
        &project,
        id,
        &[("Initial", "Done")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    let file_in_a = write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Remember A", "Reply A")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Work in A", "Done in A")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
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
    st.tabs.get_mut(tab_id).unwrap().native.as_mut().unwrap().mode = NativeMode::Edits;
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
    assert_eq!(
        restored_native.mode,
        NativeMode::Ask,
        "Blocker 10: edits grant from folder A must NOT travel into folder B on restore"
    );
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
    st.pending_native_endpoints.clear();
    st.continue_in_folder(Instant::now(), id, &dir_a);
    st.drain_native_open_jobs();
    assert!(st.native_tab_of(id).is_none(), "repointed path-case endpoint must NOT silently move");
    assert!(
        st.menu.as_ref().is_some_and(|(k, _)| *k == crate::state::MenuKind::NativeEndpoint),
        "repointed path-case endpoint on closed move must open NativeEndpoint picker"
    );
    // Picking the endpoint completes the closed move through the same worker opener (review-4 item 4)!
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    assert_eq!(st.native_open_jobs.len(), 1, "picker must resume closed move via the unified worker opener");
    st.drain_native_open_jobs();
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

    // Write a config.json (no `disabled` field at all) with mixed rules across two folders.
    let fid_a = config::permission_folder_key(&folder_a).unwrap();
    let fid_b = config::permission_folder_key(&folder_b).unwrap();
    let legacy_json = serde_json::json!({
        "nativeAgent": {
            "endpoints": [{
                "name": "GW",
                "format": "anthropic",
                "baseUrl": "http://127.0.0.1:9/v1",
                "models": [{"id": "test-model"}]
            }],
            "rules": [
                {"folder": folder_a, "folderId": fid_a, "kind": "command", "pattern": "python"},
                {"folder": folder_a, "folderId": fid_a, "kind": "command", "pattern": "python --version"},
                {"folder": folder_a, "folderId": fid_a, "kind": "command", "pattern": "cargo test"},
                {"folder": folder_a, "folderId": fid_a, "kind": "command", "pattern": "git-lfs -X fetch"},
                {"folder": folder_b, "folderId": fid_b, "kind": "command", "pattern": "bash -c"}
            ]
        }
    });
    std::fs::write(roots.config_file(), serde_json::to_string_pretty(&legacy_json).unwrap()).unwrap();

    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let id_a = "ses_cause_d_mixed_a";
    write_production_native_transcript_for(
        &roots,
        &folder_a,
        id_a,
        &[("Check", "Ok")],
        "test-model",
        Some(&st.config.native_agent.endpoints[0]),
    );
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&folder_a, id_a.into(), Some("test-model".into())).unwrap();
    st.set_native_mode(tab_id, NativeMode::Ask);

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

/// Step 2 (Blocker 1): Two competing restored native tabs needing an endpoint choice wait in
/// `pending_native_endpoints`; cancelling the first keeps its draft for the next start and
/// advances the picker to the second tab.
#[test]
fn step2_blocker1_competing_restored_tabs_wait_in_queue_and_cancel_keeps_draft() {
    let (scratch, roots, mut st) = real_app("cs-step2-b1-queue");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "QueueGW".into(),
        base_url: "http://127.0.0.1:19101".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id_a = "ses_s2_b1_alpha";
    let id_b = "ses_s2_b1_beta";
    write_production_native_transcript_for(&roots, &project, id_a, &[("Alpha", "Reply A")], "test-model", Some(&ep));
    write_production_native_transcript_for(&roots, &project, id_b, &[("Beta", "Reply B")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_a = st.open_native_session_sync(&project, id_a.into(), Some("test-model".into())).unwrap();
    let tab_b = st.open_native_session_sync(&project, id_b.into(), Some("test-model".into())).unwrap();
    st.tabs.get_mut(tab_a).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Draft Alpha");
    st.tabs.get_mut(tab_b).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Draft Beta");
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(tab_b);
    st.close_tab_now(tab_a);

    // Repoint the endpoint so BOTH restored tabs require an explicit choice.
    st.config.native_agent.endpoints[0].base_url = "http://127.0.0.1:19102".into();
    crate::resume_tabs::restore_native_rows(&mut st, &saved);
    assert_eq!(st.pending_native_endpoints.len(), 2, "both competing restored tabs must wait in the queue");
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))));
    let first_id = st.pending_native_endpoints.front().unwrap().session.clone();
    let second_id = st.pending_native_endpoints[1].session.clone();
    let (first_draft, second_draft) =
        if first_id == id_a { ("Draft Alpha", "Draft Beta") } else { ("Draft Beta", "Draft Alpha") };

    // Cancel the first picker: its tab + draft MUST be preserved for the next start, and the
    // second queued tab's picker MUST open immediately.
    st.menu = None;
    st.cancel_native_endpoint_picker();
    assert_eq!(st.pending_native_endpoints.len(), 1, "second tab remains queued after first cancel");
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "second tab picker opens immediately");
    assert!(
        st.restore.kept_native_drafts().iter().any(|(sid, d)| sid == &first_id && d.as_deref() == Some(first_draft)),
        "cancelling first restored tab must keep its entry and draft for next start: {:?}",
        st.restore.kept_native_drafts()
    );

    // Accept the second picker: second tab opens with its draft intact via the worker opener.
    st.menu = None;
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    st.drain_native_open_jobs();
    assert!(st.pending_native_endpoints.is_empty());
    let opened = st.native_tab_of(&second_id).expect("second restored tab opened after choosing endpoint");
    assert_eq!(
        opened.opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some(second_draft.to_owned()),
        "second restored tab must preserve its draft"
    );
    let opened_id = opened.id;
    st.close_tab_now(opened_id);
}

/// Step 2 (Blocker 2): Unreadable/corrupt history is refused (never guessed), legacy history
/// without fingerprint asks even with one endpoint, `key_env` changes invalidate the fingerprint,
/// and the recorded model in history wins over a stale caller model hint.
#[test]
fn step2_blocker2_unreadable_legacy_key_env_and_recorded_model_wins() {
    let (scratch, roots, mut st) = real_app("cs-step2-b2-strict");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "StrictGW".into(),
        base_url: "http://127.0.0.1:19201".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![
            config::NativeModel { id: "model-recorded".into(), ..Default::default() },
            config::NativeModel { id: "model-stale".into(), ..Default::default() },
        ],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    // 1. Corrupt/unreadable file is REFUSED (no tab, no endpoint picker).
    let id_corrupt = "ses_s2_b2_corrupt";
    let corrupt_file = config::native_history(&roots, &project, id_corrupt);
    std::fs::create_dir_all(corrupt_file.parent().unwrap()).unwrap();
    std::fs::write(&corrupt_file, "{{{not-valid-jsonl\n").unwrap();
    assert!(st.open_native_session_sync(&project, id_corrupt.into(), None).is_err());
    assert!(st.tabs.list.is_empty());
    assert!(st.menu.is_none(), "corrupt history must be refused, not offered an endpoint picker");

    // 2. Legacy history with conversation records and NO endpoint fingerprint asks EVEN WITH 1 endpoint!
    let id_legacy = "ses_s2_b2_legacy_single";
    write_production_native_transcript(&roots, &project, id_legacy, &[("Hi", "Hello")], "model-recorded");
    assert!(st.open_native_session_sync(&project, id_legacy.into(), None).is_err());
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "legacy history must ask");
    st.menu = None;
    st.pending_native_endpoints.clear();

    // 3. Recorded history model wins over stale caller `model_hint`, AND `key_env` change asks!
    let id_rec = "ses_s2_b2_recorded";
    write_production_native_transcript_for(
        &roots,
        &project,
        id_rec,
        &[("Turn 1", "Reply 1")],
        "model-recorded",
        Some(&ep),
    );
    let tab = st.open_native_session_sync(&project, id_rec.into(), Some("model-stale".into())).unwrap();
    assert_eq!(
        st.tabs.get(tab).unwrap().native.as_ref().unwrap().model,
        "model-recorded",
        "recorded history model must win over stale caller model_hint"
    );
    st.close_tab_now(tab);

    // Changing `key_env` changes `identity_fingerprint()` so reopening MUST ask.
    let fp_before = st.config.native_agent.endpoints[0].identity_fingerprint();
    st.config.native_agent.endpoints[0].key_env = Some("ALT_API_KEY".into());
    assert_ne!(fp_before, st.config.native_agent.endpoints[0].identity_fingerprint());
    assert!(st.open_native_session_sync(&project, id_rec.into(), None).is_err());
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "key_env change must ask");
    st.menu = None;
    st.pending_native_endpoints.clear();
}

/// Step 2 (Blocker 3): Restoring a saved native tab whose history file was deleted NEVER recreates
/// a blank file under the old id, keeps its draft in recovery, and notifies the user. Only a
/// demonstrably unwritten tab (`hasHistory: false`) may create fresh.
#[test]
fn step2_blocker3_deleted_saved_tab_never_recreates_blank_history_and_keeps_draft() {
    let (scratch, roots, mut st) = real_app("cs-step2-b3-deleted");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "DelGW".into(),
        base_url: "http://127.0.0.1:19301".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_s2_b3_deleted";
    let file = write_production_native_transcript_for(
        &roots,
        &project,
        id,
        &[("Real turn", "Reply")],
        "test-model",
        Some(&ep),
    );
    rescan(&mut st);

    let tab = st.open_native_session_sync(&project, id.into(), Some("test-model".into())).unwrap();
    st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Unsent draft before delete");
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    assert!(saved.contains("\"hasHistory\":true"), "saved tab must record hasHistory: true: {saved}");
    st.close_tab_now(tab);

    // Delete the history file from disk (simulating deletion in another window), then restore!
    std::fs::remove_file(&file).unwrap();
    crate::resume_tabs::restore_native_rows(&mut st, &saved);
    assert!(st.tabs.list.is_empty(), "deleted session must NOT open a blank replacement tab");
    assert!(!file.exists(), "deleted session history file must NEVER be recreated");
    assert!(
        st.restore
            .kept_native_drafts()
            .iter()
            .any(|(sid, d)| sid == id && d.as_deref() == Some("Unsent draft before delete")),
        "deleted session draft must be kept in restore recovery: {:?}",
        st.restore.kept_native_drafts()
    );

    // Legacy saved tab snapshot (no `hasHistory` / `historyFile` fields) with missing file ALSO refuses!
    st.restore.clear_kept_and_deferred();
    let mut legacy_rows: serde_json::Value = serde_json::from_str(&saved).unwrap();
    let row = legacy_rows[0].as_object_mut().unwrap();
    row.remove("hasHistory");
    row.remove("historyFile");
    row.insert("session".into(), serde_json::json!("ses_s2_b3_legacy_missing"));
    row.insert("draft".into(), serde_json::json!("Legacy draft"));
    let legacy_saved = legacy_rows.to_string();
    let legacy_file = config::native_history(&roots, &project, "ses_s2_b3_legacy_missing");
    crate::resume_tabs::restore_native_rows(&mut st, &legacy_saved);
    assert!(st.tabs.list.is_empty());
    assert!(!legacy_file.exists(), "legacy snapshot with missing history must NOT create a blank file");
    assert!(
        st.restore
            .kept_native_drafts()
            .iter()
            .any(|(sid, d)| sid == "ses_s2_b3_legacy_missing" && d.as_deref() == Some("Legacy draft")),
        "legacy snapshot draft must be preserved in recovery: {:?}",
        st.restore.kept_native_drafts()
    );

    // Genuinely unwritten new native tab (`hasHistory: false` written by production `saved_text`)
    // restores cleanly with its draft!
    st.restore.clear_kept_and_deferred();
    let fresh_tab = st.open_native_agent_tab(&project, None, None).unwrap();
    let fresh_id = st.tabs.get(fresh_tab).unwrap().native.as_ref().unwrap().session.clone();
    st.tabs.get_mut(fresh_tab).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Brand new unsent draft");
    // The session opens on a worker. Closed before it is there, no close is registered for the
    // restore to wait for, and the restore can meet the lock without a history file.
    let deadline = Instant::now() + Duration::from_secs(60);
    while st.native_session(fresh_tab).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(st.native_session(fresh_tab).is_some(), "the new tab's session opened");
    let unwritten_saved = crate::resume_tabs::saved_text(&st.tabs);
    assert!(
        unwritten_saved.contains("\"hasHistory\":false"),
        "new unsent tab writes hasHistory:false: {unwritten_saved}"
    );
    st.close_tab_now(fresh_tab);
    crate::resume_tabs::restore_native_rows(&mut st, &unwritten_saved);
    let new_tab = st.native_tab_of(&fresh_id).expect("unwritten draft tab restores cleanly");
    assert_eq!(
        new_tab.opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some("Brand new unsent draft".to_owned())
    );
    let new_tab_id = new_tab.id;
    st.close_tab_now(new_tab_id);
}

/// Step 2 (Blocker 4): A restored moved native session whose `native_origin` mark is gone uses
/// its live session's `History::path()` for handover/summary/transcript lookup without ever
/// reconstructing a nonexistent path in the moved folder.
#[test]
fn step2_blocker4_restored_moved_session_uses_live_history_path_without_native_origin() {
    let (scratch, roots, mut st) = real_app("cs-step2-b4-live-path");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let ep = config::Endpoint {
        name: "PathGW".into(),
        base_url: "http://127.0.0.1:19401".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_s2_b4_moved";
    let file_in_a = write_production_native_transcript_for(
        &roots,
        &dir_a,
        id,
        &[("Context in A", "Reply A")],
        "test-model",
        Some(&ep),
    );
    let bogus_in_b = config::native_history(&roots, &dir_b, id);
    // Simulate missing `native_origin` mark (e.g. restored from Recycle Bin) with folder = dir_b.
    st.marks.set_folder(id, &file_in_a, &dir_b);
    st.marks.save(&roots).unwrap();
    assert_eq!(st.marks.native_origin(id), None);
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_b, id.into(), Some("test-model".into())).unwrap();
    assert_eq!(st.native_transcript(id).as_deref(), Some(file_in_a.as_path()));
    let (prepared, _, _) = st.prepare_native_handover_source(id, Some(tab_id), None).unwrap();
    assert_eq!(prepared.file, file_in_a, "handover source must use live History::path()");
    assert_eq!(prepared.cwd, dir_b, "handover source must use moved effective folder B");
    assert!(!bogus_in_b.exists(), "must never reconstruct or create a file in folder B");
    st.close_tab_now(tab_id);
}

/// Step 2 (L11): Opening a 40 MB real native history runs off the window thread: `open_native_session`
/// returns immediately with a responsive "Opening" tab and completes when the worker finishes.
#[test]
fn step2_l11_opening_40mb_native_history_does_not_hold_window_thread() {
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Prompt, Secret, Session};

    let (scratch, roots, mut st) = real_app("cs-step2-l11-40mb");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "BigGW".into(),
        base_url: "http://127.0.0.1:19501".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let id = "ses_s2_l11_40mb";
    let file = config::native_history(&roots, &project, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(&["Ack 1"], &[], Tokens::default()),
        fake::anthropic_turn(&["Ack 2"], &[], Tokens::default()),
    ]);
    let mut cfg = Config::new(Format::Anthropic, format!("{}/v1", fake.url), Secret::new("k"), "test-model");
    cfg.cwd = project.clone();
    cfg.claude_home = None;
    cfg.endpoint_name = Some(ep.name.clone());
    cfg.endpoint_id = Some(ep.identity_fingerprint());
    let session = Session::open_file(id, cfg, &file, Arc::new(|| {})).unwrap();
    // Write 2 real production turns with 21 MB prompts each -> >42 MB JSONL on disk.
    let big_chunk = "A".repeat(21 * 1024 * 1024);
    for _ in 0..2 {
        let _ = session.send(Prompt::from(big_chunk.clone()));
        let deadline = Instant::now() + Duration::from_secs(30);
        while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
            assert!(Instant::now() < deadline, "40 MB production turn timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    session.flush_results().unwrap();
    drop(session);
    drop(big_chunk);
    let len = std::fs::metadata(&file).unwrap().len();
    assert!(len >= 40 * 1024 * 1024, "expected >= 40 MB real production history, got {len}");

    // Opening MUST return promptly on the window thread without reading the 40 MB file synchronously!
    let t0 = Instant::now();
    let tab_id = st.open_native_session(&project, id.into(), None).unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "opening a 40 MB history must not hold the window thread (took {elapsed:?})"
    );
    assert_eq!(st.native_open_jobs.len(), 1, "open work must run in native_open_jobs worker");
    let pane = st.tabs.get(tab_id).and_then(|t| t.opencode_chat.as_ref()).expect("Opening tab present");
    assert_eq!(pane.attention_status().map(|s| &s.link), Some(&crate::opencode_chat::types::LinkState::Connecting));

    // Worker completes and installs the live session cleanly.
    // A debug build on a loaded machine can read 40 MB for longer than one drain waits.
    let deadline = Instant::now() + Duration::from_secs(120);
    while !st.native_open_jobs.is_empty() && Instant::now() < deadline {
        st.drain_native_open_jobs();
    }
    assert!(st.native_open_jobs.is_empty());
    assert!(st.native_session(tab_id).is_some(), "40 MB history loaded into live session");
    st.close_tab_now(tab_id);
}

/// Helper subprocess entry point for `step3_two_process_lock_blocks_closed_native_move`:
/// acquires a real OS exclusive lock on `CS_TEST_LOCK_FILE`, signals `CS_TEST_LOCK_READY`, and
/// holds the lock until stdin closes.
#[test]
#[ignore]
fn step3_child_hold_native_lock() {
    use std::io::Read as _;
    let Ok(target) = std::env::var("CS_TEST_LOCK_FILE") else { return };
    let Ok(ready) = std::env::var("CS_TEST_LOCK_READY") else { return };
    let _lock = claude_switch_agent::history::LockedWriter::acquire_strict(Path::new(&target))
        .expect("child process acquires exclusive OS lock");
    std::fs::write(&ready, "LOCKED").unwrap();
    let mut buf = [0u8; 16];
    let _ = std::io::stdin().read(&mut buf);
}

/// Step 3 (Blocker 6): Two real OS processes competing for the native writer lock — while a child
/// process holds the exclusive OS lock, closed-session Move refuses without changing marks or
/// opening a tab; once the child process releases the lock, Move succeeds.
#[test]
fn step3_two_process_lock_blocks_closed_native_move() {
    use std::process::{Command, Stdio};

    let (scratch, roots, mut st) = real_app("cs-step3-two-proc-lock");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let ep = config::Endpoint {
        name: "LockGW".into(),
        base_url: "http://127.0.0.1:19601".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_s3_two_proc";
    let file =
        write_production_native_transcript_for(&roots, &dir_a, id, &[("In A", "Reply A")], "test-model", Some(&ep));
    rescan(&mut st);

    let ready = scratch.join("child-locked.flag");
    let exe = std::env::current_exe().expect("test binary path");
    let mut child = Command::new(&exe)
        .args(["--ignored", "--exact", "native_parity_tests::step3_child_hold_native_lock", "--nocapture"])
        .env("CS_TEST_LOCK_FILE", &file)
        .env("CS_TEST_LOCK_READY", &ready)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lock-holding child process");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(ready.exists(), "child process did not signal lock acquisition in time");

    // While the second OS process holds the lock, Move MUST refuse!
    st.continue_in_folder(Instant::now(), id, &dir_b);
    st.drain_native_open_jobs();
    assert!(st.tabs.list.is_empty(), "two-process lock must refuse closed move without opening a tab");
    assert_eq!(st.marks.folder(id), None, "refused move must not write folder mark");
    assert_eq!(st.sessions[st.by_id[id]].cwd, dir_a);

    // Release lock by closing child stdin and waiting for child exit.
    drop(child.stdin.take());
    let status = child.wait().expect("wait for lock child");
    assert!(status.success(), "lock child exited abnormally: {status:?}");

    // Now Move succeeds with exclusive ownership!
    st.continue_in_folder(Instant::now(), id, &dir_b);
    st.drain_native_open_jobs();
    let moved_tab = st.native_tab_of(id).expect("move succeeds once second process exits");
    assert_eq!(moved_tab.folder.as_deref(), Some(dir_b.as_path()));
    assert_eq!(st.marks.folder(id), Some(dir_b.to_string_lossy().as_ref()));
    let moved_id = moved_tab.id;
    st.close_tab_now(moved_id);
}

/// Step 3 (Blockers 5 & 6): Moving an open native tab refuses when no real OS exclusive lock is
/// held (`drop_lock_for_test`), saves marks FIRST and restores marks + leaves the original tab
/// and live writer 100% intact if `reopen_file` fails, and succeeds via `replace_native_tab`.
#[test]
fn step3_blocker5_blocker6_open_move_requires_real_lock_and_restores_marks_on_reopen_failure() {
    use std::sync::atomic::Ordering;

    let (scratch, roots, mut st) = real_app("cs-step3-b5-b6");
    let dir_a = scratch.join("folder-a");
    let dir_b = scratch.join("folder-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let ep = config::Endpoint {
        name: "MoveGW".into(),
        base_url: "http://127.0.0.1:19602".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_s3_open_move";
    write_production_native_transcript_for(&roots, &dir_a, id, &[("Hello A", "Reply A")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&dir_a, id.into(), Some("test-model".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_meter(tab_id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Keep draft on rollback");
    let old_session = st.native_session(tab_id).expect("live session");
    assert!(old_session.has_exclusive_lock());

    // 1. Blocker 5: Simulate `reopen_file` failure AFTER mark save -> mark is restored on disk
    //    AND the old tab + draft + live exclusive writer stay 100% untouched!
    old_session.fail_reopen_for_test(true);
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    old_session.fail_reopen_for_test(false);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_a.as_path()));
    assert_eq!(st.marks.folder(id), None, "in-memory mark must be restored after reopen failure");
    assert_eq!(
        claude_switch_core::marks::Marks::load(&roots).unwrap().folder(id),
        None,
        "on-disk mark must be restored after reopen failure"
    );
    assert!(old_session.writer_status().is_ok(), "old session writer must NEVER be closed on failed move");
    assert!(old_session.has_exclusive_lock(), "old session must still hold its exclusive lock");
    assert_eq!(
        st.tabs.get(tab_id).unwrap().opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some("Keep draft on rollback".to_owned())
    );

    // 2. Blocker 6: Simulate unsupported-lock filesystem (`_lock: None` inside Writer::Active) ->
    //    `move_open_native_tab` MUST refuse BEFORE changing marks or touching the pane!
    old_session.drop_lock_for_test();
    assert!(!old_session.has_exclusive_lock());
    assert!(old_session.writer_status().is_ok(), "writer_status alone still looks Active without OS lock");
    st.move_open_native_tab(Instant::now(), tab_id, &dir_b);
    assert_eq!(st.tabs.get(tab_id).unwrap().folder.as_deref(), Some(dir_a.as_path()));
    assert_eq!(st.marks.folder(id), None, "unsupported-lock move must refuse before mutating marks");

    st.close_tab_now(tab_id);
}

/// Step 4 (Blocker 7): Replacing a directory at the same path (simulating removable-drive swap or
/// recreated project folder) invalidates saved folder rules, saved tab grants (`edits`), and
/// saved project MCP approvals because both path AND stored filesystem `folder_id` must match.
#[test]
fn step4_blocker7_replaced_directory_at_same_path_invalidates_rules_tab_grants_and_mcp() {
    use claude_switch_agent::command_safety::Shell;

    let (scratch, roots, mut st) = real_app("cs-step4-b7-replaced-dir");
    let proj = scratch.join("project");
    let proj_old = scratch.join("project-old");
    std::fs::create_dir_all(&proj).unwrap();
    let ep = config::Endpoint {
        name: "PermGW".into(),
        base_url: "http://127.0.0.1:19701".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let mcp_json = serde_json::json!({"mcpServers": {"srv": {"command": "echo", "args": ["ok"]}}});
    std::fs::write(proj.join(".mcp.json"), mcp_json.to_string()).unwrap();

    let id = "ses_s4_b7_replaced";
    write_production_native_transcript_for(&roots, &proj, id, &[("Init", "Ready")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&proj, id.into(), Some("test-model".into())).unwrap();
    let old_fid = config::permission_folder_key(&proj).expect("original folder_id");

    // Grant: (1) AllTools, (2) Command `cargo test`, (3) project MCP `srv`, (4) tab `edits = true`.
    st.toggle_native_all_tools(tab_id);
    st.native_meter(tab_id).unwrap().always.lock().unwrap().push((
        config::NativeRuleKind::Command,
        vec![("cargo test".into(), config::NativeCommandMatch::Prefix)],
        None,
    ));
    st.check_native_points(Instant::now());
    let (_, waiting) = st.config.native_agent.mcp_for(&proj);
    assert_eq!(waiting.len(), 1);
    let fp = waiting[0].fingerprint();
    assert!(st.config.native_agent.allow_mcp(&proj, "srv", &fp));
    st.tabs.get_mut(tab_id).unwrap().native.as_mut().unwrap().mode = NativeMode::Edits;
    let saved_tabs = crate::resume_tabs::saved_text(&st.tabs);
    assert!(saved_tabs.contains("\"folderId\""), "saved tab must persist folderId: {saved_tabs}");
    st.close_tab_now(tab_id);

    // Sanity: before replacement, all grants hold in `proj`.
    assert!(st.config.native_agent.rules.iter().all(|r| r.holds_in(&proj)));
    assert_eq!(st.config.native_agent.mcp_for(&proj).0.len(), 1);

    // Replace `proj` with a brand-new directory at the EXACT same path!
    // Keeping `proj-old` alive guarantees a distinct OS directory identity on every filesystem.
    std::fs::rename(&proj, &proj_old).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join(".mcp.json"), mcp_json.to_string()).unwrap();
    let new_fid = config::permission_folder_key(&proj).expect("new folder_id");
    assert_ne!(old_fid, new_fid, "replaced directory must have a distinct filesystem identity");

    // 1. Saved rules MUST NOT hold in the replaced directory!
    assert!(
        st.config.native_agent.rules.iter().all(|r| !r.holds_in(&proj)),
        "old folder rules must NOT follow a reused path onto a replaced directory"
    );
    // 2. Project MCP approval MUST NOT hold in the replaced directory!
    let (run_after, waiting_after) = st.config.native_agent.mcp_for(&proj);
    assert!(run_after.is_empty(), "old project MCP approval must NOT auto-start on a replaced directory");
    assert_eq!(waiting_after.len(), 1);

    // 3. Restoring the saved tab MUST drop `edits = true` because `folderId` no longer matches!
    crate::resume_tabs::restore_native_rows(&mut st, &saved_tabs);
    let restored = st.native_tab_of(id).expect("tab restored");
    assert_eq!(
        restored.native.as_ref().unwrap().mode,
        NativeMode::Ask,
        "saved tab edits grant must NOT follow reused path"
    );
    let rules = st.native_rules(&proj, restored.native.as_ref().unwrap());
    assert!(!rules.all_tools);
    assert!(!rules.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test --lib"})));
    let restored_id = restored.id;
    st.close_tab_now(restored_id);
}

/// Step 4 (Blocker 7): Older saved rules without `folderId` do NOT auto-apply; once re-approved
/// on that folder they are upgraded and persisted with `folderId`, and then apply cleanly.
#[test]
fn step4_blocker7_legacy_rule_without_folder_id_asks_once_and_stores_identity_on_reapproval() {
    use claude_switch_agent::command_safety::Shell;

    let (scratch, roots, mut st) = real_app("cs-step4-b7-legacy");
    let proj = scratch.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let ep = config::Endpoint {
        name: "LegGW".into(),
        base_url: "http://127.0.0.1:19702".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    // Legacy rule from an older build: `folder_id: None`.
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(proj.display().to_string()),
        folder_id: None,
        kind: config::NativeRuleKind::Command,
        pattern: "cargo test".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    });
    let id = "ses_s4_b7_legacy";
    write_production_native_transcript_for(&roots, &proj, id, &[("Hi", "Hello")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&proj, id.into(), Some("test-model".into())).unwrap();
    st.set_native_mode(tab_id, NativeMode::Ask);
    let native = st.tabs.get(tab_id).unwrap().native.clone().unwrap();
    let before = st.native_rules(&proj, &native);
    assert!(
        !before.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test --lib"})),
        "legacy rule without folderId must NOT silently authorize before reconfirmation"
    );

    // User approves "Always" once -> upgrades legacy rule in place with `folder_id`!
    st.native_meter(tab_id).unwrap().always.lock().unwrap().push((
        config::NativeRuleKind::Command,
        vec![("cargo test".into(), config::NativeCommandMatch::Prefix)],
        None,
    ));
    st.check_native_points(Instant::now());
    assert_eq!(st.config.native_agent.rules.len(), 1, "legacy rule upgraded without duplicating");
    assert_eq!(st.config.native_agent.rules[0].folder_id, config::permission_folder_key(&proj));
    let after = st.native_rules(&proj, &native);
    assert!(after.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test --lib"})));
    st.close_tab_now(tab_id);
}

/// Step 4 (Blocker 7): When filesystem folder identity is unavailable, persistent grants are
/// refused with a clear explanation, no zombie rule is added to Settings, and a session-only grant
/// works for the current tab.
#[test]
fn step4_blocker7_unavailable_folder_identity_allows_session_only_with_explanation_and_no_zombie_rule() {
    let (scratch, roots, mut st) = real_app("cs-step4-b7-noid");
    let proj = scratch.join("ephemeral-proj");
    std::fs::create_dir_all(&proj).unwrap();
    let ep = config::Endpoint {
        name: "NoIdGW".into(),
        base_url: "http://127.0.0.1:19703".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_s4_b7_noid";
    write_production_native_transcript_for(&roots, &proj, id, &[("Hi", "Hello")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&proj, id.into(), Some("test-model".into())).unwrap();
    // Make folder identity unavailable (missing folder) while the tab is open.
    std::fs::remove_dir_all(&proj).unwrap();
    assert_eq!(config::permission_folder_key(&proj), None);

    // 1. Toggling All tools grants ONLY for this session, appends NO zombie rule, and explains why!
    st.info = None;
    st.toggle_native_all_tools(tab_id);
    assert!(st.config.native_agent.rules.is_empty(), "must NOT append a zombie persistent rule without folder_id");
    assert!(
        st.native_live_rules(tab_id).unwrap().read().unwrap().all_tools,
        "session-only grant must work for this tab"
    );
    assert!(
        st.info.as_ref().is_some_and(|i| i.title().contains("this session only") && i.message().contains("identity")),
        "must explain why only a session grant was allowed: {:?}",
        st.info
    );
    // Toggling again turns the session-only grant back off cleanly.
    st.toggle_native_all_tools(tab_id);
    assert!(!st.native_live_rules(tab_id).unwrap().read().unwrap().all_tools);

    // 2. "Always" from the agent thread also stays session-only without persisting to Settings!
    st.info = None;
    st.native_meter(tab_id).unwrap().always.lock().unwrap().push((
        config::NativeRuleKind::Command,
        vec![("cargo test".into(), config::NativeCommandMatch::Prefix)],
        None,
    ));
    st.check_native_points(Instant::now());
    assert!(st.config.native_agent.rules.is_empty(), "Always without folder_id must NOT save to Settings");
    assert!(
        st.info.as_ref().is_some_and(|i| i.title().contains("this session only")),
        "Always without folder_id must notify user: {:?}",
        st.info
    );
    st.close_tab_now(tab_id);
}

/// Step 4 (Match kind stored, never guessed): Exact commands approved by the user are persisted
/// with `match: "exact"` and matched verbatim without guessing from spelling; unparseable legacy
/// rules are rejected as uncertain rather than whitespace-split.
#[test]
fn step4_exact_command_match_kind_stored_and_honored_without_guessing() {
    use claude_switch_agent::command_safety::Shell;
    use claude_switch_agent::rules::{Rules, is_uncertain_rule_with_kind};
    use claude_switch_core::config::{NativeAgent, NativeCommandMatch, NativeRule, NativeRuleKind};

    let scratch = crate::testing::Scratch::created("cs-step4-exact-match");
    let proj = scratch.join("proj");
    std::fs::create_dir_all(&proj).unwrap();

    // 1. `would_save_with_kind` explicitly tags unknown 1-word tools and full commands as `Exact`,
    //    and known safe prefixes (`cargo test`) as `Prefix`.
    assert_eq!(
        Rules::default().would_save_with_kind(
            &proj,
            Shell::Bash,
            "Bash",
            &serde_json::json!({"command": "my-custom-tool"})
        ),
        vec![("my-custom-tool".into(), NativeCommandMatch::Exact)]
    );
    assert_eq!(
        Rules::default().would_save_with_kind(
            &proj,
            Shell::Bash,
            "Bash",
            &serde_json::json!({"command": "my-custom-tool --status"})
        ),
        vec![("my-custom-tool --status".into(), NativeCommandMatch::Exact)]
    );
    assert_eq!(
        Rules::default().would_save_with_kind(
            &proj,
            Shell::Bash,
            "Bash",
            &serde_json::json!({"command": "cargo test --lib"})
        ),
        vec![("cargo test".into(), NativeCommandMatch::Prefix)]
    );

    // 2. Round-trip `"match": "exact"` through real `config::save` -> `config::load`,
    //    including a command (`cargo test`) whose spelling WOULD look like a prefix if guessed!
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let fid = config::permission_folder_key(&proj);
    let mut cfg = config::load(&roots);
    cfg.native_agent = NativeAgent {
        rules: vec![
            NativeRule {
                folder: Some(proj.display().to_string()),
                folder_id: fid.clone(),
                kind: NativeRuleKind::Command,
                pattern: "my-custom-tool".into(),
                match_kind: NativeCommandMatch::Exact,
                fingerprint: None,
                disabled: false,
            },
            NativeRule {
                folder: Some(proj.display().to_string()),
                folder_id: fid,
                kind: NativeRuleKind::Command,
                pattern: "cargo test".into(),
                match_kind: NativeCommandMatch::Exact,
                fingerprint: None,
                disabled: false,
            },
        ],
        ..Default::default()
    };
    config::save(&roots, &cfg).unwrap();
    let raw_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(roots.config_file()).unwrap()).unwrap();
    assert_eq!(raw_json["nativeAgent"]["rules"][0]["match"], "exact");
    assert_eq!(raw_json["nativeAgent"]["rules"][1]["match"], "exact");
    let reloaded = config::load(&roots).native_agent;
    assert_eq!(reloaded.rules, cfg.native_agent.rules);

    let (cmds, paths) = reloaded.rules_for(&proj);
    let (rules, uncertain) = Rules::new_checked_with_kind(&cmds, &paths, false);
    assert!(uncertain.is_empty());
    assert!(rules.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "my-custom-tool"})));
    assert!(
        !rules.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "my-custom-tool --extra"})),
        "Exact rule must reject extra arguments"
    );
    assert!(rules.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test"})));
    assert!(
        !rules.allows(&proj, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo test --lib"})),
        "Exact `cargo test` must NOT widen into a prefix match from its spelling"
    );

    // 3. Unparseable quoting is NEVER whitespace-split; it is rejected as uncertain!
    assert!(is_uncertain_rule_with_kind("cargo 'unterminated", NativeCommandMatch::Prefix));
    assert!(is_uncertain_rule_with_kind("cargo 'unterminated", NativeCommandMatch::Exact));
}

/// Review-4 B1: A session reopened by the worker shares its own `LiveRules` with `Live` (never a
/// second detached copy), applies current Settings on publish, revoking "Allow all tools" makes
/// the next tool call ask, and re-granting releases the waiting permission question automatically!
#[test]
fn r4_b1_worker_reopened_session_shares_rules_revokes_grant_and_releases_waiting_ask() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};

    let (scratch, roots, mut st) = real_app("cs-r4-b1-shared-rules");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let fake = FakeModel::start(vec![
        fake::anthropic_turn(
            &["Writing a file."],
            &[Call("call_w1", "Write", serde_json::json!({"file_path": "b1-check.txt", "content": "ok"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Wrote b1-check.txt."], &[], Tokens::default()),
    ]);
    let ep = config::Endpoint {
        name: "B1GW".into(),
        base_url: format!("{}/v1", fake.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let id = "ses_r4_b1_reopen";
    write_production_native_transcript_for(&roots, &project, id, &[("Setup", "Ready")], "test-model", Some(&ep));
    rescan(&mut st);

    // 1. Grant "Allow all tools" for this folder in Settings BEFORE reopening.
    let folder_id = config::permission_folder_key(&project).expect("folder identity");
    st.config.native_agent.rules.push(config::NativeRule {
        folder: Some(project.to_string_lossy().into_owned()),
        folder_id: Some(folder_id),
        kind: config::NativeRuleKind::AllTools,
        pattern: "*".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    });

    // 2. Reopen through the real worker path (`open_native_session_sync` -> `start_native_open_job`).
    let tab_id = st.open_native_session_sync(&project, id.into(), Some("test-model".into())).unwrap();
    st.set_native_mode(tab_id, NativeMode::Ask);
    let session = st.native_session(tab_id).expect("live session");
    assert!(
        Arc::ptr_eq(&st.native_live_rules(tab_id).unwrap(), session.rules()),
        "Live and Session MUST share the exact same Arc<LiveRules>"
    );
    assert!(session.rules().read().unwrap().all_tools, "grant from Settings must be active on reopen");

    // 3. Revoke "Allow all tools" while the reopened tab is open.
    st.toggle_native_all_tools(tab_id);
    assert!(
        !session.rules().read().unwrap().all_tools,
        "revoking Allow all tools must immediately update the reopened session's own LiveRules"
    );

    // 4. Send a prompt whose model reply invokes `Write`: because the grant was revoked, it MUST ask!
    let _ = session.send(claude_switch_agent::Prompt::from("Create b1-check.txt"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session.is_asking() && Instant::now() < deadline {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(session.is_asking(), "next tool call MUST ask for permission after revoking Allow all tools");
    assert!(!project.join("b1-check.txt").exists(), "file must not be written before permission is granted");

    // 5. Re-granting "Allow all tools" MUST release the waiting permission question automatically!
    st.toggle_native_all_tools(tab_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while (!project.join("b1-check.txt").exists() || session.is_running() || session.is_asking())
        && Instant::now() < deadline
    {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        project.join("b1-check.txt").is_file(),
        "new grant must release the waiting question and allow the tool call to complete"
    );
    assert!(!session.is_asking() && !session.is_running());
    st.close_tab_now(tab_id);
}

/// Review-4 B2: End-to-end Claude-to-Claude handover into a new tab with "Delete original"
/// keeps the original transcript if the successor is deleted before the original's tab closes,
/// and recycles the original when the successor stays intact and delivered.
#[test]
fn r4_b2_claude_new_tab_handover_keeps_original_when_successor_deleted_before_close() {
    let (scratch, roots, mut st) = real_app("cs-r4-b2-claude-handover");
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    st.source = Source::Real(roots.clone());
    st.recycle = bin.clone();

    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let claude_proj = roots.primary_cli_dir().join("projects").join("proj-b2");
    std::fs::create_dir_all(&claude_proj).unwrap();

    let orig_id = "11111111-1111-4111-8111-111111111111";
    let succ_id = "22222222-2222-4222-8222-222222222222";
    let orig_file = claude_proj.join(format!("{orig_id}.jsonl"));
    let succ_file = claude_proj.join(format!("{succ_id}.jsonl"));
    let prompt = "## Goal\n\nContinue B2 verification cleanly.";
    let write_claude = |path: &Path, sid: &str, user_text: &str, reply: &str| {
        let content = format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": sid,
                "cwd": project.to_string_lossy(),
                "timestamp": "2026-12-21T09:00:00Z",
                "message": {"role": "user", "content": user_text}
            }),
            serde_json::json!({
                "type": "assistant",
                "sessionId": sid,
                "cwd": project.to_string_lossy(),
                "timestamp": "2026-12-21T09:00:05Z",
                "message": {
                    "role": "assistant",
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": reply}]
                }
            }),
        );
        std::fs::write(path, content).unwrap();
    };
    let rescan_with_running = |st: &mut AppState, running: &[&str]| {
        let mut scan = st.source.scan(&st.config, &mut ScanCache::default());
        for (idx, &sid) in running.iter().enumerate() {
            scan.running.push(claude_switch_core::Running {
                session_id: sid.into(),
                pid: 900_000 + idx as u32,
                app: claude_switch_core::App::Cli,
                account: "main".into(),
                cwd: project.clone(),
                version: None,
            });
        }
        st.apply_scan(scan);
    };
    write_claude(&orig_file, orig_id, "Original question", "Original answer");
    rescan_with_running(&mut st, &[orig_id]);
    assert!(st.by_id.contains_key(orig_id), "original Claude session must be scanned");

    let orig_stamp = crate::auto_handover::stamp(&orig_file).unwrap();
    let orig_len = std::fs::metadata(&orig_file).unwrap().len();
    let coverage = claude_switch_core::handed_over::Coverage::capture(&orig_file, orig_len, succ_id, false)
        .unwrap()
        .for_prompt(prompt);

    // Original tab is currently open/running when the new-tab handover launches, and marks
    // record the handedOverTo link just as `open_handover` does.
    assert!(st.marks.set_handed_over_to(orig_id, succ_id));
    st.marks.save(&roots).unwrap();
    st.compact.launched.insert(
        succ_id.into(),
        crate::compact_open::LaunchFollow {
            tab: 99,
            parent: orig_id.into(),
            file: succ_file.clone(),
            saved: None,
            goal: claude_switch_core::goal::Handover::new(prompt, prompt.to_owned()),
            coverage: Some(coverage),
            delete: Some(("Original".into(), orig_stamp)),
            earlier: None,
            earlier_coverage: None,
        },
    );

    // Successor arrives and answers -> apply_scan -> finish_launched_handovers records LeftDelete
    // with proof, waiting because the original is still running.
    write_claude(&succ_file, succ_id, prompt, "Continuing from handover.");
    rescan_with_running(&mut st, &[orig_id]);
    assert!(st.by_id.contains_key(succ_id), "successor Claude session must be scanned");
    assert_eq!(st.compact.left_deletes.len(), 1, "original must wait in left_deletes while open");
    assert!(orig_file.is_file(), "original stays while its tab is open");

    // Delete the successor BEFORE the original's tab closes!
    std::fs::remove_file(&succ_file).unwrap();
    rescan_with_running(&mut st, &[orig_id]);

    // Now the original's tab closes and deferred deletion runs: MUST REFUSE to delete original!
    rescan_with_running(&mut st, &[]);
    st.delete_left_originals();
    drain_deletes(&mut st);
    assert!(
        orig_file.is_file(),
        "original MUST stay on disk when successor was deleted before original tab closed (B2)"
    );
    assert!(bin.moved().is_empty(), "original MUST NOT be recycled when successor is gone");

    // Sanity check: when a successor stays intact and answered, closing the original tab recycles it.
    let orig2_id = "33333333-3333-4333-8333-333333333333";
    let succ2_id = "44444444-4444-4444-8444-444444444444";
    let orig2_file = claude_proj.join(format!("{orig2_id}.jsonl"));
    let succ2_file = claude_proj.join(format!("{succ2_id}.jsonl"));
    write_claude(&orig2_file, orig2_id, "Second original", "Second answer");
    rescan_with_running(&mut st, &[orig2_id]);
    let orig2_stamp = crate::auto_handover::stamp(&orig2_file).unwrap();
    let orig2_len = std::fs::metadata(&orig2_file).unwrap().len();
    let cov2 = claude_switch_core::handed_over::Coverage::capture(&orig2_file, orig2_len, succ2_id, false)
        .unwrap()
        .for_prompt(prompt);
    assert!(st.marks.set_handed_over_to(orig2_id, succ2_id));
    st.marks.save(&roots).unwrap();
    st.compact.launched.insert(
        succ2_id.into(),
        crate::compact_open::LaunchFollow {
            tab: 100,
            parent: orig2_id.into(),
            file: succ2_file.clone(),
            saved: None,
            goal: claude_switch_core::goal::Handover::new(prompt, prompt.to_owned()),
            coverage: Some(cov2),
            delete: Some(("Original 2".into(), orig2_stamp)),
            earlier: None,
            earlier_coverage: None,
        },
    );
    write_claude(&succ2_file, succ2_id, prompt, "Continuing second handover.");
    rescan_with_running(&mut st, &[orig2_id]);
    assert_eq!(st.compact.left_deletes.len(), 1);
    rescan_with_running(&mut st, &[]);
    st.delete_left_originals();
    drain_deletes(&mut st);
    assert!(!orig2_file.exists(), "intact delivered successor allows original to be recycled once closed");
    assert_eq!(bin.moved().len(), 1);
}

/// Review-4 B3 & Item 6: Everything typed or attached while "Opening" is shown survives every
/// outcome (ready, endpoint question, refusal, cancel), an intentionally emptied draft stays
/// empty, and the endpoint question names both the session title and folder.
#[test]
fn r4_b3_and_item6_opening_draft_survives_all_outcomes_clear_stays_empty_and_picker_names_title_folder() {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};

    let (scratch, roots, mut st) = real_app("cs-r4-b3-opening-draft");
    let project = scratch.join("alpha-workspace");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "AlphaGW".into(),
        base_url: "http://127.0.0.1:19801".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "BetaGW".into(),
        base_url: "http://127.0.0.1:19802".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep1.clone());
    st.config.native_agent.endpoints.push(ep2.clone());

    // 1. Ambiguous legacy session with a custom title: type & attach a large paste while "Opening",
    //    hit AskEndpoint -> verify Item 6 header names title AND folder -> pick endpoint -> text
    //    and paste survive into the opened tab!
    let id_ask = "ses_r4_b3_ask";
    let file_ask = write_production_native_transcript(&roots, &project, id_ask, &[("Init", "Ok")], "shared-model");
    st.marks.rename(id_ask, &file_ask, "Release Checklist");
    st.marks.save(&roots).unwrap();
    rescan(&mut st);

    let placeholder_id = st
        .start_native_open_job(
            id_ask.into(),
            &project,
            Some(file_ask.clone()),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            None,
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    // User types + attaches a long paste while the tab is still in "Opening" state.
    {
        let pane = st.tabs.get_mut(placeholder_id).unwrap().opencode_chat.as_mut().unwrap();
        let now = Instant::now();
        pane.text(now, "Typed while opening ");
        let long_paste = "line\n".repeat(12);
        pane.paste(now, &long_paste, None);
    }
    st.drain_native_open_jobs();
    let Some((MenuKind::NativeEndpoint, menu)) = &st.menu else {
        panic!("expected NativeEndpoint picker");
    };
    let header = menu.items.first().map(|i| i.label.as_str()).unwrap_or_default();
    assert!(
        header.contains("Release Checklist") && header.contains("alpha-workspace"),
        "Item 6: endpoint picker header must name both session title and folder, got: {header:?}"
    );
    st.menu = None;
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    st.drain_native_open_jobs();
    let opened = st.native_tab_of(id_ask).expect("opened after endpoint choice");
    let final_draft =
        opened.opencode_chat.as_ref().and_then(|p| p.draft()).expect("draft survived AskEndpoint -> Ready");
    assert!(
        final_draft.prompt.full.contains("Typed while opening") && final_draft.prompt.full.contains("line\nline"),
        "typed text and pasted block must survive AskEndpoint -> Ready, got: {:?}",
        final_draft.prompt.full
    );
    let opened_id = opened.id;
    st.close_tab_now(opened_id);

    // 2. Type while "Opening" -> AskEndpoint -> Cancel -> typed text survives in kept_native_drafts!
    let placeholder_cancel = st
        .start_native_open_job(
            id_ask.into(),
            &project,
            Some(file_ask.clone()),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            None,
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    st.tabs.get_mut(placeholder_cancel).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Keep on cancel");
    st.drain_native_open_jobs();
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))));
    st.menu = None;
    st.cancel_native_endpoint_picker();
    assert!(
        st.restore.kept_native_drafts().iter().any(|(sid, d)| sid == id_ask && d.as_deref() == Some("Keep on cancel")),
        "draft typed while Opening must survive picker cancellation: {:?}",
        st.restore.kept_native_drafts()
    );

    // 3. Type while "Opening" -> Refused (corrupt file) -> typed text survives in kept_native_drafts!
    let id_corrupt = "ses_r4_b3_corrupt";
    let file_corrupt = config::native_history(&roots, &project, id_corrupt);
    std::fs::create_dir_all(file_corrupt.parent().unwrap()).unwrap();
    std::fs::write(&file_corrupt, "{broken json line\n").unwrap();
    let placeholder_refuse = st
        .start_native_open_job(
            id_corrupt.into(),
            &project,
            Some(file_corrupt),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            None,
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    st.tabs
        .get_mut(placeholder_refuse)
        .unwrap()
        .opencode_chat
        .as_mut()
        .unwrap()
        .text(Instant::now(), "Keep on refusal");
    st.drain_native_open_jobs();
    assert!(st.native_tab_of(id_corrupt).is_none(), "corrupt file must be refused");
    assert!(
        st.restore
            .kept_native_drafts()
            .iter()
            .any(|(sid, d)| sid == id_corrupt && d.as_deref() == Some("Keep on refusal")),
        "draft typed while Opening must survive refusal: {:?}",
        st.restore.kept_native_drafts()
    );

    // 4. Draft the user EMPTIED while "Opening" stays empty on Ready (does NOT revert to saved draft)!
    let id_clear = "ses_r4_b3_clear";
    let file_clear = write_production_native_transcript_for(
        &roots,
        &project,
        id_clear,
        &[("Hello", "World")],
        "shared-model",
        Some(&ep1),
    );
    rescan(&mut st);
    let placeholder_clear = st
        .start_native_open_job(
            id_clear.into(),
            &project,
            Some(file_clear),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            Some(crate::opencode_chat::types::DraftText::from("Old saved draft")),
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    {
        let pane = st.tabs.get_mut(placeholder_clear).unwrap().opencode_chat.as_mut().unwrap();
        let now = Instant::now();
        pane.focus(now, true);
        // Select all (Ctrl+A) and Backspace to empty the draft while "Opening".
        pane.key(
            now,
            &KeyPress {
                name: Some(KeyName::Char('a')),
                text: None,
                mods: Mods { ctrl: true, ..Mods::default() },
                repeat: false,
            },
        );
        pane.key(now, &KeyPress { name: Some(KeyName::Backspace), text: None, mods: Mods::default(), repeat: false });
        assert!(pane.draft().is_none(), "placeholder draft should be empty after Ctrl+A + Backspace");
    }
    st.drain_native_open_jobs();
    let cleared_tab = st.native_tab_of(id_clear).expect("cleared tab opened");
    assert!(
        cleared_tab.opencode_chat.as_ref().and_then(|p| p.draft()).is_none(),
        "a draft the user emptied while Opening MUST stay empty after Ready"
    );
    let cleared_id = cleared_tab.id;
    st.close_tab_now(cleared_id);
}

/// Review-4 Item 5: An unrelated accepted prompt does NOT settle a pending handover or copy its
/// goal; only the handover's own submission ID settles it, and the acceptance survives an in-place
/// tab replacement (`ModelSwitch`).
#[test]
fn r4_item5_unrelated_prompt_does_not_settle_handover_and_acceptance_survives_replace() {
    let (scratch, roots, mut st) = real_app("cs-r4-item5-handover-sub-id");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "Item5GW".into(),
        base_url: "http://127.0.0.1:19805".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![
            config::NativeModel { id: "model-a".into(), ..Default::default() },
            config::NativeModel { id: "model-b".into(), ..Default::default() },
        ],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let src_id = "ses_r4_item5_src";
    write_production_native_transcript_for(&roots, &project, src_id, &[("Start", "Done")], "model-a", Some(&ep));
    rescan(&mut st);
    let src_tab = st.open_native_session_sync(&project, src_id.into(), Some("model-a".into())).unwrap();
    st.set_native_goal(src_tab, "Ship review 4 cleanly");
    let src_session = st.sessions[st.by_id[src_id]].clone();
    let saved_doc = crate::compact_open::keep_unopened(&roots, src_id, "## Goal\n\nShip review 4.", None).unwrap();

    let dst_tab = st
        .continue_in_native_target(
            &src_session,
            "## Goal\n\nShip review 4.",
            Some(("Item5GW".into(), "model-a".into())),
            Some("Item5 Dest"),
            Some(saved_doc.clone()),
        )
        .unwrap();
    let dst_id = st.tabs.get(dst_tab).unwrap().native.as_ref().unwrap().session.clone();
    // Let the destination tab's Preparing worker attach its live Session before switching models
    // The worker publishes it by itself: draining the pane here would let the armed handover send
    // and settle before this test looks at it.
    let deadline = Instant::now() + Duration::from_secs(60);
    while st.native_session(dst_tab).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(st.native_session(dst_tab).is_some(), "destination session should be ready");
    let sub_id = st
        .compact
        .pending_native_handovers
        .get(&dst_id)
        .and_then(|p| p.submission_id.clone())
        .expect("pending handover must capture its own submission id");

    // 1. An unrelated accepted prompt ID must NOT settle the handover or touch the goal!
    st.native_meter(dst_tab).unwrap().accepted_sends.lock().unwrap().push("msg_unrelated_prompt".into());
    st.check_native_points(Instant::now());
    assert!(st.compact.pending_native_handovers.contains_key(&dst_id), "unrelated prompt must not settle handover");
    assert!(st.marks.goal(&dst_id).is_none(), "unrelated prompt must not copy goal");
    assert!(st.native_goal_active(src_tab), "unrelated prompt must not pause source goal");

    // 2. Handover's OWN submission ID accepted right before an in-place ModelSwitch replacement:
    //    the acceptance event MUST survive `replace_native_tab` / `Meter::transfer_to` and settle!
    st.native_meter(dst_tab).unwrap().accepted_sends.lock().unwrap().push(sub_id);
    st.switch_native_model(
        dst_tab,
        crate::opencode_chat::types::ModelRef { provider: "Item5GW".into(), id: "model-b".into(), variant: None },
    )
    .unwrap();
    st.check_native_points(Instant::now());
    assert!(!st.compact.pending_native_handovers.contains_key(&dst_id), "handover settled after surviving replace");
    assert_eq!(st.marks.goal(&dst_id), Some("Ship review 4 cleanly"), "goal copied after surviving replace");
    assert!(!st.native_goal_active(src_tab), "source goal paused once handover's own submission settled");
    assert!(claude_switch_core::compact::unopened(&roots).unwrap().is_empty(), "saved handover settled");

    st.close_tab_now(dst_tab);
    st.close_tab_now(src_tab);
}

/// Review-4 Item 7: An older legacy `pendingPinFile` reservation on a native handover successor
/// is cleared cleanly without moving the pin away from the original.
#[test]
fn r4_item7_legacy_native_pending_pin_cleared_without_moving_pin() {
    let (scratch, roots, mut st) = real_app("cs-r4-item7-legacy-pin");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "PinGW".into(),
        base_url: "http://127.0.0.1:19807".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let orig_id = "ses_r4_item7_orig";
    let succ_id = "ses_r4_item7_succ";
    let orig_file =
        write_production_native_transcript_for(&roots, &project, orig_id, &[("Old", "Reply")], "test-model", Some(&ep));
    let succ_file = write_production_native_transcript_for(
        &roots,
        &project,
        succ_id,
        &[("Handover", "Answer")],
        "test-model",
        Some(&ep),
    );
    st.marks.pin(orig_id, &orig_file, true);
    assert!(st.marks.set_parent(succ_id, orig_id));
    assert!(st.marks.set_handed_over_to(orig_id, succ_id));
    // Simulate a legacy pendingPinFile written by an earlier build.
    assert!(st.marks.await_handover_pin(succ_id, &succ_file));
    st.marks.save(&roots).unwrap();

    rescan(&mut st);
    st.finish_launched_handovers();

    assert!(!st.marks.has_pending_handover_pin(succ_id), "legacy pendingPinFile reservation must be cleared");
    assert!(st.marks.pinned(orig_id), "original must stay pinned");
    assert!(!st.marks.pinned(succ_id), "pin must NOT be moved onto the native handover successor");
}

/// Review-4 Item 8: Session-only grants (`session_all_tools`, `session_only_rules`) are written
/// into the replacement session's `LiveRules` inside `replace_native_tab` BEFORE the replaced
/// session can run (without waiting for a later `sync_native_rules` pass).
#[test]
fn r4_item8_session_only_grants_active_before_replaced_session_runs() {
    use claude_switch_agent::command_safety::Shell;

    let (scratch, roots, mut st) = real_app("cs-r4-item8-session-grants");
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "GrantGW".into(),
        base_url: "http://127.0.0.1:19808".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![
            config::NativeModel { id: "model-1".into(), ..Default::default() },
            config::NativeModel { id: "model-2".into(), ..Default::default() },
        ],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_r4_item8";
    write_production_native_transcript_for(&roots, &project, id, &[("Hi", "Hello")], "model-1", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session_sync(&project, id.into(), Some("model-1".into())).unwrap();
    // Remove folder temporarily so toggle_native_all_tools and Always record session-only grants,
    // then recreate so switch_native_model can replace the tab cleanly in place.
    std::fs::remove_dir_all(&project).unwrap();
    st.toggle_native_all_tools(tab_id);
    st.native_meter(tab_id).unwrap().always.lock().unwrap().push((
        config::NativeRuleKind::Command,
        vec![("cargo check".into(), config::NativeCommandMatch::Prefix)],
        None,
    ));
    st.check_native_points(Instant::now());
    assert!(st.config.native_agent.rules.is_empty(), "grants must be session-only");
    std::fs::create_dir_all(&project).unwrap();

    // Replace the tab via ModelSwitch and check the replacement session's OWN LiveRules
    // IMMEDIATELY (before any separate sync_native_rules call!).
    st.switch_native_model(
        tab_id,
        crate::opencode_chat::types::ModelRef { provider: "GrantGW".into(), id: "model-2".into(), variant: None },
    )
    .unwrap();
    let replaced_session = st.native_session(tab_id).expect("replaced session");
    let rules = replaced_session.rules().read().unwrap();
    assert!(rules.all_tools, "session_all_tools must already be active on replacement session before it can run");
    assert!(
        rules.allows(&project, Shell::Bash, "Bash", &serde_json::json!({"command": "cargo check --workspace"})),
        "session_only_rules must already be active on replacement session before it can run"
    );
    drop(rules);
    st.close_tab_now(tab_id);
}

/// Review-5 B3b: A picture still loading when the opening worker finishes is NOT dropped for
/// Ready or AskEndpoint; a failed picture stays visible as an error; and a picture that never
/// settles hits a time limit instead of hanging opening forever.
#[test]
fn r5_b3b_pending_picture_survives_ready_endpoint_picker_failure_and_timeout() {
    use claude_switch_core::transcript::Picture;

    let (scratch, roots, mut st) = real_app("cs-r5-b3b-pending-pic");
    let project = scratch.join("proj-b3b");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "PicGW1".into(),
        base_url: "http://127.0.0.1:19901".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "PicGW2".into(),
        base_url: "http://127.0.0.1:19902".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep1.clone());
    st.config.native_agent.endpoints.push(ep2.clone());

    let sample_png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
    let make_pic = || Picture::inline("image/png", sample_png.clone());

    // 1. Ready outcome: picture stays pending past worker completion, then resolves -> picture survives!
    let id_ready = "ses_r5_b3b_ready";
    write_production_native_transcript_for(&roots, &project, id_ready, &[("Hi", "Hello")], "shared-model", Some(&ep1));
    rescan(&mut st);
    let tab_ready = st.open_native_session(&project, id_ready.into(), Some("shared-model".into())).unwrap();
    let tx_ready = {
        let pane = st.tabs.get_mut(tab_ready).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "With screenshot");
        let tx = pane.inject_pending_picture(sample_png.len());
        assert!(pane.unsaved_pictures());
        tx
    };
    st.wait_native_open_workers_done();
    let t0 = Instant::now();
    st.take_native_open_jobs(t0);
    assert_eq!(st.native_open_jobs.len(), 1, "Ready outcome must hold until pending picture settles");
    tx_ready.send(Ok(make_pic())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_open_jobs.is_empty() && Instant::now() < deadline {
        st.take_native_open_jobs(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(st.native_open_jobs.is_empty(), "opening completes once picture settles");
    let opened = st.native_tab_of(id_ready).expect("tab opened");
    let draft = opened.opencode_chat.as_ref().and_then(|p| p.draft()).expect("draft preserved");
    assert_eq!(draft.prompt.full, "With screenshot");
    assert_eq!(draft.prompt.pictures.len(), 1, "pending picture must survive Ready outcome");
    assert_eq!(draft.prompt.pictures[0].bytes(), Some(sample_png.as_slice()));
    st.close_tab_now(tab_ready);

    // 2. AskEndpoint outcome: picture stays pending past worker completion, then resolves -> survives picker -> Ready!
    let id_ask = "ses_r5_b3b_ask";
    write_production_native_transcript(&roots, &project, id_ask, &[("Legacy", "Reply")], "shared-model");
    rescan(&mut st);
    let tab_ask = st.open_native_session(&project, id_ask.into(), Some("shared-model".into())).unwrap();
    let tx_ask = {
        let pane = st.tabs.get_mut(tab_ask).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Ask with screenshot");
        pane.inject_pending_picture(sample_png.len())
    };
    st.wait_native_open_workers_done();
    st.take_native_open_jobs(Instant::now());
    assert_eq!(st.native_open_jobs.len(), 1, "AskEndpoint outcome must hold until pending picture settles");
    assert!(st.menu.is_none(), "picker must not prematurely close placeholder before picture settles");
    tx_ask.send(Ok(make_pic())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_open_jobs.is_empty() && Instant::now() < deadline {
        st.take_native_open_jobs(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))), "endpoint picker opens after picture settles");
    st.menu = None;
    st.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    st.drain_native_open_jobs();
    let opened_ask = st.native_tab_of(id_ask).expect("tab opened after endpoint choice");
    let draft_ask = opened_ask.opencode_chat.as_ref().and_then(|p| p.draft()).expect("draft preserved across picker");
    assert_eq!(draft_ask.prompt.full, "Ask with screenshot");
    assert_eq!(draft_ask.prompt.pictures.len(), 1, "pending picture must survive AskEndpoint -> Ready");
    assert_eq!(draft_ask.prompt.pictures[0].bytes(), Some(sample_png.as_slice()));
    let ask_id = opened_ask.id;
    st.close_tab_now(ask_id);

    // 3. Picture fails to load during opening -> stays visible as an error on Ready!
    let tab_fail = st.open_native_session(&project, id_ready.into(), Some("shared-model".into())).unwrap();
    let tx_fail = {
        let pane = st.tabs.get_mut(tab_fail).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Broken pic");
        pane.inject_pending_picture(sample_png.len())
    };
    st.wait_native_open_workers_done();
    st.take_native_open_jobs(Instant::now());
    assert_eq!(st.native_open_jobs.len(), 1);
    tx_fail.send(Err("Bad image data")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !st.native_open_jobs.is_empty() && Instant::now() < deadline {
        st.take_native_open_jobs(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    let opened_fail = st.native_tab_of(id_ready).expect("tab opened after picture failure");
    let pane_fail = opened_fail.opencode_chat.as_ref().unwrap();
    let draft_fail = pane_fail.draft().expect("draft with failed picture preserved");
    assert!(draft_fail.prompt.unavailable, "failed picture must remain visible as unavailable/failed chip");
    assert!(
        pane_fail.composer_notice().is_some_and(|n| n.contains("Bad image data")),
        "failed picture error notice must remain visible: {:?}",
        pane_fail.composer_notice()
    );
    st.close_tab_now(tab_fail);

    // 4. Hung picture never settles -> time limit prevents opening from hanging and shows visible error!
    let tab_hang = st.open_native_session(&project, id_ready.into(), Some("shared-model".into())).unwrap();
    let _tx_hang = {
        let pane = st.tabs.get_mut(tab_hang).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Hung pic");
        pane.inject_pending_picture(sample_png.len())
    };
    st.wait_native_open_workers_done();
    let start = Instant::now();
    st.take_native_open_jobs(start);
    assert_eq!(st.native_open_jobs.len(), 1, "held immediately after worker finishes");
    // Advance clock past OPENING_PICTURE_WAIT limit.
    st.take_native_open_jobs(start + Duration::from_secs(15));
    assert!(st.native_open_jobs.is_empty(), "opening must time out instead of hanging forever");
    let opened_hang = st.native_tab_of(id_ready).expect("tab opened after picture timeout");
    let pane_hang = opened_hang.opencode_chat.as_ref().unwrap();
    let draft_hang = pane_hang.draft().expect("draft preserved on picture timeout");
    assert_eq!(draft_hang.prompt.full, "Hung pic");
    assert!(draft_hang.prompt.unavailable, "timed-out picture must remain visible as an error chip");
    assert!(pane_hang.composer_notice().is_some(), "timed-out picture must surface an error notice");
    st.close_tab_now(tab_hang);
}

/// Review-5 B3a: Unresolved native recovery entries (cancelled picker, refused open, and active
/// non-restore picker without `restore_entry`) survive a real save -> encode -> decode -> restore
/// restart cycle with session id, exact history path, folder, draft and picture attachments, and
/// ask for the endpoint on restore; resolved rows without `"unresolved": true` keep strict checks.
#[test]
fn r5_b3a_unresolved_recovery_survives_restart_encode_decode_restore_for_cancel_refusal_and_active_picker() {
    use claude_switch_core::transcript::Picture;

    let (scratch, roots, mut st) = real_app("cs-r5-b3a-restart-recovery");
    let project = scratch.join("proj-b3a");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "RecGW1".into(),
        base_url: "http://127.0.0.1:19911".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "RecGW2".into(),
        base_url: "http://127.0.0.1:19912".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep1.clone());
    st.config.native_agent.endpoints.push(ep2.clone());

    let sample_png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 9, 8, 7, 6];
    let attach_pic = |pane: &mut dyn crate::opencode_chat_tab::ChatPane| {
        let tx = pane.inject_pending_picture(sample_png.len());
        tx.send(Ok(Picture::inline("image/png", sample_png.clone()))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pane.unsaved_pictures() && Instant::now() < deadline {
            pane.drain(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!pane.unsaved_pictures());
    };

    // 1. Cancel endpoint picker on ordinary (non-restore) open -> encode -> decode -> restore asks endpoint!
    let id_cancel = "ses_r5_b3a_cancel";
    let file_cancel =
        write_production_native_transcript(&roots, &project, id_cancel, &[("Old", "Ans")], "shared-model");
    rescan(&mut st);
    let tab_c = st.open_native_session(&project, id_cancel.into(), Some("shared-model".into())).unwrap();
    {
        let pane = st.tabs.get_mut(tab_c).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Draft across cancel restart");
        attach_pic(pane.as_mut());
    }
    st.drain_native_open_jobs();
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))));
    st.menu = None;
    st.cancel_native_endpoint_picker();

    let (encoded_cancel, restore_cancel) = crate::resume_tabs::save_and_restore_all_native_rows(&st);
    assert_eq!(
        crate::resume_tabs::decode_native_count(&encoded_cancel),
        1,
        "unresolved cancelled recovery row must decode cleanly: {encoded_cancel}"
    );
    let mut restarted = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    restarted.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    rescan(&mut restarted);
    restore_cancel(&mut restarted);
    assert!(
        matches!(restarted.menu, Some((MenuKind::NativeEndpoint, _))),
        "restoring unresolved cancelled recovery row must ask for endpoint"
    );
    assert_eq!(
        restarted.pending_native_endpoints.front().and_then(|p| p.file.as_deref()),
        Some(file_cancel.as_path()),
        "exact history path must survive restart"
    );
    restarted.menu = None;
    restarted.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    restarted.drain_native_open_jobs();
    let reopened = restarted.native_tab_of(id_cancel).expect("reopened after restart endpoint choice");
    let draft_c = reopened.opencode_chat.as_ref().and_then(|p| p.draft()).expect("draft survived restart");
    assert_eq!(draft_c.prompt.full, "Draft across cancel restart");
    assert_eq!(draft_c.prompt.pictures.len(), 1, "picture attachment must survive cancel restart");
    assert_eq!(draft_c.prompt.pictures[0].bytes(), Some(sample_png.as_slice()));
    let reopened_id = reopened.id;
    restarted.close_tab_now(reopened_id);

    // 2. Refusal on ordinary (non-restore) open (corrupt file) -> encode -> decode -> restore!
    let mut st2 = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    st2.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    let id_refuse = "ses_r5_b3a_refuse";
    let file_refuse = config::native_history(&roots, &project, id_refuse);
    std::fs::create_dir_all(file_refuse.parent().unwrap()).unwrap();
    std::fs::write(&file_refuse, "{corrupt json\n").unwrap();
    let tab_r = st2
        .start_native_open_job(
            id_refuse.into(),
            &project,
            Some(file_refuse.clone()),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            None,
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    {
        let pane = st2.tabs.get_mut(tab_r).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Draft across refusal restart");
        attach_pic(pane.as_mut());
    }
    st2.drain_native_open_jobs();
    assert!(st2.native_tab_of(id_refuse).is_none());
    let (encoded_refuse, restore_refuse) = crate::resume_tabs::save_and_restore_all_native_rows(&st2);
    assert_eq!(
        crate::resume_tabs::decode_native_count(&encoded_refuse),
        1,
        "unresolved refusal recovery row must decode cleanly: {encoded_refuse}"
    );
    // Repair the file into a valid legacy transcript before next startup -> restore asks endpoint & keeps work!
    let _ = std::fs::remove_file(&file_refuse);
    write_production_native_transcript(&roots, &project, id_refuse, &[("Repaired", "Ok")], "shared-model");
    let mut restarted2 = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    restarted2.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    rescan(&mut restarted2);
    restore_refuse(&mut restarted2);
    assert!(
        matches!(restarted2.menu, Some((MenuKind::NativeEndpoint, _))),
        "restoring unresolved refusal recovery row must ask for endpoint"
    );
    restarted2.menu = None;
    restarted2.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    restarted2.drain_native_open_jobs();
    let reopened2 = restarted2.native_tab_of(id_refuse).expect("reopened refusal recovery after restart");
    let draft_r = reopened2.opencode_chat.as_ref().and_then(|p| p.draft()).expect("refusal draft survived restart");
    assert_eq!(draft_r.prompt.full, "Draft across refusal restart");
    assert_eq!(draft_r.prompt.pictures.len(), 1, "picture attachment must survive refusal restart");
    let reopened2_id = reopened2.id;
    restarted2.close_tab_now(reopened2_id);

    // 3. Unresolved picker work WITHOUT restore_entry (app saves/exits while picker is still open)!
    let mut st3 = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    st3.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    rescan(&mut st3);
    let tab_p = st3.open_native_session(&project, id_cancel.into(), Some("shared-model".into())).unwrap();
    st3.tabs.get_mut(tab_p).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Waiting in picker");
    st3.drain_native_open_jobs();
    assert!(matches!(st3.menu, Some((MenuKind::NativeEndpoint, _))));
    assert!(st3.pending_native_endpoints.front().is_some_and(|p| p.restore_entry.is_none()));
    let (encoded_picker, restore_picker) = crate::resume_tabs::save_and_restore_all_native_rows(&st3);
    assert_eq!(
        crate::resume_tabs::decode_native_count(&encoded_picker),
        1,
        "unresolved non-restore picker work must be included by rows_to_save: {encoded_picker}"
    );
    let mut restarted3 = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    restarted3.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    rescan(&mut restarted3);
    restore_picker(&mut restarted3);
    assert!(matches!(restarted3.menu, Some((MenuKind::NativeEndpoint, _))));
    restarted3.menu = None;
    restarted3.choose_native_endpoint(crate::native_chat_tab::NATIVE_ENDPOINT_BASE);
    restarted3.drain_native_open_jobs();
    let reopened3 = restarted3.native_tab_of(id_cancel).expect("reopened active-picker work");
    assert_eq!(
        reopened3.opencode_chat.as_ref().and_then(|p| p.draft()).map(|d| d.prompt.full),
        Some("Waiting in picker".into())
    );
    let reopened3_id = reopened3.id;
    restarted3.close_tab_now(reopened3_id);

    // 4. Fully resolved rows WITHOUT "unresolved": true still reject empty endpoint/model!
    let bad_resolved = serde_json::json!([{
        "kind": "native",
        "folder": project.to_string_lossy(),
        "active": true,
        "session": id_cancel,
        "endpoint": "",
        "model": "",
        "draft": "should be rejected"
    }])
    .to_string();
    assert_eq!(
        crate::resume_tabs::decode_native_count(&bad_resolved),
        0,
        "resolved rows without explicit unresolved flag must keep strict non-empty endpoint/model validation"
    );
}

/// Review-5 Point 3: (a) Closed-move marks-write failure routes through `keep_failed_native_open`
/// so captured draft work is preserved; (b) a second open request for a session already opening
/// merges its draft, unsent messages, and restore metadata instead of dropping them.
#[test]
fn r5_point3_closed_move_marks_failure_keeps_work_and_second_open_merges_into_inflight_job() {
    let (scratch, roots, mut st) = real_app("cs-r5-point3-move-merge");
    let dir_a = scratch.join("dir-a");
    let dir_b = scratch.join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let ep = config::Endpoint {
        name: "P3GW".into(),
        base_url: "http://127.0.0.1:19921".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    // 1. Closed-move marks write failure (marks_read_only = true) keeps captured draft!
    let id_move = "ses_r5_p3_move";
    write_production_native_transcript_for(&roots, &dir_a, id_move, &[("Hi", "Hello")], "test-model", Some(&ep));
    rescan(&mut st);
    st.marks_read_only = true;
    st.continue_in_folder(Instant::now(), id_move, &dir_b);
    let move_tab = st.native_open_jobs.last().expect("closed move opens via worker").tab_id;
    st.tabs
        .get_mut(move_tab)
        .unwrap()
        .opencode_chat
        .as_mut()
        .unwrap()
        .text(Instant::now(), "Keep on failed move marks");
    st.drain_native_open_jobs();
    assert!(st.native_tab_of(id_move).is_none(), "move refused when marks are read-only");
    assert!(
        st.restore
            .kept_native_drafts()
            .iter()
            .any(|(sid, d)| sid == id_move && d.as_deref() == Some("Keep on failed move marks")),
        "closed-move marks failure must preserve captured work via keep_failed_native_open: {:?}",
        st.restore.kept_native_drafts()
    );

    // 2. Second open request for a session already opening merges draft, unsent, and restore_entry!
    st.marks_read_only = false;
    let id_merge = "ses_r5_p3_merge";
    let file_merge =
        write_production_native_transcript_for(&roots, &dir_a, id_merge, &[("Start", "Ok")], "test-model", Some(&ep));
    rescan(&mut st);
    let first_tab = st.open_native_session(&dir_a, id_merge.into(), Some("test-model".into())).unwrap();
    assert_eq!(st.native_open_jobs.len(), 1);
    let unsent_msg = crate::opencode_chat::types::Unsent::new("msg_second_req", "Queued from second open");
    let restore_entry = crate::resume_tabs::Entry::native_draft_recovery(
        dir_a.clone(),
        id_merge.into(),
        Some(file_merge.clone()),
        None,
        Some("Merged second draft".into()),
        vec![unsent_msg.clone()],
    );
    let second_tab = st
        .start_native_open_job(
            id_merge.into(),
            &dir_a,
            Some(file_merge),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("test-model".into()),
            None,
            None,
            Some(Box::new(restore_entry)),
            Some("Merged second draft".into()),
            vec![unsent_msg],
            Default::default(),
            true,
            None,
            true,
        )
        .unwrap();
    assert_eq!(second_tab, first_tab, "second request focuses the existing opening tab");
    assert!(st.native_open_jobs[0].restore_entry.is_some(), "restore_entry merged into existing job");
    assert!(st.native_open_jobs[0].restore_active, "restore_active merged into existing job");
    st.drain_native_open_jobs();
    let opened = st.native_tab_of(id_merge).expect("merged tab opened");
    let pane = opened.opencode_chat.as_ref().unwrap();
    assert_eq!(
        pane.draft().map(|d| d.prompt.full),
        Some("Merged second draft".into()),
        "second request's draft must survive into opened tab"
    );
    assert!(
        pane.attach().unsent.iter().any(|u| u.id == "msg_second_req"),
        "second request's unsent message must survive into opened tab"
    );
    assert_eq!(st.restore.active, Some(opened.id));
    let opened_id = opened.id;
    st.close_tab_now(opened_id);
}

/// A draft typed while a native tab still opens is not thrown away unasked: closing the tab and
/// closing the others ask, and a restart for an update waits.
#[test]
fn a_draft_in_a_native_tab_that_still_opens_is_asked_about() {
    use crate::dialogs::{self, Dialog, Pending};
    let (scratch, roots, mut st) = real_app("cs-opening-draft-asked");
    let project = scratch.join("proj-opening-draft");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "OpeningGW".into(),
        base_url: "http://127.0.0.1:19931".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());
    let id = "ses_opening_draft";
    write_production_native_transcript_for(&roots, &project, id, &[("Hi", "Hello")], "test-model", Some(&ep));
    rescan(&mut st);
    let tab = st.open_native_session(&project, id.into(), Some("test-model".into())).unwrap();
    let now = Instant::now();
    st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().text(now, "Not sent yet");
    assert!(st.tabs.get(tab).unwrap().native.is_none(), "still opening");

    st.ask_close_tab(tab);
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseTab(t), .. }) if *t == tab && text.contains("unsent draft")
    ));
    dialogs::click(&mut st, now, dialogs::CANCEL, 0.0);
    let other =
        st.open_test_chat(crate::opencode_chat::types::Attach { folder: project.clone(), ..Default::default() }, None);
    st.tab_menu_chosen(now, other, 2); // CLOSE_OTHERS
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseOtherTabs(_), .. }) if text.contains("unsent draft")
    ));
    dialogs::click(&mut st, now, dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(tab).is_some());
    assert!(st.switch_restart_allowed().unwrap_err().contains("an unsent draft"));
}

/// Review-6 Point 1: A live native-opening placeholder tab has an explicit native identity and is
/// NEVER serialized as an OpenCode chat row across autosave, final shutdown, or private-window
/// snapshots (including a second window's own opening jobs and pickers); normal restore opens
/// exactly one native tab with the draft once.
#[test]
fn r6_point1_opening_placeholder_saves_only_one_native_row_across_all_three_save_paths_and_restores_once() {
    let (scratch, roots, mut st) = real_app("cs-r6-p1-opening-identity");
    let project = scratch.join("proj-r6-p1");
    std::fs::create_dir_all(&project).unwrap();
    let ep = config::Endpoint {
        name: "R6GW".into(),
        base_url: "http://127.0.0.1:19931".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep.clone());

    let id = "ses_r6_p1_open";
    write_production_native_transcript_for(&roots, &project, id, &[("Hi", "Hello")], "test-model", Some(&ep));
    rescan(&mut st);

    let tab_id = st.open_native_session(&project, id.into(), Some("test-model".into())).unwrap();
    st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Live opening draft");
    assert_eq!(st.tabs.active, Some(tab_id));

    // Identity checks while still opening: native work, NOT OpenCode!
    {
        let tab = st.tabs.get(tab_id).unwrap();
        assert!(tab.is_native() && tab.native.is_none(), "an opening native tab is a native tab");
        assert_eq!(tab.opencode_work().drafts, 1);
    }

    let check_single_native_row = |label: &str, json_text: &str, check_active: bool| {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(json_text).unwrap_or_else(|e| panic!("{label}: invalid JSON ({e}): {json_text}"));
        assert_eq!(rows.len(), 1, "{label}: expected exactly 1 row (no OpenCode row), got: {json_text}");
        assert_eq!(rows[0]["kind"], "native", "{label}: expected native row, got: {json_text}");
        assert!(!rows.iter().any(|r| r["kind"] == "opencode"), "{label}: must NEVER emit an OpenCode row: {json_text}");
        assert_eq!(rows[0]["session"], id, "{label}: wrong session id");
        assert_eq!(rows[0]["draft"], "Live opening draft", "{label}: draft missing");
        if check_active {
            assert_eq!(rows[0]["active"], true, "{label}: active-tab state must be preserved: {json_text}");
        }
    };

    let saved_file = crate::resume_tabs::saved_tabs_path_for_test(&st.source).unwrap();

    // 1. Autosave path.
    st.autosave_tabs().unwrap();
    let autosaved = std::fs::read_to_string(&saved_file).expect("autosave wrote saved-tabs file");
    check_single_native_row("autosave", &autosaved, true);

    // 2. Final shutdown path (`save_tab_restore`).
    st.save_tab_restore().unwrap();
    let shutdown = std::fs::read_to_string(&saved_file).expect("shutdown wrote saved-tabs file");
    check_single_native_row("shutdown", &shutdown, true);

    // 3. Normal restore from the saved file produces ONE native tab with the draft ONCE!
    let mut restored = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    restored.config.native_agent.endpoints = st.config.native_agent.endpoints.clone();
    rescan(&mut restored);
    crate::resume_tabs::restore_from_saved_file(&mut restored);
    assert_eq!(restored.tabs.list.len(), 1, "normal restore must open exactly 1 tab (no duplicate OpenCode tab)");
    let rtab = &restored.tabs.list[0];
    assert!(rtab.native.is_some(), "restored tab must be native");
    assert_eq!(restored.tabs.active, Some(rtab.id), "active state restored");
    let rpane = rtab.opencode_chat.as_ref().unwrap();
    assert_eq!(rpane.draft().map(|d| d.prompt.full), Some("Live opening draft".into()));
    assert!(
        rpane.attach().unsent.is_empty(),
        "draft must appear ONCE, not duplicated in unsent: {:?}",
        rpane.attach().unsent
    );
    let rtab_id = rtab.id;
    restored.close_tab_now(rtab_id);

    // 4. Private-window snapshot path (second window with live opening placeholder).
    st.restore.second_window = true;
    st.flush_private_tabs().unwrap();
    let side_file = crate::resume_tabs::private_tabs_path_for_test(&st).expect("second window wrote private side file");
    let private_json = std::fs::read_to_string(&side_file).expect("private side file readable");
    check_single_native_row("private-snapshot-opening", &private_json, true);

    // 5. Private-window snapshot with a second window's own waiting endpoint picker!
    let ep2 = config::Endpoint {
        name: "R6GW2".into(),
        base_url: "http://127.0.0.1:19932".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let mut st2 = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
    st2.config.native_agent.endpoints = vec![ep, ep2];
    st2.restore.second_window = true;
    let id_pick = "ses_r6_p1_pick";
    write_production_native_transcript(&roots, &project, id_pick, &[("Legacy", "Ans")], "test-model");
    rescan(&mut st2);
    let pick_tab = st2.open_native_session(&project, id_pick.into(), Some("test-model".into())).unwrap();
    st2.tabs
        .get_mut(pick_tab)
        .unwrap()
        .opencode_chat
        .as_mut()
        .unwrap()
        .text(Instant::now(), "Second window picker draft");
    st2.drain_native_open_jobs();
    assert!(matches!(st2.menu, Some((MenuKind::NativeEndpoint, _))));
    st2.flush_private_tabs().unwrap();
    let side_pick =
        crate::resume_tabs::private_tabs_path_for_test(&st2).expect("second window picker wrote private file");
    let pick_json = std::fs::read_to_string(&side_pick).unwrap();
    let pick_rows: Vec<serde_json::Value> = serde_json::from_str(&pick_json).unwrap();
    assert_eq!(pick_rows.len(), 1, "second window picker private snapshot must have 1 native row: {pick_json}");
    assert_eq!(pick_rows[0]["kind"], "native");
    assert_eq!(pick_rows[0]["session"], id_pick);
    assert_eq!(pick_rows[0]["draft"], "Second window picker draft");

    st.close_tab_now(tab_id);
}

/// Review-6 Point 2: A picture that timed out or failed during opening is told to the user at once
/// in every failure outcome (refusal, cancelled picker, and failed move).
#[test]
fn r6_point2_picture_timeout_reports_visible_warning_on_refusal_and_cancel() {
    let (scratch, roots, mut st) = real_app("cs-r6-p2-pic-warn");
    let project = scratch.join("proj-r6-p2");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "WarnGW1".into(),
        base_url: "http://127.0.0.1:19941".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "WarnGW2".into(),
        base_url: "http://127.0.0.1:19942".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep1);
    st.config.native_agent.endpoints.push(ep2);

    // 1. Timeout then Refusal (corrupt file) -> visible warning tells user picture could not be kept!
    let id_refuse = "ses_r6_p2_refuse";
    let file_refuse = config::native_history(&roots, &project, id_refuse);
    std::fs::create_dir_all(file_refuse.parent().unwrap()).unwrap();
    std::fs::write(&file_refuse, "{broken\n").unwrap();
    let tab_r = st
        .start_native_open_job(
            id_refuse.into(),
            &project,
            Some(file_refuse),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            None,
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    let _tx_r = {
        let pane = st.tabs.get_mut(tab_r).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Refusal with timed-out pic");
        pane.inject_pending_picture(16)
    };
    st.wait_native_open_workers_done();
    let t0 = Instant::now();
    st.take_native_open_jobs(t0);
    assert_eq!(st.native_open_jobs.len(), 1);
    st.info = None;
    st.take_native_open_jobs(t0 + Duration::from_secs(15));
    assert!(st.native_open_jobs.is_empty());
    let warn_r = st.info.as_ref().expect("visible warning must be shown on timeout + refusal");
    assert!(
        warn_r.message().to_ascii_lowercase().contains("picture")
            && warn_r.message().to_ascii_lowercase().contains("pasted"),
        "timeout + refusal warning must state that a picture could not be kept and must be pasted again: {:?}",
        warn_r.message()
    );

    // 2. Timeout then Cancel (ambiguous endpoint picker) -> visible warning tells user picture could not be kept!
    let id_cancel = "ses_r6_p2_cancel";
    write_production_native_transcript(&roots, &project, id_cancel, &[("Legacy", "Ans")], "shared-model");
    rescan(&mut st);
    let tab_c = st.open_native_session(&project, id_cancel.into(), Some("shared-model".into())).unwrap();
    let _tx_c = {
        let pane = st.tabs.get_mut(tab_c).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(Instant::now(), "Cancel with timed-out pic");
        pane.inject_pending_picture(16)
    };
    st.wait_native_open_workers_done();
    let t1 = Instant::now();
    st.take_native_open_jobs(t1);
    assert_eq!(st.native_open_jobs.len(), 1);
    st.take_native_open_jobs(t1 + Duration::from_secs(15));
    assert!(matches!(st.menu, Some((MenuKind::NativeEndpoint, _))));
    st.menu = None;
    st.info = None;
    st.cancel_native_endpoint_picker();
    let warn_c = st.info.as_ref().expect("visible warning must be shown on timeout + cancel");
    assert!(
        warn_c.message().to_ascii_lowercase().contains("picture")
            && warn_c.message().to_ascii_lowercase().contains("pasted"),
        "timeout + cancel warning must state that a picture could not be kept and must be pasted again: {:?}",
        warn_c.message()
    );
}

/// Review-6 Point 3: (a) closing a placeholder with a held worker result drops it with no picker
/// and nothing opened; (b) a second open request never focuses a closed placeholder; (c) an
/// identical second draft is never duplicated alongside the live composer or held drafts.
#[test]
fn r6_point3_closed_placeholder_drops_held_result_second_open_never_focuses_closed_and_no_duplicate_draft() {
    let (scratch, roots, mut st) = real_app("cs-r6-p3-neighbours");
    let project = scratch.join("proj-r6-p3");
    std::fs::create_dir_all(&project).unwrap();
    let ep1 = config::Endpoint {
        name: "N3GW1".into(),
        base_url: "http://127.0.0.1:19951".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    let ep2 = config::Endpoint {
        name: "N3GW2".into(),
        base_url: "http://127.0.0.1:19952".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "shared-model".into(), ..Default::default() }],
        ..Default::default()
    };
    st.config.native_agent.endpoints.push(ep1.clone());
    st.config.native_agent.endpoints.push(ep2);

    // (a) Held AskEndpoint result whose placeholder tab is closed -> dropped, NO picker, nothing opened!
    let id_drop = "ses_r6_p3_drop";
    write_production_native_transcript(&roots, &project, id_drop, &[("Legacy", "Ans")], "shared-model");
    rescan(&mut st);
    let tab_drop = st.open_native_session(&project, id_drop.into(), Some("shared-model".into())).unwrap();
    let _tx_drop = st.tabs.get_mut(tab_drop).unwrap().opencode_chat.as_mut().unwrap().inject_pending_picture(16);
    st.wait_native_open_workers_done();
    let t0 = Instant::now();
    st.take_native_open_jobs(t0);
    assert_eq!(st.native_open_jobs.len(), 1, "AskEndpoint result held for pending picture");
    st.close_tab_now(tab_drop);
    st.take_native_open_jobs(t0);
    assert!(st.native_open_jobs.is_empty(), "held job for closed tab must be dropped");
    assert!(st.menu.is_none(), "closed tab's held result must NOT open endpoint picker");
    assert!(st.pending_native_endpoints.is_empty(), "closed tab's held result must NOT enqueue picker");
    assert!(st.tabs.list.is_empty(), "nothing opened for closed tab");

    // (b) Second open request never focuses a closed placeholder!
    let id_reopen = "ses_r6_p3_reopen";
    write_production_native_transcript_for(&roots, &project, id_reopen, &[("Hi", "Hello")], "shared-model", Some(&ep1));
    rescan(&mut st);
    let closed_tab = st.open_native_session(&project, id_reopen.into(), Some("shared-model".into())).unwrap();
    st.close_tab_now(closed_tab);
    let fresh_tab = st.open_native_session(&project, id_reopen.into(), Some("shared-model".into())).unwrap();
    assert_ne!(fresh_tab, closed_tab, "second open must NOT reuse closed placeholder id");
    assert!(st.tabs.get(fresh_tab).is_some(), "second open must create a live placeholder");
    assert_eq!(st.tabs.active, Some(fresh_tab));
    st.drain_native_open_jobs();
    assert!(st.native_tab_of(id_reopen).is_some(), "second open completes cleanly");
    st.close_tab_now(fresh_tab);

    // (c) Identical second draft is NOT kept twice (compared against live composer AND held drafts)!
    let id_dup = "ses_r6_p3_dup";
    let file_dup = write_production_native_transcript_for(
        &roots,
        &project,
        id_dup,
        &[("Hi", "Hello")],
        "shared-model",
        Some(&ep1),
    );
    rescan(&mut st);
    let tab_dup = st.open_native_session(&project, id_dup.into(), Some("shared-model".into())).unwrap();
    st.tabs.get_mut(tab_dup).unwrap().opencode_chat.as_mut().unwrap().text(Instant::now(), "Same exact draft");
    // Second open arrives with the IDENTICAL draft as the live composer.
    let same_tab = st
        .start_native_open_job(
            id_dup.into(),
            &project,
            Some(file_dup.clone()),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            Some("Same exact draft".into()),
            vec![crate::opencode_chat::types::Unsent::draft("Same exact draft".into())],
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    assert_eq!(same_tab, tab_dup);
    // Third open arrives with a distinct held draft twice -> kept only ONCE in unsent.
    let _ = st
        .start_native_open_job(
            id_dup.into(),
            &project,
            Some(file_dup.clone()),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            Some("Second distinct draft".into()),
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    let _ = st
        .start_native_open_job(
            id_dup.into(),
            &project,
            Some(file_dup),
            false,
            false,
            false,
            None,
            None,
            None,
            Some("shared-model".into()),
            None,
            None,
            None,
            Some("Second distinct draft".into()),
            Vec::new(),
            Default::default(),
            false,
            None,
            true,
        )
        .unwrap();
    st.drain_native_open_jobs();
    let opened = st.native_tab_of(id_dup).expect("opened tab");
    let pane = opened.opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft().map(|d| d.prompt.full), Some("Same exact draft".into()));
    let held_drafts: Vec<_> = pane.attach().unsent.into_iter().filter(|u| u.is_draft()).collect();
    assert_eq!(
        held_drafts.len(),
        1,
        "identical drafts must NOT be duplicated against live composer or held drafts: {held_drafts:?}"
    );
    assert_eq!(held_drafts[0].text.full, "Second distinct draft");
    let opened_id = opened.id;
    st.close_tab_now(opened_id);
}

/// A conversation whose last command still waits for the user, as Switch left it in `mode`, and
/// what the window that comes next finds. Gives the saved row, without a mode when `old`.
fn left_waiting(
    name: &str,
    mode: NativeMode,
    old: bool,
) -> (crate::testing::Scratch, AppState, PathBuf, claude_switch_agent::fake::FakeModel, String) {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    let (scratch, roots, mut st) = real_app(name);
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("old1", "Write", serde_json::json!({"file_path": "ran.txt", "content": "ran"})),
                Call("old2", "Bash", serde_json::json!({"command": "echo ran > command.txt"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Went on."], &[], Tokens::default()),
    ]);
    st.config.native_agent.endpoints.push(config::Endpoint {
        name: "GW".into(),
        base_url: format!("{}/v1", model.url),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "test-model".into(), ..Default::default() }],
        ..Default::default()
    });
    let tab = st.open_native_agent_tab(&project, None, None).unwrap();
    st.set_native_mode(tab, NativeMode::Ask);
    let ready = Instant::now() + Duration::from_secs(20);
    while st.native_session(tab).is_none() {
        assert!(Instant::now() < ready);
        settle_window(&mut st, Duration::from_millis(20));
    }
    let session = st.native_session(tab).unwrap();
    session.send("Go");
    while !session.is_asking() {
        assert!(Instant::now() < ready);
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(session);
    st.set_native_mode(tab, mode);
    let id = st.tabs.get(tab).unwrap().native.as_ref().unwrap().session.clone();
    let mut row = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(tab);
    if old {
        row = row.replace(&format!(r#""mode":"{}""#, mode.name()), r#""older":true"#);
        assert!(row.contains("older"), "{row}");
        assert!(st.marks.set_native_mode(&id, serde_json::Value::Null));
    }
    st.save_marks();
    config::save(&roots, &st.config).unwrap();
    // The next start of Switch.
    let mut next = AppState::new(Source::Real(roots), Some(false), Default::default());
    next.config.show_opencode_sessions = false;
    rescan(&mut next);
    (scratch, next, project, model, row)
}

/// What the window does by itself for `time`.
fn settle_window(st: &mut AppState, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        st.drain_opencode_chats(Instant::now());
        st.check_native_points(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Draws the tab's pane, as the window does for the tab on show.
fn show_pane(st: &mut AppState, tab: u64) {
    let pal = *st.pal();
    let scheme = crate::termtheme::scheme("auto", &pal);
    let ctx = crate::opencode_chat_tab::DrawCtx {
        now: Instant::now(),
        mouse: (-1., -1.),
        focused: true,
        usage_open: false,
        motion: false,
        blink: None,
        diff: crate::view::look::Diff::from_ansi(&scheme.ansi),
        scheme,
        reading: Default::default(),
        high_contrast: false,
    };
    let (mut bmp, mut gfx) = (Bitmap::new(900, 700), Gfx::new());
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.);
    let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
    pane.draw(&mut painter, &pal, Rect::new(0., 0., 900., 700.), ctx);
}

fn assert_nothing_ran(project: &Path, model: &claude_switch_agent::fake::FakeModel, when: &str) {
    assert!(!project.join("ran.txt").exists() && !project.join("command.txt").exists(), "a call ran {when}");
    assert_eq!(model.model_requests().len(), 1, "a request was sent {when}");
}

/// Calls that waited when Switch ended wait again, although the tab comes back in Open: through the
/// opening, in a hidden tab, once it is shown, and when something about another tab changes.
#[test]
fn a_waiting_call_that_came_back_in_open_waits_for_the_user() {
    for from_list in [false, true] {
        let (_scratch, mut st, project, model, row) = left_waiting("cs-open-came-back", NativeMode::Ask, true);
        let id = crate::resume_tabs::native_rows(&row)[0].2.session.clone();
        if from_list {
            st.open_native_session_sync(&project, id.clone(), Some("test-model".into())).unwrap();
        } else {
            crate::resume_tabs::restore_native_rows(&mut st, &row);
        }
        let tab = st.native_tab_of(&id).expect("the tab is back").id;
        assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().mode, NativeMode::Open);
        let session = st.native_session(tab).unwrap();
        settle_window(&mut st, Duration::from_millis(400));
        assert_nothing_ran(&project, &model, "in the hidden tab");
        assert_eq!(session.answer_by("old1"), Some(claude_switch_agent::AnswerBy::OnceShown));

        show_pane(&mut st, tab);
        settle_window(&mut st, Duration::from_millis(300));
        assert!(matches!(session.answer_by("old1"), Some(claude_switch_agent::AnswerBy::At(_))), "its time runs");
        // A rule saved elsewhere, or Open picked where it is Open already.
        st.sync_native_rules(crate::native_chat_tab::RulesFrom::Settings);
        st.set_native_mode(tab, NativeMode::Open);
        settle_window(&mut st, Duration::from_millis(300));
        assert_nothing_ran(&project, &model, "in the tab on show");
        assert!(session.is_asking());

        if from_list {
            // Nobody comes: declined, not run.
            assert_eq!(session.expire_asks(Instant::now() + claude_switch_agent::ANSWER_WITHIN), 2);
        } else {
            // The user's own change of mode allows them.
            st.set_native_mode(tab, NativeMode::Ask);
            settle_window(&mut st, Duration::from_millis(100));
            assert_nothing_ran(&project, &model, "in Ask");
            st.set_native_mode(tab, NativeMode::Open);
        }
        let end = Instant::now() + Duration::from_secs(30);
        while model.model_requests().len() < 2 || session.is_running() {
            assert!(Instant::now() < end, "the turn did not go on");
            settle_window(&mut st, Duration::from_millis(20));
        }
        for file in ["ran.txt", "command.txt"] {
            assert_eq!(project.join(file).exists(), !from_list, "{file}");
        }
        drop(session);
        st.close_tab_now(tab);
    }
}

/// A rule granted in another tab of the folder settles the live cards everywhere, and never runs a
/// command that came back with a conversation in a tab the user may not see.
#[test]
fn a_grant_in_another_tab_leaves_a_card_that_came_back() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    use claude_switch_core::config::{NativeCommandMatch, NativeRuleKind};
    for wide in [false, true] {
        let (_scratch, mut st, project, model, row) = left_waiting("cs-grant-elsewhere", NativeMode::Ask, false);
        let id = crate::resume_tabs::native_rows(&row)[0].2.session.clone();
        crate::resume_tabs::restore_native_rows(&mut st, &row);
        let back = st.native_tab_of(&id).unwrap().id;
        // Another tab of the folder, on a server of its own, with a card of this run.
        let other = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("live", "Bash", serde_json::json!({"command": "echo ran > live.txt"}))],
                Tokens::default(),
            ),
            fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        ]);
        let endpoint = config::Endpoint {
            name: "Other".into(),
            base_url: format!("{}/v1", other.url),
            ..st.config.native_agent.endpoints[0].clone()
        };
        st.config.native_agent.endpoints.insert(0, endpoint);
        let open = |st: &mut AppState| {
            let tab = st.open_native_agent_tab(&project, None, None).unwrap();
            st.set_native_mode(tab, NativeMode::Ask);
            let end = Instant::now() + Duration::from_secs(20);
            while st.native_session(tab).is_none() {
                assert!(Instant::now() < end);
                settle_window(st, Duration::from_millis(20));
            }
            tab
        };
        let (live, granting) = (open(&mut st), open(&mut st));
        let session = st.native_session(live).unwrap();
        session.send("Go");
        let end = Instant::now() + Duration::from_secs(30);
        while !session.is_asking() {
            assert!(Instant::now() < end);
            settle_window(&mut st, Duration::from_millis(20));
        }
        if wide {
            st.toggle_native_all_tools(granting);
        } else {
            // What the port leaves when "all shell commands" is allowed on a card there.
            let meter = st.native_meter(granting).unwrap();
            let all = vec![("*".to_owned(), NativeCommandMatch::Prefix)];
            meter.always.lock().unwrap().push((NativeRuleKind::Shell, all, None));
        }
        while !project.join("live.txt").exists() || session.is_running() {
            assert!(Instant::now() < end, "the live card did not settle");
            settle_window(&mut st, Duration::from_millis(20));
        }
        // Read again from Settings, as after another window saved it.
        st.sync_native_rules(crate::native_chat_tab::RulesFrom::Settings);
        settle_window(&mut st, Duration::from_millis(400));
        assert_nothing_ran(&project, &model, "in the tab out of sight");
        assert!(st.native_session(back).unwrap().is_asking());
        drop(session);
        for tab in [back, live, granting] {
            st.close_tab_now(tab);
        }
    }
}

/// The mode is kept with the session: opened from the list, handed over or moved, a chat never
/// comes out more open than the user left it.
#[test]
fn a_native_session_keeps_its_mode_without_its_tab() {
    for mode in [NativeMode::Ask, NativeMode::Edits, NativeMode::Open] {
        let (scratch, mut st, project, _model, row) = left_waiting("cs-mode-kept", mode, false);
        let id = crate::resume_tabs::native_rows(&row)[0].2.session.clone();
        let mode_of = |st: &AppState, tab: u64| st.tabs.get(tab).unwrap().native.as_ref().unwrap().mode;
        let tab = st.open_native_session_sync(&project, id.clone(), Some("test-model".into())).unwrap();
        assert_eq!(mode_of(&st, tab), mode, "opened from the list");
        assert_eq!(st.config.native_agent.open_notice, None, "a known mode needs no notice");

        // A handover from the open tab, and from the closed one.
        let source = st.sessions[st.by_id[&id]].clone();
        for open in [true, false] {
            if !open {
                st.close_tab_now(tab);
            }
            let target = Some(("GW".to_owned(), "test-model".to_owned()));
            let next = st.continue_in_native_target(&source, "Go on.", target, None, None).unwrap();
            assert_eq!(mode_of(&st, next), mode, "handed over, open: {open}");
            st.close_tab_now(next);
        }

        // Another folder: what was for the first one stays there.
        let other = scratch.join("other");
        std::fs::create_dir_all(&other).unwrap();
        st.move_closed_native_session(Instant::now(), &id, &other);
        st.drain_native_open_jobs();
        let moved = st.native_tab_of(&id).expect("moved").id;
        assert_eq!(mode_of(&st, moved), mode.in_another_folder());
        st.close_tab_now(moved);
    }
}
