use std::cell::RefCell;
use std::path::PathBuf;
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
    worker_due: Option<Instant>,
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

    fn worker_deadline(&self) -> Option<Instant> {
        self.log.borrow().worker_due
    }
    fn tick_workers(&mut self, _now: Instant) {
        self.log.borrow_mut().worker_due = None;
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
    let attach = Attach { folder, session: session.map(str::to_owned), planned_session: None, project: None, unsent };
    let mut pane = SpyPane::new(attach, None, Rc::clone(&log));
    pane.title = title.map(str::to_owned);
    pane.running = running;
    let id = st.open_test_pane(Box::new(pane));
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
fn chat_tab_routes_focus_lost_press_drain_and_host_actions() {
    let mut st = demo();
    st.window_focused = true;
    let folder = st.sessions[0].cwd.clone();
    let (_, log1) = make_chat_tab(&mut st, folder.clone(), Some("ses_1"), None, false, vec![]);
    let (id2, log2) = make_chat_tab(&mut st, folder, Some("ses_2"), None, false, vec![]);

    // Opening the second switched away from the first: that one got press_lost and focus(false); id2 got focus(true).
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

    // HostAction routing: Copy and OpenLink.
    let mut copied = Vec::new();
    let mut opened = Vec::new();
    st.apply_opencode_actions_with(
        id2,
        Instant::now(),
        vec![HostAction::Copy("hello".into()), HostAction::OpenLink("https://example.com".into())],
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
fn closing_a_chat_tab_asks_for_a_running_turn_and_for_unsent_messages() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Nothing running and nothing unsent: closes at once.
    let (idle_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_idle"), None, false, vec![]);
    st.ask_close_tab(idle_id);
    assert!(st.dialog.is_none(), "an idle tab needs no close confirmation");
    assert!(st.tabs.get(idle_id).is_none(), "tab closed immediately");

    // A running turn ends with its tab: asks first.
    let (running_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_run"), None, true, vec![]);
    st.ask_close_tab(running_id);
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseTab(t), .. })
            if *t == running_id && text.starts_with("Closing ends ") && !text.contains("not been sent")
    ));
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    assert!(st.tabs.get(running_id).is_none(), "Close closes the tab");

    // Unsent/uncertain message: asks first; Cancel keeps it, Close closes it.
    let unsent = vec![Unsent::new("msg_1", "did this arrive?")];
    let (unsent_id, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_u"), None, false, unsent);
    st.ask_close_tab(unsent_id);
    match &st.dialog {
        Some(Dialog::Confirm { text, ok, then: Pending::CloseTab(t), .. }) => {
            assert_eq!(*t, unsent_id);
            assert_eq!(ok, "Close");
            assert!(text.contains("A message has not been sent yet"), "{text}");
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
fn close_others_and_quit_follow_the_same_rule() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Keep one tab; another chat tab is idle with no unsent messages.
    let (keep, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_keep"), None, false, vec![]);
    let (idle, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_idle"), None, false, vec![]);
    assert!(st.ask_quit(), "idle tabs do not block quit");
    assert!(st.dialog.is_none());

    // Close others closes the idle chat tab with no question.
    st.tab_menu_chosen(Instant::now(), keep, 2); // CLOSE_OTHERS
    assert!(st.dialog.is_none());
    assert!(st.tabs.get(idle).is_none());
    assert_eq!(st.tabs.list.len(), 1);

    // A running turn asks before both.
    let (running, _) = make_chat_tab(&mut st, folder.clone(), Some("ses_run"), None, true, vec![]);
    assert!(!st.ask_quit(), "a running turn asks before quitting");
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    st.tab_menu_chosen(Instant::now(), keep, 2); // CLOSE_OTHERS
    assert!(matches!(&st.dialog, Some(Dialog::Confirm { then: Pending::CloseOtherTabs(t), .. }) if *t == keep));
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.0);
    assert!(st.tabs.get(running).is_none());

    // Another chat tab with an unsent message: both Close others and ask_quit confirm first.
    let unsent = vec![Unsent::new("msg_u1", "pending send")];
    let (other, _) = make_chat_tab(&mut st, folder, Some("ses_u"), None, false, unsent);

    st.tab_menu_chosen(Instant::now(), keep, 2); // CLOSE_OTHERS
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::CloseOtherTabs(t), .. })
            if *t == keep && text.contains("has not been sent yet")
    ));
    dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
    assert!(st.tabs.get(other).is_some());

    assert!(!st.ask_quit(), "an unsent message asks before quitting");
    assert!(matches!(
        &st.dialog,
        Some(Dialog::Confirm { text, then: Pending::Quit, .. })
            if text.contains("has not been sent yet")
    ));
}

