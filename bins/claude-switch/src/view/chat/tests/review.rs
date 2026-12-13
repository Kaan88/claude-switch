use super::*;
use crate::{state::AppState, tabs::SESSIONS};

#[test]
fn command_uses_separate_writes_and_times_out_on_wrong_or_unfresh_echo() {
    for echoed in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        let command = "/model sonnet";
        AppState::submit_slash(tab, now, command, false);
        tab.term.feed("\r\n❯ /model son".as_bytes());
        assert!(!AppState::advance_submission(tab, now, true));
        tab.term.feed(b"net");
        // Exact bytes from an old snapshot are not confirmation.
        let pane = tab.pane.as_mut().unwrap();
        pane.chat.output_epoch = pane.chat.output_epoch.wrapping_sub(1);
        assert!(!AppState::advance_submission(tab, now, true));
        if echoed {
            tab.pane.as_mut().unwrap().chat.output(now, true, false);
        }
        let when = if echoed { now } else { now + crate::view::chat::submission::ECHO_TIMEOUT };
        assert!(AppState::advance_submission(tab, when, true));
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert_eq!(chat.writes[0], command.as_bytes());
        if echoed {
            assert_eq!(chat.writes[1..], [b"\r"]);
        } else {
            assert_eq!(chat.writes.len(), 1);
            assert!(chat.error.unwrap().contains("did not appear"));
        }
    }
}

#[test]
fn timed_out_image_blocks_plain_overrides_and_slashes_until_a_fresh_clean_input_row() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "caption");
    tab.pane.as_mut().unwrap().chat.fresh = true;
    AppState::chat_send(tab, now, true);
    assert!(!tab.pane.as_ref().unwrap().chat.fresh);
    let later = now + crate::view::chat::submission::IMAGE_TIMEOUT;
    assert!(AppState::advance_submission(tab, later, true));
    tab.pane.as_mut().unwrap().chat.chips.clear();
    for force in [false, true] {
        AppState::chat_send(tab, later, force);
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [b"\x1bv"]);
    }
    AppState::submit_slash(tab, later, "/context", false);
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [b"\x1bv"]);
    assert!(tab.pane.as_ref().unwrap().chat.notice(&Default::default()).unwrap().contains("was interrupted"));
    tab.term.feed("\r\n❯ ".as_bytes());
    assert!(!AppState::advance_submission(tab, later, true), "a cached empty row cannot remove the guard");
    tab.pane.as_mut().unwrap().chat.output(later, true, false);
    assert!(AppState::advance_submission(tab, later + QUIET, true));
    AppState::chat_send(tab, later + QUIET, true);
    assert_eq!(tab.pane.as_ref().unwrap().chat.writes[1..], [b"\x1b[200~caption\x1b[201~".as_slice(), b"\r"]);
}

#[test]
fn direct_terminal_input_cancels_image_wait_but_cannot_clear_the_staged_picture_guard() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "caption");
    AppState::chat_send(tab, now, true);
    tab.pane.as_mut().unwrap().note_terminal_input();
    assert!(!tab.pane.as_ref().unwrap().chat.locked());
    tab.pane.as_mut().unwrap().chat.chips.clear();
    AppState::chat_send(tab, now + QUIET, true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.writes, [b"\x1bv"]);
    assert_eq!(chat.editor.text, "caption");
    assert!(chat.error.unwrap().contains("was interrupted"));
}

