use super::report::{Choice, reported_effort, reported_model};
use super::*;

#[test]
fn rename_echo_preserves_spaces_across_a_terminal_wrap() {
    let mut screen = mdshared_term::Screen::new(18, 6, 0);
    screen.feed("❯ /rename Project  Notes".as_bytes());
    assert!(screen::rename_echo(&screen, "/rename Project  Notes"));
    assert!(!screen::rename_echo(&screen, "/rename Project Notes"));
    assert!(!screen::rename_echo(&screen, "/rename ProjectNotes"));
}
use crate::view::chat::QUIET;
use mdshared_term::Screen;

#[test]
fn a_draft_with_a_no_break_space_reads_back_exactly() {
    let mut screen = Screen::new(40, 6, 0);
    let rule = "─".repeat(40);
    screen.feed(format!("{rule}\r\n❯ 50\u{a0}%\r\n{rule}\x1b[2;7H").as_bytes());
    assert_eq!(prompt(&screen).as_deref(), Some("50\u{a0}%"));
    let mut empty = Screen::new(40, 6, 0);
    empty.feed(format!("{rule}\r\n❯\u{a0}\r\n{rule}\x1b[2;3H").as_bytes());
    assert_eq!(prompt(&empty).as_deref(), Some(""));
}

#[test]
fn image_confirmation_requires_the_cursor_prompt_and_a_whole_numeric_marker() {
    let mut screen = Screen::new(80, 12, 0);
    screen.feed("❯ [Image #7]\r\nAssistant says [Image #9]\r\n❯ ".as_bytes());
    assert!(clean_prompt(&screen));
    assert_eq!(new_image_marker(&screen, &[]), None);
    screen.feed(b"[Image #0]");
    assert_eq!(new_image_marker(&screen, &[]), None);
    screen.feed("\r\n❯ [Image #12]".as_bytes());
    assert_eq!(new_image_marker(&screen, &[]), Some(12));
    screen.feed(b" draft");
    assert_eq!(new_image_marker(&screen, &[]), None);
}

#[test]
fn a_picture_can_only_confirm_an_appended_distinct_marker() {
    for (input, expected) in [
        ("[Image #3]", None),
        ("[Image #4]", None),
        ("[Image #3][Image #3]", None),
        ("[Image #4][Image #3]", None),
        ("[Image #3][Image #4][Image #5]", None),
        ("[Image #3] [Image #4] caption", None),
        ("[Image #3][Image #4]", Some(4)),
        ("[Image #3] [Image\r\n  #11]", Some(11)),
    ] {
        let mut screen = Screen::new(80, 12, 0);
        screen.feed(format!("❯ {input}").as_bytes());
        assert_eq!(new_image_marker(&screen, &[3]), expected, "{input}");
    }
}

#[test]
fn slash_prompt_evidence_needs_quiet_and_rejects_existing_input_or_busy_footer() {
    let mut screen = Screen::new(80, 12, 0);
    screen.feed("❯ ".as_bytes());
    assert!(idle_slash_prompt(&screen, true));
    assert!(!idle_slash_prompt(&screen, false));
    screen.feed(b"existing");
    assert!(!idle_slash_prompt(&screen, true));
    // The words alone, in what Claude wrote above the input, are not a running turn.
    screen.feed("\x1b[2K\r  Press esc to interrupt a turn.\r\n❯ ".as_bytes());
    assert!(idle_slash_prompt(&screen, true));
    // The CLI's working line above the input is, and so is the hint under it.
    screen.feed("\x1b[2K\r✽ Befuddling… (8s · ↓ 101 tokens)\r\n❯ ".as_bytes());
    assert!(!idle_slash_prompt(&screen, true));
    let mut hinted = Screen::new(80, 12, 0);
    hinted.feed("❯ \r\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt\x1b[1;3H".as_bytes());
    assert!(!idle_slash_prompt(&hinted, true));
}

#[test]
fn reports_only_parse_bounded_explicit_success_values() {
    assert_eq!(reported_effort("Set effort level to max (this session only)"), Some("max"));
    assert_eq!(reported_effort("Effort level: auto"), Some("auto"));
    assert_eq!(reported_effort("/effort high"), None);
    assert_eq!(reported_model("Set model to Sonnet 4.6 (default)"), Some("Sonnet 4.6".into()));
    assert_eq!(reported_model("Couldn't set model to sonnet"), None);
    assert_eq!(reported_model("Set model to bogus\u{1b}"), None);
}

