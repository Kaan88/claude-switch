//! Toolkit-shaped literal text for prompts, tool lines and list details.

use std::cell::RefCell;
use std::ops::Range;

use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::richtext::parley::{
    Affinity, Alignment, AlignmentOptions, Cursor, FontContext, FontFamily, FontWeight, Layout, LayoutContext,
    LineHeight, OverflowWrap, Selection, StyleProperty,
};
use mdshared_ui::richtext::{self, Brush};
use mdshared_ui::theme::Palette;

use super::links;

/// On macOS the families the toolkit's painter and Markdown use there: SF (fontique's `system-ui`),
/// then Helvetica Neue. The generic `sans-serif` is Helvetica, whose lines are set tighter than
/// the rendered messages beside them; `monospace` is Courier.
const UI: &str =
    if cfg!(target_os = "macos") { "system-ui, Helvetica Neue, sans-serif" } else { "Segoe UI, Noto Sans, sans-serif" };
/// Segoe UI's line height as a share of its size ((ascender + descender) / em: 2724 / 2048).
const SEGOE_LINE: f32 = 1.33;
const MONO: &str =
    if cfg!(target_os = "macos") { "SF Mono, Menlo, Monaco, monospace" } else { "Cascadia Mono, Consolas, monospace" };

thread_local! {
    static SHAPER: RefCell<(FontContext, LayoutContext<Brush>)> =
        RefCell::new((mdshared_text::shared_fonts(), LayoutContext::new()));
}

pub struct TextLayout {
    links: Vec<(Range<usize>, String)>,
    layout: Layout<Brush>,
    runs: Vec<richtext::RunBox>,
    scale: f32,
}

impl TextLayout {
    pub fn new(
        raw: &str,
        pal: &Palette,
        scale: f32,
        width: f32,
        size: f32,
        files: Option<&links::Files>,
        mono: bool,
    ) -> Self {
        Self::build(raw, pal, scale, width, size, files, mono, None, false)
    }

    /// Semibold interface text, wrapped: a card's question.
    pub fn heading(raw: &str, pal: &Palette, scale: f32, width: f32, size: f32) -> Self {
        Self::build(raw, pal, scale, width, size, None, false, None, true)
    }

    /// Mono text whose lines are `line` times the font size apart: a diff's rows.
    pub fn spaced(raw: &str, pal: &Palette, scale: f32, width: f32, size: f32, line: f32) -> Self {
        Self::build(raw, pal, scale, width, size, None, true, Some(line), false)
    }

