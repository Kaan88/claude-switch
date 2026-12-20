//! The memory harness of a native tab (docs/OPENCODE-BORROW.md, "Measuring Switch"): what a tab
//! costs in private bytes, in allocations and in time on the window's thread, in five cases with
//! made-up data and no window. The cases are in `cases.rs`.
//!
//! Not in the normal test run: it takes about a minute and prints a table.
//!
//! - Windows, a disposable profile, the release profile: `tools/mem-harness.ps1`.
//! - Linux: `linux-ci --wait exec bash -c 'cargo test --release --locked -p claude-switch --bin
//!   claude-switch -- --ignored --nocapture memory_harness'`.
//!
//! It reads its own private bytes (`PrivateUsage` on Windows, `RssAnon` on Linux), counts each
//! thread's allocations and reads its own, and is the window's thread: it drains a tab as
//! `Msg::OpenCode` does and draws offscreen once no message waits, as the loop paints when its
//! queue is empty. Its numbers are not the app's (no window, toolkit or fonts beyond one pane):
//! they compare one revision of the port and the pane with another, on the same machine. Every
//! allocation is counted in this test binary, so its times include a counter per allocation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::FakeModel;
use claude_switch_agent::{Config, Format, Secret, Session};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::theme::DARK;

use super::*;
use crate::opencode_chat::types::{Attach, Port};
use crate::opencode_chat_tab::{ChatPane, Once};
use crate::view::opencode::OpenCodePane;

mod cases;

/// The pane's size, as the offscreen pictures of the tests have it.
const SIZE: (u32, u32) = (880, 640);

// ---- counting ---------------------------------------------------------------------------------

/// Counts every thread's allocations; the harness reads its own, the window's.
struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

thread_local! {
    static ALLOCATED: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// This thread's allocations so far, and the bytes they asked for.
pub(super) fn allocated() -> (u64, u64) {
    ALLOCATED.get()
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the system allocator, as it is.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            count(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the system allocator, as it is.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            count(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: what `alloc` gave, with its own layout.
        unsafe { System.dealloc(p, layout) }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: what `alloc` gave, grown by the system allocator.
        let p = unsafe { System.realloc(p, layout, new_size) };
        if !p.is_null() {
            count(new_size);
        }
        p
    }
}

/// A thread-local with no destructor: nothing here allocates or locks, so the allocator cannot
/// call itself.
fn count(bytes: usize) {
    let (n, sum) = ALLOCATED.get();
    ALLOCATED.set((n + 1, sum + bytes as u64));
}

/// The process's private bytes: what it committed and nothing else shares.
#[cfg(windows)]
fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: size, ..Default::default() };
    // SAFETY: a pseudo-handle of this process; `counters` is as large as `size` says.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size)
    };
    if ok != 0 { counters.PrivateUsage as u64 } else { 0 }
}

/// The same on Linux: anonymous resident memory, what this process alone holds, file caches
/// apart.
#[cfg(target_os = "linux")]
fn private_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("RssAnon:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb * 1024)
}

/// Not read anywhere else: the table shows zeros.
#[cfg(not(any(windows, target_os = "linux")))]
fn private_bytes() -> u64 {
    0
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

fn median_u64(values: &[u64]) -> u64 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    *sorted.get(sorted.len() / 2).unwrap_or(&0)
}

/// The process's private bytes once the allocator gave back what it could: for a state (before,
/// after, closed), where a peak is not looked for. Freed memory stays in the heap until then, so
/// without it a tab opened into a heap that held a closed one seems to cost nothing.
#[cfg(target_os = "linux")]
fn settled() -> u64 {
    // SAFETY: glibc's `malloc_trim` takes any padding and may be called at any time from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
    private_bytes()
}

#[cfg(not(target_os = "linux"))]
fn settled() -> u64 {
    private_bytes()
}

/// `v` with one decimal, right-aligned in `width`.
fn num(v: f64, width: usize) -> String {
    format!("{v:>width$.1}")
}

// ---- a tab ------------------------------------------------------------------------------------

/// What one drain of the port cost the window's thread.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Spent {
    ms: f64,
    allocs: u64,
    bytes: u64,
    /// Updates it gave the pane.
    updates: usize,
}

