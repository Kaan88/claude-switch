//! Waking the agent when background work ends: a command, a long call of an MCP server and the
//! jobs of claude-workers' bridge, while a turn runs, while the session is idle, and when nothing
//! may start by itself.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use serde_json::{Value, json};

/// Longer than endings are gathered: what did not start a turn by then does not.
const CALM: Duration = Duration::from_millis(1500);

struct Tab {
    s: Session,
    woke: mpsc::Receiver<()>,
    events: Vec<Event>,
    dir: PathBuf,
    /// Asks of these tools are left waiting.
    hold: &'static str,
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-agent-wake-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(model: &FakeModel, dir: &Path) -> Tab {
    open_with(model, dir, |_| {})
}

/// The session in `dir`, kept in a file there.
fn open_with(model: &FakeModel, dir: &Path, change: impl FnOnce(&mut Config)) -> Tab {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("synthetic-wake-key"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    change(&mut config);
    let s = Session::open_file("s", config, &dir.join("s.jsonl"), wake).unwrap();
    Tab { s, woke: rx, events: Vec::new(), dir: dir.to_path_buf(), hold: "AskUserQuestion" }
}

impl Tab {
    /// Takes the new events, allowing what asks.
    fn pump(&mut self) {
        for e in self.s.drain() {
            if let Event::Ask { id, name, .. } = &e
                && name != self.hold
            {
                self.s.answer(id, Answer::Once);
            }
            self.events.push(e);
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Tab) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?}", self.events);
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
        }
    }

    /// How the last turn ended: what comes after its `Idle` (shells ending) is not a turn.
    fn last_end(&self) -> Option<&End> {
        self.events.iter().rev().find_map(|e| match e {
            Event::Idle(end) => Some(end),
            _ => None,
        })
    }

    fn idles(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, Event::Idle(_))).count()
    }

    fn wakes(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, Event::Woke)).count()
    }

    /// Waits for the end of turn number `n`, with nothing running after it.
    fn turns(&mut self, n: usize) {
        self.until(&format!("turn {n}"), |t| t.idles() >= n && !t.s.is_running());
        assert_eq!(self.idles(), n, "{:?}", self.events);
    }

    fn ended(&mut self, n: usize) {
        self.until("endings", |t| t.s.shells().iter().filter(|s| s.ended.is_some()).count() >= n);
    }

    fn calm(&mut self) {
        let until = Instant::now() + CALM;
        while Instant::now() < until {
            self.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn go(&self, name: &str) {
        std::fs::write(self.dir.join(name), "go").unwrap();
    }

    fn background(&self) -> Vec<String> {
        let background = |k| if let ShownKind::Background(t) = k { Some(t) } else { None };
        self.s.shown().into_iter().filter_map(|s| background(s.kind)).collect()
    }
}

/// Says `text` once the file `name` is there, and ends with `code`.
fn after(name: &str, text: &str, code: i32) -> String {
    if cfg!(windows) {
        format!("while (!(Test-Path '{name}')) {{ Start-Sleep -Milliseconds 50 }}; Write-Output '{text}'; exit {code}")
    } else {
        format!("while [ ! -e '{name}' ]; do sleep 0.05; done; echo '{text}'; exit {code}")
    }
}

fn start<'a>(id: &'a str, command: &str) -> Call<'a> {
    Call(id, "Bash", json!({"command": command, "run_in_background": true, "description": format!("work {id}")}))
}

/// The session in `dir` under `key`, kept in `name`.jsonl there.
fn keyed(model: &FakeModel, dir: &Path, name: &str, key: &str) -> Tab {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(key), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    let s = Session::open_file(name, config, &dir.join(format!("{name}.jsonl")), wake).unwrap();
    Tab { s, woke: rx, events: Vec::new(), dir: dir.to_path_buf(), hold: "AskUserQuestion" }
}

fn turn(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens::default())
}

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

/// The messages of request `n` (from 0), as text.
fn sent(model: &FakeModel, n: usize) -> String {
    model.model_requests()[n].json()["messages"].to_string()
}

/// What request `n` tells of background work: only those messages, since the commands themselves
/// hold the words they will write.
fn news(model: &FakeModel, n: usize) -> String {
    let body = model.model_requests()[n].json();
    let texts = body["messages"].as_array().unwrap().iter().flat_map(|m| m["content"].as_array().unwrap());
    texts.filter_map(|c| c["text"].as_str()).filter(|t| t.contains("<task-notification>")).collect()
}

#[test]
fn a_background_ending_shows_both_ends_and_the_retained_path() {
    let command = if cfg!(windows) {
        "while (!(Test-Path 'go')) { Start-Sleep -Milliseconds 50 }; 1..6000 | ForEach-Object { \"line $_\" }"
    } else {
        "while [ ! -e go ]; do sleep 0.05; done; seq 1 6000 | sed 's/^/line /'"
    };
    let model = FakeModel::start(vec![turn(&[start("log", command)]), say("It runs."), say("It ended.")]);
    let mut t = open(&model, &folder("long-background"));
    t.s.send("Run the command");
    t.turns(1);
    t.go("go");
    t.turns(2);
    let report = news(&model, 2);
    assert!(report.contains("line 1") && report.contains("line 6000") && !report.contains("line 3000"));
    assert!(report.contains("full command output saved to"));
}

#[test]
fn the_end_of_a_command_starts_a_turn_in_an_idle_session() {
    let model =
        FakeModel::start(vec![turn(&[start("b1", &after("a", "built it", 3))]), say("It runs."), say("It failed.")]);
    let mut t = open(&model, &folder("idle"));
    t.s.send("build");
    t.turns(1);
    assert!(sent(&model, 1).contains("You will be told when it ends"), "{}", sent(&model, 1));
    t.go("a");
    t.turns(2);
    assert_eq!((t.wakes(), model.model_requests().len()), (1, 3));
    let news = news(&model, 2);
    for part in ["<task-id>bash_1</task-id>", "work b1", "exit code 3", "built it", "not a message from the user"] {
        assert!(news.contains(part), "{part}: {news}");
    }
    let shown = t.background();
    assert!(shown.len() == 1 && shown[0].contains("exit code 3") && shown[0].contains("\nbuilt it"), "{shown:?}");
    let prompts = t.s.shown().iter().filter(|s| matches!(s.kind, ShownKind::Prompt(_))).count();
    assert_eq!(prompts, 1, "no message in the user's name");
    // Switch's readers take it for what it is.
    let file = std::fs::read_to_string(t.dir.join("s.jsonl")).unwrap();
    let records: Vec<Value> = file.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(records.iter().filter(|r| r["origin"]["kind"] == "task-notification").count(), 1);
}

