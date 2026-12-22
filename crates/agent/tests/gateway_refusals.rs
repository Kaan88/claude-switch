//! What a gateway that keeps one process per conversation (claude-workers #69) refuses, and what
//! Switch does then: wait and ask again, or not ask again at all. And the requests that hold tool
//! calls another run may still wait for, which such a gateway refuses for as long as the run waits.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::provider::SESSION_HEADER;
use claude_switch_agent::{Config, End, Event, Failure, Format, Secret, Session};
use serde_json::{Value, json};

const ALL: [Format; 3] = [Format::Anthropic, Format::OpenAi, Format::Responses];

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cs-gateway-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha").unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(format: Format, model: &FakeModel, dir: &Path, name: &str) -> Config {
    let mut c = Config::new(format, format!("{}/v1", model.url), Secret::new("sk-test-key-0123456789"), name);
    c.system_prompt = "You are a test.".into();
    c.cwd = dir.to_path_buf();
    c.claude_home = None;
    c
}

struct Tab {
    session: Session,
    woke: mpsc::Receiver<()>,
}

fn waker() -> (claude_switch_agent::Wake, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (wake, rx)
}

impl Tab {
    fn open(config: Config, dir: &Path) -> Self {
        let (wake, woke) = waker();
        Self { session: Session::open_file("s", config, &dir.join("s.jsonl"), wake).unwrap(), woke }
    }

    fn until_idle(&self) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut all = Vec::new();
        while !all.iter().any(|e| matches!(e, Event::Idle(_))) {
            assert!(Instant::now() < deadline, "no Idle in time: {all:?}");
            all.extend(self.session.drain());
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
        }
        all
    }

    fn turn(&self, prompt: &str) -> Vec<Event> {
        self.session.send(prompt);
        self.until_idle()
    }
}

fn end(events: &[Event]) -> End {
    events.iter().find_map(|e| if let Event::Idle(end) = e { Some(end.clone()) } else { None }).unwrap()
}

fn answer(format: Format, text: &str) -> Reply {
    match format {
        Format::Anthropic => fake::anthropic_turn(&[text], &[], Tokens::default()),
        Format::OpenAi => fake::openai_turn(&[text], &[], None),
        Format::Responses => fake::responses_turn(&[text], &[], Tokens::default()),
    }
}

fn calling(format: Format, calls: &[Call]) -> Reply {
    match format {
        Format::Anthropic => fake::anthropic_turn(&[], calls, Tokens::default()),
        Format::OpenAi => fake::openai_turn(&[], calls, None),
        Format::Responses => fake::responses_turn(&[], calls, Tokens::default()),
    }
}

/// A refusal as claude-workers #69 writes it on each route.
fn refusal(format: Format, status: u16, code: &str, message: &str) -> Reply {
    let kind = if status == 429 { "rate_limit_error" } else { "invalid_request_error" };
    let body = match format {
        Format::Anthropic => json!({"type": "error", "error": {"type": kind, "message": message, "code": code}}),
        _ => json!({"error": {"message": message, "type": kind, "param": null, "code": code}}),
    };
    if status == 429 {
        // The gateway says 1; the tests do not wait for it.
        Reply::status_with(status, &[("x-should-retry", "true"), ("retry-after", "0")], body)
    } else {
        Reply::status_with(status, &[("x-should-retry", "false")], body)
    }
}

/// The name a conversation's requests give it. The gateway takes none on the Responses route.
fn named(format: Format, session: &str) -> Option<&str> {
    (format != Format::Responses).then_some(session)
}

const SESSION_BUSY: &str = "this session is still answering an earlier request; try again shortly";

#[test]
fn a_request_the_service_says_not_to_repeat_is_sent_once() {
    for format in ALL {
        for (status, code, message) in [
            (409, "tool_results_mismatch", "the tool results do not match the run that is waiting for them"),
            (409, "tool_results_scope_mismatch", "the tool results belong to a different account, route or session"),
            (400, "invalid_session", "the model-gateway-session header is invalid, repeated or not allowed here"),
            // Any service, with a failure that is otherwise tried again.
            (500, "server_error", "this will not work"),
        ] {
            let dir = Dir::new("once");
            let model = FakeModel::start_dynamic(move |_| refusal(format, status, code, message));
            let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
            let events = tab.turn("hi");
            let End::Failed { kind, message: said } = end(&events) else { panic!("{events:?}") };
            assert_eq!(kind, Failure::Other, "{said}");
            assert!(said.contains(message), "{said}");
            assert_eq!(model.model_requests().len(), 1, "{format:?} {status} {code}");
        }
    }
}

