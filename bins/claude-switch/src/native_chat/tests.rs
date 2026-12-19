//! A native tab's port against the scripted gateway: what the pane gets for a whole turn, an
//! edit that asks, Stop, and commands the agent does not have.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, Format, Secret, Session};
use claude_switch_core::transcript::{ItemKind, ToolCard, ToolState};
use serde_json::json;

use super::*;
use crate::opencode_chat::types::Command;

struct Pane {
    port: NativePort,
    woke: mpsc::Receiver<()>,
    items: BTreeMap<ItemId, Item>,
    status: Status,
    put_back: Vec<String>,
    resets: usize,
}

fn open(model: &FakeModel, cwd: &std::path::Path) -> Pane {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("k"), "sonnet");
    config.cwd = cwd.to_path_buf();
    config.system_prompt = "Test.".into();
    let session = Session::open("native-1", config, Default::default(), wake.clone()).unwrap();
    let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    let mut pane = Pane {
        port: NativePort::new(session, model_ref, Some(200_000), wake),
        woke: rx,
        items: BTreeMap::new(),
        status: Status::default(),
        put_back: Vec::new(),
        resets: 0,
    };
    pane.drain();
    pane
}

impl Pane {
    fn drain(&mut self) {
        for u in self.port.drain() {
            match u {
                Update::Items { reset, upsert, remove, .. } => {
                    if reset {
                        self.items.clear();
                        self.resets += 1;
                    }
                    for id in remove {
                        self.items.remove(&id);
                    }
                    self.items.extend(upsert);
                }
                Update::Status(s) => self.status = *s,
                Update::PutBack { text, .. } => self.put_back.push(text.full),
            }
        }
    }

    /// Drains until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&Pane) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.drain();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?} {:?}", self.status.run, self.items);
            let _ = self.woke.recv_timeout(Duration::from_millis(100));
        }
    }

    fn send(&mut self, operation: u64, id: &str, text: &str) {
        assert!(self.port.send(Command::Send { operation, id: id.into(), text: text.into() }));
    }

    fn kinds(&self) -> Vec<&ItemKind> {
        self.items.values().map(|i| &i.kind).collect()
    }
}

fn answer(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input: 100, output: 5, ..Tokens::default() })
}

#[test]
fn a_new_tab_is_ready_and_empty_and_a_turn_shows_prompt_and_answer() {
    let dir = tempfile_dir("turn");
    let model = FakeModel::start(vec![answer("Hello there.")]);
    let mut pane = open(&model, &dir);
    assert_eq!(pane.status.link, LinkState::Ready { version: "native".into() });
    assert!(pane.status.loaded && pane.status.session.is_none() && pane.items.is_empty());
    assert_eq!(pane.status.panels.mcp, McpLoadState::Ready(Vec::new()));
    pane.send(1, "msg-1", "Say hello");
    pane.drain();
    assert_eq!(pane.status.acknowledged_operation, 1);
    assert_eq!(pane.status.turn_number, 1);
    pane.until("answered", |p| p.status.run == RunState::Idle && p.items.len() >= 2);
    let kinds = pane.kinds();
    assert!(matches!(kinds[0], ItemKind::Prompt { text, .. } if text == "Say hello"), "{kinds:?}");
    assert!(matches!(kinds.last().unwrap(), ItemKind::Assistant { markdown, .. } if markdown == "Hello there."));
    assert!(pane.status.outgoing.is_empty(), "the sent message left the outbox");
    assert_eq!(pane.status.session.as_deref(), Some("native-1"));
    assert_eq!(pane.status.panels.context.tokens, Some(105));
    assert_eq!(pane.resets, 1, "only the first build is a reset");
}