/// A wake is the program's telling, not a submission of the user's: its id is recorded as none,
/// so the window is never told it was sent, and the file opened again does not count it.
#[test]
fn a_wake_is_not_a_submission_of_the_users() {
    let model = FakeModel::start(vec![turn(&[start("b1", &after("a", "built", 0))]), say("It runs."), say("Told.")]);
    let dir = folder("no-submission");
    let mut t = open(&model, &dir);
    let user = t.s.send("build");
    t.turns(1);
    assert!(t.s.has_submission(&user), "the user's message is recorded once saved");
    t.go("a");
    t.turns(2);
    let notices: Vec<_> =
        t.s.conversation()
            .messages()
            .iter()
            .filter(|m| m.role == rmcp::model::Role::User && m.as_concat_text().contains("<task-notification>"))
            .cloned()
            .collect();
    assert_eq!(notices.len(), 1, "one telling of the end");
    let id = notices[0].id.clone().expect("the notice has an id");
    assert_ne!(id, user);
    assert!(!t.s.has_submission(&id), "a wake is not a submission");
    drop(t);
    let (history, _) =
        claude_switch_agent::history::History::open(&dir.join("s.jsonl"), "s", &dir, "sonnet", Default::default())
            .unwrap();
    assert!(history.has_submission(&user) && !history.has_submission(&id), "as the file tells it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handover's first message is not the user's for a result Stop left waiting: its turn starts
/// without it, and the user's next message brings it.
#[test]
fn a_handovers_first_message_leaves_what_stop_left_waiting() {
    let (gate, gated) = mpsc::channel();
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        Reply::Gate(gated, Box::new(say("never read"))),
        say("A new session."),
        say("I see."),
    ]);
    let mut t = open(&model, &folder("handover-stop"));
    t.s.send("build");
    t.until("the second call", |_| model.model_requests().len() == 2);
    t.s.stop();
    t.turns(1);
    t.go("a");
    t.ended(1);
    t.calm();
    let _ = gate.send(());
    assert_eq!(model.model_requests().len(), 2);
    let handover = t.s.send_handover("The new session's words".into());
    t.turns(2);
    assert!(!news(&model, 2).contains("built it"), "not with a handover's message: {}", sent(&model, 2));
    assert!(sent(&model, 2).contains("The new session's words"));
    assert!(t.s.has_submission(&handover), "recorded as sent, as any message of the file");
    t.s.send("and now?");
    t.turns(3);
    assert!(news(&model, 3).contains("built it"), "with the user's own message");
}

/// The key is replaced while background work runs, and the work ends with the old key in its
/// output; then the session hands over to one on the new key. Nothing of the destination, its
/// file, what it tells the model or what the model reads back, has the old key: what the source
/// keeps out is kept out in the destination before anything moves, and what moves is read masked.
#[test]
fn a_handover_keeps_the_sources_keys_out_of_the_destination() {
    const OLD: &str = "sk-fixture-old-key-000001";
    const NEW: &str = "sk-fixture-new-key-000002";
    // More than a notice carries, so the rest is read back with BashOutput.
    let wrote = format!("built with {OLD} {}", "x".repeat(5000));
    let read = Call("read", "BashOutput", json!({"bash_id": "bash_1"}));
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", &wrote, 0))]),
        say("Running."),
        turn(&[read]),
        say("Told."),
    ]);
    let dir = folder("handover-keys");
    let mut a = keyed(&model, &dir, "source", OLD);
    a.s.send("build");
    a.turns(1);
    a.go("a");
    a.until("the work ended", |t| t.s.shells().first().is_some_and(|s| s.ended.is_some()));
    a.s.settle().unwrap();
    assert_eq!(a.s.shells().len(), 1);

    // The key is replaced meanwhile: the destination is a session on the new one.
    let mut b = keyed(&model, &dir, "next", NEW);
    let basis = a.s.prepare_history_read().unwrap();
    a.s.handover_to(basis, &b.s).unwrap();
    drop(a);
    b.s.send("What came of it?");
    b.turns(1);
    // Told of the end: the end of the output, which has no key in it.
    let told = sent(&model, 2);
    assert!(told.contains("task-notification") && told.contains("Only the end of its output is here"), "{told}");
    assert!(!told.contains(OLD), "the old key is the model's in the destination: {told}");
    // The rest, read back with BashOutput: masked, as long as the key.
    let read = sent(&model, 3);
    assert!(read.contains(&format!("built with {}", "*".repeat(OLD.len()))), "masked as it is read: {read}");
    assert!(!read.contains(OLD), "the old key is the model's in what it reads: {read}");
    assert_eq!(b.s.shells().len(), 1, "the ended work is the destination's to read");
    for name in ["source.jsonl", "next.jsonl"] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        for key in [OLD, NEW] {
            assert!(!text.contains(key), "{name} holds a key");
        }
        assert!(text.contains(&format!("built with {}", "*".repeat(OLD.len()))), "{name} keeps the masked output");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fork takes over the conversation as it was, not the live ledger: the command the original
/// started is not restored as lost in the fork, nor told of there, also once the fork is opened
/// again. The original's work and news are untouched: it still runs there, and its end is told
/// there.
#[test]
fn a_fork_does_not_inherit_the_live_ledger() {
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        say("Running."),
        say("More."),
        say("In the fork."),
        say("In the fork again."),
        say("It ended."),
    ]);
    let dir = folder("fork-ledger");
    let mut t = open(&model, &dir);
    t.s.send("build");
    t.turns(1);
    assert_eq!(t.s.shells().len(), 1, "the command runs in the original");
    let second = t.s.send("more");
    t.turns(2);
    // From the second prompt, as the window forks: the journal up to it.
    let fork = dir.join("fork.jsonl");
    claude_switch_agent::history::History::fork_before(&dir.join("s.jsonl"), &fork, "fork", &second).unwrap();
    for said in ["In the fork.", "In the fork again."] {
        let mut fork = keyed(&model, &dir, "fork", "k");
        assert!(fork.s.shells().is_empty(), "no work of the original is the fork's");
        fork.s.send(said);
        fork.turns(1);
        let fork_told = fork.s.conversation();
        assert!(
            !fork_told.messages().iter().any(|m| m.as_concat_text().contains("task-notification")),
            "the fork is told of work it never started"
        );
    }
    assert_eq!(t.s.shells()[0].ended, None, "still running in the original");
    t.go("a");
    t.turns(3);
    assert!(news(&model, 5).contains("built it"), "the original hears of the end");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_running_turn_hears_of_it_after_the_current_tool() {
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        turn(&[Call("f1", "Bash", json!({"command": after("b", "looked", 0)}))]),
        say("Both done."),
    ]);
    let mut t = open(&model, &folder("running"));
    t.s.send("build and look");
    t.until("the second command", |_| model.model_requests().len() == 2);
    t.go("a");
    t.ended(1);
    t.go("b");
    t.turns(1);
    t.calm();
    assert_eq!((t.idles(), t.wakes(), model.model_requests().len()), (1, 0, 3), "{:?}", t.events);
    let news = news(&model, 2);
    assert!(news.starts_with("<system-reminder>\n<task-notification>") && news.contains("built it"), "{news}");
    let last = sent(&model, 2);
    assert!(last.find("looked\\r\\n").or(last.find("looked\\n")).unwrap() < last.find("<task-notification>").unwrap());
}

#[test]
fn several_endings_at_once_make_one_message() {
    let calls = [start("b1", &after("a", "one", 0)), start("b2", &after("a", "two", 0))];
    let model = FakeModel::start(vec![turn(&calls), say("Both run."), say("Both done.")]);
    let mut t = open(&model, &folder("several"));
    t.s.send("build");
    t.turns(1);
    t.go("a");
    t.turns(2);
    t.calm();
    assert_eq!((t.wakes(), model.model_requests().len()), (1, 3));
    let news = news(&model, 2);
    assert!(news.contains("<task-id>bash_1<") && news.contains("<task-id>bash_2<"), "{news}");
    assert_eq!(t.background().len(), 2);
}

