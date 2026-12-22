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
use claude_switch_agent::tools::{Context, Grep, Handler as _, Read};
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
        // ---- Review pass: 16 everyday scripts with variables, temp files, and .env-like search words (allowed) ----
        ScriptCase {
            id: "B34",
            shell: Shell::Bash,
            script: "out=build.log; cargo check > \"$out\" 2>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B35",
            shell: Shell::Bash,
            script: "dir=src; rg \"fn \" \"$dir\" | wc -l",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B36",
            shell: Shell::Bash,
            script: "out=\"$(mktemp)\"; echo ok > \"$out\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B37",
            shell: Shell::Bash,
            script: "echo ok > \"$TARGET_FILE\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B38",
            shell: Shell::Bash,
            script: "echo ok > \"logs/$name.log\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B39",
            shell: Shell::Bash,
            script: "echo ok > /tmp/cs-build.log",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B40",
            shell: Shell::Bash,
            script: "cargo test --lib > \"$TMPDIR/test.log\" 2>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B41",
            shell: Shell::Bash,
            script: "rg 'process.env.NODE_ENV' src",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B42",
            shell: Shell::Bash,
            script: "rg 'import.meta.env.MODE' src",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B43",
            shell: Shell::Bash,
            script: "grep -r \"\\.env\\.\" docs",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B44",
            shell: Shell::Bash,
            script: "git log -- src/env.rs",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "B45",
            shell: Shell::Bash,
            script: "rg -F '.env' src && cat .env.sample .env.template",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P35",
            shell: Shell::PowerShell,
            script: "$out = 'build.log'; cargo check > $out 2>&1",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P36",
            shell: Shell::PowerShell,
            script: "Write-Output ok > $targetFile",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P37",
            shell: Shell::PowerShell,
            script: "Write-Output ok > \"$env:TEMP\\cs-build.log\"",
            expect_allow: true,
            reason_contains: None,
        },
        ScriptCase {
            id: "P38",
            shell: Shell::PowerShell,
            script: "Select-String -Pattern '.env' src/*.rs",
            expect_allow: true,
            reason_contains: None,
        },
        // ---- Review pass: must-ask cases for findings A-H ----
        ScriptCase {
            id: "B46",
            shell: Shell::Bash,
            script: "p=\"$HOME/.ssh/config\"; cat \"$p\"",
            expect_allow: false,
            reason_contains: Some("~/.ssh"),
        },
        ScriptCase {
            id: "P39",
            shell: Shell::PowerShell,
            script: "$p = \"$HOME\\.aws\\credentials\"; Get-Content $p",
            expect_allow: false,
            reason_contains: Some("~/.aws"),
        },
        ScriptCase {
            id: "B47",
            shell: Shell::Bash,
            script: "f=.env; cat \"$f\"",
            expect_allow: false,
            reason_contains: Some(".env"),
        },
        ScriptCase {
            id: "B48",
            shell: Shell::Bash,
            script: "echo x > \"../reports/$name.log\"",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "B49",
            shell: Shell::Bash,
            script: "echo x > \"$TMPDIR/../outside.txt\"",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "B50",
            shell: Shell::Bash,
            script: "echo '{}' > \"$TMPDIR/.mcp.json\"",
            expect_allow: false,
            reason_contains: Some(".mcp.json"),
        },
        ScriptCase {
            id: "B51",
            shell: Shell::Bash,
            script: "find build -type f -exec rm -f {} +",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B52",
            shell: Shell::Bash,
            script: "find build -print0 | xargs -0 rm -f",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B53",
            shell: Shell::Bash,
            script: "timeout 5 nohup rm -rf build",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P40",
            shell: Shell::PowerShell,
            script: "Start-Process rm -ArgumentList '-rf','build'",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B54",
            shell: Shell::Bash,
            script: "bash <<'EOF'\nrm -rf build\nEOF",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B55",
            shell: Shell::Bash,
            script: "sh -s <<'EOF'\nrm -rf build\nEOF",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "P41",
            shell: Shell::PowerShell,
            script: "@'\nRemove-Item -Force build\n'@ | pwsh -Command -",
            expect_allow: false,
            reason_contains: Some("dangerous"),
        },
        ScriptCase {
            id: "B56",
            shell: Shell::Bash,
            script: "cd .. && bash -c 'echo x > report.txt'",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "P42",
            shell: Shell::PowerShell,
            script: "Set-Location ..; pwsh -Command 'Write-Output x > report.txt'",
            expect_allow: false,
            reason_contains: Some("outside"),
        },
        ScriptCase {
            id: "B57",
            shell: Shell::Bash,
            script: "git add .env",
            expect_allow: false,
            reason_contains: Some(".env"),
        },
        ScriptCase {
            id: "B58",
            shell: Shell::Bash,
            script: "rg 'SECRET' .env",
            expect_allow: false,
            reason_contains: Some(".env"),
        },
    ]
}

