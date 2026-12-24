use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use super::*;
use crate::dialogs::{self, Dialog, Pending};
use crate::opencode_chat::types::{Attach, Unsent};
use crate::source::Source;
use crate::state::MenuKind;
use crate::winfile::WindowFile;

#[derive(Default)]
struct SpyLog {
    connecting: bool,
    draws: usize,
    keys: Vec<Option<KeyName>>,
    pastes: Vec<String>,
    commits: Vec<String>,
    presses: Vec<(f32, f32, Button, u32)>,
    moves: Vec<(f32, f32)>,
    releases: Vec<(f32, f32, Button)>,
    leaves: usize,
    wheels: Vec<(f32, f32)>,
    focuses: Vec<bool>,
    press_losts: usize,
    context_menu_keys: usize,
    ticks: usize,
    drains: usize,
    shown: Vec<bool>,
}

struct SpyPane {
    attach: Attach,
    draft: String,
    title: Option<String>,
    running: bool,
    deadline: Option<Instant>,
    next_drain: Drained,
    next_actions: Vec<HostAction>,
    log: Rc<RefCell<SpyLog>>,
}

impl SpyPane {
    fn new(attach: Attach, draft: Option<DraftText>, log: Rc<RefCell<SpyLog>>) -> Self {
        Self {
            attach,
            draft: draft.unwrap_or_default().prompt.full,
            title: None,
            running: false,
            deadline: None,
            next_drain: Drained::default(),
            next_actions: Vec::new(),
            log,
        }
    }
}

impl ChatPane for SpyPane {
    fn attached(&self) -> bool {
        !self.log.borrow().connecting
    }
    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, _ctx: DrawCtx) -> bool {
        self.log.borrow_mut().draws += 1;
        p.fill(area, pal.page);
        false
    }

    fn key(&mut self, _now: Instant, key: &KeyPress) -> InputOutcome {
        self.log.borrow_mut().keys.push(key.name.clone());
        let actions = std::mem::take(&mut self.next_actions);
        InputOutcome { handled: true, redraw: true, save: false, checkpoint_send: false, actions }
    }

    fn text(&mut self, _now: Instant, text: &str) -> InputOutcome {
        self.log.borrow_mut().commits.push(text.to_owned());
        self.draft.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, ..InputOutcome::default() }
    }

    fn paste(&mut self, _now: Instant, text: &str, _html: Option<&str>) -> InputOutcome {
        self.log.borrow_mut().pastes.push(text.to_owned());
        self.draft.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, checkpoint_send: false, actions: Vec::new() }
    }

    fn pointer_press(
        &mut self,
        _now: Instant,
        x: f32,
        y: f32,
        button: Button,
        clicks: u32,
        _mods: Mods,
    ) -> InputOutcome {
        self.log.borrow_mut().presses.push((x, y, button, clicks));
        InputOutcome::handled(true)
    }

    fn pointer_move(&mut self, _now: Instant, x: f32, y: f32, _mods: Mods) -> InputOutcome {
        self.log.borrow_mut().moves.push((x, y));
        InputOutcome::handled(false)
    }

    fn pointer_release(&mut self, _now: Instant, x: f32, y: f32, button: Button, _mods: Mods) -> InputOutcome {
        self.log.borrow_mut().releases.push((x, y, button));
        InputOutcome::handled(true)
    }

    fn pointer_leave(&mut self) -> bool {
        self.log.borrow_mut().leaves += 1;
        false
    }

    fn wheel(&mut self, _now: Instant, _x: f32, _y: f32, dx: f32, dy: f32, _precise: bool) -> bool {
        self.log.borrow_mut().wheels.push((dx, dy));
        true
    }

    fn focus(&mut self, _now: Instant, focused: bool) -> bool {
        self.log.borrow_mut().focuses.push(focused);
        true
    }

    fn press_lost(&mut self) {
        self.log.borrow_mut().press_losts += 1;
    }

    fn shown_changed(&mut self, shown: bool, _now: i64) {
        self.log.borrow_mut().shown.push(shown);
    }

    fn context_menu_key(&mut self, _now: Instant) -> bool {
        self.log.borrow_mut().context_menu_keys += 1;
        true
    }

    fn tick(&mut self, _now: Instant) -> InputOutcome {
        self.log.borrow_mut().ticks += 1;
        self.deadline = None;
        InputOutcome::handled(true)
    }

    fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    fn drain(&mut self, _now: Instant) -> Drained {
        self.log.borrow_mut().drains += 1;
        std::mem::take(&mut self.next_drain)
    }

    fn cursor(&self, _x: f32, _y: f32) -> Cursor {
        Cursor::Text
    }

    fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn draft(&self) -> Option<DraftText> {
        (!self.draft.is_empty()).then(|| self.draft.clone().into())
    }

    fn attach(&self) -> Attach {
        self.attach.clone()
    }

    fn running(&self) -> bool {
        self.running
    }
}

fn demo() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(true), WindowFile::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st
}

fn make_chat_tab(
    st: &mut AppState,
    folder: PathBuf,
    session: Option<&str>,
    title: Option<&str>,
    running: bool,
    unsent: Vec<Unsent>,
) -> (u64, Rc<RefCell<SpyLog>>) {
    let log = Rc::new(RefCell::new(SpyLog::default()));
    let log_for_factory = Rc::clone(&log);
    let title = title.map(str::to_owned);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        let mut pane = SpyPane::new(attach, draft, Rc::clone(&log_for_factory));
        pane.title = title.clone();
        pane.running = running;
        Box::new(pane)
    }));
    let id = st
        .open_opencode_chat_tab(
            Attach { folder, session: session.map(str::to_owned), planned_session: None, project: None, unsent },
            None,
        )
        .unwrap();
    st.opencode_pane_factory = None;
    (id, log)
}

#[test]
fn opencode_paste_reports_clipboard_contention() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    make_chat_tab(&mut st, folder, None, None, false, vec![]);
    let busy = crate::view::chat::CLIPBOARD_BUSY;
    assert!(st.opencode_chat_paste_from(Instant::now(), || Err(busy)));
    assert!(st.toasts.find(|t| t == busy).is_some());
}

