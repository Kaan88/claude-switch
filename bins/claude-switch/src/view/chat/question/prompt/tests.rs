//! The card for a permission prompt read from the screen alone, on a tab gated like a real one and
//! fed the prompts recorded from Claude Code 2.1.332: a subagent's (the main transcript holds no
//! pending call then) and the two prompts of two calls made in one message.
use super::*;

fn handover_read(screen: &Screen, saved: &Path) -> Option<(Prompt, usize)> {
    super::handover_read(screen, saved, false)
}

/// The recorded permission box has a one-cell margin. In Ink, each full 99-cell text
/// row is followed by a real newline and the margin again, not a terminal wrap.
fn ink_read(path: &str) -> String {
    format!("Read({path})")
        .as_bytes()
        .chunks(99)
        .map(|row| std::str::from_utf8(row).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n ")
}

#[test]
fn the_recorded_read_matches_only_its_full_path_and_the_one_time_yes() {
    use screens::recorded::{PERM_READ_OUTSIDE, recorded};
    use std::path::Path;
    let screen = recorded(PERM_READ_OUTSIDE);
    let saved = Path::new(r"\\?\c:/USERS/user1/AppData/Local/Temp/cs-hand/data/handover/one/h.md");
    let (prompt, choice) = handover_read(&screen, saved).expect("the real manual-mode Read");
    assert_eq!((choice, prompt.choices[choice].as_str()), (0, "Yes"));
    #[cfg(windows)]
    {
        let screen = recorded(&PERM_READ_OUTSIDE.replace(r"\one\h.md)", r"\öNE\h.md)"));
        let saved = Path::new(r"\\?\c:/USERS/user1/AppData/Local/Temp/cs-hand/data/handover/Öne/H.md");
        assert!(handover_read(&screen, saved).is_some(), "Windows compares non-ASCII case ordinally");
    }
    for bad in [
        r"h.md",
        r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\H.md.old",
        r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\.\h.md",
        r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\two\h.md",
    ] {
        assert!(handover_read(&screen, Path::new(bad)).is_none(), "{bad}");
    }
}

#[test]
fn a_software_wrapped_read_requires_full_rows_and_the_exact_ink_margin() {
    use screens::recorded::{PERM_READ_OUTSIDE, recorded};

    let original = r"Read(C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md)";
    let path = format!(r"C:\data\{}\handover.md", "long".repeat(60));
    let call = ink_read(&path);
    // recorded() accepts newline-delimited rows, including the actual margin on each continuation.
    let draw = |call: &str| recorded(&PERM_READ_OUTSIDE.replace(original, &call.replace("\r\n", "\n")));
    let screen = draw(&call);
    let row = (0..screen.rows()).find(|&i| screen.row_text(i).starts_with(" Read(")).unwrap();
    assert!(!screen.line(row).unwrap().wrapped(), "Ink printed a newline, not a terminal wrap");
    assert!(handover_read(&screen, Path::new(&path)).is_none(), "no wrap is approved without corroboration");
    assert_eq!(super::handover_read(&screen, Path::new(&path), true).unwrap().1, 0);
    for separator in ["\r\n", "\r\n  "] {
        let malformed = draw(&call.replacen("\r\n ", separator, 1));
        assert!(super::handover_read(&malformed, Path::new(&path), true).is_none());
    }
    let mut short = format!("Read({path})");
    short.insert_str(98, "\r\n ");
    assert!(super::handover_read(&draw(&short), Path::new(&path), true).is_none());
}

#[test]
fn screen_only_reads_reject_characters_the_terminal_drops() {
    assert!(screen_can_show_path(Path::new("C:/data/one file.md")));
    for mark in ['\u{0301}', '\u{200b}', '\u{fe0f}'] {
        let mut screen = Screen::new(40, 4, 0);
        let path = format!("C:/data/one{mark}.md");
        screen.feed(path.as_bytes());
        assert_eq!(screen.row_text(0).trim_end(), "C:/data/one.md");
        assert!(!screen_can_show_path(Path::new(&path)), "{mark:?}");
    }
}

#[test]
fn outside_read_in_auto_mode_is_a_card_and_only_its_fourth_choice_is_one_time() {
    use crate::attention::{OUTSIDE_READ_ASK, OUTSIDE_READ_CHOICES, OUTSIDE_READ_TITLE};
    use std::path::Path;

    let draw = |title: &str, call: &str, rule: bool, highlight: usize| {
        let mut screen = Screen::new(100, 20, 0);
        let top = if rule { format!("{}\r\n", "─".repeat(100)) } else { String::new() };
        let choices = OUTSIDE_READ_CHOICES
            .iter()
            .enumerate()
            .map(|(i, label)| format!(" {}{}. {label}\r\n", if i == highlight { "❯ " } else { "  " }, i + 1))
            .collect::<String>();
        screen
            .feed(format!("{top} {title}\r\n {call}\r\n {OUTSIDE_READ_ASK}\r\n{choices}\r\n Esc to cancel").as_bytes());
        screen
    };
    let make = |title: &str, call: &str, rule: bool| draw(title, call, rule, 0);
    let saved = Path::new("C:/data/one file.md");
    let right = r"Read(\\?\c:\DATA\one file.md)";
    let screen = make(OUTSIDE_READ_TITLE, right, true);
    assert!(crate::attention::screen_permission_prompt(&screen));
    assert!(screens::panel(&screen).is_none());
    assert!(shown(&screen).unwrap().whole, "Chat has a full permission card");
    assert_eq!(handover_read(&screen, saved).unwrap().1, 3);
    for screen in [
        make("Read outside the working directories · from an agent", right, true),
        make(OUTSIDE_READ_TITLE, right, false),
        make(OUTSIDE_READ_TITLE, "Read(C:/data/one  file.md)", true),
        make(OUTSIDE_READ_TITLE, "Read(C:/data/one file.md…)", true),
        make(OUTSIDE_READ_TITLE, "Write(C:/data/one file.md)", true),
        make(OUTSIDE_READ_TITLE, "Read(C:/data/one file.md)\r\n Symlink target: C:/other.md", true),
    ] {
        assert!(handover_read(&screen, saved).is_none());
    }

    let path = format!("C:/data/{}/handover.md", "long".repeat(30));
    let wrap = make(OUTSIDE_READ_TITLE, &format!("Read({path})"), true);
    assert!(handover_read(&wrap, Path::new(&path)).is_none(), "no wrapped path without the transcript");
    assert!(super::handover_read(&wrap, Path::new(&path), true).is_some());
    let soft = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\n file.md)", true);
    assert!(handover_read(&soft, saved).is_none());
    assert!(super::handover_read(&soft, saved, true).is_none(), "a soft wrap cannot supply the missing space");
    let soft_without_space = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\nfile.md)", true);
    assert!(super::handover_read(&soft_without_space, Path::new("C:/data/onefile.md"), true).is_none());

    // The first row is exactly 100 cells including the margin and `Read(`. A terminal wrap
    // continues it, but cannot stand for a missing space in the saved path.
    let prefix = format!("C:/data/{}", "x".repeat(86));
    let no_space = make(OUTSIDE_READ_TITLE, &format!("Read({prefix}file.md)"), true);
    assert!(no_space.line(2).unwrap().wrapped());
    assert!(super::handover_read(&no_space, Path::new(&format!("{prefix} file.md")), true).is_none());
    let clipped = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\n …file.md)", true);
    assert!(super::handover_read(&clipped, saved, true).is_none());

    let mut f = Live::new();
    let now = f.now;
    f.tab().term.screen = screen;
    assert!(!super::super::approve_handover_read(f.tab(), now, saved, false));
    assert!(super::super::approve_handover_read(f.tab(), now, saved, true));
    assert_eq!(f.writes(), [downs(3)], "only move the highlight, never Enter on the broad grant");
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, "Read(C:/data/other.md)", true, 3);
    f.chat().output(now, true, false);
    super::super::advance(f.tab(), now + TICK, true);
    assert!(f.writes().is_empty(), "a different request gets no Enter even on the one-time choice");
    super::super::advance(f.tab(), now + STEP, true);
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 0);
    assert!(super::super::approve_handover_read(f.tab(), now + STEP, saved, true));
    assert_eq!(f.writes(), [downs(3)]);
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 3);
    f.chat().output(now + STEP, true, false);
    super::super::advance(f.tab(), now + STEP + TICK, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    let mut f = Live::new();
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 0);
    f.pass(QUIET);
    assert!(f.read_card().contains(&Hit::Option(2)));
    let now = f.now;
    assert!(super::super::approve_handover_read(f.tab(), now, saved, true));
    assert_eq!(f.writes(), [downs(3)]);
    assert!(f.click(Hit::Option(2)));
    assert_eq!(f.writes(), [downs(2)], "the user's choice replaces the automatic move");
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 3);
    f.chat().output(now, true, false);
    super::super::advance(f.tab(), now + TICK, true);
    assert!(!f.writes().iter().any(|key| key == b"\r"), "a late automatic highlight cannot approve");
}

