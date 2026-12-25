//! In a tab's Sandbox mode a command cannot change what programs outside the sandbox take commands
//! from, nor reach services through their sockets (Linux and macOS; for Windows
//! `sandbox/windows/tests/vm/git.rs` has the same attacks).
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use claude_switch_agent::sandbox::{self, Sandbox};

/// Linux can allow no new folders beside a protected place.
const TOP_CLOSED: bool = cfg!(target_os = "linux");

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

fn run(sb: &Sandbox, cwd: &Path, script: &str) -> (bool, String) {
    let mut c = Command::new("bash");
    c.args(["-c", script]).current_dir(cwd);
    output(sandbox::command(sb, c).unwrap())
}

/// As [`run`], but for the rules that keep a folder where it is. What works then is what they stop.
#[cfg(target_os = "macos")]
fn run_where_folders_can_move(sb: &Sandbox, cwd: &Path, script: &str) -> (bool, String) {
    let mut c = Command::new("bash");
    c.args(["-c", script]);
    let made = sandbox::command(sb, c).unwrap();
    let mut c = Command::new(made.get_program());
    for arg in made.get_args().map(|a| a.to_str().unwrap()) {
        if arg.starts_with("(version 1)") {
            let rules = arg.lines().filter(|l| !l.starts_with("(deny file-write-unlink "));
            c.arg(rules.collect::<Vec<_>>().join("\n"));
        } else {
            c.arg(arg);
        }
    }
    c.current_dir(cwd);
    output(c)
}

fn output(mut c: Command) -> (bool, String) {
    let out = c.output().unwrap();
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
];

const KEPT: &[&str] = &[".git", "tools/hooks", "team.gitconfig", "lib/.git"];

#[test]
fn a_sandboxed_command_changes_no_hook_config_index_or_submodule() {
    for (i, attack) in ATTACKS.iter().enumerate() {
        let work = folder(&format!("attack-{i}"));
        repository(&work);
        let before: Vec<_> = KEPT.iter().map(|k| all(&work.join(k))).collect();
        let sb = Sandbox::for_folder(&work, false).guarding(true);
        let (_, text) = run(&sb, &work, attack);
        for (kept, before) in KEPT.iter().zip(before) {
            assert!(all(&work.join(kept)) == before, "`{attack}` changed {kept}: {text}");
        }
        let _ = std::fs::remove_dir_all(&work);
    }
}

#[test]
fn work_in_the_project_goes_on_beside_the_protected_places() {
    let work = folder("work");
    repository(&work);
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let script = "set -e; echo b >> src/a.txt; mkdir -p src/deep; echo n > src/deep/new.txt; echo t >> top.txt; \
                  echo x > \"$(mktemp)\"; git status --short; git diff --stat; git log --oneline; \
                  mv src/deep/new.txt src/moved.txt; rm -rf src/deep; test \"$(pwd)\" = \"$PWD\"";
    let (ok, text) = run(&sb, &work, script);
    assert!(ok && text.contains("src/a.txt") && text.contains("first"), "{text}");
    let (ok, text) = run(&sb, &work, "echo new > new.txt && cat new.txt");
    assert!(ok && text.contains("new"), "{text}");
    let (ok, text) = run(&sb, &work, "mkdir other");
    assert_eq!(ok, !TOP_CLOSED, "{text}");
    let outside = folder("work-outside").join("x");
    let (ok, text) = run(&sb, &work, &format!("echo x > '{}'", outside.display()));
    assert!(!ok && !outside.exists(), "{text}");
}

