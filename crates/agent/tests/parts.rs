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
    /// Answers only when it is released, whatever stops it.
    stubborn: bool,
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
            wait("the writer was neither released nor stopped", || {
                !self.stubborn && stopped() || self.released.load(SeqCst) >= number
            });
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
        wait(how, || writer.stopped.load(SeqCst) == 1);
        assert!(!tab.dir.path().join("s.parts").exists(), "{how}");
        assert_eq!(writer.requests(), 1, "{how}");
        drop(next);
    }
}

/// The lock beside the parts, as another writer of the same file holds it.
fn lock(tab: &Tab) -> std::fs::File {
    let file = std::fs::File::create(tab.dir.path().join("s.parts.lock")).unwrap();
    file.try_lock().unwrap();
    file
}

#[test]
fn an_undo_ends_the_part_of_the_undone_turn_and_keeps_nothing_of_it() {
    // The part is under way when its turn is undone, or it is saved already.
    for saved in [false, true] {
        let writer = Arc::new(Writer::default());
        let model = FakeModel::start(vec![
            long("a", &text("UNDONE", 52_000)),
            done(),
            long("b", &text("fact", 52_000)),
            done(),
        ]);
        let tab = open(&model, &writer);
        let parts = tab.dir.path().join("s.parts");
        let first = tab.s.send("wrong work");
        writer.writes(1);
        tab.turn();
        if saved {
            writer.released.store(1, SeqCst);
            tab.s.part_ended_for_test();
            assert!(std::fs::read_to_string(&parts).unwrap().contains("undone-fact"));
        }
        tab.s.stage_undo(&first, false).unwrap();
        writer.released.store(usize::MAX, SeqCst);
        tab.s.part_ended_for_test();
        assert_eq!(writer.stopped.load(SeqCst), usize::from(!saved), "the undo left the part alone");
        // Redo is still possible: what was saved stays until the undo is final.
        assert_eq!(parts.exists(), saved);
        tab.s.try_send("right work", tab.s.undo_boundary().as_ref()).unwrap();
        tab.turn();
        tab.s.part_ended_for_test();
        let kept = std::fs::read_to_string(&parts).unwrap();
        assert!(kept.contains("kept-fact") && !kept.contains("undone-fact"), "{kept}");
        assert_eq!(writer.requests(), 2);
        let summary = tab.summary(&writer, || ());
        assert!(summary.contains("kept-fact") && !summary.contains("undone-fact"), "{summary}");
    }
}

#[test]
fn a_turn_that_is_redone_gets_its_part_after_all() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done(), long("b", "short"), done()]);
    let tab = open(&model, &writer);
    let first = tab.s.send("work");
    writer.writes(1);
    tab.turn();
    tab.s.stage_undo(&first, false).unwrap();
    tab.s.part_ended_for_test();
    tab.s.redo(false).unwrap();
    writer.released.store(usize::MAX, SeqCst);
    // The conversation has hardly grown since.
    tab.s.send("more");
    tab.turn();
    writer.writes(2);
    let sent = writer.background.lock().unwrap();
    assert_eq!(sent[0], sent[1]);
}

/// A tab whose writer is `write`, after `turns` turns that are each long enough for a part.
fn turns(turns: usize, policy: Policy) {
    let replies = (0..turns).flat_map(|i| [long(&format!("c{i}"), &text(&format!("fact{i}"), 52_000)), done()]);
    let model = FakeModel::start(replies.collect());
    let mut c = config(&model, Path::new("."), &Arc::default());
    let dir = tempfile::tempdir().unwrap();
    c.cwd = dir.path().to_owned();
    c.compaction = Some(policy);
    let (tx, woke) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let s = Session::open_file("s", c, &dir.path().join("s.jsonl"), wake).unwrap();
    let tab = Tab { s, woke, dir };
    for _ in 0..turns {
        tab.s.send("work");
        tab.turn();
        tab.s.part_ended_for_test();
    }
}

#[test]
fn a_writer_that_fails_or_is_not_there_is_not_tried_again() {
    for there in [true, false] {
        let tried = Arc::new(AtomicUsize::new(0));
        let count = tried.clone();
        let write = move |data: &claude_switch_agent::compaction::Evidence,
                          own: Result<&Config, &str>,
                          stopped: &dyn Fn() -> bool| {
            count.fetch_add(1, SeqCst);
            if there {
                return data.make("", PART_CHARS, |_| Err("It does not start.".into()));
            }
            // As the tab does: what is left is the conversation's own model.
            data.make_for(own.unwrap(), "", stopped, |_, _| panic!("the tab's model wrote a part"))
        };
        turns(3, Policy::new(HardPoint::Claude, Arc::new(write)).in_background());
        assert_eq!(tried.load(SeqCst), 1, "there: {there}");
    }
}

/// An answer without a usable field is asked for once more, and then no more: neither after further
/// growth, nor from the writer that would come next, whose part would hide the failure.
#[test]
fn a_background_writer_whose_answers_are_unusable_is_not_paid_again() {
    let unknown = json!({"goal": "unknown", "stands": "unknown"}).to_string();
    for answer in ["I looked at the work and it seems fine.", "{\"goal\":", &unknown] {
        let (first, second) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (asked, next, answer) = (first.clone(), second.clone(), answer.to_owned());
        let write =
            move |data: &claude_switch_agent::compaction::Evidence, _: Result<&Config, &str>, _: &dyn Fn() -> bool| {
                let written = data.make("", PART_CHARS, |_| {
                    asked.fetch_add(1, SeqCst);
                    Ok(answer.clone())
                });
                // As the tab does with two outside writers.
                match written {
                    Err(e) if data.check_request().is_err() => Err(e),
                    Err(_) => data.make("", PART_CHARS, |_| {
                        next.fetch_add(1, SeqCst);
                        Ok(json!({"goal": "kept"}).to_string())
                    }),
                    written => written,
                }
            };
        turns(3, Policy::new(HardPoint::Claude, Arc::new(write)).in_background());
        assert_eq!((first.load(SeqCst), second.load(SeqCst)), (2, 0));
    }
}

