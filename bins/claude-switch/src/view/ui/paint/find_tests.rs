//! Find over the conversation in Chat (matches counted across rows, next and previous round, a
//! match scrolled into view, a search that waits while typing in a long conversation) and Copy on
//! answers (every answer has it; a selection across a list copies its Markdown).
use std::time::{Duration, Instant};

use mdshared_text::Bitmap;
use mdshared_ui::gfx::Gfx;
use serde_json::{Value, json};

use super::quiet_tests::{fixture, model, paint};
use super::*;

const LIST: &str = "Intro line\n\n- **First:** one\n- Second: two\n- Third: three\n\nOutro line";

pub(super) fn say(sec: u8, role: &str, content: Value) -> Value {
    json!({
        "timestamp": format!("2026-11-27T10:02:{sec:02}Z"), "type": role,
        "message": {"role": role, "content": content}
    })
}

pub(super) fn type_query(ui: &mut Ui, query: &str, now: Instant) {
    let find = ui.find_mut().unwrap();
    find.field.select_all();
    find.field.insert(query);
    ui.find_edited(now);
}

/// A frame at 900 px with the pointer at `mouse`.
fn draw(ui: &mut Ui, model: &mut Model, mouse: (f32, f32), now: Instant) {
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(900, 900));
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    ui.set_chat(true);
    ui.draw(&mut p, &mdshared_ui::theme::DARK, Rect::new(0.0, 0.0, 900.0, 900.0), model, mouse, now, false);
}

#[test]
fn matches_are_counted_across_rows_step_round_and_are_not_searched_again_for_nothing() {
    let scratch = crate::testing::Scratch::new("cs-find-count");
    let path = fixture(&scratch, &[]);
    let mut model = model(&path, &scratch);
    let mut ui = Ui::default();
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "find-count");
    ui.find_open();
    type_query(&mut ui, "CAPTION", Instant::now());
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "find-count");
    // The prompt "caption files" and the answer "The captions are fine."
    assert_eq!(ui.find_matches(), 2);
    let count = |ui: &Ui| ui.find().unwrap().count();
    assert_eq!(count(&ui), "2 of 2", "the last match above the foot of the view, as in the terminal");
    let now = Instant::now();
    for (up, expect) in [(false, "1 of 2"), (false, "2 of 2"), (true, "1 of 2"), (true, "2 of 2")] {
        ui.find_step(up, now);
        assert_eq!(count(&ui), expect);
    }
    // Nothing changed: the same frame again does not search again.
    let searched = ui.find_state().0;
    assert!(searched.is_some());
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "find-count");
    assert_eq!(ui.find_state().0, searched);
    // Whole-text matches: a word in one row only.
    type_query(&mut ui, "plates", Instant::now());
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "find-count");
    assert_eq!(ui.find_matches(), 2, "two answers say plates");
    type_query(&mut ui, "nothing like this", Instant::now());
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "find-count");
    assert_eq!(ui.find().unwrap().count(), "No results");
    ui.find_close();
    assert!(ui.find().is_none());
}

#[test]
fn the_current_match_is_scrolled_into_view_and_a_long_conversation_waits_for_the_typing() {
    let demo = crate::demo::Transcript::new_long_reply().unwrap();
    let mut model = model(demo.path(), demo.cwd());
    let mut ui = Ui::default();
    let now = Instant::now();
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    assert!(ui.offset > 0.0 && ui.offset == ui.max, "the conversation follows its end");
    ui.find_open();
    ui.find_small_limit(100);
    type_query(&mut ui, "counters", now);
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    assert_eq!(ui.find_matches(), 0, "typing in a long conversation waits");
    assert_eq!(ui.find_state().1, Some(now + super::super::find::TYPING));
    draw(&mut ui, &mut model, (-1.0, -1.0), now + Duration::from_millis(200));
    assert_eq!(ui.find_matches(), 45);
    let shown = |ui: &Ui| {
        let hit = ui.find().unwrap().current().unwrap();
        let row = &ui.rows[hit.start.line as usize];
        let rect = row.body.as_ref().unwrap().text_rects(hit.start.col..hit.end.col)[0];
        let y = row.top + row.geo.ty + rect.y;
        y >= ui.offset && y + rect.h <= ui.offset + ui.body.h
    };
    assert!(shown(&ui));
    assert_eq!(ui.find().unwrap().count(), "45 of 45");
    // Round to the first match, far above: the view moves to it.
    ui.find_step(false, now);
    assert_eq!(ui.find().unwrap().count(), "1 of 45");
    assert!(shown(&ui));
    assert!(ui.offset < ui.max, "scrolled up to the match");
    draw(&mut ui, &mut model, (-1.0, -1.0), now + Duration::from_millis(300));
    assert!(shown(&ui), "and it stays there");
    // And back to the last one.
    ui.find_step(true, now);
    assert_eq!(ui.find().unwrap().count(), "45 of 45");
    assert!(shown(&ui));
}

