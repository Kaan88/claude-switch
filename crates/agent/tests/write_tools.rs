//! N4: Write, Edit and Bash, and asking before they run.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::tools::{Context, Edit, Handler, Read, Write, bash};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session, declined_with};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let p = std::env::temp_dir().join(format!("cs-write-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tree(p)
    }
    fn file(&self, rel: &str, body: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn input(v: Value) -> serde_json::Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn write_asks_for_a_read_first_and_replaces_atomically() {
    let t = Tree::new("write");
    let p = t.file("a.txt", "old\n");
    let cx = Context::new(t.0.clone());
    let err = Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "new\n"}))).unwrap_err();
    assert!(err.contains("Read"), "{err}");
    Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
    Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "new\n"}))).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new\n");
    // A new file needs no read; folders are made.
    Write.call(&cx, &input(json!({"file_path": "deep/er/b.txt", "content": "b"}))).unwrap();
    assert_eq!(std::fs::read_to_string(t.0.join("deep/er/b.txt")).unwrap(), "b");
    // No temporary file is left behind.
    let names: Vec<_> = std::fs::read_dir(&t.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(names.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")), "{names:?}");
}

#[test]
fn write_keeps_a_files_bom_and_crlf_endings() {
    let t = Tree::new("write-crlf");
    let file = t.file("a.txt", b"\xef\xbb\xbfold\r\n");
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
    Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "new\ntext\r\n"}))).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"\xef\xbb\xbfnew\r\ntext\r\n");
}

#[test]
fn edit_matches_once_keeps_line_ends_and_bom_and_refuses_a_changed_file() {
    let t = Tree::new("edit");
    let p = t.file("a.rs", b"\xEF\xBB\xBFfn a() {\r\n    one();\r\n    one();\r\n}\r\n");
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "a.rs"}))).unwrap();
    let two = Edit
        .call(&cx, &input(json!({"file_path": "a.rs", "old_string": "one();", "new_string": "two();"})))
        .unwrap_err();
    assert!(two.contains("2 times"), "{two}");
    let none =
        Edit.call(&cx, &input(json!({"file_path": "a.rs", "old_string": "three();", "new_string": "x"}))).unwrap_err();
    assert!(none.contains("not in the file"), "{none}");
    Edit.call(&cx, &input(json!({"file_path": "a.rs", "old_string": "    one();\n    one();", "new_string": "    two();\n    three();"}))).unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"\xEF\xBB\xBFfn a() {\r\n    two();\r\n    three();\r\n}\r\n");
    Edit.call(
        &cx,
        &input(json!({"file_path": "a.rs", "old_string": "();", "new_string": "(1);", "replace_all": true})),
    )
    .unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"\xEF\xBB\xBFfn a() {\r\n    two(1);\r\n    three(1);\r\n}\r\n");
    // Someone else changes it: the next edit asks for a fresh read.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&p, "changed elsewhere, longer than before\n").unwrap();
    let stale =
        Edit.call(&cx, &input(json!({"file_path": "a.rs", "old_string": "changed", "new_string": "x"}))).unwrap_err();
    assert!(stale.contains("changed since it was read"), "{stale}");
}

fn shell_input(command: &str, timeout_ms: u64) -> serde_json::Map<String, Value> {
    input(json!({"command": command, "timeout": timeout_ms}))
}

fn run(cx: &Context, command: &str, timeout_ms: u64) -> Result<String, String> {
    claude_switch_agent::runtime::get().block_on(bash::run(cx, "t", &shell_input(command, timeout_ms), &[]))
}

#[test]
fn bash_reports_output_and_exit_codes() {
    let t = Tree::new("bash");
    let cx = Context::new(t.0.clone());
    let out = run(&cx, "echo hello", 60_000).unwrap();
    assert_eq!(out.trim(), "hello");
    let err = run(&cx, if cfg!(windows) { "cmd /c exit 3" } else { "echo oops >&2; exit 3" }, 60_000).unwrap_err();
    assert!(err.contains("Exit code 3"), "{err}");
    if cfg!(unix) {
        assert!(err.contains("oops"), "stderr is kept: {err}");
    }
    // The command runs in the tab's folder.
    let here = run(&cx, if cfg!(windows) { "(Get-Location).Path" } else { "pwd" }, 60_000).unwrap();
    let here = std::fs::canonicalize(here.trim()).unwrap();
    assert_eq!(here, std::fs::canonicalize(&t.0).unwrap());
}

