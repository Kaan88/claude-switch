//! Readiness from the screen: a tab gated like a real one (not the demo), fed the screens recorded
//! from Claude Code 2.1.332. The transcript only hints: it has no completion for a resumed
//! session, its last record reads as a running turn after an interruption, and it holds no
//! `AskUserQuestion` call while that question waits.
use super::*;
use crate::source::Source;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::view::chat::QUIET;
use crate::view::chat::question::screens::recorded::{
    ASK_OTHER, ASK_OTHER_FIRST, ASK_OTHER_LONG, ASK_OTHER_TYPED, ASK_SINGLE, FORM_FOUR_SCREEN, FORM_MULTI,
    FORM_MULTI_NEXT, FORM_MULTI_TYPE, FORM_MULTI_TYPED, FORM_OTHER, FORM_OTHER_FIRST, FORM_OTHER_TYPED,
};
use crate::view::chat::question::screens::recorded::{
    PLAIN_EMPTIED, PLAIN_IDLE, PLAIN_INTERRUPTED, PLAIN_NAMED, PLAIN_QUESTION, PLAIN_RESTORED, PLAIN_TRUST,
    PLAIN_TYPED, PLAIN_WORKING_TYPED, WORKING_TOOL, recorded,
};
use crate::view::chat::question::{self, Hit};
use std::ops::Not;

const SECOND: Duration = Duration::from_secs(1);

pub(in crate::view::chat) struct Live {
    pub(in crate::view::chat) app: AppState,
    tab: u64,
    /// The test's clock: past the real one, so that inputs noted with the real time have settled.
    pub(in crate::view::chat) now: Instant,
}

impl Live {
    pub(in crate::view::chat) fn new() -> Self {
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        // Tests supply the transcript in memory. Polling a missing predicted file yields no
        // update, even when the hidden tab's reader finishes before the gate checks an echo.
        let file = crate::testing::unique("cs-ready").join("ready.jsonl");
        let mut pane = app.new_session_pane(crate::view::model::Source::Predicted(file), std::env::temp_dir());
        pane.chat.scripted = true;
        pane.chat.enabled = true;
        pane.chat.identity_unverified = false;
        pane.model.chat.prompt = Some(10);
        pane.model.chat.latest = Some((20, ChatPhase::EndTurn));
        let tab = app
            .tabs
            .open(NewTab { label: "Live".into(), color: [0; 3], session: None, account: None }, Term::empty((100, 40)));
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        Self { app, tab, now: Instant::now() + SECOND }
    }

    pub(in crate::view::chat) fn tab(&mut self) -> &mut Tab {
        self.app.tabs.get_mut(self.tab).unwrap()
    }

    pub(in crate::view::chat) fn chat(&mut self) -> &mut Chat {
        &mut self.tab().pane.as_mut().unwrap().chat
    }

    /// The CLI drew this screen now.
    pub(in crate::view::chat) fn show(&mut self, fixture: &str) {
        let now = self.now;
        self.tab().term.screen = recorded(fixture);
        self.chat().output(now, true, false);
    }

    /// The CLI drew this screen now, read as the window reads output: only a change down to the
    /// input box is activity.
    pub(in crate::view::chat) fn draw(&mut self, fixture: &str) {
        let now = self.now;
        let screen = recorded(fixture);
        self.tab().term.screen = screen.clone();
        self.chat().output_on(now, true, false, &screen);
    }

    /// Time passes and the window's tick runs.
    pub(in crate::view::chat) fn pass(&mut self, time: Duration) -> (Gate, Option<Reason>) {
        self.now += time;
        let now = self.now;
        self.app.progress_chat_tabs(now, true);
        let tab = self.tab();
        let pane = tab.pane.as_ref().unwrap();
        pane.chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now)
    }

    /// A turn the transcript shows running: a newer prompt and an unfinished answer.
    pub(in crate::view::chat) fn turn(&mut self) {
        let pane = self.tab().pane.as_mut().unwrap();
        let at = pane.model.chat.prompt.unwrap_or(0) + 100;
        pane.model.chat.prompt = Some(at);
        pane.model.chat.latest = Some((at + 1, ChatPhase::Active));
        pane.chat.fresh = true;
    }

    pub(in crate::view::chat) fn send(&mut self, text: &str) {
        let now = self.now;
        self.chat().editor.set(text.into());
        AppState::chat_send(self.tab(), now, false);
    }

    pub(in crate::view::chat) fn writes(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.chat().writes)
    }
}

fn message(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{text}\x1b[201~").into_bytes(), b"\r".to_vec()]
}

#[test]
fn a_resumed_session_sends_once_its_idle_input_has_been_quiet() {
    let mut f = Live::new();
    // An old completion and no new prompt: the transcript proves nothing.
    assert!(!f.chat().fresh);
    f.show(PLAIN_IDLE);
    assert_eq!(f.pass(QUIET / 2), (Gate::Check, None), "the CLI may still be drawing");
    // A draft sent now is held, not refused, and goes out by itself.
    f.send("hello");
    assert!(f.chat().queue.is_some() && f.chat().error.is_none() && f.writes().is_empty());
    assert_eq!(f.pass(QUIET).0, Gate::Check, "its own keys are on their way");
    assert_eq!(f.writes(), message("hello"));
    assert!(f.chat().queue.is_none() && f.chat().editor.text.is_empty());
}

#[test]
fn a_named_sessions_idle_input_is_ready_and_a_message_goes_at_once() {
    // Claude Code writes a named session's name into the rule over its input (2.1.332). Read as
    // earlier text, it hid the input: every message was held and never went (owner, 2026-11-27).
    let screen = recorded(PLAIN_NAMED);
    assert_eq!(screen::prompt(&screen).as_deref(), Some(""));
    assert!(!screen::menu(&screen) && !screen::working(&screen));
    let mut f = Live::new();
    f.show(PLAIN_NAMED);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    f.send("hello");
    assert_eq!(f.writes(), message("hello"));
}

#[test]
fn with_ultracode_on_a_message_goes_as_written() {
    // Claude Code's own session switch covers every prompt: nothing is appended (owner,
    // 2026-12-02).
    let mut f = Live::new();
    f.show(PLAIN_NAMED);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    f.chat().cli_report.ultracode = Some(true);
    f.send("fix the tests");
    assert_eq!(f.writes(), message("fix the tests"));
}

#[test]
fn a_rewind_choice_matching_a_staged_echo_does_not_get_enter() {
    use crate::view::chat::question::screens::recorded::REWIND_ACTIONS_CODE_DOWN;
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(QUIET);
    let text = "2. Restore conversation";
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    f.show(REWIND_ACTIONS_CODE_DOWN);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty(), "no Enter on the highlighted restore action");
}

#[test]
fn a_clipped_permission_needs_no_pending_record_to_refuse_send_now() {
    use crate::view::chat::question::screens::recorded::PERM_FETCH_CLIPPED;
    let mut f = Live::new();
    f.show(PERM_FETCH_CLIPPED);
    f.pass(QUIET);
    f.chat().editor.set("y".into());
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    assert!(f.writes().is_empty(), "the terminal, not a late transcript record, owns the keys");
}

#[test]
fn a_cursor_on_the_empty_first_row_cannot_send_over_a_multiline_draft() {
    let mut f = Live::new();
    f.show(&format!("cursor 1 2\n{RULE}\n❯ \n  keep this\n{RULE}"));
    f.pass(QUIET);
    f.send("new draft");
    assert!(f.writes().is_empty());
}

#[test]
fn an_indented_rule_in_a_draft_is_text_not_the_bottom_of_the_box() {
    let screen = recorded(&format!("cursor 1 2\n{RULE}\n❯ \n  {RULE}\n  keep this\n{RULE}"));
    assert!(!clean_prompt(&screen));
}

#[test]
fn a_cut_off_call_needs_the_cursor_in_the_same_input_box() {
    let screen = recorded(&format!("cursor 5 8\n{RULE}\n❯ \n{RULE}\n\n Select a destination\n  ❯ project A"));
    assert!(!screen::at_input(&screen));
}

#[test]
fn a_paste_echo_can_contain_an_indented_prompt_mark() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    let text = "terminal example:\n❯ echo hi";
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    f.show(&format!("cursor 2 11\n{RULE}\n❯ terminal example:\n  ❯ echo hi\n{RULE}"));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn the_working_line_is_above_the_box_even_with_a_tall_paste() {
    let paste = "  line\n".repeat(8);
    let screen = recorded(&format!("cursor 10 6\n✻ Working… (3s)\n{RULE}\n❯ first\n{paste}{RULE}"));
    assert!(screen::working(&screen));
    let text = recorded(&format!("cursor 1 7\n{RULE}\n❯ first\n  esc to interrupt\n{RULE}"));
    assert!(!screen::working(&text), "words inside a draft are not a status hint");
}

#[test]
fn a_literal_prompt_mark_in_a_draft_does_not_count_agent_timers_as_activity() {
    let digest = |seconds| {
        screen::activity_digest(&recorded(&format!(
            "cursor 2 11\n{RULE}\n❯ example:\n  ❯ echo hi\n{RULE}\n  ● main\n  ◯ agent  {seconds}s"
        )))
    };
    assert_eq!(digest(5), digest(6));
}

#[test]
fn a_pasted_terminal_border_is_part_of_the_echo() {
    let text = "output:\n│ first │";
    let screen = recorded(&format!("cursor 2 11\n{RULE}\n❯ output:\n  │ first │\n{RULE}"));
    assert!(screen::shows_lines(&screen, text));
    assert!(!screen::shows_lines(&screen, "output:\nfirst"));
}

#[test]
fn a_changed_space_inside_a_paste_does_not_confirm_it() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    f.send("file name\nsecond");
    assert_eq!(f.writes(), paste("file name\nsecond"));
    f.show(&format!("cursor 2 8\n{RULE}\n❯ filename\n  second\n{RULE}"));
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty(), "the first row lost a space inside a word pair");
}

#[test]
fn shell_enter_requires_the_whole_command_with_its_spaces() {
    let screen = |body: &str| recorded(&format!("cursor 1 8\n{RULE}\n! {body}\n{RULE}"));
    assert!(!crate::view::chat::shell::shows(&screen("echo ab"), "!echo a b"));
    let extra = recorded(&format!("cursor 1 8\n{RULE}\n! echo a\n  && echo b\n{RULE}"));
    assert!(!crate::view::chat::shell::shows(&extra, "!echo a"));
    assert!(crate::view::chat::shell::shows(&screen("echo a b"), "!echo a b"));
}

#[test]
fn a_dim_queue_hint_with_its_optional_enter_hint_is_not_an_echo() {
    use crate::view::chat::question::screens::recorded::QUEUED_TWO;
    let hint = "Press up to edit queued messages, Enter to send them now";
    let fixture = QUEUED_TWO.replace(screen::QUEUED_HINT, hint);
    let mut f = Live::new();
    f.turn();
    f.show(&fixture);
    f.pass(QUIET);
    f.send(hint);
    assert_eq!(f.writes(), paste(hint));
    f.show(&fixture);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
    assert!(crate::view::chat::popups::next_prompt(&f.tab().term.screen).is_none());
}

#[test]
fn the_selected_queued_message_owns_enter() {
    use crate::view::chat::question::screens::recorded::QUEUED_TWO;
    let mut f = Live::new();
    f.turn();
    f.show(
        &QUEUED_TWO.replace(screen::QUEUED_HINT, "Press Enter to edit the selected message, or up again for history"),
    );
    f.pass(QUIET);
    f.send("next message");
    assert!(f.writes().is_empty());
}

#[test]
fn a_clipped_queue_selection_or_a_takeback_does_not_offer_an_empty_input() {
    let rule = "─".repeat(32);
    for hint in ["Press Enter to edit the selec…", "Taking your message back…"] {
        let fixture = format!("cursor 1 2\n@size 32 6\n{rule}\n❯ \x1b[2m{hint}\x1b[0m\n{rule}");
        let mut f = Live::new();
        f.show(&fixture);
        f.pass(QUIET);
        f.send("next message");
        assert!(f.writes().is_empty(), "{hint}");
        assert_eq!(f.chat().editor.text, "next message");
        let typed = recorded(&fixture.replace("\x1b[2m", ""));
        assert!(!screen::menu(&typed));
        assert_eq!(screen::prompt(&typed).as_deref(), Some(hint));
    }
}

#[test]
fn a_paste_into_main_gets_no_enter_on_an_agents_matching_echo() {
    use crate::view::chat::question::screens::recorded::AGENT_MESSAGE_TYPED;
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(QUIET);
    let text = "Reply with the word kilo when you are done.";
    f.send(text);
    assert_eq!(f.writes(), paste(text));
    f.show(AGENT_MESSAGE_TYPED);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
}

#[test]
fn a_card_does_not_answer_a_question_painted_in_the_alternate_buffer() {
    use crate::view::chat::question::screens::recorded::PREVIEW_ASKED;
    let mut f = Live::new();
    f.show(&PREVIEW_ASKED.replace("@modes paste", "@modes alt paste"));
    assert!(f.tab().term.screen.modes().alt_screen);
    f.pass(QUIET);
    let now = f.now;
    question::press(f.tab(), now, Hit::Option(0));
    assert!(f.writes().is_empty());
}