/// The port behind a count of its drains.
struct Counted {
    port: Arc<NativePort>,
    spent: Arc<Mutex<Vec<Spent>>>,
}

impl Port for Counted {
    fn send(&self, command: Command) -> bool {
        self.port.send(command)
    }

    fn drain(&self) -> Vec<Update> {
        let (allocs, bytes) = allocated();
        let start = Instant::now();
        let updates = self.port.drain();
        let (allocs_end, bytes_end) = allocated();
        self.spent.lock().unwrap().push(Spent {
            ms: ms(start.elapsed()),
            allocs: allocs_end - allocs,
            bytes: bytes_end - bytes,
            updates: updates.len(),
        });
        updates
    }
}

/// One native tab as the window has it: the pane over the port, a box to draw it in, and the
/// window's `Msg::OpenCode`, which the wake counts and sends.
struct Tab {
    pane: OpenCodePane,
    port: Arc<NativePort>,
    woke: mpsc::Receiver<()>,
    /// The messages the window was sent so far, and the wakes there were: fewer messages,
    /// when one already waited (`once`).
    wakes: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    /// `Msg::OpenCode` one at a time, as the window has it.
    once: Once,
    /// Every drain of the port so far.
    spent: Arc<Mutex<Vec<Spent>>>,
    bitmap: Bitmap,
    gfx: Gfx,
}

impl Tab {
    /// Opens the session `id` of `folder`, saved in `file` or new, as the window opens a native
    /// tab. Gives the tab and what opening cost this thread up to the pane's first drain.
    fn open(folder: &Path, file: Option<&Path>, id: &str, model: &FakeModel) -> (Tab, Spent) {
        let (tx, woke) = mpsc::channel();
        let (wakes, calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let once = Once::default();
        let wake: Wake = {
            let (wakes, calls, once) = (wakes.clone(), calls.clone(), once.clone());
            Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed);
                once.post(|| {
                    wakes.fetch_add(1, Ordering::Relaxed);
                    tx.send(()).is_ok()
                });
            })
        };
        let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("k"), "sonnet");
        config.cwd = folder.to_path_buf();
        config.system_prompt = "Harness.".into();
        // Nobody's skills, commands or agents: the folder's own only, and the folder is empty.
        config.claude_home = None;
        // From the session to the pane's first drain: what the window's thread pays to open a tab.
        let (allocs, bytes) = allocated();
        let start = Instant::now();
        let session = match file {
            Some(file) => Session::open_file(id, config, file, wake.clone()),
            None => Session::open(id, config, Default::default(), wake.clone()),
        }
        .unwrap();
        let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
        let port = Arc::new(
            NativePort::new(session, model_ref, Some(200_000), Default::default(), wake.clone()).with_home(None),
        );
        let spent: Arc<Mutex<Vec<Spent>>> = Arc::default();
        let attach =
            Attach { folder: folder.to_path_buf(), planned_session: Some(id.to_owned()), ..Default::default() };
        let mut pane = OpenCodePane::with_attach(
            Box::new(Counted { port: port.clone(), spent: spent.clone() }),
            attach,
            Default::default(),
        );
        pane.set_picture_wake(wake);
        pane.set_native();
        let (allocs_end, bytes_end) = allocated();
        let cost = Spent { ms: ms(start.elapsed()), allocs: allocs_end - allocs, bytes: bytes_end - bytes, updates: 0 };
        let tab =
            Tab { pane, port, woke, wakes, calls, once, spent, bitmap: Bitmap::new(SIZE.0, SIZE.1), gfx: Gfx::new() };
        (tab, cost)
    }

    /// Drains as the window does on `Msg::OpenCode`: whether the pane changed, and what the
    /// whole drain cost this thread.
    fn drain(&mut self) -> (bool, Spent) {
        let (allocs, bytes) = allocated();
        let start = Instant::now();
        let changed = ChatPane::drain(&mut self.pane, Instant::now()).changed;
        let (allocs_end, bytes_end) = allocated();
        (changed, Spent { ms: ms(start.elapsed()), allocs: allocs_end - allocs, bytes: bytes_end - bytes, updates: 0 })
    }

    /// The port's drains since the `n`th.
    fn port_drains(&self, n: usize) -> Vec<Spent> {
        self.spent.lock().unwrap()[n..].to_vec()
    }

    /// Draws one frame offscreen; its time.
    fn frame(&mut self) -> f64 {
        let start = Instant::now();
        let mut p = Painter::new(&mut self.bitmap, &mut self.gfx, 1.0);
        self.pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32), Instant::now(), false, true);
        ms(start.elapsed())
    }

    /// Streamed text the pane has not taken from the store yet.
    fn live_bytes(&self) -> usize {
        self.port.inner.lock().unwrap().live.iter().map(|(_, text, _)| text.len()).sum()
    }

    /// Whether a turn runs.
    fn running(&self) -> bool {
        self.port.inner.lock().unwrap().status.run == RunState::Running
    }

    /// The first permission card's key, when one waits.
    fn ask(&self) -> Option<AskKey> {
        self.port.inner.lock().unwrap().status.asks.iter().find_map(|a| match a {
            Ask::Permission(p) => Some(p.key.clone()),
            _ => None,
        })
    }

    /// Sends a message as the box does.
    fn send(&mut self, id: &str, text: PromptText) {
        assert!(self.port.send(Command::Send { operation: 1, id: id.to_owned(), text }));
    }
}

