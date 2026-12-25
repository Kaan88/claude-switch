//! Cross the session boundaries with a deterministic waiter. The last
//! assertion is on the provider request, independent of the delivery scan.
use super::*;
use crate::fake::{self, Call, FakeModel, Reply, Tokens};
use crate::tools::shells::{Background, BashOutput, Ending, Shells};
use crate::{Format, Secret};
use oi_kit_provider_types::conversation::message::MessageErrorKind;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Moment {
    Running,
    Finished,
    Told,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum EventKind {
    Model,
    FailedModel,
    PendingStart,
    ReusedIds,
    Stop,
    Compact,
    Handover,
    Undo,
    Redo,
    Reopen,
    Failure,
    Save,
    Read,
    Cancel,
    Kill,
}

fn request(id: &str, name: &str, args: Value) -> Message {
    Message::assistant().with_generated_id_if_missing().with_tool_request(
        id,
        Ok(rmcp::model::CallToolRequestParams::new(name.to_owned()).with_arguments(args.as_object().unwrap().clone())),
    )
}
fn response(id: &str, text: &str) -> Message {
    Message::user().with_tool_response(id, Ok(CallToolResult::success(vec![ContentBlock::text(text)])))
}
fn read(s: &Session, job: bool, b: &Background, call: &str) {
    let cx = s.inner.tools.context();
    let args = if job { json!({"job":"job_1","wait_seconds":0}) } else { json!({"bash_id":b.id()}) };
    s.inner.store.append(request(call, if job { "mcp__w__result" } else { "BashOutput" }, args.clone())).unwrap();
    let mut scan = crate::news::scan(&s.inner.store.snapshot());
    let text = if job {
        // Even before completion, a zero wait must never escape to the bridge.
        cx.shells.answer_of("w", &args, call, &mut scan).expect("owned by the ledger")
    } else {
        BashOutput::read(cx, args.as_object().unwrap(), call, &mut scan).unwrap()
    };
    let mut result = response(call, &text);
    scan.annotate(&mut result);
    s.inner.store.append(result).unwrap();
}

fn finish(ledger: &Arc<Shells>, b: &Background) {
    b.collect(b"REPORT_END");
    b.finish(Ending::Exit(0), &Arc::downgrade(ledger));
}

/// Waits until the end of the session's command is in its file. While another test holds the output
/// cache the save is only queued; a handover and the next turn write what is queued first.
fn end_saved(s: &Session, file: &std::path::Path) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let flushed = s.flush_results();
        let text = std::fs::read_to_string(file).unwrap();
        let mut rows = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
        if flushed.is_ok() && rows.any(|row| row["item"]["end"].is_array() && row["item"]["file"].is_string()) {
            return;
        }
        assert!(Instant::now() < until, "the end was not saved: {flushed:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The window's path for an undo the user confirmed: the message that follows the undo is sent
/// with the confirmation, which makes the undo final and runs the turn. Gives whether that
/// turn's request told of the fixture's end.
fn confirmed(s: &Session, prompt: &str, model: &FakeModel) -> bool {
    let before = model.model_requests().len();
    let boundary = s.undo_boundary().expect("an undo is staged");
    s.try_send(prompt, Some(&boundary)).unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    while s.is_running() {
        assert!(Instant::now() < until, "{prompt}: the turn did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
    let requests = model.model_requests();
    assert_eq!(requests.len(), before + 1, "{prompt}: one request, the model answers");
    let body = requests[before].json()["messages"].to_string();
    assert!(body.contains(prompt) && !body.contains("ended when the session was closed"), "{body}");
    body.contains("REPORT_END")
}

#[test]
fn each_ending_in_the_provider_request_once() {
    use EventKind::*;
    use Moment::*;
    let events = [
        Model,
        FailedModel,
        PendingStart,
        ReusedIds,
        Stop,
        Compact,
        Handover,
        Undo,
        Redo,
        Reopen,
        Failure,
        Save,
        Read,
        Cancel,
        Kill,
    ];
    let model = FakeModel::start((0..600).map(|_| fake::anthropic_turn(&["ok"], &[], Tokens::default())).collect());
    let dir = std::env::temp_dir().join(format!("cs-ledger-{}", uuid::Uuid::new_v4()));
    for job in [false, true] {
        for moment in [Running, Finished, Told] {
            for event in events {
                let case = format!("{job}-{moment:?}-{event:?}");
                let folder = dir.join(&case);
                let config = |model_name: &str| {
                    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), model_name);
                    config.cwd = folder.clone();
                    config.claude_home = None;
                    config
                };
                let open = |name: &str, model_name: &str| {
                    Session::open_file(name, config(model_name), &folder.join(format!("{name}.jsonl")), Arc::new(|| ()))
                        .unwrap()
                };
                let mut s = open("source", "sonnet");
                let store = s.inner.store.clone();
                let first = Message::user().with_text("start").with_generated_id_if_missing();
                let first_id = first.id.clone().unwrap();
                store.append(first).unwrap();
                let launch = request("launch", if job { "mcp__w__run" } else { "Bash" }, json!({}));
                store.append(launch.clone()).unwrap();
                let ledger = s.inner.tools.context().shells.clone();
                if event == PendingStart {
                    *s.inner.file.as_ref().unwrap().broken.lock().unwrap() = Some("work".into());
                }
                let b = ledger.fixture(job);
                if event == PendingStart {
                    // The other tool in the step still blocks. Neither the start record
                    // nor the tool answer has reached the file when the waiter fires.
                    if moment != Running {
                        finish(&ledger, &b);
                    }
                    assert_eq!(s.inner.has_news(), moment != Running, "{case}");
                    assert!(store.has_unsaved_results(), "{case}");
                    *s.inner.file.as_ref().unwrap().broken.lock().unwrap() = None;
                }
                let start = if job {
                    format!("started job_1 on w. {}{}.", crate::tools::shells::MOVED, b.id())
                } else {
                    format!("{}{}.", crate::tools::shells::STARTED, b.id())
                };
                store.append(response("launch", &start)).unwrap();
                store.append(Message::assistant().with_text("started")).unwrap();
                let prompt = Message::user().with_text("second").with_generated_id_if_missing();
                let cut = prompt.id.clone().unwrap();
                store.append(prompt).unwrap();
                let cached = store.delivery();
                let basis = s.prepare_history_read().unwrap();
                assert!(Arc::ptr_eq(&cached, &store.delivery()));
                let broken =
                    |on: Option<&str>| *s.inner.file.as_ref().unwrap().broken.lock().unwrap() = on.map(str::to_owned);
                if event == Save && moment == Finished {
                    broken(Some("REPORT_END"));
                }
                if moment != Running && event != PendingStart {
                    finish(&ledger, &b);
                }
                if moment == Told {
                    s.settle().unwrap();
                    store.append(Message::assistant().with_text("seen")).unwrap();
                }
                let mut expected = 1;
                let mut lost = false;
                match event {
                    ReusedIds => {
                        // Undo the launch itself; the user confirms it with the message that
                        // follows, as the window sends it. The next turn reuses both provider IDs.
                        s.stage_undo(&first_id, false).unwrap();
                        confirmed(&s, "again", &model);
                        store.append(launch).unwrap();
                        let newer = ledger.fixture(job);
                        store.append(response("launch", newer.id())).unwrap();
                        newer.collect(b"REPLACEMENT_END");
                        newer.finish(Ending::Exit(0), &Arc::downgrade(&ledger));
                        if moment == Running {
                            finish(&ledger, &b);
                        }
                        assert!(!Arc::ptr_eq(&cached, &store.delivery()));
                        drop(s);
                        s = open("source", "sonnet");
                        expected = 0;
                    }
                    PendingStart => {
                        if moment == Running {
                            finish(&ledger, &b);
                        }
                        drop(s);
                        s = open("source", "sonnet");
                    }
                    FailedModel => {
                        let mut invalid = config("other");
                        invalid.api_key = Secret::new("provider");
                        assert!(s.reopen_file(invalid, Arc::new(|| ()), None).is_err());
                        assert_eq!(s.inner.has_news(), moment == Finished, "{case}");
                        if moment == Finished && job {
                            s.compact("summary", s.version()).unwrap();
                        }
                    }
                    Stop => {
                        s.stop();
                        if moment == Running && !job {
                            finish(&ledger, &b);
                            // Failing the user append must not release the paused result.
                            broken(Some("user_retry"));
                            assert!(!crate::runtime::get().block_on(s.inner.enter(Some(Submission {
                                id: "user_retry".into(),
                                prompt: "retry".repeat(4096).into(),
                                own: true,
                                typed: Default::default(),
                                queued: false,
                                after_goal: None,
                                tells: Vec::new(),
                            }))));
                            broken(None);
                            s.settle().unwrap();
                            drop(s);
                            s = open("source", "sonnet");
                            assert!(!s.inner.has_news(), "{case}");
                        }
                        // A new automatic round can run and report its own work.
                        let live = &s.inner.store;
                        live.append(request("launch", "Bash", json!({}))).unwrap();
                        let shells = &s.inner.tools.context().shells;
                        let recent = shells.fixture(false);
                        live.append(response("launch", recent.id())).unwrap();
                        recent.collect(b"NEW_END");
                        recent.finish(Ending::Exit(0), &Arc::downgrade(shells));
                        let before = model.model_requests().len();
                        let cancel = s.inner.state.lock().unwrap().start();
                        assert!(crate::runtime::get().block_on(s.inner.enter(Some(Submission {
                            id: "goal".into(),
                            prompt: "automatic".into(),
                            own: false,
                            typed: Default::default(),
                            queued: false,
                            after_goal: None,
                            tells: Vec::new(),
                        }))));
                        if moment == Running && job {
                            // Finish while the automatic round is underway. Even a
                            // check for steered news between tool steps must skip it.
                            finish(&ledger, &b);
                            assert!(s.inner.take_news(true, Delivery::Automatic).is_none(), "{case}");
                            let mut scan = crate::news::scan(&live.snapshot());
                            let answer = shells
                                .answer_of("w", &json!({"job":"job_1","wait_seconds":0}), "lookup", &mut scan)
                                .unwrap();
                            assert!(!answer.contains("REPORT_END") && !scan.told.contains(b.id()), "{case}");
                        }
                        crate::runtime::get().block_on(s.inner.clone().run(cancel));
                        let body = model.model_requests()[before].json()["messages"].to_string();
                        assert_eq!(body.matches("NEW_END").count(), 1, "{case}");
                        assert_eq!(body.matches("REPORT_END").count(), usize::from(moment != Running), "{case}");
                    }
                    Model | Reopen => {
                        // A closed session loses running work on reopen, whereas a same-folder
                        // model switch (`reopen_file`) carries live background shells and calls.
                        lost = event == Reopen && moment == Running;
                        if event == Model {
                            let mut config = s.inner.config.clone();
                            config.model = "other".into();
                            s = s.reopen_file(config, Arc::new(|| ()), None).unwrap();
                        } else {
                            drop(s);
                            s = open("source", "sonnet");
                        }
                        // A saved but unanswered notice must survive a second boundary.
                        if moment == Finished {
                            if event == Model {
                                s.compact("summary", s.version()).unwrap();
                            } else {
                                // The user confirms the second boundary with the message after it:
                                // the end is told again with it, once.
                                s.stage_undo(&cut, false).unwrap();
                                assert!(confirmed(&s, "again", &model), "{case}");
                            }
                        }
                    }
                    Compact => {
                        if moment == Finished {
                            read(&s, job, &b, "read");
                        }
                        s.compact("summary", s.version()).unwrap();
                        if moment == Told {
                            expected = 0;
                        }
                    }
                    Handover => {
                        if moment == Finished {
                            read(&s, job, &b, "read");
                            store
                                .append(
                                    Message::assistant().with_error(MessageErrorKind::ContextLengthExceeded, "full"),
                                )
                                .unwrap();
                        }
                        let basis = if moment == Running { basis } else { s.prepare_history_read().unwrap() };
                        let next = open("next", "sonnet");
                        if moment == Running {
                            b.collect(&vec![b'x'; 40_000]);
                            finish(&ledger, &b);
                        }
                        s.handover_to(basis, &next).unwrap();
                        drop(next);
                        s = open("next", "sonnet");
                        if moment == Told {
                            expected = 0;
                        }
                    }
                    Undo | Redo => {
                        if moment == Finished {
                            read(&s, job, &b, "read");
                        }
                        s.stage_undo(&cut, false).unwrap();
                        if event == Undo {
                            // Confirmed with the message after it: an end that is there to tell
                            // is told again with it, once; one still running is told later.
                            assert_eq!(confirmed(&s, "again", &model), moment != Running, "{case}");
                        } else {
                            s.redo(false).unwrap();
                        }
                    }
                    Failure => {
                        s.settle().unwrap();
                        if moment == Running {
                            finish(&ledger, &b);
                        }
                        store
                            .append(Message::assistant().with_error(MessageErrorKind::ContextLengthExceeded, "full"))
                            .unwrap();
                        drop(s);
                        s = open("source", "sonnet");
                        s.compact("summary", s.version()).unwrap();
                        if moment == Told {
                            expected = 0;
                        }
                    }
                    Save => {
                        if moment == Running {
                            broken(Some("task-notification"));
                            finish(&ledger, &b);
                        } else if moment == Told {
                            broken(Some("replace"));
                        }
                        if moment != Told {
                            assert!(s.reopen_file(config("other"), Arc::new(|| ()), None).is_err(), "{case}");
                            assert!(s.handover_to(basis, &open("failed", "sonnet")).is_err(), "{case}");
                        }
                        assert!(s.compact("summary", s.version()).is_err(), "{case}");
                        broken(None);
                        s.settle().unwrap();
                    }
                    Read => {
                        read(&s, job, &b, "first");
                        if moment == Running {
                            finish(&ledger, &b);
                        }
                        read(&s, job, &b, "second");
                    }
                    Kill | Cancel => {
                        if job && event == Cancel {
                            ledger.cancelled("w", 0, "job_1");
                        } else {
                            ledger.terminate(&b);
                        }
                        if moment == Running {
                            finish(&ledger, &b);
                            expected = 0;
                        }
                        drop(s);
                        s = open("source", "sonnet");
                    }
                }
                if b.ending().is_none() && !lost {
                    finish(&ledger, &b);
                }
                let before = model.model_requests().len();
                s.send("continue");
                let until = Instant::now() + Duration::from_secs(15);
                while s.is_running() {
                    assert!(Instant::now() < until, "{case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
                let requests = model.model_requests();
                assert_eq!(requests.len(), before + 1, "{case}");
                let body = requests[before].json()["messages"].to_string();
                assert_eq!(
                    body.matches("was interrupted or its ending could not be recovered").count(),
                    usize::from(lost),
                    "{case}"
                );
                assert_eq!(body.matches("REPORT_END").count(), if lost { 0 } else { expected }, "{case}");
                if event == ReusedIds {
                    assert_eq!(body.matches("REPLACEMENT_END").count(), 1, "{case}");
                }
                if moment == Running && event == Handover {
                    assert!(body.contains("BashOutput gives the rest"), "{case}");
                }
                assert!(!s.inner.has_news(), "{case}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn old_notices_and_answers_keep_their_ranges_on_both_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.jsonl");
    {
        let (h, _) = History::open(&path, "old", dir.path(), "test", Default::default()).unwrap();
        let save = |m: Message| h.message(&m, None).unwrap();
        for (call, id, job) in
            [("a", "bash_1", ""), ("b", "bash_2", ""), ("c", "call_3", "job_3"), ("d", "call_4", "job_4")]
        {
            if job.is_empty() {
                save(request(call, "Bash", json!({})));
                save(response(call, &format!("{}{id}.", crate::tools::shells::STARTED)));
            } else {
                save(request(call, "mcp__w__run", json!({})));
                save(response(call, &format!("started {job} on w. {}{id}.", crate::tools::shells::MOVED)));
            }
        }
        let mut notice = Message::user().with_text("notice");
        notice.metadata.set_operation_note("background", "ids", json!(["bash_1"]));
        notice.metadata.set_operation_note("background", "shown", json!(["finished\nONE"]));
        save(notice);
        save(request("look", "BashOutput", json!({"bash_id":"bash_2"})));
        save(response("look", "Status: finished, exit code 0\n\nTWO"));
        save(request("jobs", "mcp__w__result", json!({"jobs":["job_3","job_4"]})));
        save(response(
            "jobs",
            &format!(
                "{}call_3, call_4.\ncall_3 was answered after 1 s:\nTHREE\ncall_4 was answered after 2 s:\nFOUR\n",
                crate::news::ALREADY
            ),
        ));
    }
    for _ in 0..2 {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        let session = Session::open_file("old", config, &path, Arc::new(|| ())).unwrap();
        let mut scan = crate::news::scan(&session.conversation());
        for (id, expected) in [("bash_1", "ONE"), ("bash_2", "TWO"), ("call_3", "THREE"), ("call_4", "FOUR")] {
            let args = json!({"bash_id":id});
            let read = |scan: &mut crate::news::Scan| {
                BashOutput::read(session.inner.tools.context(), args.as_object().unwrap(), "read", scan).unwrap()
            };
            assert!(read(&mut scan).contains("(no new output)"), "{id}");
            assert_eq!(read(&mut Default::default()).split_once("\n\n").unwrap().1, expected);
        }
    }
}

#[test]
fn a_reader_refreshes_the_ledger_only_after_taking_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
        config.cwd = dir.path().to_owned();
        config.claude_home = None;
        Session::open_file("s", config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap()
    };
    let owner = open();
    let reader = open();
    owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let ledger = &owner.inner.tools.context().shells;
    let b = ledger.fixture(false);
    owner.inner.store.append(response("launch", b.id())).unwrap();
    finish(ledger, &b);
    assert!(reader.settle().is_err());
    drop(owner);
    assert!(matches!(reader.prepare_action(), Err(ActionError::Changed(_))));
    assert!(!reader.prepare_action().unwrap());
    reader.compact("summary", reader.version()).unwrap();
    assert_eq!(reader.conversation().last().unwrap().as_concat_text().matches("REPORT_END").count(), 1);
}

#[test]
fn command_previews_survive_eviction_memory_only_capture_and_close() {
    let cases = [(false, true), (true, true), (false, false)];
    let model = FakeModel::start(cases.iter().map(|_| fake::anthropic_turn(&["ok"], &[], Tokens::default())).collect());
    for (index, (memory_only, finish_before_close)) in cases.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let key = "sample-fixture-key-with-no-privileges";
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(key), "test");
        config.cwd = dir.path().to_owned();
        config.claude_home = None;
        config.system_prompt = "fixture".into();
        let wake: Wake = Arc::new(|| ());
        let open = || Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        let owner = open();
        owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
        let cx = owner.inner.tools.context();
        let (work, log) = Shells::fixture_command(cx, dir.path(), memory_only);
        owner.inner.store.append(response("launch", work.id())).unwrap();
        work.collect(b"already-read\n");
        read(&owner, false, &work, "read");
        owner.inner.store.append(Message::assistant().with_text("I read the first part.")).unwrap();
        work.collect(b"unread-head\n");
        work.collect(key.as_bytes());
        work.collect(&vec![b'x'; 80 * 1024]);
        work.collect(b"\nunread-tail");
        owner.stop();
        if finish_before_close {
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        }
        let reader = open();
        assert!(reader.writer_status().is_err());
        drop(owner);
        drop(work);
        if !memory_only {
            std::fs::remove_file(log).unwrap();
        }
        assert!(reader.take_writer(&mut reader.inner.state.lock().unwrap()).unwrap());
        reader.send("Continue");
        let deadline = Instant::now() + Duration::from_secs(20);
        while reader.is_running() {
            assert!(Instant::now() < deadline, "the fake model did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
        let requests = model.model_requests();
        let request = requests[index].json();
        let report = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .find(|message| message.contains("<task-notification>"))
            .expect("the provider received the wake notice");
        assert!(report.contains("full command log is unavailable"), "{report}");
        assert!(report.contains("unread-head") && report.contains("unread-tail"), "{report}");
        assert!(!report.contains(key) && !report.contains("already-read"));
        assert!(!report.contains("wrote nothing"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains(key));
    }
}

/// A window that takes over writing has the question as the other one asked it: with its reason, and for
/// the file its link led to then.
#[test]
fn a_question_taken_over_keeps_its_reason_and_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link.txt");
    let point_to = |target: &str| {
        let _ = std::fs::remove_file(&link);
        crate::undo::tests::file_link(&link, std::path::Path::new(target))
    };
    if !point_to("one.txt") {
        return;
    }
    let write = json!({"file_path": "link.txt", "content": "agent"});
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[fake::Call("w1", "Write", write)], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let path = dir.path().join("s.jsonl");
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "test");
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    let wake: Wake = Arc::new(|| ());
    let open = || Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
    let settled = |s: &Session| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.is_running() {
            assert!(Instant::now() < deadline, "the fake model did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let owner = open();
    owner.send("write it");
    settled(&owner);
    assert!(owner.is_asking());
    let reader = open();
    assert!(reader.writer_status().is_err() && reader.ask_reason("w1").is_none());
    drop(owner);
    point_to("two.txt");
    assert!(reader.take_writer(&mut reader.inner.state.lock().unwrap()).unwrap());
    assert!(reader.ask_reason("w1").is_some_and(|why| why.contains("two.txt")), "{:?}", reader.ask_reason("w1"));
    reader.answer("w1", crate::Answer::Once);
    settled(&reader);
    assert!(!dir.path().join("one.txt").exists() && !dir.path().join("two.txt").exists());
    assert!(serde_json::to_string(&reader.conversation()).unwrap().contains("make the call again"));
}

#[test]
fn a_finished_preview_survives_two_closes_and_handover_with_a_missing_or_empty_log() {
    for evict in [false, true] {
        for handover in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
            config.cwd = dir.path().into();
            config.claude_home = None;
            let open = |id: &str| {
                Session::open_file(id, config.clone(), &dir.path().join(format!("{id}.jsonl")), Arc::new(|| ()))
                    .unwrap()
            };
            let owner = open("source");
            owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
            let cx = owner.inner.tools.context();
            let (work, log) = Shells::fixture_cached_command(cx);
            owner.inner.store.append(response("launch", work.id())).unwrap();
            owner.stop();
            work.collect(b"durable-output");
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            drop(work);
            drop(owner);
            let reopened = open("source");
            if evict {
                std::fs::remove_file(&log).unwrap();
            } else {
                std::fs::write(&log, []).unwrap();
            }
            let delivered = if handover {
                let target = open("target");
                reopened.handover_to(reopened.version(), &target).unwrap();
                drop(target);
                open("target")
            } else {
                drop(reopened);
                drop(open("source"));
                open("source")
            };
            let report = delivered.inner.take_news(false, Delivery::User).unwrap().as_concat_text();
            assert!(report.contains("durable-output") && report.contains("unavailable"));
            if !evict {
                std::fs::remove_file(log).unwrap();
            }
        }
    }
}

/// The output happened to contain the destination endpoint's key. The source's stored record
/// stays as it is; what the destination imports and is told hides its own key.
#[test]
fn a_handover_hides_the_destination_key_in_an_imported_preview() {
    let (source_key, target_key) = ("synthetic-source-endpoint-key", "synthetic-target-endpoint-key");
    for running in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: &str, key: &str| {
            let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new(key), "test");
            config.cwd = dir.path().into();
            config.claude_home = None;
            Session::open_file(id, config, &dir.path().join(format!("{id}.jsonl")), Arc::new(|| ())).unwrap()
        };
        let owner = open("source", source_key);
        owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
        let cx = owner.inner.tools.context();
        // Memory only for the running one, and more than it keeps: its preview stays incomplete,
        // so the one the source kept is the one the destination goes on with.
        let (work, log) =
            if running { Shells::fixture_command(cx, dir.path(), true) } else { Shells::fixture_cached_command(cx) };
        let id = work.id().to_owned();
        owner.inner.store.append(response("launch", &id)).unwrap();
        let output = format!("fixture-output {target_key}\n");
        work.collect(if running { output.repeat(2_000) } else { output.clone() }.as_bytes());
        owner.stop();
        if !running {
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        }
        let (source, target) = (dir.path().join("source.jsonl"), dir.path().join("target.jsonl"));
        let stored = std::fs::read(&source).unwrap();
        assert!(String::from_utf8_lossy(&stored).contains(target_key));
        let next = open("target", target_key);
        owner.handover_to(owner.version(), &next).unwrap();
        if running {
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        }
        assert!(!std::fs::read_to_string(&target).unwrap().contains(target_key), "running: {running}");
        assert_eq!(std::fs::read(&source).unwrap(), stored, "the stored original stays as it is");
        let report = next.inner.take_news(false, Delivery::User).unwrap().as_concat_text();
        assert!(report.contains("fixture-output") && !report.contains(target_key), "running: {running}");
        drop(work);
        drop(next);
        drop(owner);
        if !log.as_os_str().is_empty() {
            std::fs::remove_file(log).unwrap();
        }
    }
}

#[test]
fn endpoint_replacement_and_restart_never_replay_an_old_output_key() {
    use crate::tools::{Handler, Read};
    for handover in [false, true] {
        let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let old_key = "synthetic-old-endpoint-key";
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(old_key), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        config.system_prompt = "fixture".into();
        let wake: Wake = Arc::new(|| ());
        let owner = Session::open_file("s", config.clone(), &path, wake.clone()).unwrap();
        owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
        let cx = owner.inner.tools.context();
        let (work, log) = Shells::fixture_cached_command(cx);
        owner.inner.store.append(response("launch", work.id())).unwrap();
        owner.stop();
        work.collect(format!("fixture-output {old_key}").as_bytes());
        work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        drop(work);
        config.api_key = Secret::new("synthetic-new-endpoint-key");
        let changed = owner.reopen_file(config.clone(), wake.clone(), None).unwrap();
        let read = json!({"file_path": log});
        let text = Read.call(changed.inner.tools.context(), read.as_object().unwrap()).unwrap();
        assert!(text.contains("fixture-output") && !text.contains(old_key));
        drop(owner);
        drop(changed);
        let restarted = Session::open_file("s", config, &path, wake).unwrap();
        let text = Read.call(restarted.inner.tools.context(), read.as_object().unwrap()).unwrap();
        assert!(
            text.contains("fixture-output")
                && text.contains("keys for this log are unknown")
                && !text.contains(old_key)
        );
        let delivered = if handover {
            let mut next = Config::new(Format::Anthropic, &model.url, Secret::new("synthetic-destination-key"), "test");
            next.cwd = dir.path().into();
            next.claude_home = None;
            next.system_prompt = "fixture".into();
            let target = Session::open_file("target", next, &dir.path().join("target.jsonl"), Arc::new(|| ())).unwrap();
            restarted.handover_to(restarted.version(), &target).unwrap();
            target
        } else {
            restarted
        };
        delivered.send("Continue");
        let deadline = Instant::now() + Duration::from_secs(20);
        while delivered.is_running() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let request = model.model_requests()[0].json()["messages"].to_string();
        assert!(request.contains("fixture-output") && !request.contains(old_key));
        assert!(!std::fs::read_to_string(path).unwrap().contains(old_key));
        std::fs::remove_file(log).unwrap();
    }
}

/// The process ended, its output is not drained and its end not published, and the tab closes:
/// the final record is written before the writer is released.
#[test]
fn closing_drains_a_command_that_already_ended_before_the_writer_is_released() {
    use crate::tools::bash::{self, tree};
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
    config.cwd = dir.path().into();
    config.claude_home = None;
    let path = dir.path().join("source.jsonl");
    let owner = Session::open_file("source", config, &path, Arc::new(|| ())).unwrap();
    let (tree, pipes) = tree::Tree::spawn(bash::shell("exit 0"), false).unwrap();
    drop(pipes);
    assert_eq!(tree.wait().unwrap(), 0);
    owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let cx = owner.inner.tools.context();
    let (work, log) = Shells::fixture_process(cx, dir.path(), tree);
    let id = work.id().to_owned();
    owner.inner.store.append(response("launch", &id)).unwrap();
    let ledger = cx.shells.clone();
    let shells = Arc::downgrade(&ledger);
    // Closing holds the gate while it looks for work that ended. Holding the list keeps it
    // there, which a closing that seals the ledger at once never does.
    let list = ledger.hold_list();
    let closing = std::thread::spawn(move || drop(owner));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ledger.gate_held() {
        assert!(Instant::now() < deadline, "closing never took the gate");
        std::thread::yield_now();
    }
    // The waiter drains the output and publishes the end once the gate is free.
    let waiter = std::thread::spawn(move || {
        work.collect(b"final-tail");
        work.finish(Ending::Exit(0), &shells);
    });
    drop(list);
    closing.join().unwrap();
    waiter.join().unwrap();
    let last = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .rfind(|record| record["op"] == "work" && record["item"]["id"] == id)
        .unwrap();
    // The latest record for the command is its end, not a checkpoint of a running one.
    assert_eq!(last["item"]["end"][0], json!({"Exit": 0}), "the writer was released first");
    assert!(last["item"]["preview"]["text"].as_str().unwrap().contains("final-tail"));
    std::fs::remove_file(log).unwrap();
}

#[test]
fn explicit_close_drains_exited_command_off_thread_and_checkpoints_busy_tab() {
    use crate::tools::bash::{self, tree};
    // Part A: explicit Session::close() (used by tab close and app exit) on an idle tab must not
    // block the caller thread, yet must still drain an already-exited command off-thread before
    // sealing and releasing the writer.
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
    config.cwd = dir.path().into();
    config.claude_home = None;
    let path = dir.path().join("idle-close.jsonl");
    let owner = Arc::new(Session::open_file("idle-close", config, &path, Arc::new(|| ())).unwrap());
    let (tree, pipes) = tree::Tree::spawn(bash::shell("exit 0"), false).unwrap();
    drop(pipes);
    assert_eq!(tree.wait().unwrap(), 0);
    owner.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let cx = owner.inner.tools.context();
    let (work, log) = Shells::fixture_process(cx, dir.path(), tree);
    let id = work.id().to_owned();
    owner.inner.store.append(response("launch", &id)).unwrap();
    let ledger = cx.shells.clone();
    let shells = Arc::downgrade(&ledger);
    let list = ledger.hold_list();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let close_owner = owner.clone();
    let caller = std::thread::spawn(move || {
        close_owner.close();
        let _ = done_tx.send(());
    });
    if done_rx.recv_timeout(Duration::from_millis(500)).is_err() {
        drop(list);
        let _ = caller.join();
        panic!("Session::close() must return without blocking the window thread while list/drain runs off-thread");
    }
    caller.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ledger.gate_held() {
        assert!(Instant::now() < deadline, "background close worker never took the publication gate");
        std::thread::yield_now();
    }
    let waiter = std::thread::spawn(move || {
        work.collect(b"explicit-close-tail");
        work.finish(Ending::Exit(0), &shells);
    });
    drop(list);
    waiter.join().unwrap();
    crate::tools::shells::wait_closing(Duration::from_secs(5));
    let last = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .rfind(|record| record["op"] == "work" && record["item"]["id"] == id)
        .unwrap();
    assert_eq!(
        last["item"]["end"][0],
        json!({"Exit": 0}),
        "idle explicit close must drain exited command before sealing"
    );
    assert!(
        last["item"]["preview"]["text"].as_str().unwrap().contains("explicit-close-tail"),
        "draining output must be saved before sealing: {last}"
    );
    drop(owner);
    let _ = std::fs::remove_file(log);

    // Part B: explicit Session::close() while the parent is busy answering must still checkpoint
    // running background command output and release the writer so reopen recovers it.
    let (release_turn, turn_gate) = std::sync::mpsc::channel();
    let cmd = if cfg!(windows) {
        "Write-Output ('BUSY_CLOSE_' + 'OUTPUT'); Set-Content -Path 'busy_started' -Value '1'; Start-Sleep -Seconds 30"
    } else {
        "printf 'BUSY_CLOSE_%s\\n' OUTPUT; touch busy_started; sleep 30"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("b1", "Bash", json!({"command": cmd, "run_in_background": true, "description": "busy bg"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Started."], &[], Tokens::default()),
        Reply::Gate(turn_gate, Box::new(fake::anthropic_turn(&["Busy reply."], &[], Tokens::default()))),
    ]);
    let busy_dir = tempfile::tempdir().unwrap();
    let busy_path = busy_dir.path().join("busy-close.jsonl");
    let make_cfg = || {
        let mut c = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        c.cwd = busy_dir.path().into();
        c.claude_home = None;
        c
    };
    let s = Arc::new(Session::open_file("busy-close", make_cfg(), &busy_path, Arc::new(|| ())).unwrap());
    s.send("start bg");
    let until = Instant::now() + Duration::from_secs(15);
    while s.is_running() || !busy_dir.path().join("busy_started").exists() {
        if s.is_asking() {
            s.answer("b1", crate::Answer::Once);
        }
        assert!(Instant::now() < until, "bg shell did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Start a second turn so the parent is actively busy when close() runs.
    s.send("busy turn");
    let until = Instant::now() + Duration::from_secs(15);
    while model.model_requests().len() < 3 || !s.is_running() {
        assert!(Instant::now() < until, "busy turn did not reach provider");
        std::thread::sleep(Duration::from_millis(10));
    }
    s.close();
    // Late registration after close() must be refused and not leak a running command.
    let cx = s.inner.tools.context();
    let gate = crate::tools::shells::LaunchGate::new(cx, cx.shells.stop_epoch(), None, None, None);
    assert!(
        cx.shells.start(cx, "late", "echo late", None, bash::shell("echo late"), None, &gate).is_err(),
        "late shell registration after Session::close() must be refused"
    );
    crate::tools::shells::wait_closing(Duration::from_secs(5));
    // Reopen while `s` is still held (as with a slow worker): writer is free and output survived.
    let reopened = Session::open_file("busy-close", make_cfg(), &busy_path, Arc::new(|| ())).unwrap();
    let info = reopened.shells();
    assert!(
        info.iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Lost, _)))),
        "busy close must record Lost ending on reopen: {info:?}"
    );
    let out = BashOutput::read(
        reopened.inner.tools.context(),
        json!({"bash_id": "bash_1"}).as_object().unwrap(),
        "check",
        &mut crate::news::Scan::default(),
    )
    .unwrap();
    assert!(out.contains("BUSY_CLOSE_OUTPUT"), "closing a busy tab must preserve its background shell output: {out:?}");
    let _ = release_turn.send(());
    drop(reopened);
    drop(s);
}

#[test]
fn a_running_handover_preserves_only_unread_command_output_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let open = |id: &str| {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        Session::open_file(id, config, &dir.path().join(format!("{id}.jsonl")), Arc::new(|| ())).unwrap()
    };
    let source = open("source");
    source.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let cx = source.inner.tools.context();
    let (work, log) = Shells::fixture_command(cx, dir.path(), false);
    source.inner.store.append(response("launch", work.id())).unwrap();
    work.collect(b"already-read\n");
    read(&source, false, &work, "read");
    source.inner.store.append(Message::assistant().with_text("I read the first part.")).unwrap();
    work.collect(b"before-handover\n");
    let target = open("target");
    source.handover_to(source.version(), &target).unwrap();
    work.collect(b"after-handover");
    work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
    drop(work);
    drop(source);
    drop(target);
    std::fs::remove_file(log).unwrap();
    let target = open("target");
    let report = target.conversation().last().unwrap().as_concat_text();
    assert!(report.contains("before-handover") && report.contains("after-handover"), "{report}");
    assert!(!report.contains("already-read"), "{report}");
}

#[test]
fn child_runs_keep_their_own_ids_when_a_tool_call_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start((0..8).map(|_| fake::anthropic_turn(&["ok"], &[], Tokens::default())).collect());
    let open = || {
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "test");
        config.cwd = dir.path().to_owned();
        config.claude_home = None;
        Session::open_file("s", config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap()
    };
    let child = || format!("agent_{}", uuid::Uuid::new_v4().simple());
    let (old, new) = (child(), child());
    {
        let s = open();
        let store = &s.inner.store;
        let ledger = &s.inner.tools.context().shells;
        let start = |id: &str| {
            let mut msg = request("task", "Task", json!({"run_in_background":true}));
            msg.id = Some("same-assistant".into());
            store.append(msg).unwrap();
            let work = ledger.fixture_child(id.into());
            finish(ledger, &work);
            // A blocking sibling is still holding up both tool responses.
            assert!(s.inner.has_news());
            store.append(response("task", id)).unwrap();
        };
        let prompt = Message::user().with_text("first").with_generated_id_if_missing();
        let cut = prompt.id.clone().unwrap();
        store.append(prompt).unwrap();
        start(&old);
        // The user confirms the undo with the message that follows it, as the window sends it.
        s.stage_undo(&cut, false).unwrap();
        confirmed(&s, "second", &model);
        start(&new);
        s.settle().unwrap();
    }
    let s = open();
    s.compact("summary", s.version()).unwrap();
    let notice = s.inner.store.snapshot().last().unwrap().as_concat_text();
    assert!(notice.contains(&new) && !notice.contains(&old));
    assert_eq!(notice.matches("REPORT_END").count(), 1);
    assert!(s.shells().is_empty());
}

#[test]
fn a_missing_archive_keeps_the_preview_and_binary_offsets_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.jsonl");
    let open = || {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        Session::open_file("s", config, &path, Arc::new(|| ())).unwrap()
    };
    {
        let s = open();
        let store = &s.inner.store;
        store.append(request("launch", "Bash", json!({}))).unwrap();
        let shells = &s.inner.tools.context().shells;
        let work = shells.fixture(false);
        store.append(response("launch", work.id())).unwrap();
        work.collect(&vec![b'x'; 40_000]);
        work.collect(&[0xff, 0xfe]);
        finish(shells, &work);
        s.settle().unwrap();
        assert!(!store.has_unsaved_results());
        store.append(Message::assistant().with_text("seen")).unwrap();
    }
    let records = std::fs::read_to_string(&path).unwrap();
    let archive = records
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|entry| entry["item"]["file"].as_str().map(str::to_owned))
        .unwrap();
    crate::tools::shells::archive::Archive::open(&path, &archive).unwrap().evict_fixture().unwrap();
    let s = open();
    let mut scan = crate::news::scan(&s.conversation());
    let args = json!({"bash_id":"bash_1"});
    let mut parts = String::new();
    for _ in 0..3 {
        parts.push_str(
            &BashOutput::read(s.inner.tools.context(), args.as_object().unwrap(), "page", &mut scan).unwrap(),
        );
    }
    assert_eq!(scan.offset("bash_1"), 40_012);
    assert_eq!(parts.matches("REPORT_END").count(), 1);
    assert!(parts.contains("bytes written since the last read were not kept"), "{parts}");
}

