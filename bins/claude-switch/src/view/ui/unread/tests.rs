//! The "Unread since" line per chat: what arrived while away, the scroll rule, and the line going
//! with the tab.
use std::time::Instant;

use claude_switch_core::transcript::{Item, ItemId, ItemKind, ToolState};
use mdshared_app::fmt::Civil;
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::theme::DARK;

use super::super::Ui;
use super::super::rows::Id;
use super::*;

const W: f32 = 640.0;

fn id(n: u64) -> ItemId {
    ItemId { offset: n * 100, block: 0 }
}

fn stamp(minute: u32) -> Option<String> {
    Some(format!("2026-12-17T19:{minute:02}:00Z"))
}

fn prompt(text: &str, minute: u32) -> Item {
    Item {
        timestamp: stamp(minute),
        kind: ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        },
    }
}

fn answer(text: &str, minute: u32) -> Item {
    Item { timestamp: stamp(minute), kind: ItemKind::Assistant { markdown: text.into(), thought: false } }
}

fn tool(minute: u32) -> Item {
    Item {
        timestamp: stamp(minute),
        kind: ItemKind::Tool {
            id: format!("call-{minute}"),
            name: "Bash".into(),
            summary: "cargo test".into(),
            file_path: None,
            state: ToolState::Ok,
            duration_ms: Some(1200),
            pictures: Vec::new(),
            subagent: None,
            card: None,
            denial: None,
        },
    }
}

/// A conversation of `n` exchanges, ids 1 to 2n, the user's on the odd ones.
fn conversation(n: u64) -> Model {
    let mut m = Model::in_memory();
    m.set_items((1..=n).flat_map(|i| {
        [
            (id(2 * i - 1), prompt(&format!("Question {i}"), 0)),
            (id(2 * i), answer(&format!("Answer {i}: {}", "words to wrap ".repeat(8)), 1)),
        ]
    }));
    m
}

/// Just after the newest entry: where the conversation ends now, left out.
fn end(m: &Model) -> Option<ItemId> {
    m.items.keys().next_back().map(|id| ItemId { offset: id.offset, block: id.block + 1 })
}

fn chat() -> Ui {
    let mut ui = Ui::default();
    ui.set_chat(true);
    ui
}

fn draw_on(ui: &mut Ui, m: &mut Model, h: f32) -> Bitmap {
    let (mut gfx, mut bitmap) = (Gfx::new(), Bitmap::new(W as u32, h as u32));
    let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
    ui.draw(&mut p, &DARK, Rect::new(0.0, 0.0, W, h), m, (-1.0, -1.0), Instant::now(), false);
    bitmap
}

fn draw(ui: &mut Ui, m: &mut Model) {
    draw_on(ui, m, 400.0);
}

fn top_of(ui: &Ui, item: ItemId) -> f32 {
    let row = ui.rows.iter().find(|r| matches!(r.id, Id::Message(i) | Id::Tool(i) | Id::Group(i) if i == item));
    row.expect("the row is laid out").top
}

fn expected_label(minute: u32) -> String {
    let secs = timestamp_ms(stamp(minute).as_deref().unwrap()).unwrap() / 1000;
    let today = crate::local_clock::at((crate::list::now_ms() / 1000) as i64);
    label(crate::local_clock::at(secs), today)
}

#[test]
fn the_label_reads_as_the_messages_own_times() {
    let at = |s: &str| Civil::from_unix(timestamp_ms(s).unwrap() / 1000, 0);
    let today = at("2026-12-17T23:00:00Z");
    assert_eq!(label(at("2026-12-17T20:41:09Z"), today), "Unread since 20:41");
    assert_eq!(label(at("2026-12-16T20:41:00Z"), today), "Unread since 2026-12-16 20:41");
}

#[test]
fn entries_that_arrived_while_away_get_the_line_above_the_first() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    // Away: an answer goes on into a command, then answers again.
    m.upsert_item(id(3), answer("Looking at the cache now.", 41));
    m.upsert_item(id(4), tool(42));
    m.upsert_item(id(5), answer("Done.", 43));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(41).as_str()));
    let line = ui.unread_top().unwrap();
    assert_eq!(line + UNREAD_H, top_of(&ui, id(3)), "the line sits right above the first new row");
    assert!(line > top_of(&ui, id(2)), "and below what was seen");
}

