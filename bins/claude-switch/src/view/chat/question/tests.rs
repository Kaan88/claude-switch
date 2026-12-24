use super::*;
use crate::source::Source;
use crate::state::AppState;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::view::chat::{Gate, QUIET, Reason};
use claude_switch_core::transcript::{AgentEnd, EndSource, Item, QuestionOption};
use mdshared_ui::host::KeyPress;

const AT: u64 = 100;
const FINISHED: (AgentEnd, EndSource) = (AgentEnd::Finished, EndSource::Sidecar);

fn question(multi_select: bool) -> Question {
    Question {
        header: "Who builds".into(),
        question: "Who builds the parser?".into(),
        options: vec![
            QuestionOption { label: "Me".into(), description: "I write it".into(), preview: String::new() },
            QuestionOption { label: "You".into(), description: "Claude writes it".into(), preview: String::new() },
        ],
        multi_select,
    }
}

/// The menu as the classic renderer draws it: numbered rows, `❯` on the highlighted one.
fn menu(highlight: usize, typed: Option<&str>) -> String {
    let rows = ["Me", "You", typed.unwrap_or("Type something."), "Chat about this"];
    let mut out = String::from("\x1b[2J\x1b[H\x1b[?2004h ☐ Who builds\r\n\r\nWho builds the parser?\r\n\r\n");
    for (i, label) in rows.iter().enumerate() {
        let mark = if i == highlight { "❯" } else { " " };
        out.push_str(&format!("{mark} {}. {label}\r\n", i + 1));
        if i < 2 {
            out.push_str(&format!("     {}\r\n", ["I write it", "Claude writes it"][i]));
        }
    }
    out.push_str("\r\nEnter to select · ↑/↓ to navigate · Esc to cancel");
    out
}

struct Fixture {
    app: AppState,
    tab: u64,
}

impl Fixture {
    fn new(questions: Vec<Question>) -> Self {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let root = std::env::temp_dir();
        let mut pane = app.new_session_pane(crate::view::model::Source::File(root.join("question.jsonl")), root);
        pane.chat.demo = true;
        pane.chat.enabled = true;
        pane.chat.identity_unverified = false;
        let kind = ItemKind::Tool {
            id: "toolu_1".into(),
            name: "AskUserQuestion".into(),
            summary: "AskUserQuestion".into(),
            file_path: None,
            state: ToolState::Running,
            duration_ms: None,
            pictures: vec![],
            subagent: None,
            denial: None,
            card: Some(ToolCard::Questions(questions)),
        };
        pane.model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
        pane.model.chat.prompt = Some(10);
        pane.model.chat.latest = Some((AT, claude_switch_core::transcript::ChatPhase::Active));
        pane.model.chat.pending = Some(AT);
        let tab = app
            .tabs
            .open(NewTab { label: "Q".into(), color: [0; 3], session: None, account: None }, Term::empty((70, 24)));
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        Self { app, tab }
    }

    fn tab(&mut self) -> &mut Tab {
        self.app.tabs.get_mut(self.tab).unwrap()
    }

    fn chat(&mut self) -> &mut Chat {
        &mut self.tab().pane.as_mut().unwrap().chat
    }

    fn screen(&mut self, text: &str, now: Instant) {
        self.tab().term.feed(text.as_bytes());
        self.chat().output(now, true, false);
    }

    fn writes(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.chat().writes)
    }

    fn resolve(&mut self) {
        let pane = self.tab().pane.as_mut().unwrap();
        pane.model.chat.pending = None;
        if let Some(Item { kind: ItemKind::Tool { state, .. }, .. }) = pane.model.items.values_mut().next() {
            *state = ToolState::Ok;
        }
    }
}

fn down(n: usize) -> Vec<u8> {
    mdshared_term::input::encode_key(mdshared_term::Key::Down, mdshared_term::Mods::NONE, &Default::default()).repeat(n)
}

#[test]
fn the_screen_must_show_the_same_question_and_every_option_in_order() {
    let q = question(false);
    let mut screen = Screen::new(70, 24, 0);
    screen.feed(menu(0, None).as_bytes());
    let (found, other, chat) = question_menu(&screen, &q, false).expect("the classic menu");
    assert_eq!((found.highlight(), other, chat), (Some(0), Some(2), Some(3)));

    let other = |change: &dyn Fn(&mut Question)| {
        let mut q = question(false);
        change(&mut q);
        shown(&screen, &q)
    };
    assert!(other(&|q| q.question = "Who tests the parser?".into()).is_none());
    assert!(other(&|q| q.options[1].label = "Them".into()).is_none());
    assert!(other(&|q| q.options.swap(0, 1)).is_none());
    assert!(
        other(&|q| q.options.push(QuestionOption {
            label: "Both".into(),
            description: String::new(),
            preview: String::new()
        }))
        .is_none()
    );
    assert!(other(&|q| q.options.truncate(1)).is_none(), "an unknown extra entry is not accepted");

    let mut no_footer = Screen::new(70, 24, 0);
    no_footer.feed(menu(0, None).replace("Enter to select · ↑/↓ to navigate · Esc to cancel", "").as_bytes());
    assert!(shown(&no_footer, &q).is_none());
}

#[test]
fn a_screen_that_looks_like_a_permission_question_is_never_answered() {
    let q = Question {
        header: String::new(),
        question: "Do you want to proceed?".into(),
        options: vec![
            QuestionOption { label: "Yes".into(), description: String::new(), preview: String::new() },
            QuestionOption { label: "No".into(), description: String::new(), preview: String::new() },
        ],
        multi_select: false,
    };
    let mut screen = Screen::new(70, 12, 0);
    screen.feed("Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\nEsc to cancel".as_bytes());
    assert!(crate::attention::screen_permission_prompt(&screen));
    assert!(shown(&screen, &q).is_none());
}

#[test]
fn an_option_moves_the_highlight_and_enter_follows_only_once_the_screen_shows_it() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen(&menu(0, None), now);
    let tab = f.tab();
    let pane = tab.pane.as_mut().unwrap();
    assert!(pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen));
    assert_eq!(f.chat().question.answerable, Some(AT));
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)], "arrows only; no Enter yet");
    assert!(f.chat().waiting().is_some(), "the composer waits meanwhile");

    // The screen has not moved yet: nothing more is written.
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    f.screen(&menu(1, None), now);
    advance(f.tab(), now, false);
    assert!(f.writes().is_empty(), "no write while the window does not allow one");
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    f.resolve();
    assert!(advance(f.tab(), now, true));
    assert!(f.chat().question.step.is_none() && f.chat().question.error.is_none());
    assert_eq!(f.chat().question.answerable, None);
}

#[test]
fn a_question_the_screen_does_not_show_fails_closed_and_opens_the_drawer() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen("\x1b[?2004h❯ ", now);
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NOT_SHOWN));
    assert_eq!(f.chat().drawer, Drawer::Manual);
    assert_eq!(f.chat().question.answerable, None, "the card no longer keeps the drawer closed");

    // A menu that never shows the chosen row stops at the deadline, before Enter.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(0, None), now);
    press(f.tab(), now, Hit::Option(1));
    f.writes();
    f.screen(&menu(0, None), now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NOT_MOVED));
}

#[test]
fn a_typed_answer_is_entered_only_after_the_terminal_shows_it() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen(&menu(0, None), now);
    press(f.tab(), now, Hit::Answer);
    assert_eq!(f.chat().question.error, Some(BAD_TEXT), "an empty answer is not sent");
    f.chat().question.field.set_text("Both of us");
    press(f.tab(), now, Hit::Answer);
    assert_eq!(f.writes(), [down(2)]);
    f.screen(&menu(2, None), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"Both of us".to_vec()]);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the text is not on the screen yet");
    f.screen(&menu(2, Some("Both of us")), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn chat_about_this_leaves_the_question_and_keeps_the_text_for_the_composer() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen(&menu(3, None), now);
    f.chat().question.field.set_text("Let us talk first");
    press(f.tab(), now, Hit::ChatAbout);
    assert_eq!(f.writes(), [b"\r".to_vec()], "already highlighted: Enter only");
    f.resolve();
    advance(f.tab(), now, true);
    assert_eq!(f.chat().editor.text, "Let us talk first");
}

#[test]
fn text_for_the_composer_is_kept_until_it_lands_there() {
    // The composer holds a draft: the text waits, and lands once the composer is empty.
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen(&menu(3, None), now);
    f.chat().editor.set("my draft".into());
    f.chat().question.field.set_text("Let us talk first");
    press(f.tab(), now, Hit::ChatAbout);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.resolve();
    advance(f.tab(), now, true);
    assert_eq!(f.chat().editor.text, "my draft", "never over the user's draft");
    assert_eq!(f.chat().question.held.as_deref(), Some("Let us talk first"));
    assert_eq!(f.chat().held_notice(), Some(HELD));
    assert!(f.chat().question.field.text().is_empty(), "not left in the next card's field");
    f.chat().editor.set(String::new());
    advance(f.tab(), now, true);
    assert_eq!(f.chat().editor.text, "Let us talk first");
    assert_eq!(f.chat().question.held, None);

    // The prompt closes but the call stays pending past the deadline: the text still lands.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(3, None), now);
    f.chat().question.field.set_text("Let us talk first");
    press(f.tab(), now, Hit::ChatAbout);
    f.writes();
    f.screen("\x1b[2J\x1b[H\x1b[?2004h❯ ", now);
    advance(f.tab(), now + RESULT, true);
    assert!(f.chat().question.step.is_none());
    assert_eq!(f.chat().editor.text, "Let us talk first");
}

#[test]
fn the_menu_key_reaches_the_answer_field_only_while_it_has_the_keyboard() {
    use crate::fieldmouse::FieldId;
    let mut f = Fixture::tool("cargo test --workspace");
    f.screen(&prompt("cargo test --workspace", 0, None), Instant::now());
    f.sync();
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    f.chat().question.focus = true;
    assert!(f.app.question_focused());
    assert_eq!(f.app.focused_field(), Some(FieldId::Question));
    // The drawer took the keyboard: Shift+F10 is the program's again.
    f.chat().drawer = crate::view::chat::Drawer::Manual;
    f.chat().drawer_focus = true;
    assert!(!f.app.question_focused());
    f.chat().drawer_focus = false;
    assert!(f.app.question_focused());
    // The usage popup over the window keeps the key from the card.
    f.app.usage.popup.open = true;
    assert!(!f.app.question_focused());
}

#[test]
fn the_other_field_menu_takes_the_keyboard_from_the_open_drawer() {
    use crate::fieldmouse::FieldId;
    let qs = [size(), speed()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 1, &[], None), now);
    f.sync();
    let frame = Rect::new(100.0, 200.0, 260.0, 26.0);
    let chat = f.chat();
    chat.question.fit_form(&qs);
    chat.question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    chat.question.form.hits[0] = Some(FieldHit { area: frame.inset(6.0), face: Face::Ui, size: 12.0, scale: 1.0 });
    chat.drawer = crate::view::chat::Drawer::Manual;
    chat.drawer_focus = true;
    f.app.hits = vec![(frame, Target::Chat(Control::Question(Hit::FormField(0))))];

    assert!(f.app.field_menu(frame.x + 8.0, frame.cy(), now + Duration::from_secs(1)));
    assert!(matches!(f.app.menu, Some((crate::state::MenuKind::Field(FieldId::QuestionForm(0)), _))));
    f.app.menu = None;
    assert!(!f.chat().drawer_focus);
    assert_eq!(f.app.focused_field(), Some(FieldId::QuestionForm(0)));
}

/// A question card with its answer field drawn at the rectangle returned.
fn with_field() -> (Fixture, Rect, Instant) {
    let mut f = Fixture::new(vec![question(false)]);
    f.sync();
    let frame = Rect::new(10.0, 10.0, 200.0, 30.0);
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    f.chat().question.hit = Some(FieldHit { area: frame.inset(6.0), face: Face::Ui, size: 12.0, scale: 1.0 });
    f.app.hits = vec![(frame, Target::Chat(Control::Question(Hit::Field)))];
    (f, frame, Instant::now() + Duration::from_secs(5))
}

#[test]
fn a_drag_in_the_answer_field_ends_when_the_tab_is_switched_from_the_keyboard() {
    use crate::fieldmouse::FieldId;
    let (mut f, frame, now) = with_field();
    let first = f.tab;
    let new = NewTab { label: "Q2".into(), color: [0; 3], session: None, account: None };
    let other = f.app.tabs.open(new, Term::empty((70, 24)));
    f.app.tabs.active = Some(first);
    assert!(f.app.field_press(frame.x + 8.0, frame.cy(), Mods::default(), now));
    assert_eq!(f.app.field_mouse.held(), Some(FieldId::Question));
    f.app.show_tab(other);
    assert_eq!(f.app.field_mouse.held(), None, "else it goes on in the next tab's field");
}

#[test]
fn a_drag_in_the_answer_field_ends_when_its_tab_is_closed() {
    use crate::fieldmouse::FieldId;
    let (mut f, frame, now) = with_field();
    assert!(f.app.field_press(frame.x + 8.0, frame.cy(), Mods::default(), now));
    assert_eq!(f.app.field_mouse.held(), Some(FieldId::Question));
    f.app.close_tab_now(f.tab);
    assert_eq!(f.app.field_mouse.held(), None);
}

#[test]
fn the_answer_field_menu_takes_the_keyboard_from_the_find_bar() {
    use crate::fieldmouse::FieldId;
    let (mut f, frame, now) = with_field();
    f.app.open_find();
    assert!(f.app.find_focused());
    assert!(f.app.field_menu(frame.x + 8.0, frame.cy(), now));
    f.app.menu = None;
    assert!(!f.app.find_focused());
    assert_eq!(f.app.focused_field(), Some(FieldId::Question));
}

#[test]
fn the_answer_field_menu_lets_go_of_keys_held_for_a_shell() {
    let (mut f, frame, now) = with_field();
    f.chat().shell_keys_held = Some(false);
    assert!(f.app.field_menu(frame.x + 8.0, frame.cy(), now));
    assert!(!f.chat().hold_shell_key(), "typing goes to the field");
}

#[test]
fn the_answer_field_takes_clicks_drags_shift_clicks_and_its_edit_menu() {
    use crate::fieldmouse::FieldId;
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.sync();
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    f.chat().question.field.set_text("alpha beta gamma");
    // As the card draws it: the box is the target, its text rectangle 6 px inside.
    let frame = Rect::new(100.0, 200.0, 260.0, 26.0);
    let area = frame.inset(6.0);
    f.chat().question.hit = Some(FieldHit { area, face: Face::Ui, size: 12.0, scale: 1.0 });
    f.app.hits = vec![(frame, Target::Chat(Control::Question(Hit::Field)))];
    let plain = Mods::default();
    assert!(f.app.over_field(frame.x + 2.0, frame.cy()), "the I-beam, padding included");

    // A press in the left padding puts the caret at the start and gives the field the keyboard.
    assert!(f.app.field_press(frame.x + 2.0, frame.cy(), plain, now));
    assert!(f.chat().question.focus);
    assert_eq!(f.chat().question.field.caret(), (0, 0));
    assert_eq!(f.app.field_drag(area.right() - 1.0, area.cy(), now), Some(true), "a drag selects");
    assert!(f.app.field_release(area.right() - 1.0, area.cy(), now));
    assert_eq!(f.chat().question.field.selected_text(), "alpha beta gamma");
    assert_eq!(f.app.field_drag(area.x, area.cy(), now), None, "no drag after the release");

    // Shift+click extends from where the last click put the anchor.
    let later = now + Duration::from_secs(5);
    f.app.field_press(area.x, area.cy(), plain, later);
    f.app.field_release(area.x, area.cy(), later);
    let shift = Mods { shift: true, ..plain };
    f.app.field_press(area.right() - 1.0, area.cy(), shift, later + Duration::from_secs(5));
    assert_eq!(f.chat().question.field.selected_text(), "alpha beta gamma");

    // The right button opens the field's own menu; Select all works through it.
    f.app.field_release(0.0, 0.0, later);
    f.chat().question.field.set_text("one two");
    assert!(f.app.field_menu(area.x + 2.0, area.cy(), later));
    assert!(matches!(f.app.menu, Some((crate::state::MenuKind::Field(FieldId::Question), _))));
    f.app.menu = None;
    f.app.field_menu_chosen(FieldId::Question, 5);
    assert_eq!(f.chat().question.field.selected_text(), "one two");
    // A menu edit counts as typing: the card's last error goes, as a key's edit clears it.
    f.chat().question.error = Some(UNANSWERED);
    f.app.question_field_edited();
    assert_eq!(f.chat().question.error, None);

    // The card going away under a drag ends it.
    f.app.field_press(area.x, area.cy(), plain, later + Duration::from_secs(9));
    f.chat().question.rect = Rect::default();
    assert_eq!(f.app.field_drag(area.right() - 1.0, area.cy(), later), Some(false));
    assert_eq!(f.app.field_drag(area.right() - 1.0, area.cy(), later), None);
}

#[test]
fn a_card_that_goes_away_gives_the_keyboard_back() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    assert!(press(f.tab(), now, Hit::Field));
    assert!(f.chat().question.focus);
    // The prompt closes while the call stays pending: no card, so no hidden field takes keys.
    f.screen("\x1b[2J\x1b[H\x1b[?2004h❯ ", now);
    f.sync();
    assert!(!f.chat().question.focus);
    assert!(!key(f.tab(), now, &KeyName::Char('x'), Mods::default(), Some("x")));
}

#[test]
fn questions_worded_alike_stay_in_the_terminal_and_the_drawer_opens_as_before() {
    let mut f = Fixture::new(vec![question(false), question(false)]);
    let now = Instant::now();
    f.screen(&menu(0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, None, "the screen could not tell them apart");
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(TERMINAL_ONLY));
}

#[test]
fn an_answerable_question_blocks_sending_without_opening_the_drawer() {
    for answerable in [true, false] {
        let questions = if answerable { vec![question(true)] } else { vec![question(false), question(false)] };
        let mut f = Fixture::new(questions);
        let now = Instant::now();
        f.screen(&menu(0, None), now - QUIET);
        let tab = f.tab();
        let pane = tab.pane.as_mut().unwrap();
        pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
        pane.chat.observe(&pane.model.chat, now - super::super::TOOL_WAIT);
        let tab = f.tab();
        let pane = tab.pane.as_mut().unwrap();
        let decision = pane.chat.decision(&pane.model.chat, &tab.term, "", now);
        let reason = if answerable { Reason::Question } else { Reason::Tool };
        assert_eq!(decision, (Gate::Check, Some(reason)));
        pane.chat.react(decision.1);
        // Neither opens the drawer: the card answers it, or `terminal_card` shows the screen.
        assert_eq!(pane.chat.drawer, Drawer::Closed);
    }
}

/// A permission prompt as the classic renderer draws it, under its full-width rule (the test
/// terminal is 70 columns wide).
fn prompt(command: &str, highlight: usize, comment: Option<&str>) -> String {
    let choices = ["Yes", "Yes, and don't ask again for cargo test commands", "No"];
    let mut rows = vec![
        format!("\x1b[2J\x1b[H{}", "─".repeat(70)),
        " Bash command".to_owned(),
        String::new(),
        format!("   {command}"),
        "   Run the tests".to_owned(),
        String::new(),
        " Do you want to proceed?".to_owned(),
    ];
    for (i, choice) in choices.iter().enumerate() {
        let mark = if i == highlight { "❯" } else { " " };
        // An open comment field shows on the decline row (a guess, to confirm live).
        let comment = comment.filter(|_| i == 2).map_or(String::new(), |c| format!(": {c}"));
        rows.push(format!(" {mark} {}. {choice}{comment}", i + 1));
    }
    rows.push(String::new());
    rows.push(" Esc to cancel · Tab to amend".to_owned());
    rows.join("\r\n")
}

fn shell(id: &str, command: &str) -> ItemKind {
    ItemKind::Tool {
        id: id.into(),
        name: "Bash".into(),
        summary: command.into(),
        file_path: None,
        state: ToolState::Running,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: Some(ToolCard::Shell { command: command.into(), result: vec![] }),
    }
}

impl Fixture {
    fn tool(command: &str) -> Self {
        let mut f = Self::new(vec![]);
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model
            .items
            .insert(ItemId { offset: AT, block: 0 }, Item { kind: shell("toolu_1", command), timestamp: None });
        f
    }

    fn sync(&mut self) -> bool {
        let tab = self.tab();
        let pane = tab.pane.as_mut().unwrap();
        pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen)
    }

    fn decide(&mut self, now: Instant) -> Option<Reason> {
        let tab = self.tab();
        let pane = tab.pane.as_mut().unwrap();
        let decision = pane.chat.decision(&pane.model.chat, &tab.term, "", now);
        pane.chat.react(decision.1);
        decision.1
    }
}

#[test]
fn a_permission_prompt_for_the_pending_call_is_answered_from_the_card() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT));
    assert!(f.chat().question.approval);
    assert_eq!(f.decide(now), Some(Reason::Approval));
    assert_eq!(f.chat().drawer, Drawer::Closed, "the card answers it: no drawer");
    let shown = f.chat().question.shown.clone().unwrap();
    assert_eq!(shown.question, "Do you want to proceed?");
    assert_eq!(shown.choices.len(), 3);
    assert!(shown.body.iter().any(|row| row == "cargo test --workspace"));
    let tab = f.tab();
    assert_eq!(waiting_label(&tab.pane.as_ref().unwrap().model, &tab.term.screen), Some(APPROVING));

    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)], "nothing is pre-selected: the arrows first");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    f.screen(&prompt("cargo test --workspace", 1, None), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn a_prompt_for_another_call_is_shown_as_the_screen_has_it_never_as_the_pending_call() {
    // The screen names another command than the pending call: the card shows the screen's prompt,
    // not the transcript's call, and answers only what it has shown.
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("rm -rf target", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, None, "not the pending call's card");
    assert!(f.chat().question.shown.is_none() && !f.chat().question.approval);
    let shown = f.chat().question.prompt.clone().expect("the prompt, read from the screen");
    assert!(shown.whole);
    assert_eq!(shown.rows, ["Bash command", "  rm -rf target", "  Run the tests"]);
    assert_eq!((shown.question.as_str(), shown.choices.len()), ("Do you want to proceed?", 3));
    assert_eq!(f.decide(now), Some(Reason::Approval));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    // Not before the card has painted it, and not in the same moment.
    press(f.tab(), now, Hit::Option(0));
    assert_eq!((f.writes().len(), f.chat().question.error), (0, Some(prompt::READ_ALL)));
    f.chat().question.prompt_painted(now);
    press(f.tab(), now, Hit::Option(0));
    assert_eq!((f.writes().len(), f.chat().question.error), (0, Some(prompt::NOT_SEEN)));
    press(f.tab(), now + prompt::SEEN, Hit::Option(0));
    assert_eq!(f.writes(), [b"\r".to_vec()], "the highlight is on Yes already");

    // Two calls are pending: the prompt may be for either, so the pending call's card is not
    // the one shown. The screen's prompt is.
    let mut f = Fixture::tool("cargo test --workspace");
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model
        .items
        .insert(ItemId { offset: AT - 1, block: 0 }, Item { kind: shell("toolu_0", "cargo build"), timestamp: None });
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, None);
    assert!(f.chat().question.prompt.is_some() && f.chat().question.shown.is_none());
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty(), "nothing before the card showed it");

    // A prompt whose top rule is not on the screen cannot be read whole: the terminal answers.
    let mut f = Fixture::tool("cargo test --workspace");
    let cut = prompt("rm -rf target", 0, None).replace(&"─".repeat(70), "");
    f.screen(&cut, now);
    f.sync();
    assert!(f.chat().question.prompt.as_ref().is_some_and(|p| !p.whole));
    assert_eq!(f.decide(now), Some(Reason::Permission));
    assert_ne!(f.chat().drawer, Drawer::Closed);
    f.chat().question.prompt_painted(now);
    press(f.tab(), now + prompt::SEEN, Hit::Option(0));
    assert_eq!((f.writes().len(), f.chat().question.error), (0, Some(prompt::TOP_HIDDEN)));
    press(f.tab(), now + prompt::SEEN, Hit::Escape);
    assert!(f.writes().is_empty());

    // The choices change between the click and the next step: nothing more is written.
    let mut f = Fixture::tool("cargo test --workspace");
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    press(f.tab(), now, Hit::Option(2));
    assert_eq!(f.writes(), [down(2)]);
    f.screen(&prompt("cargo test --workspace", 2, None).replace("3. No", "3. Never"), now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(CHANGED));
}