#[test]
fn a_new_folders_trust_dialog_is_answered_from_its_card() {
    let mut f = Live::new();
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.chat.prompt = None;
        pane.model.chat.latest = None;
        pane.chat.awaiting_transcript = true;
    }
    f.show(PLAIN_TRUST);
    assert_eq!(f.pass(SECOND), (Gate::Check, Some(Reason::Menu)));
    let shown = f.chat().question.menu.clone().expect("a card");
    assert!(format!("{shown:?}").contains(r#"choices: ["No, exit", "Yes, I trust this folder"]"#), "{shown:?}");
    assert_eq!(f.chat().drawer, Drawer::Closed, "no terminal needed");
    // "Yes": the highlight moves down first; Enter only once the screen shows it there.
    let now = f.now;
    assert!(question::press(f.tab(), now, Hit::Option(1)));
    assert_eq!(f.writes(), [b"\x1b[B".to_vec()]);
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "the screen still shows No highlighted");
    let moved: Vec<String> = PLAIN_TRUST
        .lines()
        .map(|line| match line {
            l if l.contains("exit") => "   No, exit".to_owned(),
            l if l.contains("Yes, I trust") => " \u{276f} Yes, I trust this folder".to_owned(),
            l => l.to_owned(),
        })
        .collect();
    let moved = moved.join("\n");
    assert_ne!(moved, PLAIN_TRUST);
    f.show(&moved);
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn only_a_rule_with_a_name_between_spaces_is_the_named_rule() {
    assert!(screen::named_rule("──────────────── Fix the flaky tile cache test ─"));
    assert!(screen::named_rule("  ━━━━━━━━ notes ━━  "));
    for other in [
        "────────────────────────",
        "──────── Fix the flaky tile cache test",
        "Fix the flaky tile cache test ─",
        "── a ─",
        "────────Fix─",
        "────────  ─",
    ] {
        assert!(!screen::named_rule(other), "{other}");
    }
}

#[test]
fn a_message_just_sent_is_not_followed_by_another_into_the_same_screen() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    f.send("first");
    assert_eq!(f.writes(), message("first"));
    // The screen has not shown the message yet: it still reads idle and quiet.
    assert_eq!(f.pass(SECOND).0, Gate::Check);
    f.send("second");
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
    // The turn shows, runs and ends: only then does the second one go.
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    assert!(f.writes().is_empty());
    f.show(PLAIN_IDLE);
    assert_eq!(f.pass(QUIET / 2).0, Gate::Running, "not quiet yet, and the transcript still shows the turn");
    assert!(f.writes().is_empty());
    f.pass(QUIET);
    assert_eq!(f.writes(), message("second"));
}

#[test]
fn an_interrupted_turn_leaves_chat_ready_not_running() {
    let mut f = Live::new();
    // The transcript's last record after Esc is "[Request interrupted by user…]": a prompt with
    // no answer, which reads as a turn still running.
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    f.show(PLAIN_INTERRUPTED);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    f.send("go on");
    assert_eq!(f.writes(), message("go on"));
}

#[test]
fn a_bell_asks_for_nothing_once_the_input_is_idle() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    let now = f.now;
    f.chat().output(now, true, true);
    assert_eq!(f.pass(SECOND), (Gate::Running, None), "under the working line a bell asks for nothing");
    f.show(PLAIN_IDLE);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    assert!(!f.chat().bell && f.chat().drawer == Drawer::Closed);
    // It does not come back with the next turn.
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
}

#[test]
fn text_on_the_cli_input_is_never_an_idle_prompt_and_a_draft_waits_until_it_is_gone() {
    let mut f = Live::new();
    f.show(PLAIN_TYPED);
    assert_eq!(f.pass(SECOND), (Gate::Check, None));
    f.send("mine");
    // Held, never typed behind someone's text (it would be appended to it) and never clearing it.
    assert!(f.chat().queue.is_some() && f.chat().error.is_none());
    assert_eq!(f.pass(SECOND).0, Gate::Check);
    assert!(f.writes().is_empty(), "the typed text is left alone");
    // The text went without keys from this app (Claude Code redrew its input): the draft goes by
    // itself. Typing in the terminal would instead cancel the queue and keep the draft.
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    assert_eq!(f.writes(), message("mine"));
    assert!(f.chat().queue.is_none());
}

#[test]
fn a_picture_recheck_holds_for_a_redraw_or_typed_text_and_reuses_the_prepared_block() {
    for (intent, screen, expected) in [
        (Intent::Draft, PLAIN_IDLE, CHECK),
        (Intent::Draft, PLAIN_TYPED, INPUT_HAS_TEXT),
        (Intent::Now, PLAIN_TYPED, NOT_EMPTY),
    ] {
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        assert_eq!(f.pass(QUIET), (Gate::Ready, None));
        f.chat().editor.set("caption".into());
        f.chat().chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
        let (ready, task) = clipboard::worker::Task::controlled();
        // If the queued send starts decoding again instead of reusing its result, it won't
        // send Alt+V on the tick that releases the queue.
        let (_unused, extra) = clipboard::worker::Task::controlled();
        f.chat().handoff_tasks.extend([task, extra]);
        let now = f.now;
        AppState::send_with_intent(f.tab(), now, intent, false, None);
        assert!(f.chat().image_wait.is_some() && f.writes().is_empty());

        f.show(screen);
        assert_eq!(blocked(f.tab(), now, intent), Some(expected));
        assert!(ready.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
        assert!(AppState::advance_submission(f.tab(), now, true));
        let chat = f.chat();
        let queue = chat.queue.as_ref().unwrap();
        assert!(queue.prepared.is_some());
        assert_eq!(queue.sends_now(), intent == Intent::Now);
        assert!(chat.image_wait.is_none() && chat.error.is_none() && chat.writes.is_empty());
        assert_eq!(chat.editor.text, "caption");
        assert_eq!(chat.chips.len(), 1);
        assert!(!AppState::advance_submission(f.tab(), now, true));

        f.show(PLAIN_IDLE);
        f.pass(QUIET);
        assert_eq!(f.writes(), [b"\x1bv"]);
        assert!(f.chat().queue.is_none());
        assert_eq!(f.chat().handoff_tasks.len(), 1);
    }
}

#[test]
fn a_picture_recheck_still_refuses_when_bracketed_paste_is_disabled() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    let (ready, task) = clipboard::worker::Task::controlled();
    f.chat().handoff_tasks.push_back(task);
    f.chat().chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
    f.send("caption");
    assert!(f.chat().image_wait.is_some());

    let now = f.now;
    f.tab().term.feed(b"\x1b[?2004l");
    assert!(ready.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
    assert!(AppState::advance_submission(f.tab(), now, true));
    let chat = f.chat();
    assert_eq!(chat.error, Some(NO_PASTE));
    assert!(chat.queue.is_none() && chat.image_wait.is_none() && chat.writes.is_empty());
    assert_eq!(chat.chips.len(), 1);
}

#[test]
fn a_busy_clipboard_permit_holds_picture_sends_with_or_without_a_prepared_block() {
    for prepared in [false, true] {
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        f.pass(QUIET);
        f.chat().chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
        f.chat().picture_lease_busy = !prepared;
        if prepared {
            let (ready, task) = clipboard::worker::Task::controlled();
            f.chat().handoff_tasks.push_back(task);
            f.send("caption");
            f.show(PLAIN_IDLE);
            assert!(ready.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
            let now = f.now;
            assert!(AppState::advance_submission(f.tab(), now, true));
            f.chat().picture_lease_busy = true;
        } else {
            f.send("caption");
        }

        let (_unused, extra) = clipboard::worker::Task::controlled();
        if prepared {
            f.chat().handoff_tasks.push_back(extra);
        }
        for _ in 0..2 {
            f.pass(QUIET);
            let chat = f.chat();
            assert_eq!(chat.queue.as_ref().unwrap().prepared.is_some(), prepared);
            assert!(chat.image_wait.is_none() && chat.error.is_none() && chat.writes.is_empty());
            assert_eq!(chat.editor.text, "caption");
        }

        f.chat().picture_lease_busy = false;
        f.pass(QUIET);
        assert_eq!(f.writes(), [b"\x1bv"]);
        assert!(f.chat().queue.is_none());
        assert_eq!(f.chat().handoff_tasks.len(), usize::from(prepared));
    }
}

#[test]
fn a_requeued_picture_override_uses_the_override_gate_not_the_draft_gate() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    f.chat().editor.set("caption".into());
    f.chat().chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
    let (ready, task) = clipboard::worker::Task::controlled();
    f.chat().handoff_tasks.push_back(task);
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    assert!(f.chat().image_wait.is_some() && f.writes().is_empty());

    f.tab().term = Term::empty((100, 40));
    f.tab().term.feed(b"\x1b[?2004h");
    assert_eq!(blocked(f.tab(), now, Intent::Override), Some(NO_INPUT_LINE));
    assert!(!clean_prompt(&f.tab().term.screen));
    assert!(ready.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
    assert!(AppState::advance_submission(f.tab(), now, true));
    // No input line: the force is dropped, and it waits as a held draft (review 12, 2026-12-07).
    assert_eq!(f.chat().queue.as_ref().unwrap().intent, Intent::Draft);
    assert!(f.writes().is_empty());

    f.show(PLAIN_IDLE);
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(CHECK));
    AppState::advance_submission(f.tab(), now, true);
    assert!(f.writes().is_empty(), "not before the quiet wait");
    f.pass(QUIET);
    assert_eq!(f.writes(), [b"\x1bv"]);
    assert!(f.chat().queue.is_none());
}

/// What `PLAIN_WORKING_TYPED` shows on the input while a turn runs.
pub(in crate::view::chat) const TYPED_WHILE_BUSY: &str = "hello while busy";

fn paste(text: &str) -> Vec<Vec<u8>> {
    vec![format!("\x1b[200~{text}\x1b[201~").into_bytes()]
}

#[test]
fn a_send_while_a_turn_runs_goes_into_the_empty_input_and_enter_waits_for_its_echo() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    // As Send now: pasted into Claude Code's empty input, which hands it to the running turn.
    f.send(TYPED_WHILE_BUSY);
    assert_eq!(f.writes(), paste(TYPED_WHILE_BUSY), "no Enter before the input shows the text");
    assert!(f.chat().locked());
    // Nothing new on the screen: still no Enter.
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
    // The input shows it: Enter, and the box is free for the next message.
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    let chat = f.chat();
    assert!(chat.queue.is_none() && chat.editor.text.is_empty() && !chat.locked() && chat.error.is_none());
}

#[test]
fn the_queue_hint_is_not_an_echo_even_for_a_draft_with_the_same_words() {
    use crate::view::chat::question::screens::recorded::QUEUED_TWO;
    let mut f = Live::new();
    f.turn();
    f.show(QUEUED_TWO);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    f.send(screen::QUEUED_HINT);
    assert_eq!(f.writes(), paste(screen::QUEUED_HINT));
    f.show(QUEUED_TWO);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty(), "no Enter into the placeholder");
    f.show(&QUEUED_TWO.replace("\x1b[0;2mPress", "\x1b[0mPress"));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "Enter only on the non-dim echo");
}

#[test]
fn the_queue_hint_leaves_stop_available_but_not_commands() {
    use crate::view::chat::question::screens::recorded::QUEUED_TWO;
    let mut f = Live::new();
    f.turn();
    f.show(QUEUED_TWO);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert!(f.writes().is_empty(), "an empty but busy input does not take a command");
    AppState::chat_stop(f.tab(), now);
    assert_eq!(f.writes(), [b"\x1b".to_vec()], "Stop interrupts without typing or clearing the hint");
}

#[test]
fn enter_never_goes_into_a_permission_prompt_drawn_after_the_paste() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.send(TYPED_WHILE_BUSY);
    assert_eq!(f.writes(), paste(TYPED_WHILE_BUSY));
    // A permission prompt is drawn before the text shows: its default is Yes, Enter must not go.
    f.show(crate::view::chat::question::screens::recorded::PERM_BASH);
    for _ in 0..8 {
        f.pass(SECOND);
    }
    assert!(f.writes().iter().all(|w| w.as_slice() != b"\r"), "no Enter into the prompt");
    assert!(f.chat().error.is_some(), "it says the message was not submitted");
}

#[test]
fn a_plain_send_during_a_turn_writes_nothing_while_something_else_is_up() {
    use crate::view::chat::question::screens::recorded::{MENU_MODEL, PERM_BASH};
    type Up = fn(&mut Live);
    let cases: [(&str, Up); 4] = [
        ("a permission question", |f| f.show(PERM_BASH)),
        ("a menu", |f| f.show(MENU_MODEL)),
        ("a pending tool", |f| {
            f.show(WORKING_TOOL);
            f.tab().pane.as_mut().unwrap().model.chat.pending = Some(25);
        }),
        ("the alternate screen", |f| {
            f.show(WORKING_TOOL);
            f.tab().term.feed(b"\x1b[?1049h");
        }),
    ];
    for (what, up) in cases {
        let mut f = Live::new();
        f.turn();
        up(&mut f);
        f.pass(SECOND);
        f.send(TYPED_WHILE_BUSY);
        for _ in 0..3 {
            f.pass(SECOND);
        }
        assert!(f.writes().is_empty(), "{what}");
        assert_eq!(f.chat().editor.text, TYPED_WHILE_BUSY, "{what}: the draft is kept");
    }
}