#[test]
fn unchanged_screen_reports_are_not_confirmation_but_repeated_new_reports_are() {
    let now = Instant::now();
    let mut screen = Screen::new(80, 16, 0);
    screen.feed("  ⎿ Set effort level to low\r\n❯ ".as_bytes());
    let mut chat = Chat { slash: true, ..Default::default() };
    chat.cli_report.effort = Some("high");
    chat.cli_report.baseline = local_reports(&screen);
    chat.cli_report.expects = Some(Choice::Effort);
    chat.cli_report.tracking = true;
    chat.output(now - QUIET, true, false);
    assert!(chat.observe_cli(&ChatInfo::default(), &screen, now));
    assert_eq!(chat.cli_report.effort, Some("high"));
    assert!(chat.error.unwrap().contains("did not report an effort change"));
    chat.error = None;
    chat.cli_report.epoch = chat.output_epoch;
    chat.cli_report.expects = Some(Choice::Effort);
    chat.cli_report.tracking = true;
    screen.feed("\r\n  ⎿ Set effort level to low\r\n❯ ".as_bytes());
    chat.output(now - QUIET, true, false);
    assert!(chat.observe_cli(&ChatInfo::default(), &screen, now));
    assert_eq!(chat.cli_report.effort, Some("low"));
    assert!(chat.error.is_none());
}

#[test]
fn slash_refuses_controls_and_requires_a_command_name() {
    assert_eq!(slash_bytes("/model sonnet").unwrap(), b"/model sonnet");
    assert!(slash_bytes("/").is_none());
    assert!(slash_bytes("/ model").is_none());
    assert!(slash_bytes("/effort low\r/model").is_none());
}

#[test]
fn boxed_prompt_ignores_sgr_faint_placeholders_but_never_typed_text_or_menus() {
    fn boxed(content: &str) -> Screen {
        let mut screen = Screen::new(80, 12, 0);
        screen.feed(
            format!(
                "    ╭{}╮\r\n    │ ❯ {content}{}│\r\n    ╰{}╯\r\n    Sonnet 5.5 · ? for shortcuts\x1b[2;9H",
                "─".repeat(41),
                " ".repeat(38 - content.replace("\x1b[2m", "").replace("\x1b[22m", "").chars().count()),
                "─".repeat(41)
            )
            .as_bytes(),
        );
        screen
    }
    let faint = "\x1b[2mTry \"fix lint errors\"\x1b[22m";
    let mut screen = boxed(faint);
    assert!(clean_prompt(&screen));
    screen.feed(b"\x1b[2;14H");
    assert!(clean_prompt(&screen), "cursor can sit before or on the placeholder");
    assert!(!clean_prompt(&boxed("Try \"fix lint errors\"")));
    assert_eq!(prompt(&boxed("/model sonnet")).as_deref(), Some("/model sonnet"));
    assert_eq!(prompt(&boxed("[Image #3]")).as_deref(), Some("[Image #3]"));
    screen.feed(" \x1b[5;1H↑↓ navigate · Enter to select · Esc to cancel\x1b[2;9H".as_bytes());
    assert!(!clean_prompt(&screen));
    let mut screen = boxed(faint);
    screen.feed(b"\x1b[5;1HDo you want to proceed?\r\n1. Yes\r\n2. No\r\nEsc to cancel\x1b[2;9H");
    assert!(!clean_prompt(&screen));
    let mut screen = boxed(faint);
    screen.feed("\x1b[?1049h❯ ".as_bytes());
    assert!(!clean_prompt(&screen));
}

#[test]
fn an_apparently_empty_row_cannot_be_the_head_or_tail_of_wrapped_terminal_input() {
    let mut screen = Screen::new(12, 8, 0);
    screen.feed("❯           existing text\x1b[1;3H".as_bytes());
    assert!(!clean_prompt(&screen));
    let mut screen = Screen::new(12, 8, 0);
    screen.feed("earlier text❯ ".as_bytes());
    assert!(!clean_prompt(&screen));
}

