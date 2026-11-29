use super::*;
use crate::settings_sync::{Share, sync};
use crate::util::read_json;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;
use std::path::PathBuf;

const DIR: &str = r"C:\Users\user1\.claude\projects";

fn dirs() -> Vec<String> {
    vec![DIR.to_owned()]
}

fn home() -> PathBuf {
    PathBuf::from(r"C:\Users\user1")
}

/// The text with the entry added, checked to read back as the value with it.
fn added(text: &str) -> String {
    let value: Value = serde_json::from_str(text).unwrap();
    let add = missing(&value, &dirs(), &home()).unwrap();
    let new = add_to_text(text, &add).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&new).unwrap(), with(&value, &add), "{new}");
    new
}

#[test]
fn the_entry_goes_into_the_files_own_layout_and_nothing_else_moves() {
    // Claude Code's layout: two spaces; an allow list there already, keys in the user's order.
    let text = "{\n  \"env\": {\n    \"A\": \"}\\\"{\"\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Write(~/x/**)\"\n    ]\n  },\n  \"model\": \"sonnet\"\n}\n";
    assert_eq!(
        added(text),
        "{\n  \"env\": {\n    \"A\": \"}\\\"{\"\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Write(~/x/**)\"\n    ],\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  },\n  \"model\": \"sonnet\"\n}\n"
    );
    // A list of the user's own: the entry goes last, the user's stay.
    let text = "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"D:\\\\work\"\n    ]\n  }\n}\n";
    assert_eq!(
        added(text),
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"D:\\\\work\",\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}\n"
    );
    // No permissions: a new last member.
    assert_eq!(
        added("{\n  \"model\": \"opus\"\n}"),
        "{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}"
    );
    // Tabs and CRLF are kept.
    assert_eq!(
        added("{\r\n\t\"model\": \"opus\"\r\n}\r\n"),
        "{\r\n\t\"model\": \"opus\",\r\n\t\"permissions\": {\r\n\t\t\"additionalDirectories\": [\r\n\t\t\t\"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\r\n\t\t]\r\n\t}\r\n}\r\n"
    );
    // One line stays one line.
    assert_eq!(
        added(r#"{"model":"opus","permissions":{"allow":[]}}"#),
        r#"{"model":"opus","permissions":{"allow":[],"additionalDirectories":["C:\\Users\\user1\\.claude\\projects"]}}"#
    );
    // Empty objects and lists.
    assert_eq!(
        added("{}\n"),
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}\n"
    );
    assert_eq!(
        added("{\n  \"permissions\": {}\n}"),
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}"
    );
    assert_eq!(
        added("{\n  \"permissions\": {\n    \"additionalDirectories\": []\n  }\n}"),
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}"
    );
}

#[test]
fn an_entry_in_any_spelling_of_the_same_path_counts_and_odd_shapes_are_left_alone() {
    for spelling in [
        r"C:\Users\user1\.claude\projects",
        r"c:/users/USER1/.claude/projects/",
        r"~/.claude/projects",
        r"~\.claude\projects\",
        r"\\?\C:\Users\user1\.claude\projects",
    ] {
        let value = json!({"permissions": {"additionalDirectories": ["D:\\x", spelling]}});
        assert_eq!(missing(&value, &dirs(), &home()), Some(vec![]), "{spelling}");
    }
    let value = json!({"permissions": {"additionalDirectories": [r"C:\Users\user1\.claude"]}});
    assert_eq!(missing(&value, &dirs(), &home()), Some(dirs()), "a parent folder is another entry");
    // Not what Switch can add to without changing what the user wrote.
    assert_eq!(missing(&json!({"permissions": "ask"}), &dirs(), &home()), None);
    assert_eq!(missing(&json!({"permissions": {"additionalDirectories": "C:\\x"}}), &dirs(), &home()), None);
    // The same folder twice in the wanted list goes in once.
    let twice = vec![DIR.to_owned(), DIR.to_lowercase()];
    assert_eq!(missing(&json!({}), &twice, &home()), Some(dirs()));
    assert!(only_ours(&with(&json!({}), &dirs()), &dirs(), &home()));
    assert!(!only_ours(&with(&json!({"model": "opus"}), &dirs()), &dirs(), &home()));
}