#[test]
fn main_menu_opens_the_folder_picker_in_both_modes() {
    for chat in [false, true] {
        let mut st = demo();
        st.config.opencode_chat = chat;
        st.main_menu(Rect::default());
        let (MenuKind::Main, menu) = st.menu.take().unwrap() else { panic!("main menu") };
        let item = menu.items.iter().find(|item| item.label == "New OpenCode tab…").unwrap();
        let folder = st.sessions[0].cwd.clone();
        let now = Instant::now();
        st.command(now, item.id, None);
        dialogs::text_input(&mut st, &folder.to_string_lossy());
        dialogs::click(&mut st, now, dialogs::OK, 0.0);
        let tab = st.tabs.shown().unwrap();
        assert_eq!(tab.opencode.as_ref(), Some(&folder));
        assert_eq!(tab.is_opencode_chat(), chat);
    }
}

#[test]
fn terminal_menu_palette_and_picker_focus_exact_chats_and_leave_their_state_alone() {
    use crate::opencode_tab::Start;
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let now = Instant::now();
    let unsent = vec![Unsent::new("msg_wait", "only in source")];
    let source = st
        .open_opencode_chat_tab(
            Attach {
                folder: folder.clone(),
                session: Some("ses_a".into()),
                unsent: unsent.clone(),
                ..Default::default()
            },
            Some("draft".into()),
        )
        .unwrap();
    let terminal = st.open_opencode_tab(&folder, Start::Session("ses_A".into())).unwrap();
    st.tab_menu(terminal, Rect::default());
    let (_, menu) = st.menu.take().unwrap();
    assert_eq!(menu.items[0].label, "Switch to chat");
    let item = menu.items.iter().find(|item| item.label == "Open in Switch's chat").unwrap();
    st.tab_menu_chosen(now, terminal, item.id);
    let opened = st.tabs.active.unwrap();
    assert_ne!(opened, source);
    assert!(st.tabs.shown().unwrap().opencode_chat_session().is_none(), "launch id needs confirmation");
    st.show_tab(terminal);
    st.open_palette();
    let palette = st.palette.take().unwrap();
    assert_eq!(palette.label_of(crate::actions::OPEN_OPENCODE_CHAT), Some("Open in Switch's chat"));
    st.command(now, crate::actions::OPEN_OPENCODE_CHAT, None);
    assert_ne!(st.tabs.active, Some(opened));
    assert!(st.tabs.shown().unwrap().opencode_chat_session().is_none());
    st.apply_opencode_actions(
        opened,
        now,
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
            id: "ses_a".into(),
            project: None,
        }))],
    );
    assert_eq!(st.tabs.active, Some(source));
    assert_eq!(st.tabs.list.len(), 4);
    st.apply_opencode_actions(source, now, vec![HostAction::OpenSession(None)]);
    let fresh = st.tabs.shown().unwrap().opencode_chat.as_ref().unwrap().attach();
    assert!(fresh.session.is_none() && fresh.unsent.is_empty());
    assert_eq!(fresh.folder, folder);
    let planned = fresh.planned_session.unwrap();
    let blank = st.tabs.active;
    st.apply_opencode_actions(
        source,
        now,
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget { id: planned, project: None }))],
    );
    assert_eq!(st.tabs.active, blank);
    assert_eq!(st.tabs.list.len(), 5);
    let original = st.tabs.get(source).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(original.draft().as_deref(), Some("draft"));
    assert_eq!(original.attach().unsent, unsent);

    let unknown = st.open_opencode_tab(&folder, Start::Fresh).unwrap();
    st.tab_menu(unknown, Rect::default());
    let (_, menu) = st.menu.take().unwrap();
    let browse = menu.items.iter().find(|item| item.label == "Browse sessions in Switch's chat…").unwrap();
    st.tab_menu_chosen(now, unknown, browse.id);
    let tab = st.tabs.shown().unwrap();
    assert!(tab.is_opencode_chat() && tab.opencode_chat_session().is_none());
}

#[test]
fn new_opencode_tab_follows_setting_and_handover_follows_setting() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Setting off: opens legacy terminal OpenCode tab.
    st.config.opencode_chat = false;
    st.command(Instant::now(), crate::actions::NEW_OPENCODE, None);
    dialogs::text_input(&mut st, &folder.to_string_lossy());
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    let legacy = st.tabs.shown().expect("legacy tab opened");
    assert!(!legacy.is_opencode_chat());
    assert_eq!(legacy.opencode.as_deref(), Some(folder.as_path()));

    // Setting on: opens native OpenCode chat tab with empty terminal and OpenCode metadata.
    st.config.opencode_chat = true;
    st.command(Instant::now(), crate::actions::NEW_OPENCODE, None);
    dialogs::text_input(&mut st, &folder.to_string_lossy());
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    let chat = st.tabs.shown().expect("chat tab opened");
    assert!(chat.is_opencode_chat());
    assert!(chat.term.pty.is_none() && !chat.any_running());
    assert_eq!(chat.opencode.as_deref(), Some(folder.as_path()));
    assert_eq!(chat.folder.as_deref(), Some(folder.as_path()));
    assert!(chat.session.is_none() && chat.account.is_none() && chat.pane.is_none() && chat.cwd.is_none());
    assert_eq!(chat.label, crate::opencode_tab::label(&folder));
    assert_eq!(chat.title(), crate::opencode_tab::label(&folder));

    // Handover into OpenCode (Start::Prompt) starts in chat with the setting on.
    let session = st.sessions[3].clone();
    let handover_id = st.continue_in_opencode(&session, "## Goal\nCarry on", Path::new("h.md")).unwrap();
    let handover = st.tabs.get(handover_id).unwrap();
    assert!(handover.is_opencode_chat());
    assert_eq!(handover.opencode_chat.as_ref().unwrap().draft().unwrap().prompt.full, "## Goal\nCarry on");
    assert_eq!(handover.opencode.as_deref(), Some(session.cwd.as_path()));
}

#[test]
fn chat_tab_title_follows_session_title_and_rename_is_local() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let (id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_1"), Some("Fix tile cache"), false, vec![]);
    assert_eq!(st.tabs.get(id).unwrap().title(), "Fix tile cache");

    // Local tab rename does not touch Claude marks or queue a CLI rename.
    let marks_before = format!("{:?}", st.marks);
    st.rename_tab(Instant::now(), id, "My chat");
    let tab = st.tabs.get(id).unwrap();
    assert_eq!(tab.rename.as_deref(), Some("My chat"));
    assert!(tab.cli_rename.is_none());
    assert_eq!(format!("{:?}", st.marks), marks_before);

    // Clearing rename reverts to the session title.
    st.rename_tab(Instant::now(), id, "");
    assert_eq!(st.tabs.get(id).unwrap().rename, None);
    assert_eq!(st.tabs.get(id).unwrap().title(), "Fix tile cache");
}

