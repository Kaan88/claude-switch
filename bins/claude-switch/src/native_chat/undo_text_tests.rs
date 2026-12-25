//! Undo puts the undone message back in the message box: the real port and pane against the
//! scripted gateway, with the session in a file so that a chat can be closed and opened again.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::FakeModel;
use claude_switch_agent::{Config, Format, Secret, Session};
use claude_switch_core::transcript::Picture;
use mdshared_ui::keys::{KeyName, Mods};

use super::tests::answer;
use super::*;
use crate::opencode_chat::types::{Attach, Command, DraftText};
use crate::opencode_chat_tab::ChatPane;
use crate::view::opencode::OpenCodePane;

const KEY: &str = "fixture-undo-secret";

struct Shared(Arc<NativePort>);
impl Port for Shared {
    fn send(&self, command: Command) -> bool {
        self.0.send(command)
    }
    fn drain(&self) -> Vec<Update> {
        self.0.drain()
    }
    fn native_target(&self, pending: bool) -> Option<SendTarget> {
        self.0.native_target(pending)
    }
    fn submitting(&self, ids: &[String]) {
        self.0.submitting(ids);
    }
    fn native_unsent(&self) -> Vec<Unsent> {
        self.0.native_unsent()
    }
    fn native_is_held(&self, id: &str) -> bool {
        self.0.native_is_held(id)
    }
}

struct Chat {
    port: Arc<NativePort>,
    pane: OpenCodePane,
    woke: mpsc::Receiver<()>,
    dir: std::path::PathBuf,
    operation: u64,
}

impl Chat {
    fn open(model: &FakeModel, dir: &std::path::Path, draft: DraftText, unsent: Vec<Unsent>) -> Chat {
        let (tx, woke) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake: Wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new(KEY), "sonnet");
        config.claude_home = None;
        config.cwd = dir.to_path_buf();
        config.system_prompt = "Test.".into();
        config.rules = claude_switch_agent::rules::Rules::new(&[], &[], true).shared();
        let session = Session::open_file("s", config, &dir.join("session.jsonl"), wake.clone()).unwrap();
        let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
        // Without a target the pane keeps every message.
        let opened = Some(SendTarget { endpoint: Default::default(), model: model_ref.clone() });
        let meter = Arc::new(Meter { opened, ..Default::default() });
        let port = NativePort::new(session, model_ref, Some(200_000), meter, wake).with_home(None);
        port.inner.lock().unwrap().status.models[0].images = Some(true);
        let port = Arc::new(port.with_unsent(unsent.clone()));
        let attach = Attach { folder: dir.to_path_buf(), session: Some("s".into()), unsent, ..Default::default() };
        let mut pane = OpenCodePane::with_attach(Box::new(Shared(port.clone())), attach, draft);
        pane.set_native();
        let mut chat = Chat { port, pane, woke, dir: dir.to_path_buf(), operation: 100 };
        chat.until("ready", |c| c.pane.status().loaded);
        chat
    }

    fn new(name: &str, answers: usize) -> (FakeModel, Chat) {
        // One more for the chat's own name.
        let model = FakeModel::start((0..=answers).map(|n| answer(&format!("Answer {n}."))).collect());
        let chat = Chat::open(&model, &super::tests::tempfile_dir(name), DraftText::default(), Vec::new());
        (model, chat)
    }

    /// Closed and opened again from the row that the window saves of it.
    fn reopen(self, model: &FakeModel) -> Chat {
        let draft = ChatPane::draft(&self.pane).map(crate::resume_tabs::round_trip_opencode_draft);
        let unsent = crate::resume_tabs::round_trip_opencode_unsent(self.pane.attach().unsent);
        let draft = draft.unwrap_or_default();
        let dir = self.dir.clone();
        drop(self);
        Chat::open(model, &dir, draft, unsent)
    }

    fn until(&mut self, what: &str, done: impl Fn(&Chat) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.pane.drain();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?}", self.pane.status());
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
        }
    }

    fn op(&mut self) -> u64 {
        self.operation += 1;
        self.operation
    }

    fn answered(&mut self, prompts: usize) {
        self.until("answered", |c| {
            c.pane.status().run == RunState::Idle && c.prompts().len() == prompts && !c.session().is_running()
        });
    }

    fn session(&self) -> Arc<Session> {
        self.port.inner.lock().unwrap().session.clone()
    }

    /// Every prompt of the history, undone ones too: its id and text.
    fn prompts(&self) -> Vec<(String, String)> {
        let rows = self.session().shown();
        rows.into_iter()
            .filter_map(|s| match s.kind {
                ShownKind::Prompt(text) => Some((s.message_id?, text)),
                _ => None,
            })
            .collect()
    }

    fn send(&mut self, text: impl Into<PromptText>) {
        let (operation, before) = (self.op(), self.prompts().len());
        let id = crate::opencode_chat::new_message_id();
        assert!(self.port.send(Command::Send { operation, id, text: text.into() }));
        self.answered(before + 1);
    }

    /// Undoes to prompt number `at`.
    fn undo(&mut self, at: usize) {
        let id = self.prompts()[at].0.clone();
        assert!(self.port.send(Command::RevertStage { message_id: id.clone(), files: false }));
        self.until("staged", |c| {
            let status = c.pane.status();
            status.revert_busy.is_none() && status.revert.as_ref().is_some_and(|r| r.message_id == id)
        });
    }

    fn redo(&mut self) {
        let expected = self.pane.status().revert.clone().unwrap();
        assert!(self.port.send(Command::RevertClear { expected, restore_files: false }));
        self.until("redone", |c| c.pane.status().revert_busy.is_none() && c.pane.status().revert.is_none());
    }

    fn boxed(&self) -> PromptText {
        ChatPane::draft(&self.pane).unwrap_or_default().prompt
    }

    /// The messages that wait outside the box.
    fn kept(&self) -> Vec<String> {
        self.pane.attach().unsent.into_iter().map(|u| u.text.full).collect()
    }

    fn press(&mut self, name: KeyName, now: Instant) {
        self.pane.key(Some(&name), Mods::default(), None, false, now);
        self.pane.drain();
    }
}

