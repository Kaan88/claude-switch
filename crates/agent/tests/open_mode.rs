//! Open mode: every tool runs unasked, anywhere; only file tools still ask, for `.env` files and
//! private places. Leaving it holds for calls that have not started.

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::command_safety::Shell;
use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::path_policy::EnvView;
use claude_switch_agent::rules::Rules;
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

fn open_rules() -> Rules {
    let mut rules = Rules::default();
    rules.open = true;
    rules
}

fn session(model: &FakeModel, cwd: &Path, rules: Rules) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.to_owned();
    config.claude_home = None;
    config.rules = rules.shared();
    config.mcp_servers =
        vec![ServerSpec { name: "fake".into(), command: env!("CARGO_BIN_EXE_fake-mcp").into(), ..Default::default() }];
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) || (s.is_asking() && !s.is_running()) {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn calls(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens::default())
}

fn says(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn bash(command: &str) -> Value {
    json!({"command": command})
}

/// A forced delete in the shell the tool runs.
fn remove(what: &str) -> String {
    if cfg!(windows) { format!("Remove-Item -Recurse -Force {what}") } else { format!("rm -rf {what}") }
}

fn asks(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Ask { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

fn result<'a>(events: &'a [Event], call: &str) -> (&'a str, bool) {
    events
        .iter()
        .find_map(|e| match e {
            Event::ToolResult { id, output, is_error } if id == call => Some((output.as_str(), *is_error)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{call} has no result: {events:?}"))
}

#[test]
fn open_asks_only_for_file_tools_on_env_files_and_private_places() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let own = home.path().join("switch");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
    let home_text = home.path().to_str().unwrap();
    let env = EnvView::from_pairs([("HOME", home_text), ("USERPROFILE", home_text)]);
    let mut rules = open_rules();
    rules.private = vec![own.to_str().unwrap().to_owned()];
    let allows =
        |rules: &Rules, name: &str, input: Value| rules.allows_with_env(dir.path(), Shell::Bash, name, &input, &env);
    let elsewhere = tempfile::tempdir().unwrap();
    let at = |p: &Path| p.to_str().unwrap().to_owned();
    for (name, input) in [
        ("Bash", json!({"command": "rm -rf build"})),
        ("Bash", json!({"command": "git push --force"})),
        ("Bash", json!({"command": "eval \"$X\"; $cmd < .env > ../out"})),
        ("Bash", json!({"command": "if true; then echo 'unterminated"})),
        ("Bash", json!({"command": format!("cat {home_text}/.ssh/id_rsa")})),
        ("Bash", json!({"command": "echo hi", "outside_sandbox": true})),
        ("Write", json!({"file_path": "src/a.rs", "content": ""})),
        ("Write", json!({"file_path": ".git/hooks/pre-commit", "content": ""})),
        ("Edit", json!({"file_path": ".mcp.json"})),
        ("Write", json!({"file_path": at(&elsewhere.path().join("x.txt")), "content": ""})),
        ("Write", json!({"file_path": ".env.example", "content": ""})),
        ("Read", json!({"file_path": ".env.example"})),
        ("Read", json!({"file_path": at(&elsewhere.path().join("x.txt"))})),
        ("Grep", json!({"pattern": "x"})),
        ("Glob", json!({"pattern": "**"})),
        ("WebFetch", json!({"url": "https://example.com"})),
        ("WebSearch", json!({"query": "x"})),
        ("mcp__any__tool", json!({})),
    ] {
        assert!(allows(&rules, name, input.clone()), "{name} {input}");
        if !matches!(name, "Read" | "Grep" | "Glob") {
            assert!(!allows(&Rules::default(), name, input.clone()), "the default still asks: {name} {input}");
        }
    }
    for (name, input) in [
        ("Read", json!({"file_path": ".env"})),
        ("Read", json!({"file_path": ".env.local"})),
        ("Grep", json!({"pattern": "x", "path": ".env"})),
        ("Write", json!({"file_path": ".env", "content": ""})),
        ("Edit", json!({"file_path": "sub/.env"})),
        ("Read", json!({"file_path": at(&home.path().join(".ssh").join("id_rsa"))})),
        ("Write", json!({"file_path": at(&home.path().join(".ssh").join("config")), "content": ""})),
        ("Read", json!({"file_path": at(&own.join("keys"))})),
        ("Write", json!({"file_path": at(&own.join("keys")), "content": ""})),
        ("AskUserQuestion", json!({"questions": []})),
    ] {
        assert!(!allows(&rules, name, input.clone()), "{name} {input}");
    }
}

#[test]
fn open_runs_a_whole_turn_unasked_and_past_the_checks_at_launch() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::create_dir_all(dir.path().join("build")).unwrap();
    let outside = elsewhere.path().join("out.txt");
    let model = FakeModel::start(vec![
        calls(&[
            Call("b1", "Bash", bash(&format!("{}; {}", remove("build"), "echo $HOME"))),
            Call("w1", "Write", json!({"file_path": ".git/info.txt", "content": "a"})),
            Call("w2", "Write", json!({"file_path": outside.to_str().unwrap(), "content": "b"})),
            Call("m1", "mcp__fake__echo", json!({"text": "hello"})),
        ]),
        says("Done."),
    ]);
    let (s, wake) = session(&model, dir.path(), open_rules());
    s.send("go");
    let events = settle(&s, &wake);
    assert!(asks(&events).is_empty(), "{events:?}");
    for call in ["b1", "w1", "w2", "m1"] {
        assert!(!result(&events, call).1, "{call}: {events:?}");
    }
    assert!(!dir.path().join("build").exists());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "b");
    assert!(dir.path().join(".git/info.txt").exists());
}

/// Calls of one reply were let through in Open, and the tab leaves it before they start.
#[test]
fn leaving_open_holds_for_calls_that_have_not_started() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".env"), "A=1").unwrap();
    let model = FakeModel::start(vec![
        calls(&[
            Call("r1", "Read", json!({"file_path": ".env"})),
            Call("b1", "Bash", json!({"command": "echo ran > ran.txt"})),
            Call("w1", "Write", json!({"file_path": "new.txt", "content": "a"})),
            Call("m1", "mcp__fake__echo", json!({"text": "hello"})),
        ]),
        says("Done."),
    ]);
    let (s, wake) = session(&model, dir.path(), open_rules());
    s.send("go");
    let events = settle(&s, &wake);
    assert_eq!(asks(&events), ["r1"], "the .env file asks, the others were let through");
    s.rules().write().unwrap().open = false;
    s.answer("r1", Answer::Once);
    let events = settle(&s, &wake);
    assert_eq!(result(&events, "r1"), (result(&events, "r1").0, false));
    for call in ["b1", "w1", "m1"] {
        let (text, failed) = result(&events, call);
        assert!(failed && text.contains("Settings changed"), "{call}: {text}");
    }
    assert!(!dir.path().join("ran.txt").exists() && !dir.path().join("new.txt").exists());
}