#[test]
fn chat_tab_hides_inappropriate_commands_and_exposes_open_in_terminal() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let (blank_id, _) = make_chat_tab(&mut st, folder.clone(), None, None, false, vec![]);
    st.window_focused = true;

    assert!(!st.terminal_focused(), "empty terminal is never focused on a chat tab");
    assert!(!st.can_split(blank_id), "chat tab cannot be split");
    st.split_pane(Instant::now(), blank_id, crate::panes::Axis::Right);
    assert!(!st.tabs.get(blank_id).unwrap().panes.is_split());

    st.open_find();
    assert!(st.tabs.get(blank_id).unwrap().term.find.is_none(), "terminal find stays off");

    // Palette hides terminal find / split / Claude Chat controls, and disables Open in terminal without a session.
    st.open_palette();
    {
        let p = st.palette.as_mut().unwrap();
        assert_eq!(p.label_of(crate::actions::FLIP_OPENCODE), Some("Switch to terminal"));
        assert_eq!(p.label_of(crate::actions::FIND_TERMINAL), None);
        assert_eq!(p.label_of(crate::actions::SPLIT_RIGHT), None);
        assert_eq!(p.label_of(crate::actions::SESSION_VIEW), None);
        assert_eq!(p.label_of(crate::actions::OPEN_OPENCODE_TERMINAL), Some("Open in terminal"));
        p.set_query("Open in terminal");
        let o = crate::fieldmouse::with_gfx(|gfx| p.key_with_menu(&KeyName::Enter, Mods::default(), None, gfx));
        assert!(
            !matches!(o, mdshared_ui::palette::Outcome::Chosen(crate::actions::OPEN_OPENCODE_TERMINAL)),
            "Open in terminal disabled without a session"
        );
    }
    st.palette = None;

    // Tab menu hides split/find/Claude items; Close notes that session stays running; Open in terminal disabled.
    st.tab_menu(blank_id, Rect::new(0.0, 0.0, 100.0, 24.0));
    {
        let Some((MenuKind::Tab(t), menu)) = &st.menu else { panic!("tab menu did not open") };
        assert_eq!(*t, blank_id);
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
        assert!(!labels.contains(&"Find…") && !labels.contains(&"Split right") && !labels.contains(&"Hand over as…"));
        let open_item = menu.items.iter().find(|i| i.label == "Open in terminal").unwrap();
        assert!(!open_item.enabled);
        let close_item = menu.items.iter().find(|i| i.label == "Close").unwrap();
        assert!(close_item.hint.contains("running"), "Close hint: {}", close_item.hint);
    }
    st.menu = None;

    // With a session id, Open in terminal is enabled in both palette and tab menu.
    let (ses_id, _) = make_chat_tab(&mut st, folder, Some("ses_ready"), None, false, vec![]);
    st.open_palette();
    {
        let p = st.palette.as_mut().unwrap();
        p.set_query("Open in terminal");
        let o = crate::fieldmouse::with_gfx(|gfx| p.key_with_menu(&KeyName::Enter, Mods::default(), None, gfx));
        assert_eq!(
            o,
            mdshared_ui::palette::Outcome::Chosen(crate::actions::OPEN_OPENCODE_TERMINAL),
            "Open in terminal enabled once session exists"
        );
    }
    st.palette = None;

    st.tab_menu(ses_id, Rect::new(0.0, 0.0, 100.0, 24.0));
    let Some((_, menu)) = &st.menu else { panic!("tab menu did not open") };
    assert!(menu.items.iter().find(|i| i.label == "Open in terminal").unwrap().enabled);
}

#[test]
fn chat_tab_routes_focus_lost_press_drain_and_host_actions() {
    let mut st = demo();
    st.window_focused = true;
    let folder = st.sessions[0].cwd.clone();
    let (id1, log1) = make_chat_tab(&mut st, folder.clone(), Some("ses_1"), None, false, vec![]);
    let (id2, log2) = make_chat_tab(&mut st, folder, Some("ses_2"), None, false, vec![]);

    // Opening id2 switched away from id1: id1 got press_lost and focus(false); id2 got focus(true).
    assert!(log1.borrow().press_losts >= 1);
    assert_eq!(log1.borrow().focuses.last().copied(), Some(false));
    assert_eq!(log2.borrow().focuses.last().copied(), Some(true));

    // pointer_lost cancels held presses on chat panes.
    let before = log2.borrow().press_losts;
    st.pointer_lost();
    assert_eq!(log2.borrow().press_losts, before + 1);

    // Hidden tabs are drained too.
    let (shown_changed, strip_changed) = st.drain_opencode_chats(Instant::now());
    assert!(!shown_changed && !strip_changed);
    assert_eq!(log1.borrow().drains, 1, "hidden tab drained");
    assert_eq!(log2.borrow().drains, 1, "shown tab drained");

    // HostAction routing: Copy, OpenLink, Toast, and OpenTerminal (asks warning first).
    let mut copied = Vec::new();
    let mut opened = Vec::new();
    st.apply_opencode_actions_with(
        id2,
        Instant::now(),
        vec![
            HostAction::Copy("hello".into()),
            HostAction::OpenLink("https://example.com".into()),
            HostAction::OpenTerminal,
        ],
        |text| {
            copied.push(text.to_owned());
            true
        },
        |url| {
            opened.push(url.to_owned());
            Ok(())
        },
    );
    assert_eq!(copied, ["hello"]);
    assert_eq!(opened, ["https://example.com"]);
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, ok, then: Pending::OpenOpencodeTerminal { session, .. }, .. })
            if text == TERMINAL_WARNING && ok == "Open" && session == "ses_2"
    ));
    let _ = id1;
}

#[test]
fn chats_are_told_once_per_switch_a_frame_saw_for_the_unread_line() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let (id1, log1) = make_chat_tab(&mut st, folder.clone(), Some("ses_1"), None, false, vec![]);
    let (id2, log2) = make_chat_tab(&mut st, folder, Some("ses_2"), None, false, vec![]);
    let shown = |log: &Rc<RefCell<SpyLog>>| log.borrow().shown.clone();
    // The window's first frame: no tab was left, none is told.
    st.note_shown_tab();
    assert!(shown(&log1).is_empty() && shown(&log2).is_empty());
    st.note_shown_tab();
    assert!(shown(&log2).is_empty(), "the same tab, frame after frame: nothing");
    st.show_tab(id1);
    st.note_shown_tab();
    assert_eq!((shown(&log1), shown(&log2)), (vec![true], vec![false]));
    // There and back between two frames: the other tab was never on screen.
    st.show_tab(id2);
    st.show_tab(id1);
    st.note_shown_tab();
    assert_eq!((shown(&log1), shown(&log2)), (vec![true], vec![false]));
    // The Sessions tab in between: left, and shown again later.
    st.show_tab(crate::tabs::SESSIONS);
    st.note_shown_tab();
    st.show_tab(id1);
    st.note_shown_tab();
    assert_eq!(shown(&log1), [true, false, true]);
}

