//! The user's own messages in Chat are rendered as the answers are when they carry a web link
//! or code (owner, 2026-12-02: a pasted `[title](url)` showed raw), in a bubble as wide
//! as their lines, while what was sent stays the message's text.
use serde_json::{Value, json};

use super::quiet_tests::{fixture, model, paint};
use super::*;

const LINKED: &str = "See [the project docs](https://example.com/a(b))";
const CODED: &str = "Run `cargo test` first\nthen read the log\n\n```rust\nfn main() {}\n```";
const PLAIN: &str = "Check the caption files.";
const TAGGED: &str = "Swap <T> for `U` here";
const PATH: &str = r"C:\Users\x\.claude\my_file.json";
const GLOB: &str = "src/**/foo and test/**/bar `x`";

fn sent(sec: u8, text: &str) -> Value {
    json!({
        "timestamp": format!("2026-11-27T10:01:{sec:02}Z"), "type": "user",
        "message": {"role": "user", "content": text}
    })
}

fn pixels(bmp: &mdshared_text::Bitmap, r: Rect) -> Vec<[u8; 3]> {
    let mut out = Vec::new();
    for y in r.y.max(0.0) as u32..(r.bottom() as u32).min(bmp.height) {
        for x in r.x.max(0.0) as u32..(r.right() as u32).min(bmp.width) {
            let i = (y * bmp.width + x) as usize * 4;
            out.push([bmp.pixels[i + 2], bmp.pixels[i + 1], bmp.pixels[i]]);
        }
    }
    out
}

fn near(a: [u8; 3], b: [u8; 3], by: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= by)
}

#[test]
fn a_sent_fences_copy_button_stays_above_the_wrapped_first_line() {
    let scratch = crate::testing::Scratch::new("cs-sent-code-header");
    let command = "cargo test --workspace --all-targets -- --nocapture --test-threads=2 sending::a_message_that_was_held_back_leaves_on_time";
    for lang in ["sh", ""] {
        let raw = format!("run this:\n```{lang}\n{command}\n```");
        let path = fixture(&scratch, &[sent(0, &raw)]);
        for (name, pal) in [("dark", mdshared_ui::theme::DARK), ("light", mdshared_ui::theme::LIGHT)] {
            let mut model = model(&path, &scratch);
            let mut ui = Ui::default();
            paint(&mut ui, &mut model, &pal, &format!("sent-fence-{lang}-{name}"));
            let row = ui.rows.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == raw)).unwrap();
            let body = row.body.as_ref().unwrap();
            let preview = body.preview().unwrap();
            let button = ui
                .hits
                .iter()
                .find_map(|(r, action)| match action {
                    Action::CopyCode(code) if code.trim_end_matches('\n') == command => Some(*r),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name}/{lang}: missing Copy button"));
            let x = ui.body.x + row.geo.tx;
            let y = ui.body.y + row.top - ui.offset + row.geo.ty;
            let start = body.text().find(command).unwrap();
            let lines = preview.text_rects(start..start + command.len());
            assert!(lines.len() >= 2, "{name}/{lang}: the command should wrap");
            let first = lines[0];
            let first = Rect::new(x + first.x, y + first.y, first.w, first.h);
            assert!(intersection(button, first).is_none(), "{name}/{lang}: {button:?} over {first:?}");
            assert!(button.y >= y && button.bottom() <= y + body.code_blocks().next().unwrap().top);
            assert!(lines.iter().all(|line| line.bottom() <= body.height()), "bubble clipped the command");
            assert_eq!(body.copy_range(0..body.text().len()).trim_end(), format!("run this:\n{command}"));
        }
    }
}

