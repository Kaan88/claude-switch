//! Pictures of Chat's states for a look by eye, drawn by the window's own code from the demo data
//! as the README's pictures are (`readme_shots.rs`): a wide window and the narrowest one, dark and
//! light. To draw them:
//!
//! ```text
//! CS_CHAT_SHOTS=target-shots cargo test -p claude-switch -- --ignored chat_shots
//! ```
//!
//! `CS_CHAT_ONLY=question,empty` draws only those states.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{ItemKind, ToolCard, ToolState};
use mdshared_text::Bitmap;

use super::readme_shots::{self as shots, Size};
use crate::demo::Transcript;
use crate::state::AppState;

const WIDE: Size = Size { w: 1280.0, h: 980.0, scale: 1.5 };
/// A narrow reading-column stress case, below the native window minimum.
const NARROW: Size = Size { w: 500.0, h: 720.0, scale: 1.0 };

pub(super) const WORKING: &str = "cursor 33 2
@size 100 40




















● I’ll run the eviction benchmark on this version, then on the one before it.

● Bash(cargo bench -p tiles --bench eviction)
  ⎿  Running… (12s)
     (ctrl+b to run in background)

✻ Shimmying… (12s · ↓ 1.2k tokens)

────────────────────────────────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────────────────────────────────
  ⏵⏵ accept edits on (shift+tab to cycle) · esc to interrupt
";

pub(super) const WORKING_LINE: &str = "✻ Shimmying… (12s · ↓ 1.2k tokens)";

/// A command of six lines, as the permission card's well shows it.
pub(super) const LONG_COMMAND: &str = "cargo bench -p tiles --bench eviction -- --save-baseline after
git stash
cargo bench -p tiles --bench eviction -- --save-baseline before
git stash pop
critcmp before after
echo compared";

/// The permission prompt for [`LONG_COMMAND`], as Claude Code draws it.
pub(super) fn long_permission() -> String {
    let rows: String = LONG_COMMAND.lines().map(|line| format!(" {line}\n")).collect();
    shots::PERMISSION
        .replace(
            "● Bash(cargo bench -p tiles --bench eviction)",
            "● Bash(cargo bench -p tiles --bench eviction -- --save-baseline…)",
        )
        .replace(" cargo bench -p tiles --bench eviction\n", &rows)
}

/// A theme of the user's own (Settings › Appearance), as `termtheme::named` builds it.
fn user_theme(dark: bool) -> mdshared_ui::theme::Palette {
    use claude_switch_core::config::{
        AppearancePrefs,
        theme::{Colour, NamedTheme},
    };
    let (page, text, muted, accent) = if dark {
        ([0x1e, 0x1a, 0x2e], [0xee, 0xe6, 0xff], [0x9a, 0x90, 0xb8], [0xff, 0x6a, 0xc1])
    } else {
        ([0xf6, 0xef, 0xe0], [0x2a, 0x22, 0x18], [0x6e, 0x60, 0x4c], [0x2e, 0x8b, 0x57])
    };
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] {
        std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8)
    };
    let shade = |t: f32| Colour(mix(page, text, t));
    let theme = NamedTheme {
        name: "Mine".into(),
        base: if dark { "dark" } else { "light" }.into(),
        page: Colour(page),
        bar: shade(0.04),
        title: shade(0.07),
        pane: shade(0.03),
        field: shade(0.01),
        popup: shade(0.05),
        text: Colour(text),
        muted: Colour(muted),
        accent: Colour(accent),
        selection: Colour(mix(page, accent, 0.4)),
        terminal_background: Colour(page),
        terminal_foreground: Colour(text),
        terminal_selection: Colour(mix(page, accent, 0.4)),
        ansi: std::array::from_fn(|i| Colour([i as u8 * 9, 40, 80])),
    };
    let prefs = AppearancePrefs { accent_source: "theme".into(), ..Default::default() };
    crate::termtheme::named::palette(&theme, &prefs, None)
}

/// The wide and narrow windows at the other common scale.
const WIDE_100: Size = Size { w: 1280.0, h: 980.0, scale: 1.0 };
const NARROW_150: Size = Size { w: 760.0, h: 720.0, scale: 1.5 };

/// The question of the "preview" pictures, as the transcript's call has it: three layouts for the
/// tile cache, two with a preview (a mock-up drawn with box lines, a tree), one without.
fn layout_question() -> serde_json::Value {
    let row = |s: &str| format!("│ {s:<36}│");
    let flat = [
        format!("┌─ cache {}┐", "─".repeat(29)),
        row("z12_x2154_y1430.png    18 KB  map"),
        row("z12_x2155_y1430.png    21 KB  map"),
        row("z13_x4308_y2860.png   212 KB  dem"),
        row("index.json             3 KB"),
        format!("└{}┘", "─".repeat(37)),
        "One folder, one size limit for both kinds.".to_owned(),
    ]
    .join("\n");
    let nested = [
        "cache/",
        "├── map/",
        "│   ├── 12/2154/1430.png",
        "│   └── 12/2155/1430.png",
        "├── dem/",
        "│   └── 13/4308/2860.png",
        "└── index.json",
        "",
        "fn path(kind: Kind, z: u8, x: u32, y: u32) -> PathBuf {",
        "    root.join(kind.dir()).join(format!(\"{z}/{x}/{y}.png\"))",
        "}",
    ]
    .join("\n");
    serde_json::json!({"questions": [{
        "header": "Layout",
        "question": "Which folder layout should the tile cache use?",
        "multiSelect": false,
        "options": [
            {"label": "Flat folder", "description": "Every tile in one folder, named by kind and place.", "preview": flat},
            {"label": "Nested by kind and zoom", "description": "A folder per kind, then per zoom level.", "preview": nested},
            {"label": "One packed file", "description": "All tiles in one file with an index."}
        ]
    }]})
}

/// A window only just tall enough for Chat.
const TINY: Size = Size { w: 500.0, h: 400.0, scale: 1.0 };
const TINY_WIDE: Size = Size { w: 1280.0, h: 420.0, scale: 1.25 };
/// Scales other than 100 % and 150 %.
const WIDE_125: Size = Size { w: 1280.0, h: 900.0, scale: 1.25 };
const NARROW_200: Size = Size { w: 760.0, h: 720.0, scale: 2.0 };

/// A window too short for a tall card (the room a 1080p screen at 150 % leaves, or the drawer).
const SHORT_WIDE: Size = Size { w: 1280.0, h: 560.0, scale: 1.5 };
const SHORT_NARROW: Size = Size { w: 500.0, h: 520.0, scale: 1.0 };

fn pane(st: &mut AppState, id: u64) -> &mut crate::view::Pane {
    shots::tab(st, id).pane.as_mut().unwrap()
}