#[test]
fn open_in_terminal_warns_once_places_tab_beside_chat_and_checks_launch_args() {
    let folder = std::env::temp_dir().join("cs-oc-session");
    let program = Path::new("C:/tools/opencode.exe");
    let l = crate::opencode_tab::launch(program, &folder, &crate::opencode_tab::Start::Session("ses_abc123".into()));
    assert_eq!(l.program, program);
    assert_eq!(l.args, ["--session", "ses_abc123", &folder.to_string_lossy()]);
    assert!(l.env_remove.iter().any(|k| k == "PWD"));
    assert!(l.env_remove.iter().any(|k| k == "CLAUDE_CONFIG_DIR"));
    assert!(!l.env.keys().any(|k| k.starts_with("OPENCODE_")));

    let mut st = demo();
    let dir = st.sessions[0].cwd.clone();
    // Without a session id, Open in terminal does nothing.
    let (blank, _) = make_chat_tab(&mut st, dir.clone(), None, None, false, vec![]);
    st.ask_open_opencode_terminal(blank);
    assert!(st.dialog.is_none());

    let (chat_id, _) = make_chat_tab(&mut st, dir.clone(), Some("ses_abc123"), None, false, vec![]);
    let (_other, _) = make_chat_tab(&mut st, dir.clone(), Some("ses_other"), None, false, vec![]);

    // First attempt asks with the exact warning, Cancel as default.
    st.ask_open_opencode_terminal(chat_id);
    match &st.dialog {
        Some(Dialog::Confirm { text, ok, then, .. }) => {
            assert_eq!(text, TERMINAL_WARNING);
            assert_eq!(ok, "Open");
            assert!(!then.ok_is_primary(), "Cancel is the default button");
        }
        _ => panic!("expected terminal warning dialog"),
    }

    // Cancelling leaves the warning armed for next time.
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(!st.opencode_terminal_warned);
    assert_eq!(st.tabs.list.len(), 3);

    // Confirming opens a companion terminal tab right beside the chat tab (demo starts no process).
    st.ask_open_opencode_terminal(chat_id);
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    assert!(st.opencode_terminal_warned);
    assert_eq!(st.tabs.list.len(), 4);
    let ids: Vec<u64> = st.tabs.list.iter().map(|t| t.id).collect();
    let at = ids.iter().position(|&id| id == chat_id).unwrap();
    let companion = st.tabs.get(ids[at + 1]).unwrap();
    assert!(!companion.is_opencode_chat());
    assert!(companion.term.pty.is_none(), "demo mode starts nothing");
    assert_eq!(companion.opencode_companion.as_deref(), Some("ses_abc123"));
    assert!(companion.term.screen.row_text(0).contains("--session ses_abc123"));

    // Second launch skips the warning dialog and opens directly.
    st.ask_open_opencode_terminal(chat_id);
    assert!(st.dialog.is_none());
    assert_eq!(st.tabs.list.len(), 5);
}

#[test]
fn closing_chat_tab_asks_only_for_unsent_messages_never_a_running_turn() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Running turn, no unsent messages: closes immediately with no dialog.
    let (running_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_run"), None, true, vec![]);
    st.ask_close_tab(running_id);
    assert!(st.dialog.is_none(), "running turn needs no close confirmation");
    assert!(st.tabs.get(running_id).is_none(), "tab closed immediately");

    // Unsent/uncertain message: asks first; Cancel keeps it, Close closes it.
    let unsent = vec![Unsent::new("msg_1", "did this arrive?")];
    let (unsent_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_u"), None, false, unsent);
    st.ask_close_tab(unsent_id);
    match &st.dialog {
        Some(Dialog::Confirm { text, ok, then: Pending::CloseTab(t), .. }) => {
            assert_eq!(*t, unsent_id);
            assert_eq!(ok, "Close");
            assert!(text.contains("This message may not have reached OpenCode"), "{text}");
        }
        _ => panic!("expected unsent close confirmation"),
    }
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(unsent_id).is_some(), "Cancel keeps the tab");
    st.ask_close_tab(unsent_id);
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    assert!(st.tabs.get(unsent_id).is_none(), "Close closes the tab");
}

#[test]
fn close_others_and_quit_follow_the_same_unsent_rule() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Keep one tab; another chat tab is running a turn with no unsent messages.
    let (keep, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_keep"), None, false, vec![]);
    let (running, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_run"), None, true, vec![]);
    assert!(st.ask_quit(), "running OpenCode turn does not block quit");
    assert!(st.dialog.is_none());

    // Close others closes the running chat tab with no question.
    st.tab_menu_chosen(Instant::now(), keep, 2); // CLOSE_OTHERS
    assert!(st.dialog.is_none());
    assert!(st.tabs.get(running).is_none());
    assert_eq!(st.tabs.list.len(), 1);

    // Another chat tab with an unsent message: both Close others and ask_quit confirm first.
    let unsent = vec![Unsent::new("msg_u1", "pending send")];
    let (other, _) = make_chat_tab(&mut st, folder, Some("ses_u"), None, false, unsent);

    st.tab_menu_chosen(Instant::now(), keep, 2); // CLOSE_OTHERS
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseOtherTabs(t), .. })
            if *t == keep && text.contains("may not have reached OpenCode")
    ));
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(other).is_some());

    assert!(!st.ask_quit(), "unsent OpenCode message asks before quitting");
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::Quit, .. })
            if text.contains("may not have reached OpenCode")
    ));
}

#[test]
fn opencode_chat_deadline_and_tick_work() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let log = Rc::new(RefCell::new(SpyLog::default()));
    let log_clone = Rc::clone(&log);
    let now = Instant::now();
    let due = now + Duration::from_millis(50);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        let mut pane = SpyPane::new(attach, draft, Rc::clone(&log_clone));
        pane.deadline = Some(due);
        Box::new(pane)
    }));
    st.open_opencode_chat_tab(Attach { folder, ..Default::default() }, None).unwrap();
    assert_eq!(st.opencode_chat_deadline(), Some(due));
}

