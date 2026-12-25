//! M3 S5: background shells. Bash with run_in_background answers at once; BashOutput reads what
//! is new and whether it runs; KillShell ends the shell and what it started; the session's end
//! ends them all.

use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_agent::tools::shells::{BashOutput, Ending, KillShell};
use claude_switch_agent::tools::{Context, Handler, bash};
use serde_json::{Map, Value, json};

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn context() -> Arc<Context> {
    let dir = std::env::temp_dir().join(format!("cs-agent-shells-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(Context::new(dir))
}

fn start(cx: &Context, command: &str) -> String {
    let input = obj(json!({"command": command, "run_in_background": true, "description": "a test shell"}));
    let answer = claude_switch_agent::runtime::get().block_on(bash::run(cx, "t", &input, &[])).unwrap();
    let id = answer.split("ID: ").nth(1).unwrap().split('.').next().unwrap().to_owned();
    assert!(id.starts_with("bash_"), "{answer}");
    id
}

fn read(cx: &Context, id: &str, filter: Option<&str>) -> String {
    let mut input = json!({"bash_id": id});
    if let Some(f) = filter {
        input["filter"] = json!(f);
    }
    BashOutput.call(cx, &obj(input)).unwrap()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
const TWO_LINES_THEN_WAIT: &str = "Write-Output one; Write-Output two; Start-Sleep -Seconds 60";
#[cfg(not(windows))]
const TWO_LINES_THEN_WAIT: &str = "echo one; echo two; sleep 60";

#[cfg(windows)]
const QUICK: &str = "Write-Output done; exit 3";
#[cfg(not(windows))]
const QUICK: &str = "echo done; exit 3";

#[test]
fn a_background_shell_answers_at_once_and_its_output_is_read_in_parts() {
    let cx = context();
    let started = Instant::now();
    let id = start(&cx, TWO_LINES_THEN_WAIT);
    assert!(started.elapsed() < Duration::from_secs(20), "did not wait for the command");
    let list = cx.shells.list();
    assert_eq!((list.len(), list[0].title.as_str(), list[0].ended.clone()), (1, "a test shell", None));
    let seen = std::sync::Mutex::new(String::new());
    until("two lines", || {
        let out = read(&cx, &id, None);
        assert!(out.starts_with("Status: running"), "{out}");
        let mut seen = seen.lock().unwrap();
        seen.push_str(&out);
        seen.contains("one") && seen.contains("two")
    });
    // A standalone handler has no conversation. Rereading the same range
    // is side-effect free. The session tests exercise incremental reads.
    let again = read(&cx, &id, None);
    assert!(again.starts_with("Status: running") && again.contains("two"), "{again}");
    assert!(read(&cx, &id, Some("^zzz")).contains("(no new output)"));

    let killed = KillShell.call(&cx, &obj(json!({"shell_id": id}))).unwrap();
    assert!(killed.contains("Ended"), "{killed}");
    let cx3 = cx.clone();
    until("ended", move || cx3.shells.list()[0].ended.is_some());
    assert_eq!(cx.shells.list()[0].ended.as_ref().unwrap().0, Ending::Killed);
    assert!(read(&cx, &id, None).starts_with("Status: ended with KillShell"));
}

#[test]
fn a_finished_shell_reports_its_exit_code_and_unknown_ids_are_refused() {
    let cx = context();
    let id = start(&cx, QUICK);
    let cx2 = cx.clone();
    until("finished", move || cx2.shells.list()[0].ended.is_some());
    assert_eq!(cx.shells.list()[0].ended.as_ref().unwrap().0, Ending::Exit(3));
    let out = read(&cx, &id, Some("done"));
    assert!(out.starts_with("Status: finished, exit code 3") && out.contains("done"), "{out}");
    assert!(BashOutput.call(&cx, &obj(json!({"bash_id": "bash_99"}))).is_err());
    assert!(KillShell.call(&cx, &obj(json!({"shell_id": id}))).unwrap().contains("already ended"));
}

#[test]
fn a_background_filter_finds_matches_outside_the_preview() {
    let cx = context();
    let command =
        if cfg!(windows) { "1..6000 | ForEach-Object { \"line $_\" }" } else { "seq 1 6000 | sed 's/^/line /'" };
    let id = start(&cx, command);
    until("finished", || cx.shells.list()[0].ended.is_some());
    assert!(read(&cx, &id, Some("^line 3000$")).contains("line 3000"));
}

#[test]
fn dropping_the_session_ends_its_shells() {
    let cx = context();
    let marker = cx.cwd.join(format!("marker-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    #[cfg(windows)]
    let command = format!("Start-Sleep -Seconds 3; Set-Content -Path '{}' -Value x", marker.display());
    #[cfg(not(windows))]
    let command = format!("sleep 3; touch '{}'", marker.display());
    start(&cx, &command);
    drop(cx);
    std::thread::sleep(Duration::from_secs(5));
    assert!(!marker.exists(), "the shell ran on after its session ended");
}

#[test]
fn background_commands_have_no_interactive_input() {
    let cx = context();
    let command = if cfg!(windows) {
        "if ($env:GIT_TERMINAL_PROMPT -ne '0') { exit 3 }; Read-Host 'value'"
    } else {
        "test \"$GIT_TERMINAL_PROMPT\" = 0 || exit 3; IFS= read -r value"
    };
    let id = start(&cx, command);
    until("input prompt ended", || cx.shells.list()[0].ended.is_some());
    assert_eq!(cx.shells.list()[0].ended.as_ref().unwrap().0, Ending::Exit(1));
    let out = read(&cx, &id, None).to_ascii_lowercase();
    assert!(out.contains("without interactive input") || out.contains("noninteractive"), "{out}");
}

fn foreground_pid(path: &std::path::Path) -> Option<u32> {
    // Set-Content and shell redirection create the file before the PID is visible.
    // Both writers finish the line, so a partial number cannot identify another process.
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.strip_suffix('\n')?;
    Some(line.trim().parse().expect("invalid foreground child PID"))
}

#[test]
fn the_foreground_pid_is_ready_only_after_the_shell_writes_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fg-child.pid");
    assert_eq!(foreground_pid(&path), None);
    for (text, expected) in [("", None), ("12", None), ("1234\r\n", Some(1234)), ("5678\n", Some(5678))] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(foreground_pid(&path), expected);
    }
}

#[test]
fn stop_ends_foreground_command_with_descendants_while_background_shell_continues() {
    use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
    use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
    use oi_kit_provider_types::conversation::Conversation;
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let bg_done = dir.path().join("bg-done.txt");
    let fg_pid_file = dir.path().join("fg-child.pid");
    let fg_done = dir.path().join("fg-done.txt");
    #[cfg(windows)]
    let bg_cmd = format!("Start-Sleep -Seconds 3; Set-Content -Path '{}' -Value bg-ok", bg_done.display());
    #[cfg(not(windows))]
    let bg_cmd = format!("sleep 3; echo bg-ok > '{}'", bg_done.display());
    // Not a sleep: a long one is refused in the foreground.
    #[cfg(windows)]
    let fg_cmd = format!(
        "$p = Start-Process powershell.exe -NoNewWindow -ArgumentList '-NoProfile -Command \"ping -n 60 127.0.0.1 | Out-Null; Set-Content ''{}'' bad\"' -PassThru; Set-Content -Encoding ascii '{}' $p.Id; $p.WaitForExit()",
        fg_done.display(),
        fg_pid_file.display()
    );
    #[cfg(not(windows))]
    let fg_cmd = format!(
        "(tail -f /dev/null && echo bad > '{}') & echo $! > '{}'; wait",
        fg_done.display(),
        fg_pid_file.display()
    );

    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("bg", "Bash", json!({"command": bg_cmd, "run_in_background": true, "description": "bg"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&[], &[Call("fg", "Bash", json!({"command": fg_cmd}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.path().to_path_buf();
    config.wake = true;
    let session = Session::open(
        "stop-shells",
        config,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    )
    .unwrap();
    session.rules().write().unwrap().add_command("");
    // Allow both calls without asking by answering once when prompted.
    session.send("go");
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut answered_bg = false;
    let mut answered_fg = false;
    let fg_pid = loop {
        if let Some(pid) = foreground_pid(&fg_pid_file) {
            break pid;
        }
        for ev in session.drain() {
            if let Event::Ask { id, .. } = ev {
                if id == "bg" && !answered_bg {
                    answered_bg = true;
                    session.answer("bg", claude_switch_agent::Answer::Once);
                } else if id == "fg" && !answered_fg {
                    answered_fg = true;
                    session.answer("fg", claude_switch_agent::Answer::Once);
                }
            }
        }
        assert!(Instant::now() < deadline, "foreground child did not start");
        let _ = rx.recv_timeout(Duration::from_millis(50));
    };

    // Press Stop: foreground command and its descendant must end; background shell follows existing rule (keeps running).
    session.stop();
    let mut stopped = false;
    while !stopped {
        for ev in session.drain() {
            if matches!(ev, Event::Idle(End::Stopped)) {
                stopped = true;
            }
        }
        assert!(Instant::now() < deadline, "session did not stop");
        let _ = rx.recv_timeout(Duration::from_millis(50));
    }
    assert!(!fg_done.exists(), "foreground descendant should have been ended by Stop");
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: synchronize-only check on the PID spawned by this test.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, fg_pid);
            if !h.is_null() {
                assert_eq!(WaitForSingleObject(h, 3000), WAIT_OBJECT_0, "foreground descendant survived Stop");
                CloseHandle(h);
            }
        }
    }
    #[cfg(unix)]
    {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            // SAFETY: signal 0 checks process existence only.
            if unsafe { libc::kill(fg_pid as i32, 0) } != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_ne!(unsafe { libc::kill(fg_pid as i32, 0) }, 0, "foreground descendant survived Stop");
    }

    // Background shell continues after Stop and finishes on its own (its notice waits for the user's next message).
    // The file is there a moment before its words are.
    until("background shell finishes after Stop", || {
        std::fs::read_to_string(&bg_done).is_ok_and(|text| text.trim() == "bg-ok")
    });
    assert!(!session.is_running(), "background completion after Stop must not auto-start a turn");
}
