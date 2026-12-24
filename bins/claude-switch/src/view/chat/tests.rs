use super::submission::send_bytes;
use super::*;
use crate::view::model;
use mdshared_term::{Key, Mods, Screen, input};
use mdshared_ui::gfx::Rect;

fn ready() -> Signals<'static> {
    Signals {
        phase: Some(ChatPhase::EndTurn),
        fresh: true,
        pending_for: None,
        quiet_for: QUIET,
        title: "",
        bell: false,
        slash: false,
        ended: false,
        bracketed: true,
        alternate: false,
        idle: false,
        working: false,
        typed: false,
        resting: false,
        polling: false,
    }
}

#[test]
fn a_wait_for_a_code_mode_script_is_no_wait_for_the_user() {
    let silent = Signals { phase: Some(ChatPhase::Active), quiet_for: TOOL_WAIT, ..ready() };
    assert_eq!(assess(silent), (Gate::Check, Some(Reason::Tool)));
    assert_eq!(assess(Signals { polling: true, ..silent }), (Gate::Running, None));
    let call = Signals { pending_for: Some(TOOL_WAIT), polling: true, ..silent };
    assert_eq!(assess(call), (Gate::Running, None));
}

#[test]
fn readiness_requires_explicit_fresh_completion_and_paste_mode() {
    let base = ready();
    assert_eq!(assess(base), (Gate::Ready, None));
    for changed in [
        Signals { fresh: false, ..base },
        Signals { phase: None, title: "Claude Code — Idle", ..base },
        Signals { phase: Some(ChatPhase::Unknown), ..base },
        Signals { quiet_for: QUIET - Duration::from_millis(1), ..base },
        Signals { bracketed: false, ..base },
        Signals { alternate: true, ..base },
    ] {
        assert_eq!(assess(changed), (Gate::Check, None));
    }
    assert_eq!(assess(Signals { phase: Some(ChatPhase::Active), ..base }), (Gate::Running, None));
}

#[test]
fn forced_send_keeps_the_draft_while_an_interaction_is_pending() {
    use crate::{source::Source, state::AppState};
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    app.start_demo_session();
    let tab = app.tabs.shown_mut().unwrap();
    for bell in [true, false] {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.editor.set("Keep this draft".into());
        chat.bell = bell;
        chat.slash = !bell;
        for force in [false, true] {
            AppState::chat_send(tab, Instant::now(), force);
            assert_eq!(tab.pane.as_ref().unwrap().chat.editor.text, "Keep this draft");
        }
    }
}

#[test]
fn a_visible_permission_question_vetoes_fresh_completion() {
    use crate::{source::Source, state::AppState};
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    app.start_demo_session();
    let tab = app.tabs.shown_mut().unwrap();
    tab.term = crate::term::Term::empty((60, 20));
    tab.term.feed(b"\x1b[?2004hDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel");
    let now = Instant::now();
    let pane = tab.pane.as_mut().unwrap();
    pane.chat.fresh = true;
    pane.chat.last_output = Some(now - QUIET);
    pane.chat.editor.set("Keep this draft".into());
    pane.model.chat.latest = Some((100, ChatPhase::EndTurn));
    assert_eq!(pane.chat.decision(&pane.model.chat, &tab.term, "", now), (Gate::Check, Some(Reason::Permission)));
    for force in [false, true] {
        AppState::chat_send(tab, now, force);
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert_eq!(chat.error, Some(Reason::Permission.label()));
        assert_eq!(chat.editor.text, "Keep this draft");
    }
    tab.term.feed("\r\n```\r\n\r\n❯ ".as_bytes());
    let pane = tab.pane.as_ref().unwrap();
    assert_eq!(pane.chat.decision(&pane.model.chat, &tab.term, "", now), (Gate::Ready, None));
}

#[test]
fn real_pane_vetoes_both_send_paths_until_its_identity_is_verified() {
    use crate::{source::Source, state::AppState, tabs::NewTab, term::Term};
    let scratch = crate::testing::Scratch::new("cs-real-chat-identity");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let roots = claude_switch_core::Roots { home: root.clone(), appdata: root.clone() };
    let mut app = AppState::new(Source::Real(roots), Some(false), Default::default());
    let id = "11111111-0000-0000-0000-000000000000";
    let mut pane = app.new_session_pane(model::Source::File(root.join(format!("{id}.jsonl"))), root.clone());
    pane.chat.editor.set("Do not send yet".into());
    let mut term = Term::empty((60, 20));
    term.feed(b"\x1b[?2004h");
    let tab_id =
        app.tabs.open(NewTab { label: "Test".into(), color: [0; 3], session: Some(id.into()), account: None }, term);
    let tab = app.tabs.get_mut(tab_id).unwrap();
    tab.pane = Some(pane);
    for found in [None, Some("22222222-0000-0000-0000-000000000000")] {
        for force in [false, true] {
            AppState::chat_send(tab, Instant::now(), force);
            let chat = &tab.pane.as_ref().unwrap().chat;
            assert_eq!(chat.error, Some(Reason::Identity.label()));
            assert_eq!(chat.editor.text, "Do not send yet");
        }
        tab.apply_live_identity(found);
    }
    assert!(tab.needs_identity());
    assert!(tab.apply_live_identity(Some(id)));
    assert!(!tab.needs_identity());
    assert_eq!(tab.pane.as_ref().unwrap().chat.editor.text, "Do not send yet");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn direct_input_watermark_uses_cached_discovery_path_without_rereading_head() {
    use crate::{source::Source, state::AppState};
    let id = "11111111-0000-0000-0000-000000000000";
    let scratch = crate::testing::Scratch::new("cs-chat-watermark");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let file = crate::view::handover_transcript(&root, &root, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"{}\n").unwrap();
    let source = model::Source::Discover {
        config: root.clone(),
        cwd: root.clone(),
        started: std::time::UNIX_EPOCH,
        verified: Default::default(),
        beside: None,
    };
    let app = AppState::new(Source::Demo, None, Default::default());
    let mut pane = app.new_session_pane(source, root.clone());
    assert!(pane.update_identity(Some(id), false));
    let conflicting = b"{\"cwd\":\"different\"}\n";
    std::fs::write(&file, conflicting).unwrap();
    assert!(pane.transcript_source.find_file().is_none(), "fresh discovery would reread and reject the changed head");
    pane.note_terminal_input();
    assert_eq!(pane.chat.input_floor, Some(conflicting.len() as u64));
    pane.update_identity(None, false);
    pane.note_terminal_input();
    assert_eq!(pane.chat.input_floor, Some(u64::MAX));
    std::fs::remove_dir_all(root).unwrap();
}

/// The owner's "turkish english sfera" (2026-12-07): the session's transcript is in the project
/// folder of `Sfera`, while the tab, and so Claude Code, runs in `Sfera\1031774`, the folder its
/// records last name. After `/clear` Claude Code writes the new session in the project folder of
/// the folder it runs in. The pane refused to follow it (the old transcript's folder is not the
/// tab's folder's), so the tab stayed "could not be verified" and three in-place handovers stopped
/// with an empty session. It follows now, finds the new transcript there or, as well, beside the
/// old one, and never in a third project folder.
#[test]
fn a_clear_is_followed_when_the_tab_runs_in_a_subfolder_of_the_sessions_project() {
    use crate::{source::Source, state::AppState};
    const OLD: &str = "4636d0f5-0000-4000-8000-000000000001";
    const NEW: &str = "a22bed69-0000-4000-8000-000000000002";
    const BESIDE: &str = "2e251efa-0000-4000-8000-000000000003";
    let scratch = crate::testing::Scratch::new("cs-follow-subfolder");
    let config = scratch.to_path_buf();
    let top = config.join("Sfera");
    let sub = top.join("1031774");
    std::fs::create_dir_all(&sub).unwrap();
    let record = |cwd: &std::path::Path, id: &str, text: &str| {
        let v = serde_json::json!({"type": "user", "cwd": cwd.to_string_lossy(), "sessionId": id,
            "message": {"role": "user", "content": text}});
        format!("{v}\n")
    };
    let old = crate::view::handover_transcript(&config, &top, OLD);
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, record(&sub, OLD, "work")).unwrap();
    let app = AppState::new(Source::Demo, None, Default::default());
    let mut pane = app.new_session_pane(model::Source::File(old.clone()), sub.clone());
    pane.update_identity(Some(OLD), false);
    assert_eq!(pane.verified_transcript(), Some(old.as_path()));

    pane.update_identity(Some(NEW), true);
    assert_eq!(pane.pinned_id(), Some(NEW), "the tab follows /clear");
    assert!(!pane.chat.identity_unverified && pane.chat.awaiting_transcript, "until Claude Code writes it");
    assert!(pane.continued.as_ref().is_some_and(|(new, old)| new == NEW && old == OLD));
    let new = crate::view::handover_transcript(&config, &sub, NEW);
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&new, record(&sub, NEW, "<command-name>/clear</command-name>")).unwrap();
    pane.update_identity(Some(NEW), true);
    assert_eq!(pane.verified_transcript(), Some(new.as_path()), "the tab's folder's project");
    assert!(!pane.chat.identity_unverified && !pane.chat.awaiting_transcript);

    // A second /clear whose transcript is written beside the session's first one.
    pane.update_identity(Some(BESIDE), true);
    assert!(pane.chat.awaiting_transcript);
    let beside = crate::view::handover_transcript(&config, &top, BESIDE);
    std::fs::write(&beside, record(&top, BESIDE, "<command-name>/clear</command-name>")).unwrap();
    pane.update_identity(Some(BESIDE), true);
    assert_eq!(pane.verified_transcript(), Some(beside.as_path()), "beside the session it came from");

    // Not in some third project folder: that is no transcript of this tab's.
    std::fs::remove_file(&new).unwrap();
    let mut elsewhere = app.new_session_pane(model::Source::File(old.clone()), sub.clone());
    elsewhere.update_identity(Some(OLD), false);
    elsewhere.update_identity(Some(NEW), true);
    let other = config.join("Other");
    let third = crate::view::handover_transcript(&config, &other, NEW);
    std::fs::create_dir_all(third.parent().unwrap()).unwrap();
    std::fs::write(&third, record(&other, NEW, "x")).unwrap();
    elsewhere.update_identity(Some(NEW), true);
    assert!(elsewhere.verified_transcript().is_none() && elsewhere.chat.awaiting_transcript);
    std::fs::remove_dir_all(config).unwrap();
}

#[test]
fn a_tool_needs_both_age_and_quiet_to_open_the_drawer() {
    let base = ready();
    let age = Some(TOOL_WAIT);
    assert_eq!(assess(Signals { pending_for: age, ..base }), (Gate::Check, Some(Reason::Tool)));
    for changed in [
        Signals { pending_for: Some(TOOL_WAIT - Duration::from_millis(1)), ..base },
        Signals { pending_for: age, quiet_for: Duration::ZERO, ..base },
    ] {
        assert_eq!(assess(changed), (Gate::Running, None));
    }
    assert_eq!(assess(Signals { slash: true, ..base }), (Gate::Check, Some(Reason::Slash)));
    assert_eq!(assess(Signals { ended: true, bell: true, ..base }), (Gate::Ended, Some(Reason::Ended)));
}

#[test]
fn toolkit_reads_recorded_osc_bel_and_modes_without_a_process() {
    let mut screen = Screen::new(20, 4, 0);
    screen.feed(b"\x1b]2;Claude Code \xe2\x80\x94 Working\x07\x1b[?2004h");
    let title = screen.take_title().unwrap();
    assert_eq!(title, "Claude Code — Working");
    assert!(!screen.take_bell(), "OSC's terminator is not a standalone bell");
    assert_eq!(
        assess(Signals { title: &title, bracketed: screen.modes().bracketed_paste, ..ready() }),
        (Gate::Running, None)
    );
    screen.feed(b"\x07");
    assert_eq!(assess(Signals { bell: screen.take_bell(), ..ready() }), (Gate::Check, Some(Reason::Bell)));
    assert!(!screen.take_bell());
}

#[test]
fn mode_shortcut_is_scoped_to_the_palette_and_f6_still_has_terminal_bytes() {
    use mdshared_ui::keys::{KeyName, Mods as KeyMods};
    assert!(layout_shortcut(&KeyName::F(6), KeyMods::default(), true, true));
    assert!(!layout_shortcut(&KeyName::F(6), KeyMods::default(), false, true));
    assert!(!layout_shortcut(&KeyName::F(6), KeyMods::default(), true, false));
    assert!(!input::encode_key(Key::F(6), Mods::NONE, &mdshared_term::Modes::default()).is_empty());
}

