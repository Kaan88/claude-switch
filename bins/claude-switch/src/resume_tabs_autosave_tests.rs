use std::collections::VecDeque;

use super::super::{Entry, READ_FAILS, decode, saved_id};
use super::*;
use crate::source::Source;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::winfile::RestoreTabs;
use claude_switch_core::App;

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
        cwd: crate::testing::native("C:/a").into(),
        active: false,
        chat: None,
        opencode: false,
        opencode_chat: None,
        parked_chat: None,
        opencode_companion: None,
        panes: None,
        draft: None,
        rename: None,
        offered: 0,
        unverified: false,
        engine: None,
        expected_owner: None,
        approval: None,
        chosen_folder: None,
        folder_default: None,
        handover_point: None,
        handover_continue_in: None,
        native: None,
        native_requests: Default::default(),
        native_has_history: None,
        native_history_file: None,
        native_folder_id: None,
        native_upgraded: false,
    }
}

#[test]
fn dismissing_the_next_manual_batch_does_not_discard_a_previously_failed_draft() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-manual-dismiss");
    let failed = crate::view::chat::Draft { text: "keep this one".into(), ..Default::default() };
    app.restore.kept.push(Entry { draft: Some(failed.clone()), ..row(A) });
    app.restore.deferred.push_back(Entry { offered: super::super::offer::MANUAL, ..row(B) });
    app.dismiss_tab_restore();
    let rows = decode(&super::super::disk::read(&file).unwrap());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].draft.as_ref(), Some(&failed));
}

#[test]
fn replacing_a_private_receipt_preserves_its_still_existing_ancestor() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-receipt-chain");
    let grandparent = "terminal-tabs-window-1-1.json";
    let parent = "terminal-tabs-window-2-1.json";
    let gp = file.with_file_name(grandparent);
    std::fs::write(&gp, encode([row(A)])).unwrap();
    let held = claude_switch_core::hold_lock(&gp.with_extension("json.lock")).unwrap();
    let receipt = super::super::disk::with_receipts(encode([row(B)]), &[grandparent.to_owned()].into());
    std::fs::write(file.with_file_name(parent), receipt).unwrap();
    app.load_tab_restore();
    app.dismiss_tab_restore();
    drop(held);
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert!(next.restore.pending.is_empty());
}

#[test]
fn two_window_close_keeps_only_the_second_windows_unsent_work() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-second-close-text");
    std::fs::write(&file, encode([row(A)])).unwrap();
    app.source = Source::Demo;
    let tab = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "unsent in second window".into(), ..Default::default() };
    box_of(&mut app, tab).restore_draft(draft.clone());
    app.source = app_source(&file);
    app.restore.second_window = true;
    open_tab(&mut app, B);
    assert!(app.exit_saves().is_ok());
    app.autosave_closed();
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert_eq!(next.restore.pending.len(), 2);
    assert!(next.restore.pending.iter().any(|r| r.fresh() && r.draft.as_ref() == Some(&draft)));
    assert!(!next.restore.pending.iter().any(|r| r.id == B));
}

#[test]
fn two_window_takeover_inherits_side_files_and_the_owners_restore_preference() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-inherit-side");
    std::fs::write(&file, encode([row(A)])).unwrap();
    std::fs::write(app.source.window_file().unwrap(), "restore_tabs=ask\n").unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), encode([row(B)])).unwrap();
    app.win_file.restore_tabs = RestoreTabs::Never;
    app.restore.second_window = true;
    app.inherit_tab_restore();
    assert_eq!(app.win_file.restore_tabs, RestoreTabs::Ask);
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [A, B]);
}

#[test]
fn restoring_private_and_owner_native_rows_keeps_both_drafts_and_each_held_message() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-native-two-window-restore");
    let native = |draft: &str, id: &str, text: &str| {
        serde_json::json!({
            "kind": "native", "folder": file.parent().unwrap(), "active": false,
            "session": A, "endpoint": "Test", "model": "sonnet", "hasHistory": false, "draft": draft,
            "unsent": [{"id": "common", "text": "shared"}, {"id": id, "text": text}],
        })
    };
    let owner = native("owner draft", "owner", "owner held");
    let reader = native("reader draft", "reader", "reader held");
    std::fs::write(&file, serde_json::json!([owner.clone(), owner]).to_string()).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), serde_json::json!([reader]).to_string())
        .unwrap();
    let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
    app.config.native_agent.endpoints = vec![Endpoint {
        name: "Test".into(),
        base_url: model.url.clone(),
        format: NativeFormat::Anthropic,
        key_env: None,
        env_origin_unverified: false,
        provider: None,
        chatgpt: false,
        cold_minutes: None,
        models: vec![NativeModel {
            id: "sonnet".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            default_effort: None,
        }],
    }];
    app.load_tab_restore();
    assert_eq!(app.restore.pending.len(), 1);
    app.next_restore_tab(Instant::now());
    let native: Vec<_> =
        app.tabs.list.iter().filter(|t| t.native.is_some() || t.native_opening.is_some()).map(|t| t.id).collect();
    assert_eq!(native.len(), 1);
    // The native tab's session opens on a worker; its held prompts are adopted once it is ready.
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while !app.native_meter(native[0]).is_some_and(|meter| meter.idle.load(std::sync::atomic::Ordering::Relaxed)) {
        assert!(Instant::now() < deadline, "the native tab did not open");
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.drain_opencode_chats(Instant::now());
    }
    assert!(app.tabs.get(native[0]).unwrap().native.is_some());
    let pane = app.tabs.get(native[0]).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft().unwrap().prompt.full, "owner draft");
    let mut held: Vec<_> = pane.attach().unsent.into_iter().map(|u| u.text.full).collect();
    held.sort();
    assert_eq!(held, ["owner held", "reader draft", "reader held", "shared"]);
    assert!(model.model_requests().is_empty());
}

#[test]
fn merge_native_work_does_not_apply_other_folder_id_to_unverified_grants() {
    let cwd = std::path::PathBuf::from(crate::testing::native("C:/project"));
    let mut kept = Entry::native(
        cwd.clone(),
        false,
        crate::native_chat_tab::NativeTab {
            scheduled: None,
            session: "ses_merge_grants_1".into(),
            endpoint: "Test".into(),
            model: "sonnet".into(),
            mode: crate::native_chat_tab::NativeMode::Edits,
            effort: None,
            network: false,
        },
        Default::default(),
        0,
    );
    kept.native_folder_id = None;
    let mut other = Entry::native(
        cwd,
        false,
        crate::native_chat_tab::NativeTab {
            scheduled: None,
            session: "ses_merge_grants_1".into(),
            endpoint: "Test".into(),
            model: "sonnet".into(),
            mode: crate::native_chat_tab::NativeMode::Ask,
            effort: None,
            network: false,
        },
        Default::default(),
        0,
    );
    other.native_folder_id = Some("vol:12345".into());

    super::super::merge_native_work(&mut kept, &mut other);
    assert!(
        kept.native_folder_id.is_none(),
        "merging must not lend other snapshot's folder identity to kept snapshot's unverified permissions"
    );

    // Also verify native_of accepts ses_ and UUID ids and rejects other OpenCode-style ids.
    for good in ["ses_valid_123", A] {
        let json = serde_json::json!([{
            "kind": "native", "folder": crate::testing::native("C:/project"), "active": false,
            "session": good, "endpoint": "Test", "model": "sonnet",
        }])
        .to_string();
        assert_eq!(decode(&json).len(), 1, "native_of must accept {good:?}");
    }
    for bad in ["opencode_123", "plain-id", "ses_", "{11111111-0000-0000-0000-000000000000}"] {
        let json = serde_json::json!([{
            "kind": "native", "folder": crate::testing::native("C:/project"), "active": false,
            "session": bad, "endpoint": "Test", "model": "sonnet",
        }])
        .to_string();
        assert!(decode(&json).is_empty(), "native_of must reject non-native id {bad:?}");
    }
}

#[test]
fn two_window_conflict_cannot_delete_an_adopted_draft_that_is_not_in_the_private_file() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-adopt-conflict");
    let orphan = file.with_file_name("terminal-tabs-window-2-1.json");
    std::fs::write(&orphan, encode([row(B)])).unwrap();
    app.load_tab_restore();
    std::fs::write(&file, encode([row(A)])).unwrap();
    open_tab(&mut app, "33333333-0000-0000-0000-000000000000");
    app.checkpoint_input(Instant::now());
    assert!(app.autosave.blocked);
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert!(next.restore.pending.iter().any(|r| r.id == B));
}

#[test]
#[cfg(windows)]
fn restoring_a_fresh_row_launches_a_pty_and_delivers_its_draft_to_the_new_pane() {
    let Fixture { _scratch: _keep, file, .. } = fixture("cs-fresh-pty");
    let mut app = AppState::new(app_source(&file), None, Default::default());
    let draft = crate::view::chat::Draft { text: "do not send this".into(), ..Default::default() };
    let fresh = Entry {
        id: String::new(),
        cwd: file.parent().unwrap().to_owned(),
        draft: Some(draft.clone()),
        active: true,
        chat: Some(true),
        ..row(A)
    };
    std::fs::write(&file, encode([fresh])).unwrap();
    app.load_tab_restore();
    app.scanned = true;
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    app.begin_tab_restore(Instant::now());
    assert!(!crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.get()));
    let tab = app.tabs.shown().unwrap();
    assert!(tab.term.pty.is_some());
    assert_eq!(tab.cwd.as_deref(), file.parent());
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.enabled);
    assert_eq!(chat.draft(), Some(draft));
}

#[cfg(windows)]
fn private_restore_fixture(name: &str) -> (Fixture, std::path::PathBuf, mdshared_app::update::Version) {
    use crate::cc_update::own;
    let mut fixture = fixture(name);
    fixture.app = AppState::new(app_source(&fixture.file), None, Default::default());
    let own = own::Own::at(fixture.app.source.roots().unwrap());
    let stage = own.stage().unwrap();
    let program = own::Own::staged_program(&stage);
    std::fs::write(&program, "@echo 2.1.340 (Claude Code)\r\n").unwrap();
    let version = "2.1.340".parse().unwrap();
    own::record_for_test(&program, &version).unwrap();
    own.publish(&Default::default(), false, stage, &version).unwrap();
    fixture.app.config.updates.claude_code = false;
    fixture.app.config.updates.own_copy = true;
    fixture.app.cc_follow_own();
    (fixture, program, version)
}

#[test]
#[cfg(windows)]
fn terminal_restore_keeps_the_row_until_the_private_version_probe_finishes() {
    use crate::cc_update::own;

    let (Fixture { _scratch: _keep, mut app, file }, program, version) =
        private_restore_fixture("cs-restore-version-probe");
    let finish = own::hold_version_probe_for_test(&program, version);
    let draft = crate::view::chat::Draft { text: "keep this draft".into(), ..Default::default() };
    let fresh = Entry {
        id: String::new(),
        cwd: file.parent().unwrap().to_owned(),
        draft: Some(draft.clone()),
        active: true,
        chat: Some(true),
        ..row(A)
    };
    std::fs::write(&file, encode([fresh.clone()])).unwrap();
    app.load_tab_restore();
    app.scanned = true;
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    app.begin_tab_restore(Instant::now());
    assert!(app.restore.started && app.restore.pause.is_some());
    assert_eq!(app.rows_to_save(vec![]), std::slice::from_ref(&fresh));
    assert!(app.restore.failures.is_empty());
    assert!(app.tabs.shown().is_none());
    assert!(!app.drain_stream_tabs(Instant::now()));
    assert_eq!(app.rows_to_save(vec![]), std::slice::from_ref(&fresh));

    app.dialog = Some(crate::dialogs::Dialog::About);
    std::thread::spawn(finish).join().unwrap();
    assert!(!app.drain_stream_tabs(Instant::now()));
    app.dialog = None;
    assert!(app.cc_after_event(Instant::now()));
    assert!(app.restore.pending.is_empty() && !app.restore.started);
    let tab = app.tabs.shown().unwrap();
    assert!(tab.term.pty.is_some());
    assert_eq!(tab.pane.as_ref().unwrap().chat.draft(), Some(draft));
    own::follow(None, false);
}

#[cfg(windows)]
fn fresh_terminal(file: &std::path::Path, draft: &str) -> Entry {
    Entry {
        id: String::new(),
        cwd: file.parent().unwrap().to_owned(),
        draft: Some(crate::view::chat::Draft { text: draft.into(), ..Default::default() }),
        engine: Some(crate::stream_tab::SavedEngine::Terminal),
        ..row(A)
    }
}

#[test]
#[cfg(windows)]
fn a_reread_during_verification_only_defers_the_timed_out_row() {
    use crate::cc_update::own;

    let (Fixture { _scratch: _keep, mut app, file }, program, _) = private_restore_fixture("cs-reread-hash");
    let time_out = own::hold_hash_timeout_for_test(&program);
    let fresh = fresh_terminal(&file, "keep the paused tab's draft");
    app.restore.pending.push_back(fresh.clone());
    app.scanned = true;
    app.begin_tab_restore(Instant::now());
    assert!(app.restore.pause.is_some());

    let opencode = Entry::opencode(file.parent().unwrap().to_owned(), false);
    std::fs::write(&file, encode([opencode.clone(), fresh.clone()])).unwrap();
    app.restore.load_snapshot_retrying(&file).unwrap();
    app.offer_loaded();
    assert_eq!(app.restore.pending.front(), Some(&opencode));
    assert_eq!(app.rows_to_save(vec![]), [fresh.clone(), opencode.clone()]);

    app.source = Source::Demo;
    time_out();
    assert!(app.continue_paused_restore(Instant::now()));
    let reopened: Vec<_> = app.tabs.list.iter().filter_map(|tab| tab.opencode.as_deref()).collect();
    assert_eq!(reopened, [opencode.cwd.as_path()]);
    assert_eq!(app.restore.kept, [fresh]);
    own::follow(None, false);
}

#[test]
#[cfg(windows)]
fn terminal_restore_shares_one_hash_timeout_and_rechecks_on_the_next_retry() {
    use crate::cc_update::own;

    let (Fixture { _scratch: _keep, mut app, file }, program, version) = private_restore_fixture("cs-batch-hash");
    let time_out = own::hold_hash_timeout_for_test(&program);
    let first = fresh_terminal(&file, "first draft");
    let second = fresh_terminal(&file, "second draft");
    app.restore.pending = [first.clone(), second.clone()].into();
    app.scanned = true;
    app.begin_tab_restore(Instant::now());
    assert!(app.restore.pause.is_some());

    time_out();
    assert!(app.continue_paused_restore(Instant::now()));
    assert!(!app.restore.started && app.restore.pause.is_none(), "the batch waits on no second hash");
    assert_eq!(app.restore.kept, [first, second]);
    assert!(app.tabs.list.is_empty());

    // A fresh probe can reserve the same executable, and the explicit retry waits for it.
    let finish = own::hold_version_probe_for_test(&program, version);
    app.begin_tab_restore(Instant::now());
    assert!(app.restore.pause.is_some());
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    finish();
    assert!(app.continue_paused_restore(Instant::now()));
    assert!(app.tabs.list.iter().any(|tab| tab.term.pty.is_some()));
    own::follow(None, false);
}

