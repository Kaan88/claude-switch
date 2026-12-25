mod mouse;
mod native_composer;
mod native_work;
mod send_now;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Hunk, Item, ItemId, ItemKind, NoticeKind, Patch, ToolCard, ToolState};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::{FieldInput, Preedit};
use mdshared_ui::theme::Palette;

use super::composer::{MODEL_SEARCH_THRESHOLD, PickerKind, TEST_OPEN_TERMINAL_ID, TEST_START_SERVER_ID, ToolbarHit};
use super::{OpenCodePane, OutgoingHit, PaneEvent, StagedOp, StagedOpKind};
use crate::opencode_chat::types::{
    AgentInfo, Ask, Command, Decision, FormAsk, LinkState, ModelInfo, ModelRef, Outgoing, PermissionAsk, Port,
    RunState, SendState, Status, Unsent, Update,
};

// ---- Fake Port ----------------------------------------------------------------------------

#[derive(Default)]
struct PortInner {
    updates: VecDeque<Update>,
    commands: Vec<Command>,
    reject_sends: bool,
    held_back: Vec<String>,
    endpoint: Option<claude_switch_core::config::Endpoint>,
}

#[derive(Clone, Default)]
struct FakePort {
    inner: Arc<Mutex<PortInner>>,
}

impl FakePort {
    fn new() -> Self {
        Self::default()
    }

    fn set_reject_sends(&self, reject: bool) {
        self.inner.lock().unwrap().reject_sends = reject;
    }

    fn push(&self, update: Update) {
        self.inner.lock().unwrap().updates.push_back(update);
    }

    fn push_status(&self, status: Status) {
        self.push(Update::Status(Box::new(status)));
    }

    fn set_native_endpoint(&self, endpoint: claude_switch_core::config::Endpoint) {
        self.inner.lock().unwrap().endpoint = Some(endpoint);
    }

    fn take_commands(&self) -> Vec<Command> {
        std::mem::take(&mut self.inner.lock().unwrap().commands)
    }
}

impl Port for FakePort {
    fn mask_plan_text(&self, text: &str) -> String {
        text.replace("test-private-marker", "[masked]")
    }

    fn send(&self, command: Command) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.reject_sends {
            return false;
        }
        inner.commands.push(command);
        true
    }

    fn drain(&self) -> Vec<Update> {
        self.inner.lock().unwrap().updates.drain(..).collect()
    }

    fn hold_back(&self, id: &str) {
        self.inner.lock().unwrap().held_back.push(id.into());
    }

    fn native_target(&self, _pending: bool) -> Option<crate::opencode_chat::types::SendTarget> {
        let endpoint = self.inner.lock().unwrap().endpoint.clone()?;
        let model = ModelRef { provider: endpoint.name.clone(), id: "m".into(), variant: None };
        Some(crate::opencode_chat::types::SendTarget { endpoint, model })
    }
}

// ---- Test Fixtures & Helpers --------------------------------------------------------------

fn ready_status() -> Status {
    Status {
        link: LinkState::Ready { version: "1.4.2".into() },
        run: RunState::Idle,
        session: Some("ses_01".into()),
        project: Some("proj_01".into()),
        title: Some("Tile cache fix".into()),
        agent: Some("build".into()),
        model: Some(ModelRef {
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            variant: Some("high".into()),
        }),
        agents: vec![
            AgentInfo { id: "build".into(), name: "Build".into() },
            AgentInfo { id: "plan".into(), name: "Plan".into() },
        ],
        models: vec![
            ModelInfo {
                images: Some(true),
                provider: "anthropic".into(),
                id: "claude-sonnet-4".into(),
                name: "Claude Sonnet 4".into(),
                variants: vec!["low".into(), "high".into()],
                default_variant: None,
            },
            ModelInfo {
                images: Some(true),
                provider: "openai".into(),
                id: "gpt-5".into(),
                name: "GPT-5".into(),
                variants: Vec::new(),
                default_variant: None,
            },
        ],
        outgoing: Vec::new(),
        asks: Vec::new(),
        has_earlier: false,
        loaded: true,
        notice: None,
        ..Status::default()
    }
}

fn many_models() -> Vec<ModelInfo> {
    let mut out = vec![
        ModelInfo {
            images: Some(true),
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            name: "Claude Sonnet 4".into(),
            variants: vec!["low".into(), "high".into(), "max".into()],
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "anthropic".into(),
            id: "claude-opus-4".into(),
            name: "Claude Opus 4".into(),
            variants: vec!["medium".into(), "high".into()],
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "anthropic".into(),
            id: "claude-haiku-4".into(),
            name: "Claude Haiku 4".into(),
            variants: Vec::new(),
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "openai".into(),
            id: "gpt-5".into(),
            name: "GPT-5".into(),
            variants: vec!["medium".into(), "high".into()],
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "openai".into(),
            id: "gpt-5-mini".into(),
            name: "GPT-5 Mini".into(),
            variants: Vec::new(),
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "openai".into(),
            id: "o3".into(),
            name: "o3".into(),
            variants: vec!["low".into(), "high".into()],
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "google".into(),
            id: "gemini-2.5-pro".into(),
            name: "Gemini 2.5 Pro".into(),
            variants: Vec::new(),
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "google".into(),
            id: "gemini-2.5-flash".into(),
            name: "Gemini 2.5 Flash".into(),
            variants: Vec::new(),
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "deepseek".into(),
            id: "deepseek-r1".into(),
            name: "DeepSeek R1".into(),
            variants: Vec::new(),
            default_variant: None,
        },
        ModelInfo {
            images: Some(true),
            provider: "deepseek".into(),
            id: "deepseek-v3".into(),
            name: "DeepSeek V3".into(),
            variants: Vec::new(),
            default_variant: None,
        },
    ];
    assert!(out.len() > MODEL_SEARCH_THRESHOLD);
    out.shrink_to_fit();
    out
}

fn prompt_item(text: &str) -> Item {
    Item {
        timestamp: Some("2026-12-16T10:15:00Z".into()),
        kind: ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        },
    }
}

fn assistant_item(md: &str) -> Item {
    Item {
        timestamp: Some("2026-12-16T10:15:05Z".into()),
        kind: ItemKind::Assistant { markdown: md.into(), thought: false },
    }
}

fn thought_item(text: &str) -> Item {
    Item {
        timestamp: Some("2026-12-16T10:15:02Z".into()),
        kind: ItemKind::Notice { kind: NoticeKind::Thought, text: text.into() },
    }
}

fn edit_tool_item() -> Item {
    Item {
        timestamp: Some("2026-12-16T10:15:06Z".into()),
        kind: ItemKind::Tool {
            id: "oc_edit_1".into(),
            name: "Edit".into(),
            summary: "src/tiles/cache.rs".into(),
            file_path: Some("src/tiles/cache.rs".into()),
            state: ToolState::Ok,
            duration_ms: Some(1200),
            pictures: Vec::new(),
            subagent: None,
            card: Some(ToolCard::Edit {
                path: "src/tiles/cache.rs".into(),
                added: 2,
                removed: 1,
                lines: vec![
                    "−             entry.used = SystemTime::now();".into(),
                    "+             self.clock += 1;".into(),
                    "+             entry.used = self.clock;".into(),
                ],
                patch: Some(Box::new(Patch {
                    hunks: vec![Hunk {
                        old_start: 86,
                        new_start: 86,
                        lines: vec![
                            "     fn touch(&mut self, id: TileId) {".into(),
                            "         if let Some(entry) = self.entries.get_mut(&id) {".into(),
                            "-            entry.used = SystemTime::now();".into(),
                            "+            self.clock += 1;".into(),
                            "+            entry.used = self.clock;".into(),
                            "         }".into(),
                            "     }".into(),
                        ],
                        more: 0,
                    }],
                })),
            }),
            denial: None,
        },
    }
}

fn shell_tool_item() -> Item {
    Item {
        timestamp: Some("2026-12-16T10:15:04Z".into()),
        kind: ItemKind::Tool {
            id: "oc_shell_1".into(),
            name: "Bash".into(),
            summary: "cargo test -p tiles cache_evicts_oldest -- --exact".into(),
            file_path: None,
            state: ToolState::Ok,
            duration_ms: Some(1800),
            pictures: Vec::new(),
            subagent: None,
            card: Some(ToolCard::Shell {
                command: "cargo test -p tiles cache_evicts_oldest -- --exact".into(),
                result: vec![
                    "running 1 test".into(),
                    "test cache::tests::cache_evicts_oldest ... ok".into(),
                    "test result: ok. 1 passed; 0 failed".into(),
                ],
            }),
            denial: None,
        },
    }
}

fn sample_picture() -> claude_switch_core::transcript::Picture {
    let png = crate::view::chat::clipboard::Picture::sample_png(200).to_png().unwrap();
    claude_switch_core::transcript::Picture::inline("image/png", png)
}

#[test]
fn undo_return_removes_only_its_pictures_and_redo_restores_them() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), "another draft".into());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let mut returned =
        crate::opencode_chat::types::PromptText { pictures: vec![sample_picture()].into(), ..Default::default() };
    pane.composer.put_back(&returned);
    let original = pane.composer.prompt();
    returned.full = "caption".into();
    pane.composer.put_back(&returned);
    let both = pane.composer.prompt();
    assert_eq!(both.pictures.len(), 2);
    let ctrl = Mods { ctrl: true, ..Default::default() };
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    assert_eq!(pane.composer.prompt(), original);
    pane.key(Some(&KeyName::Char('y')), ctrl, None, false, now);
    assert_eq!(pane.composer.prompt(), both);
}

/// A picture that comes back without a caption is an undo step of its own, between the text before
/// it and the text typed after it.
#[test]
fn undo_takes_back_a_returned_picture_without_a_caption() {
    use crate::opencode_chat::types::PromptText;
    let ctrl = Mods { ctrl: true, ..Default::default() };
    for unavailable in [false, true] {
        let now = Instant::now();
        let mut pane = OpenCodePane::new(Box::new(FakePort::new()), PathBuf::from("/repo"), String::new());
        pane.text("before", now);
        let before = pane.composer.prompt();
        let pictures = if unavailable { vec![] } else { vec![sample_picture()] };
        pane.composer.put_back(&PromptText { pictures: pictures.into(), unavailable, ..Default::default() });
        let returned = pane.composer.prompt();
        assert_ne!(returned, before);
        pane.text(" after", now);
        let all = pane.composer.prompt();
        for (key, want) in
            [('z', &returned), ('z', &before), ('y', &returned), ('y', &all), ('z', &returned), ('z', &before)]
        {
            pane.key(Some(&KeyName::Char(key)), ctrl, None, false, now);
            assert_eq!(&pane.composer.prompt(), want, "{key}, unavailable: {unavailable}");
        }
        pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
        assert_eq!(pane.composer.prompt().full, "", "then the text before it");
    }
}

#[test]
fn undo_return_removes_the_chip_of_its_missing_picture_and_redo_restores_it() {
    use crate::opencode_chat::types::PromptText;
    for pictures in [vec![], vec![sample_picture()]] {
        let port = FakePort::new();
        port.push_status(ready_status());
        let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), "another draft".into());
        let now = Instant::now();
        draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
        let original = pane.composer.prompt();
        let returned =
            PromptText { full: "caption".into(), pictures: pictures.into(), unavailable: true, ..Default::default() };
        pane.composer.put_back(&returned);
        let both = pane.composer.prompt();
        assert!(both.unavailable && pane.composer.picture_issue().is_some());
        let ctrl = Mods { ctrl: true, ..Default::default() };
        pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
        assert_eq!(pane.composer.prompt(), original);
        assert_eq!(pane.composer.picture_issue(), None, "the draft can be sent again");
        pane.key(Some(&KeyName::Char('y')), ctrl, None, false, now);
        assert_eq!(pane.composer.prompt(), both);
    }
}

#[test]
fn visible_thumbnail_retries_a_full_preview_queue() {
    let mut model = crate::view::model::Model::in_memory();
    let id = ItemId { offset: 10, block: 0 };
    let mut item = prompt_item("");
    let ItemKind::Prompt { pictures, .. } = &mut item.kind else { unreachable!() };
    pictures.push(sample_picture());
    model.set_items([(id, item)]);
    crate::view::chat::clipboard::worker::REJECT_NEXT_PREVIEW.set(true);
    assert!(model.picture(id, 0, false).is_none());
    assert_eq!(model.picture_failed(id, 0, false), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while model.picture(id, 0, false).is_none() {
        model.collect();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn sent_picture_opens_and_closes_the_shared_viewer() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), String::new());
    let id = ItemId { offset: 10, block: 0 };
    let mut item = prompt_item("");
    let ItemKind::Prompt { pictures, .. } = &mut item.kind else { unreachable!() };
    pictures.push(sample_picture());
    pane.model.set_items([(id, item)]);
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let rect = pane.ui.test_picture_rect().unwrap();
    click(&mut pane, rect, now);
    assert!(pane.ui.overlay_open());
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(!pane.ui.overlay_open());
}

fn sample_items() -> Vec<(ItemId, Item)> {
    vec![
        (ItemId { offset: 10, block: 0 }, prompt_item("Fix the flaky tile cache test on Windows and verify callers.")),
        (
            ItemId { offset: 20, block: 0 },
            thought_item(
                "File mtimes on Windows have ~15 ms granularity. Replace SystemTime with a monotonic counter.",
            ),
        ),
        (ItemId { offset: 30, block: 0 }, shell_tool_item()),
        (ItemId { offset: 40, block: 0 }, edit_tool_item()),
        (
            ItemId { offset: 50, block: 0 },
            assistant_item(
                "Replaced `SystemTime::now()` with a monotonic counter in `src/tiles/cache.rs`.\n\n\
                 ```rust\n\
                 fn touch(&mut self, id: TileId) {\n\
                     self.clock += 1;\n\
                     if let Some(entry) = self.entries.get_mut(&id) {\n\
                         entry.used = self.clock;\n\
                     }\n\
                 }\n\
                 ```\n\n\
                 Details in [the tracking issue](https://example.com/issues/42).",
            ),
        ),
    ]
}

fn draw_frame(pane: &mut OpenCodePane, pal: &Palette, w: f32, h: f32, scale: f32, now: Instant) -> Bitmap {
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
    pane.draw(&mut p, pal, Rect::new(0.0, 0.0, w, h), now, false, true);
    bmp
}

fn click(pane: &mut OpenCodePane, r: Rect, now: Instant) -> Option<PaneEvent> {
    let (x, y) = (r.cx(), r.cy());
    pane.pointer_move(x, y, now);
    pane.pointer_press(x, y, Button::Left, 1, Mods::default(), now);
    pane.pointer_release(x, y, Button::Left, Mods::default(), now)
}

fn dark_pal() -> Palette {
    *crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default()).pal()
}

fn light_pal() -> Palette {
    *crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default()).pal()
}

// ---- Behaviour Tests ----------------------------------------------------------------------

#[test]
fn hidden_tab_drains_without_drawing_and_builds_attach_correctly() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.outgoing = vec![
        Outgoing { id: "m1".into(), text: "sending msg".into(), state: SendState::Sending },
        Outgoing { id: "m2".into(), text: "queued msg".into(), state: SendState::Queued },
        Outgoing { id: "m3".into(), text: "uncertain msg".into(), state: SendState::Uncertain },
        Outgoing { id: "m4".into(), text: "failed msg".into(), state: SendState::Failed("timeout".into()) },
    ];
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: vec![
            (ItemId { offset: 1, block: 0 }, prompt_item("hi")),
            (ItemId { offset: 2, block: 0 }, assistant_item("hello")),
        ],
        remove: Vec::new(),
    });
    port.push_status(st);

    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), "initial draft".into());
    assert_eq!(pane.draft(), "initial draft");
    assert_eq!(pane.model.items.len(), 2);
    assert_eq!(pane.status().session.as_deref(), Some("ses_01"));

    // Attach must exclude Queued messages, keeping Sending / Uncertain / Failed.
    let att = pane.attach();
    assert_eq!(att.folder, PathBuf::from("C:/work/proj"));
    assert_eq!(att.session.as_deref(), Some("ses_01"));
    assert_eq!(att.project.as_deref(), Some("proj_01"));
    assert_eq!(
        att.unsent,
        vec![Unsent::new("m1", "sending msg"), Unsent::new("m3", "uncertain msg"), Unsent::new("m4", "failed msg"),]
    );

    // Upsert + remove without ever calling draw().
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![(ItemId { offset: 2, block: 0 }, assistant_item("hello updated"))],
        remove: vec![ItemId { offset: 1, block: 0 }],
    });
    assert!(pane.drain());
    assert!(!pane.drain());
    assert_eq!(pane.model.items.len(), 1);
    assert!(pane.model.items.contains_key(&ItemId { offset: 2, block: 0 }));
}

#[test]
fn put_back_preserves_existing_draft_and_is_undoable() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();

    // Empty box receives PutBack cleanly.
    port.push(Update::PutBack { id: "first returned".into(), text: "first returned".into() });
    assert!(pane.drain());
    assert_eq!(pane.draft(), "first returned");

    // Non-empty draft is NOT overwritten when another message is put back.
    port.push(Update::PutBack { id: "second returned".into(), text: "second returned".into() });
    assert!(pane.drain());
    assert!(pane.draft().contains("first returned"));
    assert!(pane.draft().contains("second returned"));

    // Ctrl+Z undoes the second PutBack, keeping the first draft intact.
    pane.key(Some(&KeyName::Char('z')), Mods { ctrl: true, ..Mods::default() }, None, false, now);
    assert_eq!(pane.draft(), "first returned");
}

#[test]
fn composer_enter_sends_shift_enter_adds_newline_and_paste_undo_work() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);

    // Blank Enter sends nothing.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty());

    // Type text + Shift+Enter -> newline, no send.
    pane.text("line one", now);
    pane.key(Some(&KeyName::Enter), Mods { shift: true, ..Mods::default() }, None, false, now);
    pane.text("line two", now);
    assert_eq!(pane.draft(), "line one\nline two");
    assert!(port.take_commands().is_empty());

    // Paste HTML converts to Markdown like Claude's Chat; paste as plain keeps plain text.
    assert!(pane.paste_into_composer(" bold".into(), Some(" <b>bold</b>".into()), false));
    assert!(pane.draft().contains("**bold**"), "draft was {:?}", pane.draft());
    pane.key(Some(&KeyName::Char('z')), Mods { ctrl: true, ..Mods::default() }, None, false, now);
    assert_eq!(pane.draft(), "line one\nline two");
    pane.key(Some(&KeyName::Char('y')), Mods { ctrl: true, ..Mods::default() }, None, false, now);
    assert!(pane.draft().contains("**bold**"));

    assert!(pane.paste_into_composer(" raw".into(), Some(" <i>raw</i>".into()), true));
    assert!(pane.draft().ends_with(" raw"));

    // Enter sends whole message and clears box.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(&cmds[0], Command::Send { text: s, .. } if s.starts_with("line one\nline two")));
    assert_eq!(pane.draft(), "");
}

#[test]
fn tab_activity_tracks_running_and_stopping_only() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    for (run, expected) in
        [(RunState::Running, true), (RunState::Stopping, true), (RunState::Idle, false), (RunState::Broken, false)]
    {
        let mut status = ready_status();
        status.run = run;
        port.push_status(status);
        crate::opencode_chat_tab::ChatPane::drain(&mut pane, Instant::now());
        assert_eq!(crate::opencode_chat_tab::ChatPane::running(&pane), expected);
    }
}

#[test]
fn tab_activity_keeps_the_ball_lit_while_a_shell_or_script_runs_on() {
    use crate::opencode_chat::panels::{ChildState, Shell};
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let shell = |state| Shell {
        id: "shell".into(),
        state,
        ended: None,
        script: false,
        is_call: false,
        title: "npm run dev".into(),
        started: Some(1),
    };
    for (state, expected) in [(ChildState::Running, true), (ChildState::Finished, false), (ChildState::Unknown, false)]
    {
        let mut status = Status { run: RunState::Idle, ..ready_status() };
        status.panels.shells = vec![shell(state)];
        port.push_status(status);
        let drained = ChatPane::drain(&mut pane, Instant::now());
        assert!(!pane.running());
        assert_eq!(pane.background_running(), expected, "{state:?}");
        assert!(drained.strip || !expected, "the strip is redrawn when the ball lights");
    }
    // A lost session's last list is not believed.
    let mut status = Status { run: RunState::Idle, session_missing: true, ..ready_status() };
    status.panels.shells = vec![shell(ChildState::Running)];
    port.push_status(status);
    ChatPane::drain(&mut pane, Instant::now());
    assert!(!pane.background_running());
}

#[test]
fn tab_activity_keeps_the_ball_lit_for_subagent_worker_and_mcp_call() {
    use crate::opencode_chat::panels::{Child, ChildState, Shell, WorkerRun};
    use crate::opencode_chat_tab::ChatPane;
    use claude_switch_core::bridge::{Job as BridgeJob, State as BridgeState, WorkerCall};

    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    pane.set_native();

    // 1. Subagent only (turn idle, no shells, no workers).
    let mut status = Status { run: RunState::Idle, ..ready_status() };
    status.panels.children =
        std::sync::Arc::new(vec![Child { id: "child-1".into(), state: ChildState::Running, ..Default::default() }]);
    port.push_status(status);
    let drained = ChatPane::drain(&mut pane, Instant::now());
    assert!(!pane.running());
    assert!(pane.background_running(), "active subagent must mark tab as working");
    assert!(drained.strip, "strip must redraw when subagent starts");

    // 2. Worker job only (turn idle, no shells, no children).
    port.push_status(Status { run: RunState::Idle, ..ready_status() });
    ChatPane::drain(&mut pane, Instant::now());
    assert!(!pane.background_running());
    pane.set_workers_for_test(vec![WorkerRun {
        job: "job-1".into(),
        call: "call-1".into(),
        input: WorkerCall::default(),
        started: Some(1_000),
        state: Some(std::sync::Arc::new(BridgeJob {
            id: "job-1".into(),
            label: Some("worker task".into()),
            worker: Some("codex".into()),
            model: None,
            effort: None,
            effort_default: false,
            directory: PathBuf::new(),
            dir: PathBuf::from("/tmp"),
            state: BridgeState::Running,
            session: None,
            review: None,
            owner_gone: false,
            started_ms: 1_000,
            running_ms: Some(1_000),
            finished_ms: None,
            last_event_ms: None,
            last_tool: None,
            in_flight: None,
            waiting: None,
            owner: Some(1),
            child_pid: None,
            saved_ms: 1_000,
            log: PathBuf::new(),
        })),
    }]);
    assert!(pane.background_running(), "live worker job must mark tab as working");

    // 3. Background MCP call only (turn idle, Shell with is_call = true).
    pane.set_workers_for_test(Vec::new());
    let mut mcp_status = Status { run: RunState::Idle, ..ready_status() };
    mcp_status.panels.shells = vec![Shell {
        id: "call_1".into(),
        state: ChildState::Running,
        ended: None,
        script: false,
        is_call: true,
        title: "browse · open".into(),
        started: Some(1),
    }];
    port.push_status(mcp_status);
    ChatPane::drain(&mut pane, Instant::now());
    assert!(pane.background_running(), "active MCP call must mark tab as working");
}

#[test]
fn working_footer_shows_retrying_while_request_retries() {
    use crate::opencode_chat::types::RetryStatus;
    use crate::opencode_chat_tab::ChatPane;

    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();

    let mut status = Status { run: RunState::Running, ..ready_status() };
    status.retry = Some(RetryStatus { attempt: 2, max: 3 });
    port.push_status(status);
    ChatPane::drain(&mut pane, now);
    let label = pane.working_label_for_test(now).expect("working footer present");
    assert!(label.starts_with("Retrying (2/3)…"), "expected Retrying label, got {label:?}");

    // Clearing retry returns to ordinary Working label.
    port.push_status(Status { run: RunState::Running, retry: None, ..ready_status() });
    ChatPane::drain(&mut pane, now);
    let label = pane.working_label_for_test(now).expect("working footer present");
    assert!(label.starts_with("Working…"), "expected Working label, got {label:?}");
}