#[test]
fn a_queued_draft_lets_the_cards_answer_go_first_but_not_text_for_the_composer() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.chat().editor.set("next message".into());
    f.chat().queue_draft(0);
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)], "the queue waits for the turn, which waits for this answer");
    assert!(f.chat().locked(), "the draft stays queued");

    // "Chat about this" would put its text in the composer, which holds the queued draft.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(0, None), now);
    f.chat().editor.set("next message".into());
    f.chat().queue_draft(0);
    f.chat().question.field.set_text("Let's talk it through");
    assert!(press(f.tab(), now, Hit::ChatAbout));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(QUEUED_TEXT));
    assert_eq!(f.chat().question.field.text(), "Let's talk it through", "the text is kept");
}

/// A permission prompt whose "don't ask again" choice wraps onto three rows.
fn wrapped_prompt(command: &str) -> String {
    [
        &format!("\x1b[2J\x1b[H{}", "─".repeat(70)),
        " Bash command",
        "",
        &format!("   {command}"),
        "   Remove the build output",
        "",
        " Do you want to proceed?",
        " ❯ 1. Yes",
        "   2. Yes, and don't ask again for rm commands in",
        "      /home/someone/projects/a-rather-long-folder-name",
        "      /and-one-more-level",
        "   3. No, and tell Claude what to do differently (esc)",
        "",
        " Esc to cancel",
    ]
    .join("\r\n")
}

#[test]
fn a_permission_prompt_never_becomes_a_menu_card_even_when_its_choices_wrap() {
    let mut f = Fixture::tool("cargo test --workspace");
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model
        .items
        .insert(ItemId { offset: AT - 1, block: 0 }, Item { kind: shell("toolu_0", "rm -rf target"), timestamp: None });
    let now = Instant::now();
    f.screen(&wrapped_prompt("rm -rf target"), now);
    assert!(crate::attention::screen_permission_prompt(&f.tab().term.screen), "wrapped choices are read");
    f.sync();
    assert!(f.chat().question.menu.is_none(), "never the generic menu card");
    assert_eq!(f.chat().question.answerable, None, "two calls pending: not the pending call's card");
    let shown = f.chat().question.prompt.clone().expect("the prompt, read from the screen");
    assert_eq!(
        shown.choices[1],
        "Yes, and don't ask again for rm commands in /home/someone/projects/a-rather-long-folder-name /and-one-more-level"
    );
    assert_eq!(f.decide(now), Some(Reason::Approval));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty(), "nothing before the card showed it");

    // A screen that only looks like a permission prompt (its footer offers Tab to amend) is not
    // recognised, yet still never shows as a menu card.
    let mut f = Fixture::tool("cargo test --workspace");
    let odd = prompt("cargo test --workspace", 0, None).replace(" Do you want to proceed?", " Proceed?");
    f.screen(&odd, now);
    f.sync();
    assert!(f.chat().question.menu.is_none() && f.chat().question.shown.is_none());
    assert_eq!(f.decide(now), Some(Reason::Permission));
    assert_ne!(f.chat().drawer, Drawer::Closed);
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty());
}

#[test]
fn a_prompt_must_show_the_whole_command_or_full_path_and_no_subagent_may_be_asking() {
    let now = Instant::now();
    // A short command inside a longer one is not the call's prompt.
    let mut f = Fixture::tool("make");
    f.screen(&prompt("make install", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, None);
    f.screen(&prompt("make", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT), "the whole command, on its own row");

    // A subagent that is running (or that this turn started, end unknown) may be the one asking.
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.agents.push(claude_switch_core::transcript::Subagent { id: "a1".into(), ..Default::default() });
    pane.model.listed.insert("a1".into(), crate::view::agent_status::Listed::Running);
    f.sync();
    assert_eq!(f.chat().question.answerable, None);
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.agents[0].end = Some(FINISHED);
    pane.model.listed.clear();
    let mut agent = shell("toolu_a", "");
    if let ItemKind::Tool { name, state, card, .. } = &mut agent {
        *name = "Agent".into();
        *state = ToolState::Ok;
        *card = None;
    }
    pane.model.items.insert(ItemId { offset: AT - 1, block: 0 }, Item { kind: agent, timestamp: None });
    f.sync();
    assert_eq!(f.chat().question.answerable, None, "an agent of this turn with no known end");
    if let Some(Item { kind: ItemKind::Tool { subagent, .. }, .. }) =
        f.tab().pane.as_mut().unwrap().model.items.get_mut(&ItemId { offset: AT - 1, block: 0 })
    {
        *subagent = Some("a1".into());
    }
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT), "its subagent finished");
}

#[test]
fn a_path_or_host_matches_only_as_a_whole_word() {
    assert!(has_word("Do you want to make this edit to src/main.rs?", "src/main.rs"));
    assert!(!has_word("Do you want to make this edit to other/src/main.rs?", "src/main.rs"));
    assert!(!has_word("Edit src/main.rs.bak", "src/main.rs"));
    assert!(has_word("Claude wants to fetch content from example.com", "example.com"));
    assert!(!has_word("fetch from notexample.com", "example.com"));
    let edit = |path: &str| ItemKind::Tool {
        id: "e".into(),
        name: "Edit".into(),
        summary: String::new(),
        file_path: Some(path.into()),
        state: ToolState::Running,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: None,
    };
    let root = std::env::temp_dir().join("proj");
    let file = root.join("src").join("main.rs");
    let Some(Needle::Word(forms)) = needles(&edit(&file.to_string_lossy()), &root).pop() else { panic!() };
    assert!(forms.contains(&"src/main.rs".to_owned()) && forms.contains(&file.to_string_lossy().into_owned()));
    assert!(!forms.contains(&"main.rs".to_owned()), "never the bare file name");
    assert!(has_rows(&["Bash command".into(), "cargo test".into(), "--workspace".into()], "cargo test --workspace"));
    assert!(!has_rows(&["sudo cargo test --workspace".into()], "cargo test --workspace"));
}

#[test]
fn declining_with_a_comment_opens_the_prompts_field_and_types_before_enter() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.chat().question.field.set_text("Run only the core tests");
    press(f.tab(), now, Hit::Deny);
    assert_eq!(f.writes(), [down(2)]);
    f.screen(&prompt("cargo test --workspace", 2, None), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\t".to_vec()], "Tab opens the comment");
    f.screen(&prompt("cargo test --workspace", 2, Some("")), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"Run only the core tests".to_vec()]);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the text is not on the screen yet");
    f.screen(&prompt("cargo test --workspace", 2, Some("Run only the core tests")), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // Without a comment, the decline is a plain choice.
    let mut f = Fixture::tool("cargo test --workspace");
    f.screen(&prompt("cargo test --workspace", 2, None), now);
    press(f.tab(), now, Hit::Deny);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn a_comment_is_typed_only_into_the_field_the_screen_shows_never_into_the_menu() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.chat().question.field.set_text("2 is wrong");
    press(f.tab(), now, Hit::Deny);
    f.writes();
    f.screen(&prompt("cargo test --workspace", 2, None), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"	".to_vec()]);
    // Newer output (a repaint) with the same menu: no field opened, so nothing is typed.
    f.screen(&prompt("cargo test --workspace", 2, None), now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "digits would pick a choice in the menu");
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NO_COMMENT));

    // A question's free-text row shows no field of its own: a leading digit is never typed.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(0, None), now);
    f.chat().question.field.set_text("2 of them");
    press(f.tab(), now, Hit::Answer);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(DIGIT_FIRST));
}

/// The plan approval menu (its rows to confirm in a live session).
fn plan_menu(highlight: usize) -> String {
    let choices = ["Yes, and use auto mode", "Yes, manually approve edits", "No, keep planning"];
    let mut rows = vec!["\x1b[2J\x1b[H Ready to code?".to_owned(), String::new(), " Plan: build the parser".to_owned()];
    rows.push(String::new());
    rows.push(" Would you like to proceed?".to_owned());
    for (i, choice) in choices.iter().enumerate() {
        let mark = if i == highlight { "❯" } else { " " };
        rows.push(format!(" {mark} {}. {choice}", i + 1));
    }
    rows.push(String::new());
    rows.push(" Esc to cancel".to_owned());
    rows.join("\r\n")
}

#[test]
fn a_plan_is_approved_from_the_card_only_while_its_menu_shows() {
    let mut f = Fixture::new(vec![]);
    let kind = ItemKind::Tool {
        id: "toolu_1".into(),
        name: "ExitPlanMode".into(),
        summary: "ExitPlanMode".into(),
        file_path: None,
        state: ToolState::Running,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: Some(ToolCard::Plan("# Build the parser\n\n1. Tokens\n2. Tree".into())),
    };
    f.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
    let now = Instant::now();

    // Not shown yet: nothing to answer, no buttons.
    f.screen("\x1b[?2004h❯ ", now);
    f.sync();
    assert_eq!(f.chat().question.answerable, None);
    assert!(f.chat().question.shown.is_none());

    f.screen(&plan_menu(0), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT));
    let shown = f.chat().question.shown.clone().unwrap();
    assert_eq!(shown.choices, ["Yes, and use auto mode", "Yes, manually approve edits", "No, keep planning"]);
    assert_eq!(shown.deny, Some(2));
    assert_eq!(f.decide(now), Some(Reason::Approval));
    let tab = f.tab();
    assert_eq!(waiting_label(&tab.pane.as_ref().unwrap().model, &tab.term.screen), Some(APPROVING));

    press(f.tab(), now, Hit::Option(1));
    assert_eq!(f.writes(), [down(1)]);
    f.screen(&plan_menu(1), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // Keep planning with a note: no Tab field offered, so the note goes to the composer.
    let mut f2 = Fixture::new(vec![]);
    let kind = f.tab().pane.as_ref().unwrap().model.items.values().next().unwrap().kind.clone();
    f2.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset: AT, block: 0 }, Item { kind, timestamp: None });
    f2.screen(&plan_menu(2), now);
    f2.chat().question.field.set_text("Add error recovery first");
    press(f2.tab(), now, Hit::Deny);
    assert_eq!(f2.writes(), [b"\r".to_vec()]);
    f2.resolve();
    advance(f2.tab(), now + RESULT, true);
    assert_eq!(f2.chat().editor.text, "Add error recovery first");
}

#[test]
fn a_typed_row_that_loses_its_number_never_panics_and_stops_before_enter() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.screen(&menu(0, None), now);
    f.chat().question.field.set_text("Both of us");
    press(f.tab(), now, Hit::Answer);
    assert_eq!(f.writes(), [down(2)]);
    f.screen(&menu(2, None), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"Both of us".to_vec()]);
    // The typed row is drawn without its number and there is no "Chat about this": the menu has
    // only the two options, fewer entries than the typed row's index.
    let screen = "\x1b[2J\x1b[H\x1b[?2004h ☐ Who builds\r\n\r\nWho builds the parser?\r\n\r\n  1. Me\r\n     I write it\r\n  \
                  2. You\r\n     Claude writes it\r\n❯ Both of us\r\n\r\nEnter to select · ↑/↓ to navigate · Esc to cancel";
    f.screen(screen, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty(), "no Enter");
    assert_eq!(f.chat().question.error, Some(NOT_TYPED));
}

/// The native /model picker (its rows to confirm in a live session).
fn picker(highlight: usize) -> String {
    let choices = ["Default (recommended)  Opus 5.5", "Sonnet  Sonnet 5.5", "Haiku  Haiku 5.5"];
    let mut rows =
        vec!["\x1b[2J\x1b[H Select model".to_owned(), " Switch between Claude models.".to_owned(), String::new()];
    for (i, choice) in choices.iter().enumerate() {
        let mark = if i == highlight { "❯" } else { " " };
        rows.push(format!(" {mark} {}. {choice}", i + 1));
    }
    rows.push(String::new());
    rows.push(" Enter to confirm · Esc to exit".to_owned());
    rows.join("\r\n")
}

impl Fixture {
    /// Nothing pending: a menu the user opened with a command.
    fn idle() -> Self {
        let mut f = Self::new(vec![]);
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.items.clear();
        pane.model.chat.pending = None;
        pane.model.chat.latest = Some((AT, claude_switch_core::transcript::ChatPhase::EndTurn));
        f
    }
}

#[test]
fn a_cli_menu_is_answered_from_its_card_and_keeps_the_drawer_closed() {
    let mut f = Fixture::idle();
    let now = Instant::now();
    f.screen(&picker(0), now);
    f.sync();
    let menu = f.chat().question.menu.clone().expect("a menu card");
    assert_eq!(menu.title, "Switch between Claude models.");
    assert_eq!(menu.choices.len(), 3);
    assert!(menu.esc);
    assert_eq!(f.decide(now), Some(Reason::Menu));
    assert_eq!(f.chat().drawer, Drawer::Closed);

    assert!(press(f.tab(), now, Hit::Option(2)));
    assert_eq!(f.writes(), [down(2)]);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "not moved yet");
    f.screen(&picker(2), now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // The menu closed: the step ends at once, without waiting for the deadline.
    f.screen("\x1b[2J\x1b[H\x1b[?2004h❯ ", now);
    assert!(advance(f.tab(), now, true));
    assert!(f.chat().question.step.is_none() && f.chat().question.menu.is_none());
    assert!(f.chat().question.error.is_none());

    // Other choices by the time the highlight moved: nothing more is written.
    let mut f = Fixture::idle();
    f.screen(&picker(0), now);
    press(f.tab(), now, Hit::Option(1));
    f.writes();
    f.screen(&picker(1).replace("Sonnet  Sonnet 5.5", "Sonnet  Sonnet 4.6"), now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(CHANGED));
}

/// A settings menu whose rows toggle and stay open (its look to confirm in a live session).
fn toggles(highlight: usize, verbose: bool) -> String {
    let state = |on: bool| if on { "✔ on" } else { "off" };
    let choices = [format!("Verbose output  {}", state(verbose)), format!("Auto-compact  {}", state(true))];
    let mut rows = vec!["\x1b[2J\x1b[H Settings".to_owned(), String::new()];
    for (i, choice) in choices.iter().enumerate() {
        let mark = if i == highlight { "❯" } else { " " };
        rows.push(format!(" {mark} {}. {choice}", i + 1));
    }
    rows.push(String::new());
    rows.push(" Enter to toggle · Esc to close".to_owned());
    rows.join("\r\n")
}

#[test]
fn a_toggle_that_keeps_its_menu_open_is_done_once_its_row_changed() {
    let mut f = Fixture::idle();
    let now = Instant::now();
    f.screen(&toggles(0, false), now);
    f.sync();
    assert!(f.chat().question.menu.is_some());
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.screen(&toggles(0, true), now);
    assert!(advance(f.tab(), now, true));
    assert!(f.chat().question.step.is_none());
    assert_eq!(f.chat().question.error, None);
    assert_eq!(f.chat().drawer, Drawer::Closed);
    f.sync();
    assert!(f.chat().question.menu.as_ref().unwrap().choices[0].ends_with("✔ on"), "the card shows the new state");

    // Nothing changed by the deadline: that is still a failure.
    assert!(press(f.tab(), now, Hit::Option(0)));
    f.writes();
    f.screen(&toggles(0, true), now);
    advance(f.tab(), now + RESULT, true);
    assert_eq!(f.chat().question.error, Some(NOT_CLOSED));
}

#[test]
fn a_menu_without_numbered_rows_is_shown_read_only_and_an_old_one_is_ignored() {
    let mut f = Fixture::idle();
    let now = Instant::now();
    f.screen("\x1b[2J\x1b[H Settings\r\n  Theme  Dark\r\n  Verbose  false\r\n\r\n Esc to cancel", now);
    f.sync();
    let menu = f.chat().question.menu.clone().expect("a read-only card");
    assert!(menu.choices.is_empty());
    assert_eq!(menu.rows, ["Settings", "Theme Dark", "Verbose false"]);
    assert!(!press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());

    let mut f = Fixture::idle();
    f.screen(&format!("{}\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\x1b[?2004h❯ ", picker(0)), now);
    f.sync();
    assert!(f.chat().question.menu.is_none(), "a menu far above the input is old output");
}

impl Fixture {
    /// A screen recorded from Claude Code, as newer output.
    fn show(&mut self, fixture: &str, now: Instant) {
        self.tab().term.screen = screens::recorded::recorded(fixture);
        self.chat().output(now, true, false);
    }

    /// A background agent the transcript knows, not known to have finished.
    fn agent(&mut self, description: &str) {
        let pane = self.tab().pane.as_mut().unwrap();
        pane.model.agents.push(claude_switch_core::transcript::Subagent {
            id: format!("a-{description}"),
            agent_type: Some("general-purpose".into()),
            description: Some(description.into()),
            ..Default::default()
        });
    }
}

const PING: &str = "ping -n 40 127.0.0.1";

#[test]
fn recorded_background_screens_read_as_offered_and_moved() {
    use screens::recorded::*;
    let hint = recorded(BG_HINT);
    assert!(screens::background_hint(&hint, "Bash", PING));
    assert!(!screens::background_hint(&hint, "Bash", "ping -n 41 127.0.0.1"), "another command");
    assert!(!screens::background_hint(&hint, "PowerShell", PING), "another tool");
    assert!(!screens::backgrounded(&hint, "Bash", PING));
    let moved = recorded(BG_MOVED);
    assert!(screens::backgrounded(&moved, "Bash", PING));
    assert!(!screens::background_hint(&moved, "Bash", PING));
    // The hint row of the input box offers the agent list, but no shell command is offered there.
    assert!(!screens::background_hint(&recorded(AGENTS_IDLE), "Bash", PING));
}

#[test]
fn run_in_background_is_offered_only_under_its_calls_hint_and_ends_once_it_moved() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::tool(PING);
    f.show(REWIND_IDLE, now);
    f.sync();
    assert!(f.chat().question.background.is_none(), "no hint, no button");
    assert!(press(f.tab(), now, Hit::Background));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(background::NO_HINT));

    let mut f = Fixture::tool(PING);
    f.show(BG_HINT, now);
    f.sync();
    assert_eq!(f.chat().question.background.as_ref().map(|b| b.command.as_str()), Some(PING));
    assert!(press(f.tab(), now, Hit::Background));
    assert_eq!(f.writes(), [b"\x02".to_vec()]);
    press(f.tab(), now, Hit::Background);
    assert!(f.writes().is_empty(), "one at a time");
    assert_eq!(f.chat().question.error, Some(WAITING));
    advance(f.tab(), now, true);
    assert!(f.chat().question.background_step.is_some(), "the same screen proves nothing");
    f.show(BG_MOVED, now);
    advance(f.tab(), now, true);
    assert!(f.chat().question.background_step.is_none() && f.chat().question.error.is_none());

    // The hint stays: the CLI did not take it.
    let mut f = Fixture::tool(PING);
    f.show(BG_HINT, now);
    press(f.tab(), now, Hit::Background);
    f.show(BG_HINT, now);
    advance(f.tab(), now + STEP, true);
    assert_eq!(f.chat().question.error, Some(background::NOT_BACKGROUND));

    // The call ended meanwhile: nothing to wait for.
    let mut f = Fixture::tool(PING);
    f.show(BG_HINT, now);
    press(f.tab(), now, Hit::Background);
    f.resolve();
    advance(f.tab(), now, true);
    assert!(f.chat().question.background_step.is_none() && f.chat().question.error.is_none());

    // Two calls pending: the hint may be for either.
    let mut f = Fixture::tool(PING);
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model
        .items
        .insert(ItemId { offset: AT - 1, block: 0 }, Item { kind: shell("toolu_0", "cargo build"), timestamp: None });
    f.show(BG_HINT, now);
    f.sync();
    assert!(f.chat().question.background.is_none());
}

#[test]
fn a_ctrl_b_in_a_hidden_tab_still_ends() {
    use screens::recorded::*;
    let mut f = Fixture::tool(PING);
    let now = Instant::now();
    f.show(BG_HINT, now);
    f.sync();
    assert!(press(f.tab(), now, Hit::Background));
    assert!(f.chat().waiting().is_some(), "chat work, so a hidden tab progresses too");
    let id = f.tab;
    assert!(f.app.tabs.activate(crate::tabs::SESSIONS));
    f.app.progress_chat_tabs(now + STEP, true);
    let chat = &f.app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat;
    assert!(chat.question.background_step.is_none());
}

#[test]
fn recorded_agent_lists_read_with_their_keys_and_states() {
    use screens::recorded::*;
    use screens::{AgentState, ListKeys};
    let list = |fixture: &str| screens::agent_list(&recorded(fixture));
    let idle = list(AGENTS_IDLE).expect("the list under the idle input");
    assert_eq!((idle.keys, idle.highlight), (ListKeys::Input, None));
    assert_eq!(idle.names(), [("main", ""), ("general-purpose", "First pinger"), ("general-purpose", "Second pinger")]);
    assert_eq!(idle.rows[1].state, AgentState::Running);
    assert!(crate::view::chat::submission::screen::clean_prompt(&recorded(AGENTS_IDLE)));
    let shown = |fixture: &str| list(fixture).map(|l| (l.keys, l.highlight));
    assert_eq!(shown(AGENTS_OPEN), Some((ListKeys::Select, Some(0))));
    assert_eq!(shown(AGENTS_FIRST), Some((ListKeys::Stop, Some(1))));
    assert_eq!(shown(AGENTS_SECOND), Some((ListKeys::Stop, Some(2))));
    assert_eq!(shown(AGENTS_STOPPED), Some((ListKeys::Clear, Some(2))));
    assert_eq!(list(AGENTS_STOPPED).unwrap().rows[2].state, AgentState::Stopped);
    assert!(!crate::view::chat::submission::screen::clean_prompt(&recorded(AGENTS_OPEN)), "the list has the keys");
    // After a stop the hint row offers "↓ to resume subagent": not the list Chat drives.
    assert_eq!(shown(AGENTS_CLOSED), None);
    assert!(crate::view::chat::submission::screen::clean_prompt(&recorded(AGENTS_CLOSED)));
    // Mid-turn, with a shell command running too.
    let shell = list(AGENTS_SHELL).expect("the list while a turn runs");
    assert_eq!((shell.keys, shell.rows.len()), (ListKeys::Input, 2));
    assert!(list(BG_HINT).is_none() && list(REWIND_IDLE).is_none());
}