#[test]
fn failed_enter_uses_only_enter_and_never_repeats_the_paste_or_command() {
    for (text, picture, command) in [("caption", false, false), ("caption", true, false), ("/model opus", false, true)]
    {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        if picture {
            image_draft(tab, text);
        } else {
            tab.pane.as_mut().unwrap().chat.editor.insert(text);
        }
        tab.pane.as_mut().unwrap().chat.fail_enter_once = true;
        if command {
            AppState::submit_slash(tab, now, text, true);
        } else {
            AppState::chat_send(tab, now, true);
        }
        if picture || command {
            assert!(AppState::advance_submission(tab, now, true));
        }
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert!(chat.enter_only());
        assert_eq!(chat.editor.text, text);
        let original = chat.writes.clone();
        AppState::chat_send(tab, now, false);
        AppState::chat_send(tab, now, true);
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, original);
        tab.term.feed(b"\r\nDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel");
        AppState::retry_enter(tab, now);
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, original);
        tab.term = crate::term::Term::empty((80, 20));
        let line = if picture { format!("❯ [Image #1] {text}") } else { format!("❯ {text}") };
        tab.term.feed(line.as_bytes());
        AppState::retry_enter(tab, now);
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert_eq!(&chat.writes[..original.len()], original);
        assert_eq!(chat.writes[original.len()..], [b"\r"]);
        assert!(chat.editor.text.is_empty() && !chat.enter_only());
    }
}

#[test]
fn stop_releases_the_queue_only_after_working_disappears_and_the_input_is_clean() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    running(tab, now);
    tab.term.feed("\r\n✻ Working… (esc to interrupt)\r\n❯ ".as_bytes());
    tab.term.feed("typed".as_bytes());
    AppState::chat_send(tab, now, false);
    tab.term.feed("\r\x1b[K❯ ".as_bytes());
    AppState::chat_stop(tab, now);
    tab.pane.as_mut().unwrap().chat.output(now, true, false);
    assert!(!AppState::advance_submission(tab, now + QUIET, true));
    tab.term = crate::term::Term::empty((80, 20));
    tab.term.feed("\x1b[?2004h❯ unsubmitted".as_bytes());
    tab.pane.as_mut().unwrap().chat.output(now + QUIET, true, false);
    assert!(!AppState::advance_submission(tab, now + QUIET * 2, true));
    tab.term.feed("\r\x1b[K❯ ".as_bytes());
    let final_output = now + QUIET * 2;
    tab.pane.as_mut().unwrap().chat.output(final_output, true, false);
    assert!(!AppState::advance_submission(tab, final_output, true));
    assert!(AppState::advance_submission(tab, final_output + QUIET, true));
    let pane = tab.pane.as_ref().unwrap();
    assert_eq!(pane.model.chat.latest, Some((100, ChatPhase::Active)));
    assert_eq!(pane.chat.writes, [b"\x1b".as_slice(), b"\x1b[200~next\x1b[201~", b"\r"]);
}

#[test]
fn background_queue_and_image_respect_window_vetoes_but_still_progress_or_expire() {
    for picture in [false, true] {
        for timeout in [false, true].into_iter().filter(|timeout| picture || !timeout) {
            let mut app = demo();
            let tab = app.tabs.shown_mut().unwrap();
            let id = tab.id;
            let now = Instant::now();
            // Keep the demo transcript worker from replacing the hand-built ChatInfo fixture.
            let pane = tab.pane.as_mut().unwrap();
            pane.model = crate::view::model::Model::new(pane.transcript_source.clone(), pane.cwd.clone(), || {});
            pane.next = Some(now + Duration::from_secs(60));
            let later = if timeout { now + crate::view::chat::submission::IMAGE_TIMEOUT } else { now };
            if picture {
                image_draft(tab, "background");
                AppState::chat_send(tab, now, true);
            } else {
                running(tab, now);
                super::send_held(tab, now);
                let pane = tab.pane.as_mut().unwrap();
                pane.model.chat.latest = Some((120, ChatPhase::EndTurn));
                pane.model.chat.prompt = Some(80);
            }
            assert!(app.tabs.activate(SESSIONS));
            let writes = app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.writes.clone();
            for minimized in [true, false] {
                if !minimized {
                    app.dialog = Some(crate::dialogs::Dialog::Confirm {
                        title: "Test dialog".into(),
                        text: "This dialog vetoes automatic sends.".into(),
                        ok: "OK".into(),
                        then: crate::dialogs::Pending::ChatSlash {
                            tab: id,
                            session: None,
                            line: "/clear".into(),
                            from_editor: false,
                        },
                    });
                }
                let allowed = app.chat_window_allows_writes(minimized);
                assert!(!allowed);
                assert!(!app.progress_chat_tabs(now, allowed));
                let chat = &app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat;
                assert!(chat.locked());
                assert_eq!(chat.writes, writes);
            }
            if !timeout {
                app.dialog = None;
            }
            let allowed = app.chat_window_allows_writes(false);
            assert_eq!(allowed, !timeout);
            assert!(!app.progress_chat_tabs(later, allowed), "hidden work does not need a visible redraw");
            assert_eq!(app.tabs.active, None);
            let chat = &app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat;
            if timeout {
                assert_eq!(chat.writes, [b"\x1bv"]);
                assert_eq!(chat.editor.text, "background");
                assert!(chat.error.unwrap().contains("did not show the picture"));
            } else {
                assert!(chat.editor.text.is_empty());
                assert_eq!(chat.writes.last().unwrap(), b"\r");
            }
        }
    }
}

