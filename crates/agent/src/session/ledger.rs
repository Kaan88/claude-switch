//! Cross the session boundaries with a deterministic waiter. The last
//! assertion is on the provider request, independent of the delivery scan.
use super::*;
use crate::fake::{self, FakeModel, Tokens};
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
                            assert!(!s.inner.enter(Some(Submission {
                                id: "user_retry".into(),
                                prompt: "retry".repeat(4096).into(),
                                own: true,
                            })));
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
                        assert!(s.inner.enter(Some(Submission {
                            id: "goal".into(),
                            prompt: "automatic".into(),
                            own: false,
                        })));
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
                        lost = moment == Running;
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