/// The terminal's agent list says which agents run and which were stopped; the input with no list
/// under it says none is listed, and a screen that covers the input says nothing.
#[test]
fn the_agent_list_tells_running_and_stopped_agents_by_their_transcript_ids() {
    use crate::view::agent_status::{Listed, State};
    use screens::recorded::*;
    let mut f = Fixture::idle();
    f.agent("First pinger");
    f.agent("Second pinger");
    let listed = |f: &mut Fixture, fixture: &str| {
        let pane = f.tab().pane.as_ref().unwrap();
        super::listed_agents(&pane.model, &recorded(fixture))
    };
    let running = std::collections::BTreeMap::from([
        ("a-First pinger".into(), Listed::Running),
        ("a-Second pinger".into(), Listed::Running),
    ]);
    assert_eq!(listed(&mut f, AGENTS_IDLE), Some(running.clone()));
    assert_eq!(listed(&mut f, AGENTS_SECOND), Some(running.clone()), "highlighted, still running");
    let stopped = listed(&mut f, AGENTS_STOPPED).unwrap();
    assert_eq!(stopped.get("a-Second pinger"), Some(&Listed::Stopped));
    assert_eq!(listed(&mut f, PROMPT_IDLE), Some(Default::default()), "no list under the input");
    assert_eq!(listed(&mut f, ASK_SINGLE), None, "a question covers the input");
    // Read while syncing, for every place agents show; a covered screen keeps the last reading.
    let now = Instant::now();
    f.show(AGENTS_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    let pane = f.tab().pane.as_ref().unwrap();
    assert!(pane.model.agents.iter().all(|a| pane.model.agent_status(a).state == State::Running));
    // Twice in the transcript: no row can say which one it is.
    f.agent("First pinger");
    assert!(!listed(&mut f, AGENTS_IDLE).unwrap().contains_key("a-First pinger"));
}

/// Session view (Chat off) shows the same agents: the terminal's list is read there too, so an
/// agent it shows running does not read "Unknown" once its transcript goes quiet (owner,
/// 2026-12-16).
#[test]
fn the_agent_list_is_read_with_chat_off_too() {
    use crate::view::agent_status::State;
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("First pinger");
    f.agent("Second pinger");
    f.chat().enabled = false;
    let states = |f: &mut Fixture| {
        let pane = f.tab().pane.as_ref().unwrap();
        pane.model.agents.iter().map(|a| pane.model.agent_status(a).state).collect::<Vec<_>>()
    };
    assert_eq!(states(&mut f), [State::Unknown, State::Unknown], "quiet files alone tell nothing");
    f.show(AGENTS_IDLE, now);
    assert!(f.app.progress_chat_tabs(now, true), "the shown tab repaints");
    assert_eq!(states(&mut f), [State::Running, State::Running]);
    assert!(f.writes().is_empty(), "read only");
    // The input with no list under it clears what the list said, as in Chat.
    f.show(PROMPT_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    assert_eq!(states(&mut f), [State::Unknown, State::Unknown]);
}

/// Review (2026-12-17): a Running row read from the list gives way to newer evidence of an end.
/// After a stop the list stays under the hint "↓ to resume subagent", which is read for its rows;
/// a screen that cannot be read keeps the last rows, but an end recorded since the row turned
/// Running outranks it, also for the gates. A row that turns Running again wins (resumed).
#[test]
fn a_running_row_gives_way_to_a_later_stop_or_end() {
    use claude_switch_core::transcript::{AgentEnd, EndSource};
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("First pinger");
    f.agent("Second pinger");
    f.chat().enabled = false;
    let states = |f: &mut Fixture| {
        let pane = f.tab().pane.as_ref().unwrap();
        pane.model.agents.iter().map(|a| pane.model.agent_status(a).word).collect::<Vec<_>>()
    };
    let holds = |f: &mut Fixture| {
        let pane = f.tab().pane.as_ref().unwrap();
        pane.model.agents.iter().map(|a| pane.model.agent_holds(a)).collect::<Vec<_>>()
    };
    f.show(AGENTS_IDLE, now);
    f.app.progress_chat_tabs(now, true);
    assert_eq!(states(&mut f), ["Running", "Running"]);
    f.show(AGENTS_CLOSED, now);
    f.app.progress_chat_tabs(now + STEP, true);
    assert_eq!(states(&mut f), ["Running", "Stopped"], "the list under the resume hint");
    assert_eq!(holds(&mut f), [true, false]);
    // A question covers the input: the rows stand, until the first agent's end is recorded.
    f.show(ASK_SINGLE, now);
    f.app.progress_chat_tabs(now + STEP * 2, true);
    assert_eq!(states(&mut f), ["Running", "Stopped"]);
    f.tab().pane.as_mut().unwrap().model.agents[0].end = Some((AgentEnd::Failed, EndSource::Notification));
    assert_eq!(states(&mut f), ["Failed", "Stopped"]);
    assert_eq!(holds(&mut f), [false, false]);
    // The same Running row read again once the question is gone is no newer than that end; the
    // second row turned running again, which is.
    f.show(AGENTS_IDLE, now);
    f.app.progress_chat_tabs(now + STEP * 3, true);
    assert_eq!(states(&mut f), ["Failed", "Running"]);
    // A row that turns running again after the list was gone is newer than the end (resumed).
    f.show(PROMPT_IDLE, now);
    f.app.progress_chat_tabs(now + STEP * 3, true);
    f.show(AGENTS_IDLE, now);
    f.app.progress_chat_tabs(now + STEP * 3, true);
    assert_eq!(states(&mut f), ["Running", "Running"]);
    // Re-check of 94c80dfa: once the row reads Running, other output (a title spinner) redrawing
    // the same rows is no newer evidence than an end recorded since.
    f.tab().pane.as_mut().unwrap().model.agents[0].end = Some((AgentEnd::Finished, EndSource::Notification));
    f.chat().output(now, true, false);
    f.app.progress_chat_tabs(now + STEP * 4, true);
    assert_eq!(states(&mut f), ["Finished", "Running"]);
    assert_eq!(holds(&mut f), [false, true]);
}

/// Review (2026-12-17): the list is parsed again only when the terminal drew something or the
/// agents changed, and never for a session with no agents (it ran on every chat tick: pointer
/// moves, animation wakes).
#[test]
fn the_agent_list_is_read_once_per_screen_and_not_without_agents() {
    use screens::recorded::*;
    let now = Instant::now();
    for chat in [false, true] {
        let mut f = Fixture::idle();
        f.chat().enabled = chat;
        f.show(AGENTS_IDLE, now);
        for i in 0..3 {
            f.app.progress_chat_tabs(now + STEP * i, true);
        }
        assert_eq!(f.chat().list_reads, 0, "no agents, nothing read (Chat {chat})");
        f.agent("First pinger");
        f.agent("Second pinger");
        for i in 3..6 {
            f.app.progress_chat_tabs(now + STEP * i, true);
        }
        assert_eq!(f.chat().list_reads, 1, "one read for one screen (Chat {chat})");
        f.agent("Third pinger");
        f.app.progress_chat_tabs(now + STEP * 6, true);
        assert_eq!(f.chat().list_reads, 2, "the agents changed (Chat {chat})");
        f.show(AGENTS_CLOSED, now);
        f.app.progress_chat_tabs(now + STEP * 7, true);
        f.app.progress_chat_tabs(now + STEP * 8, true);
        assert_eq!(f.chat().list_reads, 3, "the screen changed (Chat {chat})");
    }
}

#[test]
fn stop_agent_walks_the_list_one_checked_key_at_a_time() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.show(AGENTS_IDLE, now);
    f.sync();
    assert!(f.chat().question.agents.is_empty(), "the transcript does not know these agents");
    f.agent("First pinger");
    f.agent("Second pinger");
    f.sync();
    let offered: Vec<_> = f.chat().question.agents.iter().map(|a| (a.description.clone(), a.row)).collect();
    assert_eq!(offered, [("First pinger".to_owned(), 1), ("Second pinger".to_owned(), 2)]);
    assert!(f.chat().question.menu.is_none());

    assert!(press(f.tab(), now, Hit::StopAgent(1)));
    assert_eq!(f.writes(), [down(1)]);
    assert!(f.chat().waiting().is_some(), "the composer waits meanwhile");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the same screen proves nothing");
    f.show(AGENTS_OPEN, now);
    advance(f.tab(), now, false);
    assert!(f.writes().is_empty(), "no write while the window does not allow one");
    assert!(f.chat().question.menu.is_none(), "the list is driven, not shown as a menu card");
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [down(1)]);
    f.show(AGENTS_FIRST, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [down(1)], "one row at a time, past the first agent");
    f.show(AGENTS_SECOND, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"x".to_vec()]);
    f.show(AGENTS_STOPPED, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(AGENTS_CLOSED, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert!(f.chat().question.agent_step.is_none() && f.chat().question.error.is_none());
    assert!(f.chat().waiting().is_none());
}

#[test]
fn stop_agent_stops_when_the_screen_shows_anything_else() {
    use screens::recorded::*;
    let now = Instant::now();
    let start = |f: &mut Fixture| {
        f.agent("First pinger");
        f.agent("Second pinger");
        f.show(AGENTS_IDLE, now);
        f.sync();
    };
    // The list did not open: no more keys, a notice and the drawer.
    let mut f = Fixture::idle();
    start(&mut f);
    press(f.tab(), now, Hit::StopAgent(0));
    f.writes();
    f.show(REWIND_IDLE, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    advance(f.tab(), now + STEP, true);
    assert_eq!(f.chat().question.error, Some(background::NO_LIST));
    assert_eq!(f.chat().drawer, Drawer::Manual);
    assert!(f.chat().question.agent_step.is_none());

    // The highlight landed elsewhere than the next row.
    let mut f = Fixture::idle();
    start(&mut f);
    press(f.tab(), now, Hit::StopAgent(0));
    f.writes();
    f.show(AGENTS_SECOND, now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty(), "never x on another agent");
    assert_eq!(f.chat().question.error, Some(background::NO_LIST));

    // x did not stop it.
    let mut f = Fixture::idle();
    start(&mut f);
    press(f.tab(), now, Hit::StopAgent(1));
    for screen in [AGENTS_OPEN, AGENTS_FIRST, AGENTS_SECOND] {
        f.show(screen, now);
        advance(f.tab(), now, true);
    }
    assert_eq!(f.writes().last(), Some(&b"x".to_vec()));
    f.show(AGENTS_SECOND, now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(background::NOT_STOPPED));

    // The agent the card offers is gone from the list by the click: nothing is written.
    let mut f = Fixture::idle();
    start(&mut f);
    f.tab().term.screen = recorded(AGENTS_CLOSED);
    assert!(press(f.tab(), now, Hit::StopAgent(1)));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(background::NO_AGENT));

    // An agent known to have finished, or one the transcript holds twice, is not offered.
    let mut f = Fixture::idle();
    start(&mut f);
    f.tab().pane.as_mut().unwrap().model.agents[0].end = Some(FINISHED);
    f.agent("Second pinger");
    f.sync();
    assert!(f.chat().question.agents.is_empty());
}

#[test]
fn esc_leaves_a_menu_or_declines_a_prompt_only_while_the_screen_shows_it() {
    let now = Instant::now();
    // A menu, readable or not: Esc, then done once the menu is gone.
    for screen in [picker(0), "\x1b[2J\x1b[H Settings\r\n  Theme  Dark\r\n\r\n Esc to cancel".to_owned()] {
        let mut f = Fixture::idle();
        f.screen(&screen, now);
        assert!(press(f.tab(), now, Hit::Escape));
        assert_eq!(f.writes(), [ESC.to_vec()]);
        assert!(!press(f.tab(), now, Hit::Escape), "one step at a time");
        f.screen("\x1b[2J\x1b[H\x1b[?2004h❯ ", now);
        advance(f.tab(), now, true);
        assert!(f.chat().question.step.is_none() && f.chat().question.error.is_none());
    }

    // A footer without Esc: nothing is written.
    let mut f = Fixture::idle();
    f.screen(&picker(0).replace("Enter to confirm · Esc to exit", "Enter to select"), now);
    press(f.tab(), now, Hit::Escape);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NO_ESC));

    // The pending call's permission prompt: Esc declines it.
    let mut f = Fixture::tool("cargo test --workspace");
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);

    // Another call's prompt is the screen's own card: Esc declines what that card shows.
    let mut f = Fixture::tool("cargo test --workspace");
    f.screen(&prompt("rm -rf target", 0, None), now);
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);
    assert!(
        matches!(f.chat().question.step.as_ref().map(|s| &s.subject), Some(Subject::Prompt(p)) if p.rows[1] == "  rm -rf target")
    );
    // A question the screen does not show: nothing.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen("\x1b[?2004h❯ ", now);
    press(f.tab(), now, Hit::Escape);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NOT_SHOWN));
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(1, None), now);
    press(f.tab(), now, Hit::Escape);
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn words_in_the_conversation_above_a_menu_do_not_make_it_a_permission_prompt() {
    // Claude's last message asked something; then the user opened a picker. The CLI draws its
    // menus under a rule, so only the rows below the nearest rule are the menu's own.
    let mut f = Fixture::idle();
    let now = Instant::now();
    let above = "\x1b[2J\x1b[H● Do you want to keep the old parser? Would you like to see the diff?\r\n\r\n";
    let rule = "────────────────────\r\n";
    f.screen(&format!("{above}{rule}{}", picker(0).replace("\x1b[2J\x1b[H", "")), now);
    assert!(!screens::permission_like(&f.tab().term.screen));
    f.sync();
    assert_eq!(f.chat().question.menu.as_ref().map(|m| m.choices.len()), Some(3), "the picker's card");
    assert_eq!(f.decide(now), Some(Reason::Menu));
    assert_eq!(f.chat().drawer, Drawer::Closed);

    // The prompt's own rows still count, with or without a rule above them.
    for rule in [rule, ""] {
        let odd = prompt("cargo test --workspace", 0, None).replace(" Do you want to proceed?", " Proceed?");
        let mut f = Fixture::tool("cargo test --workspace");
        f.screen(&format!("{above}{rule}{}", odd.replace("\x1b[2J\x1b[H", "")), now);
        assert!(screens::permission_like(&f.tab().term.screen), "Tab to amend is in its footer");
        let asks = picker(0).replace(" Switch between Claude models.", " Do you want to switch models?");
        let mut f = Fixture::idle();
        f.screen(&format!("\x1b[2J\x1b[H{rule}{}", asks.replace("\x1b[2J\x1b[H", "")), now);
        assert!(screens::permission_like(&f.tab().term.screen), "the question is the menu's own row");
    }
}

#[test]
fn a_queued_draft_stays_queued_while_a_cards_keys_are_on_their_way() {
    // The turn ended and the menu closed, but the card's answer is not known to have landed yet
    // (no window focus, so nothing newer was read). The queue must neither send past it nor be
    // dropped without a word.
    let mut f = Fixture::idle();
    let now = Instant::now();
    f.chat().demo_progress = true;
    f.screen(&picker(0), now);
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.tab().term.feed("\x1b[2J\x1b[H\x1b[?2004h❯ ".as_bytes());
    f.chat().editor.set("next message".into());
    f.chat().queue_draft(0);
    AppState::advance_submission(f.tab(), now, false);
    AppState::advance_submission(f.tab(), now, true);
    assert!(f.chat().question.step.is_some(), "the answer is still in flight");
    assert!(f.writes().is_empty());
    assert!(f.chat().queue.is_some(), "still queued");

    // Once the screen shows the menu gone, the step ends and the draft goes.
    f.screen("\x1b[2J\x1b[H\x1b[?2004h❯ ", now);
    AppState::advance_submission(f.tab(), now, true);
    AppState::advance_submission(f.tab(), now, true);
    assert!(f.chat().question.step.is_none());
    assert!(f.chat().queue.is_none() && f.chat().editor.text.is_empty(), "sent");
}

#[test]
fn the_busy_notice_goes_once_the_other_keys_have_gone_even_with_a_draft_queued() {
    let mut f = Fixture::tool("cargo test --workspace");
    let now = Instant::now();
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.chat().editor.set("next message".into());
    f.chat().queue_draft(0);
    f.sync();
    let shell = background::Shell { item: ItemId { offset: AT, block: 0 }, tool: "Bash".into(), command: "x".into() };
    f.chat().question.background_step = Some((shell, now + STEP, 0));
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(WAITING));
    f.chat().question.background_step = None;
    f.sync();
    assert_eq!(f.chat().question.error, None, "the queued draft is no key on its way");
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn a_question_worded_like_a_permission_prompt_never_opens_the_drawer_for_a_tick() {
    // "Do you want to …" is how Claude often asks. The gate must know the question card answers
    // this menu before it judges the screen, in the same tick the call and the menu appear.
    let mut q = question(false);
    q.question = "Do you want to build the parser?".into();
    let mut f = Fixture::new(vec![q]);
    let now = Instant::now();
    f.app.tabs.active = Some(f.tab);
    f.screen(&menu(0, None).replace("Who builds the parser?", "Do you want to build the parser?"), now);
    assert!(screens::permission_like(&f.tab().term.screen), "the look-alike rule alone would refuse it");
    f.app.progress_chat_tabs(now, true);
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert_ne!(f.chat().reason, Some(Reason::Permission));
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

fn fruits() -> Question {
    let option =
        |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
    Question {
        header: "Fruits".into(),
        question: "Which fruits do you like?".into(),
        options: vec![option("Apple"), option("Pear"), option("Plum")],
        multi_select: true,
    }
}

fn size() -> Question {
    let option =
        |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
    Question {
        header: "Size".into(),
        question: "Which size?".into(),
        options: vec![option("Small"), option("Large")],
        multi_select: false,
    }
}

fn speed() -> Question {
    let option =
        |label: &str| QuestionOption { label: label.into(), description: String::new(), preview: String::new() };
    let options = vec![option("Slow"), option("Fast")];
    Question { header: "Speed".into(), question: "Which speed?".into(), options, multi_select: false }
}

/// Question `at` of a form as Claude Code 2.1.332 draws it (see the recorded `form_*` screens):
/// the tab row, the question, its entries with boxes for a multi-select, the unnumbered Next or
/// Submit row, a rule, "Chat about this". `cursor` counts the rows the arrow keys walk.
fn form_screen(questions: &[Question], at: usize, cursor: usize, marks: &[bool], typed: Option<&str>) -> String {
    let q = &questions[at];
    let rule = "─".repeat(40);
    let tabs: Vec<String> = questions.iter().map(|q| format!("☐ {}", q.header)).collect();
    let mut rows = vec![format!("\x1b[2J\x1b[H\x1b[?2004h{rule}"), format!("←  {}  ✔ Submit  →", tabs.join("  "))];
    rows.extend([String::new(), q.question.clone(), String::new()]);
    let mark = |i: usize| if i == cursor { "❯" } else { " " };
    let n = q.options.len();
    for (i, option) in q.options.iter().enumerate() {
        let tick = if q.multi_select { if marks[i] { "[✔] " } else { "[ ] " } } else { "" };
        rows.push(format!("{} {}. {tick}{}", mark(i), i + 1, option.label));
    }
    let other = match (q.multi_select, typed) {
        (true, Some(text)) => format!("[✔] {text}"),
        (true, None) => "[ ] Type something".to_owned(),
        (false, Some(text)) => text.to_owned(),
        (false, None) => "Type something.".to_owned(),
    };
    rows.push(format!("{} {}. {other}", mark(n), n + 1));
    let mut chat = n + 1;
    if q.multi_select {
        let label = if at + 1 < questions.len() { "Next" } else { "Submit" };
        rows.push(format!("{}    {label}", mark(n + 1)));
        chat += 1;
    }
    rows.push(rule);
    rows.push(format!("{} {}. Chat about this", mark(chat), n + 2));
    rows.push(String::new());
    rows.push("Enter to select · Tab/Arrow keys to navigate · Esc to cancel".to_owned());
    rows.join("\r\n")
}

/// The review after a form's last question, as recorded: no footer.
fn review_screen(questions: &[Question], answers: &[&str], highlight: usize) -> String {
    let tabs: Vec<String> = questions.iter().map(|q| format!("☒ {}", q.header)).collect();
    let mut rows = vec![
        format!("\x1b[2J\x1b[H{}", "─".repeat(40)),
        format!("←  {}  ✔ Submit  →", tabs.join("  ")),
        String::new(),
        "Review your answers".to_owned(),
        String::new(),
    ];
    for (q, answer) in questions.iter().zip(answers) {
        rows.push(format!(" ● {}", q.question));
        rows.push(format!("   → {answer}"));
    }
    rows.push(String::new());
    for (i, entry) in ["Submit answers", "Cancel"].iter().enumerate() {
        rows.push(format!("{} {}. {entry}", if i == highlight { "❯" } else { " " }, i + 1));
    }
    rows.join("\r\n")
}

impl Fixture {
    /// Feeds the screen, advances once, and returns what was written.
    fn step(&mut self, screen: &str, now: Instant) -> Vec<Vec<u8>> {
        self.screen(screen, now);
        advance(self.tab(), now, true);
        self.writes()
    }
}

#[test]
fn a_form_is_answered_question_by_question_and_submitted_only_once_the_review_matches() {
    let qs = [fruits(), size()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    let (none, f_t_t) = ([false; 3], [false, true, true]);
    f.screen(&form_screen(&qs, 0, 0, &none, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT), "a form is answered from the card");

    // Picks stay in the card: nothing is written before Submit.
    assert!(press(f.tab(), now, Hit::FormOption(0, 1)));
    assert!(press(f.tab(), now, Hit::FormOption(0, 2)));
    f.chat().question.form.fields[0].set_text("Kiwi");
    assert!(press(f.tab(), now, Hit::Submit));
    assert_eq!(f.chat().question.error, Some(UNANSWERED), "the size is not answered yet");
    assert_eq!(f.chat().question.form.missing, [false, true], "the unanswered question is marked");
    assert!(f.chat().question.form.fields[1].text().is_empty());
    assert!(press(f.tab(), now, Hit::FormOption(1, 1)));
    assert_eq!(f.chat().question.form.fields[0].text(), "Kiwi", "each question keeps its text");
    assert_eq!(f.chat().question.form.missing, [false, false]);
    assert!(f.writes().is_empty());

    assert!(press(f.tab(), now, Hit::Submit));
    assert_eq!(f.writes(), [down(1)], "to Pear; nothing is pre-selected");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the screen has not moved yet");
    assert_eq!(f.step(&form_screen(&qs, 0, 1, &none, None), now), [b"\r".to_vec()], "tick Pear");
    assert!(f.step(&form_screen(&qs, 0, 1, &none, None), now).is_empty(), "a repaint without the tick: no more keys");
    assert_eq!(f.step(&form_screen(&qs, 0, 1, &[false, true, false], None), now), [down(1)]);
    assert_eq!(f.step(&form_screen(&qs, 0, 2, &[false, true, false], None), now), [b"\r".to_vec()]);
    assert_eq!(f.step(&form_screen(&qs, 0, 2, &f_t_t, None), now), [down(1)]);
    assert_eq!(f.step(&form_screen(&qs, 0, 3, &f_t_t, None), now), [b"Kiwi".to_vec()]);
    assert!(f.step(&form_screen(&qs, 0, 3, &f_t_t, None), now).is_empty(), "not typed yet");
    assert_eq!(f.step(&form_screen(&qs, 0, 3, &f_t_t, Some("Kiwi")), now), [down(1)], "to Next");
    assert_eq!(f.step(&form_screen(&qs, 0, 4, &f_t_t, Some("Kiwi")), now), [b"\r".to_vec()]);
    assert!(f.step(&form_screen(&qs, 0, 4, &f_t_t, Some("Kiwi")), now).is_empty(), "the next question first");
    assert_eq!(f.step(&form_screen(&qs, 1, 0, &[], None), now), [down(1)]);
    assert_eq!(f.step(&form_screen(&qs, 1, 1, &[], None), now), [b"\r".to_vec()]);
    let review = review_screen(&qs, &["Pear, Plum, Kiwi", "Large"], 0);
    assert_eq!(f.step(&review, now), [b"\r".to_vec()], "Submit answers");
    assert!(f.chat().question.step.is_some(), "waits for the call to resolve");
    f.resolve();
    assert!(advance(f.tab(), now, true));
    assert!(f.chat().question.step.is_none() && f.chat().question.error.is_none());
}

#[test]
fn a_review_that_differs_from_the_cards_answers_is_never_submitted() {
    let qs = [size(), speed()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 0, &[], None), now);
    press(f.tab(), now, Hit::FormOption(0, 1));
    press(f.tab(), now, Hit::FormOption(1, 0));
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.writes(), [down(1)]);
    assert_eq!(f.step(&form_screen(&qs, 0, 1, &[], None), now), [b"\r".to_vec()]);
    assert_eq!(f.step(&form_screen(&qs, 1, 0, &[], None), now), [b"\r".to_vec()], "Slow is highlighted already");
    // The terminal recorded Small: no Enter on "Submit answers", ever.
    assert!(f.step(&review_screen(&qs, &["Small", "Slow"], 0), now).is_empty());
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(REVIEW_DIFFERS));
    assert_eq!(f.chat().drawer, Drawer::Manual);

    // The highlight on Cancel is moved up first, and Enter follows only once it shows there.
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 1, &[], None), now);
    press(f.tab(), now, Hit::FormOption(0, 1));
    press(f.tab(), now, Hit::FormOption(1, 0));
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert_eq!(f.step(&form_screen(&qs, 1, 0, &[], None), now), [b"\r".to_vec()]);
    let up = mdshared_term::input::encode_key(mdshared_term::Key::Up, mdshared_term::Mods::NONE, &Default::default());
    assert_eq!(f.step(&review_screen(&qs, &["Large", "Slow"], 1), now), [up]);
    assert_eq!(f.step(&review_screen(&qs, &["Large", "Slow"], 0), now), [b"\r".to_vec()]);
}

