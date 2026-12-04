//! The child over real pipes, with fake-claude standing in for Claude Code.
use claude_switch_stream::child::{Child, Link, Spawn};
use claude_switch_stream::session::{Event, Session};
use claude_switch_stream::wire::{Content, Incoming};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn fake(args: &[&str]) -> Spawn {
    Spawn {
        program: PathBuf::from(env!("CARGO_BIN_EXE_fake-claude")),
        args: args.iter().map(|a| a.to_string()).collect(),
        ..Spawn::default()
    }
}

fn wait_for(mut done: impl FnMut() -> bool, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

/// Drives a session over a child until `until` holds; returns every event.
fn drive(child: &Child, session: &mut Session, mut until: impl FnMut(&Session, &[Event]) -> bool) -> Vec<Event> {
    let mut events = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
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
        if until(session, &events) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    events
}

#[test]
fn a_message_goes_out_and_its_turn_ends_over_real_pipes() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let child = Child::spawn(
        &fake(&["echo"]),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("fake-claude starts");
    let mut session = Session::new(None);
    session.say("11111111-1111-4111-8111-111111111111".into(), Content::Text("hi".into()), Instant::now()).unwrap();
    let events = drive(&child, &mut session, |s, _| s.at_rest());
    assert!(session.at_rest(), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::Ready { .. })));
    assert!(events.iter().any(|e| matches!(e, Event::TurnEnded { error: false, .. })));
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    child.leave();
    assert!(wait_for(|| !child.running(), 10), "leaves when stdin closes");
    assert_eq!(child.exit_code(), Some(0));
}

#[test]
fn quiet_lines_wake_nothing_and_wakes_are_coalesced() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    // 2,000 lines in a second, one in fifty a real one, and a 5 MB request among them.
    let child = Child::spawn(
        &fake(&["flood", "2000", "1", "5000000"]),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("starts");
    child.send(claude_switch_stream::wire::Outgoing::Request {
        request_id: "i".into(),
        body: claude_switch_stream::wire::Request::Initialize,
    });
    // Drained every half second until the flood's last real line (`line 1950`) is in, however
    // slow the machine: no fixed wait.
    let mut lines = Vec::new();
    let mut drains = 0;
    let last = |lines: &[Incoming]| lines.iter().filter(|l| matches!(l, Incoming::Assistant(_))).count() >= 40;
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while !last(&lines) && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(500));
        lines.extend(child.drain());
        drains += 1;
    }
    assert!(last(&lines), "the flood ended");
    assert!(lines.iter().all(|l| !matches!(l, Incoming::Quiet)), "quiet lines are not kept");
    assert!(
        lines.iter().any(|l| matches!(l, Incoming::Ask(a) if a.input.get().len() > 5_000_000)),
        "the big request reads"
    );
    // Over 40 real lines, yet at most one wake pending at a time: one before the first drain
    // and at most one after each.
    let woken = wakes.load(Ordering::SeqCst);
    assert!(woken >= 1 && woken <= drains + 1, "one pending wake at a time: {woken} wakes, {drains} drains");
    child.kill();
}

#[test]
fn a_child_that_dies_mid_line_ends_cleanly() {
    let child = Child::spawn(&fake(&["die-midline"]), Arc::new(|| {})).expect("starts");
    assert!(wait_for(|| !child.running(), 10));
    assert_eq!(child.exit_code(), Some(3));
    let lines = child.drain();
    assert!(lines.iter().all(|l| matches!(l, Incoming::Malformed { .. })), "{lines:?}");
}

#[test]
fn a_hung_child_is_killed_with_what_it_started_without_a_window() {
    let child = Child::spawn(&fake(&["spawn", "nowindow"]), Arc::new(|| {})).expect("starts");
    let mut grandchild = None;
    assert!(wait_for(
        || {
            grandchild = grandchild.or_else(|| child.tree().into_iter().find(|p| Some(*p) != child.pid()));
            grandchild.is_some()
        },
        10
    ));
    child.leave();
    std::thread::sleep(Duration::from_millis(500));
    assert!(child.running(), "it does not leave by itself");
    // The end thread's kill: done when it returns, what it started without a window too.
    child.kill_and_wait();
    assert!(!child.running());
    assert!(!alive(grandchild.unwrap()), "the windowless program it started is ended too");
}

