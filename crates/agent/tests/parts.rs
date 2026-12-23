//! The part summaries written in the background: a turn does not wait for one, and one that is
//! still written when its turn is over is used later or dropped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::compaction::Policy;
use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use claude_switch_core::compact::{Handover, HardPoint, PART_CHARS};
use serde_json::json;

/// An outside writer whose background requests are answered only as far as `released`, or when
/// they are stopped.
#[derive(Default)]
struct Writer {
    released: AtomicUsize,
    stopped: AtomicUsize,
    background: Mutex<Vec<String>>,
    foreground: Mutex<Vec<String>>,
    running: AtomicUsize,
    /// The most requests that were under way at once.
    most: AtomicUsize,
}

impl Writer {
    fn policy(self: &Arc<Self>) -> Policy {
        let this = self.clone();
        Policy::new(
            HardPoint::Claude,
            Arc::new(move |data, _, stopped| {
                let background = data.preparing_parts();
                data.make("", PART_CHARS, |input| {
                    this.most.fetch_max(this.running.fetch_add(1, SeqCst) + 1, SeqCst);
                    let answer = this.answer(background, input, stopped);
                    this.running.fetch_sub(1, SeqCst);
                    answer
                })
            }),
        )
        .in_background()
    }

    fn answer(&self, background: bool, input: &str, stopped: &dyn Fn() -> bool) -> Result<String, String> {
        let list = if background { &self.background } else { &self.foreground };
        let number = {
            let mut list = list.lock().unwrap();
            list.push(input.to_owned());
            list.len()
        };
        if background {
            wait("the writer was neither released nor stopped", || stopped() || self.released.load(SeqCst) >= number);
            if stopped() {
                self.stopped.fetch_add(1, SeqCst);
                return Err("Stopped.".into());
            }
        }
        let goal = if input.contains("UNDONE") { "undone-fact" } else { "kept-fact" };
        Ok(json!({ "goal": goal }).to_string())
    }

    fn requests(&self) -> usize {
        self.background.lock().unwrap().len()
    }

    /// The next background request is under way.
    fn writes(&self, number: usize) {
        wait("the writer did not start", || self.requests() == number);
    }
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Tab {
    s: Session,
    woke: mpsc::Receiver<()>,
    dir: tempfile::TempDir,
}

fn config(model: &FakeModel, dir: &Path, writer: &Arc<Writer>) -> Config {
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.cwd = dir.to_owned();
    c.claude_home = None;
    c.context_window = Some(272_000);
    c.compaction = Some(writer.policy());
    c
}

fn open(model: &FakeModel, writer: &Arc<Writer>) -> Tab {
    let dir = tempfile::tempdir().unwrap();
    let (tx, woke) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let s = Session::open_file("s", config(model, dir.path(), writer), &dir.path().join("s.jsonl"), wake).unwrap();
    Tab { s, woke, dir }
}

impl Tab {
    fn file(&self) -> PathBuf {
        self.dir.path().join("s.jsonl")
    }

    fn until(&self, done: impl Fn(&Event) -> bool) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut all = Vec::new();
        while !all.iter().any(&done) {
            assert!(Instant::now() < deadline, "{all:?}");
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
            all.extend(self.s.drain());
        }
        all
    }

    /// Waits for the end of a turn, which ended well.
    fn turn(&self) {
        let events = self.until(|e| matches!(e, Event::Idle(_)));
        assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
        assert!(!self.s.is_running());
    }

    /// The summary the window writes beside the conversation. `ready` runs once it was begun.
    fn summary(&self, writer: &Arc<Writer>, ready: impl FnOnce()) -> String {
        let session = claude_switch_core::sessions::read_transcript(&self.file()).unwrap();
        let data = Handover::read_for_compaction(session, "native".into(), || false).unwrap();
        let snapshot = self.s.summary_snapshot().unwrap();
        ready();
        let own = snapshot.owner().clone();
        let data = data.native(true).with_parts(false, str::to_owned);
        writer.policy().write(data, snapshot, Ok(&own), &|| false).unwrap().text
    }
}

/// A step with `text` that makes the conversation long enough for a part.
fn long(id: &str, text: &str) -> Reply {
    fake::anthropic_turn(
        &[text],
        &[Call(id, "Glob", json!({"pattern": "*.none"}))],
        Tokens { input: 45_000, ..Default::default() },
    )
}

fn done() -> Reply {
    fake::anthropic_turn(&["done"], &[], Tokens::default())
}

/// `chars` characters, no two parts of which are alike.
fn text(word: &str, chars: usize) -> String {
    (0..).map(|i| format!("{word} {i:06} ")).take(chars.div_ceil(word.len() + 8)).collect()
}