/// Cards that wait when the tab goes over to Open settle by the rule; the question stays.
#[test]
fn going_open_settles_the_cards_it_allows() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("build")).unwrap();
    let question = json!({"questions": [{"question": "Which?", "header": "Q", "multiSelect": false,
        "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b"}]}]});
    let model = FakeModel::start(vec![
        calls(&[
            Call("b1", "Bash", bash(&remove("build"))),
            Call("w1", "Write", json!({"file_path": ".vscode/a.json", "content": "a"})),
            Call("m1", "mcp__fake__echo", json!({"text": "hello"})),
            Call("e1", "Write", json!({"file_path": ".env", "content": "a"})),
            Call("q1", "AskUserQuestion", question),
        ]),
        says("Done."),
    ]);
    let (s, wake) = session(&model, dir.path(), Rules::default());
    s.send("go");
    assert_eq!(asks(&settle(&s, &wake)).len(), 5);
    assert!(!s.allow_pending_by_rule("b1"), "Ask allows none of them");
    s.rules().write().unwrap().open = true;
    for call in ["b1", "w1", "m1"] {
        assert!(s.allow_pending_by_rule(call), "{call}");
    }
    assert!(!s.allow_pending_by_rule("e1") && !s.allow_pending_by_rule("q1"));
    s.answer("e1", Answer::Reject);
    s.answer("q1", Answer::Reply("A".into()));
    let events = settle(&s, &wake);
    for call in ["b1", "w1", "m1"] {
        assert!(!result(&events, call).1, "{call}: {events:?}");
    }
    assert!(!dir.path().join(".env").exists());
}

#[test]
fn a_subagent_runs_by_its_tabs_mode_as_it_is_now() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Task", json!({"description": "Do", "prompt": "Do it"}))]),
        calls(&[Call("c1", "Bash", bash("echo child > child.txt"))]),
        says("Child done."),
        says("Done."),
    ]);
    let (s, wake) = session(&model, dir.path(), open_rules());
    s.send("go");
    let events = settle(&s, &wake);
    assert!(!result(&events, "t1").1);
    assert!(dir.path().join("child.txt").exists());
    let child = s.child(&s.children()[0].id).unwrap();
    assert!(Arc::ptr_eq(child.rules(), s.rules()), "a later change reaches it too");
}
