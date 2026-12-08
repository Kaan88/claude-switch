//! Opt-in timings of the window thread (docs/TODO.md, "Typing latency"; docs/LINUX-PORT.md,
//! "Diagnosing a frozen window"). Off unless the environment variable `CLAUDE_SWITCH_KEYTRACE`
//! names a file: then every key is written there with the time from its arrival to the end of the
//! frame that showed it, the time its own handler took, the frame's drawing time, and the named
//! pieces of work that ran meanwhile. Any other event or message, any frame and any present that
//! held the window thread for 2 ms or more is written too, so what a key waited behind can be
//! seen. One tab-separated line each; nothing about the text typed.
//!
//! Columns: `kind what latency_ms queued_ms handler_ms draw_ms cpu_ms majflt vcsw ivcsw spans`.
//! `kind` is `key` (a key or committed text), `echo` (a terminal key's echo), `other` (an event,
//! a worker's message, `raw` for the window events the app reads unreduced, or `draw` for a
//! frame) or `present` (the host handing a frame's pixels to the window after its draw). For
//! `other` and `present` the time is in `handler_ms`. On Linux `cpu_ms` is the window thread's
//! own CPU time over `handler_ms` (a key's handler, an event, a draw, a present), `majflt` its
//! major page faults (a page read back from swap or disk), `vcsw` its voluntary context switches
//! (it waited: a lock, a read, a write) and `ivcsw` its involuntary ones (the scheduler took the
//! CPU away). Elsewhere, and on `echo` lines, those four are empty. `spans` is `name=ms`, or
//! `name=msxN` for a piece that ran N times (the times summed), in the order they ended, leaving
//! out those under 0.005 ms; spans nest, so an outer one includes its inner ones (`take_jobs`
//! holds `apply_scan`).
//!
//! The window thread only: the state is thread-local, and costs one flag check when off. A span
//! timed on another thread is not recorded.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::{Duration, Instant};

const HEADER: &str = "# kind\twhat\tlatency_ms\tqueued_ms\thandler_ms\tdraw_ms\tcpu_ms\tmajflt\tvcsw\tivcsw\tspans";

/// What took the window thread longer than this is written as an `other` or `present` line.
const LONG: Duration = Duration::from_millis(2);

/// A span shorter than this is left out of the line (it would read `0.00`).
const SHOWN: Duration = Duration::from_micros(5);

struct Key {
    at: Instant,
    /// How long the key waited in Windows' queue before the window saw it (posted to read).
    queued_ms: i64,
    what: &'static str,
    handler: Duration,
    usage: Option<Usage>,
    spans: Vec<Span>,
}

/// A named piece of work: its summed time and how many times it ran.
type Span = (&'static str, Duration, u32);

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
    /// The event being handled: its name, start, whether it is a key, and the thread's counters
    /// when it began.
    current: Option<(&'static str, Instant, bool, Option<Usage>)>,
    spans: Vec<Span>,
    /// The end of the last frame's draw, until its present is reported.
    drawn_at: Option<(Instant, Option<Usage>)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static ON: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Opens the trace on first use. Called only from the window's own callbacks (`begin`, `drawn`,
/// `presented`), so no other thread opens the file.
fn on() -> bool {
    ON.with(|on| {
        if let Some(v) = on.get() {
            return v;
        }
        let file = std::env::var_os("CLAUDE_SWITCH_KEYTRACE")
            .and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok());
        let v = file.is_some();
        if let Some(mut f) = file {
            let _ = writeln!(f, "{HEADER}");
            STATE.with(|s| *s.borrow_mut() = Some(State { out: Some(f), ..State::default() }));
        }
        on.set(Some(v));
        v
    })
}

/// Tracing, on a thread where `on` already ran (the window thread): never opens the file.
fn active() -> bool {
    ON.with(|on| on.get() == Some(true))
}

fn with(f: impl FnOnce(&mut State)) {
    if on() {
        with_active(f);
    }
}

fn with_active(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    });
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

