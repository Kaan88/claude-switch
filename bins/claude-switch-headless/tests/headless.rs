//! The binary as a program drives it (docs/NATIVE-AGENT-HEADLESS.md): real processes, the scripted
//! model server.

mod common;

use std::time::{Duration, Instant};

use claude_switch_agent::Secret;
use claude_switch_agent::fake::{self, Call, FakeModel, Reply};
use common::*;
use serde_json::{Value, json};

fn bash(id: &str, command: &str) -> Reply {
    calls(&[Call(id, "Bash", json!({"command": command}))])
}

#[test]
fn a_plain_answer() {
    let place = Place::new("plain");
    let model = FakeModel::start(vec![says("Hello there.")]);
    let end = run(&place, &model, &[], "Say hello");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    let init = &end.events[0];
    assert_eq!((init["type"].as_str(), init["subtype"].as_str()), (Some("system"), Some("init")));
    assert_eq!((init["model"].as_str(), init["permissionMode"].as_str()), (Some("fake-model"), Some("dontAsk")));
    let tools: Vec<&str> = init["tools"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
    assert!(tools.contains(&"Read") && !tools.contains(&"AskUserQuestion"), "{tools:?}");
    assert_eq!(end.blocks("text")[0]["text"], "Hello there.");
    let last = end.last();
    assert_eq!((last["subtype"].as_str(), last["is_error"].as_bool()), (Some("success"), Some(false)));
    assert_eq!((last["result"].as_str(), last["num_turns"].as_u64()), (Some("Hello there."), Some(1)));
    assert_eq!(last["user_message_uuids"], json!(["u1"]));
    assert_eq!(last["usage"]["cache_read_input_tokens"], 60);
    assert_eq!(last["usage"]["output_tokens"], 10);
    assert!(end.events.iter().all(|e| e["session_id"] == init["session_id"] && e["uuid"].is_string()));
    let request = model.model_requests()[0].json();
    let system = request["system"].to_string();
    assert!(system.contains("# This job") && system.contains("you may not run commands"), "{system}");
}

/// The picture input of the tests: a text and a one-byte PNG.
fn picture_line() -> String {
    json!({"type": "user", "message": {"role": "user", "content": [
        {"type": "text", "text": "Read this"},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}
    ]}})
    .to_string()
}

#[test]
fn the_job_inherits_switch_instructions_and_skills_and_can_leave_them_out() {
    let place = Place::new("instructions");
    let appdata = if cfg!(target_os = "macos") {
        place.home.join("Library").join("Application Support")
    } else {
        place.home.clone()
    };
    let roots = claude_switch_core::Roots { home: place.home.clone(), appdata };
    let own = claude_switch_core::config::native_folder(&roots);
    let skill = own.join("skills/instructions-fixture");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: instructions-fixture\ndescription: Fixture skill\n---\nSkill fixture.",
    )
    .unwrap();
    std::fs::write(own.join("AGENTS.md"), "Global fixture.").unwrap();
    std::fs::write(place.work.join("AGENTS.md"), "Project fixture.").unwrap();
    for (flags, global, project, skills) in [
        (&[][..], true, true, true),
        (&["--no-settings"][..], false, true, false),
        (&["--no-instructions"][..], false, false, true),
    ] {
        let model = FakeModel::start(vec![says("Done.")]);
        let mut args = vec!["--append-system-prompt", "Job fixture.", "--disallowedTools", "Read"];
        args.extend_from_slice(flags);
        let end = run(&place, &model, &args, "Proceed.");
        assert_eq!(end.code, Some(0));
        let request = model.model_requests()[0].json();
        let system = request["system"].to_string();
        assert_eq!(system.contains("Global fixture."), global);
        assert_eq!(system.contains("Project fixture."), project);
        assert!(system.contains("Job fixture."));
        for fixture in ["Global fixture.", "Project fixture."] {
            if let Some(at) = system.find(fixture) {
                assert!(at < system.find("Job fixture.").unwrap());
            }
        }
        let tools: Vec<_> = request["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(tools.contains(&"Skill"), skills);
        assert!(!tools.contains(&"Read") && !tools.contains(&"AskUserQuestion"));
    }
}

/// A job has no tab to say what was cut or left out of its instructions: stderr says it, and the
/// stream of events on stdout is the one a job without such files gives.
#[test]
fn what_was_cut_of_the_instructions_is_said_on_stderr_only() {
    let place = Place::new("instruction-notices");
    std::fs::write(place.work.join("AGENTS.md"), "x".repeat(70 * 1024)).unwrap();
    let plain = Place::new("instruction-plain");
    // With a known window: a job that has none is also warned that such instructions fill it.
    let window = &["--context-window", "200000"];
    let model = FakeModel::start(vec![says("Done.")]);
    let end = run(&place, &model, window, "Proceed.");
    let model = FakeModel::start(vec![says("Done.")]);
    let quiet = run(&plain, &model, window, "Proceed.");
    assert_eq!((end.code, quiet.code), (Some(0), Some(0)), "{}\n{}", end.stderr, quiet.stderr);
    let said: Vec<&str> = end.stderr.lines().filter(|l| l.contains("AGENTS.md")).collect();
    let cut = "claude-switch-headless: AGENTS.md is 70 KiB: only its start is sent, the limit is 64 KiB.";
    assert!(said.iter().any(|l| l.starts_with(cut)), "{}", end.stderr);
    assert!(!quiet.stderr.contains("AGENTS.md"), "{}", quiet.stderr);
    let shape = |end: &Ended| end.events.iter().map(|e| format!("{}/{}", e["type"], e["subtype"])).collect::<Vec<_>>();
    assert_eq!(shape(&end), shape(&quiet), "the stream on stdout is as without the notice");
    assert!(!end.raw.contains("only its start is sent"), "nothing of it in the events");
}

#[test]
fn session_history_can_be_disabled() {
    let place = Place::new("no-recall");
    let model = FakeModel::start(vec![says("done")]);
    let end = run(&place, &model, &["--disallowedTools", "SessionHistory"], "go");
    assert_eq!(end.code, Some(0));
    assert!(!end.events[0]["tools"].to_string().contains("SessionHistory"));
    assert!(!model.model_requests()[0].json()["tools"].to_string().contains("SessionHistory"));
}