const BENCH: (&str, &str, &str) = (
    "Measure eviction before and after the change.",
    "I’ll run the eviction benchmark on this version, then on the one before it.",
    "cargo bench -p tiles --bench eviction",
);

/// A made-up terminal screen `cols` wide: the benchmark's command waits at a question of its
/// own, in colour, over Claude Code's input box.
fn waiting_screen(cols: usize) -> String {
    let rule = format!("\x1b[38;5;244m{}\x1b[0m", "─".repeat(cols));
    [
        "\x1b[2m  ⎿  Read tiles/src/cache.rs (212 lines)\x1b[0m".to_owned(),
        String::new(),
        "\x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m(cargo bench -p tiles --bench eviction)".to_owned(),
        "  ⎿  \x1b[33mwarning\x1b[0m: the baseline \x1b[1mmain\x1b[0m is 3 days old".to_owned(),
        "     Overwrite the saved baseline? \x1b[36m[y/N]\x1b[0m ".to_owned(),
        String::new(),
        rule.clone(),
        "\x1b[1m❯\x1b[0m ".to_owned(),
        rule,
        "  \x1b[2m? for shortcuts\x1b[0m".to_owned(),
    ]
    .join("\r\n")
}

/// One frame of the window in `state`.
fn shot(state: &str, dark: bool, size: Size) -> Bitmap {
    let now = Instant::now() + Duration::from_secs(1);
    let (demo, mut st, later) = match state {
        "conversation" | "steps" | "long-diff" | "scrolled" | "pointing" | "jump-lines" | "jump-lines-hover"
        | "pasted" => {
            // Scrolled back needs a conversation longer than the window: a second, short turn.
            let more = matches!(state, "scrolled" | "jump-lines" | "jump-lines-hover").then_some((
                "Does the counter survive a restart?",
                "No. It starts at zero with the process, and that is fine: after a restart every tile is \
                 equally old, and the first reads set the order again. To keep the order, the counter and \
                 each tile's last use could be written to the cache index on shutdown. That costs one small \
                 write, and a crash would lose only the order, never a tile. I would leave it as it is \
                 unless evictions right after startup show up in practice.",
                "",
            ));
            let demo = Transcript::new_showcase(more).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            if state == "conversation" {
                pane(&mut st, id).chat.editor.set("Now add elevation tiles to the same cache".into());
            }
            if state == "pasted" {
                // A long paste in the box stands where it was pasted, as a card.
                let chat = &mut pane(&mut st, id).chat;
                chat.editor.set("And this one, from the second run:".into());
                let log = (1..=12).map(|n| format!("2026-12-13 09:20:{n:02} WARN tiles: evicted z13 tile {n}"));
                chat.editor.move_to("And this one, from the second run:".len(), false);
                chat.paste_card(log.collect::<Vec<_>>().join("\n"));
                chat.chips.push(super::Chip::Path("notes.md".into()));
            }
            if state == "pasted" {
                // The first message as typed with a long paste: a card above the typed words,
                // where Switch recorded the paste.
                let log = (1..=40)
                    .map(|n| format!("2026-12-13 09:14:{n:02} WARN tiles: evicted z12 tile {n}"))
                    .collect::<Vec<_>>();
                let log = log.join("\n");
                let typed = "Why does the cache evict this often? The log:";
                let at = typed.len() + 2;
                let found = {
                    let pane = pane(&mut st, id);
                    let session = pane.model.session_id().map(str::to_owned);
                    let first = pane
                        .model
                        .items
                        .iter()
                        .find(|(_, item)| matches!(item.kind, ItemKind::Prompt { .. }))
                        .map(|(id, _)| *id);
                    if let Some(item) = first.and_then(|id| pane.model.items.get_mut(&id)) {
                        let text = format!("{typed}\n\n{log}\n");
                        item.kind = ItemKind::Prompt {
                            text,
                            uuid: None,
                            pastes: std::iter::once(at..at + log.len()).collect(),
                            pictures: Vec::new(),
                            synthetic: false,
                            queued: false,
                        };
                    }
                    (session, first)
                };
                if let (Some(session), Some(id)) = found {
                    let mut records = st.sent_pastes.lock().unwrap();
                    records.record(&session, id.offset, std::slice::from_ref(&(at..at + log.len())), 0);
                }
            }
            if state == "steps" || state == "long-diff" {
                // The run of calls with its failed call, and the edit, opened as a click would.
                let pane = pane(&mut st, id);
                if state == "long-diff" {
                    // Lines wider than the column: a table row, a URL without a break.
                    for item in pane.model.items.values_mut() {
                        if let ItemKind::Tool { card: Some(ToolCard::Edit { lines, patch, .. }), .. } = &mut item.kind {
                            *patch = None;
                            *lines = vec![
                                "− | Old row | a long cell that does not fit | another long cell that does not fit | end |".into(),
                                "+ | New row | a long cell that does not fit | another long cell that does not fit | end |".into(),
                                "+ see https://example.test/a/very/long/path/without/any/break/that/goes/on/and/on/and/on/forever?x=1".into(),
                            ];
                        }
                    }
                }
                let ids: Vec<_> = pane
                    .model
                    .items
                    .iter()
                    .filter(|(_, item)| {
                        matches!(&item.kind, ItemKind::Tool { state: ToolState::Failed, .. })
                            || matches!(&item.kind, ItemKind::Tool { card: Some(ToolCard::Edit { .. }), .. })
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in ids.into_iter().rev() {
                    pane.ui.jump_to_tool(&pane.model, id);
                }
            }
            if state == "pointing" {
                // The pointer over your message: its buttons show under it.
                let mut anim = mdshared_ui::anim::Animator::new();
                shots::frame_at(&mut st, &mut anim, later, size);
                // Scrolled to the top, where the message is.
                let area = pane(&mut st, id).chat.layout.conversation;
                pane(&mut st, id).ui.wheel(area.cx(), area.cy(), 5000.0);
                shots::frame_at(&mut st, &mut anim, later, size);
                let (x, y) = pane(&mut st, id).ui.prompt_point().expect("a prompt on screen");
                st.mouse = (x, y);
                pane(&mut st, id).ui.moved(x, y);
            }
            if state == "pasted" {
                let mut anim = mdshared_ui::anim::Animator::new();
                shots::frame_at(&mut st, &mut anim, later, size);
                let area = pane(&mut st, id).chat.layout.conversation;
                pane(&mut st, id).ui.wheel(area.cx(), area.cy(), 5000.0);
            }
            if state == "scrolled" {
                let mut anim = mdshared_ui::anim::Animator::new();
                shots::frame_at(&mut st, &mut anim, later, size);
                let area = pane(&mut st, id).chat.layout.conversation;
                pane(&mut st, id).ui.wheel(area.cx(), area.cy(), 190.0);
            }
            if state.starts_with("jump-lines") {
                // The marks at the right edge, one for each message sent; scrolled to the first.
                let mut anim = mdshared_ui::anim::Animator::new();
                shots::frame_at(&mut st, &mut anim, later, size);
                let area = pane(&mut st, id).chat.layout.conversation;
                pane(&mut st, id).ui.wheel(area.cx(), area.cy(), 5000.0);
                shots::frame_at(&mut st, &mut anim, later, size);
                if state == "jump-lines-hover" {
                    let marks = pane(&mut st, id).ui.jump_mark_points();
                    let (x, y) = *marks.last().expect("a mark for each message");
                    st.mouse = (x, y);
                    pane(&mut st, id).ui.moved(x, y);
                }
            }
            (demo, st, later)
        }
        "question" => {
            let demo = Transcript::new_showcase(Some((
                "Now add elevation tiles to the same cache.",
                "Elevation tiles are about ten times larger than map tiles, so where they live matters. \
                 One choice first.",
                "",
            )))
            .unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let later = shots::show(&mut st, id, shots::QUESTION, now);
            (demo, st, later)
        }
        "long-final-reply" => {
            let demo = Transcript::new_long_reply().unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            let mut anim = mdshared_ui::anim::Animator::new();
            shots::frame_at(&mut st, &mut anim, later, size);
            let area = pane(&mut st, id).chat.layout.conversation;
            pane(&mut st, id).ui.wheel(area.cx(), area.cy(), 200.0);
            shots::frame_at(&mut st, &mut anim, later, size);
            pane(&mut st, id).ui.wheel(area.cx(), area.cy(), -10_000.0);
            (demo, st, later)
        }
        "preview" | "preview-hover" => {
            // A question whose options have previews, from the transcript's pending call: the
            // first option's preview, or (hover) the one under the pointer.
            let demo = Transcript::new_asking(
                "Now add elevation tiles to the same cache.",
                "Elevation tiles are about ten times larger than map tiles, so where they live matters.",
                layout_question(),
            )
            .unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let later = shots::show(&mut st, id, crate::view::chat::question::screens::recorded::PREVIEW_ASKED, now);
            if state == "preview-hover" {
                let mut anim = mdshared_ui::anim::Animator::new();
                shots::frame_at(&mut st, &mut anim, later, size);
                let target = crate::state::Target::Chat(super::Control::Question(super::question::Hit::Option(1)));
                let (r, _) = *st.hits.iter().find(|(_, t)| *t == target).expect("the second option");
                st.mouse = (r.cx(), r.cy());
                st.hover = Some(target);
            }
            (demo, st, later)
        }
        "form-tabs" | "form-submit" => {
            // A form of three questions from the transcript's pending call: its tabs, the
            // multi-select page with two boxes ticked and a typed answer, or the Submit step.
            let mut input = layout_question();
            let extras = serde_json::json!({
                "header": "Extras", "question": "Which extras should the cache keep beside each tile?",
                "multiSelect": true,
                "options": [
                    {"label": "Logs", "description": "Who fetched it and when."},
                    {"label": "Metrics", "description": "Hits and misses per zoom level."},
                    {"label": "Traces", "description": "The full request, for debugging."}
                ]
            });
            let name = serde_json::json!({
                "header": "Names", "question": "How should tile files be named?", "multiSelect": false,
                "options": [{"label": "Short", "description": "z/x/y.png"}, {"label": "Long", "description": "kind_z_x_y.png"}]
            });
            input["questions"].as_array_mut().unwrap().extend([extras, name]);
            let demo = Transcript::new_asking(
                "Now add elevation tiles to the same cache.",
                "A few choices before I start.",
                input,
            )
            .unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let later = shots::show(&mut st, id, shots::IDLE, now);
            use super::question::{Hit, press};
            let tab = shots::tab(&mut st, id);
            press(tab, later, Hit::FormOption(0, 1));
            press(tab, later, Hit::FormOption(1, 0));
            press(tab, later, Hit::FormOption(1, 2));
            tab.pane.as_mut().unwrap().chat.question.form.fields[1].set_text("alerts");
            if state == "form-submit" {
                press(tab, later, Hit::FormOption(2, 0));
            }
            (demo, st, later)
        }
        "form-screen" | "form-screen-submit" => {
            use super::question::screens::recorded::{FORM_FOUR_SCREEN, PREVIEW_FORM_REVIEW};
            let prompt = "Review the signal path before making changes.";
            let demo = Transcript::new_showcase(Some((prompt, "", ""))).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let screen = if state == "form-screen" { FORM_FOUR_SCREEN } else { PREVIEW_FORM_REVIEW };
            let later = shots::show(&mut st, id, screen, now);
            let chat = &pane(&mut st, id).chat;
            assert_eq!(chat.menu_waiting(), Some("Waiting for your answer"));
            assert_eq!(chat.screen_context.text().is_some(), state == "form-screen");
            (demo, st, later)
        }
        "permission" => {
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your approval");
            let later = shots::show(&mut st, id, shots::PERMISSION, now);
            (demo, st, later)
        }
        "screen-permission" => {
            let demo = Transcript::new_showcase(None).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, super::question::screens::recorded::PERM_AGENT_BASH, now);
            assert!(pane(&mut st, id).chat.question.prompt_answers());
            (demo, st, later)
        }
        "denied-under-card" | "run-anyway" | "run-anyway-unknown" => {
            // A call denied earlier in the turn, and now a permission card holds the card's place.
            use claude_switch_core::transcript::{Denial, DenialKind, Item, ItemId};
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            if state == "denied-under-card" {
                shots::running(&mut st, id, "Waiting for your approval");
            }
            let pane = pane(&mut st, id);
            let at = pane.model.chat.prompt.unwrap() + 1;
            let denial = Denial {
                kind: DenialKind::AutoMode,
                before_run: None,
                reason: "The server-side auto mode classifier judged this action dangerous.".into(),
                rule_source: None,
            };
            let kind = ItemKind::Tool {
                id: "toolu_denied".into(),
                name: "Bash".into(),
                summary: "rm -rf target/bench-old".into(),
                file_path: None,
                state: ToolState::Failed,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: Some(Box::new(denial)),
                card: Some(ToolCard::Shell { command: "rm -rf target/bench-old".into(), result: vec![] }),
            };
            pane.model.items.insert(ItemId { offset: at, block: 0 }, Item { kind, timestamp: None });
            // Written from Claude Code's documentation, not recorded (`question::run_anyway`).
            use crate::view::chat::question::run_anyway::tests::prompt_for;
            let screen = match state {
                "run-anyway" => {
                    prompt_for("rm -rf target/bench-old", "ctrl+x y to always allow · ctrl+x o to allow once")
                }
                "run-anyway-unknown" => prompt_for("rm -rf target/bench-old", "ctrl+x y to allow"),
                _ => shots::PERMISSION.to_owned(),
            };
            let later = shots::show(&mut st, id, &screen, now);
            (demo, st, later)
        }
        // A card read from the screen alone over the showcase: a form's question, a plain menu, a
        // read-only panel, the list of blocked calls.
        "form" | "menu" | "panel" | "blocked" | "blocked-reason" | "blocked-marked" | "preview-screen" => {
            use crate::view::chat::question::screens::recorded::{
                BLOCKED_TWO, CC351_BLOCKED_LIST, CC351_BLOCKED_MARKED, MENU_MODEL, PANEL_USAGE, PLAIN_FORM,
                PREVIEW_ASKED,
            };
            let screen = match state {
                "form" => PLAIN_FORM,
                // A question with previews whose call the transcript does not hold (yet).
                "preview-screen" => PREVIEW_ASKED,
                "menu" => MENU_MODEL,
                "panel" => PANEL_USAGE,
                "blocked-reason" => CC351_BLOCKED_LIST,
                "blocked-marked" => CC351_BLOCKED_MARKED,
                _ => BLOCKED_TWO,
            };
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let later = shots::show(&mut st, id, screen, now);
            (demo, st, later)
        }
        "rewind" => {
            use crate::view::chat::question::screens::recorded::REWIND_ACTIONS;
            let demo = Transcript::new_showcase(None).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, REWIND_ACTIONS, now);
            pane(&mut st, id).chat.question.rewinding("Fix the flaky tile cache test");
            (demo, st, later)
        }
        "rewind-choices" => {
            // The rewind's Enter went on the prompt's row and Claude Code shows its choices for it
            // (recorded): Chat reads them from the screen, and the card offers them.
            use crate::view::chat::question::screens::recorded::REWIND_ACTIONS;
            let demo = Transcript::new_showcase(None).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, REWIND_ACTIONS, now);
            pane(&mut st, id).chat.question.rewinding("Reply with just the word bravo.");
            let later = later + Duration::from_millis(200);
            pane(&mut st, id).chat.output(later, true, false);
            st.progress_chat_tabs(later, true);
            assert!(pane(&mut st, id).chat.question.rewind_choosing(), "the card offers the choices");
            (demo, st, later)
        }
        "very-short" | "scale-125" | "scale-200" | "custom-theme" => {
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            if state == "custom-theme" {
                st.tokens.palette = user_theme(dark);
            }
            shots::running(&mut st, id, "Waiting for your approval");
            let later = shots::show(&mut st, id, shots::PERMISSION, now);
            (demo, st, later)
        }
        "tall-permission" => {
            let demo = Transcript::new_showcase(Some((BENCH.0, BENCH.1, LONG_COMMAND))).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, "Waiting for your approval");
            let later = shots::show(&mut st, id, &long_permission(), now);
            (demo, st, later)
        }
        "queued" => {
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, WORKING_LINE);
            let later = shots::show(&mut st, id, WORKING, now);
            shots::running(&mut st, id, WORKING_LINE);
            // Two messages sent while the benchmark runs, waiting in Claude Code's queue.
            let pane = pane(&mut st, id);
            let generation = pane.model.chat.generation;
            let chat = &mut pane.chat;
            chat.note_queued("Also compare the memory use.".into(), false, None, generation, u64::MAX);
            chat.note_queued(
                "And keep the old numbers in the notes, with the date and the commit they were measured at, \
                 so the next run can be compared with them."
                    .into(),
                false,
                None,
                generation,
                u64::MAX,
            );
            (demo, st, later)
        }
        "notice" | "notice-wake" | "notice-unsaved" => {
            // The composer's notice bar with its buttons: a check that can be overridden, a tab
            // that could not be woken, and a notice that wraps in the narrow window.
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            let chat = &mut pane(&mut st, id).chat;
            match state {
                "notice" => {
                    chat.error = Some(super::submission::CHECK);
                    chat.last_gate = Some(super::Gate::Check);
                }
                "notice-wake" => chat.wake_note = Some(super::WakeNote::Stuck),
                _ => chat.error = Some(super::clipboard::UNSAVED),
            }
            (demo, st, later)
        }
        "incoming" => {
            use serde_json::json;
            let demo = Transcript::new_empty().unwrap();
            let lines = [
                json!({"type":"user","message":{"content":"Keep an eye on the greenhouse."}}),
                json!({"type":"assistant","message":{"content":"I’ll watch the temperature.","stop_reason":"end_turn"}}),
                json!({"type":"user","isMeta":true,"origin":{"kind":"peer","name":"garden",
                    "body":"The seedlings are ready.\nRemember to water them on Friday."},
                    "message":{"role":"user","content":"<cross-session-message from=\"garden\">The seedlings are ready.\nRemember to water them on Friday.</cross-session-message>"}}),
                json!({"type":"assistant","message":{"content":"Thanks. I’ll make room on the shelf.","stop_reason":"end_turn"}}),
                json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
                    "<task-notification><summary>Monitor event: \"Greenhouse\"</summary><event>Temperature rose.</event></task-notification>"}}),
                json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
                    "prompt":"<task-notification><summary>Soil report finished.</summary><result>Use less sand.</result></task-notification>"}}),
                json!({"type":"user","version":"2.1.330","isMeta":true,"turnOrigin":"peer",
                    "origin":{"kind":"peer","senderTaskId":"seedling-check","handback":true,
                        "body":"[Subagent hand-back] The following is the report.\n\nThe seed trays are healthy.\nNo treatment needed."},
                    "message":{"role":"user","content":"<agent-message from=\"seedling-check\">The seed trays are healthy.</agent-message>"}}),
                json!({"type":"user","origin":{"kind":"task-notification"},"queueTranscriptOnly":true,
                    "message":{"role":"user","content":"<task-notification><task-id>seedling-check</task-id><status>completed</status><summary>Agent finished.</summary></task-notification>"}}),
                json!({"type":"user","version":"2.1.330","isMeta":true,"turnOrigin":"peer",
                    "origin":{"kind":"peer","senderTaskId":"vent-check","name":"scout","body":"The vent is sticking."},
                    "message":{"role":"user","content":"Another Claude session sent a message:\n<agent-message from=\"scout\">The vent is sticking.</agent-message>"}}),
                json!({"type":"assistant","message":{"content":[{"type":"text","text":"I’ll open the vent and adjust the potting mix."}],
                    "stop_reason":"end_turn"}}),
            ];
            std::fs::write(demo.path(), lines.into_iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            assert_eq!(pane(&mut st, id).model.items.len(), 9);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            (demo, st, later)
        }
        "new-session-card" => {
            // A new session whose first answer is a question: the card stands at the window's
            // foot, not in the greeting's place.
            let demo = Transcript::new_empty().unwrap();
            let mut st = shots::window(dark);
            let id = shots::claude_tab(&mut st, "Move the map tiles to a worker thread");
            let source = crate::view::model::Source::File(demo.path().into());
            let mut pane = st.new_session_pane(source, demo.cwd().into());
            pane.chat.scripted = true;
            pane.chat.enabled = true;
            pane.chat.identity_unverified = false;
            pane.chat.awaiting_transcript = true;
            pane.ui.set_chat(true);
            pane.model.poll();
            std::thread::sleep(Duration::from_millis(300));
            pane.model.collect();
            let tab = shots::tab(&mut st, id);
            tab.label = "New session".into();
            tab.pane = Some(pane);
            let later = shots::show(&mut st, id, shots::QUESTION, now);
            (demo, st, later)
        }
        "running" => {
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            shots::running(&mut st, id, WORKING_LINE);
            let later = shots::show(&mut st, id, WORKING, now);
            // `show` read the screen; the working line is the host's to set each tick.
            shots::running(&mut st, id, WORKING_LINE);
            pane(&mut st, id).chat.mode_shown = Some("Accept edits");
            (demo, st, later)
        }
        "empty" => {
            let demo = Transcript::new_empty().unwrap();
            let mut st = shots::window(dark);
            let id = shots::claude_tab(&mut st, "Move the map tiles to a worker thread");
            let source = crate::view::model::Source::File(demo.path().into());
            let mut pane = st.new_session_pane(source, demo.cwd().into());
            pane.chat.scripted = true;
            pane.chat.enabled = true;
            pane.chat.identity_unverified = false;
            pane.chat.awaiting_transcript = true;
            pane.ui.set_chat(true);
            pane.model.poll();
            std::thread::sleep(Duration::from_millis(300));
            pane.model.collect();
            let tab = shots::tab(&mut st, id);
            tab.label = "New session".into();
            tab.pane = Some(pane);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            (demo, st, later)
        }
        "command" | "command-custom" => {
            // `/context` and a shell-mode command, their colour codes as recorded. The custom
            // picture takes a terminal theme against the window's: a light one beside a dark
            // window, a dark one beside a light window.
            let demo = Transcript::new_command(&crate::view::ui::grid::tests::context_fixture()).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            if state == "command-custom" {
                st.config.terminal_scheme = if dark { "tango-light" } else { "campbell" }.into();
                st.retheme();
            }
            let later = shots::show(&mut st, id, shots::IDLE, now);
            (demo, st, later)
        }
        "terminal-card" => {
            // The benchmark's command waits at a question of its own, which Chat cannot read:
            // after the silence, the screen shows as a card above the message box.
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = shots::show(&mut st, id, shots::IDLE, now);
            let tab = shots::tab(&mut st, id);
            let (cols, rows) = (tab.term.screen.cols(), tab.term.screen.rows());
            tab.term.screen = mdshared_term::Screen::new(cols, rows, 0);
            tab.term.screen.feed(waiting_screen(cols).as_bytes());
            tab.pane.as_mut().unwrap().chat.output(later, true, false);
            let later = later + Duration::from_secs(6);
            st.progress_chat_tabs(later, true);
            (demo, st, later)
        }
        "goal" | "goal-waiting" | "goal-paused" | "goal-blocked" | "goal-met" => {
            // The goal Switch keeps for the session: its chip with the counter, Pause or Resume,
            // and the goal itself, in the row over the toolbar.
            use claude_switch_core::goal::{Goal, Paused, Status};
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let later = if state == "goal" {
                shots::running(&mut st, id, WORKING_LINE);
                let later = shots::show(&mut st, id, WORKING, now);
                shots::running(&mut st, id, WORKING_LINE);
                later
            } else {
                shots::show(&mut st, id, shots::IDLE, now)
            };
            let text = "Make the eviction benchmark at least as fast as before the worker thread, with the \
                        numbers in the notes";
            let mut goal = Goal::new(text, "demo-session", 0, 0).unwrap();
            goal.nudges = 2;
            match state {
                "goal-waiting" => goal.hold = Some("waiting while the message box holds a draft"),
                "goal-paused" => goal.status = Status::Paused(Paused::User),
                "goal-blocked" => {
                    goal.status = Status::Paused(Paused::Blocked("the baseline file from last week is gone".into()));
                }
                "goal-met" => goal.status = Status::Met,
                _ => {}
            }
            if state == "goal-waiting" {
                pane(&mut st, id).chat.editor.set("Before you go on: is the old baseline still there?".into());
            }
            shots::tab(&mut st, id).goal = Some(goal);
            (demo, st, later)
        }
        "panes" | "panes-shell" | "panes-asking" => {
            // A tab split in the terminal layout, in Chat: the drawer's switcher, on Claude's
            // terminal, on a shell wider than the drawer (scrolled to its cursor), or greyed while
            // Claude Code asks.
            let demo = Transcript::new_showcase(Some(BENCH)).unwrap();
            let (mut st, id) = shots::chat_window(dark, &demo);
            let mut later = shots::show(&mut st, id, shots::IDLE, now);
            let folders = if state == "panes" { ["tiles", "tiles"] } else { ["tiles", "server"] };
            let mut shells = Vec::new();
            for (n, folder) in folders.into_iter().enumerate() {
                let mut t = crate::term::Term::empty((150, 30));
                let long = "warning: unused import: `std::collections::HashMap` --> src/cache.rs:4:5 \
                            (run `cargo fix --lib -p tiles` to apply 1 suggestion)";
                let lines = [
                    format!("PS C:\\work\\{folder}> cargo build -p tiles"),
                    "   Compiling tiles v0.4.0 (C:\\work\\tiles)".to_owned(),
                    format!("\x1b[33m{long}\x1b[0m"),
                    "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.21s".to_owned(),
                    format!(
                        "PS C:\\work\\{folder}> cargo run --bin serve -- --port 80{n}0 --tiles C:\\data\\tiles \
                         --log-level debug --watch"
                    ),
                ];
                t.feed(lines.join("\r\n").as_bytes());
                let tab = shots::tab(&mut st, id);
                let pane = tab.panes.split(crate::panes::Axis::Right, t).unwrap();
                tab.panes.folders.push((pane, PathBuf::from(format!("C:\\work\\{folder}"))));
                shells.push(pane);
            }
            pane(&mut st, id).chat.open_drawer();
            pane(&mut st, id).chat.drawer_height = Some(260.0);
            if state == "panes-shell" {
                st.pick_drawer_pane(shells[1]);
            }
            if state == "panes-asking" {
                shots::running(&mut st, id, "Waiting for your approval");
                later = shots::show(&mut st, id, shots::PERMISSION, later);
            }
            (demo, st, later)
        }
        other => panic!("no such state: {other}"),
    };
    let bmp = shots::settled_at(&mut st, later, size);
    drop(demo);
    bmp
}

