//! Offscreen comparison pictures for native ask cards beside Claude's permission and question
//! cards: light and dark, wide and narrow. Run by hand:
//!
//! ```text
//! OC_ASKS_SHOTS=<dir> cargo test -p claude-switch --locked -- --ignored opencode_asks_shots
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mdshared_text::Bitmap;
use mdshared_ui::anim::Animator;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

use super::*;
use crate::opencode_chat::types::{Ask, Choice, Field, FieldKind, FormAsk, PermissionAsk};
use crate::view::chat::readme_shots::{self as shots, Size};

const SCALE: f32 = 2.0;
const PAD: f32 = 24.0;
const GAP: f32 = 24.0;
const LABEL_H: f32 = 24.0;

fn output_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OC_ASKS_SHOTS") {
        let p = PathBuf::from(dir);
        if p.is_absolute() {
            return p;
        }
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p);
    }
    std::env::temp_dir().join("claude-switch-opencode-asks-shots")
}

/// Captures a real Claude Chat card (permission or question) by rendering a full offscreen Chat
/// frame and cropping tightly around `chat.question.rect`.
fn capture_claude_card(dark: bool, card_w: f32, is_permission: bool) -> (Bitmap, f32, f32) {
    let now = Instant::now() + Duration::from_secs(1);
    let demo = if is_permission {
        crate::demo::Transcript::new_showcase(Some((
            "Measure eviction before and after the change.",
            "I’ll run the eviction benchmark on this version, then on the one before it.",
            "cargo bench -p tiles --bench eviction",
        )))
        .unwrap()
    } else {
        crate::demo::Transcript::new_showcase(Some((
            "Now add elevation tiles to the same cache.",
            "One choice first.",
            "",
        )))
        .unwrap()
    };
    let (mut st, id) = shots::chat_window(dark, &demo);
    shots::running(&mut st, id, if is_permission { "Waiting for your approval" } else { "Waiting for your answer" });
    let screen = if is_permission { shots::PERMISSION } else { shots::QUESTION };
    let later = shots::show(&mut st, id, screen, now);

    // Choose window width so Chat's reading column / card width matches `card_w` closely.
    let win_w = (card_w + 48.0).max(400.0);
    let size = Size { w: win_w, h: 900.0, scale: SCALE };
    let mut anim = Animator::new();
    let frame = shots::frame_at(&mut st, &mut anim, later, size);
    let crop = shots::question_card_rect(&mut st, id);

    let margin = 12.0;
    let x0 = ((crop.x - margin).max(0.0) * SCALE).floor() as u32;
    let y0 = ((crop.y - margin).max(0.0) * SCALE).floor() as u32;
    let x1 = (((crop.right() + margin) * SCALE).ceil() as u32).min(frame.width);
    let y1 = (((crop.bottom() + margin) * SCALE).ceil() as u32).min(frame.height);
    let cw = x1.saturating_sub(x0).max(1);
    let ch = y1.saturating_sub(y0).max(1);
    let mut out = Bitmap::new(cw, ch);
    for row in 0..ch {
        let src_off = (((y0 + row) * frame.width + x0) * 4) as usize;
        let dst_off = ((row * cw) * 4) as usize;
        let len = (cw * 4) as usize;
        out.pixels[dst_off..dst_off + len].copy_from_slice(&frame.pixels[src_off..src_off + len]);
    }
    (out, cw as f32 / SCALE, ch as f32 / SCALE)
}

fn blit(dst: &mut Bitmap, src: &Bitmap, dx: u32, dy: u32) {
    for row in 0..src.height {
        let ty = dy + row;
        if ty >= dst.height {
            break;
        }
        let copy_w = src.width.min(dst.width.saturating_sub(dx));
        if copy_w == 0 {
            continue;
        }
        let s = ((row * src.width) * 4) as usize;
        let d = ((ty * dst.width + dx) * 4) as usize;
        let len = (copy_w * 4) as usize;
        dst.pixels[d..d + len].copy_from_slice(&src.pixels[s..s + len]);
    }
}

fn render_asks_card(asks: &mut Asks, pal: &Palette, card_w: f32) -> (Bitmap, f32, f32) {
    let mut gfx = Gfx::new();
    let mut probe = Bitmap::new(100, 100);
    let h = {
        let mut p = Painter::new(&mut probe, &mut gfx, SCALE);
        asks.height(card_w, &mut p).max(60.0)
    };
    let margin = 12.0;
    let bw = card_w + 2.0 * margin;
    let bh = h + 2.0 * margin;
    let mut bmp = Bitmap::new((bw * SCALE).ceil() as u32, (bh * SCALE).ceil() as u32);
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, SCALE);
        p.fill(Rect::new(0.0, 0.0, bw, bh), pal.page);
        asks.draw(&mut p, Rect::new(margin, margin, card_w, h), pal, true);
    }
    (bmp, bw, bh)
}

