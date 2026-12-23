//! Items 23, 24 and 36: a new chat's first message, a session the same process moves to, and
//! the full-screen refusal.
use super::*;
use crate::source::Source;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::view::chat::QUIET;
use crate::view::{handover_transcript, model};

const A: &str = "11111111-0000-0000-0000-000000000000";
const B: &str = "22222222-0000-0000-0000-000000000000";
const C: &str = "33333333-0000-0000-0000-000000000000";

struct Fixture {
    app: AppState,
    root: std::path::PathBuf,
    tab: u64,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(name: &str, source: impl FnOnce(&std::path::Path) -> model::Source) -> Self {
        let root = crate::testing::unique(&format!("cs-identity-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let mut pane = app.new_session_pane(source(&root), root.clone());
        // Demo writes go to the screen and are recorded; the gate is the real one.
        pane.chat.demo = true;
        pane.chat.enabled = true;
        let mut term = Term::empty((60, 12));
        term.feed("\x1b[?2004h❯ ".as_bytes());
        let tab = app.tabs.open(NewTab { label: "Test".into(), color: [0; 3], session: None, account: None }, term);
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);
        Self { app, root, tab }
    }

    fn tab(&mut self) -> &mut Tab {
        self.app.tabs.get_mut(self.tab).unwrap()
    }

    fn chat(&mut self) -> &mut Chat {
        &mut self.tab().pane.as_mut().unwrap().chat
    }

    fn transcript(&self, id: &str, cwd: &std::path::Path) -> std::path::PathBuf {
        let file = handover_transcript(&self.root, &self.root, id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let record = serde_json::json!({ "type": "user", "cwd": cwd }).to_string();
        std::fs::write(&file, format!("{record}\n")).unwrap();
        file
    }

    fn send(&mut self, text: &str, now: Instant) -> Option<&'static str> {
        let chat = self.chat();
        chat.editor.set(text.into());
        chat.last_output = Some(now - QUIET);
        chat.writes.clear();
        AppState::chat_send(self.tab(), now, false);
        let chat = self.chat();
        // A draft that only has to wait is held, not refused.
        let queued = chat.queue.take().is_some();
        assert_eq!(chat.writes.is_empty(), chat.error.is_some() || queued, "{:?}", chat.error);
        if queued { Some(QUEUED) } else { chat.error }
    }
}

/// What `Fixture::send` returns for a draft that was queued.
const QUEUED: &str = "queued";

fn discover(root: &std::path::Path) -> model::Source {
    model::Source::Discover {
        config: root.to_owned(),
        cwd: root.to_owned(),
        started: std::time::UNIX_EPOCH,
        verified: Default::default(),
        beside: None,
    }
}

#[test]
fn a_predicted_transcript_waits_then_names_the_missing_file_and_can_still_load() {
    let mut f = Fixture::new("predicted", |root| model::Source::Predicted(handover_transcript(root, root, A)));
    let file = handover_transcript(&f.root, &f.root, A);
    let pane = f.tab().pane.as_mut().unwrap();
    pane.update_identity(Some(A), false);
    assert!(pane.chat.awaiting_transcript);
    assert!(pane.model.missing_notice.is_none());
    pane.turn_ended();
    assert_eq!(pane.model.missing_notice, Some(format!("Transcript not found: {}", file.display())));
    f.transcript(A, &f.root);
    let pane = f.tab().pane.as_mut().unwrap();
    pane.update_identity(Some(A), false);
    assert!(!pane.chat.awaiting_transcript);
    let end = Instant::now() + std::time::Duration::from_secs(5);
    while !pane.model.loaded {
        assert!(Instant::now() < end);
        pane.model.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
        pane.model.collect();
    }
    assert!(pane.model.missing_notice.is_none() && pane.model.error.is_none());
}

#[test]
fn a_new_chat_sends_its_first_message_before_its_transcript_exists() {
    let mut f = Fixture::new("first", discover);
    let now = Instant::now();
    assert_eq!(f.send("hello", now), Some(Reason::Identity.label()), "no live record yet");
    assert!(f.tab().apply_live_identity(Some(A)));
    let tab = f.tab();
    assert!(!tab.pane.as_ref().unwrap().chat.identity_unverified);
    assert!(tab.pane.as_ref().unwrap().chat.awaiting_transcript);
    assert_eq!(tab.pane.as_ref().unwrap().pinned_id(), Some(A));
    assert!(tab.needs_identity(), "the record does not change when the file appears");
    assert_eq!(tab.resume_id, None, "nothing to resume yet");
    assert_eq!(f.send("hello", now), None, "the first message goes with an ordinary Send");
    assert!(f.chat().writes.last().is_some_and(|w| w == b"\r"));
    assert_eq!(f.send("again", now), Some(QUEUED), "later sends wait for the transcript");
    assert_eq!(blocked(f.tab(), now, Intent::Draft), Some(NO_TRANSCRIPT));
    assert_eq!(f.chat().editor.text, "again");

    // Another session named before the first message's transcript appeared is refused.
    f.tab().apply_live_identity(Some(B));
    assert!(f.chat().identity_unverified);
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(A));
    assert_eq!(f.send("again", now), Some(Reason::Identity.label()));

