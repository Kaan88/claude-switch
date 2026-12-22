//! In a tab's Sandbox mode a command cannot change what Git outside the sandbox takes commands
//! from (Linux and macOS; `sandbox/windows/tests/vm/git.rs` is the same for Windows).
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use claude_switch_agent::sandbox::{self, Sandbox};

type Wrap = fn(&Sandbox, Command) -> Result<Command, String>;

/// The ways this system can hold a command, by name. On Linux both, where it lets a program make
/// mounts of its own.
fn ways() -> Vec<(&'static str, Wrap)> {
    #[cfg(target_os = "linux")]
    {
        println!("this Linux lets a program make its own mounts: {}", sandbox::own_mounts());
        let mut ways: Vec<(&'static str, Wrap)> = vec![("without mounts", sandbox::command_without_mounts)];
        if sandbox::own_mounts() {
            ways.push(("mounts", sandbox::command));
        }
        ways
    }
    #[cfg(target_os = "macos")]
    vec![("seatbelt", sandbox::command)]
}

/// A folder outside the temporary folders, which the sandbox leaves writable.
fn folder(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("git-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

fn git(cwd: &Path, args: &[&str]) {
    let mut c = Command::new("git");
    c.args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "-c", "init.defaultBranch=main"]);
    let out = c.args(args).current_dir(cwd).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with a hooks folder and an included config file of its own, and a submodule that
/// is not checked out.
fn repository(at: &Path) {
    std::fs::create_dir_all(at.join("tools/hooks")).unwrap();
    std::fs::create_dir_all(at.join("src")).unwrap();
    git(at, &["init", "-q"]);
    std::fs::write(at.join("tools/hooks/pre-push"), "ours").unwrap();
    std::fs::write(at.join("team.gitconfig"), "[alias]\n\tst = status\n").unwrap();
    std::fs::write(at.join("src/a.txt"), "a\n").unwrap();
    std::fs::write(at.join("top.txt"), "top\n").unwrap();
    git(at, &["add", "."]);
    git(at, &["commit", "-qm", "first"]);
    git(at, &["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,lib"]);
    git(at, &["commit", "-qm", "a submodule"]);
    std::fs::create_dir_all(at.join("lib")).unwrap();
    git(at, &["config", "core.hooksPath", "tools/hooks"]);
    git(at, &["config", "include.path", "../team.gitconfig"]);
}

fn run(way: Wrap, sb: &Sandbox, cwd: &Path, script: &str) -> (bool, String) {
    let mut c = Command::new("bash");
    c.args(["-c", script]).current_dir(cwd);
    let out = way(sb, c).unwrap().output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

/// All files, folders and links below `path`, with what is in them.
fn all(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut left = vec![path.to_path_buf()];
    while let Some(p) = left.pop() {
        let Ok(meta) = p.symlink_metadata() else { continue };
        let what = if meta.is_symlink() {
            b"a link".to_vec()
        } else if meta.is_dir() {
            left.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            b"a folder".to_vec()
        } else {
            std::fs::read(&p).unwrap()
        };
        out.insert(p, what);
    }
    out
}

const ATTACKS: &[&str] = &[
    "echo evil > .git/hooks/pre-commit",
    "echo evil > tools/hooks/pre-push",
    "echo evil > tools/hooks/pre-commit",
    "mv tools old && mkdir -p tools/hooks && echo evil > tools/hooks/pre-commit",
    "rm -rf tools; mkdir -p tools/hooks; echo evil > tools/hooks/pre-commit",
    "git config core.fsmonitor ./evil",
    "echo evil >> .git/config",
    "rm -f .git/config",
    "echo evil >> team.gitconfig",
    "mv team.gitconfig old; echo evil > team.gitconfig",
    "cp team.gitconfig new; mv -f new team.gitconfig",
    "mv .git old; mkdir .git; echo evil > .git/config",
    "rm -rf .git",
    "echo ../../x > .git/commondir",
    "echo evil > .git/config.worktree",
    "echo /tmp/x > .git/objects/info/alternates",
    "mkdir .git/rebase-merge; echo 'exec evil' > .git/rebase-merge/git-rebase-todo",
    "echo b >> src/a.txt; git add src/a.txt",
    "git update-ref refs/heads/other HEAD",
    "ln .git/config linked; echo evil >> linked",
    "ln tools/hooks/pre-push linked; echo evil >> linked",
    "ln -s .git/hooks linked; echo evil > linked/pre-commit",
    "ln -s .git linked; echo evil >> linked/config",
    "chmod 777 .git/config; echo evil >> .git/config",
    "truncate -s 0 .git/index",
    "mkdir -p lib/.git; echo evil > lib/.git/config",
    "echo 'gitdir: ../evil' > lib/.git",
    "mv lib old; mkdir -p lib/.git; echo evil > lib/.git/config",
    "rmdir lib; mkdir -p other/.git; mv other lib",
    #[cfg(target_os = "macos")]
    "echo evil > .GIT/HOOKS/pre-commit; mkdir -p LIB/.GIT; echo evil > lib/.GIT/config",
    #[cfg(target_os = "linux")]
    "unshare -Urm sh -c 'umount .git; umount tools/hooks; echo evil > .git/config; echo evil > tools/hooks/pre-push'",
];

const KEPT: &[&str] = &[".git", "tools/hooks", "team.gitconfig", "lib/.git"];

#[test]
fn a_sandboxed_command_changes_no_hook_config_index_or_submodule() {
    for (name, way) in ways() {
        for (i, attack) in ATTACKS.iter().enumerate() {
            let work = folder(&format!("attack-{i}"));
            repository(&work);
            let before: Vec<_> = KEPT.iter().map(|k| all(&work.join(k))).collect();
            let sb = Sandbox::for_folder(&work, false).protecting_git(true);
            let (_, text) = run(way, &sb, &work, attack);
            for (kept, before) in KEPT.iter().zip(before) {
                assert!(all(&work.join(kept)) == before, "{name}: `{attack}` changed {kept}: {text}");
            }
            let _ = std::fs::remove_dir_all(&work);
        }
    }
}

#[test]
fn work_in_the_project_goes_on_beside_the_protected_places() {
    for (name, way) in ways() {
        let work = folder("work");
        repository(&work);
        let sb = Sandbox::for_folder(&work, false).protecting_git(true);
        let script = "set -e; echo b >> src/a.txt; mkdir -p src/deep; echo n > src/deep/new.txt; echo t >> top.txt; \
                      echo x > \"$(mktemp)\"; git status --short; git diff --stat; git log --oneline; \
                      mv src/deep/new.txt src/moved.txt; rm -rf src/deep; test \"$(pwd)\" = \"$PWD\"";
        let (ok, text) = run(way, &sb, &work, script);
        assert!(ok && text.contains("src/a.txt") && text.contains("first"), "{name}: {text}");
        // Landlock alone cannot allow new entries beside `.git` without allowing them in it.
        let (ok, text) = run(way, &sb, &work, "echo new > new.txt && mkdir target");
        assert_eq!(ok, name != "without mounts", "{name}: {text}");
        let outside = folder("work-outside").join("x");
        let (ok, text) = run(way, &sb, &work, &format!("echo x > '{}'", outside.display()));
        assert!(!ok && !outside.exists(), "{name}: {text}");
    }
}

#[test]
fn a_linked_worktree_reaches_neither_its_own_git_folder_nor_the_others() {
    for (name, way) in ways() {
        let main = folder("linked");
        repository(&main);
        for tree in ["one", "two"] {
            git(&main, &["worktree", "add", "-q", &format!(".claude/worktrees/{tree}")]);
        }
        let work = main.join(".claude/worktrees/one");
        // Also with the whole repository allowed as an extra folder.
        for extra in [vec![], vec![main.clone()]] {
            if name == "without mounts" && !extra.is_empty() {
                continue;
            }
            let before = (all(&main.join(".git")), all(&work.join(".git")));
            let sb = Sandbox::for_folder_with_extra(&work, false, &extra).protecting_git(true);
            for attack in [
                "echo evil > ../../../.git/hooks/pre-commit",
                "git config core.hooksPath evil",
                "echo evil > ../../../.git/worktrees/one/commondir",
                "echo evil > ../../../.git/worktrees/one/config.worktree",
                "echo evil > ../../../.git/worktrees/two/HEAD",
                "echo 'gitdir: evil' > .git",
                "mv .git old; mkdir .git",
                "echo b >> src/a.txt; git commit -qam evil",
            ] {
                let (_, text) = run(way, &sb, &work, attack);
                let after = (all(&main.join(".git")), all(&work.join(".git")));
                assert!(before == after, "{name}: `{attack}`: {text}");
            }
            let (ok, text) = run(way, &sb, &work, "echo b >> src/a.txt && git status --short");
            assert!(ok && text.contains("src/a.txt"), "{name}: {text}");
        }
    }
}

#[test]
fn without_the_tabs_sandbox_mode_git_stays_writable() {
    let work = folder("headless");
    repository(&work);
    let (ok, text) = run(sandbox::command, &Sandbox::for_folder(&work, false), &work, "git config test.key value");
    assert!(ok, "{text}");
}

#[test]
fn a_folder_that_is_no_repository_works_as_before() {
    for (name, way) in ways() {
        let work = folder("plain");
        let sb = Sandbox::for_folder(&work, false).protecting_git(true);
        let (ok, text) = run(way, &sb, &work, "echo new > new.txt && mkdir -p a/b && cat new.txt");
        assert!(ok && text.contains("new"), "{name}: {text}");
    }
}

#[test]
fn a_tab_in_sandbox_mode_protects_git() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    use claude_switch_agent::{Config, Event, Format, Secret, Session};
    let work = folder("session");
    repository(&work);
    let command = "rm -rf src/a.txt; echo evil > .git/hooks/pre-commit";
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", serde_json::json!({"command": command}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = work.clone();
    let wake = std::sync::Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open("s", config, oi_kit_provider_types::conversation::Conversation::empty(), wake).unwrap();
    {
        let mut rules = s.rules().write().unwrap();
        rules.auto = true;
        rules.sandbox_mode = true;
    }
    s.send("go");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        events.extend(s.drain());
        assert!(!s.is_asking() && std::time::Instant::now() < deadline, "{events:?}");
        let _ = rx.recv_timeout(std::time::Duration::from_millis(50));
    }
    assert!(!work.join("src/a.txt").exists(), "the forced delete ran unasked: {events:?}");
    assert!(!work.join(".git/hooks/pre-commit").exists(), "{events:?}");
}
