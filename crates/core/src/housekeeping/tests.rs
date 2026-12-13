//! Every test works in a temporary folder of its own: repositories, worktrees and build output
//! are made there, never looked for elsewhere on this machine.

use super::*;
use crate::util::testing::{TempDir, config_with, put};

const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n# For information about cache directory tags see https://bford.info/cachedir/\n";

const GLOBAL_CONFIG: &str = "SWITCH_HOUSEKEEPING_TEST_GLOBAL_CONFIG";

pub(super) fn git_global_config() -> std::ffi::OsString {
    std::env::var_os(GLOBAL_CONFIG).unwrap_or_else(|| if cfg!(windows) { "NUL" } else { "/dev/null" }.into())
}

/// Git in `dir`, as a fixture's author, with no system or user configuration.
fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
    if let Err(error) = git(root, &["--version"]) {
        assert!(error.to_string().contains("Git inventory not checked"), "{error}");
        return None;
    }
    let main = root.join("repo");
    std::fs::create_dir_all(&main).unwrap();
    run(&main, &["init", "-q", "-b", "main"]);
    put(&main.join(".gitignore"), "target/\n");
    run(&main, &["add", "."]);
    run(&main, &["commit", "-q", "-m", "first"]);
    canonical(&main)
}

fn cargo_output(dir: &Path) {
    put(&dir.join("CACHEDIR.TAG"), CARGO_TAG);
    put(&dir.join("debug").join("app"), &"x".repeat(5000));
}

fn places(folders: &[&Path]) -> Places {
    Places { folders: folders.iter().map(|f| f.to_path_buf()).collect(), ..Places::default() }
}

fn by_name<'a>(found: &'a Found, name: &str) -> &'a Worktree {
    found.worktrees.iter().find(|w| w.path.file_name().is_some_and(|n| n == name)).unwrap_or_else(|| panic!("{name}"))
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