#[test]
#[cfg(windows)]
fn startup_restore_checks_the_saved_owner_again_after_private_version_verification() {
    use crate::cc_update::own;
    use crate::dialogs::{Dialog, Pending};
    use crate::stream_tab::SavedEngine;

    let scratch = crate::testing::Scratch::created("cs-restore-owner-after-probe");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    let own = own::Own::at(app.source.roots().unwrap());
    let stage = own.stage().unwrap();
    let program = own::Own::staged_program(&stage);
    std::fs::write(&program, "@echo 2.1.340 (Claude Code)\r\n").unwrap();
    let version = "2.1.340".parse().unwrap();
    own::record_for_test(&program, &version).unwrap();
    own.publish(&Default::default(), false, stage, &version).unwrap();
    let finish = own::hold_version_probe_for_test(&program, version);
    app.config.updates.claude_code = false;
    app.config.updates.own_copy = true;
    app.cc_follow_own();

    let saved = Entry {
        account: "work".into(),
        cwd: app.sessions[app.by_id[A]].cwd.clone(),
        active: true,
        engine: Some(SavedEngine::Terminal),
        expected_owner: Some("u-work".into()),
        ..row(A)
    };
    let file = path(&app.source).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, encode([saved.clone()])).unwrap();
    app.win_file.restore_tabs = RestoreTabs::Always;
    app.load_tab_restore();
    let now = Instant::now();
    assert!(app.restore_tabs_if_always(now));
    assert!(matches!(app.dialog.take(), Some(Dialog::Confirm { then: Pending::RestoreTab, .. })));
    app.confirm_restore_tab(now, true);
    assert!(matches!(app.restore.pause, Some(super::super::RestorePause::Version(..))));
    assert_eq!(app.restore.paused_row().map(|entry| entry.target()), Some(saved.target()));
    assert!(app.tabs.is_empty());
    assert!(!app.continue_paused_restore(now));

    std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
    std::thread::spawn(finish).join().unwrap();
    assert!(app.cc_after_event(Instant::now()));
    app.settle_profile_jobs(Instant::now());
    assert!(app.restore.pending.is_empty() && app.restore.pause.is_none() && !app.restore.started);
    assert!(app.tabs.is_empty());
    assert!(app.toasts.find(|t| t.contains("Work") && t.contains("no longer signed in")).is_some());
    own::follow(None, false);
}

fn restore_waiting_json_tab(app: &mut AppState, draft: Option<crate::view::chat::Draft>) -> u64 {
    restore_json_with_owner(app, draft, Some("u-work"))
}

fn restore_json_with_owner(app: &mut AppState, draft: Option<crate::view::chat::Draft>, owner: Option<&str>) -> u64 {
    let session = app.sessions[app.by_id[A]].clone();
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&session.cwd);
    let saved = Entry {
        account: "work".into(),
        cwd: session.cwd.clone(),
        chat: Some(true),
        draft,
        engine: Some(crate::stream_tab::SavedEngine::Json),
        expected_owner: owner.map(str::to_owned),
        ..row(A)
    };
    assert!(app.try_restore(&saved, &session).is_none());
    app.tabs.active.unwrap()
}

/// A new window using the same accounts and on-disk transcripts as the one that saved the tabs.
fn restart_owner_fixture(before: AppState) -> AppState {
    let mut after = AppState::new(before.source.clone(), None, Default::default());
    after.config = before.config.clone();
    drop(before);
    let scan = after.source.scan(&after.config, &mut claude_switch_core::sessions::ScanCache::default());
    after.apply_scan(scan);
    after.refresh_launch_profiles_for_test();
    after
}

#[test]
fn saved_foreign_approval_asks_again_and_cancel_never_resumes_under_either_engine() {
    use crate::dialogs::{self, Dialog, Pending};
    use crate::stream_tab::SavedEngine;
    for engine in [SavedEngine::Json, SavedEngine::Terminal] {
        let scratch = crate::testing::Scratch::created("foreign-cancel");
        let (mut app, _) = crate::testing::owner_session(&scratch, A);
        let i = app.by_id[A];
        app.sessions[i].owner_uuid = Some("u-main".into());
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let saved = Entry {
            account: "work".into(),
            cwd: app.sessions[i].cwd.clone(),
            active: true,
            engine: Some(engine),
            approval: Some(super::super::SavedApproval::Approved(app.resume_approval(A, "work", None))),
            ..row(A)
        };
        app.restore.pending = decode(&encode([saved]));
        let now = Instant::now();
        app.begin_tab_restore(now);
        let Some(Dialog::Confirm { then: then @ Pending::AccountCopy(_), .. }) = &app.dialog else {
            panic!("missing account decision")
        };
        assert!(!then.ok_is_primary());
        assert!(app.tabs.is_empty() && app.streams.spawned.is_none());
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
        assert!(!app.restore.started && app.tabs.is_empty() && app.streams.spawned.is_none());
    }
}

/// A tab the user opened "as Work" before the session's owner was known resumed the original.
/// Reopened, it starts as a copy; with another login on Work since, that needs a new yes.
#[test]
fn a_restored_tab_with_a_picked_account_starts_as_a_copy_unless_the_login_changed() {
    use crate::dialogs::{Dialog, Pending};
    for same_login in [true, false] {
        let scratch = crate::testing::Scratch::created("picked-restore");
        let (mut app, _) = crate::testing::owner_session(&scratch, A);
        let i = app.by_id[A];
        let cwd = app.sessions[i].cwd.clone();
        app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
        app.config.chat.trust(&cwd);
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        app.sessions[i].owner_uuid = None;
        let mut picked = app.chosen_approval(A, "work");
        if !same_login {
            picked.login = claude_switch_core::accounts::LiveUuid::Known(Some("u-before".into()));
        }
        app.sessions[i].owner_uuid = Some("u-main".into());
        let saved = Entry {
            account: "work".into(),
            cwd,
            active: true,
            chat: Some(true),
            engine: Some(crate::stream_tab::SavedEngine::Json),
            approval: Some(super::super::SavedApproval::Approved(picked)),
            ..row(A)
        };
        app.restore.pending = decode(&encode([saved]));
        let now = Instant::now();
        app.begin_tab_restore(now);
        app.settle_profile_jobs(now);
        app.drain_stream_tabs(now);
        if same_login {
            assert!(app.dialog.is_none());
            let copy = saved_id(app.tabs.shown().unwrap(), false).unwrap().clone();
            let args = &app.streams.spawned.as_ref().unwrap().args;
            assert!(args.windows(5).any(|a| a == ["--resume", A, "--fork-session", "--session-id", &copy]));
            assert_eq!(app.copy_undos.len(), 1);
        } else {
            assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), .. })));
            assert!(app.tabs.is_empty() && app.streams.spawned.is_none());
        }
    }
}

#[test]
fn a_waiting_tab_opened_as_a_picked_account_becomes_a_copy_without_a_question() {
    let scratch = crate::testing::Scratch::created("picked-waiting");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let waiting = restore_waiting_json_tab(&mut app, None);
    let i = app.by_id[A];
    app.sessions[i].owner_uuid = Some("u-main".into());
    let now = Instant::now();
    app.open_json_with(now, A, "work".into(), true);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    assert!(app.dialog.is_none());
    assert!(app.streams.spawned.as_ref().unwrap().args.iter().any(|a| a == "--fork-session"));
    assert!(app.tabs.get(waiting).is_none(), "nothing unsent waited in it");
    assert_eq!((app.tabs.list.len(), app.copy_undos.len()), (1, 1));
}

#[test]
fn saved_foreign_approval_can_restore_the_original_as_its_owner() {
    use crate::dialogs::{self, Dialog, Pending};
    let scratch = crate::testing::Scratch::created("foreign-owner");
    let (app, _) = crate::testing::owner_session(&scratch, A);
    let main = claude_switch_core::account(&app.config, "main").unwrap();
    let profile = claude_switch_core::accounts::claude_json(app.source.roots().unwrap(), main);
    let marker = main.cli_dir.join("fixture-marker");
    std::fs::write(&marker, "").unwrap();
    std::fs::rename(marker, main.cli_dir.join(".credentials.json")).unwrap();
    std::fs::write(profile, r#"{"oauthAccount":{"accountUuid":"u-main"}}"#).unwrap();
    let mut app = restart_owner_fixture(app);
    let cwd = app.sessions[app.by_id[A]].cwd.clone();
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&cwd);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    app.restore.pending.push_back(Entry {
        cwd,
        active: true,
        chat: Some(true),
        engine: Some(crate::stream_tab::SavedEngine::Json),
        approval: Some(super::super::SavedApproval::Approved(app.resume_approval(A, "main", None))),
        ..row(A)
    });
    let now = Instant::now();
    app.begin_tab_restore(now);
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), .. })));
    dialogs::click(&mut app, now, dialogs::OPEN_OWNER, 0.0);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    let args = &app.streams.spawned.as_ref().unwrap().args;
    assert!(args.windows(2).any(|args| args == ["--resume", A]));
    assert!(!args.iter().any(|a| a == "--fork-session"));
    assert_eq!(app.tabs.shown().unwrap().account.as_deref(), Some("work"));
}

#[test]
fn saved_foreign_approval_forks_and_pending_adoption_survives_restart() {
    restore_pending_account_copy(false);
    restore_pending_account_copy(true);
}

fn restore_pending_account_copy(saved_before_spawn: bool) {
    use crate::dialogs::{self, Dialog, Pending};
    use crate::stream_tab::SavedEngine;
    use claude_switch_core::delete::FolderBin;
    let scratch = crate::testing::Scratch::created("foreign-restart");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    let i = app.by_id[A];
    let original = app.sessions[i].file.clone();
    let cwd = app.sessions[i].cwd.clone();
    let history = |id: &str, login: &str| {
        let owner = serde_json::json!({"type":"session-owner","accountUuid":login});
        let turn = serde_json::json!({"type":"user","uuid":"first","parentUuid":null,"sessionId":id,"cwd":cwd,"entrypoint":"cli","message":{"role":"user","content":"hello"}});
        format!("{owner}\n{turn}\n")
    };
    std::fs::write(&original, history(A, "u-main")).unwrap();
    app.sessions[i].owner_uuid = Some("u-main".into());
    app.toggle_pin(i);
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&cwd);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let saved = Entry {
        account: "work".into(),
        cwd: cwd.clone(),
        active: true,
        chat: Some(true),
        engine: Some(SavedEngine::Json),
        draft: Some(crate::view::chat::Draft { text: "unsent".into(), ..Default::default() }),
        approval: Some(super::super::SavedApproval::Approved(app.resume_approval(A, "work", None))),
        ..row(A)
    };
    app.restore.pending = decode(&encode([saved]));
    let now = Instant::now();
    app.begin_tab_restore(now);
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), .. })));
    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    let t = app.tabs.shown().unwrap();
    assert!(t.stream.is_some(), "expected JSON");
    let copy = saved_id(t, false).unwrap().clone();
    let args = &app.streams.spawned.as_ref().unwrap().args;
    assert!(args.windows(5).any(|args| args == ["--resume", A, "--fork-session", "--session-id", &copy]));
    let mut snapshot = super::super::snapshot(&app.tabs);
    if saved_before_spawn {
        // A crash after launch may leave only the autosave from the waiting tab.
        let Some(super::super::SavedApproval::Approved(a)) = &mut snapshot[0].approval else { panic!() };
        a.source = Some(A.into());
        a.transcript_owner = Some("u-main".into());
    }
    let saved = encode(snapshot);
    assert!(saved.contains("accountCopy") && saved.contains("unsent"));
    let dest = original.with_file_name(format!("{copy}.jsonl"));
    let fork = serde_json::json!({"type":"derived-from","sessionId":copy,"sessions":[{"id":A,"via":"fork"}]});
    std::fs::write(&dest, format!("{fork}\n{}", history(&copy, "u-work"))).unwrap();
    let mut after = restart_owner_fixture(app);
    let bin = std::sync::Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    after.recycle = bin.clone();
    after.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    after.restore.pending = decode(&saved);
    after.begin_tab_restore(now);
    if matches!(after.dialog, Some(Dialog::Confirm { then: Pending::RestoreTab, .. })) {
        dialogs::click(&mut after, now, dialogs::OK, 0.0);
    }
    after.settle_profile_jobs(now);
    after.drain_stream_tabs(now);
    let tab = after.tabs.shown().unwrap();
    assert_eq!(saved_id(tab, false), Some(&copy));
    assert_eq!(tab.pane.as_ref().unwrap().chat.draft().unwrap().text, "unsent");
    assert!(tab.resume_approval.as_ref().unwrap().account_copy.is_some());
    assert!(!after.streams.spawned.as_ref().unwrap().args.iter().any(|a| a == "--fork-session"));
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while !after.adopt_account_copies() {
        assert!(Instant::now() < deadline && !after.compact.copy_checks.is_empty());
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    after.settle_delete_jobs(now);
    assert!(after.marks.pinned(&copy));
    assert!(!original.exists() && dest.exists() && !bin.moved().is_empty());
    assert!(!encode(super::super::snapshot(&after.tabs)).contains("accountCopy"));
}

#[test]
fn a_waiting_json_resume_refuses_after_the_activity_poll_finds_a_new_owner() {
    use std::io::Write as _;

    let scratch = crate::testing::Scratch::created("cs-indexed-owner-before-spawn");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let now = Instant::now();
    app.open_now(now, A, "work", App::Cli, true, true);
    let tab = app.tabs.active.unwrap();
    assert!(app.tabs.get(tab).unwrap().waiting_to_resume());
    crate::dialogs::click(&mut app, now, crate::dialogs::CANCEL, 0.0);
    app.show_sessions();

    let session = &app.sessions[app.by_id[A]];
    let (file, cwd) = (session.file.clone(), session.cwd.clone());
    writeln!(
        std::fs::OpenOptions::new().append(true).open(&file).unwrap(),
        r#"{{"type":"session-owner","accountUuid":"u-new-owner"}}"#
    )
    .unwrap();
    let files =
        [(A.into(), (file, app.grouping.transcript_stamps[A], app.grouping.transcript_tails.get(A).copied()))].into();
    let activity = app.source.activity(&app.config, files, [A.into()].into(), false);
    assert!(app.apply_activity(activity));
    assert_eq!(app.indexed_owner(A), Some("u-new-owner"));

    app.config.chat.trust(&cwd);
    app.show_tab(tab);
    assert!(!app.start_stream_tab(tab, now));
    assert!(app.streams.spawned.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("owner changed"));
    assert!(!claude_switch_core::launch::history_file(app.source.roots().unwrap()).exists());
}