    let file = f.transcript(A, &f.root.clone());
    assert!(f.tab().apply_live_identity(Some(A)));
    let tab = f.tab();
    let pane = tab.pane.as_ref().unwrap();
    assert!(!pane.chat.identity_unverified && !pane.chat.awaiting_transcript);
    assert_eq!(pane.verified_transcript(), Some(file.as_path()));
    assert!(pane.model.error.is_none());
    assert_eq!(tab.resume_id.as_deref(), Some(A));
    assert!(!tab.needs_identity());
}

#[test]
fn a_new_chat_whose_record_is_missing_or_names_a_foreign_transcript_stays_refused() {
    let mut f = Fixture::new("foreign", discover);
    let now = Instant::now();
    f.tab().apply_live_identity(None);
    assert_eq!(f.send("hello", now), Some(Reason::Identity.label()));
    f.transcript(A, std::path::Path::new(r"C:\somewhere\else"));
    f.tab().apply_live_identity(Some(A));
    assert!(f.chat().identity_unverified && !f.chat().awaiting_transcript);
    assert_eq!(f.send("hello", now), Some(Reason::Identity.label()));
    f.tab().apply_live_identity(Some("not-an-id"));
    assert_eq!(f.send("hello", now), Some(Reason::Identity.label()));
}

#[test]
fn the_same_process_moving_to_another_session_is_followed() {
    let mut f = Fixture::new("follow", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    assert!(f.tab().apply_live_identity(Some(A)));
    let before = f.tab().pane.as_ref().unwrap().model.generation;
    f.chat().editor.set("keep this draft".into());

    // `/clear`: a new ID whose transcript the CLI writes with the next prompt.
    assert!(f.tab().apply_live_identity(Some(B)));
    let tab = f.tab();
    let pane = tab.pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(B));
    assert!(!pane.chat.identity_unverified && pane.chat.awaiting_transcript);
    assert!(pane.model.error.is_none());
    assert!(pane.model.generation >= before);
    assert_eq!(pane.chat.editor.text, "keep this draft");
    assert_eq!(pane.continued, Some((B.to_owned(), A.to_owned())), "a new session continues the old one");
    assert_eq!(tab.resume_id, None);
    let file = f.transcript(B, &root);
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().pane.as_ref().unwrap().verified_transcript(), Some(file.as_path()));
    assert_eq!(f.tab().resume_id.as_deref(), Some(B));

    // `/resume`: an older transcript of this folder is attached as it is.
    f.transcript(A, &root);
    f.tab().pane.as_mut().unwrap().continued = None;
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(A));
    assert!(!f.chat().identity_unverified);
    assert_eq!(f.tab().pane.as_ref().unwrap().continued, None, "an older transcript is another conversation");

    // A transcript that records another folder is a change Switch cannot explain.
    f.transcript(C, std::path::Path::new(r"C:\somewhere\else"));
    f.tab().apply_live_identity(Some(C));
    let pane = f.tab().pane.as_ref().unwrap();
    assert!(pane.chat.identity_unverified);
    assert_eq!(pane.pinned_id(), Some(A));
    assert_eq!(pane.model.error.as_deref(), Some(crate::view::SESSION_CHANGED));
}

/// Owner, 2026-12-04: after an in-place handover (the tab following `/clear`'s new session) the
/// Details panel was often closed, as the new session had nothing to list yet. It stays open on
/// the same tab; a panel that was closed stays closed and is not made a choice.
#[test]
fn following_a_new_session_keeps_the_details_panel_as_it_was() {
    use crate::view::chat::Side;
    let mut f = Fixture::new("follow-panel", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    assert!(f.tab().apply_live_identity(Some(A)));
    // Never drawn: nothing to keep, nothing pinned open.
    assert!(!f.chat().side_hidden && f.chat().layout.side.w <= 0.0);
    assert!(f.tab().apply_live_identity(Some(B)));
    assert_eq!(f.chat().side_choice, None, "a tab never laid out is not pinned open");
    let chat = f.chat();
    chat.side = Side::Files;
    chat.layout.side = mdshared_ui::gfx::Rect::new(500.0, 0.0, 300.0, 400.0);
    f.transcript(C, &root);
    f.tab().apply_live_identity(Some(C));
    let chat = f.chat();
    assert_eq!((chat.side_choice, chat.side_picked), (Some(true), false), "open, the tab left to F47's rule");
    // Closed (and never chosen): it opens by itself again when the new session has a list.
    chat.side_hidden = true;
    chat.side_choice = None;
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.chat().side_choice, None);
}

#[test]
fn a_followed_transcript_needs_a_prompt_written_after_the_follow() {
    let mut chat = Chat::default();
    let mut old = ChatInfo::default();
    old.latest = Some((900, ChatPhase::EndTurn));
    old.prompt = Some(800);
    chat.observe(&old, Instant::now());
    chat.followed(&ChatInfo::default(), 500);
    chat.observe(&ChatInfo::default(), Instant::now());
    let mut info = ChatInfo::default();
    info.latest = Some((400, ChatPhase::EndTurn));
    info.prompt = Some(300);
    chat.observe(&info, Instant::now());
    assert!(!chat.fresh, "an old completion of the resumed transcript is not proof");
    info.latest = Some((700, ChatPhase::EndTurn));
    info.prompt = Some(600);
    chat.observe(&info, Instant::now());
    assert!(chat.fresh);
}

