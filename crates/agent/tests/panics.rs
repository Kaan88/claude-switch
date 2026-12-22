//! A panic in any piece of a chat's work ends that piece with an error, and leaves nothing running,
//! asking or waiting: the chat takes the next message. The panics are injected
//! (`claude_switch_agent::panics::inject`), in the main chat and in a subagent. Their words, which
//! stand for a key, reach neither the user, the model nor the file.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::event::Failure;
use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::panics::{INJECTED, inject};
use claude_switch_agent::subagents::ChildState;
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use serde_json::{Value, json};

const FAULT: &str = "internal fault in Switch";

struct Chat {
    s: Session,
    id: String,
    woke: mpsc::Receiver<()>,
    events: Vec<Event>,
    dir: PathBuf,
    model: Arc<FakeModel>,
}

fn calls(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens::default())
}

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

/// The model of these chats does what the newest message says: `read`, `task`, `task in the
/// background`, `slow`; it answers tool results, and everything else, with words.
fn model() -> FakeModel {
    FakeModel::start_dynamic(|request: &Recorded| {
        let body = request.json();
        let child = body["system"].to_string().contains("You are a subagent");
        let last = body["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or(Value::Null).to_string();
        if last.contains("tool_result") {
            return say(if child { "The subagent saw it." } else { "Seen." });
        }
        let read = |id| calls(&[Call(id, "Read", json!({"file_path": "note.txt"}))]);
        match () {
            () if child => read("child_read"),
            () if last.contains("do: read") => read("read"),
            () if last.contains("do: ask") => calls(&[Call("ask", "Write", json!({"file_path": "a", "content": "b"}))]),
            () if last.contains("do: command") => {
                let background = last.contains("in the background");
                let input = json!({"command": "echo written", "run_in_background": background});
                calls(&[Call("command", "Bash", input)])
            }
            () if last.contains("do: slow") => calls(&[Call("slow", "mcp__fake__slow", json!({"file": "go"}))]),
            () if last.contains("do: task") => {
                let background = last.contains("in the background");
                calls(&[Call(
                    "task",
                    "Task",
                    json!({"description": "t", "prompt": "work", "run_in_background": background}),
                )])
            }
            () => say("Words."),
        }
    })
}

fn chat(name: &str) -> Chat {
    chat_with(name, |_| {})
}

fn chat_with(name: &str, change: impl FnOnce(&mut Config)) -> Chat {
    let dir = std::env::temp_dir().join(format!("cs-panics-{name}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("note.txt"), "what the note says").unwrap();
    let model = Arc::new(model());
    let (s, id, woke) = open(name, &dir, &model, change);
    Chat { s, id, woke, events: Vec::new(), dir, model }
}

fn open(
    name: &str,
    dir: &std::path::Path,
    model: &FakeModel,
    change: impl FnOnce(&mut Config),
) -> (Session, String, mpsc::Receiver<()>) {
    let mut config = settings(dir, model);
    change(&mut config);
    let id = format!("panics-{name}");
    let (wake, woke) = waker();
    (Session::open_file(&id, config, &dir.join(format!("{id}.jsonl")), wake).unwrap(), id, woke)
}

fn settings(dir: &std::path::Path, model: &FakeModel) -> Config {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("synthetic-panic-key"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    config.gather_delay = Some(Duration::from_millis(30));
    config
}

fn waker() -> (claude_switch_agent::session::Wake, mpsc::Receiver<()>) {
    let (tx, woke) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (wake, woke)
}

impl Chat {
    fn until(&mut self, what: &str, done: impl Fn(&Chat) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.events.extend(self.s.drain());
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?}", self.events);
            let _ = self.woke.recv_timeout(Duration::from_millis(20));
        }
    }

    fn ends(&self) -> Vec<&End> {
        self.events.iter().filter_map(|e| if let Event::Idle(end) = e { Some(end) } else { None }).collect()
    }

    /// Sends `text` and gives how its turn ended.
    fn turn(&mut self, text: &str) -> End {
        let before = self.ends().len();
        self.s.send(text);
        self.until(text, |c| c.ends().len() > before && !c.s.is_running());
        self.ends().last().copied().unwrap().clone()
    }

    fn result(&self, id: &str) -> (String, bool) {
        let result = |e: &Event| match e {
            Event::ToolResult { id: of, output, is_error, .. } if of == id => Some((output.clone(), *is_error)),
            _ => None,
        };
        self.events.iter().rev().find_map(result).unwrap_or_else(|| panic!("no result of {id}: {:?}", self.events))
    }

    /// Nothing runs, asks or waits; Stop and a message work; every call the model is shown has a
    /// result; and the panic's words are nowhere.
    fn works_on(mut self) {
        assert!(!self.s.is_running() && !self.s.is_asking() && !self.s.has_active_children());
        self.s.stop();
        assert_eq!(self.turn("do: read"), End::Done, "{:?}", self.events);
        assert!(self.result("read").0.contains("what the note says"));
        let request = self.model.model_requests().last().unwrap().json()["messages"].to_string();
        assert_eq!(request.matches("\"tool_use\"").count(), request.matches("\"tool_result\"").count(), "{request}");
        self.s.close();
        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(10));
        let mut seen = format!("{:?}", self.events);
        for r in self.model.requests() {
            seen.push_str(&String::from_utf8_lossy(&r.body));
        }
        let mut folders = vec![self.dir.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry.path().is_dir() {
                    folders.push(entry.path());
                } else if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    seen.push_str(&text);
                }
            }
        }
        assert!(!seen.contains(INJECTED) && !seen.contains("sk-secret"), "the panic's words got out");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn failed(end: &End) -> bool {
    matches!(end, End::Failed { kind: Failure::Other, message } if message.contains(FAULT))
}

#[test]
fn a_tool_that_panics_gives_an_error_and_the_turn_goes_on() {
    // `tool`: on the turn's own task. `file tool`: on its blocking thread, holding the edits' lock.
    for point in ["tool", "file tool"] {
        let mut c = chat(&point.replace(' ', "-"));
        inject(&c.id, point);
        assert_eq!(c.turn("do: read"), End::Done);
        let (text, is_error) = c.result("read");
        assert!(is_error && text.contains(FAULT), "{text}");
        c.works_on();
    }
}

#[test]
fn a_turn_that_panics_ends_as_failed() {
    // `load`: between two steps, holding the conversation's lock. `end`: after the turn, holding
    // the session's state. `approval`: with a call that has no result yet.
    for point in ["load", "end", "approval"] {
        let mut c = chat(point);
        inject(&c.id, point);
        let end = c.turn("do: read");
        assert!(failed(&end), "{point}: {end:?}");
        if point == "approval" {
            assert!(c.result("read").1);
        }
        c.works_on();
    }
}

#[test]
fn a_message_that_waited_behind_a_turn_that_panics_is_sent_next() {
    let mut c = chat("queued");
    inject(&c.id, "approval");
    // Both are in before the first turn has its answer, or the second starts the next turn: it is
    // answered either way.
    c.s.send("do: read");
    c.s.send("and then this");
    c.until("both turns", |c| c.ends().len() >= 2 && !c.s.is_running());
    assert!(failed(c.ends()[0]), "{:?}", c.events);
    assert_eq!(*c.ends()[1], End::Done);
    let request = c.model.model_requests().last().unwrap().json()["messages"].to_string();
    assert!(request.contains("and then this"), "{request}");
    c.works_on();
}

/// The fault falls between the end of one turn and the start of the next, with the message that
/// waited taken from the queue and not in the conversation yet.
#[test]
fn a_message_between_two_turns_comes_back() {
    let mut c = chat("between");
    inject(&c.id, "next");
    c.s.send("hello");
    c.s.send("precious words");
    c.until("the end", |c| c.ends().iter().any(|end| failed(end)) && !c.s.is_running());
    let back = |e: &Event| matches!(e, Event::Unsent(all) if all.iter().any(|u| u.text == "precious words"));
    assert_eq!(c.events.iter().filter(|e| back(e)).count(), 1, "{:?}", c.events);
    let told = c.model.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("precious words"));
    assert!(!told, "it came back and was sent too");
    c.works_on();
}

