use super::*;
use mdshared_text::Bitmap;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::theme;

#[test]
fn refresh_and_usage_values_fit_inside_the_visible_accounts_body() {
    for width in [280.0, 640.0, 1000.0] {
        let card = dialog_card(640.0, 400.0, width, 600.0);
        let body = Rect::new(card.x + 1.0, card.y + 54.0, card.w - 2.0, 200.0);
        let (usage, refresh) = account_usage_layout(body, body.y + 15.0, 100.0);
        assert!(usage.x >= body.x);
        assert!(refresh.x >= usage.x && refresh.right() <= usage.right());
        assert!(body.right() - usage.right() >= DIALOG_PAD + 7.0);
        assert!(refresh.y >= body.y && refresh.bottom() <= body.bottom());
        assert_eq!(refresh.w, 86.0);
    }
}

#[test]
fn both_accounts_get_a_complete_refresh_target_when_scrolled_into_view_at_minimum_size() {
    let config = crate::demo::config();
    assert_eq!(config.accounts.len(), 2);
    let reading = claude_switch_core::usage::Reading {
        read_at: 0,
        limits: vec![claude_switch_core::usage::Limit::legacy("seven_day", 43.0, None)],
        breakdown: vec![
            claude_switch_core::usage::Breakdown { label: "Claude Code".into(), percent: Some(27.0) },
            claude_switch_core::usage::Breakdown { label: "Chats".into(), percent: None },
        ],
        extra: false,
    };
    let usages: Vec<_> = (0..2)
        .map(|i| AccountUsage {
            plan: None,
            reading: (i == 0).then_some(&reading),
            attempt: None,
            signed_in: Some(i == 0),
            running: 0,
            refresh: true,
        })
        .collect();
    let (w, h) = (760.0, 480.0);
    let mut gfx = Gfx::new();
    for scale in [1.0, 1.25, 1.5] {
        let mut bitmap = Bitmap::new((w * scale) as u32, (h * scale) as u32);
        let mut painter = Painter::new(&mut bitmap, &mut gfx, scale);
        for (account, mut scroll) in [(0, 0.0), (1, f32::MAX)] {
            let mut hits = Vec::new();
            let mut draw = Draw {
                hits: &mut hits,
                hover: None,
                pressed: None,
                pal: theme::DARK,
                radius: 9.0,
                shadow: 0.0,
                scout_phase: None,
                scout_rects: Vec::new(),
            };
            draw_accounts((&config, &Default::default(), &usages), &mut draw, &mut painter, w, h, &mut scroll, &[]);
            let id = ACCOUNT + account * 10 + ACT_REFRESH_USAGE;
            let (button, _) = hits.iter().find(|(_, target)| *target == Target::Dialog(id)).unwrap();
            let card = dialog_card(640.0, h, w, h);
            assert!(button.right() <= card.right() - DIALOG_PAD);
            assert!(button.y >= card.y + 54.0 && button.bottom() <= card.bottom() - DIALOG_FOOTER);
            assert_eq!((button.w, button.h), (86.0, 28.0));
        }
    }
}

#[test]
fn an_account_is_made_master_or_keeps_its_own_claude_code_settings() {
    let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    let now = std::time::Instant::now();
    assert_eq!(settings_master(&st.config), "main");
    account_action(&mut st, now, 1, ACT_SHARE);
    assert_eq!(st.config.settings_share.off, ["work"]);
    assert!(!st.config.settings_share.shares("work"));
    account_action(&mut st, now, 1, ACT_SHARE);
    assert!(st.config.settings_share.off.is_empty());
    account_action(&mut st, now, 1, ACT_SHARE);
    // Made master, it shares again.
    account_action(&mut st, now, 1, ACT_MASTER);
    assert_eq!(settings_master(&st.config), "work");
    assert!(st.config.settings_share.off.is_empty() && st.config.settings_share.shares("main"));
    // A master that is no longer an account falls back to the first.
    st.config.settings_share.master = "gone".into();
    assert_eq!(settings_master(&st.config), "main");
}