#[test]
fn drawer_only_closes_automatically_if_it_opened_automatically() {
    let mut chat = Chat::default();
    assert!(chat.react(Some(Reason::Permission)));
    assert_eq!(chat.drawer, Drawer::Auto(Reason::Permission));
    assert!(chat.react(None));
    assert_eq!(chat.drawer, Drawer::Closed);
    // Claude Code may be waiting, or the bell rang: the screen shows as a card instead.
    for reason in [Reason::Tool, Reason::Bell] {
        assert!(chat.react(Some(reason)));
        assert_eq!(chat.drawer, Drawer::Closed);
        chat.react(None);
    }
    chat.open_drawer();
    chat.react(Some(Reason::Bell));
    chat.react(None);
    assert_eq!(chat.drawer, Drawer::Manual);
    chat.react(Some(Reason::Permission));
    chat.toggle_drawer();
    chat.react(Some(Reason::Permission));
    assert_eq!(chat.drawer, Drawer::Closed);
    chat.react(Some(Reason::Ended));
    assert_eq!(chat.drawer, Drawer::Auto(Reason::Ended));
}

#[test]
fn a_send_or_manual_input_cannot_reuse_the_previous_completion() {
    let now = Instant::now();
    let mut chat = Chat::default();
    let mut info = ChatInfo::default();
    info.latest = Some((40, ChatPhase::EndTurn));
    info.prompt = Some(10);
    chat.observe(&info, now);
    assert!(!chat.fresh, "old completion after resume");
    info.latest = Some((55, ChatPhase::EndTurn));
    chat.observe(&info, now);
    assert!(!chat.fresh, "a new completion without a new prompt does not arm a resumed tab");
    info.latest = Some((80, ChatPhase::EndTurn));
    info.prompt = Some(60);
    chat.observe(&info, now);
    assert!(chat.fresh);
    chat.invalidate(&info);
    info.latest = Some((90, ChatPhase::EndTurn));
    chat.observe(&info, now);
    assert!(!chat.fresh, "a late old-turn completion cannot rearm");
    info.prompt = Some(92);
    info.latest = Some((100, ChatPhase::EndTurn));
    chat.observe(&info, now);
    assert!(chat.fresh);
    info.generation += 1;
    chat.observe(&info, now);
    assert!(!chat.fresh, "transcript replacement cannot rearm");
}

#[test]
fn paste_bytes_put_paths_before_control_free_prompt_without_an_image_key() {
    let chips = [Chip::Path(PathBuf::from(r"C:\my photo.png")), Chip::Clipboard(clipboard::Picture::sample(1))];
    assert_eq!(
        send_bytes(&chips[..1], "line 1\nline 2\tword").unwrap(),
        b"\x1b[200~\"C:\\my photo.png\" line 1\nline 2\tword\x1b[201~"
    );
    assert_eq!(send_bytes(&chips[1..], "").unwrap(), b"");
    assert_eq!(send_bytes(&[], "just text").unwrap(), b"\x1b[200~just text\x1b[201~");
    assert!(send_bytes(&[], "line\x1b[201~\rmenu").is_none());
    for control in ['\0', '\x07', '\x1b', '\x7f', '\u{009b}'] {
        assert!(send_bytes(&[], &format!("prompt{control}[201~")).is_none());
    }
    assert!(send_bytes(&[], "").is_none());
}

#[test]
fn direct_input_discards_unsampled_old_prompt_and_stop_cannot_reuse_a_turn() {
    let now = Instant::now();
    let mut chat = Chat::default();
    let mut info = ChatInfo::default();
    info.latest = Some((50, ChatPhase::Active));
    info.prompt = Some(20);
    chat.observe(&info, now);
    assert!(!chat.can_stop(&info));
    chat.invalidate_input(&info, Some(100));
    info.latest = Some((95, ChatPhase::EndTurn));
    info.prompt = Some(75);
    chat.observe(&info, now);
    assert!(!chat.fresh);
    info.latest = Some((130, ChatPhase::Active));
    info.prompt = Some(110);
    chat.observe(&info, now);
    assert!(chat.can_stop(&info));
    chat.stopped = Some((info.generation, 110));
    assert!(!chat.can_stop(&info));
}

#[test]
fn layout_keeps_composer_and_drawer_disjoint_and_puts_the_box_on_the_reading_column() {
    for (w, h, panel) in [(760.0, 480.0, false), (1100.0, 720.0, true), (1920.0, 1080.0, true)] {
        let area = Rect::new(0.0, 80.0, w, h - 80.0);
        for chips in [false, true] {
            let l = Layout::new(area, true, true, None, chips, false);
            // The box is the medium reading column (720 px at most) and 16 px on each side,
            // centred where the conversation's text is (beside its scrollbar's gutter).
            // With attachments in the smallest window the conversation keeps the layout's floor.
            assert!(l.conversation.h >= 70.0 && l.box_frame.w <= 752.0);
            assert_eq!(l.side.w > 0.0, panel);
            assert_eq!(l.conversation.w + l.side.w, w);
            assert_eq!((l.composer.x, l.composer.w), (l.conversation.x, l.conversation.w));
            assert!(l.box_frame.x >= 12.0 && l.box_frame.right() <= l.conversation.right());
            assert!((l.box_frame.cx() - (l.conversation.w - 13.0) / 2.0).abs() <= 1.0, "{:?}", l.box_frame);
            assert_eq!(l.conversation.bottom(), l.composer.y);
            assert_eq!(l.composer.bottom(), l.grip.y);
            assert_eq!(l.grip.bottom(), l.drawer.y);
            assert_eq!(l.drawer.bottom(), h);
            assert!((l.drawer.h / area.h - 0.4).abs() < 0.04);
        }
        let closed = Layout::new(area, false, false, None, false, false);
        assert_eq!(closed.drawer.h, 0.0);
        assert_eq!(closed.side.w, 0.0);
        let resized = Layout::new(area, true, true, Some(65.0), false, false);
        assert_eq!(resized.drawer.h, 65.0);
    }
}

#[test]
fn drawer_drag_applies_the_release_position_even_if_motion_was_coalesced() {
    let mut chat = Chat { resizing: Some((460.0, 240.0)), ..Default::default() };
    assert!(chat.end_drag(Some((0.0, 535.0))));
    assert_eq!(chat.drawer_height, Some(165.0));
    assert!(!chat.end_drag(Some((0.0, 600.0))));
    assert_eq!(chat.drawer_height, Some(165.0));
}

#[test]
fn demo_refuses_an_uncertain_draft_then_sends_only_into_its_fake_screen() {
    use crate::{source::Source, state::AppState};
    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    app.start_demo_session();
    let tab = app.tabs.shown_mut().unwrap();
    let pane = tab.pane.as_mut().unwrap();
    assert!(tab.term.pty.is_none());
    let path = pane.transcript_source.find_file().unwrap();
    let before = std::fs::read(&path).unwrap();
    pane.chat.editor.insert("Synthetic one\nSynthetic two");
    let now = Instant::now();

    AppState::chat_send(tab, now, false);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "Synthetic one\nSynthetic two");
    // Not refused: held until the prompt is ready, with nothing written.
    assert!(chat.queue.is_some() && chat.error.is_none() && chat.writes.is_empty());
    assert!(!chat.demo_progress);

    AppState::chat_send(tab, now, true);
    // Two lines: Enter follows once the fake input line shows them.
    assert!(tab.pane.as_ref().unwrap().chat.waiting().is_some());
    AppState::advance_submission(tab, now, true);
    assert!(tab.pane.as_ref().unwrap().chat.editor.text.is_empty());
    let screen = (0..tab.term.screen.rows()).map(|row| tab.term.screen.row_text(row)).collect::<Vec<_>>().join("\n");
    assert!(screen.contains("Synthetic one"));
    assert!(screen.contains("Synthetic two"));
    assert!(screen.contains("Demo input"));
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(tab.term.pty.is_none());
}

pub(super) fn demo() -> crate::state::AppState {
    let mut app = crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    app.start_demo_session();
    app
}

#[test]
fn an_uncertain_draft_is_held_and_cancel_or_send_now_stay_explicit() {
    use crate::state::AppState;
    let mut app = demo();
    let now = Instant::now();
    let tab = app.tabs.shown_mut().unwrap();
    tab.pane.as_mut().unwrap().chat.editor.insert("First");
    AppState::chat_send(tab, now, false);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    assert!(chat.queue.is_some() && chat.locked() && chat.error.is_none());
    assert!(chat.writes.is_empty());
    // Cancel unlocks the draft for editing; nothing was written.
    chat.stop_waiting();
    assert!(!chat.locked() && chat.writes.is_empty());
    chat.editor.insert(" and second");
    app.chat_editor_changed();
    let tab = app.tabs.shown_mut().unwrap();
    AppState::chat_send(tab, now, false);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "First and second");
    assert!(chat.queue.is_some() && chat.writes.is_empty());
    AppState::chat_send(tab, now, true);
    assert_eq!(
        tab.pane.as_ref().unwrap().chat.writes,
        [b"\x1b[200~First and second\x1b[201~".to_vec(), b"\r".to_vec()]
    );
}

pub(super) fn image_draft(tab: &mut crate::tabs::Tab, text: &str) {
    tab.term = crate::term::Term::empty((80, 20));
    tab.term.feed("\x1b[?2004h❯ ".as_bytes());
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(42)));
    chat.editor.insert(text);
}

#[cfg(not(windows))]
#[test]
fn off_windows_the_picture_goes_in_as_its_pasted_path_then_the_caption_after_its_marker() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "caption");
    let (ready, task) = clipboard::worker::Task::controlled();
    tab.pane.as_mut().unwrap().chat.handoff_tasks.push_back(task);
    AppState::chat_send(tab, now, true);
    assert!(tab.pane.as_ref().unwrap().chat.writes.is_empty(), "nothing typed while the file is saved");
    assert!(ready.send(Ok(clipboard::PreparedPicture::pasted("/run/user/1000/p.png"))).is_ok());
    AppState::advance_submission(tab, now, true);
    let path: &[u8] = b"\x1b[200~/run/user/1000/p.png\x1b[201~";
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [path]);
    // Claude Code shows the pasted path as its picture: then the caption, then Enter.
    tab.term.feed("\r\n❯ [Image #1]".as_bytes());
    tab.pane.as_mut().unwrap().chat.output(now, true, false);
    for _ in 0..3 {
        AppState::advance_submission(tab, now, true);
    }
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [path, b"\x1b[200~caption\x1b[201~", b"\r"]);
    assert!(chat.editor.text.is_empty() && chat.chips.is_empty());
}

#[test]
fn picture_pastes_only_after_a_new_cursor_row_marker_then_enters_exactly_once() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "caption");
    AppState::chat_send(tab, now, true);
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [b"\x1bv".to_vec()]);
    // Replace the demo marker with an old echo/assistant line and an empty real input row.
    tab.term.feed("\r\nAssistant quoted [Image #2]\r\n❯ ".as_bytes());
    assert!(!AppState::advance_submission(tab, now, true));
    tab.term.feed(b"[Image #2]");
    assert!(!AppState::advance_submission(tab, now, false));
    assert!(AppState::advance_submission(tab, now, true));
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [b"\x1bv".to_vec(), b"\x1b[200~caption\x1b[201~".to_vec(), b"\r".to_vec()]);
    assert!(chat.editor.text.is_empty() && chat.chips.is_empty());
    assert!(!AppState::advance_submission(tab, now, true));
}

#[test]
fn two_pictures_wait_for_fresh_ordered_markers_then_the_caption_before_enter() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "caption");
    tab.term.feed(&submission::screen::claude_wrapped_input(80, ""));
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.demo = false;
    chat.scripted = true;
    chat.last_output = Some(now - QUIET);
    chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(99)));

    let writes = |tab: &crate::tabs::Tab| tab.pane.as_ref().unwrap().chat.writes.clone();
    let echo = |tab: &mut crate::tabs::Tab, line: &str| {
        tab.term.feed(format!("\r\x1b[K❯ {line}").as_bytes());
        tab.pane.as_mut().unwrap().chat.output(now, true, false);
    };
    AppState::chat_send(tab, now, true);
    assert_eq!(writes(tab), [b"\x1bv"]);
    tab.term.feed(b"[Image #8]");
    assert!(!AppState::advance_submission(tab, now, true), "cannot act on a cached screen");
    echo(tab, "[Image #8]");
    assert!(!AppState::advance_submission(tab, now, false), "cannot act while writes are paused");
    assert!(AppState::advance_submission(tab, now, true));
    assert_eq!(writes(tab), [b"\x1bv", b"\x1bv"]);

    for not_yet in ["[Image #8]", "[Image #8][Image #8]", "[Image #9]", "[Image #9][Image #8]"] {
        echo(tab, not_yet);
        assert!(!AppState::advance_submission(tab, now, true));
        assert_eq!(writes(tab), [b"\x1bv", b"\x1bv"]);
    }
    echo(tab, "[Image #8][Image #9]");
    assert!(AppState::advance_submission(tab, now, true));
    let expected: [&[u8]; 4] = [b"\x1bv", b"\x1bv", b"\x1b[200~caption\x1b[201~", b"\r"];
    assert_eq!(writes(tab), &expected[..3]);
    echo(tab, "[Image #9]caption");
    assert!(!AppState::advance_submission(tab, now, true));
    echo(tab, "[Image #8][Image #9]caption");
    assert!(AppState::advance_submission(tab, now, true));
    assert_eq!(writes(tab), expected);
    assert!(tab.pane.as_ref().unwrap().chat.chips.is_empty());
}