#[test]
fn ctrl_shift_v_pastes_the_plain_text_as_copied_and_never_a_picture() {
    let mut chat = Chat::default();
    // The text as copied: no Markdown made from HTML, nothing escaped.
    chat.paste_plain_from(|| Ok(Some("**bold** <b>R&D</b> my_notes".into())));
    assert_eq!(chat.editor.text, "**bold** <b>R&D</b> my_notes");
    assert!(chat.chips.is_empty() && chat.error.is_none());
    // A clipboard with only a picture: nothing is attached, and the box says where pictures go.
    chat.paste_plain_from(|| Ok(None));
    chat.paste_plain_from(|| Ok(Some(String::new())));
    assert!(chat.chips.is_empty());
    assert_eq!(chat.error, Some(crate::view::chat::input::NO_TEXT));
    assert!(chat.error.unwrap().contains("Ctrl+V") && chat.error.unwrap().contains("Paste picture"));
    // Ctrl+V still attaches the picture when there is no text.
    chat.paste_from(false, || Ok(None), |_| Ok(Some(Chip::Clipboard(clipboard::Picture::sample(3)))));
    assert_eq!(chat.chips, [Chip::Clipboard(clipboard::Picture::sample(3))]);
}

#[test]
fn clipboard_text_wins_without_consulting_the_bitmap_and_picture_can_be_requested() {
    let mut chat = Chat::default();
    let photo = |n| Ok(Some(Chip::Clipboard(clipboard::Picture::sample(n))));
    chat.paste_from(false, || Ok(Some("Excel cell".into())), |_| panic!("must not open the bitmap"));
    assert_eq!(chat.editor.text, "Excel cell");
    assert!(chat.chips.is_empty());
    chat.paste_from(true, || panic!("explicit image must not read text"), |_| photo(1));
    chat.paste_from(false, || Ok(None), |_| photo(2));
    let one = || Chip::Clipboard(clipboard::Picture::sample(1));
    let two = || Chip::Clipboard(clipboard::Picture::sample(2));
    assert_eq!(chat.chips, [one(), two()]);
    chat.remove_chip(0);
    assert_eq!(chat.chips, [two()]);
}

#[test]
fn an_unsaved_clipboard_needs_an_explicit_fresh_choice_and_never_overrides_the_gate() {
    for permitted in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        image_draft(tab, "caption");
        tab.pane.as_mut().unwrap().chat.fail_clipboard_backup = true;
        AppState::send_without_clipboard_backup(tab, now);
        assert!(tab.pane.as_ref().unwrap().chat.writes.is_empty(), "no consent action before an offer");
        for _ in 0..2 {
            AppState::chat_send(tab, now, true);
            let chat = &tab.pane.as_ref().unwrap().chat;
            assert_eq!(chat.error, Some(clipboard::UNSAVED));
            assert!(chat.clipboard_offer.is_some() && chat.writes.is_empty() && !chat.locked());
        }
        if !permitted {
            tab.term.feed(b"\r\nDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel");
        }
        AppState::send_without_clipboard_backup(tab, now);
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert!(chat.clipboard_offer.is_none());
        if permitted {
            assert_eq!(chat.writes, [b"\x1bv"]);
        } else {
            assert!(chat.writes.is_empty());
        }
        assert_eq!(chat.editor.text, "caption");
    }
}