#[test]
fn a_message_that_was_not_saved_comes_back() {
    let mut c = chat("enter");
    inject(&c.id, "enter");
    let end = c.turn("precious words");
    assert!(failed(&end), "{end:?}");
    let back = |e: &Event| matches!(e, Event::Unsent(all) if all.iter().any(|u| u.text == "precious words"));
    assert!(c.events.iter().any(back), "{:?}", c.events);
    c.works_on();
}

#[test]
fn news_of_background_work_that_panics_is_an_error_and_told_with_the_next_message() {
    let mut c = chat("wake");
    assert_eq!(c.turn("hello"), End::Done);
    inject(&c.id, "wake");
    c.s.fake_worker("w")();
    c.until("the wake's end", |c| c.ends().len() == 2);
    assert!(failed(c.ends()[1]), "{:?}", c.events);
    assert_eq!(c.turn("and?"), End::Done);
    assert!(c.model.model_requests().last().unwrap().json()["messages"].to_string().contains("REPORT_w"));
    c.works_on();
}

#[test]
fn cards_whose_timer_panics_do_not_wait_for_ever() {
    let mut c = chat_with("expire", |config| config.answer_within = Some(Duration::from_millis(100)));
    inject(&c.id, "expire");
    let end = c.turn("do: ask");
    assert!(failed(&end), "{end:?}");
    assert!(c.result("ask").1);
    assert!(!c.dir.join("a").exists());
    c.works_on();
}

