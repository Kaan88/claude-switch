use std::time::Instant;

use claude_switch_core::transcript::Item;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::keys::Mods;

use super::*;
use crate::view::ui::{GUTTER, Release};

#[test]
fn marks_keep_their_order_and_room_and_share_the_column_when_too_many() {
    // Apart already: where they stand.
    assert_eq!(place(&[0.0, 0.5, 1.0], 10.0, 100.0, 6.0), [10.0, 60.0, 110.0]);
    // Close together: pushed apart by the gap, and back up from the foot.
    assert_eq!(place(&[0.5, 0.5, 0.5], 0.0, 100.0, 6.0), [50.0, 56.0, 62.0]);
    assert_eq!(place(&[1.0, 1.0, 1.0], 0.0, 100.0, 6.0), [88.0, 94.0, 100.0]);
    // More than fit at the gap: evenly over the column.
    let ys = place(&[0.0; 11], 0.0, 50.0, 6.0);
    assert_eq!(ys.len(), 11);
    assert!(ys.windows(2).all(|w| (w[1] - w[0] - 5.0).abs() < 1e-3), "{ys:?}");
    assert!(place(&[], 0.0, 50.0, 6.0).is_empty());
    assert!((place(&[0.3], 0.0, 50.0, 6.0)[0] - 15.0).abs() < 1e-3);
}

#[test]
fn the_message_in_view_is_the_last_above_two_fifths_or_the_last_shown_at_the_end() {
    let tops = [0.0, 400.0, 900.0, 1_300.0];
    assert_eq!(current(&tops, 0.0, 500.0, 1_000.0), Some(0));
    assert_eq!(current(&tops, 300.0, 500.0, 1_000.0), Some(1), "its top is above 300 + 200");
    assert_eq!(current(&tops, 750.0, 500.0, 1_000.0), Some(2));
    assert_eq!(current(&tops, 1_000.0, 500.0, 1_000.0), Some(3), "at the end: the last that shows");
    assert_eq!(current(&[600.0], 0.0, 500.0, 1_000.0), None, "none above yet");
}

#[test]
fn a_tooltip_says_the_first_line_shortened() {
    assert_eq!(first_line("\n  Fix the cache  \nmore"), "Fix the cache");
    assert_eq!(first_line(""), "Picture");
    let long = "word ".repeat(40);
    let line = first_line(&long);
    assert_eq!(line.chars().count(), TIP_CHARS);
    assert!(line.ends_with('\u{2026}'));
}

fn model() -> Model {
    Model::new(crate::view::model::Source::File(Default::default()), Default::default(), || {})
}

fn add(m: &mut Model, offset: u64, kind: ItemKind) {
    m.items.insert(ItemId { offset, block: 0 }, Item { timestamp: None, kind });
    m.groups = crate::view::model::group(&m.items);
    m.revision += 1;
}

fn prompt(m: &mut Model, offset: u64, text: &str, synthetic: bool) {
    add(
        m,
        offset,
        ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic,
            queued: false,
        },
    );
}

fn answer(m: &mut Model, offset: u64) {
    let markdown = "A paragraph of the answer that fills the column. ".repeat(12);
    add(m, offset, ItemKind::Assistant { markdown: [markdown.as_str(); 3].join("\n\n"), thought: false });
}

/// A conversation of `n` turns, the prompts at offsets 100, 300, ... and one synthetic.
fn conversation(n: u64) -> Model {
    let mut m = model();
    for i in 0..n {
        prompt(&mut m, 100 + 200 * i, &format!("question {i}\nits second line"), false);
        answer(&mut m, 200 + 200 * i);
    }
    prompt(&mut m, 199, "written by Claude Code", true);
    m
}

struct View {
    gfx: Gfx,
    ui: Ui,
    area: Rect,
}

impl View {
    fn new(h: f32) -> Self {
        let mut ui = Ui::default();
        ui.set_chat(true);
        Self { gfx: Gfx::new(), ui, area: Rect::new(0.0, 0.0, 700.0, h) }
    }

    fn draw(&mut self, m: &mut Model, mouse: (f32, f32)) {
        let mut bmp = Bitmap::new(self.area.w as u32, self.area.h as u32);
        let mut p = Painter::new(&mut bmp, &mut self.gfx, 1.0);
        self.ui.draw(&mut p, &mdshared_ui::theme::DARK, self.area, m, mouse, Instant::now(), false);
    }