// ---- the window's loop ------------------------------------------------------------------------

/// What pumping the window's loop for a while cost.
#[derive(Default)]
struct Run {
    /// `Msg::OpenCode` handled, and how many of them gave the pane updates.
    drains: usize,
    updates: usize,
    frames: usize,
    /// Calls of the wake meanwhile.
    wakes: u64,
    /// Calls of the wake after what was waited for came, in the moment the loop went on: what a
    /// tab at rest does.
    late_wakes: u64,
    /// Wakes that sent no message, one already waiting.
    joined: u64,
    /// The port's drains that gave updates.
    port: Vec<Spent>,
    frame_ms: Vec<f64>,
    /// Time on this thread: the drains and the frames.
    thread_ms: f64,
    before: u64,
    peak: u64,
    after: u64,
    /// From the start to the first frame that shows streamed text.
    first_text_ms: Option<f64>,
    /// From the start to the first frame after a turn that ran had ended.
    ended_ms: Option<f64>,
    wall_ms: f64,
}

impl Run {
    fn new() -> Run {
        let before = settled();
        Run { before, peak: before, after: before, ..Run::default() }
    }
}

/// Runs the window's loop on `tab` until `done` holds and the loop is quiet, for `what` (at most
/// `limit`, or it fails): each wake is one `Msg::OpenCode`, which drains the tab; a frame follows
/// once no message waits, as the loop paints when its queue is empty. A message that waited from
/// before is handled first and is not counted as a wake.
fn pump(tab: &mut Tab, what: &str, limit: Duration, mut done: impl FnMut(&Tab) -> bool) -> Run {
    let mut run = Run::new();
    let start = Instant::now();
    let mut stale = false;
    while tab.woke.try_recv().is_ok() {
        stale = true;
    }
    tab.once.take();
    let wakes_before = tab.wakes.load(Ordering::Relaxed) as u64;
    let calls_before = tab.calls.load(Ordering::Relaxed) as u64;
    // Wakes since the loop began, and of those the messages handled.
    let (mut handled, mut redraw, mut text_seen, mut ran) = (0u64, false, false, false);
    let mut drained = tab.spent.lock().unwrap().len();
    // When what was waited for came, and the wakes then: the loop goes on until it is quiet, for
    // a second at most, so a frame that follows late is still drawn.
    let (mut done_at, mut wakes_done) = (None::<Instant>, 0);
    loop {
        let wakes = tab.wakes.load(Ordering::Relaxed) as u64;
        let waiting = wakes.saturating_sub(wakes_before) > handled;
        if done(tab) {
            if done_at.is_none() {
                done_at = Some(Instant::now());
                wakes_done = wakes;
            }
            if (!waiting && !redraw) || done_at.is_some_and(|at| at.elapsed() > Duration::from_secs(1)) {
                break;
            }
        }
        assert!(
            start.elapsed() < limit,
            "{what}: it did not end in {limit:?}: drains {}, frames {}, wakes {}, handled {}, redraw {}, live {} bytes, run {:?}",
            run.drains,
            run.frames,
            wakes,
            handled,
            redraw,
            tab.live_bytes(),
            tab.port.inner.lock().unwrap().status.run
        );
        let message = if std::mem::take(&mut stale) {
            true
        } else if tab.woke.recv_timeout(Duration::from_millis(2)).is_ok() {
            handled += 1;
            tab.once.take();
            true
        } else {
            false
        };
        if message {
            let at = Instant::now();
            let (changed, _) = tab.drain();
            for spent in tab.port_drains(drained) {
                drained += 1;
                if spent.updates > 0 {
                    run.updates += 1;
                    run.port.push(spent);
                }
            }
            run.drains += 1;
            redraw |= changed;
            text_seen |= tab.live_bytes() > 0;
            ran |= tab.running();
            run.thread_ms += ms(at.elapsed());
        }
        // A frame once no message waits, as the loop paints when its queue is empty.
        if redraw && tab.wakes.load(Ordering::Relaxed) as u64 == wakes_before + handled {
            let at = Instant::now();
            run.frame_ms.push(tab.frame());
            run.frames += 1;
            redraw = false;
            run.thread_ms += ms(at.elapsed());
            let shown = ms(start.elapsed());
            if text_seen && run.first_text_ms.is_none() {
                run.first_text_ms = Some(shown);
            }
            if ran && !tab.running() && run.ended_ms.is_none() {
                run.ended_ms = Some(shown);
            }
        }
        // Nothing waits: the loop idles, and looks at memory.
        run.peak = run.peak.max(private_bytes());
    }
    let wakes = tab.wakes.load(Ordering::Relaxed) as u64;
    run.wakes = wakes.saturating_sub(wakes_before);
    run.joined = (tab.calls.load(Ordering::Relaxed) as u64).saturating_sub(calls_before).saturating_sub(run.wakes);
    run.late_wakes = if done_at.is_some() { wakes.saturating_sub(wakes_done) } else { 0 };
    run.wall_ms = ms(start.elapsed());
    run.after = settled();
    run
}

