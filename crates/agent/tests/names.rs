//! A chat's name follows its work (`Session::name_itself`): when the model is asked, what it is
//! given, and what becomes of its answer.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, FakeModel, Reply, Tokens};
use claude_switch_agent::history::History;
use claude_switch_agent::session::AdmittedCall;
use claude_switch_agent::{Config, Event, Format, Secret, Session};

const OLD: &str = "Lexer number parsing";
const NEW: &str = "Garden irrigation plan";
const KEY: &str = "synthetic-name-key-0123456789";

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input: 100, output: 5, ..Tokens::default() })
}

/// Answers a request for a name from `names`, then with the old name, and any other with `answer`.
struct Server {
    model: FakeModel,
    names: Arc<Mutex<VecDeque<Reply>>>,
}

impl Server {
    fn new(answer: &'static str) -> Self {
        let names = Arc::new(Mutex::new(VecDeque::new()));
        let script = names.clone();
        let model = FakeModel::start_dynamic(move |request| {
            // Only the conversation's own requests name it to the gateway.
            if request.header("model-gateway-session").is_some() {
                return say(answer);
            }
            script.lock().unwrap().pop_front().unwrap_or_else(|| say(OLD))
        });
        Self { model, names }
    }

    fn name(&self, reply: Reply) {
        self.names.lock().unwrap().push_back(reply);
    }

    /// The bodies of the requests for a name.
    fn asked(&self) -> Vec<serde_json::Value> {
        let requests = self.model.model_requests();
        requests.iter().filter(|r| r.header("model-gateway-session").is_none()).map(|r| r.json()).collect()
    }
}

struct Chat {
    s: Session,
    woke: mpsc::Receiver<()>,
    events: Vec<Event>,
}

impl Chat {
    fn open(server: &Server, file: &Path) -> Self {
        Self::open_with(server, file, |_| {})
    }

    fn open_with(server: &Server, file: &Path, change: impl FnOnce(&mut Config)) -> Self {
        let (tx, woke) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut config = Config::new(Format::Anthropic, &server.model.url, Secret::new(KEY), "sonnet");
        config.cwd = file.parent().unwrap().to_path_buf();
        config.claude_home = None;
        change(&mut config);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        Self { s: Session::open_file("s", config, file, wake).unwrap(), woke, events: Vec::new() }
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

    /// One turn, without the look at the name that the window asks for at its end.
    fn turn(&mut self, prompt: &str) {
        let ended = |c: &Self| c.events.iter().filter(|e| matches!(e, Event::Idle(_))).count();
        let before = ended(self);
        self.s.send(prompt);
        self.until("the turn ends", |c| ended(c) > before && !c.s.is_running());
    }

    /// One turn as in a tab: the name is looked at when it ended. Whether the model was asked.
    fn step(&mut self, prompt: &str) -> bool {
        self.turn(prompt);
        let before = self.requests();
        self.s.name_itself();
        self.requests() > before
    }

    /// The model calls for a name this session made, counted before they are sent.
    fn requests(&self) -> usize {
        self.s.admitted_calls().iter().filter(|c| **c == AdmittedCall::Title).count()
    }

    /// Waits for the answer to the `n`th request for a name of this session, which counts as usage.
    fn answered(&mut self, n: usize) {
        self.until("the name request is answered", |c| c.paid() >= n);
        // What follows the answer in the same task.
        std::thread::sleep(Duration::from_millis(200));
        self.events.extend(self.s.drain());
    }

    fn paid(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, Event::OtherUsage(_))).count()
    }

    fn renamed(&self) -> Vec<&str> {
        self.events.iter().filter_map(|e| if let Event::Title(t) = e { Some(t.as_str()) } else { None }).collect()
    }
}

/// A saved chat the model named `OLD` in an older version, which kept no word of when.
fn old_name(file: &Path) {
    let (h, _) = History::open(file, "s", Path::new("/tmp"), "sonnet", Default::default()).unwrap();
    h.set_title(OLD).unwrap();
}