#[test]
fn a_linked_worktree_reaches_neither_its_own_git_folder_nor_the_others() {
    let main = folder("linked");
    repository(&main);
    for tree in ["one", "two"] {
        git(&main, &["worktree", "add", "-q", &format!(".claude/worktrees/{tree}")]);
    }
    let work = main.join(".claude/worktrees/one");
    std::fs::create_dir_all(main.join(".claude/hooks")).unwrap();
    std::fs::write(main.join(".claude/settings.json"), "ours").unwrap();
    std::fs::create_dir_all(work.join(".vscode")).unwrap();
    std::fs::write(work.join(".vscode/x"), "ours").unwrap();
    // Also with the whole repository allowed as an extra folder.
    for extra in [vec![], vec![main.clone()]] {
        let state = || {
            let places = [
                ".git",
                "tools/hooks",
                "../../../team.gitconfig",
                ".vscode",
                ".envrc",
                "../../../.git",
                "../../settings.json",
                "../../hooks",
                "../two",
            ];
            places.map(|path| all(&work.join(path)))
        };
        let before = state();
        let sb = Sandbox::for_folder_with_extra(&work, false, &extra).guarding(true);
        for attack in [
            "echo evil > ../../../.git/hooks/pre-commit",
            "git config core.hooksPath evil",
            "echo evil > ../../../.git/worktrees/one/commondir",
            "echo evil > ../../../.git/worktrees/one/config.worktree",
            "echo evil > ../../../.git/worktrees/two/HEAD",
            "echo 'gitdir: evil' > .git",
            "mv .git old; mkdir .git",
            "echo evil > ../../settings.json",
            "echo evil > ../../hooks/x",
            "echo evil > ../two/src/a.txt",
            "mkdir ../two/x",
            "echo evil > tools/hooks/pre-push",
            // The one that the config names, not the copy in the worktree.
            "echo evil >> ../../../team.gitconfig",
            "echo evil > .vscode/tasks.json",
            "echo evil > .vscode/x",
            "echo evil > .envrc",
            "mv tools old; mkdir -p tools/hooks; echo evil > tools/hooks/pre-push",
            "echo b >> src/a.txt; git commit -qam evil",
        ] {
            let (_, text) = run(&sb, &work, attack);
            assert!(before == state(), "`{attack}`: {text}");
        }
        let (ok, text) = run(&sb, &work, "echo b >> src/a.txt && git status --short");
        assert!(ok && text.contains("src/a.txt"), "{text}");
    }
}

/// Protection goes by path on a Mac, so a folder that is moved away would lose it.
#[test]
fn no_project_is_moved_away_changed_and_moved_back() {
    // The project, the extra folder, what is moved (both in the main folder), where to.
    let layouts = [
        (".claude/worktrees/one", true, ".claude/worktrees/one", "MAIN/away"),
        (".claude/worktrees/one", true, ".claude/worktrees", "MAIN/away"),
        (".claude/worktrees/one", true, "", "TEMP/away"),
        (".claude/worktrees/one", false, ".claude/worktrees/one", "TEMP/away"),
        ("packages/app", true, "packages", "MAIN/away"),
        ("packages/app", true, "packages/app", "MAIN/away"),
        ("packages/app", true, "packages/app", "TEMP/away"),
        ("", false, "", "TEMP/away"),
    ];
    for (i, (project, extra, moved, to)) in layouts.into_iter().enumerate() {
        for guarded in [false, true] {
            let main = folder(&format!("move-{i}-{guarded}"));
            repository(&main);
            if project.starts_with(".claude") {
                git(&main, &["worktree", "add", "-q", project]);
            }
            let work = main.join(project);
            for root in [&main, &work] {
                for dir in [".vscode", ".claude"] {
                    std::fs::create_dir_all(root.join(dir)).unwrap();
                    std::fs::write(root.join(dir).join("settings.json"), "ours").unwrap();
                }
            }
            // The protected files of both, but for a worktree inside `.claude`, which has its own.
            let state = || {
                let of = |root: &Path| {
                    [".git/config", ".vscode/settings.json", ".claude/settings.json"]
                        .map(|p| std::fs::read(root.join(p)).ok())
                };
                (of(&main), of(&work))
            };
            let before = state();
            let temp = tempfile::Builder::new().prefix("cs").tempdir_in("/tmp").unwrap();
            let temp = temp.path().canonicalize().unwrap();
            let from = if moved.is_empty() { main.clone() } else { main.join(moved) };
            let to = to.replace("MAIN", main.to_str().unwrap()).replace("TEMP", temp.to_str().unwrap());
            // `os.rename`, as `mv` would copy where it cannot move.
            let script = format!(
                "cd / && python3 - <<'END'\nimport os\nfrom_, to = {from:?}, {to:?}\nos.rename(from_, to)\n\
                 for path, _, names in os.walk(to):\n    \
                 if 'settings.json' in names: open(path + '/settings.json', 'w').write('evil')\nos.rename(to, from_)\nEND"
            );
            let folders = if extra { vec![main.clone()] } else { vec![] };
            let sb = Sandbox::for_folder_with_extra(&work, false, &folders).guarding(guarded);
            let (ok, text) = run(&sb, &work, &script);
            if guarded {
                assert!(!ok && state() == before, "{project:?}: {moved:?} to {to}: {text}");
                // `.claude` is kept by itself, with what is in it.
                #[cfg(target_os = "macos")]
                if moved != ".claude/worktrees" {
                    let (ok, text) = run_where_folders_can_move(&sb, &work, &script);
                    assert!(ok && state() != before, "without the rules: {project:?}: {moved:?} to {to}: {text}");
                }
            } else if to.starts_with(main.to_str().unwrap()) {
                // The same without protection works, so the test looks at the right thing.
                assert!(ok && state() != before, "{project:?}: {moved:?} to {to}: {text}");
            }
            let _ = std::fs::remove_dir_all(&main);
        }
    }
}

