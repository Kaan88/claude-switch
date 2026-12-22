//! Many chats share one runtime: idle MCP servers, one set per tab, must not take from it what the
//! other chats' tools and requests need. A test binary of its own, as the runtime is the process's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::mcp::{ServerSpec, ServerState};
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

/// More tabs than one has open, each with two servers.
const TABS: usize = 10;

fn server(name: &str, dir: &Path) -> ServerSpec {
    ServerSpec {
        name: name.into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
        quiet: vec!["pid".into()],
        ..ServerSpec::default()
    }
}

/// How many of the stand-ins that ran in `dir` still run: each holds a lock there.
fn alive(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("alive-"))
        .filter(|f| std::fs::OpenOptions::new().read(true).write(true).open(f.path()).unwrap().try_lock().is_err())
        .count()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Each running server's output has one thread, which ends with it.
fn readers(running: usize) {
    #[cfg(windows)]
    until(&format!("{running} threads read servers' output"), || {
        claude_switch_agent::mcp::READERS.load(std::sync::atomic::Ordering::Relaxed) == running
    });
    #[cfg(not(windows))]
    let _ = running;
}

/// A tab with two servers: its turn reads a file and calls one of them.
fn tab(dir: &Path, file: &Path, n: usize) -> (Session, mpsc::Receiver<()>, FakeModel) {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("r", "Read", json!({"file_path": file})), Call("m", "mcp__one__pid", json!({}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    config.mcp_servers = vec![server("one", dir), server("two", dir)];
    (Session::open(format!("tab-{n}"), config, Conversation::empty(), wake).unwrap(), rx, model)
}

#[test]
fn idle_mcp_servers_of_many_tabs_leave_every_chat_its_tools() {
    let dir: PathBuf = std::env::temp_dir().join(format!("cs-many-tabs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("track"), "").unwrap();
    let file = dir.join("note.txt");
    std::fs::write(&file, "what the file says").unwrap();
    let mut tabs = Vec::new();
    for n in 0..TABS {
        let (s, woke, model) = tab(&dir, &file, n);
        s.send("Read the note");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        while !seen.iter().any(|e| matches!(e, Event::Idle(_))) {
            assert!(Instant::now() < deadline, "tab {n} is stuck beside {} idle servers: {seen:?}", 2 * n);
            let _ = woke.recv_timeout(Duration::from_millis(50));
            seen.extend(s.drain());
        }
        assert!(s.mcp().iter().all(|m| matches!(m.state, ServerState::Ready { .. })), "tab {n}: {:?}", s.mcp());
        let answers = model.model_requests()[1].json()["messages"].to_string();
        assert!(answers.contains("what the file says") && answers.contains("server "), "tab {n}: {answers}");
        tabs.push(s);
    }
    assert_eq!(alive(&dir), 2 * TABS);
    readers(2 * TABS);
    // Closing a tab ends its own servers, and only those.
    drop(tabs.pop());
    until("a closed tab's servers end", || alive(&dir) == 2 * (TABS - 1));
    readers(2 * (TABS - 1));
    drop(tabs);
    until("every server ends", || alive(&dir) == 0);
    readers(0);
    std::fs::remove_dir_all(dir).unwrap();
}