#[test]
fn a_known_pending_call_must_match_and_is_rechecked_before_automatic_enter() {
    use crate::attention::{OUTSIDE_READ_ASK, OUTSIDE_READ_CHOICES, OUTSIDE_READ_TITLE};
    use claude_switch_core::transcript::{Item, ItemId};

    let path = format!("C:/data/one file/{}.md", "long".repeat(30));
    let path = Path::new(&path);
    let windows_path = format!("\\\\?\\{}", path.to_str().unwrap().to_ascii_uppercase().replace('/', "\\"));
    let set_screen = |f: &mut Live, highlighted| {
        let mut screen = Screen::new(100, 20, 0);
        let mut text = format!(
            "{}\r\n {OUTSIDE_READ_TITLE}\r\n {}\r\n {OUTSIDE_READ_ASK}\r\n",
            "─".repeat(100),
            ink_read(path.to_str().unwrap()),
        );
        for (i, label) in OUTSIDE_READ_CHOICES.iter().enumerate() {
            text.push_str(&format!(" {}{}. {label}\r\n", if i == highlighted { "❯ " } else { "  " }, i + 1));
        }
        text.push_str(" Esc to cancel");
        screen.feed(text.as_bytes());
        f.tab().term.screen = screen;
        let now = f.now;
        f.chat().output(now, true, false);
    };
    let pending = |f: &mut Live, name: &str, file: &str| {
        let model = &mut f.tab().pane.as_mut().unwrap().model;
        model.chat.pending = Some(90);
        model.items.insert(
            ItemId { offset: 90, block: 0 },
            Item {
                kind: ItemKind::Tool {
                    id: "read".into(),
                    name: name.into(),
                    summary: file.into(),
                    file_path: Some(file.into()),
                    state: ToolState::Running,
                    duration_ms: None,
                    pictures: vec![],
                    subagent: None,
                    denial: None,
                    card: None,
                },
                timestamp: None,
            },
        );
    };
    let mut f = Live::new();
    let now = f.now;
    set_screen(&mut f, 0);
    assert!(!super::super::approve_handover_read(f.tab(), now, path, true), "no screen-only wrap");
    pending(&mut f, "Read", "C:/data/wrong.md");
    assert!(!super::super::approve_handover_read(f.tab(), now, path, true));
    pending(&mut f, "Bash", &windows_path);
    assert!(!super::super::approve_handover_read(f.tab(), now, path, true));
    pending(&mut f, "Read", &windows_path);
    assert!(super::super::approve_handover_read(f.tab(), now, path, false));
    assert_eq!(f.writes(), [downs(3)]);
    pending(&mut f, "Read", "C:/data/wrong.md");
    set_screen(&mut f, 3);
    super::super::advance(f.tab(), now + TICK, true);
    assert!(f.writes().is_empty(), "the unchanged screen cannot override a changed call");
}

