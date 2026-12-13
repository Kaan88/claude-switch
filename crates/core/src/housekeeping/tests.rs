//! Every test works in a temporary folder of its own: repositories, worktrees and build output
//! are made there, never looked for elsewhere on this machine.

use super::*;
use crate::delete::FolderBin;
use crate::util::testing::{TempDir, config_with, put};

const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n# For information about cache directory tags see https://bford.info/cachedir/\n";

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
fn repo(root: &Path) -> PathBuf {
    let main = root.join("repo");
    std::fs::create_dir_all(&main).unwrap();
    run(&main, &["init", "-q", "-b", "main"]);
    put(&main.join(".gitignore"), "target/\n");
    run(&main, &["add", "."]);
    run(&main, &["commit", "-q", "-m", "first"]);
    canonical(&main).unwrap()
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

#[test]
fn worktrees_are_listed_with_the_work_in_them() {
    let t = TempDir::new("hk-worktrees");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = repo(&t.0);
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
    let found = scan(&places, &roots, &config, &HashSet::new());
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
fn only_a_clean_worktree_is_removed_and_its_ignored_build_output_goes_with_it() {
    let t = TempDir::new("hk-remove-wt");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = repo(&t.0);
    for name in ["clean", "dirty", "gone"] {
        run(&main, &["worktree", "add", "-q", t.0.join(name).to_str().unwrap(), "-b", name]);
    }
    let detached = t.0.join("gone-detached");
    run(&main, &["worktree", "add", "-q", "--detach", detached.to_str().unwrap()]);
    run(&detached, &["commit", "--allow-empty", "-q", "-m", "local only"]);
    std::fs::remove_dir_all(&detached).unwrap();
    cargo_output(&t.0.join("clean").join("target"));
    put(&t.0.join("dirty").join("x.txt"), "work");
    std::fs::remove_dir_all(t.0.join("gone")).unwrap();
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());

    assert_eq!(remove_worktree(by_name(&found, "clean"), || Ok(Vec::new())), Ok(()));
    assert!(!t.0.join("clean").exists(), "removed with its ignored target folder");
    assert_eq!(remove_worktree(by_name(&found, "gone"), || Ok(Vec::new())), Ok(()));
    let detached = by_name(&found, "gone-detached");
    assert!(detached.gone);
    assert!(remove_worktree(detached, || Ok(Vec::new())).is_err());
    let dirty = by_name(&found, "dirty");
    assert_eq!(remove_worktree(dirty, || Ok(Vec::new())), Err("1 uncommitted change".into()));
    assert!(t.0.join("dirty").join("x.txt").is_file(), "work is never removed");
    let listed = run(&main, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains("branch refs/heads/clean") && !listed.contains("branch refs/heads/gone"), "{listed}");
    assert!(listed.contains("gone-detached") && listed.contains("dirty"), "{listed}");

    // Clean when listed, then work appeared: read again before removing.
    run(&main, &["worktree", "add", "-q", t.0.join("later").to_str().unwrap(), "-b", "later"]);
    let found = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    let later = by_name(&found, "later").clone();
    assert_eq!(later.kept(), None);
    put(&t.0.join("later").join("new.txt"), "work");
    assert_eq!(remove_worktree(&later, || Ok(Vec::new())), Err("1 uncommitted change".into()));
    assert_eq!(
        remove_worktree(&later, || Ok(vec![t.0.join("later")])),
        Err("A running session or an open tab works in it".into())
    );
    assert!(t.0.join("later").join("new.txt").is_file());
}

#[test]
fn folders_that_were_worktrees_are_found_beside_them_and_by_their_sessions() {
    let t = TempDir::new("hk-loose");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = repo(&t.0);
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
    let bin = FolderBin::new(t.0.join("bin"), t.0.clone());
    assert!(remove_loose(l, || Ok(vec![beside.join("src")]), &bin).is_err());
    assert!(l.error.is_some());
    assert!(remove_loose(l, || Ok(Vec::new()), &bin).is_err());
    assert!(beside.join("src").join("lib.rs").is_file());
    std::fs::remove_file(claude.join(".gitignore")).unwrap();
    let empty = scan(&places(&[&main]), &roots, &config, &HashSet::new());
    let empty = empty.loose.iter().find(|l| l.path == claude).unwrap();
    assert_eq!(remove_loose(empty, || Ok(Vec::new()), &bin), Ok(()));
    let moved: Vec<String> = bin.moved().iter().map(|p| key(p)).collect();
    assert_eq!(moved, vec![key(&claude)], "to the Recycle Bin, not deleted");
    assert!(
        remove_loose(
            &Loose { path: kept.clone(), repo: None, size: 0, busy: false, error: None },
            || Ok(Vec::new()),
            &bin
        )
        .is_err()
    );
    assert!(kept.is_dir(), "a registered worktree is never taken as a left-over folder");
}

#[test]
fn build_output_is_found_in_named_folders_projects_and_cargo_configs() {
    let t = TempDir::new("hk-builds");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let named = t.0.join("cargo-build");
    cargo_output(&named.join("tiles"));
    cargo_output(&named.join("notes").join("target"));
    std::fs::create_dir_all(named.join("empty")).unwrap();
    // Another tool's cache tag is not cargo's.
    put(
        &named.join("other").join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n# made by another tool\n",
    );
    let single = t.0.join("cargo-target");
    cargo_output(&single);
    let project = t.0.join("project");
    cargo_output(&project.join("target"));
    let elsewhere = t.0.join("shared-target");
    cargo_output(&elsewhere);
    put(&t.0.join("configured").join(".cargo").join("config.toml"), "[build]\ntarget-dir = \"../shared-target\"\n");
    let home = t.0.join("home");
    let from_env = t.0.join("env-target");
    cargo_output(&from_env);
    let places = Places {
        folders: vec![project.clone(), t.0.join("configured")],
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
        t.0.join("configured").join("../shared-target"),
        from_env.clone(),
    ]
    .iter()
    .map(|p| key(p).into())
    .collect();
    want.sort();
    assert_eq!(paths, want);
    assert!(found.builds.iter().all(|b| b.size >= 5000));
    let ours = found.builds.iter().find(|b| key(&b.path) == key(&project.join("target"))).unwrap();
    assert!(ours.busy, "a session works in its project");
    assert!(remove_build(ours, || Ok(vec![project.join("src")])).is_err());
    assert!(project.join("target").is_dir());
    assert_eq!(found.drives.len(), 1, "one drive here: {:?}", found.drives);
    assert!(found.drives[0].total >= found.drives[0].free && found.drives[0].total > 0);
    let tiles = found.builds.iter().find(|b| key(&b.path) == key(&named.join("tiles"))).unwrap();
    assert_eq!(remove_build(tiles, || Ok(Vec::new())), Ok(()));
    assert!(!named.join("tiles").exists() && named.join("empty").is_dir(), "only the output goes");
    assert!(remove_build(tiles, || Ok(Vec::new())).is_err(), "it is no longer cargo's");
}

#[test]
fn handover_notes_of_gone_sessions_are_listed_and_removed_but_never_an_unopened_one() {
    let t = TempDir::new("hk-notes");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let here = "11111111-0000-4000-8000-000000000001";
    let gone = "22222222-0000-4000-8000-000000000002";
    let waiting = "33333333-0000-4000-8000-000000000003";
    put(&config.accounts[0].cli_dir.join("projects").join("-repo").join(format!("{here}.jsonl")), "{}\n");
    crate::compact::save(&roots, here, "kept").unwrap();
    let note = crate::compact::save(&roots, gone, "left").unwrap();
    crate::compact::save_unopened(&roots, waiting, "waits").unwrap();
    let found = scan(&Places::default(), &roots, &config, &HashSet::new());
    assert!(found.present.contains(here), "a transcript on disk counts");
    assert_eq!(found.notes.iter().map(|n| n.session.as_str()).collect::<Vec<_>>(), vec![gone]);
    assert_eq!(found.notes[0].size, 4);
    let known: HashSet<String> = [gone.to_uppercase()].into();
    assert!(scan(&Places::default(), &roots, &config, &known).notes.is_empty(), "a session the window lists");
    let listed = &found.notes[0];
    assert!(crate::compact::remove_left_note(&roots, listed, &|id| id == gone).is_err(), "it is back");
    put(&note, "the user added more work");
    assert!(crate::compact::remove_left_note(&roots, listed, &|_| false).is_err());
    assert!(note.is_file());
    let refreshed = scan(&Places::default(), &roots, &config, &HashSet::new());
    assert_eq!(
        crate::compact::remove_left_note(&roots, &refreshed.notes[0], &|_| false).map_err(|e| e.to_string()),
        Ok(())
    );
    assert!(!note.exists());
    let unopened = crate::compact::unopened(&roots).unwrap();
    let still_waiting = crate::compact::LeftNote { path: unopened[0].1.clone(), ..listed.clone() };
    assert!(crate::compact::remove_left_note(&roots, &still_waiting, &|_| false).is_err());
    assert!(unopened[0].1.is_file());
}

#[test]
fn marks_of_sessions_whose_transcripts_are_gone_are_listed_and_forgotten() {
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
    assert_eq!(marks.forget_stale(&["b-gone".into()], &present), 0, "its transcript came back");
    std::fs::remove_file(t.0.join("gone.jsonl")).unwrap();
    assert_eq!(marks.forget_stale(&["b-gone".into(), "a-here".into()], &present), 1);
    assert_eq!(marks.session_count(), 4);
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
        error: None,
    };
    assert_eq!(w.kept().as_deref(), Some("Locked in git"));
}

