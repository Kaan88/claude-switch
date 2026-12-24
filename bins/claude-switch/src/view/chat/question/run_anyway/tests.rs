//! The "Run anyway?" card. These screens are NOT recordings: they are written from Claude Code's
//! documentation (see the module), so they prove what Chat does with such a prompt, not that
//! Claude Code draws it so. A recording belongs here once there is one.
use super::*;
use crate::attention;
use crate::view::chat::question::screens::recorded::recorded;
use crate::view::chat::submission::ready_tests::Live;

const TICK: Duration = Duration::from_millis(100);
const COMMAND: &str = "git push origin main";
const HINTS: &str = "ctrl+x y to always allow · ctrl+x o to allow once · ctrl+x d to deny";

/// A stopped session with these rows between the conversation and the input box.
fn over_input(rows: &[&str]) -> String {
    let rule = "─".repeat(100);
    let rows: String = rows.iter().map(|row| format!("  {row}\n")).collect();
    format!(
        "cursor 14 2\n@size 100 24\n● I stopped, as the push was blocked.\n\n{rows}{rule}\n❯ \n{rule}\n  ? for shortcuts"
    )
}

pub(in crate::view::chat) fn prompt_for(command: &str, hints: &str) -> String {
    over_input(&[TITLE, "", command, "What Claude says it is for", "", hints])
}

fn prompt(hints: &str) -> String {
    prompt_for(COMMAND, hints)
}

fn blocked() -> Live {
    let mut f = Live::new();
    f.denied(20, "Bash", COMMAND, DenialKind::AutoMode);
    f
}

fn answers(f: &mut Live) -> Option<Vec<Answer>> {
    f.card().run_anyway.as_ref().map(|shown| shown.answers.clone())
}

fn offered(hits: &[Hit]) -> Vec<Answer> {
    hits.iter().filter_map(|hit| if let Hit::RunAnyway(answer) = hit { Some(*answer) } else { None }).collect()
}

#[test]
fn each_answer_sends_the_key_the_prompt_names_for_it_once() {
    for (hints, answer, keys) in [
        (HINTS, Answer::Always, b"\x18y"),
        (HINTS, Answer::Once, b"\x18o"),
        (HINTS, Answer::Deny, b"\x18d"),
        ("allow for this session (ctrl+x y) · allow once (ctrl+x o)", Answer::Session, b"\x18y"),
    ] {
        let mut f = blocked();
        f.show(&prompt(hints));
        f.pass(TICK);
        assert_eq!(f.card().run_anyway.as_ref().unwrap().rows, [COMMAND, "What Claude says it is for"]);
        // Nothing for a prompt the card has not painted, nor in the moment it appears.
        assert!(f.click(Hit::RunAnyway(answer)));
        assert_eq!((f.writes().len(), f.card().error), (0, Some(GONE)));
        assert!(offered(&f.paint(1000.0, 900.0)).contains(&answer), "{answer:?}");
        assert!(f.click(Hit::RunAnyway(answer)));
        assert_eq!((f.writes().len(), f.card().error), (0, Some(prompt::NOT_SEEN)));
        f.pass(prompt::SEEN);
        assert!(f.click(Hit::RunAnyway(answer)));
        assert_eq!(f.writes(), [keys.to_vec()]);
        // Not again while it is on its way.
        assert!(offered(&f.paint(1000.0, 900.0)).is_empty());
        f.click(Hit::RunAnyway(answer));
        assert!(f.writes().is_empty());
        f.show(&over_input(&[]));
        f.pass(TICK);
        assert!(f.card().run_anyway.is_none() && !f.card().run_view.sending() && f.card().error.is_none());
        assert!(f.writes().is_empty());
    }
}

#[test]
fn only_what_the_prompt_offers_is_offered() {
    let mut f = blocked();
    f.show(&prompt("allow once: ctrl+x o"));
    f.pass(TICK);
    assert_eq!(offered(&f.paint(1000.0, 900.0)), [Answer::Once]);
    f.pass(prompt::SEEN);
    for answer in [Answer::Always, Answer::Session, Answer::Deny] {
        f.click(Hit::RunAnyway(answer));
        assert_eq!((f.writes().len(), f.card().error), (0, Some(NOT_READ)));
    }
}

#[test]
fn a_prompt_that_is_not_the_documented_one_is_left_to_the_terminal() {
    for hints in [
        // The sandbox's card gives the same keys other meanings.
        "ctrl+x y to always allow · ctrl+x o to allow for this session",
        "ctrl+x y to allow",
        "ctrl+x y to always allow · ctrl+x y to allow for this session",
        "ctrl+a y to always allow · ctrl+x o to allow once",
        "ctrl+x o to allow once · ctrl+x o to allow once",
        "ctrl+x d to deny",
    ] {
        let mut f = blocked();
        f.show(&prompt(hints));
        f.pass(TICK);
        assert_eq!(answers(&mut f), Some(vec![]), "{hints}");
        let hits = f.paint(1000.0, 900.0);
        assert!(offered(&hits).is_empty() && hits.contains(&Hit::Open), "{hints}");
        f.pass(prompt::SEEN);
        f.click(Hit::RunAnyway(Answer::Once));
        assert!(f.writes().is_empty(), "{hints}");
    }
}