#[test]
fn nothing_new_no_line_and_a_quick_switch_back_drops_it() {
    let mut m = conversation(2);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None, "nothing arrived");

    ui.tab_left(&m, 0);
    m.upsert_item(id(5), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    // Back and forth at once: the visit ends, and nothing came in the moment away.
    ui.tab_left(&m, 0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn the_users_own_messages_never_carry_the_line() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    // A message queued before leaving reached the conversation while away.
    m.upsert_item(id(3), prompt("And the tests?", 30));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None, "only the user's own message is new");

    ui.tab_left(&m, 0);
    m.upsert_item(id(4), answer("They pass.", 31));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(31).as_str()));
    assert_eq!(ui.unread_top().unwrap() + UNREAD_H, top_of(&ui, id(4)));
}

#[test]
fn a_reply_streaming_on_arrival_keeps_the_line_and_later_entries_do_not_move_it() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    m.upsert_item(id(3), answer("Work", 12));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    let first = ui.unread_label().map(str::to_owned);
    assert_eq!(first.as_deref(), Some(expected_label(12).as_str()));
    // It goes on streaming, and more comes while the tab shows: seen as it comes.
    m.upsert_item(id(3), answer("Working through the cache and its tests.", 12));
    m.upsert_item(ItemId { offset: id(3).offset, block: 1 }, answer("Second part.", 13));
    m.upsert_item(id(4), tool(14));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label().map(str::to_owned), first);
    assert_eq!(ui.unread_top().unwrap() + UNREAD_H, top_of(&ui, id(3)));
}

#[test]
fn entries_read_after_arrival_count_only_up_to_where_the_conversation_ended() {
    // A Claude tab reads its transcript only while it shows: what was written while away comes a
    // poll after the switch, bounded by the file's end at the switch.
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    ui.tab_shown(&m, Some(id(4)));
    draw(&mut ui, &mut m);
    assert!(ui.unread.pending() && ui.unread_label().is_none(), "nothing read yet");
    m.upsert_item(id(3), answer("Written while away.", 50));
    m.upsert_item(id(4), answer("Written after the switch.", 51));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(50).as_str()));

    // Nothing written while away: what is written once the tab shows is not unread.
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    ui.tab_shown(&m, Some(id(3)));
    m.upsert_item(id(3), answer("Seen as it came.", 52));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn a_tab_never_shown_and_a_conversation_read_afresh_get_no_line() {
    let mut m = conversation(1);
    let mut ui = chat();
    // Never left: what it held before it was first shown is not known to be unread.
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);

    // Read afresh while away (a new reader): its entries may be numbered anew.
    ui.tab_left(&m, 0);
    m.upsert_item(id(3), answer("New.", 5));
    m.generation += 1;
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);

    // Read afresh while shown: the line goes.
    ui.tab_left(&m, 0);
    m.upsert_item(id(4), answer("Newer.", 6));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    m.generation += 1;
    m.revision += 1;
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);

    // An OpenCode chat whose entries were numbered again forgets the line and what was seen.
    ui.tab_left(&m, 0);
    m.upsert_item(id(5), answer("Newest.", 7));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    ui.forget_unread();
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn a_line_whose_row_is_gone_goes_rather_than_jump() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    m.upsert_item(id(3), answer("First new.", 20));
    m.upsert_item(id(4), answer("Second new.", 21));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_top().unwrap() + UNREAD_H, top_of(&ui, id(3)));
    m.remove_item(id(3));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None, "not moved onto the second new row");
}

#[test]
fn the_line_goes_when_the_tab_is_left() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    m.upsert_item(id(3), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    let with = top_of(&ui, id(3));
    ui.tab_left(&m, 0);
    assert_eq!(ui.unread_label(), None);
    draw(&mut ui, &mut m);
    assert_eq!(top_of(&ui, id(3)), with - UNREAD_H, "its room goes with it");
}

#[test]
fn a_tab_that_followed_the_end_opens_at_the_line() {
    let mut m = conversation(2);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    assert!(ui.follow.active());
    ui.tab_left(&m, 0);
    for i in 5..=16 {
        m.upsert_item(id(i), answer(&format!("While away {i}: {}", "more words ".repeat(12)), 30));
    }
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    let line = ui.unread_top().unwrap();
    assert!(ui.max > line, "more arrived than the view holds");
    assert_eq!(ui.offset, line - ABOVE, "the line near the top of the view");
    assert!(!ui.follow.active(), "the end is not followed past the unread");
    draw(&mut ui, &mut m);
    assert_eq!(ui.offset, line - ABOVE, "once: the next frames leave it there");
}