#[test]
fn continues_after_compaction() {
    let place = Place::new("compact");
    let step = fake::anthropic_turn(
        &[],
        &[Call("scan", "Glob", json!({"pattern":"*.none"}))],
        fake::Tokens { input: 220_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![step, says(r#"{"goal":"finish scanning the folder"}"#), says("Complete.")]);
    let end = run(&place, &model, &["--context-window", "272000"], "scan");
    assert_eq!(end.code, Some(0));
    assert_eq!(end.last()["num_turns"], 2);
    assert_eq!(end.last()["usage"]["output_tokens"], 20);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    let wire = requests[2].json()["messages"].to_string();
    assert!(wire.contains("finish scanning the folder") && wire.contains("tool_result"));
}

#[test]
fn a_small_window_reserves_room_for_both_answers() {
    let place = Place::new("small");
    let step = fake::anthropic_turn(
        &[],
        &[Call("scan", "Glob", json!({"pattern":"*.none"}))],
        fake::Tokens { input: 25_000, ..Default::default() },
    );
    let model = FakeModel::start(vec![step, says(r#"{"goal":"checkpoint"}"#), says("Complete.")]);
    let end = run(&place, &model, &["--context-window", "48000", "--max-turns", "2"], "scan");
    assert_eq!(end.code, Some(0));
    assert_eq!(end.last()["num_turns"], 2);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].json()["max_tokens"].as_u64().unwrap() <= 16_000);
    assert!(requests[1].json()["max_tokens"].as_u64().unwrap() <= 4096);
}

#[test]
fn pictures_are_refused_before_calling_a_text_only_model() {
    let place = Place::new("pictures");
    let model = FakeModel::start(vec![says("Unexpected call.")]);
    // A model the catalogue knows to take text only, as a tab's pictures rule reads it.
    let args = [
        "--model",
        "text-embedding-3-small",
        "--api-format",
        "openai",
        "--base-url",
        &model.url,
        "--api-key-env",
        KEY_VARIABLE,
    ];
    let mut job = Job::start(place.bare(&args));
    job.write(&picture_line());
    job.close();
    let end = job.end();
    assert_eq!(end.code, Some(2));
    assert_eq!(end.last()["result"], "The selected model does not support pictures.");
    assert!(model.model_requests().is_empty());
}

/// A model of the user's own endpoint that the catalogue does not know gets the picture, as a
/// tab sends it: only one known to take text alone is refused.
#[test]
fn an_unknown_model_of_ones_own_endpoint_gets_the_picture() {
    let place = Place::new("picture-unknown");
    let model = FakeModel::start(vec![says("A dot.")]);
    let mut job = place.start(&model, &[]);
    job.write(&picture_line());
    job.close();
    let end = job.end();
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("A dot.")), "{}", end.stderr);
    let sent = model.model_requests()[0].json()["messages"].to_string();
    assert!(sent.contains("AA==") && !sent.contains("omitted"), "{sent}");
}

#[test]
fn an_idless_openai_stream_keeps_split_text_and_redaction_together() {
    let place = Place::new("idless-openai");
    let (first, last) = KEY.split_at(KEY.len() / 2);
    let start = format!("Before {first}");
    let finish = format!("{last} after.");
    let Reply::Sse(mut chunks) = fake::openai_turn(&[&start, &finish], &[], None) else {
        unreachable!();
    };
    for (_, chunk) in &mut chunks {
        if let Ok(mut value) = serde_json::from_str::<Value>(chunk.trim_start_matches("data: ").trim()) {
            value.as_object_mut().unwrap().remove("id");
            *chunk = format!("data: {value}\n\n");
        }
    }
    let model = FakeModel::start(vec![Reply::Sse(chunks)]);
    let args = ["--model", "test", "--api-format", "openai", "--base-url", &model.url, "--api-key-env", KEY_VARIABLE];
    let mut job = Job::start(place.bare(&args));
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    let answer = "Before [key removed] after.";
    assert_eq!(end.code, Some(0));
    assert!(end.last()["result"] == answer, "the final text was split or redaction failed");
    let blocks = end.blocks("text");
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0]["text"] == answer, "the stream's text was split or redaction failed");
    let history = place.history();
    assert!(history.contains(answer) && !history.contains(KEY), "history did not redact the joined text");
}

#[test]
fn every_wire_format_takes_the_key() {
    for (format, reply) in [
        ("openai", fake::openai_turn(&["Hi."], &[], None)),
        ("responses", fake::responses_turn(&["Hi."], &[], Default::default())),
    ] {
        let place = Place::new(format);
        let model = FakeModel::start(vec![reply]);
        let mut c = place.bare(&["--model", "m", "--api-format", format, "--base-url", &model.url, "--api-key-stdin"]);
        c.env_remove(KEY_VARIABLE);
        let mut job = Job::start(c);
        job.write(KEY);
        job.prompt("u1", "hi");
        job.close();
        let end = job.end();
        assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Hi.")), "{}", end.stderr);
        assert_eq!(model.model_requests()[0].header("authorization"), Some(format!("Bearer {KEY}").as_str()));
        assert!(end.last()["usage"].get("cache_read_input_tokens").is_none(), "not reported is not none");
    }
}

#[test]
fn allowed_calls_run_and_the_others_are_declined_with_a_reason() {
    let place = Place::new("tools");
    std::fs::write(place.work.join("notes.txt"), "the notes").unwrap();
    let model = FakeModel::start(vec![
        calls(&[
            Call("t1", "Read", json!({"file_path": "notes.txt"})),
            Call("t2", "Bash", json!({"command": "echo allowed-words"})),
            Call("t3", "Bash", json!({"command": "hostname"})),
            Call("t4", "Write", json!({"file_path": "new.txt", "content": "x"})),
            Call("t5", "Write", json!({"file_path": "docs/new.md", "content": "y"})),
            Call("t6", "Bash", json!({"command": "echo x; hostname"})),
            Call("t7", "WebFetch", json!({"url": "http://127.0.0.1:9/"})),
        ]),
        says("Done."),
    ]);
    let end = run(&place, &model, &["--allowedTools", "Bash(echo:*)", "Edit(docs/**)"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    let result = |id: &str| -> (String, bool) {
        let b =
            end.blocks("tool_result").into_iter().find(|b| b["tool_use_id"] == id).unwrap_or_else(|| panic!("{id}"));
        (b["content"].as_str().unwrap().to_owned(), b["is_error"].as_bool().unwrap())
    };
    assert!(result("t1").0.contains("the notes"));
    let (text, failed) = result("t2");
    assert!(text.contains("allowed-words") && !failed, "{text}");
    for (id, why) in [("t3", "start with: echo"), ("t4", "docs/**"), ("t6", "start with"), ("t7", "not allowed")] {
        let (text, failed) = result(id);
        assert!(failed && text.starts_with("Not run: ") && text.contains(why), "{id}: {text}");
    }
    assert!(!place.work.join("new.txt").exists());
    assert_eq!(std::fs::read_to_string(place.work.join("docs/new.md")).unwrap(), "y");
    let denied: Vec<&str> = end.last()["permission_denials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["tool_use_id"].as_str().unwrap())
        .collect();
    assert_eq!(denied, ["t3", "t4", "t6", "t7"]);
    // The model read the reasons.
    let second = model.model_requests()[1].json().to_string();
    assert!(second.contains("Nobody is there to approve it"), "{second}");
}

#[test]
fn edits_stay_in_the_folder_and_out_of_the_agents_own_files() {
    let place = Place::new("edits");
    let outside = place.root.join("outside.txt");
    let write = |id, path: &str| calls(&[Call(id, "Write", json!({"file_path": path, "content": "x"}))]);
    let model = FakeModel::start(vec![
        write("t1", "in.txt"),
        write("t2", outside.to_str().unwrap()),
        write("t3", ".mcp.json"),
        write("t4", ".claude/agents/x.md"),
        says("Done."),
    ]);
    let end = run(&place, &model, &["--permission-mode", "acceptEdits"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(place.work.join("in.txt").exists());
    assert!(!outside.exists() && !place.work.join(".mcp.json").exists() && !place.work.join(".claude").exists());
    assert_eq!(end.last()["permission_denials"].as_array().unwrap().len(), 3);
}

/// Real containment, where CI has a sandbox: a command writes in the folder and not outside it.
#[cfg(unix)]
#[test]
fn auto_mode_keeps_commands_in_the_sandbox() {
    claude_switch_agent::sandbox::available().expect("CI's Linux and macOS have a sandbox");
    let place = Place::new("auto");
    // The temporary folders, where the test's own are, may be written from inside.
    let outside =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&outside).unwrap();
    let escaped = outside.join("escaped.txt");
    let model = FakeModel::start(vec![
        bash("t1", "echo made > made.txt"),
        bash("t2", &format!("echo out > '{}'", escaped.display())),
        bash("t3", "rm -rf made.txt"),
        calls(&[Call("t4", "Bash", json!({"command": "echo x", "outside_sandbox": true}))]),
        says("Done."),
    ]);
    let end = run(&place, &model, &["--permission-mode", "auto"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(place.work.join("made.txt").exists(), "{:#?}", end.events);
    assert!(!escaped.exists(), "it left the sandbox");
    let results = end.blocks("tool_result");
    let t2 = results.iter().find(|b| b["tool_use_id"] == "t2").unwrap();
    assert!(t2["is_error"] == true && !t2["content"].as_str().unwrap().starts_with("Not run"), "it ran: {t2}");
    let denied: Vec<&str> = end.last()["permission_denials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["tool_use_id"].as_str().unwrap())
        .collect();
    assert_eq!(denied, ["t3", "t4"]);
    let _ = std::fs::remove_dir_all(outside);
}

/// Where there is no sandbox (injected so flipping WINDOWS_AUTO_MODE_APPROVED never starts MXC).
#[cfg(windows)]
#[test]
fn auto_mode_without_a_sandbox_does_not_start() {
    let place = Place::new("auto");
    let model = FakeModel::start(vec![says("Never asked.")]);
    let mut cmd = place.command(&model, &["--permission-mode", "auto"]);
    cmd.env("CLAUDE_SWITCH_TEST_SANDBOX_UNAVAILABLE", "Auto mode is unavailable in this test");
    let mut job = common::Job::start(cmd);
    job.prompt("u1", "go");
    let end = job.end();
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(2), Some("start")));
    assert!(end.last()["result"].as_str().unwrap().contains("sandbox"));
    assert!(model.requests().is_empty(), "nothing ran without the sandbox");
}

#[cfg(windows)]
#[test]
fn the_mxc_helper_flag_reaches_the_locked_windows_launcher() {
    let place = Place::new("mxc-entry");
    let mut cmd = place.bare(&["--native-mxc"]);
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("Auto mode is not available on Windows yet") || err.contains("The launcher job was not confirmed"),
        "{err}"
    );
}

#[test]
fn a_message_in_the_middle_of_a_turn_steers_it() {
    let place = Place::new("steer");
    let (open, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(bash("t1", "echo one"))), says("Steered.")]);
    let mut job = place.start(&model, &["--allowedTools", "Bash(echo:*)"]);
    job.prompt("u1", "start");
    let deadline = Instant::now() + Duration::from_secs(60);
    while model.model_requests().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    job.prompt("u2", "use the other file");
    std::thread::sleep(Duration::from_secs(1));
    open.send(()).unwrap();
    let result = job.result();
    assert_eq!(result["user_message_uuids"], json!(["u1", "u2"]), "one turn took both");
    assert_eq!(result["result"], "Steered.");
    let second = model.model_requests()[1].json()["messages"].to_string();
    assert!(second.contains("use the other file") && second.contains("while you were working"), "{second}");
    // A message after the turn starts the next one.
    model.push(says("Again."));
    job.prompt("u3", "and now?");
    assert_eq!(job.result()["user_message_uuids"], json!(["u3"]));
    job.close();
    assert_eq!(job.end().code, Some(0));
}

#[test]
fn a_session_resumes_in_its_folder_and_in_one_process_at_a_time() {
    let place = Place::new("resume");
    let model = FakeModel::start(vec![says("The word is plum."), says("Plum.")]);
    let mut first = place.start(&model, &[]);
    first.prompt("u1", "Remember plum");
    let id = first.result()["session_id"].as_str().unwrap().to_owned();
    let refused = |dir: &std::path::Path, id: &str| {
        let mut c = place.command(&model, &["--resume", id]);
        c.current_dir(dir);
        let mut job = Job::start(c);
        job.close();
        let end = job.end();
        assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(3), Some("session")), "{}", end.stderr);
        end.last()["result"].as_str().unwrap().to_owned()
    };
    assert!(refused(&place.work, &id).contains("in use"));
    first.close();
    assert_eq!(first.end().code, Some(0));
    let mut retry = place.start(&model, &["--resume", &id]);
    retry.prompt("u1", "Remember plum");
    assert_duplicate(&retry.result(), "u1", "already recorded");
    retry.close();
    assert_eq!(retry.end().code, Some(2));
    assert_eq!(model.model_requests().len(), 1, "a recorded input UUID makes no new call");
    let history = std::fs::read_to_string(place.sessions.join(format!("{id}.jsonl"))).unwrap();
    assert!(
        history
            .lines()
            .any(|line| { serde_json::from_str::<Value>(line).is_ok_and(|record| record["native"]["id"] == "u1") })
    );
    {
        // A tab and the CLI use the very same sidecar, even from different processes.
        let file = place.sessions.join(format!("{id}.jsonl"));
        let config = claude_switch_agent::Config::new(
            claude_switch_agent::Format::Anthropic,
            &model.url,
            Secret::new(KEY),
            "fake-model",
        );
        let tab = claude_switch_agent::Session::open_file(&id, config, &file, std::sync::Arc::new(|| {})).unwrap();
        assert!(tab.writer_status().is_ok());
        let why = refused(&place.work, &id);
        assert!(why.contains("in use") && why.contains(&format!("process {}", std::process::id())), "{why}");
    }
    assert!(refused(&place.home, &id).contains("belongs to"));
    assert!(refused(&place.work, "00000000-0000-4000-8000-000000000000").contains("no session"));
    refused(&place.work, "../../etc/passwd");
    // A file that does not say whose session it is, and where.
    let unknown = "11111111-1111-4111-8111-111111111111";
    for text in [
        "".to_owned(),
        json!({"type": "user"}).to_string(),
        json!({"op": "start", "sessionId": id, "cwd": "/"}).to_string(),
    ] {
        std::fs::write(place.sessions.join(format!("{unknown}.jsonl")), text).unwrap();
        assert!(refused(&place.work, unknown).contains("which folder"));
    }

    let mut resumed = place.start(&model, &["--resume", &id]);
    resumed.prompt("u2", "Which word?");
    resumed.close();
    let end = resumed.end();
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Plum.")));
    assert_eq!(end.events[0]["session_id"], id.as_str());
    let again = model.model_requests()[1].json()["messages"].to_string();
    assert!(again.contains("Remember plum") && again.contains("The word is plum."), "{again}");
    assert!(!place.home.join("claude-switch").exists(), "nothing in Claude Switch's folder");
}

fn assert_duplicate(result: &Value, id: &str, reason: &str) {
    assert_eq!(result["error_kind"], "duplicate_uuid");
    assert_eq!(result["rejected_user_message_uuid"], id);
    assert_eq!(result["is_error"], true);
    assert_eq!(result["user_message_uuids"], json!([]));
    assert_eq!(result["num_turns"], 0);
    let text = result["result"].as_str().unwrap();
    assert!(text.contains(id) && text.contains(reason) && text.contains("send a new UUID"));
}

#[test]
fn a_recorded_uuid_is_rejected_even_when_the_first_turn_failed() {
    let place = Place::new("failed-uuid");
    let model = FakeModel::start(vec![fake::error(true, 401, "authentication_error", "Test failure")]);
    let first = run(&place, &model, &[], "Start");
    assert_eq!(first.last()["is_error"], true);
    let id = first.last()["session_id"].as_str().unwrap();
    let retry = run(&place, &model, &["--resume", id], "Start");
    assert_duplicate(retry.last(), "u1", "already recorded");
    assert_eq!(retry.code, Some(2));
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn a_recorded_duplicate_is_not_credited_to_a_running_turn() {
    let place = Place::new("recorded-uuid");
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![says("First."), Reply::Gate(gate, Box::new(says("Second.")))]);
    let mut job = place.start(&model, &[]);
    job.prompt("u1", "Start");
    assert_eq!(job.result()["user_message_uuids"], json!(["u1"]));
    job.prompt("u2", "Continue");
    asked(&model, 2);
    job.prompt("u1", "Start");
    assert_duplicate(&job.result(), "u1", "already recorded");
    release.send(()).unwrap();
    assert_eq!(job.result()["user_message_uuids"], json!(["u2"]));
    job.close();
    assert_eq!(job.end().code, Some(0));
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn a_pending_duplicate_is_rejected_while_the_original_waits() {
    let place = Place::new("pending-uuid");
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(says("First."))), says("Second.")]);
    let mut job = place.start(&model, &[]);
    job.prompt("u1", "Start");
    asked(&model, 1);
    job.prompt("u2", "Continue");
    job.prompt("u2", "Continue");
    assert_duplicate(&job.result(), "u2", "still waiting");
    release.send(()).unwrap();
    assert_eq!(job.result()["user_message_uuids"], json!(["u1"]));
    assert_eq!(job.result()["user_message_uuids"], json!(["u2"]));
    job.close();
    assert_eq!(job.end().code, Some(0));
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn a_failing_provider_is_tried_again_and_then_ends_the_turn() {
    let place = Place::new("failure");
    let busy = || fake::error(true, 500, "api_error", "the backend is down");
    let model = FakeModel::start(vec![busy(), busy(), busy(), busy()]);
    let end = run(&place, &model, &[], "go");
    assert_eq!(end.code, Some(1), "{}", end.stderr);
    let retries = end.of("system", "api_retry");
    assert_eq!(retries.iter().map(|r| r["attempt"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(retries[0]["error"].as_str().unwrap().contains("the backend is down"), "{}", retries[0]);
    let last = end.last();
    assert_eq!(last["num_turns"], 1, "a failed model call is one too");
    assert_eq!(
        (last["subtype"].as_str(), last["error_kind"].as_str()),
        (Some("error_during_execution"), Some("provider"))
    );
    assert!(last["is_error"] == true && last["result"].as_str().unwrap().contains("the backend is down"), "{last}");
}

#[test]
fn a_retry_hides_the_debug_escaped_key() {
    let place = Place::new("escaped-retry");
    let key = "dummy-quoted-\"and\\escaped";
    let model =
        FakeModel::start(vec![fake::error(true, 500, "api_error", &format!("Rate limited: {key}")), says("OK.")]);
    let mut cmd = place.command(&model, &[]);
    cmd.env(KEY_VARIABLE, key);
    let mut job = Job::start(cmd);
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    assert_eq!(end.code, Some(0));
    let retries = end.of("system", "api_retry");
    assert_eq!(retries.len(), 1);
    let error = retries[0]["error"].as_str().unwrap();
    assert!(error.contains("[key removed]") && !error.contains("dummy-quoted-"), "retry leaked the test key");
}

#[test]
fn an_account_out_of_usage_has_its_own_code() {
    for (status, name) in [(429, "rate"), (402, "credits")] {
        let place = Place::new(name);
        let limited = || {
            let body =
                json!({"type": "error", "error": {"type": "rate_limit_error", "message": "usage limit reached"}});
            Reply::status_with(status, &[("retry-after", "0")], body)
        };
        let model = FakeModel::start(vec![limited(), limited(), limited(), limited()]);
        let end = run(&place, &model, &[], "go");
        assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(5), Some("usage_limit")), "{}", end.last());
        assert!(!end.last()["result"].as_str().unwrap().is_empty());
    }
}

#[test]
fn the_key_is_nowhere() {
    let place = Place::new("key");
    let print = if cfg!(windows) { "cmd /c set" } else { "printenv" };
    let config = place.root.join("mcp.json");
    let server = env!("CARGO_BIN_EXE_headless-fake-mcp");
    std::fs::write(&config, json!({"mcpServers": {"fake": {"command": server}}}).to_string()).unwrap();
    let leak = || {
        let body = json!({"type": "error", "error": {"type": "authentication_error",
                          "message": format!("the key {KEY} is not valid")}});
        Reply::status(401, body)
    };
    let model = FakeModel::start(vec![
        calls(&[
            Call("t1", "Bash", json!({"command": print})),
            Call("t2", "mcp__fake__echo", json!({"text": "print-environment"})),
            Call("t3", "Read", json!({"file_path": "leaked.txt"})),
        ]),
        leak(),
        leak(),
    ]);
    std::fs::write(place.work.join("leaked.txt"), format!("it says {KEY} here")).unwrap();
    let rule = format!("Bash({print}:*)");
    let mut c =
        place.command(&model, &["--mcp-config", config.to_str().unwrap(), "--allowedTools", &rule, "mcp__fake"]);
    c.env("SAME_KEY_UNDER_ANOTHER_NAME", KEY).env("CLAUDE_CODE_OAUTH_TOKEN", "other-secret").env("STAYS", "yes");
    let mut job = Job::start(c);
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(1), Some("auth")), "{:#?}", end.events);
    let results = end.blocks("tool_result");
    for id in ["t1", "t2"] {
        let text = results.iter().find(|b| b["tool_use_id"] == id).unwrap()["content"].as_str().unwrap();
        assert!(text.contains("STAYS=yes"), "{id} printed its environment: {text}");
        assert!(!text.contains(KEY_VARIABLE) && !text.contains("ANOTHER_NAME") && !text.contains("OAUTH"), "{text}");
    }
    assert!(end.raw.contains("[key removed]"));
    for (what, text) in [("stdout", &end.raw), ("stderr", &end.stderr), ("history", &place.history())] {
        assert!(!text.contains(KEY), "{what} holds the key: {text}");
        assert!(!text.contains("other-secret"), "{what}");
    }
    assert!(place.history().contains("[key removed]"));
}