fn compose_side_by_side(
    pal: &Palette,
    left_label: &str,
    left: &(Bitmap, f32, f32),
    right_label: &str,
    right: &(Bitmap, f32, f32),
) -> Bitmap {
    let total_w = PAD + left.1 + GAP + right.1 + PAD;
    let total_h = PAD + LABEL_H + left.2.max(right.2) + PAD;
    let mut bmp = Bitmap::new((total_w * SCALE).ceil() as u32, (total_h * SCALE).ceil() as u32);
    let mut gfx = Gfx::new();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, SCALE);
        p.fill(Rect::new(0.0, 0.0, total_w, total_h), pal.page);
        p.text(Face::Semibold, 12.5, PAD + 12.0, PAD + LABEL_H / 2.0, left_label, pal.muted, left.1);
        p.text(Face::Semibold, 12.5, PAD + left.1 + GAP + 12.0, PAD + LABEL_H / 2.0, right_label, pal.muted, right.1);
    }
    blit(&mut bmp, &left.0, (PAD * SCALE).round() as u32, ((PAD + LABEL_H) * SCALE).round() as u32);
    blit(&mut bmp, &right.0, ((PAD + left.1 + GAP) * SCALE).round() as u32, ((PAD + LABEL_H) * SCALE).round() as u32);
    bmp
}

fn compose_grid(pal: &Palette, items: &[(&str, (Bitmap, f32, f32))]) -> Bitmap {
    let cols = 2usize;
    let rows = items.len().div_ceil(cols);
    let col_w = items.iter().map(|(_, b)| b.1).fold(0.0_f32, f32::max);
    let mut row_heights = vec![0.0_f32; rows];
    for (idx, (_, b)) in items.iter().enumerate() {
        let r = idx / cols;
        row_heights[r] = row_heights[r].max(b.2);
    }
    let total_w = PAD + col_w * cols as f32 + GAP * (cols - 1) as f32 + PAD;
    let total_h =
        PAD + row_heights.iter().map(|h| LABEL_H + h).sum::<f32>() + GAP * rows.saturating_sub(1) as f32 + PAD;
    let mut bmp = Bitmap::new((total_w * SCALE).ceil() as u32, (total_h * SCALE).ceil() as u32);
    let mut gfx = Gfx::new();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, SCALE);
        p.fill(Rect::new(0.0, 0.0, total_w, total_h), pal.page);
        let mut y = PAD;
        for (r, &row_h) in row_heights.iter().enumerate() {
            for c in 0..cols {
                let idx = r * cols + c;
                if let Some((label, _)) = items.get(idx) {
                    let x = PAD + c as f32 * (col_w + GAP);
                    p.text(Face::Semibold, 12.5, x + 12.0, y + LABEL_H / 2.0, label, pal.muted, col_w);
                }
            }
            y += LABEL_H + row_h + GAP;
        }
    }
    let mut y = PAD;
    for (r, &row_h) in row_heights.iter().enumerate() {
        for c in 0..cols {
            let idx = r * cols + c;
            if let Some((_, card)) = items.get(idx) {
                let x = PAD + c as f32 * (col_w + GAP);
                blit(&mut bmp, &card.0, (x * SCALE).round() as u32, ((y + LABEL_H) * SCALE).round() as u32);
            }
        }
        y += LABEL_H + row_h + GAP;
    }
    bmp
}

fn permission_shell_ask() -> Vec<Ask> {
    use crate::opencode_chat::types::{AskKey, Covers, NativeScope, SessionCommand};
    vec![Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_1".into(), id: "per_001".into(), revision: 1 },
        subagent: None,
        action: "bash".into(),
        resources: vec!["cargo bench -p tiles --bench eviction".into()],
        save: vec!["cargo bench".into()],
        message: None,
        native_scope: Some(NativeScope::Shell),
        for_session: true,
        covers: Covers { session: Some(SessionCommand::Exact { outside: false }), exact: vec![false], cache: None },
        incomplete: false,
    })]
}

fn permission_200_resources() -> Ask {
    use crate::opencode_chat::types::AskKey;
    Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_1".into(), id: "per_200".into(), revision: 1 },
        subagent: None,
        action: "edit".into(),
        resources: (1..=200).map(|i| format!("crates/core/src/module_{i:03}/handler.rs")).collect(),
        save: vec!["crates/core/src/**/*.rs".into()],
        message: Some("Update module headers across the workspace.".into()),
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })
}

