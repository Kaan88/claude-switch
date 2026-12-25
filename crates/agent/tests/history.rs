//! N2: the JSONL history. Written in Claude Code's record shape, read back to the same
//! conversation, append only, and readable by Switch's transcript reader and handover.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_agent::history::History;
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use claude_switch_core::transcript::{ItemKind, Reader};
use oi_kit_provider_types::conversation::message::Message;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("cs-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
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

fn json(c: &oi_kit_provider_types::conversation::Conversation) -> serde_json::Value {
    serde_json::to_value(c.messages()).unwrap()
}

#[test]
fn a_session_reopens_where_it_was() {
    let dir = Dir::new("reopen");
    let file = dir.0.join("native").join("sess-1.jsonl");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &["first answer, ", "in pieces"],
            &[],
            Tokens { input: 900, output: 12, cache_read: 800, cache_write: 50 },
        ),
        fake::anthropic_turn(&["second"], &[], Tokens::default()),
    ]);
    let before = {
        let (s, wake) = session(&model, &file);
        s.send("hello");
        idle(&s, &wake);
        s.conversation()
    };
    assert_eq!(before.len(), 3, "the prompt, the note of the date and branch, the answer");
    let (s, wake) = session(&model, &file);
    assert_eq!(json(&s.conversation()), json(&before));
    // It goes on from there: the second request carries the first turn.
    s.send("again");
    idle(&s, &wake);
    let body = model.model_requests()[1].json();
    let text = body["messages"].to_string();
    assert!(text.contains("first answer, in pieces") && text.contains("hello"), "{text}");

    // The assistant record carries Claude Code's usage, the cached part apart.
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|record| record["uuid"].is_string())
        .collect();
    let first_answer = lines.iter().find(|l| l["type"] == "assistant").unwrap();
    assert_eq!(first_answer["message"]["usage"]["cache_read_input_tokens"], 800);
    assert_eq!(first_answer["message"]["usage"]["input_tokens"], 900, "Claude Code counts input without the cache");
    assert_eq!(first_answer["message"]["content"][0]["text"], "first answer, in pieces");
    assert_eq!(lines[1]["parentUuid"], lines[0]["uuid"]);
}

#[test]
fn the_file_is_only_ever_appended_to() {
    let dir = Dir::new("append");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["one"], &[], Tokens::default()),
        fake::anthropic_turn(&["two"], &[], Tokens::default()),
    ]);
    let (s, wake) = session(&model, &file);
    s.send("a");
    idle(&s, &wake);
    let first = std::fs::read(&file).unwrap();
    s.send("b");
    idle(&s, &wake);
    let second = std::fs::read(&file).unwrap();
    assert!(second.len() > first.len());
    assert_eq!(&second[..first.len()], &first[..], "earlier records unchanged");
}

#[test]
fn a_last_line_cut_short_is_dropped_not_fatal() {
    let dir = Dir::new("torn");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["kept"], &[], Tokens::default())]);
    {
        let (s, wake) = session(&model, &file);
        s.send("a");
        idle(&s, &wake);
    }
    let mut bytes = std::fs::read(&file).unwrap();
    bytes.extend_from_slice(br#"{"type":"user","message":{"role":"user","content":"cut sh"#);
    std::fs::write(&file, &bytes).unwrap();
    let (history, conversation) =
        History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    assert_eq!(conversation.len(), 3, "the prompt, its note and the answer");
    // The next record starts on a line of its own.
    history.message(&Message::user().with_text("after").with_generated_id_if_missing(), None).unwrap();
    drop(history);
    let (_, again) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    assert_eq!(again.len(), 4);
}