#[test]
fn bash_shows_both_ends_and_read_opens_the_private_full_output() {
    let t = Tree::new("bashcut");
    let cx = Context::new(t.0.clone());
    let cmd =
        if cfg!(windows) { "1..20000 | ForEach-Object { \"line $_\" }" } else { "seq 1 20000 | sed 's/^/line /'" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("long", "Bash", json!({"command": cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (session, wake) = open(&model, &t.0);
    session.send("run the command");
    settle(&session, &wake);
    session.answer("long", Answer::Once);
    let events = settle(&session, &wake);
    let out = events
        .iter()
        .find_map(|event| match event {
            Event::ToolResult { output, is_error: false, .. } => Some(output),
            _ => None,
        })
        .expect("successful Bash result");
    assert!(out.len() < 52_000, "{}", out.len());
    assert!(out.contains("line 1\n") || out.contains("line 1\r\n"), "{}", &out[..50]);
    assert!(out.contains("line 20000"));
    assert!(!out.contains("line 8000"));
    let path = out.split_once("full command output saved to ").unwrap().1.split_once(']').unwrap().0;
    let body = std::fs::read_to_string(path).unwrap();
    assert_eq!(body.lines().count(), 20_000);
    assert_eq!(body.lines().nth(7999), Some("line 8000"));
    let read_input = json!({"file_path": path, "offset": 8000, "limit": 1});
    let denied = Read.call(&cx, &input(read_input.clone())).unwrap_err();
    assert!(denied.contains("another session"));
    model.push(fake::anthropic_turn(&[], &[Call("own-log", "Read", read_input)], Tokens::default()));
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    session.send("Read the output");
    let events = settle(&session, &wake);
    let read = events
        .iter()
        .find_map(|e| match e {
            Event::ToolResult { output, is_error: false, .. } => Some(output),
            _ => None,
        })
        .expect("the owning session can read its output");
    assert!(read.contains("8000\tline 8000"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn bash_runs_with_unattended_tool_settings() {
    let t = Tree::new("bash-unattended");
    let cmd = if cfg!(windows) {
        "if ($env:GIT_PAGER -ne 'cat' -or $env:GIT_EDITOR -ne 'false' -or $env:GIT_TERMINAL_PROMPT -ne '0') { exit 3 }; Read-Host 'value'"
    } else {
        "test \"$GIT_PAGER:$GIT_EDITOR:$GIT_TERMINAL_PROMPT:$SSH_ASKPASS_REQUIRE\" = cat:false:0:never || exit 3; IFS= read -r value"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("input", "Bash", json!({"command": cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (session, wake) = open(&model, &t.0);
    session.send("run the command");
    settle(&session, &wake);
    session.answer("input", Answer::Once);
    let events = settle(&session, &wake);
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { output, is_error: true, .. }
        if output.contains("Exit code 1") && (output.contains("without interactive input") || output.contains("NonInteractive")))));
}

#[test]
fn bash_keeps_configured_git_ssh_options_while_disabling_prompts() {
    let t = Tree::new("git-ssh");
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git").args(args).current_dir(&t.0).status().unwrap();
        assert!(result.success(), "Git config setup failed");
    };
    git(&["init", "-q"]);
    git(&["config", "core.sshCommand", "ssh -F fixture.conf"]);
    let cmd = if cfg!(windows) {
        "if (!$env:GIT_SSH_COMMAND -and $env:SSH_ASKPASS_REQUIRE -eq 'never' -and (git config --get core.sshCommand) -eq 'ssh -F fixture.conf') { echo configured } else { exit 3 }"
    } else {
        "test -z \"$GIT_SSH_COMMAND\" && test \"$SSH_ASKPASS_REQUIRE\" = never && test \"$(git config --get core.sshCommand)\" = 'ssh -F fixture.conf' && echo configured"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("ssh-check", "Bash", json!({"command": cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, wake) = mpsc::channel();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = t.0.clone();
    config.shell_env_remove.extend(["GIT_SSH_COMMAND".into(), "GIT_SSH_VARIANT".into()]);
    let session = Session::open(
        "ssh",
        config,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    session.send("Check a Git SSH fixture");
    settle(&session, &wake);
    session.answer("ssh-check", Answer::Once);
    assert!(settle(&session, &wake).iter().any(|event| matches!(event,
        Event::ToolResult { output, is_error: false, .. } if output.trim() == "configured")));
}

#[test]
fn auto_mode_session_approval_waits_and_only_grants_the_exact_command() {
    let t = Tree::new("auto-session");
    let cmd = "echo approved > marker";
    let tool = |id, command| {
        fake::anthropic_turn(
            &[],
            &[Call(id, "Bash", json!({"command": command, "outside_sandbox": true}))],
            Tokens::default(),
        )
    };
    let model = FakeModel::start(vec![
        tool("a", cmd),
        tool("b", cmd),
        tool("c", "echo different > other"),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.rules().write().unwrap().auto = true;
    s.send("run");
    assert_eq!(asks(&settle(&s, &wake)), [("a".to_owned(), "Bash".to_owned())]);
    assert!(!t.0.join("marker").exists());
    s.answer("a", Answer::ForSession);
    assert_eq!(asks(&settle(&s, &wake)), [("c".to_owned(), "Bash".to_owned())]);
    assert!(t.0.join("marker").exists());
    assert!(!t.0.join("other").exists());
    s.answer("c", Answer::Reject);
    settle(&s, &wake);
    assert!(!t.0.join("other").exists());
}

/// A command that starts a child that outlives it, then never ends: the timeout ends both.
#[test]
fn a_timeout_ends_the_whole_process_tree() {
    let t = Tree::new("bashtree");
    let marker = t.0.join("still-running");
    let cx = Context::new(t.0.clone());
    let cmd = if cfg!(windows) {
        format!(
            "Start-Process -NoNewWindow powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 3; Set-Content -Path \"{}\" -Value x'; Start-Sleep 60",
            marker.display()
        )
    } else {
        format!("(sleep 3; touch '{}') & sleep 60", marker.display())
    };
    let started = Instant::now();
    let err = run(&cx, &cmd, 1_000).unwrap_err();
    assert!(err.contains("did not finish"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    std::thread::sleep(Duration::from_secs(4));
    assert!(!marker.exists(), "the grandchild was ended with the shell");
}

fn open(model: &FakeModel, cwd: &Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.to_path_buf();
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

/// Events until the session is idle or asks.
fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        let done = all.iter().any(|e| matches!(e, Event::Idle(_)));
        if done || (s.is_asking() && !s.is_running()) {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn asks(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| if let Event::Ask { id, name, .. } = e { Some((id.clone(), name.clone())) } else { None })
        .collect()
}

#[test]
fn an_edit_asks_and_runs_once_allowed() {
    let t = Tree::new("ask-allow");
    let p = t.file("a.txt", "hello world\n");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Read", json!({"file_path": "a.txt"}))], Tokens::default()),
        fake::anthropic_turn(
            &[],
            &[Call("t2", "Edit", json!({"file_path": "a.txt", "old_string": "world", "new_string": "there"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Changed."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("change it");
    let events = settle(&s, &wake);
    assert_eq!(asks(&events), [("t2".to_string(), "Edit".to_string())], "{events:?}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello world\n", "nothing changed before the answer");
    s.answer("old-id", Answer::Once); // an answer for no waiting call is ignored
    assert!(s.is_asking());
    s.answer("t2", Answer::Once);
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello there\n");
    assert_eq!(model.model_requests().len(), 3);
}

#[test]
fn a_reason_given_with_a_rejection_is_the_calls_result() {
    let t = Tree::new("ask-reject-reason");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "rm -rf build"}))], Tokens::default()),
        fake::anthropic_turn(&["I'll use cargo clean."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("clean up");
    let events = settle(&s, &wake);
    assert_eq!(asks(&events).len(), 1);
    s.answer("t1", Answer::RejectWith("use cargo clean instead".into()));
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolResult { is_error: true, output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results, vec![declined_with("use cargo clean instead")], "{events:?}");
    let second = model.model_requests()[1].json()["messages"].to_string();
    assert!(second.contains("use cargo clean instead"), "{second}");
    assert!(!second.contains("The user declined to run this tool.\""), "one result only: {second}");
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn a_rejected_call_tells_the_model_and_the_turn_goes_on() {
    let t = Tree::new("ask-reject");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "echo hi"}))], Tokens::default()),
        fake::anthropic_turn(&["OK, I won't."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("run it");
    let events = settle(&s, &wake);
    assert_eq!(asks(&events).len(), 1);
    s.answer("t1", Answer::Reject);
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolResult { is_error: true, output, .. } if output.contains("declined"))),
        "{events:?}"
    );
    let second = model.model_requests()[1].json()["messages"].to_string();
    assert!(second.contains("declined"), "{second}");
}

#[test]
fn two_calls_in_one_reply_ask_in_order_and_go_on_after_both() {
    let t = Tree::new("ask-two");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("a", "Write", json!({"file_path": "x.txt", "content": "x"})),
                Call("b", "Write", json!({"file_path": "y.txt", "content": "y"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Both done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("make two files");
    let events = settle(&s, &wake);
    let ids: Vec<String> = asks(&events).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["a", "b"]);
    s.answer("a", Answer::Once);
    std::thread::sleep(Duration::from_millis(200));
    assert!(s.is_asking() && !s.is_running(), "waits for the second answer");
    assert_eq!(model.model_requests().len(), 1);
    s.answer("b", Answer::Reject);
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(t.0.join("x.txt").exists() && !t.0.join("y.txt").exists());
}

#[test]
fn stop_while_asking_leaves_the_call_unrun_and_the_history_whole() {
    let t = Tree::new("ask-stop");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Write", json!({"file_path": "z.txt", "content": "z"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Again."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("write");
    settle(&s, &wake);
    s.stop();
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Stopped))), "{events:?}");
    assert!(!t.0.join("z.txt").exists());
    s.answer("t1", Answer::Once); // too late: ignored
    s.send("next");
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(!t.0.join("z.txt").exists());
    // The request has a result for the call it made, so the provider accepts the history.
    let body = model.model_requests()[1].json()["messages"].to_string();
    assert!(body.contains("tool_result"), "{body}");
}

#[test]
fn a_message_sent_while_asking_leaves_the_call_unrun_and_starts_a_turn() {
    let t = Tree::new("ask-send");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "echo nope"}))], Tokens::default()),
        fake::anthropic_turn(&["Changed plans."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("first");
    settle(&s, &wake);
    s.send("actually, do something else");
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let body = model.model_requests()[1].json()["messages"].to_string();
    assert!(body.contains("something else") && body.contains("tool_result"), "{body}");
}

/// The window answers the moment the asks arrive: the session already waits, so the message
/// starts the next turn and is not left queued behind a turn that no longer runs.
#[test]
fn a_message_sent_the_moment_the_asks_arrive_starts_the_next_turn() {
    let t = Tree::new("ask-race");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "echo nope"}))], Tokens::default()),
        fake::anthropic_turn(&["Changed plans."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("first");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    'asked: loop {
        for e in s.drain() {
            if matches!(e, Event::Ask { .. }) {
                s.send("actually, do something else");
                break 'asked;
            }
        }
        assert!(std::time::Instant::now() < deadline, "no ask");
        let _ = wake.recv_timeout(std::time::Duration::from_millis(50));
    }
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(!s.is_running() && !s.is_asking());
    let requests = model.model_requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].json()["messages"].to_string().contains("actually, do something else"));
}

#[test]
fn stop_during_a_command_ends_it() {
    let t = Tree::new("stop-cmd");
    let marker = t.0.join("finished");
    let cmd = if cfg!(windows) {
        format!("Start-Sleep 5; Set-Content -Path \"{}\" -Value x", marker.display())
    } else {
        format!("sleep 5; touch '{}'", marker.display())
    };
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": cmd}))], Tokens::default()),
        Reply::Gate(gate_rx, Box::new(fake::anthropic_turn(&["never"], &[], Tokens::default()))),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("run");
    settle(&s, &wake);
    s.answer("t1", Answer::Once);
    std::thread::sleep(Duration::from_millis(800));
    assert!(s.is_running());
    s.stop();
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Stopped))), "{events:?}");
    drop(gate_tx);
    std::thread::sleep(Duration::from_secs(6));
    assert!(!marker.exists(), "the command was ended");
}

