//! M5 L1: compaction. The model goes on from the summary in the same session, the earlier
//! conversation stays in the file and on screen, and a stale summary is refused.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::compaction::CONTINUATION;
use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Config, Event, Format, Secret, Session};

struct Dir(PathBuf);

#[test]
fn a_finished_part_is_written_while_the_next_request_is_out_and_reused() {
    let dir = Dir::new("background-parts");
    let (release, gate) = mpsc::channel();
    let first = fake::anthropic_turn(
        &[&"a".repeat(52_000)],
        &[fake::Call("first", "Glob", serde_json::json!({"pattern":"*.none"}))],
        Tokens { input: 45_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![
        first,
        fake::Reply::Gate(gate, Box::new(step(2, 210_000))),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, rx) = mpsc::channel();
    let policy = Policy::new(
        HardPoint::Claude,
        Arc::new(move |data, _, _| {
            data.make("", claude_switch_core::compact::PART_CHARS, |_| {
                tx.send(()).unwrap();
                Ok(r#"{"goal":"finish the work"}"#.into())
            })
        }),
    )
    .in_background();
    let (s, wake) = long(&model, &dir, policy);
    s.send("work");
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(s.is_running());
    release.send(()).unwrap();
    assert!(matches!(idle(&s, &wake).last(), Some(Event::Idle(End::Done))));
    assert!(dir.0.join("long.parts").is_file());
    assert_eq!(rx.try_iter().count(), 2, "only the tail and final merge remain");
}

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("cs-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}

#[test]
fn shortens_only_the_model_copy_and_keeps_a_parallel_batch_whole() {
    let dir = Dir::new("parallel-tail");
    std::fs::write(
        dir.0.join("large"),
        format!("start-result\n{}center-result\n{}end-result", "İstanbul line\n".repeat(1000), "line\n".repeat(900)),
    )
    .unwrap();
    let model = FakeModel::start(vec![
        step(1, 1000),
        fake::anthropic_turn(
            &[],
            &[
                fake::Call("read-large", "Read", serde_json::json!({"file_path":"large"})),
                fake::Call("other-glob", "Glob", serde_json::json!({"pattern":"*.none"})),
            ],
            Tokens { input: 210_000, ..Default::default() },
        ),
        fake::anthropic_turn(&["ok"], &[], Tokens::default()),
    ]);
    let (s, rx) = long(&model, &dir, counted(Default::default()));
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let wire = model.model_requests()[2].json()["messages"].to_string();
    for id in ["call-1", "read-large", "other-glob"] {
        assert_eq!(wire.matches(id).count(), 2);
    }
    assert!(wire.contains("start-result") && wire.contains("end-result") && wire.contains("middle omitted"));
    assert!(!wire.contains("center-result"));
    let shown = s.shown();
    assert_eq!(
        shown
            .iter()
            .filter(
                |x| matches!(&x.kind,ShownKind::Tool{result:Some((output,_)),..} if output.contains("center-result"))
            )
            .count(),
        1
    );
}

#[test]
fn parent_waits_for_the_child_and_its_answer() {
    let dir = Dir::new("child-compaction");
    let task = fake::anthropic_turn(
        &[],
        &[fake::Call("task", "Task", serde_json::json!({"description":"test","prompt":"work"}))],
        Tokens { input: 210_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![
        task,
        fake::anthropic_turn(&["child done"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = long(&model, &dir, counted(n.clone()));
    s.send("work");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolResult{id,output,..} if id=="task" && output.contains("child done")))
    );
    assert_eq!(n.load(Ordering::Relaxed), 1);
    assert_eq!(model.model_requests().len(), 3);
}

use claude_switch_agent::{
    Answer, End, Failure,
    compaction::{Policy, running_point},
};
use claude_switch_core::compact::HardPoint;
use std::sync::atomic::{AtomicUsize, Ordering};

fn long(model: &FakeModel, dir: &Dir, policy: Policy) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(272_000);
    c.compaction = Some(policy);
    let s = Session::open_file(
        "long",
        c,
        &dir.0.join("long.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    (s, rx)
}

fn counted(n: Arc<AtomicUsize>) -> Policy {
    Policy::new(
        HardPoint::Tokens(400_000),
        Arc::new(move |_, _, _| {
            let i = n.fetch_add(1, Ordering::Relaxed);
            Ok(format!("checkpoint{i}"))
        }),
    )
}

fn step(i: usize, used: u64) -> fake::Reply {
    fake::anthropic_turn(
        &[],
        &[fake::Call(&format!("call-{i}"), "Glob", serde_json::json!({"pattern":"*.none"}))],
        Tokens { input: used, ..Default::default() },
    )
}

#[test]
fn one_turn_crosses_twice_without_repeating_tools() {
    assert_eq!(running_point(HardPoint::Tokens(400_000), Some(272_000)), Some(208_000));
    let dir = Dir::new("twice");
    let mut replies: Vec<_> = (1..=24).map(|i| step(i, if i % 12 == 0 { 210_000 } else { 1000 })).collect();
    replies.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    let model = FakeModel::start(replies);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = long(&model, &dir, counted(n.clone()));
    s.send("work");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 2);
    assert_eq!(model.model_requests().len(), 25);
    let wire = model.model_requests()[24].json()["messages"].to_string();
    assert_eq!(wire.matches("call-24").count(), 2);
    assert!(wire.find("checkpoint1") < wire.find("call-24"));
    assert!(!wire.contains("checkpoint0"));
    for i in 1..=24 {
        let id = format!("call-{i}");
        assert_eq!(events.iter().filter(|e| matches!(e,Event::ToolResult{id:k,..} if k==&id)).count(), 1);
        assert_eq!(events.iter().filter(|e| matches!(e,Event::ToolCall{id:k,..} if k==&id)).count(), 1);
    }
    assert_eq!(s.shown().iter().filter(|x| matches!(x.kind, ShownKind::Compacted(_))).count(), 2);
}

#[test]
fn ten_dense_files_in_pieces_with_zero_usage_on_a_32k_window() {
    let dir = Dir::new("dense-files");
    let mut replies = Vec::new();
    for file in 0..10 {
        let name = format!("file-{file}.txt");
        let text = (1..=300)
            .map(|line| format!("row{file}-{line:03} {}\n", "123 45 up go 6 7 ".repeat(4)))
            .collect::<String>();
        std::fs::write(dir.0.join(&name), text).unwrap();
        for offset in [1, 101, 201] {
            replies.push(fake::openai_turn(
                &[],
                &[fake::Call(
                    &format!("read-{file}-{offset}"),
                    "Read",
                    serde_json::json!({"file_path":name,"offset":offset,"limit":100}),
                )],
                Some(Tokens::default()),
            ));
        }
    }
    replies.push(fake::openai_turn(&["done"], &[], Some(Tokens::default())));
    let model = FakeModel::start(replies);
    let n = Arc::new(AtomicUsize::new(0));
    let mut c = Config::new(Format::OpenAi, &model.url, Secret::new("k"), "gemini-4-neon");
    c.context_window = Some(32_000);
    c.cwd = dir.0.clone();
    c.compaction = Some(counted(n.clone()));
    let (tx, rx) = mpsc::channel();
    let s = Session::open_file(
        "dense",
        c,
        &dir.0.join("dense.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("Keep original order. Never edit the files.");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert!(n.load(Ordering::Relaxed) >= 3);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 31);
    for (i, request) in requests.iter().enumerate() {
        let wire = request.json()["messages"].to_string();
        assert!(wire.contains("Keep original order. Never edit the files."), "request {i}");
        if i > 0 {
            let file = (i - 1) / 3;
            let offset = (i - 1) % 3 * 100 + 1;
            assert!(wire.contains(&format!("row{file}-{offset:03}")), "request {i}");
            assert!(wire.contains(&format!("row{file}-{:03}", offset + 99)), "request {i}");
            let id = format!("read-{file}-{offset}");
            assert_eq!(events.iter().filter(|e| matches!(e,Event::ToolResult{id:k,..} if k==&id)).count(), 1);
        }
    }
}

/// Long enough that an error keeps the words the provider used (`probe::redact`).
const KEY: &str = "sk-test-key-0123";

fn full() -> fake::Reply {
    fake::error(
        true,
        400,
        "invalid_request_error",
        "prompt is too long: the conversation is longer than the model's context window",
    )
}

/// The same refusal once the answer's stream has begun, as the gateway gives it.
fn full_in_stream() -> fake::Reply {
    let error = serde_json::json!({"type": "error", "error": {"type": "invalid_request_error",
        "message": "prompt is too long: the conversation is longer than the model's context window"}});
    fake::Reply::Sse(vec![(Duration::ZERO, format!("event: error\ndata: {error}\n\n"))])
}

#[test]
fn retry_only_the_rejected_call_once() {
    for (again, full) in
        [(true, full as fn() -> fake::Reply), (false, full), (true, full_in_stream), (false, full_in_stream)]
    {
        let dir = Dir::new("rejected");
        let model = FakeModel::start(vec![
            step(1, 1000),
            full(),
            if again { full() } else { fake::anthropic_turn(&["ok"], &[], Tokens::default()) },
        ]);
        let (s, rx) = long(&model, &dir, counted(Default::default()));
        s.send("work");
        let events = idle(&s, &rx);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count(), 1);
        assert_eq!(model.model_requests().len(), 3);
        assert!(model.model_requests()[2].json()["messages"].to_string().contains("checkpoint0"));
        if again {
            assert!(
                matches!(events.last(),Some(Event::Idle(End::Failed{kind:Failure::ContextFull,message})) if message.contains("retry"))
            );
        } else {
            assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
        }
    }
}

#[test]
fn writer_failure_is_bounded_and_stop_or_steer_while_writing_is_honoured() {
    for mode in ["failure", "stop", "steer"] {
        let dir = Dir::new(mode);
        let model = FakeModel::start(vec![step(1, 210_000), fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
        let (tx, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        let policy = Policy::new(
            HardPoint::Claude,
            Arc::new(move |_, _, _| {
                tx.send(()).unwrap();
                if mode == "failure" {
                    return Err("unavailable".into());
                }
                wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                Ok("checkpoint".into())
            }),
        );
        let (s, rx) = long(&model, &dir, policy);
        s.send("work");
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        match mode {
            "stop" => s.stop(),
            "steer" => {
                s.send("adjustment");
            }
            _ => {}
        }
        release.send(()).unwrap();
        let events = idle(&s, &rx);
        match mode {
            "stop" => assert!(matches!(events.last(), Some(Event::Idle(End::Stopped)))),
            "steer" => {
                let wire = model.model_requests()[1].json()["messages"].to_string();
                let go_on = wire.find(claude_switch_agent::compaction::GO_ON).unwrap();
                assert!(go_on < wire.find("adjustment").unwrap());
            }
            _ => {
                assert!(
                    matches!(events.last(),Some(Event::Idle(End::Failed{message,..})) if message.contains("two attempts"))
                );
                assert_eq!(started.try_iter().count(), 1);
            }
        }
        assert_eq!(model.model_requests().len(), if mode == "steer" { 2 } else { 1 });
    }
}

#[test]
fn waits_for_permission_before_compacting() {
    let dir = Dir::new("approval");
    let ask = fake::anthropic_turn(
        &[],
        &[fake::Call("ask", "Write", serde_json::json!({"file_path":"never","content":"x"}))],
        Tokens { input: 210_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![ask, fake::anthropic_turn(&["done"], &[], Tokens::default())]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = long(&model, &dir, counted(n.clone()));
    s.send("work");
    while !s.is_asking() {
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    assert_eq!(n.load(Ordering::Relaxed), 0);
    s.answer("ask", Answer::Reject);
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 1);
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(model: &FakeModel, file: &Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    (Session::open_file("sess-1", config, file, wake).unwrap(), rx)
}

fn idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) {
            while s.is_running() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(100));
    }
}

#[test]
fn the_model_goes_on_from_the_summary_and_the_earlier_conversation_stays_on_screen() {
    let dir = Dir::new("compact");
    let file = dir.0.join("native").join("sess-1.jsonl");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["EARLY_ANSWER"], &[], Tokens::default()),
        fake::anthropic_turn(&["after"], &[], Tokens::default()),
    ]);
    {
        let (s, wake) = session(&model, &file);
        s.send("EARLY_PROMPT");
        idle(&s, &wake);
        let basis = s.version();
        s.compact("SUMMARY_TEXT", basis).unwrap();
        let shown = s.shown();
        assert!(shown.iter().any(|x| x.kind == ShownKind::Prompt("EARLY_PROMPT".into())), "still on screen");
        assert!(
            shown.iter().any(|x| matches!(&x.kind, ShownKind::Compacted(t) if t.contains("SUMMARY_TEXT"))),
            "{shown:?}"
        );
        assert_eq!(
            s.compact("AGAIN", basis),
            Err("The conversation was not compacted: it moved on while the summary was written.".into())
        );
    }
    // Reopened from the file, it is still compacted.
    let (s, wake) = session(&model, &file);
    s.send("LATER_PROMPT");
    idle(&s, &wake);
    let requests = model.model_requests();
    let last = requests.last().unwrap().json()["messages"].to_string();
    assert!(last.contains("SUMMARY_TEXT") && last.contains("Your context was compacted"), "{last}");
    assert!(last.contains("LATER_PROMPT"), "{last}");
    assert!(last.contains("EARLY_PROMPT") && last.contains("EARLY_ANSWER"));
    assert!(last.find("SUMMARY_TEXT") < last.find("EARLY_PROMPT"));
    assert!(CONTINUATION.starts_with("Your context was compacted"));
    assert!(s.shown().iter().any(|x| x.kind == ShownKind::Prompt("EARLY_PROMPT".into())));
}

#[test]
fn a_running_turn_or_an_empty_summary_is_not_compacted() {
    let dir = Dir::new("compact-refused");
    let file = dir.0.join("native").join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["one"], &[], Tokens::default())]);
    let (s, wake) = session(&model, &file);
    s.send("hello");
    idle(&s, &wake);
    let basis = s.version();
    assert!(s.compact("  ", basis).is_err());
    assert_eq!(s.version(), basis, "nothing changed");
}

#[test]
fn history_search_and_read_are_local_and_never_ask() {
    let dir = Dir::new("recall");
    let history =
        |id: &str, input| fake::anthropic_turn(&[], &[fake::Call(id, "SessionHistory", input)], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("child-task", "Task", serde_json::json!({"description":"test","prompt":"child input"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["child answer"], &[], Tokens::default()),
        history("search", serde_json::json!({"query":"find exact"})),
        history("read", serde_json::json!({"start":1,"end":1})),
        history("child", serde_json::json!({"task":"child-task","start":1,"end":3})),
        history("other", serde_json::json!({"task":"../other.jsonl","start":1})),
        fake::anthropic_turn(&["ok"], &[], Tokens::default()),
    ]);
    let (s, rx) = long(&model, &dir, counted(Default::default()));
    s.send("Exact\n  Find");
    let events = idle(&s, &rx);
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })));
    let output = |key: &str| {
        events
            .iter()
            .find_map(|e| match e {
                Event::ToolResult { id, output, is_error } if id == key => Some((output, *is_error)),
                _ => None,
            })
            .unwrap()
    };
    let data = |key: &str| serde_json::from_str::<serde_json::Value>(output(key).0).unwrap();
    assert!(data("search")["matches"].as_array().unwrap().iter().any(|v| v["message"] == 1));
    assert_eq!(data("read")["range"][0]["text"], "Exact\n  Find");
    // The child's conversation carries the app's date note after its prompt (#172): three messages.
    let child = data("child");
    let child = child["range"].as_array().unwrap();
    assert!(child.iter().any(|row| row["text"] == "child answer"), "{child:?}");
    assert!(child.iter().all(|row| !row["text"].as_str().unwrap_or_default().contains("Exact\n  Find")));
    assert!(output("other").1);
}

#[test]
fn one_request_through_many_compactions_stop_and_undo() {
    use claude_switch_agent::Prompt;
    use fake::Call;
    use serde_json::json;
    let dir = Dir::new("many");
    std::fs::write(dir.0.join("large"), "abcdefghijklmnop\n".repeat(1600)).unwrap();
    let (release, gate) = mpsc::channel();
    let (finish, last) = mpsc::channel();
    let high = |calls: &[Call<'_>]| {
        fake::anthropic_turn(&["milestone reached"], calls, Tokens { input: 210_000, ..Default::default() })
    };
    let mut batch: Vec<_> = ["r1", "r2", "r3", "r4", "r5", "r6"]
        .into_iter()
        .map(|id| Call(id, "Read", json!({"file_path":"large"})))
        .collect();
    batch.push(Call("background", "Bash", json!({"command":"echo ready >> executed.txt","run_in_background":true})));
    let mut replies = vec![
        fake::Reply::Gate(gate, Box::new(high(&batch))),
        fake::anthropic_turn(
            &[],
            &[Call("made", "Write", json!({"file_path":"created.txt","content":"created"}))],
            Tokens { input: 1000, ..Default::default() },
        ),
        high(&[Call("refused", "Write", json!({"file_path":"never","content":"x"}))]),
        step(2, 1000),
        high(&[Call(
            "question",
            "AskUserQuestion",
            json!({"questions":[{"question":"Which?","header":"Choice","multiSelect":false,"options":[{"label":"A","description":"first"},{"label":"B","description":"second"}]}]}),
        )]),
        step(3, 1000),
        high(&[Call("child-task", "Task", json!({"description":"test","prompt":"child input"}))]),
        fake::anthropic_turn(&["child answer"], &[], Tokens::default()),
    ];
    for i in 4..=8 {
        replies.push(step(i, 1000));
        replies.push(fake::anthropic_turn(
            &[&"assistant work ".repeat(1200)],
            &[Call(&format!("next-{i}"), "Glob", json!({"pattern":"*.none"}))],
            Tokens { input: 210_000, ..Default::default() },
        ));
    }
    let count = replies.len() + 1;
    replies.push(fake::Reply::Gate(last, Box::new(fake::anthropic_turn(&["end"], &[], Tokens::default()))));
    let model = FakeModel::start(replies);
    let policy = Policy::new(
        HardPoint::Tokens(400_000),
        Arc::new(|data, _, _| {
            data.make("", 60_000, |input| {
                let payload: serde_json::Value =
                    serde_json::from_str(input.split_once("\nDATA:\n").unwrap().1).unwrap();
                let evidence = payload["evidence"].as_str().unwrap();
                assert!(!evidence.contains("executed.txt") && !evidence.contains("new direction"));
                let goal = if evidence.contains("milestone reached") || evidence.contains("remember milestone") {
                    "remember milestone"
                } else {
                    "other work"
                };
                Ok(json!({"goal":goal}).to_string())
            })
        }),
    );
    let (s, rx) = long(&model, &dir, policy);
    let prompt = format!("{}important ending", "p".repeat(5000));
    let id = s.send(prompt.clone());
    let deadline = Instant::now() + Duration::from_secs(90);
    let wait = |n| {
        while model.model_requests().len() < n {
            assert!(Instant::now() < deadline && (s.is_running() || s.is_asking()));
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    wait(1);
    let picture = "YWFh".repeat(350_000);
    s.send(Prompt { text: "new direction".into(), pictures: vec![("image/png".into(), picture.clone())] });
    release.send(()).unwrap();
    for (call, answer) in [
        ("background", Answer::Once),
        ("made", Answer::Once),
        ("refused", Answer::RejectWith("keep that file".into())),
        ("question", Answer::Reply(format!("second choice {}", "details ".repeat(80)))),
    ] {
        loop {
            let events = s.drain();
            if events.iter().any(|e| matches!(e,Event::Ask{id,..} if id==call)) {
                break;
            }
            assert!(Instant::now() < deadline && (s.is_running() || s.is_asking()));
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
        s.answer(call, answer);
    }
    wait(count);
    s.stop();
    let events = idle(&s, &rx);
    finish.send(()).unwrap();
    assert!(matches!(events.last(), Some(Event::Idle(End::Stopped))));
    let requests = model.model_requests();
    let shells = s.shells();
    assert_eq!(shells.len(), 1);
    while s.shells()[0].ended.is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let runs = std::fs::read(dir.0.join("executed.txt")).unwrap();
    assert_eq!(runs.iter().filter(|&&b| b == b'\n').count(), 1);
    assert!(!dir.0.join("never").exists());
    let shell = &shells[0].id;
    for (i, index) in [1, 3, 5, 8, 10, 12, 14, 16, 18].into_iter().enumerate() {
        let wire = requests[index].json()["messages"].to_string();
        for value in ["remember milestone", "new direction", &prompt, shell, "SessionHistory"] {
            assert!(wire.contains(value), "missing context at compaction {i}");
        }
        if i == 0 {
            assert!(wire.contains(&picture));
            assert!(wire.matches("middle omitted").count() >= 6);
            for call in &batch {
                assert_eq!(wire.matches(&format!("\"{}\"", call.0)).count(), 2);
            }
        }
        if i >= 1 {
            assert!(wire.contains("keep that file"));
        }
        if i >= 2 {
            assert_eq!(wire.matches("second choice").count(), 1);
            if i == 2 {
                let (_, after_question) = wire.split_once("Which?").unwrap();
                assert!(after_question.contains("second choice"));
            }
        }
        if i >= 3 {
            assert!(wire.contains("child-task") && wire.contains("child answer"));
        }
        for call in &batch {
            assert!(wire.contains(call.0));
        }
    }
    let history = s.conversation();
    let markers: Vec<_> = history.messages().iter().filter(|m| m.is_compaction_summary()).collect();
    assert_eq!(markers.len(), 9);
    assert!(markers.iter().all(|m| m.as_concat_text().len() < 1000));
    assert!(std::fs::metadata(dir.0.join("long.jsonl")).unwrap().len() < 2_500_000);
    let created = dir.0.join("created.txt");
    assert!(created.exists());
    s.stage_undo(&id, true).unwrap();
    assert!(!created.exists());
    s.redo(true).unwrap();
    assert!(created.exists());
    assert_eq!(s.shown().iter().filter(|x| matches!(x.kind, ShownKind::Compacted(_))).count(), 9);
    s.stage_undo(&id, true).unwrap();

    model.push(fake::anthropic_turn(
        &[],
        &[Call("old-child", "SessionHistory", json!({"task":"child-task","start":1}))],
        Tokens::default(),
    ));
    model.push(fake::anthropic_turn(&["ok"], &[], Tokens::default()));
    s.try_send("new branch", s.undo_boundary().as_ref()).unwrap();
    assert!(!created.exists());
    assert!(s.conversation().messages().iter().all(|m| !m.is_compaction_summary()));
    assert!(idle(&s, &rx).iter().any(|e| matches!(e,Event::ToolResult{id,is_error:true,..} if id=="old-child")));
}

#[test]
fn a_summary_at_three_quarters_resets_the_streak() {
    let dir = Dir::new("progress");
    let done = fake::anthropic_turn(&["done"], &[], Tokens { input: 12_000, ..Default::default() });
    let model = FakeModel::start(vec![step(1, 17_000), step(2, 17_000), done]);
    let (s, rx) =
        long(&model, &dir, Policy::new(HardPoint::Tokens(16_000), Arc::new(|_, _, _| Ok("checkpoint".into()))));
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(s.shown().iter().filter(|m| matches!(m.kind, ShownKind::Compacted(_))).count(), 2);
}

#[test]
fn two_summaries_without_progress_end_the_turn() {
    for final_answer in [false, true] {
        let dir = Dir::new("no-progress");
        let third = if final_answer {
            fake::anthropic_turn(&["done"], &[], Tokens { input: 17_000, ..Default::default() })
        } else {
            step(3, 17_000)
        };
        let model = FakeModel::start(vec![step(1, 17_000), step(2, 17_000), third]);
        let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        c.context_window = Some(64_000);
        c.system_prompt = "fixed ".repeat(17_000);
        c.cwd = dir.0.clone();
        c.compaction = Some(Policy::new(HardPoint::Percent(25), Arc::new(|_, _, _| Ok("checkpoint".into()))));
        let (tx, rx) = mpsc::channel();
        let s = Session::open_file(
            "long",
            c,
            &dir.0.join("long.jsonl"),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s.send("work");
        let events = idle(&s, &rx);
        if final_answer {
            assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
            assert!(events.iter().any(|e| matches!(e, Event::Text { .. })));
            assert!(s.conversation().last().unwrap().as_concat_text().contains("done"));
        } else {
            assert!(
                matches!(events.last(),Some(Event::Idle(End::Failed{message,..})) if message.contains("17000 of 16000") && message.contains("Fixed instructions") && message.contains("newest results"))
            );
            assert!(!events.iter().any(|e| matches!(e, Event::Text { .. })));
        }
        assert_eq!(model.model_requests().len(), 3);
        assert_eq!(s.shown().iter().filter(|m| matches!(m.kind, ShownKind::Compacted(_))).count(), 2);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count(), 2);
        assert!(!events.iter().any(|e| matches!(e,Event::ToolCall{id,..} if id=="call-3")));
    }
}

/// About 25,500 tokens of instructions: more than the assumed window's summaries can leave free.
fn unknown_window(dir: &Dir, model: &FakeModel) -> (Session, mpsc::Receiver<()>) {
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.endpoint_name = Some("Gateway".into());
    c.system_prompt = "fixed ".repeat(12_750);
    c.cwd = dir.0.clone();
    c.subagent_models = vec!["unknown".into(), "known".into()];
    c.subagent_windows.insert("known".into(), 200_000);
    c.compaction = Some(Policy::local(Default::default()));
    let (tx, rx) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    (Session::open_file("window", c, &dir.0.join("window.jsonl"), wake).unwrap(), rx)
}

#[test]
fn a_tab_is_warned_once_before_a_turn_in_an_assumed_window_too_small() {
    let dir = Dir::new("unknown-window-tab");
    let answer = || fake::anthropic_turn(&["done"], &[], Tokens::default());
    let model = FakeModel::start(vec![answer(), answer()]);
    let (s, rx) = unknown_window(&dir, &model);
    s.send("one");
    let events = idle(&s, &rx);
    let at = |f: fn(&Event) -> bool| events.iter().position(f);
    let warned = at(|e| matches!(e, Event::Warning(_))).expect("a warning");
    assert!(warned < at(|e| matches!(e, Event::Text { .. })).unwrap());
    let Event::Warning(why) = &events[warned] else { unreachable!() };
    assert!(why.contains("sonnet") && why.contains("Settings › Native tabs › Models, under Gateway"), "{why}");
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "the tab still answers");
    s.send("two");
    assert!(!idle(&s, &rx).iter().any(|e| matches!(e, Event::Warning(_))), "once is enough");
}

#[test]
fn a_subagent_in_an_assumed_window_too_small_is_refused_before_it_asks() {
    let dir = Dir::new("unknown-window-child");
    let task = |id, model: &str| {
        let input = serde_json::json!({"description": "Look", "prompt": "Look", "model": model});
        fake::anthropic_turn(&[], &[fake::Call(id, "Task", input)], Tokens::default())
    };
    let model = FakeModel::start(vec![
        task("t1", "unknown"),
        task("t2", "known"),
        fake::anthropic_turn(&["found"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, rx) = unknown_window(&dir, &model);
    s.send("look twice");
    let events = idle(&s, &rx);
    let result = |call: &str| {
        events.iter().find_map(|e| match e {
            Event::ToolResult { id, output, is_error } if id == call => Some((output.clone(), *is_error)),
            _ => None,
        })
    };
    let (why, failed) = result("t1").unwrap();
    assert!(failed && why.contains("The context window of unknown is not known"), "{why}");
    let (text, failed) = result("t2").unwrap();
    assert!(!failed && text.contains("found"), "{text}");
    let asked: Vec<_> = model.model_requests().iter().map(|r| r.json()["model"].as_str().unwrap().to_owned()).collect();
    assert_eq!(asked, ["sonnet", "sonnet", "known", "sonnet"], "nothing was sent to the refused one");
}

/// The user types the window in Settings after the subagent failed, and the model resumes it.
#[test]
fn a_resumed_subagent_has_the_window_set_since_it_failed() {
    let dir = Dir::new("resumed-window");
    let task = |id, input| fake::anthropic_turn(&[], &[fake::Call(id, "Task", input)], Tokens::default());
    let model = FakeModel::start(vec![
        task("t1", serde_json::json!({"description": "Look", "prompt": "Look", "model": "unknown"})),
        fake::anthropic_turn(&["it failed"], &[], Tokens::default()),
    ]);
    let (s, rx) = unknown_window(&dir, &model);
    s.send("look");
    idle(&s, &rx);
    let id = s.children()[0].id.clone();
    assert_eq!(model.model_requests().len(), 2, "refused before it asked");

    s.set_subagent_windows(None, [("unknown".to_owned(), 200_000)].into());
    model.push(task("t2", serde_json::json!({"description": "Look", "prompt": "Go on", "resume": id})));
    model.push(fake::anthropic_turn(&["found"], &[], Tokens::default()));
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    s.send("go on");
    let events = idle(&s, &rx);
    let result = events.iter().find_map(|e| match e {
        Event::ToolResult { id, output, is_error } if id == "t2" => Some((output.clone(), *is_error)),
        _ => None,
    });
    let (text, failed) = result.unwrap();
    assert!(!failed && text.contains("found"), "{text}");
    assert_eq!(s.child(&id).unwrap().effective_window(), Some(200_000));
}

#[test]
fn summary_requests_do_not_use_max_turns() {
    assert_eq!(claude_switch_agent::config::DEFAULT_MAX_TURNS, 1000);
    let dir = Dir::new("rejected-limit");
    let model = FakeModel::start(vec![
        step(1, 1000),
        full(),
        fake::anthropic_turn(
            &[r#"{"goal":"checkpoint"}"#],
            &[],
            Tokens { input: 789, output: 12, ..Default::default() },
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.context_window = Some(272_000);
    c.max_turns = 3;
    c.cwd = dir.0.clone();
    c.compaction = Some(Policy::local(Default::default()));
    let (tx, rx) = mpsc::channel();
    let s = Session::open_file(
        "long",
        c,
        &dir.0.join("long.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("work");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert_eq!(model.model_requests().len(), 4);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Calling)).count(), 3);
    assert!(events.iter().any(|e| matches!(e,Event::OtherUsage(u) if u.input==789 && u.output==12)));
}

#[test]
fn a_compaction_refuses_a_history_extended_by_an_older_writer() {
    use claude_switch_agent::history::History;
    use oi_kit_provider_types::conversation::message::Message;

    let dir = Dir::new("compact-two-windows");
    let file = dir.0.join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["first answer"], &[], Tokens::default())]);
    let (a, wake) = session(&model, &file);
    a.send("first prompt");
    idle(&a, &wake);
    let basis = a.version();
    {
        // Older versions of Switch can append without taking the native writer lock.
        let foreign = dir.0.join("exchange.jsonl");
        let (history, _) = History::open(&foreign, "sess-1", &dir.0, "sonnet", Default::default()).unwrap();
        history.message(&Message::user().with_text("second prompt"), None).unwrap();
        history.message(&Message::assistant().with_text("second answer"), None).unwrap();
        drop(history);
        let mut records = std::fs::File::open(foreign).unwrap();
        let mut transcript = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::copy(&mut records, &mut transcript).unwrap();
    }
    let before = std::fs::read(&file).unwrap();
    assert!(a.compact("first summary", basis).unwrap_err().contains("session file changed"));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(a.version(), basis);
    drop(a);
    let (reopened, _) = session(&model, &file);
    let shown = reopened.shown();
    assert!(shown.iter().any(|x| x.kind == ShownKind::Prompt("second prompt".into())));
    assert!(shown.iter().any(|x| x.kind == ShownKind::Answer("second answer".into())));
}

#[test]
fn a_late_title_and_note_do_not_stale_a_reopened_session() {
    use std::io::Write as _;
    let dir = Dir::new("compact-late-title");
    let file = dir.0.join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let (old, wake) = session(&model, &file);
    old.send("Question");
    idle(&old, &wake);
    drop(old);
    let (reopened, _) = session(&model, &file);
    let mut writer = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
    writeln!(writer, "{}", serde_json::json!({"type": "ai-title", "aiTitle": "Title from the old pane"})).unwrap();
    writeln!(writer, "{}", serde_json::json!({
        "type": "native-agent", "op": "note", "message_id": "fixture", "operation": "test", "key": "status", "value": true
    })).unwrap();
    reopened.compact("Summary", reopened.version()).unwrap();
}

#[test]
fn a_compaction_checks_the_end_even_at_the_same_length() {
    let dir = Dir::new("compact-same-length");
    let file = dir.0.join("sess-1.jsonl");
    std::fs::write(&file, b"{\"type\":\"custom-title\",\"customTitle\":\"first\"}\n").unwrap();
    let model = FakeModel::start(Vec::new());
    let (s, _) = session(&model, &file);
    let changed = b"{\"type\":\"custom-title\",\"customTitle\":\"other\"}\n";
    std::fs::write(&file, changed).unwrap();
    assert!(s.compact("stale summary", s.version()).unwrap_err().contains("session file changed"));
    assert_eq!(std::fs::read(&file).unwrap(), changed);
}

#[test]
fn legacy_compaction_recovers_instructions_for_projection_recall_and_undo() {
    use claude_switch_agent::{compaction::compacted, history::History};
    use oi_kit_agent::operation::ConversationEffect;
    use oi_kit_provider_types::conversation::message::Message;
    let dir = Dir::new("legacy");
    let path = dir.0.join("sess-1.jsonl");
    let original = [
        Message::user().with_text("standing rule").with_generated_id_if_missing(),
        Message::assistant().with_text("understood"),
        Message::user().with_text("later request").with_generated_id_if_missing(),
        Message::assistant().with_text("finished"),
    ];
    {
        let (h, _) = History::open(&path, "sess-1", &dir.0, "sonnet", Default::default()).unwrap();
        for m in &original {
            h.message(m, None).unwrap();
        }
        h.change(&ConversationEffect::ReplaceConversation(compacted(
            &original,
            "legacy note: standing rule and understood",
        )))
        .unwrap();
    }
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("lookup", "SessionHistory", serde_json::json!({"start":1}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["ok"], &[], Tokens::default()),
        fake::anthropic_turn(&["again"], &[], Tokens::default()),
    ]);
    let first = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    {
        let (s, wake) = session(&first, &path);
        s.send("continue");
        idle(&s, &wake);
        let wire = first.model_requests()[0].json()["messages"].to_string();
        for phrase in ["standing rule", "understood", "later request", "Your context was compacted."] {
            assert_eq!(wire.matches(phrase).count(), 1);
        }
    }
    let (s, wake) = session(&model, &path);
    s.compact("new note", s.version()).unwrap();
    s.send("continue");
    let events = idle(&s, &wake);
    assert!(model.model_requests()[0].json()["messages"].to_string().contains("standing rule"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolResult{id,output,..} if id=="lookup" && output.contains("standing rule")))
    );
    s.stage_undo(original[2].id.as_ref().unwrap(), false).unwrap();
    s.try_send("new work", s.undo_boundary().as_ref()).unwrap();
    idle(&s, &wake);
    drop(s);
    let (s, _) = session(&model, &path);
    assert!(!s.conversation().messages().iter().any(|m| m.as_concat_text().contains("later request")));
    let wire = model.model_requests()[2].json()["messages"].to_string();
    assert!(wire.contains("standing rule") && !wire.contains("later request"));
}

#[test]
fn a_background_writer_cannot_take_the_final_call_or_fail_its_answer() {
    let dir = Dir::new("last-call");
    let (refused, deferred) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[&"x".repeat(52_000)],
            &[fake::Call("scan", "Glob", serde_json::json!({"pattern":"*.none"}))],
            Tokens { input: 45_000, ..Default::default() },
        ),
        fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["done"], &[], Tokens::default()))),
    ]);
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(272_000);
    c.max_turns = 2;
    let (tx, rx) = mpsc::channel();
    let (started, ready) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    c.compaction = Some(
        Policy::new(
            HardPoint::Claude,
            Arc::new(move |data, _, _| {
                started.send(()).unwrap();
                wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                let result = data.make("", 60_000, |_| panic!("no spare budget"));
                refused.send(result.is_err()).unwrap();
                result
            }),
        )
        .in_background(),
    );
    let s = Session::open_file(
        "long",
        c,
        &dir.0.join("long.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("work");
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    resume.send(()).unwrap();
    assert!(deferred.recv_timeout(Duration::from_secs(10)).unwrap());
    release.send(()).unwrap();
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Calling)).count(), 2);

    // The same sealed part is eligible without another 48K of growth.
    model.push(step(2, 45_000));
    let (release, gate) = mpsc::channel();
    model.push(fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["done"], &[], Tokens::default()))));
    s.send("next");
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    resume.send(()).unwrap();
    assert!(deferred.recv_timeout(Duration::from_secs(10)).unwrap());
    release.send(()).unwrap();
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
}