#[test]
fn mcp_servers_come_from_the_flag_only_and_their_calls_need_a_rule() {
    let place = Place::new("mcp");
    let server = env!("CARGO_BIN_EXE_headless-fake-mcp");
    let file = |name: &str| json!({"mcpServers": {name: {"command": server}}}).to_string();
    std::fs::write(place.work.join(".mcp.json"), file("project")).unwrap();
    let config = place.root.join("servers.json");
    std::fs::write(&config, file("given")).unwrap();
    let script = || {
        FakeModel::start(vec![
            calls(&[Call("t1", "mcp__given__echo", json!({"text": "hi"})), Call("t2", "mcp__given__fail", json!({}))]),
            says("Done."),
        ])
    };
    let model = script();
    let config = config.to_str().unwrap();
    let end = run(&place, &model, &["--mcp-config", config, "--allowedTools", "mcp__given__echo"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    let results = end.blocks("tool_result");
    let of = |id: &str| results.iter().find(|b| b["tool_use_id"] == id).unwrap()["content"].as_str().unwrap();
    assert_eq!(of("t1"), "echo: hi");
    assert!(of("t2").starts_with("Not run: "), "{}", of("t2"));
    let status = end.of("system", "mcp_status");
    assert_eq!(status[0]["mcp_servers"][0]["status"], "connected");
    let offered = model.model_requests()[0].json()["tools"].to_string();
    assert!(offered.contains("mcp__given__echo") && !offered.contains("mcp__project"), "{offered}");

    let end = run(&place, &script(), &["--allowedTools", "mcp__given"], "go");
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(2), Some("start")), "a rule for no server");
}