#[test]
fn a_long_result_can_be_paged_after_handover_and_restart() {
    let dir = std::env::temp_dir().join(format!("cs-pages-{}", uuid::Uuid::new_v4()));
    let open = |id: &str| {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("k"), "test");
        config.cwd = dir.clone();
        config.claude_home = None;
        Session::open_file(id, config, &dir.join(format!("{id}.jsonl")), Arc::new(|| ())).unwrap()
    };
    {
        let s = open("source");
        s.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
        let ledger = &s.inner.tools.context().shells;
        let b = ledger.fixture(false);
        s.inner.store.append(response("launch", b.id())).unwrap();
        let text = format!("FIRST{}MIDDLE{}-LAST", "a".repeat(700_000), "\u{20ac}".repeat(470_000));
        for chunk in text.as_bytes().chunks(8192) {
            b.collect(chunk);
        }
        finish(ledger, &b);
        let next = open("next");
        s.handover_to(s.version(), &next).unwrap();
        drop(next);
        let next = open("next");
        let history = next.inner.store.snapshot();
        let notice = history.last().unwrap().as_concat_text();
        assert!(notice.contains("LASTREPORT_END") && notice.contains("BashOutput gives the rest"));
        let mut scan = crate::news::scan(&history);
        let mut all = String::new();
        for _ in 0..100 {
            let before = scan.offset(b.id());
            let part = BashOutput::read(
                next.inner.tools.context(),
                json!({"bash_id":b.id()}).as_object().unwrap(),
                "read",
                &mut scan,
            )
            .unwrap();
            let n = scan.offset(b.id()) - before;
            if n == 0 {
                break;
            }
            all.push_str(&part.split_once("\n\n").unwrap().1[..n]);
        }
        assert_eq!(all.len(), text.len() + 10);
        assert!(all.starts_with(&text) && all.ends_with("REPORT_END"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Waits until no turn of `s` runs.
fn rested(s: &Session, what: &str) {
    let until = Instant::now() + Duration::from_secs(15);
    while s.is_running() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Waits until the model saw its `n`th request.
fn requested(model: &FakeModel, n: usize, what: &str) {
    let until = Instant::now() + Duration::from_secs(15);
    while model.model_requests().len() < n {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn body(model: &FakeModel, at: usize) -> String {
    model.model_requests()[at].json()["messages"].to_string()
}

fn settings(model: &FakeModel, folder: &std::path::Path) -> Config {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = folder.to_owned();
    config.claude_home = None;
    config
}

fn opened(name: &str, config: &Config) -> Session {
    let file = config.cwd.join(format!("{name}.jsonl"));
    Session::open_file(name, config.clone(), &file, Arc::new(|| ())).unwrap()
}

fn ok(_: usize) -> Reply {
    fake::anthropic_turn(&["ok"], &[], Tokens::default())
}

/// A goal the user sets or resumes after Stop goes on with work of its own. What ran when Stop
/// came waits for a message of the user's own, also inside the goal's rounds: it is not told when
/// a round starts, not steered into one and not saved by a settle. The user's next message tells
/// it once.
#[test]
fn a_goal_after_stop_leaves_the_work_stop_holds_for_the_user() {
    for during_the_round in [false, true] {
        let case = if during_the_round { "ended inside the round" } else { "ended before the round" };
        let mut replies: Vec<Reply> = (0..8).map(ok).collect();
        let (tx, rx) = std::sync::mpsc::channel();
        if during_the_round {
            replies[1] = Reply::Gate(
                rx,
                Box::new(fake::anthropic_turn(&[], &[Call("t", "Glob", json!({"pattern": "*"}))], Tokens::default())),
            );
        }
        let model = FakeModel::start(replies);
        let dir = std::env::temp_dir().join(format!("cs-ledger-goal-{}", uuid::Uuid::new_v4()));
        let s = opened("source", &settings(&model, &dir));
        {
            let store = s.inner.store.clone();
            let ledger = s.inner.tools.context().shells.clone();
            let launch = |call: &str, b: &Background| {
                store.append(request(call, "Bash", json!({"command":"work","run_in_background":true}))).unwrap();
                store.append(response(call, &format!("{}{}.", crate::tools::shells::STARTED, b.id()))).unwrap();
            };
            s.send("start");
            rested(&s, case);
            assert_eq!(model.model_requests().len(), 1, "{case}");
            let older = ledger.fixture(false);
            launch("launch", &older);
            // Stop while the older command runs, then a goal again.
            s.stop();
            assert!(!s.send_if_idle("automatic"), "{case}: Stop holds automatic work");
            if !during_the_round {
                finish(&ledger, &older);
            }
            assert!(s.request_goal(false), "{case}");
            assert!(s.send_if_idle("Work toward the goal"), "{case}");
            if during_the_round {
                requested(&model, 2, case);
                finish(&ledger, &older);
                tx.send(()).unwrap();
            }
            rested(&s, case);
            let told = model.model_requests().len();
            for at in 1..told {
                assert!(!body(&model, at).contains("REPORT_END"), "{case}: request {at}");
            }
            // Work the goal started goes on as before: its end wakes the tab.
            let fresh = ledger.fixture(false);
            launch("second", &fresh);
            fresh.collect(b"FRESH_END");
            fresh.finish(Ending::Exit(0), &Arc::downgrade(&ledger));
            requested(&model, told + 1, &format!("{case}: the new work wakes the tab"));
            rested(&s, case);
            let woken = body(&model, told);
            assert_eq!(woken.matches("FRESH_END").count(), 1, "{case}");
            assert!(!woken.contains("REPORT_END"), "{case}");
            // A later round does not bring it in either, and nothing else starts for it.
            assert!(s.send_if_idle("Continue toward the goal"), "{case}");
            rested(&s, case);
            let before = model.model_requests().len();
            assert!(!body(&model, before - 1).contains("REPORT_END"), "{case}");
            std::thread::sleep(Duration::from_millis(800));
            assert_eq!(model.model_requests().len(), before, "{case}: no turn for the held work");
            s.settle().unwrap();
            assert!(
                !s.conversation().messages().iter().any(|m| m.as_concat_text().contains("REPORT_END")),
                "{case}: a settle saves nothing of it"
            );
            // A message of the user's own releases it, once.
            s.send("continue");
            rested(&s, case);
            let request = body(&model, before);
            assert_eq!(request.matches("REPORT_END").count(), 1, "{case}: {request}");
            assert!(request.contains(&format!("<task-id>{}</task-id>", older.id())), "{case}");
            std::thread::sleep(Duration::from_millis(800));
            assert_eq!(model.model_requests().len(), before + 1, "{case}");
            assert!(!s.inner.has_news(), "{case}");
        }
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A background child that ends while a slow blocking Task of the same step still holds the tool
/// results back keeps its answer: its start is in the ledger from the moment it is listed, and the
/// request's message is in the conversation. A start that waits to be saved is not a start that
/// was undone.
#[test]
fn a_child_that_ends_before_its_start_is_saved_keeps_its_answer() {
    for untold_on_close in [false, true] {
        let case = if untold_on_close { "reopened with the end untold" } else { "told before the responses" };
        let model = FakeModel::start((0..4).map(ok).collect());
        let dir = std::env::temp_dir().join(format!("cs-ledger-child-{}", uuid::Uuid::new_v4()));
        let settings = settings(&model, &dir);
        let id = {
            let s = opened("source", &settings);
            let store = s.inner.store.clone();
            let ledger = s.inner.tools.context().shells.clone();
            store.append(Message::user().with_text("first").with_generated_id_if_missing()).unwrap();
            // The model asked for a child in the background. The response with its ID is not
            // saved yet: a slow blocking Task of the same step holds both responses back.
            store
                .append(request(
                    "task",
                    "Task",
                    json!({"description":"check","prompt":"check","run_in_background":true}),
                ))
                .unwrap();
            let work = ledger.agent("check".into(), "task", None);
            finish(&ledger, &work);
            assert!(
                !store.snapshot().messages().iter().any(|m| m.as_concat_text().contains(work.id())),
                "{case}: only the ledger knows the start"
            );
            assert!(s.inner.has_news(), "{case}: the answer is kept");
            if untold_on_close {
                // The tab closes before the step's results were saved, without saving the telling.
                *ledger.sealed.lock().unwrap() = true;
            } else {
                store
                    .append(response(
                        "task",
                        &format!("{}{}. Subagent ID: child.", crate::subagents::STARTED, work.id()),
                    ))
                    .unwrap();
                s.settle().unwrap();
                let last = s.conversation().messages().last().unwrap().as_concat_text();
                assert_eq!(last.matches("REPORT_END").count(), 1, "{case}: {last}");
            }
            let id = work.id().to_owned();
            drop((store, ledger));
            id
        };
        let s = opened("source", &settings);
        s.send("continue");
        rested(&s, case);
        let request = body(&model, 0);
        assert_eq!(request.matches("REPORT_END").count(), 1, "{case}: {request}");
        assert!(request.contains(&format!("<task-id>{id}</task-id>")), "{case}");
        s.send("once more");
        rested(&s, case);
        // Every request carries the whole conversation: the notice is in it once, not twice.
        assert_eq!(body(&model, 1).matches("REPORT_END").count(), 1, "{case}: told exactly once");
        let tag = format!("<task-id>{id}</task-id>");
        assert_eq!(
            s.conversation().messages().iter().filter(|m| m.as_concat_text().contains(&tag)).count(),
            1,
            "{case}"
        );
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Another program moved the file's time without changing a byte. That is not a change:
/// automatic work waits for the whole comparison and goes on, so no goal pauses and no planned
/// continuation is lost.
#[test]
fn an_unchanged_file_whose_time_moved_does_not_stop_automatic_work() {
    let model = FakeModel::start((0..4).map(ok).collect());
    let dir = std::env::temp_dir().join(format!("cs-ledger-touch-{}", uuid::Uuid::new_v4()));
    let s = opened("source", &settings(&model, &dir));
    s.send("start");
    rested(&s, "the first turn");
    let file = s.inner.file.as_ref().unwrap().clone();
    std::fs::OpenOptions::new()
        .write(true)
        .open(file.path())
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    assert_eq!(file.current(), crate::history::Current::Checking, "only the time moved: nothing is known yet");
    s.automatic().expect("an unchanged file is not a change");
    assert_eq!(file.current(), crate::history::Current::Same);
    assert!(s.send_if_idle("Continue the task that reached the usage limit."));
    rested(&s, "the continuation");
    assert_eq!(model.model_requests().len(), 2);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A model change that fails after the session saved what ended untold leaves that notice to
/// nobody unless the session asks about it: the tab wakes once it may, and the end is told once.
#[test]
fn a_failed_model_change_still_gets_the_saved_news_to_the_model() {
    let model = FakeModel::start((0..4).map(|_| fake::anthropic_turn(&["seen"], &[], Tokens::default())).collect());
    let dir = std::env::temp_dir().join(format!("cs-ledger-change-{}", uuid::Uuid::new_v4()));
    let s = opened("source", &settings(&model, &dir));
    {
        let store = s.inner.store.clone();
        let ledger = s.inner.tools.context().shells.clone();
        s.send("start");
        rested(&s, "the first turn");
        store.append(request("launch", "Bash", json!({}))).unwrap();
        let b = ledger.fixture(false);
        store.append(response("launch", &format!("{}{}.", crate::tools::shells::STARTED, b.id()))).unwrap();
        store.append(Message::assistant().with_text("started")).unwrap();
        finish(&ledger, &b);
        // The change saves what ended untold first, then fails: the old session goes on.
        assert!(s.switch_model(&Secret::default(), false, true, |_| Err("open failed".into())).is_err());
        assert!(s.inner.has_news(), "the saved notice is news until a request carries it");
        requested(&model, 2, "the saved notice starts a turn");
        rested(&s, "the turn after the failed change");
        let request = body(&model, 1);
        assert_eq!(request.matches("REPORT_END").count(), 1, "{request}");
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(model.model_requests().len(), 2, "told once");
        assert!(!s.inner.has_news());
        // A compaction afterwards does not tell it again.
        s.compact("summary", s.version()).unwrap();
        assert!(!s.inner.has_news());
    }
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn review_uses_the_live_endpoint_and_masks_replaced_keys_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![fake::anthropic_turn(&["fixture-old fixture-new"], &[], Tokens::default())]);
    let other = FakeModel::start(vec![]);
    let mut config = settings(&model, dir.path());
    config.api_key = Secret::new("fixture-old");
    let before = opened("review", &config);
    config.api_key = Secret::new("fixture-new");
    let session = before.reopen_file(config.clone(), Arc::new(|| ()), None).unwrap();
    assert!(session.request_goal(false));
    let review = session.begin_review().unwrap().unwrap();
    let mut wrong = config.clone();
    wrong.base_url = other.url.clone();
    assert!(review.complete(&wrong, "review", "{}").is_err());
    let answer = review.complete(&config, "review", r#"{"goal":"fixture-old fixture-new"}"#).unwrap();
    assert!(other.model_requests().is_empty());
    let sent = body(&model, 0);
    for key in ["fixture-old", "fixture-new"] {
        assert!(!answer.contains(key) && !sent.contains(key));
    }
    assert!(sent.contains("key removed") && answer.contains("key removed"));
}

#[test]
fn handover_protects_output_written_before_the_destination_key_was_known() {
    let dir = tempfile::tempdir().unwrap();
    let open = |id: &str, key: &str| {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new(key), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        Session::open_file(id, config, &dir.path().join(format!("{id}.jsonl")), Arc::new(|| ())).unwrap()
    };
    let source = open("source", "first-fixture");
    let target = open("next", "later-fixture");
    source.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let b = source.inner.tools.context().shells.fixture(false);
    source.inner.store.append(response("launch", b.id())).unwrap();
    b.collect(b"before later-fixture after");
    source.handover_to(source.version(), &target).unwrap();
    finish(&target.inner.tools.context().shells, &b);
    let notice = crate::news::message(&[b], false, &crate::news::Scan::default());
    assert!(notice.as_concat_text().contains("before ************* afterREPORT_END"));
    target.settle().unwrap();
    let saved = std::fs::read_to_string(dir.path().join("next.jsonl")).unwrap();
    assert!(!saved.contains("later-fixture"));
}

fn pending_command(s: &Session) -> Arc<Background> {
    s.inner.store.append(Message::user().with_text("start")).unwrap();
    s.inner.store.append(request("launch", "Bash", json!({}))).unwrap();
    let b = s.inner.tools.context().shells.fixture(false);
    s.inner.store.append(response("launch", b.id())).unwrap();
    s.inner.store.append(Message::assistant().with_text("started")).unwrap();
    b
}

#[test]
fn a_replacement_precedes_the_notice_on_wake_and_on_submission() {
    for automatic in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![fake::anthropic_turn(&["done"], &[], Tokens::default())]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
        config.cwd = dir.path().into();
        config.claude_home = None;
        let current = Arc::new(Mutex::new("earlier-fixture"));
        let load = current.clone();
        let s = Session::open_tab(
            "s".into(),
            config,
            None,
            Arc::new(|| ()),
            Some(Arc::new(move || Ok(Secret::new(*load.lock().unwrap())))),
        )
        .unwrap();
        s.inner.client().unwrap();
        let b = pending_command(&s);
        b.collect(b"before later-fixture after");
        *current.lock().unwrap() = "later-fixture";
        s.key_change_flag().store(true, Ordering::Release);
        s.inner.state.lock().unwrap().quiet = !automatic;
        finish(&s.inner.tools.context().shells, &b);
        if !automatic {
            s.send("continue");
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while model.model_requests().is_empty() || s.is_running() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let body = model.model_requests()[0].json()["messages"].to_string();
        assert!(body.contains("before ************* after") && !body.contains("later-fixture"));
    }
}

#[test]
fn a_switch_protects_pending_news_before_the_old_writer_saves_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::default(), "test");
    config.cwd = dir.path().into();
    config.claude_home = None;
    let s = Session::open_file("s", config.clone(), &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap();
    let b = pending_command(&s);
    b.collect(b"before later-fixture after");
    finish(&s.inner.tools.context().shells, &b);
    config.api_key = Secret::new("later-fixture");
    let next = s.reopen_file(config, Arc::new(|| ()), None).unwrap();
    assert!(next.conversation().last().unwrap().as_concat_text().contains("before ************* after"));
}

#[test]
fn handover_reads_only_a_preview_and_links_the_original_archive() {
    use crate::tools::shells::archive::READ_BYTES;
    let dir = tempfile::tempdir().unwrap();
    let open = |id: &str, key: &str| {
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new(key), "test");
        config.cwd = dir.path().into();
        config.claude_home = None;
        Session::open_file(id, config, &dir.path().join(format!("{id}.jsonl")), Arc::new(|| ())).unwrap()
    };
    let source = open("source", "first-fixture");
    let target = open("next", "later-fixture");
    let b = pending_command(&source);
    b.collect(b"before later-fixture after");
    for _ in 0..64 {
        b.collect(&[b'.'; 65536]);
    }
    finish(&source.inner.tools.context().shells, &b);
    end_saved(&source, &dir.path().join("source.jsonl"));
    let archive = |id: &str| {
        let path = dir.path().join(format!("{id}.jsonl"));
        let name = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|row| row["item"]["file"].as_str().map(str::to_owned))
            .unwrap();
        crate::tools::shells::archive::Archive::open(&path, &name).unwrap().fixture_path()
    };
    let original = archive("source");
    let bytes = std::fs::read(&original).unwrap();
    READ_BYTES.set(0);
    source.handover_to(source.version(), &target).unwrap();
    assert!(READ_BYTES.get() < 256 * 1024);
    let linked = archive("next");
    assert!(std::fs::read(&original).unwrap() == bytes && std::fs::read(&linked).unwrap() == bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(original.metadata().unwrap().ino(), linked.metadata().unwrap().ino());
    }
    let mut scan = crate::news::Scan::default();
    let args = json!({"bash_id":b.id()});
    let page = BashOutput::read(target.inner.tools.context(), args.as_object().unwrap(), "page", &mut scan).unwrap();
    assert!(page.contains("before ************* after"));
}

#[test]
fn a_wake_retries_a_missing_key_once_and_never_runs_without_the_notice() {
    use std::sync::atomic::AtomicUsize;
    for transient in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![fake::anthropic_turn(&["done"], &[], Tokens::default())]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
        config.cwd = dir.path().into();
        config.claude_home = None;
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        let load = move || {
            if count.fetch_add(1, Ordering::SeqCst) == 0 || !transient {
                Err("Unavailable".to_owned())
            } else {
                Ok(Secret::new("fixture-key"))
            }
        };
        let s = Session::open_tab("s".into(), config, None, Arc::new(|| ()), Some(Arc::new(load))).unwrap();
        let b = pending_command(&s);
        s.inner.state.lock().unwrap().quiet = false;
        finish(&s.inner.tools.context().shells, &b);
        let deadline = Instant::now() + Duration::from_secs(15);
        while attempts.load(Ordering::SeqCst) == 0 || s.is_running() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(GATHER + Duration::from_millis(100));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let requests = model.model_requests();
        assert_eq!(requests.len(), usize::from(transient));
        assert_eq!(s.inner.has_news(), !transient);
        if transient {
            assert_eq!(requests[0].json()["messages"].to_string().matches("REPORT_END").count(), 1);
        } else {
            assert!(s.drain().iter().any(|e| matches!(e, Event::Idle(End::Failed { .. }))));
        }
    }
}

#[test]
fn takeover_counts_stored_bytes_before_utf8_replacement_and_display_cuts() {
    use oi_kit_agent::machine::SessionLoader;
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::default(), "test");
    config.cwd = dir.path().into();
    config.claude_home = None;
    let s = Session::open("s", config, Default::default(), Arc::new(|| ())).unwrap();
    let shells = &s.inner.tools.context().shells;
    let step = crate::runtime::get().block_on(s.inner.store.load("s")).unwrap();
    let b = shells.unlisted_fixture(false);
    b.collect(b"\xffnewly");
    s.protect_key(&Secret::new("newly-known"));
    shells.take_over(&b, Duration::ZERO, Duration::from_secs(60), Some(&step), None);
    assert_eq!(step.reads().offset(b.id()), 1);
    b.collect(b"-other");
    let args = json!({"bash_id":b.id()});
    let page = BashOutput::read(s.inner.tools.context(), args.as_object().unwrap(), "page", &mut step.reads()).unwrap();
    assert!(page.ends_with("newly-other"));
    let long = shells.unlisted_fixture(false);
    long.collect(&vec![0xff; 12_000]);
    shells.take_over(&long, Duration::ZERO, Duration::from_secs(60), Some(&step), None);
    assert_eq!(step.reads().offset(long.id()), 0);
}

#[test]
fn two_undrained_idle_events_keep_the_first_missing_ids_and_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![]);
    let s = opened("loss", &settings(&model, dir.path()));
    s.inner.store.append(Message::user().with_text("first").with_generated_id_if_missing()).unwrap();
    let anchor = s.last_stored_id().unwrap();
    s.inner.events.queue.lock().unwrap().ids.push("lost".into());
    s.inner.queue_turn_end(End::Stopped, true);
    s.inner.store.append(Message::user().with_text("later").with_generated_id_if_missing()).unwrap();
    s.inner.finish(End::Stopped, None);
    let ends: Vec<_> = s.drain_turns().into_iter().filter(|(e, _)| matches!(e, Event::Idle(_))).collect();
    let first = ends[0].1.as_ref().unwrap();
    assert_eq!(first.ids, ["lost"]);
    assert_eq!(first.anchor, anchor);
    assert!(ends[1].1.is_none());
}

#[test]
fn stop_blocks_a_new_title_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![]);
    let mut config = settings(&model, dir.path());
    config.max_turns = 1;
    let s = opened("title", &config);
    s.inner.store.append(Message::user().with_text("title")).unwrap();
    s.stop();
    s.name_itself();
    assert!(!s.budget_exhausted());
}

#[test]
fn a_quarter_point_on_32k_keeps_projection_and_receipts_in_step() {
    use claude_switch_core::compact::{HardPoint, Preferences};
    use oi_kit_agent::machine::{MachineSession, SessionLoader};
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::default(), "test");
    config.cwd = dir.path().into();
    config.claude_home = None;
    config.context_window = Some(32_000);
    let percent = Arc::new(AtomicBool::new(true));
    let live = percent.clone();
    config.compaction = Some(crate::compaction::Policy::live(move || {
        crate::compaction::Policy::local(Preferences {
            auto_point: HardPoint::Percent(if live.load(Ordering::Relaxed) { 25 } else { 50 }),
            ..Default::default()
        })
    }));
    let s = Session::open("s", config, Default::default(), Arc::new(|| ())).unwrap();
    let store = &s.inner.store;
    store.append(request("page", "BashOutput", json!({"bash_id":"long"}))).unwrap();
    let mut reads = crate::news::Scan::default();
    reads.read("page", "long", 9000, true);
    let mut result = response("page", &"x".repeat(9000));
    reads.annotate(&mut result);
    store.append(result).unwrap();
    s.compact("checkpoint", s.version()).unwrap();
    for (quarter, expected) in [(true, 0), (false, 9000), (true, 0)] {
        percent.store(quarter, Ordering::Relaxed);
        let step = crate::runtime::get().block_on(store.load("s")).unwrap();
        let projected = step.projected(&Default::default()).unwrap();
        assert_eq!(crate::news::scan(projected.conversation().unwrap()).offset("long"), expected);
        assert_eq!(step.reads().offset("long"), expected);
        assert_eq!(store.delivery().get().unwrap().offset("long"), expected);
    }
}

#[test]
fn handover_after_eviction_keeps_the_preview_and_reports_the_gap() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![]);
    let config = settings(&model, dir.path());
    let source = opened("source", &config);
    let target = opened("next", &config);
    let b = pending_command(&source);
    source.stop();
    b.collect(&vec![b'x'; 40_000]);
    finish(&source.inner.tools.context().shells, &b);
    end_saved(&source, &dir.path().join("source.jsonl"));
    let last = |id: &str| {
        std::fs::read_to_string(dir.path().join(format!("{id}.jsonl")))
            .unwrap()
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|row| row["item"]["end"].is_array())
            .unwrap()["item"]
            .clone()
    };
    let item = last("source");
    crate::tools::shells::archive::Archive::open(&dir.path().join("source.jsonl"), item["file"].as_str().unwrap())
        .unwrap()
        .evict_fixture()
        .unwrap();
    source.handover_to(source.version(), &target).unwrap();
    let saved = last("next");
    assert!(saved["file"].is_null());
    let result = target.inner.tools.context().shells.find(b.id()).unwrap();
    let (text, lost, _) = result.notice(0, 4096);
    assert!(text.ends_with("REPORT_END"));
    assert!(lost > 0);
    assert_eq!(saved["at"], lost);
}