#[test]
fn a_failure_the_service_says_nothing_of_is_still_tried_again() {
    for format in ALL {
        let dir = Dir::new("again");
        let model =
            FakeModel::start(vec![Reply::status(500, json!({"error": {"message": "x"}})), answer(format, "ok")]);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        assert_eq!(end(&tab.turn("hi")), End::Done);
        assert_eq!(model.model_requests().len(), 2, "{format:?}");
    }
}

/// `session_busy` is waited for: the same request again, no tool twice, no word of the account.
#[test]
fn a_busy_session_is_waited_for_and_is_no_account_out_of_usage() {
    claude_switch_agent::retry::first_wait_ms(5);
    for format in ALL {
        let dir = Dir::new("busy");
        let mut script = vec![calling(format, &[Call("r1", "Read", json!({"file_path": "a.txt"}))])];
        // More than the three new tries other failures get.
        script.extend((0..6).map(|_| refusal(format, 429, "session_busy", SESSION_BUSY)));
        script.push(answer(format, "fine"));
        let model = FakeModel::start(script);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        let events = tab.turn("hi");
        assert_eq!(end(&events), End::Done, "{events:?}");
        assert_eq!(events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count(), 1);
        let asked = model.model_requests();
        assert_eq!(asked.len(), 8);
        assert!(asked[2..].iter().all(|r| r.body == asked[1].body && r.header(SESSION_HEADER) == named(format, "s")));
        assert_eq!(tab.session.last_usage_stop(), None);
    }
}

/// The line about the wait goes once the wait is over, also when the request then fails.
#[test]
fn a_wait_that_ends_in_a_refusal_is_told_to_be_over() {
    claude_switch_agent::retry::first_wait_ms(5);
    for format in ALL {
        let dir = Dir::new("over");
        let model = FakeModel::start(vec![
            refusal(format, 429, "session_busy", SESSION_BUSY),
            refusal(format, 409, "tool_results_scope_mismatch", "another session"),
        ]);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        let events = tab.turn("hi");
        assert!(matches!(end(&events), End::Failed { .. }), "{events:?}");
        let waits: Vec<_> =
            events.iter().filter_map(|e| if let Event::Busy(w) = e { Some(*w) } else { None }).collect();
        assert!(waits.len() == 2 && waits[0].is_some() && waits[1].is_none(), "{format:?}: {waits:?}");
        assert_eq!(model.model_requests().len(), 2);
    }
}

#[test]
fn a_429_not_to_be_repeated_is_not_called_a_busy_gateway() {
    for format in ALL {
        let dir = Dir::new("429-final");
        let model = FakeModel::start_dynamic(|_| {
            Reply::status_with(
                429,
                &[("x-should-retry", "false"), ("retry-after", "5")],
                json!({"error": {"type": "rate_limit_error", "message": "no more today"}}),
            )
        });
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        let events = tab.turn("hi");
        let End::Failed { message, .. } = end(&events) else { panic!("{events:?}") };
        assert!(!message.contains("busy") && !message.contains("not out of usage"), "{format:?}: {message}");
        assert_eq!(model.model_requests().len(), 1);
    }
}

/// claude-workers 0.8.5 takes a moment to notice that a request was given up, and refuses the next
/// one meanwhile: with 409, for good, though it passes.
#[test]
fn a_message_right_after_stop_outlasts_the_request_that_was_given_up() {
    let mismatch = "the tool results do not match the run that is waiting for them";
    for format in ALL {
        let dir = Dir::new("given-up");
        let (go, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            Reply::Gate(gate, Box::new(answer(format, "never read"))),
            refusal(format, 409, "tool_results_mismatch", mismatch),
            refusal(format, 409, "tool_results_mismatch", mismatch),
            answer(format, "Went on."),
        ]);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        tab.session.send("One");
        let deadline = Instant::now() + Duration::from_secs(20);
        while model.model_requests().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        tab.session.stop();
        assert_eq!(end(&tab.until_idle()), End::Stopped);
        let events = tab.turn("Two");
        let _ = go.send(());
        assert_eq!(end(&events), End::Done, "{format:?}: {events:?}");
        assert_eq!(model.model_requests().len(), 4);
    }
}

