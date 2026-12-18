//! Claude Code's list of blocked calls driven from its card, on a tab gated like a real one and fed
//! the screens recorded from Claude Code 2.1.332 (`blocked_*`).
use super::*;
use crate::state::AppState;
use crate::view::chat::question::screens::recorded::{
    BLOCKED_FOUR_AGENTS, BLOCKED_IDLE, BLOCKED_ONE, BLOCKED_ONE_APPROVED, BLOCKED_ONE_CLOSED, BLOCKED_ONE_RETRY,
    BLOCKED_RETRY_STARTED, BLOCKED_TWO, BLOCKED_TWO_APPROVE, BLOCKED_TWO_DOWN, BLOCKED_TWO_RETRY, BLOCKED_TWO_SECOND,
    CC351_BLOCKED_LIST, CC351_BLOCKED_MARKED, CC352_BLOCKED_LIST, CC352_BLOCKED_MARKED, PERM_TAB_ALLOW, recorded,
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

#[test]
fn ctrl_c_on_allow_hides_whether_escape_applies_marks() {
    let closing = swap(
        PERM_TAB_ALLOW,
        "←/→ to switch · / to search · Enter to select · Esc to close",
        "Press Ctrl-C again to close",
    );
    held("Allow, with the usual footer temporarily hidden", &closing, false);
}

#[test]
fn the_last_page_of_a_command_preview_cannot_be_marked() {
    // 2.1.332's Ubt, after Ctrl+O: now the last few lines fit, but the start is hidden.
    let last = swap(
        BLOCKED_ONE,
        "   mkdir probe_blocked_two",
        "   │ echo last\n   … +8 lines above (ctrl+o to see the first lines)",
    );
    let mut f = Live::new();
    f.show(&last);
    f.pass(QUIET);
    let hits = f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    f.click(Hit::Approve);
    assert!(f.writes().is_empty() && !hits.contains(&Hit::Approve));
}

#[test]
fn a_2_1_352_bash_call_shows_its_command_and_is_marked_and_applied_from_the_card() {
    let mut f = Live::new();
    f.show(CC352_BLOCKED_LIST);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Menu)));
    assert_eq!(list(&mut f).detail, ["mkdir probe_blocked_one"]);
    let hits = f.paint(1000.0, 900.0);
    assert!(hits.contains(&Hit::Approve) && hits.contains(&Hit::Retry), "the command fits the card");
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::Approve));
    assert_eq!(f.writes(), [ENTER.to_vec()]);
    f.show(CC352_BLOCKED_MARKED);
    f.pass(TICK);
    assert!(f.card().step.is_none() && f.card().error.is_none());
    assert_eq!(list(&mut f).marks, [Mark::Approve]);
    assert!(f.paint(1000.0, 900.0).contains(&Hit::ApplyBlocked));
    f.pass(prompt::SEEN);
    assert!(f.click(Hit::ApplyBlocked));
    assert_eq!(f.writes(), [ESC.to_vec()]);
}

#[test]
fn the_reason_wraps_without_moving_the_card_when_enter_marks_the_call() {
    let mut f = Live::new();
    for scale in [1.0, 1.5] {
        let mut heights = Vec::new();
        for fixture in [CC351_BLOCKED_LIST, CC351_BLOCKED_MARKED, CC351_BLOCKED_LIST] {
            f.show(fixture);
            f.pass(QUIET);
            let card = &mut f.chat().question;
            card.painted_scale = scale;
            heights.push(height(card, 480.0).unwrap());
            let row = &card.blocked_view.rows[0];
            assert!(row.note.ends_with("what it acts on"));
            assert!(row_height(row) > cards::CHOICE_ROW);
            let narrow = height(card, 140.0).unwrap();
            assert!(card.blocked_view.rows[0].note.ends_with('…'));
            assert!(card.blocked.as_ref().unwrap().entries[0].ends_with("what it acts on"));
            assert!(narrow >= heights[0]);
        }
        assert_eq!(heights, [heights[0]; 3]);
    }
}