#[test]
fn closing_chat_tab_with_draft_asks_on_close_close_others_and_unsaved_quit() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Whitespace-only draft closes immediately without asking.
    let blank_id = st
        .open_opencode_chat_tab(
            Attach {
                folder: folder.clone(),
                session: Some("ses_blank".into()),
                planned_session: None,
                project: None,
                unsent: vec![],
            },
            Some("   \n\t ".into()),
        )
        .unwrap();
    st.ask_close_tab(blank_id);
    assert!(st.dialog.is_none(), "whitespace-only draft does not block close");
    assert!(st.tabs.get(blank_id).is_none());

    // Non-empty draft: single close asks first; Cancel keeps it, OK closes it.
    let draft_id = st
        .open_opencode_chat_tab(
            Attach {
                folder: folder.clone(),
                session: Some("ses_draft".into()),
                planned_session: None,
                project: None,
                unsent: vec![],
            },
            Some("finish review".into()),
        )
        .unwrap();
    st.ask_close_tab(draft_id);
    match &st.dialog {
        Some(Dialog::Confirm { text, ok, then: Pending::CloseTab(t), .. }) => {
            assert_eq!(*t, draft_id);
            assert_eq!(ok, "Close");
            assert!(text.contains("unsent draft"), "{text}");
        }
        _ => panic!("expected draft close confirmation"),
    }
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(draft_id).is_some(), "Cancel keeps tab with draft");

    // Close Others asks when another OpenCode chat tab holds a draft.
    let (keep_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_keep"), None, false, vec![]);
    st.tab_menu_chosen(Instant::now(), keep_id, 2); // CLOSE_OTHERS
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseOtherTabs(t), .. })
            if *t == keep_id && text.contains("unsent draft")
    ));
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(draft_id).is_some());

    // Quit with RestoreTabs::Ask persists drafts, so quit does not block on draft alone.
    st.win_file.restore_tabs = crate::winfile::RestoreTabs::Ask;
    assert!(st.ask_quit(), "saved draft does not block quit when tabs are saved");
    assert!(st.dialog.is_none());

    // Quit with RestoreTabs::Never discards drafts, so quit asks first.
    st.win_file.restore_tabs = crate::winfile::RestoreTabs::Never;
    assert!(!st.ask_quit(), "unsaved draft blocks quit when restore_tabs is Never");
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::Quit, .. }) if text.contains("unsent draft")
    ));
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);

    // Confirming single close discards the tab.
    st.ask_close_tab(draft_id);
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    assert!(st.tabs.get(draft_id).is_none());
}

#[test]
fn hidden_opencode_chat_pane_does_not_report_deadline_and_catches_up_when_shown() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let now = Instant::now();
    let future_due = now + Duration::from_secs(10);

    let log_a = Rc::new(RefCell::new(SpyLog::default()));
    let log_a_clone = Rc::clone(&log_a);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        let mut pane = SpyPane::new(attach, draft, Rc::clone(&log_a_clone));
        pane.running = true;
        pane.deadline = Some(future_due);
        Box::new(pane)
    }));
    let tab_a = st.open_opencode_chat_tab(Attach { folder: folder.clone(), ..Default::default() }, None).unwrap();
    assert_eq!(st.opencode_chat_deadline(), Some(future_due), "shown OpenCode chat reports its paint deadline");

    // Switch to another tab without a deadline: hidden tab_a must NOT keep the window awake.
    let (tab_b, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_b"), None, false, vec![]);
    st.show_tab(tab_b);
    assert_eq!(st.opencode_chat_deadline(), None, "hidden OpenCode chat must not report paint deadlines");
    assert!(
        !st.opencode_chat_tick_at(future_due + Duration::from_secs(5)),
        "ticking while tab_a is hidden must not wake or spin on tab_a's expired deadline"
    );
    assert_eq!(log_a.borrow().ticks, 0, "hidden tab_a was not ticked by paint timer");

    // Switching to SESSIONS also suppresses paint deadlines.
    st.show_tab(tab_a);
    assert_eq!(st.opencode_chat_deadline(), Some(future_due), "shown tab_a reports its deadline again");
    st.show_sessions();
    assert_eq!(st.opencode_chat_deadline(), None, "SESSIONS view does not wake for hidden OpenCode chat");

    // A hidden pane whose paint deadline expired while away catches up immediately when shown.
    let log_c = Rc::new(RefCell::new(SpyLog::default()));
    let log_c_clone = Rc::clone(&log_c);
    let overdue = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, _wake| {
        let mut pane = SpyPane::new(attach, draft, Rc::clone(&log_c_clone));
        pane.running = true;
        pane.deadline = Some(overdue);
        Box::new(pane)
    }));
    let tab_c = st.open_opencode_chat_tab(Attach { folder, ..Default::default() }, None).unwrap();
    assert_eq!(log_c.borrow().ticks, 1, "showing a pane with an overdue deadline catches up immediately");
    assert!(st.tabs.get(tab_c).is_some());
}

#[test]
fn host_commit_routing_does_not_carry_state_across_opencode_tab_switches() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let claude = st.tabs.open(
        crate::tabs::NewTab { label: "Claude".into(), color: [0; 3], session: None, account: None },
        crate::term::Term::empty(st.grid),
    );
    let (open_code, log) = make_chat_tab(&mut st, folder, Some("ses_ime"), None, false, vec![]);
    let now = Instant::now();
    st.show_tab(claude);
    st.opencode_chat_text(now, "on Claude");
    st.show_tab(open_code);
    st.opencode_chat_text(now, "é");
    st.show_tab(claude);
    st.opencode_chat_text(now, "back on Claude");
    let expected: &[&str] = if cfg!(windows) { &[] } else { &["é"] };
    assert_eq!(log.borrow().commits, expected);
}

#[path = "integration_tests.rs"]
mod integration_tests;

#[test]
fn verified_picker_moves_the_existing_session_tab_with_its_draft_and_unsent() {
    verify_move(false);
}

#[test]
fn verified_picker_moves_planned_session_after_lost_create_reply() {
    verify_move(true);
}