#[test]
fn an_edit_asks_shows_its_card_and_runs_once_allowed() {
    let dir = tempfile_dir("edit");
    std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
    let path = dir.join("a.txt").to_string_lossy().into_owned();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("r1", "Read", json!({"file_path": path}))],
            Tokens { input: 10, output: 5, ..Tokens::default() },
        ),
        fake::anthropic_turn(
            &[],
            &[Call("e1", "Edit", json!({"file_path": path, "old_string": "two", "new_string": "three"}))],
            Tokens { input: 10, output: 5, ..Tokens::default() },
        ),
        answer("Done."),
    ]);
    let mut pane = open(&model, &dir);
    pane.send(1, "msg-1", "Change two to three");
    pane.until("asked", |p| !p.status.asks.is_empty());
    let Ask::Permission(ask) = &pane.status.asks[0] else { panic!("a permission ask") };
    assert_eq!((ask.action.as_str(), ask.resources.clone()), ("edit", vec![path.clone()]));
    let edit = pane.items.values().find(|i| matches!(&i.kind, ItemKind::Tool { name, .. } if name == "Edit")).unwrap();
    assert!(matches!(&edit.kind, ItemKind::Tool { card: Some(ToolCard::Edit { added: 1, removed: 1, .. }), .. }));
    let key = ask.key.clone();
    assert!(pane.port.send(Command::Permission { key, decision: Decision::Once, message: None }));
    pane.until("done", |p| p.status.run == RunState::Idle && p.status.asks.is_empty());
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\nthree\n");
    assert_eq!(pane.status.answers.processed, 1);
    assert_eq!(pane.status.answers.succeeded.back(), Some(&1));
    let states: Vec<_> =
        pane.items
            .values()
            .filter_map(|i| {
                if let ItemKind::Tool { name, state, .. } = &i.kind { Some((name.clone(), *state)) } else { None }
            })
            .collect();
    assert_eq!(states, vec![("Read".into(), ToolState::Ok), ("Edit".into(), ToolState::Ok)]);
}

#[test]
fn a_rejected_edit_leaves_the_file_and_the_turn_ends() {
    let dir = tempfile_dir("reject");
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    let path = dir.join("a.txt").to_string_lossy().into_owned();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("w1", "Write", json!({"file_path": path, "content": "x"}))],
            Tokens::default(),
        ),
        answer("Fine, left it."),
    ]);
    let mut pane = open(&model, &dir);
    pane.send(1, "msg-1", "Overwrite it");
    pane.until("asked", |p| !p.status.asks.is_empty());
    let Ask::Permission(ask) = pane.status.asks[0].clone() else { panic!() };
    assert!(pane.port.send(Command::Permission { key: ask.key, decision: Decision::Reject, message: None }));
    pane.until("ended", |p| {
        p.status.run == RunState::Idle
            && p.kinds()
                .iter()
                .any(|k| matches!(k, ItemKind::Assistant { markdown, .. } if markdown == "Fine, left it."))
    });
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
}

#[test]
fn stop_ends_the_turn_and_a_queued_message_is_held() {
    let dir = tempfile_dir("stop");
    let (gate, open_gate) = mpsc::channel::<()>();
    let model = FakeModel::start(vec![Reply::Gate(open_gate, Box::new(answer("late")))]);
    let mut pane = open(&model, &dir);
    pane.send(1, "msg-1", "Take your time");
    pane.drain();
    assert_eq!(pane.status.run, RunState::Running);
    pane.send(2, "msg-2", "And then this");
    pane.drain();
    assert_eq!(pane.status.outgoing.iter().find(|o| o.id == "msg-2").map(|o| o.state.clone()), Some(SendState::Queued));
    assert!(pane.port.send(Command::Stop));
    pane.drain();
    assert_eq!(pane.status.run, RunState::Stopping);
    pane.until("stopped", |p| p.status.run == RunState::Idle);
    let held = pane.status.outgoing.iter().find(|o| o.id == "msg-2").map(|o| o.state.clone());
    assert_eq!(held, Some(SendState::Held), "{:?}", pane.status.outgoing);
    assert!(pane.port.send(Command::TakeBack { operation: 3, id: "msg-2".into() }));
    pane.drain();
    assert_eq!(pane.put_back, vec!["And then this".to_owned()]);
    assert!(pane.status.outgoing.is_empty());
    drop(gate);
}

#[test]
fn commands_only_opencode_has_are_refused_with_their_text_put_back() {
    let dir = tempfile_dir("refuse");
    let model = FakeModel::start(Vec::new());
    let mut pane = open(&model, &dir);
    let command = Command::Slash {
        operation: 4,
        id: "cs_action_1".into(),
        name: "init".into(),
        text: String::new(),
        raw: "/init".into(),
    };
    assert!(pane.port.send(command));
    assert!(pane.port.send(Command::ListSessions { request: 9 }));
    pane.drain();
    assert_eq!(pane.status.acknowledged_operation, 4);
    assert_eq!(pane.put_back, vec!["/init".to_owned()]);
    assert_eq!(pane.status.notice.as_deref(), Some(NOT_HERE));
    assert!(matches!(&pane.status.sessions, Some(SessionList { request: 9, rows: Err(_) })));
    assert!(model.model_requests().is_empty());
}

fn tempfile_dir(name: &str) -> std::path::PathBuf {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-chat-{name}"));
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::mem::forget(scratch);
    dir
}