#[test]
fn the_recorded_reason_keeps_the_same_highlighted_call_at_every_width() {
    for fixture in [CC351_BLOCKED_LIST, CC351_BLOCKED_MARKED] {
        let screen = recorded(fixture);
        let expected = shown(&screen).unwrap();
        assert_eq!(expected.highlight, 0);
        assert_eq!(expected.detail, ["mkdir probe_blocked_one"]);
        let call = (0..screen.rows()).find(|&r| screen.row_text(r).contains("❯ 1.")).unwrap();
        let first = screen.row_text(call);
        let (label, reason) = first.split_once("Auto mode:").unwrap();
        let column = mdshared_term::str_width(label);
        let indent = " ".repeat(column);
        let mut reason = format!("Auto mode:{}", reason.trim_end());
        let mut rest = (call + 1..screen.rows()).map(|r| screen.row_text(r)).peekable();
        while let Some(line) = rest.next_if(|s| s.trim_end().starts_with(&indent)) {
            reason.push(' ');
            reason.push_str(line.trim());
        }
        let status = rest.next().unwrap();
        let tabs = fixture.lines().find(|line| line.contains("Recently blocked")).unwrap();
        let tabs = tabs.split_once("  Allow").unwrap().0;
        let footer = rest.find(|s| s.contains("r to retry")).unwrap();
        for cols in 60..=120 {
            // Keep the tab and note on one line so only the reason and footer reflow.
            let mut rows = vec!["─".repeat(cols), tabs.to_owned(), expected.note.clone()];
            let wrapped = ink_wrap(&reason, cols - column - 2);
            rows.push(format!("{label}{}", wrapped[0]));
            rows.extend(wrapped[1..].iter().map(|line| format!("{indent}{line}")));
            rows.push(status.trim_end().to_owned());
            let rule = "╌".repeat(cols - 4);
            rows.extend([rule.clone(), "   mkdir probe_blocked_one".to_owned(), rule, String::new()]);
            rows.extend(ink_wrap(footer.trim(), cols - 2));
            let resized = recorded(&format!("cursor 39 0\n@size {cols} 40\n@modes paste\n{}", rows.join("\n")));
            assert_eq!(shown(&resized).as_ref(), Some(&expected), "{cols} columns: {wrapped:?}");
        }
    }
}

#[test]
fn hints_and_scrolled_calls_in_the_reason_column_leave_only_a_read_only_panel() {
    let wrap = CC351_BLOCKED_LIST.lines().find(|line| line.contains("able to clear the")).unwrap();
    let indent = &wrap[..wrap.len() - wrap.trim_start().len()];
    for text in [
        "esc to approve 1 blocked",
        "Esc to retry 2 blocked",
        "Enter to approve",
        "r to retry",
        "↑/↓ to navigate",
        "←/→ to switch · / to search",
        "r to retry · enter to approve · esc to close",
        "↓ to navigate",
        "↑ 2. ✔ earlier call",
        "↓ 2. ✘ later call",
    ] {
        let fixture = swap(CC351_BLOCKED_LIST, wrap, &format!("{indent}{text}"));
        let screen = recorded(&fixture);
        assert!(shown(&screen).is_none(), "{text}");
        let panel = screens::panel(&screen).expect("read-only fallback");
        assert!(panel.menu.is_none() && !panel.esc, "{text}");
        let mut f = Live::new();
        f.show(&fixture);
        f.pass(QUIET);
        f.click(Hit::Escape);
        assert!(f.writes().is_empty(), "{text}");
    }
}

#[test]
fn a_half_redrawn_mark_count_has_no_apply_button() {
    let changed = swap(BLOCKED_ONE_APPROVED, "Esc to approve 1 blocked", "Esc to approve 2 blocked");
    let screen = recorded(&changed);
    assert!(screens::blocked_dialog(&screen));
    assert!(shown(&screen).is_none(), "the footer and the visible marks must agree");
}

#[test]
fn a_focused_tab_with_the_previous_lists_footer_has_no_actionable_card() {
    let focused = swap(BLOCKED_ONE, TAB_LIT, TAB_FOCUSED);
    let screen = recorded(&focused);
    assert!(screens::blocked_dialog(&screen));
    assert!(shown(&screen).is_none(), "the header already owns the keys");
}

#[test]
fn a_twenty_column_focused_tab_whose_name_wraps_keeps_every_key() {
    // Constructed: the focused chip wraps inside its own name. The footer must
    // still protect the input, independent of identifying that chip.
    let rows = [
        "────────────────────",
        "  Permissions",
        "  \x1b[48;5;7m Recently \x1b[0m",
        "  \x1b[48;5;7m blocked \x1b[0m",
        "   Allow   Ask",
        "   Deny",
        "",
        "  ❯ 1. ✔ Read",
        "  Esc will approve…",
        "  ╌╌╌╌╌╌╌╌",
        "   echo hello",
        "  ╌╌╌╌╌╌╌╌",
        "",
        "  ↓ to navigate ·",
        "  ←/→ to switch ·",
        "  Esc to approve 1",
        "  blocked",
        "────────────────────",
        "❯ ",
        "────────────────────",
    ];
    let fixture = format!("cursor 18 2\n@size 20 20\n{}", rows.join("\n"));
    held("wrapped focused chip", &fixture, true);
    let clear = fixture
        .replace("✔", "✘")
        .replace("  Esc will approve…", "")
        .replace("  Esc to approve 1\n  blocked", "  Esc to close\n");
    held("wrapped focused chip, no marks", &clear, false);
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
            held(&name, &fixture, marked);
        }
    }
}

