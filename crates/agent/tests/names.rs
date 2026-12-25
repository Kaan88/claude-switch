//! A chat's name: the one request for the first name, and later names that come with a summary the
//! chat's model writes anyway.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::compaction::{Policy, Written};
use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::history::History;
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use serde_json::{Value, json};

const OLD: &str = "Lexer number parsing";
const NEW: &str = "Garden irrigation plan";
const KEY: &str = "synthetic-name-key-0123456789";

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input: 100, output: 5, ..Tokens::default() })
}

fn summary(title: Option<Value>) -> Reply {
    let mut answer = json!({"goal": "finish the beds", "findings": "bed 4 is dry"});
    if let Some(title) = title {
        answer["title"] = title;
    }
    say(&answer.to_string())
}

type Queue = Arc<Mutex<VecDeque<Reply>>>;

/// Answers each kind of request from its own queue, and then the same each time.
struct Server {
    model: FakeModel,
    names: Queue,
    summaries: Queue,
    turns: Queue,
}

impl Server {
    fn new() -> Self {
        let [names, summaries, turns] = std::array::from_fn(|_| Queue::default());
        let queues = [names.clone(), summaries.clone(), turns.clone()];
        let model = FakeModel::start_dynamic(move |request| {
            let next = |i: usize| queues[i].lock().unwrap().pop_front();
            let body = request.json();
            if body["messages"].as_array().unwrap().last().unwrap().to_string().contains("Write a checkpoint") {
                return next(1).unwrap_or_else(|| summary(None));
            }
            // Only the conversation's own requests name it to the gateway.
            match request.header("model-gateway-session") {
                Some(_) => next(2).unwrap_or_else(|| say("Done.")),
                None => next(0).unwrap_or_else(|| say(OLD)),
            }
        });
        Self { model, names, summaries, turns }
    }

    fn requests(&self) -> usize {
        self.model.model_requests().len()
    }

    /// How many requests asked for a name.
    fn asked(&self) -> usize {
        self.model.model_requests().iter().filter(|r| r.json()["system"].to_string().contains("You name chat")).count()
    }
}

struct Chat {
    s: Session,
    config: Config,
    file: PathBuf,
    woke: mpsc::Receiver<()>,
    events: Vec<Event>,
}

impl Chat {
    fn open(server: &Server, file: &Path) -> Self {
        let (tx, woke) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut config = Config::new(Format::Anthropic, &server.model.url, Secret::new(KEY), "sonnet");
        config.cwd = file.parent().unwrap().to_path_buf();
        config.claude_home = None;
        config.context_window = Some(32_000);
        config.compaction = Some(Policy::local(Default::default()));
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let s = Session::open_file("s", config.clone(), file, wake).unwrap();
        Self { s, config, file: file.into(), woke, events: Vec::new() }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.events.extend(self.s.drain());
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: name {:?}, {:?}", self.s.title(), self.events);
            let _ = self.woke.recv_timeout(Duration::from_millis(20));
        }
    }

    /// One turn as in a tab: the name is asked for at its end, where one is.
    fn turn(&mut self, prompt: &str) {
        let ended = |c: &Self| c.events.iter().filter(|e| matches!(e, Event::Idle(_))).count();
        let before = ended(self);
        self.s.send(prompt);
        self.until("the turn ends", |c| ended(c) > before && !c.s.is_running());
        self.s.name_itself();
    }

    /// A summary by the chat's own model, as the window asks for one.
    fn written(&self) -> Written {
        self.write(&|| false).unwrap()
    }

    fn write(&self, stopped: &dyn Fn() -> bool) -> Result<Written, String> {
        let saved = claude_switch_core::sessions::read_transcript(&self.file).unwrap();
        let data = claude_switch_core::compact::Handover::read(saved, "native".into()).unwrap().native(true);
        let source = self.s.summary_snapshot().unwrap();
        Policy::local(Default::default()).write(data, source, Ok(&self.config), stopped)
    }

    fn compact(&mut self) {
        let written = self.written();
        self.s.compact_written(&written, self.s.version()).unwrap();
    }

    /// What is written in the background after a compaction is there, or was not written.
    fn settle(&mut self) {
        std::thread::sleep(Duration::from_millis(300));
        self.events.extend(self.s.drain());
    }

    fn renamed(&self) -> Vec<&str> {
        self.events.iter().filter_map(|e| if let Event::Title(t) = e { Some(t.as_str()) } else { None }).collect()
    }
}