    #[allow(clippy::too_many_arguments)] // one shaping call behind the two constructors
    fn build(
        raw: &str,
        pal: &Palette,
        scale: f32,
        width: f32,
        size: f32,
        files: Option<&links::Files>,
        mono: bool,
        line: Option<f32>,
        semibold: bool,
    ) -> Self {
        let links = files.map_or_else(Vec::new, |files| links::existing(raw, files));
        let brush = |[r, g, b]: [u8; 3]| [r, g, b, 255];
        let mut layout = SHAPER.with(|shaper| {
            let (fonts, layouts) = &mut *shaper.borrow_mut();
            let mut build = layouts.ranged_builder(fonts, raw, scale, true);
            build.push_default(StyleProperty::FontFamily(FontFamily::from(if mono { MONO } else { UI })));
            build.push_default(StyleProperty::FontSize(size));
            build.push_default(StyleProperty::Brush(brush(pal.text)));
            build.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
            // macOS: SF sets its lines at about 1.19 of the size, where the layouts were made for
            // Segoe UI's 1.33 (Noto Sans's is 1.36); prose keeps Segoe's spacing there.
            let line = line.or((cfg!(target_os = "macos") && !mono).then_some(SEGOE_LINE));
            if let Some(line) = line {
                build.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(line)));
            }
            if semibold {
                build.push_default(StyleProperty::FontWeight(FontWeight::SEMI_BOLD));
            }
            for (range, _) in &links {
                build.push(StyleProperty::Brush(brush(pal.accent)), range.clone());
                build.push(StyleProperty::Underline(true), range.clone());
            }
            build.build(raw)
        });
        layout.break_all_lines(Some(width.max(1.0) * scale));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let runs = if links.is_empty() { Vec::new() } else { richtext::runs(&layout) };
        Self { links, layout, runs, scale }
    }

    /// `raw` as interface text cut to at most `lines` lines at `width`, ending in an ellipsis when
    /// anything was left out.
    pub fn clamp_lines(raw: &str, pal: &Palette, scale: f32, width: f32, size: f32, lines: usize) -> String {
        let count = |text: &str| Self::new(text, pal, scale, width, size, None, false).layout.len();
        if lines == 0 {
            return String::new();
        }
        let full = Self::new(raw, pal, scale, width, size, None, false);
        if full.layout.len() <= lines {
            return raw.to_owned();
        }
        let end = full.layout.get(lines - 1).map_or(0, |line| line.text_range().end);
        let mut cut = raw[..raw.floor_char_boundary(end)].trim_end().to_owned();
        // The ellipsis can push the last word onto a line of its own: shorten until it fits.
        for _ in 0..400 {
            let shown = format!("{cut}…");
            if cut.is_empty() || count(&shown) <= lines {
                return shown;
            }
            cut.pop();
            cut.truncate(cut.trim_end().len());
        }
        "…".into()
    }

    /// The height of one line of interface text at `size`.
    pub fn line_height(pal: &Palette, scale: f32, size: f32) -> f32 {
        Self::new("Ag", pal, scale, 1000.0, size, None, false).height()
    }

    #[cfg(test)]
    pub fn line_count(&self) -> usize {
        self.layout.len()
    }

    pub(crate) fn line_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.layout.lines().map(|line| line.text_range())
    }

    /// Source bytes and logical vertical bounds of each shaped line.
    pub(crate) fn line_spans(&self) -> impl Iterator<Item = (Range<usize>, f32, f32)> + '_ {
        self.layout.lines().map(|line| {
            let m = line.metrics();
            (line.text_range(), m.block_min_coord / self.scale, m.block_max_coord / self.scale)
        })
    }

    pub fn width(&self) -> f32 {
        self.layout.width() / self.scale
    }

    pub fn height(&self) -> f32 {
        self.layout.height() / self.scale
    }

    /// The vertical extent (top, bottom, in points) of each line of `raw` as laid out, wrapped
    /// continuations included: a diff's rows when its lines wrap. `raw` is the text shaped.
    pub fn paragraph_spans(&self, raw: &str) -> Vec<(f32, f32)> {
        let mut at = 0;
        raw.split('\n')
            .map(|line| {
                let (from, to) = (at, at + line.len());
                at = to + 1;
                let a = Cursor::from_byte_index(&self.layout, from, Affinity::Downstream);
                let b = Cursor::from_byte_index(&self.layout, to, Affinity::Upstream);
                let (mut top, mut bottom) = (f32::MAX, f32::MIN);
                for (r, _) in Selection::new(a, b).geometry(&self.layout) {
                    top = top.min(r.y0 as f32);
                    bottom = bottom.max(r.y1 as f32);
                }
                if top > bottom { (0.0, 0.0) } else { (top / self.scale, bottom / self.scale) }
            })
            .collect()
    }

    pub fn at(&self, x: f32, y: f32) -> usize {
        Cursor::from_point(&self.layout, x * self.scale, y * self.scale).index()
    }

    pub fn link(&self, x: f32, y: f32) -> Option<&str> {
        let run = self.runs.iter().find(|r| !r.range.is_empty() && r.rect.contains(x * self.scale, y * self.scale))?;
        let i = self.at(x, y).clamp(run.range.start, run.range.end - 1);
        self.links.iter().find(|(r, _)| r.contains(&i)).map(|(_, link)| link.as_str())
    }

    /// The rectangles `range` of the text covers, one for each line, from the text's top left corner.
    pub fn rects(&self, range: Range<usize>) -> Vec<Rect> {
        let from = Cursor::from_byte_index(&self.layout, range.start, Affinity::Downstream);
        let to = Cursor::from_byte_index(&self.layout, range.end, Affinity::Upstream);
        Selection::new(from, to)
            .geometry(&self.layout)
            .into_iter()
            .map(|(b, _)| {
                Rect::new(
                    b.x0 as f32 / self.scale,
                    b.y0 as f32 / self.scale,
                    (b.x1 - b.x0) as f32 / self.scale,
                    (b.y1 - b.y0) as f32 / self.scale,
                )
            })
            .collect()
    }

    pub fn draw(&self, p: &mut Painter, x: f32, y: f32, selection: Option<Range<usize>>, pal: &Palette) {
        if let Some(r) = selection.filter(|r| !r.is_empty()) {
            for b in self.rects(r) {
                p.fill_a(Rect::new(x + b.x, y + b.y, b.w, b.h), pal.selection, 0.36);
            }
        }
        p.rich_text(&self.layout, x, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_verified_file_ranges_are_underlined_and_hit_testable() {
        let demo = crate::demo::Transcript::new().unwrap();
        let name = "field-notes.md";
        let files = links::Files::from([(name.into(), links::resolve(name, demo.cwd(), &Default::default()).unwrap())]);
        let raw = "enter/leave field-notes.md";
        for scale in [1.0, 1.5] {
            let pal = &mdshared_ui::theme::DARK;
            let text = TextLayout::new(raw, pal, scale, 250.0, 14.0, Some(&files), false);
            assert!(text.link(25.0, 8.0).is_none());
            assert!((90..220).any(|x| text.link(x as f32, 8.0) == Some(name)));
        }
    }

    #[test]
    fn literal_shell_detail_does_not_infer_links_from_command_arguments() {
        let raw = "echo enter/leave https://example.test";
        let pal = &mdshared_ui::theme::DARK;
        let text = TextLayout::new(raw, pal, 1.0, 400.0, 13.0, None, true);
        assert!(text.links.is_empty());
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    #[test]
    fn a_long_line_takes_more_rows_and_the_next_line_starts_below_it() {
        let pal = &mdshared_ui::theme::DARK;
        let long = "x".repeat(200);
        let raw = format!("short\n{long}\nshort");
        let text = TextLayout::spaced(&raw, pal, 1.0, 200.0, 12.0, 1.6);
        let spans = text.paragraph_spans(&raw);
        assert_eq!(spans.len(), 3);
        let row = spans[0].1 - spans[0].0;
        assert!(row > 15.0 && row < 25.0, "{row}");
        assert!(spans[1].1 - spans[1].0 > 2.5 * row, "a 200-character word breaks over several rows");
        assert!(spans[2].0 >= spans[1].1 - 0.5 && spans[1].0 >= spans[0].1 - 0.5);
        assert!((spans[2].1 - text.height()).abs() < 1.0);
    }
}