/// The calling thread's counters: CPU time, major faults, voluntary and involuntary switches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Usage {
    cpu: Duration,
    majflt: i64,
    vcsw: i64,
    ivcsw: i64,
}

impl Usage {
    #[cfg(target_os = "linux")]
    fn now() -> Option<Usage> {
        // SAFETY: both calls only write the zeroed structs passed to them.
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
            return None;
        }
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut ru) } != 0 {
            return None;
        }
        Some(Usage {
            cpu: Duration::new(ts.tv_sec.max(0) as u64, ts.tv_nsec.clamp(0, 999_999_999) as u32),
            majflt: ru.ru_majflt as i64,
            vcsw: ru.ru_nvcsw as i64,
            ivcsw: ru.ru_nivcsw as i64,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn now() -> Option<Usage> {
        None
    }

    fn since(self, before: Usage) -> Usage {
        Usage {
            cpu: self.cpu.saturating_sub(before.cpu),
            majflt: self.majflt - before.majflt,
            vcsw: self.vcsw - before.vcsw,
            ivcsw: self.ivcsw - before.ivcsw,
        }
    }
}

/// The counters' change since `before`, as the four columns (empty when not measured).
fn usage_since(before: Option<Usage>) -> Option<Usage> {
    Some(Usage::now()?.since(before?))
}

fn usage_cols(u: Option<Usage>) -> String {
    match u {
        Some(u) => format!("{:.2}\t{}\t{}\t{}", ms(u.cpu), u.majflt, u.vcsw, u.ivcsw),
        None => "\t\t\t".to_string(),
    }
}

/// An event or message begins: `key` for typing (a key press or committed text).
pub fn begin(what: &'static str, key: bool) {
    with(|s| {
        s.current = Some((what, Instant::now(), key, Usage::now()));
        s.spans.clear();
        s.to_terminal = false;
        // Output from a terminal: the keys waiting for an echo are shown by the next frame.
        if what == "msg:term" {
            let waiting = std::mem::take(&mut s.echo_wait);
            s.echo_pending.extend(waiting);
        }
    });
}

/// A frame's draw begins (ended by `drawn`). Inside an event, the event keeps its own timing.
pub fn begin_draw() {
    with(|s| {
        if s.current.is_none() {
            s.current = Some(("draw", Instant::now(), false, Usage::now()));
            s.spans.clear();
        }
    });
}

/// The event begun last has been handled.
pub fn end() {
    with(finish);
}

fn finish(s: &mut State) {
    let Some((what, at, key, before)) = s.current.take() else { return };
    let handler = at.elapsed();
    let usage = usage_since(before);
    let spans = std::mem::take(&mut s.spans);
    if key {
        if std::mem::take(&mut s.to_terminal) {
            s.echo_wait.push(at);
        }
        s.pending.push(Key { at, queued_ms: queued_ms(), what, handler, usage, spans });
    } else if handler >= LONG {
        let line = format!("other\t{what}\t\t\t{:.2}\t\t{}\t{}", ms(handler), usage_cols(usage), list(&spans));
        write(s, &line);
    }
}

/// The key being handled was sent to a terminal: its echo is timed too (an `echo` line, from the
/// key's arrival to the end of the first frame after the terminal's next output).
pub fn to_terminal() {
    if active() {
        with_active(|s| s.to_terminal = true);
    }
}

/// A named piece of the event being handled took `took`. A name seen before in the same event
/// adds to it.
pub fn span(name: &'static str, took: Duration) {
    if active() {
        with_active(|s| {
            if s.current.is_some() {
                add_span(&mut s.spans, name, took);
            }
        });
    }
}

fn add_span(spans: &mut Vec<Span>, name: &'static str, took: Duration) {
    match spans.iter_mut().find(|(n, _, _)| *n == name) {
        Some((_, d, count)) => {
            *d += took;
            *count += 1;
        }
        None => spans.push((name, took, 1)),
    }
}

/// Times `f` as the span `name` when tracing; otherwise only runs it.
pub fn time<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    if !active() {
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
        if matches!(s.current, Some(("draw", ..))) {
            finish(s);
        }
        let now = Instant::now();
        s.drawn_at = Some((now, Usage::now()));
        for at in std::mem::take(&mut s.echo_pending) {
            let line = format!("echo\tterminal\t{:.2}\t\t\t{:.2}\t{}\t", ms(now - at), ms(took), usage_cols(None));
            write(s, &line);
        }
        let keys = std::mem::take(&mut s.pending);
        for k in keys {
            let line = format!(
                "key\t{}\t{:.2}\t{}\t{:.2}\t{:.2}\t{}\t{}",
                k.what,
                ms(now - k.at),
                k.queued_ms,
                ms(k.handler),
                ms(took),
                usage_cols(k.usage),
                list(&k.spans)
            );
            write(s, &line);
        }
    });
}