/// A process that ends while a program it started holds its stdout gives no end of stream, and a
/// tab at rest looked at nothing by itself: the next Send went to a dead pipe (review,
/// 2026-12-03). The process's end wakes the window by itself.
#[test]
fn the_end_of_the_process_wakes_the_window_even_with_its_stdout_still_open() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let child = Child::spawn(
        &fake(&["spawn", "nowindow"]),
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("starts");
    // The sleeper it started, which inherited its stdout (not the console's host).
    let mut grandchild = None;
    assert!(wait_for(
        || {
            grandchild = grandchild.or_else(|| {
                child
                    .tree()
                    .into_iter()
                    .find(|p| Some(*p) != child.pid() && image(*p).eq_ignore_ascii_case("fake-claude.exe"))
            });
            grandchild.is_some()
        },
        10
    ));
    child.drain();
    let before = wakes.load(Ordering::SeqCst);
    let pid = child.pid().unwrap().to_string();
    let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid]).output();
    assert!(wait_for(|| wakes.load(Ordering::SeqCst) > before, 5), "the end wakes the window");
    assert!(child.has_news() && !child.running());
    assert!(alive(grandchild.unwrap()), "its program still holds the pipe");
    child.kill_and_wait();
    assert!(!alive(grandchild.unwrap()));
}

#[test]
fn a_hung_childs_windowless_orphan_whose_shell_exited_is_ended_too() {
    // `cmd /c start /b fake-claude sleep`: cmd exits at once, the sleeper stays, its parent gone.
    let child = Child::spawn(&fake(&["spawn", "orphan"]), Arc::new(|| {})).expect("starts");
    let mut orphan = None;
    let found = wait_for(
        || {
            let others: Vec<u32> = child.tree().into_iter().filter(|p| Some(*p) != child.pid()).collect();
            let images: Vec<(u32, String)> = others.iter().map(|p| (*p, image(*p))).collect();
            let shell = images.iter().any(|(_, i)| i.eq_ignore_ascii_case("cmd.exe"));
            orphan = images.iter().find(|(_, i)| i.eq_ignore_ascii_case("fake-claude.exe")).map(|(p, _)| *p);
            orphan.is_some() && !shell
        },
        10,
    );
    assert!(found, "the shell exited and left its program running");
    // The window's kill: asked, not waited for; its end and the orphan's follow.
    child.kill();
    assert!(wait_for(|| !child.running(), 5));
    let gone = wait_for(|| !alive(orphan.unwrap()), 5);
    if !gone {
        let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &orphan.unwrap().to_string()]).output();
    }
    assert!(gone, "the orphan, on Claude Code's hidden console with no window, is ended too");
}

/// The image name of a running process (`node.exe`), or empty.
fn image(pid: u32) -> String {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or_default();
    if !first.contains(&format!("\"{pid}\"")) {
        return String::new();
    }
    first.split(',').next().unwrap_or_default().trim_matches('"').to_owned()
}

fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

/// Opens a console window on the desktop for a few seconds, so it is run by hand:
/// `cargo test -p claude-switch-stream --test child -- --ignored a_program_with_a_window`.
#[test]
#[ignore = "opens a window"]
fn a_program_with_a_window_is_spared_with_the_shell_that_started_it() {
    let child = Child::spawn(&fake(&["spawn", "window"]), Arc::new(|| {})).expect("starts");
    // `cmd /c start /wait fake-claude sleep`: cmd waits, the sleeper has a console window.
    let mut tree = Vec::new();
    assert!(wait_for(
        || {
            tree = child.tree().into_iter().filter(|p| Some(*p) != child.pid()).collect();
            tree.len() >= 2
        },
        10
    ));
    std::thread::sleep(Duration::from_secs(2));
    child.kill();
    std::thread::sleep(Duration::from_secs(2));
    let alive_now: Vec<u32> = tree.iter().copied().filter(|p| alive(*p)).collect();
    for pid in &tree {
        let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output();
    }
    assert!(!alive_now.is_empty() && alive_now.len() == tree.len(), "spared: {tree:?}, alive {alive_now:?}");
}
