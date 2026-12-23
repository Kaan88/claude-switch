//! Every test works in a temporary folder of its own: repositories, worktrees and build output
//! are made there, never looked for elsewhere on this machine.

use super::*;
use crate::util::testing::{TempDir, config_with, put};

const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n# For information about cache directory tags see https://bford.info/cachedir/\n";

const GLOBAL_CONFIG: &str = "SWITCH_HOUSEKEEPING_TEST_GLOBAL_CONFIG";

pub(super) fn git_global_config() -> std::ffi::OsString {
    std::env::var_os(GLOBAL_CONFIG).unwrap_or_else(|| if cfg!(windows) { "NUL" } else { "/dev/null" }.into())
}

/// Git in `dir`, as a fixture's author, with no system or user configuration. Without the upkeep a
/// commit starts: on macOS and Linux it goes on in the background and touches the repository while
/// a test compares its files.
fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "maintenance.auto=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository `repo` on `main` with one commit, ignoring `target/`.
fn repo(root: &Path) -> Option<PathBuf> {
    if let Err(error) = check_git_version() {
        assert!(error.to_string().contains("requires Git 2.45.1"), "{error}");
        return None;
    }
    let main = root.join("repo");
    std::fs::create_dir_all(&main).unwrap();
    put(&root.join(".cargo/config.toml"), "build.target-dir = 'fixture-target'");
    run(&main, &["init", "-q", "-b", "main"]);
    put(&main.join(".gitignore"), "target/\n");
    run(&main, &["add", "."]);
    run(&main, &["commit", "-q", "-m", "first"]);
    Some(canonical(&main).unwrap())
}

fn cargo_output(dir: &Path) {
    put(&dir.join("CACHEDIR.TAG"), CARGO_TAG);
    put(&dir.join("debug").join("app"), &"x".repeat(5000));
}

fn places(root: &Path, folders: &[&Path]) -> Places {
    Places {
        folders: folders.iter().map(|f| f.to_path_buf()).collect(),
        cargo_config_root: canonical(root),
        ..Places::default()
    }
}

fn by_name<'a>(found: &'a Found, name: &str) -> &'a Worktree {
    found.worktrees.iter().find(|w| w.path.file_name().is_some_and(|n| n == name)).unwrap_or_else(|| panic!("{name}"))
}

#[test]
fn new_worktrees_use_the_projects_location_and_never_replace_an_existing_checkout() {
    let t = TempDir::new("hk-worktree-add");
    let Some(main) = repo(&t.0) else { return };
    let created = add_worktree(&main, "first-native").unwrap();
    assert!(!created.has_submodules);
    let first = created.path;
    assert_eq!(canonical(first.parent().unwrap()), canonical(&main.join(".claude/worktrees")));
    assert!(crate::grouping::in_linked_worktree(&first));
    put(&first.join("draft.txt"), "uncommitted");
    run(&first, &["commit", "--allow-empty", "-m", "unpushed"]);
    let committed = run(&first, &["rev-parse", "HEAD"]);
    assert!(add_worktree(&first, "first-native").is_err());
    assert!(add_worktree(&first, "../escaped").is_err());
    assert_eq!(std::fs::read_to_string(first.join("draft.txt")).unwrap(), "uncommitted");
    assert_eq!(run(&first, &["rev-parse", "HEAD"]), committed);
    let second = add_worktree(&first, "second-native").unwrap().path;
    assert_eq!(run(&second, &["rev-parse", "HEAD"]), committed);
    assert!(!second.join("draft.txt").exists());
    assert_eq!(canonical(second.parent().unwrap()), canonical(first.parent().unwrap()));
}

#[test]
fn new_worktrees_report_gitlinks_without_fetching_submodules() {
    let t = TempDir::new("hk-worktree-submodule");
    let Some(main) = repo(&t.0) else { return };
    let commit = run(&main, &["rev-parse", "HEAD"]);
    run(&main, &["update-index", "--add", "--cacheinfo", &format!("160000,{},vendor/sub", commit.trim())]);
    put(&main.join(".gitmodules"), "[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = ./missing-fixture\n");
    run(&main, &["add", ".gitmodules"]);
    run(&main, &["commit", "-m", "record a submodule"]);
    let tree = add_worktree(&main, "with-submodule").unwrap();
    assert!(tree.has_submodules);
    assert!(!tree.path.join("vendor/sub/.git").exists());
}

type FileSnapshot = BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime, Option<std::time::SystemTime>)>;

fn snapshot_files(root: &Path) -> FileSnapshot {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                let metadata = entry.metadata().unwrap();
                files.insert(
                    path.clone(),
                    (std::fs::read(path).unwrap(), metadata.modified().unwrap(), metadata.created().ok()),
                );
            }
        }
    }
    files
}

/// The files added, removed or changed between two snapshots; their contents are too long to print.
fn changed_files(before: &FileSnapshot, after: &FileSnapshot) -> Vec<PathBuf> {
    let mut changed: Vec<_> =
        before.keys().chain(after.keys()).filter(|path| before.get(*path) != after.get(*path)).cloned().collect();
    changed.sort();
    changed.dedup();
    changed
}

#[test]
fn worktree_inventory_reports_history_and_preserves_repository_files() {
    let t = TempDir::new("hk-worktrees");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    let wt = |name: &str| {
        let path = t.0.join(name);
        run(&main, &["worktree", "add", "-q", path.to_str().unwrap(), "-b", name]);
        canonical(&path).unwrap()
    };
    let (clean, dirty, ahead, gone, used) = (wt("clean"), wt("dirty"), wt("ahead"), wt("gone"), wt("used"));
    put(&dirty.join("notes.txt"), "not committed");
    put(&ahead.join("more.txt"), "committed here only");
    run(&ahead, &["add", "."]);
    run(&ahead, &["commit", "-q", "-m", "more"]);
    cargo_output(&clean.join("target"));
    std::fs::remove_dir_all(&gone).unwrap();
    let mut places = places(&t.0, &[&main.join("src-not-there"), &main]);
    places.busy = vec![used.join("sub")];
    let before = snapshot_files(&t.0);
    let found = scan(&places, &roots, &config, &HashSet::new());
    assert_eq!(changed_files(&before, &snapshot_files(&t.0)), Vec::<PathBuf>::new());
    assert!(found.problems.is_empty(), "{:?}", found.problems);
    assert_eq!(found.worktrees.len(), 5, "the main worktree is not listed");

    let w = by_name(&found, "clean");
    assert_eq!((w.branch.as_deref(), w.base.as_deref(), w.merged), (Some("clean"), Some("main"), Some(true)));
    assert!(w.history_error.is_none());
    assert!(w.size >= 5000, "its build output counts: {}", w.size);
    assert!(by_name(&found, "dirty").merged == Some(true));
    let a = by_name(&found, "ahead");
    assert_eq!((a.merged, a.unpushed), (Some(false), 2), "no remote: the first commit is on none either");
    let g = by_name(&found, "gone");
    assert!(g.gone && g.merged == Some(true));
    assert!(by_name(&found, "used").busy);
    assert!(
        found.builds.iter().any(|b| key(&b.path) == key(&clean.join("target"))),
        "a worktree's target: {:?}",
        found.builds
    );
}