/// Draws every picture into `CS_CHAT_SHOTS` (relative to the workspace); without it the test only
/// checks that they draw.
#[test]
#[ignore = "writes pictures of Chat's states; run by hand"]
fn chat_shots() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-chat-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    let only = std::env::var("CS_CHAT_ONLY").ok();
    let want = |name: &str| only.as_deref().is_none_or(|only| only.split(',').any(|n| n.trim() == name));
    let states = [
        "conversation",
        "pasted",
        "steps",
        "long-diff",
        "question",
        "preview",
        "preview-hover",
        "preview-screen",
        "form-tabs",
        "form-submit",
        "form-screen",
        "form-screen-submit",
        "permission",
        "running",
        "scrolled",
        "jump-lines",
        "jump-lines-hover",
        "empty",
        "pointing",
        "command",
        "command-custom",
        "terminal-card",
        "tall-permission",
        "new-session-card",
        "queued",
        "notice",
        "notice-wake",
        "notice-unsaved",
        "denied-under-card",
        "form",
        "menu",
        "panel",
        "blocked",
        "rewind",
        "rewind-choices",
        "very-short",
        "scale-125",
        "scale-200",
        "custom-theme",
        "incoming",
        "goal",
        "goal-waiting",
        "goal-paused",
        "goal-blocked",
        "goal-met",
        "long-final-reply",
        "screen-permission",
        "panes",
        "panes-shell",
        "panes-asking",
        "blocked-reason",
        "blocked-marked",
        "run-anyway",
        "run-anyway-unknown",
    ];
    for (n, state) in states.into_iter().enumerate().filter(|(_, state)| want(state)) {
        let sizes = match state {
            "tall-permission" => [(SHORT_WIDE, "wide"), (SHORT_NARROW, "narrow")],
            "very-short" | "screen-permission" => [(TINY_WIDE, "wide"), (TINY, "narrow")],
            "scale-125" | "scale-200" => [(WIDE_125, "wide"), (NARROW_200, "narrow")],
            _ => [(WIDE, "wide"), (NARROW, "narrow")],
        };
        // The question cards at both common scales, wide and narrow.
        let more: &[(Size, &str)] = if state.starts_with("preview")
            || state.starts_with("form-")
            || state.starts_with("blocked")
            || state == "rewind-choices"
        {
            &[(WIDE_100, "wide-100"), (NARROW_150, "narrow-150")]
        } else {
            &[]
        };
        let sizes: Vec<(Size, &str)> = sizes.into_iter().chain(more.iter().copied()).collect();
        for (size, width) in sizes {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                let name = format!("{}-{state}-{width}-{theme}.png", n + 1);
                shot(state, dark, size).write_png(&dir.join(name)).unwrap();
            }
        }
        if state.starts_with("command") {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                let name = format!("{}-{state}-terminal-{theme}.png", n + 1);
                terminal_shot(state, dark).write_png(&dir.join(name)).unwrap();
            }
        }
    }
}

