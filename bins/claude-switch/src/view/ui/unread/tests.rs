//! The "Unread since" line per chat: what arrived while away, the scroll rule, and the line going
//! with the tab.
use std::time::Instant;

use claude_switch_core::transcript::{Item, ItemId, ItemKind, ToolState};
use mdshared_app::fmt::Civil;
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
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

/// "Now" for every Ui here, just after the newest stamp: the line's words never follow the wall
/// clock (a run past midnight added the date and moved the words under the pixel looked at).
fn now() -> i64 {
    timestamp_ms("2026-12-17T19:59:00Z").unwrap() / 1000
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
    ui.unread.now = Some(now());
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
    label(crate::local_clock::at(secs), crate::local_clock::at(now()))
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
    ui.tab_left(0);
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
    ui.tab_left(0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None, "nothing arrived");

    ui.tab_left(0);
    m.upsert_item(id(5), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    // Back and forth at once: the visit ends, and nothing came in the moment away.
    ui.tab_left(0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn the_users_own_messages_never_carry_the_line() {
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(0);
    // A message queued before leaving reached the conversation while away.
    m.upsert_item(id(3), prompt("And the tests?", 30));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None, "only the user's own message is new");

    ui.tab_left(0);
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
    ui.tab_left(0);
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
    ui.tab_left(0);
    ui.tab_shown(&m, Some(id(4)));
    draw(&mut ui, &mut m);
    assert!(matches!(ui.unread.state, State::Pending { .. }) && ui.unread_label().is_none(), "nothing read yet");
    m.upsert_item(id(3), answer("Written while away.", 50));
    m.upsert_item(id(4), answer("Written after the switch.", 51));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(50).as_str()));

    // Nothing written while away: what is written once the tab shows is not unread.
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(0);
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
    ui.tab_left(0);
    m.upsert_item(id(3), answer("New.", 5));
    m.generation += 1;
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);

    // Read afresh while shown: the line goes.
    ui.tab_left(0);
    m.upsert_item(id(4), answer("Newer.", 6));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
    m.generation += 1;
    m.revision += 1;
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);

    // An OpenCode chat whose entries were numbered again forgets the line and what was seen.
    ui.tab_left(0);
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
    ui.tab_left(0);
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
    ui.tab_left(0);
    m.upsert_item(id(3), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    let with = top_of(&ui, id(3));
    ui.tab_left(0);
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
    ui.tab_left(0);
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
    ui.tab_left(0);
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
    ui.tab_left(0);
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
    ui.tab_left(0);
    m.upsert_item(id(3), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    let bitmap = draw_on(&mut ui, &mut m, 400.0);
    let body = ui.shown_body();
    let cy = body.y + ui.unread_top().unwrap() - ui.offset + UNREAD_H / 2.0;
    let pixel = |b: &Bitmap, x: f32, y: f32| {
        let at = (y as usize * b.width as usize + x as usize) * 4;
        [b.pixels[at + 2], b.pixels[at + 1], b.pixels[at]]
    };
    let near = |c: [u8; 3], want: [u8; 3]| c.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 24);
    let page = DARK.page;
    let hairline = |x: f32| {
        (-1..=1).any(|d| near(pixel(&bitmap, x, cy + d as f32), DARK.line) && pixel(&bitmap, x, cy + d as f32) != page)
    };
    assert!(hairline(body.x + 4.0) && hairline(body.right() - 4.0), "hairlines at both ends");
    let words = (body.cx() as i32 - 40..body.cx() as i32 + 40).any(|x| {
        (-5..=5).any(|d| {
            near(pixel(&bitmap, x as f32, cy + d as f32), DARK.muted) && pixel(&bitmap, x as f32, cy + d as f32) != page
        })
    });
    assert!(words, "the words in the middle, muted");

    // The words alone on a bare page, where the line puts them. Across their measured extent and
    // the gap beside it, the line's rows are exactly that: no hairline runs through the words.
    // (One pixel at the centre was a glyph's edge for some labels, which reads as a hairline.)
    let label = ui.unread_label().unwrap().to_owned();
    let (mut gfx, mut alone) = (Gfx::new(), Bitmap::new(W as u32, 400));
    let (x, text) = {
        let mut p = Painter::new(&mut alone, &mut gfx, 1.0);
        p.fill(Rect::new(0.0, 0.0, W, 400.0), page);
        let (x, text) = span(&mut p, body, &label);
        p.text(Face::Ui, 12.0, x, cy, &label, DARK.muted, text);
        (x, text)
    };
    assert!(hairline(x - 10.0) && hairline(x + text + 10.0), "the hairlines run up to the words' gap");
    let columns = (x - 8.0).ceil() as i32 + 1..(x + text + 8.0).floor() as i32 - 1;
    assert!(columns.len() > 40, "the words take room: {columns:?}");
    for col in columns {
        for d in -2..=2 {
            let (at_x, at_y) = (col as f32, cy + d as f32);
            assert_eq!(
                pixel(&bitmap, at_x, at_y),
                pixel(&alone, at_x, at_y),
                "no hairline through the words ({label:?}, column {col}, row {d:+})"
            );
        }
    }
}

