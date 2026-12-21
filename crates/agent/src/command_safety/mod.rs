//! Knowing a dangerous command, and the plain commands a script is made of (roadmap M2 P2).
//!
//! A saved rule lets a Bash call run unasked only when its script parses into plain commands
//! (words joined by `&&`, `||`, `;` or `|`; no redirections, substitutions or control flow) and
//! nothing in it is dangerous. Both checks are Codex's (`codex/`, Apache-2.0): tree-sitter for
//! bash and for PowerShell, and its list of dangerous commands. Anything they cannot read asks.

mod codex;
pub mod script;

pub use script::{AnalyzedCommand, CwdState, RedirectTarget, ScriptAnalysis, analyze, analyze_with_context};

use codex::is_dangerous_command::{DangerousCommandPlatform, dangerous_command_match_for_platform};

/// The shell the Bash tool runs: PowerShell on Windows, bash elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    PowerShell,
}

impl Shell {
    pub fn here() -> Shell {
        if cfg!(windows) { Shell::PowerShell } else { Shell::Bash }
    }
}

/// What the checks found in one script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The plain commands, each as its words, in order; `None` when the script is more than plain
    /// commands or does not parse.
    pub commands: Option<Vec<Vec<String>>>,
    /// Something in it is dangerous (a forced delete, a URL opened in a browser, ...).
    pub dangerous: bool,
}

/// Pre-branch plain-command check (Codex parser + Codex dangerous list only, without the broad
/// tree-sitter script analyzer). Used for auto-mode fallback and before/after table comparison.
pub fn check_plain_legacy(shell: Shell, script: &str) -> Checked {
    let (invocation, platform) = match shell {
        Shell::Bash => (["bash", "-c", script], DangerousCommandPlatform::Posix),
        Shell::PowerShell => (["powershell", "-Command", script], DangerousCommandPlatform::Windows),
    };
    let invocation: Vec<String> = invocation.iter().map(|s| (*s).to_owned()).collect();
    let mut dangerous = dangerous_command_match_for_platform(&invocation, platform).is_some();
    let commands = match shell {
        Shell::Bash => codex::bash::parse_shell_script_into_commands(script),
        Shell::PowerShell => codex::powershell_tree_sitter::try_parse_powershell_commands(script)
            .filter(|c| codex::is_dangerous_command::powershell_commands_are_independent(script, c)),
    };
    if let Some(commands) = &commands {
        dangerous |= commands.iter().any(|words| dangerous_command_match_for_platform(words, platform).is_some());
    }
    let commands = commands.filter(|c| !c.is_empty());
    Checked { commands, dangerous }
}

pub fn check(shell: Shell, script: &str) -> Checked {
    let mut checked = check_plain_legacy(shell, script);
    if !checked.dangerous && !script.trim().is_empty() {
        checked.dangerous |= script::analyze(shell, script).dangerous.is_some();
    }
    checked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(c: &Checked) -> Vec<String> {
        c.commands.iter().flatten().map(|w| w.join(" ")).collect()
    }

    #[test]
    fn bash_scripts_split_into_plain_commands() {
        let c = check(Shell::Bash, "cargo build --release && cargo test -p core | tail -5");
        assert_eq!(words(&c), ["cargo build --release", "cargo test -p core", "tail -5"]);
        assert!(!c.dangerous);
        assert_eq!(words(&check(Shell::Bash, "echo 'a b' \"c d\"")), ["echo a b c d"]);
    }

    #[test]
    fn bash_scripts_with_more_than_plain_commands_are_not_read() {
        for script in
            ["cargo build > out.txt", "echo $(whoami)", "for f in *; do rm $f; done", "a=1 cargo test", "(cd x)", ""]
        {
            assert_eq!(check(Shell::Bash, script).commands, None, "{script}");
        }
    }

    #[test]
    fn dangerous_bash_is_found_even_where_it_is_not_plain() {
        assert!(check(Shell::Bash, "rm -rf build").dangerous);
        assert!(check(Shell::Bash, "cargo clean && sudo rm -f /etc/hosts").dangerous);
        assert!(check(Shell::Bash, "if true; then rm -rf /; fi").dangerous);
        assert!(!check(Shell::Bash, "rm build/old.txt").dangerous);
    }

    #[test]
    fn powershell_scripts_split_and_dangerous_ones_are_found() {
        let c = check(Shell::PowerShell, "cargo build; cargo test");
        assert_eq!(words(&c), ["cargo build", "cargo test"]);
        assert!(!c.dangerous);
        assert!(check(Shell::PowerShell, "Remove-Item -Recurse -Force build").dangerous);
        assert!(check(Shell::PowerShell, "Start-Process https://example.com").dangerous);
        assert_eq!(check(Shell::PowerShell, "Get-ChildItem | Select-Object Name").commands, None, "pipes stay opaque");
        assert_eq!(check(Shell::PowerShell, "cargo build $env:X").commands, None);
    }
}
