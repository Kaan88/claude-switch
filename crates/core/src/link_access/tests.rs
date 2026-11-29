use super::*;
use crate::settings_sync::{Share, forget_account, sync};
use crate::util::read_json;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;
use std::path::PathBuf;

const DIR: &str = r"C:\Users\user1\.claude\projects";

fn home() -> PathBuf {
    PathBuf::from(r"C:\Users\user1")
}

/// The text with the entry added (checked to read back as the value with it), and what was made.
fn added(text: &str) -> (String, Made) {
    let value: Value = serde_json::from_str(text).unwrap();
    let (with, made) = add_one(&value, DIR).unwrap();
    let new = add_to_text(text, &[DIR.to_owned()]).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&new).unwrap(), with, "{new}");
    (new, made)
}

/// Every layout: the entry goes in in the file's own layout, and taking it out gives back the
/// file byte for byte.
fn round_trip(text: &str, want: &str, made: Made) {
    let (new, got) = added(text);
    assert_eq!((new.as_str(), got), (want, made));
    let back = remove_from_text(&new, DIR, made, &home()).unwrap();
    assert_eq!(back, text, "taken out again");
    let value: Value = serde_json::from_str(&new).unwrap();
    assert_eq!(remove_one(&value, DIR, made, &home()), serde_json::from_str::<Value>(text).unwrap());
}

