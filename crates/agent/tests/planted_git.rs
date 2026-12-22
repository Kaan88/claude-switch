//! In Sandbox mode a Git command leaves the sandbox by a saved approval only while every repository
//! in the project is one the user has approved.

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn repository(at: &Path) {
    std::fs::create_dir_all(at).unwrap();
    let out = std::process::Command::new("git").args(["init", "-q"]).current_dir(at).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

struct Tab {
    session: Session,
    wake: mpsc::Receiver<()>,
    events: Vec<Event>,
}

impl Tab {
    /// Sends a prompt or goes on after an answer, until the turn is over or a card waits.
    fn settle(&mut self) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        self.events.clear();
        loop {
            self.events.extend(self.session.drain());
            let asked =
                self.events.iter().find_map(|e| if let Event::Ask { id, .. } = e { Some(id.clone()) } else { None });
            if asked.is_some() && self.session.is_asking() && !self.session.is_running() {
                return asked;
            }
            if self.events.iter().any(|e| matches!(e, Event::Idle(_))) {
                return None;
            }
            assert!(Instant::now() < deadline, "{:?}", self.events);
            let _ = self.wake.recv_timeout(Duration::from_millis(50));
        }
    }

    fn result(&self, call: &str) -> (bool, String) {
        let found = self.events.iter().find_map(|e| match e {
            Event::ToolResult { id, output, is_error, .. } if id == call => Some((*is_error, output.clone())),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no result of {call}: {:?}", self.events))
    }
}

#[test]
fn a_new_repository_is_named_before_git_runs_outside() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    repository(&work);
    let mut script = Vec::new();
    for n in 1..=5 {
        let call = Call(&format!("t{n}"), "Bash", json!({"command": "git status --short", "outside_sandbox": true}));
        script.push(fake::anthropic_turn(&[], &[call], Tokens::default()));
        script.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    }
    let model = FakeModel::start(script);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = work.clone();
    let on_wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open("s", config, Conversation::empty(), on_wake).unwrap();
    {
        let mut rules = session.rules().write().unwrap();
        rules.auto = true;
        rules.sandbox_mode = true;
        rules.approved_repositories = Some(dir.path().join("approved.json"));
        assert!(rules.add_outside_command("git status"));
    }
    let mut tab = Tab { session, wake, events: Vec::new() };

    // The rule covers the command, but the repository was never seen.
    tab.session.send("one");
    assert_eq!(tab.settle().as_deref(), Some("t1"));
    let why = tab.session.ask_reason("t1").unwrap();
    assert!(why.contains("Git repositories here that are new") && why.contains(".git"), "{why}");
    tab.session.answer("t1", Answer::Once);
    assert_eq!(tab.settle(), None);
    assert!(!tab.result("t1").0);
    tab.session.send("two");
    assert_eq!(tab.settle(), None, "approved once, the rule holds again");
    assert!(!tab.result("t2").0);

    // One that a sandboxed command planted.
    repository(&work.join("src/.vscode/planted"));
    tab.session.send("three");
    assert_eq!(tab.settle().as_deref(), Some("t3"));
    let why = tab.session.ask_reason("t3").unwrap();
    assert!(why.contains("planted") && !why.contains("this folder"), "{why}");
    // A change of the rules neither lets it through nor takes the line away.
    tab.session.rules().write().unwrap().add_path("docs/**");
    tab.session.refresh_ask_reasons();
    assert!(!tab.session.allow_pending_by_rule("t3"));
    assert_eq!(tab.session.ask_reason("t3"), Some(why));
    // Another comes while the card waits: the approval is not for that one.
    repository(&work.join("later"));
    tab.session.answer("t3", Answer::Once);
    assert_eq!(tab.settle(), None);
    let (failed, text) = tab.result("t3");
    assert!(failed && text.contains("later") && !text.contains("planted"), "{text}");
    tab.session.send("four");
    assert_eq!(tab.settle().as_deref(), Some("t4"));
    tab.session.answer("t4", Answer::ForSession);
    assert_eq!(tab.settle(), None);
    assert!(!tab.result("t4").0, "{:?}", tab.result("t4"));

    // Without Sandbox mode (the headless binary's auto mode) the rule decides alone.
    repository(&work.join("more"));
    tab.session.rules().write().unwrap().sandbox_mode = false;
    tab.session.send("five");
    assert_eq!(tab.settle(), None);
}