#[test]
fn a_call_the_turn_records_during_the_echo_wait_does_not_stop_the_message() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.send(TYPED_WHILE_BUSY);
    assert_eq!(f.writes(), paste(TYPED_WHILE_BUSY));
    // The running turn records a call meanwhile: still its turn, and the message still goes.
    f.tab().pane.as_mut().unwrap().model.chat.pending = Some(990);
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().error.is_none() && f.chat().staging.recovery.is_none());
    // It went into the turn: the turn stays the transcript's (Stop is still offered).
    assert!(f.chat().fresh);
}

#[test]
fn a_long_line_into_a_running_turn_is_entered_once_claude_code_shows_its_paste_marker() {
    use crate::view::chat::question::screens::recorded::PLAIN_PASTED_MARKER;
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let long = "word ".repeat(300).trim_end().to_owned();
    f.send(&long);
    assert_eq!(f.writes(), paste(&long));
    // Claude Code shows a long paste as its marker, not as the text.
    f.show(PLAIN_PASTED_MARKER);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().error.is_none());
}

#[test]
fn send_now_released_after_the_turn_ended_is_an_ordinary_send() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    assert_eq!(f.writes(), message(RESTORED));
    f.turn();
    // Held behind the turn (the input holds text), then Send now.
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND);
    f.send(TYPED_WHILE_BUSY);
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    assert!(f.chat().queue.as_ref().is_some_and(Queue::sends_now));
    // The turn ends before the input reads empty: the draft goes into an idle input, which is no
    // running turn. Enter at once, as any send, and it starts a turn of its own: the one before
    // is done with (nothing of it to take back) and the old completion is not taken for its.
    let pane = f.tab().pane.as_mut().unwrap();
    let at = pane.model.chat.latest.unwrap().0 + 10;
    pane.model.chat.latest = Some((at, ChatPhase::EndTurn));
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.pass(SECOND);
    assert_eq!(f.writes(), message(TYPED_WHILE_BUSY));
    let chat = f.chat();
    assert_eq!(chat.staging.sent.len(), 1);
    assert!(!chat.fresh, "the old end_turn is not read as this message's");
}

#[test]
fn send_now_into_an_input_that_does_not_read_empty_goes_once_it_does() {
    let mut f = Live::new();
    f.turn();
    // The CLI's input holds text while the turn runs: Send holds the draft behind the turn.
    f.show(PLAIN_WORKING_TYPED);
    assert_eq!(f.pass(SECOND).0, Gate::Running);
    f.send(TYPED_WHILE_BUSY);
    assert!(f.chat().queue.is_some() && f.writes().is_empty(), "queued behind the turn");
    // Send now while it still holds text: no refusal, the request is kept.
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    assert!(f.chat().error.is_none() && f.chat().queue.as_ref().is_some_and(Queue::sends_now));
    assert_eq!(
        f.chat().notice(&Default::default()),
        Some("Goes into the turn as soon as Claude Code's input takes it.")
    );
    assert!(f.writes().is_empty());
    // The input reads empty again while the turn still runs: the draft goes into it, and Enter
    // once the input shows it.
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND).0, Gate::Running);
    assert_eq!(f.writes(), paste(TYPED_WHILE_BUSY));
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().queue.is_none() && f.chat().editor.text.is_empty());
}

#[test]
fn a_question_the_transcript_does_not_hold_yet_shows_as_a_card_and_as_waiting() {
    let mut f = Live::new();
    // The turn runs, with no pending call on record (Claude Code writes the question's call
    // only once it is answered).
    f.turn();
    f.show(PLAIN_QUESTION);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    let chat = f.chat();
    assert!(chat.question.menu.is_some() && chat.drawer == Drawer::Closed);
    assert_eq!(chat.menu_waiting(), Some("Waiting for your answer"));
    // A send says to answer first; nothing is typed into the question.
    f.send("later");
    assert!(f.writes().is_empty() && f.chat().queue.is_none());
    assert_eq!(f.chat().error, Some(Reason::Question.label()));
    // A click on the second choice moves the highlight there first.
    let now = f.now;
    assert!(question::press(f.tab(), now, Hit::Option(1)));
    let down =
        mdshared_term::input::encode_key(mdshared_term::Key::Down, mdshared_term::Mods::NONE, &Default::default());
    assert_eq!(f.writes(), [down]);
}

#[test]
fn a_silent_turn_with_nothing_chat_can_read_opens_the_terminal() {
    let mut f = Live::new();
    f.turn();
    let now = f.now;
    let tab = f.tab();
    tab.term.screen = mdshared_term::Screen::new(100, 40, 0);
    tab.term.screen.feed(b"\x1b[?2004hOverwrite the file? [y/N] ");
    f.chat().output(now, true, false);
    // A short silence is only a slow turn.
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    assert_eq!(f.pass(SECOND * 4), (Gate::Check, Some(Reason::Tool)));
    // The terminal shows as a card in the conversation (`terminal_card`); the drawer opens on its click.
    assert_eq!(
        super::super::terminal_card::cause(f.chat()),
        Some(super::super::terminal_card::Cause::Reason(Reason::Tool))
    );
    // Under the working line the same silence is a slow tool.
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND * 6), (Gate::Running, None));
}

/// What `PLAIN_RESTORED` was recorded with: sent, then interrupted before any answer.
const RESTORED: &str = "Count from 1 to 50 slowly, one number per line. No tools.";

#[test]
fn tab_activity_stops_on_restored_input_even_without_a_new_transcript_record() {
    let mut f = Live::new();
    f.turn();
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND);
    f.tab().attention.working = true;
    let now = f.now;
    f.tab().settle_activity(now);
    assert!(f.tab().working(false));
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    let now = f.now;
    f.tab().settle_activity(now);
    assert!(!f.tab().working(false));
    assert!(!f.tab().working(true));
    // A stale busy title still protects the send gate, but not the activity mark.
    f.tab().program_title = "Claude Code — Working".into();
    assert_eq!(f.pass(SECOND).0, Gate::Running);
    assert!(!f.tab().working(true));
    // A late transcript sample must not restart the terminal spinner.
    f.chat().enabled = false;
    f.tab().attention.working = true;
    f.tab().settle_activity(now);
    assert!(!f.tab().working(true));
}

#[test]
fn tab_activity_polls_verified_idle_terminals_even_with_notifications_off() {
    use claude_switch_core::config::Attention;
    let mut f = Live::new();
    let tab = f.tab();
    tab.term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    assert!(tab.watch_file(Attention::Off, false).is_none());
    let path = std::path::PathBuf::from("verified.jsonl");
    tab.pane.as_mut().unwrap().verified_path = Some(path.clone());
    assert!(!tab.attention.working, "poll the idle terminal to discover the next turn");
    assert_eq!(tab.watch_file(Attention::Off, false), Some(path.as_path()));
    tab.term.program = None;
    assert!(tab.watch_file(Attention::Off, false).is_none());
}

#[test]
fn a_message_the_cli_puts_back_after_an_early_stop_returns_to_the_message_box() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    assert_eq!(f.writes(), message(RESTORED));
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    // Esc before any answer: Claude Code drops the turn and puts the prompt back on its input.
    // The transcript's last record is still that prompt.
    f.show(PLAIN_RESTORED);
    assert_eq!(f.pass(SECOND).0, Gate::Check, "no turn runs, whatever the transcript says");
    assert!(f.chat().staging.takeback.is_some() && f.writes().is_empty());
    // One Ctrl+U, and no second one before the screen shows the first.
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\x15".to_vec()]);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
    f.show(PLAIN_EMPTIED);
    assert_eq!(f.pass(SECOND), (Gate::Ready, None));
    let chat = f.chat();
    assert_eq!(chat.editor.text, RESTORED);
    assert_eq!(chat.error, Some(TAKEN_BACK));
    assert!(chat.staging.takeback.is_none() && chat.staging.sent.is_empty() && !chat.locked());
    assert!(f.writes().is_empty());
}

#[test]
fn the_first_message_is_taken_back_after_a_stop_even_when_others_went_in_during_its_turn() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    assert_eq!(f.writes(), message(RESTORED));
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    // A second message goes in while the turn runs.
    f.send(TYPED_WHILE_BUSY);
    f.show(PLAIN_WORKING_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), message(TYPED_WHILE_BUSY));
    assert_eq!(f.chat().staging.sent.len(), 2);
    // Stop before any answer: Claude Code puts the first prompt back (it sends the waiting ones
    // as the next turn: recorded from 2.1.332). It is still taken back.
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    assert!(f.chat().staging.takeback.is_some());
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\x15".to_vec()]);
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND);
    let chat = f.chat();
    assert_eq!((chat.editor.text.as_str(), chat.error), (RESTORED, Some(TAKEN_BACK)));
    assert!(chat.staging.sent.is_empty());
}

#[test]
fn text_left_on_the_input_after_a_stop_that_chat_did_not_send_is_said_not_held_silently() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    f.writes();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    f.writes();
    // After the stop the input holds something else: nothing is cleared, and it is said.
    f.show(PLAIN_TYPED);
    for _ in 0..3 {
        f.pass(SECOND);
    }
    assert!(f.writes().is_empty(), "nothing is cleared");
    assert_eq!(f.chat().error, Some(TAKEBACK_OTHER));
    assert!(f.chat().staging.sent.is_empty() && f.chat().staging.takeback.is_none());
    // Without a stop, the same screen is no business of the take-back.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    f.writes();
    f.show(PLAIN_TYPED);
    for _ in 0..3 {
        f.pass(SECOND);
    }
    assert!(f.writes().is_empty() && f.chat().error.is_none());
}

#[test]
fn a_put_back_message_stays_on_the_cli_input_while_the_message_box_holds_a_draft() {
    // A second message held behind the first, then Stop before Claude answers.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    assert_eq!(f.writes(), message(RESTORED));
    f.turn();
    // Held, as the CLI's input does not read empty while it is sent (into an empty input it
    // would go into the running turn at once).
    f.show(PLAIN_WORKING_TYPED);
    assert_eq!(f.pass(SECOND).0, Gate::Running);
    f.send("and then this");
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
    f.show(WORKING_TOOL);
    assert_eq!(f.pass(SECOND), (Gate::Running, None));
    assert!(f.chat().queue.is_some() && f.writes().is_empty());
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(PLAIN_RESTORED);
    for _ in 0..4 {
        f.pass(SECOND);
    }
    // No Ctrl+U: the first message is still on the CLI input, the second still in the box and
    // not sent into it.
    assert!(f.writes().is_empty());
    let chat = f.chat();
    assert!(chat.staging.takeback.is_none() && chat.staging.sent.is_empty());
    assert_eq!(chat.editor.text, "and then this");
    assert_eq!(chat.error, Some(TAKEBACK_HELD));
    // The same when the user has only started typing.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    f.writes();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.chat().editor.set("half a sen".into());
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(f.writes().is_empty());
    let chat = f.chat();
    assert!(chat.staging.takeback.is_none() && chat.staging.sent.is_empty());
    assert_eq!(chat.editor.text, "half a sen");
    assert_eq!(chat.error, Some(TAKEBACK_HELD));
}

/// The live input holding `text` as Claude Code draws it, the cursor behind it.
fn holding(text: &str) -> String {
    format!("cursor 1 {}\n{RULE}\n❯ {text}\n{RULE}", 2 + mdshared_term::str_width(text))
}

/// `first`, then `second` into its running turn (whose echo is `second_drawn`), then Stop before any
/// answer: Claude Code puts the first back on its input and draws it as `drawn`.
fn put_back(first: &str, second: &str, second_drawn: &str, drawn: &str) -> Live {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(first);
    assert_eq!(f.writes(), message(first));
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.send(second);
    assert_eq!(f.writes(), paste(second), "no Enter before the input shows it");
    f.show(&holding(second_drawn));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "{second_drawn} is the echo of {second}");
    assert_eq!(f.chat().staging.sent.len(), 2);
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let now = f.now;
    AppState::chat_stop(f.tab(), now);
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    f.show(&holding(drawn));
    f.pass(SECOND);
    f
}

#[test]
fn a_put_back_message_that_two_sent_ones_look_like_is_left_on_the_input() {
    // Claude Code 2.1.355 draws only the first part of a joined emoji: which of the two it is
    // cannot be read from the screen. Nor when one of them is that first part alone: that it reads
    // exactly as drawn proves nothing.
    let (coder, chemist) = ("Review \u{1f469}\u{200d}\u{1f4bb} now", "Review \u{1f469}\u{200d}\u{1f52c} now");
    let drawn = "Review \u{1f469} now";
    for (first, second) in [(coder, chemist), (chemist, coder), (coder, drawn), (drawn, coder)] {
        let mut f = put_back(first, second, drawn, drawn);
        for _ in 0..3 {
            f.pass(SECOND);
        }
        assert!(f.writes().is_empty(), "nothing is cleared: {first}, {second}");
        let chat = f.chat();
        assert_eq!((chat.editor.text.as_str(), chat.error), ("", Some(TAKEBACK_ALIKE)));
        assert!(chat.staging.takeback.is_none() && chat.staging.sent.is_empty() && !chat.locked());
    }
}

#[test]
fn a_put_back_message_is_told_from_one_that_differs_by_a_blank() {
    // The same text sent twice is one message as well as the other.
    let pairs = [("\u{2713} done", "\u{2713}done"), ("\u{2713}done", "\u{2713} done"), ("go on", "go on")];
    for (first, second) in pairs {
        let mut f = put_back(first, second, second, first);
        assert!(f.chat().staging.takeback.is_some(), "{first}");
        f.pass(SECOND / 10);
        assert_eq!(f.writes(), [b"\x15".to_vec()]);
        f.show(PLAIN_EMPTIED);
        f.pass(SECOND);
        let chat = f.chat();
        assert_eq!((chat.editor.text.as_str(), chat.error), (first, Some(TAKEN_BACK)));
    }
}