#[test]
fn adding_an_account_asks_before_sharing_and_keep_separate_keeps_it_apart() {
    let now = Instant::now();
    for (button, separate) in [(OK, false), (KEEP_SEPARATE, true)] {
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        let before = st.config.accounts.len();
        st.dialog = Some(name_dialog("Add an account", "Own", NameFor::Add));
        click(&mut st, now, OK, 0.0);
        match &st.dialog {
            Some(Dialog::Confirm { text, ok, then: Pending::AddAccount { name }, .. }) => {
                assert_eq!((name.as_str(), ok.as_str()), ("Own", "Share"));
                assert!(
                    text.contains("projects") && text.contains("settings-backups") && text.contains("Keep separate")
                );
            }
            _ => panic!("expected the question before anything is added"),
        }
        assert_eq!(st.config.accounts.len(), before, "nothing is added before the answer");
        click(&mut st, now, button, 0.0);
        let added = st.config.accounts.last().unwrap().slug.clone();
        assert_eq!(st.config.accounts.len(), before + 1);
        assert_eq!(st.config.settings_share.is_separate(&added), separate);
        assert_eq!(st.config.settings_share.shares(&added), !separate);
        // Changeable later in Accounts.
        let k = st.config.accounts.len() - 1;
        account_action(&mut st, now, k, ACT_SEPARATE);
        if separate {
            // Sharing again asks first, with the same question.
            assert!(matches!(&st.dialog, Some(Dialog::Confirm { then: Pending::ShareAgain { .. }, .. })));
            assert!(st.config.settings_share.is_separate(&added), "nothing before the answer");
            click(&mut st, now, OK, 0.0);
        }
        assert_eq!(st.config.settings_share.is_separate(&added), !separate);
    }
}

#[test]
fn abouts_three_buttons_fit_with_the_longest_update_label() {
    let mut gfx = Gfx::new();
    let mut bitmap = Bitmap::new(800, 600);
    let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
    let card = dialog_card(ABOUT_W, ABOUT_H, 800.0, 600.0);
    let footer = Rect::new(card.x, card.bottom() - DIALOG_FOOTER, card.w, DIALOG_FOOTER);
    for label in ["Check for updates", "Checking…", "Preparing update…", "Restart to update"] {
        let buttons = [("Close", true, CANCEL), (label, false, APP_UPDATE), ("Welcome…", false, WELCOME)];
        let layout = footer_layout(&mut p, footer, &buttons, &[]);
        for (&(text, _, _), &(x, w)) in buttons.iter().zip(&layout.right) {
            assert!(w >= dialog_button_w(&mut p, text), "{text} is narrowed");
            assert!(x >= card.x + DIALOG_PAD - 0.5, "{text} leaves the card");
        }
    }
}

#[test]
fn cancelling_the_share_question_adds_nothing_and_enter_does_not_answer_it() {
    let now = Instant::now();
    let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    let before = st.config.accounts.len();
    st.dialog = Some(name_dialog("Add an account", "Own", NameFor::Add));
    click(&mut st, now, OK, 0.0);
    key(&mut st, now, &KeyName::Enter, Mods::default(), None);
    assert!(matches!(st.dialog, Some(Dialog::Confirm { then: Pending::AddAccount { .. }, .. })), "Enter is no answer");
    assert_eq!(st.config.accounts.len(), before);
    key(&mut st, now, &KeyName::Char('x'), Mods::default(), Some("x"));
    assert!(matches!(st.dialog, Some(Dialog::Confirm { then: Pending::AddAccount { .. }, .. })), "no answer");
    click(&mut st, now, CANCEL, 0.0);
    assert_eq!(st.config.accounts.len(), before, "nothing added");
    assert!(matches!(st.dialog, Some(Dialog::Accounts { .. })));
    // A blank name is refused before the question, keeping the dialog.
    st.dialog = Some(name_dialog("Add an account", "  ", NameFor::Add));
    click(&mut st, now, OK, 0.0);
    assert!(matches!(&st.dialog, Some(Dialog::Name { error: Some(_), .. })));
}

#[test]
fn a_separate_account_names_what_is_still_linked_from_before() {
    let states = [
        ShareState { name: "projects", state: LinkState::Linked },
        ShareState { name: "skills", state: LinkState::Missing },
    ];
    let text = separate_text(&states);
    assert!(text.contains("Still linked from before: projects") && !text.contains("nothing is linked"));
    assert!(separate_text(&[]).contains("nothing is linked"));
    assert!(text.contains("update setting still applies"));
}

#[test]
fn the_share_questions_draw_no_primary_button() {
    for then in [Pending::AddAccount { name: "x".into() }, Pending::ShareAgain { slug: "x".into() }] {
        let buttons = confirm_buttons("Share", &then);
        assert!(buttons.len() >= 2 && buttons.iter().all(|b| !b.1), "{buttons:?}");
    }
    // Other questions keep theirs.
    assert!(confirm_buttons("Remove", &Pending::Remove { slug: "x".into() }).iter().any(|b| b.1));
    let text = share_question("Main");
    assert!(text.lines().count() >= 8 && text.lines().all(|l| l.len() < 90), "short lines: {text}");
}