#[test]
fn opencode_chat_deadline_and_tick_work() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let log = Rc::new(RefCell::new(SpyLog::default()));
    let now = Instant::now();
    let due = now + Duration::from_millis(50);
    let mut pane = SpyPane::new(Attach { folder, ..Default::default() }, None, Rc::clone(&log));
    pane.deadline = Some(due);
    st.open_test_pane(Box::new(pane));
    assert_eq!(st.opencode_chat_deadline(), Some(due));
}

#[test]
fn closing_chat_tab_with_draft_asks_on_close_close_others_and_unsaved_quit() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();

    // Whitespace-only draft closes immediately without asking.
    let blank_id = st.open_test_chat(
        Attach {
            folder: folder.clone(),
            session: Some("ses_blank".into()),
            planned_session: None,
            project: None,
            unsent: vec![],
        },
        Some("   \n\t ".into()),
    );
    st.ask_close_tab(blank_id);
    assert!(st.dialog.is_none(), "whitespace-only draft does not block close");
    assert!(st.tabs.get(blank_id).is_none());

    // Non-empty draft: single close asks first; Cancel keeps it, OK closes it.
    let draft_id = st.open_test_chat(
        Attach {
            folder: folder.clone(),
            session: Some("ses_draft".into()),
            planned_session: None,
            project: None,
            unsent: vec![],
        },
        Some("finish review".into()),
    );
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
    let mut pane = SpyPane::new(Attach { folder: folder.clone(), ..Default::default() }, None, Rc::clone(&log_a));
    pane.running = true;
    pane.deadline = Some(future_due);
    let tab_a = st.open_test_pane(Box::new(pane));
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
    let overdue = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
    let mut pane = SpyPane::new(Attach { folder, ..Default::default() }, None, Rc::clone(&log_c));
    pane.running = true;
    pane.deadline = Some(overdue);
    let tab_c = st.open_test_pane(Box::new(pane));
    assert_eq!(log_c.borrow().ticks, 1, "showing a pane with an overdue deadline catches up immediately");
    assert!(st.tabs.get(tab_c).is_some());
}

#[test]
fn host_commit_routing_does_not_carry_state_across_chat_tab_switches() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let claude = st.tabs.open(
        crate::tabs::NewTab { label: "Claude".into(), color: [0; 3], session: None, account: None },
        crate::term::Term::empty(st.grid),
    );
    let (native, log) = make_chat_tab(&mut st, folder, Some("ses_ime"), None, false, vec![]);
    let now = Instant::now();
    st.show_tab(claude);
    st.opencode_chat_text(now, "on Claude");
    st.show_tab(native);
    st.opencode_chat_text(now, "é");
    st.show_tab(claude);
    st.opencode_chat_text(now, "back on Claude");
    let expected: &[&str] = if cfg!(windows) { &[] } else { &["é"] };
    assert_eq!(log.borrow().commits, expected);
}

struct Empty;
impl crate::opencode_chat::types::Port for Empty {
    fn send(&self, _: crate::opencode_chat::types::Command) -> bool {
        true
    }
    fn drain(&self) -> Vec<crate::opencode_chat::types::Update> {
        Vec::new()
    }
}

/// A native tab with the real pane, holding `draft` and `attach`'s unsent messages.
fn open_offline(app: &mut AppState, attach: Attach, draft: Option<DraftText>) -> u64 {
    let mut pane = crate::view::opencode::OpenCodePane::with_attach(Box::new(Empty), attach, draft.unwrap_or_default());
    pane.set_native();
    app.open_test_pane(Box::new(pane))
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
        let mut app = demo();
        let folder = app.sessions[0].cwd.clone();
        let keep = open_offline(&mut app, Attach { folder: folder.clone(), ..Default::default() }, None);
        let id = open_offline(&mut app, Attach { folder, ..Default::default() }, Some(draft.clone()));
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
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.);
        let pane = app.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft(), Some(draft));
    }
}