/// The host reports the present of the frame drawn last (`App::presented`): the time since its
/// draw ended is the present's (softbuffer handing the pixels to X11 or Wayland).
pub fn presented() {
    with(|s| {
        let Some((at, before)) = s.drawn_at.take() else { return };
        let took = at.elapsed();
        if took >= LONG {
            let line = format!("present\tframe\t\t\t{:.2}\t\t{}\t", ms(took), usage_cols(usage_since(before)));
            write(s, &line);
        }
    });
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn list(spans: &[Span]) -> String {
    spans
        .iter()
        .filter(|(_, d, _)| *d >= SHOWN)
        .map(|(n, d, count)| match count {
            1 => format!("{n}={:.2}", ms(*d)),
            _ => format!("{n}={:.2}x{count}", ms(*d)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn write(s: &mut State, line: &str) {
    if let Some(f) = &mut s.out {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_spans_are_summed_and_counted() {
        let mut spans = Vec::new();
        add_span(&mut spans, "covers", Duration::from_millis(1));
        add_span(&mut spans, "save", Duration::from_millis(3));
        add_span(&mut spans, "covers", Duration::from_millis(2));
        add_span(&mut spans, "idle", Duration::from_micros(1));
        assert_eq!(list(&spans), "covers=3.00x2 save=3.00");
    }

    #[test]
    fn every_line_has_the_header_columns() {
        let columns = HEADER.split('\t').count();
        assert_eq!(columns, 11);
        let usage = Some(Usage { cpu: Duration::from_millis(1), majflt: 2, vcsw: 3, ivcsw: 4 });
        let other = format!("other\twake\t\t\t{:.2}\t\t{}\t{}", 5.0, usage_cols(usage), "a=1.00");
        assert_eq!(other.split('\t').count(), columns);
        assert_eq!(other, "other\twake\t\t\t5.00\t\t1.00\t2\t3\t4\ta=1.00");
        let none = format!("present\tframe\t\t\t{:.2}\t\t{}\t", 5.0, usage_cols(None));
        assert_eq!(none.split('\t').count(), columns);
    }

    #[test]
    fn off_thread_spans_do_not_open_the_trace() {
        // A thread that never ran `on` (a worker) only runs the closure.
        std::thread::spawn(|| {
            assert_eq!(time("x", || 7), 7);
            assert_eq!(ON.with(Cell::get), None);
        })
        .join()
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn thread_counters_move_forward() {
        let before = Usage::now().expect("linux counters");
        let mut x = 0u64;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(20) {
            x = x.wrapping_add(std::hint::black_box(1));
        }
        std::hint::black_box(x);
        let d = Usage::now().unwrap().since(before);
        assert!(d.cpu >= Duration::from_millis(5), "{d:?}");
        assert!(d.majflt >= 0 && d.vcsw >= 0 && d.ivcsw >= 0);
    }
}