/// The publication gate is held for as long as a slow disk takes to save a record. Stop does not wait
/// for it: the turn is cancelled before anything is saved.
#[test]
fn stop_cancels_the_turn_before_it_waits_for_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (answer, held) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(held, Box::new(ok(0)))]);
    let s = opened("stop", &settings(&model, dir.path()));
    s.send("start");
    requested(&model, 1, "stop");
    let ledger = s.inner.tools.context().shells.clone();
    let b = ledger.fixture(false);
    let cancel = s.inner.state.lock().unwrap().cancel.clone().unwrap();
    let gate = ledger.sealed.lock().unwrap();
    std::thread::scope(|scope| {
        let stop = scope.spawn(|| s.stop());
        let until = Instant::now() + Duration::from_secs(5);
        while !cancel.is_cancelled() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (cancelled, saved) = (cancel.is_cancelled(), stop.is_finished());
        drop(gate);
        assert!(cancelled, "Stop waited for the disk");
        assert!(!saved, "Stop returns once the record is saved");
    });
    drop(answer);
    rested(&s, "stop");
    let record = std::fs::read_to_string(s.history_path().unwrap()).unwrap();
    let paused = |line: &str| {
        serde_json::from_str::<Value>(line)
            .is_ok_and(|row| row["item"]["id"] == b.id() && row["item"]["resume"].as_u64() > Some(0))
    };
    assert!(record.lines().any(paused), "what ran at Stop is held for the user: {record}");
}