#[test]
fn sent_links_and_code_render_as_in_answers_and_copy_keeps_the_sent_text() {
    let scratch = crate::testing::Scratch::new("cs-sent-markdown");
    let dir = scratch.to_path_buf();
    let extra = [sent(0, LINKED), sent(1, CODED), sent(2, TAGGED), sent(3, PATH), sent(4, GLOB)];
    let path = fixture(&dir, &extra);
    for (name, pal) in [("sent-dark", mdshared_ui::theme::DARK), ("sent-light", mdshared_ui::theme::LIGHT)] {
        let mut model = model(&path, &dir);
        let mut ui = Ui::default();
        let bmp = paint(&mut ui, &mut model, &pal, name);
        let prompts: Vec<&Row> = ui.rows.iter().filter(|r| r.style == Style::Prompt).collect();
        let body = |text: &str| {
            let row = prompts.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == text)).expect(text);
            (*row, row.body.as_ref().unwrap())
        };

        // The link shows its label; Copy message keeps the address and delimiters.
        let (linked, text) = body(LINKED);
        assert_eq!(text.text().trim_end(), "See the project docs", "{name}");
        assert_eq!(ui.message_source(&linked.id), Some(LINKED), "{name}: Copy gives what was sent");
        // Its bubble fits its line instead of the widest a bubble may be.
        let max = ui.body.w * 0.8;
        assert!(linked.geo.w < max - 40.0, "{name}: {} of {max}", linked.geo.w);
        assert!(text.height() < 30.0, "{name}: one line, {}", text.height());

        // Code and lines as typed: the line end inside the paragraph stays a line end.
        let (coded, text) = body(CODED);
        assert!(text.text().starts_with("Run cargo test first\nthen read the log"), "{name}: {:?}", text.text());
        assert_eq!(text.code_blocks().map(|b| b.code.trim_end().to_owned()).collect::<Vec<_>>(), ["fn main() {}"]);
        assert_eq!(ui.message_source(&coded.id), Some(CODED));

        // Plain text, and text that rendering would change (a tag hidden, a backslash taken by an
        // escape, stars inside a word dropped), are shown as typed: a selection copies what was sent.
        for raw in [PLAIN, TAGGED, PATH, GLOB] {
            let (row, text) = body(raw);
            assert_eq!(text.text(), raw, "{name}");
            assert_eq!(ui.message_source(&row.id), Some(raw));
        }

        // On screen: the bubble's own colour behind the rendered text, to its edges (no page-coloured
        // band from the renderer's picture), the link in the accent colour. As tall as a plain
        // bubble of one line: no room the renderer keeps under a paragraph.
        let bubble = crate::view::look::bubble(&pal);
        let (plain, _) = body(PLAIN);
        assert!((linked.h - plain.h).abs() <= 3.0, "{name}: {} beside {}", linked.h, plain.h);
        for row in [linked, coded] {
            let top = ui.body.y + row.top - ui.offset;
            let frame = Rect::new(ui.body.x + row.geo.x, top, row.geo.w, row.h);
            assert!(frame.y >= 0.0 && frame.bottom() <= 900.0, "{name}: drawn on screen ({frame:?})");
            let inside = pixels(&bmp, Rect::new(frame.x + 10.0, frame.y + 6.0, frame.w - 20.0, frame.h - 12.0));
            assert!(inside.iter().filter(|&&c| c == bubble).count() > inside.len() / 3, "{name}: the bubble's colour");
            if row.id == linked.id {
                // Text only (a code box is darker, and its glyphs' edges can touch the page's colour).
                assert!(!inside.contains(&pal.page), "{name}: no page colour inside the bubble");
            }
        }
        let top = ui.body.y + linked.top - ui.offset;
        let px = pixels(&bmp, Rect::new(ui.body.x + linked.geo.tx, top, linked.geo.tw, linked.h));
        assert!(px.iter().any(|&c| near(c, pal.accent, 40)), "{name}: the link in the accent colour");

        // Over the link, its address is what the tooltip says (its title says something else); over
        // the rest of the message, or a message with no link, nothing.
        let along = |row: &Row| {
            let y = ui.body.y + row.top - ui.offset + row.geo.ty + 10.0;
            let x0 = ui.body.x + row.geo.tx;
            (0..row.geo.tw as i32).step_by(4).map(move |dx| (x0 + dx as f32, y)).collect::<Vec<_>>()
        };
        let found: Vec<_> = along(linked).into_iter().filter_map(|(x, y)| ui.sent_link_at(x, y)).collect();
        assert!(!found.is_empty(), "{name}: the link is found under the pointer");
        assert!(found.iter().all(|(link, r)| *link == "https://example.com/a(b)" && r.w > 0.0), "{name}");
        let (x, y) = along(linked)[1];
        assert!(ui.sent_link_at(x, y).is_none(), "{name}: \"See\" is not the link");
        assert!(along(coded).into_iter().all(|(x, y)| ui.sent_link_at(x, y).is_none()), "{name}");
    }
}