use crate::view::chat::question::screens::recorded::{
    PERM_AGENT_BASH, PERM_AGENT_BASH_DOWN, PERM_AGENT_BASH_NO, PERM_AGENT_GONE, PERM_AGENT_WRITE, PERM_TWO_AFTER,
    PERM_TWO_FIRST, PERM_TWO_SECOND, PLAN, recorded,
};
use crate::view::chat::submission::ready_tests::{Live, downs};
use crate::view::chat::{Gate, QUIET, Reason};

const TICK: Duration = Duration::from_millis(100);

impl Live {
    /// Lays Chat out in a window of this size and paints the card: what can be clicked.
    pub(in crate::view::chat::question) fn paint(&mut self, w: f32, h: f32) -> Vec<Hit> {
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::Gfx;
        let now = self.now;
        self.app.layout_chat(Rect::new(0.0, 0.0, w, h));
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(w as u32, h as u32);
        let mut hits = Vec::new();
        {
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let pal = mdshared_ui::theme::DARK;
            p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
            let pane = self.tab().pane.as_mut().unwrap();
            Draw {
                pal: &pal,
                scheme: mdshared_ui::termview::Scheme::from_palette(&pal),
                hover: None,
                focused: true,
                now,
            }
            .card(&mut p, &mut pane.chat, &pane.model, &mut hits);
        }
        if let Ok(dir) = std::env::var("CS_SHOT_DIR") {
            let name = format!("prompt_card_{}x{}_{}.png", w as u32, h as u32, hits.len());
            bmp.write_png(&std::path::Path::new(&dir).join(name)).unwrap();
        }
        let card = self.chat().question.rect;
        hits.into_iter()
            .filter(|(r, _)| r.bottom() <= card.bottom() + 0.5)
            .filter_map(|(_, target)| match target {
                Target::Chat(Control::Question(hit)) => Some(hit),
                _ => None,
            })
            .collect()
    }

