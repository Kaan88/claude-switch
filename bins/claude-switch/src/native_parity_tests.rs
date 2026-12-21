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

fn write_native_transcript(roots: &Roots, cwd: &Path, id: &str, prompt: &str, reply: &str, model: &str) -> PathBuf {
    let file = config::native_history(roots, cwd, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let lines = [
        serde_json::json!({
            "type": "user",
            "uuid": "u1",
            "timestamp": "2026-12-20T10:00:00.000Z",
            "sessionId": id,
            "cwd": cwd.to_string_lossy(),
            "gitBranch": "feat/native-parity",
            "isSidechain": false,
            "version": "claude-switch-native",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}
        }),
        serde_json::json!({
            "type": "assistant",
            "uuid": "a1",
            "parentUuid": "u1",
            "timestamp": "2026-12-20T10:00:05.000Z",
            "sessionId": id,
            "cwd": cwd.to_string_lossy(),
            "isSidechain": false,
            "version": "claude-switch-native",
            "nativeEndpoint": "Gateway",
            "message": {
                "role": "assistant",
                "id": "msg_1",
                "model": model,
                "content": [{"type": "text", "text": reply}],
                "usage": {"input_tokens": 1200, "output_tokens": 350}
            }
        }),
    ];
    let body = lines.iter().map(|v| format!("{v}\n")).collect::<String>();
    std::fs::write(&file, body).unwrap();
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
    for claude_only in ["Open in CLI", "Open in Desktop", "Open as…", "Open a copy"] {
        assert!(!labels.contains(&claude_only), "account/CLI item {claude_only:?} must not appear for native");
    }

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
    st.set_tab_handover_point(
        Instant::now(),
        tab_id,
        Some(claude_switch_core::compact::HardPoint::Percent(80)),
    );
    assert_eq!(
        st.tabs.get(tab_id).unwrap().auto.point,
        Some(claude_switch_core::compact::HardPoint::Percent(80))
    );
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
    let old_file = write_native_transcript(&roots, &project, id, "Work in A", "Done in A.", "test-model");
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
    let mixed = crate::tabs::OpenCodeWork {
        native_tabs: 1,
        opencode_tabs: 1,
        drafts: 2,
        ..Default::default()
    };
    let mixed_warn = mixed.close_warning();
    assert!(mixed_warn.contains("unsent drafts"));
}