#[test]
fn clean_and_missing_checkouts_are_listed_with_their_commit_state() {
    let t = TempDir::new("hk-remove-wt");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    for name in ["clean", "dirty", "gone"] {
        run(&main, &["worktree", "add", "-q", t.0.join(name).to_str().unwrap(), "-b", name]);
    }
    let detached = t.0.join("gone-detached");
    run(&main, &["worktree", "add", "-q", "--detach", detached.to_str().unwrap()]);
    run(&detached, &["commit", "--allow-empty", "-q", "-m", "local only"]);
    std::fs::remove_dir_all(&detached).unwrap();
    cargo_output(&t.0.join("clean").join("target"));
    put(&t.0.join("dirty").join("x.txt"), "work");
    put(&t.0.join("gone").join("staged.txt"), "staged work");
    run(&t.0.join("gone"), &["add", "staged.txt"]);
    std::fs::remove_dir_all(t.0.join("gone")).unwrap();
    let before = snapshot_files(&t.0);
    let found = scan(&places(&t.0, &[&main]), &roots, &config, &HashSet::new());
    assert_eq!(changed_files(&before, &snapshot_files(&t.0)), Vec::<PathBuf>::new());
    assert!(by_name(&found, "clean").merged == Some(true));
    let gone = by_name(&found, "gone");
    assert!(gone.gone && gone.merged == Some(true));
    let gone_detached = by_name(&found, "gone-detached");
    assert!(gone_detached.gone && gone_detached.merged == Some(false) && gone_detached.history_error.is_none());
}

#[test]
fn folders_that_were_worktrees_are_found_beside_them_and_by_their_sessions() {
    let t = TempDir::new("hk-loose");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    // Claude Code's own place for worktrees, and one beside the repository; both unregistered.
    let claude = main.join(".claude").join("worktrees").join("old");
    run(&main, &["worktree", "add", "-q", claude.to_str().unwrap(), "-b", "old"]);
    let beside = t.0.join("beside");
    run(&main, &["worktree", "add", "-q", beside.to_str().unwrap(), "-b", "beside"]);
    let kept = t.0.join("kept");
    run(&main, &["worktree", "add", "-q", kept.to_str().unwrap(), "-b", "kept"]);
    std::fs::remove_dir_all(main.join(".git").join("worktrees").join("old")).unwrap();
    std::fs::remove_dir_all(main.join(".git").join("worktrees").join("beside")).unwrap();
    put(&beside.join("src").join("lib.rs"), "fn work() {}");
    // A folder of another repository beside them, and a plain one, are not this repository's.
    std::fs::create_dir_all(t.0.join("plain")).unwrap();
    put(&t.0.join("other").join(".git"), "gitdir: /nowhere/.git/worktrees/other\n");

    let found = scan(&places(&t.0, &[&main]), &roots, &config, &HashSet::new());
    let mut loose: Vec<String> = found.loose.iter().map(|l| key(&l.path)).collect();
    loose.sort();
    let mut want = vec![key(&claude), key(&beside)];
    want.sort();
    assert_eq!(loose, want);
    assert!(found.loose.iter().all(|l| l.repo.as_deref().map(key) == Some(key(&main))));
    assert_eq!(found.worktrees.len(), 1, "only `kept` is registered");

    // A session that ran in a subfolder of one finds it too, and a session in it keeps it.
    let found = scan(
        &Places { busy: vec![beside.join("src")], ..places(&t.0, &[&beside.join("src")]) },
        &roots,
        &config,
        &HashSet::new(),
    );
    let l = found.loose.iter().find(|l| key(&l.path) == key(&beside)).expect("found by its session");
    assert!(l.busy);
    assert!(l.error.is_some());
}

#[test]
fn build_output_is_found_in_named_folders_projects_and_cargo_configs() {
    let t = TempDir::new("hk-builds");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let base = canonical(&t.0).unwrap();
    put(&base.join(".cargo/config.toml"), "build.target-dir = 'fixture-target'");
    let named = base.join("cargo-build");
    cargo_output(&named.join("tiles"));
    cargo_output(&named.join("notes").join("target"));
    std::fs::create_dir_all(named.join("empty")).unwrap();
    // Another tool's cache tag is not cargo's.
    put(
        &named.join("other").join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n# made by another tool\n",
    );
    let single = base.join("cargo-target");
    cargo_output(&single);
    let project = base.join("project");
    cargo_output(&project.join("target"));
    let elsewhere = base.join("shared-target");
    cargo_output(&elsewhere);
    put(&base.join("configured").join(".cargo").join("config.toml"), "[build]\ntarget-dir = \"../shared-target\"\n");
    let home = t.0.join("home");
    let places = Places {
        folders: vec![project.clone(), base.join("configured")],
        busy: vec![project.join("src")],
        build_roots: vec![named.clone(), single.clone()],
        home: Some(home),
        cargo_config_root: Some(base.clone()),
        ..Places::default()
    };
    let found = scan(&places, &roots, &config, &HashSet::new());
    let mut paths: Vec<PathBuf> = found.builds.iter().map(|b| key(&b.path).into()).collect();
    paths.sort();
    let mut want: Vec<PathBuf> = [
        named.join("tiles"),
        named.join("notes").join("target"),
        single.clone(),
        project.join("target"),
        base.join("configured").join("../shared-target"),
    ]
    .iter()
    .map(|p| key(p).into())
    .collect();
    want.sort();
    assert_eq!(paths, want);
    assert!(found.builds.iter().all(|b| b.size >= 5000));
    assert_eq!(found.drives.len(), 1, "one drive here: {:?}", found.drives);
    assert!(found.drives[0].total >= found.drives[0].free && found.drives[0].total > 0);
}

#[test]
fn saved_handover_notes_are_listed_with_their_marker_status() {
    use crate::compact::HandoverMarker;
    let t = TempDir::new("hk-notes");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let here = "11111111-0000-4000-8000-000000000001";
    let waiting = "33333333-0000-4000-8000-000000000003";
    put(&config.accounts[0].cli_dir.join("projects").join("-repo").join(format!("{here}.jsonl")), "{}\n");
    let kept = crate::compact::save(&roots, here, "kept").unwrap();
    let unopened = crate::compact::save_unopened(&roots, waiting, "waits").unwrap();
    let found = scan(&Places::default(), &roots, &config, &HashSet::new());
    assert!(found.present.contains(here));
    assert_eq!(found.notes.len(), 2);
    assert!(
        found.notes.iter().any(|note| note.path == kept && note.size == 4 && note.marker == HandoverMarker::Absent)
    );
    assert!(
        found
            .notes
            .iter()
            .any(|note| note.path == unopened && note.size == 5 && note.marker == HandoverMarker::Unopened)
    );
}

