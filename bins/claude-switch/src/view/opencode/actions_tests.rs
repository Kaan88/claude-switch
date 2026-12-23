//! UI tests for OpenCode native chat slash command menu, `/compact` progress UI, and Undo/Redo
//! confirmation card and staged-revert Redo banner.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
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
    fn native_target(&self, _pending: bool) -> Option<crate::opencode_chat::types::SendTarget> {
        let model = crate::opencode_chat::types::ModelRef { provider: String::new(), id: "m".into(), variant: None };
        Some(crate::opencode_chat::types::SendTarget { endpoint: Default::default(), model })
    }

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
            images: Some(true),
            provider: "stub".into(),
            id: "stub-alpha".into(),
            name: "Stub Alpha".into(),
            variants: Vec::new(),
            default_variant: None,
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
        message_ids: Default::default(),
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

fn paint_at(pane: &mut OpenCodePane, now: Instant) {
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
}

fn paint(pane: &mut OpenCodePane) {
    paint_at(pane, Instant::now());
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
    assert!(
        matches!(port.take_commands().as_slice(), [Command::Slash { name, text, raw, .. }] if name == "review" && text == "HEAD~1" && raw == "/review HEAD~1")
    );

    // Unknown "/not-registered foo" sends as a normal prompt (OpenCode's own dispatch rule).
    pane.text("/not-registered foo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert!(
        matches!(cmds.as_slice(), [Command::Send { text, .. }] if text.full == "/not-registered foo"),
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
fn sessions_picker_from_a_folder_only_terminal_waits_for_the_link_and_preserves_typing() {
    use crate::opencode_chat_tab::ChatPane;
    for draft in ["", "already typing"] {
        let port = TestPort::default();
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
        pane.browse_sessions_when_ready(None);
        paint(&mut pane);
        assert!(port.take_commands().is_empty());
        pane.text(draft, Instant::now());
        port.push(Update::Status(Box::new(Status {
            link: LinkState::Ready { version: "2.5.1".into() },
            ..Default::default()
        })));
        pane.drain();
        paint(&mut pane);
        paint(&mut pane);
        assert_eq!(pane.draft(), draft);
        assert_eq!(port.take_commands().len(), usize::from(draft.is_empty()));
    }
}

#[test]
fn sessions_picker_keeps_early_search_and_handles_mouse_keyboard_and_late_results() {
    use crate::opencode_chat::types::{SessionList, SessionSummary};
    let port = TestPort::default();
    let mut status = ready_status_with_commands();
    port.push(Update::Status(Box::new(status.clone())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let now = Instant::now();
    let enter = |pane: &mut OpenCodePane| pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    paint(&mut pane);
    pane.text("/sessions", now);
    enter(&mut pane);
    assert_eq!(port.take_commands(), [Command::ListSessions { request: 1 }]);
    paint(&mut pane);
    assert_eq!(pane.composer.picker_row(1).1, "Loading sessions…");
    pane.paste("tilE", None, now);
    assert_eq!(pane.draft(), "");
    let rows = vec![SessionSummary {
        project: None,
        id: "ses_tiles".into(),
        title: "Tile cache".into(),
        updated: 1797374517721,
    }];
    status.sessions = Some(SessionList { request: 1, rows: Ok(rows.into()) });
    port.push(Update::Status(Box::new(status.clone())));
    pane.drain();
    paint(&mut pane);
    assert_eq!(pane.composer.picker_query(), "tilE");
    assert_eq!(pane.composer.picker_visible_count(), 1);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, true, now);
    assert!(port.take_commands().is_empty());
    enter(&mut pane);
    assert_eq!(port.take_commands(), [Command::CheckSession { request: 2, session: "ses_tiles".into() }]);
    crate::opencode_chat_tab::ChatPane::leave_tab(&mut pane);
    assert!(pane.composer.picker_kind().is_none());
    assert_eq!(pane.status().session.as_deref(), Some("ses_01"));
    assert!(pane.draft().is_empty());

    // Invoke from the toolbar without replacing an ordinary draft.
    pane.text(" /tmp/report.txt", now);
    let click = |pane: &mut OpenCodePane, r: Rect| {
        let press = pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
        let release = pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
        press.or(release)
    };
    let commands = pane.composer.hit_rect(ToolbarHit::Commands).unwrap();
    click(&mut pane, commands);
    paint(&mut pane);
    let index = super::slash::catalog(&status).iter().position(|e| e.name == "sessions").unwrap();
    let row = pane.composer.slash_row_rect(index).unwrap();
    click(&mut pane, row);
    assert_eq!(port.take_commands(), [Command::ListSessions { request: 3 }]);
    port.push(Update::Status(Box::new(status.clone())));
    pane.drain();
    assert_eq!(pane.composer.picker_row(1).1, "Loading sessions…");
    status.sessions.as_mut().unwrap().request = 3;
    port.push(Update::Status(Box::new(status.clone())));
    pane.drain();
    paint(&mut pane);
    let session = pane.composer.picker_row(1).0;
    click(&mut pane, session);
    assert_eq!(port.take_commands(), [Command::CheckSession { request: 4, session: "ses_tiles".into() }]);
    assert_eq!(pane.draft(), " /tmp/report.txt");
    crate::opencode_chat_tab::ChatPane::leave_tab(&mut pane);

    for (request, rows, label) in
        [(5, Ok(Vec::new().into()), "No sessions in this project"), (6, Err("Offline"), "Offline")]
    {
        pane.composer.clear_draft();
        pane.text("/sessions", now);
        enter(&mut pane);
        status.sessions = Some(SessionList { request, rows });
        port.push(Update::Status(Box::new(status.clone())));
        pane.drain();
        paint(&mut pane);
        assert_eq!(pane.composer.picker_row(1).1, label);
        assert_eq!(enter(&mut pane), Some(PaneEvent::NewSession));
    }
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
    assert!(matches!(port.take_commands().as_slice(), [Command::Compact { .. }]));

    // Clicking the `/compact` toolbar chip also sends Command::Compact.
    paint(&mut pane);
    let r = pane.composer.hit_rect(ToolbarHit::Compact).expect("/compact chip must be laid out");
    pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
    assert!(matches!(port.take_commands().as_slice(), [Command::Compact { .. }]));

    // Live compaction progress renders without panicking in both light and dark themes.
    let mut compacting = ready_status_with_commands();
    compacting.compaction =
        CompactionState::Running { reason: Some("manual".into()), preview: "Summarizing 12 turns...".into() };
    port.push(Update::Status(Box::new(compacting)));
    port.push(Update::Items {
        message_ids: Default::default(),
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

    // Open again via /undo, wait past the 500 ms arm delay, press '2' -> Restore conversation only.
    pane.text("/undo", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(pane.revert_confirm_open());
    let armed = now + Duration::from_millis(550);
    pane.key(Some(&KeyName::Char('2')), Mods::default(), None, false, armed);
    assert!(!pane.revert_confirm_open());
    assert_eq!(port.take_commands(), vec![Command::RevertStage { message_id: "msg_u2".into(), files: false }]);

    // Open again, paint, wait past 500 ms arm delay, and click Choice 1 ("Restore conversation and files").
    pane.text("/undo", armed);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    paint_at(&mut pane, armed);
    let armed2 = armed + Duration::from_millis(550);
    let both_r = pane.revert_confirm_hit_rect(RevertHit::RestoreBoth).expect("RestoreBoth choice rect");
    pane.pointer_press(both_r.cx(), both_r.cy(), Button::Left, 1, Mods::default(), armed2);
    pane.pointer_release(both_r.cx(), both_r.cy(), Button::Left, Mods::default(), armed2);
    assert_eq!(port.take_commands(), vec![Command::RevertStage { message_id: "msg_u2".into(), files: true }]);

    // Staged revert status + PutBack preserves any existing draft!
    pane.text("draft in box", now);
    let mut staged = ready_status_with_commands();
    staged.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: None,
        files: vec![RevertFile { file: "sample.txt".into(), additions: 0, deletions: 1, status: "modified".into() }],
        hidden_messages: 1,
    });
    port.push(Update::Status(Box::new(staged)));
    port.push(Update::PutBack { id: "undo_restore".into(), text: "Edit sample.txt".into() });
    pane.drain();
    assert!(pane.draft().contains("draft in box"), "existing draft must be preserved");
    assert!(pane.draft().contains("Edit sample.txt"), "reverted prompt must be restored");

    // Redo opens a confirmation for file restoration.
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let redo_r = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
        pane.redo_button_rect(&mut p).expect("Redo button must be visible in InfoBar")
    };
    pane.pointer_press(redo_r.cx(), redo_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(redo_r.cx(), redo_r.cy(), Button::Left, Mods::default(), now);
    assert!(pane.revert_confirm_open());
    let expected = pane.status.revert.clone().unwrap();
    pane.key(Some(&KeyName::Char('1')), Mods::default(), None, false, now);
    let armed = now + Duration::from_millis(550);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(port.take_commands().is_empty(), "cooldown and default Enter must preserve workspace files");
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, armed);
    assert!(!pane.revert_confirm_open());
    assert!(port.take_commands().is_empty(), "cancelling Redo must leave the staged undo intact");
    pane.handle_composer_action(super::ComposerAction::Redo, armed);
    pane.key(Some(&KeyName::Char('1')), Mods::default(), None, false, armed + Duration::from_millis(550));
    assert_eq!(port.take_commands(), vec![Command::RevertClear { expected, restore_files: true }]);
    // Redo must preserve the draft in the composer!
    assert!(pane.draft().contains("draft in box"));
}

#[test]
fn large_redo_card_bounds_the_preview_and_confirms_the_full_file_list() {
    let port = TestPort::default();
    let mut status = ready_status_with_commands();
    status.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: None,
        files: (0..257)
            .map(|i| RevertFile {
                file: format!("file-{i:03}.txt"),
                additions: 1,
                deletions: 0,
                status: "modified".into(),
            })
            .collect(),
        hidden_messages: 1,
    });
    let expected = status.revert.clone().unwrap();
    port.push(Update::Status(Box::new(status)));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "/redo".into());
    let now = Instant::now();
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(
        pane.revert.test_file_summary().as_deref(),
        Some("file-000.txt, file-001.txt, file-002.txt, and 254 more")
    );
    assert!(port.take_commands().is_empty());
    pane.key(Some(&KeyName::Char('1')), Mods::default(), None, false, now + Duration::from_secs(1));
    assert_eq!(port.take_commands(), vec![Command::RevertClear { expected, restore_files: true }]);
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

#[test]
fn builtin_slash_commands_never_discard_trailing_text_or_existing_draft() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let now = Instant::now();
    paint_at(&mut pane, now);

    for line in [
        "/model explain why the limit is 128k",
        "/agent check the current build instructions",
        "/terminal output from earlier run",
        "/compact keeps failing on this thread",
        "/undo\nkeep this second line",
        "/redo please explain what changed",
    ] {
        pane.composer.clear_draft();
        pane.text(line, now);
        let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert_ne!(ev, Some(PaneEvent::OpenTerminal), "must not trigger /terminal for {line:?}");
        assert!(!pane.revert_confirm_open(), "must not open undo card for {line:?}");
        let cmds = port.take_commands();
        assert!(
            matches!(cmds.as_slice(), [Command::Send { text, .. }] if text.full == line),
            "built-in prefix with trailing text must send full draft intact for {line:?}, got: {cmds:?}"
        );
    }

    // Opening the slash menu via the `/ …` toolbar chip while a normal draft is in the box and
    // picking `/model` must NOT discard the existing draft.
    pane.composer.clear_draft();
    pane.text("Keep my existing draft", now);
    paint_at(&mut pane, now);
    let slash_btn = pane.composer.hit_rect(ToolbarHit::Commands).expect("/ chip rect");
    pane.pointer_press(slash_btn.cx(), slash_btn.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(slash_btn.cx(), slash_btn.cy(), Button::Left, Mods::default(), now);
    assert!(pane.composer.slash_open());
    paint_at(&mut pane, now);
    // Catalog is sorted alphabetically: agent(0), compact(1), init(2), model(3), ...
    let model_row = pane.composer.slash_row_rect(3).expect("/model row rect");
    pane.pointer_press(model_row.cx(), model_row.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(model_row.cx(), model_row.cy(), Button::Left, Mods::default(), now);
    assert_eq!(pane.draft(), "Keep my existing draft", "picking /model via toolbar must preserve existing draft");
}

#[test]
fn enter_on_partial_command_only_completes_and_never_runs_destructive_builtins() {
    let port = TestPort::default();
    let mut st = ready_status_with_commands();
    st.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: None,
        files: Vec::new(),
        hidden_messages: 1,
    });
    port.push(Update::Status(Box::new(st)));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let now = Instant::now();
    paint_at(&mut pane, now);

    // `/re` -> Enter must ONLY complete `/redo`, NEVER run redo!
    pane.text("/re", now);
    assert!(pane.composer.slash_open());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "/redo");
    assert!(!pane.composer.slash_open());
    assert!(port.take_commands().is_empty(), "Enter on partial /re must never run /redo");

    // Clear staged revert for compact test.
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    pane.drain();

    // `/act` -> Enter must ONLY complete `/compact`, NEVER run compact!
    pane.composer.clear_draft();
    pane.text("/act", now);
    assert!(pane.composer.slash_open());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "/compact");
    assert!(!pane.composer.slash_open());
    assert!(port.take_commands().is_empty(), "Enter on partial /act must never run /compact");

    // Held-Enter repeat right after completing `/compact` must STILL not run `/compact`!
    pane.key(Some(&KeyName::Enter), Mods::default(), None, true, now);
    assert_eq!(pane.draft(), "/compact");
    assert!(port.take_commands().is_empty(), "held Enter repeat must not run /compact");

    // Fresh non-repeat Enter on exact `/compact` runs it.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(matches!(port.take_commands().as_slice(), [Command::Compact { .. }]));

    // `/un` -> Enter must ONLY complete `/undo`, NOT open the undo card yet!
    pane.text("/un", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "/undo");
    assert!(!pane.revert_confirm_open(), "partial /un must only complete /undo");

    // `/rev` -> Enter must ONLY complete `/review `, NEVER run `/review`!
    pane.composer.clear_draft();
    pane.text("/rev", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "/review ");
    assert!(port.take_commands().is_empty(), "partial /rev must only complete /review ");
}