#[test]
fn a_turn_ends_while_a_part_is_still_written_and_stop_then_ends_only_the_part() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done()]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    writer.writes(1);
    tab.turn();
    assert_eq!(writer.stopped.load(SeqCst), 0, "the finished turn left the part alone");
    tab.s.stop();
    wait("Stop did not end the part", || writer.stopped.load(SeqCst) == 1);
    assert!(!tab.s.drain().iter().any(|e| matches!(e, Event::Idle(_))), "the finished turn was stopped");
}

#[test]
fn a_permission_card_does_not_wait_for_a_part() {
    let writer = Arc::new(Writer::default());
    let bash = Call("b", "Bash", json!({"command": "echo hello"}));
    let model = FakeModel::start(vec![
        long("a", &text("fact", 52_000)),
        fake::anthropic_turn(&[], &[bash], Tokens::default()),
        done(),
    ]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    writer.writes(1);
    tab.until(|e| matches!(e, Event::Ask { .. }));
    assert_eq!(writer.stopped.load(SeqCst), 0);
    // The turn that goes on after the card starts no second writer.
    tab.s.answer("b", Answer::Once);
    tab.turn();
    assert_eq!((writer.requests(), writer.stopped.load(SeqCst)), (1, 0));
}

#[test]
fn a_part_that_outlives_its_turn_is_used_by_the_next_summary() {
    let writer = Arc::new(Writer::default());
    let model =
        FakeModel::start(vec![long("a", &text("first", 52_000)), done(), long("b", &text("second", 52_000)), done()]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    writer.writes(1);
    tab.turn();
    tab.s.send("more");
    tab.turn();
    assert_eq!(writer.requests(), 1, "a second writer beside the first");
    // The window hears that it was written: it counts the cost.
    tab.woke.try_iter().count();
    writer.released.store(usize::MAX, SeqCst);
    tab.woke.recv_timeout(Duration::from_secs(20)).expect("the window was not woken");
    assert!(tab.dir.path().join("s.parts").is_file());
    let summary = tab.summary(&writer, || ());
    assert!(summary.contains("kept-fact"), "{summary}");
    let (first, later) = (writer.background.lock().unwrap(), writer.foreground.lock().unwrap());
    assert!(!later.is_empty() && !later.contains(&first[0]), "the part was paid for twice");
    assert_eq!(writer.most.load(SeqCst), 1, "two writers at once");
}

#[test]
fn a_summary_takes_over_from_the_background_after_the_part_under_way() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 150_000)), done()]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    writer.writes(1);
    tab.turn();
    let summary = tab.summary(&writer, || writer.released.store(usize::MAX, SeqCst));
    assert!(summary.contains("kept-fact"), "{summary}");
    let (first, later) = (writer.background.lock().unwrap(), writer.foreground.lock().unwrap());
    assert_eq!(first.len(), 1, "the background went on while the summary waited");
    assert!(!later.contains(&first[0]), "the part was paid for twice");
    assert_eq!(writer.most.load(SeqCst), 1, "two writers at once");
}

#[test]
fn a_session_that_closes_or_is_replaced_ends_its_part() {
    for how in ["close", "model", "handover"] {
        let writer = Arc::new(Writer::default());
        let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done()]);
        let tab = open(&model, &writer);
        tab.s.send("work");
        writer.writes(1);
        tab.turn();
        let mut c = config(&model, tab.dir.path(), &writer);
        let next = match how {
            "close" => {
                tab.s.close();
                None
            }
            "model" => {
                c.model = "opus".into();
                Some(tab.s.reopen_file(c, Arc::new(|| ()), None).unwrap())
            }
            _ => {
                let next = Session::open_file("next", c, &tab.dir.path().join("next.jsonl"), Arc::new(|| ())).unwrap();
                tab.s.handover_to(tab.s.version(), &next).unwrap();
                Some(next)
            }
        };
        // The next session on the file finds the parts free.
        assert!(how != "model" || writer.stopped.load(SeqCst) == 1);
        wait(how, || writer.stopped.load(SeqCst) == 1);
        assert!(!tab.dir.path().join("s.parts").exists(), "{how}");
        assert_eq!(writer.requests(), 1, "{how}");
        drop(next);
    }
}

#[test]
fn a_part_of_an_undone_turn_reaches_no_summary() {
    let writer = Arc::new(Writer::default());
    let model =
        FakeModel::start(vec![long("a", &text("UNDONE", 52_000)), done(), long("b", &text("fact", 52_000)), done()]);
    let tab = open(&model, &writer);
    let first = tab.s.send("wrong work");
    writer.writes(1);
    tab.turn();
    tab.s.stage_undo(&first, false).unwrap();
    writer.released.store(usize::MAX, SeqCst);
    let parts = tab.dir.path().join("s.parts");
    wait("the part was not kept", || std::fs::read_to_string(&parts).is_ok_and(|p| p.contains("undone-fact")));
    tab.s.try_send("right work", tab.s.undo_boundary().as_ref()).unwrap();
    tab.turn();
    let summary = tab.summary(&writer, || ());
    assert!(summary.contains("kept-fact") && !summary.contains("undone-fact"), "{summary}");
}