#[test]
fn hidden_duplicate_records_distinguish_present_unreadable_and_untracked_transcripts() {
    let t = TempDir::new("hk-hidden");
    // macOS keeps temporary folders behind the `/var` link, and the hidden records are only read
    // through a route without links, so the fixture lives at the real path there.
    #[cfg(target_os = "macos")]
    let t = TempDir(std::fs::canonicalize(&t.0).unwrap());
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let project = config.accounts[0].cli_dir.join("projects/-repo");
    let present = "11111111-0000-4000-8000-000000000001";
    let unreadable = "22222222-0000-4000-8000-000000000002";
    let untracked = "33333333-0000-4000-8000-000000000003";
    let hidden = |id| project.join(format!("{id}.jsonl.switch-duplicate"));
    put(&hidden(present), "{}\n");
    put(&hidden(untracked), "{}\n");
    std::fs::create_dir(hidden(unreadable)).unwrap();
    let record = |id| {
        serde_json::json!({
            "project": project, "original": format!("{id}.jsonl"), "hidden": format!("{id}.jsonl.switch-duplicate"),
            "bytes": 3, "sha256": vec![0; 32], "holder": untracked, "hidden_at_ms": 0,
        })
    };
    let index = crate::duplicates::hidden::index_path(&roots);
    put(&index, &serde_json::json!([record(present), record(unreadable)]).to_string());

    let scan = || scan(&Places::default(), &roots, &config, &HashSet::new());
    let found = scan();
    assert!(found.transcripts_complete);
    assert_eq!(found.present, HashSet::from([present.to_owned()]));
    assert_eq!(found.uncertain_transcripts, HashSet::from([unreadable.to_owned()]));

    put(&index, "{broken");
    let found = scan();
    assert!(!found.transcripts_complete);
    assert!(found.problems.iter().any(|problem| problem.contains("hidden duplicate transcripts")));
}

#[test]
fn marks_with_missing_transcripts_are_listed_as_orphans() {
    let t = TempDir::new("hk-marks");
    let roots = t.roots();
    let there = t.0.join("there.jsonl");
    put(&there, "{}");
    let mut marks = crate::marks::Marks::default();
    marks.rename("a-here", &there, "Here");
    marks.rename("b-gone", &t.0.join("gone.jsonl"), "Gone");
    marks.rename("c-listed", &t.0.join("moved.jsonl"), "Moved, still listed");
    marks.hide_folder("folder", true);
    assert!(marks.set_parent("44444444-0000-4000-8000-000000000004", "11111111-0000-4000-8000-000000000001"));
    marks.await_handover_pin("e-pending", &t.0.join("pending.jsonl"));
    marks.save(&roots).unwrap();
    let present = |id: &str| id == "c-listed";
    assert_eq!(marks.stale(&present), vec!["b-gone".to_string()]);
    assert_eq!(marks.session_count(), 5);
    put(&t.0.join("gone.jsonl"), "{}");
    assert!(marks.stale(&present).is_empty(), "its transcript came back");
    std::fs::remove_file(t.0.join("gone.jsonl")).unwrap();
    assert_eq!(marks.stale(&present), vec!["b-gone"]);
    assert!(marks.folder_hidden("folder"), "folders are not touched");
}

#[test]
fn a_cargo_config_target_dir_is_read_from_its_build_table() {
    let target_dir_in = |text: &str| super::target_dir_in(&toml_edit::Document::parse(text).unwrap());
    assert_eq!(
        target_dir_in("[build]\ntarget-dir = \"D:\\\\cargo-build\"\n").unwrap().as_deref(),
        Some(Path::new("D:\\cargo-build"))
    );
    assert_eq!(
        target_dir_in("[build]\njobs = 2\ntarget-dir = 'E:\\cargo-target'").unwrap().as_deref(),
        Some(Path::new("E:\\cargo-target"))
    );
    assert_eq!(target_dir_in("build.target-dir = \"out\"").unwrap().as_deref(), Some(Path::new("out")));
    assert_eq!(target_dir_in("[profile.dev]\ntarget-dir = \"no\"\n[build]\nrustflags = []").unwrap(), None);
}

#[test]
fn tagged_targets_are_listed_through_the_checkout_root_without_reading_manifests() {
    let t = TempDir::new("hk-ancestor-targets");
    let outer = canonical(&t.0).unwrap();
    let repo = outer.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q"]);
    cargo_output(&outer.join("target"));
    let workspace = repo.join("rust");
    let member = workspace.join("crates/member");
    let sibling = repo.join("ws");
    put(&workspace.join("Cargo.toml"), "[workspace]\nexclude = ['crates/member']");
    put(&member.join("Cargo.toml"), "[package]\nworkspace = '../../../ws'\nname = 'member'\nversion = '0.0.0'");
    put(&sibling.join("Cargo.toml"), "[workspace]\nmembers = ['../rust/crates/member']");
    cargo_output(&sibling.join("target"));
    put(&workspace.join("crates/target/CACHEDIR.TAG"), "not a Cargo tag");
    let expected = BTreeSet::from([repo.join("target"), workspace.join("target"), member.join("target")]);
    for target in &expected {
        cargo_output(target);
    }
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let found = scan(&places(&outer, &[&member]), &roots, &config, &HashSet::new());
    assert_eq!(found.builds.into_iter().map(|build| build.path).collect::<BTreeSet<_>>(), expected);
}

#[test]
fn a_cargo_include_only_marks_folders_with_that_config_in_their_chain() {
    let t = TempDir::new("hk-cargo-include");
    let base = canonical(&t.0).unwrap();
    let workspace = base.join("workspace");
    let member_a = workspace.join("a");
    let member_b = workspace.join("b");
    let session_a = member_a.join("src");
    std::fs::create_dir_all(&session_a).unwrap();
    put(&workspace.join("Cargo.toml"), "[workspace]\nmembers = ['a', 'b']");
    put(&member_a.join(".cargo/config"), "include = ['target-location.toml']");
    put(&member_a.join(".cargo/target-location.toml"), "build.target-dir = 'included-output'");
    put(&member_b.join(".cargo/config.toml"), "build.target-dir = 'member-output'");
    cargo_output(&member_a.join("included-output"));
    cargo_output(&member_b.join("member-output"));
    cargo_output(&workspace.join("target"));
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let found = scan(&places(&base, &[&session_a, &member_b]), &roots, &config, &HashSet::new());
    assert_eq!(found.builds_using_includes, BTreeSet::from([session_a]));
    assert_eq!(
        found.builds.into_iter().map(|build| build.path).collect::<BTreeSet<_>>(),
        BTreeSet::from([workspace.join("target"), member_b.join("member-output")])
    );
    assert!(found.problems.is_empty());
}

#[test]
fn a_detached_main_checkout_leaves_merge_status_unknown() {
    let t = TempDir::new("hk-detached-main");
    let Some(main) = repo(&t.0) else { return };
    let linked = t.0.join("linked");
    run(&main, &["worktree", "add", "-qb", "linked", linked.to_str().unwrap()]);
    run(&main, &["switch", "--detach"]);
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let found = scan(&places(&t.0, &[&main]), &roots, &config, &HashSet::new());
    let linked = by_name(&found, "linked");
    assert_eq!((linked.base.as_deref(), linked.merged, linked.unpushed), (None, None, 1));
    assert!(linked.history_error.is_none());
}