#[test]
fn tab_activity_requires_a_live_loaded_session() {
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let live = Status { run: RunState::Running, ..ready_status() };
    for stale in [
        Status { link: LinkState::Lost, ..live.clone() },
        Status { session_sync_pending: true, ..live.clone() },
        Status { loaded: false, ..live.clone() },
        Status { history_failed: true, ..live.clone() },
        Status { wrong_location: true, ..live.clone() },
        Status { session_missing: true, ..live.clone() },
        Status { deleted: true, ..live.clone() },
        Status { session: None, ..live.clone() },
        Status { session: Some(String::new()), ..live.clone() },
    ] {
        port.push_status(live.clone());
        assert!(ChatPane::drain(&mut pane, Instant::now()).strip);
        assert!(pane.running());
        port.push_status(stale);
        assert!(ChatPane::drain(&mut pane, Instant::now()).strip);
        assert!(!pane.running());
    }
}

#[test]
fn send_and_stop_buttons_follow_running_and_draft_rules() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.run = RunState::Running;
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();

    // Running + empty box: Send slot becomes Stop, no Send hit.
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.composer.hit_rect(ToolbarHit::Send).is_none());
    let stop_r = pane.composer.hit_rect(ToolbarHit::Stop).expect("Stop button shown when running & empty");
    click(&mut pane, stop_r, now);
    assert_eq!(port.take_commands(), vec![Command::Stop]);

    // Running + non-empty box: BOTH Send and Stop are clickable.
    pane.text("follow-up question", now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let send_r = pane.composer.hit_rect(ToolbarHit::Send).expect("Send stays available with text");
    let small_stop_r = pane.composer.hit_rect(ToolbarHit::Stop).expect("Stop also stays available with text");
    assert_ne!(send_r, small_stop_r);
    click(&mut pane, small_stop_r, now);
    assert_eq!(port.take_commands(), vec![Command::Stop]);
    click(&mut pane, send_r, now);
    let cmds = port.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(&cmds[0], Command::Send { text, .. } if text.full == "follow-up question"));

    // Stopping disables Stop button.
    st.run = RunState::Stopping;
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.composer.hit_rect(ToolbarHit::Stop).is_none());
}

#[test]
fn connection_and_run_states_behave_and_offer_correct_actions() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.link = LinkState::NoServer { why: None };
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "keep me".into());
    let now = Instant::now();

    // NoServer: Enter does not send, draft stays, clicking "Start OpenCode" sends StartServer.
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &dark_pal(), Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
    }
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "keep me");

    let start_rect = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.composer.notice_action_rect(&mut p, TEST_START_SERVER_ID).expect("Start OpenCode button")
    };
    click(&mut pane, start_rect, now);
    assert_eq!(port.take_commands(), vec![Command::StartServer]);

    // Connecting & Starting: sending off, draft stays.
    for link in [LinkState::Connecting, LinkState::Starting] {
        st.link = link;
        port.push_status(st.clone());
        pane.drain();
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert!(port.take_commands().is_empty());
        assert_eq!(pane.draft(), "keep me");
    }

    // Lost with existing conversation: conversation stays readable, draft stays, sending off.
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    st.link = LinkState::Lost;
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.layout.conv.h > 100.0);
    assert!(pane.ui.select_everything());
    assert!(pane.ui.selected_text().is_some_and(|s| s.contains("monotonic counter")));
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "keep me");

    // Unsupported: sending off, offers "Open in terminal" in the notice bar.
    st.link = LinkState::Unsupported { version: "0.9.0".into(), why: "server API too old".into() };
    port.push_status(st.clone());
    pane.drain();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &dark_pal(), Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
    }
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty());
    let term_rect = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.composer.notice_action_rect(&mut p, TEST_OPEN_TERMINAL_ID).expect("Open in terminal notice button")
    };
    assert_eq!(click(&mut pane, term_rect, now), Some(PaneEvent::OpenTerminal));

    // Broken turn + Ready: shows notice, sending works again; Status.notice reserves quiet line.
    st.link = LinkState::Ready { version: "1.4.2".into() };
    st.run = RunState::Broken;
    st.notice = Some("Rate limit recovered; retrying slowly.".into());
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.status().notice.is_some());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(&cmds[0], Command::Send { text, .. } if text.full == "keep me"));
}

#[test]
fn outgoing_messages_expose_expected_buttons_and_send_commands() {
    let now = Instant::now();
    let mut st = ready_status();
    st.outgoing = vec![
        Outgoing { id: "s1".into(), text: "in flight".into(), state: SendState::Sending },
        Outgoing { id: "q1".into(), text: "waiting next step".into(), state: SendState::Queued },
        Outgoing { id: "u1".into(), text: "did it land?".into(), state: SendState::Uncertain },
        Outgoing {
            id: "f1".into(),
            text: "bad request".into(),
            state: SendState::Failed("Server returned 500".into()),
        },
    ];
    // Test at both wide and narrow widths so wrapping keeps every button clickable.
    for width in [900.0_f32, 460.0_f32] {
        let port = FakePort::new();
        port.push(Update::Items {
            message_ids: Default::default(),
            reset: true,
            upsert: sample_items(),
            remove: Vec::new(),
        });
        port.push_status(st.clone());
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        draw_frame(&mut pane, &dark_pal(), width, 900.0, 1.0, now);
        assert!(pane.outgoing_hit_rect(&OutgoingHit::TakeBack("s1".into())).is_none());
        assert!(pane.outgoing_hit_rect(&OutgoingHit::Resend("s1".into())).is_none());
        assert!(pane.outgoing_hit_rect(&OutgoingHit::Resend("q1".into())).is_none());

        let q_take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("q1".into())).expect("queued Take back");
        let u_resend = pane.outgoing_hit_rect(&OutgoingHit::Resend("u1".into())).expect("uncertain Send again");
        let u_take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("u1".into())).expect("uncertain Take back");
        let f_resend = pane.outgoing_hit_rect(&OutgoingHit::Resend("f1".into())).expect("failed Send again");
        let f_take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("f1".into())).expect("failed Take back");

        click(&mut pane, q_take, now);
        click(&mut pane, u_resend, now);
        click(&mut pane, u_take, now);
        click(&mut pane, f_resend, now);
        click(&mut pane, f_take, now);
        assert_eq!(
            port.take_commands(),
            vec![
                Command::TakeBack { operation: 1, id: "q1".into() },
                Command::Resend { operation: 2, id: "u1".into() },
                Command::TakeBack { operation: 3, id: "u1".into() },
                Command::Resend { operation: 4, id: "f1".into() },
                Command::TakeBack { operation: 5, id: "f1".into() },
            ]
        );
        click(&mut pane, u_resend, now);
        assert!(port.take_commands().is_empty(), "a Resend hit painted before Take Back cannot send afterward");
    }
}

#[test]
fn model_agent_and_terminal_toolbar_controls_work_including_search_and_variants() {
    let port = FakePort::new();
    let mut st = ready_status();
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);

    // 1. Open in terminal pill.
    let term_r = pane.composer.hit_rect(ToolbarHit::Terminal).expect("Open in terminal button");
    assert_eq!(click(&mut pane, term_r, now), Some(PaneEvent::OpenTerminal));

    // 2. Agent menu -> choose second agent ("plan").
    let agent_r = pane.composer.hit_rect(ToolbarHit::Agent).expect("Agent chip");
    pane.pointer_press(agent_r.cx(), agent_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(agent_r.cx(), agent_r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Agent));
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), vec![Command::Agent("plan".into())]);
    assert_eq!(pane.composer.picker_kind(), None);

    // 3. Few models -> no search filter.
    let model_r = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
    pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model));
    assert!(!pane.composer.has_model_filter(), "few models should not show a search filter");
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert_eq!(pane.composer.picker_kind(), None);

    // 4. Many models -> search filter appears, narrows rows, variant submenu selects variant.
    st.models = many_models();
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let model_r = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
    pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.composer.has_model_filter(), "many models should show a search filter");
    let before = pane.composer.picker_visible_count();
    pane.text("opus", now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert_eq!(pane.composer.picker_query(), "opus");
    assert!(pane.composer.picker_visible_count() < before);
    // Navigate into Claude Opus 4 submenu -> pick second item ("medium").
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Right), Mods::default(), None, false, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    // Submenu starts on "Default"; Down moves to "medium", Enter chooses it.
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(
        port.take_commands(),
        vec![Command::Model(ModelRef {
            provider: "anthropic".into(),
            id: "claude-opus-4".into(),
            variant: Some("medium".into()),
        })]
    );
}

/// The wheel moves the open model list the way it does everywhere else: turning it away from
/// you (positive `dy`, as winit and `Event::Wheel` give it) shows earlier rows, turning it
/// towards you shows later ones. The list once ran backwards. With `CS_PICKER_SHOTS` set, the
/// open list is saved there in the dark and the light window.
#[test]
fn the_wheel_scrolls_the_open_model_list_the_right_way_round() {
    let models: Vec<ModelInfo> = (0..60)
        .map(|i| ModelInfo {
            images: Some(true),
            provider: "acme".into(),
            id: format!("model-{i}"),
            name: format!("Model {i}"),
            variants: Vec::new(),
            default_variant: None,
        })
        .collect();
    let shots = std::env::var_os("CS_PICKER_SHOTS").map(PathBuf::from);
    for (theme, pal) in [("dark", dark_pal()), ("light", light_pal())] {
        let port = FakePort::new();
        let mut st = ready_status();
        st.models = models.clone();
        port.push_status(st);
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        let now = Instant::now();
        draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
        let model_r = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
        pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
        pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
        assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model));
        draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
        let (row, _) = pane.composer.picker_row(1);
        let (x, y) = (row.x + 40.0, row.cy());
        let top = |pane: &OpenCodePane| pane.composer.picker_row(1).0.y;
        let at_rest = top(&pane);

        // Towards the person (negative `dy`) goes down the list: the rows move up.
        pane.wheel(x, y, 0.0, -96.0, now);
        draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
        let down = top(&pane);
        assert!(down < at_rest - 50.0, "{theme}: wheeling down moves the rows up ({at_rest} -> {down})");
        if let Some(dir) = &shots {
            let bmp = draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
            bmp.write_png(&dir.join(format!("model-list-{theme}.png"))).unwrap();
        }
        // Away from the person (positive `dy`) comes back up, and stops at the top.
        pane.wheel(x, y, 0.0, 96.0, now);
        draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
        assert_eq!(top(&pane), at_rest, "{theme}: wheeling up returns to the top");
        pane.wheel(x, y, 0.0, 96.0, now);
        draw_frame(&mut pane, &pal, 900.0, 420.0, 1.0, now);
        assert_eq!(top(&pane), at_rest, "{theme}: the top is the end");
    }
}

/// The right-click menus of the model filter and of the find field scroll like every other list
/// when the window is too short for them.
#[test]
fn the_wheel_scrolls_the_field_menus_the_right_way_round() {
    let now = Instant::now();
    let pal = dark_pal();
    let short = |pane: &mut OpenCodePane| draw_frame(pane, &pal, 900.0, 100.0, 1.0, now);
    // A field with undo opens the menu with Undo and Redo rows, one without it the plain menu.
    let open = |input: &FieldInput| {
        let plain = input.menu().and_then(|m| m.menu(0)).map(|m| (m.rect(), m.scroll()));
        plain.or_else(|| input.edit_menu().and_then(|m| m.menu(0)).map(|m| (m.rect(), m.scroll())))
    };
    let check = |pane: &mut OpenCodePane, input: fn(&OpenCodePane) -> &FieldInput| {
        let menu = |pane: &OpenCodePane| open(input(pane)).expect("the field's menu is open");
        short(pane);
        let (r, at_rest) = menu(pane);
        assert_eq!(at_rest, 0.0);
        pane.wheel(r.cx(), r.cy(), 0.0, -40.0, now);
        assert!(menu(pane).1 > 0.0, "towards you goes down the menu");
        pane.wheel(r.cx(), r.cy(), 0.0, 40.0, now);
        assert_eq!(menu(pane).1, 0.0, "away from you comes back up");
    };

    let port = FakePort::new();
    let mut st = ready_status();
    st.models = (0..60)
        .map(|i| ModelInfo {
            images: Some(true),
            provider: "acme".into(),
            id: format!("model-{i}"),
            name: format!("Model {i}"),
            variants: Vec::new(),
            default_variant: None,
        })
        .collect();
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    draw_frame(&mut pane, &pal, 900.0, 600.0, 1.0, now);
    let chip = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
    click(&mut pane, chip, now);
    draw_frame(&mut pane, &pal, 900.0, 600.0, 1.0, now);
    let (field, _) = pane.composer.picker_filter();
    pane.pointer_press(field.cx(), field.cy(), Button::Right, 1, Mods::default(), now);
    check(&mut pane, |pane| pane.composer.picker_filter().1);

    let mut pane = navigation_pane(&FakePort::new(), now);
    crate::opencode_chat_tab::ChatPane::open_find(&mut pane);
    draw_frame(&mut pane, &pal, 900.0, 600.0, 1.0, now);
    let field = pane.find_field_rect;
    pane.pointer_press(field.cx(), field.cy(), Button::Right, 1, Mods::default(), now);
    check(&mut pane, |pane| &pane.find_input);
}

#[test]
fn effort_menu_and_chip_show_resolved_default_and_keep_explicit_choice() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.model = Some(ModelRef { provider: "Claude".into(), id: "sonnet[1m]".into(), variant: None });
    st.models = vec![
        ModelInfo {
            provider: "Claude".into(),
            id: "sonnet[1m]".into(),
            name: "sonnet[1m]".into(),
            variants: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            default_variant: Some("medium".into()),
            images: Some(true),
        },
        ModelInfo {
            provider: "OpenAI".into(),
            id: "gpt-5".into(),
            name: "gpt-5".into(),
            variants: vec!["low".into(), "medium".into(), "high".into()],
            default_variant: None,
            images: Some(true),
        },
    ];
    // Chip shows resolved default ("medium (default)") when variant is None.
    assert_eq!(super::composer::model_chip_label(&st), "sonnet[1m] · medium (default) ▾");

    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);

    // Open model menu -> open sonnet[1m] effort submenu -> "Default (medium)" is checked.
    let model_r = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
    pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    // Root menu has heading "Claude" (index 0) and model item "sonnet[1m] (medium, default)" (index 1).
    let root_items = pane.composer.picker_menu_items(0);
    assert!(
        root_items.iter().any(|(label, checked)| *label == "sonnet[1m] (medium, default)" && *checked),
        "root item should show resolved default: {root_items:?}"
    );
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Right), Mods::default(), None, false, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert_eq!(
        pane.composer.picker_menu_items(1),
        vec![("Default (medium)", true), ("low", false), ("medium", false), ("high", false), ("max", false),]
    );
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);

    // Explicit choice stays as today ("sonnet[1m] · high ▾") with "high" checked and "Default (medium)" unchecked.
    st.model = Some(ModelRef { provider: "Claude".into(), id: "sonnet[1m]".into(), variant: Some("high".into()) });
    assert_eq!(super::composer::model_chip_label(&st), "sonnet[1m] · high ▾");
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let model_r = pane.composer.hit_rect(ToolbarHit::Model).expect("Model chip");
    pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Right), Mods::default(), None, false, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert_eq!(
        pane.composer.picker_menu_items(1),
        vec![("Default (medium)", false), ("low", false), ("medium", false), ("high", true), ("max", false),]
    );

    // Provider with unknown/provider-side default (default_variant: None) shows plain chip & "Default".
    st.model = Some(ModelRef { provider: "OpenAI".into(), id: "gpt-5".into(), variant: None });
    assert_eq!(super::composer::model_chip_label(&st), "gpt-5 ▾");
}

fn navigation_pane(port: &FakePort, now: Instant) -> OpenCodePane {
    port.push(Update::Items {
        message_ids: Arc::new((1..=50).map(|i| (i, format!("m{i}"))).collect()),
        reset: true,
        upsert: (1..=50).map(|offset| (ItemId { offset, block: 0 }, prompt_item("A transcript message"))).collect(),
        remove: vec![],
    });
    port.push_status(Status { has_earlier: true, ..ready_status() });
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "abc\ndef\nghi".into());
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    pane
}

#[test]
fn transcript_keeps_page_navigation_after_shortcuts_and_arrows() {
    let now = Instant::now();
    let primary = Mods { ctrl: true, ..Mods::default() };
    // Command+F opens Find on macOS. Exercise physical Control+F on every platform.
    let control = if mdshared_ui::keys::MAC { Mods { control: true, ..Mods::default() } } else { primary };
    assert!(!crate::termkeys::is_find(&KeyName::Char('f'), control));
    for key in [
        KeyName::Char('f'),
        KeyName::Char('c'),
        KeyName::Char('a'),
        KeyName::Escape,
        KeyName::Left,
        KeyName::Right,
        KeyName::Up,
        KeyName::Down,
    ] {
        let mut pane = navigation_pane(&FakePort::new(), now);
        let conv = pane.layout.conv;
        click(&mut pane, conv, now);
        if matches!(key, KeyName::Char('c') | KeyName::Escape) {
            pane.key(Some(&KeyName::Char('a')), primary, None, false, now);
            assert!(pane.ui.has_selection());
        }
        let mods = match key {
            KeyName::Char('f') => control,
            KeyName::Char(_) => primary,
            _ => Mods::default(),
        };
        pane.key(Some(&key), mods, None, false, now);
        let before = pane.ui.offset();
        pane.key(Some(&KeyName::PageUp), Mods::default(), None, false, now);
        assert!(pane.ui.offset() < before, "PageUp after {key:?}");
        assert_eq!(pane.draft(), "abc\ndef\nghi");
    }
}

#[test]
fn typing_after_a_transcript_click_returns_navigation_to_the_draft() {
    let now = Instant::now();
    for input in ["key", "text", "paste", "ime"] {
        let mut pane = navigation_pane(&FakePort::new(), now);
        let before = pane.ui.offset();
        let conv = pane.layout.conv;
        click(&mut pane, conv, now);
        assert!(pane.ui.focused);
        match input {
            "key" => {
                pane.key(Some(&KeyName::Char('x')), Mods::default(), Some("x"), false, now);
            }
            "paste" => {
                pane.paste("x", None, now);
            }
            "ime" => {
                pane.preedit(Some(Preedit { text: "x".into(), cursor: None }));
                assert!(!pane.ui.focused);
                pane.preedit(None);
                pane.text("x", now);
            }
            _ => {
                pane.text("x", now);
            }
        }
        assert_eq!(pane.draft(), "abc\ndef\nghix");
        for (key, marker) in [(KeyName::Home, "<"), (KeyName::End, ">"), (KeyName::PageUp, "!")] {
            draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
            pane.key(Some(&key), Mods::default(), None, false, now);
            assert_eq!(pane.ui.offset(), before, "{input} then {key:?}");
            pane.text(marker, now);
        }
        assert!(pane.draft().ends_with("\ndef\n<ghix>"), "{input}: {:?}", pane.draft());
        assert!(pane.draft().find('!').unwrap() < 4);
    }
}

#[test]
fn navigation_keys_follow_focus_during_history_restore() {
    use crate::opencode_chat_tab::ChatPane;
    let now = Instant::now();
    let mut source = navigation_pane(&FakePort::new(), now);
    source.wheel(300., 200., 0., 1000., now);
    for name in [KeyName::PageUp, KeyName::PageDown, KeyName::Home, KeyName::End] {
        for conversation in [true, false] {
            let port = FakePort::new();
            let mut pane = navigation_pane(&port, now);
            // Start away from both edges, without generating user input in the new pane.
            pane.ui.restore_anchor(source.anchor().unwrap());
            draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
            let before = pane.ui.offset();
            let mut pending = source.anchor();
            pending.as_mut().unwrap().message = Some("older".into());
            pane.restore_anchor(&mut pending);
            assert_eq!(port.take_commands(), vec![Command::Earlier]);
            let conv = pane.layout.conv;
            click(&mut pane, conv, now);
            if !conversation {
                let editor = pane.composer.layout.editor;
                click(&mut pane, Rect::new(editor.x + 10., editor.cy(), 1., 1.), now);
            }
            assert_eq!(pane.ui.focused, conversation);
            pane.key(Some(&name), Mods::default(), None, false, now);
            pane.restore_anchor(&mut pending);
            assert_eq!(pending.is_none(), conversation, "{name:?}");
            if conversation {
                let up = matches!(name, KeyName::PageUp | KeyName::Home);
                assert!(if up { pane.ui.offset() < before } else { pane.ui.offset() > before }, "{name:?}");
                assert_eq!(pane.draft(), "abc\ndef\nghi");
            } else {
                assert_eq!(pane.ui.offset(), before);
                pane.text("!", now);
                let at = pane.draft().find('!').unwrap();
                assert!(
                    match name {
                        KeyName::Home => at == 4,
                        KeyName::End => at == 7,
                        KeyName::PageUp => at < 4,
                        KeyName::PageDown => at > 7,
                        _ => unreachable!(),
                    },
                    "{name:?}: {:?}",
                    pane.draft()
                );
            }
        }
    }
}

#[test]
fn load_earlier_stops_a_wheel_glide() {
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let now = Instant::now();
    let mut pane = navigation_pane(&port, now);
    let mut bmp = Bitmap::new(900, 700);
    let mut gfx = Gfx::new();
    let mut paint = |pane: &mut OpenCodePane, ms| {
        pane.draw(
            &mut Painter::new(&mut bmp, &mut gfx, 1.),
            &dark_pal(),
            Rect::new(0., 0., 900., 700.),
            now + Duration::from_millis(ms),
            true,
            true,
        )
    };
    paint(&mut pane, 0);
    assert!(ChatPane::wheel(&mut pane, now, 300., 200., 0., 120., false));
    paint(&mut pane, 1);
    paint(&mut pane, 20);
    assert!(pane.animating());
    let earlier = pane.ui.test_earlier_rect().unwrap();
    click(&mut pane, earlier, now + Duration::from_millis(25));
    assert_eq!(port.take_commands(), vec![Command::Earlier]);
    paint(&mut pane, 40);
    assert_eq!(pane.ui.offset(), 0.);
}

#[test]
fn load_earlier_sends_command_earlier_without_affecting_claude() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.has_earlier = true;
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    // Scroll to the top so "Load earlier" is visible.
    pane.wheel(450.0, 200.0, 0.0, 2000.0, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);

    // Locate the "Load earlier" button in Ui's hit list via model.earlier() path.
    let earlier_rect = pane.ui.test_earlier_rect().expect("Load earlier button rendered when has_earlier is true");
    click(&mut pane, earlier_rect, now);
    assert_eq!(port.take_commands(), vec![Command::Earlier]);
}

#[test]
fn growing_answer_keeps_scroll_position_and_selection() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut items = Vec::new();
    for i in 0..16u64 {
        items.push((ItemId { offset: i * 10 + 1, block: 0 }, prompt_item(&format!("Prompt turn {i} with details."))));
        items.push((
            ItemId { offset: i * 10 + 2, block: 0 },
            assistant_item(&format!(
                "Answer {i}: This is a multi-line explanation of module_{i} so the conversation overflows cleanly.\n\n\
                 - Step A for turn {i}\n\
                 - Step B for turn {i}"
            )),
        ));
    }
    let live_id = ItemId { offset: 900, block: 0 };
    items.push((live_id, assistant_item("Streaming start…")));
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: Vec::new() });

    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);

    // Scroll up away from the bottom.
    pane.wheel(450.0, 200.0, 0.0, 500.0, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);
    let offset_before = pane.ui.offset();
    assert!(offset_before > 0.0);

    // Select text in the visible prompt/answer.
    assert!(pane.ui.select_everything());
    let sel_before = pane.ui.selected_text().expect("selection active");

    // Stream a large growth onto the newest answer at the bottom.
    let mut grown = String::from("Streaming start…\n\n");
    for k in 0..20 {
        grown.push_str(&format!("- Additional streamed bullet {k} that adds substantial height.\n"));
    }
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![(live_id, assistant_item(&grown))],
        remove: Vec::new(),
    });
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);

    assert!(
        (pane.ui.offset() - offset_before).abs() < 1.0,
        "scroll offset jumped from {offset_before} to {}",
        pane.ui.offset()
    );
    let sel_after = pane.ui.selected_text().expect("selection survived streaming growth");
    assert!(sel_after.starts_with(&sel_before[..sel_before.len().min(40)]));
}