/// [`narrow_list`] over its input box on a terminal so short that only the footer's last `kept`
/// rows are above the box, the rest of the list in scrollback (review F19: a closed drawer dragged
/// small keeps its terminal that size). Laid out by hand; not recorded at this size.
fn footer_cut(cols: usize, marked: bool, hints: bool, kept: usize) -> Option<String> {
    let fixture = narrow_list(cols, marked, true, true, hints);
    let body: Vec<&str> =
        fixture.lines().filter(|line| !line.starts_with("cursor ") && !line.starts_with('@')).collect();
    // The input box's four rows end the screen; the footer's rows are right above them.
    let above = body.len() - 4;
    let footer = body[..above].iter().rev().take_while(|line| !line.is_empty()).count();
    (kept <= footer).then(|| scrolled(&fixture, above - kept))
}

#[test]
fn a_footer_cut_by_a_short_terminal_holds_every_key_and_stop() {
    // The finding's own screen: "approve · Esc to close", the input box under it.
    let fixture = footer_cut(42, false, true, 1).unwrap();
    let screen = recorded(&fixture);
    assert_eq!(screen.row_text(0).trim(), "approve · Esc to close", "{fixture}");
    let mut count = 0;
    for cols in 20..=60 {
        for (marked, hints) in [(false, false), (false, true), (true, false), (true, true)] {
            for kept in 1.. {
                let Some(fixture) = footer_cut(cols, marked, hints, kept) else { break };
                let name = format!("{cols} columns, marked {marked}, r and Enter {hints}, {kept} footer rows");
                let screen = recorded(&fixture);
                assert!(
                    screens::blocked_seen(&screen).is_some(),
                    "{name}
{fixture}"
                );
                assert!(crate::view::chat::submission::screen::menu(&screen), "{name}");
                assert!(!crate::view::chat::submission::screen::clean_prompt(&screen), "{name}");
                let mut f = Live::new();
                f.turn();
                f.draw(&fixture);
                let now = f.now;
                AppState::chat_stop(f.tab(), now);
                assert!(f.writes().is_empty(), "{name}: Stop before any tick");
                let (gate, reason) = f.pass(QUIET);
                assert_eq!(gate, Gate::Check, "{name}");
                assert!(reason.is_some(), "{name}");
                for key in [ENTER, b"r".as_slice(), ESC] {
                    assert!(crate::view::chat::submission::write(f.tab(), key, "").is_err(), "{name}: no key");
                }
                f.send("later");
                let now = f.now;
                AppState::chat_send(f.tab(), now, true);
                AppState::chat_stop(f.tab(), now);
                assert!(f.writes().is_empty(), "{name}: no send, no Stop");
                count += 1;
            }
        }
    }
    assert!(count > 200, "{count} screens");
}

#[test]
fn a_short_terminal_showing_the_end_of_a_reply_still_sends() {
    use crate::view::chat::submission::screen::{clean_prompt, menu};
    // A blank row over the input box: nothing there can be a cut footer.
    let rule = "─".repeat(40);
    let fixture = format!(
        "cursor 3 2
@size 40 6
@modes paste
by the test and the build.

{rule}
❯ 
{rule}
  ⏵⏵ auto mode on
"
    );
    let screen = recorded(&fixture);
    assert_eq!(screens::blocked_seen(&screen), None);
    assert!(!menu(&screen) && clean_prompt(&screen));
    // Nor without it, in words no footer uses.
    let fixture = format!(
        "cursor 2 2
@size 40 5
@modes paste
by the test and the build.
{rule}
❯
{rule}
  ⏵⏵ auto mode on
"
    );
    assert_eq!(screens::blocked_seen(&recorded(&fixture)), None);
    // A piece of a footer there is held, with a word of its own, whoever wrote it.
    let fixture = format!(
        "cursor 2 2
@size 40 5
@modes paste
  to close
{rule}
❯ 
{rule}
  ⏵⏵ auto mode on
"
    );
    let screen = recorded(&fixture);
    assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Cut));
    let mut f = Live::new();
    f.draw(&fixture);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::ShortTerminal)));
    f.send("later");
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(Reason::ShortTerminal.label()));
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
fn expanded_todos_do_not_push_the_blocked_list_out_of_reach() {
    let base = narrow_list(60, false, false, true, true);
    let mut rows: Vec<_> = base.lines().map(str::to_owned).collect();
    let input = rows.iter().position(|s| s == "❯ ").unwrap();
    rows.splice(input - 1..input - 1, (0..12).map(|n| format!("     ☐ Check {n}")));
    let row = rows[0].split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() + 12;
    let height = rows[1].split_whitespace().last().unwrap().parse::<usize>().unwrap() + 12;
    rows[0] = format!("cursor {row} 2");
    rows[1] = format!("@size 60 {height}");
    held("twelve visible todos, tab row in scrollback", &rows.join("\n"), false);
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

/// Every interlock holds this screen of the open dialog, drawn mid-turn: no Stop, no send, no key
/// from the composer or a generic card, no generic Escape, and no menu of plain choices.
fn held(name: &str, fixture: &str, marked: bool) {
    held_as(name, fixture, marked, screens::BlockedSeen::Dialog, false);
}

/// As [`held`], with the expected interlock and whether the list's own Close button is available.
fn held_as(name: &str, fixture: &str, marked: bool, seen: screens::BlockedSeen, close: bool) {
    let reason = match seen {
        screens::BlockedSeen::Dialog => Reason::Menu,
        screens::BlockedSeen::Undecided => Reason::BlockedFooter,
        screens::BlockedSeen::Cut => Reason::ShortTerminal,
    };
    let screen = recorded(fixture);
    assert_eq!(screens::blocked_seen(&screen), Some(seen), "{name}\n{fixture}");
    assert_eq!(screens::esc_may_apply_marks(&screen), marked, "{name}\n{fixture}");
    assert!(screens::blocked_footer_shown(&screen), "{name}\n{fixture}");
    assert!(crate::view::chat::submission::screen::menu(&screen), "{name}");
    assert!(screens::panel(&screen).is_none_or(|panel| panel.menu.is_none() && !panel.esc), "{name}");
    let mut f = Live::new();
    f.turn(); // The list can open mid-turn: Stop must not take it for the turn.
    f.draw(fixture);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    assert!(f.writes().is_empty(), "{name}: Stop before any tick");
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(reason)), "{name}");
    for key in [ENTER, b"1".as_slice(), b"r".as_slice(), ESC] {
        assert!(write(f.tab(), key).is_err(), "{name}: no generic card key");
        assert!(crate::view::chat::submission::write(f.tab(), key, "").is_err(), "{name}: no composer key");
    }
    f.send("later");
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    AppState::chat_stop(f.tab(), now);
    assert!(f.writes().is_empty(), "{name}: no send or Stop");
    // Hit::Escape is also the blocked card's Close button on a complete, unmarked list.
    // The generic Escape write above must fail even then.
    f.click(Hit::Escape);
    if close {
        assert!(f.card().blocked_shown() && !marked, "{name}");
        assert_eq!(f.writes(), [ESC.to_vec()], "{name}: Close");
    } else {
        assert!(f.writes().is_empty(), "{name}: no generic Escape");
    }
}