fn tool_turn(history: &History) {
    let mut call = CallToolRequestParams::new("Bash");
    call = call.with_arguments(serde_json::json!({"command": "cargo test"}).as_object().unwrap().clone());
    let mut edit = CallToolRequestParams::new("Edit");
    edit = edit.with_arguments(
        serde_json::json!({"file_path": "/w/src/lib.rs", "old_string": "a", "new_string": "b"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let messages = [
        Message::user().with_text("Fix the failing test please").with_generated_id_if_missing(),
        Message::assistant()
            .with_text("Running the tests first.")
            .with_tool_request("call-1", Ok(call))
            .with_generated_id_if_missing(),
        Message::user()
            .with_tool_response("call-1", Ok(CallToolResult::success(vec![ContentBlock::text("1 failed")])))
            .with_generated_id_if_missing(),
        Message::assistant().with_tool_request("call-2", Ok(edit)).with_generated_id_if_missing(),
        Message::user()
            .with_tool_response("call-2", Ok(CallToolResult::error(vec![ContentBlock::text("declined")])))
            .with_generated_id_if_missing(),
        Message::assistant().with_text("Done: the test passes now.").with_generated_id_if_missing(),
    ];
    for m in &messages {
        history.message(m, None).unwrap();
    }
}

#[test]
fn tool_calls_and_results_round_trip() {
    let dir = Dir::new("tools");
    let file = dir.0.join("s.jsonl");
    let (history, _) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    tool_turn(&history);
    let (locked, _) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    assert!(locked.message(&Message::user().with_text("blocked"), None).is_err());
    drop(history);
    let (_, read) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    assert_eq!(read.len(), 6);
    let tool_result = &serde_json::to_value(&read.messages()[4]).unwrap();
    assert!(tool_result.to_string().contains("declined"));
    assert!(tool_result.to_string().contains("\"isError\":true"), "{tool_result}");
}

#[test]
fn changing_models_transfers_the_file_writer() {
    let dir = Dir::new("model-writer");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["done"], &[], Tokens::default())]);
    let (old, _) = session(&model, &file);
    let config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "claude-sonnet-4-5");
    let (tx, rx) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let new = old.reopen_file(config, wake, None).unwrap();
    old.send("must stay closed");
    new.send("use the new writer");
    idle(&new, &rx);
    assert_eq!(model.model_requests().len(), 1);
    assert_eq!(model.model_requests()[0].json()["model"], "claude-sonnet-4-5");
    assert!(!std::fs::read_to_string(&file).unwrap().contains("must stay closed"));
}

/// What a goal's reviewer cost is in the file once it answered, whoever has the file then: the
/// session that asked, or the one that replaced it. A window shows it once.
#[test]
fn a_reviews_cost_is_recorded_once_when_the_reviewer_answers() {
    const ID: &str = "claude-sonnet-4-5";
    let review = || {
        let tokens = Tokens { input: 10_000, output: 1000, ..Tokens::default() };
        fake::anthropic_turn(&["met"], &[], tokens)
    };
    let config = |model: &FakeModel, id: &str| Config::new(Format::Anthropic, &model.url, Secret::new("k"), id);
    let quiet = || -> claude_switch_agent::Wake { Arc::new(|| {}) };
    // What a window shows that starts now.
    let shown = |s: &Session| s.opening_cost().0 + s.take_review_cost_nanos();
    let mut price = None;
    for case in ["close", "replaced after", "replaced during", "replaced twice during", "failed change during"] {
        let dir = Dir::new(&format!("review-cost-{}", case.replace(' ', "-")));
        let file = dir.0.join("s.jsonl");
        let (release, gate) = mpsc::channel();
        let during = case.ends_with("during");
        let reply = if during { fake::Reply::Gate(gate, Box::new(review())) } else { review() };
        let model = FakeModel::start(vec![reply]);
        let mut s = Session::open_file("sess-1", config(&model, ID), &file, quiet()).unwrap();
        let permit = s.begin_review().unwrap().unwrap();
        let reviewer = s.reviewer();
        let asked = std::thread::spawn(move || permit.complete(&reviewer, "Review.", "{}").unwrap());
        let change = |s: &Session, id: &str| s.reopen_file(config(&model, id), quiet(), None).unwrap();
        if during {
            let deadline = Instant::now() + Duration::from_secs(20);
            while model.model_requests().is_empty() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            if case == "failed change during" {
                s.history_file().unwrap().fail_reopen_for_test(true);
                assert!(s.reopen_file(config(&model, "sonnet"), quiet(), None).is_err());
                s.history_file().unwrap().fail_reopen_for_test(false);
            } else {
                s = change(&s, "sonnet");
            }
            if case == "replaced twice during" {
                s = change(&s, "opus");
            }
            release.send(()).unwrap();
        }
        asked.join().unwrap();
        if case == "replaced after" {
            s = change(&s, "sonnet");
        }
        let now = shown(&s);
        assert!(now > 0, "{case}: nothing is shown");
        assert_eq!(now, *price.get_or_insert(now), "{case}: shown once");
        assert_eq!(s.take_review_cost_nanos(), 0, "{case}");
        // Closed at once. Nothing but the session had to look at it.
        s.close();
        drop(s);
        let s = Session::open_file("sess-1", config(&model, ID), &file, quiet()).unwrap();
        assert_eq!(shown(&s), now, "{case}: after closing");
        let records = std::fs::read_to_string(&file).unwrap().matches("\"native-cost\"").count();
        assert_eq!(records, 1, "{case}");
    }
}

