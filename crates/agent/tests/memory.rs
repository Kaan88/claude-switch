//! N9's CI part (docs/NATIVE-AGENT-PLAN.md, section 7): three sessions each play a 150-call turn
//! against the scripted gateway, and the process's resident memory must grow by less than a
//! bound. A guard against regressions, not the comparison with OpenCode. Linux only (it reads
//! `/proc/self/statm`), in a test binary of its own so no other test shares the process.

#![cfg(target_os = "linux")]

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

const CALLS: usize = 150;
const SESSIONS: usize = 3;
/// What three sessions of 150 calls may add, in MB.
const BOUND_MB: f64 = 60.0;

fn resident_mb() -> f64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: f64 = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    pages * 4096.0 / (1024.0 * 1024.0)
}

fn script() -> Vec<Reply> {
    let mut out: Vec<Reply> = (0..CALLS)
        .map(|i| {
            fake::anthropic_turn(
                &["Looking."],
                &[Call(&format!("t{i}"), "Read", json!({"file_path": "notes.txt"}))],
                Tokens { input: 1000 + i as u64 * 50, output: 20, ..Tokens::default() },
            )
        })
        .collect();
    out.push(fake::anthropic_turn(&["Done."], &[], Tokens::default()));
    out
}

fn run(dir: &std::path::Path, name: &str) -> Session {
    let model = Box::leak(Box::new(FakeModel::start(script())));
    model.set_recording(false);
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.max_turns = CALLS as u32 + 10;
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open_file(name, config, &dir.join(format!("{name}.jsonl")), wake).unwrap();
    s.send("Read notes.txt again and again.");
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(Event::Idle(end)) = s.drain().into_iter().find(|e| matches!(e, Event::Idle(_))) {
            assert_eq!(end, End::Done);
            return s;
        }
        assert!(Instant::now() < deadline, "the turn did not end");
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }
}

#[test]
fn three_long_sessions_stay_under_the_bound() {
    let dir = std::env::temp_dir().join(format!("cs-agent-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "a line of notes\n".repeat(40)).unwrap();
    // Warm up: the runtime, the TLS provider and the catalogue are paid once.
    let warm = Session::open(
        "warm",
        Config::new(Format::Anthropic, "http://127.0.0.1:9", Secret::new(""), "m"),
        Conversation::empty(),
        Arc::new(|| {}),
    )
    .unwrap();
    drop(warm);
    let before = resident_mb();
    let sessions: Vec<Session> = (0..SESSIONS).map(|i| run(&dir, &format!("s{i}"))).collect();
    let after = resident_mb();
    let grew = after - before;
    eprintln!("resident memory: {before:.1} MB before, {after:.1} MB after, {grew:.1} MB for {SESSIONS} sessions");
    assert!(grew < BOUND_MB, "{grew:.1} MB for {SESSIONS} sessions of {CALLS} calls");
    drop(sessions);
    let _ = std::fs::remove_dir_all(&dir);
}