#[test]
fn a_command_at_its_time_limit_moves_to_the_background_and_its_end_is_told() {
    let call = Call("f1", "Bash", json!({"command": after("a", "late", 0), "timeout": 1000}));
    let model = FakeModel::start(vec![turn(&[call]), say("It goes on."), say("Now it is done.")]);
    let mut t = open(&model, &folder("limit"));
    t.s.send("build");
    t.turns(1);
    let moved = sent(&model, 1);
    assert!(
        moved.contains("was moved to the background with ID: bash_1") && moved.contains("(no output yet)"),
        "{moved}"
    );
    assert_eq!(t.s.shells()[0].ended, None, "it was not ended");
    t.go("a");
    t.turns(2);
    assert!(news(&model, 2).contains("late"));
    assert_eq!(t.s.shells()[0].ended.as_ref().unwrap().0, Ending::Exit(0));
}

#[test]
fn what_the_model_ended_or_read_itself_starts_nothing() {
    let (gate, gated) = mpsc::channel();
    let own = turn(&[
        Call("k1", "KillShell", json!({"shell_id": "bash_1"})),
        Call("o1", "BashOutput", json!({"bash_id": "bash_2"})),
    ]);
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("never", "x", 0)), start("b2", &after("a", "two", 0))]),
        Reply::Gate(gated, Box::new(own)),
        say("Done."),
    ]);
    let dir = folder("own");
    let mut t = open(&model, &dir);
    t.s.send("build");
    t.until("the second call", |_| model.model_requests().len() == 2);
    t.go("a");
    t.ended(1);
    gate.send(()).unwrap();
    t.turns(1);
    t.ended(2);
    t.calm();
    assert_eq!((t.wakes(), model.model_requests().len()), (0, 3));
    let last = sent(&model, 2);
    assert!(last.contains("finished, exit code 0") && !last.contains("<task-notification>"), "{last}");
    drop(t);
    let restored = open(&model, &dir);
    let shells = restored.s.shells();
    assert_eq!(shells.len(), 2);
    assert!(matches!(shells[0].ended, Some((Ending::Killed, _))));
    assert!(matches!(shells[1].ended, Some((Ending::Exit(0), _))));
    restored.s.settle().unwrap();
    assert!(restored.background().is_empty());
}

#[test]
fn after_stop_the_news_waits_for_the_next_message() {
    let (gate, gated) = mpsc::channel();
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        Reply::Gate(gated, Box::new(say("never read"))),
        say("I see."),
    ]);
    let mut t = open(&model, &folder("stop"));
    t.s.send("build");
    t.until("the second call", |_| model.model_requests().len() == 2);
    t.s.stop();
    t.turns(1);
    t.go("a");
    t.ended(1);
    t.calm();
    let _ = gate.send(());
    assert_eq!((t.wakes(), model.model_requests().len()), (0, 2));
    assert!(!t.events.iter().any(|e| matches!(e, Event::Unsent(_))), "nothing of it comes back as the user's text");
    t.s.send("and now?");
    t.turns(2);
    assert!(news(&model, 2).contains("built it"));
    let last = sent(&model, 2);
    assert!(last.find("<task-notification>").unwrap() < last.find("and now?").unwrap(), "{last}");
}

#[test]
fn a_waiting_question_is_answered_before_the_news_comes() {
    let question = json!({"questions": [{"question": "Which?", "header": "Pick", "multiSelect": false,
        "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b"}]}]});
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        turn(&[Call("q1", "AskUserQuestion", question)]),
        say("A it is."),
        say("And built."),
    ]);
    let mut t = open(&model, &folder("question"));
    t.s.send("build");
    t.until("the question", |t| t.s.is_asking() && model.model_requests().len() == 2);
    t.go("a");
    t.ended(1);
    t.calm();
    assert!(t.s.is_asking() && t.wakes() == 0 && model.model_requests().len() == 2);
    t.s.answer("q1", Answer::Reply("A".into()));
    t.turns(2);
    assert!(!sent(&model, 2).contains("<task-notification>"), "not beside the user's answer");
    assert!(news(&model, 3).contains("built it") && t.wakes() == 1);
}

#[test]
fn after_a_failed_call_no_turn_starts_by_itself() {
    for status in [401, 402] {
        let model = FakeModel::start(vec![
            turn(&[start("b1", &after("a", "built it", 0)), start("b2", &after("b", "and this", 0))]),
            say("They run."),
            fake::error(true, status, "some_error", "no more"),
            say("Back."),
        ]);
        let mut t = open(&model, &folder(&format!("error-{status}")));
        t.s.send("build");
        t.turns(1);
        // The turn that the first ending starts fails; the second ending starts none.
        t.go("a");
        t.turns(2);
        assert!(matches!(t.events.last(), Some(Event::Idle(End::Failed { .. }))), "{:?}", t.events);
        t.go("b");
        t.ended(2);
        t.calm();
        assert_eq!((t.wakes(), model.model_requests().len()), (1, 3), "{status}");
        t.s.send("go on");
        t.turns(3);
        let news = news(&model, 3);
        assert!(news.contains("built it") && news.contains("and this"), "{news}");
    }
}

#[test]
fn a_staged_undo_is_not_made_final_by_news() {
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        say("It runs."),
        say("Hello."),
        say("It is built."),
    ]);
    let mut t = open(&model, &folder("undo"));
    t.s.send("build");
    t.turns(1);
    t.s.send("hi");
    t.turns(2);
    let shown = t.s.shown();
    let hi = shown.iter().rfind(|s| matches!(&s.kind, ShownKind::Prompt(p) if p == "hi")).unwrap();
    t.s.stage_undo(hi.message_id.as_ref().unwrap(), false).unwrap();
    t.go("a");
    t.ended(1);
    t.calm();
    assert!(t.wakes() == 0 && t.s.staged().is_some());
    t.s.redo(false).unwrap();
    t.turns(3);
    assert!(news(&model, 3).contains("built it") && sent(&model, 3).contains("\"hi\""));
}

#[test]
fn a_session_reopened_after_its_command_died_is_told_and_waits_for_nothing() {
    let dir = folder("reopened");
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("never", "x", 0)), start("b2", &after("a", "built it", 0))]),
        say("They run."),
        say("It is built."),
        say("Then I look myself."),
        turn(&[start("b3", &after("b", "again", 0))]),
        say("It runs."),
    ]);
    let mut t = open(&model, &dir);
    t.s.send("build");
    t.turns(1);
    t.go("a");
    t.turns(2);
    drop(t);
    let mut t = open(&model, &dir);
    t.calm();
    assert_eq!((t.wakes(), model.model_requests().len()), (0, 3), "opening a session starts nothing");
    t.s.send("well?");
    t.turns(1);
    let news = news(&model, 3);
    assert!(news.contains("work b1\" was interrupted or its ending could not be recovered"), "{news}");
    assert!(!news.contains("work b2\" ended when"), "its end was told before: {news}");
    // Told once, and the new command has an ID of its own.
    t.s.send("again");
    t.turns(2);
    assert_eq!(sent(&model, 5).matches("was interrupted or its ending could not be recovered").count(), 1);
    assert_eq!(t.s.shells().last().unwrap().id, "bash_3");
}

