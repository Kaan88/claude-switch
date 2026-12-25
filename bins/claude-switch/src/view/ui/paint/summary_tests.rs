//! The summary a compaction left, one closed line in Chat: what the line says and in which colour,
//! a click that leaves it where it is, find in its text while it is closed, and Copy message.
use std::time::Instant;

use mdshared_text::Bitmap;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::keys::Mods;
use mdshared_ui::theme::{DARK, LIGHT};
use serde_json::{Value, json};

use super::find_tests::{say, type_query};
use super::quiet_tests::{distance, fixture, model, pixels};
use super::*;

/// As Claude Code writes one: the same words first, then numbered titles.
fn claude_summary() -> String {
    let mut text = String::from(
        "This session is being continued from a previous conversation that ran out of context. The summary below \
         covers the earlier portion of the conversation.\n\nSummary:\n1. Primary Request and Intent:\n   \
         The user wants the **zebra** crossing drawn on every plate.\n\n2. Key Technical Concepts:\n",
    );
    for n in 1..=40 {
        text += &format!("   - Plate {n} keeps its caption under the picture, in `plates/{n}.md`.\n");
    }
    text + "\n3. Next Step:\n   Paint the **zebra** crossing on plate 41, then ask the quokka."
}

struct View {
    ui: Ui,
    model: Model,
    size: (f32, f32),
    now: Instant,
    _scratch: crate::testing::Scratch,
}

impl View {
    /// The fixture's conversation, the summary, and `after` it.
    fn new(name: &str, size: (f32, f32), after: &[Value]) -> Self {
        let scratch = crate::testing::Scratch::new(name);
        let mut summary = say(0, "user", json!(claude_summary()));
        summary["isCompactSummary"] = json!(true);
        let path = fixture(&scratch, &[&[summary], after].concat());
        let model = model(&path, &scratch);
        let mut view = View { ui: Ui::default(), model, size, now: Instant::now(), _scratch: scratch };
        view.ui.set_chat(true);
        view.draw(&DARK);
        view
    }

    fn draw(&mut self, pal: &Palette) -> Bitmap {
        let (w, h) = self.size;
        let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(w as u32, h as u32));
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        self.ui.draw(&mut p, pal, Rect::new(0.0, 0.0, w, h), &mut self.model, (-1.0, -1.0), self.now, false);
        bmp
    }

    fn summary(&self) -> &Row {
        self.ui.rows.iter().find(|r| r.title == "Context compacted").expect("the summary's row")
    }

    /// The line of `row` on screen.
    fn line(&self, row: &Row) -> Rect {
        let body = self.ui.body;
        Rect::new(body.x + row.geo.x, body.y + row.top - self.ui.offset, row.geo.w, row.head)
    }

    /// A click on the line `at`, and the frame after it.
    fn click(&mut self, at: Rect) {
        let (x, y) = (at.x + 30.0, at.cy());
        self.ui.press(x, y, 1, Mods::default(), &mut self.model);
        self.ui.release(x, y, Mods::default(), &mut self.model);
        self.draw(&DARK);
    }

    fn find(&mut self, query: &str) {
        if self.ui.find().is_none() {
            self.ui.find_open();
        }
        type_query(&mut self.ui, query, self.now);
        self.draw(&DARK);
    }

    fn step(&mut self, up: bool) {
        self.ui.find_step(up, self.now);
        self.draw(&DARK);
    }

    fn count(&self) -> String {
        self.ui.find().unwrap().count()
    }

    /// The words of the current match, when they are on screen.
    fn current(&self) -> Option<&str> {
        let hit = self.ui.find()?.current()?;
        let row = &self.ui.rows[hit.start.line as usize];
        let body = row.body.as_ref()?;
        let rect = *body.text_rects(hit.start.col..hit.end.col).first()?;
        let y = row.top + row.geo.ty + rect.y;
        let shown = y >= self.ui.offset && y + rect.h <= self.ui.offset + self.ui.body.h;
        shown.then(|| &body.text()[hit.start.col..hit.end.col])
    }
}

fn answer() -> [Value; 2] {
    [say(1, "user", json!("And now?")), say(2, "assistant", json!("The zebra crossing is painted."))]
}

