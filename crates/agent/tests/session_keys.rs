//! A session's key: read through the loader of the endpoint the tab is on, changed together with
//! the client and with what keeps every key used out of the file, and never another endpoint's.
//! The window's part, and a fork's, is in the window's own tests (`native_chat_tab::keys`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::{Config, End, Event, Format, KeyLoader, Secret, Session};
use serde_json::json;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("cs-agent-session-keys-{name}-{}", uuid::Uuid::new_v4().simple()));
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn woke() -> (Arc<dyn Fn() + Send + Sync>, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (wake, rx)
}

fn until_idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) && !s.is_running() {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn said(text: &str) -> fake::Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

type Current = Arc<Mutex<&'static str>>;

/// A loader for the saved key `current` holds, as often as it is asked; the test changes `current`
/// when it replaces the key.
fn loader(current: Current) -> (KeyLoader, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let load: KeyLoader = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(Secret::new(*current.lock().unwrap()))
    });
    (load, reads)
}

/// Replaces the saved key a session reads: its flag set, as the window sets it after a save.
fn replace(s: &Session, current: &Current, key: &'static str) {
    *current.lock().unwrap() = key;
    s.key_change_flag().store(true, Ordering::Release);
}

fn config(url: &str, dir: &std::path::Path) -> Config {
    let mut c = Config::new(Format::Anthropic, url, Secret::default(), "sonnet");
    c.cwd = dir.to_path_buf();
    c.system_prompt = "Test.".into();
    c.claude_home = None;
    c
}

fn keys_sent(server: &FakeModel) -> Vec<Option<String>> {
    server.model_requests().iter().map(|r| r.header("x-api-key").map(str::to_owned)).collect()
}

/// Every file of the folder, as text.
fn texts(dir: &std::path::Path) -> Vec<String> {
    fn read(dir: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                read(&path, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                out.push(text);
            }
        }
    }
    let mut out = Vec::new();
    read(dir, &mut out);
    out
}

/// Long enough to be looked for in a file, and words no record uses.
const A1: &str = "sk-key-of-a-00000001";
const B1: &str = "sk-key-of-b-00000002";
const B2: &str = "sk-key-of-b-00000003";

/// The picker moves a tab from endpoint A to endpoint B: the session reopened on B reads B's key,
/// on its first turn and after a key was replaced, and never A's.
#[test]
fn a_session_reopened_on_another_endpoint_takes_that_endpoints_key() {
    let dir = Dir::new("switch");
    let file = dir.0.join("s.jsonl");
    let a = FakeModel::start(Vec::new());
    let b = FakeModel::start(vec![said("B one."), said("B two.")]);
    let (current_a, current_b) = (Arc::new(Mutex::new(A1)), Arc::new(Mutex::new(B1)));
    let (load_a, reads_a) = loader(current_a.clone());
    let (load_b, reads_b) = loader(current_b.clone());
    let (wake, told) = woke();
    let on_a = Session::open_tab("s".into(), config(&a.url, &dir.0), Some(&file), wake.clone(), Some(load_a)).unwrap();
    assert_eq!(
        (reads_a.load(Ordering::SeqCst), reads_b.load(Ordering::SeqCst)),
        (0, 0),
        "nothing read on the window thread"
    );

    let on_b = on_a.reopen_file(config(&b.url, &dir.0), wake.clone(), Some(load_b)).unwrap();
    drop(on_a);
    on_b.send("To B");
    let events = until_idle(&on_b, &told);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(a.requests().is_empty(), "A is not asked any more");
    assert_eq!(keys_sent(&b), [Some(B1.to_owned())]);

    // B's saved key was replaced: the next request takes the new one, still never A's.
    replace(&on_b, &current_b, B2);
    on_b.send("To B again");
    let events = until_idle(&on_b, &told);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert_eq!(keys_sent(&b), [Some(B1.to_owned()), Some(B2.to_owned())]);
    assert_eq!(reads_a.load(Ordering::SeqCst), 0, "A's key was never read for B");
    assert!(texts(&dir.0).iter().all(|t| !t.contains("sk-key-of")), "no key in the session file");
}