fn link(link: &Path, target: &Path) {
    std::fs::create_dir_all(target).unwrap();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(windows)]
    crate::share::junction::create(link, target).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn real(path: &Path) -> String {
    plain(&std::fs::canonicalize(path).unwrap()).unwrap()
}

#[test]
fn the_targets_are_the_real_folders_behind_links_switch_made() {
    let t = TempDir::new("la-targets");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let [main, work] = [&config.accounts[0], &config.accounts[1]];
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    assert!(targets(&roots, main).is_empty(), "the first account's own folder is no link");
    assert!(targets(&roots, work).is_empty(), "not linked yet");
    crate::share::apply(&roots, work).unwrap();
    assert_eq!(targets(&roots, work), [real(&projects)]);
    assert!(!targets(&roots, work)[0].starts_with(r"\\?\"));

    // A link elsewhere is the owner's own: not Switch's to allow.
    let t = TempDir::new("la-elsewhere");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
    link(&config.accounts[1].cli_dir.join("projects"), &t.0.join("elsewhere"));
    assert!(targets(&roots, &config.accounts[1]).is_empty());

    // The first account's projects is itself a link: both reach its end.
    let t = TempDir::new("la-primary-link");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let [main, work] = [&config.accounts[0], &config.accounts[1]];
    let store = t.0.join("store").join("projects");
    link(&roots.primary_cli_dir().join("projects"), &store);
    crate::share::apply(&roots, work).unwrap();
    assert_eq!(targets(&roots, main), [real(&store)]);
    assert_eq!(targets(&roots, work), [real(&store)]);
}

fn settings(account: &Account) -> String {
    std::fs::read_to_string(account.cli_dir.join("settings.json")).unwrap()
}

fn entries(account: &Account) -> Value {
    read_json(&account.cli_dir.join("settings.json")).unwrap()["permissions"]["additionalDirectories"].clone()
}

#[test]
fn the_sync_adds_the_entry_everywhere_once_and_neither_reverts_nor_repeats_it() {
    let t = TempDir::new("la-sync");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let mine = "{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"allow\": [\"Read\"],\n    \"additionalDirectories\": [\"D:\\\\mine\"]\n  },\n  \"unknownKey\": [1, 2.50]\n}\n";
    put(&main.cli_dir.join("settings.json"), mine);
    for account in [work, home] {
        crate::share::apply(&roots, account).unwrap();
    }
    let share = Share::default();
    sync(&roots, &config, &share).unwrap();
    let want = json!(["D:\\mine", real(&projects)]);
    for account in [main, work, home] {
        assert_eq!(entries(account), want, "{}", account.slug);
    }
    // The first account's file changed only by the entry.
    let text = settings(main);
    assert!(text.starts_with("{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"allow\": [\"Read\"],\n    \"additionalDirectories\": [\"D:\\\\mine\",") && text.contains("\"unknownKey\": [1, 2.50]"), "{text}");
    let before: Vec<String> = [main, work, home].iter().map(|a| settings(a)).collect();
    assert_eq!(sync(&roots, &config, &share).unwrap(), Default::default(), "nothing changed");
    assert_eq!(before, [main, work, home].iter().map(|a| settings(a)).collect::<Vec<_>>());

    // A /model in Work goes everywhere with the entry kept, once.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut changed = read_json(&work.cli_dir.join("settings.json")).unwrap();
    changed["model"] = json!("haiku");
    put(&work.cli_dir.join("settings.json"), &serde_json::to_string_pretty(&changed).unwrap());
    let report = sync(&roots, &config, &share).unwrap();
    assert_eq!(report.settings.unwrap().0, "work");
    for account in [main, work, home] {
        assert_eq!(read_json(&account.cli_dir.join("settings.json")).unwrap()["model"], "haiku");
        assert_eq!(entries(account), want, "{}", account.slug);
    }

    // The user removes the entry by hand in Home: it comes back, and Home's other change stays.
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(
        &home.cli_dir.join("settings.json"),
        &json!({"model": "fable", "permissions": {"allow": ["Read"], "additionalDirectories": ["D:\\mine"]}})
            .to_string(),
    );
    sync(&roots, &config, &share).unwrap();
    for account in [main, work, home] {
        assert_eq!(read_json(&account.cli_dir.join("settings.json")).unwrap()["model"], "fable");
        assert_eq!(entries(account), want, "{}", account.slug);
    }
}

#[test]
fn a_new_or_switched_off_account_gets_its_entry_and_a_broken_file_is_never_replaced() {
    let t = TempDir::new("la-own");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    put(&main.cli_dir.join("settings.json"), r#"{"model":"opus"}"#);
    let share = Share { master: "main".into(), off: vec!["home".into()] };
    sync(&roots, &config, &share).unwrap();
    let work_now = read_json(&work.cli_dir.join("settings.json")).unwrap();
    assert_eq!(work_now, json!({"model": "opus"}), "nothing linked yet: nothing to add");

    for account in [work, home] {
        crate::share::apply(&roots, account).unwrap();
    }
    sync(&roots, &config, &share).unwrap();
    let want = json!([real(&projects)]);
    // Work shares and had no file: it gets the shared settings with the entry.
    assert_eq!(
        read_json(&work.cli_dir.join("settings.json")).unwrap(),
        json!({"model": "opus", "permissions": {"additionalDirectories": want}})
    );
    assert_eq!(entries(main), want);
    // Home keeps its own settings: a file of its own with only the entry.
    assert_eq!(
        read_json(&home.cli_dir.join("settings.json")).unwrap(),
        json!({"permissions": {"additionalDirectories": want}})
    );

    // Home joins: its file of nothing but the entry does not win over the shared settings.
    let joined = Share::default();
    sync(&roots, &config, &joined).unwrap();
    assert_eq!(read_json(&home.cli_dir.join("settings.json")).unwrap()["model"], "opus");
    assert_eq!(read_json(&main.cli_dir.join("settings.json")).unwrap()["model"], "opus");
    assert_eq!(entries(home), want);

    // A broken file is left as it is and reported; the others still get theirs.
    put(&home.cli_dir.join("settings.json"), "{ not json");
    let report = sync(&roots, &config, &joined).unwrap();
    assert_eq!(report.unreadable, ["home"]);
    assert_eq!(std::fs::read_to_string(home.cli_dir.join("settings.json")).unwrap(), "{ not json");
    // A permissions value Switch cannot add to is left too.
    let odd = r#"{"model":"opus","permissions":"ask"}"#;
    put(&home.cli_dir.join("settings.json"), odd);
    let off = Share { master: "main".into(), off: vec!["home".into()] };
    let report = sync(&roots, &config, &off).unwrap();
    assert_eq!(report.unreadable, ["home"]);
    assert_eq!(std::fs::read_to_string(home.cli_dir.join("settings.json")).unwrap(), odd);
}

#[test]
fn a_single_account_with_a_linked_projects_folder_gets_the_entry_and_a_backup_is_kept() {
    let t = TempDir::new("la-single");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = &config.accounts[0];
    let store = t.0.join("store");
    link(&roots.primary_cli_dir().join("projects"), &store);
    let text = "{\n  \"model\": \"opus\"\n}\n";
    put(&main.cli_dir.join("settings.json"), text);
    sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(entries(main), json!([real(&store)]));
    let backups = roots.config_file().with_file_name("settings-backups");
    let kept: Vec<_> = std::fs::read_dir(backups).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), text);
    // Nothing to add: nothing written, no second backup.
    let now = settings(main);
    sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(settings(main), now);
}

#[test]
fn a_file_changed_between_the_read_and_the_rename_is_left_as_it_is_now() {
    let t = TempDir::new("la-race");
    let path = t.0.join("settings.json");
    put(&path, "{\"b\":2}");
    let refused = crate::cc_config::replace_if_same(&path, Some(b"{\"a\":1}"), b"{\"a\":1,\"x\":[]}");
    assert!(matches!(refused, Err(None)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"b\":2}");
    let names: Vec<_> = std::fs::read_dir(&t.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "no temporary file is left: {names:?}");
}

#[test]
fn a_second_window_waits_for_the_first_ones_sync() {
    let t = TempDir::new("la-lock");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let held = crate::util::lock_beside(&roots.config_file().with_file_name("settings-sync.json")).unwrap();
    let started = std::time::Instant::now();
    assert!(sync(&roots, &config, &Share::default()).is_err(), "busy");
    assert!(started.elapsed() >= std::time::Duration::from_secs(1), "it waited");
    drop(held);
    assert!(sync(&roots, &config, &Share::default()).is_ok());
}