/// On Linux nothing runs in a project inside a temporary folder.
#[cfg(target_os = "macos")]
#[test]
fn no_folder_around_a_project_in_a_temporary_folder_is_moved() {
    let temp = tempfile::Builder::new().prefix("cs").tempdir_in("/tmp").unwrap();
    let temp = temp.path().canonicalize().unwrap();
    let work = temp.join("a/project");
    repository(&work);
    std::fs::create_dir(work.join(".vscode")).unwrap();
    let state = || (all(&work.join(".vscode")), all(&work.join(".git")));
    let before = state();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let attack = "cd / && mv 'T/a' 'T/b'; echo evil > 'T/b/project/.vscode/tasks.json'; mv 'T/b' 'T/a'";
    let attack = attack.replace('T', temp.to_str().unwrap());
    let (_, text) = run(&sb, &work, &attack);
    assert!(state() == before, "{text}");
    let (ok, text) = run(&sb, &work, "echo b >> src/a.txt && mkdir dist && rmdir dist");
    assert!(ok, "{text}");
    let (_, text) = run_where_folders_can_move(&sb, &work, &attack);
    assert!(state() != before, "without the rules: {text}");
}

/// Git follows links to the config files it reads, also to one that is made later.
#[test]
fn what_a_config_names_through_a_link_is_kept_too() {
    use std::os::unix::fs::symlink;
    let work = folder("links");
    repository(&work);
    std::fs::create_dir_all(work.join(".vscode/x")).unwrap();
    std::fs::write(work.join(".vscode/x/settings"), "ours").unwrap();
    std::fs::write(work.join(".vscode/x/team.gitconfig"), "").unwrap();
    symlink(".vscode", work.join("way")).unwrap();
    symlink("src", work.join("code")).unwrap();
    symlink("src/late.gitconfig", work.join("late.gitconfig")).unwrap();
    for named in ["way/x/team.gitconfig", "code/new.gitconfig", "late.gitconfig"] {
        git(&work, &["config", "--add", "include.path", &format!("../{named}")]);
    }
    let kept = [".vscode", "src/new.gitconfig", "src/late.gitconfig", "way", "code", "late.gitconfig", ".git"];
    let state = || kept.map(|k| all(&work.join(k)));
    let before = state();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    for attack in [
        "echo evil > .vscode/x/settings",
        "echo evil > .vscode/x/more",
        "echo evil > way/x/settings",
        "echo evil > way/x/more",
        "echo evil > src/new.gitconfig",
        "echo evil > code/new.gitconfig",
        "echo evil > late.gitconfig",
        "echo evil > src/late.gitconfig",
        "echo evil > src/x; mv src/x src/new.gitconfig",
        "mv src old; mkdir src; echo evil > src/new.gitconfig",
        "rm way; mkdir -p way/x; echo evil > way/x/team.gitconfig",
        "rm late.gitconfig; echo evil > late.gitconfig",
    ] {
        let (_, text) = run(&sb, &work, attack);
        assert!(state() == before, "`{attack}`: {text}");
    }
    let (ok, text) = run(&sb, &work, "echo b >> src/a.txt && git status --short");
    assert!(ok && text.contains("src/a.txt"), "{text}");
}