/// A key is kept out of the file before the first request can carry it, and a key used before
/// stays out after it is replaced.
#[test]
fn every_key_a_session_uses_stays_out_of_its_file() {
    let (first, second) = ("sk-first-key-00000001", "sk-second-key-000002");
    let dir = Dir::new("redact");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![
        said(&format!("The endpoint said {first}.")),
        said(&format!("The file had {first} and now {second}.")),
    ]);
    let current = Arc::new(Mutex::new(first));
    let (load, _) = loader(current.clone());
    let (wake, told) = woke();
    let s = Session::open_tab("s".into(), config(&model.url, &dir.0), Some(&file), wake, Some(load)).unwrap();
    s.send("One");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(first) && text.contains("[key removed]"), "the first key: {text}");

    replace(&s, &current, second);
    s.send("Two");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(first) && !text.contains(second), "both keys: {text}");
    assert_eq!(
        keys_sent(&model),
        [Some(first.to_owned()), Some(second.to_owned())],
        "the second turn carries the new key"
    );
}

/// A tab opened while its key is still being saved sends nothing until the key is there, and
/// then keeps it out of the file like any other.
#[test]
fn a_tab_opened_during_a_key_save_waits_and_then_keeps_the_key_out() {
    let key = "sk-saved-later-000001";
    let dir = Dir::new("pending");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![said(&format!("Done with {key}."))]);
    let ready = Arc::new(AtomicBool::new(false));
    let load: KeyLoader = {
        let ready = ready.clone();
        Arc::new(move || {
            if ready.load(Ordering::SeqCst) { Ok(Secret::new(key)) } else { Err("A save is in progress.".to_owned()) }
        })
    };
    let (wake, told) = woke();
    let s = Session::open_tab("s".into(), config(&model.url, &dir.0), Some(&file), wake, Some(load)).unwrap();
    s.send(format!("Too soon {key}"));
    let events = until_idle(&s, &told);
    assert!(
        matches!(events.last(), Some(Event::Idle(End::Failed { message, .. })) if message.contains("save is in progress")),
        "{events:?}"
    );
    assert!(model.requests().is_empty(), "nothing is sent without the key");
    assert!(texts(&dir.0).iter().all(|text| !text.contains(key)));
    ready.store(true, Ordering::SeqCst);
    s.send("Now");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    assert_eq!(keys_sent(&model), [Some(key.to_owned())]);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(key));
}

/// Stop while the key is still being read: the message comes back, and is not in the conversation.
#[test]
fn a_message_stopped_before_it_is_stored_comes_back() {
    let dir = Dir::new("stopped-early");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![said("Done.")]);
    let (reading, asked) = mpsc::channel();
    let (go, gate) = mpsc::channel::<()>();
    let (reading, gate) = (Mutex::new(reading), Mutex::new(gate));
    let load: KeyLoader = Arc::new(move || {
        let _ = reading.lock().unwrap().send(());
        let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(20));
        Ok(Secret::new("k"))
    });
    let (wake, told) = woke();
    let s = Session::open_tab("s".into(), config(&model.url, &dir.0), Some(&file), wake, Some(load)).unwrap();
    s.send("Never mind");
    asked.recv_timeout(Duration::from_secs(20)).unwrap();
    s.stop();
    drop(go);
    let events = until_idle(&s, &told);
    assert!(
        events.iter().any(|e| matches!(e, Event::Unsent(back) if back.len() == 1 && back[0].text == "Never mind")),
        "{events:?}"
    );
    assert!(s.conversation().messages().is_empty() && model.requests().is_empty());
}