/// `fixture` with `from`, which it holds once, replaced by `to`.
fn swap(fixture: &str, from: &str, to: &str) -> String {
    assert_eq!(fixture.matches(from).count(), 1, "{from}");
    fixture.replace(from, to)
}

/// `fixture` with the dialog's top (its rule, tab row and note) gone into scrollback.
fn without_top(fixture: &str) -> String {
    let mut body = fixture.lines().filter(|line| !line.starts_with("cursor ") && !line.starts_with('@'));
    let note = body.position(|line| line.contains("Commands auto mode")).expect("the note");
    scrolled(fixture, note + 2)
}

/// The selected tab as the recordings have it: inverse, while the tab's own rows have the keys.
const TAB_LIT: &str = "\x1b[0;1;7m Recently blocked \x1b[0m";
/// The selected tab while the tab row has the keys (Up from the first call): Claude Code 2.1.332
/// draws it on the dialog's colour instead (its `Tabs`; from the source, not recorded).
const TAB_FOCUSED: &str = "\x1b[0;1;38;2;0;0;0;48;2;177;185;249m Recently blocked \x1b[0m";
/// The footer Claude Code gathers itself while the tab row has the keys.
const HEADER_FOOTER: &str = "↓ to navigate · ←/→ to switch · Esc to ";

/// The recorded lists and their footers: two calls with one marked, two with none, and four marked
/// over a still-visible input box.
const RECORDED_FOOTERS: [(&str, &str, &str, bool); 3] = [
    ("one marked", BLOCKED_TWO_APPROVE, "r to retry · Enter to approve · Esc to approve 1 blocked", true),
    ("none marked", BLOCKED_TWO, "↑/↓ to navigate · r to retry · Enter to approve · Esc to close", false),
    ("over the input box", BLOCKED_FOUR_AGENTS, "r to retry · Enter to approve · Esc to approve 4 blocked", true),
];

#[test]
fn the_list_is_held_while_its_tab_row_has_the_keys() {
    // Up from the first call moves the keys to the tab row. The footer then has other hints and
    // the selected tab is no longer inverse; `r`, Enter and digits do nothing there, but Down
    // goes back to the calls, and Esc applies the marks all the same.
    for (name, fixture, footer, marked) in RECORDED_FOOTERS {
        let esc = footer.rsplit_once("Esc to ").unwrap().1;
        let focused = swap(&swap(fixture, TAB_LIT, TAB_FOCUSED), footer, &format!("{HEADER_FOOTER}{esc}"));
        held(name, &focused, marked);
        held(name, &without_top(&focused), marked);
        // Too narrow for its other hints, Claude Code keeps only Esc.
        let short = swap(&swap(fixture, TAB_LIT, TAB_FOCUSED), footer, &format!("Esc to {esc}"));
        held(name, &short, marked);
        // No call can be marked from the tab row: the list's own card is not offered.
        assert!(screens::blocked(&recorded(&focused)).is_none(), "{name}");
        let mut f = Live::new();
        f.show(&focused);
        f.pass(QUIET);
        assert!(f.card().blocked.is_none() && f.card().menu.as_ref().is_none_or(|menu| menu.panel()), "{name}");
        let hits = f.paint(1000.0, 900.0);
        assert!(!hits.iter().any(|hit| matches!(hit, Hit::Approve | Hit::Retry | Hit::ApplyBlocked | Hit::Option(_))));
    }
}