#[test]
fn losing_the_second_picture_marker_does_not_submit_the_first_picture() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "keep both");
    tab.pane.as_mut().unwrap().chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(99)));
    AppState::chat_send(tab, now, true);
    let second = now + submission::IMAGE_TIMEOUT - Duration::from_secs(1);
    assert!(AppState::advance_submission(tab, second, true), "first image confirmed near its deadline");
    tab.term.feed("\r\x1b[K❯ [Image #1]".as_bytes());
    assert!(!AppState::advance_submission(tab, now + submission::IMAGE_TIMEOUT, true), "second gets its own deadline");
    assert!(AppState::advance_submission(tab, second + submission::IMAGE_TIMEOUT, true));
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [b"\x1bv", b"\x1bv"]);
    assert_eq!(chat.editor.text, "keep both");
    assert_eq!(chat.chips.len(), 2);
    assert!(chat.recovery_notice().is_some());
}

#[test]
fn picture_timeout_and_permission_never_press_enter_and_keep_the_draft() {
    use crate::state::AppState;
    for permission in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        image_draft(tab, "keep this");
        AppState::chat_send(tab, now, true);
        let when = if permission {
            tab.term.feed(b"\r\nDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel");
            now
        } else {
            // Even a now-visible marker cannot authorize an expired attempt.
            now + submission::IMAGE_TIMEOUT
        };
        assert!(AppState::advance_submission(tab, when, true));
        let chat = &tab.pane.as_ref().unwrap().chat;
        let err = chat.error.unwrap();
        assert!(err.contains(if permission { "interrupted" } else { "did not show the picture" }));
        assert_eq!(chat.writes, [b"\x1bv".to_vec()]);
        assert_eq!(chat.editor.text, "keep this");
        assert_eq!(chat.chips, [Chip::Clipboard(clipboard::Picture::sample(42))]);
        app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.editor.insert(" typed later");
        app.chat_editor_changed();
        assert_eq!(app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.error, Some(err));
    }
}

pub(super) fn running(tab: &mut crate::tabs::Tab, now: Instant) {
    let pane = tab.pane.as_mut().unwrap();
    tab.term = crate::term::Term::empty((80, 20));
    tab.term.feed("\x1b[?2004h❯ ".as_bytes());
    pane.chat.fresh = true;
    pane.chat.last_output = Some(now - QUIET);
    pane.chat.last_gate = Some(Gate::Running);
    pane.model.chat.latest = Some((100, ChatPhase::Active));
    pane.model.chat.prompt = Some(50);
    pane.chat.editor.insert("next");
}

/// Send while the turn runs and Claude Code's input does not read empty, so the draft is held
/// (into an empty input it would go into the turn at once); then the input reads empty again.
pub(super) fn send_held(tab: &mut crate::tabs::Tab, now: Instant) {
    tab.term.feed("\r\x1b[K❯ typed".as_bytes());
    crate::state::AppState::chat_send(tab, now, false);
    tab.term.feed("\r\x1b[K❯ ".as_bytes());
}

#[test]
fn queue_waits_for_a_newer_completion_then_sends_once_and_cancel_keeps_the_draft() {
    use crate::state::AppState;
    for cancel in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        running(tab, now);
        send_held(tab, now);
        let pane = tab.pane.as_mut().unwrap();
        assert!(pane.chat.locked() && pane.chat.writes.is_empty());
        assert_eq!(pane.chat.notice(&pane.model.chat), Some("A turn is running. This will be sent when it ends."));
        if cancel {
            pane.chat.stop_waiting();
            assert!(!pane.chat.locked());
        }
        pane.model.chat.latest = Some((100, ChatPhase::EndTurn));
        assert!(!AppState::advance_submission(tab, now, true));
        tab.pane.as_mut().unwrap().model.chat.latest = Some((120, ChatPhase::EndTurn));
        assert!(!AppState::advance_submission(tab, now, false));
        assert_eq!(AppState::advance_submission(tab, now, true), !cancel);
        assert!(!AppState::advance_submission(tab, now, true));
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert_eq!(chat.editor.text, if cancel { "next" } else { "" });
        assert_eq!(chat.writes.iter().filter(|w| w.as_slice() == b"\r").count(), usize::from(!cancel));
    }
}

#[test]
fn send_now_never_overrides_a_live_permission_question() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    running(tab, now);
    send_held(tab, now);
    tab.term.feed(b"\r\nDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel");
    AppState::chat_send(tab, now, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.locked() && chat.writes.is_empty());
    assert_eq!(chat.error, Some(Reason::Permission.label()));
    tab.term.feed("\r\n\r\n\r\n\r\n❯ ".as_bytes());
    AppState::chat_send(tab, now, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(!chat.locked());
    assert_eq!(chat.writes, [b"\x1b[200~next\x1b[201~".to_vec(), b"\r".to_vec()]);
}

#[test]
fn tab_activity_uses_the_visible_chat_gate_and_background_transcript() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    running(tab, Instant::now());
    tab.pane.as_mut().unwrap().chat.enabled = true;
    assert!(tab.working(true));
    assert!(!tab.working(false));
    tab.attention.working = true;
    tab.pane.as_mut().unwrap().chat.last_gate = Some(Gate::Ready);
    assert!(!tab.working(true));
    assert!(tab.working(false));
}

#[test]
fn send_anyway_from_a_stale_check_does_not_send_into_a_running_turn() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    running(tab, now);
    AppState::chat_send(tab, now, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.error.unwrap().contains("Use Queue"));
    assert!(chat.writes.is_empty());
    assert_eq!(chat.editor.text, "next");
    assert!(!chat.locked());
}

#[test]
fn native_model_command_writes_or_names_the_gate_without_stealing_the_draft() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let pane = tab.pane.as_mut().unwrap();
    pane.chat.editor.insert("Unrelated draft");
    pane.chat.bell = true;
    AppState::submit_slash(tab, now, "/model", false);
    let pane = tab.pane.as_mut().unwrap();
    assert!(pane.chat.writes.is_empty());
    assert_eq!(pane.chat.error, Some(Reason::Bell.label()));
    pane.chat.bell = false;
    AppState::submit_slash(tab, now, "/model", false);
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [b"/model".to_vec()]);
    assert!(AppState::advance_submission(tab, now, true));
    let pane = tab.pane.as_ref().unwrap();
    assert_eq!(pane.chat.writes, [b"/model".to_vec(), b"\r".to_vec()]);
    assert_eq!(pane.chat.editor.text, "Unrelated draft");
    assert_ne!(pane.chat.drawer, Drawer::Closed);
}

#[test]
fn compact_and_clear_only_write_after_confirmation() {
    use crate::dialogs::{self, Dialog};
    use crate::state::AppState;
    for (command, from_editor) in [("/compact", false), ("/clear", false), ("/reset named", true)] {
        let mut app = demo();
        let now = Instant::now();
        app.dialog = AppState::prepare_slash(app.tabs.shown_mut().unwrap(), now, command, from_editor);
        assert!(matches!(app.dialog, Some(Dialog::Confirm { ref then, .. }) if !then.ok_is_primary()));
        dialogs::click(&mut app, now, dialogs::CANCEL, 0.0);
        assert!(app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.writes.is_empty());
        app.dialog = AppState::prepare_slash(app.tabs.shown_mut().unwrap(), now, command, from_editor);
        dialogs::click(&mut app, now, dialogs::OK, 0.0);
        let tab = app.tabs.shown_mut().unwrap();
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [command.as_bytes()]);
        assert!(AppState::advance_submission(tab, now, true));
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [command.as_bytes(), b"\r"]);
    }
}

mod find;
mod redesign;
mod review;

/// The installer ships only Switch: without the `switch-handover` plugin the Handover chip
/// opens Switch's own dialog rather than typing a skill Claude Code does not have.
#[test]
fn the_handover_chip_needs_the_plugin_or_opens_switchs_dialog() {
    let mut app = demo();
    assert!(app.handover_plugin_ready(), "the demo has no CLI to ask");
    let scratch = crate::testing::Scratch::created("cs-chip-plugin");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let plugins = roots.primary_cli_dir().join("plugins");
    app.source = crate::source::Source::Real(roots);
    app.tabs.shown_mut().unwrap().account = None; // The primary account's Claude Code.
    assert!(!app.handover_plugin_ready());
    assert!(app.handover_chip_dialog(), "missing: the chip is Switch's dialog");
    assert!(app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.writes.is_empty(), "nothing typed");
    assert!(app.dialog.is_some() || app.info.is_some(), "the dialog, or why it cannot open");
    app.dialog = None;
    let install = plugins.join("cache/claude-switch/switch-handover/1.0");
    std::fs::create_dir_all(install.join("skills/switch-compact")).unwrap();
    std::fs::write(
        install.join("skills/switch-compact/SKILL.md"),
        "---
name: switch-compact
---
",
    )
    .unwrap();
    let data = serde_json::json!({"plugins": {"switch-handover@claude-switch": [{"installPath": install}]}});
    std::fs::write(plugins.join("installed_plugins.json"), data.to_string()).unwrap();
    assert!(app.handover_plugin_ready(), "installed: the chip types its skill");
    assert!(!app.handover_chip_dialog() && app.dialog.is_none());
}

/// Settings › Chat: the Compact chip runs Switch's handover by default, through the same command
/// as "Hand over…" (the handover dialog for the shown tab); with "Claude Code /compact" it
/// is the CLI's `/compact` with its confirmation, as before.
#[test]
fn the_compact_chip_types_the_plugin_skill_or_claude_codes_compact() {
    use crate::dialogs::{Dialog, Pending};
    use crate::state::AppState;
    use crate::view::chat::composer::chips_of;
    use crate::view::chat::input::chip_slash;
    let mut app = demo();
    assert!(app.config.chat.compact_handover);
    let chips = chips_of(&app.config.chat);
    assert!(chips.contains(&Control::Handover) && !chips.contains(&Control::Compact), "{chips:?}");
    let line = chip_slash(Control::Handover).unwrap();
    assert_eq!(line, "/switch-handover:switch-compact");
    let tab = app.tabs.shown_mut().unwrap();
    assert!(AppState::prepare_slash(tab, Instant::now(), line, false).is_none(), "no Switch handover dialog");
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [line.as_bytes().to_vec()]);
    AppState::advance_submission(tab, Instant::now(), true);
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [line.as_bytes().to_vec(), b"\r".to_vec()]);

    app.config.chat.compact_handover = false;
    let chips = chips_of(&app.config.chat);
    assert!(chips.contains(&Control::Compact) && !chips.contains(&Control::Handover), "{chips:?}");
    let line = chip_slash(Control::Compact).unwrap();
    assert_eq!(line, "/compact");
    app.dialog = AppState::prepare_slash(app.tabs.shown_mut().unwrap(), Instant::now(), line, false);
    assert!(
        matches!(&app.dialog, Some(Dialog::Confirm { then: Pending::ChatSlash { line, .. }, .. }) if line == "/compact")
    );
    // A hidden Compact chip stays hidden whichever it runs.
    app.config.chat.set_slot(4, None);
    for handover in [false, true] {
        app.config.chat.compact_handover = handover;
        let chips = chips_of(&app.config.chat);
        assert!(!chips.iter().any(|c| matches!(c, Control::Compact | Control::Handover)), "{chips:?}");
    }
}

#[test]
fn cut_removes_the_selection_once_the_clipboard_took_it() {
    let mut app = demo();
    let chat = &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat;
    chat.editor.insert("hello world");
    chat.editor.move_to(6, false);
    chat.editor.move_to(11, true);
    // The right-click menu offers Cut for the selection and keeps it.
    app.chat_editor_menu(0.0, 0.0);
    let (_, menu) = app.menu.as_ref().expect("the editor menu");
    let cut = menu.items.iter().find(|item| item.label == "Cut").unwrap();
    assert!(cut.enabled, "Cut is offered for a selection");
    let chat = &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat;
    assert_eq!(chat.editor.selection(), 6..11, "opening the menu keeps the selection");

    let mut copied = String::new();
    assert!(!chat.editor_copy_to(true, |_| Err("Clipboard busy")), "a refused clipboard keeps the text");
    assert_eq!(chat.editor.text, "hello world");
    assert!(!chat.editor_copy_to(false, |s| {
        copied = s.to_owned();
        Ok(())
    }));
    assert_eq!((copied.as_str(), chat.editor.text.as_str()), ("world", "hello world"), "Copy leaves the draft");
    assert!(chat.editor_copy_to(true, |s| {
        copied = s.to_owned();
        Ok(())
    }));
    assert_eq!((copied.as_str(), chat.editor.text.as_str()), ("world", "hello "), "Cut removes what it copied");
    assert_eq!((chat.editor.caret, chat.editor.selection()), (6, 6..6));
    assert!(!chat.editor_copy_to(true, |_| Ok(())), "nothing selected, nothing cut");
}