#[test]
fn the_entry_goes_into_the_files_own_layout_and_comes_out_leaving_it_as_it_was() {
    // Claude Code's layout: two spaces; an allow list there already, keys in the user's order.
    round_trip(
        "{\n  \"env\": {\n    \"A\": \"}\\\"{\"\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Write(~/x/**)\"\n    ]\n  },\n  \"model\": \"sonnet\"\n}\n",
        "{\n  \"env\": {\n    \"A\": \"}\\\"{\"\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Write(~/x/**)\"\n    ],\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  },\n  \"model\": \"sonnet\"\n}\n",
        Made::List,
    );
    // A list of the user's own: the entry goes last, the user's stay.
    round_trip(
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"D:\\\\work\"\n    ]\n  }\n}\n",
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"D:\\\\work\",\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}\n",
        Made::Item,
    );
    // No permissions: a new last member.
    round_trip(
        "{\n  \"model\": \"opus\"\n}",
        "{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}",
        Made::Permissions,
    );
    // Tabs and CRLF are kept.
    round_trip(
        "{\r\n\t\"model\": \"opus\"\r\n}\r\n",
        "{\r\n\t\"model\": \"opus\",\r\n\t\"permissions\": {\r\n\t\t\"additionalDirectories\": [\r\n\t\t\t\"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\r\n\t\t]\r\n\t}\r\n}\r\n",
        Made::Permissions,
    );
    // One line stays one line.
    round_trip(
        r#"{"model":"opus","permissions":{"allow":[]}}"#,
        r#"{"model":"opus","permissions":{"allow":[],"additionalDirectories":["C:\\Users\\user1\\.claude\\projects"]}}"#,
        Made::List,
    );
    // Empty objects and lists.
    round_trip(
        "{}\n",
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}\n",
        Made::Permissions,
    );
    round_trip(
        "{\n  \"permissions\": {}\n}",
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}",
        Made::List,
    );
    round_trip(
        "{\n  \"permissions\": {\n    \"additionalDirectories\": []\n  }\n}",
        "{\n  \"permissions\": {\n    \"additionalDirectories\": [\n      \"C:\\\\Users\\\\user1\\\\.claude\\\\projects\"\n    ]\n  }\n}",
        Made::Item,
    );
    // Taken out from the middle of the user's list, only the entry goes.
    let text =
        "{\"permissions\":{\"additionalDirectories\":[\"D:\\\\a\", \"C:/Users/user1/.claude/projects\", \"D:\\\\b\"]}}";
    assert_eq!(
        remove_from_text(text, DIR, Made::Item, &home()).unwrap(),
        "{\"permissions\":{\"additionalDirectories\":[\"D:\\\\a\", \"D:\\\\b\"]}}"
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
        assert!(present(&value, DIR, &home()), "{spelling}");
    }
    let value = json!({"permissions": {"additionalDirectories": [r"C:\Users\user1\.claude"]}});
    assert!(!present(&value, DIR, &home()), "a parent folder is another entry");
    // Not what Switch can add to without changing what the user wrote.
    assert_eq!(add_one(&json!({"permissions": "ask"}), DIR), None);
    assert_eq!(add_one(&json!({"permissions": {"additionalDirectories": "C:\\x"}}), DIR), None);
    // A file of nothing but a list of folders (or nothing) is no settings of the user's.
    assert!(only_dirs(&json!({"permissions": {"additionalDirectories": ["D:\\any"]}})));
    assert!(only_dirs(&json!({"permissions": {"additionalDirectories": []}})));
    assert!(only_dirs(&json!({})));
    assert!(!only_dirs(&json!({"permissions": {"additionalDirectories": [], "allow": []}})));
    assert!(!only_dirs(&json!({"permissions": {"additionalDirectories": ["D:\\x"]}, "model": "opus"})));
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
fn the_targets_are_only_links_switch_made_to_a_projects_folder() {
    let t = TempDir::new("la-targets");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let [main, work] = [&config.accounts[0], &config.accounts[1]];
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    assert!(targets(&roots, main).is_empty(), "the first account holds the real folder: no link there");
    assert!(targets(&roots, work).is_empty(), "not linked yet");
    crate::share::apply(&roots, work).unwrap();
    assert_eq!(targets(&roots, work), [real(&projects)]);
    assert!(!targets(&roots, work)[0].starts_with(r"\\?\"));

    // A projects folder of the account's own (Conflict) or a link elsewhere: nothing.
    let t = TempDir::new("la-elsewhere");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
    link(&config.accounts[1].cli_dir.join("projects"), &t.0.join("elsewhere"));
    put(&config.accounts[2].cli_dir.join("projects").join("C--x").join("s.jsonl"), "{}");
    assert!(targets(&roots, &config.accounts[1]).is_empty());
    assert!(targets(&roots, &config.accounts[2]).is_empty());

    // The first account's projects is itself a link: both reach its end through a link.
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

#[test]
fn a_target_broader_than_a_projects_folder_is_refused() {
    let roots = Roots { home: home(), appdata: PathBuf::from(r"C:\Users\user1\AppData\Roaming") };
    let dirs = [PathBuf::from(r"C:\Users\user1\.claude"), PathBuf::from(r"C:\Users\user1\.claude-accounts\w\cli")];
    assert_eq!(too_broad(DIR, &roots, &dirs), None);
    assert_eq!(too_broad(r"D:\data\projects", &roots, &dirs), None);
    assert!(too_broad(r"D:\data\store", &roots, &dirs).is_some(), "not named projects");
    assert!(too_broad(r"C:\", &roots, &dirs).is_some());
    assert!(too_broad(r"D:\projects", &roots, &dirs).is_some(), "right under a drive's root");
    assert!(too_broad(r"\\server\share\projects", &roots, &dirs).is_some(), "right under a share's root");
    let odd = Roots { home: PathBuf::from(r"C:\Users\projects"), ..roots.clone() };
    assert!(too_broad(r"C:\Users\projects", &odd, &dirs).is_some(), "the home folder");
    let inside = [PathBuf::from(r"D:\x\projects\.claude")];
    assert!(too_broad(r"D:\x\projects", &roots, &inside).is_some(), "it holds a config folder");

    // In a sync the refusal is said once.
    let t = TempDir::new("la-broad");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let store = t.0.join("store");
    link(&roots.primary_cli_dir().join("projects"), &store);
    crate::share::apply(&roots, &config.accounts[1]).unwrap();
    let report = sync(&roots, &config, &Share::default()).unwrap();
    assert!(report.links_added.is_empty());
    assert_eq!(report.links_notes.len(), 2, "{:?}", report.links_notes);
    assert!(report.links_notes[0].1.contains("not a projects folder"));
    assert!(sync(&roots, &config, &Share::default()).unwrap().links_notes.is_empty(), "said once");
}

fn settings(account: &Account) -> String {
    std::fs::read_to_string(account.cli_dir.join("settings.json")).unwrap()
}

fn json_of(account: &Account) -> Value {
    read_json(&account.cli_dir.join("settings.json")).unwrap()
}

fn entries(account: &Account) -> Value {
    json_of(account)["permissions"]["additionalDirectories"].clone()
}

fn backups(roots: &Roots) -> usize {
    std::fs::read_dir(roots.config_file().with_file_name("settings-backups")).map_or(0, Iterator::count)
}

/// Main with its settings, Work and Home sharing them and linked.
fn three() -> (TempDir, Roots, crate::Config, String) {
    let t = TempDir::new("la-sync");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let mine = "{\n  \"model\": \"opus\",\n  \"permissions\": {\n    \"allow\": [\"Read\"],\n    \"additionalDirectories\": [\"D:\\\\mine\"]\n  },\n  \"unknownKey\": [1, 2.50]\n}\n";
    put(&config.accounts[0].cli_dir.join("settings.json"), mine);
    for account in &config.accounts[1..] {
        crate::share::apply(&roots, account).unwrap();
    }
    let target = real(&projects);
    (t, roots, config, target)
}

#[test]
fn each_linked_account_gets_its_own_entry_and_the_sync_neither_spreads_nor_repeats_it() {
    let (_t, roots, config, target) = three();
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let share = Share::default();
    let report = sync(&roots, &config, &share).unwrap();
    let mut added = report.links_added.clone();
    added.sort();
    assert_eq!(added, [("home".to_owned(), target.clone()), ("work".to_owned(), target.clone())], "said where");
    assert_eq!(entries(main), json!(["D:\\mine"]), "the account holding the real folder gets nothing");
    for account in [work, home] {
        assert_eq!(entries(account), json!(["D:\\mine", target]), "{}", account.slug);
    }
    assert_eq!(json_of(work)["unknownKey"], serde_json::from_str::<Value>("[1, 2.50]").unwrap(), "numbers as written");
    let before: Vec<String> = [main, work, home].iter().map(|a| settings(a)).collect();
    let files = backups(&roots);
    assert_eq!(sync(&roots, &config, &share).unwrap(), Default::default(), "nothing changed");
    assert_eq!(before, [main, work, home].iter().map(|a| settings(a)).collect::<Vec<_>>());
    assert_eq!(backups(&roots), files);

    // A /model in Work goes everywhere; each account keeps its own entries.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut changed = json_of(work);
    changed["model"] = json!("haiku");
    put(&work.cli_dir.join("settings.json"), &serde_json::to_string_pretty(&changed).unwrap());
    let report = sync(&roots, &config, &share).unwrap();
    assert_eq!(report.settings.unwrap().0, "work");
    assert!(report.links_added.is_empty());
    for account in [main, work, home] {
        assert_eq!(json_of(account)["model"], "haiku");
    }
    assert_eq!(entries(main), json!(["D:\\mine"]));
    assert_eq!(entries(home), json!(["D:\\mine", target]));
    assert_eq!(sync(&roots, &config, &share).unwrap(), Default::default(), "settled");
}

#[test]
fn an_entry_the_user_took_out_stays_out_until_the_setting_is_turned_off_and_on() {
    let (_t, roots, config, target) = three();
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let share = Share::default();
    sync(&roots, &config, &share).unwrap();
    // Out by hand in Home, and nothing else changed there.
    let without = settings(home).replace(&format!(",\n      {}", serde_json::to_string(&target).unwrap()), "");
    assert_ne!(without, settings(home));
    put(&home.cli_dir.join("settings.json"), &without);
    for _ in 0..3 {
        let report = sync(&roots, &config, &share).unwrap();
        assert!(report.links_added.is_empty() && report.settings.is_none(), "{report:?}");
    }
    assert_eq!(settings(home), without, "not put back, and no change for the others to take");
    assert_eq!(entries(work), json!(["D:\\mine", target]));

    // Off takes out exactly what Switch added; Home's is gone already.
    let off = Share { links: false, ..Share::default() };
    let report = sync(&roots, &config, &off).unwrap();
    assert_eq!(report.links_removed, [("work".to_owned(), target.clone())]);
    assert_eq!(entries(work), json!(["D:\\mine"]));
    assert_eq!(json_of(work), json_of(main), "back to the shared settings");
    assert_eq!(sync(&roots, &config, &off).unwrap(), Default::default());
    // On again: both get it.
    let report = sync(&roots, &config, &share).unwrap();
    assert_eq!(report.links_added.len(), 2);
}

#[test]
fn a_file_that_cannot_be_written_costs_no_backup_no_rewrites_and_is_said_once() {
    let (_t, roots, config, _) = three();
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let share = Share::default();
    // Work has the shared settings already, read-only.
    sync(&roots, &config, &Share { links: false, ..Share::default() }).unwrap();
    let path = work.cli_dir.join("settings.json");
    let was = std::fs::metadata(&path).unwrap().permissions();
    let mut perms = was.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();
    let report = sync(&roots, &config, &share).unwrap();
    assert_eq!(report.links_added, [("home".to_owned(), entries(home)[1].as_str().unwrap().to_owned())]);
    assert_eq!(report.links_notes.len(), 1, "{:?}", report.links_notes);
    assert_eq!(report.links_notes[0].0, "work");
    let files = backups(&roots);
    let before: Vec<String> = [main, work, home].iter().map(|a| settings(a)).collect();
    for _ in 0..3 {
        let report = sync(&roots, &config, &share).unwrap();
        assert_eq!(report, Default::default(), "the same failure is not said again, nothing is copied");
    }
    assert_eq!(backups(&roots), files, "no backup per sync");
    assert_eq!(before, [main, work, home].iter().map(|a| settings(a)).collect::<Vec<_>>());
    std::fs::set_permissions(&path, was).unwrap();
    assert_eq!(sync(&roots, &config, &share).unwrap().links_added.len(), 1, "added once it can be");
}

#[test]
fn a_joining_accounts_file_of_only_folders_never_wins_and_unlinking_takes_the_entry_out() {
    let (t, roots, config, target) = three();
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    let alone = Share { off: vec!["home".into()], ..Share::default() };
    put(&home.cli_dir.join("settings.json"), r#"{"permissions":{"additionalDirectories":["D:\\other"]}}"#);
    sync(&roots, &config, &alone).unwrap();
    assert_eq!(entries(home), json!(["D:\\other", target]));
    // Home joins: its folders-only file takes the shared settings, keeping its own folders.
    sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(json_of(home)["model"], "opus");
    assert_eq!(json_of(main)["model"], "opus");
    assert_eq!(json_of(main)["unknownKey"], serde_json::from_str::<Value>("[1, 2.50]").unwrap());
    assert_eq!(entries(main), json!(["D:\\mine"]));
    assert_eq!(entries(home), json!(["D:\\mine", target, "D:\\other"]));
    // Home's own folder is a change of Home's like any other: the next sync shares it.
    let report = sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(report.settings, Some(("home".to_owned(), vec!["main".to_owned(), "work".to_owned()])));
    assert_eq!(entries(main), json!([r"D:\mine", r"D:\other"]));
    assert_eq!(entries(work), json!([r"D:\mine", r"D:\other", target]));
    assert_eq!(sync(&roots, &config, &Share::default()).unwrap(), Default::default(), "settled");

    // The link goes (the owner's own folder now): Switch's entry goes with it.
    std::fs::remove_dir(work.cli_dir.join("projects")).unwrap();
    put(&work.cli_dir.join("projects").join("mine.txt"), "x");
    let report = sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(report.links_removed, [("work".to_owned(), target.clone())]);
    assert_eq!(entries(work), json!([r"D:\mine", r"D:\other"]), "only Switch's entry went");
    drop(t);
}

#[test]
fn a_removed_account_loses_switchs_entry_and_a_broken_file_is_never_replaced() {
    let (_t, roots, config, target) = three();
    let [_, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    sync(&roots, &config, &Share::default()).unwrap();
    let report = forget_account(&roots, work).unwrap();
    assert_eq!(report.links_removed, [("work".to_owned(), target)]);
    assert_eq!(entries(work), json!(["D:\\mine"]));
    assert!(!Track::load(&roots).accounts.contains_key("work"), "forgotten");

    put(&home.cli_dir.join("settings.json"), "{ not json");
    let report = sync(&roots, &config, &Share::default()).unwrap();
    assert!(report.unreadable.contains(&"home".to_owned()));
    assert_eq!(settings(home), "{ not json");
    let odd = r#"{"model":"opus","permissions":"ask"}"#;
    put(&home.cli_dir.join("settings.json"), odd);
    sync(&roots, &config, &Share { off: vec!["home".into()], ..Share::default() }).unwrap();
    assert_eq!(settings(home), odd);
}

#[test]
fn a_new_linked_account_without_a_file_gets_the_shared_settings_and_its_entry() {
    let t = TempDir::new("la-new");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let [main, work] = [&config.accounts[0], &config.accounts[1]];
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    put(&main.cli_dir.join("settings.json"), r#"{"model":"opus"}"#);
    sync(&roots, &config, &Share::default()).unwrap();
    std::fs::remove_file(work.cli_dir.join("settings.json")).unwrap();
    crate::share::apply(&roots, work).unwrap();
    sync(&roots, &config, &Share::default()).unwrap();
    assert_eq!(json_of(work), json!({"model": "opus", "permissions": {"additionalDirectories": [real(&projects)]}}));
    assert_eq!(json_of(main), json!({"model": "opus"}));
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
fn a_second_window_does_not_wait_for_the_first_ones_sync() {
    let t = TempDir::new("la-lock");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let held = crate::util::lock_beside(&roots.config_file().with_file_name("settings-sync.json")).unwrap();
    let started = std::time::Instant::now();
    assert!(sync(&roots, &config, &Share::default()).unwrap().busy);
    assert!(started.elapsed() < std::time::Duration::from_millis(500), "it did not wait");
    drop(held);
    assert!(!sync(&roots, &config, &Share::default()).unwrap().busy);
}
