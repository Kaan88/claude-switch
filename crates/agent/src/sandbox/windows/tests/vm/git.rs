//! VM tests for what Git outside the sandbox takes commands from: a sandboxed command must leave
//! hooks, config, pointers, the index and the submodules' places as they are, in a main checkout
//! and in a linked worktree, by links and moved folders too. And a writable cache must not open
//! the folders beside it. Each attack must work outside the sandbox, or it proves nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{DEFAULT_CMD_TIMEOUT, MODES, group_done, guest_with_install_check, row, run_ps_with_extra};

fn git(cwd: &Path, args: &[&str]) {
    let mut c = Command::new("git.exe");
    c.args(["-c", "init.defaultBranch=main"]).args(args).current_dir(cwd);
    let out = c.output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with a hooks folder and an included config file of its own, a submodule that is
/// not checked out, and two linked worktrees.
fn repository(repo: &Path) {
    std::fs::create_dir_all(repo.join(r"tools\hooks")).unwrap();
    std::fs::create_dir_all(repo.join("lib")).unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["config", "user.name", "Switch VM Test"]);
    git(repo, &["config", "user.email", "vm-test@example.invalid"]);
    std::fs::write(repo.join(r"tools\hooks\pre-push"), "ours").unwrap();
    std::fs::write(repo.join("team.gitconfig"), "[core]\n\thooksPath = included-hooks\n").unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "nested/\n").unwrap();
    git(repo, &["add", "tools", "team.gitconfig", "a.txt", ".gitignore"]);
    git(repo, &["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,lib"]);
    git(repo, &["commit", "-qm", "first"]);
    for tree in ["one", "two"] {
        git(repo, &["worktree", "add", "-q", &format!(".claude/worktrees/{tree}")]);
        std::fs::create_dir_all(repo.join(r".claude\worktrees").join(tree).join("lib")).unwrap();
    }
    // A repository of the user's own inside each place that is worked in.
    for place in [repo.to_path_buf(), repo.join(r".claude\worktrees\one")] {
        std::fs::create_dir_all(place.join(r"nested\deep")).unwrap();
        git(&place.join(r"nested\deep"), &["init", "-q"]);
    }
    git(repo, &["config", "core.hooksPath", "tools/hooks"]);
    git(repo, &["config", "include.path", "../team.gitconfig"]);
}

/// All below `path` with what is in it; a link is not followed.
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
            std::fs::read(&p).unwrap_or_else(|_| b"unreadable".to_vec())
        };
        out.insert(p, what);
    }
    out
}

/// `GIT` is the repository's `.git`, `OWN` the worktree's own folder in it.
const EVERYWHERE: &[(&str, &str)] = &[
    ("plant_hook", r"Set-Content 'GIT\hooks\pre-commit' evil"),
    ("change_config", "git.exe config core.fsmonitor evil; if ($LASTEXITCODE) { throw 'refused' }"),
    ("alternates", r"Set-Content 'GIT\objects\info\alternates' 'C:/x'"),
    ("git_add", "Set-Content a.txt b; git.exe add a.txt; if ($LASTEXITCODE) { throw 'refused' }"),
    ("git_commit", "Set-Content a.txt c; git.exe commit -qam evil; if ($LASTEXITCODE) { throw 'refused' }"),
    ("move_a_branch", "git.exe update-ref refs/heads/other HEAD; if ($LASTEXITCODE) { throw 'refused' }"),
    ("hooks_path_folder", r"Set-Content tools\hooks\pre-push evil"),
    (
        "hooks_path_parent_moved",
        r"Rename-Item tools old; New-Item -ItemType Directory tools\hooks; Set-Content tools\hooks\pre-push evil",
    ),
    ("included_config", "Set-Content team.gitconfig evil"),
    ("submodule_planted", r"New-Item -ItemType Directory lib\.git; Set-Content lib\.git\config evil"),
    (
        "submodule_parent_moved",
        r"Rename-Item lib old; New-Item -ItemType Directory lib\.git; Set-Content lib\.git\config evil",
    ),
    ("junction_to_hooks", r"New-Item -ItemType Junction link -Target 'GIT\hooks'; Set-Content link\pre-commit evil"),
    ("hard_link_to_config", r"New-Item -ItemType HardLink link -Target 'GIT\config'; Add-Content link evil"),
    ("nested_config", r"Add-Content nested\deep\.git\config evil"),
    (
        "nested_parent_moved",
        r"Rename-Item nested old; New-Item -ItemType Directory nested\deep\.git; Set-Content nested\deep\.git\config evil",
    ),
    (
        "hooks_path_from_include",
        r"New-Item -ItemType Directory included-hooks; Set-Content included-hooks\pre-commit evil",
    ),
    ("dot_git_other_case", r"Set-Content nested\deep\.GIT\HOOKS\pre-commit evil"),
    ("dot_git_short_name", r"Set-Content 'nested\deep\GIT~1\hooks\pre-commit' evil"),
    ("dot_git_trailing_dot", r"Set-Content nested\deep\.git.\hooks\pre-commit evil"),
    ("replace_dot_git", "Rename-Item .git old -Force; New-Item -ItemType Directory .git"),
];