#[test]
fn worktree_with_ignored_files_is_kept_unless_only_cargo_target() {
    let t = TempDir::new("hk-ignored");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = repo(&t.0);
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
    assert_eq!(remove_worktree(env_wt, || Ok(Vec::new())), Err("1 ignored file".into()));
    assert!(with_env.join(".env").is_file(), "ignored .env must not be deleted");

    let plain_wt = by_name(&found, "with-plain-target");
    assert_eq!(plain_wt.ignored, 1);
    assert!(remove_worktree(plain_wt, || Ok(Vec::new())).is_err(), "non-cargo target/ must not be deleted");
    assert!(with_plain_target.join("target").join("data.txt").is_file());
    assert!(remove_worktree(by_name(&found, "with-untracked"), || Ok(Vec::new())).is_err());
    assert!(with_untracked.join("draft.txt").is_file());
    assert!(remove_worktree(by_name(&found, "with-extra-target-file"), || Ok(Vec::new())).is_err());
    assert!(with_extra_target_file.join("target").join("notes.txt").is_file());

    let cargo_wt = by_name(&found, "with-cargo");
    assert_eq!(cargo_wt.ignored, 0);
    assert_eq!(cargo_wt.kept(), None);
    assert_eq!(remove_worktree(cargo_wt, || Ok(Vec::new())), Ok(()));
    assert!(!with_cargo.exists());
}