/// A saved chat the model named `OLD`.
fn old_name(file: &Path) {
    let (h, _) = History::open(file, "s", Path::new("/tmp"), "sonnet", Default::default()).unwrap();
    h.set_title(OLD).unwrap();
}

fn old_chat(server: &Server, file: &Path) -> Chat {
    old_name(file);
    let mut c = Chat::open(server, file);
    c.turn("Plan the garden");
    c
}

fn titles(file: &Path) -> usize {
    std::fs::read_to_string(file).unwrap().lines().filter(|l| l.contains("ai-title")).count()
}

fn custom(file: &Path) {
    let record = json!({"type": "custom-title", "customTitle": "My name", "sessionId": "s"});
    writeln!(std::fs::OpenOptions::new().append(true).open(file).unwrap(), "{record}").unwrap();
}

/// Twenty prompts, a compaction and two reopenings: the first name is the only request beside the
/// conversation's own and its summary.
#[test]
fn a_chat_asks_for_its_name_once_in_all() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new();
    let mut c = Chat::open(&server, &file);
    for n in 1..=20 {
        c.turn(&format!("Prompt {n}"));
        if n == 1 {
            c.until("the first name", |c| c.s.title().is_some());
        }
    }
    c.compact();
    c.turn("After the compaction");
    c.settle();
    for _ in 0..2 {
        drop(c);
        c = Chat::open(&server, &file);
        c.turn("After reopening");
        c.settle();
    }
    assert_eq!(server.asked(), 1);
    assert_eq!(server.requests(), 20 + 1 + 1 + 1 + 2, "the turns, the name and one summary");
    assert_eq!(c.s.title().as_deref(), Some(OLD));
}

#[test]
fn a_summary_brings_a_new_name_with_no_request_of_its_own() {
    for during_a_turn in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new();
        let mut c = old_chat(&server, &file);
        server.summaries.lock().unwrap().push_back(summary(Some(json!(format!("\"{NEW}.\"")))));
        if during_a_turn {
            let glob = Call("scan", "Glob", json!({"pattern": "*.none"}));
            let full = fake::anthropic_turn(&[], &[glob], Tokens { input: 17_000, ..Default::default() });
            server.turns.lock().unwrap().push_back(full);
            c.turn("Look around");
            assert_eq!(server.requests(), 1 + 3);
        } else {
            c.compact();
            assert_eq!(server.requests(), 1 + 1);
        }
        c.until("the new name", |c| !c.renamed().is_empty());
        assert_eq!((c.renamed(), c.s.title().as_deref()), (vec![NEW], Some(NEW)), "{during_a_turn}");
        assert_eq!(claude_switch_core::sessions::read_transcript(&file).unwrap().title, NEW, "the sessions list");
        let kept = c.s.conversation();
        let note = kept.messages().iter().rfind(|m| m.is_compaction_summary()).unwrap().as_concat_text();
        assert!(note.contains("finish the beds") && !note.contains(NEW), "{note}");
        assert!(!c.s.shown().iter().any(|s| matches!(&s.kind, ShownKind::Compacted(t) if t.contains(NEW))));
        let asked = server.model.model_requests();
        assert!(asked.iter().any(|r| r.json()["messages"].to_string().contains("title")), "it is asked for");
        // Nor does the model read it as part of the summary.
        c.turn("Go on");
        let last = server.model.model_requests().last().unwrap().json()["messages"].to_string();
        assert!(last.contains("finish the beds") && !last.contains(NEW), "{last}");
        drop(c);
        assert_eq!(Chat::open(&server, &file).s.title().as_deref(), Some(NEW));
        assert_eq!(server.asked(), 0);
    }
}

