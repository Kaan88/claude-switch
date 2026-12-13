//! Messages in Claude Code's queue: shown until the transcript has them, Send now as Claude Code's
//! own key.
use std::time::Duration;

use claude_switch_core::transcript::{Item, ItemId, ItemKind};

use super::*;
use crate::view::chat::question::screens::recorded::{
    PERM_BASH, PLAIN_IDLE, PLAIN_QUEUED, PLAIN_WORKING_TYPED, QUEUED_NOW_SENT, QUEUED_TWO, WORKING_TOOL, recorded,
};
use crate::view::chat::submission::ready_tests::{Live, TYPED_WHILE_BUSY};

const SECOND: Duration = Duration::from_secs(1);

fn paste(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{text}\x1b[201~").into_bytes()]
}

/// A turn that runs a call the screen shows running, pending for a while.
fn running_call() -> Live {
    let mut f = Live::new();
    f.turn();
    let pane = f.tab().pane.as_mut().unwrap();
    let call = pane.model.chat.prompt.map(|p| p + 5);
    pane.model.chat.pending = call;
    // Pending for a while, as a real session's records note it (`Chat::observe`).
    let since = f.now;
    f.chat().pending = call.map(|call| (call, since));
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.pass(SECOND);
    f
}

/// Sends `text` into the running turn as Chat does: pasted, then Enter once the input shows it
/// (the input is drawn as `shown` reads it).
fn queue(f: &mut Live, text: &str, shown: &str) {
    f.send(text);
    assert_eq!(f.writes(), paste(text), "pasted into Claude Code's empty input");
    f.show(shown);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Enter once the input shows it");
}

/// The transcript records a message as Claude Code hands it in.
fn handed_in(f: &mut Live, offset: u64, text: &str) {
    let kind = ItemKind::Prompt {
        text: text.into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: true,
    };
    f.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset, block: 0 }, Item { timestamp: None, kind });
}

fn shown(f: &mut Live) -> Vec<String> {
    f.chat().queued_shown().messages.into_iter().map(|(text, _)| text).collect()
}

#[test]
fn claude_code_names_its_send_now_key_under_its_queued_messages() {
    assert!(screen::send_now_offered(&recorded(QUEUED_TWO)));
    assert!(screen::send_now_offered(&recorded(PLAIN_QUEUED)), "also drawn without Unicode");
    assert!(screen::clean_prompt(&recorded(QUEUED_TWO)), "the input reads empty under the queue");
    assert!(!screen::send_now_offered(&recorded(QUEUED_NOW_SENT)), "handed in: nothing is queued");
    assert!(!screen::send_now_offered(&recorded(WORKING_TOOL)));
}

/// The owner's request (2026-11-28): Enter during a turn queues the message, and Chat shows it
/// waiting for its turn until Claude Code hands it in. A call the screen shows running no longer
/// holds the draft in the box until the turn ends.
#[test]
fn a_message_sent_while_a_call_runs_waits_in_claude_codes_queue_until_the_transcript_has_it() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    let chat = f.chat();
    assert!(chat.editor.text.is_empty() && !chat.locked() && chat.error.is_none(), "the box is free");
    assert_eq!(shown(&mut f), [TYPED_WHILE_BUSY]);
    // Claude Code shows it queued: the bubble stays.
    f.show(PLAIN_QUEUED);
    f.pass(SECOND);
    assert_eq!(shown(&mut f), [TYPED_WHILE_BUSY]);
    // It hands the message to the turn (a `queued_command` record): the transcript shows it, and
    // the bubble goes. Nothing more was typed.
    handed_in(&mut f, 900, TYPED_WHILE_BUSY);
    f.pass(SECOND / 10);
    assert!(shown(&mut f).is_empty());
    assert!(f.writes().is_empty());
}