#[test]
fn the_share_buttons_end_where_refresh_and_the_rows_end() {
    let config = crate::demo::config();
    let usages: Vec<_> = (0..2)
        .map(|_| AccountUsage {
            plan: None,
            reading: None,
            attempt: None,
            signed_in: Some(true),
            running: 0,
            refresh: true,
        })
        .collect();
    let (w, h) = (1280.0, 900.0);
    let mut gfx = Gfx::new();
    let mut bitmap = Bitmap::new(w as u32, h as u32);
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
    let mut hits = Vec::new();
    let mut draw = Draw {
        hits: &mut hits,
        hover: None,
        pressed: None,
        pal: theme::DARK,
        radius: 9.0,
        shadow: 0.0,
        scout_phase: None,
        scout_rects: Vec::new(),
    };
    let mut scroll = 0.0;
    draw_accounts((&config, &Default::default(), &usages), &mut draw, &mut painter, w, h, &mut scroll, &[]);
    let edge = |act: u32| {
        let id = ACCOUNT + 10 + act;
        hits.iter().find(|(_, t)| *t == Target::Dialog(id)).map(|(r, _)| r.right()).unwrap_or_else(|| panic!("{act}"))
    };
    let refresh = edge(ACT_REFRESH_USAGE);
    assert_eq!(edge(ACT_SEPARATE), refresh, "Keep separate");
    assert!(edge(ACT_MASTER) < refresh, "Make master sits left of the pair");
    assert_eq!(edge(ACT_SHARE), refresh, "Keep own");
}

#[test]
fn a_session_id_too_long_for_its_column_keeps_one_line() {
    let mut gfx = Gfx::new();
    let mut bitmap = Bitmap::new(300, 100);
    let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
    let id = "5cb9b0f3-4a2e-4c8d-9d7e-123456783323";
    let full = p.measure(Face::Ui, mdshared_ui::propgrid::TEXT, id);
    assert_eq!(crate::details::elide_middle(&mut p, id, full + 1.0), id);
    for room in [full - 10.0, 150.0, 120.0] {
        let shown = crate::details::elide_middle(&mut p, id, room);
        assert!(p.measure(Face::Ui, mdshared_ui::propgrid::TEXT, &shown) <= room, "{shown}");
        assert!(shown.contains('\u{2026}') && shown.starts_with("5cb") && shown.ends_with("3323"), "{shown}");
    }
}

#[test]
fn the_share_question_answers_s_and_k_from_the_keyboard() {
    let now = Instant::now();
    for (c, separate) in [('s', false), ('K', true)] {
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        let before = st.config.accounts.len();
        st.dialog = Some(name_dialog("Add an account", "Own", NameFor::Add));
        click(&mut st, now, OK, 0.0);
        key(&mut st, now, &KeyName::Char(c), Mods::default(), Some(&c.to_string()));
        assert_eq!(st.config.accounts.len(), before + 1, "{c}");
        let slug = st.config.accounts.last().unwrap().slug.clone();
        assert_eq!(st.config.settings_share.is_separate(&slug), separate, "{c}");
    }
}

#[test]
fn duplicate_logins_appear_in_the_account_dropdown_and_accounts_dialog() {
    let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    let shared = claude_switch_core::AccountStatus {
        cli_logged_in: true,
        account_uuid: Some("u-dup".into()),
        email: Some("shared@example.com".into()),
        ..Default::default()
    };
    st.statuses.insert("main".into(), shared.clone());
    st.statuses.insert("work".into(), shared);
    st.rebuild_accounts();

    let dups = st.duplicate_logins();
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0].summary(), "Main and Work are signed in to the same login (shared@example.com).");
    assert_eq!(st.duplicate_login_sign_in_slug().as_deref(), Some("main"));

    // Both accounts' Sign in to CLI buttons still fit inside the Accounts dialog with the warning line.
    let (w, h) = (760.0, 520.0);
    let mut gfx = Gfx::new();
    let mut bitmap = Bitmap::new(w as u32, h as u32);
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
    let mut hits = Vec::new();
    let mut scroll = 0.0;
    let mut draw = Draw {
        hits: &mut hits,
        hover: None,
        pressed: None,
        pal: theme::DARK,
        radius: 9.0,
        shadow: 0.0,
        scout_phase: None,
        scout_rects: Vec::new(),
    };
    draw_accounts((&st.config, &st.statuses, &[]), &mut draw, &mut painter, w, h, &mut scroll, &[]);
    for row in 0..2u32 {
        let id = ACCOUNT + row * 10 + ACT_LOGIN;
        assert!(hits.iter().any(|(_, t)| *t == Target::Dialog(id)), "Sign in button in row {row}");
    }
}

#[test]
fn an_accounts_own_instructions_are_a_warning_and_its_other_files_are_not() {
    for own in [&["CLAUDE.md"][..], &["skills", "rules"]] {
        assert!(super::conflict_text(own).contains("miss the first account's instructions"), "{own:?}");
    }
    assert_eq!(super::conflict_text(&["skills", "agents"]), "skills, agents is this account's own and is left alone.");
}