#[test]
fn the_waiting_owner_gate_uses_a_matching_large_profile_cache_and_caps_a_changed_profile() {
    for changed in [false, true] {
        let scratch = crate::testing::Scratch::created("cs-waiting-owner-profile-cap");
        let (mut app, login) = crate::testing::owner_session(&scratch, A);
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let tab = restore_waiting_json_tab(&mut app, None);
        if !changed {
            use std::io::Read as _;
            let mut large = std::fs::OpenOptions::new().append(true).open(&login).unwrap();
            std::io::copy(&mut std::io::repeat(b' ').take(33 * 1024 * 1024), &mut large).unwrap();
        } else {
            std::fs::OpenOptions::new().write(true).open(&login).unwrap().set_len(33 * 1024 * 1024).unwrap();
        }
        assert!(!app.start_stream_tab(tab, Instant::now()), "a stamp miss waits for a worker");
        assert!(app.streams.spawned.is_none());
        app.settle_profile_jobs(Instant::now());
        assert_eq!(app.start_stream_tab(tab, Instant::now()), !changed);
        assert_eq!(app.streams.spawned.is_some(), !changed);
        if changed {
            assert!(app.info.as_ref().unwrap().message().contains("approved login"));
        }
    }
}

#[test]
fn a_chosen_replacement_is_restored_before_the_waiting_child_starts() {
    let scratch = crate::testing::Scratch::created("cs-json-folder-after-restart");
    let (mut before, _) = crate::testing::owner_session(&scratch, A);
    let old = before.sessions[before.by_id[A]].cwd.clone();
    std::fs::remove_dir(&old).unwrap();
    let chosen = scratch.join("replacement");
    std::fs::create_dir(&chosen).unwrap();
    // Chat starts in the resolved folder; macOS's temp folder is reached through a link.
    let chosen = claude_switch_core::config::resolve_trust_dir(&chosen).unwrap();
    before.config.embedded_terminal = true;
    before.win_file.chat_default = true;
    before.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    before.open_now(Instant::now(), A, "work", App::Cli, false, false);
    let Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::FolderGone(then), .. }) =
        before.dialog.take()
    else {
        panic!("expected the missing-folder choice");
    };
    before.session_folder_picked(Instant::now(), A.into(), chosen.clone(), Some(*then));
    assert!(before.tabs.shown().unwrap().waiting_to_resume());
    assert!(before.marks.folder(A).is_none());
    let text = encode(super::super::snapshot(&before.tabs));

    let mut after = restart_owner_fixture(before);
    assert_eq!(after.sessions[after.by_id[A]].cwd, old);
    after.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    after.config.chat.trust(&chosen);
    after.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    after.restore.pending = super::super::decode(&text);
    let now = Instant::now();
    after.begin_tab_restore(now);
    if matches!(after.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::RestoreTab, .. })) {
        crate::dialogs::click(&mut after, now, crate::dialogs::OK, 0.0);
    }
    assert_eq!(after.tabs.shown().unwrap().cwd.as_deref(), Some(chosen.as_path()));
    assert!(after.marks.folder(A).is_none());
    let key = claude_switch_core::sessions::folder_key(&chosen);
    assert!(after.marks.folder_default_parts(&key).is_none());
    assert!(after.drain_stream_tabs(now));
    assert!(after.streams.spawned.is_some());
    assert_eq!(after.marks.folder(A), chosen.to_str());
    assert_eq!(after.marks.folder_default_parts(&key), Some((Some("work"), App::Cli)));
}

#[test]
fn a_copy_can_use_a_valid_profile_over_the_old_window_read_limit() {
    use std::io::Read as _;

    let scratch = crate::testing::Scratch::created("cs-copy-large-profile");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    let cwd = app.sessions[app.by_id[A]].cwd.clone();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&cwd);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));

    let mut profile = std::fs::OpenOptions::new().append(true).open(&login).unwrap();
    std::io::copy(&mut std::io::repeat(b' ').take(33 * 1024 * 1024), &mut profile).unwrap();
    drop(profile);
    let now = Instant::now();
    app.open_copy(now, A);
    assert!(app.streams.spawned.is_none() && app.launch_profiles.busy());
    app.settle_profile_jobs(now);
    if matches!(app.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::Copy { .. }, .. })) {
        crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    }
    let spawn = app.streams.spawned.as_ref().expect("the stamped login permits the fork");
    assert!(spawn.args.windows(2).any(|pair| pair[0] == "--resume" && pair[1] == A));
    assert!(spawn.args.iter().any(|arg| arg == "--fork-session"));
}

#[test]
fn accepting_a_fallback_copy_rechecks_the_source_and_login_from_the_question() {
    use crate::dialogs::{self, Dialog, Pending};

    for change_login in [true, false] {
        let scratch = crate::testing::Scratch::created("cs-fallback-copy-approval");
        let (mut app, login) = crate::testing::owner_session(&scratch, A);
        let cwd = app.sessions[app.by_id[A]].cwd.clone();
        app.remember_folder_open(&cwd, "work", App::Cli);
        app.config.embedded_terminal = true;
        app.win_file.chat_default = true;
        app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
        app.config.chat.trust(&cwd);
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        app.sessions[app.by_id[A]].owner_uuid = Some("u-source".into());
        let main = claude_switch_core::account(&app.config, "main").unwrap();
        let profile = claude_switch_core::accounts::claude_json(app.source.roots().unwrap(), main);
        std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
        std::fs::File::create(profile).unwrap().set_len(33 * 1024 * 1024).unwrap();

        let now = Instant::now();
        app.open_copy(now, A);
        app.settle_profile_jobs(now);
        let Some(Dialog::Confirm { then: Pending::Copy { approval: Some(approval), .. }, .. }) = &app.dialog else {
            panic!("expected the fallback copy confirmation");
        };
        assert_eq!(approval.transcript_owner.as_deref(), Some("u-source"));
        assert_eq!(approval.login, claude_switch_core::accounts::LiveUuid::Known(Some("u-work".into())));
        if change_login {
            std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-other-login"}}"#).unwrap();
        } else {
            app.sessions[app.by_id[A]].owner_uuid = Some("u-other-owner".into());
        }
        dialogs::click(&mut app, now, dialogs::OK, 0.0);
        app.settle_profile_jobs(now);
        assert!(app.streams.spawned.is_none() && app.tabs.is_empty());
        let message = app.info.as_ref().unwrap().message();
        assert!(message.contains(if change_login { "approved login" } else { "owner changed" }), "{message}");
    }
}

#[cfg(windows)]
#[test]
fn a_copy_first_started_in_terminal_saves_an_approval_for_the_copy_alone() {
    use crate::dialogs::{self, Dialog, Pending};

    let scratch = crate::testing::Scratch::created("cs-copy-first-starts-terminal");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    let now = Instant::now();
    app.copy_now_then(now, A, "work", false, true, true);
    let tab = app.tabs.shown().unwrap();
    let id = tab.id;
    let copy = tab.session.clone().unwrap();
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(_), .. })));
    assert_eq!(tab.resume_approval.as_ref().unwrap().source.as_deref(), Some(A));
    dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);

    assert!(app.move_for_layout(id, false, now));
    app.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().restore_chat_layout(false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.wake_tab(id, now));
    let original = app.sessions[app.by_id[A]].file.clone();
    let cwd = &app.sessions[app.by_id[A]].cwd;
    let prompt = serde_json::json!({"type":"user", "cwd":cwd, "entrypoint":"cli",
        "message":{"role":"user","content":"copy"}});
    std::fs::write(original.with_file_name(format!("{copy}.jsonl")), format!("{prompt}\n")).unwrap();
    assert!(app.tabs.get(id).unwrap().term.pty.is_some());
    let saved = decode(&super::super::encode(super::super::rows(&app.tabs, false)));
    let row = saved.iter().find(|row| row.id == copy).unwrap();
    let approval = match &row.approval {
        Some(super::super::SavedApproval::Approved(approval)) => approval,
        other => panic!("missing saved copy approval: {other:?}"),
    };
    assert_eq!(approval.session, copy);
    assert!(approval.source.is_none() && approval.transcript_owner.is_none());

    app.tabs.close(id);
    std::fs::remove_file(original).unwrap();
    let scan = app.source.scan(&app.config, &mut claude_switch_core::sessions::ScanCache::default());
    app.apply_scan(scan);
    assert!(!app.by_id.contains_key(A));
    assert_eq!(app.check_restore(row).unwrap().id, copy);
}

#[cfg(windows)]
#[test]
fn a_fork_waiting_for_verification_rechecks_the_source_transcript_owner() {
    use crate::cc_update::own;
    use std::io::Write as _;

    let scratch = crate::testing::Scratch::created("cs-copy-source-after-probe");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    let cwd = app.sessions[app.by_id[A]].cwd.clone();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&cwd);
    let own = own::Own::at(app.source.roots().unwrap());
    let stage = own.stage().unwrap();
    let program = own::Own::staged_program(&stage);
    std::fs::write(&program, "@echo 2.1.340 (Claude Code)\r\n").unwrap();
    let version = "2.1.340".parse().unwrap();
    own::record_for_test(&program, &version).unwrap();
    own.publish(&Default::default(), false, stage, &version).unwrap();
    let finish = own::hold_version_probe_for_test(&program, version);
    app.config.updates.claude_code = false;
    app.config.updates.own_copy = true;
    app.cc_follow_own();

    let now = Instant::now();
    app.copy_now_then(now, A, "work", false, true, true);
    let tab = app.tabs.shown().unwrap();
    assert!(tab.waiting_to_resume() && tab.term.program.is_none());
    assert!(!app.drain_stream_tabs(now), "verification still holds the fork");

    let path = app.sessions[app.by_id[A]].file.clone();
    writeln!(
        std::fs::OpenOptions::new().append(true).open(&path).unwrap(),
        r#"{{"type":"session-owner","accountUuid":"u-new-source-owner"}}"#
    )
    .unwrap();
    let files =
        [(A.into(), (path, app.grouping.transcript_stamps[A], app.grouping.transcript_tails.get(A).copied()))].into();
    let activity = app.source.activity(&app.config, files, [A.into()].into(), false);
    assert!(app.apply_activity(activity));
    assert_eq!(app.indexed_owner(A), Some("u-new-source-owner"));

    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    std::thread::spawn(finish).join().unwrap();
    app.drain_stream_tabs(Instant::now());
    assert!(app.streams.spawned.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("owner changed"));
    own::follow(None, false);
}

#[test]
fn automatic_restore_reasks_a_cancelled_fallback_confirmation() {
    use crate::dialogs::{self, Dialog, Pending};

    let scratch = crate::testing::Scratch::created("cs-withdrawn-fallback-after-restart");
    let (mut before, login) = crate::testing::owner_session(&scratch, A);
    before.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let tab = restore_json_with_owner(&mut before, None, None);
    let cwd = before.sessions[before.by_id[A]].cwd.clone();
    before.remember_folder_open(&cwd, "work", App::Cli);
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-fallback"}}"#).unwrap();
    let main = claude_switch_core::account(&before.config, "main").unwrap();
    let profile = claude_switch_core::accounts::claude_json(before.source.roots().unwrap(), main);
    std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&main.cli_dir).unwrap();
    std::fs::write(main.cli_dir.join(".credentials.json"), "").unwrap();
    std::fs::File::create(profile).unwrap().set_len(33 * 1024 * 1024).unwrap();
    before.show_sessions();
    before.select(A);
    let now = Instant::now();
    before.command(now, crate::actions::OPEN_LAST, None);
    before.settle_profile_jobs(now);
    assert!(matches!(before.dialog, Some(Dialog::Confirm { then: Pending::OpenFallback { .. }, .. })));
    dialogs::click(&mut before, now, dialogs::CANCEL, 0.0);
    assert!(before.tabs.get(tab).unwrap().resume_withdrawn);
    assert!(before.streams.spawned.is_none());
    let file = path(&before.source).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, encode(super::super::snapshot(&before.tabs))).unwrap();
    // Even signing in again as the indexed owner cannot reinstate a withdrawn approval.
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-work"}}"#).unwrap();
    let mut after = restart_owner_fixture(before);
    after.win_file.restore_tabs = RestoreTabs::Always;
    after.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    after.config.chat.trust(&cwd);
    after.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    after.load_tab_restore();
    assert!(after.restore_tabs_if_always(now));
    assert!(matches!(after.dialog, Some(Dialog::Confirm { then: Pending::RestoreTab, .. })));
    assert!(after.tabs.is_empty());
    assert!(after.streams.spawned.is_none());
    dialogs::click(&mut after, now, dialogs::OK, 0.0);
    after.show_tab(after.tabs.list[0].id);
    assert!(after.drain_stream_tabs(now));
    assert!(after.streams.spawned.is_some());
}

#[test]
fn plain_open_binds_a_legacy_waiting_tab_before_trust_can_start_it() {
    use crate::dialogs::{self, Dialog, Pending};

    let scratch = crate::testing::Scratch::created("cs-bind-legacy-waiting-json");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let tab = restore_json_with_owner(&mut app, None, None);
    app.config.chat.trusted_folders.clear();
    app.show_sessions();
    app.select(A);
    let now = Instant::now();
    app.command(now, crate::actions::OPEN_LAST, None);
    assert_eq!(app.tabs.active, Some(tab));
    assert_eq!(app.tabs.get(tab).unwrap().expected_owner.as_deref(), Some("u-work"));
    app.drain_stream_tabs(now);
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == tab));

    std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    assert!(app.streams.spawned.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("no longer signed in"));
}

#[test]
fn the_resume_gate_refuses_a_changed_owner_when_shown_focused_or_retried() {
    for route in ["show", "open", "retry"] {
        let scratch = crate::testing::Scratch::created("cs-waiting-resume-gate");
        let (mut app, login) = crate::testing::owner_session(&scratch, A);
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let tab = restore_waiting_json_tab(&mut app, None);
        app.show_sessions();
        std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
        let now = Instant::now();
        match route {
            "show" => app.show_tab(tab),
            "open" => app.open(now, A, "work".into(), claude_switch_core::App::Cli),
            _ => assert!(!app.start_stream_tab(tab, now)),
        }
        app.drain_stream_tabs(now);
        app.settle_profile_jobs(now);
        if route == "retry" {
            assert!(!app.start_stream_tab(tab, now));
        } else {
            app.drain_stream_tabs(now);
        }
        assert!(app.streams.spawned.is_none(), "{route}");
        if route == "open" {
            assert!(matches!(
                app.dialog,
                Some(crate::dialogs::Dialog::Confirm {
                    then: crate::dialogs::Pending::ApproveWaitingResume { .. },
                    ..
                })
            ));
        } else {
            assert!(app.info.as_ref().unwrap().message().contains("no longer signed in"), "{route}");
        }
        let history = claude_switch_core::launch::history_file(app.source.roots().unwrap());
        assert!(!history.exists(), "{route} must not leave a reservation");
    }
}