    /// The card paints the prompt in a roomy window, and the moment a click needs passes.
    pub(in crate::view::chat::question) fn read_card(&mut self) -> Vec<Hit> {
        let hits = self.paint(1000.0, 900.0);
        self.pass(SEEN);
        hits
    }

    pub(in crate::view::chat::question) fn click(&mut self, hit: Hit) -> bool {
        let now = self.now;
        crate::view::chat::question::press(self.tab(), now, hit)
    }

    pub(in crate::view::chat::question) fn card(&mut self) -> &Card {
        &self.chat().question
    }
}

#[test]
fn a_subagents_prompt_shows_whole_in_the_card_and_is_answered_with_checked_keys() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    // The main transcript holds no pending call: the subagent's call is in its own transcript.
    assert!(f.tab().pane.as_ref().unwrap().model.chat.pending.is_none());
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert_eq!(f.chat().prompt_waiting(), Some("Waiting for your approval"));
    let shown = f.card().prompt.clone().expect("the prompt as the screen has it");
    assert!(shown.whole && f.card().shown.is_none() && f.card().menu.is_none());
    assert_eq!(shown.rows[0], "Bash command · from the general-purpose agent");
    assert_eq!(shown.rows[4], "mkdir sub_probe_five");
    assert_eq!(shown.question, "Do you want to proceed?");
    assert_eq!(shown.choices.len(), 4);
    // A send says to answer first.
    f.send("later");
    assert!(f.writes().is_empty() && f.chat().queue.is_none());
    assert_eq!(f.chat().error, Some(Reason::Approval.label()));

    // Nothing the card has not shown: no key before it painted the prompt.
    assert!(f.click(Hit::Option(1)));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(READ_ALL)));
    let hits = f.read_card();
    for choice in 0..4 {
        assert!(hits.contains(&Hit::Option(choice)), "choice {choice} can be clicked");
    }
    assert!(hits.contains(&Hit::Escape) && hits.contains(&Hit::Open) && !hits.contains(&Hit::More));

    // The arrows first; Enter only once the screen shows the highlight on that choice.
    assert!(f.click(Hit::Option(1)));
    assert_eq!(f.writes(), [downs(1)]);
    f.pass(TICK);
    assert!(f.writes().is_empty());
    f.show(PERM_AGENT_BASH_DOWN);
    f.pass(TICK);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // The prompt goes: the answer is done, and so is the card.
    f.show(PERM_AGENT_GONE);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().prompt.is_none() && f.card().error.is_none());
    assert!(f.writes().is_empty());
}