#[test]
fn a_subagents_asks_are_declined_too() {
    let place = Place::new("child");
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Task", json!({"description": "Look", "prompt": "Look around"}))]),
        bash("c1", "hostname"),
        says("Could not run it."),
        says("Done."),
    ]);
    let end = run(&place, &model, &[], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert_eq!(end.blocks("tool_result")[0]["content"], "Could not run it.");
    let denial = &end.last()["permission_denials"][0];
    assert_eq!((denial["tool_use_id"].as_str(), denial["parent_tool_use_id"].as_str()), (Some("c1"), Some("t1")));
}

/// Nothing wakes a job, so a workflow is over when its call answers, and the call gives its result.
/// The tool can be left out by name, as any other.
#[test]
fn a_workflow_runs_within_its_call_and_the_tool_can_be_left_out() {
    let place = Place::new("workflow");
    let plan = json!({"steps": [{"id": "look", "agent": {"prompt": "Name the machine.", "tools": ["Bash"]}}]});
    let model = FakeModel::start(vec![
        calls(&[Call("w1", "Workflow", json!({"plan": plan}))]),
        bash("c1", "hostname"),
        says("Could not run it."),
        says("Done."),
    ]);
    let end = run(&place, &model, &[], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(end.events[0]["tools"].to_string().contains("Workflow"));
    let result = end.blocks("tool_result")[0]["content"].as_str().unwrap_or_default().to_owned();
    assert!(result.contains("finished: 1 of 1 steps, 1 agents"), "{result}");
    assert!(result.ends_with("Could not run it."), "{result}");
    assert_eq!(end.last()["result"], "Done.");
    // Its agent has a few lines in place of the job's prompt and only the tool its step names. What
    // that tool would ask is declined as the job's own calls are, and told of under the workflow's call.
    let requests = model.model_requests();
    assert_eq!(requests.len(), 4);
    let agent = requests[1].json();
    assert!(!agent["system"].to_string().contains("# This job"), "{}", agent["system"]);
    let tools: Vec<_> = agent["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(tools, ["Bash"]);
    let denial = &end.last()["permission_denials"][0];
    assert_eq!((denial["tool_use_id"].as_str(), denial["parent_tool_use_id"].as_str()), (Some("c1"), Some("w1")));

    let model = FakeModel::start(vec![says("done")]);
    let end = run(&place, &model, &["--disallowedTools", "Workflow"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(!end.events[0]["tools"].to_string().contains("Workflow"));
    assert!(!model.model_requests()[0].json()["tools"].to_string().contains("Workflow"));
}

#[test]
fn a_finished_turn_waits_for_its_background_command() {
    let place = Place::new("background");
    let start = if cfg!(windows) { "Start-Sleep -Seconds 2" } else { "sleep 2" };
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Bash", json!({"command": start, "run_in_background": true, "description": "the build"}))]),
        says("It runs."),
        says("It is done."),
    ]);
    let rule = format!("Bash({}:*)", start.split(' ').next().unwrap());
    let end = run(&place, &model, &["--allowedTools", &rule], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    let tasks = end.of("system", "background_tasks_changed");
    assert_eq!(tasks[0]["tasks"][0]["description"], "the build");
    assert_eq!(tasks.last().unwrap()["tasks"], json!([]));
    let results: Vec<&str> =
        end.events.iter().filter(|e| e["type"] == "result").map(|e| e["result"].as_str().unwrap()).collect();
    assert_eq!(results, ["It runs.", "It is done."]);
    let told = model.model_requests()[2].json()["messages"].to_string();
    assert!(told.contains("bash_1") && told.contains("finished with exit code 0"), "{told}");
}

#[test]
fn a_successful_kill_publishes_the_shell_end_before_the_final_result() {
    let place = Place::new("kill-background");
    let command = sleeper(&place);
    let model = FakeModel::start(vec![
        calls(&[Call("start", "Bash", json!({"command": command, "run_in_background": true}))]),
        calls(&[Call("kill", "KillShell", json!({"shell_id": "bash_1"}))]),
        says("Report."),
    ]);
    let end = run(&place, &model, &["--allowedTools", &format!("Bash({command}:*)")], "go");
    assert_eq!(end.last()["result"], "Report.");
    let killed = end.events.iter().position(|e| {
        e["message"]["content"][0]["tool_use_id"] == "kill" && e["message"]["content"][0]["is_error"] == false
    });
    let ended = end.events.iter().position(|e| e["subtype"] == "background_tasks_changed" && e["tasks"] == json!([]));
    assert!(ended.zip(killed).is_some_and(|(ended, killed)| ended < killed));
}

#[cfg(unix)]
#[test]
fn a_headless_job_can_wait_for_children_with_sigchld_ignored_at_start() {
    use std::os::unix::process::CommandExt as _;

    let place = Place::new("sigchld");
    let model = FakeModel::start(vec![bash("print", "echo waited"), says("Done.")]);
    let mut cmd = place.command(&model, &["--allowedTools", "Bash(echo:*)"]);
    // SAFETY: this only changes a signal disposition in the forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::signal(libc::SIGCHLD, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut job = Job::start(cmd);
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    assert_eq!(end.code, Some(0));
    let results = end.blocks("tool_result");
    assert_eq!(results[0]["is_error"], false);
    assert!(results[0]["content"].as_str().unwrap().contains("waited"));
}

#[test]
fn a_background_command_that_never_ends_does_not_hold_the_job() {
    let place = Place::new("server");
    let command = sleeper(&place);
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Bash", json!({"command": command, "run_in_background": true}))]),
        says("Started."),
        says("Report."),
    ]);
    let end = run(&place, &model, &["--allowedTools", &format!("Bash({command}:*)"), "--background-wait", "8"], "go");
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Report.")), "{}", end.stderr);
    gone(&pids(&place));
}

/// A command that runs until the file `end` is in the job's folder, and what makes it end.
fn held(place: &Place) -> (String, impl Fn() + use<>) {
    let command = if cfg!(windows) {
        let script = "while (!(Test-Path end)) { Start-Sleep -Milliseconds 50 }\nNew-Item ended | Out-Null\n";
        std::fs::write(place.work.join("held.ps1"), script).unwrap();
        "powershell -NoProfile -ExecutionPolicy Bypass -File held.ps1"
    } else {
        std::fs::write(place.work.join("held.sh"), "while [ ! -e end ]; do sleep 0.05; done\n: > ended\n").unwrap();
        "sh held.sh"
    };
    let (end, ended) = (place.work.join("end"), place.work.join("ended"));
    let finish = move || {
        std::fs::write(&end, "").unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        while !ended.exists() {
            assert!(Instant::now() < until, "the command did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The job hears of it a little later, and says nothing that could be waited for.
        std::thread::sleep(Duration::from_millis(300));
    };
    (command.into(), finish)
}

fn no_task(e: &Value) -> bool {
    e["subtype"] == "background_tasks_changed" && e["tasks"] == json!([])
}

/// The end of a background command starts no turn after one that failed or met its limit; the
/// next prompt does, and the model hears of the command after that.
#[test]
fn a_background_command_does_not_restart_a_job_that_did_not_end_well() {
    for (name, limit, subtype) in
        [("restart-limit", "1", "error_max_turns"), ("restart-failure", "9", "error_during_execution")]
    {
        let place = Place::new(name);
        let (command, finish) = held(&place);
        let start = || calls(&[Call("t1", "Bash", json!({"command": command, "run_in_background": true}))]);
        let mut script = vec![start()];
        if limit == "9" {
            script.push(fake::error(true, 401, "authentication_error", "invalid key"));
        }
        script.extend([says("Next."), says("Report.")]);
        let model = FakeModel::start(script);
        let mut job = place.start(&model, &["--allowedTools", &format!("Bash({command}:*)"), "--max-turns", limit]);
        job.prompt("u1", "go");
        assert_eq!(job.result()["subtype"], subtype);
        let before = model.model_requests().len();
        finish();
        job.prompt("u2", "go on");
        let next = job.result();
        assert_eq!((next["result"].as_str(), &next["user_message_uuids"]), (Some("Next."), &json!(["u2"])), "{name}");
        let asked = model.model_requests()[before].json()["messages"].to_string();
        assert!(asked.contains("go on") && !asked.contains("task-notification"), "{name}: {asked}");
        job.close();
        // One call each: under the limit of 1 the notice has none left, since it is not the user's.
        let end = job.end();
        let told = if limit == "1" { (Some(4), "error_max_turns") } else { (Some(0), "success") };
        assert_eq!((end.code, end.last()["subtype"].as_str().unwrap()), told, "{name}");
        let last = model.model_requests().last().unwrap().json().to_string();
        assert_eq!(last.contains("finished with exit code 0"), limit == "9", "{name}");
    }
}

/// The result is the last event also when a command of the failed turn ends after it. The next
/// turn names the commands that still run.
#[test]
fn a_failed_result_is_the_last_event_until_the_next_prompt() {
    for prompt in [false, true] {
        let place = Place::new("last-event");
        let (command, finish) = held(&place);
        let start = Call("t1", "Bash", json!({"command": command, "run_in_background": true}));
        let refused = fake::error(true, 401, "authentication_error", "invalid key");
        let model = FakeModel::start(vec![calls(&[start]), refused, says("Next."), says("Report.")]);
        let mut job = place.start(&model, &["--allowedTools", &format!("Bash({command}:*)")]);
        job.prompt("u1", "go");
        // Whoever closes stdin only when no command runs can close it now.
        job.until("no command is waited for", no_task);
        assert_eq!(job.result()["error_kind"], "auth");
        if prompt {
            job.prompt("u2", "go on");
            let runs = job.until("the command that still runs", |e| e["subtype"] == "background_tasks_changed");
            assert_eq!(runs["tasks"][0]["task_id"], "bash_1");
            assert_eq!(job.result()["result"], "Next.");
            finish();
            assert_eq!(job.result()["result"], "Report.");
        } else {
            finish();
        }
        job.close();
        let end = job.end();
        let results: Vec<_> =
            end.events.iter().enumerate().filter(|(_, e)| e["type"] == "result").map(|(at, _)| at).collect();
        assert_eq!(results.len(), if prompt { 3 } else { 1 });
        assert_eq!(results.last(), Some(&(end.events.len() - 1)), "{:#?}", end.events);
    }
}

/// The conversation of a resumed job names earlier commands: a new one with the ID of an earlier
/// one would be taken for it, and what it wrote for read.
#[test]
fn a_resumed_job_does_not_use_the_id_of_an_earlier_command_again() {
    let place = Place::new("resumed-command");
    let echo = |word: &str| {
        let command = format!("echo {word}-word");
        calls(&[Call(word, "Bash", json!({"command": command, "run_in_background": true}))])
    };
    let read = |id: &str| calls(&[Call(&format!("read-{id}"), "BashOutput", json!({"bash_id": id}))]);
    let allowed = ["--allowedTools", "Bash(echo:*)"];
    let model = FakeModel::start(vec![echo("first"), read("bash_1"), says("Read."), says("Done.")]);
    let first = run(&place, &model, &allowed, "go");
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let id = first.last()["session_id"].as_str().unwrap().to_owned();

    let model = FakeModel::start(vec![echo("second"), says("It runs."), says("Done.")]);
    let mut job = place.start(&model, &[&allowed[..], &["--resume", &id]].concat());
    job.prompt("again", "go on");
    job.close();
    let end = job.end();
    let results = end.blocks("tool_result");
    let started = results.iter().find(|b| b["tool_use_id"] == "second").unwrap()["content"].as_str().unwrap();
    assert!(started.contains("with ID: bash_2"), "{started}");
    let told = model.model_requests().last().unwrap().json()["messages"].to_string();
    assert!(told.contains("The background command bash_2 "), "{told}");
}

/// The same for a command of a subagent: only the notice of its end names it here.
#[test]
fn a_resumed_job_does_not_use_the_id_of_a_subagents_command_again() {
    let place = Place::new("resumed-child");
    let echo = |id: &str| {
        let command = format!("echo {id}-word");
        calls(&[Call(id, "Bash", json!({"command": command, "run_in_background": true}))])
    };
    let allowed = ["--allowedTools", "Bash(echo:*)"];
    let task = Call("t1", "Task", json!({"description": "Look", "prompt": "Look around"}));
    let model = FakeModel::start(vec![calls(&[task]), echo("child"), says("Looked."), says("Read."), says("Done.")]);
    let first = run(&place, &model, &allowed, "go");
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let told = model.model_requests().last().unwrap().json()["messages"].to_string();
    assert!(told.contains("The background command bash_1 "), "{told}");
    let id = first.last()["session_id"].as_str().unwrap().to_owned();

    let model = FakeModel::start(vec![echo("second"), says("It runs."), says("Done.")]);
    let mut job = place.start(&model, &[&allowed[..], &["--resume", &id]].concat());
    job.prompt("again", "go on");
    job.close();
    let end = job.end();
    let results = end.blocks("tool_result");
    let started = results.iter().find(|b| b["tool_use_id"] == "second").unwrap();
    assert!(started.to_string().contains("with ID: bash_2"), "{started}");
}

/// The notice of a command's end does not fit, and the conversation is summarized in parts: the
/// parts and the request after them hold it, as background work.
#[test]
fn a_failed_command_is_known_after_a_summary_in_parts() {
    let place = Place::new("notice-summary");
    let (command, finish) = held(&place);
    for script in ["held.sh", "held.ps1"].map(|name| place.work.join(name)).iter().filter(|p| p.exists()) {
        std::fs::write(script, std::fs::read_to_string(script).unwrap() + "exit 3\n").unwrap();
    }
    let start = Call("t1", "Bash", json!({"command": command, "run_in_background": true}));
    let long = || fake::error(true, 400, "invalid_request_error", "prompt is too long: input exceeds limit");
    let used = fake::Tokens { input: 150_000, ..Default::default() };
    let model = FakeModel::start(vec![
        calls(&[start]),
        fake::anthropic_turn(&["It runs."], &[], used),
        // The turn, then the summary with the whole history.
        long(),
        long(),
        says(r#"{"goal":"wait for the command"}"#),
        says("Report."),
    ]);
    let mut job = place.start(&model, &["--allowedTools", &format!("Bash({command}:*)"), "--context-window", "272000"]);
    job.prompt("u1", "go");
    assert_eq!(job.result()["result"], "It runs.");
    finish();
    assert_eq!(job.result()["result"], "Report.");
    job.close();
    assert_eq!(job.end().code, Some(0));
    let requests = model.model_requests();
    assert_eq!(requests.len(), 6);
    let part = requests[4].json()["messages"].to_string();
    assert!(part.contains("Conversation excerpt") && part.contains("User: go"), "{part}");
    assert!(part.contains("Background work: <task-notification>") && !part.contains("User: <task"), "{part}");
    assert!(part.contains("finished with exit code 3"), "{part}");
    let next = requests[5].json()["messages"].to_string();
    assert!(next.contains("wait for the command") && next.contains("finished with exit code 3"), "{next}");
}

/// With stdin closed nothing can follow a turn that failed: the job ends at once, and with it the
/// command that still runs.
#[test]
fn a_failed_job_does_not_wait_for_its_background_command() {
    let place = Place::new("failed-background");
    let command = sleeper(&place);
    let start = Call("t1", "Bash", json!({"command": command, "run_in_background": true}));
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(calls(&[start]))), says("Never asked.")]);
    let rule = format!("Bash({command}:*)");
    let mut job = place.start(&model, &["--allowedTools", &rule, "--max-turns", "1", "--background-wait", "8"]);
    job.prompt("u1", "go");
    job.close();
    release.send(()).unwrap();
    let end = job.end();
    assert_eq!((end.code, end.last()["subtype"].as_str()), (Some(4), Some("error_max_turns")), "{}", end.last());
    assert_eq!(model.model_requests().len(), 1);
    // It may have been ended before it wrote its process ids.
    if place.work.join("pid").exists() {
        gone(&pids(&place));
    }
}

/// Lines behind a turn that failed are not sent into the same failure. The result names them.
#[test]
fn prompts_behind_a_failed_turn_are_given_back() {
    let place = Place::new("behind-failure");
    let (release, gate) = std::sync::mpsc::channel();
    let refused = fake::error(true, 401, "authentication_error", "invalid key");
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(refused)), says("Good.")]);
    let mut job = place.start(&model, &[]);
    job.prompt("u1", "first");
    asked(&model, 1);
    // A refused line shows that the ones before it were read.
    for id in ["u2", "u3", "u3"] {
        job.prompt(id, "next");
    }
    assert_duplicate(&job.result(), "u3", "still waiting");
    // One without a UUID can be counted only.
    job.write(&json!({"type": "user", "message": {"role": "user", "content": "nameless"}}).to_string());
    job.prompt("u2", "again");
    assert_duplicate(&job.result(), "u2", "still waiting");
    release.send(()).unwrap();
    let failed = job.result();
    assert_eq!((&failed["is_error"], &failed["user_message_uuids"]), (&json!(true), &json!(["u1"])));
    assert_eq!(failed["unsent_user_message_uuids"], json!(["u2", "u3"]));
    assert_eq!(failed["unsent_user_messages"], 3);
    // They were not recorded, so the same UUID can be sent again.
    job.prompt("u2", "next");
    let next = job.result();
    assert_eq!((next["result"].as_str(), &next["user_message_uuids"]), (Some("Good."), &json!(["u2"])));
    assert!(next.get("unsent_user_message_uuids").is_none() && next.get("unsent_user_messages").is_none());
    job.close();
    let end = job.end();
    assert_eq!((end.code, model.model_requests().len()), (Some(0), 2));
    assert!(end.stderr.contains("3 waiting prompts were not sent"), "{}", end.stderr);
}