#[test]
fn a_saved_rule_runs_its_command_without_asking() {
    let t = Tree::new("rule");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "echo ruled"}))], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("t2", "Bash", json!({"command": "echo ruled > out.txt"}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.rules().write().unwrap().add_command("echo");
    s.send("echo it");
    let events = settle(&s, &wake);
    // The plain one ran unasked; the one with a redirection asks.
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { output, .. } if output.contains("ruled"))),
        "{events:?}"
    );
    assert_eq!(asks(&events), vec![("t2".to_owned(), "Bash".to_owned())]);
}

#[test]
fn a_file_that_is_not_utf_8_is_not_replaced_from_what_read_showed() {
    let t = Tree::new("write-1254");
    let old = b"na\xfe\xfd ba\xf0\r\n";
    let file = t.file("film.srt", old);
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "film.srt"}))).unwrap();
    let write = input(json!({"file_path": "film.srt", "content": "na\u{fffd}\u{fffd} ba\u{fffd}\n"}));
    let edit = input(json!({"file_path": "film.srt", "old_string": "na", "new_string": "ne"}));
    for why in [Write.call(&cx, &write).unwrap_err(), Edit.call(&cx, &edit).unwrap_err()] {
        assert!(why.contains("not UTF-8") && why.contains("onvert it") && why.contains("own encoding"), "{why}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), old);
    // Converted, it is a file like any other.
    std::fs::write(&file, "naşı bağ\r\n").unwrap();
    Read.call(&cx, &input(json!({"file_path": "film.srt"}))).unwrap();
    Write.call(&cx, &input(json!({"file_path": "film.srt", "content": "başka\n"}))).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), "başka\r\n".as_bytes());
}