fn permission_no_save_long_cmd() -> Ask {
    use crate::opencode_chat::types::AskKey;
    Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_1".into(), id: "per_long".into(), revision: 1 },
        subagent: None,
        action: "shell".into(),
        resources: vec![
            "git log --graph --decorate --stat --since=\"2026-01-01\" --pretty=format:\"%h %ad | %s%d [%an]\" -- crates/core bins/claude-switch/src/view/opencode"
                .into(),
        ],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })
}

fn question_rich_form() -> Ask {
    use crate::opencode_chat::types::AskKey;
    Ask::Form(FormAsk {
        key: AskKey { session: "ses_1".into(), id: "frm_rich".into(), revision: 1 },
        subagent: None,
        title: "Where should the elevation tiles be cached?".into(),
        description: String::new(),
        fields: Some(vec![
            Field {
                key: "cache".into(),
                title: "Cache location".into(),
                description: "Choose one storage strategy or enter a custom path.".into(),
                required: true,
                kind: FieldKind::One {
                    options: vec![
                        Choice {
                            value: "shared".into(),
                            label: "Beside the map tiles (Recommended)".into(),
                            description:
                                "One cache folder and one size limit for both kinds of tile.\nPreview\ncache/tiles/"
                                    .into(),
                        },
                        Choice {
                            value: "separate".into(),
                            label: "In a folder of their own".into(),
                            description: "A separate limit, so large elevation tiles never push map tiles out.".into(),
                        },
                        Choice {
                            value: "memory".into(),
                            label: "Only in memory".into(),
                            description: "Nothing written to disk; they are fetched again after a restart.".into(),
                        },
                    ],
                    custom: true,
                },
            },
            Field {
                key: "formats".into(),
                title: "Formats to keep".into(),
                description: String::new(),
                required: false,
                kind: FieldKind::Many {
                    options: vec![
                        Choice { value: "png".into(), label: "PNG terrain".into(), description: String::new() },
                        Choice { value: "webp".into(), label: "WebP compressed".into(), description: String::new() },
                    ],
                    custom: false,
                },
            },
            Field {
                key: "preload".into(),
                title: "Preload nearby tiles?".into(),
                description: String::new(),
                required: true,
                kind: FieldKind::YesNo,
            },
        ]),
    })
}

fn form_validation_and_text() -> Ask {
    use crate::opencode_chat::types::AskKey;
    Ask::Form(FormAsk {
        key: AskKey { session: "ses_1".into(), id: "frm_err".into(), revision: 1 },
        subagent: None,
        title: "Tag release".into(),
        description: String::new(),
        fields: Some(vec![
            Field {
                key: "tag".into(),
                title: "Version tag".into(),
                description: "Semantic version string.".into(),
                required: true,
                kind: FieldKind::Text,
            },
            Field {
                key: "confirm".into(),
                title: "Push tag immediately?".into(),
                description: String::new(),
                required: true,
                kind: FieldKind::YesNo,
            },
        ]),
    })
}

fn unavailable_form() -> Ask {
    use crate::opencode_chat::types::AskKey;
    Ask::Form(FormAsk {
        key: AskKey { session: "ses_child".into(), id: "frm_term".into(), revision: 1 },
        subagent: Some("explore".into()),
        title: "Authenticate with external provider".into(),
        description: String::new(),
        fields: None,
    })
}