#[test]
fn plain_open_asks_before_rebinding_a_waiting_tabs_approved_owner() {
    use crate::dialogs::{self, Dialog, Pending};

    let scratch = crate::testing::Scratch::created("cs-rebind-waiting-owner");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let tab = restore_json_with_owner(&mut app, None, None);
    let stale = app.resume_approval(A, "work", Some("u-older"));
    let waiting = app.tabs.get_mut(tab).unwrap();
    waiting.expected_owner = Some("u-older".into());
    waiting.resume_approval = Some(stale);
    app.show_sessions();
    app.select(A);
    let now = Instant::now();
    app.command(now, crate::actions::OPEN_LAST, None);
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::ApproveWaitingResume { .. }, .. })));
    assert_ne!(app.tabs.active, Some(tab));
    assert!(app.streams.spawned.is_none());

    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    app.drain_stream_tabs(now);
    assert_eq!(app.tabs.active, Some(tab));
    assert_eq!(app.tabs.get(tab).unwrap().expected_owner.as_deref(), Some("u-work"));
    assert!(app.streams.spawned.is_some());
}

#[test]
fn an_unverified_owner_cannot_start_a_waiting_fallback_without_its_exact_approval() {
    use crate::dialogs::{self, Dialog, Pending};
    use claude_switch_core::{App, accounts};

    let scratch = crate::testing::Scratch::created("cs-waiting-fallback-approval");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let tab = restore_json_with_owner(&mut app, None, None);
    let cwd = app.sessions[app.by_id[A]].cwd.clone();
    app.remember_folder_open(&cwd, "work", App::Cli);
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-fallback"}}"#).unwrap();
    let main = claude_switch_core::account(&app.config, "main").unwrap();
    let config = accounts::claude_json(app.source.roots().unwrap(), main);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&main.cli_dir).unwrap();
    std::fs::write(main.cli_dir.join(".credentials.json"), "").unwrap();
    std::fs::File::create(config).unwrap().set_len(33 * 1024 * 1024).unwrap();
    app.show_sessions();
    app.select(A);
    let now = Instant::now();
    app.command(now, crate::actions::OPEN_LAST, None);
    app.settle_profile_jobs(now);
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::OpenFallback { .. }, .. })));
    assert_ne!(app.tabs.active, Some(tab));
    dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
    app.show_tab(tab);
    app.drain_stream_tabs(now);
    assert!(app.streams.spawned.is_none(), "showing the tab does not grant the cancelled approval");

    app.command(now, crate::actions::OPEN_LAST, None);
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-replacement"}}"#).unwrap();
    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    assert!(app.streams.spawned.is_none(), "approval cannot carry over to a different login");

    app.command(now, crate::actions::OPEN_LAST, None);
    dialogs::click(&mut app, now, dialogs::OK, 0.0);
    app.drain_stream_tabs(now);
    assert!(app.streams.spawned.is_some());
}

fn write_running_session(app: &AppState) -> std::path::PathBuf {
    let pid = std::process::id();
    let sessions = app.source.roots().unwrap().primary_cli_dir().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let running = sessions.join(format!("{pid}.json"));
    let record = serde_json::json!({"pid": pid, "sessionId": A, "entrypoint": "cli"});
    std::fs::write(&running, record.to_string()).unwrap();
    running
}

#[test]
fn a_hidden_json_restore_reserves_at_spawn_and_refuses_a_session_opened_elsewhere() {
    let scratch = crate::testing::Scratch::created("cs-json-restore-reservation");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let tab = restore_waiting_json_tab(&mut app, None);
    app.show_tab(crate::tabs::SESSIONS);
    let roots = app.source.roots().unwrap().clone();
    let history = claude_switch_core::launch::history_file(&roots);
    assert!(!history.exists(), "creating a waiting tab must not reserve the session");

    let running = write_running_session(&app);
    app.show_tab(tab);
    assert!(app.drain_stream_tabs(Instant::now()));
    assert!(app.streams.spawned.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("already open"));

    std::fs::remove_file(running).unwrap();
    assert!(app.start_stream_tab(tab, Instant::now()));
    assert!(app.streams.spawned.is_some());
    let records: serde_json::Value = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert_eq!(records[A]["account"], "work");
    assert!(records[A]["at"].is_u64(), "the actual start commits the reservation");
}

#[test]
fn a_deferred_json_tab_whose_initial_reservation_expired_refuses_another_windows_reservation() {
    let scratch = crate::testing::Scratch::created("cs-json-restore-expired-race");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let roots = app.source.roots().unwrap().clone();
    let history = claude_switch_core::launch::history_file(&roots);
    // An old expired reservation from an earlier run is already in history.json.
    std::fs::create_dir_all(history.parent().unwrap()).unwrap();
    std::fs::write(&history, serde_json::json!({ A: { "account": "work", "at": 1u64 } }).to_string()).unwrap();

    let tab = restore_waiting_json_tab(&mut app, None);
    app.show_tab(crate::tabs::SESSIONS);

    // Another window opens the session while the restored JSON tab stays hidden, taking a fresh
    // launch reservation before Claude Code has even written its running-session record.
    let other_window = claude_switch_core::launch::reserve(&roots, &app.config, A, "work").unwrap();
    other_window.finish(true).unwrap();

    app.show_tab(tab);
    assert!(app.drain_stream_tabs(Instant::now()));
    assert!(app.streams.spawned.is_none(), "must not race the other window's launch reservation");
    let message = app.info.as_ref().unwrap().message();
    assert!(
        message.contains("already") || message.contains("opened a moment ago") || message.contains("started"),
        "unexpected refusal: {message}"
    );

    // Once the other window's reservation has expired (and no running record exists), starting
    // the tab succeeds and records its own reservation.
    std::fs::write(&history, serde_json::json!({ A: { "account": "work", "at": 1u64 } }).to_string()).unwrap();
    assert!(app.start_stream_tab(tab, Instant::now()));
    assert!(app.streams.spawned.is_some());
    let records: serde_json::Value = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert!(records[A]["at"].as_u64().unwrap() > 1, "spawn must write a fresh reservation");
}

#[test]
fn a_json_open_waiting_for_trust_reserves_only_at_spawn() {
    use crate::dialogs::{self, Dialog, Pending};

    for one_off in [false, true] {
        let scratch = crate::testing::Scratch::created("cs-json-open-trust-reservation");
        let (mut app, _) = crate::testing::owner_session(&scratch, A);
        app.config.embedded_terminal = true;
        app.win_file.chat_default = true;
        app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let now = Instant::now();
        if one_off {
            app.open_json_now(now, A, "work");
        } else {
            app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
            app.open_now(now, A, "work", claude_switch_core::App::Cli, true, true);
        }
        let tab = app.tabs.active.unwrap();
        assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == tab));
        let history = claude_switch_core::launch::history_file(app.source.roots().unwrap());
        assert!(!history.exists(), "waiting for trust must not record a launch");

        let running = write_running_session(&app);
        dialogs::click(&mut app, now, dialogs::OK, 0.0);
        assert!(app.streams.spawned.is_none());
        assert!(app.info.as_ref().unwrap().message().contains("already open"));
        assert!(!history.exists());

        std::fs::remove_file(running).unwrap();
        assert!(app.start_stream_tab(tab, now));
        let records: serde_json::Value = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
        assert_eq!(records[A]["account"], "work");
        assert!(records[A]["at"].is_u64());
    }
}

#[test]
fn opening_a_session_with_a_waiting_restored_json_tab_focuses_its_draft() {
    let scratch = crate::testing::Scratch::created("cs-focus-restored-json-draft");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    let draft = crate::view::chat::Draft { text: "Keep my restored draft".into(), ..Default::default() };
    let tab = restore_waiting_json_tab(&mut app, Some(draft.clone()));
    app.show_sessions();

    app.open(Instant::now(), A, "work".into(), claude_switch_core::App::Cli);
    assert_eq!(app.tabs.active, Some(tab));
    assert_eq!(app.tabs.list.len(), 1);
    assert!(app.dialog.is_none());
    assert_eq!(box_of(&mut app, tab).draft(), Some(draft));
    assert!(app.tabs.get(tab).unwrap().term.program.is_none());
}

#[test]
fn opening_as_another_account_leaves_a_waiting_restore_hidden_with_its_draft() {
    let scratch = crate::testing::Scratch::created("cs-conflicting-restored-json-account");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    app.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let draft = crate::view::chat::Draft { text: "Draft for Work".into(), ..Default::default() };
    let tab = restore_waiting_json_tab(&mut app, Some(draft.clone()));
    app.show_sessions();
    let now = Instant::now();
    app.open(now, A, "main".into(), claude_switch_core::App::Cli);
    assert_ne!(app.tabs.active, Some(tab));
    let message = app.info.as_ref().unwrap().message();
    assert!(message.contains("Work") && message.contains("Main"), "{message}");
    app.drain_stream_tabs(now);
    assert!(app.streams.spawned.is_none());
    assert_eq!(app.tabs.list.len(), 1);
    assert_eq!(box_of(&mut app, tab).draft(), Some(draft));
}

#[test]
#[cfg(windows)]
fn a_drain_checks_the_newly_selected_tab_after_resuming_restore() {
    use crate::cc_update::own;
    use crate::dialogs::{Dialog, Pending};
    use crate::stream_tab::SavedEngine;

    let scratch = crate::testing::Scratch::created("cs-drain-after-restore-selection");
    let (mut app, _) = crate::testing::owner_session(&scratch, A);
    let waiting = restore_waiting_json_tab(&mut app, None);
    app.config.chat.trusted_folders.clear();
    let finish = hold_private_version_probe(&mut app);
    app.restore.pending = [Entry {
        id: String::new(),
        account: "work".into(),
        cwd: app.sessions[app.by_id[A]].cwd.clone(),
        active: true,
        engine: Some(SavedEngine::Terminal),
        draft: Some(crate::view::chat::Draft { text: "Other saved tab".into(), ..Default::default() }),
        ..row(B)
    }]
    .into();
    let now = Instant::now();
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    app.begin_tab_restore(now);
    assert!(matches!(app.restore.pause, Some(super::super::RestorePause::Version(..))));
    assert_eq!(app.tabs.active, Some(waiting));

    std::thread::spawn(finish).join().unwrap();
    assert!(app.drain_stream_tabs(Instant::now()));
    let shown = app.tabs.shown().unwrap();
    assert_ne!(shown.id, waiting);
    assert!(shown.term.pty.is_some());
    assert!(app.dialog.is_none(), "the previous tab must not ask for trust while hidden");
    assert!(app.tabs.get(waiting).unwrap().term.program.is_none());

    app.show_tab(waiting);
    assert!(app.drain_stream_tabs(Instant::now()));
    assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == waiting));
    own::follow(None, false);
}

#[test]
#[cfg(windows)]
fn a_fresh_terminal_draft_keeps_its_login_approval_during_version_verification() {
    use crate::cc_update::own;

    let scratch = crate::testing::Scratch::created("cs-fresh-restore-approved-login");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    let finish = hold_private_version_probe(&mut app);
    let draft = crate::view::chat::Draft { text: "Draft for the original login".into(), ..Default::default() };
    app.restore.pending = [Entry {
        id: String::new(),
        account: "work".into(),
        cwd: app.sessions[app.by_id[A]].cwd.clone(),
        active: true,
        engine: Some(crate::stream_tab::SavedEngine::Terminal),
        draft: Some(draft.clone()),
        ..row(B)
    }]
    .into();
    let now = Instant::now();
    app.begin_tab_restore(now);
    assert!(matches!(app.restore.pause, Some(super::super::RestorePause::Version(..))));
    std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-new-login"}}"#).unwrap();
    std::thread::spawn(finish).join().unwrap();
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.continue_paused_restore(now));
    app.settle_profile_jobs(now);
    app.continue_profile_restore(now);
    let unspawned = crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.replace(false));
    own::follow(None, false);
    assert!(unspawned && app.tabs.is_empty());
    assert_eq!(app.restore.kept[0].draft.as_ref(), Some(&draft));
    assert!(app.toasts.find(|t| t.contains("approved login")).is_some());
}

#[test]
#[cfg(windows)]
fn a_json_restore_checks_its_owner_only_when_the_version_probe_finishes() {
    use crate::cc_update::own;

    let scratch = crate::testing::Scratch::created("cs-json-restore-probe");
    let (mut app, login) = crate::testing::owner_session(&scratch, A);
    let finish = hold_private_version_probe(&mut app);

    let tab = restore_waiting_json_tab(&mut app, None);
    assert!(!app.drain_stream_tabs(Instant::now()));
    std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
    for _ in 0..3 {
        assert!(!app.drain_stream_tabs(Instant::now()));
        assert!(!app.launch_profiles.busy(), "verification holds the login check");
        assert!(app.info.is_none(), "a drain must not check the changed login while verification is pending");
    }

    std::thread::spawn(finish).join().unwrap();
    assert!(!app.drain_stream_tabs(Instant::now()));
    app.settle_profile_jobs(Instant::now());
    assert!(app.drain_stream_tabs(Instant::now()));
    assert!(app.tabs.get(tab).unwrap().term.program.is_none());
    assert!(app.info.as_ref().unwrap().message().contains("no longer signed in"));
    own::follow(None, false);
}

#[cfg(windows)]
fn hold_private_version_probe(app: &mut AppState) -> impl FnOnce() + use<> {
    use crate::cc_update::own;

    let own = own::Own::at(app.source.roots().unwrap());
    let stage = own.stage().unwrap();
    let program = own::Own::staged_program(&stage);
    std::fs::write(&program, "@echo 2.1.340 (Claude Code)\r\n").unwrap();
    let version = "2.1.340".parse().unwrap();
    own::record_for_test(&program, &version).unwrap();
    own.publish(&Default::default(), false, stage, &version).unwrap();
    let finish = own::hold_version_probe_for_test(&program, version);
    app.config.updates.claude_code = false;
    app.config.updates.own_copy = true;
    app.cc_follow_own();
    finish
}

#[test]
fn overflow_snapshot_opens_with_every_draft_and_can_be_replaced_again() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-overflow");
    let draft = crate::view::chat::Draft { text: "é".repeat(4 * 1024 * 1024), ..Default::default() };
    app.restore.pending = [Entry { draft: Some(draft.clone()), ..row(A) }].into();
    app.save_tab_restore().unwrap();
    assert!(std::fs::metadata(&file).unwrap().len() < claude_switch_core::APP_FILE_LIMIT as u64);
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert!(next.restore.pending[0].draft.as_ref() == Some(&draft));
    open_tab(&mut next, B);
    next.dismiss_tab_restore();
    assert_eq!(saved(&file), [B]);
}

#[test]
fn crash_boundary_duplicate_incarnation_retains_the_inactive_draft() {
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let first = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "inactive tab".into(), ..Default::default() };
    box_of(&mut app, first).restore_draft(draft.clone());
    app.tabs.get_mut(first).unwrap().resume_id = Some(A.into());
    let second = open_tab(&mut app, A);
    app.tabs.active = Some(second);
    assert!(rows(&app.tabs, true).iter().any(|r| r.draft.as_ref() == Some(&draft)));
}