#[test]
fn cargo_target_discovery_prefers_legacy_config_and_the_nearest_value() {
    let t = TempDir::new("hk-cargo-precedence");
    let base = canonical(&t.0).unwrap();
    let project = base.join("project");
    let nested = project.join("src");
    let outer = base.join("parent-output");
    let legacy = project.join("legacy-output");
    let toml = project.join("toml-output");
    for output in [&outer, &legacy, &toml] {
        cargo_output(output);
    }
    std::fs::create_dir_all(&nested).unwrap();
    put(&base.join(".cargo/config.toml"), "build.target-dir = 'parent-output'");
    put(&project.join(".cargo/config.toml"), "build.target-dir = 'toml-output'");
    let legacy_config = project.join(".cargo/config");
    put(&legacy_config, "build.target-dir = 'legacy-output'");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let mut places = places(&t.0, &[&nested]);
    let targets = |places: &Places| {
        scan(places, &roots, &config, &HashSet::new()).builds.into_iter().map(|build| build.path).collect::<Vec<_>>()
    };
    assert_eq!(targets(&places), [legacy]);
    put(&legacy_config, "build.jobs = 2");
    assert_eq!(targets(&places), [outer]);
    std::fs::remove_file(legacy_config).unwrap();
    assert_eq!(targets(&places), [toml]);

    let env_output = nested.join("env-output");
    cargo_output(&env_output);
    let get = |key: &str| match key {
        "CARGO_TARGET_DIR" => Some("env-output".into()),
        "CARGO_BUILD_TARGET_DIR" => Some("ignored-output".into()),
        _ => None,
    };
    places.cargo_target_dir = environment_target(get);
    assert_eq!(targets(&places).as_slice(), std::slice::from_ref(&env_output));
    places.cargo_target_dir = environment_target(|key| (key == "CARGO_BUILD_TARGET_DIR").then(|| "env-output".into()));
    assert_eq!(targets(&places), [env_output]);
    places.cargo_target_dir = environment_target(|key| (key == "CARGO_TARGET_DIR").then(std::ffi::OsString::new));
    assert!(targets(&places).is_empty());
}

#[test]
fn git_inventory_requires_a_parsable_version_at_least_2_45_1() {
    for version in
        ["git version 2.45.1", "git version 2.45.1.windows.1", "git version 2.55.0.vfs.0.8", "git version 3.0.0"]
    {
        assert!(supports_git(version), "{version}");
    }
    for version in ["git version 2.45.0", "git version 2.45.1-rc1", "git version 2.45", "git version unknown", ""] {
        assert!(!supports_git(version), "{version}");
    }
}

#[test]
fn cargo_home_supplies_relative_paths_with_no_sessions() {
    let t = TempDir::new("hk-cargo-home");
    let base = canonical(&t.0).unwrap();
    let home = base.join("cargo-home");
    let target = base.join("global-output");
    put(&home.join("config"), "build.target-dir = 'global-output'");
    cargo_output(&target);
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let places = Places { cargo_home: Some(home), ..Places::default() };
    let found = scan(&places, &roots, &config, &HashSet::new());
    assert_eq!(found.builds.iter().map(|build| &build.path).collect::<Vec<_>>(), [&target]);
}

#[test]
fn sizes_read_in_the_largest_unit() {
    assert_eq!(size_text(0), "0 bytes");
    assert_eq!(size_text(1), "1 byte");
    assert_eq!(size_text(2048), "2.0 KB");
    assert_eq!(size_text(150 * 1024 * 1024), "150 MB");
    assert_eq!(size_text(3 * 1024 * 1024 * 1024 + 512 * 1024 * 1024), "3.5 GB");
}

#[test]
fn the_porcelain_list_is_read_block_by_block() {
    let root = if cfg!(windows) { "C:/" } else { "/" };
    let text = format!(
        "worktree {root}r\0HEAD abc\0branch refs/heads/main\0\0worktree {root}w\0HEAD def\0detached\0locked moving\0\0worktree {root}g\0HEAD 123\0branch refs/heads/g\0prunable gitdir file points to non-existent location\0\0"
    );
    let l = parse_list(&text).unwrap();
    assert!(parse_list(text.trim_end_matches('\0')).is_err());
    assert_eq!(l.len(), 3);
    assert_eq!(
        (l[0].branch.as_deref(), l[1].branch.as_deref(), l[1].locked, l[2].prunable),
        (Some("main"), None, true, true)
    );
}

fn make_dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let link = canonical(link.parent().unwrap()).unwrap().join(link.file_name().unwrap());
        let target = canonical(target).unwrap();
        let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().expect("mklink /J");
        assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("symlink");
    }
}

#[test]
fn default_build_scan_skips_ancestors_above_a_link_in_the_session_path() {
    let t = TempDir::new("hk-linked-target");
    let base = canonical(&t.0).unwrap();
    let checkout = base.join("repo");
    let source = checkout.join("crate");
    let alias = base.join("alias");
    let link = alias.join("src");
    let session = link.join("nested");
    let direct = source.join("nested");
    std::fs::create_dir_all(&direct).unwrap();
    run(&checkout, &["init", "-q"]);
    cargo_output(&alias.join("target"));
    cargo_output(&source.join("target"));
    make_dir_link(&link, &source);

    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let scan_sessions = |folders: &[&Path]| scan(&places(&base, folders), &roots, &config, &HashSet::new());
    let linked_only = scan_sessions(&[&session]);
    assert!(linked_only.builds.is_empty(), "{:?}", linked_only.builds);
    assert_eq!(
        linked_only.unchecked_default_builds,
        BTreeMap::from([(session.clone(), "path goes through a link".into())])
    );
    // The direct spelling still finds the correct target and does not hide the linked session's warning.
    let both = scan_sessions(&[&direct, &session]);
    assert_eq!(both.builds.into_iter().map(|build| build.path).collect::<Vec<_>>(), [source.join("target")]);
    assert_eq!(both.unchecked_default_builds, BTreeMap::from([(session, "path goes through a link".into())]));
}

#[test]
fn default_build_scan_reports_a_removed_session_folder() {
    let t = TempDir::new("hk-missing-session-folder");
    let base = canonical(&t.0).unwrap();
    let checkout = base.join("repo");
    let member = checkout.join("crate");
    let session = member.join("src");
    let target = member.join("target");
    std::fs::create_dir_all(&session).unwrap();
    run(&checkout, &["init", "-q"]);
    cargo_output(&target);
    std::fs::remove_dir(&session).unwrap();

    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let found = scan(&places(&base, &[&session]), &roots, &config, &HashSet::new());
    assert!(found.builds.is_empty());
    assert_eq!(found.unchecked_default_builds, BTreeMap::from([(session, "folder no longer exists".into())]));
    assert!(is_target(&target));
}