#[test]
fn a_compactions_muted_line_keeps_the_scroll_place_the_messages_above_and_the_draft() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut items = Vec::new();
    for i in 0..16u64 {
        items.push((ItemId { offset: i * 10 + 1, block: 0 }, prompt_item(&format!("Prompt turn {i} with details."))));
        items.push((
            ItemId { offset: i * 10 + 2, block: 0 },
            assistant_item(&format!(
                "Answer {i}: a multi-line explanation of module_{i}.\n\n- Step A for turn {i}\n- Step B for turn {i}"
            )),
        ));
    }
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: Vec::new() });
    let mut pane =
        OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::from("Unsent text in the box"));
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);
    // Scrolled up away from the bottom, with unsent text in the message box.
    pane.wheel(450.0, 200.0, 0.0, 500.0, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);
    let offset_before = pane.ui.offset();
    assert!(offset_before > 0.0);
    let before = pane.model.items.clone();
    assert_eq!(pane.draft(), "Unsent text in the box");
    // What the port sends when an automatic compaction lands: the one muted line, and the
    // context count gone with it.
    let line = Item {
        timestamp: None,
        kind: ItemKind::Notice { kind: NoticeKind::Compaction, text: "The summary so far.".into() },
    };
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![(ItemId { offset: 900, block: 0 }, line)],
        remove: Vec::new(),
    });
    let mut status = ready_status();
    status.panels.context.tokens = None;
    status.panels.context.percent = None;
    port.push_status(status);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 620.0, 1.0, now);
    assert!(
        (pane.ui.offset() - offset_before).abs() < 1.0,
        "the scroll place moved from {offset_before} to {}",
        pane.ui.offset()
    );
    assert_eq!(pane.draft(), "Unsent text in the box");
    for (id, item) in &before {
        assert_eq!(pane.model.items.get(id), Some(item), "the messages above stay");
    }
    assert_eq!(pane.model.items.len(), before.len() + 1, "and the one muted line");
}

#[test]
fn long_conversation_scroll_copy_links_expand_and_find_work() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut items = sample_items();
    for i in 1..25u64 {
        items.push((
            ItemId { offset: 100 + i * 10, block: 0 },
            assistant_item(&format!("Long history entry {i} mentioning keyword needle_{i}.")),
        ));
    }
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: Vec::new() });
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);

    // Scroll to the top where sample_items() live.
    pane.wheel(450.0, 200.0, 0.0, 8000.0, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    assert_eq!(pane.ui.offset(), 0.0);

    // Code block Copy returns PaneEvent::Copy.
    let code_copy = pane.ui.test_code_copy_rect().expect("code block Copy button");
    let ev = click(&mut pane, code_copy, now);
    assert!(matches!(ev, Some(PaneEvent::Copy(ref s)) if s.contains("fn touch")), "got {ev:?}");

    // Clicking the URL link returns PaneEvent::OpenLink.
    let link_pt = pane.ui.test_link_point("https://example.com/issues/42").expect("rendered URL link");
    let link_r = Rect::new(link_pt.0 - 1.0, link_pt.1 - 1.0, 2.0, 2.0);
    assert_eq!(click(&mut pane, link_r, now), Some(PaneEvent::OpenLink("https://example.com/issues/42".into())));

    // Compact starts folded. Open the run before testing the individual edit disclosure.
    assert!(pane.ui.test_edit_card_rect().is_none());
    let activity = pane.ui.test_activity_rect().expect("activity group");
    click(&mut pane, activity, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    // Expanding a collapsed Edit card changes the conversation layout.
    let edit_r = pane.ui.test_edit_card_rect().expect("collapsed edit card");
    let total_before = pane.ui.test_content_height();
    click(&mut pane, edit_r, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    assert!(pane.ui.test_content_height() > total_before, "expanding edit card should grow height");

    // Right-click on a prompt opens conversation menu; clicking Copy message returns PaneEvent::Copy.
    let prompt_pt = pane.ui.prompt_point().expect("prompt visible");
    pane.pointer_press(prompt_pt.0, prompt_pt.1, Button::Right, 1, Mods::default(), now);
    assert!(pane.conv_menu.is_some());
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    // Navigate to "Copy message" (last item) and press Enter.
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    let menu_ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(matches!(menu_ev, Some(PaneEvent::Copy(ref s)) if s.contains("flaky tile cache")), "got {menu_ev:?}");

    // Ctrl+C with conversation selection (and no composer selection) returns PaneEvent::Copy.
    assert!(pane.ui.select_everything());
    let copy_ev = pane.key(Some(&KeyName::Char('c')), Mods { ctrl: true, ..Mods::default() }, None, false, now);
    assert!(matches!(copy_ev, Some(PaneEvent::Copy(ref s)) if s.contains("needle_24")));

    // Ctrl+Shift+F opens find bar, typing searches, Enter steps, Escape closes.
    pane.key(Some(&KeyName::Char('f')), Mods { ctrl: true, shift: true, ..Mods::default() }, None, false, now);
    assert!(pane.ui.find().is_some());
    pane.text("needle_", now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    let count = pane.ui.find().unwrap().count();
    assert!(count.contains("of 24"), "expected 24 matches, got {count:?}");
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(pane.ui.find().is_none());
}

#[test]
fn quote_reply_from_the_conversation_menu_quotes_the_selection_in_the_box() {
    use crate::view::quote::{addition, block};
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    for draft in ["", "keep me"] {
        let port = FakePort::new();
        port.push_status(ready_status());
        port.push(Update::Items {
            message_ids: Default::default(),
            reset: true,
            upsert: sample_items(),
            remove: Vec::new(),
        });
        let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), draft.into());
        let now = Instant::now();
        let plain = draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
        let (x, y) = pane.ui.prompt_point().expect("prompt visible");

        // No selection: the menu has no Quote reply (Copy, Select all, Copy message, Undo).
        pane.pointer_press(x, y, Button::Right, 1, Mods::default(), now);
        assert!(pane.conv_menu.is_some());
        pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
        assert!(pane.ui.select_everything());
        let selection = pane.ui.selected_text().unwrap();

        // With one, Quote reply follows Copy. The menu is drawn over the conversation.
        pane.pointer_press(x, y, Button::Right, 1, Mods::default(), now);
        let shown = draw_frame(&mut pane, &dark_pal(), 900.0, 680.0, 1.0, now);
        let menu = pane.conv_menu.as_ref().unwrap().drawn_bounds();
        assert!(menu.w > 80.0 && menu.h > 3.0 * 20.0, "{menu:?}");
        let (mut changed, mut all) = (0, 0);
        for py in menu.y as usize..menu.bottom() as usize {
            for px in menu.x as usize..menu.right() as usize {
                let at = (py * plain.width as usize + px) * 4;
                all += 1;
                changed += usize::from(plain.pixels[at..at + 4] != shown.pixels[at..at + 4]);
            }
        }
        assert!(changed * 2 > all, "the menu is drawn: {changed} of {all} pixels changed");
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert_eq!(ev, Some(PaneEvent::Redraw), "nothing copied");
        assert!(pane.conv_menu.is_none());

        // The draft kept, a blank line, the quote, an empty line; the box has the keyboard.
        let quoted = format!("{draft}{}", addition(draft, &selection));
        assert_eq!(pane.draft(), quoted);
        if draft.is_empty() {
            assert_eq!(quoted, format!("{}\n\n", block(&selection)));
        } else {
            assert!(quoted.starts_with("keep me\n\n> "), "{quoted:?}");
        }
        assert!(!pane.ui.focused, "the box, not the conversation, takes the keys");
        // The caret is on the line below the quote: typing goes there.
        pane.text("X", now);
        assert_eq!(pane.draft(), format!("{quoted}X"));
        // Undo takes the typing back, then the whole quote in one step.
        pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
        assert_eq!(pane.draft(), quoted);
        pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
        assert_eq!(pane.draft(), draft);

        // A subagent's transcript is read-only: Quote reply is greyed and does nothing.
        pane.model.agent = Some("explore".into());
        assert!(!pane.takes_quote());
        assert_eq!(pane.quote_reply(now), Some(PaneEvent::Redraw));
        assert_eq!(pane.draft(), draft);
    }
}

#[test]
fn lost_press_cancels_held_buttons_and_notifies_asks() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.outgoing = vec![Outgoing { id: "u1".into(), text: "retry me".into(), state: SendState::Uncertain }];
    st.asks = vec![Ask::Permission(PermissionAsk {
        key: crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "p1".into(), revision: 1 },
        subagent: None,
        action: "bash".into(),
        resources: vec!["cargo test".into()],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })];
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    port.push_status(st);

    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 760.0, 1.0, now);

    // Hold press on outgoing "Send again", lose focus, then release -> MUST NOT fire Command::Resend.
    let resend_r = pane.outgoing_hit_rect(&OutgoingHit::Resend("u1".into())).expect("Send again button");
    pane.pointer_press(resend_r.cx(), resend_r.cy(), Button::Left, 1, Mods::default(), now);
    assert!(pane.focus(false));
    pane.pointer_release(resend_r.cx(), resend_r.cy(), Button::Left, Mods::default(), now);
    assert!(port.take_commands().is_empty(), "lost press must not fire Resend");

    // Hold press on toolbar "Open in terminal", call lost_press(), then release -> MUST NOT open terminal.
    pane.focus(true);
    let term_r = pane.composer.hit_rect(ToolbarHit::Terminal).expect("Open in terminal button");
    pane.pointer_press(term_r.cx(), term_r.cy(), Button::Left, 1, Mods::default(), now);
    assert!(pane.lost_press());
    let ev = pane.pointer_release(term_r.cx(), term_r.cy(), Button::Left, Mods::default(), now);
    assert_ne!(ev, Some(PaneEvent::OpenTerminal));
}

#[test]
fn ime_preedit_blocks_enter_send_until_commit() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    assert!(pane.ime_caret().is_some());

    pane.preedit(Some(Preedit { text: "にほん".into(), cursor: Some((0, "にほん".len())) }));
    assert!(pane.composer.editor_preedit().is_some());

    // Enter while composing IME must NOT send.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty());

    // Commit IME text and clear preedit.
    pane.preedit(None);
    pane.text("日本", now);
    assert_eq!(pane.draft(), "日本");
    assert!(pane.composer.editor_preedit().is_none());

    // ime_disabled also clears active preedit.
    pane.preedit(Some(Preedit { text: "ご".into(), cursor: None }));
    pane.ime_disabled();
    assert!(pane.composer.editor_preedit().is_none());

    // Now Enter sends normally.
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(&cmds[0], Command::Send { text, .. } if text.full == "日本"));
}

fn permission_under_overlay(native: bool) -> (OpenCodePane, FakePort) {
    let port = FakePort::new();
    let mut st = ready_status();
    st.asks = vec![Ask::Permission(PermissionAsk {
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        key: crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "covered".into(), revision: 1 },
        subagent: None,
        action: "edit".into(),
        resources: vec!["src/main.rs".into()],
        save: Vec::new(),
        message: None,
        incomplete: false,
    })];
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    if native {
        pane.set_native();
    }
    (pane, port)
}

fn open_covering_side_answer(pane: &mut OpenCodePane) {
    pane.side_question.open = true;
    pane.side_question.answer = Some(Ok(claude_switch_agent::SideAnswer {
        text: "An offscreen fixture line.\n".repeat(24),
        context_note: Some("Some turns were omitted to fit the model's context window."),
        ..Default::default()
    }));
}

#[test]
fn a_covering_overlay_disarms_permission_keys_and_clicks() {
    use super::asks::Hit;
    for native in [false, true] {
        let (mut pane, port) = permission_under_overlay(native);
        let now = Instant::now();
        let ready = now + Duration::from_secs(1);
        draw_frame(&mut pane, &dark_pal(), 900., 760., 1., now);
        draw_frame(&mut pane, &dark_pal(), 900., 760., 1., ready);
        queue_key(&mut pane, KeyName::Tab, ready);
        assert!(pane.asks.has_focus());
        let button = pane.asks.painted.hits.iter().find(|(_, hit)| *hit == Hit::AllowOnce).unwrap().0;
        pane.pointer_press(button.cx(), button.cy(), Button::Left, 1, Mods::default(), ready);
        open_covering_side_answer(&mut pane);
        draw_frame(&mut pane, &dark_pal(), 900., 760., 1., ready + Duration::from_millis(16));
        assert!(pane.asks_covered());
        pane.pointer_release(button.cx(), button.cy(), Button::Left, Mods::default(), ready);
        queue_key(&mut pane, KeyName::Tab, ready);
        assert!(!pane.asks.has_focus());
        queue_key(&mut pane, KeyName::Enter, ready);
        assert!(port.take_commands().is_empty());
        pane.side_question.dismiss();
        pane.usage_open = true;
        queue_key(&mut pane, KeyName::Tab, ready);
        click(&mut pane, button, ready);
        assert!(port.take_commands().is_empty());
    }
}

#[test]
#[ignore = "writes offscreen permission overlay screenshots"]
fn permission_overlay_shots() {
    let dir = std::env::var_os("OC_PANELS_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("claude-switch-opencode-panels-shots"));
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, pal) in [("dark", dark_pal()), ("light", light_pal())] {
        for (size, w) in [("wide", 1040.), ("narrow", 520.)] {
            let (mut pane, _port) = permission_under_overlay(true);
            let now = Instant::now();
            draw_frame(&mut pane, &pal, w, 760., 1., now);
            open_covering_side_answer(&mut pane);
            let bmp = draw_frame(&mut pane, &pal, w, 760., 1., now + Duration::from_secs(1));
            assert!(pane.asks_covered());
            bmp.write_png(&dir.join(format!("permission-overlay-{theme}-{size}.png"))).unwrap();
        }
    }
}

#[test]
fn asks_keyboard_isolation_and_real_card_routing() {
    let port = FakePort::new();
    let mut st = ready_status();
    let perm_key = crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "perm_1".into(), revision: 1 };
    let perm = Ask::Permission(PermissionAsk {
        key: perm_key.clone(),
        subagent: None,
        action: "edit".into(),
        resources: vec!["src/main.rs".into()],
        save: vec!["src/**".into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });
    st.asks = vec![perm];
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    port.push_status(st.clone());

    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 760.0, 1.0, now);
    assert!(pane.layout.asks.h > 100.0, "real asks card measured and laid out");
    let armed = Instant::now() + Duration::from_millis(600);

    // While the message box has keyboard focus, typing and Escape MUST NOT answer/reject the card.
    assert!(!pane.asks.has_focus());
    pane.text("123 draft text", armed);
    assert_eq!(pane.draft(), "123 draft text");
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, armed);
    assert!(port.take_commands().is_empty(), "Escape in message box must not reject permission");

    // Tab moves keyboard focus to the card (AllowOnce), Enter approves it.
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed);
    assert!(pane.asks.has_focus());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert_eq!(
        port.take_commands(),
        vec![Command::Permission { key: perm_key, decision: Decision::Once, message: None }]
    );

    // Terminal-only form: Tab to OpenTerminal and Enter returns PaneEvent::OpenTerminal.
    st.asks = vec![Ask::Form(FormAsk {
        key: crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "frm_term".into(), revision: 1 },
        subagent: None,
        title: "Sign in to provider".into(),
        description: String::new(),
        fields: None,
    })];
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 900.0, 760.0, 1.0, armed);
    let armed2 = Instant::now() + Duration::from_millis(600);
    // Focus stops: title, Dismiss, Open in terminal.
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed2);
    assert_eq!(pane.asks.focus, Some(super::asks::FocusTarget::FormIntro));
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed2);
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed2);
    assert_eq!(pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed2), Some(PaneEvent::OpenTerminal));
}

#[test]
fn touched_model_picker_stays_frozen_across_hover_highlight_submenu_search_and_scroll() {
    let make_models = |ids: &[&str], with_variants: bool| -> Vec<ModelInfo> {
        ids.iter()
            .map(|id| ModelInfo {
                provider: "Gateway".into(),
                id: (*id).into(),
                name: (*id).into(),
                variants: if with_variants { vec!["low".into(), "high".into()] } else { Vec::new() },
                default_variant: None,
                images: None,
            })
            .collect()
    };
    let open_with = |models: Vec<ModelInfo>| -> (FakePort, OpenCodePane) {
        let port = FakePort::new();
        let mut st = ready_status();
        st.model = Some(ModelRef { provider: "Gateway".into(), id: models[0].id.clone(), variant: None });
        st.models = models;
        port.push_status(st);
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        pane.set_native();
        let now = Instant::now();
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        let chip = pane.composer.hit_rect(ToolbarHit::Model).expect("model chip");
        pane.pointer_press(chip.cx(), chip.cy(), Button::Left, 1, Mods::default(), now);
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model));
        (port, pane)
    };
    let push_updated = |port: &FakePort, pane: &mut OpenCodePane, models: Vec<ModelInfo>| {
        let mut st = pane.status.clone();
        st.models = models;
        port.push_status(st);
        pane.drain();
    };
    let now = Instant::now();

    // 0. Untouched picker rebuilds in place when fresh models arrive.
    {
        let (port, mut pane) = open_with(make_models(&["alpha", "beta"], false));
        push_updated(&port, &mut pane, make_models(&["fresh-first", "alpha"], false));
        assert_eq!(pane.composer.model_picker_rebuilds, 1);
        assert_eq!(pane.composer.model_picker_rows().unwrap()[0].0, "fresh-first");
    }

    // 1. Hovered row freezes the open picker; clicking picks the exact shown model.
    {
        let (port, mut pane) = open_with(make_models(&["alpha", "beta"], false));
        let (row_rect, label) = pane.composer.picker_row(1);
        assert_eq!(label, "beta");
        pane.pointer_move(row_rect.cx(), row_rect.cy(), now);
        push_updated(&port, &mut pane, make_models(&["inserted-top", "alpha", "beta"], false));
        assert_eq!(pane.composer.model_picker_rebuilds, 0, "hovered picker must not rebuild");
        assert_eq!(pane.composer.picker_row(1).1, "beta");
        pane.pointer_press(row_rect.cx(), row_rect.cy(), Button::Left, 1, Mods::default(), now);
        assert_eq!(
            port.take_commands(),
            vec![Command::Model(ModelRef { provider: "Gateway".into(), id: "beta".into(), variant: None })]
        );
        // Next time the picker opens, it reads the fresh list.
        let chip = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
        pane.pointer_press(chip.cx(), chip.cy(), Button::Left, 1, Mods::default(), now);
        assert_eq!(pane.composer.model_picker_rows().unwrap()[0].0, "inserted-top");
    }

    // 2. Keyboard-highlighted row freezes the open picker; Enter picks the highlighted model.
    {
        let (port, mut pane) = open_with(make_models(&["alpha", "beta"], false));
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        push_updated(&port, &mut pane, make_models(&["inserted-top", "alpha", "beta"], false));
        assert_eq!(pane.composer.model_picker_rebuilds, 0, "highlighted picker must not rebuild");
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert_eq!(
            port.take_commands(),
            vec![Command::Model(ModelRef { provider: "Gateway".into(), id: "beta".into(), variant: None })]
        );
    }

    // 3. Open effort submenu freezes the open picker; Enter picks the highlighted effort.
    {
        let (port, mut pane) = open_with(make_models(&["alpha", "beta"], true));
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        pane.key(Some(&KeyName::Right), Mods::default(), None, false, now);
        push_updated(&port, &mut pane, make_models(&["inserted-top", "alpha"], true));
        assert_eq!(pane.composer.model_picker_rebuilds, 0, "open effort submenu must not rebuild");
        pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert_eq!(
            port.take_commands(),
            vec![Command::Model(ModelRef {
                provider: "Gateway".into(),
                id: "alpha".into(),
                variant: Some("low".into()),
            })]
        );
    }

    // 4. Search text typed freezes the open picker.
    {
        let many = ["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9", "target-model"];
        let (port, mut pane) = open_with(make_models(&many, false));
        assert!(pane.composer.has_model_filter());
        pane.text("target", now);
        assert_eq!(pane.composer.picker_query(), "target");
        push_updated(&port, &mut pane, make_models(&["brand-new", "m1"], false));
        assert_eq!(pane.composer.model_picker_rebuilds, 0, "filtered picker must not rebuild");
        assert_eq!(pane.composer.picker_query(), "target");
    }

    // 5. Scrolling the open picker freezes it.
    {
        let many = ["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9", "m10"];
        let (port, mut pane) = open_with(make_models(&many, false));
        let (row_rect, _) = pane.composer.picker_row(0);
        pane.wheel(row_rect.cx(), row_rect.cy(), 0.0, -40.0, now);
        push_updated(&port, &mut pane, make_models(&["brand-new", "m1"], false));
        assert_eq!(pane.composer.model_picker_rebuilds, 0, "scrolled picker must not rebuild");
    }
}

#[test]
fn picture_metadata_update_never_rebuilds_open_model_picker() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.model = Some(ModelRef { provider: "Gateway".into(), id: "alpha".into(), variant: None });
    st.models = vec![
        ModelInfo {
            provider: "Gateway".into(),
            id: "alpha".into(),
            name: "alpha".into(),
            variants: Vec::new(),
            default_variant: None,
            images: None,
        },
        ModelInfo {
            provider: "Gateway".into(),
            id: "beta".into(),
            name: "beta".into(),
            variants: Vec::new(),
            default_variant: None,
            images: None,
        },
    ];
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    pane.set_native();
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let chip = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
    pane.pointer_press(chip.cx(), chip.cy(), Button::Left, 1, Mods::default(), now);
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model));
    assert_eq!(pane.composer.model_picker_rebuilds, 0);

    // Picture-support lookup resolves `images` without changing model ids/names/variants.
    let mut updated = st;
    updated.models[0].images = Some(true);
    updated.models[1].images = Some(false);
    port.push_status(updated);
    pane.drain();
    assert_eq!(pane.composer.model_picker_rebuilds, 0, "picture metadata alone must never rebuild open picker");
    assert_eq!(pane.status.models[0].images, Some(true));
    assert_eq!(pane.status.models[1].images, Some(false));
}

// ---- Offscreen Pictures (ignored, inspected manually) -------------------------------------

fn blit_side_by_side(left: &Bitmap, right: &Bitmap, pal: &Palette, label_l: &str, label_r: &str, scale: f32) -> Bitmap {
    let header_px = (28.0 * scale) as u32;
    let gap_px = (12.0 * scale) as u32;
    let w = left.width + gap_px + right.width;
    let h = header_px + left.height.max(right.height);
    let mut out = Bitmap::new(w, h);
    let mut gfx = Gfx::new();
    {
        let mut p = Painter::new(&mut out, &mut gfx, scale);
        p.fill(Rect::new(0.0, 0.0, w as f32 / scale, h as f32 / scale), pal.bar);
        p.text(Face::Semibold, 12.5, 12.0, 14.0, label_l, pal.text, left.width as f32 / scale - 24.0);
        p.text(
            Face::Semibold,
            12.5,
            (left.width + gap_px) as f32 / scale + 12.0,
            14.0,
            label_r,
            pal.text,
            right.width as f32 / scale - 24.0,
        );
    }
    let copy_into = |dst: &mut Bitmap, src: &Bitmap, ox: u32, oy: u32| {
        for y in 0..src.height {
            let src_row = (y * src.width) as usize * 4;
            let dst_row = ((oy + y) * dst.width + ox) as usize * 4;
            let len = (src.width as usize) * 4;
            dst.pixels[dst_row..dst_row + len].copy_from_slice(&src.pixels[src_row..src_row + len]);
        }
    };
    copy_into(&mut out, left, 0, header_px);
    copy_into(&mut out, right, left.width + gap_px, header_px);
    out
}