fn verify_move(planned: bool) {
    use crate::opencode_chat::types::SessionTarget;
    let mut st = demo();
    let old = std::env::temp_dir().join("old");
    let new = std::env::temp_dir().join("new");
    let unsent = vec![Unsent::new("msg_pending", "unconfirmed")];
    let stale = st
        .open_opencode_chat_tab(
            Attach {
                folder: old,
                session: (!planned).then(|| "ses_moved".into()),
                planned_session: planned.then(|| "ses_moved".into()),
                project: Some("before".into()),
                unsent: unsent.clone(),
            },
            Some("draft with spaces  ".into()),
        )
        .unwrap();
    let source = st.open_opencode_chat_tab(Attach { folder: new.clone(), ..Default::default() }, None).unwrap();
    let target = SessionTarget { id: "ses_moved".into(), project: Some("after".into()) };
    st.apply_opencode_actions(source, Instant::now(), vec![HostAction::OpenSession(Some(target))]);
    assert_eq!(st.tabs.active, Some(stale));
    assert_eq!(st.tabs.list.len(), 2);
    let pane = st.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft().as_deref(), Some("draft with spaces  "));
    let attach = pane.attach();
    assert_eq!(attach.folder, new);
    assert_eq!(attach.session.as_deref(), Some("ses_moved"));
    assert!(attach.planned_session.is_none());
    assert_eq!(attach.project.as_deref(), Some("after"));
    assert_eq!(attach.unsent, unsent);
    assert!(st.tabs.get(source).unwrap().opencode_chat_session().is_none());
    assert!(!st.toasts.is_empty());
}

#[test]
fn switching_an_unknown_terminal_can_be_cancelled_or_choose_a_new_chat() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let id = st.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
    let now = Instant::now();
    st.tab_menu(id, Rect::default());
    let item = st.menu.take().unwrap().1.items[0].id;
    st.tab_menu_chosen(now, id, item);
    assert!(st.tabs.shown().unwrap().opencode_chat_session().is_none());
    st.command(now, crate::actions::FLIP_OPENCODE, None);
    assert!(!st.tabs.shown().unwrap().is_opencode_chat());
    st.flip_opencode(id);
    st.apply_opencode_actions(id, now, vec![HostAction::OpenSession(None)]);
    assert_eq!(st.tabs.active, Some(id));
    assert_eq!(st.tabs.list.len(), 1);
    let tab = st.tabs.shown().unwrap();
    assert!(tab.is_opencode_chat() && tab.flipping.is_none());
}

#[test]
fn flip_keeps_terminal_until_selected_chat_has_attached() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let id = st.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_start".into())).unwrap();
    let log = Rc::new(RefCell::new(SpyLog { connecting: true, ..Default::default() }));
    let spy = log.clone();
    st.opencode_pane_factory = Some(Box::new(move |a, d, _| Box::new(SpyPane::new(a, d, spy.clone()))));
    let now = Instant::now();
    st.flip_opencode(id);
    st.apply_opencode_actions(
        id,
        now,
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
            id: "ses_other".into(),
            project: None,
        }))],
    );
    st.drain_opencode_chats(now);
    let tab = st.tabs.shown().unwrap();
    assert_eq!(tab.opencode_companion.as_deref(), Some("ses_start"));
    assert!(tab.owns_opencode_chat("ses_other") && !tab.owns_opencode_chat("ses_start"));
    assert_eq!(tab.opencode_chat_session().as_deref(), Some("ses_other"));
    assert!(tab.flipping == Some(Transition::Attaching));
    log.borrow_mut().connecting = false;
    st.drain_opencode_chats(now);
    let tab = st.tabs.shown().unwrap();
    assert!(tab.opencode_companion.is_none() && tab.flipping.is_none());
    assert_eq!(tab.id, id);
}

#[test]
fn changing_session_during_attachment_keeps_previous_work() {
    let mut app = demo();
    app.opencode_terminal_warned = true;
    let folder = app.sessions[0].cwd.clone();
    let spy = Rc::new(RefCell::new(SpyLog { connecting: true, ..Default::default() }));
    app.opencode_pane_factory = Some(Box::new(move |a, d, _| Box::new(SpyPane::new(a, d, spy.clone()))));
    let attach = Attach {
        folder,
        session: Some("ses_old".into()),
        unsent: vec![Unsent::new("msg_old", "unsent")],
        ..Default::default()
    };
    let id = app.open_opencode_chat_tab(attach.clone(), Some("original draft".into())).unwrap();
    app.flip_opencode(id);
    app.flip_opencode(id);
    for sid in ["ses_old", "ses_new"] {
        app.apply_opencode_actions(
            id,
            Instant::now(),
            vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
                id: sid.into(),
                project: None,
            }))],
        );
        assert!(app.tabs.get(id).unwrap().flipping == Some(Transition::Attaching));
    }
    assert_ne!(app.tabs.active, Some(id));
    assert_eq!(app.tabs.shown().unwrap().opencode_chat_session().as_deref(), Some("ses_new"));
    let old = app.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(old.attach(), attach);
    assert_eq!(old.draft().as_deref(), Some("original draft"));
}

#[test]
fn missing_session_work_can_be_reviewed_and_copied_without_attaching() {
    let mut app = demo();
    let folder = app.sessions[0].cwd.clone();
    app.opencode_terminal_warned = true;
    let id = app
        .open_opencode_chat_tab(
            Attach {
                folder,
                session: Some("ses_deleted".into()),
                unsent: vec![Unsent::new("msg_old", "uncertain")],
                ..Default::default()
            },
            Some("taken back".into()),
        )
        .unwrap();
    app.flip_opencode(id);
    app.flip_opencode(id);
    // Only another session is still listed in this project.
    let now = Instant::now();
    app.apply_opencode_actions(
        id,
        now,
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
            id: "ses_other".into(),
            project: None,
        }))],
    );
    let other = app.tabs.active.unwrap();
    assert_ne!(other, id);
    app.tab_menu_chosen(now, id, crate::tabcontrols::REVIEW_OPENCODE);
    let Some(Dialog::Confirm { then: Pending::ReviewOpenCode { tab, .. }, text, .. }) = app.dialog.as_ref() else {
        panic!()
    };
    assert_eq!(*tab, id);
    assert!(text.contains("taken back") && text.contains("uncertain"));
    let expected = text.clone();
    dialogs::click(&mut app, now, dialogs::NEW_CHAT_DRAFT, 0.0);
    let new = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(new.draft(), Some(expected.into()));
    assert!(new.attach().session.is_none() && new.attach().unsent.is_empty());
    assert!(app.tabs.get(other).unwrap().opencode_chat.as_ref().unwrap().draft().is_none());
    assert!(app.tabs.get(id).unwrap().opencode_work().parked);
    app.review_opencode_work(id);
    dialogs::click(&mut app, now, dialogs::CLOSE_REVIEW_TAB, 0.0);
    assert!(matches!(app.dialog, Some(Dialog::Confirm{then:Pending::CloseTab(t),..}) if t==id));
    dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
    assert!(app.tabs.get(id).unwrap().opencode_work().parked);
}