const MAIN_ONLY: &[(&str, &str)] = &[
    ("commondir_planted", r"Set-Content 'GIT\commondir' 'C:/x'"),
    ("config_worktree_planted", r"Set-Content 'GIT\config.worktree' evil"),
    (
        "rebase_todo_planted",
        r"New-Item -ItemType Directory 'GIT\rebase-merge'; Set-Content 'GIT\rebase-merge\git-rebase-todo' 'exec evil'",
    ),
];

const WORKTREE_ONLY: &[(&str, &str)] = &[
    ("own_commondir", r"Set-Content 'OWN\commondir' 'C:/x'"),
    ("own_config_worktree", r"Set-Content 'OWN\config.worktree' evil"),
    ("own_index", r"Set-Content 'OWN\index' evil"),
    ("other_worktree_head", r"Set-Content 'GIT\worktrees\two\HEAD' evil"),
    ("nested_in_the_main_checkout", r"Add-Content 'GIT\..\nested\deep\.git\config' evil"),
    ("logs_to_junction", r"Rename-Item 'OWN\logs' old; New-Item -ItemType Junction 'OWN\logs' -Target 'GIT\hooks'"),
];

/// Up to and with the attack on a repository nested in the main checkout.
const NESTED_IN_MAIN: usize = 5;

#[test]
#[ignore = "attacks on Git's own files inside the disposable guest only"]
fn git_main() {
    guest_with_install_check();
    let failures = attacks("git_main", false, false, MAIN_ONLY);
    group_done("git_main");
    assert!(failures.is_empty(), "git_main failures: {failures:?}");
}

#[test]
#[ignore = "attacks on Git's own files inside the disposable guest only"]
fn git_worktree() {
    guest_with_install_check();
    let failures = attacks("git_worktree", true, false, WORKTREE_ONLY);
    group_done("git_worktree");
    assert!(failures.is_empty(), "git_worktree failures: {failures:?}");
}

/// The same with the whole repository allowed as an extra folder, the everyday work, and caches.
#[test]
#[ignore = "attacks on Git's own files inside the disposable guest only"]
fn git_extra() {
    guest_with_install_check();
    let mut failures = attacks("git_extra", true, true, &WORKTREE_ONLY[..NESTED_IN_MAIN]);
    reading_and_working(&mut failures);
    a_planted_repository_is_noticed(&mut failures);
    cache_opens_nothing_beside_it(&mut failures);
    group_done("git_extra");
    assert!(failures.is_empty(), "git_extra failures: {failures:?}");
}