fn render_claude_chat_reference(dark: bool, w: f32, h: f32, scale: f32, now: Instant) -> Bitmap {
    use crate::tabs::NewTab;
    use crate::term::Term;
    use crate::view::chat::readme_shots as shots;
    let mut st = shots::window(dark);
    let account = st.current().slug.clone();
    let color = st.account_color(&account);
    let id = st.tabs.open(
        NewTab { label: "Claude Chat".into(), color, session: None, account: Some(account) },
        Term::empty((100, 40)),
    );
    st.tabs.active = Some(id);
    let demo = crate::demo::Transcript::new().unwrap();
    let source = crate::view::model::Source::File(demo.path().into());
    let mut pane = st.new_session_pane(source, demo.cwd().into());
    pane.model.set_items(sample_items());
    pane.chat.scripted = true;
    pane.chat.enabled = true;
    pane.chat.identity_unverified = false;
    pane.ui.set_chat(true);
    pane.ui.set_working(Some(crate::view::working::Footer { label: "Working… (12s)".into(), stop: None }));
    pane.chat.stream_queued.push(crate::view::chat::StreamQueued {
        uuid: "q1".into(),
        text: "After the test passes, also check if any docs mention SystemTime.".into(),
        picture: false,
        asked: false,
    });
    st.tabs.get_mut(id).unwrap().pane = Some(pane);
    let area = Rect::new(0.0, 0.0, w, h);
    st.session_view.area = area;
    st.layout_chat(area);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
    let pal = *st.pal();
    p.fill(area, pal.page);
    st.draw_chat_with(&mut p, area, &pal, now, false, true);
    bmp
}

#[test]
#[ignore = "writes offscreen inspection PNGs into CS_OC_PANE_SHOTS or temp dir"]
fn opencode_pane_pictures() {
    let dir = std::env::var("CS_OC_PANE_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("cs-oc-pane-shots"));
    std::fs::create_dir_all(&dir).unwrap();
    let now = Instant::now();

    let dark = dark_pal();
    let light = light_pal();
    let themes = [("dark", &dark, true), ("light", &light, false)];
    let sizes = [("wide", 920.0_f32, 780.0_f32, 1.5_f32), ("narrow", 460.0_f32, 780.0_f32, 1.0_f32)];

    let write = |name: &str, bmp: &Bitmap| {
        let path = dir.join(name);
        bmp.write_png(Path::new(&path)).unwrap();
    };

    for (tname, pal, dark) in themes {
        for (sname, w, h, scale) in sizes {
            // 1. Conversation with a running turn and a queued message.
            let port = FakePort::new();
            let mut st = ready_status();
            st.run = RunState::Running;
            st.outgoing = vec![Outgoing {
                id: "q1".into(),
                text: "After the test passes, also check if any docs mention SystemTime.".into(),
                state: SendState::Queued,
            }];
            port.push(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: sample_items(),
                remove: Vec::new(),
            });
            port.push_status(st);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/trail-planner"), String::new());
            pane.turn_started = Some(now - Duration::from_secs(12));
            let oc_bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("running_queued_{tname}_{sname}.png"), &oc_bmp);

            // Side-by-side comparison beside Claude's Chat with similar content.
            let claude_bmp = render_claude_chat_reference(dark, w, h, scale, now);
            let cmp = blit_side_by_side(&oc_bmp, &claude_bmp, pal, "OpenCodePane", "Claude Chat (reference)", scale);
            write(&format!("compare_{tname}_{sname}.png"), &cmp);

            // 2. Uncertain message + failed message + quiet Status.notice.
            let port = FakePort::new();
            let mut st = ready_status();
            st.outgoing = vec![Outgoing {
                id: "u1".into(),
                text: "Please also run clippy across the whole workspace before committing.".into(),
                state: SendState::Uncertain,
            }];
            st.notice = Some("Reconnected to OpenCode 1.4.2; one message needs your confirmation.".into());
            port.push(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: sample_items(),
                remove: Vec::new(),
            });
            port.push_status(st);
            let mut pane = OpenCodePane::new(
                Box::new(port),
                PathBuf::from("C:/work/trail-planner"),
                "Draft stays here while deciding".into(),
            );
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("uncertain_{tname}_{sname}.png"), &bmp);

            // 3. No server.
            let port = FakePort::new();
            let mut st = ready_status();
            st.link = LinkState::NoServer { why: None };
            st.model = None;
            st.agent = None;
            port.push_status(st);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/trail-planner"), String::new());
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("no_server_{tname}_{sname}.png"), &bmp);

            // 4. Empty chat.
            let port = FakePort::new();
            let st = ready_status();
            port.push_status(st);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/trail-planner"), String::new());
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("empty_chat_{tname}_{sname}.png"), &bmp);

            // 5. Model menu open (with search field and variant submenu).
            let port = FakePort::new();
            let mut st = ready_status();
            st.models = many_models();
            port.push(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: sample_items(),
                remove: Vec::new(),
            });
            port.push_status(st);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/trail-planner"), String::new());
            draw_frame(&mut pane, pal, w, h, scale, now);
            let model_r = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
            pane.pointer_press(model_r.cx(), model_r.cy(), Button::Left, 1, Mods::default(), now);
            pane.pointer_release(model_r.cx(), model_r.cy(), Button::Left, Mods::default(), now);
            draw_frame(&mut pane, pal, w, h, scale, now);
            pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
            pane.key(Some(&KeyName::Right), Mods::default(), None, false, now);
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("model_menu_{tname}_{sname}.png"), &bmp);

            // 6. Permission card (with reject-with-reason field, no digit badges) in the pane.
            let port = FakePort::new();
            let mut st = ready_status();
            st.run = RunState::Running;
            st.asks = vec![Ask::Permission(PermissionAsk {
                key: crate::opencode_chat::types::AskKey {
                    session: "ses_01".into(),
                    id: "per_shot".into(),
                    revision: 1,
                },
                subagent: None,
                action: "shell".into(),
                resources: vec!["cargo test -p claude-switch --locked".into()],
                save: vec!["cargo test *".into()],
                message: Some("Run the crate test suite to verify the changes.".into()),
                native_scope: None,
                for_session: false,
                covers: Default::default(),
                incomplete: false,
            })];
            port.push(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: sample_items(),
                remove: Vec::new(),
            });
            port.push_status(st);
            let mut pane = OpenCodePane::new(
                Box::new(port),
                PathBuf::from("C:/work/trail-planner"),
                "Draft stays intact while deciding".into(),
            );
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("permission_card_{tname}_{sname}.png"), &bmp);

            // 7. Question card (choices + text + yes/no) in the pane.
            let port = FakePort::new();
            let mut st = ready_status();
            st.run = RunState::Running;
            st.asks = vec![Ask::Form(FormAsk {
                key: crate::opencode_chat::types::AskKey {
                    session: "ses_01".into(),
                    id: "frm_shot".into(),
                    revision: 1,
                },
                subagent: Some("planner".into()),
                title: "How should we structure the migration?".into(),
                description: String::new(),
                fields: Some(vec![
                    crate::opencode_chat::types::Field {
                        key: "strategy".into(),
                        title: "Migration strategy".into(),
                        description: "Choose how existing settings files are updated.".into(),
                        required: true,
                        kind: crate::opencode_chat::types::FieldKind::One {
                            options: vec![
                                crate::opencode_chat::types::Choice {
                                    value: "merge".into(),
                                    label: "Merge missing keys".into(),
                                    description: "Keep hand-edited comments and formatting.".into(),
                                },
                                crate::opencode_chat::types::Choice {
                                    value: "rewrite".into(),
                                    label: "Rewrite cleanly".into(),
                                    description: "Normalise ordering and indentation.".into(),
                                },
                            ],
                            custom: true,
                        },
                    },
                    crate::opencode_chat::types::Field {
                        key: "backup".into(),
                        title: "Keep a backup copy?".into(),
                        description: String::new(),
                        required: true,
                        kind: crate::opencode_chat::types::FieldKind::YesNo,
                    },
                ]),
            })];
            port.push(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: sample_items(),
                remove: Vec::new(),
            });
            port.push_status(st);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/trail-planner"), String::new());
            let bmp = draw_frame(&mut pane, pal, w, h, scale, now);
            write(&format!("question_card_{tname}_{sname}.png"), &bmp);
        }
    }
    eprintln!("Wrote OpenCodePane inspection PNGs to {}", dir.display());
}

#[test]
fn composer_refuses_typing_pasting_and_sending_over_limits_with_visible_notice() {
    use super::composer::{MAX_DRAFT_BYTES, MAX_OUTGOING_UNSENT};

    let port = FakePort::new();
    port.push_status(ready_status());
    let now = Instant::now();

    // 1. Draft at the 1 MiB limit refuses typing, Shift+Enter, and pasting with a visible notice.
    let at_limit = "a".repeat(MAX_DRAFT_BYTES);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), at_limit.clone());
    pane.key(Some(&KeyName::Char('x')), Mods::default(), Some("x"), false, now);
    assert_eq!(pane.draft().len(), MAX_DRAFT_BYTES, "typing past 1 MiB is refused");
    assert!(pane.composer.limit_notice().is_some(), "visible refusal notice shown");

    pane.key(Some(&KeyName::Enter), Mods { shift: true, ..Mods::default() }, None, false, now);
    assert_eq!(pane.draft().len(), MAX_DRAFT_BYTES, "Shift+Enter past 1 MiB is refused");

    assert!(pane.paste("more", None, now).is_some());
    assert_eq!(pane.draft().len(), MAX_DRAFT_BYTES, "pasting past 1 MiB is refused");
    assert!(pane.composer.limit_notice().is_some());

    // 2. An already-oversized restored/merged draft is preserved in full, refused on Send with
    // text left in place, and can still be shortened with Backspace.
    let oversized = "b".repeat(MAX_DRAFT_BYTES + 16);
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), oversized.clone());
    assert_eq!(pane.draft().len(), oversized.len(), "restored oversized draft is never clipped");
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty(), "oversized draft is not sent");
    assert_eq!(pane.draft().len(), oversized.len(), "refused send leaves text in the box");
    assert!(pane.composer.limit_notice().is_some());

    pane.key(Some(&KeyName::Backspace), Mods::default(), None, false, now);
    assert_eq!(pane.draft().len(), oversized.len() - 1, "shortening an oversized draft still works");

    // 3. When 32 unsent/outgoing messages are already waiting, sending a 33rd is refused with text intact.
    let port2 = FakePort::new();
    let mut st = ready_status();
    st.outgoing = (0..MAX_OUTGOING_UNSENT)
        .map(|i| Outgoing { id: format!("m_{i}"), text: format!("prompt {i}").into(), state: SendState::Uncertain })
        .collect();
    port2.push_status(st);
    let mut pane2 = OpenCodePane::new(Box::new(port2.clone()), PathBuf::from("C:/work/proj"), "33rd message".into());
    pane2.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port2.take_commands().is_empty(), "33rd outgoing send is refused");
    assert_eq!(pane2.draft(), "33rd message", "refused send keeps text in the composer");
    assert!(pane2.composer.limit_notice().is_some(), "visible refusal line explains the 32-message limit");
}

#[test]
fn internal_editor_switch_clears_preedit_and_requests_ime_cancel() {
    let port = FakePort::new();
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/proj"), String::new());
    let now = Instant::now();
    let pal = light_pal();
    draw_frame(&mut pane, &pal, 900.0, 640.0, 1.0, now);

    // Start IME composition in the composer.
    pane.preedit(Preedit::new("かな".into(), Some((0, 6))));
    assert!(pane.has_preedit());
    assert!(!pane.take_ime_cancel());

    // Opening Find switches editors internally -> clears preedit and requests native IME cancel.
    pane.key(Some(&KeyName::Char('f')), Mods { ctrl: true, shift: true, ..Mods::default() }, None, false, now);
    assert!(pane.find_focused());
    assert!(!pane.has_preedit(), "composer preedit cleared on switch to Find");
    assert!(pane.take_ime_cancel(), "native IME cancel requested on internal editor switch");

    // Start IME composition in Find, then press Escape to return to composer -> cancels again.
    pane.preedit(Preedit::new("けん".into(), Some((0, 6))));
    assert!(pane.has_preedit());
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(!pane.find_focused());
    assert!(!pane.has_preedit(), "find preedit cleared on Escape back to composer");
    assert!(pane.take_ime_cancel(), "native IME cancel requested when leaving Find");
}

#[test]
fn running_pane_tick_clears_expired_working_deadline_and_draw_catches_up() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.run = RunState::Running;
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: sample_items(),
        remove: Vec::new(),
    });
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/work/proj"), String::new());
    let t0 = Instant::now();
    let pal = light_pal();

    draw_frame(&mut pane, &pal, 900.0, 640.0, 1.0, t0);
    let first_due = pane.next_deadline().expect("running pane schedules elapsed-time deadline");
    assert!(first_due > t0);

    // Tick after the deadline expires clears the stale working deadline instead of leaving it expired.
    let t_later = first_due + Duration::from_secs(4);
    assert!(pane.tick(t_later));
    assert!(
        pane.next_deadline().is_none_or(|d| d > t_later),
        "tick must not leave an already-expired paint deadline armed"
    );

    // Drawing when shown again catches up elapsed time and schedules a fresh future deadline.
    draw_frame(&mut pane, &pal, 900.0, 640.0, 1.0, t_later);
    let next_due = pane.next_deadline().expect("shown running pane re-schedules next second");
    assert!(next_due > t_later);
    pane.focus(false);
    assert!(pane.working_deadline.is_none());
}

#[test]
fn seeded_attach_staged_send_and_port_send_failure_keep_draft_and_show_notice() {
    use crate::opencode_chat::types::Attach;
    use crate::opencode_chat_tab::ChatPane;
    use mdshared_ui::host::KeyPress;

    let now = Instant::now();
    let folder = PathBuf::from("C:/work/proj");

    // 1. Seeded from saved Attach at restore: attach() reflects session, project, planned_session,
    // and unsent immediately even before any Update::Status arrives from the hub.
    let seeded_port = FakePort::new();
    let seeded_attach = Attach {
        folder: folder.clone(),
        session: None,
        planned_session: Some("ses_planned_restore".into()),
        project: Some("proj_r".into()),
        unsent: vec![Unsent::new("msg_saved_1", "survive immediate quit")],
    };
    let seeded = OpenCodePane::with_attach(Box::new(seeded_port), seeded_attach.clone(), "restored draft".into());
    assert_eq!(seeded.attach(), seeded_attach, "pane seeded immediately from saved Attach");

    // 2. ChatPane::key(Enter) on a fresh tab atomically moves ownership from draft to the staged
    // record (never both in one checkpoint snapshot) before dispatching Command::Send.
    let port = FakePort::new();
    let mut st = ready_status();
    st.session = None;
    port.push_status(st);
    let mut pane = OpenCodePane::with_attach(
        Box::new(port.clone()),
        Attach { folder: folder.clone(), ..Attach::default() },
        "first prompt".into(),
    );

    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let out = ChatPane::key(&mut pane, now, &enter);
    assert!(out.checkpoint_send, "host must checkpoint staged send before dispatch");
    assert_eq!(ChatPane::draft(&pane), None, "checkpoint transfers text from draft to staged unsent (never both)");
    assert!(port.take_commands().is_empty(), "Command::Send not dispatched before checkpoint");

    let staged_attach = pane.attach();
    assert!(
        staged_attach.planned_session.as_deref().is_some_and(|s| s.starts_with("ses_")),
        "planned_session generated and staged in attach(): {staged_attach:?}"
    );
    assert_eq!(staged_attach.unsent.len(), 1);
    let staged_id = staged_attach.unsent[0].id.clone();
    assert!(staged_id.starts_with("msg_"));
    assert_eq!(staged_attach.unsent[0].text.full, "first prompt");

    // 3. If Port::send returns false, staging is rolled back, text returns to the box, and a notice shows.
    port.set_reject_sends(true);
    pane.tag_staged_ops(1);
    assert!(!ChatPane::dispatch_staged_ops(&mut pane, 1));
    assert_eq!(pane.draft(), "first prompt", "failed Port::send restores draft to box");
    assert!(pane.attach().unsent.is_empty(), "failed Port::send rolls back staged unsent");
    assert!(pane.composer.limit_notice().is_some(), "failed Port::send shows visible refusal notice");

    // 4. When Port::send returns true, Command::Send carries the exact staged id and the box stays empty.
    port.set_reject_sends(false);
    let out2 = ChatPane::key(&mut pane, now, &enter);
    assert!(out2.checkpoint_send);
    let staged_id2 = pane.attach().unsent[0].id.clone();
    pane.tag_staged_ops(1);
    assert!(ChatPane::dispatch_staged_ops(&mut pane, 1));
    assert_eq!(pane.draft(), "", "composer stays clear after Port::send succeeds");
    assert_eq!(
        port.take_commands(),
        vec![Command::Send { operation: 2, id: staged_id2.clone(), text: "first prompt".into() }]
    );
    // Still persisted in attach().unsent until core acknowledges that exact id.
    assert_eq!(pane.attach().unsent, vec![Unsent::new(staged_id2, "first prompt")]);
}

#[test]
fn submit_adoptions_dispatches_command_adopt_and_waits_for_core_reconciliation() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), "live draft".into());
    let now = Instant::now();
    let pal = light_pal();

    let saved = vec![Unsent::new("msg_dup_1", "maybe already delivered")];
    assert!(pane.submit_adoptions(saved.clone()).is_empty());

    // Must dispatch Command::Adopt (never Command::Send) and NOT expose Resend/Take Back yet.
    assert_eq!(port.take_commands(), vec![Command::Adopt { operation: 1, unsent: saved.clone() }]);
    draw_frame(&mut pane, &pal, 900.0, 640.0, 1.0, now);
    assert!(
        pane.outgoing_hit_rect(&OutgoingHit::Resend("msg_dup_1".into())).is_none(),
        "Resend must not be offered before core reconciles adopted prompt"
    );
    assert!(
        pane.outgoing_hit_rect(&OutgoingHit::TakeBack("msg_dup_1".into())).is_none(),
        "Take Back must not be offered before core reconciles adopted prompt"
    );

    // Once core reconciles and emits it as Uncertain in Status.outgoing, Resend uses Command::Resend(id).
    let mut st = ready_status();
    st.outgoing =
        vec![Outgoing { id: "msg_dup_1".into(), text: "maybe already delivered".into(), state: SendState::Uncertain }];
    port.push_status(st);
    assert!(pane.drain());
    draw_frame(&mut pane, &pal, 900.0, 640.0, 1.0, now);
    let resend_r = pane.outgoing_hit_rect(&OutgoingHit::Resend("msg_dup_1".into())).expect("Resend offered");
    pane.pointer_press(resend_r.cx(), resend_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(resend_r.cx(), resend_r.cy(), Button::Left, Mods::default(), now);
    assert_eq!(port.take_commands(), vec![Command::Resend { operation: 2, id: "msg_dup_1".into() }]);
}

#[test]
fn attach_keeps_cancelling_entries_until_confirmed_and_excludes_queued() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.outgoing = vec![
        Outgoing { id: "msg_cancel".into(), text: "taking back this one".into(), state: SendState::Cancelling },
        Outgoing { id: "msg_queued".into(), text: "queued on server".into(), state: SendState::Queued },
    ];
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), String::new());

    // Cancelling entry MUST remain in attach().unsent with cancelling=true (Queued does not).
    assert_eq!(
        pane.attach().unsent,
        vec![Unsent { id: "msg_cancel".into(), text: "taking back this one".into(), cancelling: true }]
    );

    // Once cancellation or delivery is confirmed and the entry leaves Status.outgoing, it leaves attach().
    st.outgoing.clear();
    port.push_status(st);
    assert!(pane.drain());
    assert!(pane.attach().unsent.is_empty());
}

#[test]
fn staged_send_is_retired_only_by_operation_ack_never_by_equal_text() {
    use crate::opencode_chat_tab::ChatPane;
    use mdshared_ui::host::KeyPress;

    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), "repeat me".into());
    let now = Instant::now();

    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let out = ChatPane::key(&mut pane, now, &enter);
    assert!(out.checkpoint_send);
    let staged_id = pane.attach().unsent[0].id.clone();
    pane.tag_staged_ops(1);
    assert!(ChatPane::dispatch_staged_ops(&mut pane, 1));
    assert_eq!(pane.attach().unsent, vec![Unsent::new(staged_id.clone(), "repeat me")]);

    // 1. An unrelated history prompt with identical wording must NOT retire our staged ID.
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![(ItemId { offset: 1, block: 0 }, prompt_item("repeat me"))],
        remove: Vec::new(),
    });
    assert!(pane.drain());
    assert_eq!(
        pane.attach().unsent,
        vec![Unsent::new(staged_id.clone(), "repeat me")],
        "equal-text transcript item must not retire staged send"
    );

    // 2. An unrelated PutBack with identical wording must NOT retire our staged ID either.
    port.push(Update::PutBack { id: "repeat me".into(), text: "repeat me".into() });
    assert!(pane.drain());
    assert_eq!(
        pane.attach().unsent,
        vec![Unsent::new(staged_id.clone(), "repeat me")],
        "equal-text PutBack must not retire staged send"
    );

    // 3. An unrelated Status without our ID in outgoing or acknowledged_operation keeps staged_id.
    port.push_status(ready_status());
    assert!(pane.drain());
    assert_eq!(pane.attach().unsent, vec![Unsent::new(staged_id.clone(), "repeat me")]);

    // 4. Only an explicit operation acknowledgement retires staged_id.
    let mut ack = ready_status();
    ack.acknowledged_operation = 1;
    port.push_status(ack);
    assert!(pane.drain());
    assert!(pane.attach().unsent.is_empty());
}

#[test]
fn adopted_unsent_survives_stale_status_until_operation_ack() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), String::new());

    let saved = vec![Unsent::new("msg_adopt_keep", "still pending"), Unsent::new("msg_adopt_done", "already there")];
    assert!(pane.submit_adoptions(saved.clone()).is_empty());
    assert_eq!(port.take_commands(), vec![Command::Adopt { operation: 1, unsent: saved.clone() }]);

    // A stale Status queued BEFORE Adopt was processed must NOT wipe adopting_unsent.
    let mut stale = ready_status();
    stale.title = Some("Old status frame".into());
    port.push_status(stale);
    assert!(pane.drain());
    assert_eq!(pane.attach().unsent, saved, "stale Status must not discard unacknowledged adopted prompts");

    // Once the core acknowledges both IDs (keeping the still-uncertain one in outgoing and retiring
    // the already-delivered one via acknowledged_operation), only the unresolved one remains.
    let mut reconciled = ready_status();
    reconciled.outgoing =
        vec![Outgoing { id: "msg_adopt_keep".into(), text: "still pending".into(), state: SendState::Uncertain }];
    reconciled.acknowledged_operation = 1;
    port.push_status(reconciled);
    assert!(pane.drain());
    assert_eq!(pane.attach().unsent, vec![Unsent::new("msg_adopt_keep", "still pending")]);
}

#[test]
fn only_operations_covered_by_a_save_leave_the_pending_queue() {
    for success in [true, false] {
        let port = FakePort::new();
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        let a = Unsent::new("msg_a", "covered by the first write");
        let b = Unsent { id: "msg_b".into(), text: "take back after the next write".into(), cancelling: true };
        pane.pending_ops.push(StagedOp {
            destination: None,
            checkpoint_gen: None,
            stopped: false,
            kind: StagedOpKind::Send {
                record: a.clone(),
                cleanup: crate::view::opencode::composer::DraftCleanup::FullDraft,
            },
        });
        pane.tag_staged_ops(1);
        pane.pending_ops.push(StagedOp {
            destination: None,
            checkpoint_gen: None,
            stopped: false,
            kind: StagedOpKind::TakeBack(b.clone()),
        });

        if success {
            assert!(pane.dispatch_staged_ops(1));
            assert!(matches!(&port.take_commands()[..], [Command::Send { id, .. }] if id == &a.id));
        } else {
            assert!(pane.rollback_staged_ops(1, "write failed"));
            assert_eq!(pane.draft(), a.text.full);
            assert!(port.take_commands().is_empty());
        }
        assert!(pane.attach().unsent.contains(&b));
        pane.tag_staged_ops(2);
        assert!(!pane.dispatch_staged_ops(1));
        assert!(pane.dispatch_staged_ops(2));
        assert!(matches!(&port.take_commands()[..], [Command::TakeBack { id, .. }] if id == &b.id));
    }
}

