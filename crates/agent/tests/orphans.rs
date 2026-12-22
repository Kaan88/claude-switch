//! The list of process groups that the headless binary's helper would kill (`orphans`): it holds
//! what runs and nothing else, and what cannot be put on it does not run. One test, since the list
//! is the process's.
#![cfg(unix)]

use std::io::Read as _;
use std::os::fd::{AsRawFd as _, IntoRawFd as _};
use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::mcp::{ServerSpec, ServerState};
use claude_switch_agent::tools::{Context, bash};
use claude_switch_agent::{Config, Event, Format, Secret, Session, orphans, runtime};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

fn run(cx: &Context, input: Value) -> Result<String, String> {
    runtime::get().block_on(bash::run(cx, "t", input.as_object().unwrap(), &[]))
}

#[test]
fn the_list_holds_what_runs_and_nothing_else() {
    let (mut list, write) = std::io::pipe().unwrap();
    // SAFETY: a flag on the test's own pipe, so that reading what is there does not wait.
    unsafe { libc::fcntl(list.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let write = write.into_raw_fd();
    orphans::report_to(write);
    let mut bytes = Vec::new();
    let mut left = || {
        let _ = list.read_to_end(&mut bytes);
        orphans::left(&bytes)
    };
    let dir = std::env::temp_dir().join(format!("cs-agent-orphans-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cx = Context::new(dir.clone());

    // A command that ended, and one that runs on.
    run(&cx, json!({"command": "echo done"})).unwrap();
    assert!(left().is_empty());
    run(&cx, json!({"command": "echo $$ > pid; exec sleep 60", "run_in_background": true})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let pid: i32 = loop {
        if let Ok(pid) = std::fs::read_to_string(dir.join("pid")).unwrap_or_default().trim().parse() {
            break pid;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(left(), [pid]);
    cx.shells.end_all();
    let drain_deadline = Instant::now() + Duration::from_secs(30);
    while !left().is_empty() && Instant::now() < drain_deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(left().is_empty());

    // Servers that cannot be started, end at once, or die after they have answered.
    let mcp = |name: &str, command: &str, script: Option<&str>| ServerSpec {
        name: name.into(),
        command: command.into(),
        args: script.map(|s| vec!["-c".into(), s.into()]).unwrap_or_default(),
        ..ServerSpec::default()
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Read", json!({"file_path": "pid"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    config.mcp_servers = vec![
        mcp("gone", "no-such-server-here", None),
        mcp("quits", "sh", Some("echo why >&2; exit 3")),
        mcp("works", env!("CARGO_BIN_EXE_fake-mcp"), None),
    ];
    let session = Session::open("s", config, Conversation::empty(), Arc::new(|| ())).unwrap();
    session.send("go");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !session.drain().iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let states: Vec<ServerState> = session.mcp().into_iter().map(|s| s.state).collect();
    assert!(matches!(&states[0], ServerState::Failed(_)), "{states:?}");
    assert!(matches!(&states[1], ServerState::Failed(why) if why.contains("why")), "{states:?}");
    let running = left();
    assert_eq!(running.len(), 1, "only the server that answered: {running:?}");
    // When it dies it is held, so its number stays its own until it is let go of.
    let works = running[0];
    // SAFETY: a process this test started.
    unsafe { libc::kill(works, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(300));
    // SAFETY: signal 0 only asks.
    assert_eq!(unsafe { libc::kill(works, 0) }, 0, "not reaped behind its owner's back");
    assert!(left().contains(&works));
    drop(session);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !left().is_empty() {
        assert!(Instant::now() < deadline, "servers are let go of with the session");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Without a helper nothing is started.
    let (read, gone) = std::io::pipe().unwrap();
    drop(read);
    orphans::report_to(gone.as_raw_fd());
    let why = run(&cx, json!({"command": "echo ran > ran"})).unwrap_err();
    assert!(why.starts_with("Cannot start the shell"), "{why}");
    assert!(!dir.join("ran").exists());
    let _ = std::fs::remove_dir_all(dir);
}
