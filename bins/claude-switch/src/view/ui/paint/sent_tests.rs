//! The user's own messages in Chat are rendered as the answers are when they carry Markdown
//! (owner, 2026-12-02: a pasted `[title](url)` showed raw; 2026-12-13: headings, lists, bold and
//! tables too), in a bubble as wide as their lines, while what was sent stays the message's text.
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

/// A message that is only a list number, a bullet, a heading's or a quote's mark, or a list with
/// an empty item, is shown as typed (owner, 2026-12-17: "3." showed a "3" cut off at the foot of a
/// bubble as wide as the column, read as another script's letter): the renderer draws such a mark
/// below or without the text the bubble is measured by.
#[test]
fn a_message_of_bare_markdown_marks_is_shown_whole_as_typed() {
    const REFERENCE: &str = "3";
    let scratch = crate::testing::Scratch::new("cs-sent-bare-marks");
    let dir = scratch.to_path_buf();
    let bare = ["3.", "3)", "-", "+", "#", ">", "- [ ] ", "1. a\n2."];
    let extra: Vec<Value> = bare.iter().chain([&REFERENCE]).enumerate().map(|(i, raw)| sent(i as u8, raw)).collect();
    let path = fixture(&dir, &extra);
    let (theme_dark, theme_light) = (mdshared_ui::theme::DARK, mdshared_ui::theme::LIGHT);
    for (name, pal) in [("sent-bare-dark", theme_dark), ("sent-bare-light", theme_light)] {
        let mut model = model(&path, &dir);
        let mut ui = Ui::default();
        let bmp = paint(&mut ui, &mut model, &pal, name);
        let max = ui.body.w * 0.8;
        for raw in bare {
            let row = ui
                .rows
                .iter()
                .find(|r| r.style == Style::Prompt && r.body.as_ref().is_some_and(|b| b.raw() == raw))
                .unwrap_or_else(|| panic!("{name}: {raw:?}"));
            let text = row.body.as_ref().unwrap();
            assert!(text.preview().is_none(), "{name}: {raw:?} as typed");
            assert_eq!(text.text(), raw, "{name}");
            assert!(row.geo.w < max - 40.0, "{name}: {raw:?} in a bubble of {} of {max}", row.geo.w);
            let lines = raw.lines().count() as f32;
            assert!(text.height() >= 19.0 * lines, "{name}: {raw:?} is {} tall", text.height());
        }
        // On screen the whole "3." is drawn, measured against a plain "3" in the same picture (so
        // nothing here depends on the platform's font): the 3's ink starts and ends where the plain
        // 3's does, the full stop beside it, in a text box as tall as the plain one, and the box's
        // last row is clear, so nothing is cut at the foot of the text.
        let bubble = crate::view::look::bubble(&pal);
        let ink = |raw: &str| {
            let row = ui.rows.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == raw)).unwrap();
            let top = ui.body.y + row.top - ui.offset;
            let frame = Rect::new(ui.body.x + row.geo.x, top, row.geo.w, row.h);
            assert!(frame.y >= 0.0 && frame.bottom() <= 900.0, "{name}: {raw:?} drawn on screen ({frame:?})");
            // The text box only: the bubble's rounded corners blend into the page above and below it.
            let (ty, height) = ((top + row.geo.ty).round() as u32, row.body.as_ref().unwrap().height().round() as u32);
            let (mut rows, mut right) = (Vec::new(), 0);
            for dy in 0..height {
                let line = pixels(&bmp, Rect::new(frame.x + 4.0, (ty + dy) as f32, frame.w - 8.0, 1.0));
                let inked = |c: &[u8; 3]| !near(*c, bubble, 24) && !near(*c, pal.page, 24);
                if let Some(x) = line.iter().rposition(inked) {
                    rows.push(dy);
                    right = right.max(x);
                }
            }
            assert!(!rows.is_empty(), "{name}: no ink for {raw:?} in {frame:?}");
            (rows, height, right)
        };
        let (marks, height, right) = ink("3.");
        let (plain, plain_height, plain_right) = ink(REFERENCE);
        let (first, last) = (marks[0], marks[marks.len() - 1]);
        let (plain_first, plain_last) = (plain[0], plain[plain.len() - 1]);
        let whole = first.abs_diff(plain_first) <= 1 && last.abs_diff(plain_last) <= 1;
        assert!(whole, "{name}: \"3.\" inked on rows {marks:?}, a plain 3 on {plain:?}");
        assert_eq!(height, plain_height, "{name}: \"3.\" in a text box as tall as a plain line");
        assert!(last + 1 < height, "{name}: \"3.\" cut at the foot of its text box ({marks:?} of {height})");
        assert!(right > plain_right, "{name}: the full stop beside the 3 ({right} beside {plain_right})");
    }
}

const MARKDOWN: &str = "## Plan for the **release**\n\n- check `cargo test`\n- read the *notes*\n  - then ~~skip~~ ship\n\n> Quoted: keep `pkg/__init__.py` as is\n\n| step | who |\n|---|:-:|\n| build | CI |\n| tag | me |";
const DUNDER: &str = "**Fix** pkg/__init__.py and src/**/foo";
const GLOBS: &str = "**Fix** src/**/foo and test/**/bar";