#[test]
fn picture_only_review_draws_the_attachment_offscreen() {
    let mut app = demo();
    let folder = app.sessions[0].cwd.clone();
    let id = open_offline(&mut app, Attach { folder, ..Default::default() }, Some(picture_draft("")));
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
fn review_shows_the_draft_and_the_unsent_messages_with_their_pictures() {
    let mut app = demo();
    let folder = app.sessions[0].cwd.clone();
    let mut draft = picture_draft(&"ğ".repeat(901));
    draft.prompt.pastes.push(0..draft.prompt.full.len());
    let mut unsent = picture_draft(&"β".repeat(902)).prompt;
    unsent.pastes.push(0..unsent.full.len());
    let attach = Attach { folder, unsent: vec![Unsent::new("msg_1", unsent.clone())], ..Default::default() };
    let id = open_offline(&mut app, attach, Some(draft.clone()));
    app.review_opencode_work(id);
    let Some(Dialog::Confirm { text, .. }) = &app.dialog else { panic!() };
    assert!(text.contains("2 pictures"));
    assert!(text.contains(&draft.prompt.full) && text.contains(&unsent.full));
}

#[test]
fn palette_and_new_session_keys_and_menu_follow_keyboard_focus() {
    use crate::actions::{NEW_SESSION, PALETTE};
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    st.open_test_chat(Attach { folder, ..Default::default() }, None);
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
    st.open_started("Shell".into(), [0; 3], crate::term::Term::empty(st.grid), true);
    check(&mut st, false);
}

#[test]
fn composer_cut_waits_for_successful_clipboard_write() {
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let tab = open_offline(&mut st, Attach { folder, ..Default::default() }, Some("saved prompt".into()));
    let now = Instant::now();
    let ctrl = |ch| KeyPress {
        mods: Mods { ctrl: true, ..Mods::default() },
        name: Some(KeyName::Char(ch)),
        text: None,
        repeat: false,
    };
    let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
    pane.key(now, &ctrl('a'));
    for success in [false, true] {
        let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
        let cut = pane.key(now, &ctrl('x'));
        assert_eq!(cut.actions, [HostAction::Cut("saved prompt".into())]);
        assert_eq!(pane.draft().as_deref(), Some("saved prompt"));
        st.apply_opencode_actions_with(
            tab,
            now,
            cut.actions,
            |text| {
                assert_eq!(text, "saved prompt");
                success
            },
            |_| unreachable!(),
        );
        let pane = st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft().as_deref(), (!success).then_some("saved prompt"));
    }
}

#[test]
fn native_chat_tab_cannot_be_split_and_has_no_terminal_commands() {
    use crate::actions::{FIND_TERMINAL, SESSION_VIEW, SPLIT_DOWN, SPLIT_RIGHT};
    let mut st = demo();
    let folder = st.sessions[0].cwd.clone();
    let id = open_offline(&mut st, Attach { folder, ..Default::default() }, None);
    st.window_focused = true;
    assert!(!st.terminal_focused());
    assert!(!st.can_split(id));
    st.split_pane(Instant::now(), id, crate::panes::Axis::Right);
    assert!(!st.tabs.get(id).unwrap().panes.is_split());
    st.open_find();
    assert!(st.tabs.get(id).unwrap().term.find.is_none());
    st.open_palette();
    let palette = st.palette.as_ref().unwrap();
    for command in [FIND_TERMINAL, SPLIT_RIGHT, SPLIT_DOWN, SESSION_VIEW] {
        assert_eq!(palette.label_of(command), None);
    }
}

#[test]
fn unified_patch_reader_keeps_hunk_offsets_and_caps_the_whole_patch() {
    use crate::opencode_chat::session::tools::parse_unified_patch_with_limit;
    let patch = "--- old\r\n+++ new\r\n@@ -4 +4,2 @@ heading\r\n same\r\n+added\r\n@@ -8 +9 @@\r\n-before\r\n+after\r\n\\ No newline at end of file\r\n";
    let hunks = parse_unified_patch_with_limit(patch, 4);
    assert_eq!(hunks.len(), 2);
    assert_eq!((hunks[0].old_start, hunks[0].new_start), (4, 4));
    assert_eq!(hunks[0].lines, [" same", "+added"]);
    assert_eq!((hunks[1].old_start, hunks[1].new_start), (8, 9));
    assert_eq!(hunks[1].lines, ["-before", "+after"]);
    assert_eq!(hunks[1].more, 0);
    let partial = parse_unified_patch_with_limit(patch, 3);
    assert_eq!(partial[1].lines, ["-before"]);
    assert_eq!(partial[1].more, 1);
    let capped = parse_unified_patch_with_limit(patch, 1);
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0].lines, [" same"]);
    assert_eq!(capped[0].more, 3);
    assert!(parse_unified_patch_with_limit(patch, 0).is_empty());
}

#[test]
fn hidden_worker_deadline_is_serviced_without_ticking_the_hidden_ui() {
    let mut app = demo();
    let now = Instant::now() + Duration::from_secs(10);
    let log = Rc::new(RefCell::new(SpyLog { worker_due: Some(now), ..Default::default() }));
    let mut pane =
        SpyPane::new(Attach { folder: app.sessions[0].cwd.clone(), ..Default::default() }, None, log.clone());
    pane.deadline = Some(now);
    app.open_test_pane(Box::new(pane));
    app.show_sessions();
    assert_eq!(app.opencode_chat_deadline(), Some(now));
    app.opencode_chat_tick_at(now);
    assert_eq!(app.opencode_chat_deadline(), None);
    assert_eq!(log.borrow().ticks, 0);
}