/// Lets the tabs rest for `long`, as the window's loop would: gives the wakes meanwhile and the
/// peak.
fn rest(tabs: &[Tab], long: Duration) -> (u64, u64) {
    let before: u64 = tabs.iter().map(|t| t.wakes.load(Ordering::Relaxed) as u64).sum();
    let start = Instant::now();
    let mut peak = private_bytes();
    while start.elapsed() < long {
        std::thread::sleep(Duration::from_millis(20));
        peak = peak.max(private_bytes());
    }
    let after: u64 = tabs.iter().map(|t| t.wakes.load(Ordering::Relaxed) as u64).sum();
    (after - before, peak)
}

// ---- the table --------------------------------------------------------------------------------

/// One line of the table.
#[derive(Default)]
struct Row {
    case: String,
    /// Private MB before, at peak and after.
    mb: Option<(f64, f64, f64)>,
    /// Drains with updates, and empty ones.
    drains: Option<(usize, usize)>,
    frames: usize,
    wakes: u64,
    /// Of the drains with updates: the port's median and maximum ms, the window's thread's
    /// median and maximum allocations, and its median KB.
    per_drain: Option<(f64, f64, u64, u64, f64)>,
    thread_ms: f64,
    /// Frames' median ms, and the first-text and end-of-turn ms.
    times: String,
    note: String,
}

impl Row {
    fn new(case: &str) -> Row {
        Row { case: case.to_owned(), ..Row::default() }
    }

    /// The row with its note.
    fn note(self, note: impl Into<String>) -> Row {
        Row { note: note.into(), ..self }
    }

    /// The row with its private bytes.
    fn private(self, before: u64, peak: u64, after: u64) -> Row {
        Row { mb: Some((mb(before), mb(peak), mb(after))), ..self }
    }

    /// The row with the wakes it counted.
    fn wakes(self, wakes: u64) -> Row {
        Row { wakes, ..self }
    }
}