#[test]
fn crash_boundary_a_busy_reopened_box_keeps_both_drafts() {
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let id = new_conversation(&mut app);
    let draft = |text: &str| crate::view::chat::Draft { text: text.into(), ..Default::default() };
    box_of(&mut app, id).restore_draft(draft("typed meanwhile"));
    app.restore_tab_extras(id, &Entry { draft: Some(draft("saved")), ..row(A) });
    let text = encode(app.rows_to_save(rows(&app.tabs, true)));
    assert!(text.contains("typed meanwhile") && text.contains("\"saved\""));
}

#[test]
fn crash_boundary_private_save_fails_visibly_when_its_lock_cannot_be_created() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-no-side-lock");
    app.restore.second_window = true;
    let parent = file.parent().unwrap();
    std::fs::remove_dir(parent).unwrap();
    std::fs::write(parent, "not a directory").unwrap();
    open_tab(&mut app, A);
    app.checkpoint_input(Instant::now());
    assert!(app.info.as_ref().is_some_and(|bar| bar.title().contains("Could not save")));
}

#[test]
fn crash_boundary_repair_does_not_offer_a_dismissed_orphan_again() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-reread-dismiss");
    std::fs::write(&file, encode([row(A), row(B)])).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), encode([row(B)])).unwrap();
    READ_FAILS.with(|n| n.set(3));
    app.load_tab_restore();
    app.dismiss_tab_restore();
    app.autosave_reread(Instant::now(), false);
    assert_eq!(app.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
}

#[test]
fn crash_boundary_auto_launch_is_disarmed_before_starting_the_program() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-auto-before-launch");
    let draft = crate::view::chat::Draft { text: "at launch".into(), ..Default::default() };
    std::fs::write(&file, encode([Entry { draft: Some(draft), ..row(A) }])).unwrap();
    app.win_file.restore_tabs = RestoreTabs::Always;
    app.load_tab_restore();
    app.scanned = true;
    assert!(app.restore_tabs_if_always(Instant::now()));
    // No following input or autosave: the process died in the launch batch.
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.win_file.restore_tabs = RestoreTabs::Always;
    next.load_tab_restore();
    next.scanned = true;
    assert!(!next.restore_tabs_if_always(Instant::now()));
    next.begin_tab_restore(Instant::now());
    assert!(next.restore.kept.iter().any(|r| r.draft.as_ref().is_some_and(|d| d.text == "at launch")));
}

#[test]
fn crash_review_completed_input_survives_without_a_timer_tick() {
    for second in [false, true] {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-before-next-tick");
        app.source = Source::Demo;
        let tab = new_conversation(&mut app);
        app.source = app_source(&file);
        let draft = crate::view::chat::Draft { text: "last keystroke".into(), ..Default::default() };
        box_of(&mut app, tab).restore_draft(draft.clone());
        app.restore.second_window = second;
        app.checkpoint_input(Instant::now());
        drop(app);
        let mut next = AppState::new(Source::Demo, None, Default::default());
        next.source = app_source(&file);
        next.load_tab_restore();
        assert!(next.restore.pending.iter().any(|r| r.draft.as_ref() == Some(&draft)));
    }
}

#[test]
fn crash_review_dismiss_commits_the_open_tabs_before_returning() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-dismiss-open");
    std::fs::write(&file, encode([row(A)])).unwrap();
    app.load_tab_restore();
    open_tab(&mut app, B);
    app.dismiss_tab_restore();
    assert_eq!(saved(&file), [B]);
}

#[test]
fn crash_review_damaged_json_is_never_consumed_as_an_empty_snapshot() {
    for damaged in ["[{", "{}"] {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-malformed");
        std::fs::write(&file, damaged).unwrap();
        app.load_tab_restore();
        open_tab(&mut app, B);
        assert!(!app.autosave_tabs().unwrap());
        assert_eq!(std::fs::read_to_string(file).unwrap(), damaged);
    }
}

#[test]
fn crash_review_damaged_orphan_is_left_for_repair() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-bad-orphan");
    let left = file.with_file_name("terminal-tabs-window-1-2.json");
    std::fs::write(&left, "[{").unwrap();
    app.load_tab_restore();
    app.autosave_tabs().unwrap();
    assert_eq!(std::fs::read_to_string(left).unwrap(), "[{");
}

#[test]
fn crash_review_repair_during_a_restore_question_keeps_both_sources() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-repair-mid-restore");
    std::fs::write(&file, encode([row(A)])).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), encode([row(B)])).unwrap();
    READ_FAILS.with(|n| n.set(3));
    app.load_tab_restore();
    app.restore.started = true;
    app.restore.waiting = app.restore.pending.pop_front();
    assert_eq!(app.restore.waiting.as_ref().unwrap().id, B);
    app.autosave_reread(Instant::now(), false);
    app.autosave_tabs().unwrap();
    let mut ids = saved(&file);
    ids.sort();
    assert_eq!(ids, [A, B]);
}

#[test]
fn crash_review_blocked_exit_keeps_latest_local_tabs_aside() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-blocked-exit");
    std::fs::write(&file, encode([row(A)])).unwrap();
    open_tab(&mut app, B);
    assert!(app.autosave_tabs().is_err() && app.autosave.blocked);
    app.autosave.due = Some(Instant::now());
    app.autosave_tick(Instant::now());
    let c = "33333333-0000-0000-0000-000000000000";
    open_tab(&mut app, c);
    let _ = app.exit_saves();
    assert!(app.exit_saves().is_ok());
    app.autosave_closed();
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert_eq!(next.restore.pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A, B, c]);
}

#[test]
fn crash_review_second_exit_and_settings_leave_the_owners_window_ini_alone() {
    let Fixture { _scratch: _keep, mut app, .. } = fixture("cs-ini-owner");
    let ini = app.source.window_file().unwrap();
    std::fs::write(&ini, "width=900\n").unwrap();
    app.restore.second_window = true;
    app.save_window();
    assert!(app.exit_saves().is_ok());
    assert_eq!(std::fs::read_to_string(ini).unwrap(), "width=900\n");
}

#[test]
fn crash_review_takeover_does_not_resurrect_its_last_closed_tab_on_exit() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-last-closed");
    app.restore.second_window = true;
    app.inherit_tab_restore();
    open_tab(&mut app, B);
    app.autosave_tabs().unwrap();
    app.tabs.list.clear();
    app.save_tab_restore().unwrap();
    assert!(saved(&file).is_empty());
}

#[test]
fn crash_review_ended_conversation_keeps_unsent_text_past_the_shutdown_grace() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    box_of(&mut app, tab).restore_draft(crate::view::chat::Draft { text: "unfinished".into(), ..Default::default() });
    let term = &mut app.tabs.get_mut(tab).unwrap().term;
    term.finish(mdshared_pty::Exit { code: Some(0), signal: None });
    term.ended_at = Some(Instant::now() - Duration::from_secs(120));
    let saved = decode(&encode(rows(&app.tabs, true)));
    assert!(saved.iter().any(|row| row.draft.as_ref().is_some_and(|d| d.text == "unfinished")));
}

#[test]
fn crash_review_an_unanswered_session_draft_survives_a_colliding_tab() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-conflicting-draft");
    let draft = crate::view::chat::Draft { text: "previous window".into(), ..Default::default() };
    std::fs::write(&file, encode([Entry { draft: Some(draft.clone()), ..row(A) }])).unwrap();
    app.load_tab_restore();
    open_tab(&mut app, A);
    app.autosave_tabs().unwrap();
    let back = decode(&std::fs::read_to_string(file).unwrap());
    assert!(back.iter().any(|r| r.draft.as_ref() == Some(&draft)));
}

#[test]
fn crash_review_duplicate_open_tabs_from_a_single_source_survive_an_unanswered_offer() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-open-twice");
    let code = Entry::opencode(std::env::temp_dir(), false);
    std::fs::write(&file, encode([code.clone(), code])).unwrap();
    app.load_tab_restore();
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file).len(), 2);
}

#[test]
fn crash_review_always_does_not_retry_a_known_failed_launch_at_every_start() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-always-loop");
    let draft = crate::view::chat::Draft { text: "still mine".into(), ..Default::default() };
    let item = Entry { id: String::new(), account: "nobody".into(), draft: Some(draft.clone()), ..row(A) };
    std::fs::write(&file, encode([item])).unwrap();
    app.win_file.restore_tabs = RestoreTabs::Always;
    app.load_tab_restore();
    app.scanned = true;
    assert!(app.restore_tabs_if_always(Instant::now()));
    app.save_tab_restore().unwrap();
    drop(app);
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.win_file.restore_tabs = RestoreTabs::Always;
    next.load_tab_restore();
    next.scanned = true;
    assert!(!next.restore_tabs_if_always(Instant::now()));
    assert!(decode(&std::fs::read_to_string(file).unwrap()).iter().any(|r| r.draft.as_ref() == Some(&draft)));
}

#[test]
fn crash_review_only_one_automatic_batch_when_main_snapshot_is_temporarily_unreadable() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-always-reread");
    std::fs::write(&file, encode([row(A)])).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), encode([row(B)])).unwrap();
    READ_FAILS.with(|n| n.set(3));
    app.win_file.restore_tabs = RestoreTabs::Always;
    app.load_tab_restore();
    app.scanned = true;
    assert!(!app.restore_tabs_if_always(Instant::now()), "wait for the main batch; manual reopen is still possible");
    app.autosave_reread(Instant::now(), false);
    assert_eq!(app.restore.pending.len(), 2);
    assert!(app.restore_tabs_if_always(Instant::now()));
    assert!(!app.restore_tabs_if_always(Instant::now()));
}

#[test]
fn crash_review_full_draft_round_trip_including_large_pastes() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-large-draft");
    let draft = crate::view::chat::Draft { text: "line\n".repeat(80_000), ..Default::default() };
    app.restore.pending = [Entry { draft: Some(draft.clone()), ..row(A) }].into();
    app.save_tab_restore().unwrap();
    let back = decode(&std::fs::read_to_string(file).unwrap());
    assert!(back[0].draft.as_ref() == Some(&draft), "the end of the paste must survive too");
}

#[test]
fn crash_review_expiring_a_draft_offer_does_not_delete_the_text() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-expired-draft");
    let draft = crate::view::chat::Draft { text: "forgotten but not discarded".into(), ..Default::default() };
    std::fs::write(&file, encode([Entry { offered: 3, draft: Some(draft.clone()), ..row(A) }])).unwrap();
    app.load_tab_restore();
    app.save_tab_restore().unwrap();
    assert!(decode(&std::fs::read_to_string(file).unwrap()).iter().any(|e| e.draft.as_ref() == Some(&draft)));
}

#[test]
fn crash_review_crash_between_dismiss_and_orphan_cleanup_does_not_reoffer_it() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-orphan-receipt");
    let left = file.with_file_name("terminal-tabs-window-7-1.json");
    let bytes = encode([row(B)]);
    std::fs::write(&left, &bytes).unwrap();
    app.load_tab_restore();
    assert_eq!(app.restore.pending.len(), 1);
    app.dismiss_tab_restore();
    drop(app);
    // Exact disk state when the main replace reached disk and the following unlink didn't.
    std::fs::write(&left, bytes).unwrap();
    let mut next = AppState::new(Source::Demo, None, Default::default());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert!(next.restore.pending.is_empty());
}

#[test]
fn crash_review_multiple_orphans_do_not_push_old_offers_over_the_cap() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-orphan-cap");
    let old = (1..=20).map(|i| Entry { offered: 1, ..row(&format!("{i:08x}-0000-0000-0000-000000000000")) });
    std::fs::write(&file, encode(old)).unwrap();
    std::fs::write(file.with_file_name("terminal-tabs-window-2-1.json"), encode([row(B)])).unwrap();
    app.load_tab_restore();
    assert_eq!(app.restore.pending.len(), 20);
    assert!(app.restore.pending.iter().any(|r| r.id == B));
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
    crate::save_queue::set_threaded(true);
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
fn input_hands_the_tabs_to_the_writer_and_never_waits_for_it_and_the_latest_tabs_follow() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-checkpoint");
    crate::save_queue::set_threaded(true);
    // The writer is busy (a disk that takes seconds): input still returns at once.
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let held = gate.lock().unwrap();
    let busy = {
        let gate = gate.clone();
        crate::save_queue::submit(|| {}, move || drop(gate.lock()))
    };
    let now = Instant::now();
    open_tab(&mut app, A);
    app.checkpoint_input(now);
    assert!(app.autosave.writing.is_some(), "handed to the writer thread");
    // More input while that write waits: no second write is queued; the check is due instead.
    open_tab(&mut app, B);
    app.autosave.due = None;
    app.checkpoint_input(now);
    assert_eq!(app.autosave.due, Some(now));
    assert!(!file.exists(), "nothing was written on this thread");
    drop(held);
    assert!(busy.wait().is_some());
    app.autosave_drain();
    assert_eq!(saved(&file), vec![A.to_owned()], "the first write, as planned");
    // The due check (the wake after that write) writes the tabs as they are now.
    app.autosave_tick(now);
    app.autosave_drain();
    assert_eq!(saved(&file), vec![A.to_owned(), B.to_owned()]);
    crate::save_queue::set_threaded(false);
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
    let other = serde_json::json!([{"id":"33333333-0000-0000-0000-000000000000","account":"main",
        "folder":crate::testing::native("C:/c"),"active":true}])
    .to_string();
    std::fs::write(&file, &other).unwrap();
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
    let draft =
        crate::view::chat::Draft { text: "a long first message".into(), files: vec![], shell: false, unsent: vec![] };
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
    assert!(app.exit_saves().is_ok());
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
    let draft =
        crate::view::chat::Draft { text: "typed and not sent".into(), files: vec![], shell: false, unsent: vec![] };
    let fresh = Entry { id: String::new(), draft: Some(draft), ..row(A) };
    std::fs::write(&file, super::super::encode([row(A), Entry::opencode(folder.clone(), false), fresh])).unwrap();
    let id = |run: usize, n: usize| format!("{:08x}-0000-0000-0000-00000000000{n}", run + 1);
    let mut offered = Vec::new();
    for run in 0..30 {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = app_source(&file);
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
    assert_eq!(rows.len(), 10, "{text}");
    assert_eq!(rows.iter().filter(|r| r.opencode).count(), 1, "one OpenCode tab for the folder");
    assert!(!rows.iter().any(|r| r.id == A));
    assert!(rows.iter().any(|r| r.fresh() && r.offered >= 3), "expired text is available for manual recovery");
    let counts: Vec<u8> = rows.iter().filter(|r| !r.fresh()).map(|r| r.offered).collect();
    assert_eq!(counts, [0, 0, 0, 1, 1, 2, 2, 3, 3], "the open tabs first, then the older the later");
}