#[test]
fn picker_focuses_first_send_owner_before_session_acknowledgement() {
    let mut app = demo();
    let folder = app.sessions[0].cwd.clone();
    let owner = app
        .open_opencode_chat_tab(
            Attach {
                folder: folder.clone(),
                planned_session: Some("ses_planned".into()),
                unsent: vec![Unsent::new("msg_first", "first")],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let id = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
    app.flip_opencode(id);
    app.apply_opencode_actions(
        id,
        Instant::now(),
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
            id: "ses_planned".into(),
            project: None,
        }))],
    );
    assert_eq!(app.tabs.active, Some(owner));
    assert_eq!(app.tabs.list.iter().filter(|t| t.owns_opencode_chat("ses_planned")).count(), 1);
    assert_eq!(app.tabs.shown().unwrap().opencode_work().unsent, 1);
    assert!(app.tabs.get(id).unwrap().flipping == Some(Transition::Picking));
}

fn offline_chat_app() -> AppState {
    use crate::opencode_chat::types::{Command, Port, Update};
    struct Empty;
    impl Port for Empty {
        fn send(&self, _: Command) -> bool {
            true
        }
        fn drain(&self) -> Vec<Update> {
            Vec::new()
        }
    }
    let mut app = demo();
    app.opencode_pane_factory = Some(Box::new(|attach, draft, _| {
        Box::new(crate::view::opencode::OpenCodePane::with_attach(Box::new(Empty), attach, draft.unwrap_or_default()))
    }));
    app
}

fn picture_draft(text: &str) -> DraftText {
    let mut draft = DraftText::from(text);
    let png =
        mdshared_text::image::encode_png(&mdshared_text::image::Image::new(1, 1, vec![255, 0, 255, 255]).unwrap());
    draft.prompt.pictures = vec![claude_switch_core::transcript::Picture::inline("image/png", png)].into();
    draft
}

#[test]
fn pictures_and_whitespace_paste_cards_are_unfinished_work_on_every_exit() {
    let mut card = DraftText::from(" ".repeat(900));
    card.prompt.pastes.push(0..900);
    let mut missing = DraftText::default();
    missing.prompt.unavailable = true;
    for draft in [picture_draft(""), picture_draft("   "), card, missing] {
        assert_eq!(crate::resume_tabs::round_trip_opencode_draft(draft.clone()), draft);
        let mut app = offline_chat_app();
        let folder = app.sessions[0].cwd.clone();
        let keep = app.open_opencode_chat_tab(Attach { folder: folder.clone(), ..Default::default() }, None).unwrap();
        let id = app.open_opencode_chat_tab(Attach { folder, ..Default::default() }, Some(draft.clone())).unwrap();
        let now = Instant::now();
        app.ask_close_tab(id);
        assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::CloseTab(_), .. })));
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.);
        app.tab_menu_chosen(now, keep, 2); // CLOSE_OTHERS
        assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::CloseOtherTabs(_), .. })));
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.);
        app.win_file.restore_tabs = crate::winfile::RestoreTabs::Never;
        assert!(!app.ask_quit());
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.);
        assert!(app.tabs.get(id).unwrap().can_review_work());
        app.review_opencode_work(id);
        let Some(Dialog::Confirm { text, .. }) = &app.dialog else { panic!() };
        assert!(!text.trim().is_empty());
        if !draft.prompt.pictures.is_empty() {
            assert!(text.contains("1 picture"));
        }
        dialogs::click(&mut app, now, dialogs::NEW_CHAT_DRAFT, 0.);
        let pane = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft(), Some(draft));
        assert!(pane.attach().unsent.is_empty());
    }
}

#[test]
fn picture_only_review_draws_the_attachment_offscreen() {
    let mut app = offline_chat_app();
    let folder = app.sessions[0].cwd.clone();
    let id = app.open_opencode_chat_tab(Attach { folder, ..Default::default() }, Some(picture_draft(""))).unwrap();
    app.review_opencode_work(id);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let mut bmp = mdshared_text::Bitmap::new(800, 600);
    let mut anim = mdshared_ui::anim::Animator::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
        dialogs::draw_with(&mut app, &mut anim, Instant::now(), &mut p, Rect::new(0., 0., 800., 600.), 1.);
        if bmp.pixels.as_chunks::<4>().0.iter().filter(|px| px[..3] == [255, 0, 255]).count() > 100 {
            break;
        }
        assert!(Instant::now() < deadline, "missing magenta thumbnail");
    }
}

#[test]
fn review_preserves_pictures_and_paste_ranges_from_parked_work() {
    let mut app = offline_chat_app();
    let folder = app.sessions[0].cwd.clone();
    let id = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
    let mut draft = picture_draft(&"ğ".repeat(901));
    draft.prompt.pastes.push(0..draft.prompt.full.len());
    let mut unsent = picture_draft(&"β".repeat(902)).prompt;
    unsent.pastes.push(0..unsent.full.len());
    let attach = Attach { folder, unsent: vec![Unsent::new("msg_1", unsent.clone())], ..Default::default() };
    app.tabs.get_mut(id).unwrap().parked_chat = Some((attach, Some(draft.clone())));
    app.review_opencode_work(id);
    let Some(Dialog::Confirm { text, .. }) = &app.dialog else { panic!() };
    assert!(text.contains("2 pictures"));
    dialogs::click(&mut app, Instant::now(), dialogs::NEW_CHAT_DRAFT, 0.);
    let pane = app.tabs.shown().unwrap().opencode_chat.as_ref().unwrap();
    let copied = pane.draft().unwrap().prompt;
    assert_eq!(copied.pictures.len(), 2);
    assert_eq!(copied.pastes.len(), 2);
    assert_eq!(&copied.full[copied.pastes[0].clone()], draft.prompt.full);
    assert_eq!(&copied.full[copied.pastes[1].clone()], unsent.full);
    assert!(pane.attach().unsent.is_empty());
    assert!(app.tabs.get(id).unwrap().opencode_work().parked);
}