/// How many model calls the conversation made: not the one that names the chat.
fn calls(model: &FakeModel) -> usize {
    model.model_requests().iter().filter(|r| !r.json()["system"].to_string().contains("You name chat sessions")).count()
}

fn carded() -> PromptText {
    let mut text = PromptText::from("Look at this:\na\nb\nc\nd\nand the picture");
    text.pastes.push(14..21);
    text.pictures = vec![Picture::inline("image/png", vec![1, 2, 3])].into();
    text
}

#[test]
fn undo_brings_the_first_undone_message_back_with_its_cards_and_redo_takes_it_out() {
    let (model, mut chat) = Chat::new("undo-text-first", 3);
    let first = carded();
    chat.send(first.clone());
    chat.send("Second");
    chat.send("Third");
    chat.undo(0);
    assert_eq!(chat.boxed(), first, "the first of three, its card and its picture");
    assert_eq!(chat.kept(), Vec::<String>::new());
    chat.redo();
    assert_eq!(chat.boxed(), PromptText::default());
    assert_eq!(chat.kept(), Vec::<String>::new());
    assert_eq!(chat.prompts().len(), 3);
    assert_eq!(calls(&model), 3);
}

#[test]
fn undo_from_the_box_returns_the_newest_message_and_a_confirmed_send_goes_once() {
    let (model, mut chat) = Chat::new("undo-text-once", 3);
    chat.send("First");
    chat.send("Second");
    let now = Instant::now();
    chat.pane.text("/undo", now);
    chat.press(KeyName::Enter, now);
    chat.press(KeyName::Char('2'), now + Duration::from_secs(1));
    chat.until("staged", |c| c.pane.status().revert.is_some() && c.pane.status().revert_busy.is_none());
    assert_eq!(chat.boxed().full, "Second");
    chat.pane.text(" again", now);
    // It asks first. The card closes on the first key, so the second is a letter in the empty box.
    chat.press(KeyName::Enter, now + Duration::from_secs(2));
    assert_eq!(calls(&model), 2);
    chat.press(KeyName::Char('1'), now + Duration::from_secs(4));
    chat.press(KeyName::Char('1'), now + Duration::from_secs(4));
    chat.press(KeyName::Backspace, now + Duration::from_secs(5));
    chat.press(KeyName::Enter, now + Duration::from_secs(5));
    chat.until("sent", |c| c.pane.status().run == RunState::Idle && c.pane.status().outgoing.is_empty());
    chat.answered(2);
    let texts = |c: &Chat| c.prompts().into_iter().map(|(_, text)| text).collect::<Vec<_>>();
    assert_eq!(texts(&chat), ["First", "Second again"]);
    let mut chat = chat.reopen(&model);
    chat.pane.drain();
    assert_eq!((chat.boxed(), chat.kept()), (PromptText::default(), Vec::new()));
    assert_eq!(texts(&chat), ["First", "Second again"]);
    assert_eq!(calls(&model), 3);
}