/// The bridge as the window sets it up, with its jobs in `dir`.
fn bridge(dir: &Path) -> ServerSpec {
    ServerSpec {
        name: "cliworkers".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
        quiet: ["run", "result", "cancel", "list", "slow"].map(String::from).into(),
        patience: Some(Duration::from_millis(300)),
        jobs: true,
        ..ServerSpec::default()
    }
}

fn job<'a>(id: &'a str, label: &str) -> Call<'a> {
    Call(id, "mcp__cliworkers__run", json!({"label": label, "prompt": "Do it."}))
}

#[test]
fn a_failed_wait_does_not_answer_a_later_result_request() {
    for wait in [0, 30] {
        let dir = folder(&format!("retry-wait-{wait}"));
        std::fs::write(dir.join("fail-first"), "").unwrap();
        std::fs::write(dir.join("job_1-build.done"), "RETRY_REPORT").unwrap();
        let (tx, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            turn(&[job("r1", "build")]),
            Reply::Gate(
                gate,
                Box::new(turn(&[Call(
                    "read",
                    "mcp__cliworkers__result",
                    json!({"job":"job_1-build","wait_seconds":wait}),
                )])),
            ),
            say("Done."),
        ]);
        let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
        t.s.send("build");
        t.ended(1);
        tx.send(()).unwrap();
        t.turns(1);
        assert_eq!(sent(&model, 2).matches("RETRY_REPORT").count(), 1);
    }
}

#[test]
fn zero_wait_while_a_job_runs_does_not_start_another_bridge_call() {
    let dir = folder("jobs-zero");
    let model = FakeModel::start(vec![
        turn(&[job("r1", "build")]),
        turn(&[Call("look", "mcp__cliworkers__result", json!({"job":"job_1-build","wait_seconds":0}))]),
        say("It runs."),
        say("Done."),
    ]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("start");
    t.turns(1);
    assert_eq!(t.s.shells().len(), 1);
    assert!(sent(&model, 2).contains("already waits for this (call_1)"));
    std::fs::write(dir.join("job_1-build.done"), "REPORT_END").unwrap();
    t.turns(2);
    assert_eq!(sent(&model, 3).matches("REPORT_END").count(), 1);
}

#[test]
fn workers_jobs_outlast_the_turn_and_each_answer_comes_back() {
    let dir = folder("jobs");
    let model = FakeModel::start(vec![
        turn(&[job("r1", "build"), job("r2", "review"), job("r3", "spare")]),
        say("Three jobs run."),
        // While they run the user talks, and the agent lists, waits for two itself and cancels one.
        turn(&[
            Call("l1", "mcp__cliworkers__list", json!({})),
            Call("w1", "mcp__cliworkers__result", json!({"jobs": ["job_1-build", "job_2-review"]})),
            Call("c1", "mcp__cliworkers__cancel", json!({"job": "job_3-spare"})),
        ]),
        say("Two are left."),
        say("The build is done."),
        say("The review too."),
    ]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("start them");
    t.turns(1);
    let started = sent(&model, 1);
    assert!(started.contains("started job_1-build") && started.contains("with ID: call_1. You will be told"));
    // Well past the time a call may hold the turn.
    t.calm();
    assert_eq!((t.idles(), t.wakes()), (1, 0));
    t.s.send("how is it going?");
    t.turns(2);
    let looked = sent(&model, 3);
    assert!(looked.contains("3 jobs run") && looked.contains("already waits for this (call_1, call_2)"), "{looked}");
    t.calm();
    assert_eq!(t.wakes(), 0, "the agent cancelled the third itself");
    std::fs::write(dir.join("job_1-build.done"), "All tests pass.").unwrap();
    t.turns(3);
    assert!(news(&model, 4).contains("All tests pass.") && !news(&model, 4).contains("Two findings."));
    std::fs::write(dir.join("job_2-review.done"), "Two findings.").unwrap();
    t.turns(4);
    assert!(news(&model, 5).contains("Two findings."));
    assert_eq!(t.wakes(), 2);
}

#[test]
fn a_job_running_when_the_session_closed_can_be_found_again() {
    let dir = folder("jobs-reopened");
    let model = FakeModel::start(vec![
        turn(&[job("r1", "build")]),
        say("It runs."),
        turn(&[Call("w1", "mcp__cliworkers__result", json!({"job": "job_1-build"}))]),
        say("There it is."),
    ]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("start it");
    t.turns(1);
    drop(t);
    std::fs::write(dir.join("job_1-build.done"), "All tests pass.").unwrap();
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("well?");
    t.turns(1);
    let news = news(&model, 2);
    assert!(
        news.contains("cliworkers result job_1-build\" was interrupted or its ending could not be recovered"),
        "{news}"
    );
    assert!(news.contains("keeps its answer under its job ID"), "{news}");
    assert!(sent(&model, 3).contains("All tests pass."));
}

#[test]
fn a_long_call_of_any_server_moves_to_the_background_and_is_made_once() {
    let dir = folder("slow");
    let slow = |id| Call(id, "mcp__cliworkers__slow", json!({"file": "a"}));
    let model =
        FakeModel::start(vec![turn(&[slow("s1")]), turn(&[slow("s2")]), say("Later then."), say("There it is.")]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![ServerSpec { jobs: false, ..bridge(&dir) }]);
    t.s.send("call it");
    t.turns(1);
    assert!(sent(&model, 1).contains("the call was moved to the background with ID: call_1"));
    assert!(sent(&model, 2).contains("already waits for this (call_1)"));
    assert_eq!(t.s.shells().len(), 1);
    t.go("a");
    t.turns(2);
    assert!(sent(&model, 3).contains("slow answer"), "{}", sent(&model, 3));
}

#[test]
fn a_session_that_is_not_woken_ends_a_command_at_its_limit_as_before() {
    let call = Call("f1", "Bash", json!({"command": after("a", "late", 0), "timeout": 1000}));
    let model = FakeModel::start(vec![turn(&[call]), say("Too slow.")]);
    let mut t = open_with(&model, &folder("off"), |c| c.wake = false);
    t.s.send("build");
    t.turns(1);
    assert!(sent(&model, 1).contains("did not finish in 1 seconds and was ended"));
    assert!(t.s.shells().is_empty());
    let tools = model.model_requests()[0].json()["tools"].to_string();
    assert!(!tools.contains("moves to the background"), "{tools}");
}

/// Stop holds the result in the ledger across a model change or reopen. Only
/// the next saved user message releases it into the conversation.
#[test]
fn news_nobody_told_before_the_session_ended_is_saved_and_not_lost() {
    for settle in [false, true] {
        let dir = folder(&format!("settled-{settle}"));
        let (gate, gated) = mpsc::channel();
        let model = FakeModel::start(vec![
            turn(&[start("b1", &after("a", "built it", 0))]),
            say("It runs."),
            Reply::Gate(gated, Box::new(say("never read"))),
            say("It is built."),
        ]);
        let mut t = open(&model, &dir);
        t.s.send("build");
        t.turns(1);
        // A turn the user stops: nothing starts by itself after it.
        t.s.send("wait");
        t.until("the model is asked", |_| model.model_requests().len() == 3);
        t.s.stop();
        t.turns(2);
        let _ = gate.send(());
        t.go("a");
        t.ended(1);
        t.calm();
        assert!(t.wakes() == 0);
        if settle {
            // What the window does before it starts the session again on another model.
            t.s.settle().unwrap();
            assert!(t.background().is_empty(), "settling must not lift Stop");
        }
        drop(t);
        let mut t = open(&model, &dir);
        assert!(t.background().is_empty(), "{settle}: reopening must not lift Stop");
        assert!(matches!(t.s.shells()[0].ended, Some((Ending::Exit(0), _))));
        t.s.send("well?");
        t.turns(1);
        let last = sent(&model, 3);
        assert_eq!(last.matches("<result>\\nbuilt it\\n</result>").count(), 1, "{settle}: {last}");
        assert!(!last.contains("was interrupted or its ending could not be recovered"), "{settle}: {last}");
    }
}

/// A notice an undo took out of the conversation is told again with the next message: the work
/// started before the undone prompt, and the model is left knowing how it ended.
#[test]
fn a_notice_an_undo_took_out_is_told_again() {
    let (gate, gated) = mpsc::channel();
    let look = Call("f1", "Bash", json!({"command": after("b", "looked", 0)}));
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        say("It runs."),
        Reply::Gate(gated, Box::new(turn(&[look]))),
        say("Seen, built."),
        say("Hello."),
    ]);
    let mut t = open(&model, &folder("undo-again"));
    t.s.send("build");
    t.turns(1);
    t.s.send("hi");
    t.until("the model is asked", |_| model.model_requests().len() == 3);
    t.go("a");
    t.ended(1);
    gate.send(()).unwrap();
    t.go("b");
    t.turns(2);
    // Told between the steps of the turn that is undone next.
    assert!(news(&model, 3).contains("<result>\nbuilt it\n</result>"), "{}", sent(&model, 3));
    let shown = t.s.shown();
    let hi = shown.iter().rfind(|s| matches!(&s.kind, ShownKind::Prompt(p) if p == "hi")).unwrap();
    t.s.stage_undo(hi.message_id.as_ref().unwrap(), false).unwrap();
    let boundary = t.s.undo_boundary().unwrap();
    // The user confirms the undo with the next message: the notice went with the turn.
    t.s.try_send("again", Some(&boundary)).unwrap();
    t.turns(3);
    let last = sent(&model, 4);
    assert!(!last.contains("\"hi\"") && last.contains("\"again\""), "{last}");
    assert_eq!(
        news(&model, 4).matches("<result>\nbuilt it\n</result>").count(),
        1,
        "told once more, with the message that replaced it: {last}"
    );
    assert_eq!(t.background().len(), 1, "the first notice went with the undone turn");
}

#[test]
fn compaction_during_the_gather_delay_preserves_the_wake() {
    let model = FakeModel::start(vec![turn(&[start("b1", &after("a", "built it", 0))]), say("It runs."), say("Done.")]);
    let mut t = open(&model, &folder("gather-compact"));
    t.s.send("build");
    t.turns(1);
    t.go("a");
    t.ended(1);
    t.s.compact("The build was started.", t.s.version()).unwrap();
    t.turns(2);
    assert_eq!(t.wakes(), 1);
    assert_eq!(news(&model, 2).matches("built it").count(), 1);
}

/// A notice whose request failed is told again once the conversation is compacted: the old one
/// is hidden with everything before the summary, and the model never read it.
#[test]
fn a_notice_a_failed_request_never_delivered_is_told_again_after_a_compaction() {
    let model = FakeModel::start(vec![
        turn(&[start("b1", &after("a", "built it", 0))]),
        say("It runs."),
        fake::error(true, 413, "context_length_exceeded", "too long"),
        say("Now it is built."),
    ]);
    let mut t = open(&model, &folder("compacted"));
    t.s.send("build");
    t.turns(1);
    t.go("a");
    t.turns(2);
    assert!(
        matches!(
            t.events.last(),
            Some(Event::Idle(End::Failed { kind: claude_switch_agent::Failure::ContextFull, .. }))
        ),
        "{:?}",
        t.events
    );
    assert_eq!((t.background().len(), t.wakes()), (1, 1), "the notice was saved before the request");
    t.s.compact("The user asked for a build.", t.s.version()).unwrap();
    // After a failed turn only the user starts the next one: told with that message, once more.
    t.calm();
    assert_eq!(t.wakes(), 1, "nothing starts by itself after a failed turn");
    t.s.send("go on");
    t.turns(3);
    let last = sent(&model, 3);
    assert_eq!(news(&model, 3).matches("<task-id>bash_1</task-id>").count(), 1, "{last}");
    assert!(
        news(&model, 3).contains("<result>\nbuilt it\n</result>") && last.contains("The user asked for a build."),
        "{last}"
    );
    assert_eq!(t.background().len(), 2, "the first one stays on screen; the model reads the second");
}

/// Let a model answer through only once the previous command has ended.
/// Process startup on a busy Windows runner can outlast a fixed delay.
fn gated_failure(id: &str) -> (mpsc::Sender<()>, Reply) {
    let (tx, rx) = mpsc::channel();
    (tx, Reply::Gate(rx, Box::new(turn(&[failing(id)]))))
}

/// A command that fails at once (a shell still takes a second to start on a busy machine).
fn failing(id: &str) -> Call<'_> {
    let command = if cfg!(windows) { "Write-Output nope; exit 1" } else { "echo nope; exit 1" };
    Call(id, "Bash", json!({"command": command, "run_in_background": true, "description": format!("work {id}")}))
}