fn command_scope_asks() -> Vec<(&'static str, Ask)> {
    use crate::opencode_chat::types::{AskKey, Covers, NativeScope, SessionCommand};
    let ask = |id: &str, command: &str, scope: Option<NativeScope>, save: &[&str], session, exact: &[bool]| {
        Ask::Permission(PermissionAsk {
            preview: Default::default(),
            key: AskKey { session: "s1".into(), id: id.into(), revision: 1 },
            subagent: None,
            native_scope: scope,
            action: "bash".into(),
            resources: vec![command.into()],
            save: save.iter().map(|s| (*s).to_owned()).collect(),
            for_session: true,
            covers: Covers { session: Some(session), exact: exact.to_vec(), cache: None },
            message: Some("Sandbox mode needs your approval to run this command.".into()),
            incomplete: false,
        })
    };
    let long = "some-very-long-build-tool-name subcommand";
    let two = vec!["git add".to_owned(), "git commit".to_owned()];
    let of_subagent = |ask: Ask| match ask {
        Ask::Permission(card) => Ask::Permission(PermissionAsk { subagent: Some("Fix the parser".into()), ..card }),
        form => form,
    };
    let folder = "D:\\work\\feature-x";
    let worktree = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "w".into(), revision: 1 },
        subagent: None,
        native_scope: Some(NativeScope::OutsideFolder { folder: folder.into(), display: "worktree feature-x".into() }),
        action: "edit".into(),
        resources: vec![format!("{folder}\\crates\\agent\\src\\rules.rs")],
        save: vec![folder.into()],
        for_session: true,
        covers: Covers::default(),
        message: Some("Writes outside the working folder.".into()),
        incomplete: false,
    });
    let cached = |ask: Ask| match ask {
        Ask::Permission(mut card) => {
            card.covers.cache = Some("D:\\cargo-build".into());
            Ask::Permission(card)
        }
        form => form,
    };
    vec![
        (
            "Outside: a build cache it could not write to",
            cached(ask(
                "f",
                "cargo test -p core",
                Some(NativeScope::OutsideShell { prefixes: vec!["cargo test".into()] }),
                &["cargo test"],
                SessionCommand::OutsidePrefixes(vec!["cargo test".into()]),
                &[false],
            )),
        ),
        (
            "Outside: prefix",
            ask(
                "a",
                "cargo test -p core",
                Some(NativeScope::OutsideShell { prefixes: vec!["cargo test".into()] }),
                &["cargo test"],
                SessionCommand::OutsidePrefixes(vec!["cargo test".into()]),
                &[false],
            ),
        ),
        (
            "Outside: long prefix",
            ask(
                "b",
                "some-very-long-build-tool-name subcommand --release",
                Some(NativeScope::OutsideShell { prefixes: vec![long.into()] }),
                &[long],
                SessionCommand::OutsidePrefixes(vec![long.into()]),
                &[false],
            ),
        ),
        (
            "Outside: git push",
            ask("c", "git push origin feat", None, &[], SessionCommand::Exact { outside: true }, &[]),
        ),
        (
            "Subagent, outside: a script of two commands",
            of_subagent(ask(
                "e",
                "cd D:/work/feature-x; git add src/lib.rs; git commit -m 'Read the file once'",
                Some(NativeScope::OutsideShell { prefixes: two.clone() }),
                &["git add", "git commit"],
                SessionCommand::OutsidePrefixes(two),
                &[false, false],
            )),
        ),
        ("Subagent: a worktree", of_subagent(worktree)),
        (
            "Sandbox: exact and prefix",
            ask(
                "d",
                "git status; git push origin feat",
                Some(NativeScope::Shell),
                &["git status", "git push origin feat"],
                SessionCommand::Exact { outside: false },
                &[false, true],
            ),
        ),
    ]
}