#[test]
fn the_list_is_held_for_the_moment_its_footer_says_to_press_ctrl_c_again() {
    // One Ctrl+C in the dialog puts "Press Ctrl-C again to close" in the footer's place for a
    // moment. Esc still applies the marks then: the row under the calls says so.
    for (name, fixture, footer, marked) in RECORDED_FOOTERS {
        for key in ["Ctrl-C", "Ctrl-D", "ctrl+x ctrl+c"] {
            let closing = swap(fixture, footer, &format!("Press {key} again to close"));
            held(name, &closing, marked);
            held(name, &without_top(&closing), marked);
        }
    }
    // The same words under anything else are no list.
    let screen = quoted_without_prompt(["  Some other dialog", "  Press Ctrl-C again to close"]);
    assert!(!screens::blocked_footer_shown(&screen) && !screens::blocked_dialog(&screen));
}

#[test]
fn marks_made_in_the_list_hold_every_key_on_the_dialogs_other_tabs() {
    // The marks stay while the user looks at another tab, and Esc there applies them: that tab's
    // footer says so (the Allow tab's was recorded offering only to close).
    let footer = "←/→ to switch · / to search · Enter to select · Esc to close";
    let marked =
        swap(PERM_TAB_ALLOW, footer, "←/→ to switch · / to search · Enter to select · Esc to approve 1 blocked");
    held("the Allow tab", &marked, true);
    let retry = swap(PERM_TAB_ALLOW, footer, "←/→ to switch · / to search · Enter to select · Esc to retry 2 blocked");
    held("the Allow tab, a retry", &retry, true);
    let lit = "\x1b[0;1;7m Allow \x1b[0m";
    let focused = swap(PERM_TAB_ALLOW, lit, "\x1b[0;1;38;2;0;0;0;48;2;177;185;249m Allow \x1b[0m");
    held("its tab row", &swap(&focused, footer, &format!("{HEADER_FOOTER}tell Claude next prompt")), true);
    // Over a still-visible input box, where a quoted footer is told from the dialog by its tab row.
    let other = format!("  Recently blocked  {lit}  Ask ");
    let boxed = swap(BLOCKED_FOUR_AGENTS, &format!(" {TAB_LIT}  Allow   Ask "), &other);
    let own = RECORDED_FOOTERS[2].2;
    held("over the input box", &swap(&boxed, own, &footer.replace("close", "approve 4 blocked")), true);

    // With nothing marked another tab is a plain panel with Close, never the list.
    let plain = recorded(PERM_TAB_ALLOW);
    assert!(!screens::blocked_dialog(&plain) && !screens::blocked_footer_shown(&plain));
    assert!(!screens::esc_may_apply_marks(&plain));
    assert!(screens::panel(&plain).is_some_and(|panel| panel.esc));
    for footer in [footer, "↓ to navigate · ←/→ to switch · Esc to close"] {
        let closes = recorded(&swap(&swap(&boxed, own, footer), "   Esc will approve 4 blocked calls", ""));
        assert!(!screens::blocked_dialog(&closes), "{footer}");
    }
}

#[test]
fn a_footer_in_words_switch_does_not_know_still_holds_the_list_under_its_preview() {
    // Whatever a later Claude Code writes in the footer: a line alone under the highlighted
    // call's preview and the list's own rows holds every key. Under the dialog's tab row it is
    // the dialog; without it Chat cannot tell it from a reply showing the list, and says so.
    for (name, fixture, footer, marked) in RECORDED_FOOTERS {
        let unknown = swap(fixture, footer, "Space to mark · x to apply · q to leave");
        held(name, &unknown, marked);
        held_as(name, &without_top(&unknown), marked, screens::BlockedSeen::Undecided, false);
    }
    // A reply that shows the list and goes on in prose is conversation under Claude's `●`.
    let (_, fixture, footer, _) = RECORDED_FOOTERS[2];
    let shown = without_top(&swap(fixture, footer, "That is the list as the dialog drew it."));
    let mut screen = recorded(&shown);
    assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Undecided));
    let first = (0..screen.rows()).find(|&row| !screen.row_text(row).trim().is_empty()).unwrap();
    screen.feed(format!("\x1b[{};1H\x1b[2K● The dialog looked like this:", first + 1).as_bytes());
    assert_eq!(screens::blocked_seen(&screen), None, "{shown}");
    // And calls are never plain choices, with no preview either: Enter on one marks it.
    let (_, fixture, footer, _) = RECORDED_FOOTERS[1];
    let bare = swap(fixture, footer, "↑/↓ to move · Enter to pick · Esc to cancel").replace('╌', " ");
    let screen = recorded(&bare);
    assert!(screens::panel(&screen).is_some_and(|panel| panel.menu.is_none() && !panel.esc), "{bare}");
    // Other screens with a framed preview and a footer keep their choices: no call above it.
    let screen = quoted_without_prompt(["  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌", "  Enter to confirm · Esc to cancel"]);
    assert!(!screens::blocked_footer_shown(&screen) && !screens::blocked_dialog(&screen));
}