#[test]
fn sent_markdown_renders_every_block_kind_and_keeps_paths_as_typed() {
    let scratch = crate::testing::Scratch::new("cs-sent-blocks");
    let dir = scratch.to_path_buf();
    let path = fixture(&dir, &[sent(0, MARKDOWN), sent(1, DUNDER), sent(2, GLOBS)]);
    for (name, pal) in
        [("sent-blocks-dark", mdshared_ui::theme::DARK), ("sent-blocks-light", mdshared_ui::theme::LIGHT)]
    {
        let mut model = model(&path, &dir);
        let mut ui = Ui::default();
        let _bmp = paint(&mut ui, &mut model, &pal, name);
        let prompts: Vec<&Row> = ui.rows.iter().filter(|r| r.style == Style::Prompt).collect();
        let body = |text: &str| {
            let row = prompts.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == text)).expect(text);
            (*row, row.body.as_ref().unwrap())
        };
        let (row, text) = body(MARKDOWN);
        assert!(text.preview().is_some(), "{name}: rendered");
        assert!(
            text.text().starts_with("Plan for the release\ncheck cargo test\nread the notes"),
            "{name}: {:?}",
            text.text()
        );
        assert_eq!(ui.message_source(&row.id), Some(MARKDOWN), "{name}: Copy gives what was sent");
        // The quote fits its line, and the bubble holds the table's last row with its padding.
        let preview = text.preview().unwrap();
        let quote = text.text().find("Quoted").unwrap();
        let lines = preview.text_rects(quote..quote + "Quoted: keep pkg/__init__.py as is".len());
        assert!(lines.iter().all(|l| (l.y - lines[0].y).abs() < 1.0), "{name}: the quote wraps: {lines:?}");
        let me = text.text().rfind("me").unwrap();
        let last = preview.text_rects(me..me + 2)[0];
        assert!(
            last.bottom() + 6.0 <= text.height() && text.height() <= last.bottom() + 30.0,
            "{name}: {last:?} in {}",
            text.height()
        );
        // Single-word __init__ stays literal without forcing the rest of the message to plain text.
        let (row, text) = body(DUNDER);
        assert!(text.preview().is_some(), "{name}: rendered with literal __init__");
        assert_eq!(text.text().trim_end(), "Fix pkg/__init__.py and src/**/foo", "{name}");
        assert_eq!(ui.message_source(&row.id), Some(DUNDER));
        // Paired globs that CommonMark would turn into emphasis still keep the whole message plain.
        let (row, text) = body(GLOBS);
        assert!(text.preview().is_none(), "{name}: as typed");
        assert_eq!(text.text(), GLOBS, "{name}: as typed");
        assert_eq!(ui.message_source(&row.id), Some(GLOBS));
    }
}

#[test]
fn dunder_names_with_intraword_underscores_keep_their_underscores_in_the_bubble_and_copy() {
    const BARE: &str = "__init_subclass__";
    const MIXED: &str = "Use **bold**, _a_, __two words__, __bold__, __init__ and __init_subclass__";
    const MIXED_SHOWN: &str = "Use bold, a, two words, __bold__, __init__ and __init_subclass__";
    let scratch = crate::testing::Scratch::new("cs-sent-dunder-copy");
    let dir = scratch.to_path_buf();
    let path = fixture(&dir, &[sent(0, BARE), sent(1, MIXED)]);
    for (name, pal) in [("dunder-dark", mdshared_ui::theme::DARK), ("dunder-light", mdshared_ui::theme::LIGHT)] {
        let mut model = model(&path, &dir);
        let mut ui = Ui::default();
        let _bmp = paint(&mut ui, &mut model, &pal, name);
        let prompts: Vec<&Row> = ui.rows.iter().filter(|r| r.style == Style::Prompt).collect();

        // Bare single-word dunder has no other Markdown: stays plain text.
        let bare_row = prompts.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == BARE)).expect(BARE);
        let bare_body = bare_row.body.as_ref().unwrap();
        assert!(bare_body.preview().is_none(), "{name}: bare dunder stays plain");
        assert_eq!(bare_body.text(), BARE, "{name}: bare text");
        assert_eq!(bare_body.copy_range(0..BARE.len()), BARE, "{name}: bare copy");
        assert_eq!(ui.message_source(&bare_row.id), Some(BARE), "{name}: Copy message");

        // Mixed message renders the Markdown while keeping single-word __name__ runs literal.
        let mixed_row = prompts.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == MIXED)).expect(MIXED);
        let mixed_body = mixed_row.body.as_ref().unwrap();
        assert!(mixed_body.preview().is_some(), "{name}: mixed message renders as Markdown");
        assert_eq!(mixed_body.text().trim_end(), MIXED_SHOWN, "{name}: bubble text");
        for literal in ["__bold__", "__init__", "__init_subclass__"] {
            let at = mixed_body.text().find(literal).unwrap_or_else(|| panic!("{name}: missing {literal}"));
            assert_eq!(mixed_body.copy_range(at..at + literal.len()), literal, "{name}: selection copy");
        }
        assert_eq!(ui.message_source(&mixed_row.id), Some(MIXED), "{name}: Copy message");

        assert!(ui.select_everything());
        let mut copied = String::new();
        assert!(ui.copy_selection_to(|text| {
            copied = text.to_owned();
            true
        }));
        assert!(copied.contains(BARE) && copied.contains(MIXED_SHOWN), "{name}: copied {copied:?}");
    }
}