#[test]
fn switchs_transcript_reader_sees_prompts_answers_and_tool_cards() {
    let dir = Dir::new("reader");
    let file = dir.0.join("s.jsonl");
    let (history, _) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    tool_turn(&history);
    let reader = Reader::open(&file, 1 << 20).unwrap();
    let kinds: Vec<&ItemKind> = reader.items().map(|(_, item)| &item.kind).collect();
    assert!(
        kinds.iter().any(|k| matches!(k, ItemKind::Prompt { text, .. } if text == "Fix the failing test please")),
        "{kinds:#?}"
    );
    assert!(
        kinds.iter().any(
            |k| matches!(k, ItemKind::Assistant { markdown, .. } if markdown.contains("Done: the test passes now."))
        )
    );
    let tools: Vec<&str> = kinds
        .iter()
        .filter_map(|k| if let ItemKind::Tool { name, .. } = k { Some(name.as_str()) } else { None })
        .collect();
    assert_eq!(tools, ["Bash", "Edit"], "{kinds:#?}");
}

#[test]
fn the_handover_reads_prompts_files_and_commands() {
    use std::io::Write as _;
    let dir = Dir::new("handover");
    let file = dir.0.join("s.jsonl");
    let (history, _) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    history.message(&Message::user().with_text("Before the torn line"), None).unwrap();
    std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{\"type\":\"torn\xff\n").unwrap();
    tool_turn(&history);
    let reader = Reader::open(&file, 1 << 20).unwrap();
    assert!(reader.items().any(|(_, item)| matches!(&item.kind, ItemKind::Assistant { markdown, .. } if markdown.contains("Done: the test passes now."))));
    let session = claude_switch_core::sessions::read_transcript(&file).expect("a session");
    let handover = claude_switch_core::compact::Handover::read(session, "native".into()).unwrap();
    let mut seen = String::new();
    let markdown = handover
        .make("", claude_switch_core::compact::PART_CHARS, |body| {
            seen.push_str(body);
            Ok(r#"{"goal":"fix the test"}"#.into())
        })
        .unwrap();
    assert!(seen.contains("Running the tests first") && seen.contains("Done: the test passes now."), "{seen}");
    assert!(markdown.contains("Fix the failing test please"), "{markdown}");
    assert!(markdown.contains("/w/src/lib.rs"), "{markdown}");
    assert!(markdown.contains("cargo test"), "{markdown}");
}

#[test]
fn both_readers_keep_the_message_before_a_misplaced_replacement() {
    use std::io::Write as _;
    let dir = Dir::new("misplaced-replacement");
    let file = dir.0.join("s.jsonl");
    let (history, _) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    history.message(&Message::user().with_text("Keep this exchange"), None).unwrap();
    let intended = std::fs::metadata(&file).unwrap().len();
    history.message(&Message::assistant().with_text("Another window answered"), None).unwrap();
    let mut writer = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
    writeln!(
        writer,
        "{}",
        serde_json::json!({
            "type": "native-agent", "op": "replace", "conversation": [], "replacesAt": intended
        })
    )
    .unwrap();

    drop(history);
    let (_, replay) = History::open(&file, "sess-1", Path::new("/w"), "sonnet", Default::default()).unwrap();
    assert_eq!(replay.len(), 2);
    let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
    let handover = claude_switch_core::compact::Handover::read(session, "native".into()).unwrap();
    let mut included = false;
    handover
        .make("", claude_switch_core::compact::PART_CHARS, |body| {
            included |= body.contains("Another window answered");
            Ok(r#"{"goal":"test the transcript"}"#.into())
        })
        .unwrap();
    assert!(included);
}

#[test]
fn a_session_closed_while_asking_asks_again_when_reopened() {
    let dir = Dir::new("reopen-ask");
    let file = dir.0.join("s.jsonl");
    let call = fake::Call("w1", "Bash", serde_json::json!({"command": "echo hi"}));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[call], Tokens::default()),
        fake::anthropic_turn(&["ran it"], &[], Tokens::default()),
    ]);
    {
        let (s, wake) = session(&model, &file);
        s.send("run it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(s.is_asking() && !s.is_running()) {
            assert!(Instant::now() < deadline);
            let _ = wake.recv_timeout(Duration::from_millis(50));
        }
    }
    let (s, wake) = session(&model, &file);
    assert!(s.is_asking() && !s.is_running());
    let asks: Vec<_> = s.drain().into_iter().filter(|e| matches!(e, Event::Ask { .. })).collect();
    assert!(matches!(&asks[..], [Event::Ask { id, name, .. }] if id == "w1" && name == "Bash"), "{asks:?}");
    s.answer("w1", claude_switch_agent::Answer::Once);
    let events = idle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { output, .. } if output.contains("hi"))),
        "{events:?}"
    );
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn explicit_close_keeps_unanswered_permission_question_for_reopen() {
    for round in 0..5 {
        let dir = Dir::new(&format!("explicit-close-ask-{round}"));
        let file = dir.0.join("s.jsonl");
        let call = fake::Call("w1", "Bash", serde_json::json!({"command": "echo hi"}));
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[call], Tokens::default()),
            fake::anthropic_turn(&["ran it"], &[], Tokens::default()),
        ]);
        let (s, wake) = session(&model, &file);
        s.send("run it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(s.is_asking() && !s.is_running()) {
            assert!(Instant::now() < deadline);
            let _ = wake.recv_timeout(Duration::from_millis(50));
        }
        // Hold `s` across explicit close() (just like a slow summary worker holding Arc<Session>).
        s.close();
        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(100));

        let (reopened, wake2) = session(&model, &file);
        assert!(
            reopened.is_asking() && !reopened.is_running(),
            "round {round}: explicit close must keep unanswered permission ask for reopen"
        );
        let asks: Vec<_> = reopened.drain().into_iter().filter(|e| matches!(e, Event::Ask { .. })).collect();
        assert!(matches!(&asks[..], [Event::Ask { id, name, .. }] if id == "w1" && name == "Bash"), "{asks:?}");
        reopened.answer("w1", claude_switch_agent::Answer::Once);
        let events = idle(&reopened, &wake2);
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult { output, .. } if output.contains("hi"))),
            "{events:?}"
        );
        assert_eq!(model.model_requests().len(), 2);
        drop(reopened);
        drop(s);
    }
}