#[test]
fn every_answer_has_copy_and_a_selection_across_a_list_copies_its_markdown() {
    let scratch = crate::testing::Scratch::new("cs-copy-list");
    let extra = [
        say(0, "user", json!("Which options are there?")),
        say(1, "assistant", json!(LIST)),
        say(2, "assistant", json!([{"type":"tool_use", "id":"x1", "name":"Read", "input":{"file_path":"a.md"}}])),
        say(3, "user", json!([{"type":"tool_result", "tool_use_id":"x1", "content":"ok", "is_error":false}])),
        say(4, "assistant", json!("That is the whole list.")),
    ];
    let path = fixture(&scratch, &extra);
    let mut model = model(&path, &scratch);
    let mut ui = Ui::default();
    paint(&mut ui, &mut model, &mdshared_ui::theme::DARK, "copy-list");
    let row = ui.rows.iter().find(|r| r.body.as_ref().is_some_and(|b| b.raw() == LIST)).unwrap();
    let id = match row.id {
        Id::Message(id) => id,
        _ => unreachable!("an answer"),
    };
    assert!(row.actions.is_some(), "an answer in the middle of a turn has buttons too");
    let copies = |ui: &Ui| ui.hits.iter().filter(|(_, a)| *a == Action::CopyMessage(id)).count();
    assert_eq!(copies(&ui), 0, "its buttons show while the pointer is over it");
    let (x, y) = (ui.body.x + row.geo.x + 12.0, ui.body.y + row.top - ui.offset + 6.0);
    draw(&mut ui, &mut model, (x, y), Instant::now());
    assert_eq!(copies(&ui), 1);
    // A selection across the list items copies the lines of the source.
    let row = ui.rows.iter().find(|r| r.id == Id::Message(id)).unwrap();
    let text = row.body.as_ref().unwrap().text();
    let (from, to) = (text.find("First").unwrap(), text.find("three").unwrap() + 5);
    ui.selection = Some(select::Selection::within(Id::Message(id), from, to));
    assert_eq!(ui.selected_text().unwrap(), "- **First:** one\n- Second: two\n- Third: three");
    // Inside one item the words are copied as they are.
    let (from, to) = (text.find("two").unwrap(), text.find("two").unwrap() + 3);
    ui.selection = Some(select::Selection::within(Id::Message(id), from, to));
    assert_eq!(ui.selected_text().unwrap(), "two");
    // The whole answer is its source.
    ui.selection = Some(select::Selection::within(Id::Message(id), 0, text.len()));
    assert_eq!(ui.selected_text().unwrap(), LIST);
}

#[test]
fn the_session_view_neither_marks_nor_searches_the_conversations_find() {
    let scratch = crate::testing::Scratch::new("cs-find-session");
    let path = fixture(&scratch, &[]);
    let mut model = model(&path, &scratch);
    let mut ui = Ui::default();
    let now = Instant::now();
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    ui.find_open();
    type_query(&mut ui, "caption", now);
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    assert_eq!(ui.find_matches(), 2);
    // The tab goes to the terminal layout: the Session view draws the same rows.
    ui.set_chat(false);
    type_query(&mut ui, "plates", now);
    let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(900, 900));
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let (pal, view) = (&mdshared_ui::theme::DARK, Rect::new(0.0, 0.0, 900.0, 900.0));
    ui.draw(&mut p, pal, view, &mut model, (-1.0, -1.0), now, false);
    assert_eq!(ui.find_matches(), 2, "not searched while the Session view is drawn");
    assert_eq!(ui.find_deadline(), None);
    assert!(ui.find_off());
}

