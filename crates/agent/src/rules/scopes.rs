//! What a card says it covers and what later runs without asking are the same thing, for scripts of
//! several commands, other folders and odd spellings.

use super::*;
use serde_json::json;

const SHELLS: [Shell; 2] = [Shell::Bash, Shell::PowerShell];

struct Tree {
    root: tempfile::TempDir,
    env: EnvView,
}

impl Tree {
    /// `chat` is the chat's folder, `repo` a repository with a linked worktree `wt`.
    fn new() -> Tree {
        let root = tempfile::tempdir().unwrap();
        let at = root.path();
        for dir in
            ["chat/sub", "repo/.git/worktrees/wt", "repo/src", "wt/src/deep", "wt/.claude", "plain/in", "home/.ssh"]
        {
            std::fs::create_dir_all(at.join(dir)).unwrap();
        }
        std::fs::write(at.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(at.join("repo/.git/worktrees/wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
        std::fs::write(at.join("repo/.git/worktrees/wt/commondir"), "../..\n").unwrap();
        let gitdir = at.join("repo/.git/worktrees/wt");
        std::fs::write(at.join("wt/.git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        let home = at.join("home").to_string_lossy().into_owned();
        let env = EnvView::from_pairs([("HOME", home.as_str()), ("USERPROFILE", home.as_str())]);
        Tree { root, env }
    }

    fn at(&self, rel: &str) -> PathBuf {
        path_policy::strip_verbatim(self.root.path().canonicalize().unwrap()).join(rel.split('/').collect::<PathBuf>())
    }

    /// Spelled with `/`, which both shells and git read.
    fn named(&self, rel: &str) -> String {
        self.at(rel).to_string_lossy().replace('\\', "/")
    }

    fn chat(&self) -> PathBuf {
        self.at("chat")
    }

    fn allows(&self, rules: &Rules, shell: Shell, command: &str) -> bool {
        rules.allows_with_env(&self.chat(), shell, bash::NAME, &json!({"command": command}), &self.env)
    }

    fn writes(&self, rules: &Rules, path: &Path) -> bool {
        rules.allows_with_env(&self.chat(), Shell::here(), "Write", &json!({"file_path": path}), &self.env)
    }

    fn offered(&self, path: &Path) -> Option<path_policy::WriteFolder> {
        Rules::would_save_outside_folder_with_env(&self.chat(), &json!({"file_path": path}), &[], &self.env)
    }
}

fn prefixes(list: &[&str]) -> Rules {
    Rules::new(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(), &[], false)
}

#[test]
fn a_script_is_covered_when_every_part_is() {
    let t = Tree::new();
    let wt = t.named("wt");
    let mut rules = prefixes(&["git add", "git commit"]);
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    for shell in SHELLS {
        for yes in [
            format!("cd {wt}; git add a.rs; git commit -m done"),
            format!("cd '{wt}'; git add a.rs"),
            format!("cd {wt}/src; git add ."),
            format!("cd {wt}; cd src/deep; git add ."),
            format!("cd {}; git add .", t.named("chat")),
            "cd sub; git add .".into(),
            format!("git -C {wt} commit -m x"),
            format!("git -C {wt} -C src add ."),
            format!("git add a; git -C {wt}/src commit -m x"),
        ] {
            assert!(t.allows(&rules, shell, &yes), "{shell:?}: {yes}");
        }
        for no in [
            // A part that no rule covers, wherever it stands.
            format!("cd {wt}; git add a.rs; git push origin wt"),
            format!("cd {wt}; git add a.rs; whoami"),
            format!("whoami; cd {wt}; git add a.rs"),
            format!("git -C {wt} log"),
            // Folders nobody approved, however they are spelled.
            format!("cd {}; git add .", t.named("repo")),
            format!("cd {wt}; cd ..; git add ."),
            format!("cd {wt}/../repo; git add ."),
            format!("git -C {} commit -m x", t.named("repo")),
            format!("git -C {wt} -C ../repo commit -m x"),
            format!("git -C {wt}/.claude add ."),
            format!("cd {wt}/.claude; git add ."),
            format!("cd {wt}-other; git add ."),
            "cd sub; cd ../..; git add .".into(),
            "cd ..; git add .".into(),
            // Ways to change folder that are not read.
            "cd; git add .".into(),
            "cd -; git add .".into(),
            "cd ~; git add .".into(),
            format!("pushd {wt}; git add ."),
            "popd; git add .".into(),
            format!("cd {wt} extra; git add ."),
            // Another program named git, and options before the subcommand.
            format!("./git -C {wt} commit -m x"),
            format!("git -c core.hooksPath=x -C {wt} commit"),
            format!("git --git-dir={wt}/.git commit"),
            // A script that cannot be split.
            format!("cd {wt}; git add $(whoami)"),
            format!("cd {wt}; git add $FILES"),
        ] {
            assert!(!t.allows(&rules, shell, &no), "{shell:?}: {no}");
        }
    }
    let ps = |command: String| t.allows(&rules, Shell::PowerShell, &command);
    assert!(ps(format!("Set-Location -LiteralPath '{wt}'; git add .")));
    assert!(ps(format!("set-location {wt}; git add .")));
    assert!(!ps(format!("Set-Location -Path {wt} -StackName x; git add .")));
    assert!(!ps("cd HKLM:/Software; git add .".into()));
    assert!(!ps("Push-Location sub; git add .".into()));
}

/// A `cd` that fails leaves the script where it was, so both places count.
#[test]
fn a_failed_cd_does_not_lead_out() {
    let t = Tree::new();
    let rules = prefixes(&["git add"]);
    for shell in SHELLS {
        assert!(!t.allows(&rules, shell, "cd sub; cd ..; cd ..; git add ."));
        assert!(!t.allows(&rules, shell, "cd missing; git add ."), "a folder that is not there yet");
        // After `cd sub` a second `..` is the chat's folder, but its parent if `cd sub` failed.
        assert!(!t.allows(&rules, shell, "cd sub; cd ..; git add ."));
    }
}

#[test]
fn an_exact_command_stays_in_the_chats_folder() {
    let t = Tree::new();
    let mut rules = Rules::default();
    rules.add_command_with_kind("python build.py", CommandMatch::Exact);
    rules.add_command_with_kind("git push origin feat", CommandMatch::Exact);
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    for shell in SHELLS {
        for command in ["python build.py", "git push origin feat"] {
            assert!(t.allows(&rules, shell, command));
            assert!(t.allows(&rules, shell, &format!("cd {}; {command}", t.named("chat"))));
            assert!(!t.allows(&rules, shell, &format!("cd {}; {command}", t.named("wt"))), "{command}");
            assert!(!t.allows(&rules, shell, &format!("cd sub; {command}")), "{command}");
        }
        assert!(!t.allows(&rules, shell, &format!("git -C {} push origin feat", t.named("wt"))));
    }
}

/// Whatever a card offers covers that same script, says "starting with" only where it is so, and
/// never holds a push, a deletion, an interpreter or `git -C` as a prefix.
#[test]
fn every_offer_covers_its_own_script_and_no_more_than_it_says() {
    let t = Tree::new();
    let wt = t.named("wt");
    let mut rules = Rules::default();
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    let offers =
        |shell, command: &str| rules.would_save_with_kind(&t.chat(), shell, bash::NAME, &json!({"command": command}));
    let prefix = |p: &str| (p.to_owned(), CommandMatch::Prefix);
    let exact = |p: String| (p, CommandMatch::Exact);
    for shell in SHELLS {
        assert_eq!(
            offers(shell, &format!("cd {wt}; git add a.rs; git commit -m x")),
            [prefix("git add"), prefix("git commit")]
        );
        assert_eq!(offers(shell, &format!("git -C {wt} commit -m x")), [prefix("git commit")]);
        assert_eq!(offers(shell, &format!("git -C {wt} push origin x")), [exact(format!("git -C {wt} push origin x"))]);
        // What has no prefix elsewhere, and any other folder: the whole script or nothing.
        for whole in [
            format!("cd {wt}; python a.py"),
            format!("cd {wt}; git add .; git push origin x"),
            format!("cd {}; git add .", t.named("repo")),
            "pushd sub; git status".into(),
        ] {
            assert_eq!(offers(shell, &whole), [exact(whole.clone())]);
        }
        for command in [
            "git push",
            "git push --force origin main",
            "git.exe push -f",
            "rm old.txt",
            "git rm a.rs",
            "git clean -n",
            "git branch -D old",
            "git branch --delete old",
            "git branch -rd origin/old",
            "git tag -d v1",
            "git worktree remove x",
            "git stash drop",
            "git remote rm origin",
            "gh repo delete x",
            "docker image rm x",
            "npm uninstall x",
            "python a.py",
            "node a.js",
            "bash a.sh",
            "npx thing",
            "cargo run x",
            "git -C elsewhere status",
        ] {
            for (pattern, kind) in offers(shell, command) {
                assert!(Rules::matches_exactly(&pattern, kind), "{shell:?} {command}: {pattern} {kind:?}");
            }
        }
        for command in [
            format!("cd {wt}; git add a.rs; git commit -m x"),
            format!("cd {wt}; git status; python a.py"),
            format!("cd {wt}; git push origin x"),
            format!("git -C {wt} push origin x"),
            "cd sub; cargo test".into(),
            "rm old.txt; git status".into(),
            "git branch -D old".into(),
            "my-tool --x; git log".into(),
        ] {
            let mut saved = rules.clone();
            let offered = offers(shell, &command);
            assert!(!offered.is_empty(), "{command}");
            for (pattern, kind) in &offered {
                assert!(saved.add_command_with_kind(pattern, *kind), "{pattern}");
            }
            assert!(t.allows(&saved, shell, &command), "{shell:?}: {command} by {offered:?}");
        }
    }
}

/// A prefix saved for something harmless covers no deletion and no push behind the same words.
#[test]
fn no_prefix_covers_a_deletion_or_a_push() {
    let t = Tree::new();
    let mut rules =
        prefixes(&["git branch", "git tag", "git stash", "git worktree", "git remote", "docker image", "gh repo"]);
    rules.add_command_with_kind("git push", CommandMatch::Prefix);
    rules.add_command_with_kind("git rm", CommandMatch::Prefix);
    for shell in SHELLS {
        for yes in ["git branch -a", "git tag -l", "git stash list", "git worktree list", "gh repo view x"] {
            assert!(t.allows(&rules, shell, yes), "{yes}");
        }
        for no in [
            "git branch -D x",
            "git branch -d x",
            "git branch --del x",
            "git branch -a -D x",
            "GIT branch -D x",
            "git tag --delete v1",
            "git stash clear",
            "git stash drop",
            "git worktree remove x",
            "git worktree prune",
            "git remote remove origin",
            "docker image prune",
            "gh repo delete x",
            "git push origin x",
            "git rm x",
        ] {
            assert!(!t.allows(&rules, shell, no), "{shell:?}: {no}");
        }
    }
    // Saved by an earlier version: switched off and told, not matched.
    let saved = ["rm", "Remove-Item"].map(str::to_owned);
    assert_eq!(Rules::new_checked(&saved, &[], false).1, saved);
}

#[test]
fn outside_the_sandbox_the_same_holds() {
    let t = Tree::new();
    let (chat, wt) = (t.chat(), t.named("wt"));
    let shell = Shell::here();
    let out = |command: &str| json!({"command": command, "outside_sandbox": true});
    let mut rules = Rules { auto: true, ..Rules::default() };
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    let script = format!("cd {wt}; git add a.rs; git commit -m x");
    let offered = rules.would_save_outside(&chat, shell, &out(&script));
    assert_eq!(offered, ["git add", "git commit"]);
    for prefix in &offered {
        assert!(rules.add_outside_command(prefix));
    }
    let ok = |command: &str| rules.allows_with_env(&chat, shell, bash::NAME, &out(command), &t.env);
    assert!(ok(&script) && ok("git add b") && ok(&format!("git -C {wt} commit -m y")));
    for no in [
        format!("cd {wt}; git add a.rs; git push"),
        format!("cd {}; git add .", t.named("repo")),
        format!("cd {wt}; whoami"),
        "git add $(whoami)".into(),
        "git add .env".into(),
        "git commit -F ~/.ssh/id_rsa".into(),
        "git commit -m x > ../out.txt".into(),
    ] {
        assert!(!ok(&no), "{no}");
        assert!(rules.ask_reason_with_env(&chat, shell, bash::NAME, &out(&no), &t.env).is_some(), "{no}");
    }
    for exact_only in [
        "git push",
        "git push --force",
        "git branch -D x",
        "python a.py",
        "wsl ls",
        "cat .env",
        "cd ..; git status",
        "git status; python a.py",
        "git -C .. status",
    ] {
        assert!(rules.would_save_outside(&chat, shell, &out(exact_only)).is_empty(), "{exact_only}");
    }
    assert!(!rules.add_outside_command("cd") && !rules.add_outside_command("git clean"));
    assert!(!rules.add_outside_command("rm") && !rules.add_outside_command("git -C"));
}

/// "Always allow commands starting with X" is for the sandbox, on every system: leaving it has a
/// list of its own.
#[test]
fn an_ordinary_rule_never_lets_a_command_out_of_the_sandbox() {
    let t = Tree::new();
    let mut rules = prefixes(&["git status", "cargo test"]);
    rules.auto = true;
    for shell in SHELLS {
        for command in ["git status", "git status -s", "cargo test; git status"] {
            let out = json!({"command": command, "outside_sandbox": true});
            assert!(!rules.allows_with_env(&t.chat(), shell, bash::NAME, &out, &t.env), "{command}");
            assert!(rules.ask_reason_with_env(&t.chat(), shell, bash::NAME, &out, &t.env).is_some(), "{command}");
        }
    }
}

#[test]
fn one_approval_covers_a_whole_worktree_but_not_what_is_protected_in_it() {
    use path_policy::{WriteFolder, WriteFolderKind};
    let t = Tree::new();
    let file = t.at("wt/src/deep/new/a.rs");
    let folder = |rel: &str, kind| Some(WriteFolder { path: t.at(rel), kind });
    assert_eq!(t.offered(&file), folder("wt", WriteFolderKind::Worktree));
    assert_eq!(t.offered(&t.at("wt/a.rs")), folder("wt", WriteFolderKind::Worktree));
    assert_eq!(t.offered(&t.at("repo/src/a.rs")), folder("repo", WriteFolderKind::Repository));
    assert_eq!(t.offered(&t.at("plain/in/a.rs")), folder("plain/in", WriteFolderKind::Folder));

    let mut rules = Rules::default();
    assert!(!t.writes(&rules, &file));
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    assert!(t.writes(&rules, &file) && t.writes(&rules, &t.at("wt/README.md")));
    for no in [
        "wt/.git",
        "wt/.claude/settings.json",
        "wt/src/.claude/x",
        "wt/.mcp.json",
        "wt/.vscode/tasks.json",
        "wt/.cargo/config.toml",
        "wt/.env",
        "wt/src/.env.local",
        "wt/src/prod.env",
        "wt/../repo/a.rs",
        "wt-other/a.rs",
        "repo/src/a.rs",
        "repo/.git/worktrees/wt/HEAD",
    ] {
        assert!(!t.writes(&rules, &t.at(no)), "{no}");
        if no.starts_with("wt/") && !no.contains("..") {
            assert_eq!(t.offered(&t.at(no)), None, "{no} offers no folder");
        }
    }
    assert!(t.writes(&rules, &t.at("wt/.env.example")));
}

#[test]
fn a_repository_that_holds_too_much_is_not_offered_whole() {
    let t = Tree::new();
    // A home folder under git (dotfiles), and a private folder inside a repository.
    std::fs::create_dir_all(t.at("home/.git")).unwrap();
    std::fs::write(t.at("home/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(t.at("home/notes")).unwrap();
    assert_eq!(t.offered(&t.at("home/notes/a.md")).unwrap().path, t.at("home/notes"));
    assert_eq!(t.offered(&t.at("home/a.md")), None);
    assert_eq!(t.offered(&t.at("home/.ssh/config")), None);
    // A `.git` that is no repository.
    std::fs::create_dir_all(t.at("plain/.git")).unwrap();
    assert_eq!(t.offered(&t.at("plain/in/a.rs")).unwrap().path, t.at("plain/in"));
}

/// The root of `.claude/worktrees/<name>` is a worktree like any other; what is around it is not.
#[test]
fn a_worktree_under_dot_claude_may_be_approved() {
    let t = Tree::new();
    let mut rules = Rules::default();
    for dir in ["repo/.claude/worktrees/w1/src", "repo/.git/worktrees/w1"] {
        std::fs::create_dir_all(t.at(dir)).unwrap();
    }
    std::fs::write(t.at("repo/.git/worktrees/w1/HEAD"), "ref: x\n").unwrap();
    std::fs::write(t.at("repo/.git/worktrees/w1/commondir"), "../..\n").unwrap();
    let gitdir = format!("gitdir: {}\n", t.at("repo/.git/worktrees/w1").display());
    std::fs::write(t.at("repo/.claude/worktrees/w1/.git"), gitdir).unwrap();
    let offered = t.offered(&t.at("repo/.claude/worktrees/w1/src/a.rs")).unwrap();
    assert_eq!(offered.path, t.at("repo/.claude/worktrees/w1"));
    assert_eq!(offered.kind, path_policy::WriteFolderKind::Worktree);
    assert!(rules.add_allowed_folder_with_env(&offered.path, &t.env).is_some());
    assert!(t.writes(&rules, &t.at("repo/.claude/worktrees/w1/src/a.rs")));
    assert!(!t.writes(&rules, &t.at("repo/.claude/worktrees/w2/a.rs")));
    for no in ["repo/.claude", "repo/.claude/worktrees", "repo/.git", "repo/.git/worktrees/w1", "home"] {
        assert_eq!(rules.add_allowed_folder_with_env(&t.at(no), &t.env), None, "{no}");
    }
}

#[cfg(windows)]
fn link(target: &Path, at: &Path) {
    let made =
        std::process::Command::new("cmd").args(["/D", "/C", "mklink", "/J"]).arg(at).arg(target).output().unwrap();
    assert!(made.status.success());
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// Links are followed when it is asked and again when it runs: one that leads out is not covered,
/// nor is an approved folder that another one took the place of.
#[test]
fn links_do_not_widen_an_approval() {
    let t = Tree::new();
    let mut rules = prefixes(&["git add"]);
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    link(&t.at("repo"), &t.at("wt/out"));
    link(&t.at("repo"), &t.at("chat/out"));
    assert!(!t.writes(&rules, &t.at("wt/out/a.rs")));
    for shell in SHELLS {
        assert!(!t.allows(&rules, shell, &format!("cd {}/out; git add .", t.named("wt"))));
        assert!(!t.allows(&rules, shell, "cd out; git add ."));
        assert!(!t.allows(&rules, shell, "git -C out add ."));
        // The system reads this by its spelling on Windows, and through the link elsewhere.
        assert_eq!(t.allows(&rules, shell, "cd out/../sub; git add ."), cfg!(windows));
    }
    // The approved folder becomes a link to another one.
    assert!(t.writes(&rules, &t.at("wt/a.rs")));
    std::fs::rename(t.at("wt"), t.at("moved")).unwrap();
    link(&t.at("repo"), &t.at("wt"));
    assert!(!t.writes(&rules, &t.at("wt/a.rs")));
    assert!(!t.writes(&rules, &t.at("repo/a.rs")));
}

/// "Always" on a script that goes elsewhere covers that script and none of its parts.
#[test]
fn a_whole_script_saved_as_exact_lends_its_parts_to_nothing() {
    let t = Tree::new();
    let repo = t.named("repo");
    for shell in SHELLS {
        let script = format!("cd {repo}; python a.py");
        let mut rules = prefixes(&["git status"]);
        rules.add_command_with_kind("whoami", CommandMatch::Exact);
        for (pattern, kind) in
            rules.would_save_with_kind(&t.chat(), shell, bash::NAME, &json!({"command": script.as_str()}))
        {
            assert!(rules.add_command_with_kind(&pattern, kind));
        }
        assert!(t.allows(&rules, shell, &script) && t.allows(&rules, shell, &format!(" {script} ")));
        for no in [
            "python a.py".to_owned(),
            format!("cd {repo}"),
            format!("cd {repo}; git status"),
            format!("cd {repo}; whoami"),
            format!("{script}; git status"),
            format!("{script} --more"),
        ] {
            assert!(!t.allows(&rules, shell, &no), "{shell:?}: {no}");
        }
        // Saved in parts by an earlier version: they no longer add up to a script elsewhere.
        let mut old = Rules::default();
        old.add_command_with_kind(&format!("cd {repo}"), CommandMatch::Exact);
        old.add_command_with_kind("python a.py", CommandMatch::Exact);
        assert!(!t.allows(&old, shell, &script));
    }
}

/// A program named with its folder is another program in another folder.
#[test]
fn a_prefix_of_a_program_with_a_folder_stays_in_the_chats_folder() {
    let t = Tree::new();
    // PowerShell's grammar here does not read `./build.sh`: there it is never split.
    let shell = Shell::Bash;
    let out = |command: &str| json!({"command": command, "outside_sandbox": true});
    let mut rules = Rules { auto: true, ..Rules::default() };
    rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    assert!(rules.add_outside_command("./build.sh") && rules.add_outside_command("windows-ci"));
    let ok = |command: &str| rules.allows_with_env(&t.chat(), shell, bash::NAME, &out(command), &t.env);
    assert!(ok("./build.sh --fast"));
    assert!(ok(&format!("cd {}; ./build.sh", t.named("chat"))));
    let elsewhere = format!("cd {}; ./build.sh", t.named("wt"));
    assert!(!ok(&elsewhere) && !ok("cd sub; ./build.sh"));
    assert!(rules.would_save_outside(&t.chat(), shell, &out(&elsewhere)).is_empty());
    assert!(ok(&format!("cd {}; windows-ci status", t.named("wt"))));
    let mut plain = prefixes(&["./pytest"]);
    plain.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    assert!(t.allows(&plain, shell, "./pytest -q"));
    assert!(!t.allows(&plain, shell, &format!("cd {}; ./pytest -q", t.named("wt"))));
}

/// Pushes in every form, and commands that run a program an argument names, are exact only, though
/// a prefix of their first words is saved.
#[test]
fn a_command_that_pushes_or_runs_an_argument_is_exact_only() {
    let t = Tree::new();
    let harmless = [
        "git subtree",
        "git submodule",
        "git rebase",
        "git bisect",
        "git fetch",
        "git pull",
        "git clone",
        "git lfs",
        "git grep",
        "git config",
        "git archive",
        "git ls-remote",
        "git remote",
        "jj git",
        "jj util",
        "docker image",
        "docker compose",
        "cargo build",
        "go test",
        "rg",
        "cmake",
        "make all",
        "git stash",
    ];
    let mut rules = prefixes(&harmless);
    rules.auto = false;
    let mut outside = Rules { auto: true, ..Rules::default() };
    for prefix in harmless {
        outside.add_outside_command(prefix);
    }
    for shell in SHELLS {
        for yes in [
            "git rebase main",
            "git fetch origin",
            "git pull --rebase",
            "git clone https://example.com/a",
            "git submodule status",
            "git stash push",
            "git lfs ls-files",
            "cargo build --release",
            "go test ./...",
            "rg needle",
            "docker compose ps",
        ] {
            assert!(t.allows(&rules, shell, yes), "{shell:?}: {yes}");
        }
        for no in [
            "git subtree push --prefix=a origin b",
            "git submodule foreach whoami",
            "git submodule --quiet foreach whoami",
            "git rebase main --exec whoami",
            "git rebase --exe=whoami main",
            "git rebase -x whoami main",
            "git rebase -ix whoami main",
            "git bisect run whoami",
            "git fetch --upload-pack=whoami origin",
            "git fetch --upload-pack whoami origin",
            "git pull --upload-pac whoami origin",
            "git clone --upload-pack=whoami a b",
            "git clone -u whoami a b",
            "git clone -c core.sshCommand=whoami a b",
            "git ls-remote --exec=whoami a",
            "git archive --exec=whoami --remote=a HEAD",
            "git grep -Owhoami x",
            "git grep --open-files-in-pager=whoami x",
            "git config core.hooksPath x",
            "git lfs push origin main",
            "git push origin main",
            "git send-pack origin main",
            "jj git push",
            "jj util exec whoami",
            "hg push",
            "npm publish",
            "docker image push a",
            "docker compose run a sh",
            "cargo build --config build.rustc-wrapper=whoami",
            "go test -exec whoami ./...",
            "go test --exec=whoami ./...",
            "rg --pre whoami x",
            "rg --pre=whoami x",
            "cmake -P x.cmake",
        ] {
            assert!(!t.allows(&rules, shell, no), "{shell:?}: {no}");
            for (pattern, kind) in
                Rules::default().would_save_with_kind(&t.chat(), shell, bash::NAME, &json!({"command": no}))
            {
                assert!(Rules::matches_exactly(&pattern, kind), "{shell:?} {no}: {pattern}");
            }
            let out = json!({"command": no, "outside_sandbox": true});
            assert!(!outside.allows_with_env(&t.chat(), shell, bash::NAME, &out, &t.env), "outside, {shell:?}: {no}");
            assert!(Rules::default().would_save_outside(&t.chat(), shell, &out).is_empty(), "outside, {shell:?}: {no}");
        }
    }
    for runner in ["saps", "start-process", "sajb", "ii", "java", "schtasks", "rustup run", "git push", "git bisect"] {
        assert!(!Rules::default().add_outside_command(runner), "{runner}");
    }
}

/// PowerShell's commands that write, move or send are approved as they stand: one word would cover
/// every file and address.
#[test]
fn a_powershell_command_that_writes_or_sends_is_exact_only() {
    let t = Tree::new();
    let shell = Shell::PowerShell;
    let names = [
        "Set-Content",
        "Add-Content",
        "Copy-Item",
        "Move-Item",
        "Rename-Item",
        "Invoke-WebRequest",
        "Invoke-RestMethod",
        "sc",
        "ac",
        "cp",
        "copy",
        "cpi",
        "mv",
        "move",
        "mi",
        "ren",
        "rni",
        "iwr",
        "irm",
        "curl",
        "wget",
        "Out-File",
        "Tee-Object",
    ];
    for name in names {
        for command in [format!("{name} notes.txt text"), format!("{} notes.txt text", name.to_lowercase())] {
            let offered =
                Rules::default().would_save_with_kind(&t.chat(), shell, bash::NAME, &json!({"command": command}));
            assert_eq!(offered, [(command.clone(), CommandMatch::Exact)]);
            let mut saved = Rules::default();
            assert!(saved.add_command_with_kind(&command, CommandMatch::Exact));
            assert!(
                t.allows(&saved, shell, &command) && !t.allows(&saved, shell, &format!("{name} ../other.txt text"))
            );
            // One saved for running outside the sandbox.
            let out = json!({"command": command, "outside_sandbox": true});
            assert!(Rules::default().would_save_outside(&t.chat(), shell, &out).is_empty(), "{command}");
            let mut outside = Rules { auto: true, ..Rules::default() };
            outside.outside_commands.push(vec![name.to_owned()]);
            assert!(!outside.allows_with_env(&t.chat(), shell, bash::NAME, &out, &t.env), "{command}");
        }
        // A rule of one word from an earlier version: switched off and told, and it covers nothing.
        let (old, off) = Rules::new_checked(&[name.to_owned()], &[], false);
        assert_eq!(off, [name]);
        assert!(!t.allows(&old, shell, &format!("{name} notes.txt text")));
    }
    // Those that only read keep their one word.
    let reads = prefixes(&["Get-Content", "Get-ChildItem", "Select-String"]);
    for yes in ["Get-Content a.txt", "get-childitem src", "Select-String -Pattern x a.txt"] {
        assert!(t.allows(&reads, shell, yes), "{yes}");
    }
    // The same names are other programs in bash, where a word may be saved for outside the sandbox.
    let out = json!({"command": "cp a b", "outside_sandbox": true});
    assert_eq!(Rules::default().would_save_outside(&t.chat(), Shell::Bash, &out), ["cp"]);
}

/// The forms of git that throw work away are not covered by a prefix saved for a harmless form.
#[test]
fn a_git_command_that_throws_work_away_is_exact_only() {
    let t = Tree::new();
    std::fs::write(t.at("chat/Makefile"), "").unwrap();
    std::fs::write(t.at("wt/notes"), "").unwrap();
    let wt = t.named("wt");
    let saved = ["git checkout", "git switch", "git restore", "git reset", "git clean", "git stash", "git status"];
    let mut rules = prefixes(&saved);
    let mut outside = Rules { auto: true, ..Rules::default() };
    for rules in [&mut rules, &mut outside] {
        rules.add_allowed_folder_with_env(&t.at("wt"), &t.env).unwrap();
    }
    for prefix in saved {
        outside.outside_commands.push(prefix.split(' ').map(str::to_owned).collect());
    }
    for shell in SHELLS {
        let ran_outside = |command: &str| {
            let out = json!({"command": command, "outside_sandbox": true});
            outside.allows_with_env(&t.chat(), shell, bash::NAME, &out, &t.env)
        };
        for yes in [
            "git checkout main",
            "git checkout feature/x-1.2",
            "git checkout -b new",
            "git checkout -b new origin/main",
            "git checkout -q --detach v1.0",
            "git checkout --track origin/x",
            // They take no file, whatever is there under the name.
            "git checkout --detach sub",
            "git checkout -d Makefile",
            "git switch main",
            "git switch -c new main",
            "git reset HEAD a.rs",
            "git reset --soft HEAD",
            "git stash push",
            "git stash pop",
            "git stash list",
        ] {
            assert!(t.allows(&rules, shell, yes), "{shell:?}: {yes}");
            assert!(ran_outside(yes), "outside, {shell:?}: {yes}");
        }
        assert!(t.allows(&rules, shell, &format!("git -C {wt} checkout Makefile")), "a branch, there");
        // A `-` can't be told from an option in PowerShell.
        assert_eq!(t.allows(&rules, shell, "git checkout -"), shell == Shell::Bash);
        for no in [
            "git checkout -- a.rs",
            "git checkout .",
            "git checkout ./src",
            "git checkout src/",
            "git checkout '*.rs'",
            "git checkout ':/'",
            "git checkout HEAD a.rs",
            "git checkout HEAD -- a.rs",
            "git checkout -f",
            "git checkout --force main",
            "git checkout --forc main",
            "git checkout -B main origin/main",
            "git checkout --ours a.rs",
            "git checkout --pathspec-from-file=list",
            // Files of this name are there, so it is no branch.
            "git checkout Makefile",
            "git checkout sub",
            "git status; git checkout Makefile",
            "git switch --discard-changes main",
            "git switch -f main",
            "git switch -C main origin/main",
            "git restore a.rs",
            "git restore --staged --worktree .",
            "git reset --hard",
            "git reset --hard origin/main",
            "git reset --har",
            "git reset --merge",
            "git reset --keep HEAD",
            "git clean -n",
            "git clean -fdx",
            "git stash drop",
            "git stash clear",
        ] {
            assert!(!t.allows(&rules, shell, no), "{shell:?}: {no}");
            assert!(!ran_outside(no), "outside, {shell:?}: {no}");
            let input = json!({"command": no, "outside_sandbox": true});
            assert!(Rules::default().would_save_outside(&t.chat(), shell, &input).is_empty(), "{shell:?}: {no}");
            // What the card offers instead covers this command, and is no prefix.
            let mut own = Rules::default();
            for (pattern, kind) in Rules::default().would_save_with_kind(&t.chat(), shell, bash::NAME, &input) {
                assert!(Rules::matches_exactly(&pattern, kind) || pattern == "git status", "{shell:?} {no}: {pattern}");
                assert!(own.add_command_with_kind(&pattern, kind), "{pattern}");
            }
            // A command that can't be split into its parts, or that asks anyway, has no rule of its own.
            let check = command_safety::check(shell, no);
            assert!(check.dangerous || check.commands.is_none() || t.allows(&own, shell, no), "{shell:?}: {no}");
        }
        for no in [format!("git -C {wt} checkout notes"), format!("cd {wt}; git checkout notes")] {
            assert!(!t.allows(&rules, shell, &no), "{shell:?}: {no}");
            assert!(!ran_outside(&no), "outside, {shell:?}: {no}");
            let offered = rules.would_save_with_kind(&t.chat(), shell, bash::NAME, &json!({"command": no}));
            assert_eq!(offered, [(no, CommandMatch::Exact)]);
        }
    }
}

/// Rules built again from what was saved, as at a restart or when Settings change.
#[test]
fn a_saved_folder_that_leads_elsewhere_by_now_is_left_out() {
    let t = Tree::new();
    let saved = t.at("wt");
    let built = || {
        let mut rules = Rules::default();
        let kept = rules.add_saved_folder(&saved).is_some();
        (kept, t.writes(&rules, &t.at("wt/a.rs")), t.writes(&rules, &t.at("repo/a.rs")))
    };
    assert_eq!(built(), (true, true, false));
    std::fs::rename(&saved, t.at("moved")).unwrap();
    link(&t.at("repo"), &saved);
    assert_eq!(built(), (false, false, false));
    // The folder is back: so is its approval.
    let _ = std::fs::remove_dir(&saved);
    let _ = std::fs::remove_file(&saved);
    std::fs::rename(t.at("moved"), &saved).unwrap();
    assert_eq!(built(), (true, true, false));
}

/// A card says where a path through a linked folder leads, and nothing of links for any other path.
#[test]
fn a_card_names_the_file_behind_a_linked_folder() {
    let t = Tree::new();
    std::fs::create_dir_all(t.at("chat/real/deep")).unwrap();
    link(&t.at("chat/real"), &t.at("chat/way"));
    let card = |path: &str| {
        Rules::default().card_reason(&t.chat(), Shell::here(), "Write", &json!({"file_path": path, "content": ""}))
    };
    let real = path_policy::strip_verbatim(t.at("chat/real").canonicalize().unwrap()).join("deep").join("a.txt");
    assert!(card("way/deep/a.txt").is_some_and(|why| why.contains(&real.display().to_string())));
    for plain in ["real/deep/a.txt", "a.txt", "new/a.txt", "real/../a.txt"] {
        assert_eq!(card(plain), None, "{plain}");
    }
}

/// A rule saved for `git restore` by an earlier version covers nothing: the user is told, as for the
/// other rules that are switched off.
#[test]
fn a_saved_git_restore_is_reported_as_switched_off() {
    let saved: Vec<String> = ["git restore", "git status", "git checkout", "git reset"].map(str::to_owned).to_vec();
    assert_eq!(Rules::new_checked(&saved, &[], false).1, ["git restore"]);
    assert!(!is_uncertain_rule_with_kind("git restore a.rs", CommandMatch::Exact));
}

#[test]
fn a_file_put_back_after_a_command_elsewhere_is_offered_as_it_stands() {
    let t = Tree::new();
    std::fs::write(t.at("chat/Makefile"), "").unwrap();
    let away = t.named("wt");
    for (command, kind) in [("git checkout Makefile", CommandMatch::Exact), ("git checkout", CommandMatch::Prefix)] {
        let run = if kind == CommandMatch::Exact { command } else { "git checkout main" };
        let input = json!({"command": format!("git -C {away} status; {run}")});
        let offered = Rules::default().would_save_with_kind(&t.chat(), Shell::Bash, bash::NAME, &input);
        assert!(offered.contains(&(command.to_owned(), kind)), "{offered:?}");
        assert!(kind == CommandMatch::Prefix || !offered.contains(&("git checkout".to_owned(), CommandMatch::Prefix)));
    }
}

/// The settings leave a longer rule out when they are read, so it would be gone after a restart.
#[test]
fn a_command_too_long_for_the_settings_is_offered_for_the_session_only() {
    let t = Tree::new();
    let command = |len: usize| format!("my-tool {}", "a".repeat(len - "my-tool ".len()));
    let input = |command: &str| json!({"command": command});
    let rules = Rules::default();
    let (fits, long) = (command(MAX_PATTERN), command(MAX_PATTERN + 1));
    let save = |command: &str| rules.would_save_with_kind(&t.chat(), Shell::Bash, bash::NAME, &input(command));
    let session = |command: &str| rules.would_keep_for_session(&t.chat(), Shell::Bash, &input(command));
    assert_eq!((save(&fits), session(&fits)), (vec![(fits.clone(), CommandMatch::Exact)], None));
    assert_eq!((save(&long), session(&long)), (vec![], Some(long.clone())));
    // A long command of a program with a known start keeps its short rule.
    assert_eq!(save(&format!("echo {long}")), [("echo".to_owned(), CommandMatch::Prefix)]);
    // One that no rule may cover is not offered for the session either.
    assert_eq!(session(&format!("rm -rf {long}")), None);
    let several = format!("{long} && my-tool b");
    let mut rules = Rules::default();
    assert_eq!(rules.would_keep_for_session(&t.chat(), Shell::Bash, &input(&several)), Some(several.clone()));
    rules.add_command_with_kind(&several, CommandMatch::Exact);
    assert!(t.allows(&rules, Shell::Bash, &several) && !t.allows(&rules, Shell::Bash, "my-tool b"));
}
