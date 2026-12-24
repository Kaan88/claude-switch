//! Local context for a completed summary. No repository access, no extra writer input.
use crate::shown::{ShownKind, shown_with_pictures};
use oi_kit_provider_types::conversation::Conversation;
use std::fmt::Write;
use std::sync::Arc;

pub(crate) type Active = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

pub(super) fn append(
    out: &mut String,
    history: &Conversation,
    active: Option<&Active>,
    redact: &crate::redact::Redactor,
) {
    let clean = |value: &str| {
        redact.text(value).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect::<String>()
    };
    let jobs = active.map(|read| read()).unwrap_or_default();
    if !jobs.is_empty() {
        out.push_str("\n\n## Still running\n");
        for (id, title) in jobs {
            let _ = writeln!(out, "- {} · {}", clean(&id), clean(&title));
        }
    }
    let mut records = Vec::new();
    // The conversation keeps the original tool exchanges across compactions.
    // Never mine a writer's own account of what git did.
    for row in shown_with_pictures(history, false).into_iter().rev() {
        let ShownKind::Tool { name, input, result: Some((text, false)), .. } = row.kind else { continue };
        if name != crate::tools::bash::NAME {
            continue;
        }
        let Some(command) = input["command"].as_str() else { continue };
        collect(crate::command_safety::Shell::here(), command, &text, &clean, &mut records);
        if records.len() == 24 {
            break;
        }
    }
    if !records.is_empty() {
        out.push_str("\n\n## Recent Git records\n");
        for record in records {
            let _ = writeln!(out, "- {record}");
        }
    }
}