/// A command that ends just as Stop marks it: its end is saved with the mark, so a chat opened again
/// does not tell of it before the user's next message.
#[test]
fn a_command_that_ends_while_stop_marks_it_waits_for_the_user_after_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![]);
    let config = settings(&model, dir.path());
    let s = opened("stop", &config);
    let b = pending_command(&s);
    let shells = Arc::downgrade(&s.inner.tools.context().shells);
    *s.inner.tools.context().shells.pausing.lock().unwrap() = Some(Box::new(move |b| {
        let (shells, ending) = (shells.upgrade().unwrap(), b.clone());
        std::thread::spawn(move || finish(&shells, &ending));
        b.wait_ended_within(Duration::from_millis(500));
    }));
    s.stop();
    assert!(b.wait_ended());
    drop(b);
    drop(s);
    let saved = std::fs::read_to_string(dir.path().join("stop.jsonl")).unwrap();
    let rows = saved.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let last = rows.rev().find(|row| row["op"] == "work").unwrap()["item"].clone();
    assert!(last["end"].is_array() && last["resume"].as_u64() > Some(0), "{last}");
    let s = opened("stop", &config);
    assert!(!s.inner.has_news(), "told without the user");
    let told = s.conversation().messages().iter().any(|m| m.as_concat_text().contains("REPORT_END"));
    assert!(!told, "told without the user");
    assert!(s.inner.take_news(false, Delivery::User).unwrap().as_concat_text().contains("REPORT_END"));
}