#[test]
fn a_background_call_that_panics_ends_and_is_told() {
    let mut c = chat("call");
    c.s.close();
    let dir = c.dir.clone();
    let (s, id, woke) = open("call-b", &dir, &c.model, |config| {
        config.mcp_servers = vec![ServerSpec {
            name: "fake".into(),
            command: env!("CARGO_BIN_EXE_fake-mcp").into(),
            env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
            quiet: vec!["slow".into()],
            patience: Some(Duration::from_millis(200)),
            ..ServerSpec::default()
        }];
    });
    (c.s, c.id, c.woke, c.events) = (s, id, woke, Vec::new());
    assert_eq!(c.turn("do: slow"), End::Done);
    assert!(c.s.shells()[0].ended.is_none());
    inject(&c.id, "call");
    std::fs::write(dir.join("go"), "").unwrap();
    c.until("the end is told", |c| c.ends().len() == 2 && !c.s.is_running());
    assert!(c.s.shells()[0].ended.is_some());
    let told = c.model.model_requests().last().unwrap().json()["messages"].to_string();
    assert!(told.contains(FAULT), "{told}");
    c.works_on();
}

#[test]
fn side_requests_that_panic_answer_with_an_error() {
    let mut c = chat("side");
    assert_eq!(c.turn("hello"), End::Done);
    inject(&c.id, "side");
    assert!(c.s.side_question("what?".into()).run().unwrap_err().contains(FAULT));
    c.s.side_question("what?".into()).run().unwrap();

    inject(&c.id, "review");
    let review = c.s.begin_review().unwrap().unwrap();
    assert!(review.complete(&c.s.reviewer(), "system", "\"prompt\"").unwrap_err().contains(FAULT));
    drop(review);
    let review = c.s.begin_review().unwrap().expect("the one before is over");
    review.complete(&c.s.reviewer(), "system", "\"prompt\"").unwrap();
    drop(review);

    // Like a title request that fails: the chat stays without a title.
    let asked = c.model.requests().len();
    inject(&c.id, "title");
    c.s.name_itself();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(c.model.requests().len(), asked);
    c.works_on();
}

#[test]
fn a_compaction_that_panics_is_tried_again_and_then_fails_the_turn() {
    use claude_switch_agent::compaction::Policy;
    use claude_switch_core::compact::HardPoint;
    use std::sync::atomic::{AtomicUsize, Ordering};
    for panics in [1, 2] {
        let tries = Arc::new(AtomicUsize::new(0));
        let mut c = chat(&format!("compaction-{panics}"));
        let full = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("read", "Read", json!({"file_path": "note.txt"}))],
                Tokens { input: 260_000, ..Default::default() },
            ),
            say("After it."),
            say("More."),
            say("More."),
        ]);
        c.s.close();
        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(10));
        let writer = tries.clone();
        let (s, _, woke) = open(&format!("compaction-{panics}-b"), &c.dir, &full, |config| {
            config.context_window = Some(272_000);
            config.compaction = Some(Policy::new(
                HardPoint::Claude,
                Arc::new(move |_, _, _| {
                    assert!(writer.fetch_add(1, Ordering::SeqCst) >= panics, "{INJECTED}");
                    Ok("checkpoint".into())
                }),
            ));
        });
        (c.s, c.woke, c.events) = (s, woke, Vec::new());
        let end = c.turn("work");
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        match panics {
            1 => assert_eq!(end, End::Done),
            _ => assert!(matches!(&end, End::Failed { message, .. } if !message.contains("sk-secret")), "{end:?}"),
        }
        assert!(!c.s.is_running());
        let _ = std::fs::remove_dir_all(&c.dir);
    }
}