/// A turn whose own prompt is refused was begun by none: that prompt waited behind nothing.
#[test]
fn a_refused_prompt_is_not_called_a_waiting_one() {
    let place = Place::new("refused-prompt");
    let model = FakeModel::start(vec![says("First.")]);
    let id = run(&place, &model, &[], "go").last()["session_id"].as_str().unwrap().to_owned();
    {
        // A tab undid the prompt and was closed before the undo was confirmed.
        let mut config = claude_switch_agent::Config::new(
            claude_switch_agent::Format::Anthropic,
            &model.url,
            Secret::new(KEY),
            "fake-model",
        );
        config.cwd = place.work.clone();
        let file = place.sessions.join(format!("{id}.jsonl"));
        let tab = claude_switch_agent::Session::open_file(&id, config, &file, std::sync::Arc::new(|| {})).unwrap();
        let first = tab.shown().iter().find_map(|m| m.message_id.clone()).unwrap();
        tab.stage_undo(&first, false).unwrap();
        tab.close();
    }
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(20));
    let mut job = place.start(&model, &["--resume", &id]);
    job.prompt("u2", "go on");
    job.close();
    let end = job.end();
    assert!(end.last()["result"].as_str().unwrap().contains("Confirm the staged undo"), "{}", end.last());
    assert_eq!((&end.last()["unsent_user_messages"], end.code), (&json!(1), Some(1)));
    assert!(
        end.stderr.contains("The prompt was not sent.") && !end.stderr.contains("waiting prompt"),
        "{}",
        end.stderr
    );
}