#[test]
fn the_command_must_be_one_the_transcript_says_auto_mode_blocked() {
    // No block at all, one by a rule, and a block of a command the prompt only begins with.
    let mut none = Live::new();
    let mut rule = Live::new();
    rule.denied(20, "Bash", COMMAND, DenialKind::Rule);
    let mut part = Live::new();
    part.denied(20, "Bash", "git push", DenialKind::AutoMode);
    for f in [&mut none, &mut rule, &mut part] {
        f.show(&prompt(HINTS));
        f.pass(TICK);
        assert_eq!(answers(f), Some(vec![]));
    }
    // A long command on two rows is read whole.
    let mut long = Live::new();
    long.denied(20, "Bash", "git push origin main && gh pr create --fill", DenialKind::AutoMode);
    long.show(&over_input(&[TITLE, "git push origin main &&", "gh pr create --fill", HINTS]));
    long.pass(TICK);
    assert_eq!(answers(&mut long), Some(vec![Answer::Once, Answer::Always, Answer::Deny]));
    // So is one beside the title.
    let mut beside = blocked();
    beside.show(&over_input(&[&format!("{TITLE} {COMMAND}"), HINTS]));
    beside.pass(TICK);
    assert_eq!(beside.card().run_anyway.as_ref().unwrap().rows, [COMMAND]);
    assert_eq!(answers(&mut beside), Some(vec![Answer::Once, Answer::Always, Answer::Deny]));
}

#[test]
fn an_answer_the_terminal_does_not_take_says_so_and_is_not_repeated() {
    let mut f = blocked();
    f.show(&prompt(HINTS));
    f.pass(TICK);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    f.click(Hit::RunAnyway(Answer::Once));
    assert_eq!(f.writes().len(), 1);
    f.pass(STEP);
    assert_eq!((f.writes().len(), f.card().error), (0, Some(NOT_TAKEN)));
}

#[test]
fn the_prompt_marks_the_tab_and_the_same_words_elsewhere_do_not() {
    let marks = |fixture: &str| {
        let mut tab = attention::TabAttention::default();
        tab.terminal(&mut recorded(fixture), true, false);
        tab.pending_signal()
    };
    assert!(marks(&prompt(HINTS)));
    assert!(marks(&prompt("ctrl+x y to something new")), "unknown keys still wait for the user");
    assert!(!marks(&over_input(&[])));
    // Quoted in the conversation, or typed in the input box.
    assert!(!marks(&over_input(&[TITLE, COMMAND, HINTS, "", "That is what it shows."])));
    let rule = "─".repeat(100);
    assert!(!marks(&format!("cursor 2 2\n@size 100 24\n● Done.\n{rule}\n❯ {TITLE}\n  {HINTS}\n{rule}")));
}

#[test]
fn an_unverified_retry_holds_messages_and_leaves_the_keys_to_the_terminal() {
    use crate::view::chat::{Gate, Reason};
    let mut f = blocked();
    f.show(&prompt("ctrl+x y to something new"));
    assert_eq!(f.pass(Duration::from_secs(1)), (Gate::Check, Some(Reason::Approval)));
    f.send("continue");
    assert!(f.writes().is_empty());
    f.app.config.chat.answer_menus = false;
    assert_eq!(f.pass(TICK), (Gate::Check, Some(Reason::Permission)));
    assert!(f.writes().is_empty());
}

#[test]
fn a_different_command_or_a_reason_quoting_it_is_never_a_match() {
    for rows in [
        vec![TITLE, "gitpush origin main", HINTS],
        vec![TITLE, "git push  origin main", HINTS],
        vec![TITLE, "other command", COMMAND, HINTS],
        vec![TITLE, COMMAND, "ctrl-x y to something new", HINTS],
    ] {
        let mut f = blocked();
        f.show(&over_input(&rows));
        f.pass(TICK);
        assert_eq!(answers(&mut f), Some(vec![]), "{rows:?}");
    }
}

#[test]
fn a_returning_prompt_has_to_be_seen_again() {
    let mut f = blocked();
    f.show(&prompt(HINTS));
    f.pass(TICK);
    f.paint(1000.0, 900.0);
    f.pass(prompt::SEEN);
    f.show(&over_input(&[]));
    f.pass(TICK);
    f.show(&prompt(HINTS));
    f.pass(TICK);
    f.paint(1000.0, 900.0);
    f.click(Hit::RunAnyway(Answer::Always));
    assert!(f.writes().is_empty());
}

#[test]
fn another_block_or_a_clipped_card_keeps_approval_in_the_terminal() {
    let mut f = blocked();
    f.denied(21, "Bash", "another command", DenialKind::AutoMode);
    f.show(&prompt(HINTS));
    f.pass(TICK);
    assert_eq!(answers(&mut f), Some(vec![]));

    let mut f = blocked();
    let mut rows = vec![TITLE, COMMAND];
    rows.extend(["a line of the explanation"; 9]);
    rows.push(HINTS);
    f.show(&over_input(&rows));
    f.pass(TICK);
    f.paint(500.0, 350.0);
    f.pass(prompt::SEEN);
    f.click(Hit::RunAnyway(Answer::Once));
    assert!(f.writes().is_empty());
}
