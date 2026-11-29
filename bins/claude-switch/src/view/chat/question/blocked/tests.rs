//! Claude Code's list of blocked calls driven from its card, on a tab gated like a real one and fed
//! the screens recorded from Claude Code 2.1.332 (`blocked_*`).
use super::*;
use crate::state::AppState;
use crate::view::chat::question::screens::recorded::{
    BLOCKED_FOUR_AGENTS, BLOCKED_IDLE, BLOCKED_ONE, BLOCKED_ONE_APPROVED, BLOCKED_ONE_CLOSED, BLOCKED_ONE_RETRY,
    BLOCKED_RETRY_STARTED, BLOCKED_TWO, BLOCKED_TWO_APPROVE, BLOCKED_TWO_DOWN, BLOCKED_TWO_RETRY, BLOCKED_TWO_SECOND,
    PERM_TAB_ALLOW, recorded,
};
use crate::view::chat::submission::ready_tests::{Live, downs};
use crate::view::chat::{Gate, QUIET, Reason};

const TICK: Duration = Duration::from_millis(100);
const ENTER: &[u8] = b"\r";

fn list(f: &mut Live) -> Shown {
    f.card().blocked.clone().expect("the list's card")
}

#[test]
fn a_blocked_call_is_approved_through_the_clis_own_list_one_checked_key_at_a_time() {
    let mut f = Live::new();
    f.show(BLOCKED_ONE);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert!(f.card().menu.is_none(), "never the card of plain choices");
    let shown = list(&mut f);
    assert_eq!(shown.note, "Commands auto mode recently blocked. Approving adds no rule.");
    assert_eq!(shown.detail, ["mkdir probe_blocked_two"]);
    assert_eq!((shown.highlight, shown.esc.as_str()), (0, "close"));
    // A send says to choose first.
    f.send("later");
    assert!(f.writes().is_empty() && f.chat().error == Some(Reason::Menu.label()));

    // Nothing for a list the card has not painted, nor in the moment it appears.
    assert!(f.click(Hit::Approve));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(LIST_CHANGED)));
    let hits = f.paint(1000.0, 900.0);
    assert!(hits.contains(&Hit::Approve) && hits.contains(&Hit::Retry) && hits.contains(&Hit::Escape));
    assert!(!hits.contains(&Hit::Option(0)), "the highlighted call is the one the buttons act on");
    assert!(f.click(Hit::Approve));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(prompt::NOT_SEEN)));
    f.pass(prompt::SEEN);
    // Enter marks the highlighted call; the step ends once the screen shows the mark.
    assert!(f.click(Hit::Approve));
    assert_eq!(f.writes(), [ENTER.to_vec()]);
    assert!(f.card().step.is_some());
    f.show(BLOCKED_ONE_APPROVED);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().error.is_none());
    let shown = list(&mut f);
    assert_eq!(shown.marks, [Mark::Approve]);
    assert_eq!(shown.pending.as_deref(), Some("Esc will approve 1 blocked call"));
    assert_eq!(shown.esc_label(), "Approve 1 blocked");
    // Now Esc applies the mark: only for the list the card painted, and not at once.
    let hits = f.paint(1000.0, 900.0);
    assert!(hits.contains(&Hit::Approve) && !hits.contains(&Hit::Retry), "an approval can only be unmarked");
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(prompt::NOT_SEEN)));
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    // The list closes ("Told Claude it may retry …") and the input is idle again.
    f.show(BLOCKED_ONE_CLOSED);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().blocked.is_none() && f.card().error.is_none());
    assert_eq!(f.pass(QUIET), (Gate::Ready, None));
    assert!(f.writes().is_empty());
}

#[test]
fn another_call_is_chosen_with_the_arrows_alone_and_marked_only_once_its_command_showed() {
    let mut f = Live::new();
    f.show(BLOCKED_TWO);
    f.pass(QUIET);
    assert_eq!(list(&mut f).detail, ["mkdir probe_blocked_b"]);
    let hits = f.paint(1000.0, 900.0);
    assert!(hits.contains(&Hit::Option(1)) && !hits.contains(&Hit::Option(0)));
    // A click on the other call moves the highlight there: no Enter, now or later.
    assert!(f.click(Hit::Option(1)));
    assert_eq!(f.writes(), [downs(1)]);
    f.show(BLOCKED_TWO_DOWN);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.writes().is_empty());
    let shown = list(&mut f);
    assert_eq!((shown.highlight, shown.detail.as_slice()), (1, &["mkdir probe_blocked_a".to_owned()][..]));
    // Its command has only just been painted: not yet.
    f.paint(1000.0, 900.0);
    assert!(f.click(Hit::Approve));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(prompt::NOT_SEEN)));
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::Approve));
    assert_eq!(f.writes(), [ENTER.to_vec()]);
    f.show(BLOCKED_TWO_SECOND);
    f.pass(TICK);
    assert_eq!(list(&mut f).marks, [Mark::None, Mark::Approve]);
    assert!(f.card().step.is_none());
}