/// The whole way of a message Claude Code draws otherwise than it was typed: the paste, no Enter
/// for another text, Enter for its own.
#[test]
fn enter_follows_the_echo_of_a_message_as_claude_code_draws_it() {
    for (typed, drawn, other) in [
        ("cafe\u{301} is open", "caf\u{e9} is open", "cafe is open"),
        ("good work \u{1f44d}\u{1f3fd} thanks", "good work \u{1f44d} thanks", "good work \u{1f44e} thanks"),
        ("Review \u{1f469}\u{200d}\u{1f4bb} now", "Review \u{1f469} now", "Review \u{1f468} now"),
        ("\u{261d}\u{1f3fd} first", "\u{261d}  first", "\u{261d}  second"),
        ("\u{a9}\u{fe0f} 2026", "\u{a9}\u{fe0f} 2026", "\u{ae}\u{fe0f} 2026"),
        ("\u{2713} done", "\u{2713} done", "\u{2713}done"),
    ] {
        let mut f = Live::new();
        f.turn();
        f.show(WORKING_TOOL);
        f.pass(SECOND);
        f.send(typed);
        assert_eq!(f.writes(), paste(typed));
        f.show(&holding(other));
        f.pass(SECOND / 10);
        assert!(f.writes().is_empty(), "{other} is not {typed}");
        f.show(&holding(drawn));
        f.pass(SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()], "{drawn} is {typed}");
    }
}

/// A take-back up to its first Ctrl+U, which the screen has not answered yet.
fn one_ctrl_u() -> Live {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    f.writes();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\x15".to_vec()]);
    f
}

#[test]
fn while_output_keeps_coming_an_empty_input_counts_once_two_newer_screens_read_empty() {
    let mut f = one_ctrl_u();
    // The CLI draws the emptied input, and keeps drawing: no quiet.
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    assert!(f.chat().staging.takeback.is_some(), "one reading may be a redraw caught half way");
    // The same screen, with nothing drawn since, is not a second reading.
    f.pass(SECOND / 10);
    assert!(f.chat().staging.takeback.is_some());
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    let chat = f.chat();
    assert!(chat.staging.takeback.is_none() && chat.staging.sent.is_empty() && !chat.locked());
    assert_eq!(chat.editor.text, RESTORED);
    assert_eq!(chat.error, Some(TAKEN_BACK));
    assert!(f.writes().is_empty());
}

#[test]
fn an_empty_reading_between_two_that_still_show_the_message_does_not_end_the_take_back() {
    let mut f = one_ctrl_u();
    // A turn starts by itself and redraws: the input reads empty half way through the redraw,
    // then shows the message again.
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    f.show(PLAIN_RESTORED);
    f.pass(SECOND / 10);
    assert!(f.chat().staging.takeback.is_some() && f.chat().editor.text.is_empty());
    // Newer output, so the next Ctrl+U goes; a single empty reading after it counts for nothing
    // yet, as the one before it was not empty.
    assert_eq!(f.writes(), [b"\x15".to_vec()]);
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    assert!(f.chat().staging.takeback.is_some());
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    assert_eq!(f.chat().editor.text, RESTORED);
    assert_eq!(f.chat().error, Some(TAKEN_BACK));
}

#[test]
fn a_working_line_over_an_empty_input_is_one_reading_not_the_end() {
    let mut f = one_ctrl_u();
    // A turn starts by itself: its working line over the input, which reads empty.
    assert!(clean_prompt(&recorded(WORKING_TOOL)), "the fixture's input reads empty");
    f.show(WORKING_TOOL);
    f.pass(SECOND / 10);
    assert!(f.chat().staging.takeback.is_some() && f.chat().editor.text.is_empty());
    f.show(WORKING_TOOL);
    f.pass(SECOND / 10);
    assert_eq!(f.chat().editor.text, RESTORED);
    assert_eq!(f.chat().error, Some(TAKEN_BACK));
}

#[test]
fn an_empty_input_never_confirmed_gives_the_message_back_at_the_deadline_with_a_warning() {
    let mut f = one_ctrl_u();
    f.show(PLAIN_EMPTIED);
    f.pass(SECOND / 10);
    // Nothing newer is drawn, and the screen is never quiet: the clock keeps output recent.
    let mut ticks = 0;
    while f.chat().staging.takeback.is_some() {
        let now = f.now;
        // Output just now (no quiet), but no newer screen.
        f.chat().last_output = Some(now);
        f.pass(SECOND / 10);
        let now = f.now;
        assert!(stage_deadline(f.chat(), now).is_none_or(|due| due > now), "a past deadline re-armed");
        ticks += 1;
        assert!(ticks <= 25, "the take-back has no deadline");
    }
    let chat = f.chat();
    assert_eq!(chat.editor.text, RESTORED, "not cleared and dropped: no Enter went, so it was not sent");
    assert_eq!(chat.error, Some(TAKEBACK_UNSURE));
    assert!(chat.staging.sent.is_empty() && !chat.locked() && f.writes().is_empty());
}

#[test]
fn text_the_user_typed_in_the_terminal_is_never_cleared() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send(RESTORED);
    f.writes();
    // The same words, but the terminal got input of its own in between.
    let pane = f.tab().pane.as_mut().unwrap();
    pane.note_terminal_input();
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(f.chat().staging.takeback.is_none() && f.writes().is_empty());
    // Nor is other text after a send.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.send("something else");
    f.writes();
    f.show(PLAIN_RESTORED);
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(f.chat().staging.takeback.is_none() && f.writes().is_empty());
}

#[test]
fn a_slash_command_waits_a_moment_for_the_prompt_to_go_quiet() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    let now = f.now;
    // Right after the CLI drew its prompt: held, not refused.
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert!(f.chat().staging.command.is_some() && f.chat().error.is_none() && f.writes().is_empty());
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"/context".to_vec()]);
    assert!(f.chat().staging.command.is_none());
    // A prompt that holds text does not pass: the command is refused once the wait is over.
    let mut f = Live::new();
    f.show(PLAIN_TYPED);
    f.pass(SECOND);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    f.pass(SECOND);
    assert!(f.chat().staging.command.is_some());
    f.pass(COMMAND_WAIT);
    assert_eq!(f.chat().error, Some(NO_QUIET_PROMPT));
    assert!(f.chat().staging.command.is_none() && f.writes().is_empty());
}

pub(in crate::view::chat) fn downs(n: usize) -> Vec<u8> {
    mdshared_term::input::encode_key(mdshared_term::Key::Down, mdshared_term::Mods::NONE, &Default::default()).repeat(n)
}

impl Live {
    /// The user types into the card's field and presses Enter there.
    fn answer(&mut self, text: &str) {
        let now = self.now;
        self.chat().question.field.insert(text);
        assert!(question::press(self.tab(), now, Hit::Answer));
    }
}

#[test]
fn a_typed_answer_goes_on_the_type_something_row_and_enter_only_once_it_reads_exactly() {
    let mut f = Live::new();
    f.turn();
    f.show(ASK_OTHER_FIRST);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    // The highlight first: three rows down, and no text before the screen shows it there.
    f.answer("my own answer");
    assert_eq!(f.writes(), [downs(3)]);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
    f.show(ASK_OTHER);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"my own answer".to_vec()]);
    // Other text on the row (here: more than was typed) is not the answer: no Enter.
    f.show(ASK_OTHER_LONG);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty() && f.chat().question.probe().0);
    f.show(ASK_OTHER_TYPED);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn a_long_typed_answer_is_read_across_the_rows_it_wraps_onto() {
    const LONG: &str = "my own answer and it goes on with many more words so that the text is longer than one row \
        of the terminal and has to wrap onto the next row of the screen";
    let mut f = Live::new();
    f.turn();
    f.show(ASK_OTHER_FIRST);
    f.pass(QUIET);
    f.answer(LONG);
    f.writes();
    f.show(ASK_OTHER);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [LONG.as_bytes().to_vec()]);
    // Only part of it shown yet: wait.
    f.show(ASK_OTHER_TYPED);
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty());
    f.show(ASK_OTHER_LONG);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    // A typed answer that never shows stops with a notice and no Enter.
    let mut f = Live::new();
    f.turn();
    f.show(ASK_OTHER_FIRST);
    f.pass(QUIET);
    f.answer("something else");
    f.show(ASK_OTHER);
    f.pass(SECOND / 10);
    f.show(ASK_OTHER_TYPED);
    f.pass(SECOND * 3);
    assert!(f.chat().question.probe().0.not() && f.chat().question.probe().1.is_some());
    assert!(!f.writes().iter().any(|w| w == b"\r"));
    // A digit first could pick a choice: refused before any key.
    let mut f = Live::new();
    f.turn();
    f.show(ASK_OTHER_FIRST);
    f.pass(QUIET);
    f.answer("2 of them");
    assert!(f.writes().is_empty() && f.chat().question.probe().1.is_some());
}

#[test]
fn a_forms_typed_answer_ticks_its_box_and_is_left_for_next_or_submit() {
    let mut f = Live::new();
    f.turn();
    f.show(FORM_OTHER_FIRST);
    f.pass(QUIET);
    f.answer("kiwi");
    assert_eq!(f.writes(), [downs(3)]);
    f.show(FORM_OTHER);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"kiwi".to_vec()]);
    f.show(FORM_OTHER_TYPED);
    f.pass(SECOND / 10);
    // No Enter: on a multi-select's row it would clear the box again. The card now offers the
    // page with the answer ticked, and Next as a choice.
    assert!(f.writes().is_empty());
    let chat = f.chat();
    assert!(chat.question.probe().0.not() && chat.question.probe().1.is_none());
    assert!(chat.question.field.text().is_empty());
    let now = f.now;
    assert!(question::press(f.tab(), now, Hit::Option(4)));
    assert_eq!(f.writes(), [downs(1)]);
}

#[test]
fn a_single_question_can_be_cancelled_from_the_card_with_a_wrapped_footer() {
    let body = ASK_SINGLE.lines().skip_while(|row| !row.starts_with("────")).collect::<Vec<_>>().join("\n");
    let body = body.replace(&"─".repeat(100), &"─".repeat(42)).replace(" · Esc to cancel", " ·\nEsc to cancel");
    let mut f = Live::new();
    f.turn();
    f.draw(&format!("cursor 0 0\n@size 42 40\n{body}"));
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    let now = f.now;
    assert!(question::press(f.tab(), now, Hit::Escape));
    assert_eq!(f.writes(), [b"\x1b".to_vec()]);
    assert_eq!(f.chat().drawer, Drawer::Closed);
    assert_eq!(f.chat().question.probe().1, None);
}

#[test]
fn a_form_still_reads_and_verifies_a_typed_answer_with_wrapped_footers() {
    let narrow = |fixture: &str, width| {
        let body = fixture.lines().skip_while(|row| !row.starts_with("────")).collect::<Vec<_>>().join("\n");
        let body = body.replace(&"─".repeat(100), &"─".repeat(width)).replace(" · Esc to cancel", " ·\nEsc to cancel");
        format!("cursor 0 0\n@size {width} 40\n{body}")
    };

    let mut f = Live::new();
    f.turn();
    let page = narrow(FORM_MULTI, 56);
    f.draw(&page);
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    assert!(f.chat().question.menu.is_some());
    assert_eq!(f.chat().drawer, Drawer::Closed);

    let mut f = Live::new();
    f.turn();
    f.draw(&narrow(FORM_MULTI_TYPE, 80));
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    f.answer("Kiwi");
    assert_eq!(f.writes(), [b"Kiwi".to_vec()]);
    f.draw(&narrow(FORM_MULTI_TYPED, 80));
    f.pass(SECOND / 10);
    assert!(f.writes().is_empty() && !f.chat().question.probe().0);
    assert_eq!(f.chat().question.probe().1, None);
    let now = f.now;
    assert!(question::press(f.tab(), now, Hit::Option(4)));
    assert_eq!(f.writes(), [downs(1)]);
    // A hard wrap can split the hint itself instead of folding at the dot separator.
    f.draw(&narrow(FORM_MULTI_NEXT, 80).replace(" ·\nEsc to cancel", " · Esc t\no cancel"));
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn an_unreadable_question_shows_the_terminal_card_with_its_excerpt_above() {
    let mut f = Live::new();
    f.turn();
    f.draw(&FORM_FOUR_SCREEN.replace("4. Chat about this", "4. Unknown action"));
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::QuestionTerminal)));
    let chat = f.chat();
    assert_eq!(chat.drawer, Drawer::Closed);
    assert!(chat.question.menu.is_none());
    assert!(chat.screen_context.text().is_some_and(|text| text.starts_with("The meters currently read")));
    let source = chat.terminal_card.source();
    assert!(source.contains("Unknown action") && !source.contains("The meters currently read"));
    f.send("later");
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(Reason::QuestionTerminal.label()));
}

/// The CLI's input at rest holding `text` (or nothing), as the screen shows it.
fn input_holds(f: &mut Live, text: &str) {
    let now = f.now;
    let tab = f.tab();
    tab.term = Term::empty((100, 40));
    tab.term.feed(&screen::claude_wrapped_input(100, text));
    f.chat().output(now, true, false);
}