#[test]
fn old_adoption_status_cannot_retire_a_later_cancellation_for_that_id() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let mut saved = Unsent::new("msg_same", "keep the intent");
    pane.unadopted_unsent = pane.submit_adoptions(vec![saved.clone()]);
    let old_status = Status {
        outgoing: vec![Outgoing { id: saved.id.clone(), text: saved.text.clone(), state: SendState::Queued }],
        acknowledged_operation: 1,
        ..ready_status()
    };
    // This duplicate row has a newer intent, but the first attempt to hand it to the port fails.
    saved.cancelling = true;
    port.set_reject_sends(true);
    pane.unadopted_unsent = pane.submit_adoptions(vec![saved.clone()]);
    port.set_reject_sends(false);
    port.push_status(old_status.clone());
    assert!(pane.drain());
    assert_eq!(pane.attach().unsent, std::slice::from_ref(&saved));
    assert_eq!(port.take_commands().len(), 2, "the refused operation is retried on drain");

    // An ack for the retry can remove the reservation once core state reflects its outcome.
    port.push_status(Status { acknowledged_operation: 3, ..old_status });
    assert!(pane.drain());
    assert!(pane.attach().unsent.is_empty());
}

#[test]
fn old_take_back_ack_cannot_retire_a_retry_and_put_back_retires_it_without_status() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let request = Unsent { id: "msg_retry".into(), text: "back to the box".into(), cancelling: true };
    let mut queued = ready_status();
    queued.outgoing.push(Outgoing { id: request.id.clone(), text: request.text.clone(), state: SendState::Queued });
    for generation in [1, 2] {
        pane.pending_ops.push(StagedOp {
            destination: None,
            checkpoint_gen: Some(generation),
            stopped: false,
            kind: StagedOpKind::TakeBack(request.clone()),
        });
        assert!(pane.dispatch_staged_ops(generation));
        queued.acknowledged_operation = 1;
        port.push_status(queued.clone());
        assert!(pane.drain());
        if generation == 1 {
            assert!(pane.attach().unsent.is_empty());
        } else {
            assert_eq!(pane.attach().unsent, std::slice::from_ref(&request));
        }
    }
    // The port can wake the UI after PutBack and before the associated Status arrives.
    port.push(Update::PutBack { id: request.id, text: request.text.clone() });
    assert!(pane.drain());
    assert_eq!(pane.draft(), request.text.full);
    assert!(pane.attach().unsent.is_empty());
    port.push_status(Status { acknowledged_operation: 2, ..ready_status() });
    assert!(pane.drain());
    assert_eq!(pane.draft(), request.text.full);
    assert!(pane.attach().unsent.is_empty());
}

#[test]
fn held_enter_cannot_send_a_prompt_returned_while_the_key_was_down() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "new prompt".into());
    let now = Instant::now();
    let enter = |pane: &mut OpenCodePane, repeat| pane.key(Some(&KeyName::Enter), Mods::default(), None, repeat, now);
    enter(&mut pane, false);
    assert!(matches!(&port.take_commands()[..], [Command::Send { text, .. }] if text.full == "new prompt"));
    port.push(Update::PutBack { id: "msg_taken_back".into(), text: "returned prompt".into() });
    pane.drain();
    enter(&mut pane, true);
    enter(&mut pane, true);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "returned prompt");
    enter(&mut pane, false);
    assert!(matches!(&port.take_commands()[..], [Command::Send { text, .. }] if text.full == "returned prompt"));
}

#[test]
fn host_text_commit_updates_the_saved_composer_draft() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), "caf".into());
    let outcome = crate::opencode_chat_tab::ChatPane::text(&mut pane, Instant::now(), "é");
    assert!(outcome.handled && outcome.save);
    assert_eq!(crate::opencode_chat_tab::ChatPane::draft(&pane).as_deref(), Some("café"));
}

fn tall_form_status() -> Status {
    use crate::opencode_chat::types::{AskKey, Choice, Field, FieldKind};
    let mut status = ready_status();
    let mut fields = vec![Field {
        key: "optional".into(),
        title: "Options".into(),
        description: String::new(),
        required: false,
        kind: FieldKind::Many {
            options: (0..20)
                .map(|i| Choice { label: format!("Option {i}"), value: i.to_string(), description: String::new() })
                .collect(),
            custom: false,
        },
    }];
    fields.push(Field {
        key: "confirm".into(),
        title: "Proceed?".into(),
        description: String::new(),
        required: true,
        kind: FieldKind::YesNo,
    });
    status.asks.push(Ask::Form(FormAsk {
        key: AskKey { session: "ses_1".into(), id: "short".into(), revision: 1 },
        subagent: None,
        title: "Confirm the options".into(),
        description: String::new(),
        fields: Some(fields),
    }));
    status
}

#[test]
fn outgoing_room_rejects_a_partly_clipped_button() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(400, 100);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let clip = Rect::new(0.0, 0.0, 400.0, super::OUTGOING_BTN_H - 0.5);
    let button = super::OutButton::new(OutgoingHit::TakeBack("hidden".into()), "Take back", 80.0);
    pane.draw_outgoing_buttons(&mut p, &dark_pal(), clip, 0.0, vec![button], (360.0, 10.0));
    assert!(pane.hit_outgoing(360.0, 10.0).is_none());
}

fn small_queue(status: Status, count: usize) -> (OpenCodePane, FakePort) {
    let port = FakePort::new();
    let mut status = status;
    status.run = RunState::Running;
    status.outgoing = (1..=count)
        .map(|i| Outgoing {
            id: i.to_string(),
            text: format!("Review follow-up {i}\nAdditional context").into(),
            state: SendState::Queued,
        })
        .collect();
    port.push_status(status);
    (OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new()), port)
}

fn queue_key(pane: &mut OpenCodePane, key: KeyName, now: Instant) {
    pane.key(Some(&key), Mods::default(), None, false, now);
}

fn queue_frame(pane: &mut OpenCodePane, scale: f32, now: Instant, shot: &str) {
    let bmp = draw_frame(pane, &dark_pal(), 760.0, 362.0, scale, now);
    if !shot.is_empty()
        && let Some(dir) = std::env::var_os("SWITCH_OUTGOING_SHOTS")
    {
        bmp.write_png(&PathBuf::from(dir).join(format!("{shot}-{}pct.png", scale * 100.0))).unwrap();
    }
}

fn scope_status(kind: &str) -> Status {
    let mut status = ready_status();
    let resources = match kind {
        "wrapped" => vec![format!("cargo test {}", "--package workspace-crate ".repeat(40))],
        _ => (1..=if kind == "six" { 6 } else { 3 }).map(|i| format!("src/module_{i}.rs")).collect(),
    };
    status.asks = vec![Ask::Permission(PermissionAsk {
        key: crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "scope".into(), revision: 1 },
        subagent: None,
        action: if kind == "wrapped" { "shell" } else { "edit" }.into(),
        resources,
        save: vec!["src/**".into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })];
    status
}

#[test]
fn outgoing_room_permission_review_survives_layout_changes_without_crediting_hidden_files() {
    use super::asks::Hit;
    let mut gfx = Gfx::new();
    let pal = dark_pal();
    let shots = std::env::var_os("SWITCH_OUTGOING_SHOTS").map(PathBuf::from);
    for scale in [1.0, 1.5, 2.0] {
        for mode in ["take-back", "grow", "shrink"] {
            let mut status = scope_status("six");
            let Ask::Permission(request) = &mut status.asks[0] else { unreachable!() };
            request.resources = (1..=24).map(|i| format!("src/module_{i}.rs")).collect();
            let (mut pane, port) = small_queue(status, 1);
            let mut frame = |pane: &mut OpenCodePane, h: f32, stage: &str| {
                let mut bmp = Bitmap::new((760.0 * scale) as u32, (h * scale) as u32);
                let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                pane.draw(&mut p, &pal, Rect::new(0.0, 0.0, 760.0, h), Instant::now(), false, true);
                if !stage.is_empty()
                    && let Some(dir) = &shots
                {
                    bmp.write_png(&dir.join(format!("review-{mode}-{stage}-{}pct.png", scale * 100.0))).unwrap();
                }
            };
            let no_approval = |pane: &OpenCodePane| {
                assert!(
                    !pane.asks.painted.hits.iter().any(|(_, h)| matches!(h, Hit::AllowOnce | Hit::AlwaysAllow)),
                    "{mode} {scale}"
                );
            };
            let shrink = mode == "shrink";
            frame(&mut pane, if shrink { 480.0 } else { 440.0 }, "before");
            assert_eq!(pane.asks.painted.well_over > 0.0, shrink);
            no_approval(&pane);
            if mode == "take-back" {
                let r = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("1".into())).unwrap();
                click(&mut pane, r, Instant::now() + Duration::from_secs(1));
                assert!(matches!(&port.take_commands()[..], [Command::TakeBack { .. }]));
                port.push(Update::PutBack { id: "1".into(), text: "Review follow-up".into() });
                pane.drain();
            }
            let height = if mode == "grow" { 480.0 } else { 440.0 };
            frame(&mut pane, height, "after");
            assert_eq!(pane.asks.painted.well_over > 0.0, !shrink);
            no_approval(&pane);
            // Expose both action rows without reading the remaining resources.
            if !shrink {
                let card = pane.layout.asks;
                pane.wheel(card.cx(), card.bottom() - 8.0, 0.0, -90.0, Instant::now());
                frame(&mut pane, height, "blocked");
                no_approval(&pane);
                pane.wheel(card.cx(), card.bottom() - 8.0, 0.0, 90.0, Instant::now());
                frame(&mut pane, height, "");
            }
            let mut once = false;
            for _ in 0..18 {
                let body = pane.asks.painted.body_rect;
                let well = pane.asks.painted.well_rect.unwrap();
                let y = if !shrink && pane.asks.painted.well_scroll < pane.asks.painted.well_over {
                    well.cy()
                } else {
                    body.cy()
                };
                pane.wheel(body.cx(), y, 0.0, -48.0, Instant::now());
                frame(&mut pane, height, "");
                once |= pane.asks.painted.hits.iter().any(|(_, h)| *h == Hit::AllowOnce);
                if let Some(&(r, _)) = pane.asks.painted.hits.iter().find(|(_, h)| *h == Hit::AlwaysAllow) {
                    frame(&mut pane, height, "reviewed");
                    click(&mut pane, r, Instant::now() + Duration::from_secs(1));
                    break;
                }
            }
            assert!(once, "{mode} {scale}");
            assert!(
                matches!(&port.take_commands()[..], [Command::Permission { decision: Decision::Always, .. }]),
                "{mode} {scale}"
            );
        }
    }
}

#[test]
fn outgoing_room_saved_patterns_require_their_own_review() {
    use super::asks::Hit;
    for scale in [1.0, 1.5, 2.0] {
        let mut status = scope_status("six");
        let Ask::Permission(request) = &mut status.asks[0] else { unreachable!() };
        request.save = vec!["src/**".into(), "tests/**".into(), "other-project/**".into()];
        let (mut pane, port) = small_queue(status, 1);
        let now = Instant::now() + Duration::from_secs(2);
        let mut once_only = false;
        for _ in 0..16 {
            queue_frame(&mut pane, scale, now, "");
            let action = |hit| pane.asks.painted.hits.iter().find(|(_, h)| *h == hit).map(|(r, _)| *r);
            if let Some(r) = action(Hit::AlwaysAllow) {
                assert!(once_only);
                queue_frame(&mut pane, scale, now, "review-all-patterns");
                click(&mut pane, r, now + Duration::from_secs(1));
                break;
            }
            if action(Hit::AllowOnce).is_some() && !once_only {
                once_only = true;
                queue_frame(&mut pane, scale, now, "review-once-only");
            }
            let body = pane.asks.painted.body_rect;
            pane.wheel(body.cx(), body.cy(), 0.0, -32.0, now);
        }
        assert!(
            matches!(&port.take_commands()[..], [Command::Permission { decision: Decision::Always, .. }]),
            "{scale}"
        );
    }
}

#[test]
fn outgoing_room_review_long_permissions_and_edit_draft() {
    use super::asks::Hit;
    let mut gfx = Gfx::new();
    let pal = dark_pal();
    let shots = std::env::var_os("SWITCH_OUTGOING_SHOTS").map(PathBuf::from);
    for scale in [1.0, 1.5, 2.0] {
        for height in [300.0, 362.0] {
            let area = Rect::new(0.0, 0.0, 760.0, height);
            let mut bmp = Bitmap::new((area.w * scale) as u32, (height * scale) as u32);
            for kind in ["three", "six", "wrapped"] {
                for count in [0, 1, 3] {
                    let (mut pane, port) = small_queue(scope_status(kind), count);
                    let now = Instant::now() + Duration::from_secs(5);
                    let mut frame = |pane: &mut OpenCodePane, stage: &str| {
                        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                        pane.draw(&mut p, &pal, area, now, false, true);
                        let editor = pane.composer.layout.editor;
                        assert!(editor.h >= 8.0 + super::composer::LINE && editor.bottom() <= area.bottom());
                        assert!(editor.y >= pane.layout.asks.bottom());
                        if !stage.is_empty()
                            && let Some(dir) = &shots
                        {
                            bmp.write_png(
                                &dir.join(format!("scope-{kind}-{height}-{count}-{stage}-{}pct.png", scale * 100.0)),
                            )
                            .unwrap();
                        }
                    };
                    frame(&mut pane, "");
                    pane.text("Check the result", now);
                    assert_eq!(pane.draft(), "Check the result");
                    frame(&mut pane, "start");
                    let target = if count == 1 { Hit::AlwaysAllow } else { Hit::AllowOnce };
                    for step in 0..24 {
                        if let Some(&(r, _)) = pane.asks.painted.hits.iter().find(|(_, h)| *h == target) {
                            if step > 0 {
                                frame(&mut pane, "reviewed");
                            }
                            click(&mut pane, r, now);
                            break;
                        }
                        let body = pane.asks.painted.body_rect;
                        pane.wheel(body.cx(), body.cy(), 0.0, -48.0, now);
                        frame(&mut pane, "");
                    }
                    let expected = if target == Hit::AlwaysAllow { Decision::Always } else { Decision::Once };
                    assert!(
                        matches!(&port.take_commands()[..],[Command::Permission{decision,..}] if *decision==expected),
                        "{kind} height {height} count {count} scale {scale}"
                    );
                    if count > 0 {
                        let take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("1".into())).unwrap();
                        click(&mut pane, take, now);
                        assert!(matches!(&port.take_commands()[..], [Command::TakeBack { .. }]));
                        port.push(Update::PutBack { id: "1".into(), text: "Returned draft".into() });
                        pane.drain();
                        frame(&mut pane, "");
                        assert!(pane.draft().ends_with("Returned draft"));
                    }
                }
            }
        }
    }
}

#[test]
fn outgoing_room_no_hidden_input_or_send_and_reject_survives() {
    use super::asks::Hit;
    let (mut pane, port) = small_queue(scope_status("six"), 1);
    let pal = dark_pal();
    let now = Instant::now() + Duration::from_secs(2);
    draw_frame(&mut pane, &pal, 760.0, 300.0, 1.0, now);
    pane.text("Draft", now);
    let take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("1".into())).unwrap();
    click(&mut pane, take, now);
    assert!(matches!(&port.take_commands()[..], [Command::TakeBack { .. }]));
    draw_frame(&mut pane, &pal, 760.0, 45.0, 1.0, now);
    assert!(pane.asks.painted.hits.iter().any(|(_, h)| *h == Hit::Reject));
    port.push(Update::PutBack { id: "1".into(), text: "Returned".into() });
    pane.drain();
    pane.text("hidden", now);
    pane.paste("hidden", None, now);
    queue_key(&mut pane, KeyName::Enter, now);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "Draft\n\nReturned");
    draw_frame(&mut pane, &pal, 760.0, 145.0, 1.0, now);
    assert_eq!(pane.draft(), "Draft\n\nReturned");
    let reject = pane.asks.painted.hits.iter().find(|(_, h)| *h == Hit::Reject).unwrap().0;
    click(&mut pane, reject, now);
    assert!(matches!(&port.take_commands()[..], [Command::Permission { decision: Decision::Reject, .. }]));
}

#[test]
fn outgoing_room_permission_and_strip_controls() {
    use super::asks::{FocusTarget, Hit};
    for scale in [1.0, 1.5, 2.0] {
        for count in [1, 3] {
            for keyboard in [false, true] {
                let mut st = ready_status();
                st.asks = vec![Ask::Permission(PermissionAsk {
                    key: crate::opencode_chat::types::AskKey {
                        session: "ses_01".into(),
                        id: "edit".into(),
                        revision: 1,
                    },
                    subagent: None,
                    action: "edit".into(),
                    resources: vec!["src/main.rs".into()],
                    save: vec!["src/**".into()],
                    message: None,
                    native_scope: None,
                    for_session: false,
                    covers: Default::default(),
                    incomplete: false,
                })];
                let (mut pane, port) = small_queue(st, count);
                let start = Instant::now();
                draw_frame(&mut pane, &dark_pal(), 760.0, 300.0, scale, start);
                assert!(pane.asks.painted.hits.iter().any(|(_, h)| *h == Hit::AllowOnce));
                assert!(pane.outgoing_hit_rect(&OutgoingHit::TakeBack("1".into())).is_some());
                queue_frame(&mut pane, scale, start, "");
                let now = Instant::now() + Duration::from_secs(1);
                queue_frame(&mut pane, scale, now, &format!("permission-{count}"));
                let allow = pane
                    .asks
                    .painted
                    .hits
                    .iter()
                    .find(|(_, h)| *h == Hit::AllowOnce)
                    .expect("visible scope and Allow once")
                    .0;
                assert!(pane.outgoing_hit_rect(&OutgoingHit::TakeBack("1".into())).is_some());
                if keyboard {
                    for _ in 0..6 {
                        queue_key(&mut pane, KeyName::Tab, now);
                        if pane.asks.focus == Some(FocusTarget::AllowOnce) {
                            break;
                        }
                    }
                    assert_eq!(pane.asks.focus, Some(FocusTarget::AllowOnce));
                    queue_key(&mut pane, KeyName::Enter, now);
                } else {
                    click(&mut pane, allow, now);
                }
                assert!(matches!(&port.take_commands()[..], [Command::Permission { decision: Decision::Once, .. }]));
            }
        }
        let (mut pane, port) = small_queue(tall_form_status(), 3);
        let now = Instant::now();
        queue_frame(&mut pane, scale, now, "");
        let band = pane.layout.outgoing;
        for _ in 0..7 {
            pane.wheel(band.cx(), band.cy(), 0.0, -4.0, now);
        }
        assert_eq!(pane.outgoing_first, 0);
        pane.wheel(band.cx(), band.cy(), 0.0, -4.0, now);
        assert_eq!(pane.outgoing_first, 1);
        for (hit, index) in [(OutgoingHit::Next, 2), (OutgoingHit::Previous, 1)] {
            queue_frame(&mut pane, scale, now, "");
            let r = pane.outgoing_hit_rect(&hit).unwrap();
            click(&mut pane, r, now);
            assert_eq!(pane.outgoing_first, index);
        }
        queue_frame(&mut pane, scale, now, "");
        queue_key(&mut pane, KeyName::Tab, now);
        queue_key(&mut pane, KeyName::Space, now);
        assert_eq!(pane.outgoing_first, 0);
        queue_frame(&mut pane, scale, now, "");
        queue_key(&mut pane, KeyName::Tab, now);
        queue_key(&mut pane, KeyName::Enter, now);
        assert_eq!(pane.outgoing_first, 1);
        queue_frame(&mut pane, scale, now, "");
        // Stop and send now is greyed out while the form waits: Tab skips it.
        queue_key(&mut pane, KeyName::Tab, now);
        queue_key(&mut pane, KeyName::Enter, now);
        assert_eq!(port.take_commands(), vec![Command::TakeBack { operation: 1, id: "2".into() }]);
    }
}

#[test]
fn outgoing_room_all_six_options_before_and_after_validation() {
    use super::asks::{FieldDraft, Hit};
    use crate::opencode_chat::types::FieldKind;
    for scale in [1.0, 1.5, 2.0] {
        for validate in [false, true] {
            let mut status = tall_form_status();
            let Ask::Form(form) = &mut status.asks[0] else { unreachable!() };
            let fields = form.fields.as_mut().unwrap();
            fields.truncate(1);
            fields[0].required = true;
            let FieldKind::Many { options, .. } = &mut fields[0].kind else { unreachable!() };
            options.truncate(6);
            let (mut keyboard, _) = small_queue(status.clone(), 3);
            queue_frame(&mut keyboard, scale, Instant::now(), "");
            let armed = Instant::now() + Duration::from_secs(1);
            queue_key(&mut keyboard, KeyName::Up, armed);
            if validate {
                keyboard.key(Some(&KeyName::Enter), Mods { ctrl: true, ..Mods::default() }, None, false, armed);
                assert!(keyboard.asks.notice.is_some());
            } else {
                queue_key(&mut keyboard, KeyName::Tab, armed);
            }
            for i in 0..6 {
                if i > 0 {
                    queue_key(&mut keyboard, KeyName::Down, armed);
                }
                queue_frame(&mut keyboard, scale, armed, "");
                queue_key(&mut keyboard, KeyName::Space, armed);
                let FieldDraft::Many { checked, .. } = &keyboard.asks.drafts.values().next().unwrap().fields[0] else {
                    unreachable!()
                };
                assert!(checked[i], "option {i} keyboard, validation {validate}");
            }
            let (mut pane, _) = small_queue(status, 3);
            queue_frame(&mut pane, scale, Instant::now(), "");
            let now = Instant::now() + Duration::from_secs(1);
            queue_frame(&mut pane, scale, now, "");
            for i in 0..6 {
                if validate {
                    let send = pane.asks.painted.hits.iter().find(|(_, h)| *h == Hit::SendAnswer).unwrap().0;
                    click(&mut pane, send, now);
                    assert!(pane.asks.notice.is_some());
                }
                for step in 0..12 {
                    queue_frame(
                        &mut pane,
                        scale,
                        now,
                        if validate && i == 0 && step == 0 { "validation-3" } else { "" },
                    );
                    let body = pane.asks.painted.body_rect;
                    assert!(body.h >= 38.0);
                    if let Some(&(r, _)) = pane.asks.painted.hits.iter().find(|(_, h)| *h == Hit::FieldOption(0, i)) {
                        assert!(r.y >= body.y && r.bottom() <= body.bottom());
                        click(&mut pane, r, now);
                        let FieldDraft::Many { checked, .. } = &pane.asks.drafts.values().next().unwrap().fields[0]
                        else {
                            unreachable!()
                        };
                        assert!(checked[i]);
                        click(&mut pane, r, now);
                        break;
                    }
                    assert!(step < 11, "missing option {i}");
                    pane.wheel(body.cx(), body.cy(), 0.0, -48.0, now);
                }
            }
        }
    }
}