#[test]
fn a_call_just_written_still_holds_the_draft() {
    // A permission prompt is drawn as soon as a call is written: within that moment the draft is
    // held in the box, as before.
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let pane = f.tab().pane.as_mut().unwrap();
    let call = pane.model.chat.prompt.map(|p| p + 5);
    pane.model.chat.pending = call;
    let since = f.now;
    f.chat().pending = call.map(|call| (call, since));
    f.pass(SECOND / 10);
    f.send(TYPED_WHILE_BUSY);
    assert!(f.writes().is_empty());
    assert!(f.chat().queue.is_some() && shown(&mut f).is_empty());
}

#[test]
fn several_queued_messages_keep_their_order_and_each_goes_when_the_transcript_has_it() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    f.show(PLAIN_QUEUED);
    f.pass(SECOND);
    // The second one, as the screen shows it on the input.
    let second = "hello while busy";
    f.send(second);
    assert_eq!(f.writes(), paste(second));
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert_eq!(shown(&mut f), [TYPED_WHILE_BUSY, second], "in the order they were sent");
    // The transcript has one of the two (the same text): the first bubble goes, the second stays.
    f.show(QUEUED_TWO);
    handed_in(&mut f, 900, TYPED_WHILE_BUSY);
    f.pass(SECOND / 10);
    assert_eq!(shown(&mut f), [second]);
    f.pass(SECOND / 10);
    assert_eq!(shown(&mut f), [second], "the same transcript record cannot clear two bubbles");
    handed_in(&mut f, 950, second);
    f.pass(SECOND / 10);
    assert!(shown(&mut f).is_empty());
}

#[test]
fn a_message_claude_code_sends_as_the_next_prompt_goes_too() {
    // After Esc (Chat's Stop) or the turn's end Claude Code sends its queue as the next turn
    // (`queued-esc`): an ordinary prompt.
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    let kind = ItemKind::Prompt {
        text: TYPED_WHILE_BUSY.into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    f.tab().pane.as_mut().unwrap().model.items.insert(ItemId { offset: 990, block: 0 }, Item { timestamp: None, kind });
    f.pass(SECOND / 10);
    assert!(shown(&mut f).is_empty());
}

#[test]
fn at_an_idle_input_nothing_is_left_in_claude_codes_queue() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(shown(&mut f).is_empty());
}

#[test]
fn another_session_forgets_the_queue() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    f.tab().pane.as_mut().unwrap().model.chat.generation += 1;
    f.pass(SECOND / 10);
    assert!(shown(&mut f).is_empty());
}

#[test]
fn send_now_is_claude_codes_own_key_written_once_and_only_while_it_is_offered() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    // The screen does not name the key (the queue is not drawn yet): nothing is written.
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let now = f.now;
    AppState::chat_send_queued(f.tab(), now);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(NOT_OFFERED));
    // A permission prompt: its card answers first.
    f.show(PERM_BASH);
    f.pass(SECOND);
    let now = f.now;
    AppState::chat_send_queued(f.tab(), now);
    assert!(f.writes().is_empty());
    // Claude Code shows the queue and names Ctrl+X Ctrl+S: those two keys, and nothing else.
    f.show(QUEUED_TWO);
    f.pass(SECOND);
    let now = f.now;
    AppState::chat_send_queued(f.tab(), now);
    assert_eq!(f.writes(), [SEND_NOW.to_vec()]);
    assert!(f.chat().error.is_none() && f.chat().queued_shown().sending);
    // A second click while they are on their way writes nothing.
    AppState::chat_send_queued(f.tab(), now);
    assert!(f.writes().is_empty());
    // Handed in: the bubble goes, and with it the dimmed Send now.
    f.show(QUEUED_NOW_SENT);
    handed_in(&mut f, 900, TYPED_WHILE_BUSY);
    f.pass(SECOND / 10);
    assert_eq!(f.chat().queued_shown(), Shown::default());
}