#[test]
fn undo_confirm_card_ignores_repeat_enforces_arm_delay_and_has_non_destructive_default() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    seed_two_prompts(&port);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let t0 = Instant::now();
    paint_at(&mut pane, t0);

    // Open undo card via exact `/undo`.
    pane.text("/undo", t0);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, t0);
    assert!(pane.revert_confirm_open());
    assert!(pane.next_deadline().is_some(), "arm delay must schedule a wake deadline");
    paint_at(&mut pane, t0);

    // 1. Holding Enter (repeat=true) immediately after opening does NOTHING.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, true, t0 + Duration::from_millis(50));
    assert!(pane.revert_confirm_open());
    assert!(port.take_commands().is_empty());

    // 2. Pressing '1', '2', or clicking RestoreBoth during the 500 ms arm delay does NOTHING.
    let cooling = t0 + Duration::from_millis(200);
    pane.key(Some(&KeyName::Char('1')), Mods::default(), None, false, cooling);
    pane.key(Some(&KeyName::Char('2')), Mods::default(), None, false, cooling);
    let both_r = pane.revert_confirm_hit_rect(RevertHit::RestoreBoth).expect("RestoreBoth rect");
    pane.pointer_press(both_r.cx(), both_r.cy(), Button::Left, 1, Mods::default(), cooling);
    pane.pointer_release(both_r.cx(), both_r.cy(), Button::Left, Mods::default(), cooling);
    assert!(pane.revert_confirm_open(), "card must stay open during 500 ms arm delay");
    assert!(port.take_commands().is_empty(), "no destructive action allowed during 500 ms arm delay");

    // 3. Even AFTER the 500 ms arm delay, Enter WITHOUT focus does NOTHING destructive!
    let armed = t0 + Duration::from_millis(550);
    pane.tick(armed);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(pane.revert_confirm_open(), "unfocused Enter must do nothing destructive");
    assert!(port.take_commands().is_empty());

    // 4. Move focus explicitly to Choice 1 (Down), then held-Enter repeat STILL does nothing.
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, armed);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, true, armed);
    assert!(pane.revert_confirm_open(), "repeat Enter must still be ignored when focused");
    assert!(port.take_commands().is_empty());

    // 5. Fresh non-repeat Enter while explicitly focused on Choice 1 confirms!
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(!pane.revert_confirm_open());
    assert_eq!(port.take_commands(), vec![Command::RevertStage { message_id: "msg_u2".into(), files: true }]);
}