#[test]
fn an_undo_confirmed_twice_sends_one_message() {
    let (model, mut chat) = Chat::new("undo-text-confirmed-twice", 3);
    chat.send("First");
    chat.send("Second");
    chat.undo(1);
    let expected = chat.pane.status().revert.clone().unwrap();
    let confirm = |chat: &mut Chat, id: &str| {
        let (operation, id) = (chat.op(), id.to_owned());
        let (text, expected) = ("Second again".into(), Box::new(expected.clone()));
        assert!(chat.port.send(Command::SendCommitRevert { operation, id, text, expected }));
    };
    let id = crate::opencode_chat::new_message_id();
    confirm(&mut chat, &id);
    confirm(&mut chat, &id);
    chat.answered(2);
    // Another confirmation of it finds the undo final: its message waits, unsent.
    confirm(&mut chat, &crate::opencode_chat::new_message_id());
    chat.until("refused", |c| c.pane.status().notice.is_some());
    chat.answered(2);
    let texts: Vec<_> = chat.prompts().into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["First", "Second again"]);
    assert_eq!(calls(&model), 3);
}

/// Another program keeps one of two files open, so Redo puts back only the other.
#[cfg(windows)]
#[test]
fn after_a_redo_that_failed_on_a_file_redo_and_a_confirmed_send_still_work() {
    use claude_switch_agent::fake::{Call, Tokens, anthropic_turn};
    use std::os::windows::fs::OpenOptionsExt as _;
    for send in [false, true] {
        let dir = super::tests::tempfile_dir(if send { "undo-text-held-send" } else { "undo-text-held-redo" });
        let files = ["a.txt", "b.txt"].map(|name| dir.join(name));
        let writes = |text: &str| {
            let call = |id: &str, file: &std::path::Path| {
                Call(format!("{id}-{text}").leak(), "Write", serde_json::json!({"file_path": file, "content": text}))
            };
            anthropic_turn(&[], &[call("a", &files[0]), call("b", &files[1])], Tokens::default())
        };
        let model = FakeModel::start(vec![
            writes("one"),
            answer("First."),
            answer("Title"),
            writes("two"),
            answer("Second."),
            answer("Third."),
        ]);
        let mut chat = Chat::open(&model, &dir, DraftText::default(), Vec::new());
        chat.send("First");
        chat.until("named", |c| c.session().title().is_some());
        chat.send("Second");
        let now = || files.each_ref().map(|f| std::fs::read_to_string(f).unwrap());
        assert_eq!(now(), ["two", "two"]);
        let message_id = chat.prompts()[1].0.clone();
        assert!(chat.port.send(Command::RevertStage { message_id, files: true }));
        chat.until("staged", |c| c.pane.status().revert.is_some() && c.pane.status().revert_busy.is_none());
        assert_eq!(now(), ["one", "one"]);

        // Others may read the file (FILE_SHARE_READ), not replace it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&files[1]).unwrap();
        let expected = chat.pane.status().revert.clone().unwrap();
        assert!(chat.port.send(Command::RevertClear { expected, restore_files: true }));
        chat.until("failed", |c| c.pane.status().revert_busy.is_none());
        drop(held);
        assert_eq!(now(), ["two", "one"]);
        let expected = chat.pane.status().revert.clone().expect("the conversation is still undone");
        let listed: Vec<_> = expected.files.iter().map(|f| f.file.as_str()).collect();
        assert_eq!((listed, expected.hidden_messages), (vec!["b.txt"], 1), "only what is still undone");
        if send {
            let (operation, id) = (chat.op(), crate::opencode_chat::new_message_id());
            let expected = Box::new(expected);
            assert!(chat.port.send(Command::SendCommitRevert { operation, id, text: "Third".into(), expected }));
            chat.until("sent", |c| c.pane.status().revert.is_none());
            chat.answered(2);
            assert_eq!(chat.prompts()[1].1, "Third");
            assert_eq!(now(), ["two", "one"]);
        } else {
            assert!(chat.port.send(Command::RevertClear { expected, restore_files: true }));
            chat.until("redone", |c| c.pane.status().revert_busy.is_none());
            assert_eq!(chat.pane.status().revert, None, "{:?}", chat.pane.status().notice);
            assert_eq!(now(), ["two", "two"]);
        }
    }
}