#[test]
fn a_command_typed_just_before_a_permission_prompt_is_answered_around_and_then_taken_off() {
    use crate::view::chat::question::screens::recorded::PERM_READ_OUTSIDE;
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    // Chat types a command of its own (a handover's /rename): its keys go, its echo is awaited.
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/rename Notes", false);
    assert_eq!(f.writes(), [b"/rename Notes".to_vec()]);
    // Claude Code draws a permission prompt over the input before the echo is read.
    f.show(PERM_READ_OUTSIDE);
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "no Enter into the prompt");
    let chat = f.chat();
    assert!(chat.staging.owned.is_some(), "followed until the input can be read again");
    assert!(chat.waiting().is_none(), "no keys of Chat's in flight: the prompt's card may answer it");
    assert!(chat.question.prompt_answers(), "the card shows the prompt whole, with its choices");
    // Answered; the turn goes on and ends with the command still typed on the input.
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\x15".to_vec()], "exactly Chat's line comes off, one Ctrl+U");
    input_holds(&mut f, "");
    f.pass(SECOND);
    let chat = f.chat();
    assert_eq!(chat.staging.result, Some(CommandResult::Withdrawn));
    assert_eq!(chat.error, Some(COMMAND_WITHDRAWN), "the box says what happened");
    assert!(chat.staging.owned.is_none() && !chat.slash, "nothing holds the next message");
    f.chat().error = None;
    f.send("next");
    assert_eq!(f.writes(), message("next"));
}

#[test]
fn an_enter_the_cli_did_not_take_is_found_and_the_line_taken_off() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/rename Notes", false);
    f.writes();
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "entered once the input shows it");
    // Nothing changes: Claude Code did not take the Enter. Sends wait meanwhile, with a word.
    f.pass(SECOND);
    let now = f.now;
    assert!(blocked(f.tab(), now, Intent::Draft).is_some());
    f.pass(SECOND * 3);
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\x15".to_vec()]);
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert_eq!(f.chat().staging.result, Some(CommandResult::Withdrawn));
}

#[test]
fn a_command_taken_by_the_cli_lets_the_next_message_go() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/rename Notes", false);
    f.writes();
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    input_holds(&mut f, "");
    f.pass(SECOND / 10);
    let chat = f.chat();
    assert_eq!(chat.staging.result, Some(CommandResult::Taken));
    assert!(chat.staging.owned.is_none() && chat.error.is_none());
}

/// A command's words are compared as Claude Code draws them, like a message's.
#[test]
fn a_command_with_an_accent_or_a_joined_emoji_gets_its_enter() {
    for (typed, drawn, other) in [
        ("/compact keep the cafe\u{301} notes", "/compact keep the caf\u{e9} notes", "/compact keep the cafe notes"),
        ("/compact \u{1f44d}\u{1f3fd} only", "/compact \u{1f44d} only", "/compact \u{1f44e} only"),
    ] {
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        let now = f.now;
        AppState::submit_slash(f.tab(), now, typed, false);
        assert_eq!(f.writes(), [typed.as_bytes().to_vec()]);
        f.show(&holding(other));
        f.pass(SECOND / 10);
        assert!(f.writes().is_empty(), "{other} is not {typed}");
        f.show(&holding(drawn));
        f.pass(SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()], "{drawn} is {typed}");
    }
}

#[test]
fn text_of_anyone_elses_is_never_taken_off() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/rename Notes", false);
    f.writes();
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND / 10);
    f.writes();
    f.pass(SECOND * 4);
    // Before the Ctrl+U the input shows something else (typed in the terminal meanwhile).
    input_holds(&mut f, "/rename Notes and more of mine");
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "nothing is cleared");
    let chat = f.chat();
    assert_eq!(chat.staging.result, Some(CommandResult::Left));
    assert_eq!(chat.error, Some(COMMAND_LEFT));
    assert!(chat.staging.owned.is_none() && !chat.slash);
}

#[test]
fn a_command_from_the_box_is_never_taken_off() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    // The user's own command from the box: its text stays where the user can see it.
    AppState::submit_slash(f.tab(), now, "/rename Notes", true);
    f.writes();
    f.pass(SECOND * 6);
    assert!(f.writes().is_empty());
    assert!(f.chat().staging.owned.is_none() && f.chat().staging.recovery.is_some());
}

/// Chat typed `line` on its own and entered it once the input showed it.
fn entered(f: &mut Live, line: &str) {
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, line, false);
    assert_eq!(f.writes(), [line.as_bytes().to_vec()]);
    input_holds(f, line);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
}

#[test]
fn a_command_that_opens_a_panel_ends_without_a_word_when_its_line_is_never_read_again() {
    use crate::view::chat::question::screens::recorded::MENU_CONFIG;
    let mut f = Live::new();
    entered(&mut f, "/config");
    // The panel hides the input until the limit: the command ran.
    f.show(MENU_CONFIG);
    f.pass(SECOND * 61);
    let chat = f.chat();
    assert!(chat.staging.owned.is_none());
    assert_eq!(chat.staging.result, Some(CommandResult::Taken));
    assert!(chat.error.is_none(), "no word about a line left on the input");
    assert!(chat.slash, "the command's tracking goes on");
    assert!(f.writes().is_empty());
}

#[test]
fn a_line_read_at_rest_after_following_ended_unseen_is_said() {
    use crate::view::chat::question::screens::recorded::MENU_CONFIG;
    let mut f = Live::new();
    entered(&mut f, "/config");
    f.show(MENU_CONFIG);
    f.pass(SECOND * 61);
    assert_eq!(f.chat().staging.result, Some(CommandResult::Taken));
    // The panel closes and the input still holds the line: the command never ran.
    input_holds(&mut f, "/config");
    f.pass(SECOND);
    let chat = f.chat();
    assert_eq!(chat.error, Some(COMMAND_LEFT));
    assert_eq!(chat.staging.result, Some(CommandResult::Left));
    assert!(!chat.slash && chat.staging.unseen.is_none());
    assert!(f.writes().is_empty(), "never cleared: it is said");
}

#[test]
fn an_empty_input_after_following_ended_unseen_says_nothing() {
    use crate::view::chat::question::screens::recorded::MENU_CONFIG;
    let mut f = Live::new();
    entered(&mut f, "/config");
    f.show(MENU_CONFIG);
    f.pass(SECOND * 61);
    input_holds(&mut f, "");
    f.pass(SECOND);
    let chat = f.chat();
    assert!(chat.error.is_none() && chat.staging.unseen.is_none());
    assert_eq!(chat.staging.result, Some(CommandResult::Taken));
}

#[test]
fn a_running_turn_does_not_use_up_the_time_to_take_a_line_off() {
    let mut f = Live::new();
    entered(&mut f, "/rename Notes");
    // Enter did not take: the line is to come off.
    f.pass(SECOND * 4);
    assert!(matches!(f.chat().staging.owned.as_ref().unwrap().step, OwnedStep::Withdraw { .. }));
    // A turn runs for longer than the limit with the line on the input: no Ctrl+U meanwhile.
    f.tab().program_title = "Claude Code — Working".into();
    for _ in 0..80 {
        input_holds(&mut f, "/rename Notes");
        f.pass(SECOND);
    }
    assert!(f.writes().is_empty(), "no Ctrl+U into a running turn");
    assert!(f.chat().staging.owned.is_some(), "still followed");
    assert_ne!(f.chat().error, Some(COMMAND_LEFT));
    // The turn ends: the line comes off.
    f.tab().program_title = String::new();
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND);
    assert_eq!(f.writes(), [CLEAR_LINE.to_vec()]);
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert_eq!(f.chat().staging.result, Some(CommandResult::Withdrawn));
}

#[test]
fn a_command_still_read_on_the_input_at_the_limit_is_said_to_be_left() {
    let mut f = Live::new();
    entered(&mut f, "/rename Notes");
    // The line stays, but never at rest long enough for a Ctrl+U (output keeps coming).
    for _ in 0..130 {
        input_holds(&mut f, "/rename Notes");
        f.pass(SECOND / 2);
    }
    let chat = f.chat();
    assert_eq!(chat.staging.result, Some(CommandResult::Left));
    assert_eq!(chat.error, Some(COMMAND_LEFT));
    assert!(f.writes().is_empty());
}

#[test]
fn terminal_input_ends_the_following_of_a_command_without_a_key() {
    let mut f = Live::new();
    entered(&mut f, "/rename Notes");
    assert!(f.chat().staging.owned.is_some());
    f.chat().interrupt_staging();
    let chat = f.chat();
    assert!(chat.staging.owned.is_none(), "the input may hold the user's own text now");
    assert_eq!(chat.staging.result, Some(CommandResult::Unknown), "after its Enter: most likely taken");
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND * 5);
    assert!(f.writes().is_empty(), "no Ctrl+U after terminal input");
    let now = f.now;
    assert_ne!(blocked(f.tab(), now, Intent::Draft), Some(OWNED_PENDING));
}

#[test]
fn no_ctrl_u_goes_while_the_gate_would_refuse_a_key() {
    let mut f = Live::new();
    entered(&mut f, "/rename Notes");
    // Exactly the line, at rest, but the title says a turn runs.
    f.tab().program_title = "Claude Code — Working".into();
    f.pass(SECOND * 4);
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND);
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "no Ctrl+U into a running turn");
    f.tab().program_title = String::new();
    input_holds(&mut f, "/rename Notes");
    f.pass(SECOND);
    assert_eq!(f.writes(), [CLEAR_LINE.to_vec()]);
}

#[test]
fn one_reading_of_other_text_while_output_still_comes_is_not_taken() {
    let mut f = Live::new();
    entered(&mut f, "/rename Notes");
    // A redraw caught half way: newer output, not at rest, not empty.
    input_holds(&mut f, "/rename No");
    f.pass(Duration::from_millis(10));
    assert!(f.chat().staging.owned.is_some(), "not taken on that reading");
    assert_eq!(f.chat().staging.result, None);
    // At rest, the input reads empty: taken.
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert_eq!(f.chat().staging.result, Some(CommandResult::Taken));
}

const RULE: &str = "────────────────────";
const NAMED: &str = "──────────────────── Test session ─";

/// Background agents listed under the input, their row redrawn with `timer`; `above` over the
/// input's rule.
fn agents_below(above: &str, timer: &str) -> String {
    format!(
        "cursor 2 2\n{above}\n{NAMED}\n❯ \x1b[2msuggested text\x1b[0m\n{RULE}\n  ⏵⏵ auto mode on · 2 background tasks · ↓ to manage\n  ● main\n  ◯ general-purpose  Reading a.rs   {timer} · ↓ 1.0k tokens\n  ↓ 1 more"
    )
}

#[test]
fn background_agents_redrawn_under_the_input_do_not_keep_a_command_from_going() {
    // Their timers redraw every second while the CLI is at rest: counted as activity, the screen
    // was never quiet and every command was refused (owner, 2026-11-28).
    let waiting = "✻ Waiting for 2 background agents to finish";
    let mut f = Live::new();
    f.draw(&agents_below(waiting, "1m 02s"));
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert!(f.chat().error.is_none() && f.writes().is_empty());
    for second in 3..7 {
        f.pass(QUIET * 2 / 3);
        f.draw(&agents_below(waiting, &format!("1m 0{second}s")));
    }
    assert_eq!(f.writes(), [b"/context".to_vec()]);
    assert!(f.chat().staging.command.is_none() && f.chat().error.is_none());

    // A row above the input that keeps changing is still activity: never quiet, refused.
    let mut f = Live::new();
    f.draw(&agents_below("✻ Thinking (1s)", "1m 02s"));
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    for second in 2..10 {
        f.pass(QUIET * 2 / 3);
        f.draw(&agents_below(&format!("✻ Thinking ({second}s)"), "1m 02s"));
    }
    assert_eq!(f.chat().error, Some(NO_QUIET_PROMPT));
    assert!(f.chat().staging.command.is_none() && f.writes().is_empty());
}

#[test]
fn only_the_rows_down_to_the_input_box_count_as_activity() {
    let digest = |fixture: &str| screen::activity_digest(&recorded(fixture));
    let base = digest(&agents_below("Done.", "1m 02s"));
    assert_eq!(base, digest(&agents_below("Done.", "1m 03s")), "under the box");
    assert_ne!(base, digest(&agents_below("Done!", "1m 02s")), "over it");
    // A menu has no input box: an earlier prompt's mark in the history does not cut it short.
    let menu = |highlight: usize| {
        let row = |n: usize, text: &str| format!("{} {n}. {text}", if n == highlight { "❯" } else { " " });
        format!("cursor 0 0\n❯ hello\n\n{RULE}\n Do you want to proceed?\n{}\n{}", row(1, "Yes"), row(2, "No"))
    };
    assert_ne!(digest(&menu(1)), digest(&menu(2)));
}

#[test]
fn a_menus_highlighted_choice_is_no_input_mark() {
    let screen = recorded(&format!("cursor 0 0\n❯ 1. Yes\n  2. No\n❯ 12. Twelve\n❯ hello\n❯ 1.5 is a number\n{RULE}"));
    assert!(!screen::marks_input(&screen, 0) && !screen::marks_input(&screen, 2));
    assert!(screen::marks_input(&screen, 3) && screen::marks_input(&screen, 4));
    // Right under the input box's rule, plain or named, `❯ 1. …` is a message on the input.
    let typed = recorded(&format!("cursor 1 10\n{RULE}\n❯ 1. fix a\n{RULE}"));
    assert!(screen::marks_input(&typed, 1));
    let named = recorded(&format!("cursor 1 10\n{NAMED}\n❯ 1. fix a\n{RULE}"));
    assert!(screen::marks_input(&named, 1));
}