#[test]
fn send_now_waits_while_a_command_of_chats_own_is_followed() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    f.show(QUEUED_TWO);
    f.pass(SECOND);
    // A command Chat typed on its own (a handover's `/rename`) is still followed: Send now's keys
    // would go into whatever that command left on the input.
    let now = f.now;
    submission::owned_entered(f.tab(), now, "/rename Notes");
    assert!(f.chat().command_in_flight());
    AppState::chat_send_queued(f.tab(), now);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(NOT_NOW));
    // Once the following is over, Send now goes.
    f.chat().interrupt_staging();
    f.chat().error = None;
    AppState::chat_send_queued(f.tab(), now);
    assert_eq!(f.writes(), [SEND_NOW.to_vec()]);
}

#[test]
fn send_now_never_sends_text_on_claude_codes_input() {
    // With text on its input Claude Code's Send now would send that text too.
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    let mut screen = recorded(QUEUED_TWO);
    assert!(screen::send_now_offered(&screen));
    // The user types in the terminal: the input holds text under the queue.
    screen.feed(screen::QUEUED_HINT.as_bytes());
    let pane = f.tab();
    pane.term.screen = screen;
    let now = f.now;
    f.chat().output(now, true, false);
    f.pass(SECOND);
    AppState::chat_send_queued(f.tab(), now + SECOND);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(INPUT_BUSY));
}

/// A queued "ok" is not taken off by a later prompt that only contains the word.
#[test]
fn a_bubble_goes_only_with_its_own_text() {
    let queued = Queued::new("ok".into(), false, 0, 0);
    assert!(same("ok", 0, &queued));
    assert!(same("  ok \n", 0, &queued), "spacing aside");
    assert!(same("\"C:\\notes\\a b.md\" ok", 0, &queued), "after an attached path");
    assert!(same("[Image #1] ok", 1, &queued), "after a picture's marker");
    // As Claude Code records a pasted picture (2.1.332 to 2.1.335): no space after the marker.
    assert!(same("[Image #3]ok", 1, &queued), "right after a picture's marker");
    assert!(same("[Image #1] [Image #2]ok", 2, &queued), "after several markers");
    assert!(
        same(
            "[Image #2]
[Image #3]

ok",
            2,
            &queued
        ),
        "markers on their own lines"
    );
    assert!(!same("[Image #x]ok", 1, &queued), "not a marker");
    assert!(!same("is it ok to delete the cache?", 0, &queued));
    assert!(!same("that is ok", 0, &queued), "the word at the end of another message");
}

/// An ended program has no queue: its bubbles go, and with them the tab's poll.
#[test]
fn an_ended_program_has_no_queue_left() {
    let mut f = running_call();
    queue(&mut f, TYPED_WHILE_BUSY, PLAIN_WORKING_TYPED);
    f.tab().term.ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
    f.pass(SECOND / 10);
    assert!(shown(&mut f).is_empty());
    assert!(!crate::state::AppState::has_chat_work(f.tab()));
}

/// A message sent in the first moment of a call is held; once the call counts as running it goes
/// into Claude Code's queue by itself, instead of waiting for the turn's end.
#[test]
fn a_message_held_for_a_call_just_written_joins_the_queue_once_the_call_runs() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let pane = f.tab().pane.as_mut().unwrap();
    let call = pane.model.chat.prompt.map(|p| p + 5);
    pane.model.chat.pending = call;
    let since = f.now;
    f.chat().pending = call.map(|call| (call, since));
    f.pass(SECOND / 10);
    f.send(TYPED_WHILE_BUSY);
    assert!(f.writes().is_empty() && f.chat().queue.is_some(), "held while the call is young");
    f.pass(SECOND);
    assert_eq!(f.writes(), paste(TYPED_WHILE_BUSY), "into the turn once the call runs");
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert_eq!(shown(&mut f), [TYPED_WHILE_BUSY]);
}