#[test]
fn the_line_says_the_date_only_for_an_entry_from_another_day() {
    // The entry at 19:20 UTC: a minute later is the same local date in every zone, two days later
    // never is.
    let entry = timestamp_ms(stamp(20).as_deref().unwrap()).unwrap() / 1000;
    for (when, dated) in [(entry + 60, false), (entry + 2 * 86_400, true)] {
        let mut m = conversation(1);
        let mut ui = chat();
        ui.unread.now = Some(when);
        draw(&mut ui, &mut m);
        ui.tab_left(0);
        m.upsert_item(id(3), answer("New.", 20));
        ui.tab_shown(&m, end(&m));
        draw(&mut ui, &mut m);
        let want = label(crate::local_clock::at(entry), crate::local_clock::at(when));
        assert_eq!(ui.unread_label(), Some(want.as_str()));
        let date = crate::local_clock::at(entry);
        let day = format!("{:04}-{:02}-{:02}", date.year, date.month, date.day);
        assert_eq!(want.contains(&day), dated, "{want}");
    }
}

/// A Claude tab's transcript, read by the real worker.
struct Claude {
    _scratch: crate::testing::Scratch,
    file: std::path::PathBuf,
    pane: crate::view::Pane,
}

fn record(kind: &str, text: &str, minute: u32) -> String {
    let message = if kind == "user" {
        serde_json::json!({"role": "user", "content": text})
    } else {
        serde_json::json!({"content": [{"type": "text", "text": text}]})
    };
    format!("{}\n", serde_json::json!({"type": kind, "message": message, "timestamp": stamp(minute).unwrap()}))
}

impl Claude {
    fn new(tag: &str, lines: &str) -> Self {
        let scratch = crate::testing::Scratch::created(tag);
        let file = scratch.join("session.jsonl");
        std::fs::write(&file, lines).unwrap();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let mut pane = app.new_session_pane(crate::view::model::Source::File(file.clone()), scratch.to_path_buf());
        pane.verified_path = Some(file.clone());
        pane.ui.set_chat(true);
        pane.ui.unread.now = Some(now());
        Self { _scratch: scratch, file, pane }
    }