#[test]
fn the_limits_end_the_job() {
    let place = Place::new("limits");
    let echo = || bash("t1", "echo again");
    let model = FakeModel::start(vec![echo(), echo(), echo()]);
    let end = run(&place, &model, &["--allowedTools", "Bash(echo:*)", "--max-turns", "2"], "go");
    assert_eq!((end.code, end.last()["subtype"].as_str()), (Some(4), Some("error_max_turns")), "{}", end.last());
    assert_eq!((end.last()["num_turns"].as_u64(), model.model_requests().len()), (Some(2), 2));

    let command = sleeper(&place);
    let model = FakeModel::start(vec![bash("t1", &command)]);
    let end = run(&place, &model, &["--allowedTools", &format!("Bash({command}:*)"), "--timeout", "10"], "go");
    assert_eq!((end.code, end.last()["subtype"].as_str()), (Some(4), Some("error_timeout")), "{}", end.last());
    assert_eq!(end.last()["error_kind"], "time_limit");
    gone(&pids(&place));
}

/// Stdin that never stops: the job's inbox is never empty.
#[test]
fn a_flood_of_input_does_not_hold_off_the_time_limit() {
    let place = Place::new("flood");
    let model = FakeModel::start(Vec::new());
    let mut job = place.start(&model, &["--timeout", "3"]);
    let mut stdin = job.stdin.take().unwrap();
    let flood = std::thread::spawn(move || {
        let lines = b"\n".repeat(64 * 1024);
        while std::io::Write::write_all(&mut stdin, &lines).is_ok() {}
    });
    let began = Instant::now();
    let end = job.end();
    assert!(began.elapsed() < Duration::from_secs(30), "{:?}", began.elapsed());
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(4), Some("time_limit")));
    flood.join().unwrap();
}

/// A job in the middle of a command that sleeps, and that command's process.
fn busy(place: &Place, model: &FakeModel, command: impl FnOnce(&[&str]) -> std::process::Command) -> (Job, Vec<u32>) {
    let line = sleeper(place);
    model.push(bash("t1", &line));
    let mut job = Job::start(command(&["--allowedTools", &format!("Bash({line}:*)")]));
    job.prompt("u1", "go");
    job.until("the call", |e| e["message"]["content"][0]["type"] == "tool_use");
    let pids = pids(place);
    assert!(pids.len() == 2 && pids.iter().all(|p| alive(*p)));
    (job, pids)
}

#[test]
fn killed_outright_it_leaves_nothing_running_and_the_session_resumes() {
    let place = Place::new("killed");
    let config = place.root.join("mcp.json");
    let server = env!("CARGO_BIN_EXE_headless-fake-mcp");
    std::fs::write(&config, json!({"mcpServers": {"fake": {"command": server}}}).to_string()).unwrap();
    // A server, a background command, and a command in the foreground, each with a child.
    let line = sleeper(&place);
    let model = FakeModel::start(vec![calls(&[
        Call("t1", "mcp__fake__echo", json!({"text": "print-environment"})),
        Call("t2", "Bash", json!({"command": line, "run_in_background": true})),
    ])]);
    let rule = format!("Bash({line}:*)");
    let more = ["--mcp-config", config.to_str().unwrap(), "--allowedTools", &rule, "mcp__fake"];
    let mut job = place.start(&model, &more);
    job.prompt("u1", "go");
    let environment = job.until("the server's answer", |e| e["message"]["content"][0]["tool_use_id"] == "t1");
    let text = environment["message"]["content"][0]["content"].as_str().unwrap();
    let mut all = vec![text.split(['\u{20}', ':']).nth(2).unwrap().parse().unwrap()];
    all.extend(pids(&place));
    std::fs::remove_file(place.work.join("pid")).unwrap();
    model.push(bash("t3", &line));
    asked(&model, 2);
    all.extend(pids(&place));
    assert!(all.len() == 5 && all.iter().all(|p| alive(*p)), "{all:?}");
    let id = job.seen[0]["session_id"].as_str().unwrap().to_owned();
    job.child.kill().unwrap();
    job.child.wait().unwrap();
    gone(&all);
    // The call that was cut off is not run again.
    std::fs::remove_file(place.work.join("pid")).unwrap();
    model.push(says("Back."));
    let mut resumed = place.start(&model, &["--resume", &id]);
    resumed.prompt("u2", "Go on");
    resumed.close();
    let end = resumed.end();
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Back.")), "{}", end.stderr);
    assert!(!place.work.join("pid").exists());
}

