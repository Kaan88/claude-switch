//! The right pane: what is known about the selected session, the buttons that open it (or the
//! line that says where it runs), and the last few messages, read on a worker.

use claude_switch_core::App;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::infobar::{InfoBar, Severity, draw_infobar};
use mdshared_ui::overlay::draw_dialog_button;
use mdshared_ui::propgrid::{self, PropGrid};

use crate::list::{ago, now_ms};
use crate::state::{AppState, Target};

const PAD: f32 = 24.0;
/// The grid row (counting from 0) whose value is drawn by hand: "Last ran as", with its dot.
const LAST_RAN_AS: usize = 4;

#[derive(Default)]
pub struct Scroll {
    pub area: Rect,
    pub offset: f32,
    max: f32,
    pub(crate) conversation: bool,
}

impl Scroll {
    pub fn wheel(&mut self, dy: f32) {
        self.offset = (self.offset - dy).clamp(0.0, self.max);
    }
}

pub fn draw(st: &mut AppState, p: &mut Painter, area: Rect) {
    let pal = *st.pal();
    p.fill(area, pal.page);
    st.details_scroll.area = area;
    if let Some((s, path)) = st.history_cursor().and_then(|e| st.history_at(e)) {
        let old = p.clip(area);
        let x = area.x + PAD;
        let w = area.w - 2. * PAD;
        let y = area.y + 24.;
        p.text(Face::Semibold, 13., x, y, "OpenCode", pal.accent, w);
        let y = y + 22.;
        let y = y + p.paragraph_wrapped(Face::Semibold, 18., x, y, w, &s.title, pal.text, Wrap::Words) + 6.;
        let y = y
            + p.paragraph_wrapped(Face::Mono, 12., x, y, w, &path.display().to_string(), pal.muted, Wrap::Anywhere)
            + 16.;
        p.text(Face::Ui, 13., x, y, "Double-click the session or press Enter to open it.", pal.muted, w);
        p.restore(old);
        return;
    }
    let Some(s) = st.selected_session().cloned() else {
        let text = if st.scanned { "Select a session on the left." } else { "" };
        p.text_center(Face::Ui, 13.0, Rect::new(area.x, area.y + 40.0, area.w, 24.0), text, pal.muted);
        return;
    };
    let old = p.clip(area);
    let first_hit = st.hits.len();
    let x = area.x + PAD;
    let w = (area.w - 2.0 * PAD).max(40.0);
    let offset = st.details_scroll.offset;
    let mut y = area.y + 22.0 - offset;
    if s.is_native() {
        let working = st.row_flags(&s).working;
        let icon_rect = Rect::new(x, y - 8.0, 16.0, 16.0);
        let visible =
            st.dialog.is_none() && st.palette.is_none() && icon_rect.bottom() > area.y && icon_rect.y < area.bottom();
        let frame = st.tabs.activity.scout_frame(working, visible, icon_rect);
        crate::scout_icon::draw(p, icon_rect, pal.page, frame);
        p.text(Face::Semibold, 12.0, x + 22.0, y, "Native agent", pal.accent, (w - 22.0).max(0.0));
        y += 20.0;
    }
    y += p.paragraph_wrapped(Face::Semibold, 18.0, x, y, w, st.title_of(&s), pal.text, Wrap::Words) + 4.0;
    let folder = if s.cwd.as_os_str().is_empty() { "(no folder)".to_string() } else { s.cwd.display().to_string() };
    y += p.paragraph_wrapped(Face::Mono, 12.0, x, y, w, &folder, pal.muted, Wrap::Anywhere) + 14.0;

    // The facts.
    let last = st.last_account.as_ref().filter(|(id, _)| *id == s.id).map(|(_, a)| a.clone());
    let now = now_ms();
    let when = format!(
        "{}  ({})",
        ago(now, s.last_active_ms),
        local_date_time(s.last_active_ms, claude_switch_core::clock::local_offset_minutes())
    );
    let mut facts: Vec<(&str, String)> = if s.is_native() {
        let live_tab = st.native_tab_of(&s.id).and_then(|t| t.native.as_ref());
        let model = live_tab.map(|n| n.model.as_str()).or(s.model.as_deref()).unwrap_or("Unknown").to_owned();
        let endpoint = live_tab
            .map(|n| n.endpoint.clone())
            .or_else(|| s.endpoint.clone())
            .or_else(|| {
                // Only infer an endpoint for legacy history when EXACTLY ONE configured endpoint
                // offers the model; never guess the first configured service (B17).
                s.model.as_deref().and_then(|m| {
                    let mut matches =
                        st.config.native_agent.endpoints.iter().filter(|e| e.models.iter().any(|x| x.id == m));
                    let first = matches.next()?;
                    matches.next().is_none().then(|| first.name.clone())
                })
            })
            .unwrap_or_else(|| "Unknown".into());
        vec![
            ("Model", model),
            ("Endpoint", endpoint),
            ("Branch", s.branch.clone().unwrap_or_else(|| "none".into())),
            ("Last active", when),
            ("Size", mdshared_app::fmt::size(s.bytes)),
        ]
    } else {
        vec![
            ("Branch", s.branch.clone().unwrap_or_else(|| "none".into())),
            ("Last active", when),
            ("Size", mdshared_app::fmt::size(s.bytes)),
            ("Last ran in", if s.last_app == App::Cli { "the CLI".into() } else { "the desktop app".into() }),
            // Its value has a colour dot and is drawn over the empty cell below; the row is here so the label column fits it.
            ("Last ran as", String::new()),
        ]
    };
    if !s.is_native() && s.archived {
        facts.push(("Desktop archive", "yes".into()));
    }
    if let Some(from) = st.marks.handover_from(&s.id) {
        facts.push(("Handed over from", from.to_owned()));
    }
    if let Some(to_id) = st.marks.handed_over_to(&s.id) {
        let to_title = st
            .by_id
            .get(to_id)
            .and_then(|&i| st.sessions.get(i))
            .map(|dest| st.title_of(dest).to_owned())
            .or_else(|| st.marks.name(to_id).map(str::to_owned))
            .unwrap_or_else(|| to_id.to_owned());
        facts.push(("Handed over to", to_title));
    }
    if let Some(topic) = st.marks.topic(&s.id) {
        facts.push(("Topic", topic.to_owned()));
    }
    if let Some(about) = st.meaning_summary(&s.id) {
        facts.push(("About", about.to_owned()));
    }
    facts.push(("Session", s.id.clone()));
    // The toolkit's grid measures the label column and wraps a long value (an About text). The
    // "Last ran as" value has a colour dot, so the grid holds an empty cell and the dot and name
    // are drawn in it.
    let mut grid = PropGrid::new();
    for (label, value) in &facts {
        grid.row(label, value);
    }
    let mut layout = propgrid::measure(p, &pal, &grid, x, y, w);
    // The session id stays on one line: a column too narrow for it shows its two ends.
    let id_row = facts.len() - 1;
    if let Some(room) = layout.place(id_row).map(|place| place.value.w)
        && p.measure(Face::Ui, propgrid::TEXT, &s.id) > room
    {
        grid.set_value(id_row, &elide_middle(p, &s.id, room));
        layout = propgrid::measure(p, &pal, &grid, x, y, w);
    }
    propgrid::draw(p, &pal, &grid, &layout, false);
    if !s.is_native()
        && let Some(cell) = layout.place(LAST_RAN_AS).map(|place| place.value)
    {
        let cy = cell.y + propgrid::line_height(p) / 2.0;
        if let Some(slug) = &last {
            p.rbox(Rect::new(cell.x, cy - 5.0, 10.0, 10.0), 5.0, st.account_color(slug));
            p.text(
                Face::Ui,
                propgrid::TEXT,
                cell.x + 16.0,
                cy,
                &st.account_name(slug),
                pal.text,
                (cell.w - 16.0).max(0.0),
            );
        } else {
            p.text(Face::Ui, propgrid::TEXT, cell.x, cy, "Unknown", pal.muted, cell.w);
        }
    }
    y += layout.height + 14.0;
    y = crate::conversation_draw::size(st, p, x, y, w);
    if !s.is_native() {
        y = crate::folder_defaults::draw_details(st, p, x, y, w, &s.cwd, s.last_app);
    }

    // Open, or where it runs.
    if s.is_native() {
        let open_label = if st.native_tab_of(&s.id).is_some() {
            let text = "It runs in a native agent tab of this window. Opening it shows that tab.";
            let bar = InfoBar::new(Severity::Info, "Open in a tab", text).closable(false);
            let h = bar.height(p, w);
            draw_infobar(p, &pal, Rect::new(x, y, w, h), &bar, None);
            y += h + 10.0;
            "Switch to tab"
        } else if let Some(owner) = st.native_locked_elsewhere(&s.id) {
            let detail = if owner.is_empty() { String::new() } else { format!(" ({owner})") };
            let text = format!(
                "This session is open for writing in another process{detail}. Opening it shows a read-only view."
            );
            let bar = InfoBar::new(Severity::Warning, "Open elsewhere", text).closable(false);
            let h = bar.height(p, w);
            draw_infobar(p, &pal, Rect::new(x, y, w, h), &bar, None);
            y += h + 10.0;
            "Open read-only"
        } else {
            "Open in native tab"
        };
        let mut buttons = vec![(open_label, true, Target::OpenDefault), ("Hand over…", false, Target::HandoverSession)];
        if st.handover_archive_ready(&s) {
            buttons.push(("Archive", false, Target::ArchiveSelected));
        }
        let mut bx = x;
        for (label, primary, t) in buttons {
            let bw = (p.measure(Face::Semibold, 13.0, label) + 32.0).round().min(w);
            if bx > x && bx + bw > x + w {
                bx = x;
                y += 40.0;
            }
            let r = Rect::new(bx, y, bw, 32.0);
            draw_dialog_button(p, &pal, r, label, primary, st.hover == Some(t), st.pressed == Some(t));
            st.hits.push((r, t));
            bx += bw + 8.0;
        }
        y += 32.0 + 26.0;
    } else if let Some(acct) = st.tab_account(&s.id) {
        let text = format!("It runs in a tab of this window as {}. Opening it shows that tab.", st.account_name(&acct));
        let bar = InfoBar::new(Severity::Info, "Open in a tab", text).closable(false);
        let h = bar.height(p, w);
        draw_infobar(p, &pal, Rect::new(x, y, w, h), &bar, None);
        y += h + 22.0;
    } else if let Some(r) = st.running_of(&s.id).cloned() {
        let bar = InfoBar::new(Severity::Warning, "Open elsewhere", st.already_open_text(&r)).closable(false);
        let h = bar.height(p, w);
        draw_infobar(p, &pal, Rect::new(x, y, w, h), &bar, None);
        y += h + 10.0;
        // The way out while it runs elsewhere: a copy, which is a session of its own.
        let label = "Open a copy in CLI";
        let r = Rect::new(x, y, (p.measure(Face::Semibold, 13.0, label) + 32.0).round(), 32.0);
        let t = Target::OpenCopy;
        draw_dialog_button(p, &pal, r, label, false, st.hover == Some(t), st.pressed == Some(t));
        st.hits.push((r, t));
        y += 32.0 + 26.0;
    } else {
        let (slug, app) = st.session_open(&s.id).unwrap_or_else(|| {
            let (slug, app) = st.folder_open(&s.cwd, s.last_app);
            (slug.to_owned(), app)
        });
        let name = st.account_name(&slug);
        let app = if app == App::Cli { "CLI" } else { "Desktop" };
        let mut buttons = vec![
            (format!("Open in {app} as {name}"), true, Target::OpenDefault),
            ("Open as\u{2026}".to_string(), false, Target::OpenAs),
        ];
        if st.handover_archive_ready(&s) {
            buttons.push(("Archive".to_string(), false, Target::ArchiveSelected));
        }
        let mut bx = x;
        for (label, primary, t) in buttons {
            let bw = (p.measure(Face::Semibold, 13.0, &label) + 32.0).round().min(w);
            if bx > x && bx + bw > x + w {
                bx = x;
                y += 40.0;
            }
            let r = Rect::new(bx, y, bw, 32.0);
            draw_dialog_button(p, &pal, r, &label, primary, st.hover == Some(t), st.pressed == Some(t));
            st.hits.push((r, t));
            bx += bw + 8.0;
        }
        y += 32.0 + 26.0;
    }

    y = crate::compact_dialog::draw_history_row(st, p, &s.id, x, y, w, area);
    y = related(st, p, area, Rect::new(x, y, w, 0.0));

    // The conversation, drawn as Chat draws it, in a region that scrolls on its own: as tall as
    // the pane less its heading, so scrolling the details to their end shows it whole.
    p.fill(Rect::new(x, y - 12.0, w, p.px()), pal.line);
    p.text(Face::Semibold, 13.0, x, y + 8.0, "Conversation", pal.text, w);
    y += 22.0;
    let region = Rect::new(area.x + PAD - 12.0, y, area.w - 2.0 * (PAD - 12.0) - 8.0, conversation_height(area.h));
    match st.details_reader.as_mut().filter(|r| r.id == s.id) {
        Some(reader) => {
            let diff = crate::view::look::Diff::from_ansi(&st.term_colours.0.ansi);
            let now = std::time::Instant::now();
            let mouse = if st.dialog.is_none() { st.mouse } else { (-1.0, -1.0) };
            reader.draw(p, &pal, (region, area), diff, mouse, now, false);
        }
        None => {
            p.text(Face::Ui, 13.0, x, y + 8.0, "The conversation could not be read.", pal.muted, w);
        }
    }
    y = region.bottom();
    let content = (y + offset + 8.0 - area.y).max(0.0);
    st.details_scroll.max = (content - area.h).max(0.0);
    for (r, _) in &mut st.hits[first_hit..] {
        let bottom = r.bottom().min(area.bottom());
        r.y = r.y.max(area.y);
        r.h = (bottom - r.y).max(0.0);
    }
    if let Some((track, thumb)) = mdshared_ui::scroll::scrollbar(area, content, area.h, offset) {
        mdshared_ui::scroll::draw_scrollbar(p, &pal, track, thumb, false);
    }
    p.restore(old);
    if std::mem::take(&mut st.details_scroll.conversation) && offset != st.details_scroll.max {
        st.details_scroll.offset = st.details_scroll.max;
        st.hits.truncate(first_hit);
        draw(st, p, area);
    }
}