/// The same with `prompts` turns behind it.
fn old_chat(server: &Server, file: &Path, prompts: usize) {
    old_name(file);
    let mut c = Chat::open(server, file);
    for i in 0..prompts {
        c.turn(&format!("Plan the garden beds, part {i}"));
    }
}

fn titles(file: &Path, kind: &str) -> usize {
    std::fs::read_to_string(file).unwrap().lines().filter(|l| l.contains(kind)).count()
}

fn add(file: &Path, record: serde_json::Value) {
    writeln!(std::fs::OpenOptions::new().append(true).open(file).unwrap(), "{record}").unwrap();
}

fn custom(file: &Path) {
    add(file, serde_json::json!({"type": "custom-title", "customTitle": "My name", "sessionId": "s"}));
}

#[test]
fn a_changed_subject_renames_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("The drip lines for the tomato beds are drawn.");
    old_name(&file);
    let mut c = Chat::open(&server, &file);
    server.name(say(&format!("Title: \"{NEW}\".")));
    let long = format!("Water the beds {}", "x".repeat(5000));
    for prompt in ["Plan the garden", "go on", "go on", &long, "go on", "go on", "go on"] {
        assert!(!c.step(prompt), "asked too early, at {prompt:.20}");
    }
    assert!(c.step("Now the tomatoes"));
    c.until("the new name", |c| !c.renamed().is_empty());
    assert_eq!((c.renamed(), c.s.title().as_deref()), (vec![NEW], Some(NEW)));

    let asked = server.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0]["tools"].as_array().is_none_or(|t| t.is_empty()), "{}", asked[0]);
    let text = asked[0]["messages"].to_string();
    for part in [OLD, "Plan the garden", "Water the beds", "Now the tomatoes", "drip lines for the tomato beds"] {
        assert!(text.contains(part), "{part} is missing: {text}");
    }
    assert!(text.len() < 4000, "the request is small: {}", text.len());

    assert_eq!(claude_switch_core::sessions::read_transcript(&file).unwrap().title, NEW, "the sessions list");
    drop(c);
    assert_eq!(Chat::open(&server, &file).s.title().as_deref(), Some(NEW));
}

#[test]
fn the_name_is_looked_at_once_in_eight_prompts_and_never_twice_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    let (release, gate) = mpsc::channel();
    // The first name, from the first prompt; then one look that stays unanswered for a while.
    server.name(say(OLD));
    server.name(Reply::Gate(gate, Box::new(say(OLD))));
    let mut c = Chat::open(&server, &file);
    let mut at = Vec::new();
    for n in 1..=18 {
        if c.step(&format!("Prompt {n}")) {
            at.push(n);
            c.s.name_itself();
            assert_eq!(c.requests(), at.len(), "one at a time");
        }
        if n == 1 {
            c.until("the first name", |c| c.s.title().is_some());
        }
        if n == 17 {
            release.send(()).unwrap();
            c.answered(2);
        }
    }
    // The second one still ran at the 17th prompt: the third follows once it is over.
    assert_eq!(at, [1, 9, 18]);
}

#[test]
fn an_unchanged_answer_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    old_name(&file);
    let (release, gate) = mpsc::channel();
    server.name(Reply::Gate(gate, Box::new(say("\"lexer number parsing.\""))));
    let mut c = Chat::open(&server, &file);
    for _ in 0..8 {
        c.step("go on");
    }
    c.until("the request is out", |_| server.asked().len() == 1);
    let before = std::fs::read(&file).unwrap();
    release.send(()).unwrap();
    c.answered(1);
    assert!(before == std::fs::read(&file).unwrap(), "something was written");
    assert!(c.renamed().is_empty());
    assert_eq!(c.s.title().as_deref(), Some(OLD));
}