/// The `/context` output of the "command" pictures as the terminal draws it, with the same
/// window's terminal theme and font: to set beside Chat's.
fn terminal_shot(state: &str, dark: bool) -> Bitmap {
    let mut st = shots::window(dark);
    if state == "command-custom" {
        st.config.terminal_scheme = if dark { "tango-light" } else { "campbell" }.into();
        st.retheme();
    }
    let mut screen = mdshared_term::Screen::new(90, 16, 0);
    screen.feed(crate::view::ui::grid::tests::context_fixture().replace('\n', "\r\n").as_bytes());
    screen_shot(&st, &screen)
}

/// `screen` as the terminal of `st` draws it, without a cursor.
fn screen_shot(st: &AppState, screen: &mdshared_term::Screen) -> Bitmap {
    use mdshared_ui::gfx::{Gfx, Painter, Rect};
    use mdshared_ui::termview::{self, CellFont, View};
    let scheme = st.terminal_scheme();
    let scale = WIDE.scale;
    let mut font = CellFont::new();
    let metrics = font.metrics(f32::from(st.config.terminal_font_size), scale);
    let (cols, rows) = (screen.cols(), screen.rows());
    let (w, h) = (cols as f32 * metrics.cell_w() + 24.0, rows as f32 * metrics.cell_h() + 24.0);
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
    p.fill(Rect::new(0.0, 0.0, w, h), scheme.background);
    let area = Rect::new(12.0, 12.0, w - 24.0, h - 24.0);
    termview::draw_screen(&mut p, &mut font, &scheme, &metrics, area, screen, None, View::new().cursor_shown(false));
    bmp
}