/// A side question, a title and a subagent are requests of the same tab: each carries the key in
/// use, the new one after a replacement, and no other. A subagent started after the replacement
/// keeps the old key out of its own file too, as its parent does.
#[test]
fn a_side_question_a_title_and_a_subagent_carry_the_key_in_use() {
    let dir = Dir::new("callers");
    let file = dir.0.join("s.jsonl");
    let first_child = Call("call_1", "Task", json!({"description": "Child", "prompt": "Reply", "model": "other"}));
    let second_child = Call(
        "call_2",
        "Task",
        json!({"description": "Child", "prompt": format!("The old key was {B1}"), "model": "other"}),
    );
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[first_child], Tokens::default()),
        said("Child one."),
        said("Parent one."),
        said(&format!("{} {B1}", "T".repeat(70))),
        said("Side."),
        fake::anthropic_turn(&[], &[second_child], Tokens::default()),
        said(&format!("Child two, told of {B1}.")),
        said("Parent two."),
        said("Side again."),
    ]);
    let current = Arc::new(Mutex::new(B1));
    let (load, _) = loader(current.clone());
    let (wake, told) = woke();
    let mut c = config(&model.url, &dir.0);
    c.subagent_models = vec!["other".into()];
    let s = Session::open_tab("s".into(), c, Some(&file), wake, Some(load)).unwrap();
    s.send("Ask a child");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    s.name_itself();
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.drain().into_iter().all(|e| !matches!(e, Event::Title(_))) {
        assert!(Instant::now() < deadline, "the title did not come");
        let _ = told.recv_timeout(Duration::from_millis(20));
    }
    assert_eq!(s.side_question("Which?".into()).run().unwrap().text, "Side.");
    assert!(s.title().unwrap().ends_with("[key remo…"));
    // The turn, the child, the turn's end, the title, the side question.
    assert_eq!(keys_sent(&model), vec![Some(B1.to_owned()); 5]);

    replace(&s, &current, B2);
    s.send("Ask another child");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    assert_eq!(s.side_question("Which?".into()).run().unwrap().text, "Side again.");
    let all: Vec<Option<String>> = [B1, B1, B1, B1, B1, B2, B2, B2, B2].iter().map(|k| Some((*k).to_owned())).collect();
    assert_eq!(keys_sent(&model), all);
    let files = texts(&dir.0);
    assert!(files.len() >= 3, "a parent's file and two children's: {}", files.len());
    for text in &files {
        assert!(!text.contains(B1) && !text.contains(B2), "a key in a file: {text}");
    }
    assert!(
        files.iter().any(|t| t.contains("The old key was [key removed]")),
        "the child's file keeps its parent's old key out too"
    );
}

