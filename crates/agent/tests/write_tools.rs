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

/// A symbolic link to a file. `false`: this user has not the right that Windows asks for.
fn file_link(at: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, at);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, at);
    // ERROR_PRIVILEGE_NOT_HELD.
    if cfg!(windows) && made.as_ref().is_err_and(|e| e.raw_os_error() == Some(1314)) {
        println!("skipped: no right to make symbolic links");
        return false;
    }
    made.unwrap();
    true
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
        assert!(why.contains("into a copy,") && why.contains("Undo does not cover commands"), "{why}");
        assert_eq!(why.contains("Get-Content -Encoding"), cfg!(windows), "{why}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), old);
    // Converted, it is a file like any other.
    std::fs::write(&file, "naşı bağ\r\n").unwrap();
    Read.call(&cx, &input(json!({"file_path": "film.srt"}))).unwrap();
    Write.call(&cx, &input(json!({"file_path": "film.srt", "content": "başka\n"}))).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), "başka\r\n".as_bytes());
}

/// An answer is for the file the link led to when the card came, not for another one it leads to by now.
#[test]
fn an_approved_write_through_a_link_holds_for_the_file_it_was_asked_for() {
    let t = Tree::new("ask-link");
    let (a, b) = (t.file("a.txt", "text\n"), t.file("b.txt", "text\n"));
    let link = t.0.join("link.txt");
    if !file_link(&link, &a) {
        return;
    }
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
    let why = s.ask_reason("e1").expect("the card names the file that changes");
    assert!(why.contains("a.txt"), "{why}");
    std::fs::remove_file(&link).unwrap();
    file_link(&link, &b);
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

/// What two saves in one tick of the file system's clock look like, or a tool that sets the time back.
#[test]
fn a_change_of_the_same_length_and_time_is_not_overwritten() {
    for edit in [false, true] {
        let t = Tree::new("same-stamp");
        let file = t.file("a.txt", "text one\n");
        let cx = Context::new(t.0.clone());
        Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, "text two\n").unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        let call = || {
            if edit {
                Edit.call(&cx, &input(json!({"file_path": "a.txt", "old_string": "text", "new_string": "agent"})))
            } else {
                Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "agent\n"})))
            }
        };
        let why = call().unwrap_err();
        assert!(why.contains("changed since it was read"), "{why}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "text two\n");
        Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
        call().unwrap();
    }
}

#[test]
fn a_read_that_fails_allows_no_write() {
    let t = Tree::new("failed-read");
    let file = t.file("a.txt", "one\ntwo\n");
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "a.txt", "offset": 9}))).unwrap_err();
    let why = Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "new\n"}))).unwrap_err();
    assert!(why.contains("Read"), "{why}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo\n");
}

#[test]
fn write_keeps_the_line_ends_of_a_file_that_mixes_them() {
    let t = Tree::new("write-mixed");
    let file = t.file("a.txt", "\u{feff}one\r\ntwo\nthree\nfour\r\nfive\n");
    let cx = Context::new(t.0.clone());
    let write = |content: &str| {
        Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
        Write.call(&cx, &input(json!({"file_path": "a.txt", "content": content}))).unwrap();
        std::fs::read_to_string(&file).unwrap().strip_prefix('\u{feff}').unwrap().to_owned()
    };
    assert_eq!(write("one\ntwo\n3\nfour\nfive\n"), "one\r\ntwo\n3\nfour\r\nfive\n");
    // A line that comes in takes the ending of the one before it; those after it keep their own.
    assert_eq!(write("one\nnew\ntwo\n3\nfour\nmore\nfive\n"), "one\r\nnew\r\ntwo\n3\nfour\r\nmore\r\nfive\n");
}