#[test]
fn retry_marks_with_r_and_a_second_r_makes_it_an_approval() {
    let mut f = Live::new();
    f.show(BLOCKED_TWO);
    f.pass(QUIET);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::Retry));
    assert_eq!(f.writes(), [b"r".to_vec()]);
    f.show(BLOCKED_TWO_RETRY);
    f.pass(TICK);
    let shown = list(&mut f);
    assert_eq!(shown.marks, [Mark::Retry, Mark::None]);
    assert_eq!(shown.esc_label(), "Retry 1 blocked");
    // What the CLI was recorded doing with a call marked to retry: `r` again, nothing else.
    let hits = f.paint(1000.0, 900.0);
    assert!(hits.contains(&Hit::Retry) && !hits.contains(&Hit::Approve));
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::Approve));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(NOT_OFFERED)));
    assert!(f.click(Hit::Retry));
    assert_eq!(f.writes(), [b"r".to_vec()]);
    f.show(BLOCKED_TWO_APPROVE);
    f.pass(TICK);
    assert_eq!(list(&mut f).marks, [Mark::Approve, Mark::None]);

    // Esc on a retry closes the list and Claude Code starts the turn at once.
    let mut f = Live::new();
    f.show(BLOCKED_ONE_RETRY);
    f.pass(QUIET);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.turn();
    f.show(BLOCKED_RETRY_STARTED);
    assert_eq!(f.pass(TICK), (Gate::Running, None));
    assert!(f.card().step.is_none() && f.card().blocked.is_none() && f.writes().is_empty());
}

#[test]
fn a_list_that_changed_since_the_card_painted_it_gets_no_key() {
    let mut f = Live::new();
    f.show(BLOCKED_TWO);
    f.pass(QUIET);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    // The highlight moved in the terminal: Approve would now mark the other call.
    f.tab().term.screen = recorded(BLOCKED_TWO_DOWN);
    assert!(f.click(Hit::Approve));
    assert_eq!((f.writes().len(), f.card().error), (0, Some(LIST_CHANGED)));
    // Marked in the terminal since: Esc would now apply it.
    let mut f = Live::new();
    f.show(BLOCKED_TWO);
    f.pass(QUIET);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    f.tab().term.screen = recorded(BLOCKED_TWO_SECOND);
    assert!(f.click(Hit::Escape));
    assert!(f.writes().is_empty());
    // The mark does not appear: the step stops and says so, with no further key.
    let mut f = Live::new();
    f.show(BLOCKED_ONE);
    f.pass(QUIET);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::Approve));
    assert_eq!(f.writes(), [ENTER.to_vec()]);
    f.pass(RESULT);
    assert!(f.writes().is_empty() && f.card().step.is_none());
    assert_eq!(f.card().error, Some(NOT_CLOSED));
}

