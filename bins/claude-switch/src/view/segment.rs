use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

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
    badge: Option<(String, f32)>,
}

impl<'a> Segment<'a> {
    pub fn new(p: &mut Painter, name: &'a str, count: Option<usize>) -> Self {
        let badge = count.map(|count| {
            let text = if count > 99 { "99+".to_owned() } else { count.to_string() };
            let width = (p.measure(Face::Ui, 11.0, &text) + 10.0).max(17.0);
            (text, width)
        });
        Self { name, name_width: p.measure(Face::Semibold, 12.0, name), badge }
    }

    pub fn width(&self) -> f32 {
        self.name_width + self.badge.as_ref().map_or(0.0, |(_, width)| 6.0 + width)
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, r: Rect, state: State) {
        state.background(p, pal, r);
        let color = if state.selected { pal.accent } else { pal.text };
        let Some((text, width)) = &self.badge else {
            p.text_center(Face::Semibold, 12.0, r, self.name, color);
            return;
        };
        let x = r.cx() - self.width() * 0.5;
        p.text(Face::Semibold, 12.0, x, r.cy(), self.name, color, self.name_width + 1.0);
        let badge = Rect::new(x + self.name_width + 6.0, r.cy() - 8.0, *width, 16.0);
        p.rbox(badge, 8.0, if state.selected { pal.pane } else { pal.on });
        p.text_center(Face::Ui, 11.0, badge, text, color);
    }
}