/// An answer is for the file the link led to when the card came, not for another one it leads to by now.
#[cfg(unix)]
#[test]
fn an_approved_write_through_a_link_holds_for_the_file_it_was_asked_for() {
    use std::os::unix::fs::symlink;
    let t = Tree::new("ask-link");
    let (a, b) = (t.file("a.txt", "text\n"), t.file("b.txt", "text\n"));
    let link = t.0.join("link.txt");
    symlink(&a, &link).unwrap();
    let read = |id, file: &str| Call(id, "Read", json!({"file_path": file}));
    let edit = json!({"file_path": "link.txt", "old_string": "text", "new_string": "agent"});
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[read("r1", "a.txt"), read("r2", "b.txt")], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("e1", "Edit", edit.clone())], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("e2", "Edit", edit)], Tokens::default()),
        fake::anthropic_turn(&["Changed."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("change it");
    settle(&s, &wake);
    std::fs::remove_file(&link).unwrap();
    symlink(&b, &link).unwrap();
    s.answer("e1", Answer::Once);
    let events = settle(&s, &wake);
    let refused = |e: &Event| matches!(e, Event::ToolResult { output, is_error: true, .. } if output.contains("make the call again"));
    assert!(events.iter().any(refused), "{events:?}");
    let texts = || [&a, &b].map(|file| std::fs::read_to_string(file).unwrap());
    assert_eq!(texts(), ["text\n", "text\n"]);
    // Asked again, it is for the other file.
    s.answer("e2", Answer::Once);
    settle(&s, &wake);
    assert_eq!(texts(), ["text\n", "agent\n"]);
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
}