#[test]
fn the_offer_leaves_out_rows_ignored_before_for_its_limit_and_rows_whose_session_is_gone() {
    use super::super::offer::{OFFER_CAP, OFFERS_MAX, partition};
    let bound = |rows| partition(rows, &mut Default::default());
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
    let draft = crate::view::chat::Draft { text: "kept".into(), files: vec![], shell: false, unsent: vec![] };
    let with_draft = Entry { draft: Some(draft), ..row(B) };
    app.restore.pending = [row(A), with_draft.clone()].into();
    app.apply_scan(Default::default());
    assert_eq!(app.restore.pending.len(), 2);
    // A scan that could not read a folder proves no session gone either.
    let mut partial = crate::demo::scan(&app.config);
    partial.partial = true;
    app.apply_scan(partial);
    assert_eq!(app.restore.pending.len(), 2, "a partial scan prunes nothing");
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
fn an_update_restart_saves_the_draft_and_layout_even_with_normal_reopen_off() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-update-restart-save");
    let disk = app.source.clone();
    app.source = Source::Demo;
    let tab = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "finish this after updating".into(), ..Default::default() };
    assert!(box_of(&mut app, tab).restore_draft(draft.clone()));
    app.source = disk.clone();
    app.win_file.restore_tabs = RestoreTabs::Never;
    app.win_file.w = 987.0;
    app.switch_update.restarting = true;
    assert!(app.exit_saves().is_ok());

    let win_file = crate::winfile::load(app.source.window_file().as_deref());
    assert_eq!(win_file.w, 987.0);
    assert_eq!(win_file.restore_tabs, RestoreTabs::Never);
    let mut next = AppState::new(Source::Demo, None, win_file);
    next.source = disk;
    next.restore.after_update = true;
    next.load_tab_restore();
    assert_eq!(next.restore.pending[0].draft.as_ref(), Some(&draft));
    next.autosave_tabs().unwrap();
    assert_eq!(decode(&std::fs::read_to_string(file).unwrap())[0].draft.as_ref(), Some(&draft));
}

#[test]
fn an_update_reopen_failure_survives_when_ordinary_reopen_is_off() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-update-retry-never");
    app.win_file.restore_tabs = RestoreTabs::Never;
    app.restore.after_update = true;
    app.restore.pending = [row(A)].into();
    app.scanned = true;
    app.begin_tab_restore(Instant::now());
    assert!(!app.restore.after_update);
    assert_eq!(app.restore.retry_count(), 1);
    assert!(app.autosave_tabs().unwrap());
    app.save_tab_restore().unwrap();
    assert_eq!(saved(&file), [A]);

    let mut next = AppState::new(Source::Demo, None, app.win_file.clone());
    next.source = app_source(&file);
    next.load_tab_restore();
    next.scanned = true;
    assert!(next.restore.pending.is_empty(), "only manual retry is offered");
    assert_eq!(next.restore.retry_count(), 1);
    next.dismiss_tab_restore();
    assert!(saved(&file).is_empty(), "explicit dismissal retires the failed row");
}

#[test]
fn dismissing_an_update_recovery_batch_preserves_the_next_batch_and_its_draft() {
    use super::super::offer::{OFFER_CAP, UPDATE_RETRY};
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-dismiss-update-batch");
    app.win_file.restore_tabs = RestoreTabs::Never;
    let draft = crate::view::chat::Draft { text: "not in the first batch".into(), ..Default::default() };
    let entries = || {
        (0..=OFFER_CAP)
            .map(|n| Entry {
                offered: UPDATE_RETRY,
                draft: (n == OFFER_CAP).then(|| draft.clone()),
                ..row(&format!("{n:08x}-0000-0000-0000-000000000000"))
            })
            .collect::<VecDeque<_>>()
    };
    for already_saved in [false, true] {
        if already_saved {
            app.restore.deferred = entries();
        } else {
            app.restore.kept = entries().into();
        }
        assert_eq!(app.restore.retry_count(), OFFER_CAP);
        app.dismiss_tab_restore();
        assert_eq!(app.restore.retry_count(), 1);
        assert_eq!(decode(&std::fs::read_to_string(&file).unwrap()), [entries().pop_back().unwrap()]);
        app.clear_tab_restore();
        assert!(saved(&file).is_empty());
    }
}

#[test]
fn an_interrupted_update_reopen_keeps_the_checkpoint_when_ordinary_reopen_is_off() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-interrupted-update-reopen");
    app.win_file.restore_tabs = RestoreTabs::Never;
    app.restore.after_update = true;
    app.scanned = true;
    let draft = crate::view::chat::Draft { text: "keep the checkpoint draft".into(), ..Default::default() };
    app.restore.pending = [Entry { draft: Some(draft.clone()), ..row(A) }, row(B)].into();
    assert!(app.restore_tabs_if_always(Instant::now()));

    // Start again from the pre-launch checkpoint, before any post-restore save.
    let mut next = AppState::new(Source::Demo, None, app.win_file.clone());
    next.source = app_source(&file);
    next.load_tab_restore();
    assert!(next.restore.pending.is_empty());
    assert_eq!(next.restore.retry_count(), 2);
    assert_eq!(next.restore.deferred[0].draft.as_ref(), Some(&draft));
    assert_eq!(next.restore.deferred[1].id, B);
}

#[test]
fn a_failed_reopen_never_drops_a_draft_silently() {
    let draft =
        |text: &str| crate::view::chat::Draft { text: text.into(), files: vec![], shell: false, unsent: vec![] };
    // A session that is gone: kept as a new conversation in its folder with the draft.
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let gone = Entry { draft: Some(draft("typed, not sent")), active: true, ..row(A) };
    let plain = Entry { cwd: std::env::temp_dir(), ..row(B) };
    app.restore.pending = [gone.clone(), plain.clone()].into();
    app.begin_tab_restore(Instant::now());
    assert_eq!(app.restore.kept.len(), 2);
    let kept = &app.restore.kept[0];
    assert!(kept.fresh() && kept.draft == Some(draft("typed, not sent")) && kept.account == "main");
    let rows = app.rows_to_save(Vec::new());
    assert_eq!(rows[0], *kept);
    let plain = Entry { offered: super::super::offer::MANUAL, ..plain };
    assert_eq!(rows[1], plain, "the row without a draft is also saved for retry");
    let text = super::super::encode(rows);
    assert!(text.contains(r#""kind":"new""#) && text.contains("typed, not sent"), "{text}");
    assert!(decode(&text).contains(&plain));
    assert_eq!(app.restore.retry_count(), 2);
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
    let shell = crate::view::chat::Draft { text: "ls".into(), files: vec![], shell: true, unsent: vec![] };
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
    let draft = crate::view::chat::Draft { text: "typed".into(), files: vec![], shell: false, unsent: vec![] };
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
    let draft =
        crate::view::chat::Draft { text: "back in the box".into(), files: vec![], shell: false, unsent: vec![] };
    let item = Entry { id: String::new(), draft: Some(draft.clone()), chat: Some(true), active: true, ..row(A) };
    app.fresh_opened(tab, &item);
    assert_eq!(app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.draft(), Some(draft));
    assert_eq!(app.restore.active, Some(tab));
}

#[test]
fn a_session_tab_is_never_saved_as_a_new_conversation_row() {
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    let draft = crate::view::chat::Draft { text: "typed".into(), files: vec![], shell: false, unsent: vec![] };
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
        reused: false,
        stage,
        since: Instant::now(),
        delete_original: false,
        goal: None,
        token: crate::handover_in_place::token(),
        seen: Default::default(),
        linked: None,
    };
    let text = "## Goal\n\nKeep going.";
    let staged = crate::view::chat::Draft { text: text.into(), files: vec![], shell: false, unsent: vec![] };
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
    // The user's unsent drafts waiting apart beside the staged message are kept (review round 2,
    // H5): only the staged text is left out.
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let tab = new_conversation(&mut app);
    app.tabs.get_mut(tab).unwrap().resume_id = Some(A.into());
    let mine = crate::view::chat::Draft { text: "Mine, not sent.".into(), files: vec![], shell: false, unsent: vec![] };
    let staged =
        crate::view::chat::Draft { text: text.into(), files: vec![], shell: false, unsent: vec![mine.clone()] };
    assert!(app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(staged));
    app.tabs.get_mut(tab).unwrap().in_place = Some(job(crate::handover_in_place::Stage::Sending, text));
    let kept = draft(&app).expect("the unsent draft is kept");
    assert!(kept.text.is_empty() && kept.files.is_empty() && !kept.shell, "{kept:?}");
    assert_eq!(kept.unsent, [mine]);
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
    // A terminal that ended while its Claude Code still runs keeps its tab saved (reported after
    // 0.1.11: a new session's tab was lost from the saved tabs).
    tabs.get_mut(tab).unwrap().lost = Some(31908);
    assert_eq!(rows(&tabs, true).iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
}

/// Review of fe772e2: a lost terminal is identified at every poll until its record comes, the
/// window says it is kept only once it is, and the tab is let go when its process is gone.
#[test]
#[cfg(windows)]
fn a_lost_terminal_is_identified_when_its_record_comes_and_let_go_when_its_process_ends() {
    let scratch = crate::testing::Scratch::created("cs-lost-terminal");
    let cwd = scratch.to_path_buf();
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let mut launch = claude_switch_core::launch::shell(&cwd);
    // A process that runs until it is killed. Joined part by part: cmd.exe reads a `/` in its own
    // path as a switch, says "The syntax of the command is incorrect" and ends at once, and the
    // test failed whenever it ended before the second poll.
    launch.program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
    launch.args = vec!["/d".into(), "/k".into()];
    let term = Term::spawn(&crate::term::command(&launch), (80, 24), || {}).unwrap();
    let new = NewTab { label: "Sfera".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = app.tabs.open(new, term);
    // A new session's pane, which finds its transcript in the account's folder once it is written.
    let config = scratch.join("cli");
    let transcript = crate::view::handover_transcript(&config, &cwd, A);
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        b"{}
",
    )
    .unwrap();
    let source = crate::view::model::Source::Discover {
        config,
        cwd: cwd.clone(),
        started: std::time::UNIX_EPOCH,
        verified: Default::default(),
        beside: None,
    };
    let pane = app.new_session_pane(source, cwd.clone());
    let t = app.tabs.get_mut(tab).unwrap();
    t.cwd = Some(cwd.clone());
    t.pane = Some(pane);
    let pid = t.term.pty.as_ref().unwrap().pid();
    // Its terminal is taken as ended while its process runs on.
    t.term.finish(mdshared_pty::Exit { code: Some(0), signal: None });
    assert!(t.lost_unsettled(), "the running poll looks at it");
    let said = |app: &mut AppState| app.info.take().map(|info| format!("{info:?}")).unwrap_or_default();
    // Another Claude Code in the same folder and account is not this tab's.
    let record = |id: &str, pid| claude_switch_core::Running {
        session_id: id.into(),
        pid,
        app: claude_switch_core::App::Cli,
        account: "main".into(),
        cwd: cwd.clone(),
        version: None,
    };
    app.running = vec![record(B, pid + 4)];
    // Nothing is decided on a list read before the terminal ended, nor without one.
    app.identify_tabs();
    assert_eq!(app.tabs.get(tab).unwrap().lost, None);
    // The running poll reads the list (`ActivityScan::processes`).
    let read = |app: &mut AppState| app.restore.processes = Some(crate::resume_tabs::process::Snapshot::now());
    read(&mut app);
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.lost_told), (Some(pid), Some(false)));
    assert!(t.identity_logged, "written down at once, not after a minute");
    let first = said(&mut app);
    assert!(first.contains("not known yet") && !first.contains("is kept"), "{first}");
    assert!(rows(&app.tabs, true).is_empty(), "not saved without its session");
    // A process list that could not be read lets nothing go and identifies nothing.
    app.running = vec![record(B, pid + 4), record(A, pid)];
    crate::resume_tabs::process::SNAPSHOT_FAILS.with(|n| n.set(1));
    read(&mut app);
    app.identify_tabs();
    let t = app.tabs.get(tab).unwrap();
    assert_eq!((t.lost, t.resume_id.as_deref()), (Some(pid), None), "kept as it was");
    assert!(app.info.is_none());
    // Its record comes at a later poll: waited for (the record and the process are read anew at
    // each poll), never a fixed time.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.tabs.get(tab).unwrap().resume_id.is_none() && Instant::now() < deadline {
        read(&mut app);
        app.identify_tabs();
        if app.tabs.get(tab).unwrap().resume_id.is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert_eq!(app.tabs.get(tab).unwrap().resume_id.as_deref(), Some(A));
    assert!(said(&mut app).contains("is kept in the saved tabs"));
    assert_eq!(rows(&app.tabs, true).iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [A]);
    app.identify_tabs();
    assert!(app.info.is_none(), "said once");
    // The process ends: the tab is no longer kept past the minute an ended tab stays.
    app.tabs.get(tab).unwrap().term.pty.as_ref().unwrap().kill().unwrap();
    let gone = || crate::resume_tabs::process::Processes::current().describe(pid).is_none();
    for _ in 0..100 {
        if gone() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    read(&mut app);
    app.identify_tabs();
    let t = app.tabs.get_mut(tab).unwrap();
    assert_eq!(t.lost, None);
    assert!(!t.lost_unsettled(), "not looked for again");
    t.term.ended_at = Instant::now().checked_sub(Duration::from_secs(61));
    assert!(rows(&app.tabs, true).is_empty());
}

#[test]
fn a_tab_that_never_got_its_session_is_written_down_with_what_was_compared() {
    let mut tabs = crate::tabs::Tabs::default();
    let new = NewTab { label: "Sfera".into(), color: [0; 3], session: None, account: Some("kweb".into()) };
    let tab = tabs.open(new, Term::empty((8, 4)));
    let t = tabs.get_mut(tab).unwrap();
    t.cwd = Some(std::path::PathBuf::from(crate::testing::native(r"C:\work\Sfera")));
    let running = [claude_switch_core::Running {
        session_id: A.into(),
        pid: 31908,
        app: claude_switch_core::App::Cli,
        account: "kweb".into(),
        cwd: std::path::PathBuf::from(crate::testing::native(r"C:\work\Sfera")),
        version: None,
    }];
    let empty = crate::resume_tabs::process::Processes::default();
    let line = super::super::identity_line(t, 31908, &running, Some(&empty));
    for part in ["tab=Sfera", "pid=31908 (gone)", "running=false", "account=kweb", "[pid=31908 account=kweb", A] {
        // Only the part: the line holds an account name, which CodeQL will not see logged.
        assert!(line.contains(part), "{part} missing from the identity line");
    }
    let line = super::super::identity_line(t, 31908, &running, None);
    assert!(line.contains("pid=31908 (process list not read yet)"), "no list read: not said");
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
fn a_reread_requires_a_new_restore_warning_if_the_approved_session_or_account_changes() {
    for (id, account, owner) in [(B, "work", "main"), (A, "main", "work")] {
        let approved = Entry { account: "work".into(), ..row(A) };
        let replacement = Entry { account: account.into(), ..row(id) };
        assert_reread_needs_restore_approval(approved, replacement, owner);
    }
}

#[test]
fn a_reread_requires_new_restore_approval_when_the_saved_owner_changes_or_disappears() {
    let approved = Entry { account: "work".into(), expected_owner: Some("u-work".into()), ..row(A) };
    for expected_owner in [Some("u-other".into()), None] {
        let replacement = Entry { expected_owner, ..approved.clone() };
        assert_reread_needs_restore_approval(approved.clone(), replacement, "main");
    }
}

fn assert_reread_needs_restore_approval(approved: Entry, replacement: Entry, last_account: &str) {
    use super::super::RestorePause;
    use crate::dialogs::{Dialog, Pending};
    use mdshared_app::job::Job;

    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-restore-approval-reread");
    let left = file.with_file_name("terminal-tabs-window-7-1.json");
    std::fs::write(&left, encode([approved.clone()])).unwrap();
    std::fs::write(left.with_extension("json.lock"), "").unwrap();
    std::fs::create_dir(&file).unwrap();
    app.load_tab_restore();
    assert!(app.autosave.unread);
    assert_eq!(app.restore.pending.front(), Some(&approved));

    // The orphan was approved and its launch paused. Recover the main file while it waits.
    app.restore.started = true;
    let approval = app.resume_approval(&approved.id, &approved.account, approved.expected_owner.as_deref());
    app.restore.approved.insert(approved.target(), super::super::RestoreApproval::for_entry(&approved, approval));
    let (finish, settling) = std::sync::mpsc::channel();
    app.restore.pause = Some(RestorePause::Records(
        Job::start(
            || {},
            move |_, _| {
                settling.recv_timeout(Duration::from_secs(5)).unwrap();
            },
        )
        .unwrap(),
    ));
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, encode([replacement.clone()])).unwrap();
    let now = Instant::now();
    app.autosave_reread(now, true);
    assert_eq!(app.restore.pending.front(), Some(&replacement));

    // Use the demo launch path so the only possible result before confirmation is a warning.
    app.source = Source::Demo;
    let mut scan = crate::demo::scan(&app.config);
    scan.sessions[0].id = replacement.id.clone();
    scan.sessions[0].desktop_account = Some(last_account.into());
    app.apply_scan(scan);
    finish.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !app.continue_paused_restore(now) {
        assert!(Instant::now() < until, "the restore never resumed");
        std::thread::yield_now();
    }
    assert!(app.tabs.is_empty());
    assert_eq!(app.restore.waiting.as_ref(), Some(&replacement));
    let account = app.account_name(&replacement.account);
    let Some(Dialog::Confirm { title, then: Pending::RestoreTab, .. }) = app.dialog else {
        panic!("the replacement row needs its own account confirmation");
    };
    assert_eq!(title, format!("Open as {account}?"));
}

#[test]
fn an_unverified_row_resumes_its_session_with_the_draft_or_keeps_the_draft_as_a_new_conversation() {
    let draft =
        crate::view::chat::Draft { text: "typed before the exit".into(), files: vec![], shell: false, unsent: vec![] };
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

/// What a key typed in the composer cost while every key checkpointed the saved tabs (0.1.10 and
/// 0.1.11): the draft changed, so each key wrote and flushed `terminal-tabs.json` on the window
/// thread. Not run by default: `cargo test -p claude-switch -- --ignored perf_checkpoint --nocapture`.
#[test]
#[ignore = "timings, run by hand"]
fn perf_checkpoint_per_typed_key() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-perf-checkpoint");
    let disk = app.source.clone();
    app.source = Source::Demo;
    let tab = new_conversation(&mut app);
    app.source = disk;
    for id in [A, B] {
        open_tab(&mut app, id);
    }
    let mut times = Vec::new();
    for _ in 0..200 {
        box_of(&mut app, tab).append_draft(crate::view::chat::Draft { text: "a".into(), ..Default::default() });
        let start = Instant::now();
        app.checkpoint_input(Instant::now());
        times.push(start.elapsed());
    }
    assert!(file.exists());
    times.sort();
    let at = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    println!("checkpoint per typed key: median {:?}, p90 {:?}, max {:?}", at(0.5), at(0.9), at(1.0));
}

/// The app self-update review: while an update restart is pending, an old second window whose
/// first window ended does not take its place (nor carry, nor with reopen Never empty, its rows),
/// and the restart's rows stay as the old process left them. Nothing of a session is deleted.
#[test]
fn update_restart_an_old_second_window_does_not_claim_while_the_restart_is_pending() {
    use super::super::restart;
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-restart-claim");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    app.win_file.restore_tabs = RestoreTabs::Never;
    open_tab(&mut app, B);
    restart::write(&file, std::time::SystemTime::now()).unwrap();
    let now = Instant::now();
    CHANNEL_FREE.with(|free| free.set(true));
    assert!(!app.claim_first_window(), "the restart's new process takes the place");
    app.autosave.due = Some(now + SAFETY);
    app.autosave_tick(now + SAFETY);
    assert!(app.restore.second_window);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first, "neither carried nor emptied");
    // The restart came through (its process removed the marker): the window may take over again.
    restart::clear(&file);
    assert!(app.claim_first_window());
    CHANNEL_FREE.with(|free| free.set(false));
    assert!(!app.restore.second_window);
}