/// Every `.ansi` file of the folder `CS_TERM_ANSI` (the screen recorder's snapshots) as the
/// terminal draws it, dark and light, beside the file. Any program's screen can be looked at this way:
/// tools/screen-recorder/README.md, `REC_PROGRAM`.
#[test]
#[ignore = "draws the screen recorder's snapshots; run by hand"]
fn recorded_terminal_shots() {
    let dir = PathBuf::from(std::env::var_os("CS_TERM_ANSI").expect("CS_TERM_ANSI names a folder"));
    let files = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
    let files: Vec<PathBuf> = files.filter(|p| p.extension().is_some_and(|e| e == "ansi")).collect();
    assert!(!files.is_empty(), "no .ansi file in {}", dir.display());
    for file in files {
        let screen = super::question::screens::recorded::recorded(&std::fs::read_to_string(&file).unwrap());
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        for (dark, theme) in [(true, "dark"), (false, "light")] {
            screen_shot(&shots::window(dark), &screen).write_png(&dir.join(format!("{name}-{theme}.png"))).unwrap();
        }
    }
}

/// The Session view (the panel beside a terminal) draws the conversation with the same code at
/// its own size: the showcase with its run and its edit opened, into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the Session view; run by hand"]
fn session_view_shots() {
    use mdshared_ui::gfx::{Gfx, Painter, Rect};
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-session-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    let demo = Transcript::new_showcase(None).unwrap();
    for (pal, theme) in [(mdshared_ui::theme::DARK, "dark"), (mdshared_ui::theme::LIGHT, "light")] {
        let source = crate::view::model::Source::File(demo.path().into());
        let (wake, events) = std::sync::mpsc::channel();
        let mut model = crate::view::model::Model::new(source, demo.cwd().into(), move || {
            let _ = wake.send(());
        });
        model.poll();
        events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
        assert!(model.collect());
        let mut ui = crate::view::ui::Ui::default();
        let ids: Vec<_> = model
            .items
            .iter()
            .filter(|(_, item)| {
                matches!(&item.kind, ItemKind::Tool { state: ToolState::Failed, .. })
                    || matches!(&item.kind, ItemKind::Tool { card: Some(ToolCard::Edit { .. }), .. })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids.into_iter().rev() {
            ui.jump_to_tool(&model, id);
        }
        let (w, h, scale) = (380.0, 900.0, 1.5);
        let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        ui.draw(&mut p, &pal, Rect::new(0.0, 0.0, w, h), &mut model, (-1.0, -1.0), Instant::now(), false);
        bmp.write_png(&dir.join(format!("8-session-view-{theme}.png"))).unwrap();
    }
    // Command output in the panel's narrow column.
    let demo = Transcript::new_command(&crate::view::ui::grid::tests::context_fixture()).unwrap();
    for (pal, theme) in [(mdshared_ui::theme::DARK, "dark"), (mdshared_ui::theme::LIGHT, "light")] {
        let source = crate::view::model::Source::File(demo.path().into());
        let (wake, events) = std::sync::mpsc::channel();
        let mut model = crate::view::model::Model::new(source, demo.cwd().into(), move || {
            let _ = wake.send(());
        });
        model.poll();
        events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
        assert!(model.collect());
        let mut ui = crate::view::ui::Ui::default();
        let (w, h, scale) = (380.0, 900.0, 1.5);
        let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        ui.draw(&mut p, &pal, Rect::new(0.0, 0.0, w, h), &mut model, (-1.0, -1.0), Instant::now(), false);
        bmp.write_png(&dir.join(format!("8-session-view-command-{theme}.png"))).unwrap();
    }
}

/// The demo's agents under Claude Code's input: one running, one stopped. The demo's third agent
/// (finished) is not listed, as Claude Code drops a finished agent from its list.
const AGENTS_LISTED: &str = "cursor 25 2
@size 100 40
























────────────────────────────────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────────────────────────────────
  ? for shortcuts · ↓ to manage

  ● main
  ◯ reviewer  Review the plate caption                                       12s · ↓ 3.1k tokens
  ◯ reviewer  Trace the ridge contour                              stopped · 8s · ↓ 2.0k tokens
";

/// Subagents in each state, the same words everywhere: Chat's Details › Background (the
/// terminal's agent list says which runs), a subagent's conversation with its state in the header,
/// and the Session view's Agents page. A fourth agent whose end nothing records shows `?`. Into
/// `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the subagents' states; run by hand"]
fn agent_state_shots() {
    use mdshared_ui::gfx::{Gfx, Painter, Rect};
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-agent-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    let unknown = claude_switch_core::transcript::Subagent {
        id: "legend".into(),
        agent_type: Some("reviewer".into()),
        description: Some("Check the map legend".into()),
        tool_calls: 2,
        ..Default::default()
    };
    let demo = Transcript::new().unwrap();
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let now = Instant::now() + Duration::from_secs(1);
        let (mut st, id) = shots::chat_window(dark, &demo);
        let model = &mut pane(&mut st, id).model;
        model.agents.push(unknown.clone());
        model.recount();
        let later = shots::show(&mut st, id, AGENTS_LISTED, now);
        let model = &pane(&mut st, id).model;
        let words: Vec<_> = model.agents.iter().map(|a| model.agent_status(a).word).collect();
        assert_eq!(words, ["Running", "Finished", "Stopped", "Unknown"], "caption, colour, contour, legend");
        shots::settled_at(&mut st, later, WIDE).write_png(&dir.join(format!("10-agents-details-{theme}.png"))).unwrap();
        // The running agent's conversation: its state beside its task over the conversation.
        let viewed = pane(&mut st, id);
        viewed.ui.open_agent("caption", &viewed.model);
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            viewed.model.collect();
            if viewed.model.agent.as_deref() == Some("caption") {
                break;
            }
        }
        assert_eq!(viewed.model.agent.as_deref(), Some("caption"));
        let later = shots::show(&mut st, id, AGENTS_LISTED, later);
        shots::settled_at(&mut st, later, NARROW).write_png(&dir.join(format!("10-agent-view-{theme}.png"))).unwrap();
        // The stopped agent's conversation: the box names it, and a message is refused with a word.
        let stopped = pane(&mut st, id);
        stopped.ui.open_agent("contour", &stopped.model);
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            stopped.model.collect();
            if stopped.model.agent.as_deref() == Some("contour") {
                break;
            }
        }
        stopped.chat.editor.set("Check the second ridge too".into());
        let later = shots::show(&mut st, id, AGENTS_LISTED, later);
        AppState::chat_send(shots::tab(&mut st, id), later, false);
        assert_eq!(pane(&mut st, id).chat.error, Some(super::question::agent_send::ENDED));
        shots::settled_at(&mut st, later, NARROW).write_png(&dir.join(format!("10-agent-ended-{theme}.png"))).unwrap();
    }
    // The Session view's Agents page without a terminal list: a recent transcript marks the
    // caption running, while the legend still has no evidence either way.
    for (pal, theme) in [(mdshared_ui::theme::DARK, "dark"), (mdshared_ui::theme::LIGHT, "light")] {
        let source = crate::view::model::Source::File(demo.path().into());
        let (wake, events) = std::sync::mpsc::channel();
        let mut model = crate::view::model::Model::new(source, demo.cwd().into(), move || {
            let _ = wake.send(());
        });
        model.poll();
        events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
        assert!(model.collect());
        assert!(model.agent_status(model.agents.iter().find(|a| a.id == "caption").unwrap()).running());
        model.agents.push(unknown.clone());
        model.recount();
        let mut ui = crate::view::ui::Ui::default();
        ui.show_agents();
        let (w, h, scale) = (380.0, 640.0, 1.5);
        let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new((w * scale) as u32, (h * scale) as u32));
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        ui.draw(&mut p, &pal, Rect::new(0.0, 0.0, w, h), &mut model, (-1.0, -1.0), Instant::now(), false);
        // The page itself is Details' (as in Chat's panel): one list of cards.
        let mut details = super::side::Details::default();
        let frame = super::side::Frame::page(
            0,
            ui.session_details_area(Rect::new(0.0, 0.0, w, h)),
            super::Side::Agents,
            &model,
            demo.cwd(),
            None,
        );
        details.draw(&mut p, &pal, frame);
        bmp.write_png(&dir.join(format!("10-agents-page-{theme}.png"))).unwrap();
        let mut task =
            super::side::tests::mcp_task(71, "build", claude_switch_core::transcript::McpStatus::Running, None);
        task.start_ms = Some(
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 - 65_000,
        );
        model.mcp_tasks.push(task);
        model.recount();
        assert_eq!(model.running.agents, 2, "the caption agent and the MCP task");
        model.revision += 1;
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        ui.draw(&mut p, &pal, Rect::new(0.0, 0.0, w, h), &mut model, (-1.0, -1.0), Instant::now(), false);
        let frame = super::side::Frame::page(
            0,
            ui.session_details_area(Rect::new(0.0, 0.0, w, h)),
            super::Side::Agents,
            &model,
            demo.cwd(),
            None,
        );
        details.draw(&mut p, &pal, frame);
        bmp.write_png(&dir.join(format!("10-running-mcp-{theme}.png"))).unwrap();
    }
}