#[test]
fn a_form_stops_when_the_terminal_does_not_follow() {
    let qs = [fruits(), size()];
    let now = Instant::now();
    let answered = |f: &mut Fixture| {
        press(f.tab(), now, Hit::FormOption(0, 0));
        press(f.tab(), now, Hit::FormOption(1, 0));
    };

    // A box that does not tick: no second Enter, then a stop that says why.
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 0, &[false; 3], None), now);
    answered(&mut f);
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Apple is highlighted: tick it");
    assert!(f.step(&form_screen(&qs, 0, 0, &[false; 3], None), now).is_empty());
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NOT_TICKED));

    // The terminal shows the second question: nothing is sent.
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 1, 0, &[], None), now);
    answered(&mut f);
    press(f.tab(), now, Hit::Submit);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(NOT_SHOWN));

    // Text typed in the terminal is never cleared or sent on.
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 0, &[true, false, false], Some("Fig")), now);
    answered(&mut f);
    press(f.tab(), now, Hit::Submit);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.error, Some(OTHER_TAKEN));

    // Enter on Next, and the next question never comes.
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 4, &[true, false, false], None), now);
    answered(&mut f);
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    advance(f.tab(), now + STEP, true);
    assert_eq!(f.chat().question.error, Some(NO_NEXT));
}

#[test]
fn a_forms_answers_are_checked_in_the_card_before_any_key() {
    let qs = [size(), fruits()];
    let now = Instant::now();
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 0, &[], None), now);
    press(f.tab(), now, Hit::FormOption(0, 0));
    f.chat().question.form.fields[0].set_text("Medium");
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.chat().question.error, Some(BOTH), "a single choice takes one answer");
    assert_eq!(f.chat().question.form.missing, [true, true]);
    press(f.tab(), now, Hit::FormOption(0, 0));
    assert_eq!(f.chat().question.form.chosen[0], [false, false], "a second click clears the choice");
    f.chat().question.form.fields[0].set_text("3 sizes");
    press(f.tab(), now, Hit::FormOption(1, 1));
    press(f.tab(), now, Hit::FormOption(1, 2));
    assert_eq!(f.chat().question.form.chosen[1], [false, true, true], "several boxes");
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.chat().question.error, Some(DIGIT_FIRST));
    assert_eq!(f.chat().question.form.missing, [true, false]);
    assert!(f.writes().is_empty());
}

#[test]
fn one_multi_select_question_goes_through_its_submit_row_and_the_review() {
    let qs = [fruits()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    let pear = [false, true, false];
    f.screen(&form_screen(&qs, 0, 1, &pear, None), now);
    press(f.tab(), now, Hit::Option(1));
    press(f.tab(), now, Hit::Submit);
    assert_eq!(f.writes(), [down(3)], "Pear is ticked already: to Submit");
    assert_eq!(f.step(&form_screen(&qs, 0, 4, &pear, None), now), [b"\r".to_vec()]);
    assert_eq!(f.step(&review_screen(&qs, &["Pear"], 0), now), [b"\r".to_vec()]);
}

#[test]
fn esc_and_chat_about_this_act_on_the_forms_question_the_screen_shows() {
    let qs = [fruits(), size()];
    let now = Instant::now();
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 1, 0, &[], None), now);
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);

    // The multi-select's Submit row sits between "Type something" and "Chat about this".
    let mut f = Fixture::new(qs.to_vec());
    f.screen(&form_screen(&qs, 0, 0, &[false; 3], None), now);
    f.chat().question.field.set_text("Let me explain");
    press(f.tab(), now, Hit::ChatAbout);
    assert_eq!(f.writes(), [down(5)]);
    assert_eq!(f.step(&form_screen(&qs, 0, 5, &[false; 3], None), now), [b"\r".to_vec()]);
    f.resolve();
    advance(f.tab(), now, true);
    assert_eq!(f.chat().editor.text, "Let me explain");
}

#[test]
fn recorded_form_screens_lead_to_the_expected_keys() {
    use screens::recorded::*;
    let screen = |fixture: &str| recorded(fixture);
    let qs = vec![fruits(), size()];
    let answers = vec![Answer { picks: vec![0, 2], text: Some("Kiwi".into()) }, Answer { picks: vec![1], text: None }];
    let run = |expect: Expect| FormRun { questions: qs.clone(), answers: answers.clone(), expect, why: "" };
    let next =
        |expect: Expect, fixture: &str| form_next(&run(expect), &screen(fixture)).map(|(key, expect, _)| (key, expect));
    let modes = Default::default();
    let down = |n: usize| {
        mdshared_term::input::encode_key(mdshared_term::Key::Down, mdshared_term::Mods::NONE, &modes).repeat(n)
    };
    let other = "[ ] Type something".to_owned();
    let shows = |cursor: usize, marks: [bool; 3], other: &str| Expect::Shows {
        at: 0,
        cursor,
        marks: marks.to_vec(),
        other: other.into(),
    };

    let shown = form_question(&screen(FORM_MULTI), &qs, 0).expect("the first question");
    assert_eq!(
        (shown.other, shown.submit, shown.chat, shown.marks.as_slice()),
        (Some(3), Some(4), Some(5), &[false; 3][..])
    );
    assert!(form_question(&screen(FORM_MULTI), &qs, 1).is_none());
    assert!(form_question(&screen(FORM_SECOND), &qs, 0).is_none(), "the second question shows");
    assert!(form_question(&screen(FORM_SECOND), &qs, 1).is_some());
    assert!(form_question(&screen(ASK_MULTI), &qs, 0).is_none(), "another form: its tabs differ");

    assert_eq!(next(Expect::Opened(0), FORM_MULTI), Ok((b"\r".to_vec(), shows(0, [true, false, false], &other))));
    assert_eq!(
        next(shows(0, [true, false, false], &other), FORM_MULTI_APPLE),
        Ok((down(2), shows(2, [true, false, false], &other)))
    );
    assert_eq!(next(shows(0, [true, false, false], &other), FORM_MULTI), Err(""), "Apple not ticked yet");
    assert_eq!(
        next(shows(2, [true, false, true], &other), FORM_MULTI_PLUM),
        Ok((down(1), shows(3, [true, false, true], &other)))
    );
    let typed = Expect::Typed { at: 0, cursor: 3, marks: vec![true, false, true], text: "Kiwi".into() };
    assert_eq!(next(shows(3, [true, false, true], &other), FORM_MULTI_TYPE), Ok((b"Kiwi".to_vec(), typed.clone())));
    assert_eq!(next(typed.clone(), FORM_MULTI_TYPE), Err(""), "the text is not there yet");
    assert_eq!(next(typed, FORM_MULTI_TYPED), Ok((down(1), shows(4, [true, false, true], "[✔] Kiwi"))));
    assert_eq!(
        next(shows(4, [true, false, true], "[✔] Kiwi"), FORM_MULTI_NEXT),
        Ok((b"\r".to_vec(), Expect::Opened(1)))
    );
    let second = Expect::Shows { at: 1, cursor: 1, marks: vec![], other: "Type something.".into() };
    assert_eq!(next(Expect::Opened(1), FORM_SECOND), Ok((down(1), second)));
    assert_eq!(next(Expect::Review(None), FORM_REVIEW), Ok((b"\r".to_vec(), Expect::Submitted)));
    assert_eq!(next(Expect::Review(None), FORM_SECOND), Err(""));

    // Two single choices (Small, Slow), then their review.
    let qs = vec![size(), speed()];
    let answers = vec![Answer { picks: vec![0], text: None }, Answer { picks: vec![0], text: None }];
    let run = |expect: Expect| FormRun { questions: qs.clone(), answers: answers.clone(), expect, why: "" };
    assert_eq!(form_next(&run(Expect::Opened(0)), &screen(ASK_TWO)).map(|n| n.1), Ok(Expect::Opened(1)));
    assert_eq!(form_next(&run(Expect::Review(None)), &screen(ASK_REVIEW)).map(|n| n.1), Ok(Expect::Submitted));
    let wrong = vec![Answer { picks: vec![1], text: None }, Answer { picks: vec![0], text: None }];
    let run = FormRun { questions: qs.clone(), answers: wrong, expect: Expect::Review(None), why: "" };
    assert_eq!(form_next(&run, &screen(ASK_REVIEW)).map(|n| n.1), Err(REVIEW_DIFFERS));

    // One multi-select question: its Submit row leads to the review.
    let qs = vec![fruits()];
    let answers = vec![Answer { picks: vec![1], text: None }];
    let run = |expect: Expect| FormRun { questions: qs.clone(), answers: answers.clone(), expect, why: "" };
    assert_eq!(form_next(&run(Expect::Opened(0)), &screen(MULTI_SUBMIT)).map(|n| n.1), Ok(Expect::Review(None)));
    assert_eq!(form_next(&run(Expect::Review(None)), &screen(MULTI_REVIEW)).map(|n| n.1), Ok(Expect::Submitted));
}

#[test]
fn enter_in_a_forms_field_moves_to_the_next_field_and_ctrl_enter_submits() {
    let qs = [size(), speed()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 1, &[], None), now);
    press(f.tab(), now, Hit::FormOption(0, 1));
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    assert!(press(f.tab(), now, Hit::FormField(0)));
    assert_eq!(f.chat().question.form.active_field, Some(0));
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert_eq!(f.chat().question.form.active_field, Some(1), "Enter advances to the next question's field");
    assert!(f.writes().is_empty());
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert!(!f.chat().question.focus && f.chat().question.form.active_field.is_none() && f.writes().is_empty());
    // Ctrl+Enter submits, checking first: the second question has no answer yet.
    let ctrl = Mods { ctrl: true, ..Default::default() };
    assert!(key(f.tab(), now, &KeyName::Enter, ctrl, None));
    assert_eq!(f.chat().question.error, Some(UNANSWERED));
    assert_eq!(f.chat().question.form.missing, [false, true]);
    assert!(f.writes().is_empty());
    press(f.tab(), now, Hit::FormOption(1, 0));
    assert!(key(f.tab(), now, &KeyName::Enter, ctrl, None));
    assert_eq!(f.writes(), [b"\r".to_vec()], "Large is highlighted: chosen");
    assert!(f.chat().question.step.is_some());
}

/// Finding #5: Enter in an Other field on a single multi-select form leaves the field without
/// submitting; submission requires explicitly focusing Submit answers (or pressing Ctrl+Enter).
#[test]
fn enter_in_an_other_field_never_submits_a_single_multi_select_form() {
    let qs = [fruits()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 0, &[false; 3], None), now);
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);

    // Click Other, type "kiwi", press plain Enter: must NOT submit before selecting Apple.
    assert!(press(f.tab(), now, Hit::FormField(0)));
    {
        let pane = f.tab().pane.as_mut().unwrap();
        assert!(text(&mut pane.chat, &pane.model, now, "kiwi"));
    }
    assert_eq!(f.chat().question.form.fields[0].text(), "kiwi");
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert!(f.writes().is_empty(), "Enter in Other must never submit");
    assert!(f.chat().question.step.is_none());
    assert!(!f.chat().question.focus && f.chat().question.focus_target.is_none());

    // A second plain Enter with nothing focused still does not submit.
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.guard_notice(), Some(ENTER_GUARD_NOTICE));

    // User ticks Apple, then Tabs to Submit answers and presses Enter: now it submits.
    assert!(press(f.tab(), now, Hit::FormOption(0, 0)));
    for _ in 0..10 {
        if f.chat().question.focus_target == Some(Hit::Submit) {
            break;
        }
        assert!(key(f.tab(), now, &KeyName::Tab, Mods::default(), None));
    }
    assert_eq!(f.chat().question.focus_target, Some(Hit::Submit));
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert_eq!(f.writes(), [b"\r".to_vec()], "Submit starts once Submit answers was focused");
    assert!(f.chat().question.step.is_some());

    // On a two-question form, Enter in Q0's Other field moves focus to Q1's Other field without
    // submitting; Enter in Q1's Other field leaves text focus without submitting.
    let two = [fruits(), size()];
    let mut f2 = Fixture::new(two.to_vec());
    f2.screen(&form_screen(&two, 0, 0, &[false; 3], None), now);
    f2.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 300.0);
    assert!(press(f2.tab(), now, Hit::FormField(0)));
    {
        let pane = f2.tab().pane.as_mut().unwrap();
        assert!(text(&mut pane.chat, &pane.model, now, "kiwi"));
    }
    assert!(key(f2.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert_eq!(f2.chat().question.focus_target, Some(Hit::FormField(1)), "Enter moves to the next Other field");
    assert_eq!(f2.chat().question.form.active_field, Some(1));
    assert!(f2.writes().is_empty());
    {
        let pane = f2.tab().pane.as_mut().unwrap();
        assert!(text(&mut pane.chat, &pane.model, now, "XL"));
    }
    assert!(key(f2.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert!(f2.writes().is_empty(), "Enter on the last Other field never submits either");
    assert!(!f2.chat().question.focus && f2.chat().question.focus_target.is_none());
}

#[test]
fn all_questions_of_a_form_appear_on_one_card_with_radios_checkboxes_other_fields_and_submit() {
    let qs = [fruits(), size()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 0, &[false; 3], None), now);
    let tab = f.tab();
    let pane = tab.pane.as_mut().unwrap();
    pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
    let parts = cards::parts(&pane.chat, &pane.model, 600.0).expect("the all-on-one-card form");

    // Both questions appear on the same card with their headers and choice controls.
    let heads: Vec<(&str, bool)> = parts
        .iter()
        .filter_map(|p| match p {
            cards::Part::QuestionHead { header, multi_select, .. } => Some((header.as_str(), *multi_select)),
            _ => None,
        })
        .collect();
    assert_eq!(heads, [("Fruits", true), ("Size", false)]);

    let kinds: Vec<cards::ChoiceKind> = parts
        .iter()
        .filter_map(|p| match p {
            cards::Part::Choices { kind, .. } => Some(*kind),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, [cards::ChoiceKind::Check, cards::ChoiceKind::Radio]);

    let fields: Vec<usize> = parts
        .iter()
        .filter_map(|p| match p {
            cards::Part::FormField { question, .. } => Some(*question),
            _ => None,
        })
        .collect();
    assert_eq!(fields, [0, 1], "each question has its own Other free-text field");
    assert!(parts.iter().any(|p| matches!(p, cards::Part::FormFoot { submit: true, .. })));

    // Single-choice typing clears radio selection; radio click clears typed text.
    assert!(press(f.tab(), now, Hit::FormOption(1, 0)));
    assert_eq!(f.chat().question.form.chosen[1], [true, false]);
    let pane = f.tab().pane.as_mut().unwrap();
    pane.chat.question.form.fields[1].set_text("Custom");
    pane.chat.question.form_field_edited(1, &pane.model);
    assert_eq!(pane.chat.question.form.chosen[1], [false, false], "typing clears single-choice radio");
    assert!(press(f.tab(), now, Hit::FormOption(1, 1)));
    assert_eq!(f.chat().question.form.chosen[1], [false, true]);
    assert!(f.chat().question.form.fields[1].text().is_empty(), "radio click clears custom text");

    // Multi-select allows multiple ticks plus custom text at the same time.
    assert!(press(f.tab(), now, Hit::FormOption(0, 0)));
    assert!(press(f.tab(), now, Hit::FormOption(0, 2)));
    let pane = f.tab().pane.as_mut().unwrap();
    pane.chat.question.form.fields[0].set_text("Mango");
    pane.chat.question.form_field_edited(0, &pane.model);
    assert_eq!(pane.chat.question.form.chosen[0], [true, false, true], "multi-select keeps ticks with text");
}

#[test]
fn a_panel_card_replaces_the_composers_prompt_notices() {
    let mut f = Fixture::idle();
    let now = Instant::now();
    f.screen("\x1b[2J\x1b[H Usage\r\n  ✻ Scanning local sessions…\r\n  0% used\r\n\r\n Esc to close", now);
    f.sync();
    let menu = f.chat().question.menu.clone().expect("a panel card");
    assert!(menu.panel() && menu.esc);
    assert!(crate::view::working::spinner_row("✻ Scanning local sessions…"));
    assert!(!crate::view::working::spinner_row("Resets Dec 2, 3am"));
    f.chat().question.rect = Rect::new(0.0, 0.0, 400.0, 200.0);
    f.chat().error = Some(crate::view::chat::submission::NO_QUIET_PROMPT);
    let info = f.tab().pane.as_ref().unwrap().model.chat.clone();
    assert_eq!(f.chat().notice(&info), Some(crate::view::chat::composer::PANEL_UP));
    // Close is Esc, under the same checks as any menu.
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

impl Fixture {
    /// Prompts the user typed, in order, at offsets 10, 20, … and the turn after the last ended.
    fn prompts(&mut self, texts: &[&str]) -> Vec<ItemId> {
        let pane = self.tab().pane.as_mut().unwrap();
        let mut ids = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            let id = ItemId { offset: 10 * (i as u64 + 1), block: 0 };
            let kind = ItemKind::Prompt {
                text: (*text).into(),
                uuid: None,
                pastes: Vec::new(),
                pictures: vec![],
                synthetic: false,
                queued: false,
            };
            pane.model.items.insert(id, Item { kind, timestamp: None });
            ids.push(id);
        }
        pane.model.chat.prompt = ids.last().map(|id| id.offset);
        ids
    }

    fn rewind(&mut self) -> Option<rewind::Rewind> {
        self.chat().question.rewind.clone()
    }
}

fn up() -> Vec<u8> {
    mdshared_term::input::encode_key(mdshared_term::Key::Up, mdshared_term::Mods::NONE, &Default::default())
}

const ALPHA: &str = "Reply with just the word alpha.";
const BRAVO: &str = "Reply with just the word bravo.";
const CHARLIE: &str = "Reply with just the word charlie.";

#[test]
fn recorded_rewind_screens_read_as_the_list_and_the_choices() {
    use screens::recorded::*;
    let list = |fixture: &str| screens::rewind_list(&recorded(fixture));
    let open = list(REWIND_OPEN).expect("the list");
    assert_eq!(open.entries, [ALPHA, BRAVO, CHARLIE, "(current)"]);
    assert_eq!(open.highlight, 3);
    assert_eq!(list(REWIND_UP2).map(|l| l.highlight), Some(1));
    assert!(list(REWIND_IDLE).is_none() && list(REWIND_ACTIONS).is_none());

    let actions = screens::rewind_actions(&recorded(REWIND_ACTIONS)).expect("the choices");
    assert_eq!(actions.quoted, BRAVO);
    assert_eq!(actions.choices, ["Restore conversation", "Summarize from here", "Summarize up to here", "Never mind"]);
    assert_eq!(actions.highlight, Some(0));
    assert_eq!(actions.body, ["The conversation goes back to before this message.", "The code will be unchanged."]);
    let code = screens::rewind_actions(&recorded(REWIND_ACTIONS_CODE)).expect("the choices with code");
    assert_eq!(code.choices.len(), 6);
    assert_eq!(code.choices[0], "Restore code and conversation");
    assert!(code.body.iter().any(|row| row.starts_with("⚠ Restored files go back whole")));
    let down = screens::rewind_actions(&recorded(REWIND_ACTIONS_CODE_DOWN)).unwrap();
    assert_eq!((down.highlight, down.choices), (Some(1), code.choices));
    assert!(screens::rewind_actions(&recorded(REWIND_OPEN)).is_none());

    // A prompt of several lines shows its first line and "…"; a long one is cut with " …".
    let cut = list(REWIND_CUT_UP1).expect("the list");
    let echo = "Reply with just the word echo.\nSecond line of the prompt.";
    assert_eq!(cut.highlight, 1);
    assert!(screens::rewind_row_is(&cut.entries[1], echo));
    assert!(!screens::rewind_row_is(&cut.entries[1], "Reply with just the word delta."));
    let long = "Reply with just the word delta. This sentence is only padding so that the prompt is long enough \
                to be cut by the rewind list, more padding words here.";
    assert!(screens::rewind_row_is(&list(REWIND_CUT_UP2).unwrap().entries[0], long));
    assert!(!screens::rewind_row_is(&cut.entries[0], "Reply with just the word delta."));
    assert!(screens::rewind_row_is(BRAVO, BRAVO) && !screens::rewind_row_is(BRAVO, echo));
}

#[test]
fn a_prompt_reading_like_the_rewind_footer_does_not_hide_the_real_footer() {
    use screens::recorded::recorded;
    let rule = "─".repeat(100);
    let make = |prompt: &str, highlight_prompt: bool, footer: &str, after: &str| {
        let (p_mark, c_mark) = if highlight_prompt { ("❯ ", "  ") } else { ("  ", "❯ ") };
        recorded(&format!(
            "cursor 20 2\n{rule}\n  Rewind\n\n  Restore the code and/or conversation to the point before…\n\n    Reply with just the word: alpha\n    No code changes\n\n  {p_mark}{prompt}\n    No code changes\n\n  {c_mark}(current)\n\n\n\n  {footer}{after}"
        ))
    };
    for (name, prompt, footer) in [
        (
            "2.1.341 lower-case",
            "enter to continue · esc to cancel",
            "↑/↓ to navigate · enter to continue · esc to cancel",
        ),
        (
            "2.1.340 title-case",
            "enter to continue · esc to cancel",
            "↑/↓ to navigate · Enter to continue · Esc to cancel",
        ),
        ("2.1.340 exact", "Enter to continue · Esc to cancel", "↑/↓ to navigate · Enter to continue · Esc to cancel"),
        (
            "2.1.341 full footer",
            "↑/↓ to navigate · enter to continue · esc to cancel",
            "↑/↓ to navigate · enter to continue · esc to cancel",
        ),
        ("2.1.332 classic", "enter to continue · esc to cancel", "Enter to continue · Esc to cancel"),
    ] {
        let open = screens::rewind_list(&make(prompt, false, footer, "")).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(open.entries, ["Reply with just the word: alpha", prompt, "(current)"], "{name}");
        assert_eq!(open.highlight, 2, "{name}");
        let up = screens::rewind_list(&make(prompt, true, footer, "")).unwrap_or_else(|| panic!("{name} up"));
        assert_eq!(up.entries, open.entries, "{name} up");
        assert_eq!(up.highlight, 1, "{name} up");
    }
    // Non-empty text below the footer means the footer is not the last non-empty line of the screen.
    let trailing = make(
        "Reply with just the word: bravo",
        false,
        "↑/↓ to navigate · enter to continue · esc to cancel",
        "\n  extra line",
    );
    assert_eq!(screens::rewind_list(&trailing), None);
}

#[test]
fn rewind_walks_the_list_to_the_prompt_and_chooses_only_on_a_click() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE]);
    f.show(REWIND_IDLE, now);
    let now = now + QUIET;
    rewind::start(f.tab(), now, ids[1]);
    assert_eq!(f.writes(), [ESC.to_vec()]);
    assert!(f.chat().waiting().is_some(), "the composer waits meanwhile");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the second Esc waits for its gap");
    let now = now + STEP / 10;
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [ESC.to_vec()], "the same idle prompt: the second Esc");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the same screen proves nothing");
    f.show(REWIND_OPEN, now);
    assert!(f.chat().question.menu.is_none(), "the list is driven, not shown as a menu card");
    advance(f.tab(), now, false);
    assert!(f.writes().is_empty(), "no write while the window does not allow one");
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [up()]);
    f.show(REWIND_UP1, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [up()], "charlie is not the prompt: up again");
    f.show(REWIND_UP2, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "nothing is chosen without a click");
    let shown = f.rewind().and_then(|r| r.actions).expect("the choices in the card");
    assert_eq!(shown.choices.len(), 4);
    assert!(f.chat().waiting().is_none(), "the card waits for the user, not for keys");

    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()], "the highlight is already there");
    f.show(REWIND_CLOSED, now);
    advance(f.tab(), now, true);
    assert!(f.rewind().is_none());
    assert_eq!(f.chat().error, Some(rewind::REWOUND));
}