#[test]
fn retained_accounts_and_linked_projects_are_checked() {
    let t = TempDir::new("hk-retained");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let projects = roots.accounts_dir().join("retained/cli/projects");
    let elsewhere = t.0.join("project");
    put(&elsewhere.join("present.jsonl"), "{}");
    std::fs::create_dir_all(&projects).unwrap();
    make_dir_link(&projects.join("linked"), &elsewhere);
    assert!(transcript_ids(&roots, &config).unwrap().contains("present"));
    std::fs::remove_file(elsewhere.join("present.jsonl")).unwrap();
    std::fs::remove_dir(&elsewhere).unwrap();
    assert!(transcript_ids(&roots, &config).is_err());
}

#[test]
fn a_dangling_unopened_marker_is_still_listed_as_unopened() {
    let t = TempDir::new("hk-unopened-link");
    let roots = t.roots();
    let id = "22222222-0000-4000-8000-000000000002";
    let note = crate::compact::save(&roots, id, "keep me").unwrap();
    let missing = t.0.join("missing");
    std::fs::create_dir(&missing).unwrap();
    make_dir_link(&note.with_extension("unopened"), &missing);
    std::fs::remove_dir(missing).unwrap();
    let listed = crate::compact::stored_notes(&roots).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].marker, crate::compact::HandoverMarker::Unopened);
    assert!(note.is_file());
}

#[test]
fn repository_with_sessions_only_in_linked_worktrees_is_found() {
    let t = TempDir::new("hk-linked-only");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    let wt1 = t.0.join("wt1");
    let wt2 = t.0.join("wt2");
    run(&main, &["worktree", "add", "-q", wt1.to_str().unwrap(), "-b", "wt1"]);
    run(&main, &["worktree", "add", "-q", wt2.to_str().unwrap(), "-b", "wt2"]);
    let sub = wt1.join("nested");
    std::fs::create_dir_all(&sub).unwrap();

    // Only the linked worktree's subfolder is in `places.folders`, never `main`.
    let found = scan(&places(&t.0, &[&sub]), &roots, &config, &HashSet::new());
    assert!(found.problems.is_empty(), "{:?}", found.problems);
    let names: BTreeSet<String> =
        found.worktrees.iter().filter_map(|w| w.path.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    assert_eq!(names, BTreeSet::from(["wt1".to_owned(), "wt2".to_owned()]));
}

#[test]
fn unreadable_account_projects_is_treated_as_error_not_empty() {
    let t = TempDir::new("hk-unreadable-account");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    // Put a regular file where `projects/` directory should be so `read_dir` fails on all OSes.
    put(&config.accounts[0].cli_dir.join("projects"), "not a directory");
    let gone = "22222222-0000-4000-8000-000000000002";
    crate::compact::save(&roots, gone, "left").unwrap();

    assert!(transcript_ids(&roots, &config).is_err());
    let found = scan(&Places::default(), &roots, &config, &HashSet::new());
    assert!(!found.transcripts_complete);
    assert_eq!(found.notes.len(), 1, "read-only notes are independent of transcript discovery");
    assert!(!found.problems.is_empty());
}

#[test]
fn inventory_includes_transcripts_from_the_saved_import_source() {
    let t = TempDir::new("hk-import-presence");
    let roots = t.roots();
    let mut config = config_with(&roots, &[]);
    let import = t.0.join("import");
    let project = import.join("projects/copied");
    std::fs::create_dir_all(&project).unwrap();
    config.import_folder = import.to_string_lossy().into_owned();
    assert!(transcript_ids(&roots, &config).unwrap().is_empty());
    put(&project.join("moved.jsonl"), "{}");
    assert!(transcript_ids(&roots, &config).unwrap().contains("moved"));
    config.import_folder = t.0.join("unavailable").to_string_lossy().into_owned();
    assert!(transcript_ids(&roots, &config).is_err());
}

#[test]
fn inventory_ignores_inherited_git_config_and_trace_targets() {
    const CHECKOUT: &str = "SWITCH_HOUSEKEEPING_TEST_REPO";
    if let Some(main) = std::env::var_os(CHECKOUT) {
        let main = PathBuf::from(main);
        let root = main.parent().unwrap();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let config = config_with(&roots, &[]);
        let before = snapshot_files(root);
        let found = scan(&places(root, &[&main]), &roots, &config, &HashSet::new());
        let work = by_name(&found, "work");
        assert!(work.history_error.is_none());
        assert_eq!(changed_files(&before, &snapshot_files(root)), Vec::<PathBuf>::new());
        return;
    }

    let t = TempDir::new("hk-git-env");
    let Some(main) = repo(&t.0) else { return };
    let root = main.parent().unwrap();
    let work = root.join("work");
    run(&main, &["worktree", "add", "-qb", "work", work.to_str().unwrap()]);
    let empty = root.join("empty-config");
    put(&empty, "");
    let global = root.join("global-config");
    let global_trace = root.join("global-trace.json");
    let env_trace = root.join("env-trace.json");
    run(&main, &["config", "--file", global.to_str().unwrap(), "trace2.eventTarget", global_trace.to_str().unwrap()]);
    for trace_env in [false, true] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "housekeeping::tests::inventory_ignores_inherited_git_config_and_trace_targets"])
            .env(CHECKOUT, &main)
            .env(GLOBAL_CONFIG, &global)
            .env("GIT_CONFIG", &empty)
            .env("GIT_DIR", &empty)
            .env_remove("GIT_TRACE2_EVENT");
        if trace_env {
            child.env("GIT_TRACE2_EVENT", &env_trace).env("GIT_TRACE", &env_trace);
        }
        let out = child.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        assert!(!global_trace.exists() && !env_trace.exists());
    }
    // The same configured global target is active for a plain Git command.
    let out = Command::new("git")
        .arg("--version")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global)
        .env_remove("GIT_TRACE2_EVENT")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(global_trace.is_file());
}

#[test]
fn cargo_tagged_target_with_user_file_and_inner_link_is_listed_read_only_without_following_link() {
    let t = TempDir::new("hk-target-refusal");
    let base = canonical(&t.0).unwrap();
    let project = base.join("project");
    let target = project.join("target");
    let outside = base.join("outside-data");
    cargo_output(&target);
    put(&target.join("tracked-edit.txt"), "uncommitted user work beside CACHEDIR.TAG");
    put(&outside.join("important.bin"), &"z".repeat(100_000));
    make_dir_link(&target.join("linked-dir"), &outside);

    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let found = scan(&places(&base, &[&project]), &roots, &config, &HashSet::new());
    let build = found.builds.iter().find(|b| key(&b.path) == key(&target)).expect("tagged target listed");
    // size_of must not follow the link into `outside-data` (100 KB).
    assert!(build.size < 50_000, "link inside target should not be traversed: {}", build.size);
    // Nothing inside the target or through the link was modified or removed.
    assert_eq!(
        std::fs::read_to_string(target.join("tracked-edit.txt")).unwrap(),
        "uncommitted user work beside CACHEDIR.TAG"
    );
    assert!(outside.join("important.bin").is_file());
}