#[test]
fn a_close_that_panics_still_lets_go_of_the_file() {
    let mut c = chat("close");
    assert_eq!(c.turn("hello"), End::Done);
    inject(&c.id, "close");
    c.s.close();
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(10));
    let (s, id, woke) = open("close", &c.dir, &c.model, |_| {});
    s.writer_status().unwrap();
    (c.s, c.id, c.woke) = (s, id, woke);
    c.works_on();
}

/// Each level again in a subagent, waited for and in the background: the parent hears of it, and
/// goes on.
#[test]
fn a_subagent_that_panics_ends_and_its_parent_is_told() {
    // `child` is the task that runs the subagent, the others are its session's own.
    for (point, task) in ["child", "enter", "load", "approval", "end", "tool", "file tool"]
        .into_iter()
        .flat_map(|p| [(p, "do: task"), (p, "do: task in the background")])
    {
        let background = task.ends_with("background");
        let what = format!("{point}, background: {background}");
        let mut c = chat(&format!("sub-{}-{background}", point.replace(' ', "-")));
        inject(&format!("{}-agent-*", c.id), point);
        assert_eq!(c.turn(task), End::Done, "{what}");
        // A tool's panic is only that call's: the subagent reads the error and answers.
        let survives = point.contains("tool");
        let words = if survives { "The subagent saw it." } else { FAULT };
        let told = |c: &Chat| {
            c.model.model_requests().iter().any(|r| {
                let body = r.json();
                !body["system"].to_string().contains("You are a subagent")
                    && body["messages"].to_string().contains(words)
            })
        };
        c.until(&what, |c| told(c) && !c.s.is_running());
        let children = c.s.children();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].state, if survives { ChildState::Done } else { ChildState::Failed }, "{what}");
        assert!(!c.s.child(&children[0].id).is_some_and(|child| child.is_running()), "{what}");
        c.works_on();
    }
}

/// Stop while the panic is on its way leaves nothing behind either.
#[test]
fn stop_and_an_answer_after_a_panic_find_nothing_stale() {
    let mut c = chat("ask");
    c.s.send("do: ask");
    c.until("the card", |c| c.s.is_asking());
    inject(&c.id, "tool");
    c.s.answer("ask", Answer::Once);
    c.until("the end", |c| !c.ends().is_empty() && !c.s.is_running());
    assert!(c.result("ask").1);
    assert!(!c.dir.join("a").exists());
    c.works_on();
}

/// The threads that wait for a command and save what it writes: the command's end is told in every
/// case, to a turn that waits for it and as news of one in the background.
#[test]
fn a_command_whose_threads_panic_ends_and_is_told() {
    for (point, task) in
        ["command end", "collect"].into_iter().flat_map(|p| [(p, "do: command"), (p, "do: command in the background")])
    {
        let background = task.ends_with("background");
        let what = format!("{point}, background: {background}");
        let mut c = chat(&format!("{}-{background}", point.replace(' ', "-")));
        inject(&c.id, point);
        c.s.send(task);
        c.until(&what, |c| c.s.is_asking());
        c.s.answer("command", Answer::Once);
        let told = |c: &Chat| {
            let words = if point == "collect" { "exit code 0" } else { FAULT };
            match background {
                false => c.ends().len() == 1 && (point == "collect" || c.result("command").0.contains(words)),
                true => c.model.model_requests().iter().any(|r| r.json()["messages"].to_string().contains(words)),
            }
        };
        c.until(&what, |c| told(c) && !c.s.is_running());
        assert!(c.s.shells().iter().all(|shell| shell.ended.is_some()), "{what}");
        c.works_on();
    }
}