#[test]
fn a_mid_turn_summary_uses_the_replacement_and_hides_both_keys() {
    let dir = Dir::new("summary");
    let file = dir.0.join("s.jsonl");
    let (release, gate) = mpsc::channel();
    let step = fake::anthropic_turn(
        &[A1],
        &[Call("read", "Read", json!({"file_path":"missing.txt"}))],
        Tokens { input: 17_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![
        fake::Reply::Gate(gate, Box::new(step)),
        said(&json!({"findings":format!("result {A1} {B1}")}).to_string()),
        said("Done."),
    ]);
    let mut c = config(&model.url, &dir.0);
    c.context_window = Some(32_000);
    c.compaction = Some(claude_switch_agent::compaction::Policy::local(Default::default()));
    let current = Arc::new(Mutex::new(A1));
    let (load, _) = loader(current.clone());
    let (wake, told) = woke();
    let s = Session::open_tab("s".into(), c, Some(&file), wake, Some(load)).unwrap();
    s.send("Read the file");
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.model_requests().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    replace(&s, &current, B1);
    release.send(()).unwrap();
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    assert!(keys_sent(&model) == [Some(A1.into()), Some(B1.into()), Some(B1.into())]);
    for r in &model.model_requests()[1..] {
        let body = r.json().to_string();
        assert!(!body.contains(A1) && !body.contains(B1));
    }
    assert!(texts(&dir.0).iter().all(|t| !t.contains(A1) && !t.contains(B1)));
}

#[test]
fn multipart_summary_restarts_before_sending_more_evidence_after_key_replacement() {
    let dir = Dir::new("multipart");
    std::fs::create_dir_all(&dir.0).unwrap();
    let file = dir.0.join("s.jsonl");
    let (release, gate) = mpsc::channel();
    // About 21 KB including Read's line numbers, enough for exactly two excerpts.
    let contents = format!("begin-marker\n{}end-marker\n", "ordinary text\n".repeat(1000));
    std::fs::write(dir.0.join("file.txt"), contents).unwrap();
    let step = fake::anthropic_turn(
        &[A1],
        &[Call("read", "Read", json!({"file_path":"file.txt"}))],
        Tokens { input: 17_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![
        step,
        fake::error(
            true,
            400,
            "invalid_request_error",
            "prompt is too long: the conversation is longer than the model's context window",
        ),
        fake::Reply::Gate(gate, Box::new(said(r#"{"goal":"discarded part"}"#))),
        said(r#"{"goal":"new first part"}"#),
        said(&json!({"findings":format!("result {A1} {B1}")}).to_string()),
        said("Done."),
    ]);
    let mut c = config(&model.url, &dir.0);
    c.context_window = Some(32_000);
    c.compaction = Some(claude_switch_agent::compaction::Policy::local(Default::default()));
    let current = Arc::new(Mutex::new(A1));
    let (load, _) = loader(current.clone());
    let (wake, told) = woke();
    let s = Session::open_tab("s".into(), c, Some(&file), wake, Some(load)).unwrap();
    s.send("Read the file");
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.model_requests().len() < 3 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    replace(&s, &current, B1);
    release.send(()).unwrap();
    let events = until_idle(&s, &told);
    assert_eq!(model.model_requests().len(), 6);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert!(
        keys_sent(&model)
            == [Some(A1.into()), Some(A1.into()), Some(A1.into()), Some(B1.into()), Some(B1.into()), Some(B1.into())]
    );
    for i in [2, 3] {
        assert!(model.model_requests()[i].json()["messages"].to_string().contains("begin-marker"));
    }
    assert!(model.model_requests()[4].json()["messages"].to_string().contains("end-marker"));
    assert!(!model.model_requests()[5].json().to_string().contains("discarded part"));
    for r in &model.model_requests()[1..] {
        let body = r.json().to_string();
        assert!(!body.contains(A1) && !body.contains(B1));
    }
    assert!(texts(&dir.0).iter().all(|t| !t.contains(A1) && !t.contains(B1)));
}

#[test]
fn a_key_replaced_at_taken_applies_only_to_the_next_turn() {
    let dir = Dir::new("taken");
    let model = FakeModel::start(vec![said("Continued."), said("Next.")]);
    let current = Arc::new(Mutex::new(A1));
    let (load, reads) = loader(current.clone());
    let (wake, told) = woke();
    let verified = Arc::new(AtomicBool::new(false));
    let changed = Arc::new(AtomicBool::new(false));
    // The first wake after the destination check publishes Taken, synchronously
    // on the submission worker, before the machine starts preparing its request.
    let on_taken = {
        let verified = verified.clone();
        let changed = changed.clone();
        Arc::new(move || {
            if verified.swap(false, Ordering::AcqRel) {
                *current.lock().unwrap() = B1;
                changed.store(true, Ordering::Release);
            }
            wake();
        })
    };
    let mut c = config(&model.url, &dir.0);
    c.compaction = Some(claude_switch_agent::compaction::Policy::local(Default::default()));
    let s = Session::open_tab("s".into(), c, Some(&dir.0.join("s.jsonl")), on_taken, Some(load)).unwrap();
    s.share_key_change_flag(changed);
    s.bind_handover("handover".into(), &"checkpoint".into(), move |config| {
        assert!(config.api_key.expose() == A1);
        verified.store(true, Ordering::Release);
        true
    });
    assert!(s.send_handover_with_id("handover".into(), "checkpoint"));
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(keys_sent(&model) == [Some(A1.into())]);
    s.send("Next turn");
    assert!(matches!(until_idle(&s, &told).last(), Some(Event::Idle(End::Done))));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(keys_sent(&model) == [Some(A1.into()), Some(B1.into())]);
}