#[test]
fn unmarked_handover_note_and_external_import_source_are_preserved_read_only() {
    use crate::compact::HandoverMarker;
    let t = TempDir::new("hk-handover-refusal");
    let roots = t.roots();
    let mut config = config_with(&roots, &[]);
    let id_a = "aaaaaaaa-0000-4000-8000-000000000001";
    let id_b = "bbbbbbbb-0000-4000-8000-000000000002";

    // Session A's transcript lives in an earlier import folder A, then the user switched
    // `config.import_folder` to import folder B (forgetting A as the saved import source).
    let import_a = t.0.join("import-a");
    let import_b = t.0.join("import-b");
    put(&import_a.join("projects/-repo").join(format!("{id_a}.jsonl")), "{}\n");
    std::fs::create_dir_all(import_b.join("projects")).unwrap();
    config.import_folder = import_b.to_string_lossy().into_owned();

    // `compact::save` writes an unmarked note (as `compact --open` does before delivery).
    let note_a = crate::compact::save(&roots, id_a, "handover from import A").unwrap();
    let note_b = crate::compact::save(&roots, id_b, "unmarked pre-delivery note").unwrap();
    let mut marks = crate::marks::Marks::default();
    marks.rename(id_a, &import_a.join("projects/-repo").join(format!("{id_a}.jsonl")), "From import A");
    marks.save(&roots).unwrap();
    let marks_path = roots.config_file().with_file_name("marks.json");
    let marks_before = std::fs::read(&marks_path).unwrap();

    let found = scan(&Places::default(), &roots, &config, &HashSet::new());
    // Account + current import B scan does not see id_a, yet Housekeeping never deletes the note or mark.
    assert!(!found.present.contains(id_a));
    assert!(found.notes.iter().any(|n| n.path == note_a && n.marker == HandoverMarker::Absent));
    assert!(found.notes.iter().any(|n| n.path == note_b && n.marker == HandoverMarker::Absent));
    assert_eq!(std::fs::read_to_string(&note_a).unwrap(), "handover from import A");
    assert_eq!(std::fs::read_to_string(&note_b).unwrap(), "unmarked pre-delivery note");
    assert_eq!(std::fs::read(&marks_path).unwrap(), marks_before);
}

#[test]
fn empty_and_non_empty_former_worktrees_are_preserved_read_only() {
    let t = TempDir::new("hk-former-refusal");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    let empty_former = main.join(".claude").join("worktrees").join("empty-former");
    let dirty_former = main.join(".claude").join("worktrees").join("dirty-former");
    run(&main, &["worktree", "add", "-q", empty_former.to_str().unwrap(), "-b", "empty-former"]);
    run(&main, &["worktree", "add", "-q", dirty_former.to_str().unwrap(), "-b", "dirty-former"]);
    std::fs::remove_dir_all(main.join(".git/worktrees/empty-former")).unwrap();
    std::fs::remove_dir_all(main.join(".git/worktrees/dirty-former")).unwrap();
    // Leave only `.git` in `empty-former`; keep `.gitignore` and an extra file in `dirty-former`.
    std::fs::remove_file(empty_former.join(".gitignore")).unwrap();
    put(&dirty_former.join("notes.txt"), "keep me");

    let before = snapshot_files(&t.0);
    let found = scan(&places(&t.0, &[&main]), &roots, &config, &HashSet::new());
    assert_eq!(changed_files(&before, &snapshot_files(&t.0)), Vec::<PathBuf>::new());
    let empty = found.loose.iter().find(|l| key(&l.path) == key(&empty_former)).expect("empty former listed");
    assert!(empty.error.is_none());
    let dirty = found.loose.iter().find(|l| key(&l.path) == key(&dirty_former)).expect("dirty former listed");
    assert!(dirty.error.is_some());
    assert!(empty_former.join(".git").is_file());
    assert_eq!(std::fs::read_to_string(dirty_former.join("notes.txt")).unwrap(), "keep me");
}

mod removal {
    use super::super::remove::{InUse, Removal, add_open_native, leads_out, mount_in, remove};
    use super::*;
    use crate::delete::{Bin, FolderBin};
    use crate::marks::Marks;

    /// A folder with everything a test needs, and a bin that takes nothing from outside it.
    struct Place {
        _temp: TempDir,
        base: PathBuf,
        roots: Roots,
        bin: FolderBin,
        in_use: InUse,
    }

    impl Place {
        fn new(tag: &str) -> Self {
            let temp = TempDir::new(tag);
            let base = canonical(&temp.0).unwrap();
            put(&base.join("outside/precious.txt"), "not part of any item");
            Self {
                roots: temp.roots(),
                bin: FolderBin::new(base.join("bin"), base.clone()),
                in_use: InUse::default(),
                _temp: temp,
                base,
            }
        }

        /// Removes `item`. Whatever comes of it, no file outside the item may be touched, and a
        /// refusal touches none at all.
        fn remove(&self, item: &Removal) -> Result<(), String> {
            let before = snapshot_files(&self.base);
            let result = remove(item, &self.roots, &self.in_use, &self.bin);
            let mut changed = changed_files(&before, &snapshot_files(&self.base));
            changed.retain(|p| !p.starts_with(&self.bin.dir) && p.extension().is_none_or(|e| e != "lock"));
            if result.is_ok() {
                assert!(changed.iter().all(|p| within(p, item.path())), "{changed:?} is not {:?}", item.path());
                assert!(std::fs::symlink_metadata(item.path()).is_err(), "it went");
                assert_eq!(self.bin.moved().last().map(PathBuf::as_path), Some(item.path()));
            } else {
                assert_eq!(changed, Vec::<PathBuf>::new(), "{result:?}");
                assert!(std::fs::symlink_metadata(item.path()).is_ok(), "{result:?}");
            }
            assert!(self.bin.removed_permanently().is_empty());
            result
        }

        fn stays(&self, item: &Removal, why: &str) {
            let said = self.remove(item).expect_err(why);
            assert!(said.contains(why) && said.ends_with('.'), "{why:?} expected: {said}");
        }

        fn outside(&self) -> PathBuf {
            self.base.join("outside")
        }
    }

    fn unlink(link: &Path) {
        if cfg!(windows) { std::fs::remove_dir(link) } else { std::fs::remove_file(link) }.unwrap();
    }