#[test]
fn the_reported_dialog_reads_all_calls_and_applying_marks_needs_an_explicit_click() {
    let mut f = Live::new();
    f.turn();
    f.tab().pane.as_mut().unwrap().model.chat.pending = Some(2_971_535);
    f.tab().program_title = "◐ mdplay".into();
    f.draw(BLOCKED_FOUR_AGENTS);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
    assert!(f.card().menu.is_none());
    let shown = list(&mut f);
    assert_eq!(
        shown.entries,
        [
            "✔ Push main and install the DLL if foobar2000 is closed Auto mode: [Destructive or Unwanted Actions]",
            "✔ Run shell command Auto mode: [Destructive or Unwanted Actions]",
            "✔ Commit and push the roadmap update Auto mode: [Destructive or Unwanted Actions]",
            "✔ Run shell command Auto mode: [Destructive or Unwanted Actions]",
        ]
    );
    assert_eq!(shown.marks, [Mark::Approve; 4]);
    assert_eq!(shown.highlight, 3);
    assert_eq!(shown.pending.as_deref(), Some("Esc will approve 4 blocked calls"));
    assert_eq!(shown.esc_label(), "Approve 4 blocked");
    assert!(shown.detail[0].starts_with("│ cd /c/work/scratch"));
    assert_eq!(shown.detail[2], "│", "the blank line within the command is preserved");
    assert_eq!(shown.detail.last().unwrap(), "… +35 lines (ctrl+o to see more)");
    assert!(shown.clipped(), "a CLI-truncated preview cannot be used to mark a call");
    let hits = f.paint(1400.0, 1000.0);
    assert!(hits.contains(&Hit::ApplyBlocked));
    assert!(!hits.contains(&Hit::Escape) && !hits.contains(&Hit::Approve));
    assert!((0..3).all(|row| hits.contains(&Hit::Option(row))));
    let hits: Vec<_> = hits.into_iter().map(|hit| (Rect::default(), Target::Chat(Control::Question(hit)))).collect();
    use crate::view::chat::input::{Docked, docked_key};
    assert_eq!(docked_key(&hits, Some(&KeyName::Escape), Mods::default()), Docked::Nothing);
    f.pass(prompt::SEEN);
    f.click(Hit::Escape); // Includes a generic Close shortcut from a stale frame.
    f.click(Hit::Approve);
    assert!(f.writes().is_empty());
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn stopped_or_unreadable_blocked_dialogs_never_receive_a_composer_or_generic_card_key() {
    let malformed = BLOCKED_FOUR_AGENTS.replacen('✔', "?", 1);
    let partial = BLOCKED_FOUR_AGENTS.replace("r to retry · Enter to approve · Esc to approve 4 blocked", "r to retry");
    for (fixture, menus_off) in
        [(BLOCKED_FOUR_AGENTS, true), (&malformed, false), (&partial, false), (BLOCKED_FOUR_AGENTS, false)]
    {
        let mut f = Live::new();
        f.app.config.chat.answer_menus = !menus_off;
        f.turn(); // No pending tool: the otherwise-fresh turn could enable Stop.
        f.draw(fixture);
        let now = f.now;
        // Test before card synchronization too: the safety check must be against the live screen.
        AppState::chat_stop(f.tab(), now);
        assert!(f.writes().is_empty());
        assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
        f.send("queued");
        let generation = f.tab().pane.as_ref().unwrap().model.chat.generation;
        f.chat().queue_draft(generation);
        f.pass(RESULT);
        let now = f.now;
        AppState::chat_send(f.tab(), now, true);
        AppState::submit_slash(f.tab(), now, "/clear", false);
        AppState::chat_mode(f.tab(), now);
        AppState::chat_send_queued(f.tab(), now);
        f.click(Hit::Escape);
        for key in [ESC, ENTER] {
            assert!(write(f.tab(), key).is_err(), "no generic card writer, including an in-flight Read");
            assert!(crate::view::chat::submission::write(f.tab(), key, "").is_err());
        }
        if fixture == malformed {
            assert!(f.card().blocked.is_none());
            assert!(f.card().menu.as_ref().is_some_and(|p| p.panel() && !p.esc));
        }
        assert!(f.writes().is_empty());
    }
}

#[test]
fn a_staged_slash_cannot_enter_the_blocked_dialog() {
    let mut f = Live::new();
    f.draw(BLOCKED_IDLE);
    f.pass(QUIET);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/permissions", false);
    assert_eq!(f.writes(), [b"/permissions".to_vec()]);
    f.draw(BLOCKED_FOUR_AGENTS);
    f.pass(TICK);
    f.pass(RESULT);
    assert!(f.writes().is_empty(), "no Enter or take-back into the dialog");
}

#[test]
fn a_handover_read_waiting_to_enter_cannot_answer_the_blocked_dialog() {
    use claude_switch_core::transcript::Item;

    let mut f = Live::new();
    f.show(screens::recorded::PERM_READ_OUTSIDE);
    let screen = &mut f.tab().term.screen;
    let first = (0..screen.rows()).find(|&r| screen.row_text(r).trim_start().starts_with("❯ 1.")).unwrap();
    screen.feed(format!("\x1b[{};2H \x1b[{};2H❯", first + 1, first + 2).as_bytes());
    let path = r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md";
    let now = f.now;
    let model = &mut f.tab().pane.as_mut().unwrap().model;
    model.chat.pending = Some(90);
    model.items.insert(
        ItemId { offset: 90, block: 0 },
        Item {
            kind: ItemKind::Tool {
                id: "read".into(),
                name: "Read".into(),
                summary: path.into(),
                file_path: Some(path.into()),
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
    assert!(approve_handover_read(f.tab(), now, Path::new(path)));
    assert_eq!(f.writes(), [b"\x1b[A".to_vec()], "the Read moved toward its one-time Yes");
    f.show(BLOCKED_FOUR_AGENTS);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().blocked.is_some());
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert!(!f.chat().drawer_focus);
    assert!(f.writes().is_empty());
}

#[test]
fn esc_that_only_closes_the_list_needs_no_wait_and_other_tabs_are_plain_panels() {
    let mut f = Live::new();
    f.show(BLOCKED_ONE);
    f.pass(QUIET);
    assert!(f.click(Hit::Escape));
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(BLOCKED_IDLE);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().blocked.is_none());

    // The dialog's other tabs have nothing to approve: read-only rows with Close.
    let mut f = Live::new();
    f.show(PERM_TAB_ALLOW);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
    assert!(f.card().blocked.is_none());
    assert!(f.card().menu.as_ref().is_some_and(|menu| menu.panel() && menu.esc));

    // With "Answer menus from the chat" off there is no card and no key.
    let mut f = Live::new();
    f.app.config.chat.answer_menus = false;
    f.show(BLOCKED_ONE);
    f.pass(QUIET);
    assert!(f.card().blocked.is_none() && f.card().menu.is_none());
    f.click(Hit::Approve);
    f.click(Hit::Escape);
    assert!(f.writes().is_empty());
}

/// The reported screen with its dialog gone and `text` on the rows right above the input box (the
/// footer's row and the one over it), under the user's own earlier prompt, the cursor in the input.
fn quoted_above_input(text: [&str; 2]) -> mdshared_term::Screen {
    let mut screen = quoted_without_prompt(text);
    screen.feed("\x1b[18;1H❯ what does the dialog's footer say?\x1b[25;3H".as_bytes());
    screen
}

/// As [`quoted_above_input`], with nothing above the quote that only the conversation draws.
fn quoted_without_prompt(text: [&str; 2]) -> mdshared_term::Screen {
    let mut screen = recorded(BLOCKED_FOUR_AGENTS);
    for row in 1..=22 {
        screen.feed(format!("\x1b[{row};1H\x1b[2K").as_bytes());
    }
    screen.feed(format!("\x1b[21;1H{}\x1b[22;1H{}\x1b[25;3H", text[0], text[1]).as_bytes());
    screen
}

#[test]
fn a_footer_with_no_evidence_either_way_is_the_dialog() {
    // No tab row, no preview, nothing only the conversation draws: fail closed.
    let screen = quoted_without_prompt([
        "  ❯ 1. ✔ Run shell command",
        "  r to retry · Enter to approve · Esc to approve 1 blocked",
    ]);
    assert!(screens::blocked_dialog(&screen));
    assert!(crate::view::chat::submission::screen::menu(&screen));
}

#[test]
fn an_answer_quoting_the_footer_right_above_the_input_is_no_dialog() {
    use crate::view::chat::submission::screen::{clean_prompt, menu};
    for text in [
        ["● The dialog's footer reads:", "  r to retry · Enter to approve · Esc to close"],
        ["  > Its footer says", "  > r to retry · Enter to approve · Esc to approve 4 blocked"],
        // Even under the tab row's words and the note, quoted without the dialog's selection.
        ["  Permissions  Recently blocked   Allow", "  r to retry · Enter to approve · Esc to close"],
    ] {
        let screen = quoted_above_input(text);
        assert!(!screens::blocked_dialog(&screen), "{text:?}");
        assert!(screens::blocked(&screen).is_none(), "{text:?}");
        assert!(screens::panel(&screen).is_none_or(|panel| panel.title != "Recently blocked"), "{text:?}");
        assert!(!menu(&screen) && clean_prompt(&screen), "{text:?}: Chat still sends");
    }
}

#[test]
fn a_reply_quoting_the_footer_leaves_chat_sending_and_stop_working() {
    let mut f = Live::new();
    let screen = quoted_above_input(["● The dialog's footer reads:", "  r to retry · Enter to approve · Esc to close"]);
    let now = f.now;
    f.tab().term.screen = screen.clone();
    f.chat().output_on(now, true, false, &screen);
    assert_eq!(f.pass(QUIET * 2), (Gate::Ready, None));
    assert!(f.card().blocked.is_none());
}

#[test]
fn a_line_between_the_dialogs_footer_and_the_input_box_does_not_hide_the_dialog() {
    for gap in ["  ✓ Update installed · Restart to apply", "  ✻ Thinking… (3s · esc to interrupt)"] {
        let mut screen = recorded(BLOCKED_FOUR_AGENTS);
        screen.feed(format!("\x1b[23;1H{gap}\x1b[22;51H").as_bytes());
        assert!(screens::blocked_dialog(&screen), "{gap}");
        let shown = screens::blocked(&screen).expect(gap);
        assert_eq!(shown.marks.len(), 4, "{gap}");
        assert!(crate::view::chat::submission::screen::menu(&screen), "{gap}: no send goes into it");
    }
}

/// `fixture` with its first `rows` rows gone into scrollback: a list taller than the screen.
fn scrolled(fixture: &str, rows: usize) -> String {
    let mut lines = fixture.lines();
    let (row, col) = lines.next().unwrap().strip_prefix("cursor ").unwrap().split_once(' ').unwrap();
    let mut out = format!("cursor {} {col}\n", row.parse::<usize>().unwrap() - rows);
    let mut body = Vec::new();
    for line in lines {
        if let Some(size) = line.strip_prefix("@size ") {
            let (cols, height) = size.split_once(' ').unwrap();
            out.push_str(&format!("@size {cols} {}\n", height.parse::<usize>().unwrap() - rows));
        } else if let Some(wrapped) = line.strip_prefix("@wrapped ") {
            let kept: Vec<String> = wrapped
                .split(' ')
                .filter_map(|n| n.parse::<usize>().unwrap().checked_sub(rows).map(|n| n.to_string()))
                .collect();
            if !kept.is_empty() {
                out.push_str(&format!("@wrapped {}\n", kept.join(" ")));
            }
        } else if line.starts_with('@') {
            out.push_str(line);
            out.push('\n');
        } else {
            body.push(line);
        }
    }
    for line in body.into_iter().skip(rows) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The list on a 60-column terminal, drawn as Claude Code lays it out: the tab row cut at the
/// edge and the note wrapped onto two rows, over a still-visible input box.
const NARROW: &str = "cursor 16 2
@size 60 24
@modes paste

────────────────────────────────────────────────────────────
  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask   Deny   Auto

  Commands auto mode recently blocked. Approving adds no
  rule.

  ❯ 1. ✔ Run shell command  Auto mode: [Destructive or
       Unwanted Actions]
     Esc will approve 1 blocked call
  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
   │ git push --force origin main
  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

  r to retry · Enter to approve · Esc to approve 1 blocked
────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on · 5 background tasks
";

#[test]
fn a_list_whose_top_is_in_scrollback_or_whose_note_wraps_still_holds_every_key() {
    let mut screens = vec![("narrow".to_owned(), recorded(NARROW))];
    // The tab row alone, then the note as well, then the first calls too.
    for rows in [3, 5, 8] {
        screens.push((format!("{rows} rows scrolled off"), recorded(&scrolled(BLOCKED_FOUR_AGENTS, rows))));
    }
    for (name, screen) in &screens {
        assert!(screens::blocked_dialog(screen), "{name}");
        assert!(screens::esc_may_apply_marks(screen), "{name}");
        assert!(crate::view::chat::submission::screen::menu(screen), "{name}");
    }
    // The tab row and the wrapped note alone, mid-redraw, establish the interlock as well.
    let mut redraw = recorded(NARROW);
    for row in 9..=24 {
        redraw.feed(format!("\x1b[{row};1H\x1b[2K").as_bytes());
    }
    assert!(screens::blocked_dialog(&redraw));
}

#[test]
fn stop_never_presses_esc_into_a_list_with_its_top_scrolled_off_or_on_a_narrow_terminal() {
    for fixture in [scrolled(BLOCKED_FOUR_AGENTS, 5), NARROW.to_owned()] {
        let mut f = Live::new();
        f.turn();
        f.draw(&fixture);
        let now = f.now;
        AppState::chat_stop(f.tab(), now);
        assert!(f.writes().is_empty());
        assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
        let now = f.now;
        AppState::chat_stop(f.tab(), now);
        f.click(Hit::Escape);
        assert!(f.writes().is_empty(), "no Esc from Stop or the generic Escape");
    }
}

#[test]
fn a_reply_quoting_an_approving_footer_lets_chat_send_but_stop_refuses() {
    let mut f = Live::new();
    let screen = quoted_above_input([
        "● The dialog's footer reads:",
        "  r to retry · Enter to approve · Esc to approve 4 blocked",
    ]);
    assert!(!screens::blocked_dialog(&screen) && screens::esc_may_apply_marks(&screen));
    f.turn();
    let now = f.now;
    f.tab().term.screen = screen.clone();
    f.chat().output_on(now, true, false, &screen);
    AppState::chat_stop(f.tab(), now);
    assert!(f.writes().is_empty(), "fail closed: an Esc could apply marks if this were the list");
    assert_eq!(f.chat().error, Some(crate::view::chat::submission::STOP_MARKS));
}

#[test]
fn a_card_escape_refused_for_a_quoted_footer_says_why() {
    let mut f = Live::new();
    let screen = quoted_above_input([
        "● The dialog's footer reads:",
        "  r to retry · Enter to approve · Esc to approve 4 blocked",
    ]);
    f.tab().term.screen = screen;
    let question = crate::view::chat::question::write(f.tab(), crate::view::chat::question::ESC);
    assert_eq!(question, Err(crate::view::chat::question::ESC_MARKS));
    assert!(f.writes().is_empty());
}

#[test]
fn a_footer_wrapped_after_its_dot_still_holds_every_key_with_the_top_scrolled_off() {
    let mut screen = recorded(&scrolled(BLOCKED_FOUR_AGENTS, 5));
    screen.feed(
        "\x1b[17;1H\x1b[2K  r to retry · Enter to approve ·\x1b[18;1H\x1b[2K  Esc to approve 4 blocked".as_bytes(),
    );
    assert!(screens::blocked_dialog(&screen));
    assert!(screens::esc_may_apply_marks(&screen));
    assert!(crate::view::chat::submission::screen::menu(&screen));
    // Quoted the same way under the user's prompt, it is conversation, yet Esc still waits.
    let mut quoted = quoted_above_input(["  r to retry · Enter to approve ·", "  Esc to approve 4 blocked"]);
    quoted.feed(b"\x1b[25;3H");
    assert!(!screens::blocked_dialog(&quoted));
    assert!(screens::esc_may_apply_marks(&quoted));
}

#[test]
fn rules_inside_a_calls_preview_are_no_evidence_of_conversation() {
    let mut screen = recorded(&scrolled(BLOCKED_FOUR_AGENTS, 5));
    // A command line of box rules, drawn after the preview's `│`, and a prompt-like line.
    let rule = "─".repeat(40);
    screen.feed(format!("\x1b[9;1H\x1b[2K   │ {rule}\x1b[10;1H\x1b[2K   │ ❯ echo hi").as_bytes());
    assert!(screens::blocked_dialog(&screen));
    assert!(crate::view::chat::submission::screen::menu(&screen));
}

/// The list with a marked call on a 50-column terminal and no input box under it, the tab row cut
/// at the edge, and the note, the call and the footer word-wrapped greedily as Ink does (laid out
/// by hand; not recorded).
const NARROW_MARKED: &str = "cursor 15 26
@size 50 20
@modes paste

──────────────────────────────────────────────────
  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask

  Commands auto mode recently blocked. Approving
  adds no rule.

  ❯ 1. ✔ Run shell command  Auto mode:
       [Destructive or Unwanted Actions]
     Esc will approve 1 blocked call
  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
   │ git push --force origin main
  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

  r to retry · Enter to approve · Esc to approve 1
  blocked




";

#[test]
fn a_wrapped_footer_without_an_input_box_is_the_list_and_gets_keys_only_from_its_card() {
    // Narrow, whole and with its tab row and note in scrollback, the footer wrapped mid-hint (the
    // bottom row then reads as no footer at all) or after a `·` (the bottom row then reads as one
    // by itself): the card does not read that layout, and nothing else sends a key.
    let two = "  r to retry · Enter to approve · Esc to approve 1\n  blocked\n";
    assert!(NARROW_MARKED.contains(two));
    let dot = NARROW_MARKED.replace(two, "  r to retry ·\n  Enter to approve · Esc to approve 1 blocked\n");
    let esc = NARROW_MARKED.replace(two, "  r to retry · Enter to approve · Esc\n  to approve 1 blocked\n");
    for fixture in [NARROW_MARKED.to_owned(), scrolled(NARROW_MARKED, 6), scrolled(&dot, 6), scrolled(&esc, 6)] {
        let screen = recorded(&fixture);
        assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Dialog), "{fixture}");
        assert!(screens::esc_may_apply_marks(&screen), "{fixture}");
        let mut f = Live::new();
        f.turn();
        f.show(&fixture);
        assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
        for key in [ENTER, b"1".as_slice(), ESC] {
            assert!(write(f.tab(), key).is_err(), "no generic card key");
            assert!(crate::view::chat::submission::write(f.tab(), key, "").is_err(), "no composer key");
        }
        f.send("later");
        let now = f.now;
        AppState::chat_stop(f.tab(), now);
        f.pass(prompt::SEEN);
        f.click(Hit::Approve);
        f.click(Hit::Escape);
        assert!(f.writes().is_empty());
    }
    // The recorded list with its footer wrapped the same way: its own card still acts.
    let footer = "r to retry · Enter to approve · Esc to approve 1 blocked\x1b[0m\n\n";
    assert!(BLOCKED_ONE_APPROVED.contains(footer));
    let wrapped =
        BLOCKED_ONE_APPROVED.replace(footer, "r to retry · Enter to\x1b[0m\n  approve · Esc to approve 1\n  blocked\n");
    let mut f = Live::new();
    f.show(&wrapped);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
    for key in [ENTER, ESC] {
        assert!(write(f.tab(), key).is_err(), "no generic card key");
    }
    let shown = list(&mut f);
    assert_eq!(shown.marks, [Mark::Approve]);
    assert_eq!(shown.esc_label(), "Approve 1 blocked");
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn a_generic_card_key_waits_while_a_quoted_footer_is_on_screen() {
    let mut f = Live::new();
    let screen = quoted_above_input(["● The dialog's footer reads:", "  r to retry · Enter to approve · Esc to close"]);
    assert!(!screens::blocked_dialog(&screen), "conversation: Chat still sends");
    f.tab().term.screen = screen;
    for key in [ENTER, b"2".as_slice()] {
        assert_eq!(write(f.tab(), key), Err(FOOTER_KEYS));
    }
    assert!(f.writes().is_empty());
}

#[test]
fn a_reply_quoting_the_footer_is_conversation_without_the_users_prompt_on_screen() {
    use crate::view::chat::submission::screen::{clean_prompt, menu};
    let reply =
        quoted_without_prompt(["● The dialog's footer reads:", "  r to retry · Enter to approve · Esc to close"]);
    let result = quoted_without_prompt(["  ⎿  r to retry · Enter to approve · Esc to close", ""]);
    // A single dashed rule higher up (in a reply) is no call's preview to look past.
    let mut ruled =
        quoted_without_prompt(["● The dialog's footer reads:", "  r to retry · Enter to approve · Esc to close"]);
    ruled.feed(format!("\x1b[5;1H  {}\x1b[25;3H", "╌".repeat(40)).as_bytes());
    for (name, screen) in [("reply", &reply), ("result", &result), ("one rule", &ruled)] {
        assert_eq!(screens::blocked_seen(screen), None, "{name}");
        assert!(!menu(screen) && clean_prompt(screen), "{name}: Chat still sends");
    }
}

#[test]
fn a_footer_line_that_cannot_be_placed_holds_chat_with_a_word_of_its_own() {
    let screen = quoted_without_prompt(["  The footer reads", "  r to retry · Enter to approve · Esc to close"]);
    assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Undecided));
    let mut f = Live::new();
    let now = f.now;
    f.tab().term.screen = screen.clone();
    f.chat().output_on(now, true, false, &screen);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::BlockedFooter)));
    f.send("later");
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(Reason::BlockedFooter.label()));
    let label = Reason::BlockedFooter.label();
    assert!(label.contains("send this message from the terminal") && label.contains("sends again once"));
    assert_eq!(crate::view::chat::submission::write(f.tab(), ENTER, ""), Err(Reason::BlockedFooter.label()));
}