#[test]
#[ignore = "writes offscreen comparison pictures of native ask cards beside Claude's cards"]
fn opencode_asks_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);

    for (theme_name, dark, pal) in [("dark", true, &DARK), ("light", false, &LIGHT)] {
        for (size_name, card_w) in [("wide", 660.0_f32), ("narrow", 340.0_f32)] {
            // 1. Permission card beside Claude's permission card.
            let mut oc_perm = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            oc_perm.set(&permission_shell_ask());
            let left = render_asks_card(&mut oc_perm, pal, card_w);
            let right = capture_claude_card(dark, card_w, true);
            let sheet = compose_side_by_side(pal, "Native permission", &left, "Claude Permission", &right);
            sheet.write_png(&dir.join(format!("permission-vs-claude-{theme_name}-{size_name}.png"))).unwrap();

            // 2. Question / Form card beside Claude's question card.
            let mut oc_form = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            oc_form.set(&[question_rich_form()]);
            let _ = render_asks_card(&mut oc_form, pal, card_w);
            // Select first option and tick first checkbox so both selected states are visible.
            for hit in [Hit::FieldOption(0, 0), Hit::FieldOption(1, 0)] {
                if let Some((r, _)) = oc_form.painted.hits.iter().find(|(_, h)| *h == hit).copied() {
                    oc_form.pointer_press(r.cx(), r.cy(), Button::Left, Mods::default(), t1);
                    oc_form.pointer_release(r.cx(), r.cy(), Button::Left, t1);
                }
            }
            let left_q = render_asks_card(&mut oc_form, pal, card_w);
            let right_q = capture_claude_card(dark, card_w, false);
            let sheet_q = compose_side_by_side(pal, "Native question", &left_q, "Claude Question", &right_q);
            sheet_q.write_png(&dir.join(format!("question-vs-claude-{theme_name}-{size_name}.png"))).unwrap();

            // 3. Other card variants: 200 resources, no-save long cmd, unavailable question, validation error.
            let mut a200 = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            a200.set(&[permission_200_resources()]);
            let c200 = render_asks_card(&mut a200, pal, card_w);

            let mut along = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            along.set(&[permission_no_save_long_cmd()]);
            let clong = render_asks_card(&mut along, pal, card_w);

            let mut aterm = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            aterm.set(&[unavailable_form()]);
            let cterm = render_asks_card(&mut aterm, pal, card_w);

            let mut aerr = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            aerr.set(&[form_validation_and_text()]);
            let _ = render_asks_card(&mut aerr, pal, card_w);
            // Trigger required-field validation error and focus text field.
            if let Some((r, _)) = aerr.painted.hits.iter().find(|(_, h)| *h == Hit::SendAnswer).copied() {
                aerr.pointer_press(r.cx(), r.cy(), Button::Left, Mods::default(), t1);
                aerr.pointer_release(r.cx(), r.cy(), Button::Left, t1);
            }
            // Tab once so keyboard focus ring shows in the picture too.
            let _ =
                aerr.key(&KeyPress { name: Some(KeyName::Tab), mods: Mods::default(), text: None, repeat: false }, t1);
            let cerr = render_asks_card(&mut aerr, pal, card_w);

            let mut change = Asks { test_clock: Some(t0), native: true, ..Default::default() };
            change.set(&[Ask::Permission(PermissionAsk {
                key: AskKey { session: "ses_1".into(), id: "edit".into(), revision: 1 },
                subagent: None,
                action: "edit".into(),
                resources: vec!["src/cache.rs".into()],
                preview: Arc::new(vec![
                    "−     let limit = 100;".into(),
                    r#"−     log("loading");"#.into(),
                    "+     let limit = 500;".into(),
                    r#"+     let path = r"cache\index";"#.into(),
                    "+     if refresh {".into(),
                    r#"+         log("refreshing");"#.into(),
                    "+         clear(path)?;".into(),
                    "+     }".into(),
                    "+     for item in items.take(limit) {".into(),
                    "+         save(path, item)?;".into(),
                    "+     }".into(),
                ]),
                save: vec![],
                message: None,
                native_scope: None,
                for_session: false,
                covers: Default::default(),
                incomplete: false,
            })]);
            let edit = render_asks_card(&mut change, pal, card_w);
            edit.0.write_png(&dir.join(format!("indented-code-{theme_name}-{size_name}.png"))).unwrap();
            let grid = compose_grid(
                pal,
                &[
                    ("Permission: 200 resources (scrollable + Show all)", c200),
                    ("Permission: no Always allow + long command", clong),
                    ("Form: unavailable question from a subagent", cterm),
                    ("Form: required validation + focus ring", cerr),
                    ("Proposed edit", edit),
                ],
            );
            grid.write_png(&dir.join(format!("other-cards-{theme_name}-{size_name}.png"))).unwrap();

            // 4. Cards that give up when nobody answers (native agent).
            let timed = |ask: Ask| {
                let mut asks = Asks { test_clock: Some(t0), native: true, ..Default::default() };
                let (session, id) = (ask.session().to_owned(), ask.id().to_owned());
                asks.set(&[ask]);
                asks.set_deadlines(&[AskDeadline { session, id, at: Some(t0 + claude_switch_agent::ANSWER_WITHIN) }]);
                render_asks_card(&mut asks, pal, card_w)
            };
            let grid = compose_grid(
                pal,
                &[
                    ("Permission nobody answers", timed(permission_no_save_long_cmd())),
                    ("Question nobody answers", timed(question_rich_form())),
                ],
            );
            grid.write_png(&dir.join(format!("timed-cards-{theme_name}-{size_name}.png"))).unwrap();
            // 5. Command cards, whose choices say what they cover.
            let cards: Vec<_> = command_scope_asks()
                .into_iter()
                .map(|(label, ask)| {
                    let mut asks = Asks { test_clock: Some(t0), native: true, ..Default::default() };
                    asks.set(&[ask]);
                    (label, render_asks_card(&mut asks, pal, card_w))
                })
                .collect();
            let grid = compose_grid(pal, &cards);
            grid.write_png(&dir.join(format!("command-scopes-{theme_name}-{size_name}.png"))).unwrap();
        }
    }
    eprintln!("Wrote native ask card comparison pictures to: {}", dir.display());
}
