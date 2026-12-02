//! Opt-in timings of the typing path (docs/TODO.md, "Typing latency"). Off unless the
//! environment variable `CLAUDE_SWITCH_KEYTRACE` names a file: then every key is written there
//! with the time from its arrival to the end of the frame that showed it, the time its own
//! handler took, the frame's drawing time, and the named pieces of work that ran meanwhile. Any
//! other event or message that held the window thread for 2 ms or more is written too, so what
//! a key waited behind can be seen. One tab-separated line each; nothing about the text typed.
//!
//! The window thread only: the state is thread-local, and costs one flag check when off.

use std::cell::RefCell;
use std::io::Write;
use std::time::{Duration, Instant};

struct Key {
    at: Instant,
    /// How long the key waited in Windows' queue before the window saw it (posted to read).
    queued_ms: i64,
    what: &'static str,
    handler: Duration,
    spans: Vec<(&'static str, Duration)>,
}

#[derive(Default)]
struct State {
    out: Option<std::fs::File>,
    /// Keys handled and not yet drawn.
    pending: Vec<Key>,
    /// Keys sent to a terminal whose echo has not come yet, and those whose echo came and is not
    /// yet drawn (their arrival times).
    echo_wait: Vec<Instant>,
    echo_pending: Vec<Instant>,
    /// The key being handled went to a terminal.
    to_terminal: bool,
    /// The event being handled: its name, start, and whether it is a key.
    current: Option<(&'static str, Instant, bool)>,
    spans: Vec<(&'static str, Duration)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn on() -> bool {
    ON.with(|on| {
        if let Some(v) = on.get() {
            return v;
        }
        let file = std::env::var_os("CLAUDE_SWITCH_KEYTRACE")
            .and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok());
        let v = file.is_some();
        if let Some(mut f) = file {
            let _ = writeln!(f, "# kind\twhat\tlatency_ms\tqueued_ms\thandler_ms\tdraw_ms\tspans");
            STATE.with(|s| *s.borrow_mut() = Some(State { out: Some(f), ..State::default() }));
        }
        on.set(Some(v));
        v
    })
}

fn with(f: impl FnOnce(&mut State)) {
    if on() {
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                f(state);
            }
        });
    }
}

#[cfg(windows)]
fn queued_ms() -> i64 {
    // The current message's post time against now, both in the same millisecond tick.
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetMessageTime;
    let posted = unsafe { GetMessageTime() } as u32;
    let now = unsafe { GetTickCount() };
    i64::from(now.wrapping_sub(posted) as i32)
}

#[cfg(not(windows))]
fn queued_ms() -> i64 {
    0
}

/// An event or message begins: `key` for typing (a key press or committed text).
pub fn begin(what: &'static str, key: bool) {
    with(|s| {
        s.current = Some((what, Instant::now(), key));
        s.spans.clear();
        s.to_terminal = false;
        // Output from a terminal: the keys waiting for an echo are shown by the next frame.
        if what == "msg:term" {
            let waiting = std::mem::take(&mut s.echo_wait);
            s.echo_pending.extend(waiting);
        }
    });
}

/// The event begun last has been handled.
pub fn end() {
    with(|s| {
        let Some((what, at, key)) = s.current.take() else { return };
        let handler = at.elapsed();
        let spans = std::mem::take(&mut s.spans);
        if key {
            if std::mem::take(&mut s.to_terminal) {
                s.echo_wait.push(at);
            }
            s.pending.push(Key { at, queued_ms: queued_ms(), what, handler, spans });
        } else if handler >= Duration::from_millis(2) {
            let line = format!("other\t{what}\t\t\t{:.2}\t\t{}", ms(handler), list(&spans));
            write(s, &line);
        }
    });
}

/// The key being handled was sent to a terminal: its echo is timed too (an `echo` line, from the
/// key's arrival to the end of the first frame after the terminal's next output).
pub fn to_terminal() {
    with(|s| s.to_terminal = true);
}

/// A named piece of the event being handled took `took`.
pub fn span(name: &'static str, took: Duration) {
    with(|s| {
        if s.current.is_some() {
            s.spans.push((name, took));
        }
    });
}

/// Times `f` as the span `name` when tracing; otherwise only runs it.
pub fn time<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    if !on() {
        return f();
    }
    let start = Instant::now();
    let v = f();
    span(name, start.elapsed());
    v
}

/// A frame was drawn in `took`, ending now: every key handled before it is shown.
pub fn drawn(took: Duration) {
    with(|s| {
        let now = Instant::now();
        for at in std::mem::take(&mut s.echo_pending) {
            let line = format!("echo	terminal	{:.2}			{:.2}	", ms(now - at), ms(took));
            write(s, &line);
        }
        let keys = std::mem::take(&mut s.pending);
        for k in keys {
            let line = format!(
                "key\t{}\t{:.2}\t{}\t{:.2}\t{:.2}\t{}",
                k.what,
                ms(now - k.at),
                k.queued_ms,
                ms(k.handler),
                ms(took),
                list(&k.spans)
            );
            write(s, &line);
        }
    });
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn list(spans: &[(&'static str, Duration)]) -> String {
    spans.iter().map(|(n, d)| format!("{n}={:.2}", ms(*d))).collect::<Vec<_>>().join(" ")
}

fn write(s: &mut State, line: &str) {
    if let Some(f) = &mut s.out {
        let _ = writeln!(f, "{line}");
    }
}