/// A lone `1`, `2` or `y` while a call is pending could answer a prompt drawn the same instant:
/// it waits for the call; a longer message goes.
#[test]
fn a_message_that_could_answer_a_prompt_waits_while_a_call_is_pending() {
    for short in ["1", "y", "12"] {
        let mut f = running_call();
        f.send(short);
        assert!(f.writes().is_empty(), "{short}");
        assert!(f.chat().queue.is_some(), "{short}: held, not refused");
    }
    let mut f = running_call();
    f.send("yes, and also the docs");
    assert_eq!(f.writes().len(), 1);
}

#[test]
fn a_message_that_ends_with_the_word_ultracode_matches_as_it_is() {
    // Nothing is added for Ultracode any more (Claude Code's own `/effort ultracode`): the prompt
    // is the bubble's text, and a prompt with more after it is another message.
    let own = Queued::new("run it ultracode".into(), false, 0, 0);
    assert!(same("run it ultracode", 0, &own));
    let queued = Queued::new("also fix the tests".into(), false, 0, 0);
    assert!(!same("also fix the tests\n\nultracode", 0, &queued));
}

/// A model whose transcript holds these prompts.
fn prompts(texts: &[(u64, &str)]) -> Model {
    let mut model = Model::new(crate::view::model::Source::File(Default::default()), Default::default(), || {});
    for (offset, text) in texts {
        let kind = ItemKind::Prompt {
            text: (*text).into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        };
        model.items.insert(ItemId { offset: *offset, block: 0 }, Item { timestamp: None, kind });
    }
    model
}

const A: Option<&str> = Some("aaaaaaaa-0000-4000-8000-000000000001");
const B: Option<&str> = Some("bbbbbbbb-0000-4000-8000-000000000002");

#[test]
fn an_entered_message_pairs_with_one_prompt_of_its_own_session_and_reading() {
    let mut chat = Chat::default();
    let generation = prompts(&[]).chat.generation;
    // Two "continue"s queued, each into its own turn; a third typed at rest.
    chat.note_entered("continue", A, generation, 100);
    chat.note_entered("continue", A, generation, 300);
    let model = prompts(&[(200, "continue"), (400, "continue"), (600, "continue")]);
    chat.pair_entered(&model, A);
    assert_eq!(chat.entered_at(A, generation, 200), Some(100));
    assert_eq!(chat.entered_at(A, generation, 400), Some(300));
    assert_eq!(chat.entered_at(A, generation, 600), None, "typed at rest: its own");
    // Another session (the same generation, as a new session's reader has): A's entries go.
    chat.note_entered("again", A, generation, 700);
    chat.pair_entered(&prompts(&[(800, "again")]), B);
    assert_eq!(chat.entered_at(B, generation, 800), None);
    // Another generation of the same session (a rewritten transcript): they go too.
    chat.note_entered("again", A, generation, 700);
    let mut other = prompts(&[(800, "again")]);
    other.chat.generation = generation + 1;
    chat.pair_entered(&other, A);
    assert_eq!(chat.entered_at(A, generation + 1, 800), None);
    // Following another session forgets them all.
    chat.note_entered("later", A, generation, 900);
    chat.forget_entered();
    chat.pair_entered(&prompts(&[(1_000, "later")]), A);
    assert_eq!(chat.entered_at(A, generation, 1_000), None);
}