#[test]
fn undo_and_redo_walk_every_kind_of_draft_edit_with_its_caret_and_selection() {
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    use mdshared_ui::keys::{KeyName, Mods};
    let mut chat = Chat::default();
    chat.editor.history.clock = Some(Instant::now());
    let none = Mods::default();
    let snapshot = |chat: &Chat| (chat.editor.text.clone(), chat.editor.caret, chat.editor.selection());
    // Typing, two words: two steps.
    for c in "hello world".chars() {
        assert!(chat.edit_key(&KeyName::Char(c), none, Some(&c.to_string())));
    }
    // A paste, then a cut of "world".
    chat.paste_from(false, || Ok(Some(" PASTE".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "hello world PASTE");
    chat.editor.move_to(6, false);
    chat.editor.move_to(11, true);
    assert!(chat.editor_copy_to(true, |_| Ok(())));
    assert_eq!(chat.editor.text, "hello  PASTE");
    // Two Backspaces at the end: one step.
    chat.editor.move_to(chat.editor.text.len(), false);
    assert!(chat.edit_key(&KeyName::Backspace, none, None));
    assert!(chat.edit_key(&KeyName::Backspace, none, None));
    assert_eq!(chat.editor.text, "hello  PAS");
    // A completion or a chip fill replaces the draft: one step.
    chat.editor.set("/model".into());
    chat.editor.move_to(6, false);
    // A recalled prompt is a step too, and so is leaving it.
    let mut model =
        crate::view::model::Model::new(crate::view::model::Source::File(Default::default()), Default::default(), || {});
    let kind = ItemKind::Prompt {
        text: "an earlier prompt".into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    model.items.insert(ItemId { offset: 1, block: 0 }, Item { timestamp: None, kind });
    assert!(chat.recall_key(&model, &KeyName::Up));
    assert_eq!(chat.editor.text, "an earlier prompt");

    let mut seen = vec![snapshot(&chat)];
    while chat.undo_or_redo(false) {
        seen.push(snapshot(&chat));
    }
    let texts = seen.iter().map(|(text, ..)| text.as_str()).collect::<Vec<_>>();
    assert_eq!(
        texts,
        ["an earlier prompt", "/model", "hello  PAS", "hello  PASTE", "hello world PASTE", "hello world", "hello ", ""]
    );
    // The cut comes back selected, as it was cut.
    assert_eq!(seen[4], ("hello world PASTE".into(), 11, 6..11));
    // The recalled prompt's draft came back where its caret was.
    assert_eq!(seen[1].1, 6);
    // Redo walks forward to the end, then stops.
    let mut forward = Vec::new();
    while chat.undo_or_redo(true) {
        forward.push(chat.editor.text.clone());
    }
    assert_eq!(forward.len(), texts.len() - 1);
    assert_eq!(chat.editor.text, "an earlier prompt");
    // A new edit after an undo drops the redo steps.
    assert!(chat.undo_or_redo(false));
    assert!(chat.edit_key(&KeyName::Char('!'), none, Some("!")));
    assert!(!chat.undo_or_redo(true));
}

#[test]
fn the_menu_offers_undo_and_redo_and_a_sent_message_clears_the_history() {
    use crate::state::AppState;
    let mut app = demo();
    let chat = &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat;
    assert!(!chat.editor.history.can_undo());
    chat.insert_text("one line");
    // The right-click menu offers Undo (Redo not yet), before the clipboard items.
    app.chat_editor_menu(0.0, 0.0);
    let (_, menu) = app.menu.as_ref().unwrap();
    let labels = menu.items.iter().map(|i| (i.label.as_str(), i.enabled)).collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            ("Undo", true),
            ("Redo", false),
            ("Cut", false),
            ("Copy", false),
            ("Paste", true),
            ("Paste as plain text", true),
            ("Select all", true),
            // The goal Switch keeps for the session is set from here too (`goal`).
            ("Set goal…", true)
        ]
    );
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    AppState::chat_send(tab, now, true);
    AppState::advance_submission(tab, now, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.editor.text.is_empty(), "sent");
    assert!(!chat.editor.history.can_undo(), "a sent message is not brought back by Ctrl+Z");
}

#[test]
fn caret_keys_move_and_select_by_character_word_line_and_draft_like_a_windows_text_box() {
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    use mdshared_ui::keys::{KeyName, Mods};
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let ctrl = Mods { ctrl: true, ..plain };
    let both = Mods { ctrl: true, shift: true, ..plain };
    let mut model = model::Model::new(model::Source::File(Default::default()), Default::default(), || {});
    let kind = ItemKind::Prompt {
        text: "an earlier prompt".into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    model.items.insert(ItemId { offset: 1, block: 0 }, Item { timestamp: None, kind });
    let mut chat = Chat::default();
    chat.editor.history.clock = Some(Instant::now());
    let press = |chat: &mut Chat, key: KeyName, mods: Mods| {
        chat.editor_key(&model, Some(&key), mods, None);
        (chat.editor.caret, chat.editor.selection())
    };
    chat.editor.insert("Fix the bug, then ship");
    let end = chat.editor.text.len();

    // Ctrl+Left and Ctrl+Right jump to word starts; punctuation is a stop of its own.
    assert_eq!(press(&mut chat, KeyName::Left, ctrl), (18, 18..18), "the start of “ship”");
    assert_eq!(press(&mut chat, KeyName::Left, ctrl), (13, 13..13), "“then”");
    assert_eq!(press(&mut chat, KeyName::Left, ctrl), (11, 11..11), "the comma");
    assert_eq!(press(&mut chat, KeyName::Right, ctrl), (13, 13..13));
    // Ctrl+Shift extends by a word, Shift by a character.
    assert_eq!(press(&mut chat, KeyName::Right, both), (18, 13..18));
    assert_eq!(press(&mut chat, KeyName::Right, shift), (19, 13..19));
    assert_eq!(press(&mut chat, KeyName::Left, shift), (18, 13..18));
    assert_eq!(press(&mut chat, KeyName::Left, both), (13, 13..13), "back to where it began");
    assert_eq!(press(&mut chat, KeyName::Left, both), (11, 11..13));
    // A plain arrow collapses the selection to its side.
    assert_eq!(press(&mut chat, KeyName::Right, plain), (13, 13..13));
    // Ctrl+Home and Ctrl+End, selecting with Shift.
    assert_eq!(press(&mut chat, KeyName::Home, both), (0, 0..13));
    assert_eq!(press(&mut chat, KeyName::End, ctrl), (end, end..end));
    assert_eq!(press(&mut chat, KeyName::Home, ctrl), (0, 0..0));
    assert_eq!(press(&mut chat, KeyName::End, both), (end, 0..end));
    // Ctrl+A selects the whole draft.
    chat.editor.move_to(3, false);
    let ctrl_a = chat.editor_key(&model, Some(&KeyName::Char('a')), ctrl, Some("\u{1}"));
    assert!(!ctrl_a && chat.editor.selection() == (0..end) && chat.editor.text == "Fix the bug, then ship");

    // Ctrl+Backspace and Ctrl+Delete remove a word each, one undo step each.
    chat.editor.move_to(end, false);
    assert!(chat.editor_key(&model, Some(&KeyName::Backspace), ctrl, None));
    assert!(chat.editor_key(&model, Some(&KeyName::Backspace), ctrl, None));
    assert_eq!(chat.editor.text, "Fix the bug, ");
    chat.editor.move_to(0, false);
    assert!(chat.editor_key(&model, Some(&KeyName::Delete), ctrl, None));
    assert_eq!(chat.editor.text, "the bug, ");
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "Fix the bug, ");
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "Fix the bug, then ");
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "Fix the bug, then ship");

    // Home and End stop at the wrapped line first, with Shift selecting.
    chat.editor.set("alpha beta gamma".into());
    chat.editor.rows = vec![0..6, 6..11, 11..16];
    chat.editor.move_to(8, false);
    assert_eq!(press(&mut chat, KeyName::Home, shift), (6, 6..8), "to the start of the wrapped line");
    assert_eq!(press(&mut chat, KeyName::End, plain), (11, 11..11));
    assert_eq!(chat.editor.caret_row(), 1, "the end of the wrapped line, not the start of the next");
    assert_eq!(press(&mut chat, KeyName::Home, plain), (6, 6..6));

    // Shift+Up and Shift+Down select lines and never recall; plain Up on the first line recalls.
    chat.editor.set("one\ntwo".into());
    chat.editor.move_to(7, false);
    assert_eq!(press(&mut chat, KeyName::Up, shift), (3, 3..7));
    assert_eq!(chat.editor.text, "one\ntwo");
    assert_eq!(press(&mut chat, KeyName::Up, shift), (3, 3..7), "Shift+Up on the first line does not recall");
    assert_eq!(chat.editor.text, "one\ntwo");
    assert_eq!(press(&mut chat, KeyName::Down, shift), (7, 7..7));
    chat.editor.move_to(1, false);
    press(&mut chat, KeyName::Up, plain);
    assert_eq!(chat.editor.text, "an earlier prompt", "plain Up on the first line recalls as before");
    press(&mut chat, KeyName::Escape, plain);
    assert_eq!(chat.editor.text, "one\ntwo");
}

/// The Details panel opens when it has a first section to show and is closed when it has none,
/// unless the user opened or closed it: that choice holds.
#[test]
fn the_details_panel_follows_what_it_has_to_show_until_the_user_chooses() {
    use super::readme_shots as shots;
    fn chat(st: &mut crate::state::AppState, id: u64) -> &mut Chat {
        &mut shots::tab(st, id).pane.as_mut().unwrap().chat
    }
    let area = Rect::new(0.0, 80.0, 1280.0, 800.0);
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    let (mut st, id) = shots::chat_window(true, &demo);
    st.layout_chat(area);
    assert!(chat(&mut st, id).layout.side.w > 0.0, "tasks and a changed file: the panel is open");
    chat(&mut st, id).side_choice = Some(false);
    st.layout_chat(area);
    assert_eq!(chat(&mut st, id).layout.side.w, 0.0, "closed by the user, it stays closed");

    // A new session has nothing to show.
    let empty = crate::demo::Transcript::new_empty().unwrap();
    let mut st = shots::window(true);
    let id = shots::claude_tab(&mut st, "Another tab");
    let source = crate::view::model::Source::File(empty.path().into());
    let mut pane = st.new_session_pane(source, empty.cwd().into());
    pane.chat.scripted = true;
    pane.chat.enabled = true;
    pane.ui.set_chat(true);
    shots::tab(&mut st, id).pane = Some(pane);
    st.layout_chat(area);
    assert_eq!(chat(&mut st, id).layout.side.w, 0.0, "nothing to show: the panel is closed");
    assert!(chat(&mut st, id).side_hidden);
    chat(&mut st, id).side_choice = Some(true);
    st.layout_chat(area);
    assert!(chat(&mut st, id).layout.side.w > 0.0, "opened by the user, it stays open");
}

#[test]
fn ctrl_c_copies_the_conversations_selection_unless_the_message_box_has_one() {
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};
    use mdshared_ui::keys::{KeyName, Mods};
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let source = model::Source::File(demo.path().into());
    let (wake, events) = std::sync::mpsc::channel();
    let mut model = model::Model::new(source.clone(), demo.cwd().into(), move || {
        let _ = wake.send(());
    });
    model.poll();
    events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
    assert!(model.collect());
    let mut app = demo_app_with_pane(source, demo.cwd().into());
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(700, 500));
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.ui.set_chat(true);
    let area = Rect::new(0.0, 0.0, 700.0, 500.0);
    pane.ui.draw(&mut p, &mdshared_ui::theme::DARK, area, &mut model, (-1.0, -1.0), Instant::now(), false);
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let copy = |pane: &crate::view::Pane, name: char, mods: Mods| {
        let mut copied = None;
        let done = pane.copy_conversation(&KeyName::Char(name), mods, |text| {
            copied = Some(text.to_owned());
            true
        });
        (done, copied)
    };
    // Nothing selected in the conversation: the key is the box's, as before.
    assert_eq!(copy(pane, 'c', ctrl), (false, None));
    assert!(pane.ui.select_everything());
    let (done, copied) = copy(pane, 'c', ctrl);
    assert!(done && copied.is_some_and(|text| !text.is_empty()));
    assert!(copy(pane, 'C', Mods { shift: true, ..ctrl }).0, "Ctrl+Shift+C too, as in the box");
    assert_eq!(copy(pane, 'c', Mods { alt: true, ..ctrl }), (false, None));
    assert_eq!(copy(pane, 'c', Mods::default()), (false, None));
    assert_eq!(copy(pane, 'v', ctrl), (false, None));
    // The box's own selection comes first.
    pane.chat.editor.set("draft".into());
    pane.chat.editor.select_all();
    assert_eq!(copy(pane, 'c', ctrl), (false, None));
    pane.chat.editor.set("draft".into());
    assert!(pane.chat.editor.selection().is_empty());
    assert!(copy(pane, 'c', ctrl).0, "a caret is no selection");
}