/// [`NARROW`] with its tab row cut before Deny, or wrapped onto the row under it.
fn narrow_tabs() -> [(&'static str, String); 2] {
    let tabs = "  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask   Deny   Auto\n\n";
    let cut = "  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask\n\n";
    let wrapped = "  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask\n  Deny   Auto\n";
    assert!(NARROW.contains(tabs));
    [("cut", NARROW.replace(tabs, cut)), ("wrapped", NARROW.replace(tabs, wrapped))]
}

#[test]
fn a_list_whose_tab_row_is_cut_or_wrapped_still_holds_every_chat_key() {
    for (name, fixture) in narrow_tabs() {
        let screen = recorded(&fixture);
        assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Dialog), "{name}");
        let mut f = Live::new();
        f.turn();
        f.draw(&fixture);
        assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)), "{name}");
        f.send("later");
        let now = f.now;
        AppState::chat_send(f.tab(), now, true);
        AppState::chat_stop(f.tab(), now);
        assert!(f.writes().is_empty(), "{name}: no send, no Esc");
        // Mid-redraw, the tab row and its wrapped note alone still hold every key.
        let mut redraw = recorded(&fixture);
        for row in 9..=24 {
            redraw.feed(format!("\x1b[{row};1H\x1b[2K").as_bytes());
        }
        assert!(screens::blocked_dialog(&redraw), "{name}");
    }
}