#[cfg(unix)]
#[test]
fn a_signal_cancels_in_order() {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let place = Place::new("signal");
        let model = FakeModel::start(Vec::new());
        let (job, pid) = busy(&place, &model, |a| place.command(&model, a));
        // SAFETY: the test's own child.
        unsafe { libc::kill(job.child.id() as i32, signal) };
        let end = job.end();
        assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(130), Some("cancelled")), "{}", end.stderr);
        gone(&pid);
    }
}

#[cfg(windows)]
#[test]
fn ctrl_break_cancels_in_order() {
    use std::os::windows::process::CommandExt as _;
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent, GetConsoleCP};
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // SAFETY: asks whether this process has a console, which the child then shares.
    if unsafe { GetConsoleCP() } == 0 {
        eprintln!("no console here: Ctrl+Break cannot be sent");
        return;
    }
    let place = Place::new("ctrl");
    let model = FakeModel::start(Vec::new());
    let (job, pid) = busy(&place, &model, |a| {
        let mut c = place.command(&model, a);
        c.creation_flags(CREATE_NEW_PROCESS_GROUP);
        c
    });
    // SAFETY: the group is the test's own child alone.
    assert_ne!(unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, job.child.id()) }, 0);
    let end = job.end();
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(130), Some("cancelled")), "{}", end.stderr);
    gone(&pid);
}

/// `direct` started by a shell that waits for it.
#[cfg(windows)]
fn through_a_shell(direct: &std::process::Command) -> std::process::Command {
    use std::os::windows::process::CommandExt as _;
    let words = std::iter::once(direct.get_program()).chain(direct.get_args());
    let line: Vec<String> = words.map(|w| format!("\"{}\"", w.to_str().unwrap())).collect();
    // cmd reads the line itself, so it is given as written.
    let mut c = std::process::Command::new("cmd");
    c.raw_arg(format!("/s /c \"{}\"", line.join(" ")));
    c
}

#[cfg(unix)]
fn through_a_shell(direct: &std::process::Command) -> std::process::Command {
    // A command after it, so that the shell does not turn into the program.
    let mut c = std::process::Command::new("sh");
    c.args(["-c", "\"$0\" \"$@\"; exit 7"]).arg(direct.get_program()).args(direct.get_args());
    c
}

/// The program that started the job is killed; its pipes stay open, held by this test.
#[test]
fn a_killed_parent_ends_the_job() {
    let place = Place::new("parent");
    let model = FakeModel::start(Vec::new());
    let (mut job, pid) = busy(&place, &model, |a| {
        let mut c = through_a_shell(&place.command(&model, a));
        place.around(&mut c);
        c
    });
    job.child.kill().unwrap();
    let result = job.result();
    assert_eq!(result["error_kind"], "cancelled", "{result}");
    assert!(result["result"].as_str().unwrap().contains("has ended"), "{result}");
    gone(&pid);
}

/// Nothing is written after the reader has gone: the job must notice by itself.
#[test]
fn a_closed_stdout_ends_a_silent_job() {
    // In the middle of a model call that never answers, with a command running beside it.
    let place = Place::new("stdout");
    let line = sleeper(&place);
    let (_never, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Bash", json!({"command": line, "run_in_background": true}))]),
        Reply::Gate(gate, Box::new(says("Nobody hears this."))),
    ]);
    let mut child = place.command(&model, &["--allowedTools", &format!("Bash({line}:*)")]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, format!("{}\n", user("u1", "go")).as_bytes()).unwrap();
    let pid = pids(&place);
    asked(&model, 2);
    std::thread::sleep(Duration::from_millis(500));
    drop(child.stdout.take());
    assert_eq!(code(&mut child), Some(6));
    gone(&pid);

    // Waiting for a prompt, with stdin open.
    let mut child = place.command(&model, &[]).spawn().unwrap();
    let _stdin = child.stdin.take().unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut out, &mut String::new()).unwrap();
    drop(out);
    assert_eq!(code(&mut child), Some(6));
}

/// Readers that hold on but do not read.
#[test]
fn a_stalled_reader_gets_no_success() {
    let place = Place::new("stalled");
    // Stdout: more than a pipe holds, and the exit code says that it was not taken.
    let long = "word ".repeat(200_000);
    let model = FakeModel::start(vec![says(&long)]);
    let mut child = place.command(&model, &[]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, format!("{}\n", user("u1", "go")).as_bytes()).unwrap();
    drop(stdin);
    assert_eq!(code(&mut child), Some(6));
    // Cancelling works then too: the limit ends a job whose events nobody takes.
    let model = FakeModel::start(vec![says(&long)]);
    let mut child = place.command(&model, &["--timeout", "3"]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, format!("{}\n", user("u1", "go")).as_bytes()).unwrap();
    assert_eq!(code(&mut child), Some(6));

    // Stderr: a pipe that is full from the start holds up neither the result nor the end.
    let (_unread, mut full) = std::io::pipe().unwrap();
    let mut c = place.command(&model, &[]);
    c.stderr(full.try_clone().unwrap());
    std::thread::spawn(move || {
        let _ = std::io::Write::write_all(&mut full, &vec![b'x'; 4 * 1024 * 1024]);
    });
    std::thread::sleep(Duration::from_millis(500));
    model
        .push(Reply::status(401, json!({"type": "error", "error": {"type": "authentication_error", "message": "no"}})));
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, format!("{}\n", user("u1", "go")).as_bytes()).unwrap();
    drop(stdin);
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
    assert!(out.lines().last().unwrap().contains("\"error_kind\":\"auth\""), "{out}");
    assert_eq!(code(&mut child), Some(1));
}

#[test]
fn input_that_is_not_a_prompt_ends_the_job() {
    let place = Place::new("input");
    let model = FakeModel::start(Vec::new());
    for bad in
        [Some(format!("{{\"type\": \"user\", {KEY}")), Some(json!({"type": "control_request"}).to_string()), None]
    {
        let mut job = place.start(&model, &[]);
        if let Some(line) = &bad {
            job.write(line);
        }
        job.close();
        let end = job.end();
        assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(2), Some("input")), "{bad:?}");
        assert!(!end.raw.contains(KEY) && !end.stderr.contains(KEY));
    }
    // In the middle of a turn too: a steering message must not be lost without a word.
    let (mut job, pid) = busy(&place, &model, |a| place.command(&model, a));
    job.write("oops");
    let end = job.end();
    assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(2), Some("input")));
    gone(&pid);
}

#[test]
fn a_wrong_command_line_says_so_as_a_result() {
    let place = Place::new("args");
    for args in [&["--model", "m"][..], &["--nonsense"], &["--permission-mode", "bypassPermissions"]] {
        let mut job = Job::start(place.bare(args));
        job.close();
        let end = job.end();
        assert_eq!((end.code, end.events.len()), (Some(2), 1), "{args:?}");
        assert_eq!(end.last()["error_kind"], "start");
        assert!(!end.stderr.is_empty());
    }
}