#[test]
fn sending_while_revert_staged_asks_before_committing_and_blocks_compact_and_slash() {
    use mdshared_ui::host::KeyPress;

    use crate::opencode_chat_tab::ChatPane;

    let port = TestPort::default();
    let mut staged = ready_status_with_commands();
    staged.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: None,
        files: vec![RevertFile { file: "sample.txt".into(), additions: 0, deletions: 1, status: "modified".into() }],
        hidden_messages: 1,
    });
    port.push(Update::Status(Box::new(staged)));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let t0 = Instant::now();
    paint_at(&mut pane, t0);

    // `/compact` and `/review src` are blocked while revert is staged; `/review src` stays in box.
    pane.text("/compact", t0);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, t0);
    assert!(port.take_commands().is_empty(), "/compact must be blocked while revert is staged");
    assert_eq!(pane.draft(), "/compact");

    pane.composer.clear_draft();
    pane.text("/review src", t0);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, t0);
    assert!(port.take_commands().is_empty(), "server slash command must be blocked while revert is staged");
    assert_eq!(pane.draft(), "/review src", "blocked slash command must stay in the box");

    // Typing a new prompt and pressing Enter opens confirmation card and keeps draft intact!
    pane.composer.clear_draft();
    pane.text("New branch prompt", t0);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, t0);
    assert!(pane.revert_confirm_open(), "sending while revert staged must ask first");
    assert_eq!(pane.draft(), "New branch prompt", "draft must stay intact while confirming");
    assert!(port.take_commands().is_empty());

    // Unfocused Enter and cooling '1' do nothing; Esc cancels and keeps draft.
    pane.key(Some(&KeyName::Char('1')), Mods::default(), None, false, t0 + Duration::from_millis(100));
    assert!(port.take_commands().is_empty());
    let armed = t0 + Duration::from_millis(550);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(pane.revert_confirm_open());
    assert!(port.take_commands().is_empty());
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, armed);
    assert!(!pane.revert_confirm_open());
    assert_eq!(pane.draft(), "New branch prompt");

    // Re-open confirmation, wait past 500 ms, focus Choice 1 (Down) and press Enter -> sends Command::SendCommitRevert!
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(pane.revert_confirm_open());
    let armed2 = armed + Duration::from_millis(550);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, armed2);
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let outcome = ChatPane::key(&mut pane, armed2, &enter);
    assert!(!pane.revert_confirm_open());
    assert_eq!(pane.draft(), "");
    assert!(outcome.checkpoint_send);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.attach().unsent[0].text.full, "New branch prompt");
    pane.tag_staged_ops(1);
    assert!(!pane.dispatch_staged_ops(0));
    assert!(pane.dispatch_staged_ops(1));
    let cmds = port.take_commands();
    assert!(
        matches!(cmds.as_slice(), [Command::SendCommitRevert { text, .. }] if text.full == "New branch prompt"),
        "confirmed send while staged must emit Command::SendCommitRevert, got: {cmds:?}"
    );
}