#[test]
fn a_prompt_whose_rows_change_between_the_click_and_the_key_gets_no_enter() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    f.read_card();
    assert!(f.click(Hit::Option(3)));
    assert_eq!(f.writes(), [downs(3)]);
    // The highlight arrives on "No", but the prompt now names another folder.
    let other = PERM_AGENT_BASH_NO.replace("sub_probe_five", "sub_probe_six");
    f.show(&other);
    f.pass(TICK);
    assert!(f.writes().is_empty(), "not the prompt the card showed");
    f.pass(STEP);
    assert!(f.writes().is_empty());
    assert_eq!(f.card().error, Some(CHANGED));
    assert!(f.card().step.is_none());
    // The card now shows what the screen has, and answers that only after it was shown.
    assert_eq!(f.card().prompt.as_ref().unwrap().rows[4], "mkdir sub_probe_six");
    assert!(f.click(Hit::Option(3)));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(READ_ALL)));

    // Another prompt altogether takes its place before the click's first key: nothing is sent.
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    f.read_card();
    f.tab().term.screen = recorded(PERM_AGENT_WRITE);
    assert!(f.click(Hit::Option(0)));
    assert!(f.writes().is_empty());
    assert_eq!(f.card().error, Some(READ_ALL), "the new prompt has not been shown yet");
}

#[test]
fn two_calls_of_one_message_are_answered_one_prompt_at_a_time() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_TWO_FIRST);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert_eq!(f.card().prompt.as_ref().unwrap().rows[0], "Bash command", "the prompt names no source");
    assert_eq!(f.card().prompt.as_ref().unwrap().rows[4], "mkdir par_a");
    f.read_card();
    // Yes is highlighted already: Enter at once.
    assert!(f.click(Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // The second call's prompt takes its place: the first answer is done.
    f.show(PERM_TWO_SECOND);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().error.is_none());
    assert_eq!(f.card().prompt.as_ref().unwrap().rows[4], "mkdir par_b");
    // A second click meant for the first prompt must not answer this one: it has only just
    // been painted.
    f.paint(1000.0, 900.0);
    assert!(f.click(Hit::Option(0)));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(NOT_SEEN)));
    f.pass(SEEN);
    assert!(f.click(Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn the_second_prompt_is_answered_with_the_cursor_left_far_above_it() {
    // Claude Code 2.1.332 leaves its hidden cursor on the first call's output row.
    let mut f = Live::new();
    f.turn();
    f.show(PERM_TWO_AFTER);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert_eq!(f.card().prompt.as_ref().unwrap().rows[4], "mkdir par_b");
    f.read_card();
    assert!(f.click(Hit::Option(3)));
    assert_eq!(f.writes(), [downs(3)]);
}

#[test]
fn esc_declines_only_while_the_screen_shows_the_same_prompt() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    // Declining needs no reading to the end.
    assert!(f.click(Hit::Escape));
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(PERM_AGENT_GONE);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().error.is_none());

    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    f.tab().term.screen = recorded(PERM_AGENT_GONE);
    f.click(Hit::Escape);
    assert!(f.writes().is_empty(), "no prompt on the screen: no Esc");
}

