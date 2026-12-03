//! Claude Code hooks for the agent-chosen rollover (`rollover::Mode::Agent`, owner 2026-12-01).
//!
//! Only tabs Switch starts in that mode get them, and only for their own process: the launch adds
//! `--settings` with a file of two hooks (PostToolUse and Stop) that run this program in exec
//! form, and `--append-system-prompt` with the static rule (`rollover::rule`). Nothing is written
//! into an account's or the user's settings. Recorded with Claude Code 2.1.333 on 2026-12-01:
//! hooks from `--settings` run (shell and exec form), PostToolUse's `additionalContext` reaches
//! the model, and its `continue: false` stops the turn after the tool's result (recorded as a
//! `hook_stopped_continuation` attachment; the Stop hook then does not run). Claude Code's docs
//! say hooks also run inside subagents, with `agent_id` in the input: the hooks stay silent there.
//!
//! The watcher (`auto_handover`) leaves one small file per hint and session in the state folder
//! beside config.json; the hook that acts on a hint takes it (renames, reads, removes), so each
//! is said once. `claude-switch.exe` is a windowed program: Claude Code runs it with pipes, which
//! it writes its one line to.
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use claude_switch_core::Roots;
use claude_switch_core::rollover::{self, Hint, HookEvent};

/// The subcommand Claude Code runs: `claude-switch rollover-hook <post|stop> <state folder>`.
pub const COMMAND: &str = "rollover-hook";
const HOOKS_FILE: &str = "hooks.json";

/// Runs one hook: reads Claude Code's JSON on stdin and prints the reply, if any. Never fails
/// loudly (a hook's error would show in the session): any problem prints nothing and exits 0.
pub fn entry(mut args: impl Iterator<Item = String>) -> i32 {
    let event = match args.next().as_deref() {
        Some("post") => HookEvent::PostToolUse,
        Some("stop") => HookEvent::Stop,
        _ => return 0,
    };
    let Some(dir) = args.next().map(PathBuf::from) else { return 0 };
    let mut input = String::new();
    if std::io::stdin().take(4 << 20).read_to_string(&mut input).is_err() {
        return 0;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&input) else { return 0 };
    if let Some(reply) = rollover::hook_reply(event, &value, |session, hint| take(&dir, session, hint)) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
    0
}

/// The folder of the hooks file and the hints, beside config.json.
pub fn state_dir(roots: &Roots) -> Option<PathBuf> {
    Some(roots.config_file().parent()?.join("rollover"))
}

fn file(dir: &Path, session: &str, hint: Hint) -> Option<PathBuf> {
    claude_switch_core::launch::validate_session_id(session).ok()?;
    Some(dir.join(format!("{session}.{}", hint.extension())))
}

/// Takes a hint: renamed first, so two hooks at once (parallel tool calls) take it once.
fn take(dir: &Path, session: &str, hint: Hint) -> Option<String> {
    let path = file(dir, session, hint)?;
    let claimed = dir.join(format!("{session}.{}.taken-{}", hint.extension(), std::process::id()));
    std::fs::rename(&path, &claimed).ok()?;
    let text = claude_switch_core::read_bounded(&claimed, 4096).ok();
    let _ = std::fs::remove_file(&claimed);
    Some(String::from_utf8_lossy(&text?).into_owned())
}

/// Leaves `hint` with `text` for `session`'s hooks.
pub fn leave(dir: &Path, session: &str, hint: Hint, text: &str) -> std::io::Result<()> {
    let path = file(dir, session, hint).ok_or_else(|| std::io::Error::other("not a session ID"))?;
    std::fs::create_dir_all(dir)?;
    let partial = path.with_extension(format!("{}.part", hint.extension()));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, &path)
}

/// Whether `hint` still waits for `session`'s hooks (no hook took it yet).
pub fn waiting(dir: &Path, session: &str, hint: Hint) -> bool {
    file(dir, session, hint).is_some_and(|path| path.is_file())
}

/// Takes `hint` back, unsaid.
pub fn withdraw(dir: &Path, session: &str, hint: Hint) {
    if let Some(path) = file(dir, session, hint) {
        let _ = std::fs::remove_file(path);
    }
}

/// Takes every hint for `session` back (it rolled over, or was asked about with the dialog).
pub fn forget(dir: &Path, session: &str) {
    for hint in Hint::ALL {
        withdraw(dir, session, hint);
    }
}

/// Left files older than this are removed at the first launch of a run: a claim a hook left when
/// it was killed (`.taken-<pid>`), a write cut short (`.part`), and a hint no hook took for a day.
/// Younger ones may belong to another window's tab.
const STALE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
const ORPHAN: std::time::Duration = std::time::Duration::from_secs(60);

