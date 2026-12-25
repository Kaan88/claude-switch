//! Join tests for auto mode + native/ask-less:
//! - Four combinations of `(auto, all_tools)` with a plain command, a write outside the project,
//!   a `docker` command, a `.env` read by command and by `Read`, and native file tool checks.
//! - End-to-end Session test proving `auto=on, all_tools=on` keeps commands in the sandbox and
//!   every question shows one true reason.
//! - 24 everyday PowerShell commands (builds, git, gh, rg, loops, in-project redirections) in
//!   `auto=on, all_tools=off` compared before vs after the merge so none asks more.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::command_safety::{self, Shell};
use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::path_policy::EnvView;
use claude_switch_agent::rules::Rules;
use claude_switch_agent::sandbox::testing::SandboxOverride;
use claude_switch_agent::sandbox::{Availability, PreparedCommand};
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn temp_tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cs-auto-join-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("proj/src")).unwrap();
    std::fs::create_dir_all(root.join("proj/.git")).unwrap();
    std::fs::create_dir_all(root.join("proj/.claude")).unwrap();
    std::fs::create_dir_all(root.join("home/.ssh")).unwrap();
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    std::fs::write(root.join("proj/src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(root.join("proj/.env"), "API_KEY=secret-fixture\n").unwrap();
    std::fs::write(root.join("proj/.env.example"), "API_KEY=placeholder\n").unwrap();
    std::fs::write(root.join("proj/.git/config"), "[core]\n").unwrap();
    std::fs::write(root.join("proj/.claude/settings.json"), "{}\n").unwrap();
    std::fs::write(root.join("proj/.mcp.json"), "{}\n").unwrap();
    std::fs::write(root.join("home/.ssh/id_rsa"), "fixture-private-key\n").unwrap();
    root
}

fn test_env(root: &Path) -> EnvView {
    let home = root.join("home").to_string_lossy().into_owned();
    let tmp = root.join("tmp").to_string_lossy().into_owned();
    EnvView::from_pairs([
        ("HOME", home.as_str()),
        ("USERPROFILE", home.as_str()),
        ("TMPDIR", tmp.as_str()),
        ("TEMP", tmp.as_str()),
        ("TMP", tmp.as_str()),
    ])
}

fn rules_for(auto: bool, all_tools: bool) -> Rules {
    let mut r = Rules::default();
    r.auto = auto;
    r.all_tools = all_tools;
    r
}

fn open_session(model: &FakeModel, cwd: &Path, auto: bool, all_tools: bool) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut cfg = Config::new(Format::Anthropic, &model.url, Secret::new("test-key"), "claude-sonnet-4-5");
    cfg.cwd = cwd.to_path_buf();
    cfg.claude_home = None;
    let rules = rules_for(auto, all_tools);
    cfg.rules = rules.shared();
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open("auto-join", cfg, Conversation::empty(), wake).unwrap();
    (s, rx)
}

fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut out = Vec::new();
    loop {
        out.extend(s.drain());
        if out.iter().any(|e| matches!(e, Event::Idle(_))) || (s.is_asking() && !s.is_running()) {
            out.extend(s.drain());
            return out;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "session did not settle; saw {out:?}");
        let _ = wake.recv_timeout(left.min(Duration::from_millis(50)));
    }
}