#[test]
fn a_link_that_a_write_would_not_mend_is_refused() {
    let t = Tree::new("broken-link");
    let link = t.0.join("link.txt");
    if !file_link(&link, Path::new("missing/../notes.txt")) {
        return;
    }
    let cx = Context::new(t.0.clone());
    let write = || Write.call(&cx, &input(json!({"file_path": "link.txt", "content": "new"})));
    let why = write().unwrap_err();
    assert!(why.contains("leads to no file"), "{why}");
    assert!(!t.0.join("notes.txt").exists());
    // Written as Windows wants it, the system says whether it leads there, and the result says so too.
    std::fs::remove_file(&link).unwrap();
    file_link(&link, &["missing", "..", "notes.txt"].iter().collect::<std::path::PathBuf>());
    let wrote = write();
    if cfg!(windows) {
        let leads = std::fs::read_to_string(&link).is_ok_and(|text| text == "new");
        let said = wrote.unwrap();
        assert_eq!(said.contains("does not lead to this file"), !leads, "{said}");
        // Past the test's own capture: which of the two it was belongs in the job's log.
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), "a link to missing\\..\\notes.txt leads there: {leads}");
        std::fs::remove_file(t.0.join("notes.txt")).unwrap();
    } else {
        assert!(wrote.is_err() && !t.0.join("notes.txt").exists(), "{wrote:?}");
    }
    // A slash in the target also hides a file that is there from Windows.
    std::fs::remove_file(&link).unwrap();
    std::fs::create_dir(t.0.join("src")).unwrap();
    std::fs::write(t.0.join("src/a.txt"), "old").unwrap();
    file_link(&link, Path::new("src/a.txt"));
    let read = Read.call(&cx, &input(json!({"file_path": "link.txt"})));
    let _ = Read.call(&cx, &input(json!({"file_path": "src/a.txt"})));
    let wrote = write();
    assert_eq!(wrote.is_ok(), read.is_ok(), "{read:?} {wrote:?}");
    let now = if wrote.is_ok() { "new" } else { "old" };
    assert_eq!(std::fs::read_to_string(t.0.join("src/a.txt")).unwrap(), now, "{wrote:?}");
    // One that only leads to a file that is not made yet is written through.
    std::fs::remove_file(&link).unwrap();
    file_link(&link, Path::new("notes.txt"));
    write().unwrap();
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "new");
}