#[test]
fn native_held_send_now_confirms_the_same_prompt_without_clearing_the_composer() {
    use mdshared_ui::host::KeyPress;

    use crate::opencode_chat::types::{Outgoing, SendState};
    use crate::opencode_chat_tab::ChatPane;

    let port = TestPort::default();
    let mut staged = ready_status_with_commands();
    let expected = RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: None,
        files: Vec::new(),
        hidden_messages: 1,
    };
    staged.revert = Some(expected.clone());
    staged.outgoing = vec![Outgoing { id: "restored".into(), text: "Held prompt".into(), state: SendState::Held }];
    port.push(Update::Status(Box::new(staged)));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "Other draft".into());
    pane.set_native();
    let now = Instant::now();
    pane.activate_outgoing(super::OutgoingHit::SendNow("restored".into()), now);
    assert!(pane.revert_confirm_open());
    assert!(port.take_commands().is_empty());

    let armed = now + Duration::from_millis(550);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, armed);
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    assert!(ChatPane::key(&mut pane, armed, &enter).checkpoint_send);
    assert!(port.take_commands().is_empty());
    pane.tag_staged_ops(1);
    assert!(pane.dispatch_staged_ops(1));
    assert_eq!(pane.draft(), "Other draft");
    assert!(matches!(port.take_commands().as_slice(),
        [Command::SendCommitRevert { id, text, expected: actual, .. }]
        if id == "restored" && text.full == "Held prompt" && actual == &expected
    ));
}