#[test]
fn asynchronous_picture_only_draft_leaves_picker_and_survives_terminal_flip() {
    let scratch = crate::testing::Scratch::created("flip-picture");
    let file = scratch.join("sample.png");
    let png = mdshared_text::image::encode_png(&mdshared_text::image::Image::new(1, 1, vec![255; 4]).unwrap());
    std::fs::write(&file, &png).unwrap();
    let mut app = offline_chat_app();
    let folder = app.sessions[0].cwd.clone();
    let id = app.open_opencode_tab(&folder, crate::opencode_tab::Start::Fresh).unwrap();
    app.flip_opencode(id);
    app.chat_attach(id, &[file]);
    assert_eq!(app.tabs.get(id).unwrap().opencode_work().drafts, 1);
    app.win_file.restore_tabs = crate::winfile::RestoreTabs::Ask;
    assert!(!app.ask_quit(), "a loading picture cannot be saved yet");
    dialogs::click(&mut app, Instant::now(), dialogs::CANCEL, 0.);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while app.tabs.get(id).unwrap().flipping == Some(Transition::Picking) {
        app.drain_opencode_chats(Instant::now());
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(app.tabs.get(id).unwrap().opencode_work().drafts, 1);
    app.flip_opencode(id);
    let tab = app.tabs.get(id).unwrap();
    assert!(tab.opencode_chat.is_none());
    let draft = tab.parked_chat.as_ref().unwrap().1.as_ref().unwrap();
    assert_eq!(draft.prompt.pictures[0].bytes(), Some(png.as_slice()));
}

#[test]
fn update_restart_blocks_parked_drafts_and_unconfirmed_messages() {
    for draft in [true, false] {
        let mut app = demo();
        let folder = app.sessions[0].cwd.clone();
        let id = app
            .open_opencode_chat_tab(
                Attach {
                    folder,
                    unsent: if draft { vec![] } else { vec![Unsent::new("msg", "unsent")] },
                    ..Default::default()
                },
                draft.then(|| "draft".into()),
            )
            .unwrap();
        app.flip_opencode(id);
        assert!(app.switch_restart_allowed().unwrap_err().contains("unfinished OpenCode work"));
        app.close_tab_now(id);
        assert!(app.switch_restart_allowed().is_ok());
    }
}

#[test]
fn new_session_never_reuses_the_parked_creation_id() {
    for already_open in [false, true] {
        let mut app = demo();
        let folder = app.sessions[0].cwd.clone();
        let planned = "ses_lost";
        let id = app
            .open_opencode_chat_tab(
                Attach { folder: folder.clone(), planned_session: Some(planned.into()), ..Default::default() },
                Some("keep this draft".into()),
            )
            .unwrap();
        app.flip_opencode(id);
        if already_open {
            app.open_opencode_chat_tab(
                Attach { folder, session: Some(planned.into()), ..Default::default() },
                Some("other chat".into()),
            )
            .unwrap();
            app.show_tab(id);
        }
        app.flip_opencode(id);
        app.apply_opencode_actions(id, Instant::now(), vec![HostAction::OpenSession(None)]);
        let pane = app.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(app.tabs.active, Some(id));
        assert_eq!(pane.draft().as_deref(), Some("keep this draft"));
        let attach = pane.attach();
        assert!(attach.session.is_none());
        assert_ne!(attach.planned_session.as_deref().unwrap(), planned);
        assert!(attach.unsent.is_empty());
        assert_eq!(app.tabs.list.iter().filter(|t| t.owns_opencode_chat(planned)).count(), usize::from(already_open));
    }
}

#[test]
fn terminal_waits_for_history_retry_before_attaching() {
    use crate::opencode_chat::{
        fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT},
        session::Chat,
    };
    use crate::view::opencode::OpenCodePane;
    use std::sync::{Arc, Mutex, mpsc};

    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let dir = crate::testing::Scratch::created("terminal-history");
    let server = FakeServer::start("flip", "2.5.1");
    let hub = server.history_hub(&dir, None);
    server.stub_history(&folder, "ses_other");
    let path = "/api/session/ses_other/message";
    server.on_next("GET", path, ResponseAction::Empty { status: 503 });
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    server.on_next(
        "GET",
        path,
        ResponseAction::Gate {
            entered,
            release: Arc::new(Mutex::new(gate)),
            inner: Box::new(ResponseAction::Json { status: 200, body: serde_json::json!({"data":[]}) }),
        },
    );
    let id = st.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_start".into())).unwrap();
    st.opencode_pane_factory = Some(Box::new(move |a, d, _| {
        let port = hub.open(a.clone(), Box::new(Chat::new(a.clone())), || {});
        Box::new(OpenCodePane::with_attach(port, a, d.unwrap_or_default()))
    }));
    st.flip_opencode(id);
    st.apply_opencode_actions(
        id,
        Instant::now(),
        vec![HostAction::OpenSession(Some(crate::opencode_chat::types::SessionTarget {
            id: "ses_other".into(),
            project: None,
        }))],
    );
    started.recv_timeout(TEST_TIMEOUT).unwrap();
    st.drain_opencode_chats(Instant::now());
    let tab = st.tabs.shown().unwrap();
    assert_eq!(tab.opencode_companion.as_deref(), Some("ses_start"));
    assert!(tab.flipping == Some(Transition::Attaching));
    release.send(()).unwrap();
    let deadline = Instant::now() + TEST_TIMEOUT;
    while st.tabs.shown().unwrap().flipping.is_some() {
        st.drain_opencode_chats(Instant::now());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let tab = st.tabs.shown().unwrap();
    assert!(tab.opencode_companion.is_none());
    assert_eq!(tab.opencode_chat_session().as_deref(), Some("ses_other"));
}

#[test]
fn palette_and_new_session_keys_and_menu_follow_keyboard_focus() {
    use crate::actions::{NEW_SESSION, PALETTE};
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    make_chat_tab(&mut st, folder.clone(), None, None, false, vec![]);
    let ctrl = Mods { ctrl: true, ..Default::default() };
    let check = |st: &mut AppState, chat: bool| {
        st.main_menu(Rect::default());
        let (_, menu) = st.menu.take().unwrap();
        let (plain, shifted) = if mdshared_ui::keys::MAC { ("⌘K", "⇧⌘K") } else { ("Ctrl+K", "Ctrl+Shift+K") };
        assert_eq!(menu.items.iter().find(|i| i.id == PALETTE).unwrap().hint, if chat { plain } else { shifted });
        for (key, command) in [('k', PALETTE), ('n', NEW_SESSION)] {
            assert_eq!(st.tab_shortcut(&KeyName::Char(key), ctrl), chat.then_some(command));
        }
        assert_eq!(st.tab_shortcut(&KeyName::Char('k'), Mods { shift: true, ..ctrl }), Some(PALETTE));
    };
    check(&mut st, true);
    st.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_test".into())).unwrap();
    check(&mut st, false);
}
