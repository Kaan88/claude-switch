use super::*;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;

struct Rig {
    _dir: TempDir,
    roots: Roots,
    cfg: Config,
}

impl Rig {
    fn new() -> Self {
        let rig = Self::unsynced();
        rig.sync().unwrap();
        rig
    }

    fn unsynced() -> Self {
        let dir = TempDir::new("accounts-review");
        let roots = dir.roots();
        let cfg = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
        let rig = Self { _dir: dir, roots, cfg };
        for i in 0..3 {
            put(&rig.path(i, false), r#"{"model":"old","other":1}"#);
            put(&rig.path(i, true), r#"{"verbose":false,"mcpServers":{"a":{"command":"a"},"b":{"command":"b"}}}"#);
        }
        rig
    }

    fn path(&self, i: usize, prefs: bool) -> PathBuf {
        file_of(&self.roots, &self.cfg.accounts[i], !prefs)
    }

    fn sync(&self) -> Result<Report, Refusal> {
        sync(&self.roots, &self.cfg, &self.cfg.settings_share)
    }

    fn get(&self, i: usize, prefs: bool) -> Value {
        read_json_bom(&self.path(i, prefs)).unwrap().0
    }
}

#[test]
fn unreadable_on_the_turn_it_first_misses() {
    for prefs in [false, true] {
        let r = Rig::new();
        let old = r.get(2, prefs);
        let mut new = old.clone();
        new[if prefs { "verbose" } else { "model" }] = json!(true);
        put(&r.path(0, prefs), &new.to_string());
        put(&r.path(2, prefs), "{");
        r.sync().unwrap();
        put(&r.path(2, prefs), &old.to_string());
        r.sync().unwrap();
        assert!((0..3).all(|i| r.get(i, prefs) == new));
    }
}

#[test]
fn cannot_record_the_decision_so_no_account_is_written() {
    let r = Rig::new();
    let p = state_file(&r.roots);
    let mut perms = std::fs::metadata(&p).unwrap().permissions();
    let original = perms.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&p, perms).unwrap();
    put(&r.path(1, false), r#"{"model":"new"}"#);
    let result = r.sync();
    let save = set(&r.roots, &r.cfg, Setting::Theme, Some(json!("light")));
    std::fs::set_permissions(&p, original).unwrap();
    assert!(result.is_err() && save.is_err());
    assert_eq!(r.get(0, false), json!({"model":"old","other":1}));
}

#[test]
fn broken_record_is_not_a_first_run_or_a_source_of_error_text() {
    let r = Rig::new();
    for invalid in ["{secret-fixture", "{}", r#"{"settings":[],"prefs":{}}"#] {
        put(&state_file(&r.roots), invalid);
        put(&r.path(1, false), r#"{"model":"new"}"#);
        let err = r.sync().unwrap_err();
        assert!(!err.to_string().contains("secret-fixture"));
        assert_eq!(r.get(1, false), json!({"model":"new"}));
        assert_eq!(std::fs::read_to_string(state_file(&r.roots)).unwrap(), invalid);
    }
}

#[test]
fn losing_the_record_after_a_failed_master_write_is_not_a_first_sync() {
    let r = Rig::new();
    let path = r.path(0, false);
    let original = std::fs::metadata(&path).unwrap().permissions();
    let mut perms = original.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();
    put(&r.path(1, false), r#"{"model":"new"}"#);
    let missed = r.sync();
    std::fs::set_permissions(&path, original).unwrap();
    assert!(missed.is_err());
    std::fs::remove_file(state_file(&r.roots)).unwrap();
    assert!(r.sync().is_err());
    assert_eq!(r.get(1, false)["model"], "new");
    assert_eq!(r.get(2, false)["model"], "new");
}

#[test]
fn another_windows_turn_protects_the_whole_save() {
    let r = Rig::new();
    let _other = crate::util::lock_beside(&state_file(&r.roots)).unwrap();
    assert!(set(&r.roots, &r.cfg, Setting::Theme, Some(json!("light"))).is_err());
    assert!(r.get(0, false).get("theme").is_none());
}

#[test]
fn empty_settings_object_cannot_erase_the_others() {
    let r = Rig::new();
    put(&r.path(0, false), "{}");
    r.sync().unwrap();
    assert!((0..3).all(|i| r.get(i, false)["other"] == 1));
}

#[test]
fn mcp_edits_to_different_servers_merge_including_a_deletion() {
    let r = Rig::new();
    put(&r.path(0, true), r#"{"mcpServers":{"a":{"command":"master"}}}"#);
    put(&r.path(1, true), r#"{"mcpServers":{"a":{"env":{"T":"test"}},"b":{"command":"b"},"c":{}}}"#);
    r.sync().unwrap();
    assert!((0..3).all(|i| r.get(i, true)[MCP] == json!({"a":{"command":"master"},"c":{}})));
}

#[test]
fn a_changed_behind_server_list_keeps_the_edit_it_missed() {
    let r = Rig::new();
    let p = r.path(2, true);
    let original = std::fs::metadata(&p).unwrap().permissions();
    let mut perms = original.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&p, perms).unwrap();
    put(&r.path(0, true), r#"{"mcpServers":{"a":{"command":"new"}}}"#);
    assert!(r.sync().is_err());
    std::fs::set_permissions(&p, original).unwrap();
    let mut home = r.get(2, true);
    home[MCP]["c"] = json!({});
    put(&p, &home.to_string());
    r.sync().unwrap();
    assert!((0..3).all(|i| r.get(i, true)[MCP] == json!({"a":{"command":"new"},"c":{}})));
}

#[test]
fn prefs_retry_even_if_the_failed_insert_had_no_old_value() {
    let r = Rig::new();
    let p = r.path(2, true);
    put(&p, r#"{"counter":4}"#);
    let original = std::fs::metadata(&p).unwrap().permissions();
    let mut permissions = original.clone();
    permissions.set_readonly(true);
    std::fs::set_permissions(&p, permissions).unwrap();
    put(&r.path(0, true), r#"{"verbose":true}"#);
    let result = r.sync();
    let during = r.get(2, true);
    std::fs::set_permissions(&p, original).unwrap();
    // There is no healthy source on the retry. Only the pending insert can fill this key.
    for i in [0, 1] {
        put(&r.path(i, true), "{");
    }
    r.sync().unwrap();
    assert!(result.is_err());
    assert_eq!(during, json!({"counter":4}));
    assert_eq!(r.get(2, true)["verbose"], true);
    assert_eq!(r.get(2, true)["counter"], 4);
}

#[test]
fn running_account_and_held_master_lock_block_global_writes() {
    let r = Rig::new();
    let pid = std::process::id();
    put(
        &r.cfg.accounts[1].cli_dir.join(format!("sessions/{pid}.json")),
        &json!({"pid":pid,"sessionId":"0b4f5a64-1c0e-4a43-9a43-1f4c2b1f8f10","cwd":"C:/test"}).to_string(),
    );
    put(&r.path(0, true), r#"{"verbose":true}"#);
    assert!(r.sync().is_err());
    assert_eq!(r.get(1, true)["verbose"], false);
    std::fs::create_dir(r.path(0, true).with_extension("json.lock")).unwrap();
    assert!(set(&r.roots, &r.cfg, Setting::Verbose, Some(json!(false))).is_err());
    assert_eq!(r.get(0, true)["verbose"], true);
}

#[test]
fn account_that_rejoins_a_singleton_does_not_export_its_private_changes() {
    let mut r = Rig::new();
    r.cfg.settings_share.off = vec!["home".into(), "work".into()];
    r.sync().unwrap();
    put(&r.path(1, false), r#"{"model":"private"}"#);
    put(&r.path(1, true), r#"{"verbose":true,"mcpServers":{"private":{}}}"#);
    r.cfg.settings_share.off.clear();
    r.sync().unwrap();
    assert_eq!(r.get(0, false)["model"], "old");
    assert_eq!(r.get(0, true)["verbose"], false);
    assert!(r.get(0, true)[MCP].get("private").is_none());
}

#[test]
fn a_returning_private_list_cannot_win_while_the_shared_files_are_unavailable() {
    let mut r = Rig::new();
    r.cfg.settings_share.off.push("work".into());
    r.sync().unwrap();
    put(&r.path(1, true), r#"{"mcpServers":{"private":{}}}"#);
    for i in [0, 2] {
        put(&r.path(i, true), "{");
    }
    r.cfg.settings_share.off.clear();
    for _ in 0..2 {
        r.sync().unwrap();
    }
    put(&r.path(0, true), r#"{"numStartups":4}"#);
    r.sync().unwrap();
    assert!(r.get(0, true)[MCP].get("private").is_none());
    assert!(read_json(&state_file(&r.roots)).unwrap()["prefs"][MCP].get("private").is_none());
}

#[test]
fn launch_never_seeds_an_account_with_sharing_off() {
    let mut r = Rig::new();
    r.cfg.settings_share.off.push("work".into());
    std::fs::remove_file(r.path(1, true)).unwrap();
    crate::launch::login(&r.roots, &r.cfg, "work").unwrap();
    assert!(!r.path(1, true).exists());
}

#[test]
fn launch_seeds_only_the_elected_servers_even_when_main_is_private() {
    let mut r = Rig::new();
    r.cfg.settings_share = Share { master: "work".into(), off: vec!["main".into()], separate: Vec::new() };
    put(&r.path(0, true), r#"{"mcpServers":{"private":{}}}"#);
    put(&r.path(1, true), "\u{feff}{\"mcpServers\":{\"shared\":{}},\"oauthAccount\":{\"local\":1}}");
    std::fs::remove_file(r.path(2, true)).unwrap();
    crate::launch::login(&r.roots, &r.cfg, "home").unwrap();
    assert_eq!(r.get(2, true), json!({"mcpServers":{"shared":{}}}));
}

#[test]
fn advanced_settings_and_account_status_read_a_marked_file() {
    let r = Rig::new();
    let p = r.path(1, true);
    put(&p, "\u{feff}{\"oauthAccount\":{},\"counter\":1}");
    put(&r.cfg.accounts[1].cli_dir.join(".credentials.json"), "{}");
    assert!(crate::accounts::status(&r.roots, &r.cfg.accounts[1]).cli_logged_in);
    assert!(crate::cc_config::read(&p).unwrap().is_some());
    let entry = crate::cc_config::ENTRIES.iter().find(|e| e.key == "copyOnSelect").unwrap();
    crate::cc_config::save(&r.roots, &r.cfg, &r.cfg.accounts[1], entry, None, Some(json!(true)), false).unwrap();
    assert!(std::fs::read(&p).unwrap().starts_with(BOM));
    assert_eq!(r.get(1, true)["counter"], 1);
}

#[test]
fn nested_public_setting_editor_accepts_a_non_object_without_panicking() {
    let mut invalid = json!([]);
    crate::cc_config::put(&mut invalid, "worktree.baseRef", Some(json!("head")));
    assert_eq!(invalid, json!([]));
}

#[test]
fn a_conflict_report_never_needs_user_supplied_keys_or_values() {
    let r = Rig::new();
    let old = json!({"env":{"secret-fixture-name":"old"}});
    let missed = json!({"env":{"secret-fixture-name":"shared"}});
    let new = json!({"env":{"secret-fixture-name":"secret-fixture-value"}});
    let mut state = read_json(&state_file(&r.roots)).unwrap();
    state["behind"]["home"] = old;
    state["settings"] = missed.clone();
    put(&state_file(&r.roots), &state.to_string());
    for i in [0, 1] {
        put(&r.path(i, false), &missed.to_string());
    }
    put(&r.path(2, false), &new.to_string());
    let report = r.sync().unwrap();
    assert!(report.kept.is_some() && !format!("{report:?}").contains("secret-fixture"));
    assert_eq!(r.get(0, false), new);
}

#[test]
fn a_nested_edit_does_not_discard_an_unrecognised_parent() {
    let r = Rig::new();
    let raw = r#"{"permissions":"secret-fixture","worktree":[42]}"#;
    for i in 0..3 {
        put(&r.path(i, false), raw);
    }
    r.sync().unwrap();
    let a = &r.cfg.accounts[0];
    let entry = crate::cc_config::ENTRIES.iter().find(|e| e.key == "worktree.baseRef").unwrap();
    for err in [
        set(&r.roots, &r.cfg, Setting::PermissionMode, Some(json!("plan"))).err(),
        crate::cc_config::save(&r.roots, &r.cfg, a, entry, None, Some(json!("head")), false).err(),
    ] {
        assert!(!err.unwrap().to_string().contains("secret-fixture"));
    }
    for i in 0..3 {
        assert_eq!(std::fs::read_to_string(r.path(i, false)).unwrap(), raw);
    }
}

#[test]
fn an_invalid_server_definition_is_not_a_shared_list() {
    let r = Rig::new();
    let before = r.get(1, true);
    put(&r.path(0, true), r#"{"mcpServers":{"a":null}}"#);
    r.sync().unwrap();
    assert_eq!(r.get(1, true), before);
}

#[test]
fn first_sync_keeps_servers_with_different_names() {
    let r = Rig::unsynced();
    put(&r.path(0, true), r#"{"mcpServers":{"one":{}}}"#);
    put(&r.path(1, true), r#"{"mcpServers":{"two":{}}}"#);
    std::fs::remove_file(r.path(2, true)).unwrap();
    r.sync().unwrap();
    assert_eq!(r.get(0, true)[MCP], json!({"one":{},"two":{}}));
}

#[test]
fn a_healthy_copy_fills_missing_keys_but_no_list_is_seeded_from_an_abandoned_record() {
    let r = Rig::new();
    put(&r.path(1, true), r#"{"counter":4}"#);
    r.sync().unwrap();
    assert_eq!(r.get(1, true)[MCP], r.get(0, true)[MCP]);
    assert_eq!(r.get(1, true)["verbose"], false);
    assert_eq!(r.get(1, true)["counter"], 4);
    for i in 0..3 {
        put(&r.path(i, true), "{}");
    }
    std::fs::remove_file(r.path(2, true)).unwrap();
    crate::launch::login(&r.roots, &r.cfg, "home").unwrap();
    assert!(!r.path(2, true).exists());
}

#[test]
fn explicit_resets_reach_the_other_accounts_even_for_the_last_key() {
    let r = Rig::new();
    for i in 0..3 {
        put(&r.path(i, false), r#"{"model":"custom"}"#);
    }
    r.sync().unwrap();
    for (setting, prefs, key) in [(Setting::Model, false, "model"), (Setting::Verbose, true, "verbose")] {
        set(&r.roots, &r.cfg, setting, None).unwrap();
        r.sync().unwrap();
        for i in 0..3 {
            assert!(r.get(i, prefs).get(key).is_none());
        }
    }
}

#[test]
fn a_stale_window_cannot_copy_private_settings_after_an_opt_out() {
    let r = Rig::new();
    let mut current = r.cfg.clone();
    current.settings_share.off.push("work".into());
    crate::config::save(&r.roots, &current).unwrap();
    put(&r.path(1, false), r#"{"model":"private"}"#);
    assert!(r.sync().is_err());
    assert_eq!(r.get(0, false)["model"], "old");
}

#[test]
fn simple_page_wont_make_a_one_key_global_file() {
    let r = Rig::new();
    let p = r.path(0, true);
    std::fs::remove_file(&p).unwrap();
    assert!(set(&r.roots, &r.cfg, Setting::Verbose, Some(json!(true))).is_err());
    assert!(!p.exists());
}

#[test]
fn backups_in_the_same_millisecond_survive_and_pruning_leaves_personal_files() {
    let r = Rig::new();
    let dir = backup_dir(&r.roots);
    std::fs::create_dir_all(&dir).unwrap();
    let a = &r.cfg.accounts[0];
    for b in [b"one", b"two"] {
        backup_at(&dir, a, "settings.json", b, 7).unwrap();
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    put(&dir.join("manual-settings.json"), "personal");
    for t in 8..48 {
        backup_at(&dir, a, "settings.json", b"new", t).unwrap();
    }
    assert_eq!(std::fs::read(dir.join("manual-settings.json")).unwrap(), b"personal");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), BACKUPS + 1);
}