#[test]
fn discarding_a_recovered_native_draft_checkpoints_its_removal() {
    use super::OutgoingHit;
    use crate::opencode_chat::types::{Outgoing, SendState};

    let port = TestPort::default();
    let mut status = ready_status_with_commands();
    let id = "draft_saved".to_owned();
    status.outgoing = vec![Outgoing { id: id.clone(), text: "Unsaved text".into(), state: SendState::Draft }];
    port.push(Update::Status(Box::new(status.clone())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "Other draft".into());
    pane.set_native();
    let now = Instant::now();
    paint_at(&mut pane, now);
    assert!(pane.outgoing_hit_rect(&OutgoingHit::SendNow(id.clone())).is_none());
    assert!(pane.outgoing_hit_rect(&OutgoingHit::TakeBack(id.clone())).is_some());
    assert!(pane.outgoing_hit_rect(&OutgoingHit::DiscardDraft(id.clone())).is_some());
    pane.outgoing_focus = Some(OutgoingHit::DiscardDraft(id.clone()));
    status.outgoing.clear();
    port.push(Update::Status(Box::new(status)));
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let out = crate::opencode_chat_tab::ChatPane::key(&mut pane, now, &enter);
    assert_eq!(out.actions, [crate::opencode_chat_tab::HostAction::Checkpoint]);
    assert!(pane.attach().unsent.is_empty());
    assert_eq!(port.take_commands(), [Command::DiscardDraft { id }]);
    assert_eq!(pane.draft(), "Other draft");
}

#[test]
fn clicking_the_find_field_dismisses_undo_before_typing_a_choice_digit() {
    let port = TestPort::default();
    port.push(Update::Status(Box::new(ready_status_with_commands())));
    seed_two_prompts(&port);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "/undo".into());
    let now = Instant::now();
    pane.ui.find_open();
    pane.blur_find();
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(pane.revert_confirm_open());
    let armed = now + Duration::from_millis(600);
    paint_at(&mut pane, armed);
    let field = pane.find_field_rect;
    assert!(field.w > 0.0);
    pane.pointer_press(field.cx(), field.cy(), Button::Left, 1, Mods::default(), armed);
    pane.pointer_release(field.cx(), field.cy(), Button::Left, Mods::default(), armed);
    assert!(pane.find_focused());
    assert!(!pane.revert_confirm_open());
    pane.key(Some(&KeyName::Char('1')), Mods::default(), Some("1"), false, armed);
    assert_eq!(pane.ui.find().unwrap().field.text(), "1");
    assert!(port.take_commands().is_empty(), "typing into Find must never restore files");
}