/// No answer to its card would have mattered.
#[test]
fn a_write_through_a_broken_link_is_refused_without_a_question() {
    let t = Tree::new("ask-broken-link");
    if !file_link(&t.0.join("link.txt"), Path::new("missing/../notes.txt")) {
        return;
    }
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("w1", "Write", json!({"file_path": "link.txt", "content": "agent"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Then not."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("write it");
    let events = settle(&s, &wake);
    assert!(asks(&events).is_empty(), "{events:?}");
    let body = model.model_requests()[1].json()["messages"].to_string();
    assert!(body.contains("leads to no file"), "{body}");
    assert!(!t.0.join("notes.txt").exists());
}

/// The text is the same but for spaces that the place was found without.
#[test]
fn an_edit_that_changes_nothing_leaves_the_file_alone() {
    let t = Tree::new("same-text");
    let (file, other) = (t.file("a.txt", "one\r\n"), t.0.join("store.txt"));
    std::fs::hard_link(&file, &other).unwrap();
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
    let why =
        Edit.call(&cx, &input(json!({"file_path": "a.txt", "old_string": "one ", "new_string": "one"}))).unwrap_err();
    assert!(why.contains("nothing to change"), "{why}");
    // Still one file with two names.
    std::fs::write(&other, "both").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "both");
}

/// Package stores such as pnpm's share a project's files with other projects this way.
#[test]
fn a_file_with_other_names_is_written_and_the_model_is_told() {
    let t = Tree::new("hard-link");
    let (file, other) = (t.file("a.txt", "one\n"), t.0.join("store.txt"));
    std::fs::hard_link(&file, &other).unwrap();
    let cx = Context::new(t.0.clone());
    Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
    let edit = |old: &str, new: &str| {
        Edit.call(&cx, &input(json!({"file_path": "a.txt", "old_string": old, "new_string": new}))).unwrap()
    };
    let out = edit("one", "two");
    assert!(out.contains("hard link"), "{out}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "one\n", "the other name keeps the old text");
    // By now it is a file of its own.
    assert!(!edit("two", "three").contains("hard link"));
    std::fs::hard_link(&file, t.0.join("again.txt")).unwrap();
    Read.call(&cx, &input(json!({"file_path": "a.txt"}))).unwrap();
    let out = Write.call(&cx, &input(json!({"file_path": "a.txt", "content": "four\n"}))).unwrap();
    assert!(out.contains("hard link"), "{out}");
}

/// [`open`] with the conversation in `file`.
fn open_saved(model: &FakeModel, cwd: &Path, file: &Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.to_path_buf();
    config.claude_home = None;
    (Session::open_file("sess-1", config, file, wake).unwrap(), rx)
}

/// A question that waits through a restart is still for the file its link led to when it was asked.
#[test]
fn a_question_that_comes_back_holds_for_the_file_it_was_asked_for() {
    // As it was saved, as an earlier version saved it, and that with the link changed only then.
    for (saved, moved_before) in [(true, true), (true, false), (false, true), (false, false)] {
        let t = Tree::new(&format!("reopen-link-{saved}-{moved_before}"));
        let (link, session) = (t.0.join("link.txt"), t.0.join("s.jsonl"));
        if !file_link(&link, Path::new("one.txt")) {
            return;
        }
        let write = json!({"file_path": "link.txt", "content": "agent"});
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call("w1", "Write", write)], Tokens::default()),
            fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        ]);
        {
            let (s, wake) = open_saved(&model, &t.0, &session);
            s.send("write it");
            assert_eq!(asks(&settle(&s, &wake)).len(), 1);
        }
        let point_elsewhere = || {
            std::fs::remove_file(&link).unwrap();
            file_link(&link, Path::new("two.txt"));
        };
        if !saved {
            let text = std::fs::read_to_string(&session).unwrap();
            assert!(text.contains("write_targets"));
            std::fs::write(&session, text.replace("write_targets", "of_another_time")).unwrap();
        }
        if moved_before {
            point_elsewhere();
        }
        let (s, wake) = open_saved(&model, &t.0, &session);
        // An older card holds for what it shows now.
        let shown = if moved_before { "two.txt" } else { "one.txt" };
        assert!(s.ask_reason("w1").is_some_and(|why| why.contains(shown)));
        if !moved_before {
            point_elsewhere();
        }
        s.answer("w1", Answer::Once);
        let events = settle(&s, &wake);
        let refused = |e: &Event| matches!(e, Event::ToolResult { output, is_error: true, .. } if output.contains("make the call again"));
        let writes = !saved && moved_before;
        assert_eq!(events.iter().any(refused), !writes, "{saved} {moved_before}: {events:?}");
        assert_eq!([t.0.join("one.txt").exists(), t.0.join("two.txt").exists()], [false, writes]);
    }
}

/// Some endpoints number their calls anew in each answer.
#[test]
fn a_call_that_takes_the_id_of_a_rejected_write_is_its_own() {
    let t = Tree::new("same-id");
    t.file("a.txt", "one\n");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("call_0", "Write", json!({"file_path": "new.txt", "content": "x"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Then not."], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("call_0", "Read", json!({"file_path": "a.txt"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0);
    s.send("write it");
    settle(&s, &wake);
    s.answer("call_0", Answer::Reject);
    settle(&s, &wake);
    s.send("read it");
    let events = settle(&s, &wake);
    let read =
        |e: &Event| matches!(e, Event::ToolResult { output, is_error: false, .. } if output.contains("     1\tone"));
    assert!(events.iter().any(read), "{events:?}");
}
