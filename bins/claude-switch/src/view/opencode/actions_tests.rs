//! UI tests for OpenCode native chat slash command menu, `/compact` progress UI, and Undo/Redo
//! confirmation card and staged-revert Redo banner.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::{DARK, LIGHT};

use super::composer::ToolbarHit;
use super::revert::RevertHit;
use super::{OpenCodePane, PaneEvent};
use crate::opencode_chat::types::{
    AgentInfo, Command, CommandInfo, CompactionState, LinkState, ModelInfo, ModelRef, Port, RevertFile, RevertInfo,
    RunState, Status, Update,
};

#[derive(Clone, Default)]
struct TestPort {
    updates: Arc<Mutex<VecDeque<Update>>>,
    commands: Arc<Mutex<Vec<Command>>>,
}

impl TestPort {
    fn push(&self, u: Update) {
        self.updates.lock().unwrap().push_back(u);
    }

    fn take_commands(&self) -> Vec<Command> {
        std::mem::take(&mut self.commands.lock().unwrap())
    }
}

impl Port for TestPort {
    fn send(&self, command: Command) -> bool {
        self.commands.lock().unwrap().push(command);
        true
    }

    fn drain(&self) -> Vec<Update> {
        self.updates.lock().unwrap().drain(..).collect()
    }
}

fn ready_status_with_commands() -> Status {
    Status {
        link: LinkState::Ready { version: "2.5.1".into() },
        run: RunState::Idle,
        session: Some("ses_01".into()),
        title: Some("Actions test".into()),
        agent: Some("build".into()),
        model: Some(ModelRef { provider: "stub".into(), id: "stub-alpha".into(), variant: None }),
        agents: vec![AgentInfo { id: "build".into(), name: "Build".into() }],
        models: vec![ModelInfo {
            provider: "stub".into(),
            id: "stub-alpha".into(),
            name: "Stub Alpha".into(),
            variants: Vec::new(),
        }],
        commands: vec![
            CommandInfo { name: "review".into(), description: "Review local changes".into() },
            CommandInfo { name: "init".into(), description: "Initialize project rules".into() },
        ],
        loaded: true,
        ..Status::default()
    }
}

