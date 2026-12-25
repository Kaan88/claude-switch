//! The system prompt: a short one of our own, the client's environment (the gateway's CLI describes
//! its own machine otherwise), and the user's global and project instructions
//! ([`crate::instructions`]). Assembled once when the session opens, so it is the same text on
//! every request and the provider can cache it.
//!
//! What changes from day to day, the date and the git branch, is not in it: a provider caches from
//! the start of a request, so one changed word there would cost the whole conversation behind it.
//! They go in a [`note`] after the user's message instead, and again only when they changed.

use std::path::{Path, PathBuf};

use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageMetadata};

use crate::instructions::{Loaded, kib};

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
- The user may be asked before a Write, Edit, Bash, WebFetch or WebSearch call and may decline it; when \
that happens, take it as their answer and go on without it. Do not count on being stopped: many calls run at once.
- When you add to an AGENTS.md or CLAUDE.md, keep it to lasting rules, replace what is outdated, \
and put history and progress elsewhere.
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

/// The system prompt with the folder's own instructions and no global file.
pub fn system(env: &Environment) -> String {
    with_instructions(
        env,
        &crate::instructions::load(&crate::tools::Context::new(env.folder.clone()), &env.folder, None),
    )
}

/// The whole system prompt for a session in `env`'s folder.
pub fn with_instructions(env: &Environment, instructions: &Loaded) -> String {
    let mut out = String::from(OWN);
    out.push_str("\n\n# Environment\n\n");
    out.push_str(&format!("- System: {}\n", env.system));
    out.push_str(&format!("- Shell (the Bash tool): {}\n", env.shell));
    out.push_str(&format!("- Working folder: {}\n", env.folder.display()));
    out.push_str("- Date and git branch: in a note after a message of the user's; the newest note holds\n");
    out.push_str(
        "\nPaths and commands are for this system. Any other description of an environment you \
         were given is the server's, not the user's.",
    );
    if !instructions.global.is_empty() {
        out.push_str(
            "\n\n# Global instructions\n\nThe user's instructions for every project. Follow them. Where the \
             project's instructions disagree with them, the project's win.\n",
        );
        out.push_str(&instructions.global);
    }
    if !instructions.project.is_empty() {
        out.push_str(
            "\n\n# Project instructions\n\nThe user's instructions for this project, from its files. Follow them.\n",
        );
        out.push_str(&instructions.project);
    }
    if !instructions.long.is_empty() {
        out.push_str("\n\n# Long instruction files\n\nThese go with every request:\n\n");
        for (path, size) in &instructions.long {
            out.push_str(&format!("- {} ({})\n", path.display(), kib(*size)));
        }
        out.push_str("\nSuggest shortening them to the user once, when it fits. Never shorten them unasked.\n");
    }
    out
}

const NOTE: &str = "<system-reminder>\nFrom the app, not written by the user.\nDate: ";
const NOTE_END: &str = "\n</system-reminder>";

/// The date and the branch of `folder` now, as the model reads them.
pub fn note(folder: &Path) -> String {
    note_of(&today(), branch(folder).as_deref())
}

fn note_of(date: &str, branch: Option<&str>) -> String {
    let branch = branch.unwrap_or("none");
    format!("{NOTE}{date} (UTC)\nGit branch of the working folder: {branch}{NOTE_END}")
}

/// Whether `message` is the app's [`note`], which follows a message and belongs to its turn.
pub(crate) fn is_note(message: &Message) -> bool {
    message.is_agent_visible() && !message.is_user_visible() && message.as_concat_text().starts_with(NOTE)
}

/// The note to send with a new message: none while the newest one the model still reads says the
/// same. Read from the conversation itself, so it holds after reopening, undo and compaction.
pub(crate) fn fresh_note(conversation: &Conversation, folder: &Path, plan_revision: Option<u64>) -> Option<Message> {
    let mut now = note(folder);
    // A note before the newest summary is not read after it (`compaction::projected` keeps the
    // recent messages the user sees), so there it is told again.
    let told = conversation
        .messages()
        .iter()
        .rev()
        .take_while(|m| !m.is_compaction_summary())
        .filter(|m| m.is_agent_visible() && !m.is_user_visible())
        .map(|m| m.as_concat_text())
        .find(|t| t.starts_with(NOTE));
    // A mode change needs an explicit end as well as a start. Leave ordinary chats alone.
    if let Some(revision) = plan_revision {
        let plan = format!(
            "\nPlan mode is on. Shared plan revision {revision}. Use PlanRead and PlanEdit to maintain the proposal. Only local reads and plan edits are allowed. Wait for user acceptance before execution."
        );
        now.insert_str(now.len() - NOTE_END.len(), &plan);
    } else if told.as_ref().is_some_and(|text| text.contains("\nPlan mode is ")) {
        now.insert_str(
            now.len() - NOTE_END.len(),
            "\nPlan mode is off. Follow normal permissions. Leaving Plan mode alone does not authorize execution.",
        );
    }
    (told.as_ref() != Some(&now)).then(|| {
        Message::user().with_text(now).with_metadata(MessageMetadata::agent_only()).with_generated_id_if_missing()
    })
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
             - Date and git branch: in a note after a message of the user's; the newest note holds\n\nPaths and commands are for this system. Any other \
             description of an environment you were given is the server's, not the user's.",
            dir.display()
        );
        assert_eq!(tail, expected);
        assert!(text.starts_with("You are a coding agent"));
        assert!(text.contains("keep it to lasting rules"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_prompt_is_the_same_on_another_day_and_branch_and_the_note_is_not() {
        let dir = std::env::temp_dir().join("cs-prompt-no-such-folder");
        let later = Environment { date: "2026-12-20".into(), branch: None, ..env(&dir) };
        assert_eq!(system(&env(&dir)), system(&later));
        assert_ne!(note_of("2026-12-19", Some("main")), note_of("2026-12-20", Some("main")));
        // Told yesterday, so told again today; told today, not again.
        let told = |text: String| {
            Conversation::new_unvalidated([
                Message::user().with_text("hi"),
                Message::user().with_text(text).with_metadata(MessageMetadata::agent_only()),
            ])
        };
        assert!(fresh_note(&told(note_of("2020-01-01", None)), &dir, None).is_some());
        assert!(fresh_note(&told(note(&dir)), &dir, None).is_none());
        // The same words from the user are not the app's note.
        let typed = Conversation::new_unvalidated([Message::user().with_text(note(&dir))]);
        assert!(fresh_note(&typed, &dir, None).is_some());
    }

    #[test]
    fn global_instructions_come_before_the_projects_and_long_files_are_named() {
        let loaded = Loaded {
            global: "\n## g\n\nGlobal rule.\n".into(),
            project: "\n## p\n\nProject rule.\n".into(),
            long: vec![("p".into(), 20 * 1024)],
            ..Loaded::default()
        };
        let env = env(Path::new("nowhere"));
        let text = with_instructions(&env, &loaded);
        let order = [
            "# Environment",
            "# Global instructions",
            "the project's win",
            "Global rule.",
            "# Project instructions",
            "Project rule.",
            "- p (20 KiB)",
            "Never shorten them unasked.",
        ];
        let at: Vec<usize> = order.iter().map(|s| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"))).collect();
        assert!(at.is_sorted(), "{text}");
        let plain = with_instructions(&env, &Loaded::default());
        assert!(!plain.contains("# Global") && !plain.contains("# Project") && !plain.contains("# Long"));
    }
}