#[test]
fn without_its_tab_row_the_lists_own_top_rule_is_no_conversation() {
    // A cut tab row it does not know, too: the scan stops at the dialog's full-width top rule.
    let fixture =
        NARROW.replace("  Permissions \x1b[0;1;7m Recently blocked \x1b[0m", "  Permiss\x1b[0;1;7m Recently b\x1b[0m");
    let screen = recorded(&fixture);
    assert!(screens::blocked_dialog(&screen));
    assert!(crate::view::chat::submission::screen::menu(&screen));
}

/// `text` word-wrapped as Ink wraps a `Text`: greedily, at any space, to `width` columns.
fn ink_wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    for word in text.split(' ') {
        let row = rows.last_mut().unwrap();
        if row.is_empty() {
            row.push_str(word);
        } else if row.chars().count() + 1 + word.chars().count() <= width {
            row.push(' ');
            row.push_str(word);
        } else {
            rows.push(word.to_owned());
        }
    }
    rows
}

/// `text` cut at the terminal's edge.
fn cut(text: &str, cols: usize) -> String {
    text.chars().take(cols).collect()
}

/// `text` cut at the terminal's edge with an ellipsis, as Ink's `truncate-end` does.
fn cut_end(text: &str, cols: usize) -> String {
    if text.chars().count() <= cols { text.to_owned() } else { format!("{}…", cut(text, cols - 1)) }
}

