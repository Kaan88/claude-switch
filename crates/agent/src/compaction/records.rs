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
        let Some(words) = shlex::split(command) else { continue };
        let mut words = words.iter().map(String::as_str);
        if words.next() != Some("git") {
            continue;
        }
        let mut sub = words.next();
        let mut cwd = None;
        if sub == Some("-C") {
            cwd = words.next();
            sub = words.next();
        }
        let Some(sub) = sub else { continue };
        let args = words.collect::<Vec<_>>();
        if !matches!(
            sub,
            "worktree" | "status" | "log" | "rev-parse" | "branch" | "commit" | "switch" | "checkout" | "show"
        ) {
            continue;
        }
        let mut remember = |kind: &str, value: &str| {
            let value = clean(value);
            let record = format!("{kind} {value}");
            if !value.is_empty() && records.len() < 24 && !records.contains(&record) {
                records.push(record);
            }
        };
        if let Some(dir) = cwd {
            remember("Worktree", dir);
        }
        if sub == "worktree" && args.first() == Some(&"add") {
            let mut args = args.iter();
            while let Some(word) = args.next() {
                match *word {
                    "-b" | "-B" => {
                        if let Some(branch) = args.next() {
                            remember("Branch", branch)
                        }
                    }
                    s if s.starts_with('-') => {}
                    path => {
                        remember("Worktree", path);
                        break;
                    }
                }
            }
        }
        for line in text.lines().take(100) {
            let line = line.trim();
            let hash = |word: &str| (7..=64).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_hexdigit());
            if let Some(dir) = line.strip_prefix("worktree ") {
                remember("Worktree", dir);
            } else if let Some(branch) = line
                .strip_prefix("branch refs/heads/")
                .or_else(|| line.strip_prefix("On branch "))
                .or_else(|| line.strip_prefix("* "))
            {
                remember("Branch", branch);
            } else if let Some(rest) = line
                .strip_prefix("Switched to ")
                .and_then(|s| s.split_once("branch '"))
                .and_then(|(_, s)| s.strip_suffix('\''))
            {
                remember("Branch", rest);
            } else if sub == "branch" && args.contains(&"--show-current")
                || sub == "rev-parse" && args.contains(&"--abbrev-ref")
            {
                remember("Branch", line);
            } else if let Some((head, _)) = line.strip_prefix('[').and_then(|s| s.split_once(']'))
                && let Some((branch, commit)) = head.rsplit_once(' ')
                && hash(commit)
            {
                remember("Branch", branch.trim_end_matches(" (root-commit)"));
                remember("Commit", commit);
            } else {
                let mut parts = line.split_whitespace();
                let first = parts.next().unwrap_or("");
                let second = parts.next().unwrap_or("");
                if hash(first) {
                    remember("Commit", first);
                } else if hash(second) && matches!(first, "HEAD" | "commit") {
                    remember("Commit", second);
                } else if sub == "worktree"
                    && let Some((path, tail)) = line.rsplit_once(" [")
                    && let Some((path, commit)) = path.trim().rsplit_once(' ')
                    && hash(commit)
                {
                    remember("Worktree", path);
                    remember("Branch", tail.trim_end_matches(']'));
                    remember("Commit", commit);
                }
            }
        }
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