/// A restarted process that got the channel only after the old one was slow to exit (it waited as a
/// second window) reopens the restart's rows as after an update, also with reopen Never, and the
/// marker goes only once they are reopened (or there were none).
#[test]
fn update_restart_after_a_slow_exit_the_new_process_still_reopens_the_rows() {
    use super::super::restart;
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-restart-slow");
    let first = super::super::encode([Entry { active: true, ..row(A) }]);
    std::fs::write(&file, &first).unwrap();
    app.restore.second_window = true;
    app.restore.restarted = true;
    app.win_file.restore_tabs = RestoreTabs::Never;
    restart::write(&file, std::time::SystemTime::now()).unwrap();
    assert!(!app.restart_pending_elsewhere(), "its own marker does not hold it back");
    CHANNEL_FREE.with(|free| free.set(true));
    assert!(app.claim_first_window());
    CHANNEL_FREE.with(|free| free.set(false));
    assert!(!app.restore.second_window && app.restore.after_update);
    assert_eq!(app.restore.pending.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [A], "offered, not carried");
    assert!(app.autosave.carried().is_empty());
    assert!(restart::pending(&file, std::time::SystemTime::now()), "kept until the rows are reopened");
    // Reopen Never does not write `[]` over them meanwhile.
    assert_ne!(app.tabs_to_save(&mut Default::default()).as_deref(), Some("[]"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    // Reopened: the marker goes.
    app.restart_restored();
    assert!(!restart::pending(&file, std::time::SystemTime::now()));
    assert!(!app.restore.restarted);
}

#[test]
fn update_restart_with_no_rows_clears_the_marker_and_an_old_marker_holds_nothing_back() {
    use super::super::restart;
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-restart-empty");
    std::fs::write(&file, "[]").unwrap();
    app.restore.second_window = true;
    app.restore.restarted = true;
    restart::write(&file, std::time::SystemTime::now()).unwrap();
    CHANNEL_FREE.with(|free| free.set(true));
    assert!(app.claim_first_window());
    CHANNEL_FREE.with(|free| free.set(false));
    assert!(!app.restore.after_update && !app.restore.restarted);
    assert!(!file.with_file_name("terminal-tabs.restart").exists());
    // A restart that never came frees the other windows after `PENDING`, and its marker goes.
    let then = std::time::SystemTime::now();
    restart::write(&file, then).unwrap();
    assert!(restart::pending(&file, then + restart::PENDING / 2));
    assert!(!restart::pending(&file, then + restart::PENDING));
    assert!(!file.with_file_name("terminal-tabs.restart").exists());
}

#[test]
fn opencode_send_waits_for_in_flight_write_and_checkpoint_moves_draft_to_unsent_atomically() {
    use crate::opencode_chat::types::{Attach, Command, LinkState, Port, Status, Update};
    use crate::view::opencode::OpenCodePane;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    use std::sync::{Arc, Mutex};

    struct ThreadedGuard;
    impl Drop for ThreadedGuard {
        fn drop(&mut self) {
            save_queue::set_threaded(false);
        }
    }

    #[derive(Clone, Default)]
    struct RecordingPort {
        cmds: Arc<Mutex<Vec<Command>>>,
        updates: Arc<Mutex<Vec<Update>>>,
    }
    impl Port for RecordingPort {
        fn send(&self, command: Command) -> bool {
            self.cmds.lock().unwrap().push(command);
            true
        }
        fn drain(&self) -> Vec<Update> {
            std::mem::take(&mut *self.updates.lock().unwrap())
        }
    }

    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-oc-send-checkpoint-order");
    app.win_file.restore_tabs = RestoreTabs::Ask;
    let folder = file.parent().unwrap().to_path_buf();

    let port = RecordingPort::default();
    port.updates.lock().unwrap().push(Update::Status(Box::new(Status {
        link: LinkState::Ready { version: "2.5.1".into() },
        loaded: true,
        ..Status::default()
    })));
    let port_for_factory = port.clone();
    app.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        Box::new(OpenCodePane::with_attach(Box::new(port_for_factory.clone()), attach, draft.unwrap_or_default()))
    }));
    let tab_id = app.open_opencode_chat_tab(Attach { folder, ..Attach::default() }, Some("ship it".into())).unwrap();
    app.opencode_pane_factory = None;

    // Put the save queue in real background-thread mode and block the writer thread with an
    // earlier in-flight autosave write (holding the draft before Send).
    save_queue::set_threaded(true);
    let _guard = ThreadedGuard;
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let blocker = {
        let gate = Arc::clone(&gate);
        save_queue::submit(|| {}, move || drop(gate.lock()))
    };
    let now = Instant::now();
    app.checkpoint_input(now);
    assert!(app.autosave.writing.is_some(), "first write is queued behind the blocked writer thread");

    // User presses Enter to send "ship it" while the earlier write is still in progress!
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let out = app.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap().key(now, &enter);
    assert!(out.checkpoint_send);
    app.finish_opencode_input(tab_id, now, out);

    // 1. Finding 1: Command::Send MUST NOT dispatch while the earlier write or checkpoint is pending.
    assert!(port.cmds.lock().unwrap().is_empty(), "Send must wait until its checkpoint write completes");
    // 2. Regression A: text already moved atomically from draft to staged unsent (never both!).
    {
        let pane = app.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft(), None, "draft must be cleared once staged into unsent");
        assert_eq!(pane.attach().unsent.len(), 1);
        assert_eq!(pane.attach().unsent[0].text.full, "ship it");
    }

    drop(held);
    let _ = blocker.wait();
    save_queue::flush();
    let _ = app.autosave_collect(now);
    assert_eq!(app.autosave.writing_opencode_gen, 1);
    assert!(port.cmds.lock().unwrap().is_empty());

    // Finish A's checkpoint, then stage B on the same tab before collecting A's result.
    save_queue::flush();
    let pane = app.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
    let _ = pane.paste(now, "next prompt", None);
    let out = pane.key(now, &enter);
    assert!(out.checkpoint_send);
    app.finish_opencode_input(tab_id, now, out);
    assert_eq!(app.autosave.writing_opencode_gen, 2);
    assert!(
        matches!(&port.cmds.lock().unwrap()[..], [Command::Send { operation: 1, text, .. }] if text.full == "ship it")
    );

    save_queue::flush();
    assert!(app.autosave_collect(now));

    // 3. Disk file MUST hold the staged unsent record + plannedSessionID and NO duplicate draft!
    let disk_raw: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(disk_raw.len(), 1);
    assert!(disk_raw[0].get("draft").is_none(), "checkpoint must not write both draft and unsent: {:?}", disk_raw[0]);
    assert!(disk_raw[0]["plannedSessionID"].as_str().is_some_and(|s| s.starts_with("ses_")));
    let disk_unsent = disk_raw[0]["unsent"].as_array().expect("unsent persisted on disk");
    assert_eq!(disk_unsent.len(), 2);
    let disk_id = disk_unsent[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(disk_unsent[0]["text"], "ship it");
    let next_id = disk_unsent[1]["id"].as_str().unwrap().to_owned();
    assert_eq!(disk_unsent[1]["text"], "next prompt");

    // 4. ONLY AFTER write #2 completed on disk did Command::Send dispatch with that exact ID!
    assert_eq!(
        *port.cmds.lock().unwrap(),
        vec![
            Command::Send { operation: 1, id: disk_id, text: "ship it".into() },
            Command::Send { operation: 2, id: next_id, text: "next prompt".into() }
        ]
    );
}

#[test]
fn opencode_take_back_on_queued_persists_cancelling_intent_before_dispatch() {
    queued_take_back(false);
}

#[test]
fn opencode_unsaved_take_back_blocks_relocation() {
    queued_take_back(true);
}