#[test]
fn immediate_reopen_after_close_waits_for_close_and_stays_writable() {
    let dir = Dir::new("immediate-reopen");
    let file = dir.0.join("s.jsonl");
    let cmd = if cfg!(windows) {
        "Write-Output ('REOPEN_AFTER_' + 'CLOSE_OUT'); Set-Content -Path 'started' -Value '1'; Start-Sleep -Seconds 30"
    } else {
        "printf 'REOPEN_AFTER_%s\\n' CLOSE_OUT; touch started; sleep 30"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call(
                "bg1",
                "Bash",
                serde_json::json!({"command": cmd, "run_in_background": true, "description": "bg"}),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Started."], &[], Tokens::default()),
    ]);
    let open_in = || {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.0.clone();
        config.claude_home = None;
        (Session::open_file("sess-1", config, &file, wake).unwrap(), rx)
    };
    let (s, wake) = open_in();
    s.send("start bg");
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.is_running() || s.is_asking() || !dir.0.join("started").exists() {
        if s.is_asking() {
            s.answer("bg1", claude_switch_agent::Answer::Once);
        }
        assert!(Instant::now() < deadline, "bg shell did not start");
        let _ = wake.recv_timeout(Duration::from_millis(20));
    }

    // Close explicitly and reopen IMMEDIATELY without waiting for background close!
    s.close();
    let (reopened, _wake2) = open_in();
    assert!(
        reopened.writer_status().is_ok(),
        "immediate reopen after close must wait for close and acquire the writer, got: {:?}",
        reopened.writer_status()
    );
    assert!(
        reopened
            .shells()
            .iter()
            .any(|sh| sh.id == "bash_1"
                && matches!(sh.ended, Some((claude_switch_agent::tools::shells::Ending::Lost, _)))),
        "reopened conversation must see the completed close record: {:?}",
        reopened.shells()
    );
    assert!(
        std::fs::read_to_string(&file).unwrap().contains("REOPEN_AFTER_CLOSE_OUT"),
        "reopened history must include checkpointed background output"
    );

    // Real contention by another live writer (not closing) must still open read-only promptly.
    let started = Instant::now();
    let (reader, _wake3) = open_in();
    assert!(started.elapsed() < Duration::from_secs(1), "real contention must not stall waiting on close");
    assert!(reader.writer_status().is_err(), "second live reader must stay read-only");
    drop(reader);
    drop(reopened);
    drop(s);
}