#[test]
fn a_writer_that_failed_gives_way_to_the_one_other_settings_name() {
    let (settings, tried) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    let (now, count) = (settings.clone(), tried.clone());
    turns(
        3,
        Policy::live(move || {
            let mine = now.load(SeqCst);
            let (now, count) = (now.clone(), count.clone());
            let change = now.clone();
            let write =
                move |_: &claude_switch_agent::compaction::Evidence, _: Result<&Config, &str>, _: &dyn Fn() -> bool| {
                    count.lock().unwrap().push(mine);
                    // The user changes the settings once, after the first failure.
                    change.store(1, SeqCst);
                    Err("It does not start.".to_owned())
                };
            Policy::new(HardPoint::Claude, Arc::new(write))
                .in_background()
                .while_current(move || now.load(SeqCst) == mine)
        }),
    );
    assert_eq!(*tried.lock().unwrap(), [0, 1]);
}

#[test]
fn a_background_writer_that_finds_the_parts_taken_tries_again() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done(), done()]);
    let tab = open(&model, &writer);
    let held = lock(&tab);
    tab.s.send("work");
    tab.turn();
    tab.s.part_ended_for_test();
    assert_eq!(writer.requests(), 0);
    drop(held);
    tab.s.send("more");
    tab.turn();
    writer.writes(1);
}

#[test]
fn a_summary_that_waits_for_the_parts_hears_its_cancel() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![fake::anthropic_turn(&[&text("fact", 52_000)], &[], Tokens::default())]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    tab.turn();
    let held = lock(&tab);
    let session = claude_switch_core::sessions::read_transcript(&tab.file()).unwrap();
    let data = Handover::read_for_compaction(session, "native".into(), || false).unwrap();
    let data = data.native(true).with_parts(false, str::to_owned);
    let snapshot = tab.s.summary_snapshot().unwrap();
    let own = snapshot.owner().clone();
    let cancel = tab.s.asked_summary_cancel();
    let policy = writer.policy().while_current({
        let cancel = cancel.clone();
        move || !cancel.is_cancelled()
    });
    std::thread::scope(|threads| {
        let summary = threads.spawn(|| policy.write(data, snapshot, Ok(&own), &|| cancel.is_cancelled()));
        std::thread::sleep(Duration::from_millis(100));
        tab.s.close();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !summary.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let heard = summary.is_finished();
        drop(held);
        assert!(heard && summary.join().unwrap().is_err(), "the summary went on waiting");
    });
    assert!(writer.foreground.lock().unwrap().is_empty());
}

#[test]
fn a_change_of_model_does_not_wait_for_a_writer_that_is_slow_to_end() {
    // A machine can be slow by itself, so one quick change is enough. It took half a second at least.
    let quick = (0..5).any(|_| {
        let writer = Arc::new(Writer { stubborn: true, ..Default::default() });
        let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done(), done()]);
        let tab = open(&model, &writer);
        tab.s.send("work");
        writer.writes(1);
        tab.turn();
        let mut c = config(&model, tab.dir.path(), &writer);
        c.model = "opus".into();
        let begun = Instant::now();
        let next = tab.s.reopen_file(c, Arc::new(|| ()), None).unwrap();
        let took = begun.elapsed();
        assert_eq!(writer.running.load(SeqCst), 1, "the writer was to be slow");
        writer.released.store(usize::MAX, SeqCst);
        drop(next);
        took < Duration::from_millis(400)
    });
    assert!(quick, "the window waited for the writer");
}

#[test]
fn no_part_is_written_beside_a_summary() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done(), done()]);
    let tab = open(&model, &writer);
    // A handover without a finished part yet takes no lock. A turn begins while it is written.
    let summary = tab.s.summary_snapshot().unwrap();
    tab.s.send("work");
    tab.turn();
    assert_eq!(writer.requests(), 0, "two writers at once");
    drop(summary);
    tab.s.send("more");
    tab.turn();
    writer.writes(1);
}

#[test]
fn a_summary_without_the_saved_parts_ends_the_writer_and_keeps_the_next_one_away() {
    let writer = Arc::new(Writer::default());
    let model = FakeModel::start(vec![long("a", &text("fact", 52_000)), done(), done(), done()]);
    let tab = open(&model, &writer);
    tab.s.send("work");
    writer.writes(1);
    tab.turn();
    let hold = tab.s.hold_parts();
    wait("the part went on", || writer.stopped.load(SeqCst) == 1);
    tab.s.part_ended_for_test();
    tab.s.send("more");
    tab.turn();
    assert_eq!(writer.requests(), 1, "two writers at once");
    drop(hold);
    tab.s.send("more");
    tab.turn();
    writer.writes(2);
}

#[test]
fn the_users_cancel_of_a_handover_ends_what_its_writer_waits_for() {
    let writer = Arc::new(Writer::default());
    let tab = open(&FakeModel::start(Vec::new()), &writer);
    let (first, next) = (tab.s.handover_cancel(), tab.s.handover_cancel());
    drop(first);
    assert!(!next.is_cancelled());
    tab.s.handing_over(false);
    assert!(next.is_cancelled());
    let last = tab.s.handover_cancel();
    tab.s.close();
    assert!(last.is_cancelled());
}