#[test]
fn a_name_the_user_gave_is_not_asked_about() {
    for how in ["in the file at opening", "added to the file since", "told by the window"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new("Done.");
        old_chat(&server, &file, 8);
        if how == "in the file at opening" {
            custom(&file);
        }
        let mut c = Chat::open(&server, &file);
        if how == "added to the file since" {
            custom(&file);
        }
        c.s.set_user_named(how == "told by the window");
        for _ in 0..9 {
            c.step("go on");
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(server.asked().len(), 0, "{how}");
        if how == "told by the window" {
            // The user took the name back: the model's counts again.
            c.s.set_user_named(false);
            server.name(say(NEW));
            assert!(c.step("go on"));
            c.until("the new name", |c| c.s.title().as_deref() == Some(NEW));
        }
    }
}

#[test]
fn a_new_chat_the_user_named_is_not_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new("Done.");
    let mut c = Chat::open(&server, &dir.path().join("s.jsonl"));
    c.s.set_user_named(true);
    assert!(!c.step("Plan the garden"));
}

#[test]
fn a_name_the_user_gives_during_the_request_stays() {
    for how in ["file", "window"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new("Done.");
        old_chat(&server, &file, 8);
        let (release, gate) = mpsc::channel();
        server.name(Reply::Gate(gate, Box::new(say(NEW))));
        let mut c = Chat::open(&server, &file);
        assert!(c.step("go on"), "{how}");
        c.until("the request is out", |_| server.asked().len() == 1);
        match how {
            "file" => custom(&file),
            _ => c.s.set_user_named(true),
        }
        release.send(()).unwrap();
        c.answered(1);
        assert!(c.renamed().is_empty(), "{how}");
        assert_eq!(titles(&file, "ai-title"), 1, "{how}: only the old one");
        for _ in 0..9 {
            c.step("go on");
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(server.asked().len(), 1, "{how}: not asked again");
        drop(c);
        if how == "file" {
            assert_eq!(Chat::open(&server, &file).s.title().as_deref(), Some("My name"));
        }
    }
}

#[test]
fn an_old_chat_is_looked_at_once_after_it_is_opened_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    old_chat(&server, &file, 9);
    for opened in 1..=4 {
        let mut c = Chat::open(&server, &file);
        assert_eq!(c.step("go on"), opened == 1, "opening {opened}");
        if opened == 1 {
            // The answer keeps the name, so only the request itself can say that it was made.
            c.answered(1);
        }
    }
    assert_eq!(server.asked().len(), 1);
}

#[test]
fn a_short_chat_is_not_looked_at_when_opened_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    old_chat(&server, &file, 3);
    assert!(!Chat::open(&server, &file).step("go on"));
}

#[test]
fn a_compacted_chat_is_looked_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    old_chat(&server, &file, 2);
    let mut c = Chat::open(&server, &file);
    assert!(!c.step("go on"));
    c.s.compact("The garden was planned.", c.s.version()).unwrap();
    assert!(c.step("go on"));
    c.answered(1);
    assert!(!c.step("go on"));
    drop(c);
    assert!(!Chat::open(&server, &file).step("go on"), "remembered in the file");
}

#[test]
fn stop_and_close_end_the_request() {
    for how in ["stop", "close"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new("Done.");
        old_chat(&server, &file, 8);
        let (release, gate) = mpsc::channel();
        server.name(Reply::Gate(gate, Box::new(say("Late name"))));
        let mut c = Chat::open(&server, &file);
        assert!(c.step("go on"), "{how}");
        c.until("the request is out", |_| server.asked().len() == 1);
        if how == "stop" {
            c.s.stop()
        } else {
            c.s.close()
        }
        let _ = release.send(());
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!((c.s.title().as_deref(), titles(&file, "ai-title")), (Some(OLD), 1), "{how}");
        if how == "stop" {
            server.name(say(NEW));
            assert!(c.step("on we go"), "asked again after the next turn");
            c.until("the new name", |c| c.s.title().as_deref() == Some(NEW));
        }
    }
}