impl Run {
    /// The table's row of this run.
    fn row(&self, case: &str) -> Row {
        let times = format!("wall {:.0} ms, frame {:.1}", self.wall_ms, median(&self.frame_ms));
        let mut times = match self.first_text_ms {
            Some(ms) => format!("{times}, first text {ms:.0}"),
            None => times,
        };
        if let Some(ms) = self.ended_ms {
            times.push_str(&format!(", turn ended {ms:.0}"));
        }
        if self.late_wakes > 0 {
            times.push_str(&format!(", {} wakes after", self.late_wakes));
        }
        if self.joined > 0 {
            times.push_str(&format!(", {} wakes joined", self.joined));
        }
        let port_ms: Vec<f64> = self.port.iter().map(|s| s.ms).collect();
        let allocs: Vec<u64> = self.port.iter().map(|s| s.allocs).collect();
        Row {
            case: case.to_owned(),
            // Empty runs (no update) show no per-drain figures.
            mb: Some((mb(self.before), mb(self.peak), mb(self.after))),
            drains: Some((self.updates, self.drains - self.updates)),
            frames: self.frames,
            wakes: self.wakes,
            per_drain: (!self.port.is_empty()).then(|| {
                (
                    median(&port_ms),
                    port_ms.iter().copied().fold(0.0, f64::max),
                    median_u64(&allocs),
                    *allocs.iter().max().unwrap_or(&0),
                    median(&self.port.iter().map(|s| s.bytes as f64 / 1024.0).collect::<Vec<_>>()),
                )
            }),
            thread_ms: self.thread_ms,
            times,
            note: String::new(),
        }
    }
}

/// Prints the table: its head says what each column holds.
fn table(rows: &[Row]) {
    println!();
    println!(
        "{}",
        concat!(
            "Native tab memory harness. Private MB before, at peak and after | drains that gave updates, then empty ",
            "ones (one drain is one Msg::OpenCode) | frames | wakes | per drain with updates: the port's ms median and ",
            "max, this thread's allocations median and max, its KB median | ms on this thread in all (drains and frames) ",
            "| wall, frame, first text, turn ended, wakes joined; notes"
        )
    );
    println!(
        "{:<44} {:>6} {:>6} {:>6} | {:>5} {:>5} | {:>5} | {:>5} | {:>6} {:>6} | {:>6} {:>7} | {:>6} | {:>7} | wall, frame, first text, turn ended, wakes joined; notes",
        "case", "MB", "peak", "after", "upd", "empty", "frames", "wakes", "ms", "max", "allocs", "max", "KB", "ms all"
    );
    for r in rows {
        let blank = |width: usize| " ".repeat(width);
        let (a, b, c) =
            r.mb.map_or_else(|| (blank(6), blank(6), blank(6)), |m| (num(m.0, 6), num(m.1, 6), num(m.2, 6)));
        let (d, e) =
            r.drains.map_or_else(|| (blank(5), blank(5)), |(u, empty)| (format!("{u:>5}"), format!("{empty:>5}")));
        let per = r.per_drain.map_or_else(
            || [blank(6), blank(6), blank(6), blank(7), blank(6)],
            |(ms, max, allocs, amax, kb)| {
                [num(ms, 6), num(max, 6), format!("{allocs:>6}"), format!("{amax:>7}"), num(kb, 6)]
            },
        );
        let frames = if r.frames > 0 { format!("{:>5}", r.frames) } else { blank(5) };
        let wakes = if r.wakes > 0 { format!("{:>5}", r.wakes) } else { blank(5) };
        let thread = if r.thread_ms > 0.0 { num(r.thread_ms, 7) } else { blank(7) };
        let mut tail = r.times.clone();
        if !r.note.is_empty() {
            tail.push_str("; ");
            tail.push_str(&r.note);
        }
        println!(
            "{:<44} {} {} {} | {} {} | {} | {} | {} {} | {} {} | {} | {} | {}",
            r.case, a, b, c, d, e, frames, wakes, per[0], per[1], per[2], per[3], per[4], thread, tail
        );
    }
    println!();
}

/// The harness: five cases, one table. Ignored, so the normal test run skips it.
#[test]
#[ignore = "the memory harness: about a minute, and it prints a table"]
fn memory_harness() {
    cases::all();
}