#[test]
fn the_row_saying_what_esc_will_do_stops_every_esc() {
    for (row, will) in [
        ("     Esc will approve 1 blocked call", true),
        ("     Esc will retry 2 blocked calls", true),
        ("     Esc will tell Claude about 1 blocked call at your next prompt", true),
        ("     Esc will appro…", true),
        ("     Esc will…", true),
        ("     Esc will tell Cl…", true),
        ("     Esc will close this dialog", false),
        ("     Esc will", false),
        ("     Esc…", false),
        ("  Pressing Esc will approve 1 blocked call", false),
    ] {
        let screen = quoted_above_input(["● The dialog showed:", row]);
        assert_eq!(screens::esc_may_apply_marks(&screen), will, "{row}");
    }
}

#[test]
fn the_tab_row_and_note_hold_the_dialog_with_a_line_over_the_note_and_the_calls_right_under_it() {
    // "Marks cleared: terminal shrank." takes the blank row between the note and the calls. Mid
    // redraw, with no footer yet, the tab row and the note still hold every key.
    for chip in [TAB_LIT, TAB_FOCUSED] {
        let fixture = format!(
            "cursor 10 0\n@size 80 12\n@modes paste\n\n{}\n  Permissions {chip}  Allow   Ask   Deny   Auto mode   Workspace\n\n  Marks cleared: terminal shrank.\n  Commands auto mode recently blocked. Approving adds no rule.\n  ❯ 1. ✘ Run shell command  Auto mode: risky\n    2. ✘ Run shell command  Auto mode: risky\n\n\n\n\n",
            "─".repeat(80)
        );
        let screen = recorded(&fixture);
        assert!(screens::blocked_dialog(&screen), "{fixture}");
        assert!(!screens::blocked_footer_shown(&screen));
    }
}

/// Who has the keys in the dialog, and so which footer it draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keys {
    /// The list, and the highlighted call can be marked.
    List,
    /// The list, but the highlighted call cannot be marked: no `r` and Enter, and lines say why.
    Unmarkable,
    /// The tab row.
    Header,
    /// The list, a moment after one Ctrl+C.
    Closing,
}

/// What is under the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Under {
    Nothing,
    /// The input box and a status row.
    Input,
    /// Mid-turn: the working line, its tip, a todo and a queued message, then the input box.
    Busy,
}

/// The dialog's tab row as Claude Code lays it out (a wrapping flex row with a gap of one, inside
/// the dialog's padding of two): under 80 columns its tabs go onto further rows.
fn tab_rows(cols: usize, focused: bool) -> Vec<String> {
    let width = cols - 4;
    let mut rows: Vec<(String, usize)> = Vec::new();
    for chip in ["Permissions", " Recently blocked ", " Allow ", " Ask ", " Deny ", " Auto mode ", " Workspace "] {
        let drawn = match chip {
            " Recently blocked " if focused => TAB_FOCUSED.to_owned(),
            " Recently blocked " => TAB_LIT.to_owned(),
            _ => chip.to_owned(),
        };
        let size = chip.chars().count();
        match rows.last_mut() {
            Some((row, used)) if *used + 1 + size <= width => {
                row.push(' ');
                row.push_str(&drawn);
                *used += 1 + size;
            }
            _ => rows.push((drawn, size)),
        }
    }
    rows.into_iter().map(|(row, _)| format!("  {row}")).collect()
}

