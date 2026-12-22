//! What Sandbox mode runs unasked because the sandbox holds it: programs are looked for by name.

use std::path::Path;

use super::{LEAVE_SANDBOX, RUNNERS, program_name};
use crate::command_safety::{self, Shell};
use crate::path_policy::EnvView;

/// Of [`super::LEAVE_SANDBOX`] what is also a program on Windows. There `kill` is PowerShell's
/// own, which reaches no process outside the container.
const LEAVE_ON_WINDOWS: &[&str] = &["docker", "podman", "nerdctl", "kubectl"];

/// Of [`super::LEAVE_SANDBOX`] what is also an everyday word or a function in code: not looked for
/// in the arguments of an interpreter.
const EVERYDAY: &[&str] = &["open", "kill", "security", "gio"];

/// Of [`super::RUNNERS`] those whose other programs the analysis finds by itself, or that run none.
const PLAIN_RUNNERS: &[&str] = &["find", "fd", "awk", "gawk", "mawk", "sed", "gsed", "tee"];

/// Whether a script runs a program that reaches past the sandbox, or may do so.
pub(super) fn leaves(shell: Shell, script: &str, cwd: &Path, env: &EnvView) -> bool {
    let list = if shell == Shell::PowerShell { LEAVE_ON_WINDOWS } else { LEAVE_SANDBOX };
    let analysis = command_safety::analyze_with_context(shell, script, cwd, env);
    let any_word = |except: &[&str]| {
        script.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\'))).any(|w| {
            let name = program_name(w);
            list.contains(&name.as_str()) && !except.contains(&name.as_str())
        })
    };
    if analysis.unanalyzable.is_some() {
        return any_word(&[]);
    }
    let programs: Vec<String> =
        analysis.commands.iter().filter_map(|c| c.words.first()).map(|w| program_name(w)).collect();
    if programs.iter().any(|p| list.contains(&p.as_str())) {
        return true;
    }
    let runs_code =
        |p: &String| (RUNNERS.contains(&p.as_str()) || p.starts_with("python")) && !PLAIN_RUNNERS.contains(&p.as_str());
    programs.iter().any(runs_code) && any_word(EVERYDAY)
}

#[cfg(test)]
mod tests {
    use super::super::Rules;
    use super::*;
    use crate::sandbox::Availability;
    use crate::sandbox::testing::SandboxOverride;
    use serde_json::json;

    fn sandbox_mode() -> Rules {
        Rules { auto: true, sandbox_mode: true, ..Rules::default() }
    }

    fn asks(rules: &Rules, cwd: &Path, shell: Shell, script: &str) -> bool {
        !rules.allows(cwd, shell, "Bash", &json!({"command": script}))
    }

    #[test]
    fn a_word_in_a_text_is_no_program_that_leaves_the_sandbox() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let rules = sandbox_mode();
        for (shell, script) in [
            (Shell::Bash, "echo 'open the security door' > notes.txt"),
            (Shell::Bash, "for f in open kill; do echo $f; done"),
            (Shell::Bash, "grep -rn security src > out.txt"),
            (Shell::Bash, "git checkout open && cat docker"),
            (Shell::Bash, "python3 - <<'EOF'\nf = open('a.txt')\nEOF"),
            (Shell::Bash, "find docker -name '*.yml' > list.txt"),
            (Shell::PowerShell, "$x = 'open security'; Write-Output $x > a.txt"),
            (Shell::PowerShell, "Stop-Process -Id 5; Write-Output kill | Out-File a.txt"),
            (Shell::PowerShell, "kill 5"),
        ] {
            assert!(!asks(&rules, dir.path(), shell, script), "{shell:?}: {script}");
        }
        for (shell, script) in [
            (Shell::Bash, "docker ps"),
            (Shell::Bash, "/usr/bin/docker ps > out.txt"),
            (Shell::Bash, "if true; then systemd-run --user id; fi"),
            (Shell::Bash, "env A=1 docker ps > x"),
            (Shell::Bash, "echo image | xargs -n1 docker inspect > x"),
            (Shell::Bash, "echo $(kill -9 -1)"),
            (Shell::Bash, "find . -name x -exec open {} \\;"),
            (Shell::Bash, "bash -c 'docker ps' > x"),
            (Shell::Bash, "flock lock docker ps"),
            (Shell::Bash, "python3 - <<'EOF'\nimport os; os.system('docker ps')\nEOF"),
            (Shell::Bash, "$X ps docker"),
            (Shell::PowerShell, "docker ps > out.txt"),
            (Shell::PowerShell, "& 'C:\\Program Files\\Docker\\docker.exe' ps | Out-String"),
            (Shell::PowerShell, "Start-Process docker -ArgumentList ps"),
            (Shell::PowerShell, "if ($true) { kubectl get pods }"),
        ] {
            assert!(asks(&rules, dir.path(), shell, script), "{shell:?}: {script}");
        }
    }

    #[test]
    fn web_tools_run_with_the_network_on_and_mcp_tools_ask() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = sandbox_mode();
        let allows = |r: &Rules, name: &str| {
            r.allows(dir.path(), Shell::here(), name, &json!({"url": "https://example.com", "query": "x"}))
        };
        assert!(!allows(&rules, "WebFetch") && !allows(&rules, "WebSearch"));
        rules.auto_network = true;
        assert!(allows(&rules, "WebFetch") && allows(&rules, "WebSearch"));
        assert!(!allows(&rules, "mcp__server__tool"));
        // Not for another mode with the switch left on, nor for the headless binary's auto mode.
        assert!(!allows(&Rules { auto: false, sandbox_mode: false, ..rules.clone() }, "WebFetch"));
        assert!(!allows(&Rules { sandbox_mode: false, ..rules }, "WebSearch"));
    }
}
