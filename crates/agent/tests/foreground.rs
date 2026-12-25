//! Sending a waiting message must keep the original command and report its one completion.
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use serde_json::json;

#[test]
fn send_without_stopping_delivers_the_message_then_one_command_result() {
    // The release file only appears after the next model step. A normal foreground wait
    // could never complete this turn, and starting the command twice would write two lines.
    let command = if cfg!(windows) {
        "Add-Content started run; while (!(Test-Path go)) { Start-Sleep -Milliseconds 50 }; Get-Content result"
    } else {
        "echo run >> started; while [ ! -e go ]; do sleep 0.05; done; cat result"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("fg", "Bash", json!({"command": command}))], Tokens::default()),
        fake::anthropic_turn(&["Working."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("result"), "finished-once").unwrap();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    config.wake = true;
    let (tx, rx) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let session = Session::open_file("fg", config, &dir.path().join("session.jsonl"), wake).unwrap();
    let mut idles = 0;
    let mut taken = Vec::new();
    let mut until = |what: &str, done: &dyn Fn(usize) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            for event in session.drain() {
                match event {
                    Event::Ask { id, name, .. } if name == "Bash" => session.answer(&id, Answer::Once),
                    Event::Idle(end) => {
                        assert_eq!(end, End::Done);
                        idles += 1;
                    }
                    Event::Taken(id) => taken.push(id),
                    _ => {}
                }
            }
            if done(idles) {
                break;
            }
            assert!(Instant::now() < deadline, "{what}");
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
    };
    session.send("Run it");
    until("command started", &|_| session.can_move_foreground() && dir.path().join("started").exists());
    let stale = session.send("retracted");
    assert!(session.take_back_submission(&stale));
    let queued = session.send("check-the-docs");
    assert!(!session.move_foreground(&stale));
    assert!(session.move_foreground(&queued));
    until("the next step ran before the command finished", &|n| n == 1 && !session.is_running());
    assert!(!session.can_move_foreground());
    assert_eq!(session.shells().len(), 1);
    assert!(session.shells()[0].ended.is_none());
    let messages = model.model_requests()[1].json()["messages"].to_string();
    let moved = messages.find("was moved to the background with ID: bash_").unwrap();
    assert!(!messages.contains("did not finish in"));
    assert!(!messages.contains("retracted"));
    assert_eq!(messages.matches("check-the-docs").count(), 1);
    assert!(moved < messages.find("check-the-docs").unwrap());
    std::fs::write(dir.path().join("go"), "go").unwrap();
    until("completion reported", &|n| n == 2 && !session.is_running());
    assert_eq!(taken.iter().filter(|id| **id == queued).count(), 1);
    assert_eq!(std::fs::read_to_string(dir.path().join("started")).unwrap().lines().count(), 1);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    let last = requests[2].json()["messages"].to_string();
    assert_eq!(last.matches("finished-once").count(), 1);
    assert_eq!(last.matches("<task-notification>").count(), 1);
    assert!(!session.has_pending_news());
}

#[test]
fn moving_the_first_command_keeps_later_commands_in_order() {
    // These are separate tool calls in one assistant message. The last command depends
    // on the second finishing, even if the user lets the first continue in the background.
    let [build, stage, commit] = if cfg!(windows) {
        [
            "Set-Content building yes; while (!(Test-Path finish)) { Start-Sleep -Milliseconds 50 }",
            "Set-Content staging yes; while (!(Test-Path release)) { Start-Sleep -Milliseconds 50 }; Set-Content staged yes",
            "if (Test-Path staged) { Set-Content committed ready } else { Set-Content committed early }",
        ]
    } else {
        [
            "echo yes > building; while [ ! -e finish ]; do sleep 0.05; done",
            "echo yes > staging; while [ ! -e release ]; do sleep 0.05; done; echo yes > staged",
            "if [ -e staged ]; then echo ready; else echo early; fi > committed",
        ]
    };
    let call = |id, command: &str| Call(id, "Bash", json!({"command":command}));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[call("build", build), call("stage", stage), call("commit", commit)],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Working."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    config.wake = true;
    config.rules.write().unwrap().shell = true;
    let session = Session::open_file("order", config, &path("session.jsonl"), Arc::new(|| {})).unwrap();
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            for event in session.drain() {
                if let Event::Ask { id, .. } = event {
                    session.answer(&id, Answer::Once);
                }
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    session.send("build, stage, commit");
    until("first command", &|| path("building").exists() && session.can_move_foreground());
    let queued = session.send("report progress");
    assert!(session.move_foreground(&queued));
    until("second command", &|| {
        path("staging").exists() && (session.can_move_foreground() || path("committed").exists())
    });
    let second_waited = session.can_move_foreground() && !path("committed").exists();
    std::fs::write(path("release"), "yes").unwrap();
    until("last command finished", &|| path("committed").exists() && !session.is_running());
    std::fs::write(path("finish"), "yes").unwrap();
    until("background command finished", &|| session.shells().iter().all(|shell| shell.ended.is_some()));
    assert_eq!(std::fs::read_to_string(path("committed")).unwrap().trim(), "ready");
    assert!(second_waited, "the second command did not get its own foreground wait");
    assert_eq!(session.shells().len(), 1);
}