#[test]
fn a_restore_failure_is_reported_only_in_the_originating_chat_even_after_send() {
    let mut app = demo();
    let tab = app.tabs.shown_mut().unwrap();
    let now = Instant::now();
    image_draft(tab, "");
    let report = tab.pane.as_ref().unwrap().chat.clipboard_restore.clone();
    AppState::chat_send(tab, now, true);
    assert!(AppState::advance_submission(tab, now, true));
    report.set_failed(true);
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert!(chat.chips.is_empty());
    assert_eq!(chat.notice(&Default::default()), Some(clipboard::RESTORE_FAILED));
    assert_ne!(Chat::default().notice(&Default::default()), Some(clipboard::RESTORE_FAILED));
    report.set_failed(false);
    assert_ne!(chat.notice(&Default::default()), Some(clipboard::RESTORE_FAILED));
}

#[test]
fn a_closed_picture_tabs_restore_failure_gets_a_window_toast() {
    let mut app = demo();
    let id = app.tabs.active.unwrap();
    let report = app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.clipboard_restore.clone();
    report.set_failed(true);
    app.report_clipboard_failure(&report, Instant::now());
    assert!(app.toasts.is_empty());
    app.tabs.close(id);
    assert!(app.tabs.shown().is_none());
    app.report_clipboard_failure(&report, Instant::now());
    assert!(app.toasts.find(|text| text == clipboard::RESTORE_FAILED).is_some());
}

#[test]
fn send_waits_for_placeholders_and_does_not_send_past_a_failed_picture() {
    for succeeds in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        image_draft(tab, "caption");
        tab.term.feed(&submission::screen::claude_wrapped_input(80, ""));
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.demo = false;
        chat.scripted = true;
        chat.last_output = Some(now - QUIET);
        let (ready, task) = clipboard::worker::Task::controlled();
        chat.paste_from(true, || Ok(None), |_| Ok(Some(Chip::Loading(clipboard::LoadingPicture { bytes: 12, task }))));
        assert!(matches!(chat.chips[1], Chip::Loading(_)));
        AppState::chat_send(tab, now, true);
        assert!(!AppState::advance_submission(tab, now, true));
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        assert!(chat.queue.is_some() && chat.writes.is_empty());
        ready.send(if succeeds { Ok(clipboard::Picture::sample(8)) } else { Err("cannot decode") }).unwrap();
        assert!(chat.collect_pictures());
        AppState::advance_submission(tab, now, true);
        let chat = &tab.pane.as_ref().unwrap().chat;
        if succeeds {
            assert_eq!(chat.writes, [b"\x1bv"]);
            assert_eq!(chat.chips[1], Chip::Clipboard(clipboard::Picture::sample(8)));
        } else {
            assert!(chat.writes.is_empty());
            assert_eq!(chat.chips[1], Chip::PictureFailed);
            assert_eq!(chat.error, Some("cannot decode"));
        }
    }
}

#[test]
fn placeholders_keep_paste_order_count_toward_draft_space_and_can_be_removed() {
    let mut chat = Chat::default();
    let (first, one) = clipboard::worker::Task::controlled();
    let (removed, two) = clipboard::worker::Task::controlled();
    let (last, three) = clipboard::worker::Task::controlled();
    let limit = clipboard::draft_room(std::iter::empty()).unwrap();
    for (i, task) in [one, two, three].into_iter().enumerate() {
        chat.paste_from(
            true,
            || Ok(None),
            |room| {
                assert_eq!(room, limit - 12 * i);
                Ok(Some(Chip::Loading(clipboard::LoadingPicture { bytes: 12, task })))
            },
        );
    }

    last.send(Ok(clipboard::Picture::sample(3))).unwrap();
    assert!(chat.collect_pictures());
    assert!(matches!(chat.chips[0], Chip::Loading(_)));
    assert_eq!(chat.chips[2], Chip::Clipboard(clipboard::Picture::sample(3)));
    chat.remove_chip(1);
    assert!(removed.send(Ok(clipboard::Picture::sample(2))).is_err());
    first.send(Ok(clipboard::Picture::sample(1))).unwrap();
    assert!(chat.collect_pictures());
    assert_eq!(chat.chips, [1, 3].map(|n| Chip::Clipboard(clipboard::Picture::sample(n))));
    assert_eq!(clipboard::draft_room(chat.chips.iter().filter_map(Chip::picture_bytes)), Ok(limit - 2));
}