/// The Sessions page with the selected session's conversation in its details (the shared
/// conversation view, read-only), the details scrolled to their end: into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the Sessions details; run by hand"]
fn sessions_details_shots() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-details-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let mut st = shots::window(dark);
        let now = Instant::now();
        shots::settled_at(&mut st, now, WIDE);
        let top = shots::settled_at(&mut st, now, WIDE);
        top.write_png(&dir.join(format!("9-sessions-details-top-{theme}.png"))).unwrap();
        st.details_scroll.wheel(-100_000.0);
        let end = shots::settled_at(&mut st, now, WIDE);
        end.write_png(&dir.join(format!("9-sessions-details-end-{theme}.png"))).unwrap();
        assert!(st.details_reader.as_ref().is_some_and(|r| r.loaded()));
    }
}

/// The JSON composer's notice for a session with a recorded server-side task.
#[test]
#[ignore = "writes pictures of the MCP task warning; run by hand"]
fn mcp_warning_shots() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = crate::testing::Scratch::created("cs-mcp-warning-shots");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(d)).unwrap_or_else(|| scratch.to_path_buf());
    std::fs::create_dir_all(&dir).unwrap();
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut app, id) = shots::chat_window(dark, &demo);
        let tab = shots::tab(&mut app, id);
        let link = std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        tab.stream = Some(crate::stream_tab::StreamTab::new(link, None, None));
        let stream = tab.stream.as_mut().unwrap();
        stream.session.version = Some("2.1.333".into());
        let pane = tab.pane.as_mut().unwrap();
        pane.model.mcp_tasks.push(super::side::tests::mcp_task(
            42,
            "build",
            claude_switch_core::transcript::McpStatus::Completed,
            None,
        ));
        pane.model.recount();
        super::mcp_warning::on_model(pane, stream, &mut tab.mcp_warned);
        let image = shots::settled_at(&mut app, Instant::now(), NARROW);
        for control in [super::Control::SwitchMcpToTerminal, super::Control::DismissMcpWarning] {
            assert!(app.hits.iter().any(|(_, hit)| *hit == crate::state::Target::Chat(control)));
        }
        image.write_png(&dir.join(format!("13-json-mcp-warning-{theme}.png"))).unwrap();
    }
}