fn queued_take_back(try_move: bool) {
    use crate::opencode_chat::types::{Attach, Command, LinkState, Outgoing, Port, SendState, Status, Unsent, Update};
    use crate::view::opencode::OpenCodePane;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};
    use mdshared_ui::host::Button;
    use mdshared_ui::keys::Mods;
    use std::sync::{Arc, Mutex};

    struct ThreadedGuard;
    impl Drop for ThreadedGuard {
        fn drop(&mut self) {
            save_queue::set_threaded(false);
        }
    }

    #[derive(Clone, Default)]
    struct RecordingPort {
        cmds: Arc<Mutex<Vec<Command>>>,
        updates: Arc<Mutex<Vec<Update>>>,
    }
    impl Port for RecordingPort {
        fn send(&self, command: Command) -> bool {
            self.cmds.lock().unwrap().push(command);
            true
        }
        fn drain(&self) -> Vec<Update> {
            std::mem::take(&mut *self.updates.lock().unwrap())
        }
    }

    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-oc-takeback-checkpoint");
    app.win_file.restore_tabs = RestoreTabs::Ask;
    let folder = file.parent().unwrap().to_path_buf();

    let port = RecordingPort::default();
    let queued_status = Status {
        link: LinkState::Ready { version: "2.5.1".into() },
        session: Some("ses_q1".into()),
        loaded: true,
        outgoing: vec![Outgoing { id: "msg_q1".into(), text: "queued follow-up".into(), state: SendState::Queued }],
        ..Status::default()
    };
    port.updates.lock().unwrap().push(Update::Status(Box::new(queued_status.clone())));
    let port_for_factory = port.clone();
    app.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        Box::new(OpenCodePane::with_attach(Box::new(port_for_factory.clone()), attach, draft.unwrap_or_default()))
    }));
    let tab_id = app
        .open_opencode_chat_tab(Attach { folder, session: Some("ses_q1".into()), ..Attach::default() }, None)
        .unwrap();
    let source = try_move.then(|| {
        let folder = file.parent().unwrap().join("new");
        std::fs::create_dir_all(&folder).unwrap();
        let source = app.open_opencode_chat_tab(Attach { folder, ..Default::default() }, None).unwrap();
        app.show_tab(tab_id);
        source
    });

    // Baseline save before Take Back: plain Queued message is NOT in unsent yet.
    let now = Instant::now();
    app.checkpoint_input(now);
    let before_raw: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(before_raw[0].get("unsent").is_none(), "plain Queued prompt is omitted before Take Back");

    // Paint the pane so the "Take back" button has a hit rect, then locate it.
    let btn = {
        let mut bmp = Bitmap::new(900, 640);
        let mut gfx = Gfx::new();
        let pal = *app.pal();
        let scheme = app.term_colours.0;
        let reading = crate::view::Reading::from_key(&app.win_file.chat_reading);
        let pane = app.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
        let ctx = crate::opencode_chat_tab::DrawCtx {
            now,
            mouse: (0.0, 0.0),
            focused: true,
            usage_open: false,
            motion: false,
            blink: None,
            diff: crate::view::look::Diff::from_ansi(&scheme.ansi),
            scheme,
            reading,
            high_contrast: false,
        };
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &pal, mdshared_ui::gfx::Rect::new(0.0, 0.0, 900.0, 640.0), ctx);
        // Find the Take Back button by scanning top-down across the outgoing band (above the composer).
        let mut found = None;
        'scan: for y in (360..540).step_by(4) {
            for x in (600..890).step_by(6) {
                if pane.cursor(x as f32, y as f32) == mdshared_ui::cursor::Cursor::Hand {
                    found = Some((x as f32, y as f32));
                    break 'scan;
                }
            }
        }
        found
    };
    let (bx, by) = btn.expect("Take back button hit target");

    // Block the background writer thread so checkpoint write cannot finish immediately.
    save_queue::set_threaded(true);
    let _guard = ThreadedGuard;
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let blocker = {
        let gate = Arc::clone(&gate);
        save_queue::submit(|| {}, move || drop(gate.lock()))
    };

    // Click "Take back" on the Queued prompt!
    {
        let pane = app.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
        let _ = pane.pointer_press(now, bx, by, Button::Left, 1, Mods::default());
        let out = pane.pointer_release(now, bx, by, Button::Left, Mods::default());
        assert!(out.checkpoint_send, "Take Back on Queued must require checkpoint before DELETE");
        app.finish_opencode_input(tab_id, now, out);
    }

    if let Some(source) = source {
        use crate::opencode_chat::types::SessionTarget;
        use crate::opencode_chat_tab::HostAction;
        app.show_tab(source);
        let target = SessionTarget { id: "ses_q1".into(), project: None };
        app.apply_opencode_actions(source, now, vec![HostAction::OpenSession(Some(target))]);
        assert!(app.info.as_ref().unwrap().message().contains("saving a message"));
        assert_eq!(app.tabs.get(tab_id).unwrap().opencode.as_deref(), file.parent());
        assert_eq!(app.tabs.active, Some(source));
    }

    // 1. Command::TakeBack (which fires DELETE) MUST NOT be dispatched before disk write completes!
    assert!(port.cmds.lock().unwrap().is_empty(), "TakeBack must wait for checkpoint write to complete");
    assert_eq!(
        app.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent,
        vec![Unsent { id: "msg_q1".into(), text: "queued follow-up".into(), cancelling: true }]
    );

    // Release the writer thread and collect the completed checkpoint write.
    drop(held);
    let _ = blocker.wait();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut collected = false;
    while Instant::now() < deadline {
        if app.autosave_collect(now) && app.autosave.writing.is_none() {
            collected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(collected, "completed Take Back checkpoint write must dispatch TakeBack");

    // 2. Disk file now holds the queued prompt WITH cancelling: true BEFORE TakeBack ran!
    let after_raw: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(after_raw[0]["unsent"][0]["id"], "msg_q1");
    assert_eq!(after_raw[0]["unsent"][0]["text"], "queued follow-up");
    assert_eq!(after_raw[0]["unsent"][0]["cancelling"], true);

    // 3. NOW Command::TakeBack("msg_q1") has been dispatched!
    assert_eq!(*port.cmds.lock().unwrap(), vec![Command::TakeBack { operation: 1, id: "msg_q1".into() }]);

    // 4. A stale Status (still showing Queued without an operation acknowledgement) keeps cancelling=true!
    port.updates.lock().unwrap().push(Update::Status(Box::new(queued_status)));
    let _ = app.drain_opencode_chats(now);
    assert_eq!(
        app.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent,
        vec![Unsent { id: "msg_q1".into(), text: "queued follow-up".into(), cancelling: true }],
        "stale Queued status must not drop staged Take Back intent before ack"
    );
}

fn parked_terminal() -> Entry {
    let mut row = Entry::opencode(std::env::temp_dir(), true);
    row.opencode_companion = Some("ses_parked".into());
    row.parked_chat = Some(super::super::OpenCodeChatRow {
        requests: Default::default(),
        session: row.opencode_companion.clone(),
        planned_session: None,
        project: None,
        draft: Some("parked draft".into()),
        unsent: vec![crate::opencode_chat::types::Unsent::new("msg_keep", "keep this")],
    });
    row
}

#[test]
fn parked_work_survives_private_close_and_offer_expiry() {
    let Fixture { _scratch: _keep, mut app, file } = fixture("cs-parked-private");
    let mut row = parked_terminal();
    app.source = Source::Demo;
    app.restore_opencode(row.clone());
    app.source = app_source(&file);
    app.restore.second_window = true;
    app.flush_private_tabs().unwrap();
    let side = file.with_file_name(&side_files(&file)[0]);
    assert_eq!(decode(&std::fs::read_to_string(side).unwrap())[0].parked(), row.parked());
    row.offered = 3;
    row.parked_chat.as_mut().unwrap().draft = None;
    let mut deferred = VecDeque::new();
    assert!(super::super::offer::partition(vec![row.clone()], &mut deferred).is_empty());
    assert_eq!(deferred[0].parked(), row.parked());
}

#[test]
fn unanswered_parked_offer_survives_matching_terminal() {
    for known in [false, true] {
        let mut offered = parked_terminal();
        if !known {
            offered.opencode_companion = None;
        }
        let mut open = offered.clone();
        open.parked_chat = None;
        let rows = union(vec![open], [offered.clone()]);
        let again = union(rows, [offered.clone()]);
        assert_eq!(again.len(), 2);
        assert_eq!(decode(&encode(again))[1].parked(), offered.parked());
    }
}

#[test]
fn unresolved_terminal_warns_before_discarding_parked_messages() {
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let row = parked_terminal();
    app.restore_opencode(row.clone());
    let id = app.tabs.active.unwrap();
    assert!(app.tabs.shown().unwrap().opencode_lookup.is_some());
    assert_eq!(rows(&app.tabs, true)[0].parked(), row.parked());
    app.ask_close_tab(id);
    assert!(
        matches!(app.dialog,Some(crate::dialogs::Dialog::Confirm {ref text,..}) if text.contains("draft") && text.contains("may not have reached"))
    );
    assert!(app.tabs.get(id).is_some());
}

#[test]
fn duplicate_restore_keeps_claude_focus() {
    use crate::opencode_chat::types::Attach;
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let row = parked_terminal();
    let chat = app
        .open_opencode_chat_tab(
            Attach { folder: row.cwd.clone(), session: row.opencode_companion.clone(), ..Default::default() },
            None,
        )
        .unwrap();
    app.restore_opencode(row.clone());
    let pending = app.tabs.active.unwrap();
    let claude = open_tab(&mut app, A);
    app.drain_opencode_lookups(Instant::now());
    assert_eq!(app.tabs.get(pending).unwrap().parked_work(), row.parked());
    assert_eq!(app.tabs.active, Some(claude));
    assert_eq!(app.tabs.get(chat).unwrap().opencode_chat.as_ref().unwrap().draft(), None);
}

#[test]
fn late_duplicate_restore_never_appends_to_a_live_prompt() {
    use crate::opencode_chat::types::Attach;
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let row = parked_terminal();
    let chat = app
        .open_opencode_chat_tab(
            Attach { folder: row.cwd.clone(), session: row.opencode_companion.clone(), ..Default::default() },
            None,
        )
        .unwrap();
    app.restore_opencode(row.clone());
    let pending = app.tabs.active.unwrap();
    app.show_tab(chat);
    let now = Instant::now();
    let out = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().paste(now, "typing", None);
    app.finish_opencode_input(chat, now, out);
    app.drain_opencode_lookups(now);
    let pane = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft().as_deref(), Some("typing"));
    assert!(pane.attach().unsent.is_empty());
    assert!(matches!(app.tabs.get(pending).unwrap().opencode_lookup, Some(super::super::TerminalLookup::Retry)));
    let saved = decode(&encode(rows(&app.tabs, true)));
    assert_eq!(saved[0].opencode_chat.as_ref().unwrap().draft.as_deref(), Some("typing"));
    assert_eq!(saved[1].parked(), row.parked());
}

#[test]
fn missing_folder_picker_paste_survives_flip_back_and_restart() {
    let Fixture { _scratch: scratch, mut app, file } = fixture("missing-picker-folder");
    app.source = Source::Demo;
    let mut row = parked_terminal();
    row.cwd = scratch.join("unavailable");
    app.restore_opencode(row.clone());
    let id = app.tabs.active.unwrap();
    app.tabs.get_mut(id).unwrap().opencode_lookup = Some(super::super::TerminalLookup::Retry);
    app.flip_opencode(id);
    app.source = app_source(&file);
    app.opencode_pane_factory = Some(Box::new(|a, d, _| Box::new(crate::opencode_chat_tab::StubPane::new(a, d, true))));
    assert!(!row.cwd.is_dir());
    let now = Instant::now();
    let out = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().paste(now, "new message", None);
    app.finish_opencode_input(id, now, out);
    assert_ne!(app.tabs.active, Some(id));
    assert!(matches!(app.tabs.get(id).unwrap().opencode_lookup, Some(super::super::TerminalLookup::Chat)));
    app.show_tab(id);
    app.retry_opencode_lookup(id);
    assert!(
        matches!(app.dialog.take(),Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains("parked draft"))
    );
    let saved = decode(&encode(rows(&app.tabs, true)));
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].parked(), row.parked());
    let mut restarted = AppState::new(Source::Demo, None, Default::default());
    restarted.source = app_source(&file);
    restarted.opencode_pane_factory = Some(Box::new(|_, _, _| panic!("missing folder must reject attachment")));
    assert!(saved[0].reopens_in_chat(None));
    for entry in saved.clone() {
        restarted.restore_opencode(entry);
    }
    assert_eq!(
        rows(&restarted.tabs, true),
        saved.into_iter().enumerate().map(|(i, row)| Entry { active: i == 1, ..row }).collect::<Vec<_>>()
    );
    for (i, expected) in ["parked draft", "new message"].iter().enumerate() {
        let tab = &restarted.tabs.list[i];
        assert!(matches!(tab.opencode_lookup, Some(super::super::TerminalLookup::Chat)));
        restarted.retry_opencode_lookup(tab.id);
        assert!(
            matches!(restarted.dialog.take(),Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains(expected))
        );
    }
    std::fs::create_dir(&row.cwd).unwrap();
    restarted.opencode_pane_factory =
        Some(Box::new(|a, d, _| Box::new(crate::opencode_chat_tab::StubPane::new(a, d, true))));
    let native = restarted.tabs.list[1].id;
    restarted.retry_opencode_lookup(native);
    assert_eq!(
        restarted.tabs.get(native).unwrap().opencode_chat.as_ref().unwrap().draft().as_deref(),
        Some("new message")
    );
}

#[test]
fn retry_after_typing_in_restored_picker_stays_in_chat_and_terminal_requires_confirmation() {
    use super::super::TerminalLookup;
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let row = parked_terminal();
    app.restore.opencode_choice = Some(true);
    app.restore_opencode(row.clone());
    let id = app.tabs.active.unwrap();
    let now = Instant::now();
    let out = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().paste(now, "new", None);
    app.finish_opencode_input(id, now, out);
    app.show_tab(id);
    app.retry_opencode_lookup(id);
    assert!(app.tabs.shown().unwrap().is_opencode_chat());
    assert!(!app.opencode_terminal_warned);
    app.flip_opencode(id);
    app.drain_opencode_lookups(now);
    let tab = app.tabs.shown().unwrap();
    assert!(matches!(tab.opencode_lookup, Some(TerminalLookup::Confirm)));
    assert!(tab.opencode_companion.is_none());
    assert!(!app.opencode_terminal_warned);
    app.retry_opencode_lookup(id);
    assert!(!app.opencode_terminal_warned);
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    assert!(app.opencode_terminal_warned);
    assert_eq!(app.tabs.shown().unwrap().opencode_companion, row.opencode_companion);
}

#[test]
fn generic_lookup_retry_does_not_confirm_session_launch() {
    use super::super::TerminalLookup;
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.restore_opencode(parked_terminal());
    let id = app.tabs.active.unwrap();
    app.tabs.get_mut(id).unwrap().opencode_lookup = Some(TerminalLookup::Retry);
    app.retry_opencode_lookup(id);
    assert!(matches!(app.tabs.shown().unwrap().opencode_lookup, Some(TerminalLookup::Confirm)));
    assert!(!app.opencode_terminal_warned);
    assert!(app.tabs.shown().unwrap().opencode_companion.is_none());
}

#[test]
fn inactive_terminal_menu_requires_visible_warning_and_explicit_acceptance() {
    use crate::dialogs::{self, Dialog, Pending};
    let mut app = AppState::new(Source::Demo, None, Default::default());
    let row = parked_terminal();
    let now = Instant::now();
    app.restore_opencode(row.clone());
    app.drain_opencode_lookups(now);
    let id = app.tabs.active.unwrap();
    let other = open_tab(&mut app, A);
    for choice in [dialogs::CANCEL, dialogs::OK] {
        app.show_tab(other);
        app.tab_menu(id, mdshared_ui::gfx::Rect::default());
        let menu = app.menu.take().unwrap().1;
        let item = menu.items.iter().find(|item| item.label == "Reopen session in OpenCode").unwrap();
        assert_eq!(app.tabs.active, Some(other));
        app.tab_menu_chosen(now, id, item.id);
        assert_eq!(app.tabs.active, Some(id));
        assert!(matches!(&app.dialog,Some(Dialog::Confirm{then:Pending::ReopenOpencodeTerminal(t),text,..})
            if *t==id && text==crate::opencode_chat_tab::TERMINAL_WARNING));
        assert!(!app.opencode_terminal_warned);
        assert!(app.tabs.shown().unwrap().opencode_companion.is_none());
        dialogs::click(&mut app, now, choice, 0.0);
        assert_eq!(app.opencode_terminal_warned, choice == dialogs::OK);
        assert_eq!(app.tabs.shown().unwrap().opencode_companion.is_some(), choice == dialogs::OK);
    }
    assert_eq!(app.tabs.shown().unwrap().opencode_companion, row.opencode_companion);
}