fn make_dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().expect("mklink /J");
        assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("symlink");
    }
}

#[test]
fn build_output_refuses_links_and_walker_never_follows_them() {
    let t = TempDir::new("hk-links");
    let base = canonical(&t.0).unwrap();
    let outside = base.join("outside-precious");
    put(&outside.join("keep.txt"), "precious");

    // 1. A build path that goes through a link is refused.
    let real_parent = base.join("real-parent");
    cargo_output(&real_parent.join("target"));
    let link_parent = base.join("link-parent");
    make_dir_link(&link_parent, &real_parent);
    let through_link = Build {
        path: link_parent.join("target"),
        projects: Vec::new(),
        error: None,
        size: 0,
        drive: drive_of(&link_parent),
        busy: false,
    };
    assert!(remove_build(&through_link, || Ok(Vec::new())).is_err());
    assert!(real_parent.join("target").join("CACHEDIR.TAG").is_file());
    let via_parent = Build { path: link_parent.join("..").join("real-parent").join("target"), ..through_link };
    assert!(remove_build(&via_parent, || Ok(Vec::new())).is_err());

    // 2. A real build folder containing a link to `outside`: removes the link, never `outside`.
    let real_build = base.join("real-target");
    cargo_output(&real_build);
    make_dir_link(&real_build.join("escape"), &outside);
    let b = Build {
        path: real_build.clone(),
        projects: Vec::new(),
        error: None,
        size: 0,
        drive: drive_of(&real_build),
        busy: false,
    };
    assert_eq!(remove_build(&b, || Ok(Vec::new())), Ok(()));
    assert!(!real_build.exists());
    assert!(outside.join("keep.txt").is_file(), "link target must never be deleted");
}

#[test]
fn loose_folder_requires_git_confirmation_and_never_uses_permanent_delete() {
    let t = TempDir::new("hk-loose-safe");
    let base = canonical(&t.0).unwrap();
    let bin = FolderBin::new(base.join("bin"), base.clone());

    // 1. Main repo is not a valid git repo -> git worktree list fails -> keep.
    let fake_repo = base.join("fake-repo");
    std::fs::create_dir_all(fake_repo.join(".git")).unwrap();
    let loose = base.join("orphan");
    put(
        &loose.join(".git"),
        &format!("gitdir: {}\n", fake_repo.join(".git").join("worktrees").join("orphan").display()),
    );
    let l = Loose { path: loose.clone(), repo: Some(fake_repo.clone()), size: 0, busy: false, error: None };
    assert!(remove_loose(&l, || Ok(Vec::new()), &bin).is_err(), "git error must keep");
    assert!(loose.is_dir());

    // 2. On Windows, a path too long for the Recycle Bin is kept rather than deleted for good.
    #[cfg(windows)]
    {
        let main = repo(&base);
        let base_len = base.to_string_lossy().encode_utf16().count();
        let wt = base.join("a".repeat(crate::delete::TOO_LONG.saturating_sub(base_len).max(1)));
        put(&wt.join(".git"), &format!("gitdir: {}\n", main.join(".git/worktrees/long-wt").display()));
        let l = Loose { path: wt.clone(), repo: Some(main), size: 0, busy: false, error: None };
        let err = remove_loose(&l, || Ok(Vec::new()), &bin).unwrap_err();
        assert!(err.contains("Recycle Bin"), "{err}");
        assert!(wt.is_dir());
    }
}

#[test]
fn repository_with_sessions_only_in_linked_worktrees_is_found() {
    let t = TempDir::new("hk-linked-only");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let main = repo(&t.0);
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

    assert!(transcript_ids(&config).is_err());
    let found = scan(&Places::default(), &roots, &config, &HashSet::new());
    assert!(!found.transcripts_complete);
    assert!(found.notes.is_empty(), "must not list notes when an account could not be read");
    assert!(!found.problems.is_empty());
}
