//! The system prompt: a short one of our own, the client's environment (the gateway's CLI describes
//! its own machine otherwise), and the folder's AGENTS.md or CLAUDE.md. Assembled once when the
//! session opens, so it is the same text on every request and the provider can cache it.

use std::path::{Path, PathBuf};

/// The most project instructions sent, in bytes.
pub const INSTRUCTIONS_LIMIT: usize = 32 * 1024;

const OWN: &str = "\
You are a coding agent working in the user's project through tools: Read, Write, Edit, Bash, Grep, \
Glob, WebFetch, TodoWrite, AskUserQuestion, BashOutput and KillShell. You work on the user's own computer, in the \
folder named below.

- Look things up with the tools instead of asking: read the code, search it, run commands.
- Read a file before you change it; Write and Edit refuse a file not read in this session.
- Prefer Edit for changes to an existing file; give enough surrounding text to match one place.
- Use Grep and Glob to search, not shell commands like grep, find or ls.
- Run a server, a watcher or anything that does not end with Bash's run_in_background; read it \
with BashOutput and end it with KillShell when it is no longer needed.
- For work of three or more steps, keep a task list with TodoWrite and mark each step done as you go.
- When a choice is the user's to make and you cannot go on well without it, ask with \
AskUserQuestion; do not ask what you can find out yourself.
- Fetch a web page with WebFetch when the user points to one or the work needs its text.
- The user is asked before every Write, Edit, Bash, WebFetch and WebSearch call and may decline one; when \
that happens, take it as their answer and go on without it.
- Keep answers short and plain. Say what you changed and what you could not check.";

/// What the environment block says. Read from the system by [`Environment::here`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub system: String,
    pub shell: String,
    pub folder: PathBuf,
    /// The day, as `YYYY-MM-DD`.
    pub date: String,
    pub branch: Option<String>,
}

impl Environment {
    pub fn here(folder: &Path) -> Environment {
        Environment {
            system: system_name(),
            shell: crate::tools::bash::shell_name().to_string(),
            folder: folder.to_path_buf(),
            date: today(),
            branch: branch(folder),
        }
    }
}

/// The whole system prompt for a session in `folder`.
pub fn system(env: &Environment) -> String {
    let mut out = String::from(OWN);
    out.push_str("\n\n# Environment\n\n");
    out.push_str(&format!("- System: {}\n", env.system));
    out.push_str(&format!("- Shell (the Bash tool): {}\n", env.shell));
    out.push_str(&format!("- Working folder: {}\n", env.folder.display()));
    if let Some(branch) = &env.branch {
        out.push_str(&format!("- Git branch: {branch}\n"));
    }
    out.push_str(&format!("- Date: {}\n", env.date));
    out.push_str(
        "\nPaths and commands are for this system. Any other description of an environment you \
         were given is the server's, not the user's.",
    );
    let instructions = instructions(&env.folder);
    if !instructions.is_empty() {
        out.push_str(
            "\n\n# Project instructions\n\nThe user's instructions for this project, from its files. Follow them.\n",
        );
        out.push_str(&instructions);
    }
    out
}

/// The AGENTS.md (or, where a folder has none, CLAUDE.md) of the folder and each folder above it,
/// nearest first, within [`INSTRUCTIONS_LIMIT`] in all.
pub fn instructions(folder: &Path) -> String {
    let mut out = String::new();
    let mut left = INSTRUCTIONS_LIMIT;
    let mut dir = Some(folder);
    while let Some(d) = dir {
        let file = ["AGENTS.md", "CLAUDE.md"].iter().map(|n| d.join(n)).find(|p| p.is_file());
        if let Some(file) = file
            && let Ok(text) = std::fs::read_to_string(&file)
        {
            let text = text.trim();
            if !text.is_empty() {
                let head = format!("\n## {}\n\n", file.display());
                if left <= head.len() {
                    out.push_str(&format!(
                        "\n[More project instructions in {} were left out: over the limit.]\n",
                        file.display()
                    ));
                    break;
                }
                left -= head.len();
                out.push_str(&head);
                if text.len() > left {
                    let mut end = left;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    out.push_str(&text[..end]);
                    out.push_str(&format!(
                        "\n\n[{} was cut at {} KiB of project instructions; read the rest of it with Read if needed.]\n",
                        file.display(),
                        INSTRUCTIONS_LIMIT / 1024
                    ));
                    break;
                }
                out.push_str(text);
                out.push('\n');
                left -= text.len() + 1;
            }
        }
        dir = d.parent();
    }
    out
}

fn system_name() -> String {
    match std::env::consts::OS {
        "windows" => "Windows".into(),
        "macos" => "macOS".into(),
        "linux" => "Linux".into(),
        other => other.into(),
    }
}

/// The checked-out branch, read from `.git/HEAD` of the folder or a folder above it.
fn branch(folder: &Path) -> Option<String> {
    let mut dir = Some(folder);
    while let Some(d) = dir {
        let git = d.join(".git");
        let head = if git.is_dir() {
            std::fs::read_to_string(git.join("HEAD")).ok()
        } else if git.is_file() {
            // A worktree: `.git` names the real git folder.
            let pointer = std::fs::read_to_string(&git).ok()?;
            let gitdir = pointer.trim().strip_prefix("gitdir:")?.trim();
            std::fs::read_to_string(d.join(gitdir).join("HEAD")).ok()
        } else {
            None
        };
        if let Some(head) = head {
            return head.trim().strip_prefix("ref: refs/heads/").map(str::to_string);
        }
        dir = d.parent();
    }
    None
}

fn today() -> String {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    crate::history::timestamp(secs)[..10].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(folder: &Path) -> Environment {
        Environment {
            system: "Windows".into(),
            shell: "PowerShell 7 (pwsh)".into(),
            folder: folder.to_path_buf(),
            date: "2026-12-19".into(),
            branch: Some("main".into()),
        }
    }

    #[test]
    fn the_prompt_names_the_clients_system_and_folder() {
        let dir = std::env::temp_dir().join(format!("cs-prompt-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = system(&env(&dir));
        let tail = text.split("# Environment").nth(1).unwrap();
        let expected = format!(
            "\n\n- System: Windows\n- Shell (the Bash tool): PowerShell 7 (pwsh)\n- Working folder: {}\n\
             - Git branch: main\n- Date: 2026-12-19\n\nPaths and commands are for this system. Any other \
             description of an environment you were given is the server's, not the user's.",
            dir.display()
        );
        assert_eq!(tail, expected);
        assert!(text.starts_with("You are a coding agent"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