/// `text` cut in the middle with an ellipsis so that it is at most `room` wide (as the grid's
/// values are drawn); the whole text when it fits.
pub(crate) fn elide_middle(p: &mut Painter, text: &str, room: f32) -> String {
    let chars: Vec<char> = text.chars().collect();
    let width = |p: &mut Painter, s: &str| p.measure(Face::Ui, propgrid::TEXT, s);
    if width(p, text) <= room {
        return text.to_owned();
    }
    // The most characters kept at the two ends that still fit, the front one a character longer.
    let make = |keep: usize| {
        let (front, back) = (keep.div_ceil(2), keep / 2);
        format!(
            "{}\u{2026}{}",
            chars[..front].iter().collect::<String>(),
            chars[chars.len() - back..].iter().collect::<String>()
        )
    };
    let mut best = make(0);
    for keep in 1..chars.len() {
        let shown = make(keep);
        if width(p, &shown) > room {
            break;
        }
        best = shown;
    }
    best
}

/// The details conversation's height in a pane `h` tall: the pane less the room of its heading,
/// and never so short that a message does not fit.
fn conversation_height(h: f32) -> f32 {
    (h - 44.0).max(280.0)
}

impl AppState {
    /// The selected session's conversation, while the Sessions page shows it.
    pub(crate) fn shown_reader(&mut self) -> Option<&mut crate::view::reader::Reader> {
        if self.terminal_shown() || self.tabs.workers_shown() {
            return None;
        }
        let selected = self.selected.as_deref()?;
        self.details_reader.as_mut().filter(|r| r.id == selected)
    }