#[test]
fn with_answer_menus_off_the_prompt_stays_in_the_terminal() {
    let mut f = Live::new();
    f.app.config.chat.answer_menus = false;
    f.turn();
    f.show(PERM_AGENT_BASH);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Permission)));
    assert!(f.card().prompt.is_none());
    assert_eq!(f.chat().drawer, Drawer::Auto(Reason::Permission));
    assert_eq!(f.chat().prompt_waiting(), None);
    f.click(Hit::Option(0));
    assert!(f.writes().is_empty());
}

#[test]
fn the_plan_approval_is_not_taken_for_a_permission_prompt() {
    let mut f = Live::new();
    f.turn();
    f.show(PLAN);
    f.pass(QUIET);
    assert!(f.card().prompt.is_none(), "its menu has no No choice: the plan's own card answers it");
}

/// A prompt with a command of `lines` lines, as the CLI draws it at 100 columns.
fn tall(lines: usize) -> String {
    let mut rows = vec!["─".repeat(100), " Bash command".to_owned(), " Run a long script".to_owned(), "╌".repeat(100)];
    rows.extend((1..=lines).map(|n| format!(" echo step {n}")));
    rows.push("╌".repeat(100));
    rows.extend(
        [" Do you want to proceed?", " ❯ 1. Yes", "   2. No", "", " Esc to cancel · Tab to amend"].map(str::to_owned),
    );
    rows.join("\r\n")
}

#[test]
fn a_prompt_longer_than_the_card_takes_a_choice_only_once_it_was_scrolled_to_its_end() {
    let mut f = Live::new();
    f.turn();
    let now = f.now;
    let tab = f.tab();
    tab.term.screen = mdshared_term::Screen::new(100, 40, 0);
    tab.term.screen.feed(format!("\x1b[?2004h{}", tall(24)).as_bytes());
    f.chat().output(now, true, false);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert_eq!(f.card().prompt.as_ref().unwrap().rows.len(), 28);
    // A small window: the card has no room for 28 rows.
    let hits = f.paint(900.0, 520.0);
    assert!(hits.contains(&Hit::More) && hits.contains(&Hit::Open) && hits.contains(&Hit::Escape));
    assert!(!hits.iter().any(|hit| matches!(hit, Hit::Option(_))), "no choice before the end was shown");
    f.pass(SEEN);
    assert!(f.click(Hit::Option(0)));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(READ_ALL)));
    // More, or the wheel, scrolls on; once every row has been in view the choices can be clicked.
    let mut clicks = 0;
    while f.paint(900.0, 520.0).contains(&Hit::More) {
        assert!(f.click(Hit::More));
        clicks += 1;
        assert!(clicks < 30, "More ends");
    }
    assert!(clicks > 0 && f.writes().is_empty());
    let hits = f.paint(900.0, 520.0);
    assert!(hits.contains(&Hit::Option(0)) && hits.contains(&Hit::Option(1)));
    assert!(f.click(Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // The wheel does the same, only over the card.
    let mut f = Live::new();
    f.turn();
    let now = f.now;
    let tab = f.tab();
    tab.term.screen = mdshared_term::Screen::new(100, 40, 0);
    tab.term.screen.feed(format!("\x1b[?2004h{}", tall(24)).as_bytes());
    f.chat().output(now, true, false);
    f.pass(QUIET);
    f.paint(900.0, 520.0);
    let card = f.card().rect;
    assert!(!f.chat().question_wheel(card.x - 5.0, card.y - 5.0, -1.0), "not outside the card");
    for _ in 0..12 {
        assert!(f.chat().question_wheel(card.cx(), card.cy(), -1.0));
        f.paint(900.0, 520.0);
    }
    assert!(f.paint(900.0, 520.0).contains(&Hit::Option(0)));
}