/// The list of one blocked call laid out for a `cols`-wide terminal the way Claude Code draws
/// it (its `Byline` footer and note word-wrapped by Ink, the tab row and single-line rows cut at
/// the edge), marked to be approved or not, with its top (rule, tab row, note) on screen or in
/// scrollback, over the input box or with none under it. With `hints` false the highlighted call
/// cannot be marked here (its command does not fit): the footer leaves out `r` and Enter and a
/// line under the preview says why. Laid out by hand; not recorded.
fn narrow_list(cols: usize, marked: bool, top: bool, input: bool, hints: bool) -> String {
    let indent = |rows: Vec<String>, by: &str| rows.into_iter().map(|row| format!("{by}{row}")).collect::<Vec<_>>();
    let mut rows = vec![String::new(), "─".repeat(cols)];
    // The tab row, its selected tab inverse, cut at the edge.
    let mut tabs = String::new();
    let mut width = 0;
    for (text, inverse) in
        [("  Permissions ", false), (" Recently blocked ", true), ("  Allow   Ask   Deny   Auto", false)]
    {
        let part = cut(text, cols - width);
        width += part.chars().count();
        tabs += &if inverse { format!("\x1b[0;1;7m{part}\x1b[0m") } else { part };
    }
    rows.push(tabs);
    rows.push(String::new());
    rows.extend(indent(ink_wrap("Commands auto mode recently blocked. Approving adds no rule.", cols - 2), "  "));
    rows.push(String::new());
    let first = rows.len();
    let mark = if marked { '✔' } else { '✘' };
    let call = ink_wrap(&format!("{mark} Run shell command Auto mode: [Destructive or Unwanted Actions]"), cols - 7);
    rows.push(format!("  ❯ 1. {}", call[0]));
    rows.extend(indent(call[1..].to_vec(), "       "));
    if marked {
        rows.push(cut("     Esc will approve 1 blocked call", cols));
    }
    let dashed = format!("  {}", "╌".repeat(cols - 4));
    rows.extend([dashed.clone(), cut("   │ git push --force origin main", cols), dashed]);
    if !hints {
        rows.push(cut_end("  This row can't be approved here: this terminal is too short to show it", cols));
    }
    rows.push(String::new());
    let footer = match (marked, hints) {
        (true, true) => "r to retry · Enter to approve · Esc to approve 1 blocked",
        (false, true) => "↑/↓ to navigate · r to retry · Enter to approve · Esc to close",
        (true, false) => "Esc to approve 1 blocked",
        (false, false) => "↑/↓ to navigate · Esc to close",
    };
    let footer = indent(ink_wrap(footer, cols - 2), "  ");
    let end = footer.last().unwrap().chars().count();
    rows.extend(footer);
    let mut cursor = (rows.len() - 1, end);
    if input {
        rows.extend(["─".repeat(cols), "❯ ".to_owned(), "─".repeat(cols), cut("  ⏵⏵ auto mode on", cols)]);
        cursor = (rows.len() - 3, 2);
    } else {
        rows.extend([String::new(), String::new()]);
    }
    let skip = if top { 0 } else { first };
    let body = rows[skip..].join("\n");
    format!("cursor {} {}\n@size {cols} {}\n@modes paste\n{body}\n", cursor.0 - skip, cursor.1, rows.len() - skip)
}

