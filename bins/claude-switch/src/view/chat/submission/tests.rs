use super::report::{Choice, reported_effort, reported_model};
use super::*;

#[test]
fn rename_echo_reads_claude_codes_own_wrapping_of_the_recorded_long_line() {
    use crate::view::chat::question::screens::recorded::{PLAIN_LONG, recorded};
    let long = "The quick brown fox jumps over the lazy dog while the river keeps moving past the old stone \
        bridge and the children watch the little boats drift slowly toward the sea where gulls circle above \
        the harbour walls and fishermen mend their nets in the warm afternoon light.";
    let screen = recorded(PLAIN_LONG);
    // No terminal wrap mark on the first row, `>` without Unicode, two-space indents.
    let first = screen.cursor().row - 2;
    assert!(prompt(&screen).is_none() && !screen.line(first).unwrap().wrapped());
    assert!(screen::rename_echo(&screen, long));
    // Exactly one space where a row breaks, none dropped elsewhere, nothing more or less.
    for other in [
        long.replace("stone bridge", "stonebridge"),
        long.replace("stone bridge", "stone  bridge"),
        long.replace("the lazy", "the  lazy"),
        long[..40].to_owned(),
        format!("{long} more"),
        long.replace("circle above", "circle Above"),
    ] {
        assert!(!screen::rename_echo(&screen, &other), "{other}");
    }
}

#[test]
fn a_long_rename_reads_back_on_an_80_column_terminal_and_a_terminal_soft_wrap_does_not() {
    let line = format!("/rename {}", "Continue the handover of the tile cache and the flaky test fixes after review");
    assert!(line.len() > 80);
    let mut screen = mdshared_term::Screen::new(80, 12, 0);
    screen.feed(&screen::claude_wrapped_input(80, &line));
    assert!(prompt(&screen).is_none(), "not one row");
    assert!(screen::rename_echo(&screen, &line));
    assert!(!screen::rename_echo(&screen, &line.replace("cache and", "cacheand")));
    // The terminal's own wrap, which Claude Code never draws: no indent, so not the line.
    let rule = "─".repeat(18);
    let mut raw = mdshared_term::Screen::new(18, 6, 0);
    raw.feed(format!("{rule}\r\n❯ /rename Project Notes\r\n{rule}\x1b[3;7H").as_bytes());
    assert!(!screen::rename_echo(&raw, "/rename Project Notes"));
}

