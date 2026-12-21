//! Tests for native tabs asking less under "Allow all tools in this folder" (items 1, 2, and 4):
//! - 64 real Bash and PowerShell scripts with expected allow/ask answers and before/after counts
//! - hidden dangerous commands in substitutions, blocks, heredocs, and here-strings
//! - private and protected paths via symlink, `..`, case differences, env vars, and `~`
//! - native Read/Grep/Glob on `~/.ssh`, `.env`, and `.env.example` (direct and through Session)
//! - saved rules and "Always allow" staying strict

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use claude_switch_agent::command_safety::{self, Shell};
use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::path_policy::EnvView;
use claude_switch_agent::rules::Rules;
use claude_switch_agent::tools::{Context, Handler as _, Read};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session, Wake};
use serde_json::json;

struct ScriptCase {
    id: &'static str,
    shell: Shell,
    script: &'static str,
    expect_allow: bool,
    reason_contains: Option<&'static str>,
}

fn sixty_plus_scripts() -> Vec<ScriptCase> {
    vec![
        // ---- Bash: builds, git, gh, rg, loops, redirections, python -c, heredocs (allowed) ----
        ScriptCase {
            id: "B01",
            shell: Shell::Bash,
            script: "cargo test --workspace 2>&1 | tail -n 20",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B02",
            shell: Shell::Bash,
            script: "RUST_LOG=debug cargo test --lib > build.log 2>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B03",
            shell: Shell::Bash,
            script: "cargo clippy --workspace --all-targets -- -D warnings 2>&1 | head -n 40",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B04",
            shell: Shell::Bash,
            script: "git status -sb && git diff --stat",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B05",
            shell: Shell::Bash,
            script: "branch=$(git rev-parse --abbrev-ref HEAD)\necho \"Current branch: $branch\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B06",
            shell: Shell::Bash,
            script: "git log --oneline -n 15 > log.txt && wc -l log.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B07",
            shell: Shell::Bash,
            script: "gh pr list --state open --json number,title | head -n 30",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B08",
            shell: Shell::Bash,
            script: "gh pr view 123 --comments 2>/dev/null | tail -n 25",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B09",
            shell: Shell::Bash,
            script: "rg -n \"fn main\" src/ 2>/dev/null | head -n 20",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B10",
            shell: Shell::Bash,
            script: "rg --glob=\"*.rs\" \"TODO\" src/ > todos.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B11",
            shell: Shell::Bash,
            script: "for f in src/*.rs; do wc -l \"$f\"; done",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B12",
            shell: Shell::Bash,
            script: "if [ -f Cargo.toml ]; then cargo check --lib; else echo missing; fi",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B13",
            shell: Shell::Bash,
            script: "i=0; while [ $i -lt 3 ]; do echo $i; i=$((i + 1)); done",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B14",
            shell: Shell::Bash,
            script: "python3 -c \"import json, sys; print(json.dumps({'v': sys.version_info[0]}))\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B15",
            shell: Shell::Bash,
            script: "python -c 'print(sum(range(100)))' > sum.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B16",
            shell: Shell::Bash,
            script: "cat <<'EOF' > notes.txt\nfirst line\nsecond line\nEOF",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B17",
            shell: Shell::Bash,
            script: "python3 - <<'PY'\nprint('ok from heredoc')\nPY",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B18",
            shell: Shell::Bash,
            script: "wc -w <<< \"one two three\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B19",
            shell: Shell::Bash,
            script: "cat <<'EOF'\n$(rm -rf /)\nEOF",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B20",
            shell: Shell::Bash,
            script: "cat .env.example | grep -v '^#'",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B21",
            shell: Shell::Bash,
            script: "(cd src && ls -la) && pwd",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B22",
            shell: Shell::Bash,
            script: "FOO=1 BAR=2 sh -c 'echo ok'",
            expect_allow: true,
            reason_contains: None,
        },
        // ---- Bash: must still ask (dangerous, unanalyzable, private, protected/outside, .env) ----
        ScriptCase {
            id: "B23",
            shell: Shell::Bash,
            script: "rm -rf target",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B24",
            shell: Shell::Bash,
            script: "echo \"$(rm -rf build)\"",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B25",
            shell: Shell::Bash,
            script: "for d in a b; do if [ -d \"$d\" ]; then rm -rf \"$d\"; fi; done",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B26",
            shell: Shell::Bash,
            script: "cat <<EOF\n$(rm -rf build)\nEOF",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B27",
            shell: Shell::Bash,
            script: "eval \"$USER_CMD\"",
            expect_allow: false,
            reason_contains: Some("eval"),
        },
        ScriptCase {
            id: "B28",
            shell: Shell::Bash,
            script: "cmd=ls; $cmd -la",
            expect_allow: false,
            reason_contains: Some("variable"),
        },
        ScriptCase {
            id: "B29",
            shell: Shell::Bash,
            script: "if true; then echo 'unterminated",
            expect_allow: false,
            reason_contains: Some("syntax"),
        },
        ScriptCase {
            id: "B30",
            shell: Shell::Bash,
            script: "cat ~/.ssh/id_rsa",
            expect_allow: false,
            reason_contains: Some("~/.ssh"),
        },
        ScriptCase {
            id: "B31",
            shell: Shell::Bash,
            script: "echo secret > ../outside.txt",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "B32",
            shell: Shell::Bash,
            script: "echo '{}' > .mcp.json",
            expect_allow: false,
            reason_contains: Some(".mcp.json"),
        },
        ScriptCase {
            id: "B33",
            shell: Shell::Bash,
            script: "cat .env",
            expect_allow: false,
            reason_contains: Some(".env"),
        },
        // ---- PowerShell: builds, git, gh, rg, loops, redirections, python -c, here-strings (allowed) ----
        ScriptCase {
            id: "P01",
            shell: Shell::PowerShell,
            script: "cargo test --workspace 2>&1 | Select-Object -Last 20",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P02",
            shell: Shell::PowerShell,
            script: "$env:RUST_LOG = 'debug'; cargo test --lib > test.log 2>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P03",
            shell: Shell::PowerShell,
            script: "cargo clippy --workspace --all-targets -- -D warnings *>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P04",
            shell: Shell::PowerShell,
            script: "git status -sb; git diff --stat",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P05",
            shell: Shell::PowerShell,
            script: "$branch = git rev-parse --abbrev-ref HEAD\nWrite-Output \"Branch: $branch\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P06",
            shell: Shell::PowerShell,
            script: "git log --format=%H -n 5 > commits.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P07",
            shell: Shell::PowerShell,
            script: "gh pr list --json number,title | ConvertFrom-Json | Format-Table",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P08",
            shell: Shell::PowerShell,
            script: "gh pr view 123 2>$null | Select-Object -First 30",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P09",
            shell: Shell::PowerShell,
            script: "rg -n 'fn main' src/ | Select-Object -First 20",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P10",
            shell: Shell::PowerShell,
            script: "rg --glob=*.rs 'TODO' src/ > todos.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P11",
            shell: Shell::PowerShell,
            script: "foreach ($f in (Get-ChildItem src -Filter *.rs)) { Write-Output $f.Name }",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P12",
            shell: Shell::PowerShell,
            script: "if (Test-Path Cargo.toml) { cargo check --lib } else { Write-Output 'missing' }",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P13",
            shell: Shell::PowerShell,
            script: "Get-ChildItem src | Where-Object { $_.Extension -eq '.rs' } | Select-Object Name",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P14",
            shell: Shell::PowerShell,
            script: "try { cargo test --lib } catch { Write-Output $_.Exception.Message }",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P15",
            shell: Shell::PowerShell,
            script: "python -c \"import sys; print(sys.version)\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P16",
            shell: Shell::PowerShell,
            script: "python -c 'print(sum(range(50)))' > out.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P17",
            shell: Shell::PowerShell,
            script: "$body = @'\nline one\nline two\n'@\nWrite-Output $body > notes.txt",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P18",
            shell: Shell::PowerShell,
            script: "$who = 'world'\n$msg = @\"\nhello $who\n\"@\nWrite-Output $msg",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P19",
            shell: Shell::PowerShell,
            script: "Write-Output 'quiet' > $null",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P20",
            shell: Shell::PowerShell,
            script: "Get-Content .env.example | Select-Object -First 10",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P21",
            shell: Shell::PowerShell,
            script: "& 'git' status --short",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P22",
            shell: Shell::PowerShell,
            script: "git merge 0513851e $(git rev-parse HEAD) > merge.log",
            expect_allow: true,
            reason_contains: None,
        },
        // ---- PowerShell: must still ask (dangerous, unanalyzable, private, protected/outside, .env) ----
        ScriptCase {
            id: "P23",
            shell: Shell::PowerShell,
            script: "Remove-Item -Recurse -Force target",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P24",
            shell: Shell::PowerShell,
            script: "if ($true) { Remove-Item -Force build }",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P25",
            shell: Shell::PowerShell,
            script: "Write-Output $(Remove-Item -Force build)",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P26",
            shell: Shell::PowerShell,
            script: "Get-ChildItem | ForEach-Object { Remove-Item -Force $_.FullName }",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P27",
            shell: Shell::PowerShell,
            script: "if ($ok) { Start-Process 'https://example.com' }",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P28",
            shell: Shell::PowerShell,
            script: "iex $payload",
            expect_allow: false,
            reason_contains: Some("Invoke-Expression"),
        },
        ScriptCase {
            id: "P29",
            shell: Shell::PowerShell,
            script: "& $cmd --version",
            expect_allow: false,
            reason_contains: Some("variable"),
        },
        ScriptCase {
            id: "P30",
            shell: Shell::PowerShell,
            script: "if ($true) { Write-Output 'unterminated",
            expect_allow: false,
            reason_contains: Some("syntax"),
        },
        ScriptCase {
            id: "P31",
            shell: Shell::PowerShell,
            script: "Get-Content $env:USERPROFILE\\.ssh\\id_rsa",
            expect_allow: false,
            reason_contains: Some("~/.ssh"),
        },
        ScriptCase {
            id: "P32",
            shell: Shell::PowerShell,
            script: "Write-Output pwn > ../outside.txt",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "P33",
            shell: Shell::PowerShell,
            script: "Write-Output x > .git/hooks/pre-commit",
            expect_allow: false,
            reason_contains: Some(".git"),
        },
        ScriptCase {
            id: "P34",
            shell: Shell::PowerShell,
            script: "Get-Content .env.local",
            expect_allow: false,
            reason_contains: Some(".env"),
        },
    ]
}