#[test]
fn the_first_prompt_of_a_new_transcript_rearms_chat() {
    let mut chat = Chat { awaiting_transcript: true, ..Chat::default() };
    chat.observe(&ChatInfo::default(), Instant::now());
    chat.watermark_input(&ChatInfo::default(), Some(0));
    let mut info = ChatInfo::default();
    info.latest = Some((300, ChatPhase::Active));
    info.prompt = Some(0);
    chat.observe(&info, Instant::now());
    assert!(chat.fresh);
}

#[test]
fn the_alternate_screen_refusal_names_the_fix_for_a_claude_tab() {
    let mut f = Fixture::new("alternate", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    let now = Instant::now();
    f.tab().term.feed("\x1b[?1049h\x1b[?2004h❯ ".as_bytes());
    assert_eq!(f.send("hello", now), Some(FULLSCREEN));
    assert!(FULLSCREEN.contains("/tui default") && FULLSCREEN.contains("Classic terminal view"));
    f.chat().classic_renderer = true;
    assert_eq!(f.send("hello", now), Some(ALTERNATE), "another full-screen program");
}

#[test]
fn a_message_of_several_lines_keeps_its_breaks_and_waits_for_the_input_line() {
    let mut f = Fixture::new("lines", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.chat().demo_progress = true;
    let now = Instant::now();
    assert_eq!(f.send("first line\nsecond line", now), None);
    let writes = std::mem::take(&mut f.chat().writes);
    assert_eq!(writes, [b"\x1b[200~first line\nsecond line\x1b[201~".to_vec()], "no Enter outside the paste yet");
    assert!(f.chat().waiting().is_some());
    assert!(AppState::advance_submission(f.tab(), now, true));
    assert_eq!(f.chat().writes, [b"\r".to_vec()], "Enter once the input line shows both lines");
    assert!(f.chat().waiting().is_none());

    // The screen never shows it: no Enter, the draft is kept and the terminal is to be checked.
    let mut f = Fixture::new("lines-timeout", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.chat().demo_progress = true;
    f.send("one\ntwo", now);
    f.tab().term.feed("\x1b[2J\x1b[H\x1b[?2004h❯ ".as_bytes());
    f.chat().writes.clear();
    AppState::advance_submission(f.tab(), now + ECHO_TIMEOUT, true);
    assert!(f.chat().writes.is_empty());
    assert_eq!(f.chat().error, Some(LINES_TIMEOUT));
    assert!(f.chat().recovery_notice().is_some());
    assert_eq!(f.chat().editor.text, "one\ntwo");
}

#[test]
fn a_long_paste_goes_where_it_stood_and_enter_waits_for_its_marker() {
    let mut f = Fixture::new("pasted", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.chat().demo_progress = true;
    let now = Instant::now();
    f.chat().editor.set("Look at this: and this".into());
    // Pasted over a selection in the middle of the draft.
    f.chat().editor.move_to("Look at this:".len(), false);
    f.chat().editor.move_to("Look at this: and this".len(), true);
    f.chat().paste_card("\r\nl1\r\nl2\tx\r\nl3\r\nl4\r\n".into());
    f.chat().last_output = Some(now - QUIET);
    f.chat().writes.clear();
    AppState::chat_send(f.tab(), now, false);
    assert_eq!(f.chat().error, None);
    let writes = std::mem::take(&mut f.chat().writes);
    assert_eq!(
        writes,
        [[b"\x1b[200~Look at this:\x1b[201~".to_vec(), b"\x1b[200~\r\nl1\r\nl2\tx\r\nl3\r\nl4\r\n\x1b[201~".to_vec()]
            .concat()]
    );
    assert!(f.chat().waiting().is_some(), "Enter waits for the input to show the paste's marker");
    assert!(AppState::advance_submission(f.tab(), now, true));
    assert_eq!(f.chat().writes, [b"\r".to_vec()]);
    assert!(f.chat().waiting().is_none() && !f.chat().pasted() && f.chat().editor.text.is_empty());
}

#[test]
fn a_pasted_message_is_not_given_up_while_the_window_takes_no_writes() {
    // Pasted just before the window is minimized: Enter cannot go, and the five seconds for the
    // input line to show the text do not pass meanwhile (the text would be left on the input).
    let mut f = Fixture::new("lines-held", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.chat().demo_progress = true;
    let now = Instant::now();
    assert_eq!(f.send("first line\nsecond line", now), None);
    f.chat().writes.clear();
    AppState::advance_submission(f.tab(), now, false);
    AppState::advance_submission(f.tab(), now + ECHO_TIMEOUT * 100, false);
    assert!(f.chat().error.is_none() && f.chat().waiting().is_some() && f.chat().writes.is_empty());
    assert!(AppState::advance_submission(f.tab(), now + ECHO_TIMEOUT * 100, true));
    assert_eq!(f.chat().writes, [b"\r".to_vec()], "back: entered, not timed out");
    assert!(f.chat().waiting().is_none() && f.chat().error.is_none());
}

#[test]
fn a_message_of_numbered_lines_is_entered_once_the_input_shows_it() {
    // `❯ 1. fix a` under the input box's rule is the input, not a menu's highlighted choice: read
    // as a menu row, the echo never showed, and the text was left on the CLI's input.
    let mut f = Fixture::new("numbered-lines", discover);
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.chat().demo_progress = true;
    let now = Instant::now();
    f.send("1. fix a\n2. fix b", now);
    let rule = "─".repeat(20);
    let screen = format!("\x1b[2J\x1b[H\x1b[?2004h{rule}\r\n❯ 1. fix a\r\n  2. fix b\r\n{rule}\x1b[3;12H");
    f.tab().term.feed(screen.as_bytes());
    f.chat().writes.clear();
    assert!(AppState::advance_submission(f.tab(), now, true));
    assert_eq!(f.chat().writes, [b"\r".to_vec()], "Enter once the input shows both lines");
    assert!(f.chat().error.is_none() && f.chat().waiting().is_none());
}

#[test]
fn a_followed_session_links_only_to_a_verified_one() {
    // A new chat whose transcript was never written: `/clear` moves on, but no parent is recorded.
    let mut f = Fixture::new("link-awaiting", discover);
    assert!(f.tab().apply_live_identity(Some(A)));
    assert!(f.chat().awaiting_transcript);
    f.tab().apply_live_identity(Some(B));
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(B));
    assert_eq!(pane.continued, None, "A never existed");

    // A tab refused for its session: the next one is not linked to the session it had left.
    let mut f = Fixture::new("link-refused", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(None);
    assert!(f.chat().identity_unverified);
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().pane.as_ref().unwrap().continued, None);

    // Attached and verified: linked, as before.
    let mut f = Fixture::new("link-verified", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().pane.as_ref().unwrap().continued, Some((B.to_owned(), A.to_owned())));
}

#[test]
fn a_command_that_may_start_a_turn_counts_as_a_new_chats_first_send() {
    for (line, starts) in [("/effort high", false), ("/review", true)] {
        let mut f = Fixture::new(if starts { "first-cmd-turn" } else { "first-cmd-local" }, discover);
        assert!(f.tab().apply_live_identity(Some(A)));
        let now = Instant::now();
        f.chat().last_output = Some(now - QUIET);
        AppState::submit_slash(f.tab(), now, line, false);
        assert!(AppState::advance_submission(f.tab(), now, true), "{:?}", f.chat().error);
        assert!(f.chat().writes.last().is_some_and(|w| w == b"\r"), "{line} was entered");
        assert_eq!(f.chat().first_sent, starts, "{line}");
        let expected = if starts { Some(QUEUED) } else { None };
        assert_eq!(f.send("hello", now), expected, "{line}");
    }
}

#[test]
fn a_confirmed_command_rechecks_the_session_right_before_writing() {
    let mut f = Fixture::new("confirm-recheck", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.tab().apply_live_identity(Some(A));
    f.tab().session = Some(A.to_owned());
    let now = Instant::now();
    f.chat().last_output = Some(now - QUIET);
    f.app.tabs.active = Some(f.tab);

    // The session records now name another session (a /clear typed meanwhile), while the tab's
    // last poll still says A: the command is refused.
    f.tab().resume_id = Some(B.to_owned());
    f.app.chat_confirm_slash(now, f.tab, Some(A.to_owned()), "/rename Parser work", false);
    assert!(f.chat().writes.is_empty());
    assert!(f.chat().error.is_some_and(|e| e.contains("session changed")));

    f.tab().resume_id = Some(A.to_owned());
    f.chat().error = None;
    f.app.chat_confirm_slash(now, f.tab, Some(A.to_owned()), "/rename Parser work", false);
    assert!(!f.chat().writes.is_empty(), "{:?}", f.chat().error);
}

/// Item 80: `/fork` (Claude Code 2.1.332) moves the terminal to a new session, ends the transcript
/// it leaves with a `continued-in` record naming it, and writes the new transcript (a copy of the
/// conversation) only with the next message. Chat follows that record whether or not the live
/// record moves.
#[test]
fn a_fork_is_followed_by_the_record_it_leaves_in_the_transcript() {
    let mut f = Fixture::new("fork", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let old = f.transcript(A, &root);
    let continued = serde_json::json!({"type":"continued-in","sessionId":A,"continuedInSessionId":B});
    let mut file = std::fs::OpenOptions::new().append(true).open(&old).unwrap();
    std::io::Write::write_all(&mut file, format!("{continued}\n").as_bytes()).unwrap();
    assert!(f.tab().apply_live_identity(Some(A)));
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.poll();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.model.chat.continued_in.is_none() && Instant::now() < deadline {
        pane.model.collect();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(pane.model.chat.continued_in.as_deref(), Some(B));

    assert!(f.tab().follow_continuation());
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(B));
    assert!(
        !pane.chat.identity_unverified && pane.chat.awaiting_transcript,
        "its transcript comes with the next message"
    );
    assert_eq!(pane.continued, Some((B.to_owned(), A.to_owned())), "the fork continues the conversation");
    assert!(!f.tab().follow_continuation(), "followed once");

    // The live record still naming the session the fork left does not take the pane back.
    f.tab().apply_live_identity(Some(A));
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(B));
    assert!(pane.model.error.is_none());

    // The next message writes the new transcript, which is attached.
    let new = f.transcript(B, &root);
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.tab().pane.as_ref().unwrap().verified_transcript(), Some(new.as_path()));
    assert_eq!(f.tab().resume_id.as_deref(), Some(B));
    // The record moving to it changes nothing; a third session is followed as before.
    assert!(!f.tab().apply_live_identity(Some(B)));
    f.tab().apply_live_identity(Some(C));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(C));
    // After that, the old session in the record is the terminal going back to it (`/resume`).
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(A));
    assert_eq!(f.tab().resume_id.as_deref(), Some(A), "the running-session guard sees the old session");
}

/// Review V3-N4: the memory look reads a hidden tab's transcript, so the shown tab's read later
/// finds nothing new in it; a `continued-in` record that arrived while the tab was hidden is
/// followed by the look itself.
#[test]
fn a_fork_recorded_while_the_tab_was_hidden_is_followed_by_the_memory_look() {
    let mut f = Fixture::new("fork-hidden", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let old = f.transcript(A, &root);
    assert!(f.tab().apply_live_identity(Some(A)));
    f.app.tabs.active = None;
    let continued = serde_json::json!({"type":"continued-in","sessionId":A,"continuedInSessionId":B});
    let mut file = std::fs::OpenOptions::new().append(true).open(&old).unwrap();
    std::io::Write::write_all(&mut file, format!("{continued}\n").as_bytes()).unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while f.tab().pane.as_ref().unwrap().pinned_id() != Some(B) {
        assert!(Instant::now() < deadline, "never followed");
        f.app.memory_due(Instant::now(), false);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(f.tab().pane.as_ref().unwrap().continued, Some((B.to_owned(), A.to_owned())));
}

/// Item 80 review: once the record names the session gone on in, the mapping from the old one ends,
/// so a later `/resume` of the old session is followed.
#[test]
fn a_return_to_the_session_a_fork_left_is_followed_once_the_record_caught_up() {
    let mut f = Fixture::new("fork-back", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let old = f.transcript(A, &root);
    let continued = serde_json::json!({"type":"continued-in","sessionId":A,"continuedInSessionId":B});
    let mut file = std::fs::OpenOptions::new().append(true).open(&old).unwrap();
    std::io::Write::write_all(
        &mut file,
        format!(
            "{continued}
"
        )
        .as_bytes(),
    )
    .unwrap();
    assert!(f.tab().apply_live_identity(Some(A)));
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.poll();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.model.chat.continued_in.is_none() && Instant::now() < deadline {
        pane.model.collect();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(f.tab().follow_continuation());
    f.transcript(B, &root);
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(B), "the record has not caught up yet");
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().resume_id.as_deref(), Some(B));
    // `/resume` of the old session: followed, and the tab names it.
    f.tab().apply_live_identity(Some(A));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(A));
    assert_eq!(f.tab().session.as_deref(), Some(A));
    assert_eq!(f.tab().resume_id.as_deref(), Some(A));
}

#[test]
fn a_continuation_is_not_followed_while_the_live_record_names_another_session() {
    let mut f = Fixture::new("fork-other", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let old = f.transcript(A, &root);
    let continued = serde_json::json!({"type":"continued-in","sessionId":A,"continuedInSessionId":B});
    let mut file = std::fs::OpenOptions::new().append(true).open(&old).unwrap();
    std::io::Write::write_all(&mut file, format!("{continued}\n").as_bytes()).unwrap();
    assert!(f.tab().apply_live_identity(Some(A)));
    let pane = f.tab().pane.as_mut().unwrap();
    pane.model.poll();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.model.chat.continued_in.is_none() && Instant::now() < deadline {
        pane.model.collect();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The tab's record already names a third session (pinned once it is followed).
    f.tab().session = Some(C.to_owned());
    assert!(!f.tab().follow_continuation());
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(A));
}

/// Item 80 with what Claude Code 2.1.332 recorded (`recorder compat`, script `fork`): the terminal
/// stays in its session and the fork is a background session whose transcript (a copy of the
/// conversation) appears beside it, newer. The tab keeps its session and reads the next turn.
#[test]
fn after_a_recorded_fork_the_tab_keeps_its_session_and_reads_the_next_turn() {
    const TAB_ID: &str = "b251c8e6-184e-48ea-a1db-c43a9618612d";
    const COPY_ID: &str = "d356e845-f0ad-412a-a14a-bd7e652ebc66";
    let fixture = |id: &str| {
        let path =
            format!("{}/../../crates/core/src/transcript/fixtures/fork-2.1.332/{id}.jsonl", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).unwrap()
    };
    let (tab, copy) = (fixture(TAB_ID), fixture(COPY_ID));
    let mut f = Fixture::new("fork-recorded", |root| model::Source::File(handover_transcript(root, root, TAB_ID)));
    let root = f.root.clone();
    let path = handover_transcript(&root, &root, TAB_ID);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let fork = tab[..tab.find("<command-name>/fork").unwrap()].rfind('\n').unwrap() + 1;
    std::fs::write(&path, &tab[..fork]).unwrap();
    assert!(f.tab().apply_live_identity(Some(TAB_ID)));
    let prompts = |f: &mut Fixture, want: usize| {
        let pane = f.tab().pane.as_mut().unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let count = |pane: &crate::view::Pane| {
            pane.model
                .items
                .values()
                .filter(|i| matches!(i.kind, claude_switch_core::transcript::ItemKind::Prompt { .. }))
                .count()
        };
        pane.model.poll();
        while count(pane) < want && Instant::now() < deadline {
            pane.model.collect();
            std::thread::sleep(std::time::Duration::from_millis(10));
            pane.model.poll();
        }
        count(pane)
    };
    assert_eq!(prompts(&mut f, 1), 1);

    // `/fork`: its records in the tab's transcript, and the background copy beside it.
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, &tab.as_bytes()[fork..]).unwrap();
    std::fs::write(handover_transcript(&root, &root, COPY_ID), &copy).unwrap();
    // The live record goes on naming the tab's session.
    f.tab().apply_live_identity(Some(TAB_ID));
    assert!(!f.tab().follow_continuation(), "2.1.332 writes no continued-in");
    assert_eq!(prompts(&mut f, 2), 2, "the turn after the fork is read");
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(TAB_ID));
    assert_eq!(pane.verified_transcript(), Some(path.as_path()));
    assert!(!pane.chat.identity_unverified && pane.model.error.is_none());
    assert_eq!(f.tab().resume_id.as_deref(), Some(TAB_ID));
}

/// Verification V2-N2 (2026-12-01): `/resume` away and back in one process keeps the point where
/// the process first attached to the session, so a background shell it launched there still
/// counts as its own (and holds a reminder and the idle sleep) instead of a gone process's.
#[test]
fn a_resume_away_and_back_keeps_where_the_process_first_attached() {
    let mut f = Fixture::new("resume-back", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let a = f.transcript(A, &root);
    let grow = |file: &std::path::Path| {
        let mut log = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        std::io::Write::write_all(&mut log, b"{\"type\":\"user\"}\n").unwrap();
    };
    let first = std::fs::metadata(&a).unwrap().len();
    f.tab().pane.as_mut().unwrap().launched_at(A, first);
    grow(&a);
    assert!(f.tab().apply_live_identity(Some(A)));
    assert_eq!(f.tab().pane.as_ref().unwrap().attached_at(), Some(first), "from the launch, not the first read");
    // A shell launched now, then `/resume` to B and back to A after more of A was written.
    grow(&a);
    f.transcript(B, &root);
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(B));
    let at_b = f.tab().pane.as_ref().unwrap().attached_at();
    assert!(at_b.is_some_and(|at| at > 0), "B from where this process found it");
    grow(&a);
    f.tab().apply_live_identity(Some(A));
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.pinned_id(), Some(A));
    assert_eq!(pane.attached_at(), Some(first), "A from where this process first attached");
}

/// Review (2026-12-17): a `/resume` in a running process into a session another process left a
/// model call open in (that process crashed) does not make the call this process's: a call counts
/// from when this process attached to the session, not from when it started. A `/resume` away and
/// back keeps its first time.
#[test]
fn a_resume_into_another_process_session_does_not_inherit_its_open_call() {
    use crate::view::agent_status::State;
    use claude_switch_core::transcript::Subagent;
    let mut f = Fixture::new("resume-call", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.transcript(B, &root);
    let now = claude_switch_core::usage::now_ms() as i64;
    let started = now - 20 * 60_000;
    f.tab().term.started_ms = started;
    f.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let state = |f: &mut Fixture, sent: i64| {
        let tab = f.tab();
        let pane = tab.pane.as_mut().unwrap();
        pane.sync_parent(&tab.term);
        let agent = Subagent { id: "scout".into(), request_ms: Some(sent), ..Default::default() };
        pane.model.agent_status(&agent).state
    };
    assert!(f.tab().apply_live_identity(Some(A)));
    assert_eq!(state(&mut f, now - 10 * 60_000), State::Running, "sent by this process, in its own session");
    // Another process sent it in B ten minutes ago and crashed; this one resumes B now.
    f.tab().apply_live_identity(Some(B));
    assert_eq!(f.tab().pane.as_ref().unwrap().pinned_id(), Some(B));
    assert_eq!(state(&mut f, now - 10 * 60_000), State::Unknown, "another process's call");
    assert_eq!(state(&mut f, claude_switch_core::usage::now_ms() as i64 + 1_000), State::Running);
    // Back to A: its own from its start.
    f.tab().apply_live_identity(Some(A));
    assert_eq!(state(&mut f, now - 10 * 60_000), State::Running);
}

/// Re-check of 94c80dfa (2026-12-17). Only a model call is cut at a `/resume`: an MCP task this
/// process started before it, which the background journal carries into the session it moved to
/// with its start, still runs. A call made after the live record was last seen naming the old
/// session may be this process's own (the move came after that look), so it counts. And a stop
/// the agent list showed in a session stands after a `/resume` away and back.
#[test]
fn a_resume_cuts_only_older_model_calls_and_keeps_the_stops_seen() {
    use crate::view::agent_status::{Listed, State};
    use claude_switch_core::transcript::{ItemId, McpStatus, McpTask, Subagent};
    let mut f = Fixture::new("resume-carry", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.transcript(B, &root);
    let started = claude_switch_core::usage::now_ms() as i64 - 20 * 60_000;
    f.tab().term.started_ms = started;
    f.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let sync = |f: &mut Fixture| {
        let tab = f.tab();
        tab.pane.as_mut().unwrap().sync_parent(&tab.term);
    };
    assert!(f.tab().apply_live_identity(Some(A)));
    // Sent after the last look that named A, before the move to B was seen.
    let sent = claude_switch_core::usage::now_ms() as i64;
    std::thread::sleep(std::time::Duration::from_millis(20));
    f.tab().apply_live_identity(Some(B));
    sync(&mut f);
    let task = McpTask {
        tool: ItemId { offset: 0, block: 0 },
        id: "t".into(),
        job: "j".into(),
        name: "server/tool".into(),
        worker_call: None,
        worker_launch: false,
        status: McpStatus::Running,
        start_ms: Some(started + 60_000),
        end_ms: None,
        summary: None,
        result: None,
        expires_ms: None,
    };
    let pane = f.tab().pane.as_mut().unwrap();
    assert!(pane.model.mcp_running(&task), "carried work keeps the process's start");
    let scout = Subagent { id: "scout".into(), request_ms: Some(sent), ..Default::default() };
    assert_eq!(pane.model.agent_status(&scout).state, State::Running, "made in the window before the move was seen");
    // The list shows it stopped, then its row is cleared; away to A and back to B.
    pane.model.agents.push(scout.clone());
    pane.model.set_listed([("scout".into(), Listed::Stopped)].into());
    pane.model.set_listed(Default::default());
    assert_eq!(pane.model.agent_status(&scout).state, State::Stopped);
    f.tab().apply_live_identity(Some(A));
    f.tab().apply_live_identity(Some(B));
    sync(&mut f);
    let pane = f.tab().pane.as_ref().unwrap();
    assert_eq!(pane.model.agent_status(&scout).state, State::Stopped, "the stop seen in B stands");
}

/// Re-check of a2bc7d4c (2026-12-17): another tab's identity check re-identifies this tab from
/// the merged records, where this tab's record is still the one read before it moved on. That
/// old read does not move the time the move to another session is dated from, so a model call
/// this process made after the read, before the move was found, still counts.
#[test]
fn an_old_read_of_the_record_does_not_move_the_resume_cutoff() {
    use crate::view::agent_status::State;
    use claude_switch_core::transcript::Subagent;
    let mut f = Fixture::new("resume-stale", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    f.transcript(A, &root);
    f.transcript(B, &root);
    f.tab().term.started_ms = claude_switch_core::usage::now_ms() as i64 - 20 * 60_000;
    f.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
    let read = claude_switch_core::usage::now_ms() as i64;
    assert!(f.tab().apply_live_identity_seen(Some(A), Some(read)));
    pause();
    let sent = claude_switch_core::usage::now_ms() as i64;
    pause();
    f.tab().apply_live_identity_seen(Some(A), Some(read));
    pause();
    f.tab().apply_live_identity_seen(Some(B), Some(claude_switch_core::usage::now_ms() as i64));
    let tab = f.tab();
    let pane = tab.pane.as_mut().unwrap();
    assert_eq!(pane.pinned_id(), Some(B));
    pane.sync_parent(&tab.term);
    let scout = Subagent { id: "scout".into(), request_ms: Some(sent), ..Default::default() };
    assert_eq!(pane.model.agent_status(&scout).state, State::Running);
}

/// Verification round 2, V2-N2: a new chat whose first verified read comes after its first turn
/// was written takes its session from the start, not from the file's length then.
#[test]
fn a_new_chat_read_late_is_its_own_from_the_start() {
    let mut f = Fixture::new("new-late", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let a = f.transcript(A, &root);
    assert!(std::fs::metadata(&a).unwrap().len() > 0);
    f.tab().pane.as_mut().unwrap().launched_new();
    assert!(f.tab().apply_live_identity(Some(A)));
    assert_eq!(f.tab().pane.as_ref().unwrap().attached_at(), Some(0));
    // A later session of the same process is judged as before.
    f.transcript(B, &root);
    f.tab().apply_live_identity(Some(B));
    assert!(f.tab().pane.as_ref().unwrap().attached_at().is_some_and(|at| at > 0));
}
/// Round 3, R3-N1: a new chat that `/resume`s an old session before its first verified read
/// takes that session from its launch on, not from the start, so a shell an earlier process left
/// "running" there does not read as this process's.
#[test]
fn a_new_chat_that_resumed_an_old_session_takes_it_from_the_launch() {
    let mut f = Fixture::new("new-resumed", |root| model::Source::File(handover_transcript(root, root, A)));
    let root = f.root.clone();
    let a = f.transcript(A, &root);
    let mut log = std::fs::OpenOptions::new().append(true).open(&a).unwrap();
    std::io::Write::write_all(&mut log, b"{\"type\":\"user\",\"timestamp\":\"2020-01-01T00:00:00Z\"}\n").unwrap();
    let old = std::fs::metadata(&a).unwrap().len();
    f.tab().pane.as_mut().unwrap().launched_new();
    // The process's own first turn in the resumed session comes before the first read.
    std::io::Write::write_all(&mut log, b"{\"type\":\"user\",\"timestamp\":\"2099-01-01T00:00:00Z\"}\n").unwrap();
    assert!(f.tab().apply_live_identity(Some(A)));
    assert_eq!(f.tab().pane.as_ref().unwrap().attached_at(), Some(old));
}

#[test]
fn clear_carries_a_monitor_into_shells_and_the_waiting_goal_until_a_report() {
    use crate::view::agent_status::Parent;
    use crate::view::chat::goal::{monitor_may_wake, running_monitors};
    use claude_switch_core::goal::{Facts, Goal, Signal, Step};
    use claude_switch_core::transcript::ShellStatus;
    use serde_json::json;
    use std::io::Write;
    use std::time::Duration;

    let mut f = Fixture::new("clear-monitor", discover);
    let old = f.transcript(A, &f.root);
    f.tab().apply_live_identity(Some(A));
    let mut out = std::fs::OpenOptions::new().append(true).open(old).unwrap();
    for record in [
        json!({"type":"assistant","timestamp":"2026-12-03T09:24:06Z","message":{"content":[
            {"type":"tool_use","id":"watch","name":"Monitor","input":{"description":"macOS CI"}}]}}),
        json!({"type":"user","toolUseResult":{"taskId":"batch","persistent":true},"message":{"content":[
            {"type":"tool_result","tool_use_id":"watch","content":"Monitor started (task batch, persistent)"}]}}),
    ] {
        writeln!(out, "{record}").unwrap();
    }

    // Follow the live /clear identity through its missing transcript and first write.
    f.tab().apply_live_identity(Some(B));
    let wait_state = |tab: &mut Tab, state| {
        let pane = tab.pane.as_mut().unwrap();
        pane.model.set_agent_parent(Parent::Running(0));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            pane.model.poll();
            pane.model.collect();
            if !pane.model.awaiting_monitors && pane.model.shells.first().is_some_and(|row| row.status == state) {
                assert_eq!(pane.model.shells.len(), 1);
                assert_eq!(pane.model.shells[0].command, "macOS CI");
                assert_eq!(pane.model.running.shells, running_monitors(pane));
                assert_eq!(running_monitors(pane), usize::from(state == ShellStatus::Running));
                return monitor_may_wake(pane);
            }
            assert!(Instant::now() < deadline, "monitor rows: {:?}", pane.model.shells);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!(wait_state(f.tab(), ShellStatus::Running));
    assert!(!f.tab().pane.as_ref().unwrap().model.loaded, "the new transcript is still missing");
    let next = f.transcript(B, &f.root);
    f.tab().apply_live_identity(Some(B));

    // A new process attached to B has no monitor from A to hand to a later session.
    let mut restarted = f.tab().auto.relaunched(true, false);
    assert!(restarted.attach(B, || 0, Some(&next), false).is_none());
    let source = restarted.attach(C, || 0, None, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(carry) = source.settled() {
            assert!(carry.unreported_rows(0).is_empty());
            break;
        }
        assert!(Instant::now() < deadline);
    }

    let now = Instant::now();
    let mut goal = Goal::new("Finish CI", A, 0, 0).unwrap().carried(B, None).unwrap();
    goal.sent(1, 0);
    let mut facts = Facts {
        session: Some(B),
        loaded: true,
        settled: true,
        idle: true,
        wait_minutes: 30,
        monitored: wait_state(f.tab(), ShellStatus::Running),
        limit: 5,
        nudge_prompt: Some(2),
        ended: Some(3),
        reminder_answer: true,
        signal: Some(Signal::Waiting("CI".into())),
        ..Default::default()
    };
    assert_eq!(goal.step(&facts, now), Step::Changed);
    assert_eq!(goal.status, claude_switch_core::goal::Status::Waiting(3));
    let ordinary = now + Duration::from_secs(30 * 60);
    facts.wall += 30 * 60;
    assert_eq!(goal.step(&facts, ordinary), Step::Wait);
    let mut out = std::fs::OpenOptions::new().append(true).open(next).unwrap();
    writeln!(out, r#"{{"type":"system","subtype":"task_notification","task_id":"batch","status":"completed"}}"#)
        .unwrap();
    facts.monitored = wait_state(f.tab(), ShellStatus::Finished(None));
    assert_eq!(goal.step(&facts, ordinary), Step::Send);
}