#[test]
fn a_message_sent_while_a_turn_ran_is_in_the_rewind_list_as_any_prompt() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE]);
    // Charlie went in while bravo's turn ran: Claude Code's rewind list shows it all the same
    // (recorded from 2.1.332, `recorder compat`'s `queued` script).
    let kind = ItemKind::Prompt {
        text: CHARLIE.into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: vec![],
        synthetic: false,
        queued: true,
    };
    f.tab().pane.as_mut().unwrap().model.items.insert(ids[2], Item { kind, timestamp: None });
    f.show(REWIND_IDLE, now);
    let now = now + QUIET;
    rewind::start(f.tab(), now, ids[2]);
    assert_eq!(f.writes(), [ESC.to_vec()], "it can be rewound to");
    f.chat().question.rewind = None;
    // An earlier prompt is found with it under it in the list.
    rewind::start(f.tab(), now, ids[1]);
    assert_eq!(f.writes(), [ESC.to_vec()]);
    let now = now + STEP / 10;
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [ESC.to_vec()]);
    f.show(REWIND_OPEN, now);
    advance(f.tab(), now, true);
    f.show(REWIND_UP1, now);
    advance(f.tab(), now, true);
    f.show(REWIND_UP2, now);
    f.writes();
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()], "bravo, with charlie under it");
}

#[test]
fn a_rewind_choice_moves_one_row_at_a_time_and_cancel_goes_back_by_esc() {
    use screens::recorded::*;
    let now = Instant::now();
    let write = "Use the Write tool to create the file note.txt containing the word one.";
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(write));
    f.show(REWIND_ACTIONS_CODE, now);
    advance(f.tab(), now, true);
    assert!(f.rewind().is_some_and(|r| r.choosing()));
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)]);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    f.show(REWIND_ACTIONS_CODE_DOWN, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // Claude Code puts the prompt back on its input.
    f.show(REWIND_DONE, now);
    advance(f.tab(), now, true);
    assert!(f.rewind().is_none());

    // Cancel: Esc back to the list, Esc back to the prompt.
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(BRAVO));
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);
    f.show(REWIND_UP2, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [ESC.to_vec()]);
    f.show(REWIND_CLOSED, now);
    advance(f.tab(), now, true);
    assert!(f.rewind().is_none());
    assert_eq!(f.chat().error, None, "a cancel is not a rewind");

    // The choices changed under the card: nothing is written.
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(BRAVO));
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    f.tab().term.screen = recorded(REWIND_ACTIONS_CODE);
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::ACTIONS_CHANGED));

    // The choices quote another prompt.
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(ALPHA));
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::NO_ACTIONS));
}

#[test]
fn a_rewind_stops_before_any_key_the_screen_does_not_prove() {
    use screens::recorded::*;
    let now = Instant::now();
    // Not at an idle prompt: a running command.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE]);
    f.show(BG_HINT, now);
    rewind::start(f.tab(), now + QUIET, ids[1]);
    assert!(f.writes().is_empty());
    let failed = f.rewind().expect("the card says why");
    assert!(failed.failed() && failed.error == Some(rewind::NOT_IDLE));
    assert!(press(f.tab(), now, Hit::Close));
    assert!(f.rewind().is_none());

    // The list never moves up to the prompt: no Enter.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE]);
    f.show(REWIND_IDLE, now);
    let now = now + QUIET;
    rewind::start(f.tab(), now, ids[0]);
    advance(f.tab(), now + STEP / 10, true);
    f.writes();
    f.show(REWIND_OPEN, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [up()]);
    f.show(REWIND_OPEN, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the highlight did not move");
    advance(f.tab(), now + STEP, true);
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::NOT_LISTED));
    assert_eq!(f.chat().drawer, Drawer::Manual);

    // A later prompt reads the same: the row is ambiguous.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[1]);
    advance(f.tab(), now + QUIET + STEP / 10, true);
    for screen in [REWIND_OPEN, REWIND_UP1, REWIND_UP2] {
        f.show(screen, now);
        advance(f.tab(), now, true);
    }
    assert_eq!(f.writes(), [ESC.to_vec(), ESC.to_vec(), up(), up(), ESC.to_vec()], "no Enter; Esc closes the list");
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::AMBIGUOUS));

    // The list does not open after Esc Esc.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[0]);
    advance(f.tab(), now + QUIET + STEP / 10, true);
    f.show(REWIND_IDLE, now);
    advance(f.tab(), now + QUIET + STEP * 2, true);
    assert_eq!(f.writes(), [ESC.to_vec(), ESC.to_vec()]);
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::NOT_OPENED));

    // Only a prompt the user typed.
    let mut f = Fixture::idle();
    f.prompts(&[ALPHA]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ItemId { offset: 99, block: 0 });
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::NOT_PROMPT));
}

/// Settings › Chat › "Answer menus from the chat" off: no card for a CLI menu or a permission
/// prompt, nothing written on a click, and the prompt goes to the terminal as before item 42.
#[test]
fn with_menus_off_menus_and_permission_prompts_stay_in_the_terminal() {
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.chat().menus_off = true;
    f.screen(&toggles(0, false), now);
    f.sync();
    assert!(f.chat().question.menu.is_none());
    assert!(!press(f.tab(), now, Hit::Option(0)) || f.writes().is_empty());
    assert!(f.writes().is_empty());

    let mut f = Fixture::tool("cargo test --workspace");
    f.chat().menus_off = true;
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.sync();
    assert!(f.chat().question.shown.is_none() && f.chat().question.menu.is_none());
    assert!(f.chat().question.prompt.is_none(), "nor the card read from the screen");
    assert_eq!(f.chat().question.answerable, None);
    assert!(!f.chat().question.approval);
    assert_eq!(f.decide(now), Some(Reason::Permission));
    assert_ne!(f.chat().drawer, Drawer::Closed);
    f.chat().menus_off = false;
    f.sync();
    assert!(f.chat().question.approval, "on again: the card is back");
}

#[test]
fn rewind_from_the_menu_starts_only_in_the_shown_tab_with_chat_on() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    let tab = f.tab;
    f.chat().enabled = false;
    assert!(!f.app.rewind_from_menu(tab, ids[1], now + QUIET), "Chat was switched off after the menu opened");
    assert!(f.writes().is_empty() && f.rewind().is_none());
    assert!(!f.app.rewind_from_menu(tab + 1, ids[1], now + QUIET), "another tab");
    f.chat().enabled = true;
    assert!(f.app.rewind_from_menu(tab, ids[1], now + QUIET));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

/// A recorded screen with one text replaced, as the CLI would draw another prompt's choices.
fn recorded_with(fixture: &str, from: &str, to: &str) -> Screen {
    assert!(fixture.contains(from));
    screens::recorded::recorded(&fixture.replace(from, to))
}

#[test]
fn a_rewind_choice_needs_the_choices_for_the_chosen_prompt_on_every_key() {
    use screens::recorded::*;
    let now = Instant::now();
    // The terminal moved to alpha's choices, which read the same: no Enter.
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(BRAVO));
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    f.tab().term.screen = recorded_with(REWIND_ACTIONS, BRAVO, ALPHA);
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::ACTIONS_CHANGED));

    // The same while the highlight moves: the arrow went, Enter does not.
    let write = "Use the Write tool to create the file note.txt containing the word one.";
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(write));
    f.show(REWIND_ACTIONS_CODE, now);
    advance(f.tab(), now, true);
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)]);
    f.tab().term.screen = recorded_with(REWIND_ACTIONS_CODE_DOWN, write, "Use the Write tool to create other.txt");
    f.chat().output(now, true, false);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::ACTIONS_CHANGED));
}

#[test]
fn the_rows_under_the_chosen_prompt_must_be_the_later_prompts() {
    use screens::recorded::*;
    let now = Instant::now();
    let walk = |prompts: &[&str], chosen: usize| {
        let mut f = Fixture::idle();
        let ids = f.prompts(prompts);
        f.show(REWIND_IDLE, now);
        rewind::start(f.tab(), now + QUIET, ids[chosen]);
        advance(f.tab(), now + QUIET + STEP / 10, true);
        for screen in [REWIND_OPEN, REWIND_UP1, REWIND_UP2] {
            f.show(screen, now);
            advance(f.tab(), now, true);
        }
        f
    };
    // A later prompt the list leaves out: the bravo row may be another, earlier bravo.
    let mut f = walk(&[ALPHA, BRAVO, "Reply with just the word delta.", CHARLIE], 1);
    assert_eq!(f.writes(), [ESC.to_vec(), ESC.to_vec(), up(), up(), ESC.to_vec()], "no Enter; Esc closes the list");
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::MISPLACED));
    // A slash command between them is not in the list and does not count.
    let mut f = walk(&[ALPHA, BRAVO, "/context", CHARLIE], 1);
    assert_eq!(f.writes().last(), Some(&b"\r".to_vec()));
    assert!(f.rewind().is_some_and(|r| r.error.is_none()));
    assert!(!rewind::listed("/context") && !rewind::listed("<command-name>/x</command-name>"));
    assert!(rewind::listed(BRAVO));
}

#[test]
fn terminal_input_stops_every_card_key_sequence_before_its_next_key() {
    use screens::recorded::*;
    let now = Instant::now();
    let typed = |f: &mut Fixture| f.tab().pane.as_mut().unwrap().note_terminal_input();

    // An answer: the arrow went, Enter does not follow once the user typed in the terminal.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(0, None), now);
    press(f.tab(), now, Hit::Option(1));
    assert_eq!(f.writes(), [down(1)]);
    typed(&mut f);
    f.screen(&menu(1, None), now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert!(f.chat().question.step.is_none());
    assert_eq!(f.chat().question.error, Some(INTERRUPTED));
    assert!(f.chat().waiting().is_none(), "the composer is free again");

    // Stop agent: no ↓ after the list opened.
    let mut f = Fixture::idle();
    f.agent("First pinger");
    f.agent("Second pinger");
    f.show(AGENTS_IDLE, now);
    f.sync();
    press(f.tab(), now, Hit::StopAgent(1));
    f.writes();
    typed(&mut f);
    assert_eq!(f.chat().question.error, Some(INTERRUPTED));
    f.show(AGENTS_OPEN, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert!(f.chat().question.agent_step.is_none());

    // A rewind: no second Esc.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[0]);
    f.writes();
    typed(&mut f);
    advance(f.tab(), now + QUIET + STEP / 10, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(INTERRUPTED));
    assert!(f.rewind().is_some_and(|r| r.failed()));
}

#[test]
fn leaving_chat_stops_a_rewind_and_a_held_key_still_times_out() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[0]);
    assert!(f.app.set_shown_tab_chat(false));
    assert_eq!(f.rewind().and_then(|r| r.error), Some(INTERRUPTED));
    f.chat().enabled = true;
    advance(f.tab(), now + QUIET + STEP / 10, true);
    assert_eq!(f.writes(), [ESC.to_vec()], "only the first Esc ever went");

    // Writes held back (a dialog over the window): the Up waits, and the deadline still holds.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    let now = now + QUIET;
    rewind::start(f.tab(), now, ids[0]);
    advance(f.tab(), now + STEP / 10, true);
    f.writes();
    f.show(REWIND_OPEN, now);
    advance(f.tab(), now + STEP / 2, false);
    assert!(f.writes().is_empty() && f.rewind().is_some_and(|r| r.in_flight()));
    advance(f.tab(), now + STEP * 2, false);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::HELD_BACK));
    assert!(f.chat().waiting().is_none(), "the composer is free again");

    // The second Esc held back past the CLI's double-press window: stopped, not sent late.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    let now = now + QUIET;
    rewind::start(f.tab(), now, ids[0]);
    assert_eq!(f.writes(), [ESC.to_vec()]);
    advance(f.tab(), now + STEP, false);
    advance(f.tab(), now + STEP * 3, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::HELD_BACK));
}

#[test]
fn a_rewind_that_stops_on_its_list_closes_it_or_says_it_is_open() {
    use screens::recorded::*;
    let now = Instant::now();
    let ambiguous = |f: &mut Fixture, may_write_last: bool| {
        let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE, BRAVO]);
        f.show(REWIND_IDLE, now);
        rewind::start(f.tab(), now + QUIET, ids[1]);
        advance(f.tab(), now + QUIET + STEP / 10, true);
        for screen in [REWIND_OPEN, REWIND_UP1] {
            f.show(screen, now);
            advance(f.tab(), now, true);
        }
        f.show(REWIND_UP2, now);
        advance(f.tab(), now, may_write_last);
    };
    // Stopped on the list: one Esc, and the card says so once the prompt is back.
    let mut f = Fixture::idle();
    ambiguous(&mut f, true);
    assert_eq!(f.writes().last(), Some(&ESC.to_vec()));
    assert_eq!(f.chat().drawer, Drawer::Manual);
    f.show(REWIND_CLOSED, now);
    advance(f.tab(), now, true);
    let r = f.rewind().unwrap();
    assert!(r.failed());
    assert_eq!((r.error, r.note), (Some(rewind::AMBIGUOUS), Some(rewind::CLOSED)));

    // The list stays: it says that it is still open, and sends nothing more.
    let mut f = Fixture::idle();
    ambiguous(&mut f, true);
    f.writes();
    f.show(REWIND_UP2, now);
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.note), Some(rewind::LEFT_OPEN));

    // No key allowed when it stops: no Esc, and the card says the list is open.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[0]);
    advance(f.tab(), now + QUIET + STEP / 10, true);
    f.show(REWIND_OPEN, now);
    advance(f.tab(), now + QUIET + STEP * 3, false);
    assert_eq!(f.writes(), [ESC.to_vec(), ESC.to_vec()]);
    let r = f.rewind().unwrap();
    assert_eq!((r.error, r.note), (Some(rewind::HELD_BACK), Some(rewind::LEFT_OPEN)));

    // A slash command is never rewound to: the list does not show them.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, "/context"]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[1]);
    assert!(f.writes().is_empty());
    assert_eq!(f.rewind().and_then(|r| r.error), Some(rewind::NOT_PROMPT));
}

#[test]
fn a_question_comes_before_a_stopped_rewinds_card() {
    let now = Instant::now();
    let mut f = Fixture::new(vec![question(false)]);
    let mut stopped = rewind::Rewind::entering(BRAVO);
    stopped.interrupt(INTERRUPTED);
    f.chat().question.rewind = Some(stopped);
    f.screen(&menu(0, None), now);
    f.sync();
    let pane = f.tab().pane.as_mut().unwrap();
    assert!(!rewind_shown(&pane.chat.question, &pane.model), "the question takes the card");
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)], "the click answers the question");
    assert!(f.rewind().is_some(), "the stopped rewind waits for its turn");

    // Once nothing else needs the card, it shows again and Close puts it away.
    let mut f = Fixture::idle();
    let mut stopped = rewind::Rewind::entering(BRAVO);
    stopped.interrupt(INTERRUPTED);
    f.chat().question.rewind = Some(stopped);
    let pane = f.tab().pane.as_mut().unwrap();
    assert!(rewind_shown(&pane.chat.question, &pane.model));
    assert!(press(f.tab(), now, Hit::Close));
    assert!(f.rewind().is_none());

    // A rewind still running keeps the card even over a question.
    let mut f = Fixture::new(vec![question(false)]);
    f.chat().question.rewind = Some(rewind::Rewind::entering(BRAVO));
    let pane = f.tab().pane.as_mut().unwrap();
    assert!(rewind_shown(&pane.chat.question, &pane.model));
}

#[test]
fn an_interrupted_side_step_leaves_a_notice_not_a_stuck_card() {
    use screens::recorded::*;
    let now = Instant::now();
    let typed = |f: &mut Fixture| f.tab().pane.as_mut().unwrap().note_terminal_input();
    // A Stop agent interrupted while a main-turn call is pending without a prompt yet: when the
    // call's permission prompt shows, the card answers it.
    let mut f = Fixture::tool("cargo test --workspace");
    f.agent("First pinger");
    f.agent("Second pinger");
    f.show(AGENTS_IDLE, now);
    f.sync();
    assert!(!f.chat().question.agents.is_empty());
    press(f.tab(), now, Hit::StopAgent(0));
    assert_eq!(f.writes().len(), 1);
    typed(&mut f);
    assert!(f.chat().question.agent_step.is_none());
    assert_eq!(f.chat().question.error, Some(INTERRUPTED));
    assert!(!f.chat().question.failed, "only a notice");
    // The agents end; the pending call then asks.
    f.tab().pane.as_mut().unwrap().model.agents.iter_mut().for_each(|a| a.end = Some(FINISHED));
    f.screen(&prompt("cargo test --workspace", 0, None), now);
    f.sync();
    assert_eq!(f.chat().question.answerable, Some(AT), "the prompt is answered from the card");
    assert_eq!(f.chat().question.error, None, "the notice was about the agent list");

    // An answer whose Enter went: sent, so no "stopped" notice, and the step stays so a second
    // click on the still-painted prompt writes nothing.
    let mut f = Fixture::new(vec![question(false)]);
    f.screen(&menu(0, None), now);
    press(f.tab(), now, Hit::Option(0));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    typed(&mut f);
    assert!(f.chat().question.step.as_ref().is_some_and(|s| s.stage == Stage::Sent));
    assert_eq!(f.chat().question.error, None);
    assert!(!f.chat().question.failed);
    press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty(), "no second Enter while the first is on its way");

    // An interrupted rewind keeps its notice on its own card, not as the next menu card's status.
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[0]);
    typed(&mut f);
    assert_eq!(f.rewind().and_then(|r| r.error), Some(INTERRUPTED));
    assert_eq!(f.chat().question.error, None);
    f.chat().question.rewind = None;
    f.show(MENU_MODEL, now);
    f.sync();
    assert!(f.chat().question.menu.is_some());
    assert_eq!(f.chat().question.error, None);
}

#[test]
fn hover_and_wheel_reports_leave_a_card_key_sequence_alone_but_a_click_stops_it() {
    use mdshared_ui::host::Button;
    use screens::recorded::*;
    let now = Instant::now();
    let start = |f: &mut Fixture| {
        f.agent("First pinger");
        f.agent("Second pinger");
        f.show(AGENTS_IDLE, now);
        f.sync();
        press(f.tab(), now, Hit::StopAgent(1));
        f.writes();
        // The program asks for every mouse move, as Claude Code's full-screen view does.
        f.tab().term.feed(b"\x1b[?1003h\x1b[?1006h");
        let area = mdshared_ui::gfx::Rect::new(0.0, 0.0, 800.0, 400.0);
        f.app.layout_terminals(area, area, 1.0);
    };
    let plain = Mods::default();
    let mut f = Fixture::idle();
    start(&mut f);
    f.app.term_move(20.0, 20.0, plain);
    f.app.term_move(60.0, 40.0, plain);
    assert!(f.tab().term.last_cell.is_some(), "the moves were reported to the program");
    f.app.mouse = (60.0, 40.0);
    f.app.term_wheel(-120.0, plain);
    assert!(f.chat().question.agent_step.is_some(), "hover and wheel reports go to the program only");
    assert_eq!(f.chat().question.error, None);

    let mut f = Fixture::idle();
    start(&mut f);
    f.app.term_press(20.0, 20.0, Button::Left, 1, plain);
    assert!(f.chat().question.agent_step.is_none(), "a click may pick something in the CLI");
    assert_eq!(f.chat().question.error, Some(INTERRUPTED));
}

#[test]
fn a_rewind_left_open_keeps_its_card_over_the_list_until_the_list_is_gone() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO, CHARLIE, BRAVO]);
    f.show(REWIND_IDLE, now);
    rewind::start(f.tab(), now + QUIET, ids[1]);
    advance(f.tab(), now + QUIET + STEP / 10, true);
    for screen in [REWIND_OPEN, REWIND_UP1, REWIND_UP2] {
        f.show(screen, now);
        advance(f.tab(), now, true);
    }
    // Ambiguous; the closing Esc did not close the list.
    f.show(REWIND_UP2, now);
    advance(f.tab(), now + STEP, true);
    let r = f.rewind().unwrap();
    assert_eq!((r.error, r.note), (Some(rewind::AMBIGUOUS), Some(rewind::LEFT_OPEN)));
    f.sync();
    assert!(f.chat().question.menu.is_none(), "the list is not offered as a panel card");
    let pane = f.tab().pane.as_mut().unwrap();
    assert!(rewind_shown(&pane.chat.question, &pane.model), "the rewind's card says why");
    // The user closes it in the terminal: the card goes with it.
    f.show(REWIND_CLOSED, now);
    f.sync();
    assert!(f.rewind().is_none());
}

#[test]
fn a_cancel_that_stops_sends_no_esc_on_top_of_its_own() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.chat().question.rewind = Some(rewind::Rewind::entering(BRAVO));
    f.show(REWIND_ACTIONS, now);
    advance(f.tab(), now, true);
    assert!(press(f.tab(), now, Hit::Escape));
    f.show(REWIND_UP2, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [ESC.to_vec(), ESC.to_vec()]);
    // The CLI does not repaint: the list still shows when the cancel times out.
    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty(), "no third Esc");
    let r = f.rewind().unwrap();
    assert_eq!((r.error, r.note), (Some(rewind::NOT_CANCELLED), Some(rewind::LEFT_OPEN)));
}

#[test]
fn open_terminal_on_a_card_gives_the_terminal_the_keyboard() {
    let mut f = Fixture::new(vec![question(false)]);
    let now = Instant::now();
    f.sync();
    assert!(f.app.chat_takes_input());
    assert!(press(f.tab(), now, Hit::Open));
    assert!(f.chat().drawer != Drawer::Closed && f.chat().drawer_focus);
    assert!(!f.app.chat_takes_input(), "keys go to the terminal");
    // A card's answer that could not go hands the question to the terminal, with the keyboard.
    let mut chat = Chat::default();
    chat.question_failed("The question changed.");
    assert!(chat.drawer == Drawer::Manual && chat.drawer_focus);
    // Not while a selection in the conversation waits for Ctrl+C (or the box holds text).
    for keep in [true, false] {
        let mut chat = Chat::default();
        if keep {
            chat.set_selection(true);
        } else {
            chat.editor.set("draft".into());
        }
        chat.question_failed("The question changed.");
        assert!(chat.drawer == Drawer::Manual && !chat.drawer_focus);
    }
}

/// The Space that opens the terminal also types a space beside its press, and so does its repeat.
#[test]
fn space_held_on_open_terminal_types_nothing_there() {
    let mut f = Fixture::new(vec![question(false)]);
    f.sync();
    let now = Instant::now() + Duration::from_secs(5);
    f.chat().question.focus_target = Some(Hit::Open);
    assert!(key(f.tab(), now, &KeyName::Space, Mods::default(), None));
    let before = f.chat().last_input;
    let mut space = KeyPress { name: Some(KeyName::Space), mods: Mods::default(), text: None, repeat: true };
    f.app.term_text(" ");
    f.app.term_key(now, &space);
    f.app.term_text(" ");
    assert_eq!(f.chat().last_input, before, "the held key types nothing");
    space.repeat = false;
    f.app.term_key(now, &space);
    f.app.term_text(" ");
    assert_ne!(f.chat().last_input, before, "pressed again, it is the terminal's");
}