    fn click(&mut self, m: &mut Model, (x, y): (f32, f32)) {
        self.ui.moved(x, y);
        self.ui.press(x, y, 1, Mods::default(), m);
        assert_eq!(self.ui.release(x, y, Mods::default(), m), Release::Handled);
    }
}

#[test]
fn chat_motion_pulse_reuses_jump_layout_and_selection_endpoints() {
    let mut m = Model::in_memory();
    for i in 0..320 {
        prompt(&mut m, i, &format!("Question {i}"), false);
    }
    let mut v = View::new(200.);
    v.ui.set_working(Some(crate::view::working::Footer { label: "Working…".into(), stop: None }));
    let start = Instant::now();
    let mut bmp = Bitmap::new(700, 200);
    for i in 0..9 {
        // Click in the last prompt, leave the empty selection for several
        // pulses, then extend it backwards across two prompts with Shift.
        if i == 1 || i == 5 {
            let extend = i == 5;
            let row = &v.ui.rows[v.ui.rows.len() - if extend { 2 } else { 1 }];
            let x = v.ui.body.x + row.geo.tx + 28.;
            let y = v.ui.body.y + row.top + row.geo.ty + 7. - v.ui.offset;
            let mods = Mods { shift: extend, ..Mods::default() };
            v.ui.press(x, y, 1, mods, &mut m);
            v.ui.release(x, y, mods, &mut m);
            assert!(v.ui.selection.is_some());
            assert_eq!(v.ui.has_selection(), extend);
            if extend {
                let copied = v.ui.selected_text().unwrap();
                assert!(copied.contains("318\n\nQ"), "{copied:?}");
            }
        }
        let now = start + std::time::Duration::from_millis(i * 20);
        v.ui.motion.begin(now, true, &m, 0, None);
        v.ui.draw(
            &mut Painter::new(&mut bmp, &mut v.gfx, 1.),
            &mdshared_ui::theme::DARK,
            v.area,
            &mut m,
            (-1., -1.),
            now,
            true,
        );
        assert!(v.ui.motion.moving() && v.ui.animating());
        let changes = usize::from(i >= 1) + usize::from(i >= 5);
        assert_eq!(v.ui.selection_paint.resolutions, changes, "pulse {i}");
        assert_eq!(v.ui.jump.builds, 1);
        assert_eq!(v.ui.jump.marks.len(), 320);
        assert!(v.ui.jump.ink.len() <= 200);
    }
    let (x, y) = v.ui.jump_mark_points()[60];
    assert_eq!(v.ui.jump_tip_at(x, y).unwrap().0, "Question 60");
    assert!(matches!(v.ui.jump_action(x, y), Some(Action::JumpTo(ItemId { offset: 60, block: 0 }))));
    v.ui.scroll_to(Surface::Conversation, 0.);
    let now = start + std::time::Duration::from_secs(2);
    v.ui.motion.begin(now, true, &m, 0, None);
    v.ui.draw(
        &mut Painter::new(&mut bmp, &mut v.gfx, 1.),
        &mdshared_ui::theme::DARK,
        v.area,
        &mut m,
        (-1., -1.),
        now,
        true,
    );
    assert!(!v.ui.motion.moving(), "Working scrolled out of sight");
    assert_eq!(v.ui.jump.builds, 2, "jump button changed strip height");
    prompt(&mut m, 321, "Another question", false);
    v.draw(&mut m, (-1., -1.));
    assert_eq!(v.ui.selection_paint.resolutions, 3, "new layout resolves the selection again");
    assert_eq!(v.ui.jump.builds, 3, "a prompt arrived");
    assert_eq!(v.ui.jump.marks.len(), 321);
}