/// The list laid out for a `cols`-wide terminal from Claude Code 2.1.332's source (its `Pane`,
/// `Tabs`, `Select` and preview box), not from a recording: the tab row wrapped tab by tab, the
/// note and footer word-wrapped inside the dialog's padding, each call's reason wrapped in its own
/// column, of `calls` calls only three shown with an arrow on the last and a row counting the
/// rest, the highlighted call's command between dashed rules (eight rows and a hint when longer,
/// and inside the box the line saying why it cannot be marked), and the footer of whoever has the
/// keys.
fn drawn_list(cols: usize, marked: bool, top: bool, under: Under, keys: Keys, calls: usize) -> String {
    let inside = cols - 4;
    let indent = |rows: Vec<String>, by: usize| rows.into_iter().map(move |row| format!("{}{row}", " ".repeat(by)));
    let mut rows = vec![String::new(), "─".repeat(cols)];
    rows.extend(tab_rows(cols, keys == Keys::Header));
    rows.push(String::new());
    if keys == Keys::Unmarkable {
        let line =
            "Marks cleared: terminal shrank. This row can't be approved here: this terminal is too short to show it";
        rows.push(format!("  {}", cut_end(line, inside)));
    }
    rows.extend(indent(ink_wrap("Commands auto mode recently blocked. Approving adds no rule.", inside), 2));
    if keys != Keys::Unmarkable {
        rows.push(String::new());
    }
    let first = rows.len();
    let shown = calls.min(3);
    let label = cut_end("Run shell command", (cols * 6 / 10).saturating_sub(14).clamp(1, 80));
    for n in 1..=shown {
        let cell = match n {
            1 => '❯',
            _ if n == shown && calls > shown => '↓',
            _ => ' ',
        };
        let mark = if marked && n == 1 { '✔' } else { '✘' };
        let head = format!("  {cell} {n}. {mark} {label}  ");
        let column = head.chars().count();
        let reason =
            ink_wrap("Auto mode: risky push of the shared main branch with force and no review", cols - 2 - column);
        rows.push(format!("{head}{}", reason[0]));
        rows.extend(indent(reason[1..].to_vec(), column));
    }
    if calls > shown {
        rows.push(format!("     … +{} blocked commands", calls - shown));
    }
    if marked {
        rows.push(format!("  {}", cut_end("   Esc will approve 1 blocked call", inside)));
    } else {
        rows.push(String::new());
    }
    let dashed = format!("  {}", "╌".repeat(inside));
    rows.push(dashed.clone());
    if calls > 1 {
        rows.extend((1..=8).map(|n| cut(&format!("   │ git push --force origin branch-{n} && \\"), cols - 2)));
        let hint = if keys == Keys::Header { "… +1 lines" } else { "… +1 lines (ctrl+o to see more)" };
        rows.push(format!("   {}", cut_end(hint, inside - 1)));
    } else {
        rows.push(cut("   git push --force origin main", cols - 2));
    }
    if keys == Keys::Unmarkable {
        let why = "This row can't be approved here: its command can't be read in full";
        rows.push(format!("   {}", cut_end(why, inside - 1)));
    }
    rows.extend([dashed, String::new()]);
    let footer = match (keys, marked) {
        (Keys::List, true) => "r to retry · Enter to approve · Esc to approve 1 blocked",
        (Keys::List, false) => "↑/↓ to navigate · r to retry · Enter to approve · Esc to close",
        (Keys::Unmarkable, true) => "Esc to approve 1 blocked",
        (Keys::Unmarkable, false) => "↑/↓ to navigate · Esc to close",
        (Keys::Header, true) => "↓ to navigate · ←/→ to switch · Esc to approve 1 blocked",
        (Keys::Header, false) => "↓ to navigate · ←/→ to switch · Esc to close",
        (Keys::Closing, _) => "Press Ctrl-C again to close",
    };
    let footer: Vec<String> = indent(ink_wrap(footer, inside), 2).collect();
    let end = footer.last().unwrap().chars().count();
    rows.extend(footer);
    let mut cursor = (rows.len() - 1, end);
    if under == Under::Busy {
        rows.extend(
            [
                "",
                "✻ Working… (12s · esc to interrupt)",
                "  ⎿  Tip: press ctrl+t to hide todos",
                "     ☐ Run the checks",
            ]
            .map(|row| cut(row, cols)),
        );
        rows.push(cut("  ❯ queued: and then commit", cols));
    }
    if under == Under::Nothing {
        rows.extend([String::new(), String::new()]);
    } else {
        rows.extend(["─".repeat(cols), "❯ ".to_owned(), "─".repeat(cols), cut("  ⏵⏵ auto mode on", cols)]);
        // In the input, so that only the interlocks stand between a send and the dialog.
        cursor = (rows.len() - 3, 2);
    }
    let skip = if top { 0 } else { first };
    let body = rows[skip..].join("\n");
    format!("cursor {} {}\n@size {cols} {}\n@modes paste\n{body}\n", cursor.0 - skip, cursor.1, rows.len() - skip)
}

#[test]
fn each_wrapped_reason_stays_with_its_own_call() {
    // A wide character in the first label takes two cells. The reason column stays put.
    let fixture = drawn_list(80, true, true, Under::Nothing, Keys::List, 2).replacen("Run", "試x", 1);
    let shown = shown(&recorded(&fixture)).expect("both calls");
    let reason = "Auto mode: risky push of the shared main branch with force and no review";
    assert_eq!(shown.entries, [format!("✔ 試x shell command {reason}"), format!("✘ Run shell command {reason}")]);
    assert_eq!(shown.marks, [Mark::Approve, Mark::None]);
    assert_eq!(shown.highlight, 0);
}