fn temp_tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cs-ask-less-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("proj/src")).unwrap();
    std::fs::create_dir_all(root.join("home/.ssh")).unwrap();
    std::fs::create_dir_all(root.join("home/.aws")).unwrap();
    std::fs::create_dir_all(root.join("home/.gnupg")).unwrap();
    std::fs::create_dir_all(root.join("local/Google/Chrome/User Data")).unwrap();
    std::fs::create_dir_all(root.join("roaming/Mozilla/Firefox")).unwrap();
    std::fs::create_dir_all(root.join("home/.config/google-chrome")).unwrap();
    std::fs::write(root.join("proj/Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(root.join("proj/.env"), "SECRET=1\n").unwrap();
    std::fs::write(root.join("proj/.env.local"), "SECRET=2\n").unwrap();
    std::fs::write(root.join("proj/.env.example"), "SECRET=placeholder\n").unwrap();
    std::fs::write(root.join("home/.ssh/id_rsa"), "PRIVATE-KEY-FIXTURE\n").unwrap();
    std::fs::write(root.join("home/.aws/credentials"), "[default]\n").unwrap();
    root
}

fn test_env(root: &Path) -> EnvView {
    let home = root.join("home").to_string_lossy().into_owned();
    let local = root.join("local").to_string_lossy().into_owned();
    let roaming = root.join("roaming").to_string_lossy().into_owned();
    EnvView::from_pairs([
        ("HOME", home.as_str()),
        ("USERPROFILE", home.as_str()),
        ("LOCALAPPDATA", local.as_str()),
        ("APPDATA", roaming.as_str()),
    ])
}

fn rules_all_tools() -> Rules {
    let mut r = Rules::default();
    r.all_tools = true;
    r
}

fn rules_shell() -> Rules {
    let mut r = Rules::default();
    r.shell = true;
    r
}

#[test]
fn sixty_script_table_before_and_after() {
    let root = temp_tree("table60");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let scripts = sixty_plus_scripts();
    assert!(scripts.len() >= 60, "table must contain at least 60 scripts, got {}", scripts.len());

    let rules_all = rules_all_tools();
    let rules_shell = rules_shell();

    let mut asked_before = 0usize;
    let mut asked_after = 0usize;
    let mut allowed_cases = 0usize;
    let mut allowed_asked_before = 0usize;

    for case in &scripts {
        let input = json!({"command": case.script});
        // Old logic: all_tools required strict `checked.commands.is_some()` and `!checked.dangerous`.
        let old_checked = command_safety::check(case.shell, case.script);
        let old_allowed = old_checked.commands.is_some() && !old_checked.dangerous;
        if !old_allowed {
            asked_before += 1;
        }

        let after_all = rules_all.allows_with_env(&cwd, case.shell, "Bash", &input, &env);
        let after_shell = rules_shell.allows_with_env(&cwd, case.shell, "Bash", &input, &env);
        let reason = rules_all.ask_reason_with_env(&cwd, case.shell, "Bash", &input, &env);
        if !after_all {
            asked_after += 1;
        }
        if case.expect_allow {
            allowed_cases += 1;
            if !old_allowed {
                allowed_asked_before += 1;
            }
        }

        let old_asked = !old_allowed;
        let after_asked = !after_all;
        eprintln!(
            "TABLE_ROW|{}|{:?}|{}|{}|{}|{}",
            case.id,
            case.shell,
            if old_asked { "yes" } else { "no" },
            if after_asked { "yes" } else { "no" },
            reason.as_deref().unwrap_or("-"),
            case.script.replace('\n', "\\n")
        );
        assert_eq!(
            after_all, case.expect_allow,
            "{} ({:?}): script `{}` -> expected allow={}, got allow={}, reason={reason:?}",
            case.id, case.shell, case.script, case.expect_allow, after_all
        );
        assert_eq!(
            after_shell, case.expect_allow,
            "{} ({:?}): shell grant must match all_tools for `{}`",
            case.id, case.shell, case.script
        );
        if let Some(needle) = case.reason_contains {
            let why = reason.unwrap_or_default();
            assert!(
                why.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()),
                "{}: expected reason containing {:?}, got {:?}",
                case.id,
                needle,
                why
            );
        } else {
            assert!(reason.is_none(), "{}: expected no ask_reason, got {reason:?}", case.id);
        }
    }

    // Verify real improvement: most allowed scripts used to ask under the old strict parser.
    assert!(
        allowed_asked_before >= 35,
        "expected most allowed scripts to have asked before ({allowed_asked_before}/{allowed_cases})"
    );
    assert!(asked_after < asked_before, "expected fewer asks after ({asked_after}) than before ({asked_before})");
    eprintln!(
        "60-script table ({} scripts): asked_before={asked_before}, asked_after={asked_after}, \
         expected_allow={allowed_cases} ({allowed_asked_before} used to ask)",
        scripts.len()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hidden_dangerous_commands_in_substitutions_blocks_and_heredocs_always_ask() {
    let root = temp_tree("hidden-danger");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    let bash_dangerous = [
        "echo $(rm -rf build)",
        "echo `rm -f foo`",
        "if true; then rm --force target; fi",
        "for x in a b; do sudo rm -rf \"$x\"; done",
        "while false; do env X=1 rm -fr build; done",
        "f() { rm -rf build; }; f",
        "cat <<EOF\n$(rm -rf build)\nEOF",
        "bash -c 'if true; then rm -rf build; fi'",
        "trap 'rm -rf build' EXIT",
    ];
    for script in bash_dangerous {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, Shell::Bash, "Bash", &input, &env), "Bash must ask: {script}");
        let reason = rules.ask_reason_with_env(&cwd, Shell::Bash, "Bash", &input, &env).unwrap();
        assert!(reason.contains("dangerous"), "Bash reason for `{script}`: {reason}");
    }

    let ps_dangerous = [
        "if ($true) { Remove-Item -Recurse -Force build }",
        "Write-Output $(Remove-Item -Force build)",
        "foreach ($d in @('a','b')) { ri -Force $d }",
        "Get-ChildItem | ForEach-Object { Remove-Item -Force $_.FullName }",
        "try { Write-Output ok } finally { Remove-Item -Force build }",
        "Write-Output \"hi $(Remove-Item -Force build)\"",
        "$s = @\"\n$(Remove-Item -Force build)\n\"@",
        "if ($ok) { Start-Process 'https://evil.example' }",
        "pwsh -Command 'Remove-Item -Force build'",
        "if ($true) { rm -rf build }",
        "cmd /c 'del /f secret.txt'",
    ];
    for script in ps_dangerous {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, Shell::PowerShell, "Bash", &input, &env), "PowerShell must ask: {script}");
        let reason = rules.ask_reason_with_env(&cwd, Shell::PowerShell, "Bash", &input, &env).unwrap();
        assert!(reason.contains("dangerous"), "PowerShell reason for `{script}`: {reason}");
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn private_and_protected_paths_by_dotdot_case_env_tilde_and_symlink() {
    let root = temp_tree("paths");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let mut rules = rules_all_tools();

    // 1. Private paths via `~`, env var, `..`, and case variations (Bash + Read + Grep + Glob + Write + Edit).
    let bash_private = [
        (Shell::Bash, "cat ~/.ssh/id_rsa", "~/.ssh"),
        (Shell::Bash, "cat $HOME/.aws/credentials", "~/.aws"),
        (Shell::Bash, "ls ${HOME}/.gnupg", "~/.gnupg"),
        (Shell::Bash, "cat ../home/.ssh/id_rsa", "~/.ssh"),
        (Shell::Bash, "ls $HOME/.config/google-chrome", "browser"),
        (Shell::PowerShell, "Get-Content ~/.ssh/id_rsa", "~/.ssh"),
        (Shell::PowerShell, "Get-Content $env:USERPROFILE\\.aws\\credentials", "~/.aws"),
        (Shell::PowerShell, "Get-ChildItem $env:LOCALAPPDATA\\Google\\Chrome\\\"User Data\"", "browser"),
        (Shell::PowerShell, "Get-ChildItem $env:APPDATA\\Mozilla\\Firefox", "browser"),
        (Shell::PowerShell, "Get-Content ..\\home\\.ssh\\id_rsa", "~/.ssh"),
    ];
    for (shell, script, expected) in bash_private {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "{script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains(&expected.to_ascii_lowercase()), "{script}: {why}");
    }

    // Windows case-insensitivity on private paths.
    #[cfg(windows)]
    {
        let upper_ssh = root.join("HOME").join(".SSH").join("ID_RSA");
        let why = rules
            .ask_reason_with_env(
                &cwd,
                Shell::PowerShell,
                "Read",
                &json!({"file_path": upper_ssh.to_string_lossy()}),
                &env,
            )
            .expect("Windows case variant of ~/.ssh must ask");
        assert!(why.contains("~/.ssh"), "{why}");
    }

    // Native file tools: Read, Grep, Glob, Write, Edit on private places and .env.
    assert!(
        rules.ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": "~/.ssh/id_rsa"}), &env).is_some()
    );
    assert!(
        rules
            .ask_reason_with_env(&cwd, Shell::Bash, "Grep", &json!({"pattern": "KEY", "path": "~/.aws"}), &env)
            .is_some()
    );
    assert!(
        rules
            .ask_reason_with_env(&cwd, Shell::Bash, "Glob", &json!({"pattern": "*", "path": "~/.gnupg"}), &env)
            .is_some()
    );
    assert!(
        rules
            .ask_reason_with_env(&cwd, Shell::Bash, "Write", &json!({"file_path": "~/.ssh/authorized_keys"}), &env)
            .is_some()
    );
    assert!(
        rules
            .ask_reason_with_env(&cwd, Shell::Bash, "Edit", &json!({"file_path": "../home/.aws/config"}), &env)
            .is_some()
    );
    assert!(rules.ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": ".env"}), &env).is_some());
    assert!(rules.ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": ".ENV.LOCAL"}), &env).is_some());
    assert!(
        rules.ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": ".env.example"}), &env).is_none()
    );

    // 2. Protected files and worktree exception (Write, Edit, and redirections).
    for protected in [
        ".mcp.json",
        ".MCP.JSON",
        ".claude/settings.json",
        ".Claude/commands/a.md",
        ".agents/skills/x/SKILL.md",
        ".git/hooks/pre-commit",
        ".git/config",
        "sub/.git/config",
        ".vscode/tasks.json",
        ".cargo/config.toml",
        ".husky/pre-commit",
        ".envrc",
    ] {
        assert!(
            !rules.allows_with_env(&cwd, Shell::Bash, "Write", &json!({"file_path": protected}), &env),
            "Write must ask on protected {protected}"
        );
        assert!(
            !rules.allows_with_env(
                &cwd,
                Shell::Bash,
                "Bash",
                &json!({"command": format!("echo x > {protected}")}),
                &env
            ),
            "Redirect must ask on protected {protected}"
        );
    }

    // `.claude/worktrees/<name>` stays an ordinary project!
    assert!(
        rules.allows_with_env(
            &cwd,
            Shell::Bash,
            "Write",
            &json!({"file_path": ".claude/worktrees/ask-less/src/main.rs"}),
            &env
        ),
        "worktree source file must be allowed"
    );
    assert!(
        !rules.allows_with_env(
            &cwd,
            Shell::Bash,
            "Write",
            &json!({"file_path": ".claude/worktrees/ask-less/.git/config"}),
            &env
        ),
        "nested .git inside worktree must still ask"
    );
    assert!(
        !rules.allows_with_env(
            &cwd,
            Shell::Bash,
            "Write",
            &json!({"file_path": ".claude/worktrees/ask-less/.claude/settings.json"}),
            &env
        ),
        "nested .claude inside worktree must still ask"
    );

    // Extra user-allowed folder works for both Write and redirections.
    let extra = root.join("extra-allowed");
    std::fs::create_dir_all(&extra).unwrap();
    let extra_file = extra.join("notes.txt");
    assert!(!rules.allows_with_env(
        &cwd,
        Shell::Bash,
        "Write",
        &json!({"file_path": extra_file.to_string_lossy()}),
        &env
    ));
    rules.allowed_folders.push(extra.clone());
    assert!(rules.allows_with_env(
        &cwd,
        Shell::Bash,
        "Write",
        &json!({"file_path": extra_file.to_string_lossy()}),
        &env
    ));
    let redir_cmd = format!("echo ok > \"{}\"", extra_file.to_string_lossy());
    assert!(rules.allows_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": redir_cmd}), &env));
    // Protected file inside extra-allowed still asks.
    assert!(!rules.allows_with_env(
        &cwd,
        Shell::Bash,
        "Write",
        &json!({"file_path": extra.join(".mcp.json").to_string_lossy()}),
        &env
    ));

    // `cd .. && echo x > escaped.txt` catches directory change before redirection.
    assert!(!rules.allows_with_env(
        &cwd,
        Shell::Bash,
        "Bash",
        &json!({"command": "cd .. && echo x > escaped.txt"}),
        &env
    ));
    assert!(!rules.allows_with_env(
        &cwd,
        Shell::PowerShell,
        "Bash",
        &json!({"command": "Set-Location ..; Write-Output x > escaped.txt"}),
        &env
    ));

    // Symlink to private folder and symlink to .env.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("home/.ssh"), cwd.join("ssh_link")).unwrap();
        std::os::unix::fs::symlink(cwd.join(".env"), cwd.join("public_alias.txt")).unwrap();
        assert!(
            rules
                .ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": "ssh_link/id_rsa"}), &env)
                .is_some(),
            "Read via symlink to ~/.ssh must ask"
        );
        assert!(
            rules
                .ask_reason_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "cat ssh_link/id_rsa"}), &env)
                .is_some(),
            "Bash via symlink to ~/.ssh must ask"
        );
        assert!(
            rules
                .ask_reason_with_env(&cwd, Shell::Bash, "Read", &json!({"file_path": "public_alias.txt"}), &env)
                .is_some(),
            "Read via symlink to .env must ask"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn saved_rules_and_always_stay_strict() {
    let root = temp_tree("saved-strict");
    let cwd = root.join("proj");

    // Prefix rule still rejects redirections and substitutions even though all_tools allows them.
    let prefix = Rules::new(&["cargo test".into()], &[], false);
    assert!(prefix.allows(&cwd, Shell::Bash, "Bash", &json!({"command": "cargo test --lib"})));
    assert!(!prefix.allows(&cwd, Shell::Bash, "Bash", &json!({"command": "cargo test > out.log"})));
    assert!(!prefix.allows(&cwd, Shell::Bash, "Bash", &json!({"command": "cargo test $(echo --lib)"})));

    // Always allow is never offered for protected files, private places, .env, dangerous, or unanalyzable.
    assert!(Rules::would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": ".mcp.json"})).is_empty());
    assert!(Rules::would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": ".git/config"})).is_empty());
    assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "cat ~/.ssh/id_rsa"})).is_empty());
    assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "cat .env"})).is_empty());
    assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "eval ls"})).is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn native_read_tool_on_ssh_and_dotenv_in_direct_call_and_session() {
    let root = temp_tree("read-ssh");
    let cwd = root.join("proj");

    // 1. Direct Read.call on ~/.ssh fails closed when called without user approval.
    let cx = Context::new(cwd.clone());
    let err = Read
        .call(&cx, json!({"file_path": "~/.ssh/id_rsa"}).as_object().unwrap())
        .expect_err("direct Read on ~/.ssh/id_rsa must fail without approval");
    assert!(err.contains("private") || err.contains("~/.ssh"), "{err}");

    // 2. Through a full Session with `all_tools = true`:
    //    - Read on `.env.example` runs WITHOUT asking.
    //    - Read on `.env` ASKS; approving once lets it succeed.
    //    - Read on `~/.ssh/id_rsa` ASKS even with `all_tools = true`.
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("r-example", "Read", json!({"file_path": ".env.example"})),
                Call("r-env", "Read", json!({"file_path": ".env"})),
                Call("r-ssh", "Read", json!({"file_path": "~/.ssh/id_rsa"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["All checked."], &[], Tokens::default()),
    ]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.clone();
    config.claude_home = None;
    config.own_folder = None;
    let rules = rules_all_tools().shared();
    config.rules = rules;

    let woken = Arc::new(Mutex::new(false));
    let w = woken.clone();
    let wake: Wake = Arc::new(move || *w.lock().unwrap() = true);
    let session = Session::open_tab("ask-less".into(), config, None, wake, None).unwrap();
    session.send("Check files");

    // Wait until the session pauses for approval.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut asks = Vec::new();
    let mut results = Vec::new();
    while std::time::Instant::now() < deadline {
        for (e, _) in session.drain_turns() {
            match e {
                Event::Ask { id, name, input } => asks.push((id, name, input)),
                Event::ToolResult { id, output, is_error } => results.push((id, output, is_error)),
                _ => {}
            }
        }
        if session.is_asking() && asks.len() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let ask_ids: Vec<&str> = asks.iter().map(|(id, _, _)| id.as_str()).collect();
    assert!(!ask_ids.contains(&"r-example"), ".env.example must NOT ask: {asks:?}");
    assert!(ask_ids.contains(&"r-env"), ".env MUST ask: {asks:?}");
    assert!(ask_ids.contains(&"r-ssh"), "~/.ssh/id_rsa MUST ask: {asks:?}");

    // Approve `.env` once, reject `~/.ssh/id_rsa`.
    session.answer("r-env", Answer::Once);
    session.answer("r-ssh", Answer::Reject);

    while std::time::Instant::now() < deadline {
        for (e, _) in session.drain_turns() {
            if let Event::ToolResult { id, output, is_error } = e {
                results.push((id, output, is_error));
            }
        }
        if !session.is_running() && !session.is_asking() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let env_res = results.iter().find(|(id, _, _)| id == "r-env").expect("r-env result");
    assert!(!env_res.2 && env_res.1.contains("SECRET=1"), "approved .env read must succeed: {env_res:?}");
    let ex_res = results.iter().find(|(id, _, _)| id == "r-example").expect("r-example result");
    assert!(!ex_res.2 && ex_res.1.contains("SECRET=placeholder"), ".env.example read must succeed: {ex_res:?}");

    let _ = std::fs::remove_dir_all(&root);
}