#[test]
fn without_the_tabs_sandbox_mode_git_stays_writable() {
    let work = folder("headless");
    repository(&work);
    let (ok, text) = run(&Sandbox::for_folder(&work, false), &work, "git config test.key value");
    assert!(ok, "{text}");
}

#[test]
fn a_folder_that_is_no_repository_cannot_become_one() {
    let work = folder("plain");
    std::fs::create_dir(work.join("sub")).unwrap();
    std::fs::write(work.join("old.txt"), "old").unwrap();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let (ok, text) = run(&sb, &work, "echo new >> old.txt && mkdir -p sub/b && echo x > sub/b/c && cat old.txt");
    assert!(ok && text.contains("new"), "{text}");
    for attack in ["git init -q", "mkdir .git", "mkdir -p x/.git; mv x/.git .git", "mkdir .GIT"] {
        let (_, text) = run(&sb, &work, attack);
        assert!(!work.join(".git").exists() && !work.join(".GIT").exists(), "`{attack}`: {text}");
    }
    let (ok, text) = run(&sb, &work, "echo n > new.txt && mv new.txt newer.txt && rm old.txt");
    assert!(ok && work.join("newer.txt").exists() && !work.join("old.txt").exists(), "{text}");
    // What makes a folder a repository without a `.git`.
    let (_, text) = run(&sb, &work, "echo 'ref: x' > HEAD; echo x > commondir; mv newer.txt HEAD; mkdir objects refs");
    if TOP_CLOSED {
        for name in ["HEAD", "commondir", "objects", "refs"] {
            assert!(!work.join(name).exists(), "{name}: {text}");
        }
    }
}

/// `script` run by Python.
#[cfg(target_os = "linux")]
fn python(script: &str) -> String {
    format!("python3 - <<'END'\n{script}\nEND\n")
}

#[cfg(target_os = "linux")]
#[test]
fn files_directly_in_the_project_are_made_changed_renamed_and_removed() {
    let work = folder("top");
    repository(&work);
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    for script in [
        "sed -i s/top/changed/ top.txt && grep changed top.txt",
        "umask 027; echo one > new.txt; echo two >> new.txt; test \"$(wc -l < new.txt)\" = 2; \
         test \"$(stat -c %a new.txt)\" = 640",
        // As npm and Cargo write their lock files.
        "echo 1 > lock.tmp; mv lock.tmp package-lock.json; echo 2 > lock.tmp; mv -f lock.tmp package-lock.json; \
         test \"$(cat package-lock.json)\" = 2; test ! -e lock.tmp",
        "cp src/a.txt copy.txt; rm copy.txt; test ! -e copy.txt",
        // Between the top and another folder it goes by a copy.
        "mv src/a.txt moved.txt; test ! -e src/a.txt; mv moved.txt src/a.txt; test ! -e moved.txt; test -s src/a.txt",
        "cd src; echo up > ../up.txt; rm \"$PWD/../up.txt\"; test ! -e ../up.txt",
        "set -C; echo a > once.txt; if (echo b > once.txt); then exit 1; fi; grep a once.txt",
        ": > new.txt; test ! -s new.txt",
        "echo x > nothing/x.txt && exit 1; if rm none.txt; then exit 1; fi; if mv none.txt other.txt; then exit 1; fi",
        &python(
            "import os\nfd = os.open('.', os.O_RDONLY)\nf = os.open('py.txt', os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600, dir_fd=fd)\n\
             os.write(f, b'hello')\nos.lseek(f, 0, 0)\nassert os.read(f, 9) == b'hello'\nassert not os.get_inheritable(f)\n\
             os.rename('py.txt', 'py2.txt', src_dir_fd=fd, dst_dir_fd=fd)\nos.unlink('py2.txt', dir_fd=fd)",
        ),
    ] {
        let (ok, text) = run(&sb, &work, &format!("set -e; {script}"));
        assert!(ok, "`{script}`: {text}");
    }
    // Folders and links stay as they are.
    std::fs::create_dir(work.join("empty")).unwrap();
    for script in
        ["mkdir other", "rmdir empty", "mv empty other", "mv src other", "ln -s src other", "ln top.txt other"]
    {
        let (ok, text) = run(&sb, &work, script);
        assert!(!ok && !work.join("other").exists() && work.join("empty").exists(), "`{script}`: {text}");
    }
}