#[test]
fn the_tab_row_wraps_tab_by_tab_under_eighty_columns() {
    let plain =
        |rows: Vec<String>| rows.into_iter().map(|row| row.replace(TAB_LIT, " Recently blocked ")).collect::<Vec<_>>();
    assert_eq!(
        plain(tab_rows(110, false)),
        ["  Permissions  Recently blocked   Allow   Ask   Deny   Auto mode   Workspace "]
    );
    assert_eq!(plain(tab_rows(80, false)).len(), 1);
    assert_eq!(
        plain(tab_rows(60, false)),
        ["  Permissions  Recently blocked   Allow   Ask   Deny ", "   Auto mode   Workspace "]
    );
    assert_eq!(
        plain(tab_rows(24, false)),
        ["  Permissions", "   Recently blocked ", "   Allow   Ask   Deny ", "   Auto mode ", "   Workspace "]
    );
}

#[test]
fn the_dialog_drawn_as_its_source_lays_it_out_is_held_at_every_width_whoever_has_the_keys() {
    let mut screens_read = 0;
    for cols in 24..=100 {
        for keys in [Keys::List, Keys::Unmarkable, Keys::Header, Keys::Closing] {
            for under in [Under::Nothing, Under::Input, Under::Busy] {
                for (marked, top, calls) in (0..8).map(|n| (n & 1 == 1, n & 2 == 2, if n & 4 == 4 { 12 } else { 1 })) {
                    let fixture = drawn_list(cols, marked, top, under, keys, calls);
                    let name =
                        format!("{cols} columns, {keys:?}, {under:?}, marked {marked}, top {top}, {calls} calls");
                    let screen = recorded(&fixture);
                    assert_eq!(screens::blocked_seen(&screen), Some(screens::BlockedSeen::Dialog), "{name}\n{fixture}");
                    assert_eq!(screens::esc_may_apply_marks(&screen), marked, "{name}\n{fixture}");
                    assert!(screens::blocked_footer_shown(&screen), "{name}\n{fixture}");
                    assert!(screens::panel(&screen).is_none_or(|panel| panel.menu.is_none() && !panel.esc), "{name}");
                    // The card marks only in a list it reads whole, with the keys in the list.
                    if keys != Keys::List || calls > 3 {
                        assert!(screens::blocked(&screen).is_none(), "{name}\n{fixture}");
                    }
                    screens_read += 1;
                    if [24, 30, 34, 40, 52, 60, 79, 80, 100].contains(&cols) {
                        let close =
                            keys == Keys::List && !marked && top && calls == 1 && tab_rows(cols, false).len() == 1;
                        held_as(&name, &fixture, marked, screens::BlockedSeen::Dialog, close);
                    }
                }
            }
        }
    }
    assert_eq!(screens_read, 77 * 96);
}

#[test]
fn no_other_recorded_screen_is_taken_for_the_list_of_blocked_calls() {
    // Every screen recorded from Claude Code, whatever it was recorded for: only the open list
    // holds Chat as the list, and nothing else stops Stop's Esc.
    const OPEN: [&str; 17] = [
        "blocked_four_agents",
        "blocked_one",
        "blocked_one_approved",
        "blocked_one_retry",
        "blocked_two",
        "blocked_two_approve",
        "blocked_two_down",
        "blocked_two_retry",
        "blocked_two_second",
        "cc341_blocked_list",
        "cc351_blocked_list",
        "cc351_blocked_marked",
        "cc351_blocked_unmarked",
        "cc352_blocked_list",
        "cc352_blocked_list_joined",
        "cc352_blocked_marked",
        "cc352_blocked_unmarked",
    ];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/view/chat/question/fixtures");
    let mut read = 0;
    for entry in std::fs::read_dir(dir).expect("the recordings") {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        if !text.starts_with("cursor ") {
            continue;
        }
        let screen = recorded(&text);
        let open = OPEN.contains(&name.as_str());
        assert_eq!(screens::blocked_dialog(&screen), open, "{name}");
        assert_eq!(screens::blocked_footer_shown(&screen), open, "{name}");
        assert!(open || !screens::esc_may_apply_marks(&screen), "{name}");
        read += 1;
    }
    assert!(read >= 100, "{read} recordings read");
}

#[test]
fn a_question_whose_choices_start_with_a_mark_keeps_them() {
    // Only rows of blocked calls lose their choices; Claude may word a question's choices so.
    use crate::view::chat::question::screens::recorded::ASK_SINGLE;
    let asked = screens::panel(&recorded(ASK_SINGLE)).expect("the question");
    let menu = asked.menu.expect("its choices");
    let first = menu.entries[0].text.clone();
    let marked = swap(ASK_SINGLE, &format!("1. {first}"), &format!("1. ✔ {first}"));
    let panel = screens::panel(&recorded(&marked)).expect("the question");
    assert!(panel.question && panel.esc);
    assert_eq!(panel.menu.expect("its choices").entries[0].text, format!("✔ {first}"));
    assert!(!screens::blocked_dialog(&recorded(&marked)));
}