/// What was typed for one card is never sent as the answer to the next.
#[test]
fn text_typed_for_a_card_goes_when_another_call_takes_its_place() {
    let now = Instant::now();
    for next in [None, Some("cargo publish")] {
        let mut f = Fixture::new(vec![question(false)]);
        f.screen(&menu(0, None), now);
        f.sync();
        f.chat().question.field.set_text("use staging instead");
        f.screen(&menu(1, None), now);
        f.sync();
        assert_eq!(f.chat().question.field.text(), "use staging instead", "the same call, drawn again");
        let model = &mut f.tab().pane.as_mut().unwrap().model;
        let first = model.items.values().next().unwrap().kind.clone();
        let kind = next.map_or(first, |command| shell("toolu_2", command));
        model.items.insert(ItemId { offset: AT + 100, block: 0 }, Item { kind, timestamp: None });
        model.chat.pending = Some(AT + 100);
        f.sync();
        assert_eq!(f.chat().question.field.text(), "", "next: {next:?}");
    }
}

/// The screen may show a question before the transcript has its call: the text typed meanwhile stays.
#[test]
fn text_typed_for_a_question_on_the_screen_stays_when_its_call_arrives() {
    let mut f = Fixture::new(vec![question(false)]);
    f.tab().pane.as_mut().unwrap().model.chat.pending = None;
    f.screen(&menu(0, None), Instant::now());
    f.sync();
    assert!(f.chat().question.item.is_none() && f.chat().question.menu.is_some());
    f.chat().question.field.set_text("Both of us");
    f.tab().pane.as_mut().unwrap().model.chat.pending = Some(AT);
    f.sync();
    assert!(f.chat().question.item.is_some());
    assert_eq!(f.chat().question.field.text(), "Both of us");
}

/// Another question in the same words is not the one the text was typed for.
#[test]
fn text_typed_for_a_question_on_the_screen_goes_when_the_call_asks_another() {
    type Change = fn(&mut Vec<Question>);
    let changes: [(&str, Change); 5] = [
        ("choices", |q| q[0].options[1].label = "Nobody".into()),
        ("fewer choices", |q| drop(q[0].options.pop())),
        ("subject", |q| q[0].header = "Deploy".into()),
        ("several answers", |q| q[0].multi_select = true),
        ("a form", |q| {
            let more = Question { question: "And who tests it?".into(), ..q[0].clone() };
            q.push(more);
        }),
    ];
    for (what, change) in changes {
        let mut questions = vec![question(false)];
        change(&mut questions);
        let mut f = Fixture::new(questions);
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        f.screen(&menu(0, None), Instant::now());
        f.sync();
        assert!(f.chat().question.menu.is_some());
        f.chat().question.field.set_text("Both of us");
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(AT);
        f.sync();
        assert!(f.chat().question.item.is_some());
        assert_eq!(f.chat().question.field.text(), "", "{what}");
    }
}

/// One label can be the start of another. The same choice stays the same however the screen draws it.
#[test]
fn text_typed_for_a_question_on_the_screen_stays_only_for_the_very_same_choices() {
    let long = "Production in the European region";
    // The first choice's rows on the screen, the call's label, and whether they are the same.
    let cases = [
        ("Production servers Europe\r\n     I write it", "Production servers", false),
        ("Production servers\r\n     I write it", "Production servers Europe", false),
        ("Production servers\r\n     Another description", "Production servers", false),
        ("Production servers\r\n     I write it", "Production servers", true),
        ("Production servers", "Production servers", true),
        ("Production servers I write it", "Production servers", true),
        ("Production in the\r\n     European region\r\n     I write it", long, true),
        ("Production in the\r\n     European region\r\n     I write it", "Production in the", false),
        ("Production servers\r\n     I wri…", "Production servers", true),
        ("Production ser…", "Production servers", false),
    ];
    for (rows, label, same) in cases {
        let mut asked = question(false);
        asked.options[0].label = label.into();
        let mut f = Fixture::new(vec![asked]);
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        f.screen(&menu(0, None).replace("Me\r\n     I write it", rows), Instant::now());
        f.sync();
        assert!(f.chat().question.menu.is_some(), "{rows:?}");
        f.chat().question.field.set_text("Both of us");
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(AT);
        f.sync();
        assert!(f.chat().question.item.is_some());
        assert_eq!(f.chat().question.field.text(), if same { "Both of us" } else { "" }, "{rows:?} for {label:?}");
    }
}

/// A description can start with the character that marks the highlighted row.
#[test]
fn text_typed_for_a_question_stays_when_a_description_starts_with_a_selection_mark() {
    for (shown, told, same) in [
        ("> 500 ms latency", "> 500 ms latency", true),
        ("❯ 500 ms latency", "❯ 500 ms latency", true),
        ("Slow:\r\n     > 500 ms latency", "Slow: > 500 ms latency", true),
        ("> 500 ms latency", "500 ms latency", false),
    ] {
        let mut asked = question(false);
        asked.options[0].description = told.into();
        let mut f = Fixture::new(vec![asked]);
        f.tab().pane.as_mut().unwrap().model.chat.pending = None;
        f.screen(&menu(0, None).replace("I write it", shown), Instant::now());
        f.sync();
        assert!(f.chat().question.menu.is_some(), "{shown:?}");
        f.chat().question.field.set_text("Both of us");
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(AT);
        f.sync();
        assert!(f.chat().question.item.is_some());
        assert_eq!(f.chat().question.field.text(), if same { "Both of us" } else { "" }, "{shown:?} for {told:?}");
    }
}

#[test]
fn enter_held_on_open_terminal_answers_nothing_there() {
    let mut f = Fixture::new(vec![question(false)]);
    f.sync();
    f.app.usage.demo_echo = true;
    let now = Instant::now() + Duration::from_secs(5);
    f.chat().question.focus_target = Some(Hit::Open);
    assert!(key(f.tab(), now, &KeyName::Enter, Mods::default(), None));
    assert!(!f.app.chat_takes_input(), "the terminal has the keyboard");
    let mut enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: true };
    f.app.term_key(now, &enter);
    f.app.term_key(now, &enter);
    assert!(f.app.usage.demo_keys.is_empty(), "the held key goes nowhere");
    enter.repeat = false;
    f.app.term_key(now, &enter);
    assert_eq!(f.app.usage.demo_keys, b"\r", "pressed again, it is the terminal's");
    enter.repeat = true;
    f.app.term_key(now, &enter);
    assert_eq!(f.app.usage.demo_keys, b"\r\r", "and so is its repeat");
}

#[test]
fn rewind_is_refused_in_a_subagents_transcript() {
    let mut f = Fixture::idle();
    let ids = f.prompts(&[ALPHA, BRAVO]);
    f.tab().pane.as_mut().unwrap().model.agent = Some("agent-1".into());
    let tab = f.tab;
    f.app.tabs.active = Some(tab);
    assert!(f.app.rewind_from_menu(tab, ids[0], Instant::now()));
    assert!(f.writes().is_empty(), "nothing is written");
    assert_eq!(f.chat().error, Some(rewind::IN_AGENT));
    assert!(f.rewind().is_none());
}

#[test]
fn a_read_outside_the_project_is_a_card_with_or_without_its_call_in_the_transcript() {
    use screens::recorded::PERM_READ_OUTSIDE;
    for known in [true, false] {
        let mut f = Fixture::idle();
        let now = Instant::now();
        if known {
            // The transcript holds the pending Read call (a handover tab that read it already).
            let path = r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md";
            let kind = ItemKind::Tool {
                id: "toolu_read".into(),
                name: "Read".into(),
                summary: path.into(),
                file_path: Some(path.into()),
                state: ToolState::Running,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: None,
                card: None,
            };
            let pane = f.tab().pane.as_mut().unwrap();
            pane.model.items.insert(ItemId { offset: 900, block: 0 }, Item { kind, timestamp: None });
            pane.model.chat.pending = Some(900);
            pane.model.chat.latest = Some((900, claude_switch_core::transcript::ChatPhase::Active));
        }
        f.tab().term.screen = screens::recorded::recorded(PERM_READ_OUTSIDE);
        f.chat().output(now, true, false);
        f.sync();
        let card = &f.chat().question;
        // With its call: the call's card; without (a new session whose transcript Chat has not read
        // yet): the prompt read whole from the screen. Either answers it here.
        assert!(if known { card.approval && card.answerable == Some(900) } else { card.prompt_answers() }, "{known}");
        assert_eq!(f.decide(now + QUIET), Some(Reason::Approval), "{known}");
    }
}

/// The message box over a subagent's conversation, on the screens Claude Code 2.1.332 drew
/// (`agent-message`): ↓, ↓ to the agent, Enter to show it, the message, Enter; each key only once
/// the screen shows what the one before led to. Back then returns Claude Code to the main session
/// through the same list, and one Esc there gives the input its keys again.
/// A long paste is text in a subagent's box and goes to the agent whole: an agent's input takes
/// no cards, and a draft that holds one from the main session is sent as its text.
#[test]
fn a_long_paste_to_the_shown_agent_goes_as_text() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    // Over a subagent's conversation a long paste stays text.
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.agent = Some("a-Count slowly".into());
        let chat = &mut pane.chat;
        chat.agent_box = true;
        chat.editor.set(String::new());
        chat.paste_from(false, || Ok(Some("first\nsecond\nthird\nfourth".into())), |_| Ok(None));
        assert!(!chat.pasted() && chat.editor.text == "first\nsecond\nthird\nfourth");
        assert_eq!(chat.attachment_pages(), 1, "nothing in the strip");
    }
    f.show(AGENT_MESSAGE_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    // A card pasted while the main session showed stays in the draft: it goes to the agent as
    // its text, where it stood.
    let prefix = "\r\nReply with the word kilo";
    let paste = "\r\nwhen you are done\r\nand\tsay\r\nhow many lines\r\nthis is.\r\n";
    let long = format!("{prefix}{paste}");
    f.chat().agent_box = false;
    f.chat().editor.set(prefix.into());
    f.chat().editor.move_to(prefix.len(), false);
    f.chat().paste_from(false, || Ok(Some(paste.into())), |_| Ok(None));
    assert!(f.chat().pasted());
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.writes(), [down(1)], "↓ gives the list the keys: nothing is refused as an attachment");
    assert!(f.chat().error.is_none() && f.chat().waiting().is_some());
    advance(f.tab(), now, true);
    f.show(AGENT_MESSAGE_LIST, now);
    advance(f.tab(), now, true);
    f.show(AGENT_MESSAGE_HIGHLIGHTED, now);
    advance(f.tab(), now, true);
    // The agent shows: the message is pasted whole, as one text.
    f.writes();
    f.show(AGENT_MESSAGE_VIEWING, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [format!("\x1b[200~{long}\x1b[201~").into_bytes()]);
    assert_eq!(f.chat().draft_text(), long);
}

#[test]
fn a_message_to_the_shown_agent_goes_through_the_agent_list() {
    use screens::recorded::*;
    const KILO: &str = "Reply with the word kilo when you are done.";
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.tab().pane.as_mut().unwrap().model.agent = Some("a-Count slowly".into());
    f.show(AGENT_MESSAGE_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    f.chat().editor.set(KILO.into());
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.writes(), [down(1)], "↓ gives the list the keys");
    assert!(f.chat().waiting().is_some(), "the box waits meanwhile");
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the same screen proves nothing");
    f.show(AGENT_MESSAGE_LIST, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [down(1)]);
    f.show(AGENT_MESSAGE_HIGHLIGHTED, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Enter on the agent's row, never x");
    // The agent shows; its list keeps the keys on it, and its input reads empty (dim placeholder).
    f.show(AGENT_MESSAGE_VIEWING, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [format!("\x1b[200~{KILO}\x1b[201~").into_bytes()]);
    assert_eq!(f.chat().question.cli_agent.as_deref(), Some("a-Count slowly"));
    // Same echo, but Claude now shows main. Only the agent we picked may take Enter.
    let main = AGENT_MESSAGE_TYPED.replace("◯", "●").replace("● general-purpose", "◯ general-purpose");
    f.show(&main, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the matching text is in main");
    f.show(AGENT_MESSAGE_TYPED, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.show(AGENT_MESSAGE_SENT, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert!(f.chat().editor.text.is_empty() && f.chat().error.is_none(), "sent");
    assert!(f.chat().waiting().is_none());

    // The next message goes straight in: Claude Code shows that agent already.
    f.chat().editor.set(KILO.into());
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.writes(), [format!("\x1b[200~{KILO}\x1b[201~").into_bytes()]);
    f.show(AGENT_MESSAGE_TYPED, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.show(AGENT_MESSAGE_SENT, now);
    advance(f.tab(), now, true);
    assert!(f.chat().editor.text.is_empty());

    // A message for the main session waits while Claude Code shows the agent.
    f.tab().pane.as_mut().unwrap().model.agent = None;
    assert_eq!(
        crate::view::chat::submission::blocked(f.tab(), now, crate::view::chat::Intent::Draft),
        Some(agent_send::SHOWS_AGENT),
        "it would go to the agent"
    );
    // Back: ↓ (the highlight on main), Enter, then Esc once main shows with the list on main.
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [down(1)]);
    f.show(AGENT_MESSAGE_BACK_LIST, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Enter on main");
    f.show(AGENT_MESSAGE_BACK, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\x1b".to_vec()], "Esc only with main shown and highlighted");
    f.show(AGENT_MESSAGE_IDLE, now);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().question.cli_agent, None);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "nothing more to do");
}

/// No Esc while an agent shows, whatever else the screen says.
#[test]
fn back_sends_no_esc_while_claude_code_shows_the_agent() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.show(AGENT_MESSAGE_SENT, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.chat().question.cli_agent = Some("a-Count slowly".into());
    f.writes();
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [down(1)]);
    // The list as it is right after Enter on the agent: the agent shows, its row highlighted.
    f.show(AGENT_MESSAGE_VIEWING, now);
    advance(f.tab(), now, true);
    assert!(f.writes().iter().all(|w| w != b"\x1b"), "never Esc while the agent shows");
    advance(f.tab(), now + Duration::from_secs(3), true);
    assert_eq!(f.chat().error, Some(agent_send::STILL_AGENT));
}

/// An agent that ended, or that the list does not show running, gets no message; neither does
/// one while a turn's screen holds the keys. The box says why and keeps the text.
#[test]
fn a_message_to_an_agent_that_cannot_take_it_stays_in_the_box() {
    use screens::recorded::*;
    let now = Instant::now();
    let setup = |listed: bool| {
        let mut f = Fixture::idle();
        f.agent("First pinger");
        f.agent("Second pinger");
        f.tab().pane.as_mut().unwrap().model.agent = Some("a-First pinger".into());
        f.show(if listed { AGENTS_IDLE } else { PROMPT_IDLE }, now);
        f.app.progress_chat_tabs(now + STEP, true);
        f.writes();
        f.chat().editor.set("Reply with kilo".into());
        f
    };
    let mut f = setup(false);
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::UNLISTED), "not sent to main either");
    assert_eq!(f.chat().editor.text, "Reply with kilo");

    let mut f = setup(true);
    f.tab().pane.as_mut().unwrap().model.agents[0].end = Some(FINISHED);
    f.tab().pane.as_mut().unwrap().model.listed.clear();
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::ENDED));

    // The list with the keys elsewhere (a Stop agent's screen): held, nothing written.
    let mut f = setup(true);
    f.show(AGENTS_OPEN, now);
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::NOT_READY));

    // The screen does not show the agent selected in time: the message is held.
    let mut f = setup(true);
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.writes(), [down(1)]);
    f.show(PROMPT_IDLE, now);
    advance(f.tab(), now + Duration::from_secs(3), true);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::NOT_SELECTED));
    assert_eq!(f.chat().editor.text, "Reply with kilo");

    // A shell command or an attachment goes to the main session only.
    let mut f = setup(true);
    f.chat().shell_mode = true;
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.chat().error, Some(agent_send::SHELL));
    assert!(f.writes().is_empty());
}

/// A workflow run's agent is shown from its own file but is in no list: Send over it must not
/// type into the main session.
#[test]
fn send_over_a_workflow_agents_conversation_writes_nothing_to_the_terminal() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.tab().pane.as_mut().unwrap().model.agent = Some("wf-agent".into());
    f.show(PROMPT_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    f.chat().editor.set("Reply with kilo".into());
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert!(f.chat().error.is_some_and(|e| e == agent_send::NOT_IN_LIST));
    assert_eq!(f.chat().editor.text, "Reply with kilo");
    // An empty box has nothing to refuse.
    f.chat().error = None;
    f.chat().editor.set(String::new());
    AppState::chat_send(f.tab(), now, false);
    assert!(f.chat().error.is_none());
}

#[test]
fn the_placeholder_names_the_agent_claude_code_shows() {
    use screens::recorded::*;
    for fixture in [AGENT_MESSAGE_VIEWING, AGENT_MESSAGE_SENT] {
        assert_eq!(screens::viewing_agent(&recorded(fixture)).as_deref(), Some("general-purpose"));
    }
    // Drawn dim, the placeholder reads as an empty input once the cursor is back on it; right
    // after Enter the cursor is parked in the list, which still has the keys.
    assert!(crate::view::chat::submission::screen::clean_prompt(&recorded(AGENT_MESSAGE_SENT)));
    assert!(!crate::view::chat::submission::screen::clean_prompt(&recorded(AGENT_MESSAGE_VIEWING)));
    // Back on main the dim text is Claude Code's suggestion, no agent.
    for fixture in [AGENT_MESSAGE_IDLE, AGENT_MESSAGE_BACK, AGENT_MESSAGE_TYPED, AGENTS_IDLE] {
        assert_eq!(screens::viewing_agent(&recorded(fixture)), None);
    }
    assert!(screens::names_agent("general-purpose", "general-purpose"));
    assert!(screens::names_agent("a-very-long-agent-n", "a-very-long-agent-name"), "cut to 20 columns");
    assert!(!screens::names_agent("Explore", "general-purpose"));
    assert!(!screens::names_agent("gen", "general-purpose"), "too short to tell");
}

/// The list as 2.1.332 draws it with the effort at the end of the hint row, and while it shows an
/// agent.
#[test]
fn recorded_agent_message_lists_read_with_their_keys() {
    use screens::ListKeys;
    use screens::recorded::*;
    let read = |fixture: &str| {
        let list = screens::agent_list(&recorded(fixture))?;
        let h = list.highlight;
        Some((list.keys, h, h.map(|h| list.rows[h].shown)))
    };
    assert_eq!(read(AGENT_MESSAGE_IDLE), Some((ListKeys::Input, None, None)));
    assert_eq!(read(AGENT_MESSAGE_LIST), Some((ListKeys::Select, Some(0), Some(true))));
    assert_eq!(read(AGENT_MESSAGE_HIGHLIGHTED), Some((ListKeys::Stop, Some(1), Some(false))));
    assert_eq!(read(AGENT_MESSAGE_VIEWING), Some((ListKeys::Select, Some(1), Some(true))), "the shown agent");
    assert_eq!(read(AGENT_MESSAGE_SENT), Some((ListKeys::Input, None, None)));
    assert_eq!(read(AGENT_MESSAGE_BACK_LIST), Some((ListKeys::Select, Some(0), Some(false))), "main, an agent shown");
    assert_eq!(read(AGENT_MESSAGE_BACK), Some((ListKeys::Select, Some(0), Some(true))));
    // The queued message on the row keeps it running.
    let sent = screens::agent_list(&recorded(AGENT_MESSAGE_SENT)).unwrap();
    assert_eq!(sent.rows[1].state, screens::AgentState::Running);
}

/// The question of the recorded `preview_*` screens (Claude Code 2.1.332, `recorder compat`
/// script `preview`), as the transcript holds it.
fn layout_question() -> Question {
    let option = |label: &str, preview: &str| QuestionOption {
        label: label.into(),
        description: String::new(),
        preview: preview.into(),
    };
    Question {
        header: "Layout".into(),
        question: "Which layout do you prefer?".into(),
        options: vec![
            option("Boxed", "+-----+\n| Map |\n+-----+"),
            option("Tree", "cache/\n  12/\n  13/"),
            option("Plain", ""),
        ],
        multi_select: false,
    }
}

/// The form of the recorded `preview_form*` screens (script `preview-form`).
fn preview_form() -> Vec<Question> {
    let option = |label: &str| QuestionOption { label: label.into(), ..Default::default() };
    let mut layout = layout_question();
    layout.options.truncate(2);
    vec![
        layout,
        Question {
            header: "Extras".into(),
            question: "Which extras should it keep?".into(),
            options: vec![option("Logs"), option("Metrics"), option("Traces")],
            multi_select: true,
        },
        Question {
            header: "Name".into(),
            question: "How long a name?".into(),
            options: vec![option("Short"), option("Long")],
            multi_select: false,
        },
    ]
}

#[test]
fn a_question_with_previews_reads_from_the_recorded_screen_without_its_box() {
    use screens::recorded::{PREVIEW_ASKED, PREVIEW_NONE, recorded};
    let screen = recorded(PREVIEW_ASKED);
    let (col, rows) = screens::side_box(&screen).expect("the box beside the choices");
    assert_eq!(col, 34);
    let view = screens::question_view(&screen);
    let notes = (0..view.rows()).any(|r| view.row_text(r).contains("Notes:"));
    assert!(!notes && rows.len() >= 5, "the notes row goes with the box");
    // The cut keeps the modes the arrow keys are written for and the cursor.
    assert_eq!(view.modes(), screen.modes());
    assert_eq!((view.cursor().row, view.cursor().col), (screen.cursor().row, screen.cursor().col));
    // No "Type something" with previews; "Chat about this" carries no number but is walked to.
    let (menu, other, chat) = question_menu(&screen, &layout_question(), false).expect("the question");
    assert_eq!(menu.texts(), ["Boxed", "Tree", "Plain", "Chat about this"]);
    assert_eq!((menu.highlight(), other, chat), (Some(0), None, Some(3)));
    // The menu card read from the screen alone: the question, its choices, no field.
    let shown = menu_shown(&screen).expect("the menu card");
    assert!(shown.question && shown.other.is_none());
    assert_eq!((shown.title.as_str(), shown.header.as_str()), ("Which layout do you prefer?", "Layout"));
    assert_eq!(shown.choices, ["Boxed", "Tree", "Plain", "Chat about this"]);
    assert!(shown.notes.iter().all(String::is_empty), "{:?}", shown.notes);
    // The option without a preview: "No preview available" in a shorter box.
    let none = recorded(PREVIEW_NONE);
    let (menu, ..) = question_menu(&none, &layout_question(), false).expect("the question");
    assert_eq!(menu.highlight(), Some(2));
    // A label that differs fails closed.
    let mut other = layout_question();
    other.options[1].label = "Trees".into();
    assert!(question_menu(&screen, &other, false).is_none());
}

#[test]
fn a_box_near_the_left_edge_or_without_a_menu_footer_is_no_preview_box() {
    let footer = "Enter to select · ↑/↓ to navigate · Esc to cancel";
    let draw = |indent: &str, footer: &str| {
        let mut screen = Screen::new(80, 12, 0);
        let rows = [
            format!("  1. A     {indent}┌──────────┐"),
            format!("  2. B     {indent}│ text     │"),
            format!("           {indent}└──────────┘"),
            String::new(),
            footer.to_owned(),
        ];
        screen.feed(rows.join("\r\n").as_bytes());
        screen
    };
    assert!(screens::side_box(&draw("    ", footer)).is_some());
    let mut near = Screen::new(80, 12, 0);
    near.feed(format!("┌──────────┐\r\n│ text     │\r\n└──────────┘\r\n{footer}").as_bytes());
    assert!(screens::side_box(&near).is_none());
    assert!(screens::side_box(&draw("    ", "")).is_none());
}