#[test]
fn a_message_starting_with_a_number_reads_as_the_input() {
    // Several lines, sent as typed: the echo check and the take-back read them.
    let lines = recorded(&format!("cursor 2 10\n{RULE}\n❯ 1. fix a\n  2. fix b\n{RULE}\n  ⏵⏵ auto mode on"));
    assert!(screen::shows_lines(&lines, "1. fix a\n2. fix b"));
    assert!(screen::shows_some_input(&lines));
    // One line.
    let single = recorded(&format!("cursor 1 8\n{NAMED}\n❯ 1. x\n{RULE}\n  ⏵⏵ auto mode on"));
    assert!(screen::shows_some_input(&single));
    assert_eq!(screen::prompt(&single).as_deref(), Some("1. x"));
    // The activity digest ends at the input box's bottom rule, as for any input.
    let below =
        |hint: &str| screen::activity_digest(&recorded(&format!("cursor 1 8\n{RULE}\n❯ 1. x\n{RULE}\n  {hint}")));
    assert_eq!(below("1m 02s"), below("1m 03s"));
    // The menu the exclusion is for: its highlighted choice is under its question, no input.
    let first = format!(
        "cursor 4 0\n❯ hello\n\n{RULE}\n Do you want to proceed?\n❯ 1. Yes\n  2. No\n\n Esc to cancel · Tab to amend"
    );
    let menu = recorded(&first);
    assert!(!screen::marks_input(&menu, 4));
    assert!(!screen::shows_some_input(&menu));
    // A move of the highlight is activity: the menu counts whole.
    let second = recorded(&first.replace("❯ 1. Yes\n  2.", "  1. Yes\n❯ 2."));
    assert_ne!(screen::activity_digest(&menu), screen::activity_digest(&second));
}

#[test]
fn a_command_after_slash_model_goes_once_the_idle_screen_is_quiet() {
    // The turn before `/model` had no `end_turn` record, so the command's own record stays the
    // newest and Active: the idle screen is what tells it is over.
    let idle = format!(
        "cursor 3 2\n❯ /model opus\n  ⎿  Set model to Opus and saved as your default\n{NAMED}\n❯ \n{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle)"
    );
    let mut f = Live::new();
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.chat.prompt = Some(500);
        pane.model.chat.latest = Some((500, ChatPhase::Active));
        pane.chat.fresh = true;
    }
    f.draw(&idle);
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Slash), Some(NO_QUIET_PROMPT), "not quiet yet: waited for");
    f.pass(SECOND);
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Slash), None);
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert_eq!(f.writes(), [b"/context".to_vec()]);
    // A chip command right after `/model`, within the quiet time: held, then run by itself.
    let mut f = Live::new();
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.chat.prompt = Some(500);
        pane.model.chat.latest = Some((500, ChatPhase::Active));
        pane.chat.fresh = true;
    }
    f.draw(&idle);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert!(f.chat().error.is_none() && f.writes().is_empty());
    assert!(f.chat().staging.command.is_some(), "held by the command's wait");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"/context".to_vec()]);
    assert!(f.chat().staging.command.is_none() && f.chat().error.is_none());
    // Held the same way, but a turn shows meanwhile: refused as running, nothing written.
    let mut f = Live::new();
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.chat.prompt = Some(500);
        pane.model.chat.latest = Some((500, ChatPhase::Active));
        pane.chat.fresh = true;
    }
    f.draw(&idle);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/context", false);
    assert!(f.chat().staging.command.is_some());
    f.draw(&idle.replace("  ⎿  Set model", "✻ Working… (1s)\n  ⎿  Set model").replacen("cursor 3 2", "cursor 4 2", 1));
    f.pass(QUIET / 3);
    assert!(f.writes().is_empty() && f.chat().staging.command.is_none());
    assert_eq!(f.chat().error, Some(BUSY_CMD));
    // The same transcript with a working line: the turn runs.
    let mut working = idle.replace("  ⎿  Set model", "✻ Working… (3s)\n  ⎿  Set model");
    working = working.replacen("cursor 3 2", "cursor 4 2", 1);
    let mut f = Live::new();
    {
        let pane = f.tab().pane.as_mut().unwrap();
        pane.model.chat.prompt = Some(500);
        pane.model.chat.latest = Some((500, ChatPhase::Active));
        pane.chat.fresh = true;
    }
    f.draw(&working);
    f.pass(SECOND);
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Slash), Some(BUSY_CMD));
}

#[test]
fn a_review_step_over_blank_rows_and_a_named_rule_shows_as_a_card() {
    // Claude Code left five blank rows and the input's named rule under "2. Cancel": the last
    // row was taken for the review's last entry, and Chat sent the user to the terminal.
    let review = format!(
        "cursor 9 2\n{RULE}\n←  ☒ Size  ✔ Submit  →\n\nReview your answers\n\n │ ● Which size should the test use? A long question\n │   that wraps onto a second row.\n   → Small\n\n❯ 1. Submit answers\n  2. Cancel\n\n\n\n\n\n{NAMED}"
    );
    let mut f = Live::new();
    f.turn();
    f.draw(&review);
    // The transcript holds no call while the question waits: a card for the screen's menu.
    assert_eq!(f.pass(QUIET), (Gate::Check, Some(Reason::Question)));
    let shown = f.chat().question.menu.clone().expect("a card");
    assert!(format!("{shown:?}").contains(r#"["Submit answers", "Cancel"]"#), "{shown:?}");
    assert_eq!(f.chat().drawer, Drawer::Closed, "no terminal needed");
    f.send("later");
    assert!(f.writes().is_empty() && f.chat().queue.is_none());
}

#[test]
fn a_numbered_message_makes_no_card_in_the_input_or_once_sent() {
    // The owner's message, a numbered list of three lines: Chat read a menu from its own lines,
    // showed a card for it and refused every send.
    let footer_like = "  Enter to select · ↑/↓ to navigate · Esc to cancel";
    let draft =
        format!("cursor 3 12\n❯ earlier\n{RULE}\n❯ 1. say pong\n  2. nothing else\n  3. done\n{RULE}\n{footer_like}");
    let mut f = Live::new();
    f.draw(&draft);
    let (_, reason) = f.pass(QUIET);
    assert_ne!(reason, Some(Reason::Menu));
    assert!(f.chat().question.menu.is_none(), "no card");
    let now = f.now;
    assert_ne!(blocked(f.tab(), now, Intent::Slash), Some(MENU_OPEN));
    // Sent: the message in the conversation, the turn running, the empty input.
    let sent = format!(
        "cursor 6 2\n❯ 1. say pong\n  2. nothing else\n  3. done\n\n✻ Working… (1s)\n{RULE}\n❯ \n{RULE}\n{footer_like}"
    );
    let mut f = Live::new();
    f.turn();
    f.draw(&sent);
    let (_, reason) = f.pass(QUIET);
    assert_ne!(reason, Some(Reason::Menu));
    assert!(f.chat().question.menu.is_none(), "no card");
}

/// Stop writes no Esc while Claude Code shows an agent (there Esc may stop the agent, not the
/// turn), while Chat left it on one, or while the agent list has the keys (Esc would go to it).
#[test]
fn stop_sends_no_esc_while_an_agent_shows_or_the_agent_list_has_the_keys() {
    use crate::view::chat::question::agent_send::{STOP_AGENT_SHOWN, STOP_LIST_KEYS};
    use crate::view::chat::question::screens::recorded::{AGENT_MESSAGE_LIST, AGENT_MESSAGE_SENT};
    let stop = |screen: &str, picked: bool| {
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        f.send(RESTORED);
        f.writes();
        f.turn();
        f.show(WORKING_TOOL);
        assert_eq!(f.pass(SECOND), (Gate::Running, None));
        f.show(screen);
        f.pass(SECOND / 10);
        if picked {
            f.chat().question.cli_agent = Some("a1".into());
        }
        let now = f.now;
        AppState::chat_stop(f.tab(), now);
        (f.writes(), f.chat().error)
    };
    assert_eq!(stop(AGENT_MESSAGE_SENT, false), (vec![], Some(STOP_AGENT_SHOWN)), "the agent shows");
    assert_eq!(stop(WORKING_TOOL, true), (vec![], Some(STOP_AGENT_SHOWN)), "Chat left it on an agent");
    assert_eq!(stop(AGENT_MESSAGE_LIST, false), (vec![], Some(STOP_LIST_KEYS)), "the list has the keys");
    assert_eq!(stop(WORKING_TOOL, false).0, [b"\x1b".to_vec()], "the main turn alone: Stop goes");
}

/// An in-place handover job on the fixture's tab, waiting in `stage`.
fn handover_job(f: &mut Live, stage: crate::handover_in_place::Stage) -> u64 {
    let token = crate::handover_in_place::token();
    f.tab().in_place = Some(crate::handover_in_place::InPlace {
        from_session: "old".into(),
        from_name: "Old".into(),
        name: "Old · continued".into(),
        prompt: "## Goal".into(),
        saved: std::path::PathBuf::from("C:/handover/old-1.md"),
        file_prompt: false,
        cwd: std::path::PathBuf::from("C:/"),
        basis: u64::MAX,
        pending_auto: None,
        auto_basis: None,
        reused: false,
        stage,
        since: f.now,
        delete_original: false,
        goal: None,
        token,
        seen: Default::default(),
        linked: None,
    });
    token
}

/// The job's own /clear, as its step sends it: with its guard, for this call only.
fn job_clear(f: &mut Live, token: u64, file: &std::path::Path) {
    let stamp = crate::auto_handover::stamp(file).unwrap();
    f.chat().clear_guard = Some(crate::view::chat::ClearGuard {
        job: token,
        basis: Some((file.to_owned(), stamp)),
        compact_in_place: false,
    });
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/clear", false);
    f.chat().clear_guard = None;
}

fn append(file: &std::path::Path, record: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(file).unwrap();
    writeln!(file, "{record}").unwrap();
}

const NOTIFICATION: &str = r#"{"type":"user","message":{"content":"<task-notification><task-id>t</task-id><status>completed</status></task-notification>"}}"#;
const BOOKKEEPING: &str = r#"{"type":"last-prompt","lastPrompt":"x"}
{"type":"system","subtype":"turn_duration","durationMs":5}
{"type":"cost-state","costUSD":1}"#;

/// Time passes with the CLI showing `input` on its prompt; what Chat wrote meanwhile.
fn settle_with(f: &mut Live, input: &str) -> Vec<Vec<u8>> {
    let mut writes = Vec::new();
    for _ in 0..4 {
        input_holds(f, if writes.iter().any(|w: &Vec<u8>| w == b"\x15") { "" } else { input });
        f.pass(SECOND);
        writes.extend(f.writes());
    }
    writes
}

#[test]
fn a_handovers_clear_is_entered_only_while_its_job_waits_and_its_session_is_covered() {
    use crate::handover_in_place::Stage;
    let scratch = crate::testing::Scratch::created("cs-clear-guard");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    let entered = |writes: &[Vec<u8>]| writes.iter().any(|w| w == b"\r");

    // Never held for the gate's own quiet-prompt wait: refused, the job's step tries again.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    let token = handover_job(&mut f, Stage::Clear);
    job_clear(&mut f, token, &file);
    assert!(f.chat().staging.command.is_none() && f.writes().is_empty());
    assert_eq!(f.chat().error, Some(NO_QUIET_PROMPT));
    f.pass(COMMAND_WAIT);
    assert!(f.writes().is_empty());

    // Typed; Claude Code only appends bookkeeping meanwhile: still covered, entered.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    assert_eq!(f.writes(), [b"/clear".to_vec()]);
    append(&file, BOOKKEEPING);
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // Typed; then a task result arrives before the Enter: no Enter, the line comes off.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    assert_eq!(f.writes(), [b"/clear".to_vec()]);
    append(&file, NOTIFICATION);
    let writes = settle_with(&mut f, "/clear");
    assert!(!entered(&writes) && writes.iter().any(|w| w == b"\x15"), "{writes:?}");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_CHANGED));
}

