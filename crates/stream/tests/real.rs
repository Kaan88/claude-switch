//! The child and the session against the real Claude Code, by hand only (a paid model call):
//!
//!     cargo test -p claude-switch-stream --test real -- --ignored --nocapture
//!
//! It runs `claude.exe` from `PATH` with the stream flags, Haiku, in a new scratch folder under
//! the temp folder, with every `CLAUDE_*`, `ANTHROPIC_*` and `CLAUDECODE` variable removed as the
//! app removes them (`core::launch::child_removals`; `CLAUDE_CONFIG_DIR` is kept for a further
//! account). One message, its turn, a clean end.
use claude_switch_stream::caps::{Version, flags_for};
use claude_switch_stream::child::{Child, Link, Spawn};
use claude_switch_stream::session::{Event, Session};
use claude_switch_stream::wire::Content;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
#[ignore = "runs the real Claude Code (a paid Haiku call)"]
fn one_message_through_the_real_claude_code() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let program = std::env::split_paths(&path).map(|d| d.join("claude.exe")).find(|p| p.is_file()).expect("claude.exe");
    let work = std::env::temp_dir().join(format!("cs-stream-real-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let removed = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            (upper.starts_with("CLAUDE_") && upper != "CLAUDE_CONFIG_DIR")
                || upper.starts_with("ANTHROPIC_")
                || upper == "CLAUDECODE"
        })
        .collect();
    let id = "4f7d2a10-5b3c-4e8d-9a61-0c2b7e5d1f39";
    let mut args: Vec<String> = flags_for(None).into_iter().map(str::to_owned).collect();
    args.extend(["--model".into(), "haiku".into(), "--session-id".into(), id.into()]);
    let spawn =
        Spawn { program, exec_program: None, args, cwd: Some(work.clone()), env: Vec::new(), env_remove: removed };
    let child = Child::spawn(&spawn, Arc::new(|| {})).expect("starts");
    let mut session = Session::new(Some(id.into()));
    session
        .say(
            "6a1e0c4b-2d9f-4b7a-8e35-1f0d9c6b2a74".into(),
            Content::Text("Reply with exactly the word pong.".into()),
            Instant::now(),
        )
        .unwrap();
    let mut events = Vec::new();
    let end = Instant::now() + Duration::from_secs(120);
    while Instant::now() < end {
        for out in session.take_outbox() {
            child.send(out);
        }
        for line in child.drain() {
            let new = session.feed(line, Instant::now());
            // The host takes the version (the app checks it is recorded first).
            if new.iter().any(|e| matches!(e, Event::Ready { .. })) {
                session.accept(Instant::now());
            }
            events.extend(new);
        }
        if session.at_rest() && events.iter().any(|e| matches!(e, Event::TurnEnded { .. })) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("events: {events:?}");
    let version = events.iter().find_map(|e| match e {
        Event::Ready { version } => version.clone(),
        _ => None,
    });
    // Any valid version: the app, not this crate, decides whether JSON mode runs on it (a
    // published version is accepted through the updater's list, not `Version::recorded`).
    assert!(version.as_deref().and_then(Version::parse).is_some(), "{version:?}");
    assert!(session.at_rest(), "{:?} {:?}", session.phase(), session.sent());
    assert_eq!(session.session(), Some(id));
    assert!(events.contains(&Event::TurnEnded { error: false, reason: Some("completed".into()) }));
    child.leave();
    let left = Instant::now();
    while child.running() && left.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("left in {} ms, code {:?}", left.elapsed().as_millis(), child.exit_code());
    assert!(!child.running());
    let _ = std::fs::remove_dir_all(&work);
}