/// A session with a staged undo that removed `made.txt`, whose last save failed: what is in its
/// way, and the plan saved first, which is put back once the disk works again.
fn undone_and_not_saved(config: &Config, dir: &std::path::Path) -> (Session, impl Fn() + use<>) {
    let s = opened("undo", config);
    let prompt = Message::user().with_generated_id_if_missing().with_text("start");
    let id = prompt.id.clone().unwrap();
    s.inner.store.append(prompt).unwrap();
    s.inner.store.append(Message::assistant().with_text("done")).unwrap();
    let made = dir.join("made.txt");
    s.inner.undo.before_change(&id, &made).unwrap();
    std::fs::write(&made, "made").unwrap();
    s.inner.undo.after_change(&id, &made, b"made");
    let plan = crate::undo::Undo::dir(&s.inner.undo).join("staged.json");
    let first = dir.join("first.json");
    let (at, to) = (plan.clone(), first.clone());
    *s.inner.undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| {
        std::fs::rename(&at, &to).unwrap();
        std::fs::create_dir_all(at.join("in the way")).unwrap();
    }));
    s.stage_undo(&id, true).unwrap();
    assert!(!made.exists());
    let works_again = move || {
        std::fs::remove_dir_all(&plan).unwrap();
        std::fs::rename(&first, &plan).unwrap();
    };
    (s, works_again)
}

