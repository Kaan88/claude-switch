use mdshared_ui::controls::display::{Badge, badge_width, draw_badge};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::layout::{Flex, Item};
use mdshared_ui::theme::Palette;

use super::chat::Side;
use super::model::Model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Count {
    pub running: usize,
    pub total: usize,
}

impl Count {
    pub fn text(self) -> String {
        if self.running > 0 {
            format!("{} / {}", self.running, self.total)
        } else if self.total > 99 {
            "99+".to_owned()
        } else {
            self.total.to_string()
        }
    }
}

impl Side {
    pub(super) fn tab(self, model: &Model, files: Option<usize>) -> (&'static str, Option<Count>) {
        let (name, running, total) = match self {
            Side::Tasks => ("Tasks", model.running.tasks, model.tasks.len()),
            Side::Agents => {
                ("Agents", model.running.agents, model.agents.len() + model.mcp_tasks.len() + model.workflows.len())
            }
            Side::Shells => ("Shells", model.running.shells, model.shells.len()),
            Side::Files => return ("Files", files.map(|total| Count { running: 0, total })),
            Side::Outputs => ("Outputs", 0, model.output_list.len()),
        };
        (name, Some(Count { running, total }))
    }
}

pub(super) struct State {
    pub selected: bool,
    pub hot: bool,
    pub pressed: bool,
}

impl State {
    pub fn background(&self, p: &mut Painter, pal: &Palette, r: Rect) {
        let bg = if self.pressed && self.hot {
            pal.press
        } else if self.hot {
            pal.hover
        } else if self.selected {
            pal.on
        } else {
            pal.bar
        };
        p.rbox(r, 5.0, bg);
        if self.selected {
            p.rbox(Rect::new(r.x + r.w * 0.32, r.bottom() - 3.0, r.w * 0.36, 2.0), 1.0, pal.accent);
        }
    }
}

pub(super) struct Segment<'a> {
    name: &'a str,
    name_width: f32,
    badge: Option<(String, f32, bool)>,
}

/// Keep all badges visible. On a wrapped strip, leave room for up to three tabs per line.
pub(super) fn wrapped_rects<T, const N: usize>(row: Rect, px: f32, tabs: &[(T, Segment<'_>); N]) -> Vec<Rect> {
    let wants = tabs.each_ref().map(|(_, tab)| tab.width() + 6.0);
    let fits = wants.iter().sum::<f32>() + 2.0 * N.saturating_sub(1) as f32 <= row.w;
    let items = wants.map(|want| {
        let width = if fits { want } else { want.max(row.w / 4.0) };
        Item::fixed(width).grow(width).shrink(1.0).cross(29.0)
    });
    Flex::row().gap(2.0).line_gap(2.0).wrap(true).snap(px).layout(row, &items)
}

impl<'a> Segment<'a> {
    pub fn new(p: &mut Painter, name: &'a str, count: Option<Count>) -> Self {
        let badge = count.map(|count| {
            let text = count.text();
            let running = count.running > 0;
            let width = if running {
                badge_width(p, Badge::Label(&text))
            } else {
                (p.measure(Face::Ui, 11.0, &text) + 10.0).max(17.0)
            };
            (text, width, running)
        });
        Self { name, name_width: p.measure(Face::Semibold, 12.0, name), badge }
    }

    pub fn width(&self) -> f32 {
        self.name_width + self.badge.as_ref().map_or(0.0, |(_, width, _)| 6.0 + width)
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, r: Rect, state: State) {
        state.background(p, pal, r);
        let color = if state.selected { pal.accent } else { pal.text };
        let Some((text, width, running)) = &self.badge else {
            p.text_center(Face::Semibold, 12.0, r, self.name, color);
            return;
        };
        let x = r.cx() - self.width() * 0.5;
        p.text(Face::Semibold, 12.0, x, r.cy(), self.name, color, self.name_width + 1.0);
        let badge = Rect::new(x + self.name_width + 6.0, r.cy() - 8.0, *width, 16.0);
        if *running {
            draw_badge(p, pal, badge, Badge::Label(text), true);
        } else {
            p.rbox(badge, 8.0, if state.selected { pal.pane } else { pal.on });
            p.text_center(Face::Ui, 11.0, badge, text, color);
        }
    }
}