#[test]
fn a_clear_in_flight_when_its_handover_stops_is_taken_back_not_entered() {
    use crate::handover_in_place::{FOLLOW_WAIT, Stage};
    let scratch = crate::testing::Scratch::created("cs-clear-stopped");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    // The review's sequence: the job's /clear typed, the job in Follow, the user submits /model
    // from the box. Refused (a command is in flight), it stays in the box: entering /clear now
    // would clear the session under the user's text, so it is taken back and the handover stops.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    assert_eq!(f.writes(), [b"/clear".to_vec()]);
    let now = f.now;
    f.chat().editor.set("/model".into());
    AppState::submit_slash(f.tab(), now, "/model", true);
    assert_eq!(f.chat().error, Some("Cancel the queued or pending send before running a command."));
    assert!(!f.app.in_place_tick(now), "that refusal alone does not stop it");
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "never entered under the user's text: {writes:?}");
    assert!(writes.iter().any(|w| w == b"\x15"), "the line comes off: {writes:?}");
    assert_eq!(f.chat().editor.text, "/model", "the user's text stays");
    let now = f.now;
    assert!(f.app.in_place_tick(now), "the handover stops, saying why");
    assert!(f.tab().in_place.is_none());
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("something was typed or left in the box"), "{notice}");

    // Typed in the terminal before the Enter: the gate lets go of the line; the job stops.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.writes();
    f.tab().pane.as_mut().unwrap().note_terminal_input();
    let writes = settle_with(&mut f, "/clear x");
    assert!(!writes.iter().any(|w| w == b"\r"), "{writes:?}");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_TERMINAL), "the user's typing, not a refusal");
    assert!(f.chat().job_clear.is_none());
    let now = f.now;
    assert!(f.app.in_place_tick(now), "the handover stops, saying why");
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("you typed in the terminal") && notice.contains("if your own Enter ran it"), "{notice}");
    assert!(!notice.contains("did not take"), "{notice}");

    // Same, but the handover stops (here its deadline) before the echo: never entered.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    assert_eq!(f.writes(), [b"/clear".to_vec()]);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/model", true);
    assert!(f.app.in_place_tick(now + FOLLOW_WAIT), "stops");
    assert!(f.tab().in_place.is_none());
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("Nothing else was sent"), "{notice}");
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "the old session is never cleared: {writes:?}");
    assert!(writes.iter().any(|w| w == b"\x15"), "the line comes off: {writes:?}");
    // A later job (another token) does not adopt the old one's /clear either.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.writes();
    handover_job(&mut f, Stage::Clear);
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "{writes:?}");
}

#[test]
fn idle_time_behind_a_dialog_is_not_added_to_a_later_echo() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    f.app.progress_chat_tabs(f.now, false);
    f.now += SECOND * 3600;
    // Close the dialog and send before the next periodic gate tick.
    f.send("first line\nsecond line");
    assert_eq!(f.writes().len(), 1);
    input_holds(&mut f, "[Pasted text #1 +1 lines]");
    f.pass(ECHO_TIMEOUT + SECOND);
    assert!(f.writes().is_empty(), "never Enter an echo first observed after its own deadline");
    assert_eq!(f.chat().error, Some(LINES_TIMEOUT));
}

#[test]
fn a_handovers_clear_waits_out_a_blocked_window_and_a_record_still_being_written() {
    use crate::handover_in_place::Stage;
    use std::io::Write as _;
    let scratch = crate::testing::Scratch::created("cs-clear-held");
    let file = scratch.join("old.jsonl");
    let raw = |text: &str| {
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
    };
    let typed = |file: &std::path::Path| {
        std::fs::write(file, "{}\n").unwrap();
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        let token = handover_job(&mut f, Stage::Follow);
        job_clear(&mut f, token, file);
        assert_eq!(f.writes(), [b"/clear".to_vec()]);
        f
    };

    // The window is minimized right after the keys, for an hour: the five seconds Claude Code
    // has to show the line do not pass meanwhile, and its Enter goes once the window is back.
    let mut f = typed(&file);
    let now = f.now;
    f.tab().in_place.as_mut().unwrap().seen.typed = Some(now);
    f.app.progress_chat_tabs(now, false);
    f.app.in_place_tick_in(now, false);
    f.now += SECOND * 3600;
    let now = f.now;
    f.app.progress_chat_tabs(now, false);
    f.app.in_place_tick_in(now, false);
    assert!(f.chat().error.is_none() && f.chat().job_clear.is_some(), "not given up");
    assert!(f.writes().is_empty() && f.chat().clear_withheld.is_none());
    // Unblock before the echo appears: both the gate's five seconds and the handover's
    // twenty seconds must resume, or the handover drops ownership before Enter.
    f.pass(SECOND / 10);
    let back = f.now;
    f.app.in_place_tick_in(back, true);
    assert!(f.writes().is_empty() && f.tab().in_place.is_some());
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()]);

    // The last check before the Enter lands while Claude Code writes a record: no change yet.
    // The Enter waits for the record instead of the handover stopping for good.
    let mut f = typed(&file);
    raw(r#"{"type":"last-prompt""#);
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "no Enter while the record is incomplete");
    assert!(f.chat().job_clear.is_some() && f.chat().clear_withheld.is_none(), "and not given up");
    raw("}\n");
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()], "bookkeeping, once complete: entered");

    // The record turns out to be conversation: withheld, as any change.
    let mut f = typed(&file);
    raw(r#"{"type":"user""#);
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert!(f.chat().clear_withheld.is_none() && f.writes().is_empty());
    raw(",\"message\":{\"content\":\"next\"}}\n");
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "{writes:?}");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_CHANGED));

    // Before the keys: nothing is typed and nothing is given up; the step tries again.
    std::fs::write(&file, "{}\n").unwrap();
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    let stamp = crate::auto_handover::stamp(&file).unwrap();
    raw(r#"{"type":"last-prompt""#);
    f.chat().clear_guard =
        Some(crate::view::chat::ClearGuard { job: token, basis: Some((file.clone(), stamp)), compact_in_place: false });
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/clear", false);
    assert!(f.writes().is_empty());
    assert_eq!(f.chat().error, Some(CLEAR_UNSETTLED));
    assert!(f.chat().clear_withheld.is_none() && f.chat().job_clear.is_none());
}

#[test]
fn a_split_or_padded_clear_is_not_the_handovers_exact_command() {
    use crate::handover_in_place::Stage;
    // The screen builder drops an ordinary leading space, so the padding is a no-break one.
    for input in ["/cl\r\n  ear", "/clear ", "\u{a0}/clear"] {
        let mut f = Live::new();
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        let token = handover_job(&mut f, Stage::Follow);
        f.chat().clear_guard = Some(crate::view::chat::ClearGuard { job: token, basis: None, compact_in_place: false });
        let now = f.now;
        AppState::submit_slash(f.tab(), now, "/clear", false);
        f.chat().clear_guard = None;
        assert_eq!(f.writes(), [b"/clear".to_vec()]);
        let writes = settle_with(&mut f, input);
        assert!(writes.is_empty(), "{input:?}: {writes:?}");
    }
}

/// `/clear` held by the drawer: within `ENTER_WAIT` the job stops and its line comes off the
/// input, never entered (2026-11-30: typed and never pressed, twice).
#[test]
fn a_clear_typed_and_held_for_good_is_taken_back_not_left_on_the_input() {
    use crate::handover_in_place::{ENTER_WAIT, Stage};
    // A job with no summary of its own to check, as the skill's: the guard has no basis.
    let typed_clear = |f: &mut Live| {
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        let token = handover_job(f, Stage::Clear);
        f.chat().clear_guard = Some(crate::view::chat::ClearGuard { job: token, basis: None, compact_in_place: false });
        let now = f.now;
        AppState::submit_slash(f.tab(), now, "/clear", false);
        f.chat().clear_guard = None;
        let typed = f.now;
        let job = f.tab().in_place.as_mut().unwrap();
        (job.stage, job.seen.typed) = (Stage::Follow, Some(typed));
        assert_eq!(f.writes(), [b"/clear".to_vec()]);
    };
    let mut f = Live::new();
    typed_clear(&mut f);
    f.chat().drawer_focus = true;
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "held: no Enter");
    f.pass(ENTER_WAIT - SECOND * 3);
    let now = f.now;
    assert!(!f.app.in_place_tick(now) && f.tab().in_place.is_some(), "not yet");
    f.pass(SECOND * 3);
    let now = f.now;
    assert!(f.app.in_place_tick(now), "stopped");
    assert!(f.tab().in_place.is_none());
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("did not take /clear") && notice.contains("old-1.md"), "{notice}");
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "never entered: {writes:?}");
    assert!(writes.iter().any(|w| w == b""), "the line comes off: {writes:?}");
    assert!(f.chat().job_clear.is_none() && f.chat().drawer_has_keyboard(), "keep the user's keyboard focus");

    // Chat switched off after the line was typed does not hold its Enter: the gate finishes the
    // job's own `/clear` (it ran from Chat; the session is cleared only by that Enter).
    let mut f = Live::new();
    typed_clear(&mut f);
    assert!(f.app.set_shown_tab_chat(false));
    f.app.tabs.active = None;
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "the hidden tab still needs the echo");
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert!(f.writes().is_empty(), "Enter goes only once");
}

#[test]
fn a_handovers_clear_not_taken_after_its_enter_stops_it_and_a_stopped_jobs_clear_is_never_retried() {
    use crate::handover_in_place::Stage;
    let scratch = crate::testing::Scratch::created("cs-clear-after-enter");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    // The Enter could not be written: no Press Enter for it; exactly its line comes off the
    // input again (Ctrl+U at rest), and the job stops saying so.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.writes();
    f.chat().fail_enter_once = true;
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()], "the Enter that failed");
    assert_ne!(f.chat().error, Some(ENTER_ONLY));
    assert!(f.chat().staging.retry.is_none() && f.chat().clear_withheld.is_none());
    let writes = settle_with(&mut f, "/clear");
    assert!(!writes.iter().any(|w| w == b"\r"), "{writes:?}");
    assert!(writes.iter().any(|w| w == b"\x15"), "the line comes off: {writes:?}");
    assert_eq!(f.chat().staging.result, Some(CommandResult::Withdrawn));
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_ENTER_FAILED));
    assert!(f.chat().job_clear.is_none());
    let now = f.now;
    assert!(f.app.in_place_tick(now));
    assert!(f.tab().in_place.is_none());
    f.writes();
    AppState::retry_enter(f.tab(), now);
    assert!(f.writes().is_empty(), "no Enter for a stopped handover's /clear");

    // Same, but the input no longer reads exactly /clear (the user added to it): never cleared;
    // the user is told that /clear is still on the input.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.writes();
    f.chat().fail_enter_once = true;
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()], "the Enter that failed");
    let mut writes = Vec::new();
    for _ in 0..4 {
        input_holds(&mut f, "/clear and more");
        f.pass(SECOND);
        writes.extend(f.writes());
    }
    assert!(writes.is_empty(), "nothing typed over the user's text: {writes:?}");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_CLEAR_LEFT));
    assert_eq!(f.chat().error, Some(CLEAR_LEFT));
    let now = f.now;
    assert!(f.app.in_place_tick(now));
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("still on the CLI input"), "{notice}");

    // Entered, but Claude Code did not take it (the line stays): taken off, and the job stops at
    // once instead of waiting to follow a session the user might go on to meanwhile.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.writes();
    input_holds(&mut f, "/clear");
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()]);
    assert!(f.chat().job_clear.is_some(), "followed after its Enter");
    f.pass(SECOND * 4);
    let writes = settle_with(&mut f, "/clear");
    assert!(writes.iter().any(|w| w == b"\x15"), "{writes:?}");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_NOT_TAKEN));
    let now = f.now;
    assert!(f.app.in_place_tick(now), "stops");
    assert!(f.tab().in_place.is_none());

    // Taken: nothing withheld; the tracking ends.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    input_holds(&mut f, "/clear");
    f.pass(SECOND / 10);
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert_eq!(f.chat().staging.result, Some(CommandResult::Taken));
    assert!(f.chat().job_clear.is_none() && f.chat().clear_withheld.is_none());
}

#[test]
fn terminal_input_while_a_handovers_clear_is_taken_back_and_an_enter_that_may_have_gone_say_what_happened() {
    use crate::handover_in_place::Stage;
    let scratch = crate::testing::Scratch::created("cs-clear-terminal-reasons");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    let withdrawing = |f: &mut Live| {
        f.chat().staging.owned.as_ref().is_some_and(|owned| matches!(owned.step, OwnedStep::Withdraw { .. }))
    };

    // Entered, not taken, being taken back off: the user types. Switch did enter it, so the
    // reason says it was not taken and may still be on the input.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    input_holds(&mut f, "/clear");
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"/clear".to_vec(), b"\r".to_vec()]);
    f.pass(SECOND * 4);
    assert!(withdrawing(&mut f));
    f.tab().pane.as_mut().unwrap().note_terminal_input();
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_TERMINAL_NOT_TAKEN));
    assert!(!WITHHELD_TERMINAL_NOT_TAKEN.contains("did not enter"));

    // The Enter could not be written, the line is being taken back off: the user types.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.chat().fail_enter_once = true;
    input_holds(&mut f, "/clear");
    f.pass(SECOND / 10);
    assert!(withdrawing(&mut f));
    f.tab().pane.as_mut().unwrap().note_terminal_input();
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_TERMINAL_ENTER_FAILED));
    assert!(WITHHELD_TERMINAL_ENTER_FAILED.contains("may still be on the CLI input"));
    settle_with(&mut f, "/clear");
    let now = f.now;
    assert!(f.app.in_place_tick(now));
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("may still be on the CLI input"), "{notice}");

    // The Enter reported a failure, yet the input is empty before any Ctrl+U: it may have run.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(SECOND);
    let token = handover_job(&mut f, Stage::Follow);
    job_clear(&mut f, token, &file);
    f.chat().fail_enter_once = true;
    input_holds(&mut f, "/clear");
    f.pass(SECOND / 10);
    f.writes();
    input_holds(&mut f, "");
    f.pass(SECOND);
    assert!(!f.writes().iter().any(|w| w == b"\x15"), "nothing to take off");
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_ENTER_UNSURE));
    assert_eq!(f.chat().error, Some(CLEAR_MAY_HAVE_RUN));
    let now = f.now;
    assert!(f.app.in_place_tick(now));
    let notice = f.app.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default();
    assert!(notice.contains("/clear may have run") && !notice.contains("taken off"), "{notice}");
}