#[test]
fn a_file_undone_twice_shows_as_the_last_undo_left_it() {
    let dir = super::tests::tempfile_dir("undo-text-twice");
    let made = dir.join("made");
    let undo = claude_switch_agent::undo::Undo::open(dir.join("u"));
    for (anchor, text) in [("A", "one"), ("B", "two")] {
        undo.before_change(anchor, &made).unwrap();
        std::fs::write(&made, text).unwrap();
        undo.after_change(anchor, &made, text.as_bytes());
    }
    let both = ["A".to_owned(), "B".to_owned()];
    undo.stage("B", &both[1..], true).unwrap();
    let staged = undo.stage("A", &both, true).unwrap();
    let files = revert_info(&staged, &dir, 1).files;
    let shown: Vec<_> = files.iter().map(|f| (f.file.as_str(), f.status.as_str())).collect();
    assert_eq!(shown, [("made", "deleted")]);
}

#[test]
fn undo_with_a_draft_in_the_box_keeps_it_and_shows_the_message_beside_it() {
    let (model, mut chat) = Chat::new("undo-text-draft", 2);
    chat.send("First");
    chat.send(carded());
    let now = Instant::now();
    chat.pane.text("My draft", now);
    chat.undo(1);
    assert_eq!(chat.boxed().full, "My draft");
    assert_eq!(chat.kept(), [carded().full]);
    assert_eq!(chat.pane.attach().unsent[0].text, carded(), "with its card and its picture");
    // Undone further, the earlier message takes its place.
    chat.undo(0);
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("My draft", vec!["First".to_owned()]));
    chat.redo();
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("My draft", Vec::new()));

    // Put in the box by hand, it is the user's: Redo leaves both.
    chat.undo(1);
    // It has its row, without another event.
    chat.until("beside", |c| c.pane.status().outgoing.iter().any(|o| o.state == SendState::Draft));
    let (operation, id) = (chat.op(), chat.pane.attach().unsent[0].id.clone());
    assert!(chat.port.send(Command::TakeBack { operation, id }));
    chat.pane.drain();
    let both = format!("My draft\n\n{}", carded().full);
    assert_eq!((chat.boxed().full, chat.kept()), (both.clone(), Vec::new()));
    chat.redo();
    assert_eq!((chat.boxed().full, chat.kept()), (both.clone(), Vec::new()));
    // The same message can come back again after that.
    chat.undo(1);
    assert_eq!((chat.boxed().full, chat.kept()), (both, vec![carded().full]));
    assert_eq!(calls(&model), 2);
}

#[test]
fn undo_again_replaces_an_untouched_message_and_never_an_edited_one() {
    let (_model, mut chat) = Chat::new("undo-text-again", 3);
    for text in ["First", "Second", "Third"] {
        chat.send(text);
    }
    chat.undo(2);
    assert_eq!(chat.boxed().full, "Third");
    chat.undo(1);
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("Second", Vec::new()));
    chat.pane.text(" edited", Instant::now());
    chat.undo(0);
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("Second edited", vec!["First".to_owned()]));
    chat.redo();
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("Second edited", Vec::new()));
}

#[test]
fn undo_text_survives_closing_the_chat_and_comes_back_only_once() {
    for draft in ["", "My draft"] {
        let (model, mut chat) = Chat::new("undo-text-restart", 2);
        chat.send("First");
        chat.send(carded());
        chat.pane.text(draft, Instant::now());
        chat.undo(1);
        let expect =
            if draft.is_empty() { (carded(), Vec::new()) } else { (PromptText::from(draft), vec![carded().full]) };
        for _ in 0..2 {
            chat = chat.reopen(&model);
            assert!(chat.pane.status().revert.is_some());
            assert_eq!((chat.boxed(), chat.kept()), expect);
        }
        chat.redo();
        assert_eq!((chat.boxed(), chat.kept()), (PromptText::from(draft), Vec::new()));
        assert_eq!(calls(&model), 2);
    }
}