#[test]
fn notices_do_not_start_the_model_call_budget_over() {
    let (gates, replies): (Vec<_>, Vec<_>) = (0..6).map(|i| gated_failure(&format!("b{i}"))).unzip();
    let model = FakeModel::start(replies);
    let mut t = open_with(&model, &folder("budget"), |c| c.max_turns = 6);
    t.s.send("keep trying");
    for (i, gate) in gates.into_iter().enumerate() {
        t.ended(i);
        gate.send(()).unwrap();
    }
    t.turns(1);
    assert!(matches!(t.last_end(), Some(End::TurnLimit)), "{:?}", t.events);
    assert_eq!(model.model_requests().len(), 6, "the budget since the user wrote");
    let last = sent(&model, 5);
    assert!(last.matches("<task-notification>").count() >= 4, "the notices came between the steps: {last}");
}

/// Work a notice started goes on as long as work the user's message started: only the tab's own
/// limit ends it (a chat with a goal stopped for a night after 40 calls).
#[test]
fn a_wake_goes_on_until_the_tabs_own_limit() {
    const STEPS: usize = 45;
    let dir = folder("long-wake");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "text").unwrap();
    let ids: Vec<_> = (0..STEPS).map(|i| format!("r{i}")).collect();
    let mut replies = vec![turn(&[start("b1", &after("a", "built it", 0))]), say("It runs.")];
    replies.extend(ids.iter().map(|id| turn(&[Call(id, "Read", json!({"file_path": file}))])));
    replies.push(say("All done."));
    let model = FakeModel::start(replies);
    let mut t = open_with(&model, &dir, |_| ());
    t.s.send("build");
    t.turns(1);
    t.go("a");
    t.turns(2);
    assert_eq!(t.wakes(), 1);
    assert!(matches!(t.last_end(), Some(End::Done)), "{:?}", t.last_end());
    assert_eq!(model.model_requests().len(), STEPS + 3);
}
/// The model's own `result` call for a job the background waited for is answered from that wait,
/// once: the end is not told again in a notice.
#[test]
fn an_explicit_result_for_a_job_the_background_waited_for_is_answered_once() {
    for wait in [0, 30] {
        let dir = folder(&format!("explicit-{wait}"));
        let look = Call("w1", "mcp__cliworkers__result", json!({"job": "job_1-build", "wait_seconds": wait}));
        let (gate, gated) = mpsc::channel();
        let model = FakeModel::start(vec![
            turn(&[job("r1", "build")]),
            say("It runs."),
            Reply::Gate(gated, Box::new(turn(&[look]))),
            say("There it is."),
        ]);
        let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
        t.s.send("start it");
        t.turns(1);
        t.s.send("well?");
        t.until("the model is asked", |_| model.model_requests().len() == 3);
        std::fs::write(dir.join("job_1-build.done"), "All tests pass.").unwrap();
        t.ended(1);
        gate.send(()).unwrap();
        t.turns(2);
        let last = sent(&model, 3);
        assert!(last.contains("The background already waited for this: call_1"), "{wait}: {last}");
        assert_eq!(last.matches("All tests pass.").count(), 1, "{wait}: {last}");
        assert!(!last.contains("<task-notification>"), "{wait}: told once: {last}");
        t.calm();
        assert_eq!((t.wakes(), model.model_requests().len()), (0, 4), "{wait}");
    }
}