#[test]
fn an_undo_whose_last_save_failed_is_saved_later() {
    for later in ["action", "close", "model"] {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(vec![]);
        let config = settings(&model, dir.path());
        let (s, works_again) = undone_and_not_saved(&config, dir.path());
        works_again();
        let made = dir.path().join("made.txt");
        let redone = match later {
            "action" => {
                s.prepare_action().unwrap();
                // As after a crash that comes now.
                crate::undo::Undo::open(crate::undo::Undo::dir(&s.inner.undo).to_path_buf()).redo(true)
            }
            "close" => {
                drop(s);
                opened("undo", &config).redo(true)
            }
            _ => s.reopen_file(config.clone(), Arc::new(|| ()), None).unwrap().redo(true),
        };
        assert_eq!(redone.unwrap(), Vec::<std::path::PathBuf>::new(), "{later}");
        assert_eq!(std::fs::read_to_string(made).unwrap(), "made", "{later}");
    }
}

#[test]
fn a_session_is_not_replaced_while_its_undo_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![]);
    let config = settings(&model, dir.path());
    let (s, works_again) = undone_and_not_saved(&config, dir.path());
    let told = s.undo_unsaved().expect("told");
    let why = s.reopen_file(config.clone(), Arc::new(|| ()), None).err().expect("replaced").to_string();
    assert!(
        why.starts_with("The end of the undo could not be saved") && told.starts_with("The end of the undo"),
        "{why}"
    );
    works_again();
    s.prepare_action().unwrap();
    assert_eq!(s.undo_unsaved(), None);
    assert!(s.reopen_file(config, Arc::new(|| ()), None).unwrap().redo(true).unwrap().is_empty());
}