#[test]
fn undo_of_what_the_program_wrote_leaves_the_box_alone() {
    let (_model, mut chat) = Chat::new("undo-text-program", 5);
    let operation = chat.op();
    let id = crate::opencode_chat::new_message_id();
    assert!(chat.port.send(Command::Handover { operation, id, text: "Summary of the old chat".into() }));
    chat.answered(1);
    assert!(chat.session().send_if_idle("Continue the task."));
    chat.answered(2);
    assert!(chat.session().send_from_tab_if_idle("Message from tab 2".into()));
    chat.answered(3);
    chat.send("Mine");
    for at in [2, 1, 0] {
        chat.undo(at);
        assert_eq!((chat.boxed(), chat.kept()), (PromptText::default(), Vec::new()), "prompt {at}");
    }
    chat.redo();
    // The user's own message after them does come back, and goes when the undo passes it.
    chat.undo(3);
    assert_eq!(chat.boxed().full, "Mine");
    chat.undo(2);
    assert_eq!((chat.boxed(), chat.kept()), (PromptText::default(), Vec::new()));
}

#[test]
fn undo_of_a_slash_command_returns_the_line_the_user_typed() {
    let model = FakeModel::start(vec![answer("Fixed."), answer("A name.")]);
    let dir = super::tests::tempfile_dir("undo-text-command");
    std::fs::create_dir_all(dir.join(".claude/commands")).unwrap();
    std::fs::write(dir.join(".claude/commands/fix.md"), "Fix issue $ARGUMENTS and say what changed.\n").unwrap();
    let mut chat = Chat::open(&model, &dir, DraftText::default(), Vec::new());
    let operation = chat.op();
    assert!(chat.port.send(Command::NativeSlash {
        operation,
        id: crate::opencode_chat::new_message_id(),
        name: "fix".into(),
        text: "#12".into(),
        prompt: "/fix #12".into(),
    }));
    chat.answered(1);
    assert_eq!(chat.prompts()[0].1, "Fix issue #12 and say what changed.");
    // One that waited through a restart still knows its line.
    let typed = Some(Box::new(PromptText::from("/fix #12")));
    let waiting =
        vec![Unsent::new("msg_1".to_owned(), PromptText { full: "Fix issue #12".into(), typed, ..Default::default() })];
    assert_eq!(crate::resume_tabs::round_trip_opencode_unsent(waiting.clone()), waiting);
    let mut chat = chat.reopen(&model);
    chat.undo(0);
    assert_eq!(chat.boxed().full, "/fix #12");
    chat.redo();
    assert_eq!(chat.boxed(), PromptText::default());
}

#[test]
fn undo_says_when_a_key_or_a_picture_did_not_come_back() {
    let (model, mut chat) = Chat::new("undo-text-lost", 2);
    chat.send(format!("Try {KEY} there").as_str());
    chat.send(carded());
    chat.undo(0);
    let text = chat.boxed().full;
    assert!(text.starts_with("Try ") && text.ends_with(" there") && !text.contains(KEY), "{text}");
    let notice = ChatPane::composer_notice(&chat.pane).unwrap_or_default();
    assert!(notice.contains("key"), "{notice}");
    chat.redo();
    assert_eq!(chat.boxed(), PromptText::default());

    // The picture's data in the history is damaged.
    let file = chat.dir.join("session.jsonl");
    let dir = chat.dir.clone();
    drop(chat);
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("AQID"));
    std::fs::write(&file, saved.replace("AQID", "!!!!")).unwrap();
    let mut chat = Chat::open(&model, &dir, DraftText::default(), Vec::new());
    chat.undo(1);
    let text = chat.boxed();
    assert_eq!((text.full, text.pictures.len(), text.unavailable), (carded().full, 0, true));
    let notice = ChatPane::composer_notice(&chat.pane).unwrap_or_default();
    assert!(notice.contains("picture"), "{notice}");
}

#[test]
fn undo_that_fails_changes_nothing_in_the_box() {
    let (_model, mut chat) = Chat::new("undo-text-failed", 2);
    chat.send("First");
    chat.send("Second");
    chat.undo(1);
    assert_eq!(chat.boxed().full, "Second");
    assert!(chat.port.send(Command::RevertStage { message_id: "gone".into(), files: false }));
    chat.until("refused", |c| c.pane.status().revert_busy.is_none() && c.pane.status().notice.is_some());
    assert_eq!((chat.boxed().full.as_str(), chat.kept()), ("Second", Vec::new()));
}