#[test]
fn worktrees_are_listed_with_the_work_in_them() {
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
    let mut places = places(&[&main.join("src-not-there"), &main]);
    places.busy = vec![used.join("sub")];
    let before = snapshot_files(&t.0);
    let found = scan(&places, &roots, &config, &HashSet::new());
    assert_eq!(snapshot_files(&t.0), before);
    assert!(found.problems.is_empty(), "{:?}", found.problems);
    assert_eq!(found.worktrees.len(), 5, "the main worktree is not listed");

    let w = by_name(&found, "clean");
    assert_eq!((w.branch.as_deref(), w.base.as_deref(), w.merged), (Some("clean"), Some("main"), true));
    assert_eq!(w.kept(), None, "merged, nothing uncommitted: removable");
    assert!(w.size >= 5000, "its build output counts: {}", w.size);
    assert_eq!(by_name(&found, "dirty").kept().as_deref(), Some("1 uncommitted change"));
    let a = by_name(&found, "ahead");
    assert_eq!((a.merged, a.unpushed), (false, 2), "no remote: the first commit is on none either");
    assert_eq!(a.kept().as_deref(), Some("2 commits not pushed or merged"));
    let g = by_name(&found, "gone");
    assert!(g.gone && g.kept().is_none(), "a registration whose folder is gone can go");
    assert!(by_name(&found, "used").kept().unwrap().contains("running session"));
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
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    assert!(by_name(&found, "clean").kept().is_none());
    assert!(by_name(&found, "gone").gone);
    assert_eq!(by_name(&found, "gone").changes, 1, "{:?}", by_name(&found, "gone"));
    assert!(by_name(&found, "gone-detached").kept().is_some());
    assert!(by_name(&found, "dirty").changes > 0);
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

    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    let mut loose: Vec<String> = found.loose.iter().map(|l| key(&l.path)).collect();
    loose.sort();
    let mut want = vec![key(&claude), key(&beside)];
    want.sort();
    assert_eq!(loose, want);
    assert!(found.loose.iter().all(|l| l.repo.as_deref().map(key) == Some(key(&main))));
    assert_eq!(found.worktrees.len(), 1, "only `kept` is registered");

    // A session that ran in a subfolder of one finds it too, and a session in it keeps it.
    let found = scan(
        &Places { busy: vec![beside.join("src")], ..places(&[&beside.join("src")]) },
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
    let from_env = base.join("env-target");
    cargo_output(&from_env);
    let places = Places {
        folders: vec![project.clone(), base.join("configured")],
        busy: vec![project.join("src")],
        build_roots: vec![named.clone(), single.clone()],
        cargo_target_dir: Some(from_env.clone()),
        home: Some(home),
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
        from_env.clone(),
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
    assert_eq!(target_dir_in("[build]\ntarget-dir = \"D:\\\\cargo-build\"\n").as_deref(), Some("D:\\cargo-build"));
    assert_eq!(
        target_dir_in("[build]\njobs = 2\ntarget-dir = 'E:\\cargo-target'").as_deref(),
        Some("E:\\cargo-target")
    );
    assert_eq!(target_dir_in("build.target-dir = \"out\"").as_deref(), Some("out"));
    assert_eq!(target_dir_in("[profile.dev]\ntarget-dir = \"no\"\n[build]\nrustflags = []"), None);
    assert_eq!(target_dir_in(""), None);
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
    let w = Worktree {
        repo: "/r".into(),
        path: "/w".into(),
        branch: None,
        head: "def".into(),
        base: Some("main".into()),
        merged: false,
        changes: 0,
        ignored: 0,
        unpushed: 0,
        locked: true,
        gone: false,
        size: 0,
        busy: false,
        history_error: None,
        error: None,
    };
    assert_eq!(w.kept().as_deref(), Some("Locked in git"));
}

#[test]
fn worktree_reports_untracked_and_ignored_files() {
    let t = TempDir::new("hk-ignored");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    put(&main.join(".gitignore"), "target/\n.env\n*.db\n");
    run(&main, &["add", ".gitignore"]);
    run(&main, &["commit", "-q", "-m", "ignore env"]);

    let wt = |name: &str| {
        let path = t.0.join(name);
        run(&main, &["worktree", "add", "-q", path.to_str().unwrap(), "-b", name]);
        canonical(&path).unwrap()
    };
    let with_env = wt("with-env");
    let with_cargo = wt("with-cargo");
    let with_plain_target = wt("with-plain-target");
    let with_untracked = wt("with-untracked");
    let with_extra_target_file = wt("with-extra-target-file");

    put(&with_env.join(".env"), "SECRET=1\n");
    cargo_output(&with_cargo.join("target"));
    put(&with_plain_target.join("target").join("data.txt"), "not cargo");
    put(&with_untracked.join("draft.txt"), "work");
    run(&main, &["config", "status.showUntrackedFiles", "no"]);
    cargo_output(&with_extra_target_file.join("target"));
    put(&with_extra_target_file.join("target").join("notes.txt"), "keep my notes");

    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    let env_wt = by_name(&found, "with-env");
    assert_eq!(env_wt.ignored, 1);
    assert_eq!(env_wt.kept().as_deref(), Some("1 ignored file"));
    assert!(with_env.join(".env").is_file(), "ignored .env must not be deleted");

    let plain_wt = by_name(&found, "with-plain-target");
    assert_eq!(plain_wt.ignored, 1);
    assert!(with_plain_target.join("target").join("data.txt").is_file());
    assert!(with_untracked.join("draft.txt").is_file());
    assert!(with_extra_target_file.join("target").join("notes.txt").is_file());
    assert!(by_name(&found, "with-untracked").changes > 0);

    let cargo_wt = by_name(&found, "with-cargo");
    assert_eq!(cargo_wt.ignored, 0);
    assert_eq!(cargo_wt.kept(), None);
    assert!(with_cargo.exists());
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
    let found = scan(&places(&[&sub]), &roots, &config, &HashSet::new());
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
fn inventory_does_not_run_clean_filters_or_fsmonitor() {
    let t = TempDir::new("hk-filters");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    let work = t.0.join("work");
    run(&main, &["worktree", "add", "-qb", "filter-check", work.to_str().unwrap()]);
    put(&work.join(".gitattributes"), "*.txt filter=audit\n");
    put(&work.join("tracked.txt"), "first");
    run(&work, &["add", "."]);
    run(&work, &["commit", "-qm", "tracked fixture"]);
    // A same-length edit makes Git read content instead of deciding from the size alone.
    let edited = work.join("tracked.txt");
    put(&edited, "other");
    std::fs::File::options()
        .write(true)
        .open(edited)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10_000_000)),
        )
        .unwrap();

    let clean = "printf invoked > filter-ran; cat";
    run(&main, &["config", "filter.audit.clean", clean]);
    let before = snapshot_files(&t.0);
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    let worktree = by_name(&found, "work");
    assert_eq!(worktree.error.as_deref(), Some("work state not checked (filters or fsmonitor configured)"));
    assert!(worktree.history_error.is_none());
    assert_eq!((worktree.merged, worktree.unpushed), (false, 2));
    assert_eq!(snapshot_files(&t.0), before);
    assert!(!work.join("filter-ran").exists());
    // Control: the same checkout, edits and config do invoke the filter with ordinary status.
    run(&work, &["status", "--porcelain"]);
    assert!(work.join("filter-ran").is_file());
    std::fs::remove_file(work.join("filter-ran")).unwrap();

    run(&main, &["config", "--unset", "filter.audit.clean"]);
    run(&main, &["config", "filter.audit.process", "printf invoked > filter-ran"]);
    let before = snapshot_files(&t.0);
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    assert_eq!(
        by_name(&found, "work").error.as_deref(),
        Some("work state not checked (filters or fsmonitor configured)")
    );
    assert_eq!(snapshot_files(&t.0), before);
    assert!(!work.join("filter-ran").exists());

    run(&main, &["config", "--unset", "filter.audit.process"]);
    run(&main, &["config", "core.fsmonitor", "true"]);
    let before = snapshot_files(&t.0);
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    assert_eq!(
        by_name(&found, "work").error.as_deref(),
        Some("work state not checked (filters or fsmonitor configured)")
    );
    assert_eq!(snapshot_files(&t.0), before);
    run(&main, &["config", "--unset", "core.fsmonitor"]);
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    assert_eq!(by_name(&found, "work").changes, 1);
    assert!(!work.join("filter-ran").exists());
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
        let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
        let work = by_name(&found, "work");
        assert_eq!(work.error.as_deref(), Some("work state not checked (filters or fsmonitor configured)"));
        assert!(work.history_error.is_none());
        assert_eq!(snapshot_files(root), before);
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
    run(&main, &["config", "filter.audit.clean", "cat"]);
    run(&main, &["config", "--file", global.to_str().unwrap(), "trace2.eventTarget", global_trace.to_str().unwrap()]);
    for trace_env in [false, true] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "housekeeping::tests::inventory_ignores_inherited_git_config_and_trace_targets"])
            .env(CHECKOUT, &main)
            .env(GLOBAL_CONFIG, &global)
            .env("GIT_CONFIG", &empty)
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
fn inventory_keeps_split_indexes_untouched_for_live_and_missing_checkouts() {
    let t = TempDir::new("hk-split-index");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let Some(main) = repo(&t.0) else { return };
    let live = t.0.join("live");
    let gone = t.0.join("gone");
    for path in [&live, &gone] {
        run(
            &main,
            &["worktree", "add", "-q", "-b", path.file_name().unwrap().to_str().unwrap(), path.to_str().unwrap()],
        );
    }
    let check = || {
        let before = snapshot_files(&t.0);
        let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
        for name in ["live", "gone"] {
            let worktree = by_name(&found, name);
            assert!(worktree.error.as_deref().is_some_and(|error| error.contains("split index")), "{worktree:?}");
            assert!(worktree.history_error.is_none());
            assert!(worktree.merged);
        }
        assert_eq!(snapshot_files(&t.0), before);
        found
    };
    run(&main, &["config", "core.splitIndex", "true"]);
    check();
    run(&main, &["config", "--unset", "core.splitIndex"]);
    for path in [&live, &gone] {
        run(path, &["update-index", "--split-index"]);
    }
    let files = snapshot_files(&t.0);
    let shared_indexes: Vec<_> =
        files.keys().filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("sharedindex.")).collect();
    assert_eq!(shared_indexes.len(), 2);
    for path in shared_indexes {
        // Git can refresh a shared index's mtime on read, without changing its bytes.
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10_000_000)),
            )
            .unwrap();
    }
    std::fs::remove_dir_all(&gone).unwrap();
    assert!(by_name(&check(), "gone").gone);
}