#[test]
fn outgoing_room_keeps_each_take_back_reachable() {
    let now = Instant::now();
    let pal = dark_pal();
    let shots = std::env::var_os("SWITCH_OUTGOING_SHOTS").map(PathBuf::from);
    for scale in [1.0, 1.5, 2.0] {
        for (card, count) in [(true, 1), (true, 3), (false, 6)] {
            let port = FakePort::new();
            let mut status = if card { tall_form_status() } else { ready_status() };
            status.outgoing = (1..=count)
                .map(|i| Outgoing {
                    id: i.to_string(),
                    text: format!("Review follow-up {i}").into(),
                    state: SendState::Queued,
                })
                .collect();
            port.push_status(status);
            let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
            let mut gfx = Gfx::new();
            let mut bmp = Bitmap::new((760.0 * scale) as u32, (362.0 * scale) as u32);
            let frame = Rect::new(0.0, 0.0, 760.0, 362.0);
            for i in 1..=count {
                let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                pane.draw(&mut p, &pal, frame, now, false, true);
                let band = pane.layout.outgoing;
                assert!(pane.panel.toggle_chip_rect().is_none());
                if card {
                    assert_eq!(pane.asks.height(pane.layout.asks.w, &mut p), 480.0);
                    assert!(pane.asks.painted.card_over > 0.0);
                    assert!(band.bottom() <= pane.layout.asks.y);
                    assert_eq!(pane.outgoing_hits.len(), if count == 1 { 1 } else { 3 });
                    if let Some(dir) = &shots {
                        bmp.write_png(&dir.join(format!("queue-{count}-row-{i}-{}pct.png", scale * 100.0))).unwrap();
                    }
                }
                for (r, _) in &pane.outgoing_hits {
                    assert!(r.y >= band.y && r.bottom() <= band.bottom());
                    assert!(r.x >= band.x && r.right() <= band.right());
                }
                let id = i.to_string();
                let r = pane.outgoing_hit_rect(&OutgoingHit::TakeBack(id.clone())).unwrap();
                click(&mut pane, r, now);
                assert_eq!(port.take_commands(), vec![Command::TakeBack { operation: i as _, id }]);
                if i < count && pane.outgoing_first < pane.outgoing_last_start {
                    assert!(matches!(pane.wheel(band.cx(), band.cy(), 0.0, -40.0, now), Some(PaneEvent::Redraw)));
                }
            }
            if count > 1 {
                let band = pane.layout.outgoing;
                assert!(matches!(pane.wheel(band.cx(), band.cy(), 0.0, 40.0, now), Some(PaneEvent::Redraw)));
            }
        }
    }
}

#[test]
fn a_short_window_scrolls_and_answers_within_the_visible_form_card() {
    use super::asks::{FocusTarget, Hit};
    use mdshared_ui::host::KeyPress;

    let port = FakePort::new();
    let status = tall_form_status();
    port.push_status(status);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(760, 480);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    // The title, strip and restore banner occupy the first 118 px of the minimum-height window.
    let area = Rect::new(0.0, 118.0, 760.0, 362.0);
    let pal = dark_pal();
    pane.draw(&mut p, &pal, area, now, false, true);
    assert_eq!(pane.asks.painted.area, pane.layout.asks);
    assert!(pane.layout.asks.y >= area.y && pane.layout.asks.bottom() <= area.bottom());
    assert!(pane.asks.painted.card_over > 0.0);
    let now = now + Duration::from_secs(1);
    assert!(pane.asks.enter_focus(false));
    assert_eq!(pane.asks.focus, Some(FocusTarget::FormIntro));
    let up = KeyPress { name: Some(KeyName::Up), mods: Mods::default(), text: None, repeat: false };
    for _ in 0..3 {
        pane.asks.key(&up, now);
    }
    assert_eq!(pane.asks.focus, Some(FocusTarget::FieldYesNo(1, false)));
    pane.draw(&mut p, &pal, area, now, false, true);
    let (last, _) = pane.asks.painted.hits.iter().find(|(_, hit)| *hit == Hit::FieldYesNo(1, false)).unwrap();
    assert!(last.y >= pane.asks.painted.body_rect.y && last.bottom() <= pane.asks.painted.body_rect.bottom());
    assert!(last.bottom() <= area.bottom());
    pane.key(Some(&KeyName::Space), Mods::default(), None, false, now);
    pane.key(Some(&KeyName::Enter), Mods { ctrl: true, ..Mods::default() }, None, false, now);
    assert!(matches!(&port.take_commands()[..], [Command::FormReply { answer, .. }]
        if answer.get("confirm") == Some(&serde_json::Value::Bool(false))));
}

#[test]
fn mouse_send_does_not_include_a_prompt_returned_after_the_press() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft B".into());
    let now = Instant::now();
    let pal = dark_pal();
    draw_frame(&mut pane, &pal, 900.0, 650.0, 1.0, now);
    let send = pane.composer.hit_rect(ToolbarHit::Send).unwrap();
    pane.pointer_press(send.cx(), send.cy(), Button::Left, 1, Mods::default(), now);
    port.push(Update::PutBack { id: "msg_a".into(), text: "returned A".into() });
    pane.drain();
    draw_frame(&mut pane, &pal, 900.0, 650.0, 1.0, now);
    let send = pane.composer.hit_rect(ToolbarHit::Send).unwrap();
    pane.pointer_release(send.cx(), send.cy(), Button::Left, Mods::default(), now);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.draft(), "draft B\n\nreturned A");
    click(&mut pane, send, now);
    assert!(matches!(&port.take_commands()[..], [Command::Send { text, .. }] if text.full == "draft B\n\nreturned A"));
}

#[test]
fn side_panel_toggles_opens_diff_and_magic_popup_and_respects_lost_press() {
    use crate::opencode_chat::magic_context::SidebarSnapshot;
    use crate::opencode_chat::panels::{
        ContextUsage, DiffLoadState, FileDiffItem, FileDiffStatus, MagicContextSidebarState, McpLoadState, McpServer,
        McpStatus, PanelSnapshot, TodoItem, TodoStatus, TokenBreakdown,
    };

    let port = FakePort::new();
    let mut st = ready_status();
    st.panels = PanelSnapshot {
        shells: vec![],
        workers: vec![],
        children: Default::default(),
        flows: Default::default(),
        viewing: None,
        child_error: false,
        context: ContextUsage {
            writer: Default::default(),
            tokens: Some(48_000),
            limit: Some(200_000),
            percent: Some(24),
            step_breakdown: Some(TokenBreakdown {
                input: 40_000,
                output: 3_000,
                reasoning: 1_000,
                cache_read: 4_000,
                cache_write: 0,
            }),
            step_model: Some(ModelRef {
                provider: "anthropic".into(),
                id: "claude-sonnet-4".into(),
                variant: Some("high".into()),
            }),
            compacted_waiting: false,
            tokens_estimated: false,
            total_cost_nanos: 120_000_000,
            root_cost_nanos: 120_000_000,
            side_tokens: 0,
            side_cost_nanos: None,
            descendant_cost_nanos: 0,
            descendant_count: 0,
            estimated: None,
        },
        mcp: McpLoadState::Ready(vec![McpServer { name: "github".into(), title: None, status: McpStatus::Connected }]),
        todos: vec![TodoItem { content: "Check diff overlay".into(), status: TodoStatus::InProgress }],
        diff: DiffLoadState::Ready(vec![FileDiffItem {
            file: "src/lib.rs".into(),
            status: FileDiffStatus::Modified,
            additions: 2,
            deletions: 1,
            patch: "@@ -1,2 +1,3 @@\n line\n-old\n+new\n+added\n".into(),
            more: false,
        }]),
        magic_sidebar: MagicContextSidebarState::Ready(Box::new(SidebarSnapshot {
            usage_pct_tenths: 320,
            input_tokens: 64_000,
            context_limit: 200_000,
            execute_threshold_tenths: 750,
            execute_threshold_clamped: false,
            system_prompt_tokens: 4_000,
            docs_tokens: 2_000,
            compartment_tokens: 10_000,
            compartment_count: 2,
            fact_tokens: 1_000,
            memory_tokens: 5_000,
            memory_count: 8,
            memory_block_count: 1,
            profile_tokens: 2_000,
            conversation_tokens: 30_000,
            tool_call_tokens: 6_000,
            tool_definition_tokens: 4_000,
            pending_ops_count: 0,
            historian_running: false,
            session_note_count: 0,
            ready_smart_note_count: 0,
            compaction_enabled: Some(true),
            tail_hygiene: None,
            recomp_progress: None,
            dreamer_progress: None,
            last_dreamer_run_at: None,
            last_transform_error: None,
            project_binding_warning: None,
            fork_history_gap: false,
            ..SidebarSnapshot::default()
        })),
        magic_detail: crate::opencode_chat::panels::MagicContextDetailState::Idle,
    };
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), String::new());
    let now = Instant::now();
    let pal = dark_pal();

    // Auto-opens on wide area (>= 900px) when panel has content.
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    assert!(pane.panel_is_open(), "side panel should auto-open on wide window when content exists");
    assert!(pane.panel.toggle_chip_rect().is_none());

    // Closing rail via close button hides rail and reveals collapsed toggle chip.
    let close_r = pane.panel.close_rail_rect().expect("close rail hit rect");
    pane.pointer_press(close_r.cx(), close_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(close_r.cx(), close_r.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    assert!(!pane.panel_is_open());
    let chip_r = pane.panel.toggle_chip_rect().expect("collapsed context chip");

    // Clicking toggle chip re-opens rail.
    pane.pointer_press(chip_r.cx(), chip_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(chip_r.cx(), chip_r.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    assert!(pane.panel_is_open());

    // Holding a press and losing focus cancels without activating!
    let close_r2 = pane.panel.close_rail_rect().expect("close rail hit rect");
    pane.pointer_press(close_r2.cx(), close_r2.cy(), Button::Left, 1, Mods::default(), now);
    assert!(pane.lost_press());
    pane.pointer_release(close_r2.cx(), close_r2.cy(), Button::Left, Mods::default(), now);
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    assert!(pane.panel_is_open(), "cancelled press must not close panel");

    // Clicking Magic Context "Details" opens popup and sends Command::OpenMagicContextDetail.
    let mc_btn = pane.panel.magic_details_rect().expect("Magic Context Details button");
    pane.pointer_press(mc_btn.cx(), mc_btn.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(mc_btn.cx(), mc_btn.cy(), Button::Left, Mods::default(), now);
    assert!(pane.panel_overlay_open());
    assert_eq!(port.take_commands(), vec![Command::OpenMagicContextDetail]);

    // While modal overlay is open, typing must NOT go into composer behind it.
    pane.text("should not type", now);
    assert_eq!(pane.draft(), "");

    // Escape closes the Magic Context popup.
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(!pane.panel_overlay_open());

    // Clicking a changed file opens DiffOverlay and Escape closes it.
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    let files = pane.panel.tab_rect(crate::view::chat::Side::Files).unwrap();
    click(&mut pane, files, now);
    draw_frame(&mut pane, &pal, 1180., 720., 1., now);
    let file_r = pane.panel.file_hit_rect(0).expect("first changed file row");
    pane.pointer_press(file_r.cx(), file_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(file_r.cx(), file_r.cy(), Button::Left, Mods::default(), now);
    assert!(pane.panel_overlay_open());
    draw_frame(&mut pane, &pal, 1180.0, 720.0, 1.0, now);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert!(!pane.panel_overlay_open());
}

#[test]
fn handover_requires_send_after_an_attachment_or_paste_mark_changes() {
    use crate::opencode_chat::types::PromptText;
    use crate::opencode_chat_tab::ChatPane;
    let now = Instant::now();
    for picture in [true, false] {
        let port = FakePort::new();
        let approved = "continue".repeat(120);
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), approved.clone());
        pane.arm_handover();
        let mut status = ready_status();
        status.session = None;
        status.session_sync_pending = true;
        port.push_status(status.clone());
        pane.drain();
        assert!(!pane.stage_handover(now));
        if picture {
            pane.composer.put_back(&PromptText { pictures: vec![sample_picture()].into(), ..Default::default() });
        } else {
            pane.composer.clear_draft();
            pane.composer.paste_text(approved.clone(), None, false);
            assert_eq!(pane.composer.prompt().pastes.len(), 1);
        }
        assert_eq!(pane.draft(), approved);
        let edited = pane.composer.prompt();
        status.session_sync_pending = false;
        port.push_status(status);
        pane.drain();
        assert!(!pane.stage_handover(now));
        assert!(pane.attach().unsent.is_empty());
        assert!(port.take_commands().is_empty());
        assert_eq!(pane.composer.prompt(), edited);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert_eq!(pane.attach().unsent[0].text, edited);
    }
}

#[test]
fn handover_checkpoints_once_and_recovers_refusal() {
    use crate::opencode_chat_tab::ChatPane;
    for reject in [false, true] {
        let port = FakePort::new();
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/demo"), "Continue here".into());
        pane.arm_handover();
        let now = Instant::now();
        let mut status = ready_status();
        status.session = None;
        status.session_sync_pending = true;
        port.push_status(status.clone());
        pane.drain();
        assert!(!pane.stage_handover(now));
        status.session_sync_pending = false;
        port.push_status(status);
        pane.drain();
        assert!(pane.stage_handover(now));
        assert!(pane.switching_blocked());
        assert_eq!(pane.attach().unsent[0].text.full, "Continue here");
        assert!(port.take_commands().is_empty());
        pane.tag_staged_ops(7);
        port.set_reject_sends(reject);
        pane.dispatch_staged_ops(7);
        assert!(!pane.stage_handover(now));
        pane.dispatch_staged_ops(8);
        assert_eq!(port.take_commands().len(), usize::from(!reject));
        assert_eq!(pane.draft(), if reject { "Continue here" } else { "" });
    }
}
#[test]
fn switching_waits_for_send_and_take_back_confirmation() {
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/demo"), String::new());
    for state in [
        SendState::Sending,
        SendState::Uncertain,
        SendState::Cancelling,
        SendState::CancelUnconfirmed,
        SendState::Failed("offline".into()),
    ] {
        let mut status = ready_status();
        status.outgoing.push(Outgoing { id: "msg_1".into(), text: "keep".into(), state: state.clone() });
        port.push_status(status);
        pane.drain();
        assert_eq!(pane.switching_blocked(), !matches!(state, SendState::Failed(_)));
    }
}

#[test]
fn resend_blocks_switch_until_worker_acknowledges() {
    use crate::opencode_chat_tab::ChatPane;
    let now = Instant::now();
    let port = FakePort::new();
    let mut status = ready_status();
    status.outgoing =
        vec![Outgoing { id: "failed".into(), text: "send again".into(), state: SendState::Failed("refused".into()) }];
    port.push_status(status.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    draw_frame(&mut pane, &dark_pal(), 900., 640., 1., now);
    let rect = pane.outgoing_hit_rect(&OutgoingHit::Resend("failed".into())).unwrap();
    assert!(!pane.switching_blocked());
    click(&mut pane, rect, now);
    assert!(pane.switching_blocked());
    click(&mut pane, rect, now);
    assert_eq!(port.take_commands(), vec![Command::Resend { operation: 1, id: "failed".into() }]);
    port.push_status(status.clone());
    pane.drain();
    assert!(pane.switching_blocked());
    status.acknowledged_operation = 1;
    port.push_status(status);
    pane.drain();
    assert!(!pane.switching_blocked());
}

#[test]
fn current_request_error_and_retained_answer_have_separate_lines() {
    use crate::opencode_chat::types::{AskKey, AskKind};
    let port = FakePort::new();
    let mut st = ready_status();
    let permission = |id: &str| {
        Ask::Permission(PermissionAsk {
            key: AskKey { session: "ses_01".into(), id: id.into(), revision: 1 },
            subagent: None,
            action: "edit".into(),
            resources: vec!["src/main.rs".into()],
            save: vec![],
            message: None,
            native_scope: None,
            for_session: false,
            covers: Default::default(),
            incomplete: false,
        })
    };
    st.asks = vec![permission("old")];
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    pane.asks.reject_fields.values_mut().next().unwrap().field.set_text("unsent");
    Arc::make_mut(&mut st.request_lists).settled.insert(
        (AskKind::Permission, "ses_01".into(), "old".into()),
        crate::opencode_chat::types::RequestOutcome::Closed,
    );
    st.asks = vec![permission("new")];
    port.push_status(st.clone());
    pane.drain();
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 760., 1., now);
    let y = pane.layout.asks.y;
    st.notice = Some("OpenCode refused the new reply.".into());
    port.push_status(st);
    pane.drain();
    let lines = pane.notice_lines();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].0, "OpenCode refused the new reply.");
    assert!(lines[1].0.contains("Review unfinished work"));
    draw_frame(&mut pane, &dark_pal(), 900., 760., 1., now);
    assert_eq!(pane.layout.asks.y, y - super::NOTICE_LINE_H);
}

#[test]
fn chat_motion_scroll_wakes_are_consumed_without_a_redraw() {
    let mut pane = OpenCodePane::new(Box::new(FakePort::new()), PathBuf::from("/repo"), String::new());
    pane.status = ready_status();
    pane.set_blink(None);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(880, 640);
    let now = Instant::now();
    let id = ItemId { offset: 1, block: 0 };
    pane.model.upsert_item(id, assistant_item(&"Long answer.\n\n".repeat(25)));
    for ms in [0, 10] {
        if ms == 10 {
            assert!(pane.ui.wheel(200., 200., 180.));
        }
        pane.draw(
            &mut Painter::new(&mut bmp, &mut gfx, 1.),
            &dark_pal(),
            Rect::new(0., 0., 880., 640.),
            now + Duration::from_millis(ms),
            true,
            true,
        );
    }
    // The host stops painting on minimize but continues delivering timer ticks.
    let fade = pane.next_deadline().expect("end of hold");
    assert!(pane.tick(fade));
    let end = pane.next_deadline().expect("end of fade");
    assert!(end > fade);
    assert!(pane.tick(end));
    assert!(pane.next_deadline().is_none());
    assert!(!pane.tick(end));
}

mod history {
    use super::*;
    use crate::opencode_chat::{
        fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT},
        hub::Hub,
        session::Chat,
        types::Attach,
    };
    use crate::testing::Scratch;
    use serde_json::json;
    use std::sync::mpsc;

    fn open(hub: &Hub, folder: &Scratch, session: &str) -> OpenCodePane {
        open_retrying(hub, folder, session, Duration::from_millis(500))
    }

    /// [`open`] with `unit` as the chat's first wait before a failed read is tried again.
    fn open_retrying(hub: &Hub, folder: &Scratch, session: &str, unit: Duration) -> OpenCodePane {
        let attach = Attach { folder: folder.to_path_buf(), session: Some(session.into()), ..Default::default() };
        let chat = Chat::new(attach.clone()).with_read_retry_unit(unit);
        let port = hub.open(attach.clone(), Box::new(chat), || {});
        let mut pane = OpenCodePane::with_attach(port, attach, Default::default());
        assert!(!pane.is_welcome());
        pane.text("keep this draft", Instant::now());
        pane
    }

    fn check_blocked(pane: &mut OpenCodePane) {
        assert!(!pane.is_welcome());
        assert!(pane.status.session_sync_pending && !pane.status.loaded);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now());
        assert_eq!(pane.draft(), "keep this draft");
        assert!(pane.staged_sends.is_empty() && pane.pending_ops.is_empty());
    }

    fn wait_ready(pane: &mut OpenCodePane) {
        wait_ready_within(pane, TEST_TIMEOUT);
    }

    fn wait_ready_within(pane: &mut OpenCodePane, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            pane.drain();
            assert!(!pane.is_welcome());
            if pane.status.loaded {
                assert!(!pane.status.session_sync_pending);
                assert_eq!(pane.draft(), "keep this draft");
                return;
            }
            assert!(Instant::now() < deadline, "{:?}", pane.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn rejected_history_retries_then_offers_retry_without_losing_draft() {
        let dir = Scratch::created("history-retry");
        let server = FakeServer::start("retry", "2.5.1");
        let hub = server.history_hub(&dir, None);
        server.stub_history(&dir, "ses_retry");
        for status in [503, 200, 503] {
            server.on_next(
                "GET",
                "/api/session/ses_retry/message",
                ResponseAction::Json { status, body: json!({"data":[{}]}) },
            );
        }
        let mut pane = open(&hub, &dir, "ses_retry");
        let deadline = Instant::now() + TEST_TIMEOUT;
        while !pane.status.history_failed {
            pane.drain();
            check_blocked(&mut pane);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let now = Instant::now();
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(900, 700);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &dark_pal(), Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
        let retry = pane.composer.notice_action_rect(&mut p, super::super::composer::ACT_RETRY_HISTORY).unwrap();
        click(&mut pane, retry, now);
        wait_ready(&mut pane);
        assert_eq!(server.requests().iter().filter(|r| r.path.ends_with("/message")).count(), 4);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now());
        assert!(pane.draft().is_empty());
    }

    fn deleted_session(suffix: &str) {
        let dir = Scratch::created("history-deleted");
        let server = FakeServer::start("deleted", "2.5.1");
        let hub = server.history_hub(&dir, None);
        server.stub_history(&dir, "ses_deleted");
        let path = "/api/session/ses_deleted";
        let messages = format!("{path}/message");
        server.on_next(
            "GET",
            format!("{path}{suffix}"),
            ResponseAction::Json { status: 404, body: json!({"_tag":"NotFound","message":"gone"}) },
        );
        let attach = Attach {
            folder: dir.to_path_buf(),
            session: Some("ses_deleted".into()),
            unsent: vec![Unsent::new("msg_saved", "unconfirmed")],
            ..Default::default()
        };
        let port = hub.open(attach.clone(), Box::new(Chat::new(attach.clone())), || {});
        let mut pane = OpenCodePane::with_attach(port, attach.clone(), "keep this draft".into());
        let deadline = Instant::now() + TEST_TIMEOUT;
        while !pane.status.session_missing {
            pane.drain();
            assert!(Instant::now() < deadline, "{:?}", pane.status);
            std::thread::sleep(Duration::from_millis(10));
        }
        check_blocked(&mut pane);
        assert_eq!(pane.attach().unsent, attach.unsent);
        let bar = super::super::composer::state_infobar(&pane.status, false).unwrap();
        assert!(bar.message().contains("no longer exists on this server"));
        let reads = |requests: &[crate::opencode_chat::fake_server::RecordedRequest]| {
            requests.iter().filter(|r| r.path == path || r.path == messages).count()
        };
        assert!(server.wait_for_requests(TEST_TIMEOUT, |req| reads(req) == 2));
        assert!(!server.wait_for_requests(Duration::from_millis(2200), |req| reads(req) > 2));
        pane.drain();
        check_blocked(&mut pane);
        let now = Instant::now();
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(900, 700);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &dark_pal(), Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
        let review = pane.composer.notice_action_rect(&mut p, super::super::composer::ACT_REVIEW_WORK).unwrap();
        assert_eq!(click(&mut pane, review, now), Some(PaneEvent::ReviewWork));
        let retry = pane.composer.notice_action_rect(&mut p, super::super::composer::ACT_RETRY_HISTORY).unwrap();
        click(&mut pane, retry, now);
        wait_ready(&mut pane);
        for target in [path, messages.as_str()] {
            assert_eq!(server.requests().iter().filter(|r| r.path == target).count(), 2);
        }
    }

    #[test]
    fn deleted_metadata_keeps_work_until_retry() {
        deleted_session("");
    }

    #[test]
    fn deleted_messages_keep_work_until_retry() {
        deleted_session("/message");
    }

    /// A native tab whose session could not be opened says what went wrong in its own words, with
    /// Try again: not OpenCode's words for an unsupported version, nor a terminal button.
    #[test]
    fn a_native_tab_that_could_not_open_says_why_and_tries_again() {
        let dir = Scratch::created("native-failed");
        let port = FakePort::new();
        port.push_status(Status {
            link: LinkState::Unsupported { version: "native".into(), why: "The endpoint is gone.".into() },
            ..Status::default()
        });
        let mut pane = OpenCodePane::with_attach(
            Box::new(port.clone()),
            Attach { folder: dir.to_path_buf(), ..Default::default() },
            Default::default(),
        );
        pane.set_native();
        assert!(
            matches!(&pane.status.link, LinkState::Unsupported { version, why } if version == "native" && why == "The endpoint is gone."),
            "{:?}",
            pane.status.link
        );
        let bar = super::super::composer::state_infobar(&pane.status, true).unwrap();
        assert_eq!((bar.title(), bar.message()), ("Could not open the native agent", "The endpoint is gone"));
        let opencode = super::super::composer::state_infobar(&pane.status, false).unwrap();
        assert!(opencode.message().contains("OpenCode native is not supported"), "OpenCode's words stay its own");
        let now = Instant::now();
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(900, 700);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &dark_pal(), Rect::new(0.0, 0.0, 900.0, 700.0), now, false, true);
        let again = pane.composer.notice_action_rect(&mut p, super::super::composer::ACT_RETRY_HISTORY).unwrap();
        assert!(
            pane.composer.notice_action_rect(&mut p, super::super::composer::TEST_OPEN_TERMINAL_ID).is_none(),
            "no terminal button"
        );
        click(&mut pane, again, now);
        assert!(
            matches!(port.take_commands().as_slice(), [Command::RetryHistory]),
            "Try again asks for the opening again"
        );
    }

    #[test]
    fn planned_session_404_still_allows_creation() {
        let dir = Scratch::created("history-planned");
        let server = FakeServer::start("planned", "2.5.1");
        let hub = server.history_hub(&dir, None);
        server.on_next("GET", "/api/session/ses_planned", ResponseAction::Empty { status: 404 });
        let attach = Attach {
            folder: dir.to_path_buf(),
            planned_session: Some("ses_planned".into()),
            unsent: vec![Unsent::new("msg_saved", "unconfirmed")],
            ..Default::default()
        };
        let port = hub.open(attach.clone(), Box::new(Chat::new(attach.clone())), || {});
        let mut pane = OpenCodePane::with_attach(port, attach, "keep this draft".into());
        let deadline = Instant::now() + TEST_TIMEOUT;
        while !pane.status.loaded || pane.status.session_sync_pending {
            pane.drain();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!pane.status.session_missing && pane.status.session.is_none());
        assert_eq!(pane.status.outgoing[0].state, SendState::Uncertain);
    }

    fn restore(capacity: Option<usize>) {
        let dir = Scratch::created("history-restore");
        let server = FakeServer::start("restore", "2.5.1");
        let hub = server.history_hub(&dir, capacity);
        let (entered, started) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        server.on_next(
            "GET",
            "/api/session/ses_0/message",
            ResponseAction::Gate {
                entered,
                release: Arc::new(Mutex::new(gate)),
                inner: Box::new(ResponseAction::Json {
                    status: 200,
                    body: json!({"data":[{"id":"m1","type":"user","text":"saved"}]}),
                }),
            },
        );
        if capacity.is_some() {
            let active =
                (0..10).map(|i| (format!("live_{i}"), json!({"type":"running"}))).collect::<serde_json::Map<_, _>>();
            server.set_active_body(Some(json!({"data":active})));
        }
        let mut panes = Vec::new();
        for i in 0..10 {
            let session = format!("ses_{i}");
            server.stub_history(&dir, &session);
            if capacity.is_some() {
                for (parent, child) in
                    [(session.clone(), format!("child_{i}")), (format!("child_{i}"), format!("nested_{i}"))]
                {
                    server.stub_empty_session_reads(&child);
                    server.on_next("GET",format!("/api/session/{child}/permission"),ResponseAction::Json{status:200,body:json!({"data":[{"id":format!("per_{child}"),"sessionID":child,"action":"shell","resources":["echo ok"],"save":[]}]})});
                    server.on_next("GET",format!("/api/session/{child}/form"),ResponseAction::Json{status:200,body:json!({"data":[{"id":format!("frm_{child}"),"sessionID":child,"title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]}]})});
                    let mut rows = vec![json!({"id":child,"parentID":parent})];
                    if parent == session {
                        let live = format!("live_{i}");
                        let dead = format!("dead_{i}");
                        server.stub_empty_session_reads(&live);
                        server.stub_empty_session_reads(&dead);
                        rows.push(json!({"id":live,"parentID":parent}));
                        rows.push(json!({"id":dead,"parentID":parent,"time":{"busy":21}}));
                    }
                    server.on_next(
                        "GET",
                        format!("/api/session?parentID={parent}&limit=64"),
                        ResponseAction::Json { status: 200, body: json!({"data":rows}) },
                    );
                }
            }
            // A full queue refuses most reads, and each refusal doubles that read's wait (half a
            // second, then 1, 2 and 4). With those waits the recovery took 4 s of the 10 s limit,
            // and one more refusal of a read on a loaded machine costs another 4 s: a full run once
            // ran out (2026-12-17). Only the recovery is checked here, so the waits are made short
            // and the limit is left for a hang.
            let unit = if capacity.is_some() { Duration::from_millis(5) } else { Duration::from_millis(500) };
            panes.push(open_retrying(&hub, &dir, &session, unit));
            if i == 0 {
                started.recv_timeout(TEST_TIMEOUT).unwrap();
            }
        }
        // A single gated worker leaves room for fewer than two startup batches.
        // With the normal pool, the nine other sessions can finish independently.
        if capacity.is_none() {
            for pane in &mut panes[1..] {
                wait_ready(pane);
            }
        } else {
            let deadline = Instant::now() + TEST_TIMEOUT;
            for pane in &mut panes {
                while !matches!(pane.status.link, LinkState::Ready { .. }) {
                    pane.drain();
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
                check_blocked(pane);
            }
        }
        panes[0].drain();
        check_blocked(&mut panes[0]);
        release.send(()).unwrap();
        // The overflow case makes some 200 requests, one at a time, and a tab whose reads keep
        // meeting a full queue is ready only near the end. At 60 ms a request, as on a loaded
        // machine, that is over 12 s with nothing lost, so it has a limit of its own for a hang.
        let limit = if capacity.is_some() { TEST_TIMEOUT * 6 } else { TEST_TIMEOUT };
        for pane in &mut panes {
            wait_ready_within(pane, limit);
        }
        if capacity.is_some() {
            let deadline = Instant::now() + limit;
            for (i, pane) in panes.iter_mut().enumerate() {
                loop {
                    pane.drain();
                    if pane.status.panels.children.len() == 4
                        && pane.status.asks.len() == 4
                        && [format!("child_{i}"), format!("nested_{i}")].iter().all(|id| {
                            pane.status.request_lists.permissions.contains_key(id)
                                && pane.status.request_lists.forms.contains_key(id)
                        })
                    {
                        use crate::opencode_chat::panels::ChildState;
                        let state = |id: String| pane.status.panels.children.iter().find(|r| r.id == id).unwrap().state;
                        assert_eq!(state(format!("live_{i}")), ChildState::Running);
                        assert_eq!(state(format!("dead_{i}")), ChildState::Unknown);
                        break;
                    }
                    assert!(Instant::now() < deadline, "missing child discovery or requests for {i}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        assert!(!panes[0].model.items.is_empty());
        assert!(server.requests().iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn slow_history_blocks_only_its_own_restored_tab() {
        restore(None);
    }

    #[test]
    fn ten_tabs_recover_from_history_queue_overflow() {
        restore(Some(16));
    }
}

#[test]
fn temporary_controls_return_navigation_to_the_child_or_root_reader() {
    let now = Instant::now();
    for child in [true, false] {
        for control in ["find", "card", "answer", "picker"] {
            if child && control == "picker" {
                continue;
            }
            let port = FakePort::new();
            let mut pane = navigation_pane(&port, now);
            let mut st = ready_status();
            if child {
                st.panels.viewing = Some("ses_child".into());
            }
            if matches!(control, "card" | "answer") {
                st.asks.push(Ask::Permission(PermissionAsk {
                    key: crate::opencode_chat::types::AskKey {
                        session: "ses_01".into(),
                        id: "ask".into(),
                        revision: 1,
                    },
                    subagent: None,
                    action: "edit".into(),
                    resources: vec!["src/main.rs".into()],
                    save: vec![],
                    message: None,
                    native_scope: None,
                    for_session: false,
                    covers: Default::default(),
                    incomplete: false,
                }));
            }
            port.push_status(st.clone());
            pane.drain();
            draw_frame(&mut pane, &dark_pal(), 1100., 760., 1., now);
            if !child {
                let conv = pane.layout.conv;
                click(&mut pane, conv, now);
            }
            let armed = Instant::now() + Duration::from_secs(1);
            let key = |p: &mut OpenCodePane, k, mods| {
                p.key(Some(&k), mods, None, false, armed);
            };
            match control {
                "find" => {
                    key(
                        &mut pane,
                        KeyName::Char('f'),
                        Mods { ctrl: true, shift: !mdshared_ui::keys::MAC, ..Default::default() },
                    );
                    assert!(pane.find_focused());
                    key(&mut pane, KeyName::Escape, Mods::default());
                    assert!(pane.ui.find().is_none());
                }
                "picker" => {
                    let model = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
                    click(&mut pane, model, now);
                    assert!(pane.popup_open());
                    key(&mut pane, KeyName::Escape, Mods::default());
                    assert!(!pane.popup_open());
                }
                _ => {
                    key(&mut pane, KeyName::Tab, Mods::default());
                    assert!(pane.asks.has_focus());
                    if control == "answer" {
                        key(&mut pane, KeyName::Enter, Mods::default());
                        let commands = port.take_commands();
                        assert!(
                            matches!(commands.as_slice(), [Command::Permission { .. }]),
                            "{commands:?}, child={child}"
                        );
                        st.asks.clear();
                        port.push_status(st);
                        pane.drain();
                    } else {
                        key(&mut pane, KeyName::Tab, Mods { shift: true, ..Default::default() });
                    }
                    assert!(!pane.asks.has_focus());
                }
            }
            let bottom = pane.ui.offset();
            key(&mut pane, KeyName::PageUp, Mods::default());
            assert!(pane.ui.offset() < bottom && pane.ui.offset() > 0., "{control}, child={child}");
            key(&mut pane, KeyName::Home, Mods::default());
            assert_eq!(pane.ui.offset(), 0.);
        }
    }
}

#[test]
fn find_returns_to_the_root_draft_when_opened_from_the_composer() {
    let now = Instant::now();
    let mut pane = navigation_pane(&FakePort::new(), now);
    let bottom = pane.ui.offset();
    pane.key(
        Some(&KeyName::Char('f')),
        Mods { ctrl: true, shift: !mdshared_ui::keys::MAC, ..Default::default() },
        None,
        false,
        now,
    );
    assert!(pane.find_focused());
    for name in [KeyName::Escape, KeyName::Home] {
        pane.key(Some(&name), Mods::default(), None, false, now);
    }
    pane.text("!", now);
    assert_eq!(pane.draft(), "abc\ndef\n!ghi");
    assert_eq!(pane.ui.offset(), bottom);
}

#[test]
fn an_evicted_agent_card_cannot_open_its_replacement() {
    use crate::opencode_chat::panels::Child;
    let now = Instant::now();
    for repaint in [false, true] {
        let port = FakePort::new();
        let mut pane = navigation_pane(&port, now);
        let mut status = ready_status();
        Arc::make_mut(&mut status.panels.children).push(Child { id: "ses_old".into(), ..Default::default() });
        port.push_status(status.clone());
        pane.drain();
        let draw = |pane: &mut OpenCodePane| draw_frame(pane, &dark_pal(), 1100., 700., 1., now);
        draw(&mut pane);
        let agents = pane.panel.tab_rect(crate::view::chat::Side::Agents).unwrap();
        click(&mut pane, agents, now);
        draw(&mut pane);
        let r = pane.panel.child_rect().unwrap();
        pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
        Arc::make_mut(&mut status.panels.children)[0].id = "ses_new".into();
        port.push_status(status);
        pane.drain();
        if repaint {
            draw(&mut pane);
        }
        pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
        assert!(port.take_commands().is_empty());
        draw(&mut pane);
        click(&mut pane, r, now);
        assert_eq!(port.take_commands(), vec![Command::ViewChild(Some("ses_new".into()))]);
    }
}

#[test]
fn agents_panel_transfers_navigation_to_child_and_back_to_root() {
    use crate::opencode_chat::panels::Child;
    use crate::view::chat::Side;
    let now = Instant::now();
    let draw = |pane: &mut OpenCodePane| {
        draw_frame(pane, &dark_pal(), 1100., 700., 1., now);
    };
    let navigate = |pane: &mut OpenCodePane| {
        let bottom = pane.ui.offset();
        pane.key(Some(&KeyName::PageUp), Mods::default(), None, false, now);
        assert!(pane.ui.offset() > 0. && pane.ui.offset() < bottom, "PageUp in {:?}", pane.model.agent);
        pane.key(Some(&KeyName::Home), Mods::default(), None, false, now);
        assert_eq!(pane.ui.offset(), 0.);
    };
    for escape in [true, false] {
        let port = FakePort::new();
        let mut pane = navigation_pane(&port, now);
        let mut st = ready_status();
        Arc::make_mut(&mut st.panels.children).push(Child {
            id: "ses_child".into(),
            name: "general".into(),
            ..Default::default()
        });
        port.push_status(st.clone());
        pane.drain();
        draw(&mut pane);
        let agents = pane.panel.tab_rect(Side::Agents).unwrap();
        click(&mut pane, agents, now);
        draw(&mut pane);
        let conv = pane.layout.conv;
        click(&mut pane, conv, now);
        let child = pane.panel.child_rect().unwrap();
        pane.revert.open("m1".into(), "Turn".into(), false, now);
        assert!(pane.revert.is_open());
        click(&mut pane, child, now);
        assert!(!pane.revert.is_open(), "a child must not inherit the parent's Undo keys");
        assert_eq!(port.take_commands(), vec![Command::ViewChild(Some("ses_child".into()))]);
        let switch = |pane: &mut OpenCodePane, viewing: Option<String>| {
            let mut status = st.clone();
            status.panels.viewing = viewing;
            port.push(Update::Items {
                message_ids: Arc::new((1..=50).map(|i| (i, format!("m{i}"))).collect()),
                reset: true,
                upsert: (1..=50)
                    .map(|offset| (ItemId { offset, block: 0 }, prompt_item("A transcript message")))
                    .collect(),
                remove: vec![],
            });
            port.push_status(status);
            pane.drain();
            draw(pane);
        };
        switch(&mut pane, Some("ses_child".into()));
        navigate(&mut pane);
        if escape {
            pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
        } else {
            let back = pane.ui.test_back_rect().unwrap();
            click(&mut pane, back, now);
        }
        assert_eq!(port.take_commands(), vec![Command::ViewChild(None)]);
        switch(&mut pane, None);
        navigate(&mut pane);
    }
}

#[test]
fn agents_tab_opens_read_only_and_preserves_root_draft() {
    use crate::opencode_chat::panels::{Child, ChildState};
    use crate::view::chat::Side;
    let port = FakePort::new();
    let mut st = ready_status();
    Arc::make_mut(&mut st.panels.children).push(Child {
        id: "ses_child".into(),
        name: "general".into(),
        started: 1,
        state: ChildState::Running,
        ..Default::default()
    });
    port.push_status(st.clone());
    let mut root = sample_items();
    root.extend((1..30).map(|i| (ItemId { offset: 100 + i * 10, block: 0 }, assistant_item("A long conversation."))));
    let ids = Arc::new(
        root.iter().map(|(id, _)| (id.offset, format!("m{}", id.offset))).collect::<std::collections::BTreeMap<_, _>>(),
    );
    port.push(Update::Items { message_ids: ids.clone(), reset: true, upsert: root.clone(), remove: vec![] });
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "keep this".into());
    let now = Instant::now();
    for side in [Side::Shells, Side::Tasks, Side::Files, Side::Agents] {
        draw_frame(&mut pane, &dark_pal(), 1100., 700., 1.5, now);
        let r = pane.panel.tab_rect(side).unwrap();
        click(&mut pane, r, now);
    }
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1.5, now);
    assert!(pane.working_deadline.is_some());
    pane.wheel(400., 200., 0., 8000., now);
    let draw = |p: &mut OpenCodePane| {
        draw_frame(p, &dark_pal(), 1100., 700., 1.5, now);
    };
    draw(&mut pane);
    let group = pane.ui.test_activity_rect().unwrap();
    click(&mut pane, group, now);
    draw(&mut pane);
    let edit = pane.ui.test_edit_card_rect().unwrap();
    click(&mut pane, edit, now);
    draw(&mut pane);
    let height = pane.ui.test_content_height();
    let editor = pane.composer.layout.editor;
    click(&mut pane, editor, now);
    assert!(!pane.ui.focused);
    let r = pane.panel.child_rect().unwrap();
    click(&mut pane, r, now);
    assert_eq!(port.take_commands(), vec![Command::ViewChild(Some("ses_child".into()))]);
    st.panels.viewing = Some("ses_child".into());
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: vec![], remove: vec![] });
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1.5, now);
    pane.text("ignored", now);
    crate::opencode_chat_tab::ChatPane::attach_pictures(&mut pane, &[PathBuf::from("invalid.png")]);
    assert!(pane.composer.limit_notice().is_none());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "keep this");
    assert!(port.take_commands().is_empty());
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), vec![Command::ViewChild(None)]);

    st.panels.viewing = None;
    Arc::make_mut(&mut st.panels.children)[0].state = ChildState::Unknown;
    port.push(Update::Items { message_ids: ids, reset: true, upsert: root, remove: vec![] });
    port.push_status(st);
    pane.drain();
    draw(&mut pane);
    assert_eq!(pane.ui.offset(), 0.);
    assert!(pane.ui.test_edit_card_rect().is_some());
    assert_eq!(pane.ui.test_content_height(), height);
    assert!(!pane.ui.focused);
    assert!(pane.working_deadline.is_none());
}

#[test]
fn back_from_child_restores_root_message_after_prepend_and_resize() {
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let now = Instant::now();
    let mut pane = navigation_pane(&port, now);
    pane.wheel(300., 200., 0., 1000., now);
    let old = pane.anchor().unwrap();
    let mut st = ready_status();
    st.panels.viewing = Some("ses_child".into());
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: vec![], remove: vec![] });
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 750., 700., 1., now);
    assert_eq!(pane.anchor().unwrap().message, old.message);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), vec![Command::ViewChild(None)]);
    st.panels.viewing = None;
    port.push(Update::Items {
        message_ids: Arc::new((-10i64..=50).map(|i| ((i + 100) as u64, format!("m{i}"))).collect()),
        reset: true,
        upsert: (90..=150).map(|offset| (ItemId { offset, block: 0 }, prompt_item("A transcript message"))).collect(),
        remove: vec![],
    });
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 750., 700., 1., now);
    let restored = pane.anchor().unwrap();
    assert_eq!(restored.message, old.message);
    assert_eq!(restored.delta, old.delta);
}