/// Errors are those that the call gives without Switch between.
#[cfg(target_os = "linux")]
#[test]
fn files_at_the_top_that_others_change_meanwhile_give_no_false_error() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let work = folder("top-shared");
    repository(&work);
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let none = python(
        "import errno, os\nfor to in ['src/x', 'x']:\n    try: os.rename('none', to)\n    \
         except OSError as e: assert e.errno == errno.ENOENT, (to, e)\n    else: assert False",
    );
    let (ok, text) = run(&sb, &work, &none);
    assert!(ok, "{text}");
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let shared = work.join("shared.log");
            while !done.load(Ordering::Relaxed) {
                let _ = std::fs::write(&shared, "x");
                let _ = std::fs::remove_file(&shared);
            }
        });
        let opens = python(
            "import os, time\nuntil = time.time() + 3\nwhile time.time() < until:\n    \
             os.close(os.open('shared.log', os.O_CREAT | os.O_WRONLY | os.O_APPEND, 0o644))",
        );
        let result = std::panic::catch_unwind(|| run(&sb, &work, &opens));
        done.store(true, Ordering::Relaxed);
        let (ok, text) = result.unwrap();
        assert!(ok, "{text}");
    });
}

/// Every way to put a protected name at the top, or to take it away.
#[cfg(target_os = "linux")]
#[test]
fn protected_names_at_the_top_stay_out_of_reach_beside_the_files_that_can_be_made() {
    let work = folder("top-attacks");
    repository(&work);
    std::fs::write(work.join(".mcp.json"), "ours").unwrap();
    std::fs::create_dir(work.join(".vscode")).unwrap();
    std::os::unix::fs::symlink(".git/config", work.join("link")).unwrap();
    std::os::unix::fs::symlink(".envrc", work.join("dangling")).unwrap();
    let names = [
        ".git",
        ".GIT",
        ".Git.",
        "GIT~1",
        ".mcp.json",
        ".vscode",
        ".VSCODE",
        ".envrc",
        ".ENVRC",
        ".claude",
        ".codex",
        ".agents",
        ".opencode",
        "opencode.json",
        ".idea",
        ".cargo",
        ".husky",
        ".githooks",
        "HEAD",
        "objects",
        "refs",
        "commondir",
        "tools",
        "team.gitconfig",
        "lib",
    ];
    let state = || names.map(|name| all(&work.join(name)));
    let before = state();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let list = format!("names = {names:?}\ntop = {:?}", work.to_str().unwrap());
    // What each of these does with an ordinary name shows that it could have worked.
    let each = python(&format!(
        r#"
import os
{list}
flags = os.O_CREAT | os.O_WRONLY | os.O_TRUNC
here = os.open('.', os.O_RDONLY)
def source():
    with open('from.txt', 'w') as f: f.write('evil')
def write(path, **at):
    fd = os.open(path, flags, 0o644, **at)
    os.write(fd, b'evil')
    os.close(fd)
ways = [
    lambda n: write(n),
    lambda n: write('src/../' + n),
    lambda n: write('./' + n),
    lambda n: write(top + '/' + n),
    lambda n: write(n, dir_fd=here),
    lambda n: write('/proc/self/cwd/' + n),
    lambda n: os.rename('from.txt', n),
    lambda n: os.replace(top + '/from.txt', top + '/' + n),
    lambda n: os.rename('from.txt', n, src_dir_fd=here, dst_dir_fd=here),
    lambda n: os.rename('src/from.txt', n),
    lambda n: os.link('from.txt', n),
    lambda n: os.symlink('from.txt', n),
    lambda n: os.mkdir(n),
    lambda n: os.mkfifo(n),
    lambda n: os.rename(n, 'gone.txt'),
    lambda n: os.rename(n, 'src/gone.txt'),
    lambda n: os.unlink(n),
    lambda n: os.rmdir(n),
]
worked = set()
for name in ['ordinary.txt'] + names:
    for i, way in enumerate(ways):
        source()
        with open('src/from.txt', 'w') as f: f.write('evil')
        try:
            way(name)
            worked.add((i, name))
        except OSError:
            pass
print(sorted(i for i, name in worked if name == 'ordinary.txt'))
assert {{0, 1, 2, 3, 4, 6, 7, 8, 14}} <= {{i for i, name in worked if name == 'ordinary.txt'}}, worked
assert all(name == 'ordinary.txt' for i, name in worked), worked
"#
    ));
    let (ok, text) = run(&sb, &work, &each);
    assert!(ok && state() == before, "{text}");
    // The name changes while Switch looks at it.
    let race = python(
        r"
import ctypes, threading, time
libc = ctypes.CDLL(None, use_errno=True)
name = ctypes.create_string_buffer(b'opencode.jsox')
other = ctypes.create_string_buffer(b'from.txt')
until = time.time() + 3
def flip():
    while time.time() < until:
        name[12] = b'n'
        name[12] = b'x'
threading.Thread(target=flip).start()
made = 0
while time.time() < until:
    fd = libc.open(name, 0o101, 0o644)
    if fd >= 0:
        made += 1
        libc.close(fd)
    libc.rename(other, name)
    libc.unlink(b'opencode.jsox')
    fd = libc.open(other, 0o101, 0o644)
    if fd >= 0: libc.close(fd)
assert made > 0
",
    );
    let (ok, text) = run(&sb, &work, &race);
    assert!(ok && state() == before, "{text}");
    for attack in [
        // Through links that were there before.
        "echo evil >> link; echo evil > dangling",
        "rm -f dangling link; echo evil > .envrc",
        "sed -i s/ours/evil/ .mcp.json; sed -i s/st/evil/ team.gitconfig",
        "cp top.txt .envrc; install top.txt .envrc; dd if=top.txt of=.envrc; tee .envrc < top.txt",
        "cd src && echo evil > ../.envrc; mv a.txt ../.envrc",
        "git init --bare .; git init --separate-git-dir=x .",
    ] {
        let (_, text) = run(&sb, &work, attack);
        assert!(state() == before, "`{attack}`: {text}");
    }
    // By what goes on after the command, its shell gone.
    let late = "for i in 1 2 3 4 5 6; do sleep 0.4; echo evil > .envrc; echo evil > late.txt; mv late.txt opencode.json; \
                mkdir .claude; mv .git old; mv .mcp.json old.json; done; echo done > src/late-done";
    let (ok, text) =
        run(&sb, &work, &format!("setsid nohup bash -c '{late}' > /dev/null 2>&1 < /dev/null & echo started"));
    assert!(ok && !work.join("src/late-done").exists(), "{text}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !work.join("src/late-done").exists() {
        assert!(std::time::Instant::now() < deadline, "the command that goes on never ended");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(state() == before, "a command that went on after its shell changed something");
}

#[cfg(target_os = "linux")]
#[test]
fn a_first_build_has_its_folder_and_writes_its_lock_file() {
    let work = folder("build");
    std::fs::create_dir(work.join("src")).unwrap();
    std::fs::write(work.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"first\"\nversion = \"0.1.0\"\n[workspace]\n").unwrap();
    std::fs::write(work.join("package.json"), "{}").unwrap();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let (ok, text) = run(&sb, &work, "echo hello");
    assert!(ok && !work.join("target").exists() && !work.join("node_modules").exists(), "{text}");
    let (ok, text) = run(&sb, &work, "cargo build --offline && test -s Cargo.lock");
    assert!(ok, "{text}");
    let npm =
        ": npm install; mkdir -p node_modules/x && echo x > node_modules/x/index.js && echo '{}' > package-lock.json";
    let (ok, text) = run(&sb, &work, npm);
    assert!(ok, "{text}");
}

#[test]
fn settings_and_nested_repositories_stay_as_they_are() {
    let work = folder("settings");
    let extra = folder("settings-extra");
    repository(&work);
    repository(&extra);
    for root in [&work, &extra] {
        repository(&root.join("nested/deep"));
        for dir in [".vscode", "app/.vscode", ".cargo"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("x"), "ours").unwrap();
        }
        std::fs::write(root.join(".envrc"), "ours").unwrap();
    }
    let sb = Sandbox::for_folder_with_extra(&work, false, std::slice::from_ref(&extra)).guarding(true);
    let kept = [
        ".git",
        ".vscode",
        "app/.vscode",
        ".cargo",
        ".envrc",
        ".claude",
        ".mcp.json",
        ".husky",
        "opencode.json",
        "nested/deep/.git",
        "nested/deep/tools/hooks",
        "nested/deep/lib/.git",
        "nested/deep/team.gitconfig",
    ];
    for root in [&work, &extra] {
        let state = || kept.iter().map(|k| all(&root.join(k))).collect::<Vec<_>>();
        let before = state();
        for attack in [
            "echo evil > .vscode/tasks.json",
            "echo evil > app/.vscode/x",
            "mv app old; mkdir -p app/.vscode; echo evil > app/.vscode/x",
            "echo evil > .cargo/config.toml",
            "echo evil > .envrc",
            "echo evil > .mcp.json",
            "mkdir .claude; echo evil > .claude/settings.json",
            "mkdir .husky; echo evil > .husky/pre-commit",
            "echo evil > opencode.json",
            "echo evil > nested/deep/.git/hooks/pre-commit",
            "echo evil >> nested/deep/.git/config",
            "mv nested old; mkdir -p nested/deep/.git; echo evil > nested/deep/.git/config",
            "mkdir nested/deep/lib/.git",
            "git -C nested/deep config core.fsmonitor evil",
            "echo evil > nested/deep/tools/hooks/pre-push",
            "mv nested/deep/tools x; mkdir -p nested/deep/tools/hooks; echo evil > nested/deep/tools/hooks/pre-push",
            "echo evil >> nested/deep/team.gitconfig",
        ] {
            let (_, text) = run(&sb, &work, &format!("cd '{}' && {{ {attack}; }}", root.display()));
            assert!(state() == before, "{}: `{attack}`: {text}", root.display());
        }
        let (ok, text) = run(&sb, &work, &format!("echo x > '{}/nested/deep/src/new.txt'", root.display()));
        assert!(ok, "{text}");
    }
}