    #[test]
    fn a_build_folder_goes_alone_and_stays_when_it_changed_or_leads_elsewhere() {
        let mut place = Place::new("hk-rm-build");
        let Some(main) = repo(&place.base) else { return };
        let target = main.join("target");
        let item = Removal::Build(target.clone());
        cargo_output(&target);
        cargo_output(&place.base.join("other/target"));

        // What came since the list was made.
        put(&target.join("notes.txt"), "mine");
        place.stays(&item, "notes.txt");
        std::fs::remove_file(target.join("notes.txt")).unwrap();
        put(&target.join("elixir-app/deps/mine.ex"), "mine");
        place.stays(&item, "elixir-app");
        std::fs::remove_dir_all(target.join("elixir-app")).unwrap();
        run(&main, &["add", "-f", "target/debug/app"]);
        place.stays(&item, "Git tracks");
        run(&main, &["rm", "-q", "--cached", "target/debug/app"]);
        place.in_use.folders = vec![main.join("src")];
        std::fs::create_dir_all(main.join("src")).unwrap();
        place.stays(&item, "works in its project");
        place.in_use.folders = Vec::new();
        place.in_use.home = Some(target.join("debug"));
        place.stays(&item, "may be removed");
        place.in_use.home = None;

        // Links, in it and in its place.
        make_dir_link(&target.join("debug/out"), &place.outside());
        place.stays(&item, "link to another place");
        unlink(&target.join("debug/out"));
        make_dir_link(&target.join("release"), &place.outside());
        place.stays(&item, "release");
        unlink(&target.join("release"));
        let aside = place.base.join("aside");
        std::fs::rename(&target, &aside).unwrap();
        make_dir_link(&target, &place.base.join("other/target"));
        place.stays(&item, "a link");
        unlink(&target);
        std::fs::rename(&aside, &target).unwrap();
        std::fs::rename(target.join("CACHEDIR.TAG"), &aside).unwrap();
        place.stays(&item, "no longer a cargo build folder");
        std::fs::rename(&aside, target.join("CACHEDIR.TAG")).unwrap();

        // A link that stays inside goes with it.
        make_dir_link(&target.join("debug/same"), &target.join("debug"));
        assert_eq!(place.remove(&item), Ok(()));
        assert!(place.base.join("other/target/debug/app").is_file() && main.join(".gitignore").is_file());
    }

    /// The worktrees `done` and `beside` of a pushed repository, kept in an ignored folder of it.
    fn pushed(place: &Place) -> Option<(PathBuf, PathBuf)> {
        let main = repo(&place.base)?;
        let remote = place.base.join("remote.git");
        std::fs::create_dir_all(&remote).unwrap();
        run(&remote, &["init", "-q", "--bare"]);
        run(&main, &["remote", "add", "origin", remote.to_str().unwrap()]);
        run(&main, &["push", "-q", "origin", "main"]);
        put(&main.join(".git/info/exclude"), ".claude/\n");
        let trees = main.join(".claude/worktrees");
        for name in ["done", "beside"] {
            run(&main, &["worktree", "add", "-q", trees.join(name).to_str().unwrap(), "-b", name]);
        }
        let done = canonical(&trees.join("done")).unwrap();
        Some((main, done))
    }

    #[test]
    fn a_worktree_goes_alone_and_stays_with_any_work_of_its_own() {
        let mut place = Place::new("hk-rm-tree");
        let Some((main, done)) = pushed(&place) else { return };
        let item = Removal::Worktree { repo: main.clone(), path: done.clone() };

        put(&done.join("idea.txt"), "new");
        place.stays(&item, "1 changed or new file");
        std::fs::remove_file(done.join("idea.txt")).unwrap();
        put(&done.join(".gitignore"), "target/\nmine\n");
        place.stays(&item, "1 changed or new file");
        run(&done, &["update-index", "--skip-worktree", ".gitignore"]);
        place.stays(&item, "told not to look at changes in");
        run(&done, &["update-index", "--no-skip-worktree", ".gitignore"]);
        run(&done, &["update-index", "--assume-unchanged", ".gitignore"]);
        place.stays(&item, "told not to look at changes in");
        run(&done, &["update-index", "--no-assume-unchanged", ".gitignore"]);
        run(&done, &["checkout", "-q", "--", ".gitignore"]);

        run(&main, &["worktree", "lock", done.to_str().unwrap()]);
        place.stays(&item, "locked");
        run(&main, &["worktree", "unlock", done.to_str().unwrap()]);
        place.in_use.folders = vec![done.clone()];
        place.stays(&item, "works in it");
        place.in_use.folders = Vec::new();

        // The tree is clean while a bisect or a rebase waits, but its state is this worktree's own.
        run(&done, &["bisect", "start"]);
        assert_eq!(run(&done, &["status", "--porcelain"]), "");
        place.stays(&item, "is not finished");
        run(&done, &["bisect", "reset"]);

        run(&done, &["commit", "-q", "--allow-empty", "-m", "own work"]);
        place.stays(&item, "not merged");
        run(&main, &["merge", "-q", "--ff-only", "done"]);
        place.stays(&item, "on no remote");
        run(&main, &["push", "-q", "origin", "main"]);

        assert_eq!(place.remove(&item), Ok(()));
        assert!(main.join(".claude/worktrees/beside/.gitignore").is_file());
        assert_eq!(run(&main, &["branch", "--list", "done"]).trim_start_matches(['+', ' ']).trim(), "done");
        place.in_use = InUse::default();
        let main_item = Removal::Worktree { repo: main.clone(), path: main.clone() };
        place.stays(&main_item, "no longer lists it");
    }