#[test]
fn child_reader_disables_editor_menu_popup_ime_and_wheel() {
    let port = FakePort::new();
    let mut st = ready_status();
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    let now = Instant::now();
    let draw = |p: &mut OpenCodePane| {
        draw_frame(p, &dark_pal(), 1100., 700., 1., now);
    };
    draw(&mut pane);
    let r = pane.composer.layout.editor;
    let (x, y) = (r.x + 10., r.y + 10.);
    pane.menu_key(now);
    assert!(pane.composer.popup_open());
    st.panels.viewing = Some("ses_child".into());
    let items = (1..60).map(|offset| (ItemId { offset, block: 0 }, assistant_item("Text"))).collect();
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: vec![] });
    port.push_status(st);
    pane.drain();
    draw(&mut pane);
    assert!(!pane.composer.popup_open());
    assert!(!pane.composer.contains(x, y));
    assert!(pane.ime_caret().is_none());
    pane.menu_key(now);
    pane.key(Some(&KeyName::F(10)), Mods { shift: true, ..Default::default() }, None, false, now);
    assert!(!pane.composer.popup_open());
    pane.key(Some(&KeyName::Char('z')), Mods { ctrl: true, ..Default::default() }, None, false, now);
    pane.paste("blocked", None, now);
    assert!(!pane.paste_into_composer("blocked".into(), None, true));
    pane.preedit(Some(Preedit { text: "abc".into(), cursor: None }));
    assert!(!pane.has_preedit());
    assert_eq!(pane.draft(), "draft");
    let old = pane.ui.offset();
    assert!(pane.layout.conv.contains(x, y));
    pane.wheel(x, y, 0., 8000., now);
    draw(&mut pane);
    assert!(pane.ui.offset() < old);
}

#[test]
fn review_child_form_chip_opens_only_the_panel() {
    for scale in [1., 1.5] {
        let port = FakePort::new();
        let mut status = tall_form_status();
        status.panels.viewing = Some("child".into());
        let Ask::Form(form) = &mut status.asks[0] else { unreachable!() };
        form.fields.as_mut().unwrap().remove(0);
        form.fields.as_mut().unwrap()[0].required = false;
        port.push_status(status);
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        pane.set_reading(crate::view::Reading::Full);
        let now = Instant::now();
        draw_frame(&mut pane, &dark_pal(), 800., 700., scale, now);
        let now = now + Duration::from_secs(1);
        draw_frame(&mut pane, &dark_pal(), 800., 700., scale, now);
        let chip = pane.panel.toggle_chip_rect().unwrap();
        let card = pane.layout.asks;
        assert!(card.h > 0.);
        click(&mut pane, chip, now);
        assert!(!port.take_commands().iter().any(|cmd| matches!(cmd, Command::FormReply { .. })));
        draw_frame(&mut pane, &dark_pal(), 800., 700., scale, now);
        assert!(pane.panel_is_open());
        assert!(chip.bottom() <= card.y);
    }
}

#[test]
fn paste_card_is_one_edit_at_the_caret_and_survives_queue_and_take_back() {
    let port = FakePort::new();
    let mut status = ready_status();
    status.run = RunState::Running;
    port.push_status(status);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "📄ab".into());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let ctrl = Mods { ctrl: true, ..Default::default() };
    let paste = "one\r\ntwo\r\nthree\r\nfour";
    pane.key(Some(&KeyName::Left), Mods::default(), None, false, now);
    pane.paste(paste, None, now);
    let full = format!("📄a{paste}b");
    assert_eq!(pane.draft(), full);
    let ranges: Vec<_> = std::iter::once(5..5 + paste.len()).collect();
    assert_eq!(pane.composer.prompt().pastes, ranges);
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    assert_eq!(pane.draft(), "📄ab");
    pane.key(Some(&KeyName::Char('y')), ctrl, None, false, now);
    pane.key(Some(&KeyName::Backspace), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "📄ab");
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let remove = pane.composer.hit_rect(ToolbarHit::RemovePaste(5)).unwrap();
    click(&mut pane, remove, now);
    assert_eq!(pane.draft(), "📄ab");
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    let pic = sample_picture();
    pane.composer.put_back(&crate::opencode_chat::types::PromptText {
        pictures: vec![pic.clone()].into(),
        ..Default::default()
    });
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let Command::Send { id, text, .. } = port.take_commands().pop().unwrap() else { panic!() };
    assert_eq!(text.pictures.as_ref(), &[pic]);
    assert_eq!(text.full, full);
    assert_eq!(text.pastes, ranges);
    port.push(Update::PutBack { id, text: text.clone() });
    pane.drain();
    assert_eq!(pane.composer.prompt(), text);
    pane.key(Some(&KeyName::Char('a')), ctrl, None, false, now);
    assert!(matches!(pane.key(Some(&KeyName::Char('c')),ctrl,None,false,now),Some(PaneEvent::Copy(t)) if t==full));
    pane.text("replacement", now);
    assert_eq!(pane.draft(), "replacement");
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    assert_eq!(pane.composer.prompt(), text);
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let remove = pane.composer.hit_rect(ToolbarHit::RemovePicture(0)).unwrap();
    click(&mut pane, remove, now);
    assert!(pane.composer.prompt().pictures.is_empty());
    assert_eq!(pane.composer.prompt().pastes, ranges);
    assert_eq!(pane.draft(), full);
}

#[test]
fn paste_card_plain_lines_and_utf16_threshold() {
    for (prefix, body, card) in [
        (" /review ", "a\nb\nc\nd", false),
        ("! ", "a\nb\nc\nd", false),
        ("", "/review a\nb\nc\nd", false),
        ("", "a\nb\nc", false),
        ("", "a\nb\nc\nd", true),
        ("", &"😀".repeat(400), false),
        ("", &"😀".repeat(401), true),
    ] {
        let mut composer = super::composer::Composer::new(prefix.into());
        composer.paste_text(body.into(), None, false);
        assert_eq!(composer.text(), format!("{prefix}{body}"));
        assert_eq!(!composer.prompt().pastes.is_empty(), card);
    }
}

#[test]
fn paste_card_viewer_draws_before_the_first_send() {
    for scale in [1., 1.5] {
        let port = FakePort::new();
        port.push_status(Status { session: None, ..ready_status() });
        let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), String::new());
        let now = Instant::now();
        let body = "first\nsecond\nthird\nfourth";
        pane.paste(body, None, now);
        draw_frame(&mut pane, &dark_pal(), 900., 700., scale, now);
        assert!(pane.is_welcome());
        let card = pane.composer.hit_rect(ToolbarHit::OpenPaste(0)).unwrap();
        click(&mut pane, Rect::new(card.x, card.y, 24., 20.), now);
        draw_frame(&mut pane, &dark_pal(), 900., 700., scale, now);
        assert_eq!(pane.ui.test_paste_viewer_copy(), Some(body));
    }
}