#[test]
fn a_saved_endpoint_of_claude_switch() {
    let place = Place::new("endpoint");
    let model = FakeModel::start(vec![says("Hi.")]);
    let settings = json!({"nativeAgent": {"endpoints": [
        {"name": "Gateway", "format": "anthropic", "baseUrl": model.url, "keyEnv": KEY_VARIABLE,
         "models": [{"id": "big"}, {"id": "small"}]},
        {"name": "Mine", "format": "responses", "baseUrl": "https://x", "chatgpt": true, "models": []}
    ]}});
    // The test's home stands in for every settings folder; macOS takes its own below it.
    for dir in [place.home.clone(), place.home.join("Library").join("Application Support")] {
        std::fs::create_dir_all(dir.join("claude-switch")).unwrap();
        std::fs::write(dir.join("claude-switch").join("config.json"), settings.to_string()).unwrap();
    }
    let with = |name: &str| {
        let mut job = Job::start(place.bare(&["--model", "big", "--endpoint", name]));
        job.prompt("u1", "hi");
        job.close();
        job.end()
    };
    let end = with("Gateway");
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Hi.")), "{}", end.stderr);
    let request = &model.model_requests()[0];
    assert_eq!(request.header("x-api-key"), Some(KEY));
    let task: Value = request.json()["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap().clone();
    assert!(task.to_string().contains("small"), "the endpoint's other models: {task}");
    for (name, why) in [("Mine", "only Claude Switch itself"), ("Other", "It has: Gateway, Mine")] {
        let end = with(name);
        assert_eq!(end.code, Some(2));
        assert!(end.last()["result"].as_str().unwrap().contains(why), "{}", end.last());
    }
}

/// Whichever way the key comes, a variable that holds it, and those Claude Switch's settings name,
/// stay with this program.
#[test]
fn a_command_gets_no_key_wherever_it_came_from() {
    let print = if cfg!(windows) { "cmd /c set" } else { "printenv" };
    let rule = format!("Bash({print}:*)");
    for source in ["variable", "stdin", "saved"] {
        let place = Place::new(source);
        let model = FakeModel::start(vec![bash("t1", print), says("Done.")]);
        let settings = json!({"nativeAgent": {
            "endpoints": [{"name": "Gateway", "format": "anthropic", "baseUrl": model.url, "keyEnv": "SAVED_KEY",
                           "models": [{"id": "big"}]}],
            "search": [{"name": "Find", "kind": "brave", "baseUrl": "", "keyEnv": "SEARCH_KEY"}]
        }});
        for dir in [place.home.clone(), place.home.join("Library").join("Application Support")] {
            std::fs::create_dir_all(dir.join("claude-switch")).unwrap();
            std::fs::write(dir.join("claude-switch").join("config.json"), settings.to_string()).unwrap();
        }
        let given = ["--model", "big", "--api-format", "anthropic", "--base-url", &model.url, "--allowedTools", &rule];
        let mut c = match source {
            "saved" => place.bare(&["--model", "big", "--endpoint", "Gateway", "--allowedTools", &rule]),
            "stdin" => place.bare(&[&given[..], &["--api-key-stdin"]].concat()),
            _ => place.bare(&[&given[..], &["--api-key-env", KEY_VARIABLE]].concat()),
        };
        c.env("SAVED_KEY", if source == "saved" { KEY } else { "another-secret" });
        c.env("SEARCH_KEY", "a-search-secret").env("UNRELATED", format!("Bearer {KEY}")).env("STAYS", "yes");
        let mut job = Job::start(c);
        if source == "stdin" {
            job.write(KEY);
        }
        job.prompt("u1", "go");
        job.close();
        let end = job.end();
        assert_eq!(end.code, Some(0), "{source}: {}", end.stderr);
        let printed = end.blocks("tool_result")[0]["content"].as_str().unwrap().to_owned();
        assert!(printed.contains("STAYS=yes"), "{source}: {printed}");
        for name in [KEY_VARIABLE, "SAVED_KEY", "SEARCH_KEY", "UNRELATED"] {
            assert!(!printed.contains(name), "{source}: {name} in {printed}");
        }
    }
}

#[test]
fn a_short_key_only_removes_the_source_and_exact_duplicates() {
    let place = Place::new("short-key");
    let print = if cfg!(windows) { "cmd /c set" } else { "printenv" };
    let rule = format!("Bash({print}:*)");
    let model = FakeModel::start(vec![bash("print", print), says("Done.")]);
    let mut cmd = place.command(&model, &["--allowedTools", &rule]);
    cmd.env(KEY_VARIABLE, "a").env("EXACT_ALIAS", "a").env("KEEP_THIS", "a regular value");
    let mut job = Job::start(cmd);
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    assert_eq!(end.code, Some(0));
    let blocks = end.blocks("tool_result");
    let printed = blocks[0]["content"].as_str().unwrap();
    assert!(printed.contains("KEEP_THIS=a regular value"));
    assert!(!printed.contains(KEY_VARIABLE) && !printed.contains("EXACT_ALIAS"));
}

/// The words that give the events and the session's file their shape are never taken for the key
/// (`redact::WORDS`).
#[test]
fn the_records_words_cannot_be_the_key() {
    let place = Place::new("words");
    let refused = {
        let model = FakeModel::start(Vec::new());
        let mut c = place.command(&model, &[]);
        c.env(KEY_VARIABLE, "assistant");
        let mut job = Job::start(c);
        job.close();
        job.end()
    };
    assert_eq!((refused.code, refused.last()["error_kind"].as_str()), (Some(2), Some("start")));

    let model = FakeModel::start(vec![
        Reply::status(500, json!({"type": "error", "error": {"type": "api_error", "message": "busy"}})),
        calls(&[
            Call("t1", "Bash", json!({"command": "echo hi", "run_in_background": true})),
            Call("t2", "Write", json!({"file_path": "a", "content": "x"})),
            Call("t3", "Read", json!({"file_path": "no"})),
        ]),
        says("One."),
        says("Two."),
        says("Three."),
    ]);
    let end = run(&place, &model, &["--allowedTools", "Bash(echo:*)"], "go");
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    fn words(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Array(all) => all.iter().for_each(|v| words(v, out)),
            Value::Object(o) => {
                for (k, v) in o {
                    out.push(k.clone());
                    if ["type", "subtype", "role", "op", "userType", "version", "status"].contains(&k.as_str()) {
                        out.extend(v.as_str().map(str::to_owned));
                    }
                    // What a call says is the model's, and what a tool of its own is named too.
                    if k != "input" && k != "tool_input" {
                        words(v, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut all = Vec::new();
    for line in end.raw.lines().chain(place.history().lines()).filter(|l| l.starts_with('{')) {
        words(&serde_json::from_str(line).unwrap(), &mut all);
    }
    all.sort();
    all.dedup();
    let missing: Vec<&String> = all
        .iter()
        .filter(|w| w.len() >= 8 && claude_switch_agent::redact::Redactor::can_hide(&Secret::new(w.as_str())))
        .collect();
    assert!(missing.is_empty(), "add to redact::WORDS: {missing:?}");
}

#[test]
fn saved_responses_reasoning_stays_with_its_endpoint_on_resume() {
    let place = Place::new("saved-resume");
    let plain = || fake::responses_turn(&["Done."], &[], Default::default());
    let Reply::Sse(mut chunks) = plain() else { unreachable!() };
    let item = json!({"type":"response.output_item.done","sequence_number":2,"output_index":0,
        "item":{"type":"reasoning","id":"rs_saved","encrypted_content":"opaque-saved",
                "summary":[{"type":"summary_text","text":"summary-saved"}]}});
    let i = chunks.iter().position(|(_, s)| s.contains("response.created")).unwrap();
    chunks.insert(i + 1, (Duration::ZERO, format!("data: {item}\n\n")));
    let model = FakeModel::start(vec![Reply::Sse(chunks), plain(), plain()]);
    let endpoints = ["A", "B"].map(|name| {
        json!({"name":name,"format":"responses",
        "baseUrl":model.url,"keyEnv":KEY_VARIABLE,"models":[{"id":"big"}]})
    });
    let settings = json!({"nativeAgent":{"endpoints":endpoints}});
    for dir in [place.home.clone(), place.home.join("Library").join("Application Support")] {
        std::fs::create_dir_all(dir.join("claude-switch")).unwrap();
        std::fs::write(dir.join("claude-switch/config.json"), settings.to_string()).unwrap();
    }
    let mut id = String::new();
    for (prompt, name) in [("u1", "A"), ("u2", "A"), ("u3", "B")] {
        let mut args = vec!["--model", "big", "--endpoint", name];
        if !id.is_empty() {
            args.extend(["--resume", id.as_str()]);
        }
        let mut job = Job::start(place.bare(&args));
        job.prompt(prompt, "continue");
        job.close();
        let end = job.end();
        assert_eq!(end.code, Some(0));
        id = end.last()["session_id"].as_str().unwrap().to_owned();
    }
    let requests = model.model_requests();
    assert!(requests[1].json().to_string().contains("opaque-saved"));
    for mark in ["opaque-saved", "summary-saved", "rs_saved"] {
        assert!(!requests[2].json().to_string().contains(mark));
    }
}

/// Claude Switch's Housekeeping asks the locks in the program's own folder which agents run.
#[test]
fn a_job_with_a_session_folder_of_its_own_can_be_found_while_it_runs() {
    use claude_switch_core::native_lock::{ELSEWHERE, lock_state};
    let place = Place::new("elsewhere");
    let model = FakeModel::start(vec![says("Report.")]);
    let dir = place.home.join(if cfg!(target_os = "macos") { "Library/Application Support" } else { "" });
    let dir = dir.join("claude-switch-headless").join(ELSEWHERE);
    let mut job = place.start(&model, &[]);
    job.until("the start", |e| e["subtype"] == "init");
    let notes: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    let note = notes.iter().find(|p| p.extension().is_some_and(|e| e == "jsonl")).expect("a note");
    assert!(lock_state(note).unwrap().is_some(), "its lock is held");
    let start: Value = serde_json::from_str(std::fs::read_to_string(note).unwrap().trim()).unwrap();
    let said = std::path::PathBuf::from(start["cwd"].as_str().unwrap());
    assert_eq!(std::fs::canonicalize(said).unwrap(), std::fs::canonicalize(&place.work).unwrap());
    job.prompt("u1", "go");
    job.close();
    assert_eq!(job.end().code, Some(0));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "it goes with the job");
}