#[test]
fn a_picture_goes_to_the_model_and_round_trips_in_claude_codes_shape() {
    let dir = Dir::new("picture");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["a red dot"], &[], Tokens::default())]);
    let prompt = claude_switch_agent::Prompt {
        text: "What is this?".into(),
        pictures: vec![("image/png".into(), "iVBORw0KGgo=".into())],
    };
    let before = {
        let (s, wake) = session(&model, &file);
        s.send(prompt);
        idle(&s, &wake);
        s.conversation()
    };
    let body = model.model_requests()[0].json();
    let content = &body["messages"][0]["content"];
    assert_eq!(content[0]["text"], "What is this?", "{body}");
    assert_eq!(content[1]["type"], "image", "{body}");
    assert_eq!(content[1]["source"]["data"], "iVBORw0KGgo=", "{body}");
    let first = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|r| r["type"] == "user")
        .unwrap();
    assert_eq!(first["message"]["content"][1]["source"]["media_type"], "image/png", "{first}");
    let (s, _) = session(&model, &file);
    assert_eq!(json(&s.conversation()), json(&before));
    let shown = s.shown();
    assert_eq!(shown[0].pictures, vec![("image/png".to_owned(), "iVBORw0KGgo=".to_owned())]);
    assert_eq!(s.shown_text()[0].pictures, vec![("image/png".to_owned(), String::new())]);
    // Switch's own reader sees the picture on the prompt.
    let reader = Reader::open(&file, 1 << 20).unwrap();
    let pictures = reader.items().find_map(|(_, i)| match &i.kind {
        ItemKind::Prompt { pictures, .. } => Some(pictures.len()),
        _ => None,
    });
    assert_eq!(pictures, Some(1));
}

#[test]
fn picture_history_follows_custom_and_catalogue_model_support() {
    let dir = Dir::new("switch-pictures");
    let file = dir.0.join("session.jsonl");
    std::fs::write(dir.0.join("picture.png"), b"\x89PNG\r\n\x1a\nfixture").unwrap();
    let read = fake::Call("read-picture", "Read", serde_json::json!({"file_path": "picture.png"}));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[read], Tokens::default()),
        fake::anthropic_turn(&["Both pictures received."], &[], Tokens::default()),
        fake::anthropic_turn(&["Gateway alias."], &[], Tokens::default()),
        fake::anthropic_turn(&["Unknown catalogue model."], &[], Tokens::default()),
        fake::openai_turn(&["Text received."], &[], Some(Tokens::default())),
    ]);
    let (tx, rx) = mpsc::channel();
    let wake: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let mut vision = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "claude-sonnet-4-5");
    vision.cwd = dir.0.clone();
    let session = Session::open_file("pictures", vision, &file, wake.clone()).unwrap();
    session.send(claude_switch_agent::Prompt {
        text: "Read the other picture.".into(),
        pictures: vec![("image/png".into(), "iVBORw0KGgo=".into())],
    });
    idle(&session, &rx);
    let before = model.model_requests()[1].json().to_string();
    assert_eq!(before.matches("\"type\":\"image\"").count(), 2);

    let mut alias = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet[1m]");
    alias.cwd = dir.0.clone();
    let session = session.reopen_file(alias.clone(), wake.clone(), None).unwrap();
    session.send("Continue with the gateway alias.");
    idle(&session, &rx);
    assert_eq!(model.model_requests()[2].json().to_string().matches("\"type\":\"image\"").count(), 2);
    alias.catalogue_provider = Some("anthropic".into());
    let session = session.reopen_file(alias, wake.clone(), None).unwrap();
    session.send("Continue with the catalogue provider.");
    idle(&session, &rx);
    let catalogue = model.model_requests()[3].json().to_string();
    assert_eq!(catalogue.matches("[image omitted: this provider takes no pictures]").count(), 2);
    assert!(!catalogue.contains("iVBORw0KGgo"));

    // The fake endpoint accepts a catalogue fixture with an explicit text-only input modality.
    let mut words = Config::new(Format::OpenAi, &model.url, Secret::new("k"), "text-embedding-3-small");
    words.cwd = dir.0.clone();
    assert_eq!(claude_switch_agent::probe::takes_pictures(words.catalogue(), &words.model), Some(false));
    let session = session.reopen_file(words, wake, None).unwrap();
    session.send("Keep going.");
    idle(&session, &rx);
    let after = model.model_requests()[4].json().to_string();
    assert_eq!(after.matches("[image omitted: this provider takes no pictures]").count(), 2);
    assert!(!after.contains("iVBORw0KGgo"));
    assert!(std::fs::read_to_string(file).unwrap().contains("iVBORw0KGgo="));
}

