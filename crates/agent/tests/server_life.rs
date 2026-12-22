//! On Linux an MCP server asks for a signal when the thread that started it ends. That thread must
//! last as long as the process: one of the runtime's workers may not (`runtime::waiting`).
#![cfg(target_os = "linux")]

use std::sync::{Arc, Barrier, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::{Config, Event, Format, Secret, Session, runtime};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn turn(s: &Session, woke: &mpsc::Receiver<()>, text: &str) {
    s.send(text);
    let deadline = Instant::now() + Duration::from_secs(40);
    while !s.drain().iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "{text}: the turn did not end");
        let _ = woke.recv_timeout(Duration::from_millis(50));
    }
}

#[test]
fn a_server_outlives_the_worker_threads_that_were_there_when_it_started() {
    let dir = std::env::temp_dir().join(format!("cs-server-life-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let call = |id| fake::anthropic_turn(&[], &[Call(id, "mcp__fake__pid", json!({}))], Tokens::default());
    let say = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let model = FakeModel::start(vec![call("a"), say(), call("b"), say()]);
    let (tx, woke) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    // `pid` answers which server of the folder it is: a second one means that the first ended.
    config.mcp_servers = vec![ServerSpec {
        name: "fake".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
        quiet: vec!["pid".into()],
        ..ServerSpec::default()
    }];
    let s = Session::open("s", config, Conversation::empty(), wake).unwrap();
    turn(&s, &woke, "one");

    // Every worker takes one of these before any goes on, and each then gives its place away.
    let rt = runtime::get();
    let workers = rt.metrics().num_workers();
    let (all, gone) = (Arc::new(Barrier::new(workers)), Arc::new(Barrier::new(workers)));
    let held: Vec<_> = (0..workers)
        .map(|_| {
            let (all, gone) = (all.clone(), gone.clone());
            rt.spawn(async move {
                all.wait();
                runtime::waiting(|| {
                    gone.wait();
                    std::thread::sleep(Duration::from_millis(500));
                });
            })
        })
        .collect();
    for task in held {
        rt.block_on(task).unwrap();
    }
    // tokio ends a thread that had nothing to do for 10 seconds.
    std::thread::sleep(Duration::from_secs(13));

    turn(&s, &woke, "two");
    let answers = model.model_requests()[3].json()["messages"].to_string();
    assert_eq!(answers.matches("server 1").count(), 2, "{answers}");
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}