#[test]
fn ink_wraps_the_footer_mid_hint_on_narrow_terminals() {
    let rows = ink_wrap("↑/↓ to navigate · r to retry · Enter to approve · Esc to close", 40);
    assert_eq!(rows, ["↑/↓ to navigate · r to retry · Enter to", "approve · Esc to close"]);
    let rows = ink_wrap("r to retry · Enter to approve · Esc to approve 1 blocked", 24);
    assert_eq!(rows, ["r to retry · Enter to", "approve · Esc to approve", "1 blocked"]);
}

#[test]
fn the_list_holds_every_key_at_every_width_wherever_its_footer_wraps_with_or_without_its_marking_keys() {
    for cols in 20..=60 {
        for (marked, top, input, hints) in (0..16).map(|n| (n & 1 == 1, n & 2 == 2, n & 4 == 4, n & 8 == 8)) {
            let fixture = narrow_list(cols, marked, top, input, hints);
            let name = format!("{cols} columns, marked {marked}, top {top}, input box {input}, r and Enter {hints}");
            let screen = recorded(&fixture);
            assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Dialog), "{name}\n{fixture}");
            assert_eq!(screens::esc_may_apply_marks(&screen), marked, "{name}");
            assert!(screens::blocked_footer_shown(&screen), "{name}");
            assert!(crate::view::chat::submission::screen::menu(&screen), "{name}");
            assert!(screens::panel(&screen).is_none_or(|panel| panel.menu.is_none() && !panel.esc), "{name}");
            let mut f = Live::new();
            f.turn(); // The list can open mid-turn: Stop must not take it for the turn.
            f.draw(&fixture);
            let now = f.now;
            AppState::chat_stop(f.tab(), now);
            assert!(f.writes().is_empty(), "{name}: Stop before any tick");
            assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)), "{name}");
            for key in [ENTER, b"1".as_slice(), b"r".as_slice(), ESC] {
                assert!(write(f.tab(), key).is_err(), "{name}: no generic card key");
                assert!(crate::view::chat::submission::write(f.tab(), key, "").is_err(), "{name}: no composer key");
            }
            f.send("later");
            let now = f.now;
            AppState::chat_stop(f.tab(), now);
            f.click(Hit::Escape);
            assert!(f.writes().is_empty(), "{name}: no send, no Stop, no generic Escape");
        }
    }
}