/// Removes what is left over in the state folder (review F67): see [`STALE`].
fn prune(dir: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let hint = Hint::ALL.iter().any(|hint| name.ends_with(&format!(".{}", hint.extension())));
        let orphan = name.contains(".taken-") || name.ends_with(".part");
        let limit = match (orphan, hint) {
            (true, _) => ORPHAN,
            (false, true) => STALE,
            (false, false) => continue,
        };
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age >= limit));
        if old && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The `--settings` JSON for a tab: the two hooks, running `exe` in exec form (no shell, so no
/// quoting and no Git Bash or PowerShell differences).
fn settings(exe: &Path, dir: &Path) -> String {
    let hook = |event: &str| {
        serde_json::json!([{ "hooks": [{
            "type": "command",
            "command": exe.to_string_lossy(),
            "args": [COMMAND, event, dir.to_string_lossy()],
            "timeout": 10,
        }]}])
    };
    let mut post = hook("post");
    post[0]["matcher"] = "*".into();
    serde_json::json!({ "hooks": { "PostToolUse": post, "Stop": hook("stop") } }).to_string()
}

/// Writes the hooks file (when it differs) and gives `launch` the hooks and the rule. The options
/// go before a `--` that ends them. False when the file cannot be written: the tab then runs
/// without hooks (the agent mode still works, asking for the note at the threshold).
pub fn add_to_launch(launch: &mut claude_switch_core::Launch, dir: &Path, exe: &Path, new_tab: bool) -> bool {
    static PRUNED: std::sync::Once = std::sync::Once::new();
    PRUNED.call_once(|| prune(dir, std::time::SystemTime::now()));
    let path = dir.join(HOOKS_FILE);
    let text = settings(exe, dir);
    let current = claude_switch_core::read_bounded(&path, 64 * 1024).ok();
    if current.as_deref() != Some(text.as_bytes())
        && std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, &text)).is_err()
    {
        return false;
    }
    let options = [
        "--settings".to_owned(),
        path.to_string_lossy().into_owned(),
        "--append-system-prompt".to_owned(),
        rollover::rule(new_tab),
    ];
    let at = launch.args.iter().position(|arg| arg == "--").unwrap_or(launch.args.len());
    launch.args.splice(at..at, options);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "aaaaaaaa-0000-4000-8000-000000000001";

    #[test]
    fn a_hint_left_is_taken_once_and_a_bad_session_names_no_file() {
        let dir = std::env::temp_dir().join(format!("cs-rollover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        leave(&dir, S, Hint::Line, "window open").unwrap();
        assert!(waiting(&dir, S, Hint::Line));
        assert_eq!(take(&dir, S, Hint::Line).as_deref(), Some("window open"));
        assert!(!waiting(&dir, S, Hint::Line));
        assert_eq!(take(&dir, S, Hint::Line), None);
        assert!(leave(&dir, "../x", Hint::Line, "x").is_err());
        leave(&dir, S, Hint::Ask, "97").unwrap();
        leave(&dir, S, Hint::Force, "").unwrap();
        forget(&dir, S);
        assert!(Hint::ALL.iter().all(|hint| !waiting(&dir, S, *hint)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftovers_are_pruned_and_young_or_foreign_files_stay() {
        let dir = std::env::temp_dir().join(format!("cs-rollover-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        leave(&dir, S, Hint::Force, "").unwrap();
        std::fs::write(dir.join(format!("{S}.ask.taken-42")), "97").unwrap();
        std::fs::write(dir.join(format!("{S}.line.part")), "x").unwrap();
        std::fs::write(dir.join(HOOKS_FILE), "{}").unwrap();
        let now = std::time::SystemTime::now();
        prune(&dir, now);
        assert!(waiting(&dir, S, Hint::Force), "a young hint may be another window's");
        assert!(dir.join(format!("{S}.ask.taken-42")).is_file());
        prune(&dir, now + ORPHAN);
        assert!(!dir.join(format!("{S}.ask.taken-42")).exists() && !dir.join(format!("{S}.line.part")).exists());
        assert!(waiting(&dir, S, Hint::Force));
        prune(&dir, now + STALE);
        assert!(!waiting(&dir, S, Hint::Force), "a hint no hook took for a day");
        assert!(dir.join(HOOKS_FILE).is_file(), "the hooks file stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_launch_gets_the_hooks_and_the_rule_before_the_prompt_boundary() {
        let dir = std::env::temp_dir().join(format!("cs-rollover-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = Path::new("C:/Program Files/Claude Switch/claude-switch.exe");
        let mut launch = claude_switch_core::launch::shell(Path::new("C:/"));
        launch.args = vec!["--session-id".into(), "x".into(), "--".into(), "## Handover".into()];
        assert!(add_to_launch(&mut launch, &dir, exe, false));
        assert_eq!(launch.args[2], "--settings");
        assert_eq!(launch.args[4], "--append-system-prompt");
        assert!(launch.args[5].contains("Write the ready line even if"));
        assert_eq!(launch.args[6..], ["--".to_owned(), "## Handover".to_owned()]);
        let mut other = claude_switch_core::launch::shell(Path::new("C:/"));
        assert!(add_to_launch(&mut other, &dir, exe, true));
        assert!(other.args.iter().any(|arg| arg.contains("Wait until background work you started has finished")));
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(HOOKS_FILE)).unwrap()).unwrap();
        let post = &written["hooks"]["PostToolUse"][0];
        assert_eq!(post["matcher"], "*");
        assert_eq!(post["hooks"][0]["command"], exe.to_string_lossy().as_ref());
        assert_eq!(post["hooks"][0]["args"][0], COMMAND);
        assert_eq!(post["hooks"][0]["args"][1], "post");
        assert_eq!(written["hooks"]["Stop"][0]["hooks"][0]["args"][1], "stop");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