#[test]
fn a_session_that_stays_busy_is_not_called_too_many_runs() {
    claude_switch_agent::retry::first_wait_ms(5);
    let dir = Dir::new("stays-busy");
    let model = FakeModel::start_dynamic(|_| {
        Reply::status_with(
            429,
            &[("x-should-retry", "true"), ("retry-after", "0")],
            json!({"type": "error", "error": {"type": "rate_limit_error", "message": SESSION_BUSY, "code": "session_busy"}}),
        )
    });
    let tab = Tab::open(config(Format::Anthropic, &model, &dir.0, "sonnet"), &dir.0);
    let events = tab.turn("hi");
    let End::Failed { kind, message } = end(&events) else { panic!("{events:?}") };
    assert_eq!(kind, Failure::Other, "{message}");
    assert!(message.contains(SESSION_BUSY) && message.contains("not out of usage"), "{message}");
    assert!(!message.contains("too many runs"), "{message}");
}

/// The ids of the calls and of the results a request holds, in their order.
fn ids(format: Format, request: &Recorded) -> (Vec<String>, Vec<String>) {
    let (mut calls, mut results) = (Vec::new(), Vec::new());
    let body = request.json();
    let text = |v: &Value| v.as_str().expect("an id").to_owned();
    match format {
        Format::Anthropic => {
            for block in body["messages"].as_array().unwrap().iter().filter_map(|m| m["content"].as_array()).flatten() {
                match block["type"].as_str() {
                    Some("tool_use") => calls.push(text(&block["id"])),
                    Some("tool_result") => results.push(text(&block["tool_use_id"])),
                    _ => {}
                }
            }
        }
        Format::OpenAi => {
            for message in body["messages"].as_array().unwrap() {
                calls.extend(message["tool_calls"].as_array().into_iter().flatten().map(|c| text(&c["id"])));
                if message["role"] == "tool" {
                    results.push(text(&message["tool_call_id"]));
                }
            }
        }
        Format::Responses => {
            for item in body["input"].as_array().unwrap() {
                match item["type"].as_str() {
                    Some("function_call") => calls.push(text(&item["call_id"])),
                    Some("function_call_output") => results.push(text(&item["call_id"])),
                    _ => {}
                }
            }
        }
    }
    (calls, results)
}

fn read(id: &str) -> Call<'_> {
    Call(id, "Read", json!({"file_path": "a.txt"}))
}

/// Of two calls one has its result, the other still runs, and the gateway's run waits for both. A
/// side question holds the first with its result, under no session.
#[test]
fn a_side_question_in_a_round_does_not_name_the_calls_the_round_waits_for() {
    for format in ALL {
        let dir = Dir::new("side");
        let (release, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            calling(format, &[read("old-1")]),
            calling(format, &[read("live-1")]),
            // The round's next request is on its way: its run may not have taken the result yet.
            Reply::Gate(gate, Box::new(answer(format, "Main."))),
            answer(format, "Side."),
        ]);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        tab.session.send("Read it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while model.model_requests().len() < 3 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(tab.session.side_question("Which?".into()).run().unwrap().text, "Side.");
        release.send(()).unwrap();
        assert_eq!(end(&tab.until_idle()), End::Done);
        let r = model.model_requests();
        let own = vec!["old-1".to_owned(), "live-1".to_owned()];
        assert_eq!(ids(format, &r[2]), (own.clone(), own), "{format:?}: the round's own");
        assert_eq!(r[3].header(SESSION_HEADER), None);
        let (calls, results) = ids(format, &r[3]);
        assert_eq!((calls.len(), &calls), (2, &results), "{format:?}: a call and its result still belong together");
        assert_eq!(calls[0], "old-1", "{format:?}: what is over keeps its name, and the request its cache");
        assert_ne!(calls[1], "live-1", "{format:?}");
        // What Mistral asks of an id, the strictest there is.
        assert!(calls[1].len() == 9 && calls[1].bytes().all(|b| b.is_ascii_alphanumeric()), "{}", calls[1]);
        assert!(String::from_utf8_lossy(&r[3].body).contains("alpha"), "{format:?}: the result itself is kept");
    }
}