#[test]
fn find_counts_the_text_of_a_closed_summary_and_opens_it_at_the_match() {
    let mut v = View::new("cs-summary-find", (900.0, 600.0), &answer());
    v.find("zebra crossing");
    assert_eq!(v.count(), "3 of 3", "two in the summary, as it reads when open, and one in the answer");
    assert!(!v.summary().open, "the current match is not in it");
    let laid_out = v.ui.rows_gen;
    v.draw(&DARK);
    v.draw(&DARK);
    assert_eq!(v.ui.rows_gen, laid_out, "nothing is laid out again for a frame");
    v.step(true);
    assert_eq!((v.count().as_str(), v.current()), ("2 of 3", Some("zebra crossing")));
    assert!(v.summary().open);
    v.step(true);
    assert_eq!((v.count().as_str(), v.current()), ("1 of 3", Some("zebra crossing")));
    assert!(v.summary().open, "still in it");
    v.step(true);
    assert_eq!((v.count().as_str(), v.current()), ("3 of 3", Some("zebra crossing")));
    assert!(!v.summary().open, "find opened it, and has left it");
    v.step(false);
    assert_eq!((v.count().as_str(), v.current()), ("1 of 3", Some("zebra crossing")));
    v.ui.find_close();
    v.draw(&DARK);
    assert!(v.summary().open, "whoever closes find at a match reads on there");
}

#[test]
fn a_changed_query_opens_the_summary_or_leaves_it_and_one_the_reader_opened_stays_open() {
    let mut v = View::new("cs-summary-query", (900.0, 600.0), &answer());
    v.find("quokka");
    assert_eq!((v.count().as_str(), v.current()), ("1 of 1", Some("quokka")), "in the same frame");
    v.find("nothing like this");
    assert_eq!(v.count(), "No results");
    assert!(v.summary().open, "no other place to go to");
    v.find("is painted");
    assert_eq!((v.count().as_str(), v.current()), ("1 of 1", Some("is painted")));
    assert!(!v.summary().open);
    v.ui.find_close();
    v.draw(&DARK);
    v.ui.wheel(400.0, 300.0, 200.0);
    v.draw(&DARK);
    let line = v.line(v.summary());
    v.click(line);
    assert!(v.summary().open);
    for query in ["quokka", "is painted"] {
        v.find(query);
        assert_eq!((v.count().as_str(), v.current()), ("1 of 1", Some(query)));
        assert!(v.summary().open, "the reader opened it");
    }
}

#[test]
fn a_click_that_opens_a_line_leaves_it_where_it_is_and_following_returns_at_the_end() {
    for (group, after) in [(false, answer().to_vec()), (false, vec![]), (true, vec![])] {
        let mut v = View::new("cs-summary-follow", (900.0, 400.0), &after);
        assert!(v.ui.follow.active() && v.ui.offset > 0.0);
        let row = |v: &View| {
            let last = |r: &&Row| if group { r.style == Style::Group } else { r.title == "Context compacted" };
            let row = v.ui.rows.iter().rfind(last).unwrap();
            (v.line(row), row.open)
        };
        let case = format!("group {group}, {} after it", after.len());
        let (line, open) = row(&v);
        assert!(!open && line.y >= v.ui.body.y);
        v.click(line);
        // At the very foot it goes up just enough to stay clear of the "jump to latest" button.
        let y = line.y.min(v.ui.shown_body().bottom() - line.h);
        assert_eq!(y == line.y, group || !after.is_empty(), "{case}");
        let there = Rect::new(line.x, y, line.w, line.h);
        assert_eq!(row(&v), (there, true), "{case}");
        assert!(!v.ui.follow.active(), "{case}");
        // Closed again, the end is where the reader is.
        v.click(there);
        assert_eq!(row(&v), (line, false), "{case}");
        assert!(v.ui.follow.active(), "{case}");
        v.click(line);
        assert!(!v.ui.follow.active(), "{case}");
        v.ui.wheel(400.0, 100.0, -1e6);
        v.draw(&DARK);
        assert!(v.ui.follow.active() && v.ui.offset == v.ui.max, "{case}");
    }
    // With all of it on screen there is no end to go back to.
    let mut v = View::new("cs-summary-follow-all", (900.0, 5000.0), &[]);
    let line = v.line(v.summary());
    v.click(line);
    assert!(v.summary().open && v.ui.max == 0.0 && v.ui.follow.active());
}