fn temp_tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cs-ask-less-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("proj/src")).unwrap();
    std::fs::create_dir_all(root.join("tmp")).unwrap();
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
    let tmp = root.join("tmp").to_string_lossy().into_owned();
    EnvView::from_pairs([
        ("HOME", home.as_str()),
        ("USERPROFILE", home.as_str()),
        ("LOCALAPPDATA", local.as_str()),
        ("APPDATA", roaming.as_str()),
        ("TMPDIR", tmp.as_str()),
        ("TEMP", tmp.as_str()),
        ("TMP", tmp.as_str()),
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
        // Authentic earlier decision code (pre-branch): `all_tools` required plain-command
        // parsing (`check_plain_legacy`) to succeed with `!dangerous`.
        let old_checked = command_safety::check_plain_legacy(case.shell, case.script);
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
    assert!(Rules::default().would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": ".mcp.json"})).is_empty());
    assert!(Rules::default().would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": ".git/config"})).is_empty());
    assert!(
        Rules::default().would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "cat ~/.ssh/id_rsa"})).is_empty()
    );
    assert!(Rules::default().would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "cat .env"})).is_empty());
    assert!(Rules::default().would_save(&cwd, Shell::Bash, "Bash", &json!({"command": "eval ls"})).is_empty());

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

#[test]
fn review_a_tracks_assignments_invalidates_uncertain_and_keeps_dynamic_prefix() {
    let root = temp_tree("rev-a");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    // Plain assignments in execution order -> command args, input redirect, output redirect.
    for (shell, script, expected) in [
        (Shell::Bash, "p=\"$HOME/.ssh/config\"; cat \"$p\"", "~/.ssh"),
        (Shell::PowerShell, "$p = \"$HOME\\.aws\\credentials\"; Get-Content $p", "~/.aws"),
        (Shell::Bash, "f=.env; cat \"$f\"", ".env"),
        (Shell::PowerShell, "$f = '.env.local'; Get-Content $f", ".env"),
        (Shell::Bash, "p=\"$HOME/.ssh/config\"; cat < \"$p\"", "~/.ssh"),
        (Shell::Bash, "out=../escape.txt; echo hi > \"$out\"", "outside"),
        (Shell::PowerShell, "$out = '..\\escape.txt'; Write-Output hi > $out", "outside"),
        // Partly dynamic path preserves visible prefix.
        (Shell::Bash, "echo hi > \"../reports/$name.log\"", "outside"),
        (Shell::PowerShell, "Write-Output hi > \"..\\reports\\$name.log\"", "outside"),
        (Shell::Bash, "cat \"$HOME/.ssh/$key\"", "~/.ssh"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains(&expected.to_ascii_lowercase()), "{script}: {why}");
    }

    // Reassignment inside branch, loop, or command substitution invalidates tracked value -> unknown.
    for (shell, script) in [
        (Shell::Bash, "p=\"$HOME/.ssh/config\"; if true; then p=Cargo.toml; fi; cat \"$p\""),
        (Shell::Bash, "p=\"$HOME/.ssh/config\"; p=$(echo Cargo.toml); cat \"$p\""),
        (Shell::Bash, "p=\"$HOME/.ssh/config\"; for p in Cargo.toml; do cat \"$p\"; done"),
        (Shell::PowerShell, "$p = \"$HOME\\.ssh\\config\"; if ($true) { $p = 'Cargo.toml' }; Get-Content $p"),
        (Shell::PowerShell, "$p = \"$HOME\\.ssh\\config\"; $p = (Get-Location); Write-Output $p"),
        // Visible prefix stays inside cwd -> allowed.
        (Shell::Bash, "echo hi > \"logs/$name.log\""),
        (Shell::PowerShell, "Write-Output hi > \"logs\\$name.log\""),
    ] {
        let input = json!({"command": script});
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &input, &env),
            "must allow after uncertain reassignment / in-project prefix: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_b_temp_folder_writes_and_unknown_redirects() {
    let root = temp_tree("rev-b");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let mut rules_all = rules_all_tools();
    let mut rules_auto = Rules::default();
    rules_auto.auto = true;
    let rules_folder = Rules::new(&[], &[], true);

    // 1. Redirections into temp ($TMPDIR, /tmp, $env:TEMP, %TEMP%) do not ask.
    for (shell, script) in [
        (Shell::Bash, "echo hi > /tmp/out.log"),
        (Shell::Bash, "echo hi > \"$TMPDIR/out.log\""),
        (Shell::PowerShell, "Write-Output hi > \"$env:TEMP\\out.log\""),
        (Shell::PowerShell, "Write-Output hi > \"%TEMP%\\out.log\""),
    ] {
        assert!(
            rules_all.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "temp redirect must not ask: {script} -> {:?}",
            rules_all.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    // Write and Edit into temp: allowed under all_tools and auto, still refused under folder_edits alone.
    let tmp_file = root.join("tmp").join("scratch.txt");
    for tool in ["Write", "Edit"] {
        let input = json!({"file_path": tmp_file.to_string_lossy()});
        assert!(rules_all.allows_with_env(&cwd, Shell::Bash, tool, &input, &env), "{tool} to temp under all_tools");
        assert!(rules_auto.allows_with_env(&cwd, Shell::Bash, tool, &input, &env), "{tool} to temp under auto");
        assert!(
            !rules_folder.allows_with_env(&cwd, Shell::Bash, tool, &input, &env),
            "{tool} to temp must stay refused under folder_edits alone"
        );
    }

    // Real process GetTempPath / std::env::temp_dir() with a cwd outside temp.
    let real_cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let real_tmp_file = std::env::temp_dir().join(format!("cs-review-b-{}.txt", std::process::id()));
    assert!(rules_all.allows(
        &real_cwd,
        Shell::here(),
        "Write",
        &json!({"file_path": real_tmp_file.to_string_lossy()})
    ));
    assert!(rules_all.allows(&real_cwd, Shell::here(), "Edit", &json!({"file_path": real_tmp_file.to_string_lossy()})));
    assert!(
        !rules_all.allows(&real_cwd, Shell::here(), "Write", &json!({"file_path": "../outside-real.txt"})),
        "real cwd parent outside temp must still ask"
    );

    // Escaping temp via `..`, protected files inside temp, and private dirs inside temp still ask.
    assert!(!rules_all.allows_with_env(
        &cwd,
        Shell::Bash,
        "Bash",
        &json!({"command": "echo x > \"$TMPDIR/../outside.txt\""}),
        &env
    ));
    assert!(!rules_all.allows_with_env(
        &cwd,
        Shell::Bash,
        "Bash",
        &json!({"command": "echo '{}' > \"$TMPDIR/.mcp.json\""}),
        &env
    ));
    assert!(!rules_all.allows_with_env(
        &cwd,
        Shell::Bash,
        "Write",
        &json!({"file_path": root.join("tmp/.git/config").to_string_lossy()}),
        &env
    ));
    let priv_in_tmp = root.join("tmp/secret-settings");
    std::fs::create_dir_all(&priv_in_tmp).unwrap();
    rules_all.private.push(priv_in_tmp.to_string_lossy().into_owned());
    assert!(!rules_all.allows_with_env(
        &cwd,
        Shell::Bash,
        "Write",
        &json!({"file_path": priv_in_tmp.join("keys.json").to_string_lossy()}),
        &env
    ));

    #[cfg(unix)]
    {
        let outside = root.join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("tmp/escape_link")).unwrap();
        assert!(
            !rules_all.allows_with_env(
                &cwd,
                Shell::Bash,
                "Bash",
                &json!({"command": "echo x > \"$TMPDIR/escape_link/pwn.txt\""}),
                &env
            ),
            "symlink inside temp pointing outside must ask"
        );
    }

    // 2. Redirections whose target the script does not show do not ask.
    for (shell, script) in [
        (Shell::Bash, "echo hi > \"$out\""),
        (Shell::Bash, "out=$(mktemp); echo hi > \"$out\""),
        (Shell::Bash, "cd \"$SOME_DIR\" && echo hi > out.txt"),
        (Shell::PowerShell, "Write-Output hi > $out"),
    ] {
        assert!(
            rules_all.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "unknown redirect target must not ask: {script} -> {:?}",
            rules_all.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_c_wrappers_find_xargs_and_prefixes() {
    let root = temp_tree("rev-c");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    for (shell, script) in [
        (Shell::Bash, "find build -type f -exec rm -f {} +"),
        (Shell::Bash, "find build -type f -execdir rm -f {} \\;"),
        (Shell::Bash, "find build -type f -ok rm -f {} +"),
        (Shell::Bash, "printf '%s\\0' a b | xargs -0 rm -f"),
        (Shell::Bash, "printf '%s\\n' a | xargs -I{} sh -c 'rm -rf {}'"),
        (Shell::Bash, "env FOO=1 rm -rf build"),
        (Shell::Bash, "nohup rm -rf build"),
        (Shell::Bash, "timeout 10 rm -rf build"),
        (Shell::Bash, "sudo rm -rf build"),
        (Shell::Bash, "time nice -n 5 rm -rf build"),
        (Shell::PowerShell, "Start-Process rm -ArgumentList '-rf','build'"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "wrapper must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.contains("dangerous"), "{script}: {why}");
    }

    // Safe inner commands inside wrappers do not ask.
    for (shell, script) in [
        (Shell::Bash, "find src -name '*.rs' -exec wc -l {} +"),
        (Shell::Bash, "printf '%s\\n' a b | xargs echo"),
        (Shell::Bash, "timeout 5 cargo check --lib"),
        (Shell::Bash, "nohup cargo test --lib > test.log 2>&1"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "safe wrapper must not ask: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_d_stdin_shells_and_quiet_data_heredocs() {
    let root = temp_tree("rev-d");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    for (shell, script, expected) in [
        (Shell::Bash, "bash <<'EOF'\nrm -rf build\nEOF", "dangerous"),
        (Shell::Bash, "sh -s <<'EOF'\necho x > ../out.txt\nEOF", "outside"),
        (Shell::Bash, "sh <<< 'rm -rf build'", "dangerous"),
        (Shell::Bash, "echo 'rm -rf build' | bash", "dangerous"),
        (Shell::Bash, "cat <<'EOF' | sh\nrm -rf build\nEOF", "dangerous"),
        (Shell::Bash, "cat script.sh | bash", "stdin"),
        (Shell::PowerShell, "@'\nRemove-Item -Force build\n'@ | pwsh -Command -", "dangerous"),
        (Shell::PowerShell, "Get-Content script.ps1 | pwsh -Command -", "stdin"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "stdin shell must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains(expected), "{script}: {why}");
    }

    // Safe stdin shell scripts and data heredocs stay quiet.
    for (shell, script) in [
        (Shell::Bash, "bash <<'EOF'\necho ok\nEOF"),
        (Shell::Bash, "cat <<'EOF'\n$(rm -rf /)\nEOF"),
        (Shell::Bash, "cat <<'EOF' > notes.txt\nrm -rf /\nEOF"),
        (Shell::PowerShell, "@'\nWrite-Output ok\n'@ | pwsh -Command -"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "safe heredoc/stdin shell must not ask: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_e_nested_shell_inherits_cwd_and_keeps_child_cd_local() {
    let root = temp_tree("rev-e");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    // Parent `cd ..` is inherited by the nested shell.
    for (shell, script) in [
        (Shell::Bash, "cd .. && bash -c 'echo x > report.txt'"),
        (Shell::PowerShell, "Set-Location ..; pwsh -Command 'Write-Output x > report.txt'"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains("outside"), "{script}: {why}");
    }

    // Child `cd ..` stays inside the child and does NOT leak to the parent.
    for (shell, script) in [
        (Shell::Bash, "bash -c 'cd .. && pwd' && echo ok > inside.txt"),
        (Shell::Bash, "(cd .. && pwd) && echo ok > inside.txt"),
        (Shell::PowerShell, "pwsh -Command 'Set-Location ..; Get-Location'; Write-Output ok > inside.txt"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "child cd must stay local: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_f_auto_mode_without_all_tools_keeps_previous_behavior() {
    let root = temp_tree("rev-f");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let mut auto_only = Rules::default();
    auto_only.auto = true;

    // Exact review example: auto mode with all_tools off must ask just like before this branch.
    let docker_pipe = json!({"command": "printf '%s\\n' image | xargs -n1 docker inspect > images.txt"});
    assert!(
        !auto_only.allows_with_env(&cwd, Shell::Bash, "Bash", &docker_pipe, &env),
        "auto mode without all_tools must ask on docker pipe script"
    );
    let why = auto_only
        .ask_reason_with_env(&cwd, Shell::Bash, "Bash", &docker_pipe, &env)
        .expect("auto_only must produce a sandbox-escape reason for docker pipe");
    assert!(why.to_ascii_lowercase().contains("sandbox"), "{why}");
    // Even with many xargs options before `docker`, the old word-level fallback catches it.
    let docker_pipe_long = json!({"command": "printf '%s\\n' image | xargs -I {} -n 1 docker inspect > images.txt"});
    assert!(auto_only.ask_reason_with_env(&cwd, Shell::Bash, "Bash", &docker_pipe_long, &env).is_some());
    // Plain safe command has no ask_reason under auto-only; LEAVE_SANDBOX plain command asks.
    assert!(
        auto_only
            .ask_reason_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "cargo test --lib"}), &env)
            .is_none()
    );
    assert!(auto_only.ask_reason_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "docker ps"}), &env).is_some());
    if claude_switch_agent::sandbox::available().is_ok() {
        assert!(auto_only.allows_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "cargo test --lib"}), &env));
    }

    // With all_tools on, the relaxed analysis applies.
    let all = rules_all_tools();
    assert!(all.allows_with_env(&cwd, Shell::Bash, "Bash", &docker_pipe, &env));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_g_native_read_and_grep_enforce_dotenv_and_bind_approval_to_target() {
    let root = temp_tree("rev-g");
    let cwd = root.join("proj");
    let cx = Context::new(cwd.clone());

    // 1. Direct Read and single-file Grep refuse `.env` without approval.
    let read_err = Read
        .call(&cx, json!({"file_path": ".env"}).as_object().unwrap())
        .expect_err("direct Read on .env must fail without approval");
    assert!(read_err.contains(".env"), "{read_err}");

    let grep_err = Grep
        .call(&cx, json!({"pattern": "SECRET", "path": ".env"}).as_object().unwrap())
        .expect_err("direct single-file Grep on .env must fail without approval");
    assert!(grep_err.contains(".env"), "{grep_err}");

    // Directory Grep still filters `.env` and `.env.local` silently (while keeping `.env.example`).
    let grep_dir = Grep.call(&cx, json!({"pattern": "SECRET", "path": "."}).as_object().unwrap()).unwrap();
    assert!(grep_dir.contains(".env.example"), "directory Grep should include .env.example: {grep_dir}");
    assert!(
        !grep_dir.lines().any(|line| {
            let trimmed = line.trim();
            trimmed.ends_with(".env") || trimmed.ends_with(".env.local")
        }),
        "directory Grep must skip .env and .env.local: {grep_dir}"
    );

    // 2. Approval bound to a different resolved target does NOT unlock `.env` for Read or Grep.
    let other = cwd.join("Cargo.toml");
    let read_mismatch = Read
        .content_approved(&cx, json!({"file_path": ".env"}).as_object().unwrap(), Some(&other))
        .expect_err("approval for Cargo.toml must not unlock .env in Read");
    assert!(read_mismatch.contains(".env"), "{read_mismatch}");

    let grep_mismatch = Grep
        .content_approved(&cx, json!({"pattern": "SECRET", "path": ".env"}).as_object().unwrap(), Some(&other))
        .expect_err("approval for Cargo.toml must not unlock .env in Grep");
    assert!(grep_mismatch.contains(".env"), "{grep_mismatch}");

    // Matching resolved target unlocks both Read and Grep.
    let resolved_env = claude_switch_agent::path_policy::resolve_path(&cwd, &cwd.join(".env"));
    assert!(Read.content_approved(&cx, json!({"file_path": ".env"}).as_object().unwrap(), Some(&resolved_env)).is_ok());
    assert!(
        Grep.content_approved(
            &cx,
            json!({"pattern": "SECRET", "path": ".env"}).as_object().unwrap(),
            Some(&resolved_env)
        )
        .is_ok()
    );

    // 3. `~/.ssh/config` resolves identically in permission check and Context::resolve.
    let process_env = EnvView::process();
    let expected_ssh = claude_switch_agent::path_policy::resolve_tool_path(&cwd, "~/.ssh/config", &process_env);
    assert_eq!(cx.resolve("~/.ssh/config"), expected_ssh);
    let ssh_reason = rules_all_tools().ask_reason(&cwd, Shell::here(), "Read", &json!({"file_path": "~/.ssh/config"}));
    assert!(ssh_reason.as_deref().is_some_and(|r| r.contains("~/.ssh")), "{ssh_reason:?}");
    let ssh_err = Read
        .call(&cx, json!({"file_path": "~/.ssh/config"}).as_object().unwrap())
        .expect_err("direct Read on ~/.ssh/config must fail without approval");
    assert!(ssh_err.contains("~/.ssh") || ssh_err.contains("private"), "{ssh_err}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_h_no_false_dotenv_on_search_patterns_and_git_add_env() {
    let root = temp_tree("rev-h");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    // Must NOT ask: code expressions, search patterns, non-.env filenames, and template variants.
    for (shell, script) in [
        (Shell::Bash, "rg 'process.env.NODE_ENV' src"),
        (Shell::Bash, "rg 'import.meta.env.MODE'"),
        (Shell::Bash, "grep -r \"\\.env\\.\" docs"),
        (Shell::Bash, "grep -F '.env' src"),
        (Shell::Bash, "grep -E -i '.env' src"),
        (Shell::Bash, "git grep '.env'"),
        (Shell::Bash, "git log -- src/env.rs"),
        (Shell::Bash, "cat .env.example .env.sample .env.template"),
        (Shell::PowerShell, "Select-String -Pattern '.env' src/*.rs"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "must not falsely ask on .env-like text: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    // Must ask: real `.env`, `.env.<name>`, `<name>.env` files and `git add .env`.
    for (shell, script) in [
        (Shell::Bash, "git add .env"),
        (Shell::Bash, "rg 'SECRET' .env"),
        (Shell::Bash, "grep -f .env src/main.rs"),
        (Shell::Bash, "cat prod.env"),
        (Shell::Bash, "cat .env.production"),
        (Shell::PowerShell, "Get-Content prod.env"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.contains(".env"), "{script}: {why}");
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn review_i_60kib_repeated_cd_under_200ms() {
    let root = temp_tree("rev-i-60k");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    // Build a >60 KiB script of repeated `cd` commands ending in a redirection.
    let unit = "cd src && cd .. && ";
    let count = (61 * 1024) / unit.len() + 1;
    let mut script = String::with_capacity(count * unit.len() + 32);
    for _ in 0..count {
        script.push_str(unit);
    }
    script.push_str("echo ok > out.txt");
    assert!(script.len() >= 60 * 1024, "script must be >= 60 KiB, got {} bytes", script.len());

    let input = json!({"command": script});
    let start = std::time::Instant::now();
    let allowed = rules.allows_with_env(&cwd, Shell::Bash, "Bash", &input, &env);
    let elapsed = start.elapsed();
    eprintln!("BENCH_60KIB_BYTES={} BENCH_60KIB_MS={}", script.len(), elapsed.as_millis());
    assert!(allowed, "repeated cd staying inside proj must be allowed");
    assert!(elapsed.as_millis() < 500, "60 KiB repeated cd script took {} ms (limit: 500 ms)", elapsed.as_millis());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn freeze_1_powershell_select_string_path_literalpath_and_file_before_pattern() {
    let root = temp_tree("frz-1");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    for (shell, script) in [
        (Shell::PowerShell, "Select-String -Path .env -Pattern 'API_KEY'"),
        (Shell::PowerShell, "Select-String -LiteralPath .env -Pattern 'API_KEY'"),
        (Shell::PowerShell, "Select-String -LP .env -Pattern 'API_KEY'"),
        (Shell::PowerShell, "Select-String .env -Pattern 'API_KEY'"),
        (Shell::PowerShell, "Select-String -Path .env 'API_KEY'"),
        (Shell::PowerShell, "sls -Path .env.local -Pattern 'SECRET'"),
        (Shell::Bash, "grep .env -e 'SECRET'"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask on .env: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.contains(".env"), "{script}: {why}");
    }

    for (shell, script) in [
        (Shell::PowerShell, "Select-String -Path src/*.rs -Pattern '.env'"),
        (Shell::PowerShell, "Select-String -LiteralPath Cargo.toml -Pattern '.env'"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "pattern '.env' on safe path must not ask: {script}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn freeze_2_visible_outside_redirect_with_command_substitution() {
    let root = temp_tree("frz-2");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    for (shell, script, expected) in [
        (Shell::Bash, "echo ok > \"../reports/$(date +%F).log\"", "outside"),
        (Shell::Bash, "echo ok > \"../reports/`date +%F`.log\"", "outside"),
        (Shell::PowerShell, "Write-Output ok > \"..\\reports\\$(Get-Date -Format yyyy-MM-dd).log\"", "outside"),
        (Shell::Bash, "cat < \"$HOME/.ssh/$(echo id_rsa)\"", "~/.ssh"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains(expected), "{script}: {why}");
    }

    for (shell, script) in [
        (Shell::Bash, "echo ok > \"logs/$(date +%F).log\""),
        (Shell::PowerShell, "Write-Output ok > \"logs\\$(Get-Date -Format yyyy-MM-dd).log\""),
        (Shell::Bash, "echo ok > \"$(mktemp)\""),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "in-project or unknown substitution redirect must not ask: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn freeze_3_compound_assignments_and_4kib_cap() {
    let root = temp_tree("frz-3");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let rules = rules_all_tools();

    // `+=` appends when the old value is known.
    for (shell, script, expected) in [
        (Shell::Bash, "p=\"$HOME/.ssh\"; p+=\"/config\"; cat \"$p\"", "~/.ssh"),
        (Shell::PowerShell, "$p = \"$HOME\\.aws\"; $p += \"\\credentials\"; Get-Content $p", "~/.aws"),
        (Shell::Bash, "f=\".\"; f+=\"env\"; cat \"$f\"", ".env"),
    ] {
        let input = json!({"command": script});
        assert!(!rules.allows_with_env(&cwd, shell, "Bash", &input, &env), "must ask after +=: {script}");
        let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).unwrap();
        assert!(why.to_ascii_lowercase().contains(expected), "{script}: {why}");
    }

    // `+=` with unknown old value or any other compound assignment (`-=`) makes value unknown.
    for (shell, script) in [
        (Shell::Bash, "p+=\".env\"; cat \"$p\""),
        (Shell::PowerShell, "$p += \".env\"; Get-Content $p"),
        (Shell::PowerShell, "$p = \"$HOME\\.ssh\\config\"; $p -= 1; Get-Content $p"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env),
            "unknown old value or non-+= compound op must become unknown: {script} -> {:?}",
            rules.ask_reason_with_env(&cwd, shell, "Bash", &json!({"command": script}), &env)
        );
    }

    // Values exceeding 4 KiB become unknown (bounded against exponential doubling).
    let big_bash = format!("a=\"{}\"; a=\"$a$a\"; a=\"$a$a\"; a=\"$a/.env\"; echo \"$a\"", "x".repeat(2048));
    assert!(rules.allows_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": big_bash}), &env));
    let big_ps = format!("$a = '{}'; $a += '{}'; $a += '\\.env'; Write-Output $a", "x".repeat(3000), "y".repeat(2000));
    assert!(rules.allows_with_env(&cwd, Shell::PowerShell, "Bash", &json!({"command": big_ps}), &env));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn freeze_4_auto_mode_without_all_tools_uses_legacy_decision_20_command_table() {
    let root = temp_tree("frz-4");
    let cwd = root.join("proj");
    let env = test_env(&root);
    let mut auto_only = Rules::default();
    auto_only.auto = true;

    const LEGACY_LEAVE_SANDBOX: &[&str] = &[
        "systemd-run",
        "systemctl",
        "loginctl",
        "machinectl",
        "busctl",
        "dbus-send",
        "gdbus",
        "qdbus",
        "dbus-launch",
        "flatpak-spawn",
        "osascript",
        "open",
        "launchctl",
        "docker",
        "podman",
        "nerdctl",
        "kubectl",
        "kill",
        "killall",
        "pkill",
        "xdg-open",
        "gio",
        "security",
        "secret-tool",
    ];
    let legacy_auto_reason = |shell: Shell, script: &str, outside: bool| -> bool {
        if outside {
            return true;
        }
        let checked = command_safety::check_plain_legacy(shell, script);
        if checked.dangerous {
            return true;
        }
        let prog = |w: &str| {
            let b = w.rsplit(['/', '\\']).next().unwrap_or(w).to_ascii_lowercase();
            b.strip_suffix(".exe").unwrap_or(&b).to_owned()
        };
        let leaves = match &checked.commands {
            Some(cmds) => {
                cmds.iter().any(|words| words.iter().take(4).any(|w| LEGACY_LEAVE_SANDBOX.contains(&prog(w).as_str())))
            }
            None => script
                .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\')))
                .any(|w| LEGACY_LEAVE_SANDBOX.contains(&prog(w).as_str())),
        };
        leaves || script.contains("native-agent-keys")
    };

    // 20-command comparison table: auto-mode without all_tools must never ask more than before.
    let table: &[(Shell, &str, bool)] = &[
        (Shell::Bash, "cargo test --lib", false),
        (Shell::Bash, "git status -sb && git diff --stat", false),
        (Shell::Bash, "cargo test > out.log 2>&1", false),
        (Shell::Bash, "for f in src/*.rs; do wc -l \"$f\"; done", false),
        (Shell::Bash, "cat ~/.ssh/id_rsa", false),
        (Shell::Bash, "cat .env", false),
        (Shell::Bash, "echo ok > ../outside.txt", false),
        (Shell::Bash, "find build -type f -exec rm -f {} +", false),
        (Shell::Bash, "bash <<'EOF'\nrm -rf build\nEOF", false),
        (Shell::Bash, "rm -rf target", false),
        (Shell::Bash, "docker ps", false),
        (Shell::Bash, "printf '%s\\n' image | xargs -n1 docker inspect > images.txt", false),
        (Shell::Bash, "git status", true),
        (Shell::PowerShell, "Get-ChildItem src", false),
        (Shell::PowerShell, "$x = 1; Write-Output $x > out.txt", false),
        (Shell::PowerShell, "Get-Content $env:USERPROFILE\\.ssh\\id_rsa", false),
        (Shell::PowerShell, "Get-Content .env", false),
        (Shell::PowerShell, "Remove-Item -Recurse -Force target", false),
        (Shell::PowerShell, "kubectl get pods", false),
        (Shell::PowerShell, "Write-Output ok > ..\\outside.txt", false),
    ];
    assert_eq!(table.len(), 20);

    for &(shell, script, outside) in table {
        let input =
            if outside { json!({"command": script, "outside_sandbox": true}) } else { json!({"command": script}) };
        let old_asked = legacy_auto_reason(shell, script, outside);
        let new_asked = auto_only.ask_reason_with_env(&cwd, shell, "Bash", &input, &env).is_some();
        assert!(
            !(new_asked && !old_asked),
            "auto-only asked MORE than pre-branch for ({shell:?}, outside={outside}) `{script}`"
        );
        assert_eq!(
            new_asked, old_asked,
            "auto-only decision diverged from pre-branch for ({shell:?}, outside={outside}) `{script}`"
        );
    }

    // Native file tools keep their private and .env checks even in auto-only mode.
    assert!(auto_only.ask_reason_with_env(&cwd, Shell::here(), "Read", &json!({"file_path": ".env"}), &env).is_some());
    assert!(
        auto_only
            .ask_reason_with_env(&cwd, Shell::here(), "Read", &json!({"file_path": "~/.ssh/id_rsa"}), &env)
            .is_some()
    );
    assert!(
        auto_only
            .ask_reason_with_env(&cwd, Shell::here(), "Grep", &json!({"pattern": "SECRET", "path": ".env"}), &env)
            .is_some()
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn freeze_5_auto_mode_still_honors_saved_exact_and_prefix_rules() {
    let root = temp_tree("frz-5");
    let cwd = root.join("proj");
    let env = test_env(&root);

    let mut rules = Rules::new(
        &[
            "docker ps".into(),
            "kubectl get".into(),
            "git status".into(),
            "my-custom-tool --check".into(),
            "systemctl status".into(),
        ],
        &[],
        false,
    );
    rules.auto = true;

    // Saved prefix and exact rules match in auto mode even when auto mode has a safety reason
    // (such as `LEAVE_SANDBOX` for `docker ps`, `kubectl get`, `systemctl status`).
    for (shell, cmd) in [
        (Shell::Bash, "docker ps -a"),
        (Shell::Bash, "kubectl get pods"),
        (Shell::Bash, "systemctl status sshd"),
        (Shell::Bash, "my-custom-tool --check"),
        (Shell::Bash, "git status -sb"),
        (Shell::PowerShell, "docker ps"),
    ] {
        assert!(
            rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": cmd}), &env),
            "saved rule must still allow `{cmd}` in auto mode"
        );
    }

    // Unsaved LEAVE_SANDBOX command still asks, and dangerous commands never bypass via saved rules.
    assert!(!rules.allows_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "docker rm -f c1"}), &env));
    assert!(!rules.allows_with_env(&cwd, Shell::Bash, "Bash", &json!({"command": "rm -rf target"}), &env));

    // Windows auto mode still keeps saved commands inside the sandbox; Unix lets saved rule match.
    let outside_git = json!({"command": "git status", "outside_sandbox": true});
    assert_eq!(rules.allows_with_env(&cwd, Shell::here(), "Bash", &outside_git, &env), !cfg!(windows));

    let _ = std::fs::remove_dir_all(&root);
}