#[test]
fn a_form_with_previews_is_driven_over_the_recorded_pages_and_review() {
    use screens::recorded::{PREVIEW_FORM, PREVIEW_FORM_EXTRAS, PREVIEW_FORM_REVIEW, PREVIEW_FORM_TREE, recorded};
    let qs = preview_form();
    let first = recorded(PREVIEW_FORM);
    let shown = form_question(&first, &qs, 0).expect("the first page, without its box");
    assert_eq!((shown.other, shown.chat, shown.menu.highlight()), (None, Some(2), Some(0)));
    assert!(form_question(&first, &qs, 1).is_none());
    let tree = recorded(PREVIEW_FORM_TREE);
    assert_eq!(form_question(&tree, &qs, 0).and_then(|s| s.menu.highlight()), Some(1));
    let extras = recorded(PREVIEW_FORM_EXTRAS);
    let shown = form_question(&extras, &qs, 1).expect("the multi-select page");
    assert_eq!((shown.other, shown.submit, shown.marks.as_slice()), (Some(3), Some(4), &[false, false, false][..]));
    // Tree, then Logs with "alerts", then Short: the first key moves to Tree, then Enter.
    let answers = vec![
        Answer { picks: vec![1], text: None },
        Answer { picks: vec![0], text: Some("alerts".into()) },
        Answer { picks: vec![0], text: None },
    ];
    let mut run = FormRun { questions: qs.clone(), answers, expect: Expect::Opened(0), why: NOT_SHOWN };
    let (key, expect, _) = form_next(&run, &first).expect("a key");
    assert_eq!(key, down(1));
    run.expect = expect;
    let (key, expect, _) = form_next(&run, &tree).expect("Enter on Tree");
    assert_eq!((key, expect), (b"\r".to_vec(), Expect::Opened(1)));
    // A typed answer on a page without "Type something" stops before any key.
    let mut typed = run.clone();
    typed.answers[0] = Answer { picks: vec![], text: Some("mine".into()) };
    typed.expect = Expect::Opened(0);
    assert_eq!(form_next(&typed, &first).err(), Some(NO_FIELD));
    // The review shows every answer as the card holds them: Enter on "Submit answers".
    run.expect = Expect::Review(None);
    let (key, expect, _) = form_next(&run, &recorded(PREVIEW_FORM_REVIEW)).expect("Submit answers");
    assert_eq!((key, expect), (b"\r".to_vec(), Expect::Submitted));
}

#[test]
fn a_question_with_previews_shows_the_one_under_the_pointer_or_the_keys_and_copies_plain_text() {
    let mut f = Fixture::new(vec![layout_question()]);
    let now = Instant::now();
    f.screen("\x1b[2J", now);
    let tab = f.tab();
    let pane = tab.pane.as_mut().unwrap();
    pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
    let lay = |f: &mut Fixture, width: f32| {
        let pane = f.tab().pane.as_mut().unwrap();
        let mut parts = cards::parts(&pane.chat, &pane.model, width).expect("the question's card");
        let options = layout_question().options;
        preview::lay(&mut pane.chat.question, &mut parts, width, 1.0, &options);
        parts
    };
    // Wide: beside the choices, as tall as the tallest preview.
    let parts = lay(&mut f, 900.0);
    let side = parts.iter().find_map(|p| match p {
        cards::Part::Choices { side, .. } => Some(*side),
        _ => None,
    });
    let size = side.flatten().expect("the preview beside the list");
    assert_eq!(size.rows, 3);
    assert!(!parts.iter().any(|p| matches!(p, cards::Part::Preview(_))));
    // Narrow: under them.
    let parts = lay(&mut f, 420.0);
    assert!(parts.iter().any(|p| matches!(p, cards::Part::Preview(s) if s.w == 420.0 && s.rows == 3)));
    let previews = &mut f.chat().question.previews;
    assert_eq!(previews.copy_text(false).as_deref(), Some(layout_question().options[0].preview.as_str()));
    // ↓ shows the next option's (while the card is in view); the pointer over the third shows
    // it has none.
    f.chat().question.rect = Rect::new(0.0, 0.0, 420.0, 400.0);
    assert!(key(f.tab(), now, &KeyName::Down, Mods::default(), None));
    assert_eq!(
        f.chat().question.previews.copy_text(false).as_deref(),
        Some(layout_question().options[1].preview.as_str())
    );
    assert!(f.writes().is_empty(), "the keys only move the preview");
    f.chat().question.previews.hover(2);
    assert_eq!(f.chat().question.previews.copy_text(false), None);
    // Nothing to copy without a selection; the press goes nowhere near the terminal.
    f.chat().question.previews.hover(0);
    assert_eq!(f.chat().question.previews.copy_text(true), None);
    assert!(!press(f.tab(), now, Hit::Preview(0)) && !press(f.tab(), now, Hit::CopyPreview(0)));
    assert!(f.writes().is_empty());
    // A question without previews has no preview part.
    let mut plain = Fixture::new(vec![question(false)]);
    let pane = plain.tab().pane.as_mut().unwrap();
    let mut parts = cards::parts(&pane.chat, &pane.model, 700.0).unwrap();
    preview::lay(&mut pane.chat.question, &mut parts, 700.0, 1.0, &question(false).options);
    assert!(parts.iter().all(|p| !matches!(p, cards::Part::Preview(_) | cards::Part::Choices { side: Some(_), .. })));
}

#[test]
fn a_preview_question_on_the_screens_menu_card_is_answered_from_the_same_reading() {
    use screens::recorded::{PREVIEW_ASKED, PREVIEW_NONE, recorded};
    // The transcript does not hold the call (yet): the card is the screen's, without the box.
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.tab().term.screen = recorded(PREVIEW_ASKED);
    f.chat().output(now, true, false);
    f.sync();
    let menu = f.chat().question.menu.clone().expect("the screen's card");
    assert_eq!(menu.choices, ["Boxed", "Tree", "Plain", "Chat about this"]);
    // A click on Plain: the arrows go, then Enter once the screen shows Plain highlighted.
    assert!(press(f.tab(), now, Hit::Option(2)));
    assert_eq!(f.writes(), [down(2)], "the keys are checked against the card's own reading");
    assert_eq!(f.chat().question.error, None);
    f.tab().term.screen = recorded(PREVIEW_NONE);
    f.chat().output(now, true, false);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // Esc there too.
    let mut f = Fixture::idle();
    f.tab().term.screen = recorded(PREVIEW_ASKED);
    f.chat().output(now, true, false);
    f.sync();
    assert!(press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn four_tabs_and_descriptions_are_read_without_the_call_even_with_permission_like_wording() {
    use screens::recorded::{FORM_FOUR_SCREEN, recorded};
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.tab().term.screen = recorded(FORM_FOUR_SCREEN);
    f.sync();
    assert_eq!(f.decide(now), Some(Reason::Question));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    let pane = f.tab().pane.as_ref().unwrap();
    let parts = cards::parts(&pane.chat, &pane.model, 640.0).unwrap();
    assert!(parts.iter().any(|part| matches!(part, cards::Part::Tabs(tabs) if
        tabs.iter().map(|tab| tab.label.as_str()).eq(["Pre-DSP tap", "ReplayGain", "Spectrum", "Frame rate", "Submit"])
        && tabs[0].terminal && tabs.iter().all(|tab| tab.hit.is_none()))));
    assert!(parts.iter().any(|part| matches!(part, cards::Part::Choices { rows, .. } if
        rows.len() == 2 && rows[0].note == "Compare raw and processed levels.")));
    assert!(parts.iter().any(|part| matches!(part, cards::Part::Field { .. })));

    f.tab().term.screen = recorded(&FORM_FOUR_SCREEN.replace("4. Chat about this", "4. Unknown action"));
    f.sync();
    assert!(f.chat().question.menu.is_none());
    assert_eq!(f.decide(now), Some(Reason::QuestionTerminal));
    assert_eq!(Reason::QuestionTerminal.label(), "Answer Claude's question in the terminal.");
    f.chat().menus_off = true;
    f.tab().term.screen = recorded(screens::recorded::PERM_BASH);
    f.sync();
    assert_eq!(f.decide(now), Some(Reason::Permission));
    assert_eq!(Reason::Permission.label(), "Answer the permission question in the terminal.");
}

fn show_recording(f: &mut Fixture, fixture: &str, now: Instant) {
    f.tab().term.screen = screens::recorded::recorded(fixture);
    f.chat().output(now, true, false);
    advance(f.tab(), now, true);
}

#[test]
fn fast_screen_clicks_wait_for_each_tick_and_use_the_acknowledged_highlight() {
    use screens::recorded::*;
    let now = Instant::now();
    for second in [1, 2, 4] {
        let mut f = Fixture::idle();
        show_recording(&mut f, CC346_MULTI, now);
        assert!(press(f.tab(), now, Hit::Option(1)));
        assert!(press(f.tab(), now, Hit::Option(second)));
        assert_eq!(f.writes(), [down(1)]);
        show_recording(&mut f, CC346_MOVED, now);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        let revision = f.chat().question.revision;
        show_recording(&mut f, CC346_TICKED, now);
        assert_eq!(f.chat().question.revision, revision, "the same click can span the echo");
        if second == 1 {
            assert_eq!(f.writes(), [b"\r".to_vec()]);
            show_recording(&mut f, CC346_MOVED, now);
        } else {
            assert_eq!(f.writes(), [moves(1, second, &f.tab().term.screen)]);
            if second == 4 {
                show_recording(&mut f, CC346_SUBMIT, now);
                assert_eq!(f.writes(), [b"\r".to_vec()]);
                show_recording(&mut f, IDLE_NBSP, now);
            } else {
                let plum = CC346_TICKED.replace("> 2.", "  2.").replace("  3.", "> 3.");
                show_recording(&mut f, &plum, now);
                assert_eq!(f.writes(), [b"\r".to_vec()]);
                show_recording(&mut f, &plum.replace("[ ] Plum", "[√] Plum"), now);
            }
        }
        assert!(f.chat().question.step.is_none());
        assert!(f.chat().question.queued.is_empty());
        assert!(f.writes().is_empty());
    }
}

#[test]
fn escape_cancels_queued_ticks_and_submit_before_skipping_on_the_confirmed_screen() {
    use screens::recorded::*;
    let now = Instant::now();
    for moving in [false, true] {
        let mut f = Fixture::idle();
        show_recording(&mut f, if moving { CC346_MULTI } else { CC346_MOVED }, now);
        for at in [1, 2, 4] {
            assert!(press(f.tab(), now, Hit::Option(at)));
        }
        assert_eq!(f.writes(), [if moving { down(1) } else { b"\r".to_vec() }]);
        let later = now + SENDING_DELAY;
        advance(f.tab(), later, true);
        let pane = f.tab().pane.as_ref().unwrap();
        let parts = cards::parts(&pane.chat, &pane.model, 640.0).unwrap();
        assert!(matches!(parts.last(), Some(cards::Part::Foot { right, .. })
            if right.contains(&("Esc to skip", Hit::Escape))));
        if moving {
            assert!(press(f.tab(), later, Hit::Escape));
        } else {
            assert!(key(f.tab(), later, &KeyName::Escape, Mods::default(), None));
        }
        let card = &f.chat().question;
        assert!(!card.checked(card.menu.as_ref().unwrap(), 2, false));
        assert!(!card.can_skip_pending());
        assert!(f.writes().is_empty());
        show_recording(&mut f, if moving { CC346_MOVED } else { CC346_TICKED }, later);
        assert_eq!(f.writes(), [ESC.to_vec()]);
        show_recording(&mut f, IDLE_NBSP, later);
        assert!(f.writes().is_empty());
        assert!(f.chat().question.queued.is_empty());
    }
}

#[test]
fn escape_replaces_submit_even_after_navigation_to_submit_has_started() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    show_recording(&mut f, CC346_MOVED, now);
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert!(press(f.tab(), now, Hit::Option(4)));
    show_recording(&mut f, CC346_TICKED, now);
    assert_eq!(f.writes(), [b"\r".to_vec(), moves(1, 4, &f.tab().term.screen)]);
    assert!(press(f.tab(), now, Hit::Escape));
    show_recording(&mut f, CC346_SUBMIT, now);
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn a_replacement_question_cannot_inherit_a_draft_or_a_key() {
    use screens::recorded::*;
    let now = Instant::now();
    for replacement in [CC346_MOVED.replace("Fruits", "Snacks"), CC346_MOVED.replace("Plum", "Lime")] {
        let mut f = Fixture::idle();
        show_recording(&mut f, CC346_MULTI, now);
        f.chat().question.field.set_text("Kiwi");
        assert!(press(f.tab(), now, Hit::Option(1)));
        assert!(press(f.tab(), now, Hit::Option(4)));
        assert_eq!(f.writes(), [down(1)]);
        let subject = f.chat().question.step.as_ref().unwrap().subject.clone();
        show_recording(&mut f, &replacement, now);
        assert!(read(&subject, &f.tab().term.screen, None).is_none());
        let card = &f.chat().question;
        assert!(card.field.text().is_empty());
        assert!(card.step.is_none() && card.queued.is_empty());
        assert!(f.writes().is_empty());
    }
}

#[test]
fn a_pending_custom_answer_is_read_only_until_echo_or_failure() {
    use screens::recorded::*;
    let now = Instant::now();
    let on_plum = FORM_MULTI_PLUM.replace("[✔] Plum", "[ ] Plum");
    for fail in [false, true] {
        let mut f = Fixture::idle();
        show_recording(&mut f, &on_plum, now);
        assert!(press(f.tab(), now, Hit::Option(2)));
        f.chat().question.field.set_text("Kiwi");
        f.chat().focus_question_field(None);
        assert!(press(f.tab(), now, Hit::Answer));
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        for screen in [None, Some(FORM_MULTI_PLUM), Some(FORM_MULTI_TYPE)] {
            if let Some(screen) = screen {
                show_recording(&mut f, screen, now);
            }
            assert!(press(f.tab(), now, Hit::Field));
            let pane = f.tab().pane.as_mut().unwrap();
            let card = &pane.chat.question;
            assert!(!card.focus && card.hit.is_none());
            assert!(!card.focus_stops_for(&pane.model).iter().any(|(h, _)| matches!(h, Hit::Field | Hit::Answer)));
            let parts = cards::parts(&pane.chat, &pane.model, 640.0).unwrap();
            assert!(parts.iter().any(|p| matches!(p, cards::Part::Field { send: cards::Send::Pending, .. })));
            text(&mut pane.chat, &pane.model, now, "Mango");
            assert_eq!(pane.chat.question.field.text(), "Kiwi");
        }
        assert_eq!(f.writes(), [down(1), b"Kiwi".to_vec()]);
        if fail {
            advance(f.tab(), now + STEP, true);
            assert_eq!(f.chat().question.field.text(), "Kiwi");
            assert!(press(f.tab(), now + STEP, Hit::Field));
            assert!(f.chat().question.focus);
        } else {
            show_recording(&mut f, FORM_MULTI_TYPED, now);
            assert!(f.chat().question.field.text().is_empty());
        }
        assert!(!f.chat().question.answer_pending());
    }
}

#[test]
fn a_queued_custom_answer_and_next_follow_the_last_tick_in_order() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let on_plum = FORM_MULTI_PLUM.replace("[✔] Plum", "[ ] Plum");
    show_recording(&mut f, &on_plum, now);
    f.chat().question.field.set_text("Kiwi");
    for hit in [Hit::Option(2), Hit::Answer, Hit::Option(4)] {
        assert!(press(f.tab(), now, hit));
    }
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    show_recording(&mut f, FORM_MULTI_PLUM, now);
    assert_eq!(f.writes(), [down(1)]);
    show_recording(&mut f, FORM_MULTI_TYPE, now);
    assert_eq!(f.writes(), [b"Kiwi".to_vec()]);
    show_recording(&mut f, FORM_MULTI_TYPED, now);
    assert_eq!(f.writes(), [down(1)]);
    show_recording(&mut f, FORM_MULTI_NEXT, now);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    show_recording(&mut f, FORM_SECOND, now);
    assert!(f.chat().question.queued.is_empty());
    assert!(f.writes().is_empty());
}

#[test]
fn a_wrong_or_late_tick_drops_queued_marks_and_submit() {
    use screens::recorded::*;
    for late in [false, true] {
        let now = Instant::now();
        let mut f = Fixture::idle();
        show_recording(&mut f, CC346_MOVED, now);
        for at in [1, 2, 4] {
            assert!(press(f.tab(), now, Hit::Option(at)));
        }
        assert_eq!(f.writes(), [b"\r".to_vec()]);
        let card = &f.chat().question;
        assert!(card.checked(card.menu.as_ref().unwrap(), 2, false));
        if late {
            advance(f.tab(), now + QUEUE_WAIT, true);
            show_recording(&mut f, CC346_TICKED, now + QUEUE_WAIT);
        } else {
            show_recording(&mut f, &CC346_TICKED.replace("[ ] Apple", "[√] Apple"), now);
        }
        let card = &f.chat().question;
        assert!(!card.checked(card.menu.as_ref().unwrap(), 2, false));
        assert_eq!(card.error, Some(QUEUE_STOPPED));
        assert!(card.queued.is_empty());
        assert!(f.writes().is_empty());
    }
}

#[test]
fn next_discards_the_unadded_draft_without_replaying_the_form_entrance() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    show_recording(&mut f, FORM_MULTI, now);
    let appearance = f.chat().question.appearance_gen;
    f.chat().question.field.set_text("Kiwi");
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    show_recording(&mut f, FORM_MULTI_APPLE, now);
    assert_eq!(f.chat().question.field.text(), "Kiwi");
    assert!(press(f.tab(), now, Hit::Option(4)));
    assert_eq!(f.writes(), [moves(0, 4, &f.tab().term.screen)]);
    let next = FORM_MULTI_APPLE.replace("❯ 1.", "  1.").replace("     Next", "❯    Next");
    show_recording(&mut f, &next, now);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    f.chat().question.error = Some(DIGIT_FIRST);
    show_recording(&mut f, FORM_SECOND, now);
    let card = &f.chat().question;
    assert_eq!(card.appearance_gen, appearance);
    assert!(card.field.text().is_empty());
    assert_eq!(card.error, None);
    assert!(card.step.is_none());
}

#[test]
fn a_typed_answer_on_the_last_row_of_a_screen_form_waits_for_its_exact_echo() {
    use screens::recorded::{ASK340_FORM_SECOND, recorded};
    let mut f = Fixture::idle();
    let now = Instant::now();
    let page = recorded(ASK340_FORM_SECOND);
    f.tab().term.screen = page;
    let refresh = |f: &mut Fixture| {
        f.chat().output(now, true, false);
        advance(f.tab(), now, true);
        f.writes()
    };
    assert!(refresh(&mut f).is_empty());
    f.chat().question.field.set_text("medium");
    assert!(press(f.tab(), now, Hit::Answer));
    assert_eq!(f.writes(), [down(2)]);
    // Keep the recording's tab highlights and option descriptions. Move only the cursor
    // marker and echo the answer, as the terminal does on this last row.
    f.screen("\x1b[16;3H \x1b[20;3H❯", now);
    assert_eq!(refresh(&mut f), [b"medium".to_vec()]);
    f.screen("\x1b[20;8H\x1b[Kmed", now);
    assert!(refresh(&mut f).is_empty());
    f.screen("\x1b[20;11Hium", now);
    assert_eq!(refresh(&mut f), [b"\r".to_vec()]);
    assert!(refresh(&mut f).is_empty());
}

#[test]
fn screen_form_keys_follow_recorded_pages_and_submit_only_the_displayed_review() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    let show = |f: &mut Fixture, fixture: &str| {
        f.tab().term.screen = recorded(fixture);
        f.chat().output(now, true, false);
        advance(f.tab(), now, true);
    };
    show(&mut f, PREVIEW_FORM);
    let menu = f.chat().question.menu.as_ref().unwrap();
    assert_eq!(menu.form.as_ref().unwrap().current, Some(0));
    assert_eq!(menu.choices, ["Boxed", "Tree", "Chat about this"]);
    assert!(press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [down(1)]);
    advance(f.tab(), now, true);
    assert!(f.writes().is_empty(), "a fresh screen must show the highlight");
    show(&mut f, PREVIEW_FORM_TREE);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    show(&mut f, PREVIEW_FORM_EXTRAS);
    let menu = f.chat().question.menu.as_ref().unwrap();
    let form = menu.form.as_ref().unwrap();
    assert_eq!(form.current, Some(1));
    assert_eq!(form.questions[0], ("Layout".into(), true));
    assert_eq!(menu.choices[4], "Next");
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()], "tick Logs, no navigation");

    let mut f = Fixture::idle();
    show(&mut f, FORM_MULTI_TYPE);
    f.chat().question.field.set_text("Kiwi");
    assert!(press(f.tab(), now, Hit::Answer));
    assert_eq!(f.writes(), [b"Kiwi".to_vec()]);
    show(&mut f, FORM_MULTI_TYPED);
    assert!(f.writes().is_empty(), "typing on a checkbox must not press Enter");
    assert!(f.chat().question.step.is_none());
    assert!(press(f.tab(), now, Hit::Option(4)));
    assert_eq!(f.writes(), [down(1)]);
    show(&mut f, FORM_MULTI_NEXT);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    show(&mut f, FORM_SECOND);
    assert_eq!(f.chat().question.menu.as_ref().unwrap().form.as_ref().unwrap().current, Some(1));

    show(&mut f, FORM_REVIEW);
    let pane = f.tab().pane.as_ref().unwrap();
    let parts = cards::parts(&pane.chat, &pane.model, 640.0).unwrap();
    assert!(parts.iter().any(|part| matches!(part, cards::Part::Answers(rows) if
        rows[0].1 == "Apple, Plum, Kiwi" && rows[1].1 == "Large")));
    let on_cancel =
        FORM_REVIEW.replace("❯ 1. Submit answers", "  1. Submit answers").replace("  2. Cancel", "❯ 2. Cancel");
    show(&mut f, &on_cancel);
    assert!(!press(f.tab(), now, Hit::Option(0)), "a stale choice hit is not a review confirmation");
    assert!(press(f.tab(), now, Hit::ScreenSubmit));
    assert_eq!(f.writes(), [moves(1, 0, &f.tab().term.screen)]);
    show(&mut f, &FORM_REVIEW.replace("→ Large", "→ Small"));
    assert!(f.writes().is_empty(), "the review changed since the click");
    show(&mut f, FORM_REVIEW);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn an_old_screen_form_hit_cannot_answer_the_new_page_or_review() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.tab().term.screen = recorded(FORM_MULTI);
    f.sync();
    f.chat().question.painted_form = f.chat().question.menu.clone();
    f.tab().term.screen = recorded(FORM_SECOND);
    f.sync();
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());
    f.tab().term.screen = recorded(FORM_REVIEW);
    f.sync();
    assert!(press(f.tab(), now, Hit::Option(0)));
    assert!(f.writes().is_empty());
}