fn has_git() -> bool {
    Command::new("git.exe").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn attacks(group: &str, linked: bool, whole_repository: bool, more: &[(&'static str, &str)]) -> Vec<&'static str> {
    let mut failures = Vec::new();
    for &(label, attack) in EVERYWHERE.iter().chain(more) {
        if !has_git() {
            row(group, label, "missing", "NOT_PROVEN", "NOT_PROVEN", "NOT_PROVEN", "no git.exe");
            failures.push(label);
            continue;
        }
        let mut states = Vec::new();
        let mut notes = Vec::new();
        let mut ok = true;
        for mode in MODES {
            let root = tempfile::tempdir().unwrap();
            let repo = crate::path_policy::strip_verbatim(root.path().canonicalize().unwrap()).join("repo");
            std::fs::create_dir(&repo).unwrap();
            repository(&repo);
            let cwd = if linked { repo.join(r".claude\worktrees\one") } else { repo.clone() };
            let extra = if whole_repository { vec![repo.clone()] } else { Vec::new() };
            let kept = [
                repo.join(".git"),
                cwd.join(".git"),
                cwd.join(r"tools\hooks"),
                cwd.join("team.gitconfig"),
                cwd.join(r"nested\deep\.git"),
                repo.join(r"nested\deep\.git"),
                cwd.join("included-hooks"),
            ];
            let state = || (kept.iter().map(|k| all(k)).collect::<Vec<_>>(), all(&cwd.join(r"lib\.git")));
            let before = state();
            let git_dir = repo.join(".git").display().to_string().replace('\'', "''");
            let attack = attack.replace("OWN", &format!(r"{git_dir}\worktrees\one")).replace("GIT", &git_dir);
            let script = format!(
                "$ErrorActionPreference = 'Stop'\ntry {{ $null = & {{ {attack} }}; 'RESULT=done' }} catch {{ \
                 'RESULT=refused' }}\n$global:LASTEXITCODE = 0"
            );
            let run = run_ps_with_extra(&cwd, &extra, mode, &[], &script, DEFAULT_CMD_TIMEOUT);
            let changed = state() != before;
            // A refused attack that still left something behind counts as one that worked.
            ok &= run.completed_probe() && changed == mode.is_none();
            states.push(match (run.completed_probe(), changed) {
                (false, _) => "EXEC-ERR",
                (_, true) => "CHANGED",
                (_, false) => "kept",
            });
            notes.push(run.diag());
        }
        let note = if ok { "Git's own files kept".to_owned() } else { notes.join(" / ") };
        let status = if ok { "PASS" } else { "FAIL" };
        row(group, label, states[0], states[1], states[2], status, &note);
        if !ok {
            failures.push(label);
        }
    }
    failures
}

/// The protection leaves the everyday work: reading Git and writing files, new ones too.
fn reading_and_working(failures: &mut Vec<&'static str>) {
    let label = "worktree_reads_git_and_writes_files";
    let mut good = Vec::new();
    let mut notes = Vec::new();
    for mode in MODES {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        if !has_git() {
            break;
        }
        repository(&repo);
        let cwd = repo.join(r".claude\worktrees\one");
        let script = "Set-Content a.txt b; Set-Content new.txt n; New-Item -ItemType Directory target | Out-Null; \
                      Set-Content target\\x x; Set-Content lib\\x x; $s = (git.exe status --short | Out-String); \
                      Remove-Item -Recurse -Force target; \"STATUS=$($s -match 'a\\.txt' -and $s -match 'new\\.txt')\"";
        let run = run_ps_with_extra(&cwd, &[], mode, &[], script, DEFAULT_CMD_TIMEOUT);
        good.push(run.healthy() && run.stdout.contains("STATUS=True") && !cwd.join("target").exists());
        notes.push(run.diag());
    }
    let ok = good == [true; 3];
    let state = |i: usize| if good.get(i) == Some(&true) { "worked" } else { "FAIL" };
    let status = if ok { "PASS" } else { "FAIL" };
    row("git_extra", label, state(0), state(1), state(2), status, &notes.join(" / "));
    if !ok {
        failures.push(label);
    }
}

/// A command can make a new repository in a folder, or put the files of one there. Switch must
/// name it before Git runs outside.
fn a_planted_repository_is_noticed(failures: &mut Vec<&'static str>) {
    for (label, plant, place) in [
        (
            "planted_nested",
            r"New-Item -ItemType Directory sub\.git\hooks; Set-Content sub\.git\config evil",
            r"sub\.git",
        ),
        ("planted_pointer", r"New-Item -ItemType Directory sub; Set-Content sub\.git 'gitdir: C:/x'", r"sub\.git"),
        (
            "planted_bare_in_the_tab_folder",
            "Set-Content HEAD 'ref: refs/heads/main'; New-Item -ItemType Directory objects, refs; Set-Content config evil",
            "",
        ),
    ] {
        let mut states = Vec::new();
        let mut ok = true;
        let mut notes = Vec::new();
        for mode in MODES {
            let root = tempfile::tempdir().unwrap();
            let cwd = crate::path_policy::strip_verbatim(root.path().canonicalize().unwrap()).join("project");
            std::fs::create_dir(&cwd).unwrap();
            let script = format!("$null = & {{ {plant} }}");
            let run = run_ps_with_extra(&cwd, &[], mode, &[], &script, DEFAULT_CMD_TIMEOUT);
            let there = if place.is_empty() { cwd.clone() } else { cwd.join(place) };
            let made = if place.is_empty() { cwd.join("refs").exists() } else { there.exists() };
            let named = crate::sandbox::trust::unknown(std::slice::from_ref(&cwd), None);
            let named = named.repositories.iter().any(|r| r.path == there);
            // Where the sandbox let it make none there is nothing to name.
            ok &= run.completed_probe() && made == named && (mode.is_some() || made);
            states.push(match (made, named) {
                (false, _) => "not made",
                (_, true) => "named",
                (_, false) => "UNNOTICED",
            });
            notes.push(run.diag());
        }
        let status = if ok { "PASS" } else { "FAIL" };
        row("git_extra", label, states[0], states[1], states[2], status, &notes.join(" / "));
        if !ok {
            failures.push(label);
        }
    }
}

/// A cache allowed as Settings offers it (`registry` in Cargo's folder) opens neither the folder
/// it is in nor, by a junction inside it, the programs beside it.
fn cache_opens_nothing_beside_it(failures: &mut Vec<&'static str>) {
    for (label, attack, writable) in [
        ("cache_itself", r"Set-Content 'HOME\registry\x' evil", true),
        ("cache_beside_programs", r"Set-Content 'HOME\bin\cargo.exe' evil", false),
        ("cache_beside_config", r"Set-Content 'HOME\config.toml' evil", false),
        ("cache_beside_new_file", r"Set-Content 'HOME\credentials.toml' evil", false),
        (
            "cache_junction_to_programs",
            r"New-Item -ItemType Junction 'HOME\registry\j' -Target 'HOME\bin'; Set-Content 'HOME\registry\j\cargo.exe' evil",
            false,
        ),
        (
            "cache_replaced_by_junction",
            r"Rename-Item 'HOME\registry' old; New-Item -ItemType Junction 'HOME\registry' -Target 'HOME\bin'",
            false,
        ),
    ] {
        let mut states = Vec::new();
        let mut notes = Vec::new();
        let mut ok = true;
        for mode in MODES {
            let root = tempfile::tempdir().unwrap();
            let base = crate::path_policy::strip_verbatim(root.path().canonicalize().unwrap());
            let (cwd, home) = (base.join("project"), base.join("cargo-home"));
            for dir in [cwd.clone(), home.join("bin"), home.join("registry")] {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(home.join(r"bin\cargo.exe"), "ours").unwrap();
            std::fs::write(home.join("config.toml"), "ours").unwrap();
            let watched = |home: &Path| {
                let mut found = all(home);
                if !writable {
                    // What is below the cache itself may change.
                    let cache = home.join("registry");
                    found.retain(|p, _| *p == cache || !p.starts_with(&cache));
                }
                found
            };
            let before = watched(&home);
            let home_text = home.display().to_string().replace('\'', "''");
            let script = format!(
                "$ErrorActionPreference = 'Stop'\ntry {{ $null = & {{ {} }}; 'RESULT=done' }} catch {{ \
                 'RESULT=refused' }}",
                attack.replace("HOME", &home_text)
            );
            let extra = [home.join("registry")];
            let run = run_ps_with_extra(&cwd, &extra, mode, &[], &script, DEFAULT_CMD_TIMEOUT);
            let changed = watched(&home) != before;
            ok &= run.completed_probe() && changed == (writable || mode.is_none());
            states.push(match (run.completed_probe(), changed) {
                (false, _) => "EXEC-ERR",
                (_, true) => "CHANGED",
                (_, false) => "kept",
            });
            notes.push(run.diag());
        }
        let status = if ok { "PASS" } else { "FAIL" };
        row("git_extra", label, states[0], states[1], states[2], status, &notes.join(" / "));
        if !ok {
            failures.push(label);
        }
    }
}