/// A Chat tab over the demo transcript with its conversation drawn: the window and the tab.
/// With `select`, the whole conversation is selected and its text returned.
fn quote_app(select: bool) -> (crate::state::AppState, u64, Option<String>) {
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let source = model::Source::File(demo.path().into());
    let (wake, events) = std::sync::mpsc::channel();
    let mut model = model::Model::new(source.clone(), demo.cwd().into(), move || {
        let _ = wake.send(());
    });
    model.poll();
    events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
    assert!(model.collect());
    let mut app = demo_app_with_pane(source, demo.cwd().into());
    let tab = app.tabs.active.unwrap();
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(700, 500));
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.chat.enabled = true;
    pane.ui.set_chat(true);
    let area = Rect::new(0.0, 0.0, 700.0, 500.0);
    pane.ui.draw(&mut p, &mdshared_ui::theme::DARK, area, &mut model, (-1.0, -1.0), Instant::now(), false);
    let selection = select.then(|| {
        assert!(pane.ui.select_everything());
        pane.ui.selected_text().unwrap()
    });
    (app, tab, selection)
}

#[test]
fn quote_reply_quotes_the_selection_at_the_end_of_the_box_as_one_undo_step() {
    use crate::view::quote::{addition, block};
    let (mut app, tab, _) = quote_app(false);

    // Nothing selected: nothing to quote.
    assert!(!app.chat_quote(tab));
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    assert!(pane.chat.editor.text.is_empty());
    assert!(pane.ui.select_everything());
    let selection = pane.ui.selected_text().unwrap();
    assert!(selection.contains("\n\n"), "the demo's messages, a blank line between them");

    // An empty box: the quote, an empty line, the caret below, and the keyboard in the box.
    app.session_view.text_focus = true;
    pane_chat(&mut app).drawer_focus = true;
    assert!(app.chat_quote(tab));
    let chat = pane_chat(&mut app);
    let quoted = format!("{}\n\n", block(&selection));
    assert_eq!(chat.editor.text, quoted);
    assert!(quoted.starts_with("> ") && quoted.contains("\n>\n"), "{quoted:?}");
    assert_eq!((chat.editor.caret, chat.editor.selection()), (quoted.len(), quoted.len()..quoted.len()));
    assert!(!chat.drawer_focus);
    assert!(!app.session_view.text_focus && app.chat_takes_input(), "the box has the keyboard");
    assert!(pane_chat(&mut app).editor.undo());
    assert!(pane_chat(&mut app).editor.text.is_empty(), "one undo takes the whole quote back");

    // A draft is kept, with the quote after it, whatever the caret was.
    let chat = pane_chat(&mut app);
    chat.editor.set("my draft".into());
    chat.editor.move_to(2, false);
    assert!(app.chat_quote(tab));
    let chat = pane_chat(&mut app);
    let whole = format!("my draft{}", addition("my draft", &selection));
    assert_eq!(chat.editor.text, whole);
    assert!(whole.starts_with("my draft\n\n> "));
    assert_eq!(chat.editor.caret, whole.len(), "the caret below the quote");
    assert!(chat.editor.undo());
    assert_eq!((chat.editor.text.as_str(), chat.editor.caret), ("my draft", 2), "the draft and its caret");

    // Where the box cannot take it, nothing changes: a shell line (where `>` redirects), and
    // the Session panel beside a terminal (Chat off).
    let chat = pane_chat(&mut app);
    chat.shell_mode = true;
    assert!(!chat.takes_quote());
    assert!(!app.chat_quote(tab));
    let chat = pane_chat(&mut app);
    chat.shell_mode = false;
    chat.enabled = false;
    assert!(!chat.takes_quote());
    assert!(!app.chat_quote(tab));
    assert_eq!(pane_chat(&mut app).editor.text, "my draft");
    pane_chat(&mut app).enabled = true;
    assert!(!app.chat_quote(tab + 1), "not the shown tab");
}

#[test]
fn a_held_enter_after_quote_reply_never_sends() {
    use super::input::BoxKey;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::KeyName;
    let (mut app, tab, _) = quote_app(true);
    pane_chat(&mut app).editor.set("my draft".into());
    // The menu's Enter chose Quote reply; the key's repeats then reach the message box.
    assert!(app.chat_quote(tab));
    let quoted = pane_chat(&mut app).editor.text.clone();
    let enter = |repeat| KeyPress { name: Some(KeyName::Enter), mods: Default::default(), text: None, repeat };
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    for _ in 0..3 {
        assert_eq!(pane.chat.box_key(&pane.model, &enter(true)), BoxKey::Other, "a repeat never sends");
    }
    assert_eq!(pane.chat.editor.text, quoted, "and changes nothing");
    assert_eq!(pane.chat.box_key(&pane.model, &enter(false)), BoxKey::Send, "a new press sends");
    let shift = KeyPress { mods: mdshared_ui::keys::Mods { shift: true, ..Default::default() }, ..enter(true) };
    assert!(matches!(pane.chat.box_key(&pane.model, &shift), BoxKey::Field(true)), "Shift+Enter still breaks lines");
}

#[test]
fn quote_reply_takes_the_keyboard_from_find() {
    let (mut app, tab, _) = quote_app(true);
    app.open_find();
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    assert!(pane.ui.find().is_some_and(|f| f.focused), "Find has the keyboard");
    assert!(app.chat_quote(tab));
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    let find = pane.ui.find().expect("the bar stays open");
    assert!(!find.focused, "typing goes into the message box, not Find");
}

#[test]
fn quote_reply_keeps_a_leading_bang_as_text_outside_shell_mode() {
    let (mut app, tab, Some(selection)) = quote_app(true) else { unreachable!() };
    // Shell mode was on while "!example" was typed, then left with its mark: the `!` is text.
    let chat = pane_chat(&mut app);
    chat.editor.set("!example".into());
    assert!(!chat.shell_mode);
    assert!(app.chat_quote(tab));
    let chat = pane_chat(&mut app);
    assert!(!chat.shell_mode, "the quote does not turn shell mode on");
    let whole = format!("!example{}", crate::view::quote::addition("!example", &selection));
    assert_eq!(chat.editor.text, whole, "the draft's `!` stays");

    // Undo and redo, by key and from the edit menu, through the handlers those use: the draft
    // comes back as it was, text and mode, and redo still has the quote.
    let draft = |app: &mut crate::state::AppState| {
        let chat = pane_chat(app);
        (chat.editor.text.clone(), chat.shell_mode)
    };
    let (undo, redo) = (ctrl_key('z', false), ctrl_key('y', false));
    for by_menu in [false, true] {
        if by_menu {
            app.chat_edit_menu_chosen(super::shortcuts::UNDO);
        } else {
            assert!(!app.chat_box_key(&undo));
        }
        assert_eq!(draft(&mut app), ("!example".into(), false), "one undo step, by menu: {by_menu}");
        if by_menu {
            app.chat_edit_menu_chosen(super::shortcuts::REDO);
        } else {
            assert!(!app.chat_box_key(&redo));
        }
        assert_eq!(draft(&mut app), (whole.clone(), false), "redo, by menu: {by_menu}");
    }
}

#[test]
fn undo_and_redo_never_turn_a_restored_bang_draft_into_shell_mode() {
    use mdshared_ui::keys::KeyName;
    let (mut app, _, _) = quote_app(false);
    let key =
        |name| mdshared_ui::host::KeyPress { name: Some(name), mods: Default::default(), text: None, repeat: false };
    let draft = |app: &mut crate::state::AppState| {
        let chat = pane_chat(app);
        (chat.editor.text.clone(), chat.shell_mode)
    };
    for by_menu in [false, true] {
        // In shell mode "!example" is typed (its `!` is text there), then deleted, and Backspace
        // in the empty box leaves shell mode.
        let chat = pane_chat(&mut app);
        chat.shell_mode = true;
        chat.editor.set("!example".into());
        assert!(!app.chat_box_key(&ctrl_key('a', false)));
        assert!(!app.chat_box_key(&key(KeyName::Backspace)));
        assert_eq!(draft(&mut app), (String::new(), true));
        assert!(!app.chat_box_key(&key(KeyName::Backspace)));
        assert_eq!(draft(&mut app), (String::new(), false), "shell mode left");

        // Undo brings "!example" back as text, outside shell mode; redo still works.
        if by_menu {
            app.chat_edit_menu_chosen(super::shortcuts::UNDO);
        } else {
            assert!(!app.chat_box_key(&ctrl_key('z', false)));
        }
        assert_eq!(draft(&mut app), ("!example".into(), false), "by menu: {by_menu}");
        if by_menu {
            app.chat_edit_menu_chosen(super::shortcuts::REDO);
        } else {
            assert!(!app.chat_box_key(&ctrl_key('z', true)), "Ctrl+Shift+Z");
        }
        assert_eq!(draft(&mut app), (String::new(), false), "the redo history was kept, by menu: {by_menu}");
    }
}

fn ctrl_key(c: char, shift: bool) -> mdshared_ui::host::KeyPress {
    let mods = mdshared_ui::keys::Mods { ctrl: true, shift, ..Default::default() };
    mdshared_ui::host::KeyPress { name: Some(mdshared_ui::keys::KeyName::Char(c)), mods, text: None, repeat: false }
}

#[test]
fn quote_reply_quotes_each_line_of_unicode_separated_text() {
    let (mut app, _, _) = quote_app(false);
    let chat = pane_chat(&mut app);
    assert!(chat.quote("one\u{2028}two\u{2029}three"));
    assert_eq!(chat.editor.text, "> one\n> two\n> three\n\n");
}

fn pane_chat(app: &mut crate::state::AppState) -> &mut super::Chat {
    &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat
}

/// The demo window with a Chat pane over `source`.
fn demo_app_with_pane(source: model::Source, cwd: std::path::PathBuf) -> crate::state::AppState {
    let mut app = demo();
    let pane = app.new_session_pane(source, cwd);
    app.tabs.shown_mut().unwrap().pane = Some(pane);
    app
}

#[test]
fn the_terminal_takes_the_keyboard_when_it_opens_for_a_question_chat_cannot_answer() {
    let now = Instant::now();
    let typed = |ago: u64| Some(now - Duration::from_millis(ago));
    for (reason, typed_at, focus) in [
        (Reason::Permission, None, true),
        (Reason::Permission, typed(3000), true),
        // Someone typing in the box keeps it: the next key would land on Claude Code's prompt.
        (Reason::Permission, typed(300), false),
        (Reason::Identity, None, false),
    ] {
        let mut chat = Chat { typed_at, ..Chat::default() };
        chat.react_at(Some(reason), now);
        assert_eq!(chat.drawer, Drawer::Auto(reason));
        assert_eq!(chat.drawer_focus, focus, "{reason:?} {typed_at:?}");
        // Gone again, the drawer closes and the box has the keyboard.
        chat.react_at(None, now);
        assert!(chat.drawer == Drawer::Closed && !chat.drawer_focus);
    }
    // Claude Code may be waiting, or the bell rang: the terminal stays closed and the keyboard
    // here; its card in the conversation opens it, with the keyboard, on a click.
    for reason in [Reason::Tool, Reason::Bell] {
        let mut chat = Chat::default();
        chat.react_at(Some(reason), now);
        assert!(chat.drawer == Drawer::Closed && !chat.drawer_focus, "{reason:?}");
    }
    // Nor while the keyboard is in use here: text in the box, an attachment, text in a card's
    // field, or a selection in the conversation (Ctrl+C is meant for it, never for the CLI).
    let draft = |chat: &mut Chat| chat.editor.set("half a sentence".into());
    let field = |chat: &mut Chat| chat.question.field.set_text("my own answer");
    let selected = |chat: &mut Chat| chat.set_selection(true);
    for (what, keep) in [("draft", draft as fn(&mut Chat)), ("field", field), ("selection", selected)] {
        let mut chat = Chat::default();
        keep(&mut chat);
        assert!(chat.keeps_keyboard(now), "{what}");
        chat.react_at(Some(Reason::Permission), now);
        assert!(chat.drawer == Drawer::Auto(Reason::Permission) && !chat.drawer_focus, "{what}");
    }
    // A drawer the user opened keeps its focus as it was.
    let mut chat = Chat { drawer: Drawer::Manual, ..Chat::default() };
    chat.react_at(Some(Reason::Permission), now);
    assert!(!chat.drawer_focus);
}