#[test]
fn pairing_looks_on_from_where_it_stopped_and_finds_a_prompt_recorded_later() {
    let mut chat = Chat::default();
    let mut model = prompts(&[(150, "other"), (180, "continue later")]);
    let generation = model.chat.generation;
    chat.note_entered("continue", A, generation, 100);
    chat.pair_entered(&model, A);
    assert_eq!(chat.entered_at(A, generation, 180), None, "other words");
    let kind = ItemKind::Prompt {
        text: "continue".into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    model.items.insert(ItemId { offset: 250, block: 0 }, Item { timestamp: None, kind });
    chat.pair_entered(&model, A);
    assert_eq!(chat.entered_at(A, generation, 250), Some(100));
}

#[test]
fn a_message_put_back_with_its_attachment_paths_goes_and_a_dropped_one_is_no_answer() {
    let mut chat = Chat::default();
    let generation = prompts(&[]).chat.generation;
    // A JSON tab's Stop gives the text back with the attached file in front, as a prompt has it.
    chat.note_entered("look at this", A, generation, 100);
    chat.drop_entered_texts(&["C:\\work\\notes.txt look at this".to_owned()]);
    chat.pair_entered(&prompts(&[(200, "look at this")]), A);
    assert_eq!(chat.entered_at(A, generation, 200), None, "gone");
    // Past 32 unpaired entries the oldest goes: until a later entry is paired, a prompt no entry
    // pairs with reads as entered where the dropped one was (queued, so no answer).
    let mut chat = Chat::default();
    for i in 0..33 {
        chat.note_entered(&format!("message {i}"), A, generation, 1_000 + i);
    }
    let model = prompts(&[(5_000, "message 0"), (5_100, "message 1"), (5_200, "typed at rest")]);
    chat.pair_entered(&model, A);
    assert_eq!(chat.entered_at(A, generation, 5_000), Some(1_000), "the dropped one's: queued");
    assert_eq!(chat.entered_at(A, generation, 5_100), Some(1_001), "paired");
    assert_eq!(chat.entered_at(A, generation, 5_200), None, "after a later entry's prompt: typed at rest");
}

#[test]
fn the_dropped_ones_window_ends_at_the_first_prompt_no_entry_took_when_none_is_ever_recorded() {
    let mut chat = Chat::default();
    let generation = prompts(&[]).chat.generation;
    // 33 entries none of which is ever recorded (given back in the terminal): nothing pairs.
    for i in 0..33 {
        chat.note_entered(&format!("message {i}"), A, generation, 1_000 + i);
    }
    let model = prompts(&[(5_000, "typed at rest"), (6_000, "typed later")]);
    chat.pair_entered(&model, A);
    // Claude Code releases in order: only the first prompt after it can be the dropped one's.
    assert_eq!(chat.entered_at(A, generation, 5_000), Some(1_000), "may be the dropped one's");
    assert_eq!(chat.entered_at(A, generation, 6_000), None, "the window is closed");
}

#[test]
fn a_message_with_a_picture_pairs_with_its_prompt_written_without_a_space() {
    // The owner's screenshot (2026-12-04): the message with a pasted picture showed as sent and
    // its bubble stayed queued; Claude Code had written "[Image #1]look at this".
    let mut chat = Chat::default();
    let generation = prompts(&[]).chat.generation;
    chat.note_entered("look at this", A, generation, 100);
    chat.pair_entered(&prompts(&[(200, "[Image #1]look at this")]), A);
    assert_eq!(chat.entered_at(A, generation, 200), Some(100));
    let model = prompts(&[(200, "[Image #1]look at this")]);
    chat.queued.push(Queued::new("look at this".into(), true, model.chat.generation, 150));
    assert!(chat.reconcile_queued(&model, false, Instant::now()));
    assert!(chat.queued.is_empty(), "its bubble goes");
}

/// Review a, 2026-12-07: a command over several lines held for a young call stays a held draft
/// once the call runs: it is never typed into the running turn.
#[test]
fn a_command_with_lines_held_for_a_young_call_stays_held_while_the_call_runs() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let pane = f.tab().pane.as_mut().unwrap();
    let call = pane.model.chat.prompt.map(|p| p + 5);
    pane.model.chat.pending = call;
    let since = f.now;
    f.chat().pending = call.map(|call| (call, since));
    f.pass(SECOND / 10);
    f.send("/skill-name notes\nmore notes");
    assert!(f.writes().is_empty() && f.chat().queue.is_some());
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "not pasted into the running turn");
    assert!(f.chat().queue.is_some());
}