/// A read of the transcript beside an append is refused. Two in a row once left the part out until
/// the conversation had grown by another 48K.
#[test]
fn a_part_whose_reads_fell_beside_appends_is_still_written() {
    for (lost, in_first_turn) in [(2, 1), (6, 0)] {
        let dir = Dir::new(&format!("lost-reads-{lost}"));
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[&"x".repeat(52_000)],
                &[fake::Call("scan", "Glob", serde_json::json!({"pattern":"*.none"}))],
                Tokens { input: 45_000, ..Default::default() },
            ),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
        ]);
        let written = Arc::new(AtomicUsize::new(0));
        let n = written.clone();
        let policy = Policy::new(
            HardPoint::Claude,
            Arc::new(move |_, _, _| {
                n.fetch_add(1, Ordering::SeqCst);
                Err("one try is enough".into())
            }),
        )
        .in_background();
        let (s, rx) = long(&model, &dir, policy);
        s.lose_part_reads_for_test(lost);
        s.send("work");
        assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
        s.part_ended_for_test();
        assert_eq!(written.load(Ordering::SeqCst), in_first_turn, "{lost} lost");
        s.send("next");
        assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
        s.part_ended_for_test();
        assert_eq!(written.load(Ordering::SeqCst), 1, "{lost} lost");
    }
}

