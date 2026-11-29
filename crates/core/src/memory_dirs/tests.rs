use super::*;
use crate::settings_sync::Share;
use crate::util::read_json;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;

fn real(path: &Path) -> String {
    plain(&std::fs::canonicalize(path).unwrap()).unwrap()
}

fn entries(account: &Account) -> Value {
    read_json(&account.cli_dir.join("settings.json")).unwrap()["permissions"]["additionalDirectories"].clone()
}

fn text(account: &Account) -> String {
    std::fs::read_to_string(account.cli_dir.join("settings.json")).unwrap()
}

fn backups(roots: &Roots) -> usize {
    std::fs::read_dir(roots.config_file().with_file_name("settings-backups")).map_or(0, Iterator::count)
}

/// Main with its settings; Work and Home linked, sharing them.
fn three() -> (TempDir, Roots, Config, String) {
    let t = TempDir::new("md");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    put(&config.accounts[0].cli_dir.join("settings.json"), "{\n  \"model\": \"opus\"\n}\n");
    for account in &config.accounts[1..] {
        crate::share::apply(&roots, account).unwrap();
    }
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    let target = real(&projects);
    (t, roots, config, target)
}

fn note(config: &mut Config, steps: &[Step]) {
    for step in steps.iter().filter(|s| s.done) {
        config.settings_share.memory_dirs_added.push(step.target.clone());
    }
}