#[test]
fn a_new_boundary_dismisses_an_armed_commit_card_and_keeps_the_draft() {
    let port = TestPort::default();
    let mut status = ready_status_with_commands();
    status.revert = Some(RevertInfo {
        message_id: "msg_u2".into(),
        part_id: None,
        snapshot: Some("first".into()),
        files: Vec::new(),
        hidden_messages: 1,
    });
    port.push(Update::Status(Box::new(status.clone())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "branch prompt".into());
    let now = Instant::now();
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(pane.revert_confirm_open());
    status.revert.as_mut().unwrap().snapshot = Some("second".into());
    port.push(Update::Status(Box::new(status)));
    assert!(pane.drain());
    assert!(!pane.revert_confirm_open());
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "branch prompt");
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now + Duration::from_secs(1));
    assert!(pane.revert_confirm_open(), "a new explicit send must ask again");
    assert!(port.take_commands().is_empty());
}

#[test]
fn slash_and_compact_wait_for_the_checkpoint_and_their_own_acknowledgement() {
    use mdshared_ui::host::KeyPress;

    use crate::opencode_chat_tab::ChatPane;

    let port = TestPort::default();
    let status = ready_status_with_commands();
    port.push(Update::Status(Box::new(status.clone())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), "/review src".into());
    let now = Instant::now();
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    assert!(ChatPane::key(&mut pane, now, &enter).checkpoint_send);
    pane.tag_staged_ops(1);
    assert_eq!(pane.attach().unsent[0].text.full, "/review src");
    assert!(port.take_commands().is_empty());
    assert!(pane.dispatch_staged_ops(1));
    assert!(matches!(port.take_commands().as_slice(), [Command::Slash { operation: 1, .. }]));

    pane.text("/compact", now);
    assert!(ChatPane::key(&mut pane, now, &enter).checkpoint_send);
    pane.tag_staged_ops(2);
    assert_eq!(pane.attach().unsent.len(), 2);
    assert!(port.take_commands().is_empty());
    assert!(pane.dispatch_staged_ops(2));
    assert!(matches!(port.take_commands().as_slice(), [Command::Compact { operation: 2, .. }]));

    port.push(Update::Status(Box::new(Status { acknowledged_operation: 1, ..status.clone() })));
    assert!(pane.drain());
    assert_eq!(pane.attach().unsent.len(), 1);
    assert_eq!(pane.attach().unsent[0].text.full, "/compact");
    port.push(Update::Status(Box::new(Status { acknowledged_operation: 2, ..status })));
    assert!(pane.drain());
    assert!(pane.attach().unsent.is_empty());

    pane.text("/review src", now);
    assert!(ChatPane::key(&mut pane, now, &enter).checkpoint_send);
    pane.tag_staged_ops(3);
    assert!(pane.rollback_staged_ops(3, "Could not save"));
    assert_eq!(pane.draft(), "/review src");
    assert!(port.take_commands().is_empty());
}

