//! The main screens drawn by the window's own code at the scales a desktop uses (1, 1.25, 1.5
//! and 2), to check this platform's fonts: shaping, missing glyphs, fallback, and layout at a
//! fractional scale. No window opens and only the demo data is drawn, plus one terminal tab whose
//! program runs in a real pseudo-terminal. To draw them:
//!
//! ```text
//! CS_PLATFORM_SHOTS=<folder> cargo test -p claude-switch -- --ignored platform_screenshots
//! ```
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::readme_shots::{IDLE, Size, chat_window, settled_at, show, tab, window};
use crate::dialogs::{self, Dialog};

#[test]
#[ignore = "offscreen Open as account cards in both views"]
fn open_as_frames() {
    let dir = PathBuf::from(std::env::var_os("CS_OPEN_AS_SHOTS").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    let now = Instant::now() + Duration::from_secs(1);
    for (view, chat) in [("chat", true), ("terminal", false)] {
        let (mut st, id) = chat_window(true, &demo);
        let screen = IDLE.replace("2.1.332", "2.1.346").replace("~\\Desktop\\trail-planner",
            "~\\Desktop\\trail-planner\n\n  This session belongs to another account. Send a message to see your options.");
        let at = show(&mut st, id, &screen, now);
        tab(&mut st, id).pane.as_mut().unwrap().restore_chat_layout(chat);
        let mut approval = st.resume_approval("original", "work", None);
        approval.login = claude_switch_core::accounts::LiveUuid::Known(Some("work-id".into()));
        approval.transcript_owner = Some("main-id".into());
        let copy = crate::actions::AccountCopy::new(&approval, claude_switch_core::App::Cli, chat, None).unwrap();
        st.account_copy_card(copy, Some("main".into()), None);
        for scale in [1.0, 1.5] {
            let frame = settled_at(&mut st, at, Size { w: 1100.0, h: 700.0, scale });
            frame.write_png(&dir.join(format!("open-as-{view}-{}.png", (scale * 100.0) as u32))).unwrap();
        }
        if chat {
            st.dialog = None;
            st.report_delete(
                at,
                "Fix the flaky cache test",
                crate::delete::Deleted::Kept(crate::account_copy::FILES_UNVERIFIED.into()),
                Some("The copy has the session’s name and pin."),
            );
            for scale in [1.0, 1.5] {
                let frame = settled_at(&mut st, at, Size { w: 1100.0, h: 700.0, scale });
                frame.write_png(&dir.join(format!("open-as-kept-{}.png", (scale * 100.0) as u32))).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "offscreen account copy note and out-of-usage handover; run by hand"]
fn account_note_frames() {
    let dir = PathBuf::from(std::env::var_os("CS_ACCOUNT_SHOTS").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        let now = Instant::now() + Duration::from_secs(1);
        let (mut st, id) = chat_window(dark, &demo);
        let at = show(&mut st, id, IDLE, now);
        let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
        let approval = st.chosen_approval("copy", "work");
        tab(&mut st, id).account = Some("work".into());
        tab(&mut st, id).resume_approval = Some(approval);
        st.offer_copy_undo(at, id, &session, claude_switch_core::App::Cli, None);
        for w in [1100.0, 700.0] {
            let frame = settled_at(&mut st, at, Size { w, h: 700.0, scale: 1.0 });
            frame.write_png(&dir.join(format!("copy-note-{theme}-{w}.png"))).unwrap();
            assert!(st.hits.iter().any(|(_, t)| *t == crate::state::Target::UndoCopy(id)), "the note was drawn");
        }
        st.copy_undos.clear();
        let t = tab(&mut st, id);
        (t.account, t.resume_approval) = (Some("main".into()), None);
        (t.session, t.resume_id) = (Some(session.clone()), Some(session.clone()));
        let clock = claude_switch_core::usage::now_ms();
        for (slug, used) in [("main", 100.0), ("work", 30.0)] {
            let reset = Some((clock / 1000) as i64 + 7200);
            let limits = vec![claude_switch_core::usage::Limit::legacy("seven_day", used, reset)];
            let reading =
                claude_switch_core::usage::Reading { read_at: clock, limits, breakdown: Vec::new(), extra: false };
            st.usage.set_reading(slug, Some(reading));
        }
        st.config.compact.auto = claude_switch_core::compact::AutoHandover::Automatic;
        st.auto_handover_due(id, &session, 96, true);
        assert!(matches!(st.dialog, Some(Dialog::Compact(_))));
        let frame = settled_at(&mut st, at, Size { w: 1100.0, h: 800.0, scale: 1.0 });
        frame.write_png(&dir.join(format!("out-of-usage-{theme}.png"))).unwrap();
    }
}

/// Text a terminal has to draw right: accented, Turkish, CJK, emoji, box drawing, a combining
/// mark, and the SGR styles Claude Code uses.
#[cfg(unix)]
const SAMPLE: &str = r#"printf '\033[1mBold\033[0m \033[3mitalic\033[0m \033[4munder\033[0m \033[2mdim\033[0m \033[7mreverse\033[0m\n'
printf 'Türkçe: ğüşıöç İĞÜŞÖÇ  Deutsch: Größe straße  Français: déjà vu, e\314\201\n'
printf 'CJK: 漢字かなカナ 한국어  Emoji: 🚀 ✅ ❯ ⏺ ⎿ ✻ ★ ✓ ✗  Arrows: ← ↑ → ↓ ↵\n'
printf '╭──────────────╮\n│ box drawing  │\n╰──────────────╯  ▁▂▃▄▅▆▇█ ░▒▓\n'
for c in 31 32 33 34 35 36; do printf "\033[${c}m■ \033[0m"; done
printf '\033[38;5;208m256-colour\033[0m \033[38;2;120;160;255mtruecolour\033[0m\n'
printf 'TERM=%s  COLUMNS=%s  LINES=%s\n' "$TERM" "$(tput cols 2>/dev/null)" "$(tput lines 2>/dev/null)"
"#;

/// Starts `bash -c SAMPLE` in a real pseudo-terminal of `cols` by `rows` and waits for its end.
#[cfg(unix)]
fn sample_term(cols: u16, rows: u16) -> crate::term::Term {
    let command = mdshared_pty::Command::new("bash").arg("--noprofile").arg("--norc").arg("-c").arg(SAMPLE);
    let mut term = crate::term::Term::spawn(&command, (cols, rows), || {}).expect("bash starts in a pseudo-terminal");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !term.pump().ended {
        assert!(Instant::now() < deadline, "the sample ended");
        std::thread::sleep(Duration::from_millis(10));
    }
    term
}

#[test]
#[ignore = "writes screenshots at several scales; run by hand"]
fn platform_screenshots() {
    let scratch = crate::testing::Scratch::created("cs-platform-shots");
    let dir = std::env::var_os("CS_PLATFORM_SHOTS").map(PathBuf::from).unwrap_or_else(|| scratch.to_path_buf());
    std::fs::create_dir_all(&dir).unwrap();
    let now = Instant::now() + Duration::from_secs(1);
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let size = Size { w: 1280.0, h: 800.0, scale };
        let save = |name: &str, st: &mut crate::state::AppState, at: Instant| {
            let bmp = settled_at(st, at, size);
            bmp.write_png(&dir.join(format!("{name}-{}.png", (scale * 100.0) as u32))).unwrap();
        };

        let mut st = window(true);
        save("sessions-dark", &mut st, now);
        let mut st = window(false);
        save("sessions-light", &mut st, now);

        let (mut st, id) = chat_window(true, &demo);
        let later = show(&mut st, id, IDLE, now);
        tab(&mut st, id).pane.as_mut().unwrap().chat.editor.set("Türkçe ğış, 漢字, 🚀 in the composer".into());
        save("chat", &mut st, later);

        #[cfg(unix)]
        {
            use super::readme_shots::{claude_tab, frame_at};
            let mut st = window(true);
            let id = claude_tab(&mut st, "bash");
            frame_at(&mut st, &mut mdshared_ui::anim::Animator::new(), now, size);
            let (cols, rows) = (tab(&mut st, id).term.screen.cols(), tab(&mut st, id).term.screen.rows());
            tab(&mut st, id).term = sample_term(cols as u16, rows as u16);
            save("terminal", &mut st, now);
        }

        let mut st = window(true);
        st.open_welcome();
        save("welcome-1", &mut st, now);
        let Some(Dialog::Welcome(mut w)) = st.dialog.take() else { panic!("no welcome") };
        assert!(w.click(&mut st, now, dialogs::OK), "Next shows step 2");
        st.dialog = Some(Dialog::Welcome(w));
        save("welcome-2", &mut st, now);

        let mut st = window(true);
        st.ask_new_session();
        save("new-session", &mut st, now);
    }
}