#[test]
fn a_background_result_whose_telling_panics_is_told_as_failed() {
    let mut c = chat("telling");
    assert_eq!(c.turn("hello"), End::Done);
    inject(&c.id, "call end");
    c.s.fake_worker("w")();
    c.until("the end is told", |c| c.ends().len() == 2 && !c.s.is_running());
    assert!(c.s.shells()[0].ended.is_some());
    assert!(c.model.model_requests().last().unwrap().json()["messages"].to_string().contains(FAULT));
    c.works_on();
}

/// The subagent itself is done; what panics is the way of its answer to the parent.
#[test]
fn a_subagents_answer_that_panics_on_its_way_ends_the_parents_wait() {
    for (point, task) in
        [("mask", "do: task"), ("mask", "do: task in the background"), ("answered", "do: task in the background")]
    {
        let mut c = chat(&format!("way-{point}-{}", task.len()));
        // The ledger of background work is the parent's.
        let id = if point == "mask" { format!("{}-agent-*", c.id) } else { c.id.clone() };
        inject(&id, point);
        c.s.send(task);
        let told = |c: &Chat| c.model.model_requests().iter().any(|r| r.json()["messages"].to_string().contains(FAULT));
        c.until(&format!("{point}: {task}"), |c| told(c) && !c.ends().is_empty() && !c.s.is_running());
        c.works_on();
    }
}

/// The approvals are what a rule change on the window's thread takes too.
#[test]
fn a_mode_change_after_a_panic_with_the_approvals_held_goes_through() {
    let mut c = chat("approvals");
    inject(&c.id, "approvals held");
    let end = c.turn("do: command");
    assert!(failed(&end), "{end:?}");
    c.s.rules().write().unwrap().auto = true;
    c.s.rules().write().unwrap().auto = false;
    c.works_on();
}

#[test]
fn a_model_switch_and_a_handover_work_after_a_turn_that_panicked() {
    let mut c = chat("switch");
    inject(&c.id, "approvals held");
    assert!(failed(&c.turn("do: command")));
    let (wake, woke) = waker();
    let mut config = settings(&c.dir, &c.model);
    config.model = "other".into();
    let next = c.s.reopen_file(config, wake, None).unwrap();
    (c.s, c.woke, c.events) = (next, woke, Vec::new());
    assert_eq!(c.turn("hello"), End::Done);

    inject(&c.id, "end");
    assert!(failed(&c.turn("do: read")));
    let (next, id, woke) = open("switch-to", &c.dir, &c.model, |_| {});
    c.s.handover_to(c.s.version(), &next).unwrap();
    (c.s, c.id, c.woke, c.events) = (next, id, woke, Vec::new());
    c.works_on();
}

/// Run again as a process of its own, as below: the chat says where the fault was, from the crate
/// on and without the words.
#[test]
fn the_chat_says_where_a_fault_was() {
    if std::env::var_os("CS_PANIC_PLACE").is_some() {
        claude_switch_agent::panics::hide_words();
        for (point, call) in [("approval", false), ("tool", true), ("file tool", true)] {
            let mut c = chat(&format!("place-{}", point.replace(' ', "-")));
            inject(&c.id, point);
            let end = c.turn("do: read");
            let said = if call { c.result("read").0 } else { format!("{end:?}") };
            assert!(said.contains(FAULT) && said.contains("(Fault at agent/src/panics.rs:"), "{point}: {said}");
            c.works_on();
        }
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_chat_says_where_a_fault_was", "--nocapture"])
        .env("CS_PANIC_PLACE", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Run again as a process of its own, whose stderr is read: the hook is the process's.
#[test]
fn a_panic_says_where_it_was_and_not_what_it_says() {
    if std::env::var_os("CS_PANIC_HOOK").is_some() {
        claude_switch_agent::panics::hide_words();
        let _ = std::thread::Builder::new().name("worker".into()).spawn(|| panic!("{INJECTED}")).unwrap().join();
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_panic_says_where_it_was_and_not_what_it_says", "--nocapture"])
        .env("CS_PANIC_HOOK", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && said.contains("thread 'worker' panicked at ") && said.contains("panics.rs:"),
        "{said}"
    );
    assert!(!said.contains("sk-secret"), "{said}");
}