/// A job the model cancelled itself does not come back as lost in a session opened again.
#[test]
fn a_job_the_model_cancelled_is_not_lost_in_a_reopened_session() {
    let dir = folder("jobs-cancelled");
    let model = FakeModel::start(vec![
        turn(&[job("r1", "build"), job("r2", "review")]),
        say("Two jobs run."),
        turn(&[Call("c1", "mcp__cliworkers__cancel", json!({"job": "job_1-build"}))]),
        say("The build is cancelled."),
        say("The review is lost."),
    ]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("start both");
    t.turns(1);
    t.s.send("cancel the build");
    t.turns(2);
    t.until("the cancelled wait is ended", |t| {
        t.s.shells().into_iter().any(|shell| {
            shell.title.contains("job_1-build") && shell.ended.is_some_and(|(ending, _)| ending == Ending::Killed)
        })
    });
    drop(t);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("well?");
    t.turns(1);
    let news = news(&model, 4);
    assert!(!news.contains("job_1-build"), "{news}");
    assert!(news.contains("job_2-review\" was interrupted or its ending could not be recovered"), "{news}");
}

/// A bridge `run` that takes longer than a call may hold the turn still gets its job waited for:
/// once its answer names the job, the work waits for it and the model is woken by the report.
#[test]
fn a_slow_run_gets_its_wait_once_it_names_its_job() {
    let dir = folder("jobs-slow-run");
    let gate = dir.join("run-gate");
    let model =
        FakeModel::start(vec![turn(&[job("r1", "build")]), say("It runs."), say("All tests pass, so it is done.")]);
    let mut spec = bridge(&dir);
    spec.env.push(("FAKE_RUN_GATE".into(), gate.display().to_string()));
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![spec]);
    t.s.send("start it");
    t.turns(1);
    assert!(sent(&model, 1).contains("was moved to the background with ID: call_1"), "{}", sent(&model, 1));
    std::fs::write(&gate, "").unwrap();
    t.until("it waits for the job", |t| t.s.shells()[0].title.contains("job_1-build"));
    assert_eq!(t.s.shells()[0].ended, None);
    std::fs::write(dir.join("job_1-build.done"), "All tests pass.").unwrap();
    t.turns(2);
    assert_eq!((t.wakes(), model.model_requests().len()), (1, 3));
    let news = news(&model, 2);
    assert!(news.contains("cliworkers result job_1-build") && news.contains("All tests pass."), "{news}");
}

/// A report longer than the notice gives is read whole, part by part: a read marks read only
/// what it showed.
#[test]
fn a_long_report_is_read_whole_in_parts() {
    let dir = folder("jobs-long");
    let report: String = (0..4000).map(|i| format!("line {i:04}\n")).collect();
    fn read(id: &str) -> Call<'_> {
        Call(id, "BashOutput", json!({"bash_id": "call_1"}))
    }
    let model = FakeModel::start(vec![
        turn(&[job("r1", "build")]),
        say("It runs."),
        turn(&[read("o1")]),
        turn(&[read("o2")]),
        say("All read."),
    ]);
    let mut t = open_with(&model, &dir, |c| c.mcp_servers = vec![bridge(&dir)]);
    t.s.send("start it");
    t.turns(1);
    std::fs::write(dir.join("job_1-build.done"), &report).unwrap();
    t.turns(2);
    assert!(news(&model, 2).contains("BashOutput gives the rest, part by part"));
    let (first, last) = (sent(&model, 3), sent(&model, 4));
    assert!(first.contains("line 0000") && first.contains("more bytes were not shown"), "{first}");
    assert!(last.contains("line 3999") && !last.contains("(no new output)"), "{last}");
    assert_eq!(last.matches("more bytes were not shown").count(), 1, "only the first read had more after it: {last}");
    // Every line of the report is in what the model read: each once, and the last 3000 once more
    // in the notice.
    for needle in ["line 0000", "line 1400", "line 2800", "line 3999"] {
        assert_eq!(last.matches(needle).count(), 1 + usize::from(needle > "line 1000"), "{needle}: {last}");
    }
}

/// A foreground command that wrote a lot is answered with how it began and how it ended.
#[test]
fn a_foreground_command_that_wrote_a_lot_keeps_its_start_and_end() {
    let big = if cfg!(windows) {
        "Write-Output (('line 0' + [char]10) * 300000); Write-Output 'THE END'"
    } else {
        "yes 'line 0' | head -n 300000; echo THE END"
    };
    let call = Call("f1", "Bash", json!({"command": big, "timeout": 60000}));
    let model = FakeModel::start(vec![turn(&[call]), say("Read it.")]);
    let mut t = open(&model, &folder("big"));
    t.s.send("big");
    t.turns(1);
    let request = model.model_requests()[1].json();
    let answer = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().unwrap())
        .find(|c| c["type"] == "tool_result" && c["tool_use_id"] == "f1")
        .and_then(|c| c["content"].as_str())
        .expect("the recorded command result");
    let cut = answer.find("bytes cut; full command output saved to").expect("a path to the saved output");
    assert!(answer.starts_with("line 0") && cut < answer.find("THE END").unwrap());
    assert!(answer.lines().count() < 2010, "the preview stays within its line budget");
}