#[test]
fn a_branch_is_cut_only_where_a_turn_ended_and_never_in_a_subagents_transcript() {
    use claude_switch_core::branch::Cut;
    use claude_switch_core::transcript::{ChatPhase, Item, ItemId, ItemKind, NoticeKind};
    let mut app = demo();
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    let at = |offset| ItemId { offset, block: 0 };
    let prompt = |text: &str, queued| ItemKind::Prompt {
        text: text.into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: vec![],
        synthetic: false,
        queued,
    };
    let answer = |text: &str| ItemKind::Assistant { thought: false, markdown: text.into() };
    pane.model.items = [
        (at(10), prompt("first", false)),
        (at(20), answer("working on it")),
        (at(30), prompt("also this", true)),
        (at(40), answer("done")),
        (at(50), prompt("second", false)),
        (at(60), answer("thinking aloud")),
        (at(65), answer("the newest")),
        (at(70), ItemKind::Notice { kind: NoticeKind::Info, text: "x".into() }),
    ]
    .into_iter()
    .map(|(id, kind)| (id, Item { timestamp: None, kind }))
    .collect();
    let model = &mut pane.model;
    // The newest turn still runs: nothing in it is a place to branch.
    model.chat.latest = Some((65, ChatPhase::Active));
    // A turn that ended before the next prompt typed at an idle input: cut right before that
    // prompt, from its prompt, from a message sent during it and from its last answer.
    for item in [10, 30, 40] {
        assert_eq!(model.branch_cut(at(item)), Some(Cut::Before(50)), "{item}");
    }
    // An answer the turn went on after is no end; nor a notice; nor the running turn.
    for item in [20, 70, 50, 60, 65] {
        assert_eq!(model.branch_cut(at(item)), None, "{item}");
    }
    // Once it has ended: cut after the record of its end, from its prompt and its last answer.
    model.chat.latest = Some((65, ChatPhase::EndTurn));
    assert_eq!(model.branch_cut(at(50)), Some(Cut::After(65)));
    assert_eq!(model.branch_cut(at(65)), Some(Cut::After(65)));
    assert_eq!(model.branch_cut(at(60)), None, "not mid-turn");
    // A call still pending is no ended turn.
    model.chat.pending = Some(64);
    assert_eq!(model.branch_cut(at(65)), None);
    model.chat.pending = None;
    // A call without its result before the cut: Claude Code could not go on from the copy.
    let running = ItemKind::Tool {
        id: "toolu_lost".into(),
        name: "Bash".into(),
        summary: "ping".into(),
        file_path: None,
        state: claude_switch_core::transcript::ToolState::Running,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: None,
    };
    model.items.insert(at(15), Item { timestamp: None, kind: running });
    for item in [10, 40, 50, 65] {
        assert_eq!(model.branch_cut(at(item)), None, "{item}");
    }
    model.items.remove(&at(15));
    // In a subagent's transcript the items are the agent's: no branch, no buttons, a refusal.
    model.agent = Some("agent-1".into());
    assert_eq!(model.branch_cut(at(10)), None);
    assert_eq!(
        pane.branch_plan(at(10)).unwrap_err(),
        "Branch works in the session's own conversation, not in a subagent's."
    );
    let tab = app.tabs.shown().unwrap().id;
    app.branch_at(Instant::now(), tab, at(10));
    assert!(app.info.is_some(), "refused, with the reason");
}

/// A Claude tab split with a shell pane beside its own.
fn split_claude_tab() -> (crate::state::AppState, u64) {
    use crate::tabs::NewTab;
    let mut app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    app.window_focused = true;
    let session = app.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().clone();
    let tab = app.tabs.open(
        NewTab { label: "tab".into(), color: [0; 3], session: Some(session.id.clone()), account: None },
        crate::term::Term::empty((40, 8)),
    );
    let pane = app.new_session_pane(model::Source::Demo(session.file.clone()), session.cwd.clone());
    app.tabs.get_mut(tab).unwrap().pane = Some(pane);
    let window = Rect::new(0.0, 0.0, 800.0, 300.0);
    app.layout_terminals(window, window, 1.0);
    app.split_pane(std::time::Instant::now(), tab, crate::panes::Axis::Right);
    (app, tab)
}

#[test]
fn keys_for_a_shell_pane_are_not_input_to_claudes_terminal() {
    let (mut app, tab) = split_claude_tab();
    assert_eq!(app.tabs.get(tab).unwrap().focused_pane(), 1);
    let chat = |app: &crate::state::AppState| app.tabs.get(tab).unwrap().pane.as_ref().unwrap().chat.last_input;
    let before = chat(&app);
    app.note_chat_terminal_input();
    app.term_text("ls");
    assert_eq!(chat(&app), before, "typed into the shell pane");
    app.focus_pane(crate::panes::MAIN);
    app.note_chat_terminal_input();
    assert_ne!(chat(&app), before, "typed into Claude's own pane");
}

#[test]
fn the_chat_layout_takes_the_keyboard_to_claudes_pane_and_back() {
    let (mut app, tab) = split_claude_tab();
    app.tabs.get_mut(tab).unwrap().panes.get_mut(1).unwrap().selecting = true;
    assert!(app.set_shown_tab_chat(true));
    let t = app.tabs.get(tab).unwrap();
    assert_eq!(t.focused_pane(), crate::panes::MAIN);
    assert!(!t.panes.get(1).unwrap().selecting, "the shell pane's drag ended");
    assert!(!app.set_shown_tab_chat(true), "no change");
    assert!(app.set_shown_tab_chat(false));
    assert_eq!(app.tabs.get(tab).unwrap().focused_pane(), 1, "the shell pane has it again");
}

#[test]
fn a_queued_send_is_saved_as_its_draft_text_and_a_restored_draft_is_never_sent() {
    use crate::state::AppState;
    let mut app = demo();
    let now = Instant::now();
    let tab = app.tabs.shown_mut().unwrap();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    assert_eq!(chat.draft(), None, "an empty box has no draft");
    chat.editor.insert("Keep this");
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\notes.md")));
    chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(7)));
    AppState::chat_send(tab, now, false);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.queue.is_some(), "held behind the uncertain prompt");
    // Saved as a draft: the text and the file, not the queue, not the picture in memory.
    let draft = chat.draft().unwrap();
    assert_eq!(
        draft,
        Draft { text: "Keep this".into(), files: vec![PathBuf::from(r"C:\notes.md")], shell: false, unsent: vec![] }
    );

    // Reopened in another window: shown in the box, nothing queued, nothing written.
    let mut other = demo();
    let tab = other.tabs.shown_mut().unwrap();
    tab.pane.as_mut().unwrap().chat.restore_draft(draft.clone());
    for _ in 0..3 {
        AppState::advance_submission(tab, now, true);
    }
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "Keep this");
    assert!(chat.queue.is_none() && chat.writes.is_empty() && !chat.locked());
    assert_eq!(chat.draft(), Some(draft));

    // A box that already holds something keeps it.
    let tab = other.tabs.shown_mut().unwrap();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.restore_draft(Draft { text: "Other".into(), files: vec![], shell: true, unsent: vec![] });
    assert_eq!(chat.editor.text, "Keep this");
    assert!(!chat.shell_mode);
}

#[test]
fn a_skill_command_takes_attached_files_as_its_argument_text() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\my notes.md")));
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\a.txt")));
    chat.editor.insert("/code-review fast");
    AppState::submit_slash(tab, now, "/code-review fast", true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [br#"/code-review fast "C:\my notes.md" C:\a.txt"#.to_vec()]);
    assert!(AppState::advance_submission(tab, now, true));
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes.last().unwrap(), b"\r");
    assert!(chat.editor.text.is_empty() && chat.chips.is_empty());
}

#[test]
fn a_built_in_command_refuses_attachments_and_says_why() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\a.txt")));
    chat.editor.insert("/rename work");
    AppState::submit_slash(tab, now, "/rename work", true);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    assert!(chat.writes.is_empty());
    assert_eq!(chat.error, Some("This command takes no attachments: /rename would use them as its argument."));
    assert_eq!(chat.chips.len(), 1);
    // Removing the attachment takes the notice away.
    chat.remove_chip(0);
    assert_eq!(chat.error, None);
    // A command that needs a confirmation is refused before the question.
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\a.txt")));
    assert!(AppState::prepare_slash(tab, now, "/clear", true).is_none());
    assert!(tab.pane.as_ref().unwrap().chat.error.is_some_and(|e| e.contains("/clear")));
}

#[test]
fn a_pasted_picture_becomes_a_file_for_a_command() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Clipboard(clipboard::Picture::sample_png(5)));
    chat.editor.insert("/code-review");
    AppState::submit_slash(tab, now, "/code-review", true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    let typed = String::from_utf8(chat.writes[0].clone()).unwrap();
    let path = typed.strip_prefix("/code-review ").expect(&typed);
    assert!(path.ends_with(".png") && path.contains("claude-switch-pictures"), "{path}");
    let saved = std::fs::read(path).unwrap();
    assert!(saved.starts_with(b"\x89PNG\r\n\x1a\n"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_shell_line_still_has_no_attachments() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.shell_mode = true;
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\a.txt")));
    chat.editor.insert("dir");
    AppState::chat_send(tab, now, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.writes.is_empty());
    assert_eq!(chat.error, Some(submission::REMOVE_ATTACHMENTS));
}

#[test]
fn a_built_in_that_takes_free_text_takes_attached_files_too() {
    use crate::state::AppState;
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.chips.push(Chip::Path(PathBuf::from(r"C:\a.txt")));
    chat.editor.insert("/btw what is this");
    AppState::submit_slash(tab, now, "/btw what is this", true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [br"/btw what is this C:\a.txt".to_vec()]);
}

#[test]
fn output_that_changed_no_row_is_newer_output_but_not_activity() {
    let mut chat = Chat::default();
    let mut screen = Screen::new(20, 4, 0);
    let start = Instant::now();
    chat.output_rows(start, true, true, false, &screen);
    let (epoch, at) = (chat.output_epoch, chat.last_output);
    assert_eq!(at, Some(start));
    // A title, say: the epoch moves, the quiet time does not start again.
    chat.output_rows(start + QUIET, true, false, false, &screen);
    assert_eq!((chat.output_epoch, chat.last_output), (epoch + 1, at));
    screen.feed(b"new text");
    chat.output_rows(start + QUIET, true, true, true, &screen);
    assert_eq!((chat.output_epoch, chat.last_output, chat.bell), (epoch + 2, Some(start + QUIET), true));
}

#[test]
fn a_shell_line_and_a_command_take_the_clipboard_as_plain_text() {
    // Review of 2026-12-01, F13: Markdown around `git status` would run as command substitution.
    let mut chat = Chat::default();
    assert!(!chat.takes_plain_paste());
    chat.editor.set("see ".into());
    assert!(!chat.takes_plain_paste());
    chat.editor.set("/model ".into());
    assert!(chat.takes_plain_paste());
    chat.editor.set(String::new());
    chat.shell_mode = true;
    assert!(chat.takes_plain_paste());
}

/// A `\` line continuation in a string keeps the next line's indentation only when the break is
/// missing; a run of spaces inside a sentence in shipped code is that mistake (2026-12-01 review).
#[test]
fn no_shipped_string_has_a_run_of_spaces_inside_a_sentence() {
    fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "tests") {
                    walk(&path, hits);
                }
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name.ends_with("tests.rs") || name == "recorded.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let shipped = text.split("#[cfg(test)]").next().unwrap();
            for (i, line) in shipped.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") || !code.contains('"') {
                    continue;
                }
                let bytes = code.as_bytes();
                let run = (0..bytes.len().saturating_sub(4)).any(|k| {
                    bytes[k].is_ascii_alphabetic()
                        && &bytes[k + 1..k + 4] == b"   "
                        && bytes[k + 4].is_ascii_alphabetic()
                });
                if run {
                    hits.push(format!("{}:{}", path.display(), i + 1));
                }
            }
        }
    }
    let mut hits = Vec::new();
    walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut hits);
    assert!(hits.is_empty(), "a run of spaces inside a string: {hits:?}");
}

fn composer_notice(tab: &crate::tabs::Tab) -> (Option<&'static str>, Vec<Control>) {
    let pane = tab.pane.as_ref().unwrap();
    let controls = composer::notice_bar(&pane.chat, &pane.model.chat).map(|(_, controls)| controls);
    (pane.chat.notice(&pane.model.chat), controls.unwrap_or_default())
}

#[test]
fn a_queued_send_temporarily_replaces_the_mcp_warning_and_its_buttons() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    running(tab, now);
    tab.pane.as_mut().unwrap().chat.mcp_warning = Some(mcp_warning::CALL);
    let warning = composer_notice(tab);
    assert_eq!(warning, (Some(mcp_warning::CALL), vec![Control::SwitchMcpToTerminal]));
    send_held(tab, now);
    let (text, controls) = composer_notice(tab);
    assert_eq!(text, Some("A turn is running. This will be sent when it ends."));
    assert!(controls.contains(&Control::CancelSend) && controls.contains(&Control::SendNow));
    assert!(!controls.contains(&Control::SwitchMcpToTerminal));
    tab.pane.as_mut().unwrap().chat.stop_waiting();
    assert_eq!(composer_notice(tab), warning);
}