#[test]
fn find_searches_recorded_paste_cards_and_the_viewer_reuses_the_stored_paste() {
    use std::sync::{Arc, Mutex};
    let paste = "alpha line 1\nneedle in paste\nalpha line 3\nalpha line 4";
    let scratch = crate::testing::Scratch::new("cs-find-paste");
    let path = fixture(&scratch, &[say(10, "user", json!(paste))]);
    let mut model = model(&path, &scratch);
    let prompt_id = *model
        .items
        .iter()
        .find(|(_, item)| matches!(&item.kind, claude_switch_core::transcript::ItemKind::Prompt { text, .. } if text == paste))
        .unwrap()
        .0;
    let session = model.session_id().unwrap().to_owned();
    let records = Arc::new(Mutex::new(claude_switch_core::pastes::Records::default()));
    records.lock().unwrap().record(&session, prompt_id.offset, std::slice::from_ref(&(0..paste.len())), 1);
    let mut ui = Ui::default();
    ui.set_pastes(records);
    let now = Instant::now();
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    let row = ui.rows.iter().find(|r| r.id == Id::Message(prompt_id)).unwrap();
    assert!(row.body.is_none() && row.pastes.len() == 1, "paste-only prompt shows as one card");
    let stored = Arc::clone(&row.pastes[0].text);
    // Find locates text inside the card and marks it.
    ui.find_open();
    type_query(&mut ui, "needle", now);
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    assert_eq!(ui.find_matches(), 1);
    let row = ui.rows.iter().find(|r| r.id == Id::Message(prompt_id)).unwrap();
    assert_eq!(ui.find_card_marks(row), [Some(true)]);
    // Opening the card in the viewer and redrawing reuses the stored Arc<str> for Copy without copying.
    ui.open_pasted(row.pastes[0].detail().to_owned(), Arc::clone(&stored));
    draw(&mut ui, &mut model, (-1.0, -1.0), now);
    let copy_arc = ui.hits.iter().find_map(|(_, a)| match a {
        Action::CopyPaste(text) if text.as_ref() == paste => Some(Arc::clone(text)),
        _ => None,
    });
    assert!(copy_arc.as_ref().is_some_and(|c| Arc::ptr_eq(c, &stored)), "viewer Copy reuses the stored paste");
    assert_eq!(ui.message_source(&Id::Message(prompt_id)), Some(paste));
}

/// What is counted is marked, also where the match is only a part of a character: the accent alone, a
/// skin tone, one member of a family.
#[test]
fn a_match_inside_a_character_marks_the_character_in_command_output() {
    use crate::view::ui::grid::{Grid, tests::cells};
    let grid = Grid::new(&format!("{}| end", crate::term::JOINED), cells(), 400.0);
    let text: Vec<char> = grid.text().chars().collect();
    let at: Vec<usize> = grid.text().char_indices().map(|(at, _)| at).chain([grid.text().len()]).collect();
    for (query, col, cols) in [
        ("\u{301}", 3.0, 1.0),
        ("\u{1f3fd}", 5.0, 2.0),
        ("\u{1f467}", 8.0, 2.0),
        ("\u{fe0f}", 11.0, 2.0),
        ("end", 15.0, 3.0),
    ] {
        let mut found = Vec::new();
        let matcher = crate::termfind::Matcher::new(query, Default::default()).unwrap().unwrap();
        matcher.find(&text, &mut found);
        // The bytes `find_refresh` marks, and the match's own alone.
        let raw = grid.text().find(query).unwrap();
        assert_eq!(found.len(), 1, "{}", query.escape_unicode());
        for range in [at[found[0].0]..at[found[0].1 + 1], raw..raw + query.len()] {
            let marks = grid.rects(range);
            assert_eq!(marks.len(), 1, "{}", query.escape_unicode());
            assert_eq!((marks[0].x, marks[0].w), (col * 7.0, cols * 7.0), "{}", query.escape_unicode());
        }
    }
}