#[test]
fn a_tab_that_followed_the_end_and_got_little_stays_at_the_end() {
    let mut m = conversation(6);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    m.upsert_item(id(13), answer("Short.", 30));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    assert!(ui.follow.active() && ui.offset == ui.max, "the end shows the line");
    assert!(ui.unread_top().unwrap() >= ui.offset);
}

#[test]
fn a_tab_scrolled_back_keeps_its_place() {
    let mut m = conversation(8);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    // The owner scrolled up to read the second answer.
    let reading = top_of(&ui, id(4));
    ui.follow.pause();
    ui.offset = reading;
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    for i in 17..=20 {
        m.upsert_item(id(i), answer("While away.", 30));
    }
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some(), "the line is there, where it falls");
    assert_eq!(ui.offset, reading, "the same place");
    assert!(!ui.follow.active());
}

#[test]
fn the_line_is_drawn_as_the_handover_line_is() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(&m, 0);
    m.upsert_item(id(3), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    let bitmap = draw_on(&mut ui, &mut m, 400.0);
    let body = ui.shown_body();
    let cy = body.y + ui.unread_top().unwrap() - ui.offset + UNREAD_H / 2.0;
    let pixel = |x: f32, y: f32| {
        let at = (y as usize * bitmap.width as usize + x as usize) * 4;
        [bitmap.pixels[at + 2], bitmap.pixels[at + 1], bitmap.pixels[at]]
    };
    let near = |c: [u8; 3], want: [u8; 3]| c.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 24);
    let page = DARK.page;
    let hairline =
        |x: f32| (-1..=1).any(|d| near(pixel(x, cy + d as f32), DARK.line) && pixel(x, cy + d as f32) != page);
    assert!(hairline(body.x + 4.0) && hairline(body.right() - 4.0), "hairlines at both ends");
    let words = (body.cx() as i32 - 40..body.cx() as i32 + 40).any(|x| {
        (-5..=5).any(|d| near(pixel(x as f32, cy + d as f32), DARK.muted) && pixel(x as f32, cy + d as f32) != page)
    });
    assert!(words, "the words in the middle, muted");
    assert!(!hairline(body.cx()), "no hairline through the words");
}

#[test]
fn a_claude_tab_counts_what_its_transcript_got_before_the_switch() {
    use std::io::Write;
    use std::time::Duration;
    let record = |kind: &str, text: &str, minute: u32| {
        let message = if kind == "user" {
            serde_json::json!({"role": "user", "content": text})
        } else {
            serde_json::json!({"content": [{"type": "text", "text": text}]})
        };
        let at = stamp(minute).unwrap();
        format!("{}\n", serde_json::json!({"type": kind, "message": message, "timestamp": at}))
    };
    let append = |file: &std::path::Path, line: String| {
        std::fs::OpenOptions::new().append(true).open(file).unwrap().write_all(line.as_bytes()).unwrap();
    };
    let catch_up = |pane: &mut crate::view::Pane, items: usize| {
        let until = Instant::now() + Duration::from_secs(5);
        while pane.model.items.len() < items {
            pane.model.poll();
            pane.model.collect();
            assert!(Instant::now() < until, "the transcript was not read");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let scratch = crate::testing::Scratch::created("cs-unread-claude");
    let file = scratch.join("session.jsonl");
    std::fs::write(&file, record("user", "Look at the cache.", 0) + &record("assistant", "Looking.", 1)).unwrap();
    let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_path_buf());
    pane.verified_path = Some(file.clone());
    pane.ui.set_chat(true);
    catch_up(&mut pane, 2);
    draw(&mut pane.ui, &mut pane.model);
    pane.unread_left(0);
    // Written while another tab showed, then once this one shows again.
    append(&file, record("assistant", "Found it while you were away.", 41));
    let away = pane.model.items.keys().next_back().unwrap().offset + 1;
    pane.unread_shown();
    append(&file, record("assistant", "Written after the switch.", 45));
    catch_up(&mut pane, 4);
    draw(&mut pane.ui, &mut pane.model);
    let first = *pane.model.items.keys().find(|id| id.offset >= away).unwrap();
    assert_eq!(pane.ui.unread_label(), Some(expected_label(41).as_str()));
    assert_eq!(pane.ui.unread_top().unwrap() + UNREAD_H, top_of(&pane.ui, first));
}