    fn append(&self, lines: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&self.file).unwrap().write_all(lines.as_bytes()).unwrap();
    }

    /// Polls until the model holds `items` entries.
    fn read(&mut self, items: usize) {
        let until = Instant::now() + std::time::Duration::from_secs(5);
        while self.pane.model.items.len() < items {
            self.pane.model.poll();
            self.pane.model.collect();
            assert!(Instant::now() < until, "the transcript was not read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn draw(&mut self) {
        draw(&mut self.pane.ui, &mut self.pane.model);
    }
}

fn long(i: u32) -> String {
    format!("While away {i}: {}", "more words to wrap ".repeat(14))
}

#[test]
fn a_claude_tab_counts_what_its_transcript_got_before_the_switch() {
    let mut c = Claude::new(
        "cs-unread-claude",
        &(record("user", "Look at the cache.", 0) + &record("assistant", "Looking.", 1)),
    );
    c.read(2);
    c.draw();
    c.pane.unread_left(0);
    // Written while another tab showed, then once this one shows again.
    let away = std::fs::metadata(&c.file).unwrap().len();
    c.append(&record("assistant", "Found it while you were away.", 41));
    c.pane.unread_shown();
    c.append(&record("assistant", "Written after the switch.", 45));
    c.read(4);
    c.draw();
    let first = *c.pane.model.items.keys().find(|id| id.offset >= away).unwrap();
    assert_eq!(c.pane.ui.unread_label(), Some(expected_label(41).as_str()));
    assert_eq!(c.pane.ui.unread_top().unwrap() + UNREAD_H, top_of(&c.pane.ui, first));
}

#[test]
fn a_claude_tab_read_in_part_while_hidden_opens_at_the_line_once_all_is_read() {
    // Review 2: a hidden tab's transcript is read now and then (`goal::refresh_for_memory`). One
    // short answer was read while away and screens more are still to read when the tab shows.
    let mut c = Claude::new("cs-unread-partial", &(record("user", "Go on.", 0) + &record("assistant", "On it.", 1)));
    c.read(2);
    c.draw();
    c.pane.unread_left(0);
    c.append(&record("assistant", "Short.", 30));
    c.read(3);
    for i in 0..12 {
        c.append(&record("assistant", &long(i), 31));
    }
    c.pane.unread_shown();
    c.draw();
    let line = c.pane.ui.unread_top().expect("placed on what was read");
    assert!(c.pane.ui.follow.active(), "the end shows the line for now");
    c.read(15);
    c.draw();
    assert_eq!(c.pane.ui.offset, line - ABOVE, "once all is read, at the line");
    assert!(!c.pane.ui.follow.active());
}

#[test]
fn scrolling_while_a_claude_tab_catches_up_cancels_the_jump_to_the_line() {
    // Review 8: the owner scrolls up and back to the end before the rest is read.
    let mut c = Claude::new("cs-unread-scrolled", &(record("user", "Go on.", 0) + &record("assistant", "On it.", 1)));
    c.read(2);
    c.draw();
    c.pane.unread_left(0);
    c.append(&record("assistant", "Short.", 30));
    c.read(3);
    for i in 0..12 {
        c.append(&record("assistant", &long(i), 31));
    }
    c.pane.unread_shown();
    c.draw();
    assert!(c.pane.ui.unread_top().is_some());
    c.pane.ui.wheel(10.0, 100.0, 40.0);
    c.pane.ui.wheel(10.0, 100.0, -100_000.0);
    assert!(c.pane.ui.follow.active(), "back at the end");
    c.read(15);
    c.draw();
    assert_eq!(c.pane.ui.offset, c.pane.ui.max, "the owner's choice stands");
}

#[test]
fn steps_a_run_on_screen_grew_by_never_carry_the_line() {
    // Review 1: open or folded, in the timeline and in OpenCode's compact one.
    for compact in [false, true] {
        for open in [true, false] {
            let mut m = Model::in_memory();
            m.set_items([(id(1), prompt("Build it.", 0)), (id(2), tool(1)), (id(3), tool(2))]);
            if compact {
                m.compact = Some(Default::default());
            }
            let mut ui = chat();
            if open {
                ui.expanded.insert(id(2));
            }
            draw(&mut ui, &mut m);
            ui.tab_left(0);
            m.upsert_item(id(4), tool(3));
            ui.tab_shown(&m, end(&m));
            draw(&mut ui, &mut m);
            assert_eq!(ui.unread_label(), None, "compact {compact}, open {open}");
            // Opened after coming back: still nothing.
            ui.expanded.insert(id(2));
            ui.relayout = true;
            draw(&mut ui, &mut m);
            assert_eq!(ui.unread_label(), None, "compact {compact}, opened later");
            // A new row after the run does carry it.
            ui.tab_left(0);
            m.upsert_item(id(5), answer("Built.", 4));
            ui.tab_shown(&m, end(&m));
            draw(&mut ui, &mut m);
            assert_eq!(ui.unread_label(), Some(expected_label(4).as_str()), "compact {compact}");
        }
    }
}

#[test]
fn history_read_in_after_a_view_still_loading_is_not_unread() {
    // Review 3: an OpenCode chat left while its history was still coming.
    let mut m = Model::in_memory();
    let mut ui = chat();
    ui.set_unread_ready(false);
    draw(&mut ui, &mut m);
    ui.tab_left(0);
    m.set_items([(id(1), prompt("Old question.", 0)), (id(2), answer("Old answer.", 1))]);
    ui.set_unread_ready(true);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn what_came_after_the_last_frame_is_unread() {
    // Review 4: a hidden chat's update between the last frame drawn and the switch.
    let mut m = conversation(1);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    m.upsert_item(id(3), answer("Came before the switch, never drawn.", 9));
    ui.tab_left(0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(9).as_str()));
}

#[test]
fn a_subagents_conversation_gets_no_line() {
    // Review 6.
    let mut m = conversation(1);
    m.agent = Some("child".into());
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(0);
    m.upsert_item(id(3), answer("The child went on.", 20));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn earlier_history_loaded_after_coming_back_is_not_unread() {
    // Review 7: the tail held nothing to show, and Load earlier brings the history in.
    let mut m = Model::in_memory();
    m.has_earlier = true;
    let mut ui = chat();
    draw(&mut ui, &mut m);
    ui.tab_left(0);
    ui.tab_shown(&m, Some(id(10)));
    m.set_items([(id(1), prompt("Old question.", 0)), (id(2), answer("Old answer.", 1))]);
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), None);
}