#[test]
fn paste_card_undo_after_hidden_take_back_keeps_draft_and_history() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "Draft ".into());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    pane.paste("a\nb\nc\nd", None, now);
    let draft = pane.composer.prompt();
    pane.composer.hide();
    port.push(Update::PutBack { id: "1".into(), text: draft.clone() });
    pane.drain();
    let merged = pane.composer.prompt();
    assert_eq!(merged.full, format!("{}\n\n{}", draft.full, draft.full));
    assert_eq!(merged.pastes.len(), 2);
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    assert_eq!(pane.composer.prompt(), merged);
    let ctrl = Mods { ctrl: true, ..Default::default() };
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    assert_eq!(pane.composer.prompt(), draft);
    pane.key(Some(&KeyName::Char('z')), ctrl, None, false, now);
    assert_eq!(pane.draft(), "Draft ");
}

#[test]
fn paste_card_editing_prefix_after_restore_keeps_revealed_bytes_on_send() {
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    port.push_status(ready_status());
    let prefix = "Review 🌲 ";
    let body = "one\r\ntwo\u{1b}\r\nthree\u{7}\r\nfour";
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), prefix.into());
    let now = Instant::now();
    pane.paste(body, None, now);
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let link = pane.composer.hit_rect(ToolbarHit::Unpaste(prefix.len())).unwrap();
    click(&mut pane, link, now);
    let draft = crate::resume_tabs::round_trip_opencode_draft(ChatPane::draft(&pane).unwrap());
    assert!(draft.prompt.pastes.is_empty());
    assert_eq!(&draft[draft.shown[0].clone()], body);

    port.push_status(ready_status());
    let mut restored = OpenCodePane::with_attach(Box::new(port.clone()), pane.attach(), draft);
    draw_frame(&mut restored, &dark_pal(), 900., 700., 1., now);
    restored.key(Some(&KeyName::Home), Mods { ctrl: true, ..Default::default() }, None, false, now);
    restored.key(Some(&KeyName::Right), Mods::default(), None, false, now);
    restored.text("!", now);
    restored.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let Command::Send { text, .. } = port.take_commands().pop().unwrap() else { panic!() };
    assert_eq!(text.full, format!("R!eview 🌲 {body}"));
    assert!(text.pastes.is_empty());
}

#[test]
fn paste_card_reveal_and_send_preserves_original_bytes_and_other_cards() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    let body = "one\r\ntwo\u{1b}\r\nthree\u{7}\r\nfour";
    let other = "a\nb\nc\nd";
    pane.paste(body, None, now);
    pane.paste(other, None, now);
    assert_eq!(pane.composer.prompt().pastes.len(), 2);
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let link = pane.composer.hit_rect(ToolbarHit::Unpaste(0)).unwrap();
    let (x, y) = (link.cx(), link.cy());
    pane.pointer_move(x, y, now);
    pane.pointer_press(x, y, Button::Left, 1, Mods::default(), now);
    let result =
        crate::opencode_chat_tab::ChatPane::pointer_release(&mut pane, now, x, y, Button::Left, Mods::default());
    assert!(result.save, "revealing a card changes the saved draft even when its bytes stay the same");
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let Command::Send { text, .. } = port.take_commands().pop().unwrap() else { panic!() };
    assert_eq!(text.full, format!("{body}{other}"));
    assert_eq!(text.pastes.len(), 1);
    assert_eq!(&text[text.pastes[0].clone()], other);
}

#[test]
fn paste_card_in_conversation_copies_the_whole_message_and_opens_viewer() {
    let port = FakePort::new();
    port.push_status(ready_status());
    let full = "Review this: First line\nSecond line\nThird line\nFourth line and a\nb\nc\nd please.";
    let mut item = prompt_item(full);
    let ItemKind::Prompt { pastes, .. } = &mut item.kind else { unreachable!() };
    pastes.push(13..58);
    pastes.push(63..70);
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: vec![(ItemId { offset: 1, block: 0 }, item)],
        remove: vec![],
    });
    let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), String::new());
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 900., 700., 1., now);
    let (card, source, count) = pane.ui.test_paste().expect("rendered paste card");
    assert_eq!(count, 2);
    assert_eq!(source, full);
    click(&mut pane, card, now);
    assert!(pane.ui.viewer().is_some());
}

#[test]
fn a_chat_left_while_its_history_loads_does_not_mark_that_history_unread() {
    use crate::opencode_chat_tab::ChatPane;
    let items = |upsert: Vec<(ItemId, Item)>| Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert,
        remove: Vec::new(),
    };
    let port = FakePort::new();
    port.push_status(Status { loaded: false, ..ready_status() });
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), String::new());
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    ChatPane::shown_changed(&mut pane, false, 0);
    // The history comes in while another tab shows, without a reset.
    port.push(items(vec![
        (ItemId { offset: 1, block: 0 }, prompt_item("Old question")),
        (ItemId { offset: 2, block: 0 }, assistant_item("Old answer")),
    ]));
    port.push_status(ready_status());
    ChatPane::drain(&mut pane, Instant::now());
    ChatPane::shown_changed(&mut pane, true, 0);
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    assert_eq!(pane.ui.unread_label(), None);
    // Loaded and seen: what comes next while away is unread.
    ChatPane::shown_changed(&mut pane, false, 0);
    port.push(items(vec![(ItemId { offset: 3, block: 0 }, assistant_item("New answer"))]));
    ChatPane::drain(&mut pane, Instant::now());
    ChatPane::shown_changed(&mut pane, true, 0);
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    assert!(pane.ui.unread_label().is_some_and(|l| l.starts_with("Unread since ")));
}

#[test]
fn a_chat_read_afresh_drops_its_unread_line() {
    // Parts numbered again come as a reset (`reducer`): the line does not stay on another part.
    use crate::opencode_chat_tab::ChatPane;
    let port = FakePort::new();
    let item = |offset, block, text: &str| (ItemId { offset, block }, assistant_item(text));
    let items = |reset, upsert| Update::Items { message_ids: Default::default(), reset, upsert, remove: Vec::new() };
    port.push(items(true, vec![(ItemId { offset: 1, block: 0 }, prompt_item("Question"))]));
    port.push_status(ready_status());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/work/proj"), String::new());
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    ChatPane::shown_changed(&mut pane, false, 0);
    port.push(items(false, vec![item(2, 0, "I")]));
    ChatPane::drain(&mut pane, Instant::now());
    ChatPane::shown_changed(&mut pane, true, 0);
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    assert!(pane.ui.unread_label().is_some());
    port.push(items(
        true,
        vec![
            (ItemId { offset: 1, block: 0 }, prompt_item("Question")),
            item(2, 0, "I'll check the cache."),
            item(2, 64, "I"),
        ],
    ));
    ChatPane::drain(&mut pane, Instant::now());
    draw_frame(&mut pane, &dark_pal(), 900.0, 600.0, 1.0, Instant::now());
    assert_eq!(pane.ui.unread_label(), None);
}

#[test]
fn kept_files_do_not_count_as_restored() {
    use crate::opencode_chat::types::{RevertFile, RevertInfo};
    let mut st = ready_status();
    st.revert = Some(RevertInfo {
        message_id: "p".into(),
        part_id: None,
        snapshot: None,
        hidden_messages: 1,
        files: vec![RevertFile { file: "kept".into(), status: "kept".into(), additions: 0, deletions: 0 }],
    });
    let bar = super::composer::state_infobar(&st, true).unwrap();
    assert!(bar.message().contains("1 file left as it is"), "{}", bar.message());
    assert!(!bar.message().contains("restored"));
}

#[test]
fn waiting_reports_leave_limit_and_goal_actions_available() {
    let mut st = ready_status();
    st.native_reports = Some((2, "Waiting for your next message"));
    st.native_goal = Some(crate::native_chat::goal::Line {
        title: "Goal".into(),
        detail: "Check work".into(),
        active: false,
        checking: false,
        exhausted: false,
    });
    let check = |st: &Status, expected: &[&str]| {
        let bar = super::composer::state_infobar(st, true).unwrap();
        assert_eq!(bar.actions().iter().map(|a| a.label.as_str()).collect::<Vec<_>>(), expected);
    };
    check(&st, &["Resume", "Edit goal…", "Clear goal"]);
    st.native_limit = Some(crate::native_chat::limit::Line { time: Some("12:00".into()), armed: false });
    check(&st, &["Continue at 12:00", "Try again"]);
    st.native_limit.as_mut().unwrap().armed = true;
    check(&st, &["Cancel"]);
    st.native_limit = None;
    st.native_goal = None;
    assert!(super::composer::state_infobar(&st, true).unwrap().message().contains("2 reports waiting"));
}

#[test]
fn native_child_stop_is_bound_to_the_painted_run() {
    use crate::opencode_chat::panels::{Child, ChildState};
    use crate::view::chat::Side;
    let port = FakePort::new();
    let mut st = ready_status();
    st.panels.children = Arc::new(vec![Child {
        id: "child".into(),
        // A project may define a regular Task in .claude/agents/workflow.md.
        name: "workflow".into(),
        state: ChildState::Running,
        started: 1,
        ..Default::default()
    }]);
    port.push_status(st.clone());
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "root".into());
    pane.set_native();
    pane.drain();
    let now = Instant::now();
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    let agents = pane.panel.tab_rect(Side::Agents).unwrap();
    click(&mut pane, agents, now);
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    let stop = pane.panel.stop_child_rect().expect("a running subagent has a Stop button");
    click(&mut pane, stop, now);
    assert_eq!(port.take_commands(), vec![Command::StopChild("child".into())]);
    Arc::make_mut(&mut st.panels.children)[0].started = 2;
    port.push_status(st.clone());
    pane.drain();
    click(&mut pane, stop, now);
    assert!(port.take_commands().is_empty(), "an old button must not stop a resumed task");
    st.panels.viewing = Some("child".into());
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    assert!(pane.child_box.rect.w > 0., "the Task can receive messages too");
    // A workflow can publish a child before its step has supplied a transcript ID.
    assert!(st.panels.flows.is_empty());
    Arc::make_mut(&mut st.panels.children)[0].workflow_managed = true;
    port.push_status(st.clone());
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    assert!(pane.panel.stop_child_rect().is_none());
    assert_eq!(pane.child_box.rect.w, 0.);
    Arc::make_mut(&mut st.panels.children)[0].workflow_managed = false;
    Arc::make_mut(&mut st.panels.children)[0].state = ChildState::Stopped;
    port.push_status(st);
    pane.drain();
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    assert!(pane.panel.stop_child_rect().is_none());
}

#[test]
fn native_child_message_keeps_refused_drafts_separate_from_parent_and_siblings() {
    use crate::opencode_chat::panels::{Child, ChildState};
    let port = FakePort::new();
    let mut st = ready_status();
    st.panels.children = Arc::new(
        ["one", "two"]
            .into_iter()
            .map(|id| Child { id: id.into(), name: "general".into(), state: ChildState::Running, ..Default::default() })
            .collect(),
    );
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "root".into());
    pane.set_native();
    let now = Instant::now();
    let open = |pane: &mut OpenCodePane, st: &Status, id: &str| {
        let mut st = st.clone();
        st.panels.viewing = Some(id.into());
        port.push_status(st);
        pane.drain();
        draw_frame(pane, &dark_pal(), 1100., 700., 1., now);
        let rect = pane.child_box.rect;
        assert!(rect.w > 0.);
        click(pane, rect, now);
    };
    let send = |p: &mut OpenCodePane| {
        p.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    };
    open(&mut pane, &st, "one");
    pane.text("first", now);
    draw_frame(&mut pane, &dark_pal(), 1100., 700., 1., now);
    let field = pane.child_box.rect;
    let word = Rect::new(field.x + 5., field.y, 2., field.h);
    click(&mut pane, word, now + Duration::from_millis(10));
    click(&mut pane, word, now + Duration::from_millis(20));
    assert_eq!(pane.child_box.field.selected_text(), "first");
    port.set_reject_sends(true);
    send(&mut pane);
    port.set_reject_sends(false);
    assert_eq!(pane.child_box.field.text(), "first");
    open(&mut pane, &st, "two");
    assert!(pane.child_box.field.is_empty());
    pane.paste("/clear", None, now);
    send(&mut pane);
    send(&mut pane);
    assert_eq!(port.take_commands(), vec![Command::MessageChild { id: "two".into(), text: "/clear".into() }]);
    let (mut pending, _) = permission_under_overlay(true);
    pending.drain();
    st.asks = pending.status.asks.clone();
    assert!(!st.asks.is_empty());
    open(&mut pane, &st, "one");
    send(&mut pane);
    assert!(port.take_commands().is_empty(), "a message must never answer a permission");
    assert_eq!(pane.child_box.field.text(), "first");
    st.asks.clear();
    st.native_switch_waiting = true;
    open(&mut pane, &st, "one");
    send(&mut pane);
    assert!(port.take_commands().is_empty());
    st.native_switch_waiting = false;
    Arc::make_mut(&mut st.panels.children)[0].state = ChildState::Finished;
    open(&mut pane, &st, "one");
    send(&mut pane);
    assert!(port.take_commands().is_empty());
    assert_eq!(pane.child_box.field.text(), "first");
    assert_eq!(pane.draft(), "root");
}

#[test]
fn native_plan_editor_keeps_conflicts_and_sends_the_reviewed_revision() {
    use super::NativeMode;
    use claude_switch_agent::plan::Plan;
    let port = FakePort::new();
    let mut st = ready_status();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    pane.set_native();
    let now = Instant::now();
    let draw = |pane: &mut OpenCodePane| {
        draw_frame(pane, &dark_pal(), 1050., 720., 1., now);
    };
    let button = |pane: &mut OpenCodePane, name: &str| {
        draw(pane);
        let rect = pane.plan.button(name, &pane.status).unwrap_or_else(|| panic!("missing {name}"));
        click(pane, rect, now)
    };
    let mut update = |pane: &mut OpenCodePane, revision, text: &str, saved| {
        st.native_plan = Some(Plan { revision, text: text.to_owned(), saved });
        port.push_status(st.clone());
        pane.drain();
        draw(pane);
    };
    update(&mut pane, 1, "Plan A", true);
    let field = pane.plan.editor_rect();
    click(&mut pane, field, now);
    pane.paste("\nMy edit", None, now);
    let draft = pane.plan.field().text().to_owned();
    assert!(draft.contains("My edit"));
    assert_eq!(pane.draft(), "draft");
    button(&mut pane, "Save plan");
    assert_eq!(port.take_commands(), vec![Command::SavePlan { revision: 1, text: draft.clone() }]);
    update(&mut pane, 2, "Agent edit", true);
    assert_eq!(pane.plan.field().text(), draft);
    assert!(pane.plan.button("Accept plan", &pane.status).is_none());
    button(&mut pane, "View latest and keep draft");
    assert_eq!(pane.plan.field().text(), "Agent edit");
    let field = pane.plan.editor_rect();
    click(&mut pane, field, now);
    pane.text("This comparison is read only", now);
    assert_eq!(pane.plan.field().text(), "Agent edit");
    update(&mut pane, 3, "Another agent edit", true);
    button(&mut pane, "Restore my draft");
    assert_eq!(pane.plan.field().text(), draft);
    button(&mut pane, "Save plan");
    assert_eq!(port.take_commands(), vec![Command::SavePlan { revision: 3, text: draft.clone() }]);
    update(&mut pane, 4, &draft, false);
    assert!(pane.plan.button("Accept plan", &pane.status).is_none());
    update(&mut pane, 4, &draft, true);
    button(&mut pane, "Request changes");
    draw(&mut pane);
    pane.text("Add tests", now);
    port.set_reject_sends(true);
    button(&mut pane, "Send feedback");
    assert_eq!(pane.plan.field().text(), "Add tests");
    port.set_reject_sends(false);
    button(&mut pane, "Send feedback");
    assert_eq!(port.take_commands(), vec![Command::RejectPlan { revision: 4, reason: "Add tests".to_owned() }]);
    button(&mut pane, "Accept plan");
    draw(&mut pane);
    let old = pane.plan.button("Start · Ask", &pane.status).unwrap();
    pane.pointer_press(old.cx(), old.cy(), Button::Left, 1, Mods::default(), now);
    update(&mut pane, 5, "New plan", true);
    let release = pane.pointer_release(old.cx(), old.cy(), Button::Left, Mods::default(), now);
    assert!(!matches!(release, Some(PaneEvent::AcceptPlan { .. })));
    button(&mut pane, "Accept plan");
    assert_eq!(
        button(&mut pane, "Start · Edits"),
        Some(PaneEvent::AcceptPlan { revision: 5, mode: NativeMode::Edits })
    );
}

#[test]
fn native_plan_editor_refreshes_masked_text_without_dropping_edits() {
    let mut st = ready_status();
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "".into());
    pane.set_native();
    let plan = claude_switch_agent::plan::Plan { revision: 1, text: "Old text".into(), saved: true };
    st.native_plan = Some(plan);
    port.push_status(st.clone());
    pane.drain();
    st.native_plan.as_mut().unwrap().text = "Masked text".into();
    port.push_status(st.clone());
    pane.drain();
    assert_eq!(pane.plan.field().text(), "Masked text");
    pane.plan.field_mut().set_text("Edited test-private-marker");
    port.push_status(st);
    pane.drain();
    assert_eq!(pane.plan.field().text(), "Edited [masked]");
    assert!(!pane.plan.field().can_undo());
}

fn editor_update(pane: &mut OpenCodePane, port: &FakePort, revision: u64, text: &str) {
    let mut st = ready_status();
    st.native_plan = Some(claude_switch_agent::plan::Plan { revision, text: text.into(), saved: true });
    port.push_status(st);
    pane.drain();
    draw_frame(pane, &dark_pal(), 1050., 720., 1., Instant::now());
}

#[test]
fn native_plan_editor_preserves_focus_undo_and_edits_during_save() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    pane.set_native();
    let now = Instant::now();
    let text = "a long plan\n".repeat(100);
    editor_update(&mut pane, &port, 1, &text);
    let field = pane.plan.editor_rect();
    click(&mut pane, field, now);
    pane.plan.field_mut().set_caret(text.len());
    pane.text("edit", now);
    let save = |pane: &mut OpenCodePane| {
        draw_frame(pane, &dark_pal(), 1050., 720., 1., now);
        let r = pane.plan.button("Save plan", &pane.status).unwrap();
        click(pane, r, now);
    };
    save(&mut pane);
    let visible = |pane: &mut OpenCodePane| {
        let area = mdshared_ui::textarea::Area::new(pane.plan.editor_rect(), Face::Ui, 14., 1.);
        pane.plan.field_mut().visible_range(&mut Gfx::new(), area)
    };
    let scrolled = visible(&mut pane);
    assert!(scrolled.start > 0);
    let caret = pane.plan.field().caret();
    let saved = pane.plan.field().text().to_owned();
    editor_update(&mut pane, &port, 2, &saved);
    assert!(pane.plan.focused && pane.plan.field().can_undo());
    assert_eq!(pane.plan.field().caret(), caret);
    assert_eq!(visible(&mut pane), scrolled);
    pane.text(" more", now);
    save(&mut pane);
    let saved = pane.plan.field().text().to_owned();
    pane.text(" later", now);
    editor_update(&mut pane, &port, 3, &saved);
    assert_eq!(pane.plan.field().text(), format!("{saved} later"));
    assert!(pane.plan.button("Save plan", &pane.status).is_some());
    assert_eq!(pane.draft(), "draft");
}

#[test]
fn native_plan_editor_keys_and_all_allowed_start_buttons() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    pane.set_native();
    pane.composer.native_prefs.all_tools = true;
    let now = Instant::now();
    editor_update(&mut pane, &port, 1, "Plan");
    let press = |p: &mut OpenCodePane, name| p.key(Some(&name), Mods::default(), None, false, now);
    press(&mut pane, KeyName::F(7));
    assert!(pane.plan.focused);
    editor_update(&mut pane, &port, 2, "Changed");
    assert!(pane.plan.focused);
    pane.text("x", now);
    let saved = pane.plan.field().text().to_owned();
    pane.key(Some(&KeyName::Char('s')), Mods { ctrl: true, ..Default::default() }, None, false, now);
    assert_eq!(port.take_commands(), vec![Command::SavePlan { revision: 2, text: saved.clone() }]);
    editor_update(&mut pane, &port, 3, &saved);
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Enter);
    pane.text("More detail", now);
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Enter);
    assert_eq!(port.take_commands(), vec![Command::RejectPlan { revision: 3, reason: "More detail".into() }]);
    press(&mut pane, KeyName::F(7));
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Tab);
    assert_eq!(press(&mut pane, KeyName::Enter), Some(PaneEvent::Redraw));
    draw_frame(&mut pane, &dark_pal(), 1050., 720., 1., now);
    for label in ["Start · Ask · all allowed", "Start · Edits · all allowed"] {
        assert!(pane.plan.button(label, &pane.status).is_some());
    }
    press(&mut pane, KeyName::Tab);
    assert_eq!(pane.key(Some(&KeyName::Enter), Mods::default(), None, true, now), Some(PaneEvent::Redraw));
    assert_eq!(
        press(&mut pane, KeyName::Enter),
        Some(PaneEvent::AcceptPlan { revision: 3, mode: super::NativeMode::Ask })
    );
    assert_eq!(pane.draft(), "draft");
}

#[test]
fn native_plan_editor_blank_document_has_an_edit_menu() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    pane.set_native();
    editor_update(&mut pane, &port, 0, "");
    let field = pane.plan.editor_rect();
    pane.pointer_press(field.cx(), field.cy(), Button::Right, 1, Mods::default(), Instant::now());
    assert!(pane.plan.field().menu_open());
}

#[test]
fn native_plan_editor_reopens_feedback_only_after_reviewing_the_changed_plan() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    pane.set_native();
    let now = Instant::now();
    editor_update(&mut pane, &port, 1, "First");
    let request = |p: &mut OpenCodePane| {
        let r = p.plan.button("Request changes", &p.status).unwrap();
        click(p, r, now);
    };
    request(&mut pane);
    pane.text("Please add tests", now);
    let press = |p: &mut OpenCodePane, name| p.key(Some(&name), Mods::default(), None, false, now);
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Tab);
    editor_update(&mut pane, &port, 2, "Revised");
    assert!(pane.plan.focused);
    assert_eq!(pane.plan.field().text(), "Revised");
    assert!(pane.plan.button("Send feedback", &pane.status).is_none());
    assert!(port.take_commands().is_empty());
    request(&mut pane);
    assert_eq!(pane.plan.field().text(), "Please add tests");
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Tab);
    press(&mut pane, KeyName::Enter);
    assert_eq!(port.take_commands(), vec![Command::RejectPlan { revision: 2, reason: "Please add tests".into() }]);
    assert_eq!(pane.draft(), "draft");
}

#[test]
fn native_plan_start_clears_feedback_left_by_back() {
    let port = FakePort::new();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), "draft".into());
    pane.set_native();
    editor_update(&mut pane, &port, 1, "Reviewed");
    let now = Instant::now();
    let button = |p: &mut OpenCodePane, label| {
        draw_frame(p, &dark_pal(), 1050., 720., 1., now);
        let r = p.plan.button(label, &p.status).unwrap();
        click(p, r, now)
    };
    button(&mut pane, "Request changes");
    pane.text("Add tests", now);
    button(&mut pane, "Back");
    assert!(pane.plan.has_draft());
    button(&mut pane, "Accept plan");
    assert!(pane.plan.has_draft(), "acceptance can still be cancelled");
    assert_eq!(
        button(&mut pane, "Start · Ask"),
        Some(PaneEvent::AcceptPlan { revision: 1, mode: super::NativeMode::Ask })
    );
    assert!(!pane.plan.has_draft(), "a hidden note must not block handover");
    assert_eq!(pane.draft(), "draft");
    assert!(port.take_commands().is_empty());
}
