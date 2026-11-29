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

fn settings(account: &Account) -> PathBuf {
    account.cli_dir.join("settings.json")
}

fn backups(roots: &Roots) -> usize {
    std::fs::read_dir(roots.config_file().with_file_name("settings-backups")).map_or(0, Iterator::count)
}

/// Main with its settings; Work and Home, the ones in `link` linked; all sharing settings.
fn setup(link: &[usize]) -> (TempDir, Roots, Config, String) {
    let t = TempDir::new("md");
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work"), ("home", "Home")]);
    let projects = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    put(&settings(&config.accounts[0]), "{\n  \"model\": \"opus\"\n}\n");
    for &i in link {
        crate::share::apply(&roots, &config.accounts[i]).unwrap();
    }
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    let target = real(&projects);
    (t, roots, config, target)
}

fn three() -> (TempDir, Roots, Config, String) {
    setup(&[1, 2])
}

/// What the window does with a run's records.
fn note(config: &mut Config, run: &Run) {
    for mark in &run.marks {
        record(&mut config.settings_share.memory_marks, mark.clone());
    }
}

fn run(roots: &Roots, config: &mut Config) -> Run {
    let run = add_once(roots, config, false, &|| false);
    note(config, &run);
    run
}

fn done(account: &Account, dir: &str) -> Mark {
    // The first account is the master in these tests, and shares when another does.
    Mark {
        file: settings(account).to_string_lossy().into_owned(),
        dir: dir.to_owned(),
        fault: None,
        shared: account.primary,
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
    let first = run(&roots, &mut config);
    assert_eq!(first.added, [Added { dir: target.clone(), files: vec![settings(main)] }], "only the shared settings");
    assert_eq!(first.marks, [done(main, &target)]);
    // The second sync's copies are said.
    assert_eq!(first.notices.len(), 1, "{first:?}");
    assert!(first.notices[0].starts_with("Memory without asking: the shared Claude Code settings, now with"));
    assert!(first.notices[0].contains("went to Work, Home"));
    for account in [main, work, home] {
        assert_eq!(entries(account), json!([target]), "{}", account.slug);
    }
    assert_eq!(read_json(&settings(work)).unwrap()["model"], "opus");
    assert_eq!(add_once(&roots, &config, false, &|| false), Run::default(), "done once");
    assert_eq!(add_once(&roots, &config, true, &|| false), Run::default());

    // Taken out by hand: it stays out.
    put(&settings(main), r#"{"model":"opus"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    assert_eq!(add_once(&roots, &config, true, &|| false), Run::default(), "nothing looked at");
    let full = add_once(&roots, &config, false, &|| false);
    assert_eq!(full, Run { removed: vec![target.clone()], ..Run::default() }, "noted as the user's choice");
    assert_eq!(entries(work), Value::Null);
}

#[test]
fn an_account_linked_later_gets_the_file_it_needs_whichever_comes_first() {
    // Home keeps its own settings and is linked first; Work shares them and is linked later.
    let (_t, roots, mut config, target) = setup(&[2]);
    config.settings_share = Share { off: vec!["home".into()], ..Share::default() };
    let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    put(&settings(&home), "{\n  \"model\": \"haiku\"\n}\n");
    assert_eq!(run(&roots, &mut config).added, [Added { dir: target.clone(), files: vec![settings(&home)] }]);
    assert_eq!(entries(&main), Value::Null, "no sharing account is linked yet");
    crate::share::apply(&roots, &work).unwrap();
    let later = run(&roots, &mut config);
    assert_eq!(later.added, [Added { dir: target.clone(), files: vec![settings(&main)] }], "{later:?}");
    assert_eq!(entries(&work), json!([target]), "shared by the sync");
    assert_eq!(read_json(&settings(&home)).unwrap()["model"], "haiku");

    // The other way round: Work (sharing) first, Home (its own) later.
    let (_t, roots, mut config, target) = setup(&[1]);
    config.settings_share = Share { off: vec!["home".into()], ..Share::default() };
    let [main, _, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    put(&settings(&home), "{\n  \"model\": \"haiku\"\n}\n");
    assert_eq!(run(&roots, &mut config).added, [Added { dir: target.clone(), files: vec![settings(&main)] }]);
    assert_eq!(entries(&home), Value::Null);
    // At start the quick check sees Home's file is not recorded and looks.
    crate::share::apply(&roots, &home).unwrap();
    let later = add_once(&roots, &config, true, &|| false);
    assert_eq!(later.added, [Added { dir: target.clone(), files: vec![settings(&home)] }]);
    assert_eq!(read_json(&settings(&home)).unwrap()["model"], "haiku");
}

#[test]
fn a_folder_name_noted_by_an_earlier_build_counts_for_the_files_that_list_it_only() {
    let (_t, roots, mut config, target) = three();
    config.settings_share.off = vec!["home".into()];
    let [main, _, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    // The earlier build added it to the master's file and noted the folder; Home went its own way
    // since, without the entry.
    let listing = format!("{{\"permissions\":{{\"additionalDirectories\":[{}]}}}}", json!(target));
    put(&settings(&main), &listing);
    put(&settings(&home), r#"{"model":"haiku"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    crate::config::save(&roots, &config).unwrap();
    let file = roots.config_file();
    let mut saved = read_json(&file).unwrap();
    saved["settingsShare"]["memoryDirsAdded"] = json!([target]);
    put(&file, &saved.to_string());
    let mut config = crate::config::load(&roots);
    config.accounts = [main.clone(), crate::util::testing::further(&roots, "work", "Work"), home.clone()].into();
    assert!(config.settings_share.memory_marks.is_empty(), "a folder name is no record");
    let files = backups(&roots);
    let run = run(&roots, &mut config);
    assert_eq!(text(&main), listing, "listed already: not written");
    assert_eq!(run.added, [Added { dir: target.clone(), files: vec![settings(&home)] }]);
    assert_eq!(backups(&roots), files + 1, "Home's file only");
    assert_eq!(run.marks, [done(&main, &target), done(&home, &target)]);
    // And kept in the new form.
    let json = config.settings_share.json();
    assert_eq!(json["memoryDirsAdded"].as_array().unwrap().len(), 2);
    assert_eq!(Share::read(&json), config.settings_share);
}

#[test]
fn another_accounts_unsynced_change_is_brought_in_before_the_masters_file_is_written() {
    let (_t, roots, mut config, target) = three();
    let [main, work, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    // `/effort` in Work since the last sync.
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(&settings(&work), "{\n  \"model\": \"opus\",\n  \"effortLevel\": \"high\"\n}\n");
    let run = run(&roots, &mut config);
    assert_eq!(run.added, [Added { dir: target.clone(), files: vec![settings(&main)] }]);
    for account in [&main, &work, &home] {
        let value = read_json(&settings(account)).unwrap();
        assert_eq!(value["effortLevel"], "high", "{}", account.slug);
        assert_eq!(value["permissions"]["additionalDirectories"], json!([target]));
    }
    assert!(run.notices.iter().any(|n| n.starts_with("Memory without asking: Work's newer")), "{run:?}");
}

#[test]
fn files_that_already_list_it_in_any_spelling_are_not_written_and_are_recorded() {
    let (_t, roots, config, target) = three();
    let spelling = target.replace('\\', "/").to_lowercase() + "/";
    let mine = format!(
        "{{\n  \"model\": \"opus\",\n  \"permissions\": {{ \"additionalDirectories\": [{}] }}\n}}\n",
        serde_json::to_string(&spelling).unwrap()
    );
    for account in &config.accounts {
        put(&settings(account), &mine);
    }
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    let before: Vec<String> = config.accounts.iter().map(text).collect();
    let files = backups(&roots);
    let run = add_once(&roots, &config, false, &|| false);
    assert_eq!(run, Run { marks: vec![done(&config.accounts[0], &target)], ..Run::default() });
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
    put(&settings(home), "{\n  \"model\": \"haiku\"\n}\n");
    let run = add_once(&roots, &config, false, &|| false);
    assert_eq!(run.added, [Added { dir: target.clone(), files: vec![settings(home)] }]);
    assert_eq!(entries(home), json!([target]));
    assert_eq!(read_json(&settings(home)).unwrap()["model"], "haiku");
    assert_eq!(entries(main), Value::Null, "no sharing account is linked");
    assert_eq!(entries(work), Value::Null);
}

#[test]
fn off_or_recorded_by_another_window_does_nothing() {
    let (_t, roots, mut config, target) = three();
    config.settings_share.memory_dirs = false;
    assert_eq!(add_once(&roots, &config, false, &|| false), Run::default());
    config.settings_share.memory_dirs = true;
    // Another window recorded it in the config on disk, in another spelling.
    let mut other = config.clone();
    let mut mark = done(&config.accounts[0], &target.to_uppercase());
    mark.file = mark.file.to_uppercase();
    other.settings_share.memory_marks.push(mark);
    crate::config::save(&roots, &other).unwrap();
    let run = add_once(&roots, &config, false, &|| false);
    assert_eq!((run.added, run.marks, run.notices), (vec![], vec![], vec![]));
    assert_eq!(entries(&config.accounts[0]), Value::Null);
    // The recorded file does not list it: that is read as taken out by hand.
    assert_eq!(run.removed, std::slice::from_ref(&target));
}

#[test]
fn at_start_nothing_is_looked_at_when_every_file_is_recorded() {
    let (_t, roots, mut config, target) = three();
    // Recorded for another folder: the quick check does not look further, a full run does.
    config.settings_share.memory_marks.push(done(&config.accounts[0], r"D:\elsewhere\projects"));
    assert_eq!(add_once(&roots, &config, true, &|| false), Run::default());
    assert_eq!(entries(&config.accounts[0]), Value::Null);
    assert_eq!(add_once(&roots, &config, false, &|| false).added.len(), 1);
    assert_eq!(entries(&config.accounts[0]), json!([target]));
}

#[test]
fn an_empty_file_is_an_empty_object_and_a_byte_order_mark_is_kept() {
    let (_t, roots, mut config, target) = three();
    config.settings_share.off = vec!["work".into(), "home".into()];
    let [work, home] = [1, 2].map(|i| config.accounts[i].clone());
    put(&settings(&work), " \n");
    put(&settings(&home), "\u{feff}{\n  \"model\": \"haiku\",\n  \"theme\": \"dark\"\n}\n");
    let run = run(&roots, &mut config);
    assert_eq!(run.added, [Added { dir: target.clone(), files: vec![settings(&work), settings(&home)] }], "{run:?}");
    assert_eq!(entries(&work), json!([target]));
    let bytes = std::fs::read(settings(&home)).unwrap();
    assert!(bytes.starts_with(BOM), "the mark is kept");
    let value: Value = serde_json::from_slice(&bytes[3..]).unwrap();
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["model", "theme", "permissions"], "the user's keys kept, in order");
    assert_eq!(value["permissions"]["additionalDirectories"], json!([target]));
}

#[test]
fn json_that_may_be_mid_write_is_tried_again_and_said_once() {
    let (_t, roots, mut config, target) = three();
    let main = config.accounts[0].clone();
    put(&settings(&main), "{ \"model\": \"op");
    let first = run(&roots, &mut config);
    assert!(first.added.is_empty());
    assert!(matches!(first.marks[0].fault, Some(Fault::Again(_))), "not settled: {first:?}");
    assert_eq!(first.notices.len(), 1);
    assert!(first.notices[0].starts_with("Memory without asking: ") && first.notices[0].contains("not valid JSON"));
    assert_eq!(text(&main), "{ \"model\": \"op");
    // The same file at the next start: tried, not said again.
    let second = run(&roots, &mut config);
    assert!(second.notices.is_empty(), "{second:?}");
    // Claude Code finished its save.
    put(&settings(&main), r#"{"model":"opus"}"#);
    let third = run(&roots, &mut config);
    assert_eq!(third.added.len(), 1);
    assert_eq!(entries(&main), json!([target]));
    assert_eq!(config.settings_share.memory_marks, [done(&main, &target)]);
}

#[test]
fn a_file_of_another_shape_is_left_until_the_setting_is_turned_off_and_on() {
    let (_t, roots, mut config, target) = three();
    let main = config.accounts[0].clone();
    put(&settings(&main), r#"{"permissions":"ask"}"#);
    let first = run(&roots, &mut config);
    assert_eq!(first.marks[0].fault, Some(Fault::Left));
    assert!(first.notices[0].contains("not an object") && first.notices[0].contains("off and on"));
    assert_eq!(add_once(&roots, &config, false, &|| false), Run::default(), "left: not looked at again");
    assert_eq!(add_once(&roots, &config, true, &|| false), Run::default());
    // Fixed by hand, then off and on.
    put(&settings(&main), r#"{"permissions":{}}"#);
    clear_faults(&mut config.settings_share.memory_marks);
    assert_eq!(run(&roots, &mut config).added.len(), 1);
    assert_eq!(entries(&main), json!([target]));
}

#[test]
fn a_read_only_file_costs_no_backup_is_said_once_and_again_only_when_it_changed() {
    let (_t, roots, mut config, target) = three();
    let main = config.accounts[0].clone();
    let path = settings(&main);
    put(&path, r#"{"model":"opus"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    let readonly = |on: bool| {
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(on);
        std::fs::set_permissions(&path, perms).unwrap();
    };
    readonly(true);
    let files = backups(&roots);
    let first = run(&roots, &mut config);
    assert!(matches!(first.marks[0].fault, Some(Fault::Again(_))));
    assert!(first.notices[0].starts_with("Memory without asking: ") && first.notices[0].contains("read-only"));
    assert_eq!(backups(&roots), files, "no backup for a write that cannot happen");
    assert!(run(&roots, &mut config).notices.is_empty(), "said once");
    assert!(add_once(&roots, &config, true, &|| false).notices.is_empty(), "nor at the next start");
    // Changed, still read-only: said again.
    readonly(false);
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(&path, r#"{"model":"sonnet"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    readonly(true);
    assert_eq!(run(&roots, &mut config).notices.len(), 1);
    readonly(false);
    assert_eq!(run(&roots, &mut config).added.len(), 1);
    assert_eq!(entries(&main), json!([target]));
    // Work's and Home's as the sync above replaced them, then Main's, Work's and Home's again.
    assert_eq!(backups(&roots), files + 5);
}

#[test]
fn a_settings_file_that_is_a_link_is_left_and_said_once() {
    let (t, roots, mut config, _) = three();
    let main = config.accounts[0].clone();
    let real_file = t.0.join("elsewhere.json");
    put(&real_file, r#"{"model":"opus"}"#);
    std::fs::remove_file(settings(&main)).unwrap();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&real_file, settings(&main));
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&real_file, settings(&main));
    if made.is_err() {
        // Symbolic links need Developer Mode or an elevated process on Windows.
        return;
    }
    let first = run(&roots, &mut config);
    assert_eq!(first.marks[0].fault, Some(Fault::Left));
    assert!(first.notices[0].starts_with("Memory without asking: ") && first.notices[0].contains("a link"));
    assert_eq!(add_once(&roots, &config, false, &|| false), Run::default(), "not said again");
    assert_eq!(std::fs::read_to_string(&real_file).unwrap(), r#"{"model":"opus"}"#);
}

#[test]
fn records_keep_done_over_a_fault_and_survive_the_config() {
    let mut marks =
        vec![Mark { file: r"C:\a\settings.json".into(), dir: r"C:\x\projects".into(), fault: None, shared: false }];
    let mut fault = marks[0].clone();
    fault.file = fault.file.to_uppercase();
    fault.fault = Some(Fault::Left);
    record(&mut marks, fault);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].fault, None, "a fault never replaces done");
    record(
        &mut marks,
        Mark { file: "b".into(), dir: "d".into(), fault: Some(Fault::Again("ro 1 2 true".into())), shared: false },
    );
    record(&mut marks, Mark { file: "c".into(), dir: "d".into(), fault: Some(Fault::Left), shared: false });
    let share = Share { memory_marks: marks.clone(), ..Share::default() };
    assert_eq!(Share::read(&share.json()).memory_marks, marks);
    clear_faults(&mut marks);
    assert_eq!(marks.len(), 1);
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

    // In a run: said once, recorded as left, nothing written.
    let t = TempDir::new("md-broad");
    let roots = t.roots();
    let mut config = config_with(&roots, &[("work", "Work")]);
    let store = t.0.join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(roots.primary_cli_dir()).unwrap();
    #[cfg(windows)]
    crate::share::junction::create(&roots.primary_cli_dir().join("projects"), &store).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&store, roots.primary_cli_dir().join("projects")).unwrap();
    crate::share::apply(&roots, &config.accounts[1]).unwrap();
    let first = run(&roots, &mut config);
    assert!(first.added.is_empty());
    assert_eq!(first.marks[0].fault, Some(Fault::Left));
    assert!(first.notices[0].contains("not a projects folder"));
    assert_eq!(add_once(&roots, &config, false, &|| false), Run::default());
}

/// Every account's settings, past the entry.
fn without_entry(account: &Account) -> Value {
    let mut value = read_json(&settings(account)).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.shift_remove("permissions");
    }
    value
}

#[test]
fn a_missing_or_empty_master_file_is_filled_with_the_shared_settings_before_the_entry_is_added() {
    let full = json!({"model": "opus", "hooks": {"Stop": []}, "env": {"A": "1"}, "statusLine": {"type": "command"}});
    for how in ["deleted", "emptied", "a new master that never ran Claude Code"] {
        let (_t, roots, mut config, target) = three();
        for account in &config.accounts {
            put(&settings(account), &full.to_string());
        }
        crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
        let master = match how {
            "deleted" => {
                std::fs::remove_file(settings(&config.accounts[0])).unwrap();
                0
            }
            "emptied" => {
                put(&settings(&config.accounts[0]), "");
                0
            }
            _ => {
                config.settings_share.master = "work".into();
                std::fs::remove_file(settings(&config.accounts[1])).unwrap();
                1
            }
        };
        let run = run(&roots, &mut config);
        assert_eq!(run.added[0].files, [settings(&config.accounts[master])], "{how}");
        for account in &config.accounts {
            assert_eq!(without_entry(account), full, "{how}: {}", account.slug);
            assert_eq!(entries(account), json!([target]), "{how}: {}", account.slug);
        }
        let name = &config.accounts[master].name;
        assert!(
            run.notices.iter().any(|n| n.contains(&format!("{name} had no Claude Code settings"))),
            "{how}: {run:?}"
        );
    }
}

#[test]
fn the_masters_file_waits_while_a_sharing_account_cannot_be_read() {
    let (_t, roots, mut config, target) = three();
    let [main, work, _] = [0, 1, 2].map(|i| config.accounts[i].clone());
    // Claude Code is saving Work's file: its change must not lose to the master's.
    put(&settings(&work), "{ \"model\": \"opus\", \"effortLevel\": ");
    let before = text(&main);
    let first = run(&roots, &mut config);
    assert!(first.added.is_empty());
    assert!(matches!(first.marks[0].fault, Some(Fault::Again(_))), "{first:?}");
    assert_eq!(first.notices.len(), 1, "{first:?}");
    assert!(first.notices[0].starts_with("Memory without asking: ") && first.notices[0].contains("Work"));
    assert_eq!(text(&main), before, "not written");
    assert!(run(&roots, &mut config).notices.is_empty(), "said once");
    // Saved: Work's change goes everywhere, then the entry.
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(&settings(&work), r#"{"model":"opus","effortLevel":"high"}"#);
    assert_eq!(run(&roots, &mut config).added.len(), 1);
    for account in &config.accounts {
        assert_eq!(read_json(&settings(account)).unwrap()["effortLevel"], "high", "{}", account.slug);
        assert_eq!(entries(account), json!([target]));
    }
}

#[test]
fn a_run_told_to_stop_writes_nothing() {
    let (_t, roots, config, _) = three();
    let before: Vec<String> = config.accounts.iter().map(text).collect();
    let run = add_once(&roots, &config, false, &|| true);
    assert!(run.added.is_empty() && run.marks.is_empty(), "{run:?}");
    assert_eq!(before, config.accounts.iter().map(text).collect::<Vec<_>>());
}

#[test]
fn an_entry_taken_out_by_hand_is_not_added_to_the_file_of_a_new_master() {
    let (_t, roots, mut config, target) = three();
    let [main, work, _] = [0, 1, 2].map(|i| config.accounts[i].clone());
    run(&roots, &mut config);
    // Taken out of the shared settings by hand, then Work made the master.
    put(&settings(&main), r#"{"model":"opus"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    config.settings_share.master = "work".into();
    let next = add_once(&roots, &config, true, &|| false);
    assert!(next.added.is_empty(), "{next:?}");
    assert_eq!(next.removed, std::slice::from_ref(&target));
    assert_eq!(next.marks, [Mark { fault: Some(Fault::Left), shared: true, ..done(&work, &target) }]);
    assert!(next.notices[0].contains("taken out of another settings file by hand"));
    assert_eq!(entries(&work), Value::Null);
    // Put back by hand, then the setting off and on: added.
    note(&mut config, &next);
    config.settings_share.memory_removed = next.removed.clone();
    put(
        &settings(&main),
        &format!("{{\"model\":\"opus\",\"permissions\":{{\"additionalDirectories\":[{}]}}}}", json!(target)),
    );
    retry(&mut config.settings_share);
    let again = run(&roots, &mut config);
    assert!(again.removed.is_empty(), "{again:?}");
    assert_eq!(again.marks, [Mark { shared: true, ..done(&work, &target) }], "listed already: the sync shared it");
}

#[test]
fn an_own_file_that_joined_the_shared_settings_is_no_removal() {
    // Home keeps its own settings and gets the entry; Work is not linked.
    let (_t, roots, mut config, target) = setup(&[2]);
    config.settings_share = Share { off: vec!["home".into()], ..Share::default() };
    let [main, _, home] = [0, 1, 2].map(|i| config.accounts[i].clone());
    put(&settings(&home), r#"{"model":"haiku"}"#);
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    run(&roots, &mut config);
    assert_eq!(entries(&home), json!([target]));
    // Home now shares: the sync gives it the shared settings, without the entry.
    config.settings_share.off.clear();
    crate::settings_sync::sync(&roots, &config, &config.settings_share).unwrap();
    assert_eq!(entries(&home), Value::Null);
    let next = add_once(&roots, &config, true, &|| false);
    assert!(next.removed.is_empty(), "{next:?}");
    assert_eq!(next.added, [Added { dir: target.clone(), files: vec![settings(&main)] }]);
    assert_eq!(entries(&home), json!([target]));
}