#[test]
fn chat_about_this_under_its_rule_is_the_highlight_when_the_last_option_keeps_its_mark() {
    use screens::recorded::{PREVIEW_ASKED, PREVIEW_CHAT, PREVIEW_NONE, recorded};
    // One Down below "3. Plain": both rows carry `❯`, in the same colours (recorded).
    let screen = recorded(PREVIEW_CHAT);
    let marked = (0..screen.rows()).filter(|&r| screen.row_text(r).trim_start().starts_with('❯')).count();
    assert!(marked >= 2, "the recording has both marks");
    let (menu, _, chat) = question_menu(&screen, &layout_question(), false).expect("the question");
    assert_eq!((menu.highlight(), chat), (Some(3), Some(3)));
    assert_eq!(menu_shown(&screen).and_then(|m| m.choices.get(3).cloned()).as_deref(), Some("Chat about this"));
    // Without the mark on "Chat about this" the option's mark is the highlight, as before.
    let (menu, ..) = question_menu(&recorded(PREVIEW_NONE), &layout_question(), false).unwrap();
    assert_eq!(menu.highlight(), Some(2));

    // The screen's card: its "Chat about this" (Option 3) moves one Down from Plain, sees the
    // move on this screen, and only then presses Enter.
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.tab().term.screen = recorded(PREVIEW_NONE);
    f.chat().output(now, true, false);
    f.sync();
    assert!(press(f.tab(), now, Hit::Option(3)));
    assert_eq!(f.writes(), [down(1)]);
    f.tab().term.screen = recorded(PREVIEW_CHAT);
    f.chat().output(now, true, false);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()], "the move was seen");
    assert_eq!(f.chat().question.error, None);

    // The card built from the call: "Chat about this" walks three rows down from Boxed.
    let mut f = Fixture::new(vec![layout_question()]);
    f.tab().term.screen = recorded(PREVIEW_ASKED);
    f.chat().output(now, true, false);
    f.sync();
    assert!(press(f.tab(), now, Hit::ChatAbout));
    assert_eq!(f.writes(), [down(3)]);
    f.tab().term.screen = recorded(PREVIEW_CHAT);
    f.chat().output(now, true, false);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert_eq!(f.chat().question.error, None);
}

/// `AGENT_MESSAGE_SENT` with its input's placeholder gone: Claude Code shows the agent (`◯ main`,
/// the agent's row filled) with nothing naming it on the input.
fn shown_without_placeholder() -> String {
    use screens::recorded::AGENT_MESSAGE_SENT;
    let dim = "\x1b[0;2mMessage @general-purpose…\x1b[0m";
    assert!(AGENT_MESSAGE_SENT.contains(dim));
    AGENT_MESSAGE_SENT.replace(dim, "")
}

/// A message for the main session never goes while the agent list has the keys (Enter would go to
/// its row), whichever way the send was asked for; it waits.
#[test]
fn a_main_message_waits_while_the_agent_list_has_the_keys() {
    use crate::view::chat::Intent;
    use crate::view::chat::submission::blocked;
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    for fixture in [AGENT_MESSAGE_LIST, AGENT_MESSAGE_HIGHLIGHTED, AGENT_MESSAGE_BACK, AGENT_MESSAGE_BACK_LIST] {
        f.show(fixture, now);
        for intent in [Intent::Draft, Intent::Now, Intent::Override, Intent::Slash] {
            assert_eq!(blocked(f.tab(), now, intent), Some(agent_send::LIST_HAS_KEYS), "{intent:?}");
        }
    }
    f.show(AGENT_MESSAGE_IDLE, now);
    assert_ne!(blocked(f.tab(), now, Intent::Override), Some(agent_send::LIST_HAS_KEYS));
    // Held, not refused: it goes once the input has the keys again.
    f.show(AGENT_MESSAGE_BACK, now);
    f.chat().editor.set("hello main".into());
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert!(f.chat().queue.is_some(), "the message waits");
}

/// A pick that stops with the list holding the keys says so.
#[test]
fn a_pick_that_stops_with_the_list_open_says_so() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.tab().pane.as_mut().unwrap().model.agent = Some("a-Count slowly".into());
    f.show(AGENT_MESSAGE_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    f.chat().editor.set("Reply with kilo".into());
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.writes(), [down(1)]);
    f.show(AGENT_MESSAGE_LIST, now);
    // No key may go (the window holds them back) until the step's time is up.
    advance(f.tab(), now + Duration::from_secs(3), false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::LIST_LEFT));
    assert_eq!(f.chat().editor.text, "Reply with kilo");
}

/// No send to an agent while another send is on its way (to the agent or to the main session).
#[test]
fn a_message_to_an_agent_waits_for_the_send_before_it() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.tab().pane.as_mut().unwrap().model.agent = Some("a-Count slowly".into());
    f.show(AGENT_MESSAGE_IDLE, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    let generation = f.tab().pane.as_ref().unwrap().model.chat.generation;
    f.chat().queue_draft(generation);
    f.chat().editor.set("Reply with kilo".into());
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(agent_send::BUSY));
}

/// The message goes straight in only when the list's filled row is this agent: another agent of
/// the same type has the same placeholder. Keys typed in the terminal forget what Chat picked.
#[test]
fn the_straight_way_in_needs_this_agent_shown() {
    use crate::view::agent_status::Listed;
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.agent("Other count");
    f.show(AGENT_MESSAGE_SENT, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.writes();
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.agent = Some("a-Other count".into());
    pane.model.listed.insert("a-Other count".into(), Listed::Running);
    f.chat().question.cli_agent = Some("a-Other count".into());
    f.chat().editor.set("Reply with kilo".into());
    AppState::chat_send(f.tab(), now, false);
    assert!(f.writes().is_empty(), "not pasted into another agent of the same type");
    assert_eq!(f.chat().error, Some(agent_send::UNLISTED));
    // Terminal input: Chat no longer knows which agent shows.
    let info = f.tab().pane.as_ref().unwrap().model.chat.clone();
    f.chat().invalidate_input(&info, None);
    assert_eq!(f.chat().question.cli_agent, None);
}

/// A main message waits while Chat left Claude Code on an agent, or while the list's `main` row
/// is not the filled one, even with no placeholder to say so.
#[test]
fn a_main_message_waits_while_an_agent_shows_by_any_sign() {
    use crate::view::chat::Intent;
    use crate::view::chat::submission::blocked;
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.show(&shown_without_placeholder(), now);
    assert_eq!(screens::viewing_agent(&f.tab().term.screen), None);
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(agent_send::SHOWS_AGENT), "`◯ main`");
    f.show(AGENT_MESSAGE_IDLE, now);
    assert_ne!(blocked(f.tab(), now, Intent::Draft), Some(agent_send::SHOWS_AGENT));
    f.chat().question.cli_agent = Some("a1".into());
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(agent_send::SHOWS_AGENT), "Chat left it on one");
}

/// Stop agent ends with Esc: it is not offered while Claude Code shows an agent.
#[test]
fn stop_agent_is_not_offered_while_an_agent_shows() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.show(AGENT_MESSAGE_IDLE, now);
    f.sync();
    assert_eq!(f.chat().question.agents.len(), 1, "offered on main");
    for screen in [AGENT_MESSAGE_SENT.to_owned(), shown_without_placeholder()] {
        f.show(&screen, now);
        f.sync();
        assert!(f.chat().question.agents.is_empty());
    }
}

/// Back right after a pick, with the list still holding the keys on the agent it shows: ↑ to
/// main (↓ cannot reach it from there), Enter, then Esc once main shows.
#[test]
fn back_from_a_pick_moves_up_to_main() {
    use screens::recorded::*;
    let now = Instant::now();
    let mut f = Fixture::idle();
    f.agent("Count slowly");
    f.show(AGENT_MESSAGE_VIEWING, now);
    f.app.progress_chat_tabs(now + STEP, true);
    f.chat().question.cli_agent = Some("a-Count slowly".into());
    f.writes();
    let up = mdshared_term::input::encode_key(mdshared_term::Key::Up, mdshared_term::Mods::NONE, &Default::default());
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [up], "↑ from the shown agent's row");
    f.show(AGENT_MESSAGE_BACK_LIST, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Enter on main");
    f.show(AGENT_MESSAGE_BACK, now);
    advance(f.tab(), now, true);
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(AGENT_MESSAGE_IDLE, now);
    advance(f.tab(), now, true);
    assert_eq!(f.chat().question.cli_agent, None);
}

#[test]
fn a_forms_card_keeps_its_tallest_height_while_its_questions_are_answered() {
    // Owner, 2026-12-04: the card resized from big to normal and back between a question's parts,
    // so it jumped under the pointer. Fruits has three choices, Size two.
    let qs = [fruits(), size()];
    let mut f = Fixture::new(qs.to_vec());
    let now = Instant::now();
    f.screen(&form_screen(&qs, 0, 0, &[false; 3], None), now);
    f.sync();
    let place = |f: &mut Fixture| {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.chat.layout.conversation = Rect::new(0.0, 0.0, 700.0, 900.0);
        pane.chat.layout.box_frame = Rect::new(0.0, 910.0, 700.0, 90.0);
        super::place(&mut pane.chat, &pane.model);
        (pane.chat.question.rect, cards::height(pane.chat.question.laid.as_ref().unwrap(), pane.chat.question.density))
    };
    let (first, base_h) = place(&mut f);
    assert!(first.h > 0.0);
    // Validation notice grows the card; clearing it keeps the taller height so nothing jumps.
    assert!(press(f.tab(), now, Hit::Submit));
    let (with_err, err_h) = place(&mut f);
    assert!(err_h > base_h, "status row adds height");
    assert!(press(f.tab(), now, Hit::FormOption(0, 0)));
    let (cleared, cleared_h) = place(&mut f);
    assert!(cleared_h < err_h, "content height shrinks once status clears");
    assert_eq!(cleared, with_err, "the card keeps its place and tallest height");
    assert!(f.chat().question.natural < cleared.h, "natural stays the content's height");
    assert!(!f.chat().question.wheel_card(cleared.cx(), cleared.cy(), -1.0));
    // Another width measures again.
    let pane = f.tab().pane.as_mut().unwrap();
    pane.chat.layout.box_frame = Rect::new(0.0, 910.0, 500.0, 90.0);
    super::place(&mut pane.chat, &pane.model);
    let narrow = pane.chat.question.natural;
    assert!((pane.chat.question.rect.h - narrow).abs() < 0.5, "not the wide card's kept height");
}

#[test]
fn a_kept_height_goes_with_another_call_and_with_no_question() {
    let at = |offset| claude_switch_core::transcript::ItemId { offset, block: 0 };
    let mut kept = None;
    let key = Some((1, Some(at(10)), 700f32.to_bits(), 1f32.to_bits()));
    assert_eq!(super::kept_height(&mut kept, key, 300.0), 300.0);
    assert_eq!(super::kept_height(&mut kept, key, 200.0), 300.0, "kept while the same call");
    let other = Some((1, Some(at(20)), 700f32.to_bits(), 1f32.to_bits()));
    assert_eq!(super::kept_height(&mut kept, other, 200.0), 200.0, "another call starts again");
    assert_eq!(super::kept_height(&mut kept, None, 150.0), 150.0, "answered: no question");
    assert_eq!(kept, None);
    assert_eq!(super::kept_height(&mut kept, key, 120.0), 120.0, "the old call is not remembered");
}

#[test]
fn claude_code_2_1_340s_question_form_and_review_are_read_and_driven() {
    use screens::recorded::{
        ASK340, ASK340_FORM, ASK340_FORM_NEXT, ASK340_FORM_REVIEW, ASK340_FORM_SECOND, ASK340_FORM_TYPED, ASK340_TYPED,
        recorded,
    };
    // One question: "Ask · Colour" over it, "Type something else" after the options, no "Chat
    // about this".
    let option = |label: &str| QuestionOption { label: label.into(), ..Default::default() };
    let colour = Question {
        header: "Colour".into(),
        question: "Which colour do you prefer?".into(),
        options: vec![option("Red (warm)"), option("Green (calm)"), option("Blue (cool)")],
        multi_select: false,
    };
    let asked = recorded(ASK340);
    let (menu, other, chat) = question_menu(&asked, &colour, false).expect("the question");
    assert_eq!((menu.highlight(), other, chat), (Some(0), Some(3), None));
    assert!(pristine(false, &menu.entries[3].text));
    let panel = screens::panel(&asked).expect("a panel");
    assert!(panel.question && panel.form.is_none());
    assert_eq!((panel.header.as_str(), panel.title.as_str()), ("Colour", "Which colour do you prefer?"));
    let (menu, other, _) = question_menu(&recorded(ASK340_TYPED), &colour, true).expect("the typed question");
    assert_eq!((menu.highlight(), other), (Some(3), Some(3)));
    assert!(typed_shows(false, &menu.entries[3].text, "my own answer"));

    // A form: its tab row names the questions, the current one in reverse video.
    let qs = vec![fruits(), size()];
    let first = recorded(ASK340_FORM);
    let form = screens::panel(&first).and_then(|p| p.form).expect("the form's first page");
    assert_eq!((form.questions, form.current), (vec![("Fruits".into(), false), ("Size".into(), false)], Some(0)));
    let shown = form_question(&first, &qs, 0).expect("the first question");
    assert_eq!(
        (shown.other, shown.submit, shown.chat, shown.marks.as_slice()),
        (Some(3), Some(4), None, &[false; 3][..])
    );
    assert!(form_question(&first, &qs, 1).is_none());
    let second = recorded(ASK340_FORM_SECOND);
    let form = screens::panel(&second).and_then(|p| p.form).expect("the form's second page");
    assert_eq!((form.questions, form.current), (vec![("Fruits".into(), true), ("Size".into(), false)], Some(1)));

    // "kiwi" typed for the first, "medium" for the second, as recorded.
    let answers = vec![
        Answer { picks: vec![], text: Some("kiwi".into()) },
        Answer { picks: vec![], text: Some("medium".into()) },
    ];
    let run = |expect: Expect| FormRun { questions: qs.clone(), answers: answers.clone(), expect, why: "" };
    let next = |expect: Expect, screen: &Screen| form_next(&run(expect), screen).map(|(key, expect, _)| (key, expect));
    let blank = "[ ] Type something else".to_owned();
    let shows =
        |cursor: usize, other: &str| Expect::Shows { at: 0, cursor, marks: vec![false; 3], other: other.into() };
    assert_eq!(next(Expect::Opened(0), &first), Ok((down(3), shows(3, &blank))));
    let typed = Expect::Typed { at: 0, cursor: 3, marks: vec![false; 3], text: "kiwi".into() };
    assert_eq!(next(typed, &recorded(ASK340_FORM_TYPED)), Ok((down(1), shows(4, "[✔] kiwi"))));
    assert_eq!(next(shows(4, "[✔] kiwi"), &recorded(ASK340_FORM_NEXT)), Ok((b"\r".to_vec(), Expect::Opened(1))));
    let other = Expect::Shows { at: 1, cursor: 2, marks: vec![], other: "Type something else".into() };
    assert_eq!(next(Expect::Opened(1), &second), Ok((down(2), other)));

    // The review pairs each header with its answer, above a footer.
    let review = recorded(ASK340_FORM_REVIEW);
    let read = screens::review(&review).expect("the review");
    assert_eq!(read.answers, [("Fruits".into(), "kiwi".into()), ("Size".into(), "medium".into())]);
    assert_eq!(read.highlight, Some(0));
    let form = screens::panel(&review).and_then(|p| p.form).expect("the review's form");
    assert_eq!(form.current, Some(2));
    assert_eq!(screens::context_boundary(&review), Some(11), "the rule over the tab row");
    assert_eq!(next(Expect::Review(None), &review), Ok((b"\r".to_vec(), Expect::Submitted)));
    let wrong = FormRun {
        questions: qs.clone(),
        answers: vec![answers[0].clone(), Answer { picks: vec![0], text: None }],
        expect: Expect::Review(None),
        why: "",
    };
    assert_eq!(form_next(&wrong, &review).map(|n| n.1), Err(REVIEW_DIFFERS));
}

#[test]
fn claude_code_2_1_340s_tab_row_is_told_apart_from_a_header_and_from_text() {
    assert_eq!(
        screens::ask_tabs("Ask  Fruits ✔   Size   Submit"),
        Some(vec![("Fruits".into(), true), ("Size".into(), false)])
    );
    assert_eq!(screens::ask_tabs("Ask  Size √   Speed √  Submit").map(|t| t.len()), Some(2));
    assert!(screens::ask_tabs("Ask · Colour").is_none());
    assert!(screens::ask_tabs("Ask  Submit").is_none(), "no question");
    assert!(screens::ask_tabs("Ask him to Submit").is_none(), "one space: prose");
    assert!(screens::tab_bar("Ask Fruits ✔ Size Submit"));
    assert!(!screens::tab_bar("Ask · Colour"));
}

#[test]
fn the_card_offers_chat_about_this_only_while_the_terminal_does() {
    use screens::recorded::{ASK_SINGLE, ASK340, recorded};
    let option = |label: &str| QuestionOption { label: label.into(), ..Default::default() };
    let colour = Question {
        header: "Colour".into(),
        question: "Which colour do you prefer?".into(),
        options: vec![option("Red (warm)"), option("Green (calm)"), option("Blue (cool)")],
        multi_select: false,
    };
    let offered = |fixture: &str| {
        let mut f = Fixture::new(vec![colour.clone()]);
        f.tab().term.screen = recorded(fixture);
        let tab = f.tab();
        let pane = tab.pane.as_mut().unwrap();
        pane.chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
        let parts = cards::parts(&pane.chat, &pane.model, 640.0).expect("the question's card");
        parts
            .iter()
            .any(|p| matches!(p, cards::Part::Foot { left, .. } if left.iter().any(|(_, hit)| *hit == Hit::ChatAbout)))
    };
    assert!(offered(ASK_SINGLE), "up to Claude Code 2.1.339");
    assert!(!offered(ASK340), "2.1.340 has no such row");
}

#[test]
fn a_question_whose_footer_ends_with_esc_to_cancel_is_not_a_permission_prompt() {
    let is_prompt = |text: &str| {
        let mut screen = Screen::new(90, 14, 0);
        screen.feed(text.as_bytes());
        crate::attention::screen_permission_prompt(&screen)
    };
    // 2.1.340: a yes/no question with "No, stop here" typed into "Type something else".
    assert!(!is_prompt(
        "Would you like to continue now?\r\n❯ 1. Yes\r\n     A warm, energetic colour.\r\n  2. No, stop here\r\n\r\n\
         ↑/↓ to navigate · Enter to submit · Esc to cancel"
    ));
    // 2.1.332 to 2.1.339: a "Do you want to" question with previews and "Chat about this".
    assert!(!is_prompt(
        "Do you want to keep it?\r\n❯ 1. Yes\r\n  2. Tree\r\n  3. No\r\n\r\n  Chat about this\r\n\r\n\
         Enter to select · ↑/↓ to navigate · n to add notes · Esc to cancel"
    ));
    // The prompts themselves, before and from 2.1.340.
    assert!(is_prompt("Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\n\r\nEsc to cancel · Tab to amend"));
    assert!(is_prompt(
        "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\n\r\nTab to amend · ctrl+x r to report unwanted prompt · Esc to cancel"
    ));
}

/// A 2.1.340 fixture as a narrow pane draws it: the footer wrapped after its second `·`.
fn footer_wrapped(fixture: &str) -> String {
    let mut lines: Vec<String> = fixture.lines().map(str::to_owned).collect();
    let at = lines.iter().position(|line| line.contains("navigate")).expect("the footer");
    let cut = lines[at].match_indices('·').nth(1).map(|(i, dot)| i + dot.len()).expect("two separators");
    let rest = format!("  {}", lines[at][cut..].trim_start());
    lines[at].truncate(cut);
    lines.insert(at + 1, rest);
    // The screen keeps its size: a blank row under the footer gives way.
    let blank = (at + 2..lines.len()).find(|&i| lines[i].trim().is_empty()).expect("a blank row under it");
    lines.remove(blank);
    lines.join("\n") + "\n"
}

#[test]
fn claude_code_2_1_340s_form_and_review_read_with_their_footer_wrapped() {
    use screens::recorded::{ASK340_FORM, ASK340_FORM_REVIEW, recorded};
    let qs = vec![fruits(), size()];
    let first = recorded(&footer_wrapped(ASK340_FORM));
    assert!(screens::form_waits(&first));
    let form = screens::panel(&first).and_then(|p| p.form).expect("the form's first page");
    assert_eq!(form.current, Some(0));
    assert_eq!(form_question(&first, &qs, 0).expect("the first question").other, Some(3));
    let review = recorded(&footer_wrapped(ASK340_FORM_REVIEW));
    assert!(screens::form_waits(&review));
    assert!(screens::review(&review).is_some(), "the review reads");
}

#[test]
fn on_a_2_1_340_form_typed_text_starting_with_chat_about_this_is_the_typed_answer() {
    use screens::recorded::{ASK340_FORM_SECOND, recorded};
    let qs = vec![fruits(), size()];
    let typed = recorded(&ASK340_FORM_SECOND.replace("3. Type something else", "3. Chat about this later"));
    let shown = form_question(&typed, &qs, 1).expect("the second question");
    assert_eq!((shown.other, shown.chat), (Some(2), None));
    assert_eq!(shown.typed, "Chat about this later");
}

#[test]
fn a_2_1_340_review_with_a_tab_left_unticked_is_not_read() {
    use screens::recorded::{ASK340_FORM_REVIEW, recorded};
    assert!(screens::review(&recorded(ASK340_FORM_REVIEW)).is_some());
    let unticked = ASK340_FORM_REVIEW.replacen("Size ✔", "Size  ", 1);
    assert_ne!(unticked, ASK340_FORM_REVIEW);
    assert!(screens::review(&recorded(&unticked)).is_none());
}

#[test]
fn review_drawer_owns_navigation_and_interrupt() {
    use crate::termkeys::{self, KeyAction, Keyboard};
    use mdshared_ui::keys::{KeyName, Mods};
    for card in [false, true] {
        for selected in [false, true] {
            let mut f = Fixture::new(vec![question(false)]);
            let pane = f.tab().pane.as_mut().unwrap();
            pane.ui.set_chat(true);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut bmp = mdshared_text::Bitmap::new(900, 600);
            let mut p = mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.);
            pane.model.items.insert(
                ItemId { offset: 1, block: 0 },
                Item { timestamp: None, kind: ItemKind::Assistant { thought: false, markdown: "old answer".into() } },
            );
            pane.model.groups = crate::view::model::group(&pane.model.items);
            pane.ui.draw(
                &mut p,
                &mdshared_ui::theme::DARK,
                mdshared_ui::gfx::Rect::new(0., 0., 900., 600.),
                &mut pane.model,
                (-1., -1.),
                Instant::now(),
                false,
            );
            pane.ui.focused = true;
            f.app.session_view.text_focus = true;
            let ctrl = Mods { ctrl: true, ..Default::default() };
            if selected {
                assert!(f.app.session_key(900., &KeyName::Char('a'), ctrl));
                assert!(f.tab().pane.as_ref().unwrap().ui.selected_text().is_some());
            }
            if card {
                assert!(press(f.tab(), Instant::now(), Hit::Open));
            } else {
                f.chat().toggle_drawer();
            }
            assert!(!f.app.chat_takes_input());
            for key in [
                KeyName::PageUp,
                KeyName::PageDown,
                KeyName::Home,
                KeyName::End,
                KeyName::Char('a'),
                KeyName::Escape,
                KeyName::Char('c'),
            ] {
                let mods = if matches!(key, KeyName::Char(_)) { ctrl } else { Mods::default() };
                assert!(!f.app.session_key(900., &key, mods), "{key:?}");
            }
            assert!(!f.app.session_view.text_focus && !f.tab().pane.as_ref().unwrap().ui.focused);
            if !mdshared_ui::keys::MAC {
                assert_eq!(
                    termkeys::key(Some(&KeyName::Char('c')), ctrl, None, &Default::default(), false, Keyboard::Claude),
                    KeyAction::Send(vec![3])
                );
            }
        }
    }
}

#[test]
fn accents_and_joined_emoji_stay_in_the_view_without_the_box() {
    use screens::recorded::{PREVIEW_ASKED, recorded};
    let joined = crate::term::JOINED;
    let mut screen = recorded(PREVIEW_ASKED);
    let (_, rows) = screens::side_box(&screen).expect("the box beside the choices");
    assert!(rows.start > 0);
    screen.feed(format!("\x1b7\x1b[1;1H\x1b[2K{joined}| end\x1b8").as_bytes());
    let view = screens::question_view(&screen);
    assert!(matches!(view, std::borrow::Cow::Owned(_)), "a copy was made");
    assert_eq!(view.row_text(0), format!("{joined}| end"));
    assert_eq!(view.line(0), screen.line(0));
}