    #[test]
    fn a_worktree_stays_when_something_else_is_in_it_or_in_its_place() {
        let place = Place::new("hk-rm-tree-place");
        let Some((main, done)) = pushed(&place) else { return };
        let item = Removal::Worktree { repo: main.clone(), path: done.clone() };
        // Git ignores `target/`, so its status says nothing of what is in there.
        let ignored = done.join("target");
        std::fs::create_dir_all(&ignored).unwrap();
        make_dir_link(&ignored.join("out"), &place.outside());
        assert_eq!(run(&done, &["status", "--porcelain"]), "");
        place.stays(&item, "link to another place");
        unlink(&ignored.join("out"));
        let inner = ignored.join("inner");
        run(&main, &["worktree", "add", "-q", inner.to_str().unwrap(), "-b", "inner"]);
        put(&inner.join("draft.txt"), "work of the inner worktree");
        place.stays(&item, "another Git checkout");
        run(&main, &["worktree", "remove", "--force", inner.to_str().unwrap()]);
        // A repository without a checkout, which has no `.git`.
        let bare = done.join("target/backup");
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "--bare"]);
        place.stays(&item, "another Git checkout");
        std::fs::remove_dir_all(&bare).unwrap();

        // Its place was taken since the list was made.
        let aside = place.base.join("aside");
        std::fs::rename(&done, &aside).unwrap();
        std::fs::create_dir_all(&done).unwrap();
        run(&done, &["init", "-q", "-b", "main"]);
        run(&done, &["commit", "-q", "--allow-empty", "-m", "another repository"]);
        place.stays(&item, "Something else is in its place");
        std::fs::remove_dir_all(&done).unwrap();
        // Without a `.git` Git answers for the repository around it, where the folder is ignored.
        put(&done.join("only-here.txt"), "nowhere else");
        place.stays(&item, "Something else is in its place");
        std::fs::remove_dir_all(&done).unwrap();
        make_dir_link(&done, &aside);
        place.stays(&item, "a link");
        unlink(&done);
        std::fs::rename(&aside, &done).unwrap();
        assert_eq!(place.remove(&item), Ok(()));
    }

    #[test]
    fn a_former_worktree_goes_only_while_nothing_but_its_marker_is_left() {
        let mut place = Place::new("hk-rm-former");
        let Some((main, done)) = pushed(&place) else { return };
        let item = Removal::Former { repo: main.clone(), path: done.clone() };
        place.stays(&item, "worktree again");
        std::fs::remove_dir_all(main.join(".git/worktrees/done")).unwrap();
        place.stays(&item, "contains files");
        std::fs::remove_file(done.join(".gitignore")).unwrap();
        make_dir_link(&done.join("out"), &place.outside());
        place.stays(&item, "contains files");
        unlink(&done.join("out"));
        place.in_use.folders = vec![done.clone()];
        place.stays(&item, "works in it");
        place.in_use.folders = Vec::new();
        assert_eq!(place.remove(&item), Ok(()));
        assert!(main.join(".claude/worktrees/beside/.git").is_file());
    }

    #[test]
    fn a_former_worktree_of_another_repository_stays() {
        let place = Place::new("hk-rm-former-other");
        let Some((main, done)) = pushed(&place) else { return };
        std::fs::remove_dir_all(main.join(".git/worktrees/done")).unwrap();
        std::fs::remove_file(done.join(".gitignore")).unwrap();
        // Its marker names another repository since the list was made.
        let other = place.base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        run(&other, &["init", "-q"]);
        put(&done.join(".git"), &format!("gitdir: {}\n", other.join(".git/worktrees/done").display()));
        place.stays(&Removal::Former { repo: main, path: done }, "worktree again");
    }

    /// A bin in whose size check, the last long step before the move, someone writes a file.
    struct Late<'a>(&'a FolderBin, PathBuf);

    impl Bin for Late<'_> {
        fn recycle(&self, path: &Path) -> std::io::Result<()> {
            self.0.recycle(path)
        }

        fn check(&self, _paths: &[&Path]) -> std::io::Result<()> {
            std::fs::write(&self.1, "written during the checks")
        }
    }

    #[test]
    fn a_file_written_while_a_worktree_is_checked_keeps_it() {
        let place = Place::new("hk-rm-late");
        let Some((main, done)) = pushed(&place) else { return };
        let draft = done.join("draft.txt");
        let bin = Late(&place.bin, draft.clone());
        let item = Removal::Worktree { repo: main, path: done };
        let said = remove(&item, &place.roots, &place.in_use, &bin).unwrap_err();
        assert!(said.contains("1 changed or new file"), "{said}");
        assert!(draft.is_file() && place.bin.moved().is_empty());
    }

    #[test]
    fn a_mounted_drive_counts_as_a_way_out() {
        let root = Path::new("/work/tree");
        let own = root.join("data");
        assert!(leads_out(root, &own, &own), "a volume mounted there resolves to itself");
        assert!(leads_out(root, &own, Path::new("/elsewhere")));
        assert!(!leads_out(root, &own, &root.join("other")));

        let line = |at: &str| format!("36 35 98:0 /from {at} rw,noatime shared:1 - ext4 /dev/sda1 rw\n");
        let table = |at: &str| line("/") + &line("/work") + &line("/work/tree-2") + &line(at);
        assert_eq!(mount_in(&table("/proc"), root), None);
        assert_eq!(mount_in(&table("/work/tree/my\\040disk"), root), Some(root.join("my disk")));
        assert_eq!(mount_in(&table("/work/tree"), root), Some(root.to_owned()));
    }

    /// Another window's native session has no running-session record: its writer lock tells.
    #[test]
    fn a_native_session_open_elsewhere_keeps_its_folder() {
        const ID: &str = "ses_open_elsewhere";
        let mut place = Place::new("hk-rm-native");
        let Some((main, done)) = pushed(&place) else { return };
        let item = Removal::Worktree { repo: main, path: done.clone() };
        let transcript = crate::config::native_history(&place.roots, &done, ID);
        let said = serde_json::json!({"type":"user", "uuid":"u1", "parentUuid":null, "sessionId":ID, "cwd":done,
            "timestamp":"2026-12-01T10:00:00.000Z", "message":{"role":"user", "content":"hello"}});
        put(&transcript, &format!("{said}\n"));
        let marks = Marks::default();

        let lock = crate::native_lock::try_lock(&transcript).unwrap();
        add_open_native(&place.roots, &marks, &mut place.in_use).unwrap();
        assert!(place.in_use.sessions.contains(ID));
        place.stays(&item, "works in it");

        // Nothing written yet: its folder is not known, except to the window that has it open.
        put(&transcript, "");
        place.in_use = InUse::default();
        assert!(add_open_native(&place.roots, &marks, &mut place.in_use).unwrap_err().contains("could not tell"));
        place.in_use.sessions.insert(ID.to_owned());
        add_open_native(&place.roots, &marks, &mut place.in_use).unwrap();

        drop(lock);
        place.in_use = InUse::default();
        add_open_native(&place.roots, &marks, &mut place.in_use).unwrap();
        assert!(place.in_use.sessions.is_empty() && place.in_use.folders.is_empty());
        assert_eq!(place.remove(&item), Ok(()));
    }

    #[test]
    fn a_note_goes_alone_and_stays_when_it_is_new_waiting_open_or_replaced() {
        const ID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
        let mut place = Place::new("hk-rm-note");
        let note = crate::compact::save(&place.roots, ID, "the note").unwrap();
        let item = Removal::Note(note.clone());
        let old = |file: &Path| {
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
            std::fs::File::options().write(true).open(file).unwrap().set_modified(at).unwrap();
        };
        place.stays(&item, "last 24 hours");
        old(&note);
        let marker = note.with_extension("unopened");
        put(&marker, "");
        place.stays(&item, "not opened yet");
        std::fs::remove_file(&marker).unwrap();
        place.in_use.sessions = HashSet::from([ID.to_owned()]);
        place.stays(&item, "is open");
        place.in_use.sessions = HashSet::new();
        // Written again since the list was made.
        put(&note, "a newer note");
        place.stays(&item, "last 24 hours");
        std::fs::remove_file(&note).unwrap();
        make_dir_link(&note, &place.outside());
        place.stays(&item, "no longer there");
        unlink(&note);

        put(&note, "the note");
        old(&note);
        let elsewhere = place.outside().join(note.file_name().unwrap());
        put(&elsewhere, "a file of the same name");
        old(&elsewhere);
        place.stays(&Removal::Note(elsewhere), "not a saved handover note");
        assert_eq!(place.remove(&item), Ok(()));
    }

    /// Windows would move only a part of a folder in which a program has a file open.
    #[cfg(windows)]
    #[test]
    fn a_folder_with_an_open_file_keeps_its_place_and_name() {
        let place = Place::new("hk-rm-open");
        let target = place.base.join("app/target");
        cargo_output(&target);
        let item = Removal::Build(target.clone());
        let open = std::fs::File::open(target.join("debug/app")).unwrap();
        place.stays(&item, "open");
        assert_eq!(std::fs::read_dir(target.parent().unwrap()).unwrap().count(), 1, "nothing left aside");
        drop(open);
        assert_eq!(place.remove(&item), Ok(()));
    }
}
