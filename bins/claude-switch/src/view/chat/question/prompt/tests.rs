//! The card for a permission prompt read from the screen alone, on a tab gated like a real one and
//! fed the prompts recorded from Claude Code 2.1.332: a subagent's (the main transcript holds no
//! pending call then) and the two prompts of two calls made in one message.
use super::*;

const RECORDED_READ: &str = r"Read(C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md)";

fn recorded_read_with_stale_flags(call: &str) -> Screen {
    use screens::recorded::PERM_READ_OUTSIDE;

    // The original marks row 12 (the title); also mark row 14 (the first path row).
    recorded(&PERM_READ_OUTSIDE.replace(RECORDED_READ, call).replace("@wrapped 8 10 11 12", "@wrapped 8 10 11 12 14"))
}

#[test]
fn the_recorded_read_matches_only_its_full_path_and_the_one_time_yes() {
    use std::path::Path;
    let screen = recorded_read_with_stale_flags(RECORDED_READ);
    assert!(screen.line(12).unwrap().wrapped() && screen.line(14).unwrap().wrapped());
    let saved = Path::new(r"\\?\c:/USERS/user1/AppData/Local/Temp/cs-hand/data/handover/one/h.md");
    let (prompt, choice) = handover_read(&screen, saved).expect("the real manual-mode Read");
    assert_eq!((choice, prompt.choices[choice].as_str()), (0, "Yes"));
    #[cfg(windows)]
    {
        use screens::recorded::PERM_READ_OUTSIDE;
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

/// As Claude Code 2.1.355 asked for the second part of a 150 KB handover.
#[test]
fn a_read_of_some_lines_matches_its_file_and_nothing_else_after_the_path_does() {
    let (saved, call) = (Path::new(r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md"), RECORDED_READ);
    let shown = |to: &str| recorded_read_with_stale_flags(&call.replace("h.md)", to));
    for good in
        ["h.md · lines 1541-1830)", "h.md · from line 1541)", "h.md · lines 1541-\n 1830)", "h.md ·\n lines 1-9)"]
    {
        assert!(handover_read(&shown(good), saved).is_some(), "{good}");
    }
    for bad in
        ["g.md · lines 1541-1830)", "h.md · lines 1541-x)", "h.md · pages 1-2)", "h.md lines 1-2)", "h.md · g.md)"]
    {
        assert!(handover_read(&shown(bad), saved).is_none(), "{bad}");
    }
}

#[cfg(not(windows))]
#[test]
fn a_unix_read_matches_only_the_same_absolute_spelling() {
    let saved = Path::new("/home/user1/.config/claude-switch/handover/h.md");
    assert!(same_read_path("/home/user1/.config/claude-switch/handover/h.md", saved));
    for bad in [
        "/home/user1/.config/claude-switch/handover/H.md",
        "/home/user1/.config/claude-switch//handover/h.md",
        "/home/user1/.config/claude-switch/./handover/h.md",
        "/home/user1/.config/claude-switch/x/../handover/h.md",
        "~/.config/claude-switch/handover/h.md",
        ".config/claude-switch/handover/h.md",
        "/home/user1/.config/claude-switch/handover/h.md\u{2026}",
    ] {
        assert!(!same_read_path(bad, saved), "{bad}");
    }
}

#[test]
fn a_two_choice_read_without_a_solid_divider_requires_the_exact_dashed_frame_and_footer() {
    let path = Path::new(r"\\?\C:\data\handover\fixture.md");
    let dashed = "╌".repeat(69);
    let form = format!(
        " Read file\r\n{dashed}\r\n Read({})\r\n{dashed}\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No\r\n\r\n Esc to cancel · Tab to amend",
        path.display()
    );
    let shows = |text: &str| {
        let mut screen = Screen::new(70, 14, 0);
        screen.feed(text.as_bytes());
        handover_read(&screen, path).is_some()
    };
    assert!(shows(&form));
    for other in [
        form.replace("Read file", "Read file · from an agent"),
        form.replacen(&dashed, "", 1),
        form.replace("to proceed?", "to allow it?"),
        form.replace("1. Yes", "1. Yes, always"),
        form.replace("Esc to cancel · Tab to amend", "Esc to cancel"),
    ] {
        assert!(!shows(&other));
    }
}

#[test]
fn a_wrapped_read_joins_the_recorded_box_rows_without_using_flags_or_inventing_spaces() {
    let prefix = format!(r"C:\data\{}", "first".repeat(12));
    let middle = "middle".repeat(8);
    let call = format!("Read({prefix}\n {middle}\n end.md)");
    let screen = recorded_read_with_stale_flags(&call);
    assert!(screen.line(12).unwrap().wrapped() && screen.line(14).unwrap().wrapped());
    assert!(!screen.line(15).unwrap().wrapped());
    assert!(screen.row_text(14).trim_end().len() < screen.cols(), "no assumption about Ink filling rows");
    let path = format!("{prefix}{middle}end.md");
    assert_eq!(handover_read(&screen, Path::new(&path)).unwrap().1, 0);
    assert!(
        handover_read(&screen, Path::new(&format!("{prefix} {middle}end.md"))).is_none(),
        "margin is not a path space"
    );

    let no_margin = recorded_read_with_stale_flags(&call.replacen("\n ", "\n", 1));
    assert!(handover_read(&no_margin, Path::new(&path)).is_none());
    let real_space = recorded_read_with_stale_flags(&call.replacen("\n ", "\n  ", 1));
    assert!(handover_read(&real_space, Path::new(&path)).is_none(), "the second space is not a margin");
    assert!(handover_read(&real_space, Path::new(&format!("{prefix} {middle}end.md"))).is_some());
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

    let soft = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\n file.md)", true);
    assert!(handover_read(&soft, saved).is_none(), "a soft wrap cannot supply the missing space");
    let soft_without_space = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\nfile.md)", true);
    assert!(handover_read(&soft_without_space, Path::new("C:/data/onefile.md")).is_none());
    let clipped = make(OUTSIDE_READ_TITLE, "Read(C:/data/one\r\n …file.md)", true);
    assert!(handover_read(&clipped, saved).is_none());

    let mut f = Live::new();
    let now = f.now;
    f.tab().term.screen = screen;
    assert!(!super::super::approve_handover_read(f.tab(), now, saved));
    pending_tool(&mut f, 90, "Read", right.strip_prefix("Read(").unwrap().strip_suffix(')').unwrap());
    assert!(super::super::approve_handover_read(f.tab(), now, saved));
    assert_eq!(f.writes(), [downs(3)], "only move the highlight, never Enter on the broad grant");
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, "Read(C:/data/other.md)", true, 3);
    f.chat().output(now, true, false);
    super::super::advance(f.tab(), now + TICK, true);
    assert!(f.writes().is_empty(), "a different request gets no Enter even on the one-time choice");
    super::super::advance(f.tab(), now + STEP, true);
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 0);
    assert!(super::super::approve_handover_read(f.tab(), now + STEP, saved));
    assert_eq!(f.writes(), [downs(3)]);
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 3);
    f.chat().output(now + STEP, true, false);
    super::super::advance(f.tab(), now + STEP + TICK, true);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    let mut f = Live::new();
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 0);
    pending_tool(&mut f, 90, "Read", saved.to_str().unwrap());
    f.pass(QUIET);
    assert!(f.read_card().contains(&Hit::Option(2)));
    let now = f.now;
    assert!(super::super::approve_handover_read(f.tab(), now, saved));
    assert_eq!(f.writes(), [downs(3)]);
    assert!(f.click(Hit::Option(2)));
    assert_eq!(f.writes(), [downs(2)], "the user's choice replaces the automatic move");
    f.tab().term.screen = draw(OUTSIDE_READ_TITLE, right, true, 3);
    f.chat().output(now, true, false);
    super::super::advance(f.tab(), now + TICK, true);
    assert!(!f.writes().iter().any(|key| key == b"\r"), "a late automatic highlight cannot approve");
}