#[test]
fn the_target_is_the_real_folder_behind_a_link_switch_made() {
    let (t, roots, config, target) = three();
    assert_eq!(super::target(&roots, &config.accounts[0]), None, "the first account holds the real folder");
    assert_eq!(super::target(&roots, &config.accounts[1]), Some(target.clone()));
    assert!(!target.starts_with(r"\\?\"));
    // A projects folder of the account's own: nothing.
    let mine = crate::util::testing::further(&roots, "mine", "Mine");
    put(&mine.cli_dir.join("projects").join("C--x").join("s.jsonl"), "{}");
    assert_eq!(super::target(&roots, &mine), None);
    drop(t);
}

#[test]
fn the_shared_settings_get_it_once_through_the_ordinary_sync_and_it_is_never_added_again() {
    let (_t, roots, mut config, target) = three();
    let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    let [main, work, home] = [&main, &work, &home];
    let steps = add_once(&roots, &config);
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].target, target);
    assert!(steps[0].done && steps[0].notes.is_empty(), "{steps:?}");
    assert_eq!(steps[0].written, [main.cli_dir.join("settings.json")], "only the shared settings");
    for account in [main, work, home] {
        assert_eq!(entries(account), json!([target]), "{}", account.slug);
    }
    assert_eq!(read_json(&work.cli_dir.join("settings.json")).unwrap()["model"], "opus");
    note(&mut config, &steps);
    assert!(add_once(&roots, &config).is_empty(), "done once");

    // Taken out by hand: it stays out.
    put(&main.cli_dir.join("settings.json"), r#"{"model":"opus"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    assert!(add_once(&roots, &config).is_empty());
    assert_eq!(entries(work), Value::Null);
}

#[test]
fn files_that_already_list_it_in_any_spelling_are_not_written_and_the_step_is_done() {
    let (_t, roots, config, target) = three();
    let spelling = target.replace('\\', "/").to_lowercase() + "/";
    let mine = format!(
        "{{\n  \"model\": \"opus\",\n  \"permissions\": {{ \"additionalDirectories\": [{}] }}\n}}\n",
        serde_json::to_string(&spelling).unwrap()
    );
    for account in &config.accounts {
        put(&account.cli_dir.join("settings.json"), &mine);
    }
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    let before: Vec<String> = config.accounts.iter().map(text).collect();
    let files = backups(&roots);
    let steps = add_once(&roots, &config);
    assert_eq!(steps, [Step { target, done: true, ..Step::default() }]);
    assert_eq!(before, config.accounts.iter().map(text).collect::<Vec<_>>(), "nothing written");
    assert_eq!(backups(&roots), files);
}

#[test]
fn an_account_with_its_own_settings_gets_its_own_and_the_shared_ones_only_when_a_sharer_is_linked() {
    let (_t, roots, mut config, target) = three();
    // Only Home is linked and it keeps its own settings.
    std::fs::remove_dir(config.accounts[1].cli_dir.join("projects")).unwrap();
    config.settings_share = Share { off: vec!["home".into()], ..Share::default() };
    let [main, work, home] = [&config.accounts[0], &config.accounts[1], &config.accounts[2]];
    put(&home.cli_dir.join("settings.json"), "{\n  \"model\": \"haiku\"\n}\n");
    let steps = add_once(&roots, &config);
    assert_eq!(steps[0].written, [home.cli_dir.join("settings.json")]);
    assert_eq!(entries(home), json!([target]));
    assert_eq!(read_json(&home.cli_dir.join("settings.json")).unwrap()["model"], "haiku");
    assert_eq!(entries(main), Value::Null, "no sharing account is linked");
    assert_eq!(entries(work), Value::Null);
}

#[test]
fn off_or_noted_by_another_window_does_nothing() {
    let (_t, roots, mut config, target) = three();
    config.settings_share.memory_dirs = false;
    assert!(add_once(&roots, &config).is_empty());
    config.settings_share.memory_dirs = true;
    // Another window noted it in the config on disk.
    let mut other = config.clone();
    other.settings_share.memory_dirs_added.push(target.to_uppercase());
    crate::config::save(&roots, &other).unwrap();
    assert!(add_once(&roots, &config).is_empty());
    assert_eq!(entries(&config.accounts[0]), Value::Null);
}

#[test]
fn a_broken_file_is_left_and_done_and_a_read_only_one_costs_no_backup_and_is_tried_again() {
    let (_t, roots, config, target) = three();
    let main = &config.accounts[0];
    put(&main.cli_dir.join("settings.json"), "{ not json");
    let steps = add_once(&roots, &config);
    assert!(steps[0].done && steps[0].written.is_empty());
    assert!(steps[0].notes[0].contains("not valid JSON"), "{steps:?}");
    assert_eq!(text(main), "{ not json");
    put(&main.cli_dir.join("settings.json"), r#"{"permissions":"ask"}"#);
    assert!(add_once(&roots, &config)[0].notes[0].contains("not an object"));

    put(&main.cli_dir.join("settings.json"), r#"{"model":"opus"}"#);
    let path = main.cli_dir.join("settings.json");
    let was = std::fs::metadata(&path).unwrap().permissions();
    let mut perms = was.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();
    let files = backups(&roots);
    let steps = add_once(&roots, &config);
    assert!(!steps[0].done, "tried again next time");
    assert_eq!(backups(&roots), files, "no backup for a write that cannot happen");
    std::fs::set_permissions(&path, was).unwrap();
    let steps = add_once(&roots, &config);
    assert!(steps[0].done);
    assert_eq!(entries(main), json!([target]));
    // Main's file, and Work's and Home's as the ordinary sync replaces them.
    assert_eq!(backups(&roots), files + 3);
}

#[test]
fn a_target_broader_than_a_projects_folder_is_refused() {
    let home = PathBuf::from(r"C:\Users\user1");
    let dirs = [PathBuf::from(r"C:\Users\user1\.claude"), PathBuf::from(r"C:\Users\user1\.claude-accounts\w\cli")];
    assert_eq!(too_broad(r"C:\Users\user1\.claude\projects", &home, &dirs), None);
    assert_eq!(too_broad(r"D:\data\projects", &home, &dirs), None);
    assert!(too_broad(r"D:\data\store", &home, &dirs).is_some(), "not named projects");
    assert!(too_broad(r"C:\", &home, &dirs).is_some());
    assert!(too_broad(r"D:\projects", &home, &dirs).is_some(), "right under a drive's root");
    assert!(too_broad(r"\\server\share\projects", &home, &dirs).is_some(), "right under a share's root");
    assert!(too_broad(r"C:\Users\projects", Path::new(r"C:\Users\projects"), &dirs).is_some(), "the home folder");
    let inside = [PathBuf::from(r"D:\x\projects\.claude")];
    assert!(too_broad(r"D:\x\projects", &home, &inside).is_some(), "it holds a config folder");
    assert_eq!(key(r"\\?\UNC\server\share\x\projects", &home), key(r"\\server\share\x\projects\", &home));

    // In a step: said, done, nothing written.
    let t = TempDir::new("md-broad");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    let store = t.0.join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(roots.primary_cli_dir()).unwrap();
    #[cfg(windows)]
    crate::share::junction::create(&roots.primary_cli_dir().join("projects"), &store).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&store, roots.primary_cli_dir().join("projects")).unwrap();
    crate::share::apply(&roots, &config.accounts[1]).unwrap();
    let steps = add_once(&roots, &config);
    assert!(steps[0].done && steps[0].written.is_empty());
    assert!(steps[0].notes[0].contains("not a projects folder"));
}