#[test]
fn one_mark_per_message_sent_at_the_right_edge_and_a_click_scrolls_to_it() {
    let mut m = conversation(6);
    let mut v = View::new(420.0);
    v.draw(&mut m, (-1.0, -1.0));
    assert!(v.ui.max > 0.0);
    let points = v.ui.jump_mark_points();
    assert_eq!(points.len(), 6, "the synthetic prompt has none");
    assert!(points.iter().all(|(x, _)| *x > v.ui.body.right() + GUTTER && *x < v.area.right()), "{points:?}");
    assert!(points.windows(2).all(|w| w[0].1 < w[1].1), "in conversation order");
    // Following the latest: the newest is the one in view.
    assert_eq!(v.ui.jump.current, Some(points.len() - 1));
    // Pointing shows the first line.
    let (x, y) = points[2];
    assert_eq!(v.ui.jump_tip_at(x, y).map(|(line, _)| line), Some("question 2\nits second line"));
    // A click: the message stands at the top of the view, and it is the one in view.
    v.click(&mut m, (x, y));
    let top = v.ui.rows.iter().find(|r| r.id == Id::Message(ItemId { offset: 500, block: 0 })).unwrap().top;
    assert_eq!(v.ui.offset, (top - ABOVE).max(0.0));
    assert!(!v.ui.follow.active());
    v.draw(&mut m, (-1.0, -1.0));
    assert_eq!(v.ui.jump.current, Some(2));
}

#[test]
fn no_marks_while_the_conversation_fits_or_an_agent_is_shown() {
    let mut m = conversation(1);
    let mut v = View::new(2_000.0);
    v.draw(&mut m, (-1.0, -1.0));
    assert_eq!(v.ui.max, 0.0);
    assert!(v.ui.jump_mark_points().is_empty());
    assert!(!v.ui.hits.iter().any(|(_, a)| matches!(a, Action::JumpTo(_) | Action::JumpEarlier)));
    // The Session view (not Chat) has none either.
    let mut m = conversation(6);
    let mut v = View::new(420.0);
    v.ui.set_chat(false);
    v.draw(&mut m, (-1.0, -1.0));
    assert!(v.ui.jump_mark_points().is_empty());
}

#[test]
fn the_top_mark_loads_earlier_pages_until_one_holds_a_message_then_jumps() {
    // The loaded part: one prompt at 5_000, the rest of the session not read yet.
    let mut m = model();
    prompt(&mut m, 5_000, "the newest question", false);
    answer(&mut m, 5_100);
    answer(&mut m, 5_200);
    m.has_earlier = true;
    let mut v = View::new(420.0);
    v.draw(&mut m, (-1.0, -1.0));
    let points = v.ui.jump_mark_points();
    assert_eq!(points.len(), 2, "the top mark and the loaded message's");
    assert!(v.ui.jump_tip_at(points[0].0, points[0].1).is_some_and(|(tip, _)| tip.starts_with("Earlier")));
    v.click(&mut m, points[0]);
    assert!(v.ui.jump.wanted.is_some());
    // A page of answers only: the next page is asked for, nothing jumps.
    answer(&mut m, 4_000);
    m.earlier_version += 1;
    let version = m.earlier_version;
    v.draw(&mut m, (-1.0, -1.0));
    assert!(v.ui.jump.wanted.is_some_and(|w| w.version == version));
    // The next holds two messages of the user's: the newest of them is the one jumped to.
    prompt(&mut m, 1_000, "an old question", false);
    answer(&mut m, 1_100);
    prompt(&mut m, 2_000, "a later old question", false);
    answer(&mut m, 2_100);
    m.has_earlier = false;
    m.earlier_version += 1;
    v.draw(&mut m, (-1.0, -1.0));
    assert!(v.ui.jump.wanted.is_none());
    let top = v.ui.rows.iter().find(|r| r.id == Id::Message(ItemId { offset: 2_000, block: 0 })).unwrap().top;
    assert_eq!(v.ui.offset, (top - ABOVE).max(0.0).min(v.ui.max));
    // All loaded: no top mark any more, a mark for each message.
    v.draw(&mut m, (-1.0, -1.0));
    assert_eq!(v.ui.jump_mark_points().len(), 3);
}

#[test]
fn a_wanted_page_is_forgotten_when_the_session_changes() {
    let mut m = conversation(6);
    m.has_earlier = true;
    let mut v = View::new(420.0);
    v.draw(&mut m, (-1.0, -1.0));
    let top = v.ui.jump_mark_points()[0];
    v.click(&mut m, top);
    assert!(v.ui.jump.wanted.is_some());
    m.generation += 1;
    m.earlier_version += 1;
    v.draw(&mut m, (-1.0, -1.0));
    assert!(v.ui.jump.wanted.is_none());
}