    /// Reads the shown conversation again (on the window's one-second feed timer).
    pub(crate) fn poll_details(&mut self) -> bool {
        self.shown_reader().map(|r| r.poll()).is_some()
    }

    /// The wheel over the details conversation: true when it scrolled.
    pub(crate) fn details_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        self.shown_reader().is_some_and(|r| r.wheel(x, y, dy))
    }
}

fn related_candidate(selected: Option<&str>, id: &str) -> bool {
    selected.is_none_or(|selected| !selected.eq_ignore_ascii_case(id))
}

fn related(st: &mut AppState, p: &mut Painter, view: Rect, r: Rect) -> f32 {
    let pal = *st.pal();
    let mut y = r.y;
    p.fill(Rect::new(r.x, y - 12.0, r.w, p.px()), pal.line);
    p.text(Face::Semibold, 13.0, r.x, y + 8.0, "Related", pal.text, r.w);
    y += 24.0;
    let start = y;
    for (i, (id, relation)) in st.grouping.related.iter().enumerate() {
        if !related_candidate(st.selected.as_deref(), id) {
            continue;
        }
        let Some(s) = st.by_id.get(id).map(|&j| &st.sessions[j]).filter(|s| st.related_visible(s)) else { continue };
        let hit = Rect::new(r.x, y, r.w, 24.0);
        y += hit.h;
        if hit.bottom() <= view.y || hit.y >= view.bottom() {
            continue;
        }
        let target = Target::Related(i);
        if st.hover == Some(target) {
            p.rbox(hit, 5.0, pal.hover);
        }
        let side =
            if st.is_archived(s) { format!("{} · Archived", relation.label()) } else { relation.label().into() };
        let right = p.text_right(Face::Ui, 11.0, hit.right() - 4.0, hit.cy(), &side, pal.muted);
        p.text(Face::Ui, 12.0, hit.x + 4.0, hit.cy(), st.title_of(s), pal.text, (hit.w - right - 16.0).max(0.0));
        st.hits.push((hit, target));
    }
    if y == start {
        let message = if st.grouping.pending.as_ref().is_some_and(|j| j.running()) {
            "Comparing prompts…"
        } else {
            "No related sessions."
        };
        p.text(Face::Ui, 12.0, r.x, y + 9.0, message, pal.muted, r.w);
        y += 24.0;
    }
    y + 22.0
}