#[test]
fn terminal_launch_is_a_labelled_hint_and_requires_a_new_enter_press() {
    use crate::opencode_chat::types::{SessionCheck, SessionList, SessionSummary, SessionTarget};
    use crate::opencode_chat_tab::ChatPane;
    let port = TestPort::default();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let mut st = Status { link: LinkState::Ready { version: "2.5.1".into() }, ..Default::default() };
    port.push(Update::Status(Box::new(st.clone())));
    pane.drain();
    pane.browse_sessions_when_ready(Some("ses_A".into()));
    paint(&mut pane);
    assert_eq!(port.take_commands(), [Command::ListSessions { request: 1 }]);
    let now = Instant::now();
    pane.key(Some(&KeyName::Enter), Mods::default(), None, true, now);
    assert!(pane.composer.picker_kind().is_some());
    let rows =
        ["ses_B", "ses_A"].map(|id| SessionSummary { id: id.into(), title: id.into(), updated: 0, project: None });
    st.sessions = Some(SessionList { request: 1, rows: Ok(rows.into()) });
    port.push(Update::Status(Box::new(st.clone())));
    pane.drain();
    paint(&mut pane);
    assert_eq!(pane.composer.picker_row(2).1, "Started with · ses_A");
    assert!(port.take_commands().is_empty());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), [Command::CheckSession { request: 2, session: "ses_A".into() }]);
    // A late verification cannot pull focus back from another tab.
    ChatPane::leave_tab(&mut pane);
    st.session_check =
        Some(SessionCheck { request: 2, target: Ok(SessionTarget { id: "ses_A".into(), project: None }) });
    port.push(Update::Status(Box::new(st)));
    assert!(ChatPane::drain(&mut pane, now).actions.is_empty());
    assert!(pane.composer.picker_kind().is_some(), "the terminal picker remains disarmed");
    assert!(port.take_commands().is_empty());
}