fn pending_tool(f: &mut Live, offset: u64, name: &str, file: &str) {
    use claude_switch_core::transcript::{Item, ItemId};

    let model = &mut f.tab().pane.as_mut().unwrap().model;
    model.chat.pending = Some(offset);
    model.items.insert(
        ItemId { offset, block: 0 },
        Item {
            kind: ItemKind::Tool {
                id: format!("tool-{offset}"),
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
}

#[test]
fn the_lone_pending_call_must_match_and_is_rechecked_before_automatic_enter() {
    use crate::attention::{OUTSIDE_READ_ASK, OUTSIDE_READ_CHOICES, OUTSIDE_READ_TITLE};
    use claude_switch_core::transcript::ItemId;

    let head = format!("C:/data/one file/{}", "long".repeat(18));
    let path = format!("{head}ending.md");
    let path = Path::new(&path);
    let windows_path = format!("\\\\?\\{}", path.to_str().unwrap().to_ascii_uppercase().replace('/', "\\"));
    let set_screen = |f: &mut Live, highlighted| {
        let mut screen = Screen::new(100, 20, 0);
        let mut text = format!(
            "{}\r\n {OUTSIDE_READ_TITLE}\r\n Read({head}\r\n ending.md)\r\n {OUTSIDE_READ_ASK}\r\n",
            "─".repeat(100)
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
    for change in ["different path", "different call", "no pending call", "second pending call", "screen form"] {
        let mut f = Live::new();
        let now = f.now;
        set_screen(&mut f, 0);
        assert!(!super::super::approve_handover_read(f.tab(), now, path), "no screen-only wrap");
        pending_tool(&mut f, 90, "Read", "C:/data/wrong.md");
        assert!(!super::super::approve_handover_read(f.tab(), now, path));
        pending_tool(&mut f, 90, "Bash", &windows_path);
        assert!(!super::super::approve_handover_read(f.tab(), now, path));
        pending_tool(&mut f, 89, "Bash", "other tool");
        pending_tool(&mut f, 90, "Read", &windows_path);
        assert!(!super::super::approve_handover_read(f.tab(), now, path), "two calls are not lone");
        f.tab().pane.as_mut().unwrap().model.items.remove(&ItemId { offset: 89, block: 0 });
        assert!(super::super::approve_handover_read(f.tab(), now, path));
        assert_eq!(f.writes(), [downs(3)]);
        match change {
            "different path" => pending_tool(&mut f, 90, "Read", "C:/data/wrong.md"),
            "different call" => {
                f.tab().pane.as_mut().unwrap().model.items.remove(&ItemId { offset: 90, block: 0 });
                pending_tool(&mut f, 91, "Read", &windows_path);
            }
            "no pending call" => f.tab().pane.as_mut().unwrap().model.chat.pending = None,
            "second pending call" => {
                pending_tool(&mut f, 89, "Bash", "other tool");
                f.tab().pane.as_mut().unwrap().model.chat.pending = Some(90);
            }
            _ => {}
        }
        if change == "screen form" {
            f.show(screens::recorded::FORM_REVIEW);
        } else {
            set_screen(&mut f, 3);
        }
        super::super::advance(f.tab(), now + TICK, true);
        assert!(f.writes().is_empty(), "automatic Enter must stop for {change}");
    }
}

#[test]
fn a_screen_form_is_not_a_handover_read_and_its_in_flight_answer_blocks_one() {
    use super::super::{advance, approve_handover_read, handover_read_blocker};
    use screens::recorded::{PERM_READ_OUTSIDE, PREVIEW_FORM};

    let path = RECORDED_READ.strip_prefix("Read(").unwrap().strip_suffix(')').unwrap();
    let saved = Path::new(path);
    let mut f = Live::new();
    f.show(PREVIEW_FORM);
    pending_tool(&mut f, 90, "Read", path);
    let now = f.now;
    assert!(!approve_handover_read(f.tab(), now, saved), "a matching call cannot authorize a form");
    assert!(f.writes().is_empty());

    f.tab().pane.as_mut().unwrap().model.chat.pending = None;
    f.pass(QUIET);
    assert!(f.click(Hit::Option(1)));
    assert_eq!(f.writes(), [downs(1)]);
    let now = f.now;

    // The transcript and screen now corroborate the Read, but the form's arrow is still in
    // flight. Refreshing the card for the new transcript call must not drop the form step.
    pending_tool(&mut f, 90, "Read", path);
    f.show(PERM_READ_OUTSIDE);
    advance(f.tab(), now + TICK, true);
    let tab = f.tab();
    assert_eq!(handover_read_blocker(&tab.pane.as_ref().unwrap().model, &tab.term.screen, saved, None), None);
    assert!(!approve_handover_read(tab, now + TICK, saved));
    assert!(f.writes().is_empty());

    advance(f.tab(), now + STEP, true);
    assert!(f.writes().is_empty(), "the form's answer cannot land on the Read");
    assert!(approve_handover_read(f.tab(), now + STEP, saved));
    assert_eq!(f.writes(), [b"\r".to_vec()], "the exact Read is eligible after the form step ends");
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
        assert!(
            hits.iter().all(|(r, _)| r.x >= card.x
                && r.right() <= card.right() + 0.01
                && r.y >= card.y
                && r.bottom() <= card.bottom() + 0.01),
            "{hits:?} outside {card:?}"
        );
        hits.into_iter()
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
    assert_eq!(shown.subagent.as_deref(), Some("general-purpose"));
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
    assert_eq!(f.card().prompt.as_ref().unwrap().subagent, None);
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
fn escape_from_the_painted_permission_prompt_does_not_decline_its_replacement() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    assert!(f.read_card().contains(&Hit::Escape));
    f.tab().term.screen = recorded(PERM_AGENT_WRITE);
    f.click(Hit::Escape);
    assert!(f.writes().is_empty());
}

#[test]
fn a_held_option_does_not_follow_the_next_prompt_through_a_repaint() {
    let mut f = Live::new();
    let hit = Hit::Option(0);
    let target = Target::Chat(Control::Question(hit));
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    assert!(f.read_card().contains(&hit));
    f.app.chat_press_subject = f.app.chat_subject(target);
    assert!(f.app.same_chat_press(target));
    f.show(PERM_AGENT_WRITE);
    f.pass(QUIET);
    assert!(f.read_card().contains(&hit));
    assert!(!f.app.same_chat_press(target));
}

#[test]
fn redesign_review_a_clipped_first_page_cannot_be_approved_from_the_last_page() {
    let mut f = Live::new();
    f.turn();
    let now = f.now;
    f.tab().term.screen = Screen::new(100, 40, 0);
    // The title is not monospace: a row of the widest letter is wider than its cells.
    f.tab().term.screen.feed(tall(24).replace(" Bash command\r", &format!(" {}\r", "W".repeat(90))).as_bytes());
    f.chat().output(now, true, false);
    f.pass(QUIET);
    let (w, h) = (500.0, 430.0);
    let mut saw_clip = false;
    for _ in 0..40 {
        let hits = f.paint(w, h);
        saw_clip |= f.card().prompt_view.clipped;
        if !hits.contains(&Hit::More) {
            assert!(saw_clip, "the first page had a row wider than the well");
            assert!(!hits.contains(&Hit::Option(0)), "part of the request was never visible");
            return;
        }
        f.click(Hit::More);
    }
    panic!("never reached the end of the prompt");
}

#[test]
fn fast_wheel_events_do_not_count_unpainted_prompt_rows_as_read() {
    let mut f = Live::new();
    f.turn();
    let now = f.now;
    f.tab().term.screen = Screen::new(100, 40, 0);
    f.tab().term.screen.feed(tall(24).as_bytes());
    f.chat().output(now, true, false);
    f.pass(QUIET);
    let hits = f.paint(500.0, 430.0);
    assert!(hits.contains(&Hit::More));
    let card = f.card().rect;
    for _ in 0..30 {
        f.chat().question_wheel(card.cx(), card.cy(), -1.0);
    }
    assert!(!f.paint(500.0, 430.0).contains(&Hit::Option(0)));
}

#[test]
fn a_short_screen_only_prompt_can_scroll_through_its_command_choices_and_foot() {
    let mut f = Live::new();
    f.turn();
    f.show(PERM_AGENT_BASH);
    f.pass(QUIET);
    let mut seen = Vec::new();
    for _ in 0..40 {
        seen.extend(f.paint(500.0, 285.0));
        let r = f.card().rect;
        f.chat().question_wheel(r.cx(), r.cy(), -1.0);
    }
    assert!(seen.contains(&Hit::Option(3)) && seen.contains(&Hit::Open), "{seen:?}");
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

/// The prompt the owner met on 2026-11-29 (Claude Code 2.1.332), in the layout of the recorded
/// `perm_write`: a further account's memory file, whose `projects` is a link to the first
/// account's, so the CLI names the real file under a warning. Rebuilt from the owner's
/// description, paths replaced; `tools/screen-recorder/scripts/symlink-write.txt` records it.
const SYMLINK_WRITE: &str = include_str!("../fixtures/perm_write_symlink.txt");
const SYMLINK_FILE: &str = r"C:\Users\user1\.claude-accounts\second\cli\projects\C--work\memory\opus-only.md";
const SYMLINK_WARNING: [&str; 2] = [
    r"This will modify C:\Users\user1\.claude\projects\C--work\memory\opus-only.md (outside working",
    "directory) via a symlink",
];

#[test]
fn a_write_through_a_link_is_a_card_with_its_warning_marked_and_only_the_users_choice_goes() {
    let mut f = Live::new();
    f.turn();
    // The transcript's call names the file by its absolute path; the screen by its path from the
    // session's folder: the card for the prompt as the screen has it answers.
    pending_tool(&mut f, 200, "Write", SYMLINK_FILE);
    f.show(SYMLINK_WRITE);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    let shown = f.card().prompt.clone().expect("the prompt as the screen has it");
    assert!(shown.whole);
    assert_eq!(shown.rows[0], "Create file");
    assert_eq!(shown.rows[2..4], SYMLINK_WARNING);
    assert_eq!(shown.question, "Do you want to create opus-only.md?");
    assert_eq!(shown.choices, ["Yes", "No"]);
    assert_eq!(screens::warning(&shown.rows), Some(2..4));
    let hits = f.read_card();
    let warned: Vec<String> = f
        .card()
        .prompt_view
        .lines
        .iter()
        .filter_map(|line| match line {
            Line::Warn(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(warned.concat(), SYMLINK_WARNING.concat(), "both rows of the warning, and nothing else");
    assert!(hits.contains(&Hit::Option(0)) && hits.contains(&Hit::Option(1)));
    assert!(f.writes().is_empty(), "nothing goes before the user chooses");
    assert!(f.click(Hit::Option(0)));
    assert_eq!(f.writes(), [b"\r".to_vec()], "Yes is highlighted: Enter only");

    // A changed row (another file behind the link) stops the key.
    let mut f = Live::new();
    f.turn();
    f.show(SYMLINK_WRITE);
    f.pass(QUIET);
    f.read_card();
    f.tab().term.screen =
        recorded(&SYMLINK_WRITE.replace(r"memory\opus-only.md (outside", r"memory\other.md (outside"));
    assert!(f.click(Hit::Option(1)));
    assert!(f.writes().is_empty(), "the screen no longer shows the prompt the card showed");
}

#[test]
fn the_warning_is_found_only_above_the_contents_and_only_whole() {
    let rows = |text: &[&str]| text.iter().map(|row| (*row).to_owned()).collect::<Vec<_>>();
    let dashed = "╌".repeat(20);
    let prompt = rows(&["Create file", "a.md", SYMLINK_WARNING[0], SYMLINK_WARNING[1], &dashed, " 1 hi", &dashed]);
    assert_eq!(screens::warning(&prompt), Some(2..4));
    let one_row = rows(&["Edit file", r"This will modify C:\x\a.md (outside working directory)", &dashed]);
    assert_eq!(screens::warning(&one_row), Some(1..2));
    // The file's own words, below its rule, are never the warning; nor is a cut warning.
    let content = rows(&["Create file", "a.md", &dashed, "This will modify x via a symlink", &dashed]);
    assert_eq!(screens::warning(&content), None);
    let cut = rows(&["Create file", "a.md", SYMLINK_WARNING[0], &dashed]);
    assert_eq!(screens::warning(&cut), None);
    assert_eq!(screens::warning(&rows(&[SYMLINK_WARNING[0], SYMLINK_WARNING[1]])), None, "not the first row");
}

#[test]
fn the_pending_calls_own_card_keeps_the_warning_above_the_files_rows() {
    use super::super::cards::{Part, parts};

    let mut f = Live::new();
    f.turn();
    // A call that names the file as the screen does: the pending call's own card answers.
    pending_tool(&mut f, 200, "Write", r"..\..\.claude-accounts\second\cli\projects\C--work\memory\opus-only.md");
    f.show(SYMLINK_WRITE);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert!(f.card().shown.as_ref().is_some_and(|shown| shown.matched));
    let pane = f.tab().pane.as_ref().unwrap();
    let parts = parts(&pane.chat, &pane.model, 700.0).expect("the call's card");
    let warning = parts.iter().position(|part| matches!(part, Part::Warning(_))).expect("a part of its own");
    assert_eq!(parts[warning], Part::Warning(SYMLINK_WARNING.map(str::to_owned).to_vec()));
    let rows = parts.iter().position(|part| matches!(part, Part::Rows(_)));
    assert!(rows.is_none_or(|rows| rows > warning), "above the file's rows");
}

/// `SYMLINK_WRITE` with a file of `lines` rows, on a screen of `rows` rows: the last rows of what
/// the CLI drew when it does not fit.
fn tall_write(lines: usize, rows: usize) -> String {
    let mut all: Vec<String> = SYMLINK_WRITE.lines().skip(1).map(str::to_owned).collect();
    let first = all.iter().position(|row| row.starts_with("  1 ")).unwrap();
    let last = all.iter().rposition(|row| row.starts_with("  8 ")).unwrap();
    all.splice(first..=last, (1..=lines).map(|n| format!(" {n:>2} line {n} of the memory file")));
    let start = all.len().saturating_sub(rows);
    format!("cursor {} 0\n@size 100 {rows}\n{}", rows - 1, all[start..].join("\n"))
}

#[test]
fn a_prompt_taller_than_the_closed_drawers_terminal_gets_rows_once_and_keeps_them() {
    let mut f = Live::new();
    f.turn();
    f.tab().term.resize(100, 24);
    pending_tool(&mut f, 200, "Write", SYMLINK_FILE);
    f.show(&tall_write(20, 24));
    assert!(!f.card().prompt_answers());
    // The terminal grows (nobody sees it while the drawer is closed) and the drawer stays closed.
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Approval)));
    assert_eq!((f.tab().term.screen.cols(), f.tab().term.screen.rows()), (100, ROOM_ROWS));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    f.read_card();
    assert!(f.click(Hit::Option(0)));
    assert_eq!(f.card().error, Some(MAKING_ROOM));
    assert!(f.writes().is_empty(), "nothing is answered before the card shows the whole prompt");
    // Claude Code draws the prompt again, whole: the card answers it.
    f.show(&tall_write(20, ROOM_ROWS));
    f.pass(TICK);
    assert!(f.card().prompt.as_ref().is_some_and(|prompt| prompt.whole));
    f.chat().question.error = None;
    f.read_card();
    assert!(f.click(Hit::Option(1)));
    assert_eq!(f.writes(), [downs(1)], "the user's choice, No");
    f.pass(REDRAW);
    assert_eq!(f.tab().term.screen.rows(), ROOM_ROWS, "kept while the prompt is there");
    // The prompt is gone: nothing is given back while the drawer is closed (each resize can make
    // Claude Code draw its conversation again into the scrollback).
    f.show(&format!("cursor 2 2\n@size 100 {ROOM_ROWS}\n\n❯ remember this\n"));
    f.pass(TICK);
    assert_eq!(f.tab().term.screen.rows(), ROOM_ROWS);
    assert!(f.chat().room.is_none(), "the record went with the prompt");
}

#[test]
fn a_terminal_sized_elsewhere_while_grown_lets_the_next_tall_prompt_grow_it_again() {
    let mut f = Live::new();
    f.turn();
    f.tab().term.resize(100, 24);
    f.show(&tall_write(20, 24));
    f.pass(QUIET);
    assert_eq!(f.tab().term.screen.rows(), ROOM_ROWS);
    // The tab shows its terminal (or the drawer opens) with the prompt still up: that layout
    // sizes the terminal, and the record of the grow no longer holds.
    f.tab().term.resize(120, 30);
    f.show(&tall_write(20, 30).replace("@size 100 30", "@size 120 30"));
    f.pass(REDRAW);
    assert_eq!((f.tab().term.screen.cols(), f.tab().term.screen.rows()), (120, ROOM_ROWS), "grown once more");
}

#[test]
fn a_prompt_still_cut_after_one_grow_goes_to_the_terminal_and_an_open_drawer_keeps_its_size() {
    let mut f = Live::new();
    f.turn();
    f.tab().term.resize(100, 24);
    f.show(&tall_write(20, 24));
    f.pass(QUIET);
    assert_eq!(f.tab().term.screen.rows(), ROOM_ROWS);
    // Claude Code never draws it whole: no second grow, and the user is sent to the terminal.
    let cut = tall_write(20, 24).replace("@size 100 24", &format!("@size 100 {ROOM_ROWS}"));
    for _ in 0..3 {
        f.show(&cut);
        f.pass(REDRAW);
        assert_eq!(f.tab().term.screen.rows(), ROOM_ROWS, "one grow only");
    }
    assert_eq!(f.chat().reason, Some(Reason::Permission));
    assert_eq!(f.chat().drawer, Drawer::Auto(Reason::Permission));
    // The drawer sizes the terminal now: Chat puts nothing back, even once the prompt goes.
    f.show("cursor 2 2\n@size 100 30\n\n❯ \n");
    f.pass(TICK);
    assert_eq!(f.tab().term.screen.rows(), 30);

    // With the drawer open the terminal is the drawer's: it is never grown.
    let mut f = Live::new();
    f.turn();
    f.tab().term.resize(100, 24);
    f.chat().drawer = Drawer::Manual;
    f.show(&tall_write(20, 24));
    f.pass(QUIET);
    assert_eq!(f.tab().term.screen.rows(), 24);
    assert_eq!(f.chat().reason, Some(Reason::Permission));
}

#[test]
fn the_warning_takes_its_last_row_when_the_symlink_words_wrap_alone() {
    let rows = |text: &[&str]| text.iter().map(|row| (*row).to_owned()).collect::<Vec<_>>();
    let dashed = "╌".repeat(20);
    let prompt = rows(&[
        "Create file",
        "a.md",
        r"This will modify C:\Users\user1\.claude\projects\C--work\memory\a-long-name.md",
        "(outside working directory)",
        "via a symlink",
        &dashed,
    ]);
    assert_eq!(screens::warning(&prompt), Some(2..5));
    // Without the symlink words, the warning ends where it says so.
    let outside = rows(&["Create file", "a.md", r"This will modify C:\x\a.md (outside working directory)", "1 hi"]);
    assert_eq!(screens::warning(&outside), Some(2..3));
}

/// Finding #7: a scrolling prompt wraps at the paint width (with scrollbar gutter subtracted) so
/// long ASCII command rows never set the sticky `clipped` flag and choices unlock at the end.
#[test]
fn a_scrolling_prompt_wraps_for_the_scrollbar_width_and_enables_choices_at_the_end() {
    // Long ASCII command rows that fill every column of a wrapped line in a short window where
    // the well scrolls and reserves the 8 px scrollbar gutter.
    let wide_cmd = "echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let screen = tall(24).replace("echo step 1\r", &format!("{wide_cmd}\r"));
    for (w, h) in [(500.0, 430.0), (700.0, 430.0)] {
        let mut f = Live::new();
        f.turn();
        let now = f.now;
        f.tab().term.screen = Screen::new(100, 40, 0);
        f.tab().term.screen.feed(screen.as_bytes());
        f.chat().output(now, true, false);
        f.pass(QUIET);
        let mut reached_end = false;
        for _ in 0..40 {
            let hits = f.paint(w, h);
            assert!(
                !f.card().prompt_view.clipped,
                "wrapped ASCII line must not clip against scrollbar width at {w}x{h}"
            );
            if !hits.contains(&Hit::More) {
                assert!(hits.contains(&Hit::Option(0)), "choices unlock once scrolled to the end at {w}x{h}");
                reached_end = true;
                break;
            }
            f.click(Hit::More);
        }
        assert!(reached_end, "never reached the end of the prompt at {w}x{h}");
    }
}

/// A row wraps by the cells it takes, between whole characters: by its number of characters a row of
/// ideographs ran out of the card, which then took no answer at all.
#[test]
fn a_prompt_of_wide_and_joined_characters_wraps_whole_and_can_be_answered() {
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    let rows = [
        "漢".repeat(48),
        "\u{1f63a}".repeat(48),
        family.repeat(48),
        "\u{2764}\u{fe0f}".repeat(48),
        "e\u{301}".repeat(95),
        format!("{}{}", "a".repeat(41), "\u{1f44d}\u{1f3fd}".repeat(27)),
    ];
    for row in &rows {
        let screen = tall(3).replace("echo step 2", row);
        for (w, h) in [(420.0, 900.0), (500.0, 900.0), (700.0, 900.0)] {
            let mut f = Live::new();
            f.turn();
            let now = f.now;
            f.tab().term.screen = Screen::new(100, 40, 0);
            f.tab().term.screen.feed(screen.as_bytes());
            f.chat().output(now, true, false);
            f.pass(QUIET);
            let hits = f.paint(w, h);
            let view = &f.card().prompt_view;
            assert!(!view.clipped, "{} at {w}", row.escape_unicode());
            assert!(hits.contains(&Hit::Option(0)), "{} at {w}", row.escape_unicode());
            let lines: Vec<&str> =
                view.lines.iter().filter_map(|l| if let Line::Text(t) = l { Some(&**t) } else { None }).collect();
            assert!(lines.concat().contains(row.as_str()), "nothing is lost");
            use unicode_segmentation::UnicodeSegmentation;
            let whole: Vec<&str> = row.graphemes(true).collect();
            assert!(lines.iter().flat_map(|l| l.graphemes(true)).filter(|g| !g.is_ascii()).all(|g| whole.contains(&g)));
        }
    }
}