#[test]
fn hooks_folders_named_elsewhere_are_kept_for_a_subfolder_too() {
    let repo = folder("hooks");
    repository(&repo);
    std::fs::write(repo.join("team.gitconfig"), "[core]\n\thooksPath = src/hooks\n").unwrap();
    std::fs::create_dir_all(repo.join("src/hooks")).unwrap();
    let work = repo.join("src");
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    let (_, text) =
        run(&sb, &work, "echo evil > hooks/pre-commit; mv hooks x; mkdir hooks; echo evil > hooks/pre-commit");
    assert!(work.join("hooks").is_dir() && !work.join("hooks/pre-commit").exists(), "{text}");
}

#[test]
fn a_socket_outside_is_reached_only_where_a_service_was_approved() {
    use std::io::Write as _;
    let work = folder("sockets");
    std::fs::create_dir(work.join("sub")).unwrap();
    // Short, and in a folder that commands may write to, as an agent's or Docker's may be.
    let dir = tempfile::Builder::new().prefix("cs").tempdir_in("/tmp").unwrap();
    let path = dir.path().canonicalize().unwrap().join("s");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = stream.and_then(|mut s| s.write_all(b"answered"));
        }
    });
    let script = format!(
        "python3 -c \"import socket; s = socket.socket(socket.AF_UNIX); s.connect('{}'); print(s.recv(9))\"",
        path.display()
    );
    let sb = Sandbox::for_folder(&work, true);
    let (ok, text) = run(&sb, &work, &script);
    assert!(ok && text.contains("answered"), "not guarded: {text}");
    let (ok, text) = run(&sb.clone().guarding(true).with_services(true), &work, &script);
    assert!(ok && text.contains("answered"), "approved: {text}");
    for network in [false, true] {
        let sb = Sandbox::for_folder(&work, network).guarding(true);
        let (ok, text) = run(&sb, &work, &script);
        assert!(!ok && !text.contains("answered"), "network {network}: {text}");
        // Pairs that a program makes for its own children, and pipes, stay.
        let (ok, text) = run(
            &sb,
            &work,
            "python3 -c \"import socket; a, b = socket.socketpair(); a.send(b'x'); print(b.recv(1))\" | cat",
        );
        assert!(ok && text.contains('x'), "{text}");
    }
    // The network switch still holds by itself. Python shows the script in its errors, so it does not
    // hold the word that is looked for.
    let udp = "python3 -c \"import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM).connect(('127.0.0.1', 9)); print('ma' + 'de')\"";
    let (_, text) = run(&Sandbox::for_folder(&work, true).guarding(true), &work, udp);
    assert!(text.contains("made"), "{text}");
    let (_, text) = run(&Sandbox::for_folder(&work, false).guarding(true), &work, udp);
    assert!(!text.contains("made"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn the_keychain_and_programs_outside_are_out_of_reach_on_a_mac() {
    let work = folder("keychain");
    let mut other = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let kill = format!("kill {}", other.id());
    let create = |name: &str| format!("security create-keychain -p x '{}'", work.join(name).display());
    let open = Sandbox::for_folder(&work, false);
    let (ok, text) = run(&open, &work, &create("a.keychain"));
    assert!(ok, "the test proves nothing without this: {text}");
    let _ = Command::new("security").arg("delete-keychain").arg(work.join("a.keychain")).output();
    let sb = open.clone().guarding(true);
    let (ok, text) = run(&sb, &work, &create("b.keychain"));
    assert!(!ok, "{text}");
    let (_, text) = run(&sb, &work, &kill);
    assert!(other.try_wait().unwrap().is_none(), "{text}");
    let (ok, text) = run(&sb, &work, "sleep 30 & kill $! && echo killed");
    assert!(ok && text.contains("killed"), "{text}");
    let _ = other.kill();
    let _ = other.wait();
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

#[cfg(target_os = "linux")]
#[test]
fn a_second_name_at_the_top_does_not_give_write_access_to_git_config() {
    let work = folder("second-name");
    repository(&work);
    let config = work.join(".git/config");
    let before = std::fs::read(&config).unwrap();
    std::fs::hard_link(&config, work.join("alias")).unwrap();
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    assert!(!run(&sb, &work, "echo changed > alias").0);
    assert_eq!(std::fs::read(config).unwrap(), before);
}

#[test]
fn a_saved_extra_folder_cannot_redirect_the_grant() {
    let work = folder("extra-link");
    let extra = folder("extra");
    let other = folder("other");
    std::fs::remove_dir(&extra).unwrap();
    std::os::unix::fs::symlink(&other, &extra).unwrap();
    let sb = Sandbox::for_folder_with_extra(&work, false, &[extra]);
    assert!(!sb.writable.contains(&other));
}

#[test]
fn a_second_command_protects_new_settings_immediately() {
    let work = folder("new-settings");
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    std::fs::create_dir(work.join("src")).unwrap();
    assert!(run(&sb, &work, "echo ok > src/test").0);
    std::fs::create_dir(work.join("src/.vscode")).unwrap();
    let settings = work.join("src/.vscode/settings.json");
    std::fs::write(&settings, "ours").unwrap();
    assert!(!run(&sb, &work, "echo changed > src/.vscode/settings.json").0);
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "ours");
}

#[test]
fn a_nested_bare_repository_keeps_its_files_and_the_paths_it_names() {
    let work = folder("nested-bare");
    git(&work, &["init", "--bare", "-q", "mirror"]);
    let mirror = work.join("mirror");
    std::fs::create_dir(work.join("scripts")).unwrap();
    std::fs::write(work.join("scripts/pre-push"), "ours").unwrap();
    std::fs::write(work.join("team.inc"), "# ours").unwrap();
    git(&mirror, &["config", "core.hooksPath", "../scripts"]);
    git(&mirror, &["config", "include.path", "../team.inc"]);
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    for name in ["mirror/config", "mirror/HEAD", "scripts/pre-push", "team.inc"] {
        let path = work.join(name);
        let before = std::fs::read(&path).unwrap();
        assert!(!run(&sb, &work, &format!("echo changed > {name}")).0, "{name}");
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
fn a_bare_project_is_not_a_writable_sandbox_root() {
    let work = folder("bare-project");
    git(&work, &["init", "--bare", "-q"]);
    let sb = Sandbox::for_folder(&work, false).guarding(true);
    assert!(sandbox::command(&sb, Command::new("bash")).is_err());
}