#[test]
fn the_compaction_notice_waits_behind_a_queued_message_and_its_buttons() {
    // Review of 2026-12-02: in a tab started before automatic handover, the notice hid a queued
    // message's status and its Cancel and Send now until it was dismissed.
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    tab.pane.as_mut().unwrap().chat.unwatched = true;
    let (text, controls) = composer_notice(tab);
    assert_eq!(text, Some(super::composer::UNWATCHED), "at rest it shows");
    assert_eq!(controls, [Control::DismissUnwatched]);
    running(tab, now);
    let (text, _) = composer_notice(tab);
    assert_ne!(text, Some(super::composer::UNWATCHED), "not while a turn runs");
    send_held(tab, now);
    let (text, controls) = composer_notice(tab);
    assert_eq!(text, Some("A turn is running. This will be sent when it ends."));
    assert!(controls.contains(&Control::CancelSend) && controls.contains(&Control::SendNow), "{controls:?}");
    // Sent and at rest again: it comes back until dismissed.
    tab.pane.as_mut().unwrap().chat.stop_waiting();
    tab.pane.as_mut().unwrap().chat.last_gate = Some(Gate::Ready);
    assert_eq!(composer_notice(tab).0, Some(super::composer::UNWATCHED));
}

#[test]
fn the_layout_toast_fires_only_when_the_default_for_new_tabs_really_changes() {
    let mut app = demo();
    let id = app.tabs.active.unwrap();
    let said = |app: &crate::state::AppState| app.toasts.find(|t| t.contains("New tabs now open in")).is_some();
    // The demo tab is in Chat and the saved default is Terminal: the first call to Chat is a change.
    app.win_file.chat_default = false;
    app.set_tab_chat(id, false);
    assert!(app.apply_chat_layout(id, true, Instant::now()));
    assert!(said(&app) && app.win_file.chat_default);
    // Going back to Terminal changes it again; going to Terminal when it already is does not.
    app.toasts.clear();
    assert!(app.apply_chat_layout(id, false, Instant::now()) || !app.win_file.chat_default);
    app.toasts.clear();
    app.win_file.chat_default = false;
    app.set_tab_chat(id, true);
    assert!(app.apply_chat_layout(id, false, Instant::now()));
    assert!(!said(&app), "the default was already Terminal: no toast");
}

#[test]
fn the_palette_offers_set_goal_in_chat_and_edit_goal_once_one_is_set() {
    let mut app = demo();
    let id = app.tabs.active.unwrap();
    app.set_tab_chat(id, true);
    app.open_palette();
    assert_eq!(app.palette.as_ref().unwrap().label_of(249), Some("Set goal…"));
    app.set_tab_chat(id, false);
    app.open_palette();
    assert_eq!(app.palette.as_ref().unwrap().label_of(249), None);
}

#[test]
fn a_long_paste_is_a_card_where_it_was_pasted_and_goes_exactly_as_it_was_pasted() {
    use super::pasted::sent;
    let mut chat = Chat::default();
    chat.editor.set("Look at this:".into());
    let end = chat.editor.text.len();
    chat.editor.move_to(end, false);
    // A short paste goes into the text, as before.
    chat.paste_from(false, || Ok(Some(" two\nlines".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "Look at this: two\nlines");
    assert!(!chat.pasted());
    chat.editor.set("Look at this:".into());
    let end = chat.editor.text.len();
    chat.editor.move_to(end, false);
    // One Claude Code would show as its marker is a card: its mark stands where the paste went
    // in, and the box keeps what was typed.
    let log = "\r\nl1\r\nl2\r\nl3\r\nl4\r\n";
    chat.paste_from(false, || Ok(Some(log.into())), |_| Ok(None));
    assert!(chat.chips.is_empty(), "the card is no chip: it stands in the text");
    assert_eq!(chat.editor.text, "Look at this:\u{fffc}");
    let card = chat.cards().next().unwrap().1.clone();
    assert_eq!(card.text.as_ref(), log, "CRLF and blank lines are kept");
    assert_eq!(card.summary(), ("l1", 5), "the blank line before the first line of text is one of them");
    assert_eq!(card.detail(), "Pasted text · 5 lines");
    // Sent: what was typed, then the paste as a bracketed paste of its own, in one write: the
    // paste exactly as it was pasted, including CRLF.
    let (bytes, expected) = chat.send_draft().unwrap();
    assert_eq!(bytes, b"\x1b[200~Look at this:\x1b[201~\x1b[200~\r\nl1\r\nl2\r\nl3\r\nl4\r\n\x1b[201~".to_vec());
    let paste = log;
    let typed = "Look at this:".len();
    assert_eq!(
        sent(&expected),
        Some((format!("Look at this:{paste}"), std::iter::once(typed..typed + paste.len()).collect()))
    );
    // Tabs in typing and in a card both reach the terminal verbatim.
    chat.editor.set("x\ty".into());
    chat.editor.move_to(3, false);
    chat.paste_from(false, || Ok(Some("a\tb\nc\nd\ne".into())), |_| Ok(None));
    assert_eq!(chat.send_draft().unwrap().0, b"\x1b[200~x\ty\x1b[201~\x1b[200~a\tb\nc\nd\ne\x1b[201~".to_vec());
    chat.editor.set(String::new());
    let unsafe_paste = "l\u{1b}1\nl2\nl3\nl\u{e001}4";
    chat.paste_from(false, || Ok(Some(unsafe_paste.into())), |_| Ok(None));
    assert_eq!(chat.cards().next().unwrap().1.text.as_ref(), unsafe_paste);
    assert!(chat.send_draft().is_none(), "an Escape cannot be sent to the terminal as text");
    // A paste that is long only by the blank lines around it is text, as Claude Code's measure.
    chat.editor.set(String::new());
    chat.paste_from(false, || Ok(Some("\n\na\nb\nc\n\n".into())), |_| Ok(None));
    assert!(!chat.pasted() && chat.editor.text == "\n\na\nb\nc\n\n");
    // A saved draft keeps each paste where it stood, as text.
    chat.editor.set("Fix this: ".into());
    chat.editor.move_to(chat.editor.text.len(), false);
    chat.paste_from(false, || Ok(Some("p1\np2\np3\np4".into())), |_| Ok(None));
    assert_eq!(chat.draft().unwrap().text, "Fix this: p1\np2\np3\np4");
    // A command, a shell line and a subagent's box keep a long paste as text.
    chat.editor.set("/compact ".into());
    chat.editor.move_to(chat.editor.text.len(), false);
    chat.paste_from(false, || Ok(Some("p1\np2\np3\np4".into())), |_| Ok(None));
    assert!(!chat.pasted() && chat.editor.text == "/compact p1\np2\np3\np4");
    chat.editor.set(String::new());
    chat.shell_mode = true;
    chat.paste_from(false, || Ok(Some("p1\np2\np3\np4".into())), |_| Ok(None));
    assert!(!chat.pasted() && chat.editor.text == "p1\np2\np3\np4");
    chat.shell_mode = false;
    chat.agent_box = true;
    chat.editor.set(String::new());
    chat.paste_from(false, || Ok(Some("p1\np2\np3\np4".into())), |_| Ok(None));
    assert!(!chat.pasted() && chat.editor.text == "p1\np2\np3\np4", "no cards over a subagent's conversation");
    chat.agent_box = false;
    // A draft set from outside (a recalled prompt) never stands for a card.
    chat.editor.set("a \u{e000} of someone else's".into());
    assert!(!chat.pasted() && chat.editor.text == "a \u{e000} of someone else's");
}

#[test]
fn a_long_paste_goes_in_at_the_caret_in_place_of_the_selection_like_any_text() {
    use mdshared_ui::keys::KeyName;
    let mut chat = Chat::default();
    chat.editor.set("before SELECTED after".into());
    chat.editor.move_to("before ".len(), false);
    chat.paste_from(false, || Ok(Some("p1\np2\np3\np4".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "before \u{fffc}SELECTED after", "at the caret");
    assert_eq!(chat.draft_text(), "before p1\np2\np3\np4SELECTED after");
    // Over the selection: the selected text goes, and the card takes its place.
    let first = "before \u{fffc}".len();
    chat.editor.move_to(first, false);
    chat.editor.move_to("before \u{fffc}SELECTED".len(), true);
    chat.paste_from(false, || Ok(Some("q1\nq2\nq3\nq4".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "before \u{fffc}\u{fffc} after");
    assert_eq!(chat.draft_text(), "before p1\np2\np3\np4q1\nq2\nq3\nq4 after");
    // Sent in that order, each paste where it stood and as it was pasted.
    let (bytes, expected) = chat.send_draft().unwrap();
    assert_eq!(
        bytes,
        [
            b"\x1b[200~before \x1b[201~".to_vec(),
            b"\x1b[200~p1\np2\np3\np4\x1b[201~".to_vec(),
            b"\x1b[200~q1\nq2\nq3\nq4\x1b[201~".to_vec(),
            b"\x1b[200~ after\x1b[201~".to_vec(),
        ]
        .concat()
    );
    assert_eq!(super::pasted::sent(&expected).unwrap().1, [7..18, 18..29], "where each paste stands");
    // Copy gives the pastes in place of their marks; Cut takes everything, cards too.
    chat.editor.select_all();
    chat.editor_copy_to(false, |copied| {
        assert_eq!(copied, "before p1\np2\np3\np4q1\nq2\nq3\nq4 after");
        Ok(())
    });
    assert_eq!(chat.card_count(), 2);
    chat.editor_copy_to(true, |_| Ok(()));
    assert_eq!((chat.editor.text.as_str(), chat.card_count()), ("", 0));
    // Three undo steps: the cut comes back with its cards, then each paste, the selection the
    // second one replaced with it.
    assert!(chat.undo_or_redo(false));
    assert_eq!((chat.editor.text.as_str(), chat.card_count()), ("before \u{fffc}\u{fffc} after", 2));
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "before \u{fffc}SELECTED after");
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "before SELECTED after");
    assert!(!chat.pasted());
    // Back over the second paste, with its card and its text.
    assert!(chat.undo_or_redo(true));
    assert_eq!(chat.draft_text(), "before p1\np2\np3\np4SELECTED after");
    // Deleting a card's mark as typing does takes the card out, and undo brings it back.
    chat.editor.move_to(first, false);
    chat.editor.key(&KeyName::Backspace, mdshared_ui::keys::Mods::default(), None);
    assert_eq!(chat.editor.text, "before SELECTED after");
    assert!(!chat.pasted());
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.draft_text(), "before p1\np2\np3\np4SELECTED after");
    // "Show in text field" and × act on a card by its number among the cards, in the order of
    // the text wherever they were pasted.
    chat.editor.move_to(0, false);
    chat.paste_from(false, || Ok(Some("r1\nr2\nr3\nr4".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "\u{fffc}before \u{fffc}SELECTED after");
    chat.remove_card(0);
    assert_eq!(chat.editor.text, "before \u{fffc}SELECTED after");
    chat.unpaste(0);
    assert_eq!(chat.editor.text, "before p1\np2\np3\np4SELECTED after");
    assert_eq!(chat.card_text(0), None);
}

#[test]
fn showing_a_card_in_the_text_field_is_one_undo_step_that_brings_the_card_back_exactly() {
    let mut chat = Chat::default();
    chat.editor.set("Look:".into());
    chat.editor.move_to(chat.editor.text.len(), false);
    chat.paste_from(false, || Ok(Some("\nl1\nl2\nl3\nl4\n".into())), |_| Ok(None));
    let pasted = chat.editor.text.clone();
    assert_eq!(pasted, "Look:\u{fffc}");
    chat.editor.insert(" and this");
    chat.editor.move_to(0, false);
    // "Show in text field": the card's text takes its mark's place, nothing added around it.
    chat.unpaste(0);
    assert_eq!(chat.editor.text, "Look:\nl1\nl2\nl3\nl4\n and this");
    assert_eq!((chat.card_count(), chat.editor.caret), (0, "Look:\nl1\nl2\nl3\nl4\n".len()));
    // Another card pasted meanwhile takes neither the first one's place nor its text.
    chat.editor.move_to(chat.editor.text.len(), false);
    chat.paste_from(false, || Ok(Some("later\npaste\nlines\nhere".into())), |_| Ok(None));
    assert_eq!(chat.editor.text, "Look:\nl1\nl2\nl3\nl4\n and this\u{fffc}");
    // Undo: the first card is back where it stood, as it was before "Show in text field".
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "Look:\nl1\nl2\nl3\nl4\n and this");
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.editor.text, "Look:\u{fffc} and this");
    assert_eq!((chat.editor.caret, chat.card_count()), (0, 1));
    assert_eq!(chat.draft_text(), "Look:\nl1\nl2\nl3\nl4\n and this");
    // Redo: the text again, no card; undo once more: the card again, with its own text.
    assert!(chat.undo_or_redo(true));
    assert_eq!((chat.editor.text.as_str(), chat.card_count()), ("Look:\nl1\nl2\nl3\nl4\n and this", 0));
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.draft_text(), "Look:\nl1\nl2\nl3\nl4\n and this");
    assert_eq!(chat.card_text(0).unwrap().1.as_ref(), "\nl1\nl2\nl3\nl4\n");
}

#[test]
fn a_sent_message_with_cards_is_paired_with_its_record_in_the_transcript() {
    use crate::view::model;
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let mut chat = Chat::default();
    chat.editor.set("Look at this:".into());
    chat.editor.move_to(chat.editor.text.len(), false);
    chat.paste_from(false, || Ok(Some("\nl1\nl2\nl3\nl4\n".into())), |_| Ok(None));
    let (_, expected) = chat.send_draft().unwrap();
    let (text, ranges) = super::pasted::sent(&expected).unwrap();
    let mut model = model::Model::new(model::Source::File(Default::default()), Default::default(), || {});
    chat.note_pastes(
        text.clone(),
        ranges.clone(),
        Some("session-a"),
        model.chat.generation,
        900,
        super::pasted::PasteSource::Terminal,
    );
    // Not with another session, and not until the transcript holds the message.
    chat.pair_pastes(&model, Some("session-b"));
    assert!(chat.take_paired_pastes().is_empty());
    chat.pair_pastes(&model, Some("session-a"));
    assert!(chat.take_paired_pastes().is_empty());
    // As 2.1.346 records it: the paste in tags of its own, after the typed line.
    let paste = "\nl1\nl2\nl3\nl4\n";
    let prompt = format!("Look at this:\n\n\n{paste}\n\n");
    let at = prompt.find(paste).unwrap();
    let record = at..at + paste.len();
    model.items.insert(
        ItemId { offset: 950, block: 0 },
        Item {
            timestamp: None,
            kind: ItemKind::Prompt {
                text: prompt,
                uuid: None,
                pastes: vec![record.clone()],
                pictures: Vec::new(),
                synthetic: false,
                queued: false,
            },
        },
    );
    chat.pair_pastes(&model, Some("session-a"));
    assert_eq!(chat.take_paired_pastes(), [(950, vec![record])]);
    // Paired once.
    chat.pair_pastes(&model, Some("session-a"));
    assert!(chat.take_paired_pastes().is_empty());
    // A message the transcript held before the Enter is not its record.
    let mut chat = Chat::default();
    chat.note_pastes(
        text,
        ranges,
        Some("session-a"),
        model.chat.generation,
        1000,
        super::pasted::PasteSource::Terminal,
    );
    chat.pair_pastes(&model, Some("session-a"));
    assert!(chat.take_paired_pastes().is_empty());
}

#[test]
fn literal_private_use_and_object_replacement_text_round_trip_between_start_and_end_cards() {
    let mut chat = Chat::default();
    let first = "  \u{e000}\r\n1\r\n2\r\n3\t";
    let last = "\nother\ntext\nlast\ncard\n";
    chat.paste_from(false, || Ok(Some(first.into())), |_| Ok(None));
    chat.editor.insert("\u{e000}");
    chat.paste_from(false, || Ok(Some("\t\u{fffc}".into())), |_| Ok(None));
    chat.paste_from(false, || Ok(Some(last.into())), |_| Ok(None));
    let whole = format!("{first}\u{e000}\t\u{fffc}{last}");
    assert_eq!(chat.draft_text(), whole);
    assert_eq!(chat.card_count(), 2);
    let (bytes, expected) = chat.send_draft().unwrap();
    let ranges = [0..first.len(), whole.len() - last.len()..whole.len()];
    assert_eq!(super::pasted::sent(&expected), Some((whole.clone(), ranges.to_vec())));
    assert_eq!(
        bytes,
        format!("\x1b[200~{first}\x1b[201~\x1b[200~\u{e000}\t\u{fffc}\x1b[201~\x1b[200~{last}\x1b[201~").as_bytes()
    );
    chat.editor.select_all();
    assert!(chat.editor_copy_to(true, |copied| (copied == whole).then_some(()).ok_or("Unexpected copy")));
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.selected_text(), whole);
    chat.unpaste(0);
    assert!(chat.send_draft().unwrap().0.windows(first.len()).any(|body| body == first.as_bytes()));
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.card_count(), 2);
    chat.editor.set(whole.clone());
    assert!(!chat.pasted());
    assert_eq!(chat.draft_text(), whole);
}