#[test]
fn coming_back_keeps_the_shaped_text() {
    // Review 9: no new text layout for a tab switch.
    let mut m = conversation(3);
    let mut ui = chat();
    draw(&mut ui, &mut m);
    let laid = ui.rows_gen;
    ui.tab_left(0);
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.rows_gen, laid, "nothing arrived: not laid out again");
    ui.tab_left(0);
    m.upsert_item(id(7), answer("New.", 20));
    ui.tab_shown(&m, end(&m));
    assert!(ui.cache.is_some(), "the shaped text stays for the next layout");
    draw(&mut ui, &mut m);
    assert!(ui.unread_label().is_some());
}

#[test]
fn the_line_says_its_date_after_midnight() {
    // Review 10.
    let secs = timestamp_ms("2026-12-17T12:00:00Z").unwrap() / 1000;
    let (today, midnight) = words(secs, secs);
    let mut unread = Unread {
        state: State::Placed {
            generation: 0,
            agent: None,
            before: id(2),
            row: id(1),
            secs,
            label: today.clone(),
            until: midnight,
            top: Some(0.0),
        },
        ..Unread::default()
    };
    assert!(!today.contains('-'), "{today}");
    assert_eq!(unread.label(midnight - 1), Some(today.as_str()));
    let next = unread.label(midnight).unwrap().to_owned();
    assert!(next.starts_with("Unread since ") && next.contains('-'), "{next}");
}

#[test]
fn a_reconnect_that_changes_nothing_keeps_what_was_seen() {
    // Re-check 3: a status-only reconnect, the same history after it.
    let mut m = conversation(1);
    let mut ui = chat();
    ui.set_unread_ready(true);
    draw(&mut ui, &mut m);
    ui.set_unread_ready(false);
    draw(&mut ui, &mut m);
    ui.set_unread_ready(true);
    draw(&mut ui, &mut m);
    ui.tab_left(0);
    m.upsert_item(id(3), answer("After the reconnect.", 33));
    ui.tab_shown(&m, end(&m));
    draw(&mut ui, &mut m);
    assert_eq!(ui.unread_label(), Some(expected_label(33).as_str()));
}

#[test]
fn a_record_still_being_written_at_the_switch_does_not_keep_the_jump_waiting() {
    // Re-check 4: the transcript ended inside a record when the tab was shown, and its writer
    // stalls there.
    let mut c = Claude::new("cs-unread-stalled", &(record("user", "Go on.", 0) + &record("assistant", "On it.", 1)));
    c.read(2);
    c.draw();
    c.pane.unread_left(0);
    c.append(&record("assistant", "Short.", 30));
    let partial = record("assistant", "Half written", 31);
    c.append(&partial[..partial.len() / 2]);
    c.pane.unread_shown();
    c.read(3);
    c.draw();
    assert!(c.pane.ui.unread_label().is_some());
    let until = Instant::now() + std::time::Duration::from_secs(5);
    while c.pane.model.read_through() != Some(std::fs::metadata(&c.file).unwrap().len()) {
        c.pane.model.poll();
        c.pane.model.collect();
        assert!(Instant::now() < until, "the partial record was not looked at");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    c.draw();
    assert!(!c.pane.ui.unread.scroll, "the end shows the line and all that was there is read");
}

#[test]
fn the_next_day_starts_at_the_zones_own_midnight() {
    // Re-check 5: a day of 23 hours (+01:00 to +02:00 at 01:00 UTC) and one of 25.
    let at = |s: &str| timestamp_ms(s).unwrap() / 1000;
    let spring = at("2026-03-29T01:00:00Z");
    let zone = |t: i64| Civil::from_unix(t, if t < spring { 60 } else { 120 });
    assert_eq!(next_day(at("2026-03-29T00:30:00Z"), zone), at("2026-03-29T22:00:00Z"));
    let autumn = at("2026-10-25T01:00:00Z");
    let zone = |t: i64| Civil::from_unix(t, if t < autumn { 120 } else { 60 });
    assert_eq!(next_day(at("2026-10-24T22:30:00Z"), zone), at("2026-10-25T23:00:00Z"));
    let plain = |t: i64| Civil::from_unix(t, 0);
    assert_eq!(next_day(at("2026-12-17T20:41:00Z"), plain), at("2026-12-18T00:00:00Z"));
}