/// A chat opened again is summarized in parts. The last one, with the newest work, names it.
#[test]
fn a_summary_in_parts_brings_a_name_too() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new();
    let mut c = old_chat(&server, &file);
    c.turn(&"plan ".repeat(5_000));
    drop(c);
    let mut c = Chat::open(&server, &file);
    let before = server.requests();
    for title in [Some(json!(OLD)), Some(json!(NEW)), None] {
        server.summaries.lock().unwrap().push_back(summary(title));
    }
    c.compact();
    let parts = server.requests() - before;
    assert!(parts >= 2, "{parts}");
    server.summaries.lock().unwrap().clear();
    c.until("the new name", |c| !c.renamed().is_empty());
    assert_eq!((c.renamed(), server.asked()), (vec![NEW], 0));
}

#[test]
fn a_title_beside_a_wrapped_summary_names_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new();
    let mut c = old_chat(&server, &dir.path().join("s.jsonl"));
    let wrapped = json!({"title": NEW, "result": {"goal": "finish the beds", "findings": "bed 4 is dry"}});
    server.summaries.lock().unwrap().push_back(say(&wrapped.to_string()));
    c.compact();
    assert_eq!(server.requests(), 1 + 1, "read at once");
    c.until("the new name", |c| !c.renamed().is_empty());
    assert_eq!(c.renamed(), [NEW]);
}

/// An answer that is no JSON because of its title is asked for once more, and then without one.
#[test]
fn a_title_that_breaks_the_answer_is_not_asked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new();
    let mut c = old_chat(&server, &dir.path().join("s.jsonl"));
    for title in [r#""The "dry" bed""#, "\"The dry\nbed\"", r#""The \dry bed""#] {
        let broken = format!(r#"{{"title":{title},"goal":"finish the beds"}}"#);
        server.summaries.lock().unwrap().extend([say(&broken), summary(None)]);
        let before = server.requests();
        assert!(c.written().text.contains("finish the beds"), "{title}");
        let asked: Vec<_> = server.model.model_requests()[before..]
            .iter()
            .map(|r| r.json()["messages"].as_array().unwrap().last().unwrap().to_string())
            .map(|text| (text.contains("Write a checkpoint"), text.contains("object, title")))
            .collect();
        assert_eq!(asked, [(true, true), (true, false)], "{title}");
    }
    // Also where an example before it could be read: that is not the summary.
    let broken = r#"Example: {"goal":"an example"} Actual: {"title":"The "dry" bed","goal":"finish the beds"}"#;
    server.summaries.lock().unwrap().extend([say(broken), summary(None)]);
    let text = c.written().text;
    assert!(text.contains("finish the beds") && !text.contains("an example"), "{text}");
    c.settle();
    assert!(c.renamed().is_empty());
}

/// A second try is for a better answer: whatever becomes of it, the first stays, except after Stop.
#[test]
fn a_readable_first_answer_is_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new();
    let c = old_chat(&server, &dir.path().join("s.jsonl"));
    let before = server.requests();
    let whole = r#"{"goal":"fix fn a() { x","findings":"bed 4 is dry","title":"unknown"}"#;
    server.summaries.lock().unwrap().push_back(say(whole));
    assert!(c.written().text.contains("fix fn a() { x"));
    assert_eq!(server.requests(), before + 1, "a brace in its text is no reason to ask again");

    let doubtful = r#"{"goal":"the first answer"} {"goal":"fix {} here","title":"The "dry" bed"}"#;
    // A refused key, as the client itself sends other failed requests again.
    let refused = Reply::status(401, json!({"type":"error","error":{"type":"authentication_error","message":"no"}}));
    for second in [say("Sorry."), refused] {
        let before = server.requests();
        server.summaries.lock().unwrap().extend([say(doubtful), second]);
        let text = c.written().text;
        assert!(text.contains("the first answer"), "{text}");
        assert_eq!(server.requests(), before + 2);
    }
    let before = server.requests();
    server.summaries.lock().unwrap().push_back(say(doubtful));
    assert!(c.write(&|| server.requests() > before).is_err(), "stopped after the first answer");
    assert_eq!(server.requests(), before + 1);
}