#[test]
fn a_session_names_itself_once_from_the_first_prompt() {
    let dir = Dir::new("title");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
        fake::anthropic_turn(&["Title: \"Fix the lexer's number parsing\"."], &[], Tokens::default()),
    ]);
    let (s, wake) = session(&model, &file);
    assert_eq!(s.title(), None);
    s.send("the lexer reads 1e5 as two tokens, fix it");
    idle(&s, &wake);
    s.name_itself();
    s.name_itself(); // asked once
    let deadline = Instant::now() + Duration::from_secs(20);
    let title = loop {
        if let Some(Event::Title(t)) = s.drain().into_iter().find(|e| matches!(e, Event::Title(_))) {
            break t;
        }
        assert!(Instant::now() < deadline);
        let _ = wake.recv_timeout(Duration::from_millis(100));
    };
    assert_eq!(title, "Fix the lexer's number parsing");
    assert_eq!(s.title().as_deref(), Some("Fix the lexer's number parsing"));

    // One request with no tools, the first prompt in it, and outside the conversation: the
    // gateway keeps the conversation's process only for requests that name it.
    let requests = model.model_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("model-gateway-session"), Some("sess-1"));
    assert_eq!(requests[1].header("model-gateway-session"), None);
    let body = requests[1].json();
    assert!(body["tools"].as_array().is_none_or(|t| t.is_empty()), "{body}");
    assert!(body["messages"].to_string().contains("reads 1e5 as two tokens"));

    // Saved as Claude Code's ai-title: Switch's reader shows it, and a reopened session keeps it.
    let read = claude_switch_core::sessions::read_transcript(&file).unwrap();
    assert_eq!(read.title, "Fix the lexer's number parsing");
    drop(s);
    let (s, _wake) = session(&model, &file);
    assert_eq!(s.title().as_deref(), Some("Fix the lexer's number parsing"));
    s.name_itself();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(model.model_requests().len(), 2, "a titled session asks no more");
}

#[test]
fn a_rename_wins_over_the_models_title() {
    let dir = Dir::new("rename");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![]);
    {
        let (h, _) = History::open(&file, "sess-1", Path::new("/tmp"), "sonnet", Default::default()).unwrap();
        h.set_title("From the model").unwrap();
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(f, r#"{{"type":"custom-title","customTitle":"My name","sessionId":"sess-1"}}"#)
        })
        .unwrap();
    let (s, _wake) = session(&model, &file);
    assert_eq!(s.title().as_deref(), Some("My name"));
}

#[test]
fn every_turn_names_its_conversation_to_the_gateway_in_both_formats() {
    let dir = Dir::new("session-header");
    for format in [Format::Anthropic, Format::OpenAi] {
        let turn = |t: &str| match format {
            Format::Anthropic => fake::anthropic_turn(&[t], &[], Tokens::default()),
            Format::OpenAi => fake::openai_turn(&[t], &[], None),
            Format::Responses => fake::responses_turn(&[t], &[], Tokens::default()),
        };
        let model = FakeModel::start(vec![turn("one"), turn("two")]);
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let config = Config::new(format, &model.url, Secret::new("k"), "sonnet");
        let file = dir.0.join(format!("{format:?}.jsonl"));
        let s = Session::open_file("ses_01 odd/id", config, &file, wake).unwrap();
        s.send("a");
        idle(&s, &rx);
        s.send("b");
        idle(&s, &rx);
        let requests = model.model_requests();
        assert_eq!(requests.len(), 2);
        for r in &requests {
            assert_eq!(r.header("model-gateway-session"), Some("ses_01-odd-id"), "{format:?}");
        }
    }
}

/// A model that starts a background command for "run" and one more for "run again", and answers
/// whatever else it is told.
fn starts_commands() -> FakeModel {
    let start = |id: &str| {
        let input = serde_json::json!({"command": "echo built", "run_in_background": true});
        fake::anthropic_turn(&[], &[fake::Call(id, "Bash", input)], Tokens::default())
    };
    FakeModel::start_dynamic(move |request| {
        let messages = request.json()["messages"].to_string();
        match (messages.contains("run again"), messages.contains("\"c2\""), messages.contains("\"c1\"")) {
            (true, false, _) => start("c2"),
            (false, _, false) => start("c1"),
            _ => fake::anthropic_turn(&["Good."], &[], Tokens::default()),
        }
    })
}