#[test]
fn a_failure_or_an_empty_answer_keeps_the_name_and_waits() {
    // A sign-in error, which the client does not try again by itself.
    for reply in [Reply::status(401, serde_json::json!({"error": "no"})), say(" \n ")] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let server = Server::new("Done.");
        old_chat(&server, &file, 8);
        server.name(reply);
        server.name(say(NEW));
        let mut c = Chat::open(&server, &file);
        assert!(c.step("go on"));
        c.until("the request is out", |_| server.asked().len() == 1);
        std::thread::sleep(Duration::from_millis(300));
        for _ in 0..7 {
            assert!(!c.step("go on"), "not at once");
            assert_eq!(c.s.title().as_deref(), Some(OLD));
        }
        assert!(c.step("go on"), "but later");
        c.until("the new name", |c| c.s.title().as_deref() == Some(NEW));
    }
}

/// The last call of the budget is the conversation's. Nothing is asked, and nothing is noted: the
/// name is looked at once there is room.
#[test]
fn a_spent_budget_puts_the_look_off() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("Done.");
    old_chat(&server, &file, 8);
    {
        let mut c = Chat::open_with(&server, &file, |c| c.max_turns = 2);
        assert!(!c.step("go on") && !c.step("go on"));
    }
    server.name(say(NEW));
    let mut c = Chat::open(&server, &file);
    assert!(c.step("go on"));
    c.until("the new name", |c| c.s.title().as_deref() == Some(NEW));
}

#[test]
fn keys_stay_out_of_the_request_and_of_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("The key synthetic-name-key-0123456789 works.");
    old_chat(&server, &file, 7);
    server.name(say(&format!("Use {KEY} for the garden")));
    let mut c = Chat::open(&server, &file);
    // The key at every place a cut could fall.
    let prompt: String = (0..40).map(|i| format!("{}{KEY} ", "y".repeat(i))).collect();
    assert!(c.step(&prompt));
    c.until("the new name", |c| !c.renamed().is_empty());
    let asked = server.asked()[0]["messages"].to_string();
    assert!(asked.contains("[key removed]"), "{asked}");
    assert!(!asked.contains("synthetic"), "part of a key went out: {asked}");
    assert_eq!(c.renamed(), ["Use [key removed] for the garden"]);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(KEY));
}

#[test]
fn only_the_users_own_words_and_the_answer_are_sent() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let server = Server::new("The beds are planned.");
    old_chat(&server, &file, 8);
    let mut c = Chat::open(&server, &file);
    c.turn("Own words");
    let idles = |c: &Chat| c.events.iter().filter(|e| matches!(e, Event::Idle(_))).count();
    c.s.send_notice("WORKER NOTICE", vec!["job_1".into()]);
    c.until("the notice's turn", |c| idles(c) == 2 && !c.s.is_running());
    assert!(c.s.send_if_idle("GOAL REMINDER"));
    c.until("the goal's turn", |c| idles(c) == 3 && !c.s.is_running());
    c.s.name_itself();
    c.answered(1);
    let asked = server.asked()[0]["messages"].to_string();
    assert!(asked.contains("Own words") && asked.contains("The beds are planned."), "{asked}");
    assert!(!asked.contains("WORKER NOTICE") && !asked.contains("GOAL REMINDER"), "{asked}");
}

#[test]
fn the_first_name_and_every_later_look_count_in_the_chats_cost() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new("Done.");
    let mut c = Chat::open(&server, &dir.path().join("s.jsonl"));
    assert!(c.step("Plan the garden"));
    c.answered(1);
    for _ in 0..7 {
        assert!(!c.step("go on"));
    }
    assert!(c.step("go on"));
    c.answered(2);
    let used: Vec<_> = c
        .events
        .iter()
        .filter_map(|e| if let Event::OtherUsage(u) = e { Some((u.input, u.output)) } else { None })
        .collect();
    assert_eq!(used, [(100, 5), (100, 5)]);
}