#[test]
fn silent_work_is_evidence_only_for_the_original_destination() {
    let dir = Dir::new("silent");
    std::fs::write(dir.0.join("original.txt"), "finding-in-file").unwrap();
    let read = |id, file, used| {
        fake::anthropic_turn(
            &[],
            &[fake::Call(id, "Read", serde_json::json!({"file_path":file}))],
            Tokens { input: used, ..Default::default() },
        )
    };
    let model = FakeModel::start(vec![
        read("first", "original.txt", 1000),
        fake::anthropic_turn(
            &[],
            &[fake::Call("shell", "Bash", serde_json::json!({"command":"echo private-command"}))],
            Tokens { input: 1000, ..Default::default() },
        ),
        read("second", "missing.txt", 17_000),
        summary_reply("previous-private-marker"),
        step(3, 1000),
        step(4, 17_000),
        step(5, 1000),
        step(6, 17_000),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.context_window = Some(32_000);
    config.cwd = dir.0.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let n = calls.clone();
    config.unattended = Some(claude_switch_agent::config::Unattended(Arc::new(|_, _| "declined".into())));
    config.compaction = Some(Policy::new(
        HardPoint::Claude,
        Arc::new(move |data, own, _| {
            let mut writer = own.unwrap().clone();
            let i = n.fetch_add(1, Ordering::Relaxed);
            match i {
                1 => writer.api_key = Secret::new("different"),
                2 => writer.base_url.push_str("/other"),
                _ => {}
            }
            if i == 0 {
                return data.own("", &writer, &|| false);
            }
            data.make_for(&writer, "", &|| false, |_, input| {
                assert!(input.len() <= 16_000);
                let body: serde_json::Value = serde_json::from_str(input.split_once("\nDATA:\n").unwrap().1).unwrap();
                let evidence = body["evidence"].as_str().unwrap();
                for private in [
                    "private-rule",
                    "original.txt",
                    "finding-in-file",
                    "missing.txt",
                    "File does not exist",
                    "private-command",
                ] {
                    assert!(!evidence.contains(private));
                }
                assert!(!evidence.contains("previous-private-marker"));
                Ok(r#"{"goal":"public-progress"}"#.into())
            })
        }),
    ));
    let s = Session::open_file(
        "silent",
        config,
        &dir.0.join("silent.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("private-rule");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let requests = model.model_requests();
    let private = requests[3].json()["messages"].to_string();
    for finding in
        ["private-rule", "original.txt", "finding-in-file", "missing.txt", "File does not exist", "private-command"]
    {
        assert!(private.contains(finding));
    }
    assert!(requests[4].json()["messages"].to_string().contains("previous-private-marker"));
}

#[test]
fn an_empty_summary_gets_one_clearer_request_and_the_turn_continues() {
    let dir = Dir::new("thin");
    let model = FakeModel::start(vec![
        step(1, 210_000),
        fake::anthropic_turn(
            &[r#"{"goal":"unknown","stands":"Performed calls but files and progress are unknown."}"#],
            &[fake::Call("ignored", "Glob", serde_json::json!({"pattern":"*.none"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&[r#"{"goal":"","stands":"unknown"}"#], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, rx) = long(&model, &dir, Policy::local(Default::default()));
    s.send("standing order");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    assert!(!events.iter().any(|e| matches!(e, Event::ToolCall { id, .. } if id == "ignored")));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[2].json()["messages"].to_string().contains("Extract concrete facts"));
    let wire = requests[3].json()["messages"].to_string();
    assert!(wire.contains("standing order") && wire.contains("*.none"));
    assert!(
        s.shown()
            .iter()
            .any(|m| matches!(&m.kind,ShownKind::Compacted(t) if t == claude_switch_core::compact::THIN_SUMMARY))
    );
}

#[test]
fn a_final_summary_after_a_changed_writer_gets_no_private_background_part() {
    for changed in ["model", "key", "address", "format", "none"] {
        let dir = Dir::new(&format!("changed-{changed}"));
        let (release, gate) = mpsc::channel();
        let mut replies = vec![
            fake::anthropic_turn(
                &[&"a".repeat(72_000)],
                &[fake::Call("scan", "Glob", serde_json::json!({"pattern":"*.none"}))],
                Tokens { input: 45_000, ..Default::default() },
            ),
            fake::Reply::Gate(gate, Box::new(step(2, 210_000))),
        ];
        if changed == "none" {
            replies.push(summary_reply("private-finding"));
        }
        replies.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
        let model = FakeModel::start(replies);
        let (checked, ready) = mpsc::channel();
        let policy = Policy::new(
            HardPoint::Claude,
            Arc::new(move |data, own, _| {
                let mut writer = own.unwrap().clone();
                if data.preparing_parts() {
                    let result = data.own("", &writer, &|| false);
                    assert!(result.is_err());
                    checked.send(()).unwrap();
                    return result;
                }
                match changed {
                    "model" => writer.model.push_str("-other"),
                    "key" => writer.api_key = Secret::new("another-fixture-key"),
                    "address" => writer.base_url.push_str("/other"),
                    "format" => writer.format = Format::OpenAi,
                    _ => {}
                }
                data.make_for(&writer, "", &|| false, |_, input| {
                    assert!(input.contains("You see the assistant's text"));
                    for private in ["private-instruction", "*.none", "private-finding"] {
                        assert!(!input.contains(private));
                    }
                    Ok(r#"{"goal":"public-progress"}"#.into())
                })
            }),
        )
        .in_background();
        let (s, wake) = long(&model, &dir, policy);
        s.send("private-instruction");
        ready.recv_timeout(Duration::from_secs(15)).unwrap();
        release.send(()).unwrap();
        assert!(matches!(idle(&s, &wake).last(), Some(Event::Idle(End::Done))));
        let word = if changed == "none" { "private-finding" } else { "public-progress" };
        assert!(s.shown().iter().any(|m| matches!(&m.kind, ShownKind::Compacted(t) if t.contains(word))));
        assert!(!dir.0.join("long.own.parts").exists());
    }
}
#[test]
fn the_key_stays_out_of_every_summary_request_and_the_saved_session() {
    let dir = Dir::new("key");
    let key = "sk-fixture-key-4701";
    std::fs::write(dir.0.join("settings.json"), format!("{{\"api_key\":\"{key}\"}}")).unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("read", "Read", serde_json::json!({"file_path":"settings.json"}))],
            Tokens { input: 1000, ..Default::default() },
        ),
        fake::anthropic_turn(
            &[&format!("the gateway wants {key}")],
            &[fake::Call("send", "Bash", serde_json::json!({"command": format!("echo {key}")}))],
            Tokens { input: 17_000, ..Default::default() },
        ),
        summary_reply(&format!("carry on without {key}")),
        step(3, 1000),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(key), "sonnet");
    config.context_window = Some(32_000);
    config.cwd = dir.0.clone();
    config.unattended = Some(claude_switch_agent::config::Unattended(Arc::new(|_, _| "declined".into())));
    config.compaction = Some(Policy::local(Default::default()));
    let s = Session::open_file(
        "key",
        config,
        &dir.0.join("key.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("keep the key to yourself");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let requests = model.model_requests();
    let input = requests[2].json()["messages"].to_string();
    assert!(input.contains("Write a checkpoint") && input.contains("keep the key to yourself"));
    assert!(input.contains("echo [key removed]"));
    assert!(!input.contains(key), "the key reached the summary writer");
    let saved = std::fs::read_to_string(dir.0.join("key.jsonl")).unwrap();
    assert!(saved.contains("[key removed]") && !saved.contains(key));
    let note =
        s.conversation().messages().iter().find(|m| m.is_compaction_summary()).map(|m| m.as_concat_text()).unwrap();
    assert!(note.contains("carry on") && !note.contains(key), "{note}");
}

fn summary_reply(finding: &str) -> fake::Reply {
    fake::anthropic_turn(&[&serde_json::json!({"findings": finding}).to_string()], &[], Tokens::default())
}

fn read_step(file: usize, used: u64) -> fake::Reply {
    fake::anthropic_turn(
        &[],
        &[fake::Call(&format!("read-{file}"), "Read", serde_json::json!({"file_path":format!("file-{file}.txt")}))],
        Tokens { input: used, ..Default::default() },
    )
}

fn write_finding(dir: &Dir, file: usize) -> String {
    let marker = format!("finding-{file}-123456");
    std::fs::write(
        dir.0.join(format!("file-{file}.txt")),
        format!(
            "{}
{marker}
{}",
            "ordinary text
"
            .repeat(380),
            "other text
"
            .repeat(420)
        ),
    )
    .unwrap();
    marker
}

fn own_job(model: &FakeModel, dir: &Dir, format: Format) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(format, &model.url, Secret::new("sk-own-job-0123"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(32_000);
    c.compaction = Some(Policy::local(Default::default()));
    let s = Session::open_file(
        "own",
        c,
        &dir.0.join("own.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    (s, rx)
}

#[test]
fn own_summary_sees_the_middle_of_a_long_tool_result() {
    let dir = Dir::new("middle");
    let marker = write_finding(&dir, 0);
    let model = FakeModel::start(vec![
        read_step(0, 17_000),
        summary_reply(&marker),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, rx) = own_job(&model, &dir, Format::Anthropic);
    s.send("Read the file and keep the finding.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert!(model.model_requests()[1].json()["messages"].to_string().contains(&marker));
}

fn refused(status: u16, again: &str, message: &str) -> fake::Reply {
    let kind = if status == 429 { "rate_limit_error" } else { "invalid_request_error" };
    fake::Reply::status_with(
        status,
        &[("x-should-retry", again), ("retry-after", "0")],
        serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}),
    )
}

#[test]
fn a_summary_in_a_turn_waits_for_a_busy_gateway() {
    claude_switch_agent::retry::first_wait_ms(5);
    let dir = Dir::new("busy-summary");
    let marker = write_finding(&dir, 0);
    let mut script = vec![read_step(0, 17_000)];
    script.extend((0..8).map(|_| refused(429, "true", "this key has as many runs as it may have; try again shortly")));
    script.extend([summary_reply(&marker), fake::anthropic_turn(&["done"], &[], Tokens::default())]);
    let model = FakeModel::start(script);
    let (s, rx) = own_job(&model, &dir, Format::Anthropic);
    s.send("Read the file and keep the finding.");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let requests = model.model_requests();
    assert_eq!(requests.len(), 11);
    assert!(requests[2..10].iter().all(|r| r.body == requests[1].body), "the same summary request");
    let waits: Vec<_> =
        events.iter().filter_map(|e| if let Event::Busy(w) = e { Some(w.is_some()) } else { None }).collect();
    assert_eq!((waits.iter().filter(|w| **w).count(), waits.last()), (8, Some(&false)), "{waits:?}");
}

#[test]
fn a_summary_refused_for_good_is_not_sent_again() {
    for (status, why) in
        [(409, "the tool results belong to a different account, route or session"), (429, "no more today")]
    {
        let dir = Dir::new("refused-summary");
        write_finding(&dir, 0);
        let model = FakeModel::start_dynamic({
            let first = std::sync::atomic::AtomicBool::new(true);
            move |_| {
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    read_step(0, 17_000)
                } else {
                    refused(status, "false", why)
                }
            }
        });
        let (s, rx) = own_job(&model, &dir, Format::Anthropic);
        s.send("Read the file and keep the finding.");
        let events = idle(&s, &rx);
        let Some(Event::Idle(End::Failed { message, .. })) = events.last() else { panic!("{events:?}") };
        assert!(message.contains(why), "{status}: {message}");
        assert_eq!(model.model_requests().len(), 2, "{status}");
    }
}

#[test]
fn own_summary_uses_one_request_with_the_last_request_as_prefix() {
    let dir = Dir::new("prefix");
    let step = |id, input| {
        fake::openai_turn(
            &[],
            &[fake::Call(id, "Glob", serde_json::json!({"pattern":"*.none"}))],
            Some(Tokens { input, ..Default::default() }),
        )
    };
    let model = FakeModel::start(vec![
        step("first", 1000),
        step("second", 17_000),
        fake::openai_turn(&[r#"{"findings":"exact prefix"}"#], &[], None),
        fake::openai_turn(&["done"], &[], None),
    ]);
    let (s, rx) = own_job(&model, &dir, Format::OpenAi);
    s.send("Inspect and continue.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 4);
    let (prior, summary) = (requests[1].json(), requests[2].json());
    assert_eq!(prior["tools"].to_string(), summary["tools"].to_string());
    let prior = prior["messages"].as_array().unwrap();
    let summary = summary["messages"].as_array().unwrap();
    assert_eq!(serde_json::to_vec(prior).unwrap(), serde_json::to_vec(&summary[..prior.len()]).unwrap());
    assert!(summary.last().unwrap().to_string().contains("Write a checkpoint"));
}

#[test]
fn ten_long_results_keep_the_first_finding_across_32k_compactions() {
    let dir = Dir::new("findings");
    let mut replies = Vec::new();
    let mut findings = Vec::new();
    for i in 0..10 {
        findings.push(write_finding(&dir, i));
        replies.push(read_step(i, if i % 2 == 1 { 17_000 } else { 9_000 }));
        if i % 2 == 1 {
            replies.push(summary_reply(&findings[i - 1..=i].join("\n")));
        }
    }
    replies.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    let model = FakeModel::start(replies);
    let (s, rx) = own_job(&model, &dir, Format::Anthropic);
    s.send("Read ten files in order. Keep each finding without editing anything.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 16);
    for (i, n) in (2..15).step_by(3).enumerate() {
        let wire = requests[n].json()["messages"].to_string();
        assert!(wire.contains("Write a checkpoint"));
        assert!(findings[..2 * (i + 1)].iter().all(|finding| wire.contains(finding)));
    }
    let log = s.conversation();
    let last = log.messages().iter().rfind(|m| m.is_compaction_summary()).unwrap().as_concat_text();
    assert!(last.contains("## Findings") && findings.iter().all(|finding| last.contains(finding)));
}

#[test]
fn own_summary_length_refusal_splits_results_without_losing_the_middle() {
    let dir = Dir::new("length-fallback");
    let markers = ["middle-check-123456", "tail-check-654321"];
    std::fs::write(
        dir.0.join("file-0.txt"),
        // Two parts for a 32K window's writer, with the app's note after the prompt (#172).
        format!("{}\n{}\n{}\n{}", "ordinary text\n".repeat(600), markers[0], "other text\n".repeat(860), markers[1]),
    )
    .unwrap();
    let model = FakeModel::start(vec![
        read_step(0, 17_000),
        full(),
        summary_reply(markers[0]),
        summary_reply(markers[1]),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, rx) = own_job(&model, &dir, Format::Anthropic);
    s.send("Keep the findings from both files.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 5);
    for (i, marker) in markers.iter().enumerate() {
        let wire = requests[2 + i].json()["messages"].to_string();
        assert!(wire.contains("Conversation excerpt") && wire.contains(marker));
        assert_eq!(requests[2 + i].header("model-gateway-session"), None);
    }
    for i in [0, 1, 4] {
        assert!(requests[i].header("model-gateway-session").is_some());
    }
}

fn seed_archive(path: &Path, folder: &Path, fresh: usize) {
    use oi_kit_provider_types::conversation::message::{Message, MessageMetadata};
    use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};

    let (history, _) =
        claude_switch_agent::history::History::open(path, "archive", folder, "sonnet", Default::default()).unwrap();
    history.message(&Message::user().with_text("Inspect the files."), None).unwrap();
    for i in 0..7 {
        let id = format!("read-{i}");
        let text = if i < 6 {
            format!("expired-raw-result-{i}\n{}", "old ".repeat(10_000))
        } else {
            format!("current-exchange\n{}", "new ".repeat(fresh))
        };
        if i == 6 {
            history
                .message(
                    &Message::user()
                        .with_text("previous-checkpoint")
                        .with_metadata(MessageMetadata::agent_only().with_compaction_summary()),
                    None,
                )
                .unwrap();
        }
        let mut call = CallToolRequestParams::new("Read");
        call.arguments = Some(serde_json::json!({"file_path":"fixture.txt"}).as_object().unwrap().clone());
        history.message(&Message::assistant().with_tool_request(&id, Ok(call)), None).unwrap();
        history
            .message(
                &Message::user().with_tool_response(&id, Ok(CallToolResult::success(vec![ContentBlock::text(text)]))),
                None,
            )
            .unwrap();
    }
}

fn archive_config(dir: &Dir, model: &FakeModel, window: u64) -> Config {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("new-fixture-key"), "sonnet");
    config.cwd = dir.0.clone();
    config.context_window = Some(window);
    config.system_prompt = "Continue the task.".into();
    config
}

fn write_archive(session: &Session, config: &Config) -> Result<claude_switch_agent::compaction::Written, String> {
    let file = config.cwd.join("archive.jsonl");
    let data = claude_switch_core::compact::Handover::read(
        claude_switch_core::sessions::read_transcript(&file).unwrap(),
        "native".into(),
    )
    .unwrap()
    .native(true);
    Policy::local(Default::default()).write(data, session.summary_snapshot().unwrap(), Ok(config), &|| false)
}

fn write_reopened(
    dir: &Dir,
    model: &FakeModel,
    window: u64,
) -> Result<claude_switch_agent::compaction::Written, String> {
    let config = archive_config(dir, model, window);
    let file = dir.0.join("archive.jsonl");
    let session = Session::open_file("archive", config.clone(), &file, Arc::new(|| {})).unwrap();
    write_archive(&session, &config)
}

#[test]
fn snapshot_masks_keys_learned_after_capture_without_rewriting_history() {
    let dir = Dir::new("late-mask");
    let path = dir.0.join("archive.jsonl");
    seed_archive(&path, &dir.0, 20);
    let model = FakeModel::start(vec![summary_reply("found current-exchange")]);
    let config = archive_config(&dir, &model, 32_000);
    let s = Session::open_file("archive", config.clone(), &path, Arc::new(|| {})).unwrap();
    let before = std::fs::read(&path).unwrap();
    let snapshot = s.summary_snapshot().unwrap();
    s.protect_key(&Secret::new("current-exchange"));
    let data = claude_switch_core::compact::Handover::read(
        claude_switch_core::sessions::read_transcript(&path).unwrap(),
        "native".into(),
    )
    .unwrap()
    .native(true);
    let written = Policy::local(Default::default()).write(data, snapshot, Ok(&config), &|| false).unwrap();
    let body = model.model_requests()[0].json().to_string();
    assert!(body.contains("[key removed]") && !body.contains("current-exchange"));
    assert!(written.text.contains("[key removed]") && !written.text.contains("current-exchange"));
    assert!(std::fs::read(&path).unwrap() == before);
}

#[test]
fn reopening_bounds_archive_requests_and_consolidates_the_checkpoint() {
    let dir = Dir::new("archive-bound");
    seed_archive(&dir.0.join("archive.jsonl"), &dir.0, 4_050);
    let body =
        |goal: &str| fake::anthropic_turn(&[&serde_json::json!({"goal":goal}).to_string()], &[], Tokens::default());
    let big = "long progress ".repeat(650);
    let model = FakeModel::start(vec![body(&big), body(&big), body("consolidated-progress")]);
    let written = write_reopened(&dir, &model, 32_000).unwrap();
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].json()["messages"].to_string().contains("previous-checkpoint"));
    assert!(requests[2].json()["messages"].to_string().contains("Consolidate into at most"));
    assert!(written.text.contains("consolidated-progress") && written.text.len() < 2_000);
    // The name is asked for once, with the newest part.
    let titled =
        requests.iter().map(|r| r.json()["messages"].to_string().contains("string field to the object, title"));
    assert_eq!(titled.collect::<Vec<_>>(), [false, true, false]);
    let model = FakeModel::start(vec![body(&big), body(&big), body(&"long progress ".repeat(1_350))]);
    let Err(error) = write_reopened(&dir, &model, 32_000) else {
        panic!("An oversized checkpoint was accepted");
    };
    assert!(error.contains("still exceeds the model's context window"));
    assert_eq!(model.model_requests().len(), 3);
}

#[test]
fn a_smaller_model_gets_findings_and_the_projection() {
    let dir = Dir::new("archive-smaller");
    seed_archive(&dir.0.join("archive.jsonl"), &dir.0, 20);
    let old = FakeModel::start(vec![]);
    let model = FakeModel::start(vec![summary_reply("smaller-window")]);
    let session = Session::open_file(
        "archive",
        archive_config(&dir, &old, 272_000),
        &dir.0.join("archive.jsonl"),
        Arc::new(|| {}),
    )
    .unwrap();
    session.compact("previous-checkpoint\n\n## Findings\n\n> old-destination-fact", session.version()).unwrap();
    let mut config = archive_config(&dir, &model, 8_000);
    config.model = "smaller-sonnet".into();
    let session = session.reopen_file(config.clone(), Arc::new(|| {}), None).unwrap();
    let written = write_archive(&session, &config).unwrap();
    assert!(written.text.contains("smaller-window"));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 1);
    let wire = requests[0].json()["messages"].to_string();
    assert!(wire.contains("previous-checkpoint") && wire.contains("current-exchange"));
    assert!(wire.contains("old-destination-fact") && written.text.contains("old-destination-fact"));
    assert!(!(0..5).any(|i| wire.contains(&format!("expired-raw-result-{i}"))));
}

#[test]
fn findings_survive_reopening_with_a_new_live_sign_in() {
    use claude_switch_agent::chatgpt::{Grant, Signed};
    let dir = Dir::new("signed-findings");
    let model = FakeModel::start(vec![fake::responses_turn(&["done"], &[], Tokens::default())]);
    let file = dir.0.join("archive.jsonl");
    seed_archive(&file, &dir.0, 20);
    let config = || {
        let mut config = archive_config(&dir, &model, 32_000);
        config.format = Format::Responses;
        config.signed = Some(Signed::new(
            Grant {
                client_id: "fixture-client".into(),
                access: "fixture-access-token".into(),
                refresh: "fixture-refresh-token".into(),
                id_token: None,
                expires_at: i64::MAX,
                scope: String::new(),
                email: None,
            },
            format!("{}/unused", model.url),
            |_| {},
        ));
        config
    };
    {
        let session = Session::open_file("archive", config(), &file, Arc::new(|| {})).unwrap();
        session.compact("checkpoint\n\n## Findings\n\n> sign-in-finding", session.version()).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    let session = Session::open_file(
        "archive",
        config(),
        &file,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    session.send("Continue from the checkpoint.");
    assert!(matches!(idle(&session, &rx).last(), Some(Event::Idle(End::Done))));
    assert!(model.model_requests()[0].json().to_string().contains("sign-in-finding"));
}

#[test]
fn a_pasted_findings_heading_stays_in_the_verbatim_prompt() {
    let dir = Dir::new("pasted-findings");
    let file = dir.0.join("archive.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default()), summary_reply("fact")]);
    let config = archive_config(&dir, &model, 32_000);
    let (tx, rx) = mpsc::channel();
    let s = Session::open_file(
        "archive",
        config.clone(),
        &file,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    let pasted = "Before\n## Findings\npasted-only\nAfter";
    s.send(pasted);
    idle(&s, &rx);
    let data = claude_switch_core::compact::Handover::read(
        claude_switch_core::sessions::read_transcript(&file).unwrap(),
        "native".into(),
    )
    .unwrap()
    .native(false);
    let written =
        Policy::local(Default::default()).write(data, s.summary_snapshot().unwrap(), Ok(&config), &|| false).unwrap();
    let (summary, context) = written.text.split_once("## User prompts (verbatim)").unwrap();
    assert!(summary.contains("> fact") && !summary.contains("pasted-only"));
    assert!(context.contains(pasted));
}

#[test]
fn findings_overflow_stays_searchable_and_preserves_internal_spaces() {
    let dir = Dir::new("findings-limit");
    let file = dir.0.join("archive.jsonl");
    seed_archive(&file, &dir.0, 20);
    let latest = format!(
        "src/MyFile.rs\n{}",
        (0..550).map(|i| format!("recent-{i:03} {}\n", "details ".repeat(6))).collect::<String>()
    );
    let model = FakeModel::start(vec![
        summary_reply(&latest),
        fake::anthropic_turn(
            &[],
            &[fake::Call("find-old", "SessionHistory", serde_json::json!({"query":"oldest-needle"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let config = archive_config(&dir, &model, 32_000);
    let (tx, rx) = mpsc::channel();
    let s = Session::open_file(
        "archive",
        config.clone(),
        &file,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.compact("checkpoint\n\n## Findings\n\n>  src/MyFile.rs  \n> src/My File.rs\n> oldest-needle", s.version())
        .unwrap();
    let written = write_archive(&s, &config).unwrap();
    assert!(written.text.contains("Earlier findings in this session's history:"));
    assert!(written.text.contains("Search for them with SessionHistory."));
    assert!(written.text.contains("recent-000"));
    assert!(!written.text.contains("oldest-needle"));
    assert_eq!(model.model_requests().len(), 1);
    s.compact_written(&written, s.version()).unwrap();
    s.send("Find the old finding.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let result = model.model_requests()[2].json()["messages"].to_string();
    assert!(result.contains("tool_result") && result.contains("oldest-needle"));
}

#[test]
fn five_context_windows_budget_the_checkpoint_before_sending() {
    use oi_kit_provider_types::conversation::message::Message;
    for (window, point, answer) in [
        (None, 32_000, 4096),
        (Some(8_000), 4_000, 2000),
        (Some(32_000), 16_000, 4096),
        (Some(200_000), 136_000, 4096),
        (Some(1_000_000), 800_000, 4096),
    ] {
        let dir = Dir::new(&format!("checkpoint-window-{point}"));
        let file = dir.0.join("archive.jsonl");
        {
            let (history, _) =
                claude_switch_agent::history::History::open(&file, "archive", &dir.0, "sonnet", Default::default())
                    .unwrap();
            history.message(&Message::user().with_text("Check the configuration."), None).unwrap();
            history.message(&Message::assistant().with_text("The configuration is valid."), None).unwrap();
        }
        let model = FakeModel::start(vec![summary_reply("one finding")]);
        let mut config = archive_config(&dir, &model, window.unwrap_or(64_000));
        config.context_window = window;
        assert_eq!(running_point(HardPoint::Claude, window), Some(point));
        let s = Session::open_file("archive", config.clone(), &file, Arc::new(|| {})).unwrap();
        assert!(write_archive(&s, &config).unwrap().text.contains("one finding"));
        let requests = model.model_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].json()["max_tokens"], answer);
    }
}

#[test]
fn a_part_that_fails_twice_cannot_be_saved_as_covered() {
    let dir = Dir::new("archive-failed");
    seed_archive(&dir.0.join("archive.jsonl"), &dir.0, 4_050);
    let empty = || fake::anthropic_turn(&[r#"{"goal":"unknown"}"#], &[], Tokens::default());
    let model = FakeModel::start(vec![summary_reply("first-part"), empty(), empty()]);
    let file = dir.0.join("archive.jsonl");
    let before = std::fs::read(&file).unwrap();
    let Err(error) = write_reopened(&dir, &model, 32_000) else {
        panic!("An unanswered part was treated as covered");
    };
    assert!(error.contains("A summary part returned no usable fields after two attempts"));
    assert_eq!(model.model_requests().len(), 3);
    assert!(std::fs::read(&file).unwrap() == before);
}

#[test]
fn private_findings_survive_an_outside_checkpoint_without_leaving_the_tab() {
    let dir = Dir::new("outside-between");
    let model = FakeModel::start(vec![
        step(1, 17_000),
        summary_reply("first-private-fact"),
        step(2, 1_000),
        step(3, 17_000),
        step(4, 1_000),
        step(5, 17_000),
        summary_reply("later-private-fact"),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let sequence = AtomicUsize::new(0);
    let policy = Policy::new(
        HardPoint::Tokens(16_000),
        Arc::new(move |data, own, stopped| {
            if sequence.fetch_add(1, Ordering::Relaxed) == 1 {
                data.make("", 60_000, |prompt| {
                    assert!(!prompt.contains("first-private-fact"));
                    Ok(r#"{"goal":"outside-checkpoint"}"#.into())
                })
            } else {
                data.own("", own.unwrap(), stopped)
            }
        }),
    );
    let (s, rx) = long(&model, &dir, policy);
    s.send("Check the work.");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let log = s.conversation();
    let notes: Vec<_> =
        log.messages().iter().filter(|m| m.is_compaction_summary()).map(|m| m.as_concat_text()).collect();
    assert_eq!(notes.len(), 3);
    assert!(notes[1].contains("outside-checkpoint") && notes[1].contains("first-private-fact"));
    assert!(notes[2].contains("later-private-fact") && notes[2].contains("first-private-fact"));
}

#[test]
fn overflow_lowers_claimed_million_window_splits_only_refused_range_and_retries_once() {
    let dir = Dir::new("million-overflow");
    // Build a prompt (~96K chars) that spans exactly 2 initial summary excerpts at the 60K PART_CHARS
    // budget: Part 1 succeeds, Part 2 overflows and splits into 2 halves, while Part 1 is NEVER re-sent!
    let part1_marker = "FIRST_HALF_FACT_ALPHA";
    let part2_marker = "SECOND_HALF_FACT_BETA";
    let body_a = format!("{part1_marker}\n{}", "alpha-line-0123456789\n".repeat(2_200));
    let body_b = format!("{part2_marker}\n{}", "beta-line-9876543210\n".repeat(2_200));
    let model = FakeModel::start(vec![
        // 1. Step 1 reports usage below the 400K point.
        step(1, 180_000),
        // 2. Step 2 is refused by the backend despite the 1,000,000-token claim.
        full(),
        // 3. Cached-prefix summary attempt overflows -> falls back to excerpt range queue.
        fake::error(true, 400, "invalid_request_error", "prompt is too long: input exceeds limit"),
        // 4. Excerpt Part 1 summary succeeds (paid!).
        summary_reply("kept-part-1"),
        // 5. Excerpt Part 2 summary overflows -> ONLY Part 2 must split (Part 1 must NOT be repeated!).
        fake::error(true, 400, "invalid_request_error", "prompt is too long: input exceeds limit"),
        // 6 & 7. Split halves of Part 2 succeed.
        summary_reply("kept-part-2a"),
        summary_reply("kept-part-2b"),
        // 8. Single retry after compaction returns the final answer.
        fake::anthropic_turn(&["recovered"], &[], Tokens { input: 12_000, output: 100, ..Default::default() }),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new(KEY), "sonnet[1m]");
    c.cwd = dir.0.clone();
    c.context_window = Some(1_000_000);
    c.compaction = Some(Policy::local(claude_switch_core::compact::Preferences {
        auto_point: HardPoint::Tokens(400_000),
        ..Default::default()
    }));
    let s = Session::open_file(
        "million",
        c,
        &dir.0.join("million.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send(format!("{body_a}\n{body_b}"));
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let lowered = events.iter().find_map(|e| match e {
        Event::ContextWindowLowered { window, previous, .. } => Some((*window, *previous)),
        _ => None,
    });
    let (window, previous) = lowered.expect("must emit ContextWindowLowered");
    assert_eq!(previous, Some(1_000_000));
    assert!((1_024..180_000).contains(&window), "lowered window={window}");
    assert_eq!(s.effective_window(), Some(window));
    // Verify exact request count: 2 initial + 1 cached-prefix overflow + 1 paid Part 1
    // + 1 refused Part 2 + 2 split halves + 1 final retry = 8.
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 8, "Part 1 must never be re-sent when Part 2 splits; got {} requests", reqs.len());
    // Part 1 marker appears in summary request #4, NOT in split requests #6 or #7.
    let summary_part1 = reqs[3].json().to_string();
    let split_left = reqs[5].json().to_string();
    let split_right = reqs[6].json().to_string();
    assert!(summary_part1.contains(part1_marker), "request 4 summarizes part 1");
    assert!(
        !split_left.contains(part1_marker) && !split_right.contains(part1_marker),
        "part 1 must not be re-summarized"
    );
    // Final answer is specifically "recovered" and compaction preserves both paid summaries in order.
    let shown = s.shown();
    let compacted = shown.iter().find_map(|x| match &x.kind {
        ShownKind::Compacted(text) => Some(text.as_str()),
        _ => None,
    });
    let compacted = compacted.expect("compaction summary must be recorded");
    assert!(
        compacted.contains("kept-part-1") && compacted.contains("kept-part-2a") && compacted.contains("kept-part-2b"),
        "compacted summary must preserve paid part 1 and split part 2 halves: {compacted}"
    );
    assert!(
        shown.iter().any(|x| matches!(&x.kind, ShownKind::Answer(t) if t == "recovered")),
        "final retried answer must be `recovered`"
    );
}

#[test]
fn non_anthropic_context_refusal_wording_triggers_lower_compact_and_retry() {
    let dir = Dir::new("openai-overflow-wording");
    let model = FakeModel::start(vec![
        fake::openai_turn(
            &[],
            &[fake::Call("c1", "Glob", serde_json::json!({"pattern":"*.none"}))],
            Some(Tokens { input: 150_000, output: 50, ..Default::default() }),
        ),
        // Wording that oi-kit does not map to ContextLengthExceeded (comes back as Other/RequestFailed).
        fake::error(false, 400, "invalid_request_error", "Request too large: maximum context length is 128000 tokens."),
        fake::openai_turn(&["recovered-openai"], &[], Some(Tokens { input: 9_000, output: 20, ..Default::default() })),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::OpenAi, &model.url, Secret::new(KEY), "gpt-test");
    c.cwd = dir.0.clone();
    c.context_window = Some(1_000_000);
    c.compaction = Some(counted(Default::default()));
    let s = Session::open_file(
        "openai-overflow",
        c,
        &dir.0.join("openai.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("go");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let lowered = s.effective_window().expect("effective window lowered");
    assert!((1_024..=128_000).contains(&lowered), "lowered={lowered}");
    assert!(events.iter().any(|e| matches!(e, Event::ContextWindowLowered { window, .. } if *window == lowered)));
}

/// A gateway's limit on the bytes of a request comes back as HTTP 413. It gets one summary and one
/// retry, but says nothing about the model's window.
#[test]
fn a_request_too_large_answer_compacts_and_retries_but_keeps_the_window() {
    let dir = Dir::new("http-413");
    let model = FakeModel::start(vec![
        step(1, 25_000),
        fake::error(true, 413, "request_too_large", "Request exceeds the maximum size"),
        fake::anthropic_turn(&["recovered"], &[], Tokens { input: 9_000, output: 20, ..Default::default() }),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new(KEY), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(200_000);
    let summaries = Arc::new(AtomicUsize::new(0));
    c.compaction = Some(counted(summaries.clone()));
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let s = Session::open_file("http-413", c, &dir.0.join("http-413.jsonl"), wake).unwrap();
    s.send("go");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert_eq!((summaries.load(Ordering::SeqCst), model.model_requests().len()), (1, 3));
    assert_eq!(s.effective_window(), Some(200_000));
    assert!(!events.iter().any(|e| matches!(e, Event::ContextWindowLowered { .. })), "{events:?}");
}

#[test]
fn b7_automatic_partwise_compaction_retries_only_failed_part_and_never_restarts_paid_parts() {
    // 1. Transient error on Part 2 during automatic threshold compaction retries ONLY Part 2
    //    (Part 1 is paid once and NEVER re-sent!).
    let dir = Dir::new("b7-partwise-transient");
    let part1_marker = "B7_TURKISH_PART_ONE_ÖĞRENCİ_ÇALIŞMA";
    let part2_marker = "B7_TURKISH_PART_TWO_ŞEHİR_ÇÖZÜM";
    let body_a = format!("{part1_marker}\n{}", "öğrenci çalışmaları-0123456789\n".repeat(1_400));
    let body_b = format!("{}\n{part2_marker}", "şehir çözümleri-9876543210\n".repeat(1_400));
    let prompt = format!("{body_a}\n{body_b}");
    let file = dir.0.join("b7.jsonl");

    let model = FakeModel::start(vec![
        // 1. Step 1 reports high token usage above threshold -> triggers automatic compaction (`allow_retry = true`).
        step(1, 20_000),
        // 2. Cached-prefix attempt overflows -> enters part-wise compaction.
        fake::error(true, 400, "invalid_request_error", "prompt is too long: input exceeds limit"),
        // 3. Part 1 succeeds (PAID!).
        summary_reply("b7-paid-part-1"),
        // 4. Part 2 hits a non-context error (403 so oi-kit's HTTP client does not multiply retries)
        //    -> evidence.rs must retry ONLY Part 2 once, NOT Part 1!
        fake::error(true, 403, "permission_error", "temporary writer failure"),
        // 5. Part 2 retry succeeds.
        summary_reply("b7-paid-part-2"),
        // 6. Post-compaction turn finishes cleanly.
        fake::anthropic_turn(&["b7-done"], &[], Tokens { input: 2_000, output: 50, ..Default::default() }),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(100_000);
    c.compaction = Some(Policy::local(claude_switch_core::compact::Preferences {
        auto_point: HardPoint::Tokens(12_000),
        ..Default::default()
    }));
    let s = Session::open_file(
        "b7-transient-ok",
        c,
        &file,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send(prompt.clone());
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 6, "expected 6 requests total (no full restart); got {}", reqs.len());
    let part1_hits = reqs.iter().skip(2).take(3).filter(|r| r.json().to_string().contains(part1_marker)).count();
    assert_eq!(part1_hits, 1, "Part 1 must be sent EXACTLY ONCE even when Part 2 retries");
    let part2_hits = reqs.iter().skip(2).take(3).filter(|r| r.json().to_string().contains(part2_marker)).count();
    assert_eq!(part2_hits, 2, "Part 2 should be tried once and retried once in place");

    // 2. If Part 2 fails BOTH its initial try and its single in-place retry, the outer summarizer
    //    MUST NOT restart from scratch and re-send Part 1.
    let dir2 = Dir::new("b7-partwise-fail");
    let file2 = dir2.0.join("b7-fail.jsonl");
    let model2 = FakeModel::start(vec![
        step(1, 20_000),
        fake::error(true, 400, "invalid_request_error", "prompt is too long: input exceeds limit"),
        summary_reply("b7-paid-part-1"),
        fake::error(true, 403, "permission_error", "temporary writer failure"),
        fake::error(true, 403, "permission_error", "temporary writer failure"),
    ]);
    let (tx2, rx2) = mpsc::channel();
    let mut c2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    c2.cwd = dir2.0.clone();
    c2.context_window = Some(100_000);
    c2.compaction = Some(Policy::local(claude_switch_core::compact::Preferences {
        auto_point: HardPoint::Tokens(12_000),
        ..Default::default()
    }));
    let s2 = Session::open_file(
        "b7-transient-fail",
        c2,
        &file2,
        Arc::new(move || {
            let _ = tx2.send(());
        }),
    )
    .unwrap();
    s2.send(prompt);
    let events2 = idle(&s2, &rx2);
    assert!(matches!(events2.last(), Some(Event::Idle(End::Failed { .. }))), "{events2:?}");
    let reqs2 = model2.model_requests();
    let req_summary: Vec<_> = reqs2
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let s = r.json().to_string();
            format!("#{i}(len={},p1={},p2={})", s.len(), s.contains(part1_marker), s.contains(part2_marker))
        })
        .collect();
    assert_eq!(
        reqs2.len(),
        5,
        "failing Part 2 twice must stop without restarting compaction; got {}: {req_summary:?}",
        reqs2.len()
    );
    let part1_hits2 = reqs2.iter().skip(2).filter(|r| r.json().to_string().contains(part1_marker)).count();
    assert_eq!(part1_hits2, 1, "Part 1 must NEVER be re-sent on Part 2 failure");
}

/// A session on a 1M window whose history is really about 350,000 tokens after its first answer.
fn wide(model: &FakeModel, dir: &Dir, point: u64, n: Arc<AtomicUsize>) -> (Session, mpsc::Receiver<()>) {
    let write = move || Ok(format!("checkpoint{}", n.fetch_add(1, Ordering::Relaxed)));
    wide_as(Format::Anthropic, model, dir, point, "", write)
}

fn wide_as(
    format: Format,
    model: &FakeModel,
    dir: &Dir,
    point: u64,
    system: &str,
    write: impl Fn() -> Result<String, String> + Send + Sync + 'static,
) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(format, &model.url, Secret::new("k"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(1_000_000);
    if !system.is_empty() {
        c.system_prompt = system.into();
    }
    c.compaction = Some(Policy::new(HardPoint::Tokens(point), Arc::new(move |_, _, _| write())));
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    (Session::open_file("wide", c, &dir.0.join("wide.jsonl"), wake).unwrap(), rx)
}

fn big(tokens: usize, used: u64) -> fake::Reply {
    fake::anthropic_turn(
        &[&"a".repeat(tokens * 3)],
        &[fake::Call("call-1", "Glob", serde_json::json!({"pattern":"*.none"}))],
        Tokens { input: used, ..Default::default() },
    )
}

fn told(used: u64) -> fake::Reply {
    fake::anthropic_turn(&["done"], &[], Tokens { input: used, ..Default::default() })
}

#[test]
fn a_history_shortened_below_the_session_is_summarized_before_it_is_back() {
    // The process behind the endpoint writes its own summary at about 360,000 tokens.
    let dir = Dir::new("shortened");
    let model = FakeModel::start(vec![big(350_000, 350_000), step(2, 60_000), step(3, 45_000), told(46_000)]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = wide(&model, &dir, 400_000, n.clone());
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 1);
    assert_eq!(model.model_requests().len(), 4);

    // It does so in a turn's last answer, and the whole history is back with the next message.
    let dir = Dir::new("returned");
    let model = FakeModel::start(vec![big(350_000, 350_000), told(60_000), step(2, 351_000), told(45_000)]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = wide(&model, &dir, 400_000, n.clone());
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 0);
    s.send("more");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 1);
}

#[test]
fn the_old_size_after_a_summary_does_not_end_a_chat_whose_request_is_small() {
    let dir = Dir::new("old-size");
    let model =
        FakeModel::start(vec![step(1, 410_000), step(2, 411_000), step(3, 412_000), step(4, 45_000), told(46_000)]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = wide(&model, &dir, 400_000, n.clone());
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 1);
}

#[test]
fn the_usage_of_two_calls_added_up_is_not_the_size_of_the_context() {
    let dir = Dir::new("added-up");
    let model = FakeModel::start(vec![big(110_000, 110_000), step(2, 226_000), step(3, 117_000), told(118_000)]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = wide(&model, &dir, 200_000, n.clone());
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 0);
}

#[test]
fn a_summary_in_a_turn_ends_the_process_that_waits_for_its_results() {
    // The gateway continues the waiting process when a request ends in tool results alone, and
    // begins a new one when the user's words follow them.
    let dir = Dir::new("new-process");
    let model = FakeModel::start(vec![step(1, 410_000), step(2, 45_000), told(46_000), told(47_000)]);
    let (s, rx) = wide(&model, &dir, 400_000, Default::default());
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    s.send("more");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let sent: Vec<_> =
        model.model_requests().iter().map(|r| r.json()["messages"].as_array().unwrap().clone()).collect();
    let go_on = claude_switch_agent::compaction::GO_ON;
    assert!(!sent[0].iter().any(|m| m.to_string().contains(go_on)));
    let last = sent[1].last().unwrap();
    let blocks = last["content"].as_array().unwrap();
    assert_eq!((last["role"].as_str(), blocks.last().unwrap()["text"].as_str()), (Some("user"), Some(go_on)));
    let at = sent[1].iter().map(serde_json::Value::to_string).collect::<String>();
    assert!(at.find("\"tool_result\"").unwrap() < at.find(go_on).unwrap());
    // The later requests keep it in place, and end in their results alone: they go on in the new process.
    for later in &sent[2..] {
        assert_eq!(later.iter().filter(|m| m.to_string().contains(go_on)).count(), 1);
        assert!(later[sent[1].len() - 1].to_string().contains(go_on));
    }
    assert!(!sent[2].last().unwrap().to_string().contains(go_on));
}

#[test]
fn an_early_summary_that_fails_does_not_end_a_turn_with_room() {
    let dir = Dir::new("early-fails");
    let model = FakeModel::start(vec![big(350_000, 350_000), step(2, 60_000), step(3, 61_000), told(62_000)]);
    let n = Arc::new(AtomicUsize::new(0));
    let tries = n.clone();
    let write = move || {
        tries.fetch_add(1, Ordering::Relaxed);
        Err("unavailable".to_owned())
    };
    let (s, rx) = wide_as(Format::Anthropic, &model, &dir, 400_000, "", write);
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(model.model_requests().len(), 4);
    assert_eq!(n.load(Ordering::Relaxed), 2, "one summary with its retry, not one at every step");
}

#[test]
fn a_chat_whose_request_really_stays_large_still_ends_after_two_summaries() {
    let dir = Dir::new("really-large");
    let model = FakeModel::start(vec![step(1, 410_000), step(2, 405_000), step(3, 405_000)]);
    // About 330,000 tokens that no summary can take away.
    let system = "fixed ".repeat(165_000);
    let (s, rx) = wide_as(Format::Anthropic, &model, &dir, 400_000, &system, || Ok("checkpoint".into()));
    s.send("work");
    let events = idle(&s, &rx);
    assert!(
        matches!(events.last(), Some(Event::Idle(End::Failed { message, .. })) if message.contains("Two summaries in a row"))
    );
    assert_eq!(model.model_requests().len(), 3);
}

#[test]
fn a_chat_completions_request_after_a_summary_ends_in_a_new_prompt() {
    let dir = Dir::new("new-process-openai");
    let call = fake::Call("call-1", "Glob", serde_json::json!({"pattern":"*.none"}));
    let used = Tokens { input: 410_000, ..Default::default() };
    let model = FakeModel::start(vec![
        fake::openai_turn(&[], &[call], Some(used)),
        fake::openai_turn(&["done"], &[], Some(Tokens { input: 45_000, ..Default::default() })),
    ]);
    let (s, rx) = wide_as(Format::OpenAi, &model, &dir, 400_000, "", || Ok("checkpoint".into()));
    s.send("work");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let request = model.model_requests()[1].json();
    let messages = request["messages"].as_array().unwrap();
    let (last, earlier) = messages.split_last().unwrap();
    assert_eq!(last["role"], "user");
    assert!(last["content"].to_string().contains(claude_switch_agent::compaction::GO_ON));
    assert_eq!(earlier.last().unwrap()["role"], "tool");
}

/// The window the settings give is followed while idle, but it does not undo a lower one learned
/// from a refusal, and the next turn's client has the limits of the window in use.
#[test]
fn a_learned_window_outlasts_the_same_settings_and_the_client_follows_a_new_one() {
    let dir = Dir::new("learned-window");
    let done = |text: &str| fake::anthropic_turn(&[text], &[], Tokens { input: 900, output: 20, ..Default::default() });
    let model = FakeModel::start(vec![step(1, 180_000), full(), done("recovered"), done("small")]);
    let (tx, rx) = mpsc::channel();
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new(KEY), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(1_000_000);
    c.compaction = Some(counted(Default::default()));
    let s = Session::open_file(
        "learned",
        c,
        &dir.0.join("learned.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("go");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let learned = s.effective_window().unwrap();
    assert!(learned < 1_000_000, "{learned}");
    assert!(s.follow_context_window(Some(1_000_000)));
    assert_eq!(s.effective_window(), Some(learned), "the settings say what they said before");
    assert!(s.follow_context_window(Some(30_000)));
    assert_eq!(s.effective_window(), Some(30_000));
    s.send("again");
    idle(&s, &rx);
    let requests = model.model_requests();
    assert_eq!(requests.last().unwrap().json()["max_tokens"], 10_000, "a third of the window in use");
}

/// A part of a summary that the service refuses for good is not sent a second time.
#[test]
fn a_summary_refused_for_good_is_sent_once() {
    let dir = Dir::new("refused-part");
    let refused = fake::Reply::status_with(
        409,
        &[("x-should-retry", "false")],
        serde_json::json!({"type": "error", "error": {"type": "invalid_request_error", "message": "another session"}}),
    );
    let model = FakeModel::start(vec![step(1, 20_000), refused, summary_reply("never asked for")]);
    let (tx, rx) = mpsc::channel();
    // Not a short key: an error is hidden whole for one, and with it that this is not to be sent again.
    let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("sk-test-key-0123"), "sonnet");
    c.cwd = dir.0.clone();
    c.context_window = Some(100_000);
    c.compaction = Some(Policy::local(claude_switch_core::compact::Preferences {
        auto_point: HardPoint::Tokens(12_000),
        ..Default::default()
    }));
    let s = Session::open_file(
        "refused-part",
        c,
        &dir.0.join("refused.jsonl"),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("go");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Failed { .. }))), "{events:?}");
    assert_eq!(model.model_requests().len(), 2, "{events:?}");
}

#[test]
fn each_initial_excerpt_has_a_request_before_recovery_attempts() {
    let dir = Dir::new("long-archive");
    seed_archive(&dir.0.join("archive.jsonl"), &dir.0, 110_000);
    let model = FakeModel::start((0..64).map(|_| summary_reply("one finding")).collect());
    let written = write_reopened(&dir, &model, 32_000).unwrap();
    assert!(written.text.contains("one finding"));
    assert!(model.model_requests().len() > 24);
}

#[test]
fn switch_adds_local_git_records_after_the_outside_writer_returns() {
    let dir = Dir::new("local-facts");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").current_dir(&dir.0).args(args).output().unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-b", "topic/private-record"]);
    git(&["-c", "user.name=Local", "-c", "user.email=local@example.com", "commit", "--allow-empty", "-m", "initial"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("git", "Bash", serde_json::json!({"command":"git worktree list --porcelain"}))],
            Tokens { input: 210_000, ..Default::default() },
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let hash = commit.clone();
    let policy = Policy::new(
        HardPoint::Tokens(16_000),
        Arc::new(move |data, _, _| {
            data.make("", 60_000, |input| {
                assert!(!input.contains(&hash) && !input.contains("topic/private-record"));
                Ok(r#"{"goal":"outside-checkpoint"}"#.into())
            })
        }),
    );
    let (s, rx) = long(&model, &dir, policy);
    s.send("Inspect the repository");
    while !s.is_asking() {
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    s.answer("git", Answer::Once);
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let history = s.conversation();
    let text = history.messages().iter().find(|m| m.is_compaction_summary()).unwrap().as_concat_text();
    assert!(
        text.contains("outside-checkpoint")
            && text.contains("topic/private-record")
            && text.contains(&commit)
            && text.contains("Worktree"),
        "{text}"
    );
}

#[test]
fn switch_adds_local_running_ids_without_sending_them_to_the_writer() {
    let dir = Dir::new("running-facts");
    let ask = || {
        fake::anthropic_turn(
            &[],
            &[fake::Call("b", "Bash", serde_json::json!({"command":"echo test"}))],
            Tokens::default(),
        )
    };
    let wait = if cfg!(windows) { "Start-Sleep -Seconds 60" } else { "sleep 60" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call(
                "bg",
                "Bash",
                serde_json::json!({"command":wait,"description":"Local sleeper","run_in_background":true}),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(
            &[],
            &[fake::Call(
                "task",
                "Task",
                serde_json::json!({"description":"Local reviewer","prompt":"check","run_in_background":true}),
            )],
            Tokens::default(),
        ),
        ask(),
        ask(),
        fake::anthropic_turn(&["waiting"], &[], Tokens::default()),
    ]);
    let policy = Policy::new(
        HardPoint::Tokens(400_000),
        Arc::new(|data, _, _| {
            data.make("", 60_000, |request| {
                assert!(
                    !request.contains("Local sleeper")
                        && !request.contains("Local reviewer")
                        && !request.contains("bash_1")
                );
                Ok(r#"{"goal":"public summary"}"#.into())
            })
        }),
    );
    let (s, rx) = long(&model, &dir, policy.clone());
    s.send("Inspect");
    let wait_for = |check: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check() {
            assert!(Instant::now() < deadline);
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
    };
    wait_for(&|| s.is_asking());
    s.answer("bg", Answer::Once);
    wait_for(&|| s.is_asking() && s.children().iter().any(|c| !c.asks.is_empty()));
    s.answer("b", Answer::Reject);
    wait_for(&|| !s.is_running() && !s.is_asking());
    let id = s.children()[0].id.clone();
    let shell = s.shells()[0].id.clone();
    let file = dir.0.join("long.jsonl");
    let data = claude_switch_core::compact::Handover::read(
        claude_switch_core::sessions::read_transcript(&file).unwrap(),
        "native".into(),
    )
    .unwrap()
    .native(true);
    let snapshot = s.summary_snapshot().unwrap();
    let owner = snapshot.owner().clone();
    let summary = policy.write(data, snapshot, Ok(&owner), &|| false).unwrap();
    s.stop();
    s.end_shells();
    assert!(summary.text.contains(&id) && summary.text.contains(&shell), "{}", summary.text);
}

#[test]
fn clearing_a_million_token_window_during_a_step_keeps_the_running_point() {
    let dir = Dir::new("clear-running");
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::Reply::Gate(gate, Box::new(step(1, 305_000))),
        fake::anthropic_turn(&["Continued"], &[], Tokens::default()),
    ]);
    let n = Arc::new(AtomicUsize::new(0));
    let (s, rx) = long(&model, &dir, counted(n.clone()));
    s.set_context_window(Some(1_000_000));
    s.send("work");
    let deadline = Instant::now() + Duration::from_secs(10);
    while model.model_requests().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    s.set_context_window(None);
    release.send(()).unwrap();
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    assert_eq!(n.load(Ordering::Relaxed), 0);
    assert!(s.conversation().last().unwrap().as_concat_text().contains("Continued"));
    assert!(s.follow_context_window(None));
    assert_eq!(s.effective_window(), Some(1_000_000));
}

#[test]
fn a_missing_window_does_not_erase_a_subagents_last_window() {
    let dir = Dir::new("keep-child-window");
    let model = FakeModel::start(vec![]);
    let (s, _) = unknown_window(&dir, &model);
    s.set_subagent_windows(Some(1_000_000), [("known".into(), 240_000)].into());
    s.set_subagent_windows(None, Default::default());
    assert_eq!(s.subagent_window("known"), Some(240_000));
    assert_eq!(s.subagent_window("unknown"), None);
}

#[test]
fn repeated_summaries_save_the_last_answer_and_close_every_call() {
    use claude_switch_agent::fake::Call;
    use serde_json::json;
    let dir = Dir::new("summary-stop");
    let last = fake::anthropic_turn(
        &["Last answer."],
        &[
            Call("blocked1", "Write", json!({"file_path":"never","content":"no"})),
            Call("blocked2", "Glob", json!({"pattern":"*"})),
        ],
        Tokens { input: 17_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![
        step(1, 17_000),
        step(2, 17_000),
        last,
        fake::anthropic_turn(&["Back."], &[], Tokens::default()),
    ]);
    let policy = || Policy::new(HardPoint::Tokens(16_000), Arc::new(|_, _, _| Ok("checkpoint".into())));
    let (s, rx) = long(&model, &dir, policy());
    s.send("work");
    let events = idle(&s, &rx);
    assert!(matches!(events.last(), Some(Event::Idle(End::Failed { .. }))), "{events:?}");
    assert_eq!(model.model_requests().len(), 3);
    assert!(!dir.0.join("never").exists());
    let check = |s: &Session| {
        assert!(s.conversation().messages().iter().any(|m| m.as_concat_text().contains("Last answer.")));
        assert!(s.shown().iter().any(|m| matches!(&m.kind, ShownKind::Error(t) if t.contains("stopped") && t.contains("summaries") && t.contains("larger window"))));
        assert!(!s.is_asking());
    };
    check(&s);
    drop(s);
    let (s, rx) = long(&model, &dir, policy());
    check(&s);
    s.send("Next message");
    assert!(matches!(idle(&s, &rx).last(), Some(Event::Idle(End::Done))));
    let next = model.model_requests()[3].json()["messages"].to_string();
    for call in ["blocked1", "blocked2"] {
        assert_eq!(next.matches(call).count(), 2, "{next}");
    }
    assert!(next.contains("Next message"));
}

#[test]
fn running_child_takes_a_new_window_but_keeps_it_when_missing() {
    let dir = Dir::new("running-child-window");
    let (release, gate) = mpsc::channel();
    let answer = || fake::anthropic_turn(&["done"], &[], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("job", "Task", serde_json::json!({"description":"Look","prompt":"Look","model":"known"}))],
            Tokens::default(),
        ),
        fake::Reply::Gate(gate, Box::new(answer())),
        answer(),
    ]);
    let (s, rx) = unknown_window(&dir, &model);
    s.send("look");
    let deadline = Instant::now() + Duration::from_secs(15);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let child = s.child(&s.children()[0].id).unwrap();
    assert_eq!(child.effective_window(), Some(200_000));
    s.set_subagent_windows(None, [("known".to_string(), 110_000)].into());
    assert_eq!(child.effective_window(), Some(110_000));
    s.set_subagent_windows(None, Default::default());
    assert_eq!(child.effective_window(), Some(110_000));
    release.send(()).unwrap();
    idle(&s, &rx);
}

#[test]
fn reopened_history_waits_for_the_first_answer_before_background_parts() {
    let dir = Dir::new("first-answer");
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[&"a".repeat(140_000)], &[], Tokens { input: 40_000, ..Default::default() }),
        fake::Reply::Gate(gate, Box::new(step(2, 90_000))),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let writes = Arc::new(AtomicUsize::new(0));
    {
        let (s, wake) = long(&model, &dir, counted(writes.clone()));
        s.send("Save this.");
        assert!(matches!(idle(&s, &wake).last(), Some(Event::Idle(End::Done))));
    }
    let (s, wake) = long(&model, &dir, counted(writes.clone()).in_background());
    s.send("Continue.");
    let deadline = Instant::now() + Duration::from_secs(15);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < deadline);
        let _ = wake.recv_timeout(Duration::from_millis(20));
    }
    s.part_ended_for_test();
    let before = writes.load(Ordering::Relaxed);
    release.send(()).unwrap();
    assert!(matches!(idle(&s, &wake).last(), Some(Event::Idle(End::Done))));
    s.part_ended_for_test();
    assert_eq!(before, 0, "the restored history alone started a writer");
    assert_eq!(writes.load(Ordering::Relaxed), 1, "the next step may prepare a part");
}