#[test]
fn four_switch_combinations_matrix() {
    let _sb = SandboxOverride::availability(Availability::Ready);
    let root = temp_tree("matrix");
    let cwd = root.join("proj");
    let env = test_env(&root);

    let combos = [(false, false), (false, true), (true, false), (true, true)];

    for shell in [Shell::PowerShell, Shell::Bash] {
        let plain = if shell == Shell::PowerShell { "Write-Output hello" } else { "echo hello" };
        let redirect_out =
            if shell == Shell::PowerShell { r"Write-Output x > ..\outside.txt" } else { "echo x > ../outside.txt" };
        let dotenv_cmd = if shell == Shell::PowerShell { "Get-Content .env" } else { "cat .env" };

        for (auto, all_tools) in combos {
            let rules = rules_for(auto, all_tools);
            let label = format!("({shell:?}, auto={auto}, all_tools={all_tools})");

            // 1. Plain command: asks only when both off; allowed otherwise.
            let plain_in = json!({"command": plain});
            assert_eq!(rules.allows_with_env(&cwd, shell, "Bash", &plain_in, &env), auto || all_tools, "plain {label}");
            assert!(rules.ask_reason_with_env(&cwd, shell, "Bash", &plain_in, &env).is_none(), "plain reason {label}");

            // 2a. Write outside project via native Write: ALWAYS asks with one true reason.
            let write_out = json!({"file_path": "../outside.txt", "content": "x"});
            assert!(!rules.allows_with_env(&cwd, shell, "Write", &write_out, &env), "Write outside {label}");
            let why = rules.ask_reason_with_env(&cwd, shell, "Write", &write_out, &env).expect("Write outside reason");
            assert!(why.to_ascii_lowercase().contains("outside"), "{label}: {why}");

            // 2b. Write outside project via command redirection:
            //     - auto=off -> asks (both all_tools off and on)
            //     - auto=on  -> runs in sandbox (OS sandbox blocks the write)
            let redir_in = json!({"command": redirect_out});
            assert_eq!(rules.allows_with_env(&cwd, shell, "Bash", &redir_in, &env), auto, "redirect outside {label}");
            if !auto {
                let why =
                    rules.ask_reason_with_env(&cwd, shell, "Bash", &redir_in, &env).expect("outside redirect reason");
                assert!(why.to_ascii_lowercase().contains("outside"), "{label}: {why}");
            }

            // 2c. Leaving the sandbox (`outside_sandbox: true`): ALWAYS asks when auto=on,
            //     even when `all_tools=on`.
            if auto {
                let outside_flag = json!({"command": plain, "outside_sandbox": true});
                assert!(
                    !rules.allows_with_env(&cwd, shell, "Bash", &outside_flag, &env),
                    "outside_sandbox must ask even with all_tools {label}"
                );
                let why = rules
                    .ask_reason_with_env(&cwd, shell, "Bash", &outside_flag, &env)
                    .expect("outside_sandbox reason");
                assert!(why.contains("outside the sandbox"), "{label}: {why}");
            }

            // 3. `docker` command:
            //    - (off, off): asks
            //    - (off, on):  allows (unsandboxed)
            //    - (on, off):  asks ("Can reach outside the sandbox.")
            //    - (on, on):   asks ("Can reach outside the sandbox.")
            let docker_in = json!({"command": "docker ps"});
            let expect_docker = !auto && all_tools;
            assert_eq!(
                rules.allows_with_env(&cwd, shell, "Bash", &docker_in, &env),
                expect_docker,
                "docker ps {label}"
            );
            if auto {
                let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &docker_in, &env).expect("docker reason");
                assert!(why.contains("outside the sandbox"), "{label}: {why}");
            }

            // 4a. `.env` read by command:
            //     - (off, off): asks (".env")
            //     - (off, on):  asks (".env")
            //     - (on, off):  allows in sandbox (pre-merge auto-only behavior)
            //     - (on, on):   asks (".env")
            let env_cmd_in = json!({"command": dotenv_cmd});
            let expect_env_cmd = auto && !all_tools;
            assert_eq!(
                rules.allows_with_env(&cwd, shell, "Bash", &env_cmd_in, &env),
                expect_env_cmd,
                ".env cmd {label}"
            );
            if !expect_env_cmd {
                let why = rules.ask_reason_with_env(&cwd, shell, "Bash", &env_cmd_in, &env).expect(".env cmd reason");
                assert!(why.contains(".env"), "{label}: {why}");
            }

            // 4b. `.env` read by native Read: ALWAYS asks in all 4 combinations (`.env.example` allowed).
            let read_env = json!({"file_path": ".env"});
            assert!(!rules.allows_with_env(&cwd, shell, "Read", &read_env, &env), "Read .env {label}");
            let why = rules.ask_reason_with_env(&cwd, shell, "Read", &read_env, &env).expect("Read .env reason");
            assert!(why.contains(".env"), "{label}: {why}");
            assert!(
                rules.allows_with_env(&cwd, shell, "Read", &json!({"file_path": ".env.example"}), &env),
                "Read .env.example must be allowed {label}"
            );

            // 5. Native Read/Grep/Glob/Write/Edit keep private & protected checks in BOTH modes.
            for (tool, input) in [
                ("Read", json!({"file_path": "~/.ssh/id_rsa"})),
                ("Grep", json!({"pattern": "fixture", "path": "~/.ssh"})),
                ("Glob", json!({"pattern": "*", "path": "~/.ssh"})),
            ] {
                assert!(!rules.allows_with_env(&cwd, shell, tool, &input, &env), "{tool} private {label}");
                let why = rules.ask_reason_with_env(&cwd, shell, tool, &input, &env).expect("private reason");
                assert!(why.contains("private location"), "{tool} {label}: {why}");
            }
            for protected in [".git/config", ".claude/settings.json", ".mcp.json"] {
                let w = json!({"file_path": protected, "content": "x"});
                assert!(!rules.allows_with_env(&cwd, shell, "Write", &w, &env), "Write {protected} {label}");
                let why = rules.ask_reason_with_env(&cwd, shell, "Write", &w, &env).expect("protected reason");
                assert!(why.contains("protected file"), "Write {protected} {label}: {why}");
                let e = json!({"file_path": protected, "old_string": "a", "new_string": "b"});
                assert!(!rules.allows_with_env(&cwd, shell, "Edit", &e, &env), "Edit {protected} {label}");
            }
        }

        // Saved "always run outside" rule permits leaving the sandbox for named non-shell program
        // in both `(on, off)` and `(on, on)`; ordinary saved rule does not on Windows.
        for all_tools in [false, true] {
            let mut rules = rules_for(true, all_tools);
            let docker_out = json!({"command": "docker ps", "outside_sandbox": true});
            rules.add_command("docker ps");
            #[cfg(windows)]
            assert!(
                !rules.allows_with_env(&cwd, shell, "Bash", &docker_out, &env),
                "ordinary rule must not authorize outside_sandbox on Windows (all_tools={all_tools})"
            );
            assert!(rules.add_outside_command("docker"));
            assert!(
                rules.allows_with_env(&cwd, shell, "Bash", &docker_out, &env),
                "saved outside-sandbox rule must allow docker outside_sandbox (all_tools={all_tools})"
            );
            assert!(
                rules.allows_with_env(&cwd, shell, "Bash", &json!({"command": "docker ps"}), &env),
                "saved outside-sandbox rule covers LEAVE_SANDBOX docker (all_tools={all_tools})"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn both_switches_on_keeps_commands_in_sandbox_and_questions_have_one_true_reason() {
    let sandbox_launches = Arc::new(AtomicUsize::new(0));
    let launches_hook = sandbox_launches.clone();
    let _sb = SandboxOverride::ready_with_launcher(move |_sb, cmd| {
        launches_hook.fetch_add(1, Ordering::SeqCst);
        Ok(PreparedCommand { command: cmd, launcher_status: None, container_record: None, proxy: None })
    });

    let root = temp_tree("session-both-on");
    let cwd = root.join("proj");

    // 1. Both switches ON: plain command runs unasked INSIDE the sandbox.
    let plain_cmd = if cfg!(windows) { "Write-Output sandboxed-ok" } else { "echo sandboxed-ok" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("c1", "Bash", json!({"command": plain_cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open_session(&model, &cwd, true, true);
    s.send("run plain");
    let events = settle(&s, &wake);
    assert!(events.iter().any(|e| matches!(e, Event::Idle(_))), "plain command should complete unasked: {events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "plain command must not ask");
    assert_eq!(
        sandbox_launches.load(Ordering::SeqCst),
        1,
        "with auto=on and all_tools=on, command MUST run inside the sandbox"
    );
    s.close();

    // 2. Auto OFF, all_tools ON: plain command runs unasked OUTSIDE the sandbox.
    sandbox_launches.store(0, Ordering::SeqCst);
    let model_off = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("c2", "Bash", json!({"command": plain_cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s_off, wake_off) = open_session(&model_off, &cwd, false, true);
    s_off.send("run plain unsandboxed");
    let events_off = settle(&s_off, &wake_off);
    assert!(events_off.iter().any(|e| matches!(e, Event::Idle(_))), "{events_off:?}");
    assert_eq!(sandbox_launches.load(Ordering::SeqCst), 0, "with auto=off, sandbox launcher must not run");
    s_off.close();

    // 3. Both switches ON: leaving the sandbox, docker, Read .env, and Write outside (outside both
    //    `cwd` and the process temp root) each ask with ONE true non-empty reason and never start
    //    the sandbox launcher.
    let outside_write = Path::new(env!("CARGO_MANIFEST_DIR")).join("cs-join-outside-must-not-exist.txt");
    for (id, tool, input, expected_substr) in [
        ("ask_out", "Bash", json!({"command": plain_cmd, "outside_sandbox": true}), "outside the sandbox"),
        ("ask_docker", "Bash", json!({"command": "docker ps"}), "outside the sandbox"),
        ("ask_env", "Read", json!({"file_path": ".env"}), ".env"),
        ("ask_write", "Write", json!({"file_path": outside_write.to_string_lossy(), "content": "x"}), "outside"),
    ] {
        sandbox_launches.store(0, Ordering::SeqCst);
        let m = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call(id, tool, input)], Tokens::default()),
            fake::anthropic_turn(&["after"], &[], Tokens::default()),
        ]);
        let (sess, w) = open_session(&m, &cwd, true, true);
        sess.send("try guarded call");
        let ev = settle(&sess, &w);
        assert!(ev.iter().any(|e| matches!(e, Event::Ask { id: got, .. } if got == id)), "{id} must ask: {ev:?}");
        let reason = sess.ask_reason(id).expect("asking call must have a cached ask_reason");
        assert!(
            reason.to_ascii_lowercase().contains(expected_substr),
            "{id} reason `{reason}` must contain `{expected_substr}`"
        );
        assert_eq!(reason.lines().count(), 1, "{id} must show one concise reason line: {reason:?}");
        assert_eq!(sandbox_launches.load(Ordering::SeqCst), 0, "{id} must not launch before approval");
        sess.close();
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn auto_on_all_tools_off_twenty_four_everyday_powershell_commands_before_and_after() {
    let _sb = SandboxOverride::availability(Availability::Ready);
    let root = temp_tree("ps24");
    let cwd = root.join("proj");
    let env = test_env(&root);

    let mut auto_only = Rules::default();
    auto_only.auto = true;

    // Exact pre-merge auto-mode predicate from native/auto-mode-main (2b5e99ed).
    const PRE_MERGE_LEAVE_SANDBOX: &[&str] = &[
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
    let prog_name = |word: &str| {
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
        for ext in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
            if let Some(s) = base.strip_suffix(ext) {
                return s.to_owned();
            }
        }
        base
    };
    let pre_merge_auto_allows = |script: &str| -> bool {
        let checked = command_safety::check_plain_legacy(Shell::PowerShell, script);
        if checked.dangerous {
            return false;
        }
        let leaves = match &checked.commands {
            Some(commands) => commands
                .iter()
                .any(|words| words.iter().take(4).any(|w| PRE_MERGE_LEAVE_SANDBOX.contains(&prog_name(w).as_str()))),
            None => script
                .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\')))
                .any(|w| PRE_MERGE_LEAVE_SANDBOX.contains(&prog_name(w).as_str())),
        };
        !leaves && !script.contains("native-agent-keys")
    };

    // 24 everyday PowerShell commands covering builds, git, gh, rg, loops, and in-project redirections.
    let everyday_ps: &[&str] = &[
        // Builds & checks
        "cargo check --workspace",
        "cargo test --locked -p claude-switch-agent",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "cargo fmt --all -- --check",
        "cargo build --release -p claude-switch",
        // Git
        "git status --short",
        "git diff --stat origin/main...HEAD",
        "git log -n 20 --oneline --decorate",
        "git branch -vv",
        "git show --stat HEAD",
        // GitHub CLI
        "gh pr list --state open --limit 10",
        "gh pr view 183 --json title,state,statusCheckRollup",
        "gh run list --limit 5",
        // ripgrep & PowerShell search/inspection
        r#"rg -n "fn main" src/"#,
        r#"rg -n "auto_mode|sandbox" crates/ bins/ | Select-Object -First 30"#,
        "Get-ChildItem -Recurse src -Filter *.rs | Measure-Object",
        // Loops & pipelines
        r#"foreach ($f in Get-ChildItem src -Filter *.rs) { Select-String -Path $f.FullName -Pattern "pub fn" }"#,
        r#"Get-ChildItem crates -Directory | ForEach-Object { Write-Output $_.Name }"#,
        r#"for ($i = 0; $i -lt 5; $i++) { Write-Output "step $i" }"#,
        // Redirections into the project
        "cargo test -p claude-switch-agent --lib > build-test.log 2>&1",
        "git status --short | Out-File -FilePath status.txt -Encoding utf8",
        r#"rg -n "TODO" crates/ > todos.txt"#,
        // Variables & env setup in script
        r#"$files = Get-ChildItem src\*.rs; ($files | Measure-Object).Count"#,
        r#"$env:RUST_BACKTRACE = "1"; cargo test -p claude-switch-agent rules::tests"#,
    ];
    assert!(everyday_ps.len() >= 20);

    for script in everyday_ps {
        let input = json!({"command": script});
        let before_allowed = pre_merge_auto_allows(script);
        let after_allowed = auto_only.allows_with_env(&cwd, Shell::PowerShell, "Bash", &input, &env);
        let after_reason = auto_only.ask_reason_with_env(&cwd, Shell::PowerShell, "Bash", &input, &env);
        assert!(before_allowed, "pre-merge auto mode unexpectedly asked on `{script}`");
        assert!(
            after_allowed,
            "post-merge auto=on,all_tools=off asked MORE than before on `{script}`: reason={after_reason:?}"
        );
        assert!(after_reason.is_none(), "unexpected ask_reason for `{script}`: {after_reason:?}");
    }

    let _ = std::fs::remove_dir_all(&root);
}