#[test]
fn a_message_sent_after_opening_a_line_at_the_end_shows_and_one_sent_scrolled_back_moves_nothing() {
    let at_the_end = |v: &View| v.ui.follow.active() && v.ui.offset == v.ui.max;
    let mut v = View::new("cs-summary-sent", (900.0, 400.0), &[]);
    v.click(v.line(v.summary()));
    assert!(v.summary().open && !at_the_end(&v));
    v.ui.sent();
    v.draw(&DARK);
    assert!(at_the_end(&v), "the message and its answer come there");
    // The reader goes back up by hand: a message sent there leaves the view alone.
    v.ui.wheel(400.0, 100.0, 300.0);
    v.draw(&DARK);
    let there = v.ui.offset;
    v.ui.sent();
    v.draw(&DARK);
    assert!(!v.ui.follow.active() && v.ui.offset == there);
    // Also when the line was opened before that.
    let mut v = View::new("cs-summary-sent-up", (900.0, 400.0), &[]);
    v.click(v.line(v.summary()));
    v.ui.wheel(400.0, 100.0, 60.0);
    v.draw(&DARK);
    let there = v.ui.offset;
    v.ui.sent();
    v.draw(&DARK);
    assert!(!v.ui.follow.active() && v.ui.offset == there);
}

#[test]
fn leaving_a_summary_and_coming_back_before_a_frame_shows_the_match_in_that_frame() {
    let mut v = View::new("cs-summary-fast", (900.0, 600.0), &answer());
    v.find("zebra crossing");
    v.step(true);
    assert_eq!(v.count(), "2 of 3");
    v.ui.find_step(false, v.now);
    v.ui.find_step(true, v.now);
    v.draw(&DARK);
    assert_eq!((v.count().as_str(), v.current()), ("2 of 3", Some("zebra crossing")));
    assert!(v.summary().open);
}

#[test]
fn the_closed_line_names_the_summarys_own_words_and_its_time_is_no_warning() {
    for (name, pal) in [("dark", &DARK), ("light", &LIGHT)] {
        for width in [900.0, 380.0] {
            let mut v = View::new("cs-summary-line", (width, 640.0), &answer());
            let save = |bmp: &Bitmap, state: &str| {
                if let Ok(dir) = std::env::var("CS_SHOT_DIR") {
                    let file = format!("summary-{state}-{name}-{width}.png");
                    bmp.write_png(&std::path::Path::new(&dir).join(file)).unwrap();
                }
            };
            let bmp = v.draw(pal);
            save(&bmp, "closed");
            let row = v.summary();
            assert_eq!(row.target, "The user wants the **zebra** crossing drawn on every plate.");
            assert!(!row.stamp.is_empty() && !row.open && row.h == row.head);
            let line = v.line(row);
            let (warn, muted) = (legible(pal.warn, pal.page, 4.5), legible(pal.muted, pal.page, 4.5));
            let warns = |c: &[u8; 3]| {
                let d = distance(*c, warn);
                d < distance(*c, muted).min(distance(*c, pal.page)) && d < 90
            };
            assert!(!pixels(&bmp, line).iter().any(warns), "{name} {width}: a time warns of nothing");
            v.click(line);
            let bmp = v.draw(pal);
            save(&bmp, "open");
            assert!(v.summary().open && v.summary().h > 640.0);
        }
    }
}

#[test]
fn copy_message_gives_the_whole_summary_closed_and_open() {
    let mut v = View::new("cs-summary-copy", (900.0, 640.0), &answer());
    for open in [false, true] {
        assert_eq!(v.summary().open, open);
        let line = v.line(v.summary());
        let items = v.ui.context_menu(line.x + 30.0, line.cy(), true).unwrap();
        assert_eq!(items.last().unwrap().label, "Copy message", "open {open}");
        assert_eq!(v.ui.menu_text(items.last().unwrap().id), Some(claude_summary()), "open {open}");
        assert!(v.ui.menu_item().is_none(), "nothing to rewind to or branch at");
        // A tool line is no message.
        let tools = v.line(v.ui.rows.iter().find(|r| r.style == Style::Group).unwrap());
        let items = v.ui.context_menu(tools.x + 30.0, tools.cy(), true).unwrap();
        assert!(items.iter().all(|i| i.label != "Copy message"));
        v.click(line);
    }
}