#[test]
fn the_users_own_clear_is_never_held_by_a_handovers_guard() {
    use crate::handover_in_place::Stage;
    let scratch = crate::testing::Scratch::created("cs-clear-own");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    // A handover waits in that tab; the user types /clear in the box on a prompt still settling.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    handover_job(&mut f, Stage::Clear);
    append(&file, NOTIFICATION);
    let now = f.now;
    AppState::submit_slash(f.tab(), now, "/clear", true);
    assert!(f.chat().staging.command.is_some() && f.chat().error.is_none(), "the usual wait, no refusal");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"/clear".to_vec()]);
    input_holds(&mut f, "/clear");
    f.pass(SECOND);
    assert_eq!(f.writes(), [b"\r".to_vec()], "entered: it is the user's");
    assert_eq!(f.chat().clear_withheld, None);
}

/// TODO "Handover stopped: Claude Code did not take /clear": through the real gate, a `/clear`
/// that never shows on the input is withheld as "not shown" with no Enter written; the job waits
/// for a quiet, empty input and then types it again; text on the input meanwhile stops it.
#[test]
fn a_clear_that_never_shows_is_typed_again_only_on_a_quiet_empty_input() {
    use crate::handover_in_place::Stage;
    let scratch = crate::testing::Scratch::created("cs-clear-not-shown");
    let file = scratch.join("old.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    let start = |f: &mut Live| {
        f.show(PLAIN_IDLE);
        f.pass(SECOND);
        let token = handover_job(f, Stage::Follow);
        job_clear(f, token, &file);
        assert_eq!(f.writes(), [b"/clear".to_vec()]);
        // The input never shows it: the echo's wait runs out, and nothing is entered.
        let mut writes = Vec::new();
        for _ in 0..8 {
            input_holds(f, "");
            f.pass(SECOND);
            writes.extend(f.writes());
        }
        assert!(!writes.iter().any(|w| w == b"\r"), "{writes:?}");
        writes
    };

    let mut f = Live::new();
    start(&mut f);
    assert!(f.chat().job_clear.is_none());
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_NOT_SHOWN));
    let now = f.now;
    f.app.in_place_tick(now);
    assert_eq!(f.tab().in_place.as_ref().map(|j| j.stage), Some(Stage::Follow), "waits a moment first");
    assert!(f.writes().is_empty());
    input_holds(&mut f, "");
    f.chat().last_output = Some(f.now - QUIET);
    f.now += crate::view::chat::in_place::CLEAR_SETTLE;
    let now = f.now;
    f.app.in_place_tick(now);
    let job = f.tab().in_place.as_ref().unwrap();
    assert_eq!((job.stage, job.seen.clear_tries), (Stage::Clear, 1), "typed again from the Clear step");

    // A late echo of the first /clear while it waits: never typed over, the job stops.
    let mut f = Live::new();
    start(&mut f);
    let now = f.now;
    f.app.in_place_tick(now);
    input_holds(&mut f, "/clear");
    f.chat().last_output = Some(f.now - QUIET);
    f.now += crate::view::chat::in_place::CLEAR_SETTLE;
    let now = f.now;
    f.app.in_place_tick(now);
    assert!(f.tab().in_place.is_none());
    assert!(f.writes().is_empty(), "nothing typed over it");
}

/// Only a `/clear` the gate is done with cleanly stays "not shown"; anything else on the input
/// after it is "did not take" (the job stops).
#[test]
fn a_clear_not_shown_is_final_once_not_taken_back_cleanly() {
    let mut f = Live::new();
    f.chat().job_clear = Some(crate::view::chat::JobClear {
        guard: crate::view::chat::ClearGuard { job: 1, basis: None, compact_in_place: false },
        typed: f.now,
        enter_failed: false,
        entered: false,
    });
    f.chat().clear_withheld = Some(WITHHELD_NOT_SHOWN);
    f.chat().staging.result = Some(CommandResult::Left);
    assert!(settle_job_clear(f.tab()));
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_NOT_TAKEN));
    f.chat().job_clear = Some(crate::view::chat::JobClear {
        guard: crate::view::chat::ClearGuard { job: 1, basis: None, compact_in_place: false },
        typed: f.now,
        enter_failed: false,
        entered: false,
    });
    f.chat().clear_withheld = Some(WITHHELD_NOT_SHOWN);
    f.chat().staging.result = Some(CommandResult::Withdrawn);
    assert!(settle_job_clear(f.tab()));
    assert_eq!(f.chat().clear_withheld, Some(WITHHELD_NOT_SHOWN));
}

/// Screen report 2026-12-04 16:15: a panel (`/skills`) held the keys, no input line could be
/// read, and Chat stopped saying the input was not empty. No input line is its own case: nothing
/// is typed, the draft waits, and it goes once the empty input is back.
#[test]
fn send_anyway_with_no_input_line_waits_for_it_instead_of_stopping() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    f.tab().term = Term::empty((100, 40));
    f.tab().term.feed("\x1b[?2004h  \u{2315} Search skills\u{2026}\r\n".as_bytes());
    let now = f.now;
    assert_eq!(blocked(f.tab(), now, Intent::Override), Some(NO_INPUT_LINE));
    assert_eq!(blocked(f.tab(), now, Intent::Now), Some(NO_INPUT_LINE));
    f.chat().editor.set("after the panel".into());
    AppState::chat_send(f.tab(), now, true);
    assert!(f.writes().is_empty(), "nothing is typed without an input line");
    assert_eq!(f.chat().error, None);
    assert!(f.chat().queue.as_ref().is_some_and(|q| q.intent == Intent::Draft), "waits as a held draft");

    // Text on a found input line is still the other refusal.
    f.show(PLAIN_TYPED);
    assert_ne!(blocked(f.tab(), now, Intent::Override), Some(NO_INPUT_LINE));
    assert!(f.writes().is_empty());

    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    assert_eq!(f.writes(), message("after the panel"));
    assert!(f.chat().queue.is_none());
}

/// Owner, 2026-12-06: a skill followed by pasted notes over several lines goes as Claude Code
/// takes it typed, one paste with its line breaks, and only after the turn: never refused as
/// "a single slash command".
#[test]
fn a_command_with_lines_goes_as_one_paste_and_a_control_character_is_named() {
    let text = "/turkish-subtitle-translation Sfera, check project notes first:\n\nNotes\nhttps://example.com/x";
    assert!(slash_with_lines(text) && !slash_with_lines("/model sonnet") && !slash_with_lines("hi\n/x"));
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    f.send(text);
    let chat = f.chat();
    assert_eq!(chat.error, None);
    assert!(chat.staging.lines.is_some(), "Enter waits for the lines to show");
    let writes = f.writes();
    assert_eq!(writes.len(), 1, "the paste alone, no Enter yet");
    let paste = String::from_utf8(writes[0].clone()).unwrap();
    assert!(paste.starts_with("\x1b[200~/turkish-subtitle-translation Sfera, check project notes first:"), "{paste:?}");

    // While a turn runs it is held for the turn's end, not typed into it.
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    f.send("/skill-name do this\nand this");
    assert!(f.writes().is_empty());
    assert!(f.chat().queue.as_ref().is_some_and(|q| q.intent == Intent::Draft));
    // Send now on it keeps it held: never pasted into the running turn.
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    f.pass(SECOND);
    assert!(f.writes().is_empty());
    assert!(f.chat().queue.as_ref().is_some_and(|q| q.intent == Intent::Draft));

    // `/compact` with instructions over several lines still asks first, then goes as one paste.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    let line = "/compact keep:\nthe plan";
    f.chat().editor.set(line.into());
    let now = f.now;
    let confirm = AppState::prepare_slash(f.tab(), now, line, true);
    assert!(matches!(confirm, Some(crate::dialogs::Dialog::Confirm { .. })), "the confirmation stays");
    assert!(f.writes().is_empty());
    AppState::submit_user_slash(f.tab(), now, line, true);
    let writes = f.writes();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].starts_with(b"\x1b[200~/compact keep:"));

    // A real control character is refused, by name.
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    f.send("/skill notes\nrule \u{c} here");
    assert!(f.writes().is_empty());
    let error = f.chat().error.unwrap();
    assert!(error.contains("U+000C") && control_error(error), "{error}");
    // Attachments would go in front of the command.
    f.chat().chips.push(Chip::Path("C:/notes.txt".into()));
    f.send("/skill notes\nmore");
    assert_eq!(f.chat().error, Some(REMOVE_ATTACHMENTS));
    assert!(f.writes().is_empty());
}

/// Owner, 2026-12-06: a command that opens a panel in the terminal runs there, the drawer open
/// with the keyboard in it; one Chat reads (`/context`) leaves the drawer as it is.
#[test]
fn a_panel_command_opens_the_drawer_and_is_typed_there() {
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    let now = f.now;
    assert!(AppState::prepare_slash(f.tab(), now, "/context", true).is_none());
    assert_eq!(f.chat().drawer, crate::view::chat::Drawer::Closed);
    f.writes();
    let mut f = Live::new();
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    let now = f.now;
    assert!(AppState::prepare_slash(f.tab(), now, "/mcp", true).is_none());
    let chat = f.chat();
    assert!(chat.drawer != crate::view::chat::Drawer::Closed && !chat.drawer_focus, "keyboard after the Enter");
    assert_eq!(f.writes(), [b"/mcp".to_vec()], "typed into the terminal through the command gate");
    // The echo shows: Enter goes (the tick may write, as the drawer does not hold the keyboard
    // yet), and then the drawer gets the keyboard for the panel.
    input_holds(&mut f, "/mcp");
    f.pass(SECOND / 10);
    f.pass(SECOND / 10);
    assert_eq!(f.writes(), [b"\r".to_vec()], "the command is entered, not left on the input");
    f.pass(SECOND / 10);
    assert!(f.chat().drawer_focus, "the panel gets the keyboard");
    assert!(super::super::commands::opens_panel("/settings") && super::super::commands::opens_panel("/MCP list"));
    assert!(["/workflows", "/changelog"].into_iter().all(super::super::commands::opens_panel));
    assert!(!super::super::commands::opens_panel("/model") && !super::super::commands::opens_panel("/my-skill"));
}

/// A held draft never goes into another session: a `/resume` in the terminal while it waited.
#[test]
fn a_held_draft_is_dropped_when_the_tab_moves_to_another_session() {
    let mut f = Live::new();
    f.tab().session = Some("one".into());
    f.tab().term = Term::empty((100, 40));
    f.tab().term.feed(b"\x1b[?2004h");
    f.chat().editor.set("for one".into());
    let now = f.now;
    AppState::chat_send(f.tab(), now, true);
    assert!(f.chat().queue.is_some());
    f.tab().session = Some("two".into());
    f.show(PLAIN_IDLE);
    f.pass(QUIET);
    assert!(f.writes().is_empty(), "not typed into the other session");
    assert!(f.chat().queue.is_none() && f.chat().editor.text == "for one", "draft kept");
}

/// Review b, 2026-12-07: a panel command refused while a turn runs moves neither the drawer nor
/// the keyboard.
#[test]
fn a_refused_panel_command_leaves_the_drawer_and_the_keyboard_alone() {
    let mut f = Live::new();
    f.turn();
    f.show(WORKING_TOOL);
    f.pass(SECOND);
    let now = f.now;
    assert!(AppState::prepare_slash(f.tab(), now, "/mcp", true).is_none());
    assert!(f.chat().error.is_some(), "refused while the turn runs");
    assert!(f.writes().is_empty());
    let chat = f.chat();
    assert!(chat.drawer == crate::view::chat::Drawer::Closed && !chat.drawer_focus);
    f.pass(SECOND);
    assert!(!f.chat().drawer_focus);
}

#[test]
fn a_plain_terminal_send_reserves_its_prompt_before_an_identical_card_send() {
    use crate::view::chat::question::screens::recorded::PLAIN_PASTED_MARKER;
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let mut f = Live::new();
    f.turn();
    let text = "word ".repeat(300).trim_end().to_owned();
    for card in [false, true] {
        f.show(WORKING_TOOL);
        assert_eq!(f.pass(SECOND), (Gate::Running, None));
        if card {
            f.chat().paste_card(text.clone());
            let now = f.now;
            AppState::chat_send(f.tab(), now, false);
        } else {
            f.send(&text);
        }
        assert_eq!(f.writes(), paste(&text));
        f.show(PLAIN_PASTED_MARKER);
        f.pass(SECOND / 10);
        assert_eq!(f.writes(), [b"\r".to_vec()]);
    }
    let pane = f.tab().pane.as_mut().unwrap();
    let session = pane.pinned_id().unwrap().to_owned();
    let ranges: Vec<_> = std::iter::once(0..text.len()).collect();
    for offset in [1000, 2000] {
        pane.model.items.insert(
            ItemId { offset, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Prompt {
                    text: format!("{text}\n"),
                    uuid: None,
                    pastes: ranges.clone(),
                    pictures: vec![],
                    synthetic: false,
                    queued: true,
                },
            },
        );
        pane.chat.pair_pastes(&pane.model, Some(&session));
        let cards = pane.chat.take_paired_pastes();
        if offset == 1000 {
            assert!(cards.is_empty(), "the first prompt was sent as plain text");
        } else {
            assert_eq!(cards, [(offset, ranges.clone())]);
        }
    }
}