fn collect(
    shell: crate::command_safety::Shell,
    command: &str,
    text: &str,
    clean: &impl Fn(&str) -> String,
    records: &mut Vec<String>,
) {
    use crate::command_safety::{Shell, check_plain_legacy};
    // A pipeline can rewrite the output. A fallback may never have run.
    if command.contains('|') || command.len() > 64 * 1024 {
        return;
    }
    let Some(commands) = check_plain_legacy(shell, command).commands else { return };
    let mut remember = |kind: &str, value: &str| {
        let value = clean(value);
        let record = format!("{kind} {value}");
        if !value.is_empty() && records.len() < 24 && !records.contains(&record) {
            records.push(record);
        }
    };
    let mut git = None;
    let mut mixed = false;
    let mut unknown_command = false;
    // The parser has ruled out control flow and we already excluded pipes
    // and alternatives. Only an uninterrupted && chain proves earlier exits.
    // A quoted separator can make us omit a record, never invent one.
    let all_required = !command.contains([';', '\r', '\n']) && command.contains("&&");
    for (index, words) in commands.iter().enumerate() {
        let mut words = words.iter().map(String::as_str);
        let Some(program) = words.next() else { return };
        if program != "git"
            && !(shell == Shell::PowerShell
                && (program.eq_ignore_ascii_case("git") || program.eq_ignore_ascii_case("git.exe")))
        {
            // Other commands may print arbitrary lines indistinguishable from git's.
            unknown_command |= !matches!(program, "cd" | "true")
                && !(shell == Shell::PowerShell && program.eq_ignore_ascii_case("Set-Location"));
            continue;
        }
        let mut sub = words.next();
        let mut cwd = None;
        if sub == Some("-C") {
            cwd = words.next();
            sub = words.next();
        }
        let Some(sub) = sub else { return };
        if !matches!(
            sub,
            "worktree" | "status" | "log" | "rev-parse" | "branch" | "commit" | "switch" | "checkout" | "show"
        ) {
            return;
        }
        let args = words.collect::<Vec<_>>();
        if sub == "worktree" && args.first() == Some(&"add") {
            // A background acknowledgement has no exit status. An unknown
            // earlier command could have exited the shell before reaching Git.
            if unknown_command
                || (!all_required && index + 1 != commands.len())
                || text.starts_with(crate::tools::shells::STARTED)
                || text.contains(crate::tools::shells::MOVED)
            {
                mixed = true;
                continue;
            }
            // Git also accepts -b after the path. A second positional argument
            // would be the commit to check out, never another worktree.
            let mut path = None;
            let mut branch = None;
            let mut options = args.iter().skip(1).copied();
            while let Some(word) = options.next() {
                match word {
                    "-b" | "-B" => branch = options.next(),
                    "--detach" | "-d" | "--force" | "-f" | "--no-checkout" | "--lock" => {}
                    s if s.starts_with('-') => break,
                    _ if path.is_none() => path = Some(word),
                    _ => break,
                }
            }
            if let Some(path) = path {
                remember("Worktree", path);
                if let Some(branch) = branch {
                    remember("Branch", branch);
                }
            }
        }
        if let Some(dir) = cwd {
            remember("Worktree", dir);
        }
        mixed |= git.replace((sub, args)).is_some();
    }
    // There are no output boundaries in a combined shell result. Keep only
    // explicit arguments in that case, never another command's apparent branch.
    let Some((sub, args)) = git.filter(|_| !mixed && !unknown_command) else { return };
    let hash = |word: &str| (7..=64).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_hexdigit());
    let branch = |name: &str| !name.is_empty() && !name.contains(char::is_whitespace) && !name.starts_with('(');
    for line in text.lines().take(100) {
        let line = line.trim_end();
        match sub {
            "worktree" if args.first() == Some(&"list") => {
                if let Some(dir) = line.strip_prefix("worktree ") {
                    remember("Worktree", dir);
                } else if let Some(name) = line.strip_prefix("branch refs/heads/") {
                    remember("Branch", name);
                } else if let Some(id) = line.strip_prefix("HEAD ").filter(|id| hash(id)) {
                    remember("Commit", id);
                } else if let Some((path, tail)) = line.strip_suffix(']').and_then(|s| s.rsplit_once(" ["))
                    && let Some((path, commit)) = path.trim_end().rsplit_once(' ')
                    && hash(commit)
                {
                    remember("Worktree", path.trim_end());
                    remember("Branch", tail);
                    remember("Commit", commit);
                }
            }
            "status" => {
                if let Some(name) = line.strip_prefix("On branch ").filter(|b| branch(b)) {
                    remember("Branch", name)
                }
            }
            "branch" if !args.iter().any(|s| s.starts_with("--format")) => {
                let name = if args.contains(&"--show-current") { Some(line) } else { line.strip_prefix("* ") };
                if let Some(name) = name.filter(|b| branch(b)) {
                    remember("Branch", name)
                }
            }
            "rev-parse" if args.contains(&"--abbrev-ref") && branch(line) && line != "HEAD" => remember("Branch", line),
            "rev-parse" if hash(line) => remember("Commit", line),
            "switch" | "checkout" => {
                if let Some(name) = line
                    .strip_prefix("Switched to ")
                    .and_then(|s| s.split_once("branch '"))
                    .and_then(|(_, s)| s.strip_suffix('\''))
                {
                    remember("Branch", name);
                }
            }
            "commit" => {
                if let Some((head, _)) = line.strip_prefix('[').and_then(|s| s.split_once(']'))
                    && let Some((name, commit)) = head.rsplit_once(' ')
                    && hash(commit)
                {
                    let name = name.trim_end_matches(" (root-commit)");
                    if branch(name) {
                        remember("Branch", name);
                    }
                    remember("Commit", commit);
                }
            }
            "log" | "show" if !args.iter().any(|a| a.starts_with("--format") || a.starts_with("--pretty")) => {
                let id = if args.contains(&"--oneline") { Some(line) } else { line.strip_prefix("commit ") };
                if let Some(id) = id.and_then(|s| s.split(' ').next()).filter(|id| hash(id)) {
                    remember("Commit", id);
                }
            }
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_safety::Shell::{self, *};
    fn facts(shell: Shell, command: &str, text: &str) -> Vec<String> {
        let mut records = Vec::new();
        collect(shell, command, text, &str::to_owned, &mut records);
        records
    }
    #[test]
    fn powershell_git_keeps_backslashes() {
        assert_eq!(
            facts(PowerShell, r"git -C C:\work\repo status", "On branch main"),
            [r"Worktree C:\work\repo", "Branch main"]
        );
    }
    #[test]
    fn stars_are_branches_only_in_branch_output() {
        assert!(facts(Bash, "git log --graph", "* message here").is_empty());
        assert!(facts(Bash, "git log", "    * message").is_empty());
        assert_eq!(facts(Bash, "git branch", "* main"), ["Branch main"]);
    }
    #[test]
    fn git_after_a_directory_change_or_separator() {
        for (shell, command) in
            [(Bash, "cd repo && git status"), (PowerShell, r"cd C:\repo; git status"), (Bash, "true; git status")]
        {
            assert!(facts(shell, command, "On branch topic").contains(&"Branch topic".into()), "{command}");
        }
        assert!(facts(Bash, "echo '* fake'; git log --graph", "* fake").is_empty());
    }
    #[test]
    fn bash_worktree_arguments_require_proven_success() {
        worktree_success(Bash);
    }

    #[test]
    fn powershell_worktree_arguments_require_proven_success() {
        worktree_success(PowerShell);
    }

    #[test]
    fn no_worktree_record_before_the_command_finishes() {
        use crate::tools::shells::{MOVED, STARTED};
        for text in [format!("{STARTED}one"), format!("Command {MOVED}two")] {
            assert!(facts(Bash, "git worktree add ../x", &text).is_empty());
        }
    }

    #[test]
    fn a_shell_can_exit_successfully_before_reaching_git() {
        assert!(facts(Bash, "exit 0; git worktree add ../x", "").is_empty());
    }

    fn worktree_success(shell: Shell) {
        let add = "git worktree add ../x -b feat";
        for tail in ["; git status", "\ngit status", " || git status", " | git status", " && git status; true"] {
            let cmd = format!("{add}{tail}");
            assert!(facts(shell, &cmd, "On branch main").is_empty(), "{shell:?} {cmd}");
        }
        for cmd in [
            add.into(),
            format!("{add} && git status"),
            format!("git status; {add}"),
            format!("git status && git branch && {add}"),
            format!("cd repo && {add}"),
        ] {
            let got = facts(shell, &cmd, "");
            assert!(
                got.contains(&"Worktree ../x".into()) && got.contains(&"Branch feat".into()),
                "{shell:?} {cmd} {got:?}"
            );
        }
        assert!(facts(shell, "git -C repo worktree add -b feat ../x; git status", "").is_empty());
    }
}