#[test]
fn a_footer_quoted_high_in_the_conversation_holds_no_card_key() {
    // Claude showing a recorded screen: the footer is far above the input box, where the live
    // list never is. A question card's keys still go; an Esc offer there still stops Esc.
    let mut screen = quoted_above_input(["● Done.", "  Anything else?"]);
    for row in 10..=17 {
        screen.feed(format!("\x1b[{row};1H  Line {row} of the reply.").as_bytes());
    }
    screen.feed("\x1b[8;1H  r to retry · Enter to approve · Esc to close\x1b[25;3H".as_bytes());
    assert!(!screens::blocked_footer_shown(&screen) && !screens::blocked_dialog(&screen));
    let mut f = Live::new();
    f.tab().term.screen = screen;
    assert_eq!(write(f.tab(), b"2"), Ok(()));
    assert_eq!(f.writes(), [b"2".to_vec()]);
    let mut approving = quoted_above_input(["● Done.", "  Anything else?"]);
    approving
        .feed("\x1b[8;1H  r to retry · Enter to approve · Esc to\x1b[9;1H  approve 2 blocked\x1b[25;3H".as_bytes());
    assert!(screens::esc_may_apply_marks(&approving));
    // Mid-hint breaks are read as well: "Esc" alone at a row's end.
    let mut esc = quoted_above_input(["● Done.", "  Anything else?"]);
    esc.feed("\x1b[8;1H  r to retry · Enter to approve · Esc\x1b[9;1H  to retry 1 blocked\x1b[25;3H".as_bytes());
    assert!(screens::esc_may_apply_marks(&esc));
}

#[test]
fn a_tab_row_quoted_above_the_lists_own_top_never_makes_it_conversation() {
    // The live list's tab row is cut past knowing; higher up a reply quoted the dialog's tab row
    // (no selection). The list's own top rule lies between: that quote is no tab row of this list.
    let fixture = NARROW.replace(
        "  Permissions \x1b[0;1;7m Recently blocked \x1b[0m  Allow   Ask   Deny   Auto",
        "  Permiss\x1b[0;1;7m Recently b\x1b[0m",
    );
    let fixture = fixture.replacen("\n\n─", "\n  Permissions  Recently blocked   Allow   Ask   Deny   Auto\n─", 1);
    let screen = recorded(&fixture);
    assert!(screen.row_text(0).contains("Allow"), "{fixture}");
    assert!(screens::blocked_dialog(&screen));
    let mut f = Live::new();
    f.turn();
    f.draw(&fixture);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    f.send("later");
    assert!(f.writes().is_empty());
}

#[test]
fn the_list_is_held_with_a_spinner_todos_and_a_queued_message_under_it() {
    // Mid-turn the input box stays; between it and the list Claude Code may draw its working
    // line, the tip under it, todos and a queued message (not recorded under the list).
    let fixture = narrow_list(60, true, false, true, true);
    let under = "\n✻ Working… (12s · esc to interrupt)\n  ⎿  Tip: press ctrl+t to hide todos\n     ☐ Read the plan\n     ☐ Write the test\n     ☐ Run the checks\n  ❯ queued: and then commit\n─";
    let fixture = fixture.replacen("\n─", under, 1);
    // Seven rows more, the cursor still in the input.
    let mut lines: Vec<String> = fixture.lines().map(str::to_owned).collect();
    let row: usize = lines[0].split(' ').nth(1).unwrap().parse().unwrap();
    lines[0] = format!("cursor {} 2", row + 7);
    let height: usize = lines[1].split(' ').nth(2).unwrap().parse().unwrap();
    lines[1] = format!("@size 60 {}", height + 7);
    let fixture = lines.join("\n") + "\n";
    let screen = recorded(&fixture);
    assert!(screens::blocked_dialog(&screen), "{fixture}");
    assert!(screens::blocked_footer_shown(&screen));
    let mut f = Live::new();
    f.turn();
    f.draw(&fixture);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    f.send("later");
    assert!(write(f.tab(), ENTER).is_err());
    assert!(f.writes().is_empty());
}

#[test]
fn a_footer_offering_only_to_close_is_the_lists_by_its_rows_above() {
    // Without its calls above, "↑/↓ to navigate · Esc to close" is any dialog's footer.
    let screen = quoted_without_prompt(["  Some other dialog", "  ↑/↓ to navigate · Esc to close"]);
    assert!(!screens::blocked_footer_shown(&screen) && !screens::blocked_dialog(&screen));
    // Over a numbered blocked call, or the line saying it cannot be marked here, it is the list.
    for above in ["  ❯ 1. ✘ Run shell command", "  This row can't be approved here: this terminal is…"] {
        let screen = quoted_without_prompt([above, "  ↑/↓ to navigate · Esc to close"]);
        assert!(screens::blocked_footer_shown(&screen) && screens::blocked_dialog(&screen), "{above}");
    }
}