#[test]
fn only_lines_without_ambiguous_spaces_read_across_rows() {
    assert!(screen::rename_rows_readable("/rename Project Notes"));
    for line in ["/rename Project  Notes", "/rename Notes ", " /rename Notes", "/rename Pro\u{a0}ject", "/rename a\tb"]
    {
        assert!(!screen::rename_rows_readable(line), "{line:?}");
    }
    let line = format!("/rename {}", ["word"; 30].join("  "));
    let mut screen = mdshared_term::Screen::new(80, 12, 0);
    screen.feed(&screen::claude_wrapped_input(80, &line));
    assert!(!screen::rename_echo(&screen, &line), "a run of spaces at a break is ambiguous");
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
    // As Claude Code prints it after `/model` (owner's screenshot, 2026-12-04, and recordings).
    assert_eq!(reported_model("Set model to `Opus 5.5` for this session only"), Some("Opus 5.5".into()));
    assert_eq!(
        reported_model("Set model to `Opus 5.5` and saved as your default for new sessions"),
        Some("Opus 5.5".into())
    );
    assert_eq!(
        reported_model("Set model to Opus 5.5 and saved as your default for new sessions"),
        Some("Opus 5.5".into())
    );
    assert_eq!(reported_model("Set model to Sonnet 5.5 (this session only)"), Some("Sonnet 5.5".into()));
    assert_eq!(reported_model("Set model to `sonnet (claude-sonnet-5-5)`"), Some("claude-sonnet-5-5".into()));
    assert_eq!(reported_model("Set model to `Opus 5.5"), None);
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
fn ultracode_replies_and_commands_read_as_claude_code_words_them() {
    // 2.1.333, recorded 2026-12-02.
    assert_eq!(
        reported_ultracode("Ultracode on (this session only): dynamic workflows on every task. Effort stays medium."),
        Some(true)
    );
    assert_eq!(reported_ultracode("Ultracode off. Effort stays high."), Some(false));
    assert_eq!(reported_ultracode("Effort level set to auto · Ultracode off"), Some(false));
    assert_eq!(
        reported_ultracode("Ultracode needs dynamic workflows turned on (see /config). Options: low"),
        Some(false)
    );
    assert_eq!(reported_ultracode("Set effort level to high (saved as your default for new sessions): x"), None);
    assert_eq!(reported_ultracode("Ultracode keyword ignored for this prompt"), None);
    for (args, ultra) in [("ultracode", true), ("ultracode off", true), ("Ultracode on", true), ("high", false)] {
        assert_eq!(super::report::ultracode_args(args), ultra, "{args}");
    }
    assert!(!super::report::ultracode_args("ultracode now please"));
    assert_eq!(ultracode_command(true), "/effort ultracode");
    assert_eq!(ultracode_command(false), "/effort ultracode off");
    let mut report = CliReport::default();
    report.begin(Vec::new(), 0, false, None, "/effort ultracode off");
    assert!(report.expects == Some(Choice::Ultracode));
    report.begin(Vec::new(), 0, false, None, "/effort high");
    assert!(report.expects == Some(Choice::Effort));
}

#[test]
fn the_effort_menus_ultracode_is_confirmed_by_claude_codes_reply_and_read_from_the_screen() {
    use crate::view::chat::question::screens::recorded::{EFFORT_ULTRACODE_OFF, EFFORT_ULTRACODE_ON, recorded};
    let now = Instant::now();
    let before = Screen::new(100, 40, 0);
    let mut chat = Chat { slash: true, ..Default::default() };
    chat.cli_report.begin(local_reports(&before), chat.output_epoch, false, None, "/effort ultracode");
    chat.output(now - QUIET, true, false);
    let on = recorded(EFFORT_ULTRACODE_ON);
    assert!(chat.observe_cli(&ChatInfo::default(), &on, now));
    assert_eq!(chat.cli_report.ultracode, Some(true));
    assert!(chat.ultracode_on());
    assert!(chat.error.is_none(), "{:?}", chat.error);
    // Off again: the plain rule and the indicator say so, whoever typed the command.
    chat.output(now - QUIET, true, false);
    assert!(chat.observe_cli(&ChatInfo::default(), &recorded(EFFORT_ULTRACODE_OFF), now));
    assert_eq!(chat.cli_report.ultracode, Some(false));

    // No reply about it: the command is reported as not confirmed, and the state is left alone.
    let mut chat = Chat { slash: true, ..Default::default() };
    let mut idle = Screen::new(80, 16, 0);
    idle.feed("  ⎿ Set effort level to low\r\n❯ ".as_bytes());
    chat.cli_report.begin(local_reports(&idle), chat.output_epoch, false, None, "/effort ultracode");
    chat.output(now - QUIET, true, false);
    chat.observe_cli(&ChatInfo::default(), &idle, now);
    assert_eq!(chat.cli_report.ultracode, None);
    assert!(chat.error.unwrap().contains("did not report an Ultracode change"));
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
fn a_new_sessions_model_chip_names_the_headers_model_until_the_transcript_names_one() {
    use crate::view::chat::question::screens::recorded::recorded;
    let now = Instant::now();
    let mut chat = Chat::default();
    let mut info = ChatInfo::default();
    // Nothing known: the chip's own fallback ("Model").
    assert_eq!(chat.chip_model(&info), None);
    // The launch's model (`--model`, the account's settings), as a JSON tab or a terminal before
    // its banner is drawn knows it.
    chat.set_starting_model(Some("claude-opus-5-5".into()));
    assert_eq!(chat.chip_model(&info), Some("claude-opus-5-5"));
    // The banner over a new chat (the owner's screenshot: "Opus 5.5 with medium effort").
    let banner = recorded(crate::view::chat::readme_shots::IDLE);
    assert!(chat.observe_cli(&info, &banner, now), "read once");
    assert_eq!(chat.chip_model(&info), Some("Opus 5.5 · Claude Max"));
    assert!(!chat.observe_cli(&info, &banner, now), "not read again");
    // The transcript says otherwise, then a `/model` reply: each wins in turn.
    info.model = Some("claude-sonnet-5-5".into());
    assert_eq!(chat.chip_model(&info), Some("claude-sonnet-5-5"));
    info.model_report = Some((600, "Set model to Haiku 5.5".into()));
    chat.observe_cli(&info, &Screen::new(80, 6, 0), now);
    assert_eq!(chat.chip_model(&info), Some("Haiku 5.5"));
    // `/clear`: another reading with no model yet. Neither the old banner nor the launch's model
    // names it any more: the chip says only "Model" until the new chat's banner or transcript does.
    let blank = Screen::new(80, 6, 0);
    let mut cleared = ChatInfo::default();
    cleared.generation = info.generation + 1;
    // (The `/model` reply was taken back once the transcript named the model.)
    chat.cli_report.model = None;
    chat.observe_cli(&cleared, &blank, now);
    assert_eq!(chat.chip_model(&cleared), None);
    // The banner is looked for once per screen change, not every frame while no model is known.
    assert!(!chat.observe_cli(&cleared, &banner, now), "same output: not parsed again");
    // The banner drawn again for the new chat is read again.
    chat.output_epoch += 1;
    assert!(chat.observe_cli(&cleared, &banner, now));
    assert_eq!(chat.chip_model(&cleared), Some("Opus 5.5 · Claude Max"));
    // A `/clear` Claude Code writes into the same transcript is another reading too (DESIGN).
    let mut same_file = cleared.clone();
    same_file.local_clear = Some(900);
    assert_eq!(chat.chip_model(&same_file), None, "the old banner no longer speaks");
    chat.output_epoch += 1;
    assert!(chat.observe_cli(&same_file, &banner, now));
    assert_eq!(chat.chip_model(&same_file), Some("Opus 5.5 · Claude Max"));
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

#[test]
fn each_paste_of_a_message_shows_as_its_own_marker_where_it_was_sent() {
    let apart = super::screen::PASTES_APART;
    let paste = "l1\nl2\nl3\nl4";
    let long = "x".repeat(900);
    let input = |text: &str| {
        let mut screen = Screen::new(100, 20, 0);
        screen.feed(format!("❯ {}", text.replace('\n', "\r\n  ")).as_bytes());
        screen
    };
    // What was sent, in parts: a typed line and two cards; two cards alone; a card, typed text
    // and a card; a card alone; long typed text and a card.
    let two = format!("Look at this:{apart}{paste}{apart}{apart}{long}{apart}");
    let two_alone = format!("{apart}{paste}{apart}{apart}{long}{apart}");
    let mixed = format!("{apart}{paste}{apart} and then{apart}{long}{apart}");
    let alone = format!("{apart}{paste}{apart}");
    let long_typed = format!("t1\nt2\nt3\nt4{apart}{paste}{apart}");
    let shows = |shown: &str, expected: &str| screen::shows_lines(&input(shown), expected);

    // As Claude Code 2.1.346 shows two pastes after a typed line, or two cards alone.
    assert!(shows("Look at this:[Pasted text #1 +3 lines][Pasted text #2]", &two));
    assert!(shows("[Pasted text #1 +3 lines][Pasted text #2]", &two_alone));
    // A marker may wrap onto the next row anywhere: at one of its spaces, inside
    // "[Pasted text #", mid-word, or between digits.
    assert!(shows("Look at this:[Pasted text #1 +3\nlines][Pasted text #2]", &two));
    assert!(shows("Look at this:[Pasted\ntext #1 +3 lines][Pasted text #2]", &two));
    assert!(shows("Look at this:[Pas\nted text #\n1 +3 lin\nes][Pasted text #2]", &two));
    assert!(shows("Look at this:[\nPasted text #1 +3\nli\nnes]\n[Pasted text\n#2]", &two));
    // A card, typed text, a card: each marker where its paste was sent.
    assert!(shows("[Pasted text #1 +3 lines] and then[Pasted text #2]", &mixed));
    assert!(shows("[Pasted text #1 +3 lines] and\n  then[Pasted text #2]", &mixed), "the typed text wraps too");
    // A message that is only a paste.
    assert!(shows("[Pasted text #1 +3 lines]", &alone));
    assert!(shows("[Pasted\ntext #1 +3\nlines]", &alone));
    // Long typed text (>2 breaks) may also collapse to its own marker, unlike short typed text.
    assert!(shows("[Pasted text #1 +3 lines][Pasted text #2 +3 lines]", &long_typed));
    assert!(shows("t1\nt2\nt3\nt4[Pasted text #1 +3 lines]", &long_typed));
    assert!(
        !shows("[Pasted text #1 +5 lines][Pasted text #2 +3 lines][Pasted text #3]", &two),
        "short typed text never matches a third paste marker"
    );
    assert!(
        !shows("[Pasted text #1 +5 lines][Pasted text #2 +3 lines][Pasted text #3]", &mixed),
        "short text between cards never matches a marker"
    );
    // A newer version that shows a paste as it is, not as its marker.
    assert!(shows("Look at this:l1\nl2\nl3\nl4[Pasted text #2]", &two));
    assert!(shows(&format!("Look at this:l1\nl2\nl3\nl4{long}"), &two));
    // The wrong count of cards: one of two, three for two, two for one, or a card missing.
    assert!(!shows("Look at this:[Pasted text #1 +3 lines]", &two), "one marker for two cards");
    assert!(!shows("Look at this:[Pasted text #1 +3 lines][Pasted text #2][Pasted text #3]", &two));
    assert!(!shows("[Pasted text #1 +3 lines]", &two_alone), "one marker for two cards alone");
    assert!(!shows("[Pasted text #1 +3 lines][Pasted text #2][Pasted text #3]", &two_alone));
    assert!(!shows("[Pasted text #1 +3 lines][Pasted text #2]", &alone), "a card alone, a second marker");
    assert!(!shows("[Pasted text #1 +3 lines]", &long_typed), "one marker for long typed + card");
    assert!(!shows("[Pasted text #1 +3 lines] and then", &mixed));
    assert!(!shows("[Pasted text #2]", &mixed));
    // Other words, missing spaces, or no marker that reads as one.
    assert!(!shows("Look at that:[Pasted text #1 +3 lines][Pasted text #2]", &two));
    assert!(!shows("Look atthis:[Pasted text #1 +3 lines][Pasted text #2]", &two));
    assert!(!shows("Look at this:[Pastedtext #1 +3 lines][Pasted text #2]", &two));
    assert!(!shows("Look at this:[Pasted text #1 +3 lines] and later[Pasted text #2]", &mixed));
    assert!(!shows("Look at this:[Pasted text #x +3 lines][Pasted text #2]", &two));
    assert!(!shows("Look at this:[Pasted text #1 +3 lines][Pasted text]", &two));
    assert!(!shows("Look at this:[Pasted text #1 3 lines][Pasted text #2]", &two));
    assert!(!shows("Look at this: Pasted text #1 +3 lines][Pasted text #2]", &two));
    // A marker's line count is Claude Code's to say: one line, or the singular.
    assert!(shows("[Pasted text #1 +1 line]", &alone));
    assert!(shows("[Pasted text #1]", &alone));
    // The demo's echo is such an input, and a message without cards reads as before.
    assert_eq!(screen::as_shown(&two), "Look at this:\n[Pasted text #1 +3 lines]\n[Pasted text #2]");
    assert_eq!(screen::as_shown(&alone), "\n[Pasted text #1 +3 lines]");
    assert!(shows(&screen::as_shown(&two), &two) && shows(&screen::as_shown(&mixed), &mixed));
    assert_eq!(screen::as_shown("plain\ntext"), "plain\ntext");
    assert!(screen::shows_lines(&input("a\nb"), "a\nb") && !screen::shows_lines(&input("a\nc"), "a\nb"));
}

#[test]
fn a_draft_of_several_lines_does_not_read_as_a_wrapped_rename() {
    // `/rename Foo⏎bar`: Claude Code indents the second line as it does a wrapped row, but the
    // first row breaks where `bar` would have fitted after it.
    let rule = "─".repeat(80);
    let mut screen = mdshared_term::Screen::new(80, 8, 0);
    screen.feed(format!("{rule}\r\n❯\u{a0}/rename Foo\r\n  bar\r\n{rule}\x1b[3;6H").as_bytes());
    assert!(screen::shows_some_input(&screen));
    assert!(!screen::rename_echo(&screen, "/rename Foo bar"));
    assert!(screen::line_rows(&screen).is_none());
    // The same words where the first row is full do read as the wrapped line.
    let name = format!("{} Foo", "x".repeat(80 - 2 - "/rename ".len() - 4 - 1));
    let mut full = mdshared_term::Screen::new(80, 8, 0);
    full.feed(&screen::claude_wrapped_input(80, &format!("/rename {name} bar")));
    assert!(screen::rename_echo(&full, &format!("/rename {name} bar")));
}

#[test]
fn ultracode_off_while_already_off_is_confirmed_by_its_recorded_reply() {
    // Review of 2026-12-02: 2.1.333 answers it as when it was on ("Ultracode off. Effort stays
    // medium."), which a handover sends when it cannot read the state.
    use crate::view::chat::question::screens::recorded::{EFFORT_ULTRACODE_OFF_WHEN_OFF, recorded};
    let screen = recorded(EFFORT_ULTRACODE_OFF_WHEN_OFF);
    let replies: Vec<_> = local_reports(&screen).into_iter().map(|(_, line)| line).collect();
    assert!(replies.iter().any(|line| reported_ultracode(line) == Some(false)), "{replies:?}");
    let now = Instant::now();
    let mut chat = Chat { slash: true, ..Default::default() };
    chat.cli_report.begin(Vec::new(), chat.output_epoch, false, None, "/effort ultracode off");
    chat.output(now - QUIET, true, false);
    chat.observe_cli(&ChatInfo::default(), &screen, now);
    assert_eq!(chat.cli_report.ultracode, Some(false));
    assert!(chat.error.is_none(), "{:?}", chat.error);
}

#[test]
fn a_json_tabs_model_chip_follows_a_model_reply_before_and_after_the_first_message() {
    // Owner, 2026-12-04: a new JSON session showed "Fable" after "/model opus" said "Set model to
    // `Opus 5.5` for this session only".
    let mut chat = Chat::default();
    let mut info = ChatInfo::default();
    chat.set_starting_model(Some("claude-fable-5".into()));
    assert!(chat.observe_stream_model(Some(&(1, "Set model to `Opus 5.5` for this session only".into()))));
    assert_eq!(chat.chip_model(&info), Some("Opus 5.5"));
    assert!(!chat.observe_stream_model(Some(&(1, "Set model to `Opus 5.5` for this session only".into()))));
    // The transcript's older assistant model does not take the chip back.
    info.model = Some("claude-fable-5".into());
    assert_eq!(chat.chip_model(&info), Some("Opus 5.5"));
    assert!(chat.observe_stream_model(Some(&(2, "Set model to `sonnet (claude-sonnet-5-5)`".into()))));
    assert_eq!(chat.chip_model(&info), Some("claude-sonnet-5-5"));
}

/// What was typed is compared with what the input shows: a lost accent would leave a message
/// waiting for an echo that is there.
#[test]
fn the_input_reads_back_with_accents_and_joined_emoji() {
    let joined = crate::term::JOINED;
    let rule = "─".repeat(60);
    let shown = |text: &str| {
        let mut screen = mdshared_term::Screen::new(60, 4, 0);
        screen.feed(format!("{rule}\r\n\r\n{rule}\x1b[2;1H❯\u{a0}{text}").as_bytes());
        screen
    };
    for text in [joined, "e\u{301}", "\u{1f44d}\u{1f3fd}", "\u{2764}\u{fe0f} x"] {
        let screen = shown(text);
        assert_eq!(prompt(&screen).as_deref(), Some(text), "{}", text.escape_unicode());
        assert!(screen::shows_lines(&screen, text) && screen::rename_echo(&screen, text));
    }
    assert!(!screen::rename_echo(&shown(joined), &joined.replace('\u{301}', "")));
    // A command with a mark on its last letter is not the command.
    assert!(screen::exact_command(&shown("/clear"), "/clear"));
    assert!(!screen::exact_command(&shown("/clear\u{301}"), "/clear"));
    // A dim hint is no input, its marks neither.
    let dim = shown(&format!("\x1b[2m{joined}\x1b[0m"));
    assert_eq!(prompt(&dim).as_deref(), Some(""));
    assert!(!screen::shows_lines(&dim, joined) && !screen::shows_line(&dim, joined));
    // Over two rows, as Claude Code breaks a long line.
    let line = format!("{joined} and some more words that go on up to the end {joined} so it is long");
    let (first, second) = line.split_at(line.find(" the end").unwrap());
    let mut screen = mdshared_term::Screen::new(60, 5, 0);
    screen.feed(format!("{rule}\r\n❯\u{a0}{first}\r\n\r\n{rule}\x1b[3;1H  {}", second.trim_start()).as_bytes());
    assert_eq!(screen::line_rows(&screen), Some(vec![first.to_owned(), second.trim_start().to_owned()]));
    assert!(screen::rename_echo(&screen, &line) && screen::shows_wrapped(&screen, &line));
}

/// Claude Code composes accents, and draws only the first part of an emoji with anything after it.
/// The message is there all the same: Enter must not wait for the rest of it.
#[test]
fn a_message_reads_back_as_claude_code_draws_it() {
    let rule = "─".repeat(60);
    let shown = |text: &str| {
        let mut screen = mdshared_term::Screen::new(60, 4, 0);
        screen.feed(format!("{rule}\r\n\r\n{rule}\x1b[2;1H❯\u{a0}{text}").as_bytes());
        screen
    };
    for (typed, drawn) in [
        ("\u{1f44d}\u{1f3fd} x", "\u{1f44d} x"),
        ("good work \u{1f44d}\u{1f3fd} thanks", "good work \u{1f44d} thanks"),
        ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} x", "\u{1f468} x"),
        ("\u{1f937}\u{200d}\u{2642}\u{fe0f} x", "\u{1f937} x"),
        ("1\u{fe0f}\u{20e3} x", "1\u{fe0f} x"),
        ("a n\u{303} b", "a \u{f1} b"),
        ("x \u{1f1f9}\u{1f1f7}\u{1f1ec}\u{1f1e7} y", "x \u{1f1f9}\u{1f1ec} y"),
        ("\u{261d}\u{1f3fd} x", "\u{261d}  x"),
    ] {
        let screen = shown(drawn);
        assert!(screen::shows_line(&screen, typed), "{}", typed.escape_unicode());
        assert!(screen::shows_lines(&screen, typed), "{}", typed.escape_unicode());
        assert!(!screen::rename_echo(&screen, typed), "a rename reads back exactly");
    }
    for (typed, other) in [
        ("\u{1f44d}\u{1f3fd} x", "\u{1f44e} x"),
        ("cafe\u{301} x", "cafe x"),
        ("1\u{fe0f}\u{20e3} x", "2\u{fe0f} x"),
        ("\u{1f1f9}\u{1f1f7} x", "\u{1f1ec} x"),
        ("\u{915}\u{94d}\u{200d}\u{937} x", "\u{915}\u{94d}\u{200d}\u{92f} x"),
        ("\u{1f44d}\u{1f3fd} x", "\u{1f44d}"),
    ] {
        let screen = shown(other);
        assert!(!screen::shows_line(&screen, typed) && !screen::shows_lines(&screen, typed), "{typed} is not {other}");
    }
    // A tab shows as a blank, also behind a symbol of one cell.
    let mut rows = mdshared_term::Screen::new(60, 5, 0);
    rows.feed(format!("{rule}\r\n❯\u{a0}\u{2713} one\r\n\r\n{rule}\x1b[3;1H  \u{2713} two").as_bytes());
    assert!(screen::shows_lines(&rows, "\u{2713}\tone\n\u{2713}\ttwo"));
    assert!(!screen::shows_lines(&rows, "\u{2713}\tone\n\u{2713}\tten"));
    // A message of which nothing is drawn is not an empty input.
    let empty = shown("");
    assert!(!screen::shows_line(&empty, "\u{200b}") && !screen::shows_lines(&empty, "\u{200b}"));
}

/// Claude Code 2.1.355 counts the pasted text itself, not what it draws of it: 798 letters and a
/// thumb with a skin tone (802 UTF-16 units) became a marker, with the plain thumb (800) they did
/// not. The accent and the tone are gone only from what the input shows.
#[test]
fn a_typed_part_is_judged_by_its_own_length_not_by_what_is_drawn_of_it() {
    let apart = screen::PASTES_APART;
    let card = "one\ntwo\nthree\nfour\nfive";
    let shows = |shown: &str, typed: &str| {
        let mut screen = mdshared_term::Screen::new(100, 20, 0);
        screen.feed(format!("❯ {shown}").as_bytes());
        screen::shows_lines(&screen, &format!("{typed}{apart}{card}{apart}"))
    };
    let markers = "[Pasted text #1][Pasted text #2 +4 lines]";
    let letters = "a".repeat(798);
    for whole in ["\u{1f44d}\u{1f3fd}", "\u{1f469}\u{200d}\u{1f4bb}", "e\u{301}e\u{301}"] {
        assert!(shows(markers, &format!("{letters}{whole}")), "{}", whole.escape_unicode());
    }
    assert!(!shows(markers, &format!("{letters}\u{1f44d}")), "800 units are shown as typed");
    // Typed text and a card beside it, drawn as Claude Code draws them.
    assert!(shows("cafe \u{1f44d} [Pasted text #1 +4 lines]", "cafe \u{1f44d}\u{1f3fd} "));
    assert!(!shows("cafe \u{1f44e} [Pasted text #1 +4 lines]", "cafe \u{1f44d}\u{1f3fd} "));
}

/// Which symbols get a blank of their own behind them, of all 207 emoji that are text by default,
/// typed into Claude Code 2.1.355: only the nine that can take a skin tone. Behind any other symbol
/// a blank is the user's.
#[test]
fn only_a_symbol_that_takes_a_skin_tone_gets_a_blank_of_its_own() {
    let shows = |shown: &str, typed: &str| {
        let mut screen = mdshared_term::Screen::new(60, 3, 0);
        screen.feed(format!("❯ {shown}").as_bytes());
        screen::shows_line(&screen, typed)
    };
    let nine = [
        '\u{261d}',
        '\u{26f9}',
        '\u{270c}',
        '\u{270d}',
        '\u{1f3cb}',
        '\u{1f3cc}',
        '\u{1f574}',
        '\u{1f575}',
        '\u{1f590}',
    ];
    for c in nine {
        assert!(shows(&format!("{c}  ok"), &format!("{c} ok")) && shows(&format!("{c} ok"), &format!("{c}ok")), "{c}");
    }
    for c in ['\u{2713}', '\u{2717}', '\u{2605}', '\u{2764}', '\u{26a0}', '\u{1f5f7}'] {
        assert!(shows(&format!("{c} ok"), &format!("{c} ok")) && shows(&format!("{c}ok"), &format!("{c}ok")), "{c}");
        assert!(!shows(&format!("{c}ok"), &format!("{c} ok")) && !shows(&format!("{c} ok"), &format!("{c}ok")), "{c}");
    }
}