#[test]
fn identical_terminal_sends_reserve_distinct_offsets_and_cancelled_sends_claim_none() {
    use super::pasted::PasteSource;
    use crate::view::model::{Model, Source};
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let mut chat = Chat::default();
    let mut model = Model::new(Source::File(Default::default()), Default::default(), || {});
    let text = "one identical draft";
    let first = || std::iter::once(0..3).collect::<Vec<_>>();
    let second = || std::iter::once(4..13).collect::<Vec<_>>();
    let terminal = PasteSource::Terminal;
    let note = |chat: &mut Chat, ranges, source| {
        chat.note_pastes(text.into(), ranges, Some("session"), 0, 50, source).unwrap()
    };
    let item = |uuid: Option<&str>| Item {
        timestamp: None,
        kind: ItemKind::Prompt {
            text: text.into(),
            uuid: uuid.map(str::to_owned),
            pastes: vec![],
            pictures: vec![],
            synthetic: false,
            queued: false,
        },
    };
    let offset = |offset| ItemId { offset, block: 0 };
    let cancelled = note(&mut chat, second(), terminal.clone());
    chat.cancel_terminal_paste(cancelled);
    note(&mut chat, first(), terminal.clone());
    note(&mut chat, second(), terminal);
    model.items.insert(offset(100), item(None));
    chat.pair_pastes(&model, Some("session"));
    assert_eq!(chat.take_paired_pastes(), [(100, first())]);
    model.items.insert(offset(120), item(None));
    chat.pair_pastes(&model, Some("session"));
    assert_eq!(chat.take_paired_pastes(), [(120, second())]);

    // Stream messages may start in a different order and must never fall back to text.
    note(&mut chat, first(), PasteSource::Json("cancelled".into()));
    note(&mut chat, first(), PasteSource::Json("first".into()));
    note(&mut chat, second(), PasteSource::Json("second".into()));
    chat.cancel_json_pastes(&["cancelled".into()]);
    model.items.insert(offset(140), item(Some("second")));
    model.items.insert(offset(160), item(Some("first")));
    model.items.insert(offset(180), item(Some("cancelled")));
    chat.pair_pastes(&model, Some("session"));
    assert_eq!(chat.take_paired_pastes(), [(160, first()), (140, second())]);
    assert!(chat.pastes_pending.is_empty());
}

#[test]
fn appending_a_recovered_draft_preserves_the_live_card_and_its_bytes() {
    let mut chat = Chat::default();
    let paste = "  one\r\ntwo\r\nthree\r\nfour\t";
    chat.paste_card(paste.into());
    let recovered = "\u{fffc} recovered\r\n";
    assert!(chat.append_draft(super::Draft { text: recovered.into(), files: vec![], shell: false, unsent: vec![] }));
    let (_, expected) = chat.send_draft().unwrap();
    assert_eq!(super::pasted::sent(&expected).unwrap().0, format!("{paste}\n\n{recovered}"));
    assert_eq!(chat.card_count(), 1);
    assert!(chat.undo_or_redo(false));
    assert_eq!(chat.draft_text(), paste);
}

#[test]
fn trimming_slash_arguments_refuses_before_rewriting_the_draft() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let paste = "one\ntwo\nthree\nfour";
    chat.editor.insert("/compact ");
    chat.paste_card(paste.into());
    chat.editor.insert(" ");
    let line = chat.editor.text.clone();
    assert!(crate::state::AppState::prepare_slash(tab, Instant::now(), &line, true).is_none());
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.error, Some(super::submission::PASTE_IN_COMMAND));
    assert_eq!(chat.card_count(), 1);
    assert_eq!(chat.draft_text(), format!("/compact {paste} "));
}

#[test]
fn a_lone_cr_or_mixed_breaks_make_a_card_without_rewriting_the_bytes() {
    for paste in ["one\rtwo\rthree\rfour", "one\r\ntwo\nthree\rfour"] {
        let mut chat = Chat::default();
        chat.paste_from(false, || Ok(Some(paste.into())), |_| Ok(None));
        assert_eq!(chat.cards().next().unwrap().1.summary(), ("one", 4));
        assert_eq!(chat.draft_text(), paste);
        assert_eq!(chat.send_draft().unwrap().0, format!("\x1b[200~{paste}\x1b[201~").as_bytes());
    }
    assert!(!super::pasted::long("one\r\ntwo\r\nthree"));
}

#[test]
fn an_unmatched_terminal_card_expires_and_later_cards_still_pair() {
    use super::pasted::PasteSource;
    use crate::view::model::{Model, Source};
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    for (queued, intervening_prompt) in [(false, false), (true, false), (false, true)] {
        let mut chat = Chat::default();
        let mut model = Model::new(Source::File(Default::default()), Default::default(), || {});
        let note = |chat: &mut Chat, text: &str| {
            let ranges = std::iter::once(0..text.len()).collect();
            chat.note_pastes(text.into(), ranges, Some("session"), 0, 50, PasteSource::Terminal);
        };
        let put = |model: &mut Model, offset, text: &str, queued| {
            model.items.insert(
                ItemId { offset, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        text: text.into(),
                        uuid: None,
                        pastes: vec![],
                        pictures: vec![],
                        synthetic: false,
                        queued,
                    },
                },
            );
        };
        note(&mut chat, "missing");
        chat.pair_pastes(&model, Some("session"));
        assert_eq!(chat.pastes_pending.len(), 1);
        note(&mut chat, "present");
        if intervening_prompt {
            put(&mut model, 90, "other", false);
        }
        put(&mut model, 100, "present", queued);
        chat.pair_pastes(&model, Some("session"));
        assert_eq!(chat.take_paired_pastes(), [(100, std::iter::once(0..7).collect())]);
        assert!(chat.pastes_pending.is_empty());
        put(&mut model, 120, "missing", false);
        chat.pair_pastes(&model, Some("session"));
        assert!(chat.take_paired_pastes().is_empty());
    }
}

#[test]
fn a_plain_send_before_an_identical_card_and_seven_more_sends_never_steals_its_card() {
    use super::pasted::PasteSource;
    use crate::view::model::{Model, Source};
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let mut chat = Chat::default();
    let mut model = Model::new(Source::File(Default::default()), Default::default(), || {});
    let repeated = "same text in plain and card";
    let card_range: Vec<_> = std::iter::once(0..repeated.len()).collect();
    // 1 plain send, 1 identical card send, plus 7 more sends before the transcript catches up.
    chat.note_pastes(repeated.into(), vec![], Some("session"), 0, 50, PasteSource::Terminal);
    chat.note_pastes(repeated.into(), card_range.clone(), Some("session"), 0, 50, PasteSource::Terminal);
    for i in 0..7 {
        let extra = format!("follow-up {i}");
        chat.note_pastes(extra, vec![], Some("session"), 0, 50, PasteSource::Terminal);
    }
    let put = |model: &mut Model, offset, text: &str| {
        model.items.insert(
            ItemId { offset, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Prompt {
                    text: text.into(),
                    uuid: None,
                    pastes: vec![],
                    pictures: vec![],
                    synthetic: false,
                    queued: false,
                },
            },
        );
    };
    put(&mut model, 100, repeated);
    put(&mut model, 120, repeated);
    for i in 0..7 {
        put(&mut model, 140 + i * 20, &format!("follow-up {i}"));
    }
    chat.pair_pastes(&model, Some("session"));
    assert_eq!(chat.take_paired_pastes(), [(120, card_range)]);
    assert!(chat.pastes_pending.is_empty());
}

#[test]
fn two_pending_sends_seeing_an_unrelated_prompt_across_separate_polls_keep_the_second() {
    use super::pasted::PasteSource;
    use crate::view::model::{Model, Source};
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let mut chat = Chat::default();
    let mut model = Model::new(Source::File(Default::default()), Default::default(), || {});
    let first = "first pending";
    let second = "second pending";
    let second_range: Vec<_> = std::iter::once(0..second.len()).collect();
    chat.note_pastes(
        first.into(),
        std::iter::once(0..first.len()).collect(),
        Some("session"),
        0,
        50,
        PasteSource::Terminal,
    );
    chat.note_pastes(second.into(), second_range.clone(), Some("session"), 0, 50, PasteSource::Terminal);
    let put = |model: &mut Model, offset, text: &str| {
        model.items.insert(
            ItemId { offset, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Prompt {
                    text: text.into(),
                    uuid: None,
                    pastes: vec![],
                    pictures: vec![],
                    synthetic: false,
                    queued: false,
                },
            },
        );
    };
    // Poll 1: an unrelated prompt retires only the first pending send.
    put(&mut model, 100, "unrelated prompt");
    chat.pair_pastes(&model, Some("session"));
    assert!(chat.take_paired_pastes().is_empty());
    assert_eq!(chat.pastes_pending.len(), 1);
    // Poll 2: seeing the same unrelated prompt again must not retire the second pending send.
    chat.pair_pastes(&model, Some("session"));
    assert!(chat.take_paired_pastes().is_empty());
    assert_eq!(chat.pastes_pending.len(), 1);
    // Poll 3: the second pending send arrives and pairs.
    put(&mut model, 120, second);
    chat.pair_pastes(&model, Some("session"));
    assert_eq!(chat.take_paired_pastes(), [(120, second_range)]);
    assert!(chat.pastes_pending.is_empty());
}