/// The summary is the same to the letter, whatever comes in place of a title.
#[test]
fn a_missing_or_bad_title_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new();
    let mut c = old_chat(&server, &file);
    let plain = c.written();
    assert!(plain.text.contains("finish the beds"));
    let odd = [json!(null), json!(7), json!(""), json!(" \n "), json!(["x"]), json!({"goal": "x"}), json!("\"\"")];
    for title in odd.into_iter().map(Some).chain([Some(json!(NEW))]) {
        server.summaries.lock().unwrap().push_back(summary(title.clone()));
        assert_eq!(c.written().text, plain.text, "{title:?}");
    }
    for title in [None, Some(json!(7)), Some(json!(" "))] {
        server.summaries.lock().unwrap().push_back(summary(title));
        c.compact();
        c.settle();
        assert!(c.renamed().is_empty(), "{:?}", c.renamed());
    }
    assert_eq!((c.s.title().as_deref(), titles(&file)), (Some(OLD), 1));
}

#[test]
fn a_name_the_user_gave_stays_after_a_summary() {
    for how in ["in the file at opening", "while the summary was written", "told by the window"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new();
        let mut c = old_chat(&server, &file);
        if how == "in the file at opening" {
            drop(c);
            custom(&file);
            c = Chat::open(&server, &file);
        }
        server.summaries.lock().unwrap().push_back(summary(Some(json!(NEW))));
        let written = c.written();
        match how {
            "while the summary was written" => custom(&file),
            "told by the window" => c.s.set_user_named(true),
            _ => {}
        }
        c.s.compact_written(&written, c.s.version()).unwrap();
        c.settle();
        assert!(c.renamed().is_empty(), "{how}");
        assert_eq!(titles(&file), 1, "{how}: only the old one");
        drop(c);
        let named = if how == "told by the window" { OLD } else { "My name" };
        assert_eq!(Chat::open(&server, &file).s.title().as_deref(), Some(named), "{how}");
    }
}

#[test]
fn a_summary_before_the_first_name_saves_the_request_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new();
    let mut c = Chat::open(&server, &file);
    let glob = Call("scan", "Glob", json!({"pattern": "*.none"}));
    let full = fake::anthropic_turn(&[], &[glob], Tokens { input: 17_000, ..Default::default() });
    server.turns.lock().unwrap().push_back(full);
    server.summaries.lock().unwrap().push_back(summary(Some(json!(NEW))));
    c.turn("Plan the garden");
    c.settle();
    assert_eq!((c.s.title().as_deref(), server.asked()), (Some(NEW), 0));
}

#[test]
fn a_key_stays_out_of_a_name_that_comes_with_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new();
    let mut c = old_chat(&server, &file);
    server.summaries.lock().unwrap().push_back(summary(Some(json!(format!("Use {KEY} for the garden")))));
    c.compact();
    c.until("the new name", |c| !c.renamed().is_empty());
    assert_eq!(c.renamed(), ["Use [key removed] for the garden"]);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(KEY));
}

#[test]
fn a_new_chat_the_user_named_is_not_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new();
    let mut c = Chat::open(&server, &dir.path().join("s.jsonl"));
    c.s.set_user_named(true);
    c.turn("Plan the garden");
    c.settle();
    assert_eq!(server.requests(), 1);
    // The user took the name back: the model's is asked for as in any new chat.
    c.s.set_user_named(false);
    c.turn("Go on");
    c.until("the first name", |c| c.s.title().is_some());
}

#[test]
fn a_name_the_user_gives_while_the_first_one_is_asked_for_stays() {
    for how in ["file", "window"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new();
        let (release, gate) = mpsc::channel();
        server.names.lock().unwrap().push_back(Reply::Gate(gate, Box::new(say(NEW))));
        let mut c = Chat::open(&server, &file);
        c.turn("Plan the garden");
        c.until("the request is out", |_| server.asked() == 1);
        match how {
            "file" => custom(&file),
            _ => c.s.set_user_named(true),
        }
        release.send(()).unwrap();
        c.settle();
        assert!(c.renamed().is_empty() && titles(&file) == 0, "{how}: {:?}", c.renamed());
    }
}

#[test]
fn the_first_name_counts_in_the_chats_cost() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new();
    let mut c = Chat::open(&server, &dir.path().join("s.jsonl"));
    c.turn("Plan the garden");
    c.until("the first name", |c| c.s.title().is_some());
    c.settle();
    let used: Vec<_> = c
        .events
        .iter()
        .filter_map(|e| if let Event::OtherUsage(u) = e { Some((u.input, u.output)) } else { None })
        .collect();
    assert_eq!(used, [(100, 5)]);
}