/// Workflow runs in Chat's Background section (wide and narrow, collapsed and with the running run
/// open) and on the Session view's Agents page, dark and light: into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the workflow rows; run by hand"]
fn workflow_shots() {
    use super::side::workflow_tests::{IME, RUNNING, write_demo_runs};
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-workflow-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    let settle = |model: &mut crate::view::model::Model, done: &dyn Fn(&crate::view::model::Model) -> bool| {
        for _ in 0..100 {
            if done(model) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
            model.poll();
            model.collect();
        }
        panic!("the worker did not deliver");
    };
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let now = Instant::now() + Duration::from_secs(1);
        let demo = Transcript::new_showcase(None).unwrap();
        write_demo_runs(&demo);
        let (mut st, id) = shots::chat_window(dark, &demo);
        settle(&mut pane(&mut st, id).model, &|m| m.workflows.len() == 3);
        pane(&mut st, id).chat.side = super::Side::Agents;
        pane(&mut st, id).chat.side_picked = true;
        // An explicit reveal keeps the panel visible below its automatic width breakpoint.
        pane(&mut st, id).chat.side_reveal = true;
        let later = shots::show(&mut st, id, shots::IDLE, now);
        for (size, label) in [(WIDE, "wide"), (NARROW_150, "narrow")] {
            shots::settled_at(&mut st, later, size)
                .write_png(&dir.join(format!("12-workflows-collapsed-{label}-{theme}.png")))
                .unwrap();
        }
        // The running run open: its phases, agents, models and the calls of those at work.
        let open = pane(&mut st, id);
        open.chat.details.expand_workflow(&open.model, RUNNING);
        // The failed run as the Claude Code running now lists it, so that it can be resumed.
        open.chat.details.expand_workflow(&open.model, super::side::workflow_tests::FLAKES);
        open.model.set_agent_parent(crate::view::agent_status::Parent::Running(0));
        open.model.watch_workflows([RUNNING.to_owned()].into());
        settle(&mut open.model, &|m| {
            m.workflows.iter().flat_map(|r| r.agents()).any(|a| a.id == IME && a.last_tool.is_some())
        });
        let later = shots::show(&mut st, id, shots::IDLE, later);
        for (size, label) in [(WIDE, "wide"), (NARROW_150, "narrow")] {
            shots::settled_at(&mut st, later, size)
                .write_png(&dir.join(format!("12-workflows-open-{label}-{theme}.png")))
                .unwrap();
        }
    }
    // The Session view's Agents page: the same rows, one run open, and one of the finished runs.
    for (pal, theme) in [(mdshared_ui::theme::DARK, "dark"), (mdshared_ui::theme::LIGHT, "light")] {
        use mdshared_ui::gfx::{Gfx, Painter, Rect};
        let demo = Transcript::new_showcase(None).unwrap();
        write_demo_runs(&demo);
        let (wake, events) = std::sync::mpsc::channel();
        let mut model = crate::view::model::Model::new(
            crate::view::model::Source::File(demo.path().into()),
            demo.cwd().into(),
            move || {
                let _ = wake.send(());
            },
        );
        model.poll();
        events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
        model.collect();
        settle(&mut model, &|m| m.workflows.len() == 3);
        model.watch_workflows([RUNNING.to_owned()].into());
        settle(&mut model, &|m| {
            m.workflows.iter().flat_map(|r| r.agents()).any(|a| a.id == IME && a.last_tool.is_some())
        });
        let (w, h, scale) = (380.0, 760.0, 1.5);
        let (mut gfx, mut bmp) = (Gfx::new(), mdshared_text::Bitmap::new((w * scale) as u32, (h * scale) as u32));
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        let mut ui = crate::view::ui::Ui::default();
        ui.show_agents();
        ui.draw(&mut p, &pal, Rect::new(0.0, 0.0, w, h), &mut model, (-1.0, -1.0), Instant::now(), false);
        let mut details = super::side::Details::default();
        details.expand_workflow(&model, RUNNING);
        let frame = super::side::Frame::page(
            0,
            ui.session_details_area(Rect::new(0.0, 0.0, w, h)),
            super::Side::Agents,
            &model,
            demo.cwd(),
            None,
        );
        details.draw(&mut p, &pal, frame);
        bmp.write_png(&dir.join(format!("12-workflows-page-{theme}.png"))).unwrap();
    }
}