/// The day and minute of a time in ms since 1970, on a clock `offset` minutes east of UTC.
pub fn local_date_time(ms: u64, offset: i32) -> String {
    mdshared_app::fmt::date_time((ms / 1000) as i64, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_details_conversation_lets_go_of_the_keys_when_the_keyboard_moves_away() {
        use crate::state::Focus;
        use mdshared_ui::keys::{KeyName, Mods};
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        st.select_first();
        let file = st.selected_session().unwrap().file.clone();
        let reader = st.shown_reader().unwrap();
        assert_eq!(reader.file, file, "keyed by the transcript as well as the id");
        reader.focused = true;
        let ctrl = Mods { ctrl: true, ..Default::default() };
        st.focus = Focus::Search;
        assert!(!st.session_key(800.0, &KeyName::Char('a'), ctrl), "Ctrl+A goes to the search field");
        assert!(!st.shown_reader().unwrap().focused, "and the conversation let go");
        st.focus = Focus::List;
        assert!(!st.session_key(800.0, &KeyName::Char('a'), ctrl), "nor does it take them back by itself");
    }

    #[test]
    fn related_rows_never_include_the_selected_session_even_with_different_id_case() {
        assert!(!related_candidate(Some("A-123"), "a-123"));
        assert!(related_candidate(Some("A-123"), "A-124"));
    }

    #[test]
    fn the_time_is_shown_on_the_local_clock() {
        let at = 1_764_191_400_000; // 2025-11-26 21:10 UTC
        assert_eq!(local_date_time(at, 0), "2025-11-26 21:10");
        assert_eq!(local_date_time(at, 60), "2025-11-26 22:10");
        assert_eq!(local_date_time(at, 180), "2025-11-27 00:10");
        assert_eq!(local_date_time(at, -300), "2025-11-26 16:10");
    }
}