/// Until `count` commands have ended and the session rests.
fn commands_ended(s: &Session, wake: &mpsc::Receiver<()>, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.is_running() || s.shells().iter().filter(|sh| sh.ended.is_some()).count() < count {
        for event in s.drain() {
            if let Event::Ask { id, .. } = event {
                s.answer(&id, claude_switch_agent::Answer::Once);
            }
        }
        assert!(Instant::now() < deadline, "{:?}", s.shells());
        let _ = wake.recv_timeout(Duration::from_millis(20));
    }
}

/// One record of background work that cannot be read costs that record only.
#[test]
fn an_unreadable_work_record_does_not_keep_the_session_from_opening() {
    use claude_switch_agent::tools::shells::Ending;

    let dir = Dir::new("unreadable-work");
    let file = dir.0.join("s.jsonl");
    let model = starts_commands();
    let (s, wake) = session(&model, &file);
    s.send("run");
    commands_ended(&s, &wake, 1);
    let before = s.shells();
    drop(s);

    let saved = std::fs::read_to_string(&file).unwrap();
    let work = saved.lines().rfind(|l| l.contains("\"op\":\"work\"")).unwrap();
    let mut record: serde_json::Value = serde_json::from_str(work).unwrap();
    let mut lines = String::new();
    // A later state of work whose end was read, work of which nothing else is known, and no work
    // at all.
    record["item"]["end"] = "in a way of a later version".into();
    lines += &format!("{record}\n");
    record["item"]["id"] = "bash_7".into();
    record["item"]["call"] = serde_json::Value::Null;
    lines += &format!("{record}\n");
    record["item"] = "nothing".into();
    lines += &format!("{record}\n");
    std::fs::write(&file, saved + &lines).unwrap();

    let (s, wake) = session(&model, &file);
    s.writer_status().unwrap();
    assert_eq!(s.shells(), before, "only what is known of background work is shown");
    assert!(matches!(before[0].ended, Some((Ending::Exit(0), _))), "{before:?}");
    // The number of the unreadable one is taken: the model may have been told of it.
    s.send("run again");
    commands_ended(&s, &wake, 2);
    let ids: Vec<_> = s.shells().into_iter().map(|sh| sh.id).collect();
    assert_eq!(ids, ["bash_1", "bash_8"]);
    let asked: String = model.model_requests().iter().map(|r| r.json().to_string()).collect();
    assert!(!asked.contains("bash_7") && !asked.contains("could not be recovered"), "{asked}");
    // Nothing of the conversation is unread, so a summary may take its place.
    s.compact("what was done", s.version()).unwrap();
}

/// The end of a command was saved and cannot be read: whether it did its work is not known, and
/// the model is told that instead of being told to run it again.
#[test]
fn work_whose_end_cannot_be_read_is_not_told_as_lost() {
    use claude_switch_agent::tools::shells::Ending;

    for how in ["a later version", "torn", "without an id", "no other record"] {
        let dir = Dir::new("unreadable-end");
        let file = dir.0.join("s.jsonl");
        let model = starts_commands();
        let (s, wake) = session(&model, &file);
        s.send("run");
        commands_ended(&s, &wake, 1);
        drop(s);

        // The file as it was when the end had just been saved: the model was not told of it yet.
        let saved = std::fs::read_to_string(&file).unwrap();
        let is_work = |line: &str| line.contains("\"op\":\"work\"");
        let end = saved.lines().position(|l| is_work(l) && l.contains("\"Exit\":0")).unwrap();
        // A quick command can end before the answer that names it is saved.
        let started = saved.lines().position(|l| l.contains("with ID: bash_1")).unwrap();
        let mut lines: Vec<String> = saved.lines().take(end.max(started) + 1).map(str::to_owned).collect();
        let last = lines.remove(end);
        lines.retain(|l| !l.contains("task-notification"));
        let mut record: serde_json::Value = serde_json::from_str(&last).unwrap();
        lines.push(match how {
            "torn" => last[..last.len() / 2].to_owned(),
            "a later version" => {
                record["item"]["end"] = serde_json::json!([{"Paused": "for a while"}, 1]);
                record.to_string()
            }
            _ => {
                record["item"] = "nothing".into();
                record.to_string()
            }
        });
        if how == "no other record" {
            let nothing = lines.pop().unwrap();
            lines.retain(|l| !is_work(l));
            lines.push(nothing);
        }
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        let asked_before = model.model_requests().len();

        let (s, wake) = session(&model, &file);
        s.writer_status().unwrap();
        let known = usize::from(how != "no other record");
        let ends: Vec<_> = s.shells().into_iter().map(|sh| sh.ended.map(|(how, _)| how)).collect();
        assert_eq!(ends, vec![Some(Ending::Unread); known], "{how}");
        // Told with the next message. The conversation names the number, whatever became of the records.
        s.send("run again");
        commands_ended(&s, &wake, known + 1);
        assert_eq!(s.shells().last().unwrap().id, "bash_2", "{how}");
        let asked: String = model.model_requests()[asked_before..].iter().map(|r| r.json().to_string()).collect();
        assert_eq!(asked.contains("of its result cannot be read"), known == 1, "{how}: {asked}");
        assert_eq!(asked.contains("Do not simply start it again"), known == 1, "{how}: {asked}");
        assert!(!asked.contains("could not be recovered"), "{how}: {asked}");
        drop(s);
        // The next opening says the same, though the record was saved again meanwhile.
        let (s, _wake) = session(&model, &file);
        assert_eq!(s.shells().len(), known + 1, "{how}");
        assert!(known == 0 || matches!(s.shells()[0].ended, Some((Ending::Unread, _))), "{how}: {:?}", s.shells());
    }
}