/// Answers as the gateway does: a request that holds the result of a call that another model's
/// kind, route or session waits for is refused, and goes on being refused.
fn scoped(live: &'static str, owner: &'static str, refused: Arc<AtomicUsize>) -> impl Fn(&Recorded) -> Reply {
    move |r| {
        let format = if r.path.ends_with("/messages") { Format::Anthropic } else { Format::OpenAi };
        let scope = format!("{}|{}", r.path, r.json()["model"].as_str().unwrap());
        if scope != owner && ids(format, r).1.iter().any(|id| id == live) {
            refused.fetch_add(1, Ordering::SeqCst);
            return refusal(
                format,
                409,
                "tool_results_scope_mismatch",
                "the tool results belong to a different account, route or session",
            );
        }
        answer(format, "Went on.")
    }
}

/// Stop leaves the gateway's run waiting for its call. The tab then goes to another kind of model or
/// to the other route, whose requests hold the stopped call in their history.
#[test]
fn a_model_or_route_chosen_after_stop_is_not_refused_for_the_stopped_call() {
    let to = [(Format::Anthropic, "gemini-4-carbon"), (Format::OpenAi, "sonnet")];
    for (format, name) in to {
        let dir = Dir::new("switch");
        let (go, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            calling(Format::Anthropic, &[read("live-1")]),
            Reply::Gate(gate, Box::new(answer(Format::Anthropic, "never read"))),
        ]);
        let refused = Arc::new(AtomicUsize::new(0));
        model.set_handler(scoped("live-1", "/v1/messages|sonnet", refused.clone()));
        let tab = Tab::open(config(Format::Anthropic, &model, &dir.0, "sonnet"), &dir.0);
        tab.session.send("Read it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while model.model_requests().len() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        tab.session.stop();
        assert_eq!(end(&tab.until_idle()), End::Stopped);
        let _ = go.send(());

        let (wake, woke) = waker();
        let next = tab.session.reopen_file(config(format, &model, &dir.0, name), wake, None).unwrap();
        let tab = Tab { session: next, woke };
        let events = tab.turn("Go on");
        assert_eq!(end(&events), End::Done, "{format:?} {name}: {events:?}");
        assert_eq!(end(&tab.turn("And on")), End::Done);
        assert_eq!(refused.load(Ordering::SeqCst), 0, "{format:?} {name}");
        let r = model.model_requests();
        let (first, second) = (ids(format, &r[r.len() - 2]), ids(format, &r[r.len() - 1]));
        assert_eq!(first, second, "the same names in every request, so the history stays the same");
        assert_eq!((first.0.len(), &first.0), (1, &first.1), "the call and its result are both there");
        assert!(String::from_utf8_lossy(&r[r.len() - 1].body).contains("alpha"), "nothing of the history is lost");

        // Back on the model that made it, the call has its own name again.
        let (wake, woke) = waker();
        let back = config(Format::Anthropic, &model, &dir.0, "sonnet");
        let back = tab.session.reopen_file(back, wake, None).unwrap();
        let tab = Tab { session: back, woke };
        assert_eq!(end(&tab.turn("Back")), End::Done);
        let r = model.model_requests();
        assert_eq!(ids(Format::Anthropic, r.last().unwrap()).0, ["live-1"]);
    }
}