#[test]
fn prefetch_and_marker_must_both_be_ready_and_a_changed_cli_line_vetoes_the_next_picture() {
    for change_line in [false, true] {
        let mut app = demo();
        let tab = app.tabs.shown_mut().unwrap();
        let now = Instant::now();
        image_draft(tab, "caption");
        tab.term.feed(&submission::screen::claude_wrapped_input(80, ""));
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.demo = false;
        chat.scripted = true;
        chat.last_output = Some(now - QUIET);
        chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(7)));
        let (first, task) = clipboard::worker::Task::controlled();
        let (next, prefetch) = clipboard::worker::Task::controlled();
        chat.handoff_tasks.extend([task, prefetch]);
        let echo = |tab: &mut crate::tabs::Tab, line: &str| {
            tab.term.feed(format!("\r\x1b[K❯ {line}").as_bytes());
            tab.pane.as_mut().unwrap().chat.output(now, true, false);
        };
        AppState::chat_send(tab, now, true);
        assert!(!AppState::advance_submission(tab, now, true));
        assert!(tab.pane.as_ref().unwrap().chat.writes.is_empty());

        assert!(first.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
        assert!(AppState::advance_submission(tab, now, true));
        let chat = &tab.pane.as_ref().unwrap().chat;
        assert_eq!(chat.writes, [b"\x1bv"]);
        assert!(chat.handoff_tasks.is_empty(), "second decode was requested before any marker");
        if !change_line {
            assert!(next.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
            assert!(!AppState::advance_submission(tab, now, true), "ready bytes alone do not authorize Alt+V");
        }
        echo(tab, "[Image #3]");
        assert!(AppState::advance_submission(tab, now, true));
        if change_line {
            let chat = &tab.pane.as_ref().unwrap().chat;
            assert_eq!(chat.writes, [b"\x1bv"], "marker alone does not authorize Alt+V");
            echo(tab, "[Image #3] unexpected");
            assert!(next.send(Ok(clipboard::PreparedPicture::sample())).is_ok());
            assert!(AppState::advance_submission(tab, now, true));
            let chat = &tab.pane.as_ref().unwrap().chat;
            assert_eq!(chat.writes, [b"\x1bv"]);
            assert!(chat.recovery_notice().is_some());
        } else {
            assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [b"\x1bv", b"\x1bv"]);
        }
    }
}

#[test]
fn clipboard_contention_reports_busy_and_keeps_the_draft_available() {
    let mut chat = Chat::default();
    chat.editor.insert("draft");
    chat.editor.select_all();
    let busy = clipboard::BUSY;
    let mut reads = 0;
    for plain in [false, true] {
        let read = || {
            reads += 1;
            Err(busy)
        };
        if plain {
            chat.paste_plain_from(read);
        } else {
            chat.paste_from(false, read, |_| panic!("busy text paste must not try the clipboard again"));
        }
        assert_eq!(chat.error, Some(busy));
        assert_eq!(chat.editor.text, "draft");
    }
    assert_eq!(reads, 2);
    let mut writes = 0;
    assert!(!chat.editor_copy_to(true, |text| {
        writes += 1;
        assert_eq!(text, "draft");
        Err(busy)
    }));
    assert_eq!(writes, 1);
    assert_eq!(chat.error, Some(busy));
    assert_eq!(chat.editor.selection(), 0..5);
    chat.paste_from(false, || Ok(Some("retry".into())), |_| panic!("text is now available"));
    assert_eq!(chat.editor.text, "retry");
    assert_eq!(chat.error, None);

    chat.editor.select_all();
    assert!(!chat.editor_copy_to(false, |_| Err(busy)));
    assert!(!chat.editor_copy_to(false, |_| Ok(())));
    assert_eq!(chat.error, None);
}
