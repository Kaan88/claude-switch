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
        &fake(&["flood", "2000", "1", "5000000", "50", "request", "exit"]),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("starts");
    child.send(claude_switch_stream::wire::Outgoing::Request {
        request_id: "i".into(),
        body: claude_switch_stream::wire::Request::Initialize,
    });
    // The fake ends after its flood: the reader marks the end of stdout after its last line, so
    // waiting for that (not a fixed time) holds on a loaded PC too.
    assert!(wait_for(|| child.closed() && !child.running(), 60), "the flood ends");
    // The end of stdout and the exit each wake by themselves, pending wake or not.
    assert!(wait_for(|| wakes.load(Ordering::SeqCst) >= 3, 10));
    let lines = child.drain();
    assert!(lines.iter().all(|l| !matches!(l, Incoming::Quiet)), "quiet lines are not kept");
    assert!(
        lines.iter().any(|l| matches!(l, Incoming::Ask(a) if a.input.get().len() > 5_000_000)),
        "the big request reads"
    );
    // Nobody drained during the flood: every line after the first wake found one pending, so
    // one wake for the flood and the two of the end.
    assert_eq!(wakes.load(Ordering::SeqCst), 3, "one pending wake at a time");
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
    let grandchild = Watched::new(grandchild.unwrap());
    child.leave();
    std::thread::sleep(Duration::from_millis(500));
    assert!(child.running(), "it does not leave by itself");
    // The end thread's kill: done when it returns, what it started without a window too.
    child.kill_and_wait();
    assert!(!child.running());
    assert!(!grandchild.alive(), "the windowless program it started is ended too");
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
                child.tree().into_iter().find(|p| Some(*p) != child.pid() && image(*p).eq_ignore_ascii_case(FAKE))
            });
            grandchild.is_some()
        },
        10
    ));
    let grandchild = Watched::new(grandchild.unwrap());
    child.drain();
    let before = wakes.load(Ordering::SeqCst);
    let pid = child.pid().unwrap().to_string();
    kill(&pid);
    assert!(wait_for(|| wakes.load(Ordering::SeqCst) > before, 5), "the end wakes the window");
    assert!(child.has_news() && !child.running());
    assert!(grandchild.alive(), "its program still holds the pipe");
    // Returns once what it ended is gone.
    child.kill_and_wait();
    assert!(grandchild.wait_for_exit(Duration::from_secs(5)), "the sleeper signals that it has exited");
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
            let shell = images.iter().any(|(_, i)| i.eq_ignore_ascii_case(SHELL));
            orphan = images.iter().find(|(_, i)| i.eq_ignore_ascii_case(FAKE)).map(|(p, _)| *p);
            orphan.is_some() && !shell
        },
        10,
    );
    assert!(found, "the shell exited and left its program running");
    // The window's kill: asked, not waited for; its end and the orphan's follow.
    child.kill();
    // A loaded CI runner can take several seconds to end a process tree: generous limits.
    assert!(wait_for(|| !child.running(), 20));
    let gone = wait_for(|| !alive(orphan.unwrap()), 20);
    if !gone {
        kill(&orphan.unwrap().to_string());
    }
    assert!(gone, "the orphan, on Claude Code's hidden console with no window, is ended too");
}

#[cfg(windows)]
const FAKE: &str = "fake-claude.exe";
#[cfg(windows)]
const SHELL: &str = "cmd.exe";
#[cfg(not(windows))]
const FAKE: &str = "fake-claude";
#[cfg(not(windows))]
const SHELL: &str = "sh";

#[cfg(windows)]
fn kill(pid: &str) {
    let _ = std::process::Command::new("taskkill").args(["/F", "/PID", pid]).output();
}

#[cfg(not(windows))]
fn kill(pid: &str) {
    let _ = std::process::Command::new("kill").args(["-KILL", pid]).output();
}

/// A process found running, looked at from then on through a handle of its own on Windows: the
/// handle keeps its number from going to another process. By number alone, `tasklist` once found
/// an ended program "alive" in a full run (2026-12-17), where thousands of processes start and
/// Windows soon gives a free number out again.
struct Watched {
    #[cfg(not(windows))]
    pid: u32,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Watched {
    #[cfg(windows)]
    fn wait_for_exit(&self, timeout: Duration) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: this is the open synchronization handle to the original sleeper.
        (unsafe { WaitForSingleObject(self.handle, timeout.as_millis().try_into().unwrap()) }) == WAIT_OBJECT_0
    }

    #[cfg(not(windows))]
    fn wait_for_exit(&self, timeout: Duration) -> bool {
        wait_for(|| !self.alive(), timeout.as_secs())
    }

    #[cfg(windows)]
    fn new(pid: u32) -> Watched {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: a plain open; a null handle is checked.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "process {pid} could be opened");
        Watched { handle }
    }

    #[cfg(not(windows))]
    fn new(pid: u32) -> Watched {
        Watched { pid }
    }

    #[cfg(windows)]
    fn alive(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the handle is open and ours; a zero timeout only asks whether it has ended.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_TIMEOUT }
    }

    #[cfg(not(windows))]
    fn alive(&self) -> bool {
        alive(self.pid)
    }
}

#[cfg(windows)]
impl Drop for Watched {
    fn drop(&mut self) {
        // SAFETY: the handle is open and ours.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

/// The name of a running process (`fake-claude`), or empty.
#[cfg(not(windows))]
fn image(pid: u32) -> String {
    // `ps`, not /proc: macOS has none. Its comm is the program's path there, a name on Linux.
    let comm = ps(pid, "comm=");
    comm.rsplit('/').next().unwrap_or_default().to_owned()
}

#[cfg(not(windows))]
fn ps(pid: u32, field: &str) -> String {
    std::process::Command::new("ps")
        .args(["-o", field, "-p", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// Running and not a zombie (an ended process its parent has not reaped yet).
#[cfg(not(windows))]
fn alive(pid: u32) -> bool {
    let state = ps(pid, "stat=");
    !state.is_empty() && !state.starts_with('Z')
}

/// The image name of a running process (`node.exe`), or empty.
#[cfg(windows)]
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

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

/// Opens a console window on the desktop for a few seconds, so it is run by hand:
/// `cargo test -p claude-switch-stream --test child -- --ignored a_program_with_a_window`.
#[cfg(windows)]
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