/// claude-workers up to 0.8.6 ends the run of a stopped call for a request that names the call, also
/// one of another model. A request that does not name it is refused for as long as the run waits.
#[test]
fn a_model_chosen_after_stop_ends_the_run_of_an_older_gateway() {
    for format in [Format::Anthropic, Format::OpenAi] {
        let dir = Dir::new("older");
        let (go, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            calling(format, &[read("live-1")]),
            Reply::Gate(gate, Box::new(answer(format, "never read"))),
        ]);
        let waits = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let run = waits.clone();
        model.set_handler(move |r| {
            if ids(format, r).1.iter().any(|id| id == "live-1") {
                run.store(false, Ordering::SeqCst);
            }
            if run.load(Ordering::SeqCst) {
                let why = "the tool results do not match the run that is waiting for them";
                return refusal(format, 409, "tool_results_mismatch", why);
            }
            answer(format, "Went on.")
        });
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        tab.session.send("Read it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while model.model_requests().len() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        tab.session.stop();
        assert_eq!(end(&tab.until_idle()), End::Stopped);
        let _ = go.send(());

        let (wake, woke) = waker();
        let next = tab.session.reopen_file(config(format, &model, &dir.0, "haiku"), wake, None).unwrap();
        let tab = Tab { session: next, woke };
        let events = tab.turn("Go on");
        assert_eq!(end(&events), End::Done, "{format:?}: {events:?}");
        assert!(!waits.load(Ordering::SeqCst));
        assert_eq!(ids(format, model.model_requests().last().unwrap()).0, ["live-1"]);
        // The run is over: from here on the calls have the names every gateway takes.
        let before = model.model_requests().len();
        assert_eq!(end(&tab.turn("And on")), End::Done);
        let r = model.model_requests();
        assert_eq!(r.len(), before + 1);
        assert_ne!(ids(format, r.last().unwrap()).0, ["live-1"]);
    }
}

/// The conversation's own calls keep their names over turns and reopening, or every request would
/// look like a changed history and begin a new process.
#[test]
fn a_conversations_own_calls_keep_their_names() {
    for format in ALL {
        let dir = Dir::new("own");
        let model = FakeModel::start(vec![calling(format, &[read("own-1")]), answer(format, "One.")]);
        model.set_handler(move |_| answer(format, "More."));
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        assert_eq!(end(&tab.turn("One")), End::Done);
        assert_eq!(end(&tab.turn("Two")), End::Done);
        drop(tab);
        let tab = Tab::open(config(format, &model, &dir.0, "sonnet"), &dir.0);
        assert_eq!(end(&tab.turn("Three")), End::Done);
        let r = model.model_requests();
        assert_eq!(r.len(), 4);
        for r in &r[1..] {
            assert_eq!(ids(format, r), (vec!["own-1".into()], vec!["own-1".into()]), "{format:?}");
            assert_eq!(r.header(SESSION_HEADER), named(format, "s"));
        }
    }
}

/// A fork is a conversation of its own. The last round before it can be one its source still waits for.
#[test]
fn a_fork_does_not_name_the_last_calls_of_its_source() {
    let dir = Dir::new("fork");
    let format = Format::Anthropic;
    let model = FakeModel::start(vec![
        calling(format, &[read("old-1")]),
        answer(format, "One."),
        calling(format, &[read("last-1")]),
        answer(format, "Two."),
        answer(format, "Three."),
    ]);
    model.set_handler(move |_| answer(format, "Forked."));
    let (wake, woke) = waker();
    let source = Session::open("s", config(format, &model, &dir.0, "sonnet"), Default::default(), wake).unwrap();
    let source = Tab { session: source, woke };
    for prompt in ["One", "Two"] {
        assert_eq!(end(&source.turn(prompt)), End::Done);
    }
    let prompt = source.session.send("Three");
    assert_eq!(end(&source.until_idle()), End::Done);
    let (wake, woke) = waker();
    let fork = Tab { session: source.session.fork_preview("fork".into(), &prompt, wake).unwrap(), woke };
    assert_eq!(end(&fork.turn("Another way")), End::Done);
    assert_eq!(end(&fork.turn("More")), End::Done);
    let r = model.model_requests();
    let (first, second) = (ids(format, &r[r.len() - 2]), ids(format, &r[r.len() - 1]));
    assert_eq!(first, second);
    assert_eq!(first.0, first.1);
    assert_eq!(first.0[0], "old-1", "what is long done keeps its name, and the start its cache");
    assert_ne!(first.0[1], "last-1");
    assert_eq!(r.last().unwrap().header(SESSION_HEADER), Some("fork"));
}