#[test]
fn toolbar_keeps_whitespace_and_unrelated_tokens_for_all_commands() {
    let now = Instant::now();
    let status = ready_status_with_commands();
    for (index, command) in super::slash::catalog(&status).iter().enumerate() {
        for draft in [" /tmp/report.txt", "   ", " /sessions", "/sessions ", "draft with /model"] {
            let port = TestPort::default();
            port.push(Update::Status(Box::new(status.clone())));
            let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), draft.into());
            paint(&mut pane);
            let click = |pane: &mut OpenCodePane, r: Rect| {
                pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
                pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
            };
            let button = pane.composer.hit_rect(ToolbarHit::Commands).unwrap();
            click(&mut pane, button);
            paint(&mut pane);
            if pane.composer.slash_row_rect(index).is_none() {
                pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
                paint(&mut pane);
            }
            let row = pane.composer.slash_row_rect(index).unwrap();
            click(&mut pane, row);
            assert_eq!(pane.draft(), draft, "{}", command.name);
            assert!(!port.take_commands().iter().any(|c| matches!(c, Command::Compact { .. } | Command::Slash { .. })));
        }
    }
}

#[test]
fn loading_sessions_preserves_new_session_over_terminal_hint() {
    use crate::opencode_chat::types::{SessionList, SessionSummary};
    use crate::opencode_chat_tab::ChatPane;
    let port = TestPort::default();
    let mut status = Status { link: LinkState::Ready { version: "2.5.1".into() }, ..Default::default() };
    port.push(Update::Status(Box::new(status.clone())));
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    pane.browse_sessions_when_ready(Some("ses_A".into()));
    paint(&mut pane);
    let now = Instant::now();
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    status.sessions = Some(SessionList {
        request: 1,
        rows: Ok([SessionSummary { id: "ses_A".into(), title: "Original".into(), updated: 1, project: None }].into()),
    });
    port.push(Update::Status(Box::new(status)));
    pane.drain();
    paint(&mut pane);
    assert_eq!(pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now), Some(PaneEvent::NewSession));
    assert_eq!(port.take_commands(), [Command::ListSessions { request: 1 }]);
}

#[test]
fn terminal_picker_keeps_filtered_selection_when_pointer_leaves_for_tab_strip() {
    use crate::opencode_chat::types::{SessionList, SessionSummary};
    use crate::opencode_chat_tab::ChatPane;
    let port = TestPort::default();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    let mut st = Status { link: LinkState::Ready { version: "2.5.1".into() }, ..Default::default() };
    port.push(Update::Status(Box::new(st.clone())));
    pane.drain();
    pane.browse_sessions_when_ready(Some("ses_A".into()));
    paint(&mut pane);
    assert_eq!(port.take_commands(), [Command::ListSessions { request: 1 }]);
    let rows =
        ["ses_A", "ses_B"].map(|id| SessionSummary { id: id.into(), title: id.into(), updated: 0, project: None });
    st.sessions = Some(SessionList { request: 1, rows: Ok(rows.into()) });
    port.push(Update::Status(Box::new(st)));
    pane.drain();
    let now = Instant::now();
    pane.text("ses_", now);
    paint(&mut pane);
    assert_eq!(pane.composer.picker_visible_count(), 2);
    let second = pane.composer.picker_row(2).0;
    pane.pointer_move(second.cx(), second.cy(), now);
    pane.pointer_move(5., 5., now);
    ChatPane::leave_tab(&mut pane);
    pane.focus(true);
    paint(&mut pane);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), [Command::CheckSession { request: 2, session: "ses_B".into() }]);
}

#[test]
fn a_chat_that_answers_some_commands_offers_and_runs_only_those() {
    let status = Status { client_commands: Some(crate::native_chat::CLIENT_COMMANDS), ..Status::default() };
    let names: Vec<_> = super::slash::catalog(&status).into_iter().map(|e| e.name).collect();
    assert_eq!(names, crate::native_chat::CLIENT_COMMANDS);
    assert_eq!(super::slash::resolve_line("/sessions", &status), Some(super::slash::SlashDispatch::OpenSessions));
    assert_eq!(super::slash::resolve_line("/model", &status), Some(super::slash::SlashDispatch::Model(None)));
    assert_eq!(super::slash::resolve_line("/compact", &status), Some(super::slash::SlashDispatch::Compact));
    // OpenCode-only commands are not offered or resolved for a native tab.
    assert_eq!(super::slash::resolve_line("/agent", &status), None);
    assert_eq!(super::slash::resolve_line("/terminal", &status), None);
    assert_eq!(super::slash::catalog(&Status::default()).len(), 7, "OpenCode answers all of them");
}