fn seed_two_prompts(port: &TestPort) {
    port.push(Update::Items {
        reset: true,
        upsert: vec![
            (
                ItemId { offset: 100, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        text: "First question".into(),
                        uuid: Some("msg_u1".into()),
                        pastes: Vec::new(),
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
            (
                ItemId { offset: 200, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant { markdown: "First answer.".into(), thought: false },
                },
            ),
            (
                ItemId { offset: 300, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        text: "Edit sample.txt".into(),
                        uuid: Some("msg_u2".into()),
                        pastes: Vec::new(),
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
            (
                ItemId { offset: 400, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant { markdown: "Edited sample.txt.".into(), thought: false },
                },
            ),
        ],
        remove: Vec::new(),
    });
}

fn paint(pane: &mut OpenCodePane) {
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 700.0), Instant::now(), false, true);
}

#[test]
fn slash_menu_opens_filters_fills_and_dispatches_server_and_unknown_commands() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    paint(&mut pane);

    let now = Instant::now();
    // Typing "/" opens the slash popup.
    pane.text("/", now);
    assert!(pane.composer.slash_open(), "typing / must open slash menu");
    paint(&mut pane);
    assert!(pane.composer.slash_bounds().h > 0.0);

    // Filter to "/rev" and press Tab -> fills "/review ".
    pane.text("rev", now);
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "/review ");
    assert!(!pane.composer.slash_open(), "Tab fill closes popup");

    // Add arguments and press Enter -> dispatches Command::SlashCommand!
    pane.text("HEAD~1", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "");
    assert_eq!(
        port.take_commands(),
        vec![Command::Slash { name: "review".into(), text: "HEAD~1".into(), raw: "/review HEAD~1".into() }]
    );

    // Unknown "/not-registered foo" sends as a normal prompt (OpenCode's own dispatch rule).
    pane.text("/not-registered foo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert!(
        matches!(cmds.as_slice(), [Command::Send { text, .. }] if text == "/not-registered foo"),
        "unknown slash line must send as normal prompt, got: {cmds:?}"
    );

    // Mouse-clicking a filtered slash row executes/fills that command.
    pane.text("/rev", now);
    paint(&mut pane);
    let row = pane.composer.slash_row_rect(0).expect("first slash row must be laid out");
    pane.pointer_press(row.cx(), row.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(row.cx(), row.cy(), Button::Left, Mods::default(), now);
    assert_eq!(pane.draft(), "/review ");
    assert!(!pane.composer.slash_open());
}

#[test]
fn slash_compact_and_toolbar_compact_chip_send_compact_command() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    paint(&mut pane);

    let now = Instant::now();
    pane.text("/compact", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "");
    assert_eq!(port.take_commands(), vec![Command::Compact]);

    // Clicking the `/compact` toolbar chip also sends Command::Compact.
    paint(&mut pane);
    let r = pane.composer.hit_rect(ToolbarHit::Compact).expect("/compact chip must be laid out");
    pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(port.take_commands(), vec![Command::Compact]);

    // Live compaction progress renders without panicking in both light and dark themes.
    let mut compacting = ready_status_with_commands();
    compacting.compaction =
        CompactionState::Running { reason: Some("manual".into()), preview: "Summarizing 12 turns...".into() };
    port.push(Update::Status(Box::new(compacting)));
    port.push(Update::Items {
        reset: false,
        upsert: vec![(
            ItemId { offset: 500, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Notice { kind: NoticeKind::Compaction, text: "Prior summary.".into() },
            },
        )],
        remove: Vec::new(),
    });
    pane.drain();
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.draw(&mut p, &LIGHT, Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
}

#[test]
fn undo_confirm_card_warns_about_files_stages_with_choice_and_redo_clears() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    seed_two_prompts(&port);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "existing draft".into());
    paint(&mut pane);

    let now = Instant::now();
    // Run /undo via slash command -> opens confirmation card for latest prompt (msg_u2).
    pane.composer.clear_draft();
    pane.text("/undo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(pane.revert_confirm_open(), "/undo must open confirmation card first");
    assert!(port.take_commands().is_empty(), "must confirm before staging revert");

    // Esc cancels without sending anything.
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(!pane.revert_confirm_open());
    assert!(port.take_commands().is_empty());

    // Open again via /undo, press '2' -> Restore conversation only (`files: false`).
    pane.text("/undo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(pane.revert_confirm_open());
    pane.key(Some(&KeyName::Char('2')), Mods::default(), None, false, now);
    assert!(!pane.revert_confirm_open());
    assert_eq!(port.take_commands(), vec![Command::RevertStage { message_id: "msg_u2".into(), files: false }]);

    // Open again and click Choice 1 ("Restore conversation and files") -> `files: true`.
    pane.text("/undo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    paint(&mut pane);
    let both_r = pane.revert_confirm_hit_rect(RevertHit::RestoreBoth).expect("RestoreBoth choice rect");
    pane.pointer_press(both_r.cx(), both_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(both_r.cx(), both_r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(port.take_commands(), vec![Command::RevertStage { message_id: "msg_u2".into(), files: true }]);

    // Staged revert status + PutBack preserves any existing draft!
    pane.text("draft in box", now);
    let mut staged = ready_status_with_commands();
    staged.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        files: vec![RevertFile { file: "sample.txt".into(), additions: 0, deletions: 1, status: "modified".into() }],
        hidden_messages: 1,
    });
    port.push(Update::Status(Box::new(staged)));
    port.push(Update::PutBack("Edit sample.txt".into()));
    pane.drain();
    assert!(pane.draft().contains("draft in box"), "existing draft must be preserved");
    assert!(pane.draft().contains("Edit sample.txt"), "reverted prompt must be restored");

    // Clicking the Redo button on the staged-revert InfoBar sends Command::RevertClear.
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let redo_r = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
        pane.redo_button_rect(&mut p).expect("Redo button must be visible in InfoBar")
    };
    pane.pointer_press(redo_r.cx(), redo_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(redo_r.cx(), redo_r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(port.take_commands(), vec![Command::RevertClear]);
    // Redo must preserve the draft in the composer!
    assert!(pane.draft().contains("draft in box"));
}

#[test]
fn slash_terminal_opens_terminal_event() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    paint(&mut pane);
    let now = Instant::now();
    pane.text("/terminal", now);
    let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(ev, Some(PaneEvent::OpenTerminal));
}
