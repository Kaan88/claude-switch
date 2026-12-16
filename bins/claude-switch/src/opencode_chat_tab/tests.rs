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
    draws: usize,
    keys: Vec<Option<KeyName>>,
    texts: Vec<String>,
    pastes: Vec<String>,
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
}

struct SpyPane {
    attach: Attach,
    draft: String,
    title: Option<String>,
    running: bool,
    deadline: Option<Instant>,
    preedit: Option<Preedit>,
    next_drain: Drained,
    next_actions: Vec<HostAction>,
    log: Rc<RefCell<SpyLog>>,
}

impl SpyPane {
    fn new(attach: Attach, draft: Option<String>, log: Rc<RefCell<SpyLog>>) -> Self {
        Self {
            attach,
            draft: draft.unwrap_or_default(),
            title: None,
            running: false,
            deadline: None,
            preedit: None,
            next_drain: Drained::default(),
            next_actions: Vec::new(),
            log,
        }
    }
}

impl ChatPane for SpyPane {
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
        self.log.borrow_mut().texts.push(text.to_owned());
        self.preedit = None;
        self.draft.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, checkpoint_send: false, actions: Vec::new() }
    }

    fn preedit(&mut self, preedit: Option<Preedit>) -> InputOutcome {
        self.preedit = preedit;
        InputOutcome::handled(true)
    }

    fn ime_disabled(&mut self) -> InputOutcome {
        let had = self.preedit.take().is_some();
        InputOutcome::handled(had)
    }

    fn has_preedit(&self) -> bool {
        self.preedit.is_some()
    }

    fn clear_preedit(&mut self) -> bool {
        self.preedit.take().is_some()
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

    fn wheel(&mut self, _now: Instant, _x: f32, _y: f32, dx: f32, dy: f32, _mods: Mods) -> bool {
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

    fn draft(&self) -> Option<String> {
        (!self.draft.is_empty()).then(|| self.draft.clone())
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
fn new_opencode_tab_follows_setting_and_handover_stays_in_terminal() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Setting off: opens legacy terminal OpenCode tab.
    assert!(!st.config.opencode_chat);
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

    // Handover into OpenCode (Start::Prompt) stays in the terminal even with setting on.
    let session = st.sessions[3].clone();
    let handover_id = st.continue_in_opencode(&session, "## Goal\nCarry on", Path::new("h.md")).unwrap();
    let handover = st.tabs.get(handover_id).unwrap();
    assert!(!handover.is_opencode_chat(), "handovers stay in the terminal");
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
fn ime_composition_in_opencode_chat_is_cancelled_on_tab_switch_and_overlay_never_landing_in_next_tab() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let now = Instant::now();

    let (oc_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_ime"), None, false, vec![]);
    let (other_id, _) = make_chat_tab(&mut st, folder, Some("ses_other"), None, false, vec![]);
    st.show_tab(oc_id);

    // Start an IME composition in OpenCode chat tab `oc_id`.
    let pre = Preedit::new("にほん".into(), Some((0, 9)));
    assert!(st.opencode_ime_note_preedit(now, pre));
    assert!(st.tabs.get(oc_id).unwrap().opencode_chat.as_ref().unwrap().has_preedit());
    assert_eq!(st.opencode_ime_composing, Some(oc_id));

    // Switch to another tab before any commit arrives; host confirms native cancel.
    st.show_tab(other_id);
    assert!(
        !st.tabs.get(oc_id).unwrap().opencode_chat.as_ref().unwrap().has_preedit(),
        "leaving the OpenCode tab clears its local preedit"
    );
    assert!(st.opencode_ime_cancel_needed, "leaving requests native IME cancellation");
    st.opencode_ime_finish_cancel(true);
    assert!(
        st.opencode_ime_should_drop_commit(),
        "a late Event::Text commit arriving before any other input after confirmed cancel is dropped"
    );
    // Subsequent normal commits after the dropped one are not swallowed.
    assert!(!st.opencode_ime_should_drop_commit());

    // Staying in the same OpenCode tab allows normal commits through.
    st.show_tab(oc_id);
    st.opencode_ime_cancel_needed = false;
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("かな".into(), Some((0, 6)))));
    assert!(!st.opencode_ime_should_drop_commit(), "commit in the same OpenCode tab is accepted");

    // Opening a modal dialog over a composing OpenCode tab also cancels and drops a late commit.
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("かん".into(), Some((0, 6)))));
    st.dialog =
        Some(Dialog::Confirm { title: "Notice".into(), text: "Modal".into(), ok: "OK".into(), then: Pending::Quit });
    assert!(st.opencode_ime_should_drop_commit(), "commit must not land in a newly opened dialog");
    assert!(
        !st.tabs.get(oc_id).unwrap().opencode_chat.as_ref().unwrap().has_preedit(),
        "local preedit cleared when dialog takes focus"
    );
    assert!(st.opencode_ime_cancel_needed);

    // Finding 11 (no time filter):
    // 1. If native cancel was NOT confirmed (e.g. no active native HIMC), do NOT arm dropping commits.
    st.dialog = None;
    st.show_tab(oc_id);
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("に".into(), Some((0, 3)))));
    st.show_tab(other_id);
    st.opencode_ime_finish_cancel(false);
    assert!(
        !st.opencode_ime_should_drop_commit(),
        "unconfirmed cancel must not drop a valid direct commit in the next tab"
    );

    // 2. Any other input event after confirmed cancel immediately disarms the drop guard.
    st.show_tab(oc_id);
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("は".into(), Some((0, 3)))));
    st.show_tab(other_id);
    st.opencode_ime_finish_cancel(true);
    assert!(st.opencode_ime_drop_next_commit);
    st.opencode_ime_disarm_drop();
    assert!(
        !st.opencode_ime_should_drop_commit(),
        "once another input event arrives, subsequent direct commits in the next tab are accepted"
    );

    // 3. A non-OpenCode (Claude) tab whose own composition is active NEVER has its commit dropped.
    let claude_id = st.tabs.open(
        crate::tabs::NewTab {
            label: "claude".into(),
            color: [0; 3],
            session: Some("claude-ses-1".into()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    st.show_tab(oc_id);
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("き".into(), Some((0, 3)))));
    st.show_tab(claude_id);
    st.opencode_ime_finish_cancel(true);
    assert!(st.opencode_ime_drop_next_commit);
    // Claude tab starts its own IME composition: Preedit(Some) marks other_ime_composing & disarms drop.
    assert!(!st.opencode_ime_note_preedit(now, Preedit::new("あ".into(), Some((0, 3)))));
    assert!(st.other_ime_composing);
    assert!(
        !st.opencode_ime_should_drop_commit(),
        "commit belonging to Claude tab's own active composition must never be dropped"
    );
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
fn finding_11_ime_commit_gating_has_no_time_filter_and_leaves_claude_untouched() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let now = Instant::now();

    // 1. Claude tab alone (no OpenCode composition): commits are NEVER dropped.
    let claude_id = st.tabs.open(
        crate::tabs::NewTab {
            label: "claude".into(),
            color: [0; 3],
            session: Some("claude-ses-1".into()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    st.show_tab(claude_id);
    assert!(!st.opencode_ime_should_drop_commit(), "Claude tab never drops commits when OpenCode did not compose");

    // 2. OpenCode tab leaves with an active composition + host confirms cancel -> drops ONLY the
    //    immediately following flushed commit with NO time limit, even if no redraw happened yet.
    let (oc_id, _) = make_chat_tab(&mut st, folder, Some("ses_ime_11"), None, false, vec![]);
    st.show_tab(oc_id);
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("にほん".into(), Some((0, 9)))));
    st.show_tab(claude_id);
    st.opencode_ime_finish_cancel(true);
    // Preedit(None) emitted alongside cancel does NOT disarm the drop guard.
    assert!(!st.opencode_ime_note_preedit(now, None));
    assert!(st.opencode_ime_should_drop_commit(), "immediate flushed commit before any other input is dropped");
    // Only one commit is dropped; a direct commit afterwards lands cleanly in Claude.
    assert!(!st.opencode_ime_should_drop_commit());

    // 3. Any intervening input event (e.g. key/mouse release/ImeEnabled) disarms the drop guard
    //    immediately so a direct IME commit in Claude right after is NEVER swallowed.
    st.show_tab(oc_id);
    assert!(st.opencode_ime_note_preedit(now, Preedit::new("かな".into(), Some((0, 6)))));
    st.show_tab(claude_id);
    st.opencode_ime_finish_cancel(true);
    st.opencode_ime_disarm_drop();
    assert!(!st.opencode_ime_should_drop_commit(), "direct commit in Claude after any input event lands cleanly");

    // 4. Leaving an OpenCode tab that was NOT composing NEVER arms dropping commits in Claude.
    st.show_tab(oc_id);
    st.show_tab(claude_id);
    st.opencode_ime_finish_cancel(true);
    assert!(
        !st.opencode_ime_should_drop_commit(),
        "switching from a non-composing OpenCode tab must never drop Claude input"
    );
}

#[path = "integration_tests.rs"]
mod integration_tests;
