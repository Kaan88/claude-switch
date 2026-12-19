//! The binary as a program drives it (docs/NATIVE-AGENT-HEADLESS.md): real processes, the scripted
//! model server.

mod common;

use std::time::{Duration, Instant};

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

#[test]
fn auto_mode_runs_in_the_sandbox_or_refuses_to_start() {
    let place = Place::new("auto");
    let model =
        FakeModel::start(vec![bash("t1", "echo made > made.txt"), bash("t2", "rm -rf made.txt"), says("Done.")]);
    let end = run(&place, &model, &["--permission-mode", "auto"], "go");
    if claude_switch_agent::sandbox::available().is_err() {
        assert_eq!((end.code, end.last()["error_kind"].as_str()), (Some(2), Some("start")));
        assert!(end.last()["result"].as_str().unwrap().contains("sandbox"));
        assert!(model.requests().is_empty(), "nothing ran without the sandbox");
        return;
    }
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    assert!(place.work.join("made.txt").exists(), "{:#?}", end.events);
    let denied = end.last()["permission_denials"].to_string();
    assert!(denied.contains("t2") && !denied.contains("t1"), "{denied}");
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
    assert!(refused(&place.home, &id).contains("belongs to"));
    assert!(refused(&place.work, "00000000-0000-4000-8000-000000000000").contains("no session"));
    refused(&place.work, "../../etc/passwd");

    let end = run(&place, &model, &["--resume", &id], "Which word?");
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Plum.")));
    assert_eq!(end.events[0]["session_id"], id.as_str());
    let again = model.model_requests()[1].json()["messages"].to_string();
    assert!(again.contains("Remember plum") && again.contains("The word is plum."), "{again}");
    assert!(!place.home.join("claude-switch").exists(), "nothing in Claude Switch's folder");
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
    assert_eq!(
        (last["subtype"].as_str(), last["error_kind"].as_str()),
        (Some("error_during_execution"), Some("provider"))
    );
    assert!(last["is_error"] == true && last["result"].as_str().unwrap().contains("the backend is down"), "{last}");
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
fn a_background_command_that_never_ends_does_not_hold_the_job() {
    let place = Place::new("server");
    let command = sleeper(&place);
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Bash", json!({"command": command, "run_in_background": true}))]),
        says("Started."),
        says("Report."),
    ]);
    let end = run(&place, &model, &["--allowedTools", &format!("Bash({command}:*)"), "--background-wait", "5"], "go");
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Report.")), "{}", end.stderr);
    if let Ok(pid) = std::fs::read_to_string(place.work.join("pid")) {
        gone(pid.trim().parse().unwrap());
    }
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
    let end = run(&place, &model, &["--allowedTools", &format!("Bash({command}:*)"), "--timeout", "8"], "go");
    assert_eq!((end.code, end.last()["subtype"].as_str()), (Some(4), Some("error_timeout")), "{}", end.last());
    assert_eq!(end.last()["error_kind"], "time_limit");
    gone(pid(&place));
}

/// A job in the middle of a command that sleeps, and that command's process.
fn busy(place: &Place, model: &FakeModel, command: impl FnOnce(&[&str]) -> std::process::Command) -> (Job, u32) {
    let line = sleeper(place);
    model.push(bash("t1", &line));
    let mut job = Job::start(command(&["--allowedTools", &format!("Bash({line}:*)")]));
    job.prompt("u1", "go");
    job.until("the call", |e| e["message"]["content"][0]["type"] == "tool_use");
    let pid = pid(place);
    assert!(alive(pid));
    (job, pid)
}

#[test]
fn killed_outright_it_leaves_nothing_running_and_the_session_resumes() {
    let place = Place::new("killed");
    let model = FakeModel::start(Vec::new());
    let (mut job, pid) = busy(&place, &model, |a| place.command(&model, a));
    let id = job.seen[0]["session_id"].as_str().unwrap().to_owned();
    job.child.kill().unwrap();
    job.child.wait().unwrap();
    gone(pid);
    // The call that was cut off is not run again.
    std::fs::remove_file(place.work.join("pid")).unwrap();
    model.push(says("Back."));
    let end = run(&place, &model, &["--resume", &id], "Go on");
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
        gone(pid);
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
    gone(pid);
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
    gone(pid);
}

#[test]
fn a_closed_stdout_ends_the_job() {
    let place = Place::new("stdout");
    let model = FakeModel::start(Vec::new());
    let line = sleeper(&place);
    let (open, gate) = std::sync::mpsc::channel();
    model.push(calls(&[Call("t1", "Bash", json!({"command": line, "run_in_background": true}))]));
    model.push(Reply::Gate(gate, Box::new(says("Nobody hears this."))));
    let mut c = place.command(&model, &["--allowedTools", &format!("Bash({line}:*)")]);
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, format!("{}\n", user("u1", "go")).as_bytes()).unwrap();
    let pid = pid(&place);
    drop(child.stdout.take());
    open.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "it still runs");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(6));
    gone(pid);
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
    gone(pid);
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