#[test]
fn repeated_new_subject_updates_only_automatic_titles_without_a_call() {
    for custom in [false, true] {
        let dir = Dir::new("subject");
        let file = dir.0.join("s.jsonl");
        let model = FakeModel::start((0..8).map(|_| fake::anthropic_turn(&["done"], &[], Tokens::default())).collect());
        {
            let (h, _) = History::open(&file, "sess-1", Path::new("/tmp"), "sonnet", Default::default()).unwrap();
            h.set_title("Lexer number parsing").unwrap();
        }
        if custom {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(f, r#"{{"type":"custom-title","customTitle":"My name","sessionId":"sess-1"}}"#).unwrap();
        }
        let (s, wake) = session(&model, &file);
        for prompt in ["Lexer number parsing"; 4].into_iter().chain([
            "Plan garden irrigation system",
            "Design garden irrigation system",
            "Check garden irrigation system",
            "Repair garden irrigation system",
        ]) {
            assert_eq!(s.title().unwrap(), if custom { "My name" } else { "Lexer number parsing" });
            s.send(prompt);
            idle(&s, &wake);
            s.name_itself();
        }
        if !custom {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.drain().iter().any(|e| matches!(e, Event::Title(_))) {
                assert!(Instant::now() < deadline, "no subject change, title {:?}", s.title());
                let _ = wake.recv_timeout(Duration::from_millis(50));
            }
        }
        let expected = if custom { "My name" } else { "garden irrigation system" };
        assert_eq!(s.title().unwrap(), expected);
        assert_eq!(model.model_requests().len(), 8);
        drop(s);
        assert_eq!(session(&model, &file).0.title().unwrap(), expected);
    }
}

#[test]
fn model_switch_reads_history_before_the_writer_changes_hands() {
    let dir = Dir::new("replay");
    let file = dir.0.join("s.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["done"], &[], Tokens::default())]);
    let (s, wake) = session(&model, &file);
    s.send("a".repeat(1024 * 1024));
    idle(&s, &wake);
    s.flush_results().unwrap();
    let history = s.history_file().unwrap();
    let prepare = || {
        let (tx, rx) = mpsc::channel();
        assert!(!history.prepare_reopen(Arc::new(move || tx.send(()).unwrap())));
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(history.prepare_reopen(Arc::new(|| {})));
    };
    let cfg = || Config::new(Format::Anthropic, &model.url, Secret::new("k"), "other");
    prepare();
    history.set_title("Later").unwrap();
    assert!(s.reopen_file(cfg(), Arc::new(|| {}), None).is_err());
    assert!(s.writer_status().is_ok());
    assert!(history.replay_changed());
    prepare();
    let next = s.reopen_file(cfg(), Arc::new(|| {}), None).unwrap();
    assert_eq!(next.title().as_deref(), Some("Later"));
    assert!(s.writer_status().is_err());
    assert!(next.writer_status().is_ok());
}