#[test]
fn with_many_marks_each_point_is_in_one_box_so_tooltip_and_click_agree() {
    for n in [3usize, 116, 400] {
        let ys = place(&vec![0.5; n], 0.0, 600.0, GAP);
        let boxes = shares(&ys, 0.0, 8.0);
        let mut y = -GAP;
        while y < 600.0 + GAP {
            let under: Vec<usize> = (0..n).filter(|&i| boxes[i].contains(4.0, y)).collect();
            assert!(under.len() <= 1, "{n} marks: {y} is under {under:?}");
            // The first box found (the tooltip) is the last pushed that holds it (a click).
            let first = boxes.iter().position(|b| b.contains(4.0, y));
            let last = boxes.iter().rposition(|b| b.contains(4.0, y));
            assert_eq!(first, last);
            y += 0.05;
        }
        for (i, b) in boxes.iter().enumerate() {
            assert!(b.contains(4.0, ys[i]), "a mark's own line is in its box");
        }
    }
}

#[test]
fn jump_preview_includes_more_than_the_first_line_and_counts_pictures() {
    let mut m = conversation(6);
    let id = ItemId { offset: 500, block: 0 };
    if let ItemKind::Prompt { pictures, .. } = &mut m.items.get_mut(&id).unwrap().kind {
        pictures.push(claude_switch_core::transcript::Picture::inline("image/png", vec![1]));
    }
    let mut view = View::new(420.);
    view.draw(&mut m, (-1., -1.));
    let point = view.ui.jump_mark_points()[2];
    view.draw(&mut m, point);
    let preview = view.ui.jump_tip_at(point.0, point.1).unwrap().0;
    assert!(preview.contains("its second line") && preview.contains("1 picture"), "{preview}");
    assert_eq!(view.ui.jump_mark_points()[2], point);
}

#[test]
fn hovered_marks_keep_growing_as_an_answer_streams_and_earlier_messages_arrive() {
    let mut m = conversation(4);
    let mut v = View::new(420.);
    v.draw(&mut m, (-1., -1.));
    let point = v.ui.jump_mark_points()[0];
    let mut bmp = Bitmap::new(700, 420);
    let start = Instant::now();
    let mut previous = 0.;
    for frame in 0..3 {
        let now = start + std::time::Duration::from_millis(frame * 16);
        let builds = v.ui.jump.builds;
        add(
            &mut m,
            800,
            ItemKind::Assistant { markdown: "More text. ".repeat(100 + frame as usize * 10), thought: false },
        );
        v.ui.motion.begin(now, true, &m, 0, None);
        v.ui.draw(
            &mut Painter::new(&mut bmp, &mut v.gfx, 1.),
            &mdshared_ui::theme::DARK,
            v.area,
            &mut m,
            point,
            now,
            true,
        );
        assert!(v.ui.jump.builds > builds);
        let mark = &v.ui.jump.marks[0];
        assert_eq!(mark.id.offset, 100);
        if frame > 0 {
            assert!(mark.growth > previous, "hover restarted at frame {frame}");
        }
        previous = mark.growth;
    }
    // A page inserts a new mark before the hovered one. No animation time
    // passes, so the previous growth must stay on the same message.
    let now = start + std::time::Duration::from_millis(32);
    prompt(&mut m, 50, "An earlier question", false);
    v.ui.motion.begin(now, true, &m, 0, None);
    v.ui.draw(&mut Painter::new(&mut bmp, &mut v.gfx, 1.), &mdshared_ui::theme::DARK, v.area, &mut m, point, now, true);
    assert_eq!(v.ui.jump.marks[0].growth, 0.);
    assert_eq!(v.ui.jump.marks[1].id.offset, 100);
    assert_eq!(v.ui.jump.marks[1].growth, previous);

    // Another transcript can reuse the same offsets.
    m.generation += 1;
    v.ui.motion.begin(now, true, &m, 0, None);
    v.ui.draw(&mut Painter::new(&mut bmp, &mut v.gfx, 1.), &mdshared_ui::theme::DARK, v.area, &mut m, point, now, true);
    assert!(v.ui.jump.marks.iter().all(|mark| mark.growth == 0.));
}