#[test]
fn a_wrapped_rule_above_the_prompt_is_the_input_box_not_earlier_text() {
    // Seen mid-turn in Claude Code 2.1.332: the full-width rule over `❯` carries the wrap mark.
    let mut screen = Screen::new(12, 8, 0);
    screen.feed(
        "────────────❯ 
────────────\x1b[2;3H"
            .as_bytes(),
    );
    assert!(screen.line(0).unwrap().wrapped());
    assert!(clean_prompt(&screen));
    let mut screen = Screen::new(12, 8, 0);
    screen.feed("─────── text❯ ".as_bytes());
    assert!(!clean_prompt(&screen));
}

#[test]
fn the_effort_chip_reads_the_transcripts_replies_whoever_typed_the_command() {
    use crate::view::chat::effort::Start;
    let now = Instant::now();
    let screen = Screen::new(80, 6, 0);
    let mut chat = Chat::default();
    let mut info = ChatInfo::default();
    assert_eq!(chat.effort_label(&info), "—", "nothing known");
    info.model = Some("claude-opus-5-5".into());
    assert_eq!(chat.effort_label(&info), "medium (default)");
    chat.set_starting_effort(Start::Set("high"));
    assert_eq!(chat.effort_label(&info), "high", "the flag or the settings");

    // `/effort` typed in the terminal: not tracked on the screen, read from the transcript.
    info.effort_report = Some((500, "Set effort level to low (saved as your default for new sessions)".into()));
    assert!(chat.observe_cli(&info, &screen, now));
    assert_eq!(chat.effort_label(&info), "low");
    assert!(!chat.observe_cli(&info, &screen, now), "a report counts once");

    // A model chosen later starts from its own level again.
    info.model_report = Some((600, "Set model to Sonnet 5.5 (default)".into()));
    assert!(chat.observe_cli(&info, &screen, now));
    assert_eq!(chat.cli_report.model.as_deref(), Some("Sonnet 5.5"));
    assert_eq!(chat.effort_label(&info), "high");
    info.effort_report = Some((700, "Set effort level to max (this session only)".into()));
    chat.observe_cli(&info, &screen, now);
    assert_eq!(chat.effort_label(&info), "max");

    // The environment variable outranks every command.
    chat.set_starting_effort(Start::Env("xhigh"));
    assert_eq!(chat.effort_label(&info), "xhigh");
}

#[test]
fn several_lines_show_as_typed_or_as_the_paste_marker() {
    let mut screen = Screen::new(60, 10, 0);
    screen.feed("────────\r\n❯ first line\r\n  second line\r\n────────\x1b[3;14H".as_bytes());
    assert!(screen::shows_lines(&screen, "first line\nsecond line"));
    assert!(!screen::shows_lines(&screen, "first line\nother line"));
    let mut marker = Screen::new(60, 10, 0);
    marker.feed("❯ [Pasted text #2 +41 lines]".as_bytes());
    assert!(screen::shows_lines(&marker, "a\nb"));
    let mut picture = Screen::new(60, 10, 0);
    picture.feed("❯ [Image #1][Image #2] [Pasted text #1 +4 lines]".as_bytes());
    // A long single line (2.1.332): no line count.
    let mut single = Screen::new(60, 6, 0);
    single.feed("❯ [Pasted text #1]".as_bytes());
    assert!(screen::shows_lines(&single, "a long line that Claude Code collapsed"));
    assert!(screen::shows_picture_input(&picture, &[1, 2], "a\nb", true));
    assert!(screen::shows_picture_input(&picture, &[1, 2], "[Image #20] as literal text\nb", true));
    assert!(!screen::shows_picture_input(&picture, &[2, 1], "a\nb", true));
    assert!(!screen::shows_picture_input(&picture, &[1], "a\nb", true));
    assert!(!screen::shows_picture_input(&picture, &[1, 2], "", true));
    assert!(!screen::shows_lines(&picture, "a\nb"));
    assert!(screen::shows_lines(&marker, "[Image #1] as literal text\nb"));
    let mut other = Screen::new(60, 10, 0);
    other.feed("❯ [Pasted text #x +4 lines]".as_bytes());
    assert!(!screen::shows_lines(&other, "a\nb"));
}