#[test]
fn a_forks_first_command_has_its_own_notice_and_offset() {
    let model = FakeModel::start(vec![
        turn(&[start("original", &after("a", "original result", 0))]),
        say("Running."),
        say("Seen."),
        say("Later."),
        turn(&[start("fresh", &after("b", "fresh result", 0))]),
        say("Running."),
        say("Seen."),
        say("Again."),
    ]);
    let dir = folder("fork-receipts");
    let mut source = open(&model, &dir);
    source.s.send("start");
    source.turns(1);
    source.go("a");
    source.turns(2);
    assert!(news(&model, 2).contains("original result"));
    let later = source.s.send("later");
    source.turns(3);
    claude_switch_agent::history::History::fork_before(&dir.join("s.jsonl"), &dir.join("fork.jsonl"), "fork", &later)
        .unwrap();
    let mut fork = keyed(&model, &dir, "fork", "k");
    fork.s.send("start again");
    fork.turns(1);
    fork.go("b");
    fork.turns(2);
    let told = news(&model, 6);
    assert!(told.contains("source session"));
    assert_eq!(told.matches("<task-id>bash_1</task-id>").count(), 2);
    assert_eq!(told.matches("fresh result").count(), 1);
    drop(fork);
    let mut reopened = keyed(&model, &dir, "fork", "k");
    reopened.s.send("again");
    reopened.turns(1);
    assert_eq!(news(&model, 7).matches("fresh result").count(), 1);
    assert_eq!(reopened.wakes(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_model_switch_rechecks_waiting_news() {
    let model = FakeModel::start(vec![turn(&[start("b", &after("a", "ok", 0))]), say("running"), say("done")]);
    let mut t = open(&model, &folder("switch-failed"));
    t.s.send("start");
    t.turns(1);
    t.s.switching(true);
    t.go("a");
    t.ended(1);
    t.calm();
    assert_eq!(t.wakes(), 0);
    t.s.switching(false);
    t.turns(2);
    assert_eq!(t.wakes(), 1);
}

#[test]
fn invalid_selection_gate_suspends_all_automatic_sends_until_cleared() {
    let model =
        FakeModel::start(vec![turn(&[start("b", &after("a", "ok", 0))]), say("running"), say("woke"), say("title")]);
    let mut t = open(&model, &folder("invalid-gate"));
    t.s.send("start");
    t.turns(1);
    let summary_cancel = t.s.idle_summary_cancel();
    assert!(!summary_cancel.is_cancelled());

    // Enter switching, then invalidate and clear switching: the gate stays closed.
    t.s.switching(true);
    t.s.selection_invalid(true);
    t.s.switching(false);
    assert!(summary_cancel.is_cancelled(), "invalidation cancels in-flight idle summaries");
    assert!(t.s.is_suspended() && t.s.is_selection_invalid());
    assert!(t.s.automatic().is_err());
    assert!(t.s.begin_review().is_err());
    assert!(!t.s.send_if_idle("goal"));
    assert!(!t.s.try_send_with_id("staged".into(), "staged", None).unwrap());
    assert!(!t.s.try_send_handover_with_id("handover".into(), "handover", None).unwrap());
    t.s.name_itself();

    // Background completion arrives while invalid: must not wake the session.
    t.go("a");
    t.ended(1);
    t.calm();
    assert_eq!(t.wakes(), 0);
    assert_eq!(model.model_requests().len(), 2, "no wake, title, or automatic send while invalid");

    // Clearing invalidation reopens the single gate: waiting news wakes and title runs.
    t.s.selection_invalid(false);
    assert!(!t.s.is_suspended());
    t.turns(2);
    assert_eq!(t.wakes(), 1);
    t.s.name_itself();
    t.until("title", |t| t.s.title().is_some());
    assert_eq!(model.model_requests().len(), 4);
}

#[test]
fn invalid_selection_lets_running_turn_finish_holds_queue_and_controls_do_not_hang() {
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![fake::Reply::Gate(gate, Box::new(say("running turn done"))), say("side answer")]);
    let mut t = open(&model, &folder("invalid-running"));
    t.s.send("first turn");
    t.until("first in flight", |_| model.model_requests().len() == 1);
    let queued = t.s.send("queued while running");

    t.s.selection_invalid(true);
    release.send(()).unwrap();
    t.turns(1);
    assert!(
        t.events.iter().any(|e| matches!(e, Event::Unsent(items) if items.iter().any(|i| i.id == queued))),
        "queued prompt must be returned unsent when selection becomes invalid"
    );
    assert_eq!(model.model_requests().len(), 1, "queued prompt must not run on A");

    // Side question, Stop and closing do not hang while invalid.
    assert_eq!(t.s.side_question("Quick check".into()).run().unwrap().text, "side answer");
    t.s.stop();
    drop(t);
}

#[test]
fn background_shell_ending_during_reopen_file_wakes_replacement_once() {
    let model_a = FakeModel::start(vec![turn(&[start("b1", &after("go", "ENDED_DURING_SWITCH", 0))]), say("running")]);
    let model_b = FakeModel::start(vec![say("handled on B"), say("unexpected second wake")]);
    let dir = folder("reopen-during-exit");
    let mut t = open(&model_a, &dir);
    t.s.send("start");
    t.turns(1);
    assert!(t.s.shells().iter().any(|s| s.id == "bash_1" && s.ended.is_none()));

    // Trigger the shell exit right as reopen_file runs (raced with replacement).
    let trigger_dir = dir.clone();
    let racer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        let _ = std::fs::write(trigger_dir.join("go"), "go");
    });

    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut next_config = Config::new(Format::Anthropic, &model_b.url, Secret::new("synthetic-wake-key-b"), "sonnet");
    next_config.cwd = dir.clone();
    next_config.claude_home = None;
    let next = t.s.reopen_file(next_config, wake, None).unwrap();
    drop(t);
    racer.join().unwrap();

    let mut next_tab = Tab { s: next, woke: rx, events: Vec::new(), dir: dir.clone(), hold: "AskUserQuestion" };
    next_tab.s.recheck_wake();
    next_tab.turns(1);
    assert_eq!(next_tab.wakes(), 1, "replacement must wake exactly once for the command ending during switch");
    assert!(
        next_tab.s.shells().iter().any(|s| s.id == "bash_1" && matches!(s.ended, Some((Ending::Exit(0), _)))),
        "real Exit(0) must be recorded instead of Lost: {:?}",
        next_tab.s.shells()
    );
    assert!(
        model_b.model_requests()[0].json()["messages"].to_string().contains("ENDED_DURING_SWITCH"),
        "replacement must receive the command's real output"
    );
    next_tab.calm();
    assert_eq!(model_b.model_requests().len(), 1, "no duplicate wake on B");
    assert_eq!(model_a.model_requests().len(), 2, "old session must not wake");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn background_shell_keeps_identity_capture_and_read_ranges_across_reopen_file() {
    // Emit markers dynamically so the Bash command text never contains the literal marker strings.
    let script = if cfg!(windows) {
        "Write-Output ('FIRST_PART_' + 'MARKER'); \
         Set-Content -Path 'ready1' -Value '1'; \
         while (!(Test-Path 'go1')) { Start-Sleep -Milliseconds 30 }; \
         1..500 | ForEach-Object { Write-Output ('padA_' + $_ + '_' + ('a' * 60)) }; \
         Write-Output ('MIDDLE_LOG_' + 'MARKER'); \
         1..500 | ForEach-Object { Write-Output ('padB_' + $_ + '_' + ('b' * 60)) }; \
         Set-Content -Path 'ready2' -Value '1'; \
         while (!(Test-Path 'go2')) { Start-Sleep -Milliseconds 30 }; \
         Write-Output ('FINAL_EXIT_' + 'MARKER'); exit 0"
    } else {
        "printf 'FIRST_PART_%s\\n' MARKER; \
         touch ready1; \
         while [ ! -e go1 ]; do sleep 0.03; done; \
         i=0; while [ $i -lt 500 ]; do printf 'padA_%d_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\n' $i; i=$((i+1)); done; \
         printf 'MIDDLE_LOG_%s\\n' MARKER; \
         i=0; while [ $i -lt 500 ]; do printf 'padB_%d_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\\n' $i; i=$((i+1)); done; \
         touch ready2; \
         while [ ! -e go2 ]; do sleep 0.03; done; \
         printf 'FINAL_EXIT_%s\\n' MARKER; exit 0"
    };
    let read_all = |id: &str| turn(&[Call(id, "BashOutput", json!({"bash_id": "bash_1"}))]);
    let read_filter =
        |id: &str, pat: &str| turn(&[Call(id, "BashOutput", json!({"bash_id": "bash_1", "filter": pat}))]);
    let model_a =
        FakeModel::start(vec![turn(&[start("b1", script)]), say("Started."), read_all("r1"), say("Read first part.")]);
    let model_b = FakeModel::start(vec![
        read_filter("r2", "MIDDLE_LOG_MARKER"),
        say("Filtered."),
        read_filter("r3", "FIRST_PART_MARKER"),
        say("Re-read from start."),
        say("Fresh prompt."),
        say("Unexpected wake after undo of launch."),
    ]);
    let dir = folder("reopen-identity");
    let mut t = open(&model_a, &dir);
    t.s.send("start");
    t.turns(1);
    t.until("shell produced first part", |_| dir.join("ready1").exists());

    // First BashOutput advances the read offset past FIRST_PART_MARKER before the model switch.
    t.s.send("read1");
    t.turns(2);

    // Switch models on the same history file while bash_1 is still running.
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut next_config = Config::new(Format::Anthropic, &model_b.url, Secret::new("synthetic-id-key-b"), "sonnet");
    next_config.cwd = dir.clone();
    next_config.claude_home = None;
    let next = t.s.reopen_file(next_config, wake, None).unwrap();
    drop(t);
    let mut next_tab = Tab { s: next, woke: rx, events: Vec::new(), dir: dir.clone(), hold: "AskUserQuestion" };

    // Produce >60KB with MIDDLE_LOG_MARKER in the middle (outside retained head+tail preview).
    std::fs::write(dir.join("go1"), "go").unwrap();
    next_tab.until("shell produced large middle output", |_| dir.join("ready2").exists());

    // 1. Full capture log must remain available to BashOutput (not degraded to retained preview).
    next_tab.s.send("filter");
    next_tab.turns(1);
    let tool_out = |req_idx: usize, call_id: &str| -> String {
        model_b.model_requests()[req_idx].json()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|b| b["type"] == "tool_result" && b["tool_use_id"] == call_id)
            .map(|b| b["content"].to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let filtered = tool_out(1, "r2");
    assert!(
        filtered.contains("MIDDLE_LOG_MARKER"),
        "full capture log must be searchable after reopen_file: {filtered}"
    );
    assert!(
        !filtered.contains("The full command log is unavailable here"),
        "reopen_file must not degrade BashOutput to retained preview: {filtered}"
    );

    // 2. Undoing read1 must restore the earlier read range (byte 0), not clamp to transferred_read.
    let shown = next_tab.s.shown();
    let read1_prompt = shown.iter().rfind(|s| matches!(&s.kind, ShownKind::Prompt(p) if p == "read1")).unwrap();
    next_tab.s.stage_undo(read1_prompt.message_id.as_ref().unwrap(), false).unwrap();
    let boundary = next_tab.s.undo_boundary().unwrap();
    next_tab.s.try_send("read_again", Some(&boundary)).unwrap();
    next_tab.turns(2);
    let reread = tool_out(3, "r3");
    assert!(
        reread.contains("FIRST_PART_MARKER"),
        "undoing read1 after reopen_file must restore byte-0 read range: {reread}"
    );
    assert!(
        !reread.contains("The full command log is unavailable here"),
        "reread after undo must still use the full capture log: {reread}"
    );

    // 3. Undoing the prompt that launched bash_1 must prevent its completion from waking the agent.
    let shown = next_tab.s.shown();
    let start_prompt = shown.iter().find(|s| matches!(&s.kind, ShownKind::Prompt(p) if p == "start")).unwrap();
    next_tab.s.stage_undo(start_prompt.message_id.as_ref().unwrap(), false).unwrap();
    let boundary = next_tab.s.undo_boundary().unwrap();
    next_tab.s.try_send("fresh", Some(&boundary)).unwrap();
    next_tab.turns(3);
    let reqs_before_exit = model_b.model_requests().len();
    std::fs::write(dir.join("go2"), "go").unwrap();
    next_tab.until("undone shell exited", |tab| {
        tab.s.shells().iter().any(|s| s.id == "bash_1" && matches!(s.ended, Some((Ending::Exit(0), _))))
    });
    next_tab.calm();
    assert_eq!(
        model_b.model_requests().len(),
        reqs_before_exit,
        "completion of a shell whose launching prompt was undone must not wake the agent"
    );
    drop(next_tab);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn title_consumes_a_call_and_cannot_exceed_the_limit() {
    for limit in [1, 2] {
        let model = FakeModel::start(vec![say("ok"), say("title")]);
        let mut t = open_with(&model, &folder(&format!("title-{limit}")), |c| c.max_turns = limit);
        t.s.send("start");
        t.turns(1);
        t.s.name_itself();
        if limit == 2 {
            t.until("title", |t| t.s.title().is_some());
        } else {
            t.calm();
        }
        assert!(t.s.automatic().is_err());
        assert_eq!(model.model_requests().len(), limit as usize);
    }
}

#[test]
fn stop_cancels_in_flight_title_request() {
    let (release_title, title_gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        say("ok"),
        fake::Reply::Gate(title_gate, Box::new(say("Late title"))),
        say("second"),
        say("Real title"),
    ]);
    let mut t = open(&model, &folder("stop-title"));
    t.s.send("first");
    t.turns(1);
    t.s.name_itself();
    t.until("title request reached model", |_| model.model_requests().len() >= 2);
    t.s.stop();
    let _ = release_title.send(());
    t.calm();
    assert!(t.s.title().is_none(), "in-flight title cancelled by Stop must not land");
    // A later user turn lifts Stop and can still title the conversation.
    t.s.send("second");
    t.turns(2);
    t.s.name_itself();
    t.until("title landed after next prompt", |t| t.s.title().as_deref() == Some("Real title"));
}

#[test]
fn handover_keeps_a_saved_plan_and_an_unanswered_background_report() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        turn(&[start("build", &after("finish", "build complete", 0))]),
        say("Running."),
        say("The build finished."),
    ]);
    // Eager credentials let the destination save transferred work immediately.
    let mut source = keyed(&model, dir.path(), "source", "source-fixture-key");
    source.s.rules().write().unwrap().plan = true;
    let plan = source.s.edit_plan(0, "Build the project.".into()).unwrap();
    source.until("saved plan", |t| t.s.review_plan(plan.revision).is_some());
    source.s.rules().write().unwrap().plan = false;
    assert!(source.s.start_reviewed_plan(plan.revision, "ask"));
    source.turns(1);
    source.s.handing_over(true);
    source.go("finish");
    source.ended(1);
    let basis = source.s.prepare_history_read().unwrap();
    let mut next = keyed(&model, dir.path(), "next", "next-fixture-key");
    source.s.handover_to(basis, &next.s).unwrap();
    drop(source);
    assert!(next.s.has_plan_document());
    assert_eq!(model.model_requests().len(), 2);
    next.s.send("What happened?");
    next.turns(1);
    assert!(news(&model, 2).contains("build complete"));
    next.s.rules().write().unwrap().plan = true;
    assert_eq!(next.s.current_plan().unwrap().text, plan.text);
}
