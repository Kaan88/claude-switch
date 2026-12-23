//! The session list: group headings and session rows, laid out by
//! `sections::Sections` so only the rows in view are drawn. Also the relative times.

pub mod field_chips;
pub mod grouping;
pub mod model;
pub mod native;
pub mod opencode;
pub mod search;

use claude_switch_core::grouping::Mode;
use std::time::{SystemTime, UNIX_EPOCH};

use mdshared_ui::anim::{Animator, document};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::pane::draw_row_fill;
use mdshared_ui::rows::Nav;
use mdshared_ui::scroll::draw_scrollbar;
use mdshared_ui::sections::Entry;
use mdshared_ui::tokens::legible;

use crate::state::{AppState, Focus, Msg, Target};
use model::Filter;

const CONTROLS_H: f32 = 101.0;

/// The controls' height: the field chips add a row while the search box has text.
fn controls_h(st: &AppState) -> f32 {
    CONTROLS_H + if st.field_chips_shown() { field_chips::ROW_H } else { 0.0 }
}

fn control_rects(r: Rect) -> (Rect, Rect, Rect) {
    // Share the grouping line so the viewport and Page Up/Down distance
    // stay exactly as they were before adding the history switch.
    let archive = if r.w < 320.0 { 90.0 } else { 99.0 };
    let switch = if r.w >= 428.0 { 188.0 } else { 106.0 };
    let group = (r.w - 24.0 - archive - switch - 12.0).clamp(62.0, 148.0);
    (
        Rect::new(r.x + 12.0, r.y + 8.0, r.w - 24.0, 28.0),
        Rect::new(r.x + 12.0, r.y + 40.0, group, 28.0),
        Rect::new(r.right() - archive - 12.0, r.y + 40.0, archive, 28.0),
    )
}

pub fn now_ms() -> u64 {
    #[cfg(test)]
    if let Some(fixed) = FIXED_NOW.get() {
        return fixed;
    }
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
thread_local! {
    static FIXED_NOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// For tests: [`now_ms`] stands still on this thread as long as this lives, so that two pictures of
/// the window show the same ages.
#[cfg(test)]
pub(crate) struct FixedNow(());

#[cfg(test)]
impl FixedNow {
    pub(crate) fn start() -> Self {
        FIXED_NOW.set(Some(now_ms()));
        Self(())
    }
}

#[cfg(test)]
impl Drop for FixedNow {
    fn drop(&mut self) {
        FIXED_NOW.set(None);
    }
}

/// "just now", "5 min ago", "3 h ago", "2 days ago", then the date, in local time.
pub fn ago(now_ms: u64, then_ms: u64) -> String {
    ago_by(now_ms, then_ms, crate::local_clock::at)
}

/// [`ago`] with the date by `clock`, which gives the local time of an instant.
fn ago_by(now_ms: u64, then_ms: u64, clock: impl Fn(i64) -> mdshared_app::fmt::Civil) -> String {
    if then_ms == 0 {
        return "unknown".into();
    }
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..1_209_600 => format!("{} days ago", secs / 86_400),
        _ => crate::local_clock::date(clock((then_ms / 1000) as i64)),
    }
}

pub fn draw(st: &mut AppState, cx: &mut mdshared_ui::host::Cx<'_, Msg>, p: &mut Painter, area: Rect) {
    let now = cx.now();
    for r in draw_with(st, cx.anim(), p, area, now) {
        st.animation.regions.push(r);
    }
    // The strip's elapsed time ticks even with reduced motion, when nothing animates.
    if st.compact.jobs.list.iter().any(|j| j.state == crate::handover_jobs::State::Writing) {
        cx.wake_at(now + std::time::Duration::from_secs(1));
    }
}

/// [`draw_with`] at the current time, for tests that draw the list under another layer.
#[cfg(test)]
pub(crate) fn draw_in(st: &mut AppState, anim: &mut Animator, p: &mut Painter, area: Rect) -> Vec<Rect> {
    draw_with(st, anim, p, area, std::time::Instant::now())
}

/// [`draw`] without a window: returns what to keep redrawing.
pub fn draw_with(
    st: &mut AppState,
    anim: &mut Animator,
    p: &mut Painter,
    area: Rect,
    now: std::time::Instant,
) -> Vec<Rect> {
    let mut moving = Vec::new();
    let pal = *st.pal();
    refresh_last_accounts(st);
    p.fill(area, pal.pane);
    controls(st, p, area);
    // Background handovers, between the filter chips and the list; no room when there are none.
    let controls = controls_h(st);
    let strip = Rect::new(area.x, area.y + controls, area.w, crate::handover_jobs::strip_height(st));
    moving.extend(crate::handover_jobs::draw_strip(st, p, strip, now, Some(&mut *anim)));
    let top = controls + strip.h;
    let area = Rect::new(area.x, area.y + top, area.w, (area.h - top).max(0.0));
    st.list_area = area;
    st.list_scroll_track = None;
    st.sections.view = area.h;
    st.sections.scroll = st.sections.clamp_scroll(st.sections.scroll);
    st.hits.push((area, Target::ListBlank));
    if st.groups.is_empty() && st.conversation_search.on {
        return moving;
    }
    if st.groups.is_empty() {
        let text = empty_list_text(st);
        p.text_center(Face::Ui, 13.0, Rect::new(area.x, area.y + 40.0, area.w, 24.0), text, pal.muted);
        if st.offers_conversation_search() {
            let target = Target::SearchInConversations;
            let label = "Search in conversations";
            let w = (p.measure(Face::Ui, 13.0, label) + 32.0).min(area.w - 24.0).max(0.0);
            let button = Rect::new(area.cx() - w / 2.0, area.y + 72.0, w, 28.0);
            let (hover, pressed) = (st.hover == Some(target), st.pressed == Some(target));
            mdshared_ui::overlay::draw_dialog_button(p, &pal, button, label, false, hover, pressed);
            st.hits.push((button, target));
        }
        return moving;
    }
    let old = p.clip(area);
    let now = now_ms();
    let cursor = st.selected.as_ref().and_then(|id| st.entry_of(id)).or_else(|| st.history_cursor());
    let first_hit = st.hits.len();
    for i in st.sections.visible() {
        let r = st.sections.rect(area, i);
        match st.sections.entry(i) {
            Some(Entry::Heading(g)) => heading(st, p, r, g, i, now),
            Some(Entry::Row { .. }) if row(st, anim, p, r, i, cursor == Some(i), now) => moving.push(r),
            _ => {}
        }
    }
    if let Some((i, r)) = st.sections.sticky(area)
        && let Some(Entry::Heading(g)) = st.sections.entry(i)
    {
        heading(st, p, r, g, i, now);
    }
    for (r, _) in &mut st.hits[first_hit..] {
        let bottom = r.bottom().min(area.bottom());
        r.y = r.y.max(area.y);
        r.h = (bottom - r.y).max(0.0);
    }
    if let Some((track, thumb)) = st.sections.thumb(area) {
        draw_scrollbar(p, &pal, track, thumb, st.list_bar_active());
        st.list_scroll_track = Some((track, thumb));
    }
    p.restore(old);
    moving
}

impl AppState {
    /// The tooltip of the grouping button, which means a different thing in each list mode.
    pub(crate) fn grouping_tip(&self, target: Target) -> Option<String> {
        if target != Target::ListGrouping {
            return None;
        }
        let mode = self.list_mode();
        Some(match mode {
            Mode::Projects => "Group sessions by project or by folder".into(),
            Mode::Topics => "Group sessions by meaning instead of by the topics you gave them".into(),
            _ => "Group sessions into sittings: work in one project within 30 minutes".into(),
        })
    }
}

fn controls(st: &mut AppState, p: &mut Painter, r: Rect) {
    let pal = *st.pal();
    let height = controls_h(st);
    p.fill(Rect::new(r.x, r.y, r.w, height), pal.bar);
    let (seg, grouping, menu) = control_rects(r);
    let target = Target::ArchiveMenu;
    let label = if st.filter == Filter::Archived && !st.archive_picks.is_empty() {
        format!("Archive · {} ▾", st.archive_picks.len())
    } else {
        "Archive ▾".into()
    };
    mdshared_ui::overlay::draw_dialog_button(
        p,
        &pal,
        menu,
        &label,
        false,
        st.hover == Some(target),
        st.pressed == Some(target),
    );
    st.hits.push((menu, target));
    let searching = st.conversation_search.on;
    if searching {
        let count = st.groups.first().map_or(0, |g| g.rows.len());
        crate::conversation_draw::search_status(st, p, Rect::new(r.x, r.y, r.w, r.h), count);
    } else {
        p.frame(seg, 7.0, pal.field, pal.line);
        let mode = st.list_mode();
        let by_meaning = mode == Mode::Topics && st.config.meaning.on();
        if matches!(mode, Mode::Projects | Mode::Recent) || by_meaning {
            let (label, on) = match mode {
                Mode::Projects => {
                    (if st.config.group_by_folder { "Group by: Folder" } else { "Group by: Project" }, false)
                }
                Mode::Topics => ("By meaning", st.config.meaning.group_topics),
                _ => ("Sittings", st.config.show_sittings),
            };
            let label = if grouping.w < 125.0 { label.strip_prefix("Group by: ").unwrap_or(label) } else { label };
            let target = Target::ListGrouping;
            mdshared_ui::overlay::draw_dialog_button(
                p,
                &pal,
                grouping,
                label,
                on,
                st.hover == Some(target),
                st.pressed == Some(target),
            );
            st.hits.push((grouping, target));
        }
    }
    let modes = if st.grouping.topics { 4 } else { 3 };
    let pill_w = (seg.w - 4.0) / modes as f32;
    for (i, mode) in Mode::ALL.into_iter().take(modes).enumerate().filter(|_| !searching) {
        let target = Target::ListMode(mode);
        let selected = st.list_mode() == mode;
        let pill = Rect::new(seg.x + 2.0 + i as f32 * pill_w, seg.y + 2.0, pill_w, 24.0);
        if selected || st.hover == Some(target) {
            p.rbox(pill, 5.0, if selected { pal.on } else { pal.hover });
        }
        p.text_center(Face::Semibold, 12.0, pill, mode.label(), if selected { pal.text } else { pal.muted });
        st.hits.push((pill, target));
    }
    let visible: Vec<_> = Filter::ALL
        .into_iter()
        .filter(|f| match f {
            Filter::Hidden => st.config.show_hidden,
            Filter::Archived => st.archive_count != 0,
            _ => true,
        })
        .collect();
    let gap = 4.0;
    let widths: Vec<_> = visible.iter().map(|f| p.measure(Face::Semibold, 11.5, f.label()) + 14.0).collect();
    let total = widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
    let scale = ((r.w - 24.0) / total).clamp(0.0, 1.0);
    let mut x = r.x + 12.0;
    for (&filter, width) in visible.iter().zip(widths) {
        let rect = Rect::new(x, r.y + 74.0, width * scale, 22.0);
        let target = Target::ListFilter(filter);
        let on = st.filter == filter;
        p.frame(
            rect,
            10.0,
            if on {
                pal.on
            } else if st.hover == Some(target) {
                pal.hover
            } else {
                pal.bar
            },
            if on { pal.accent } else { pal.line },
        );
        p.text_center(Face::Semibold, 11.5, rect, filter.label(), if on { pal.text } else { pal.muted });
        st.hits.push((rect, target));
        x += (width + gap) * scale;
    }
    use mdshared_ui::toggle::{self, Toggle};
    let t = Target::OpenCodeSessions;
    let left = grouping.right() + 6.0;
    let line = Rect::new(left, grouping.y, (menu.x - left - 6.0).max(toggle::TOGGLE_W), grouping.h);
    let switch = Rect::new(line.x, line.cy() - toggle::TOGGLE_H / 2., toggle::TOGGLE_W, toggle::TOGGLE_H);
    toggle::draw_toggle(
        p,
        &pal,
        switch,
        &Toggle::new(st.config.show_opencode_sessions),
        toggle::Look { hovered: st.hover == Some(t), ..Default::default() },
    );
    let x = switch.right() + 6.0;
    let room = (line.right() - x).max(0.0);
    let label = if p.measure(Face::Ui, 12., opencode::LABEL) <= room { opencode::LABEL } else { "OpenCode" };
    let y = if st.oc_history.failed { line.cy() - 6.5 } else { line.cy() };
    p.text(Face::Ui, 12., x, y, label, pal.text, room);
    if st.oc_history.failed {
        p.text(Face::Ui, 11., x, line.cy() + 6.5, "Unavailable", pal.muted, room);
    }
    st.hits.push((line, t));
    if st.field_chips_shown() {
        field_chips::draw(st, p, r, r.y + CONTROLS_H - 1.0);
    }
    p.fill(Rect::new(r.x, r.y + height - p.px(), r.w, p.px()), pal.line);
}

pub fn draw_undo(st: &mut AppState, p: &mut Painter, window: Rect) {
    let Some(undo) = &st.undo_hide else { return };
    let pal = *st.pal();
    let r = Rect::new(window.cx() - 111.0, window.bottom() - 54.0, 222.0, 38.0);
    st.animation.overlay(r);
    p.frame(r, crate::windowlook::Cards::for_frame(st, p).decoration(8.0), pal.bar, pal.line);
    p.text(
        Face::Ui,
        13.0,
        r.x + 13.0,
        r.cy(),
        if undo.folder { "Folder hidden" } else { "Session hidden" },
        pal.text,
        132.0,
    );
    let button = Rect::new(r.right() - 70.0, r.y + 5.0, 64.0, 28.0);
    mdshared_ui::overlay::draw_dialog_button(
        p,
        &pal,
        button,
        "Undo",
        false,
        st.hover == Some(Target::UndoHide),
        st.pressed == Some(Target::UndoHide),
    );
    st.hits.push((button, Target::UndoHide));
}

pub(super) fn folder_heading_path<'a>(st: &'a AppState, vg: &crate::state::ViewGroup) -> Option<&'a std::path::Path> {
    vg.key.strip_prefix("folder:")?;
    vg.rows.iter().find_map(|&i| st.sessions.get(i).map(|s| s.cwd.as_path())).or_else(|| {
        let i = vg.rows.first()?.checked_sub(st.sessions.len())?;
        Some(st.oc_history.rows.get(i)?.1.as_path())
    })
}

fn heading(st: &mut AppState, p: &mut Painter, r: Rect, g: usize, i: usize, now: u64) {
    let pal = *st.pal();
    p.fill(r, pal.pane);
    if st.hover == Some(Target::Entry(i)) {
        p.rbox(r.inset(2.0), 5.0, pal.hover);
    }
    let open = if st.sections.is_collapsed(g) { 0.0 } else { 1.0 };
    glyph::draw_disclosure(p, r.x + 16.0, r.cy(), 12.0, open, pal.muted);
    let vg = &st.groups[g];
    let summary = st.project_heading_summary(vg, now);
    let max_name = if summary.is_some() { r.w * 0.27 } else { r.w * 0.55 };
    let name_w = p.text(Face::Semibold, 12.5, r.x + 28.0, r.cy(), &vg.name, pal.text, max_name);
    let count = vg.rows.len().to_string();
    p.text(Face::Ui, 12.0, r.x + 36.0 + name_w, r.cy(), &count, pal.muted, 60.0);
    let path = folder_heading_path(st, vg).map(|path| path.display().to_string());
    if let Some(path) = summary.as_deref().or(path.as_deref()) {
        let x = r.x + 43.0 + name_w + p.measure(Face::Ui, 12.0, &count);
        let color = if summary.is_some() { pal.muted } else { pal.faint };
        p.text(Face::Ui, 11.5, x, r.cy(), path, color, (r.right() - 12.0 - x).max(0.0));
    }
    p.fill(Rect::new(r.x + 10.0, r.bottom() - p.px(), r.w - 20.0, p.px()), pal.line);
    st.hits.push((r, Target::Entry(i)));
}

/// The launch history's last accounts as last read, with what they were read against.
#[derive(Default)]
pub struct LastAccounts {
    stamp: Option<crate::auto_handover::Stamp>,
    /// The accounts known then: the history names only those (`launch::last_accounts`).
    known: Vec<String>,
    by_id: std::collections::BTreeMap<String, String>,
}

/// The account a session's dot shows: its tab's, its running record's, else the one it last ran
/// as (the launch history, read again only when the file or the accounts changed, then the
/// Desktop index), never an account that is no longer there (as `launch::last_account`).
pub(crate) fn row_account(st: &AppState, s: &claude_switch_core::Session) -> Option<String> {
    if let Some(account) = st.tab_account(&s.id).or_else(|| st.running_of(&s.id).map(|r| r.account.clone())) {
        return Some(account);
    }
    if st.source.is_demo() {
        return Some(crate::demo::last_account(s));
    }
    let known = |slug: &String| st.config.accounts.iter().any(|a| &a.slug == slug);
    st.last_accounts
        .by_id
        .get(&s.id.to_ascii_lowercase())
        .filter(|slug| known(slug))
        .cloned()
        .or_else(|| s.desktop_account.clone().filter(known))
}

/// Reads the launch history again when it or the accounts changed since the last frame (one
/// stamp per frame).
pub(crate) fn refresh_last_accounts(st: &mut AppState) {
    let crate::source::Source::Real(roots) = &st.source else { return };
    let file = claude_switch_core::launch::history_file(roots);
    let stamp = crate::auto_handover::stamp(&file);
    let known: Vec<String> = st.config.accounts.iter().map(|a| a.slug.clone()).collect();
    if stamp.is_some() && stamp == st.last_accounts.stamp && known == st.last_accounts.known {
        return;
    }
    let by_id = claude_switch_core::launch::last_accounts(roots, &st.config);
    st.last_accounts = LastAccounts { stamp, known, by_id };
}

fn row(st: &mut AppState, anim: &mut Animator, p: &mut Painter, r: Rect, i: usize, selected: bool, now: u64) -> bool {
    let pal = *st.pal();
    if let Some((s, folder)) = st.history_at(i) {
        let area = Rect::new(r.x + 6., r.y + 1., r.w - 12., r.h - 2.);
        let target = Target::Entry(i);
        draw_row_fill(p, &pal, area, st.hover == Some(target), st.pressed == Some(target), selected);
        let x = area.x + 12.;
        let badge = Rect::new(x, area.cy() + 1., 67., 18.);
        p.frame(badge, 5., pal.on, pal.line);
        p.text_center(Face::Semibold, 11., badge, "OpenCode", pal.text);
        let age = ago(now, s.updated);
        let ax = area.right() - 10. - p.measure(Face::Ui, 11.5, &age);
        p.text(Face::Ui, 11.5, ax, area.cy() - 10., &age, pal.muted, area.right() - ax);
        p.text(Face::Semibold, 13., x, area.cy() - 10., &s.title, pal.text, (ax - x - 8.).max(0.));
        p.text(
            Face::Ui,
            12.,
            badge.right() + 7.,
            badge.cy(),
            &claude_switch_core::sessions::folder_name(folder),
            pal.muted,
            area.right() - badge.right() - 16.,
        );
        st.hits.push((r, target));
        return false;
    }
    let Some(si) = st.session_at(i) else { return false };
    let s = &st.sessions[si];
    let rr = Rect::new(r.x + 6.0, r.y + 1.0, r.w - 12.0, r.h - 2.0);
    let hovered = matches!(st.hover, Some(Target::Entry(e) | Target::Pin(e)) if e == i);
    let pressed = st.pressed == Some(Target::Entry(i));
    let moving = if st.high_contrast {
        draw_row_fill(p, &pal, rr, hovered, pressed, selected);
        false
    } else {
        let hover = anim.toggle(("session-hover", &s.id), hovered && !selected, document::HOVER);
        let select = anim.toggle(("session-selected", &s.id), selected, document::HOVER);
        p.rbox_a(rr, 5.0, if pressed { pal.press } else { pal.hover }, hover);
        p.rbox_a(rr, 5.0, pal.on, select);
        p.rbox_a(Rect::new(rr.x, rr.y + 7.0, 3.0, rr.h - 14.0), 1.5, pal.accent, select);
        hover != f32::from(u8::from(hovered && !selected)) || select != f32::from(u8::from(selected))
    };
    if selected && st.key_used && st.focus == Focus::List {
        mdshared_ui::focus::draw_ring(p, &pal, rr, 5.0);
    }
    let flags = st.row_flags(s);
    let archived = st.is_archived(s);
    let x = rr.x + 24.0;
    let right = rr.right() - 10.0;
    let line1 = rr.y + 13.0;
    let line2 = rr.y + 31.0;
    let snippets = st.conversation_search.hits(&s.id);
    let grouping = !st.conversation_search.on;
    if grouping && let Some(&(first, last)) = st.grouping.brackets.get(&si) {
        let top = if first { r.y + 6.0 } else { r.y };
        let end = if last { r.bottom() - 6.0 } else { r.bottom() };
        let x = r.x + 8.0;
        p.fill(Rect::new(x, top, p.px(), end - top), pal.muted);
        if first {
            p.fill(Rect::new(x, top, 5.0, p.px()), pal.muted);
        }
        if last {
            p.fill(Rect::new(x, end - p.px(), 5.0, p.px()), pal.muted);
        }
    }
    let line3 = if snippets.is_some() { rr.bottom() - 10.0 } else { rr.y + 48.0 };
    // The account's dot for Claude sessions (with a running ring); for native sessions, Scout
    // (idle when resting, animated 1.5 s loop while working and visible, reduced when animations off; L12).
    if s.is_native() {
        let under = if selected {
            pal.on
        } else if hovered {
            pal.hover
        } else {
            pal.pane
        };
        let icon_rect = Rect::new(rr.x + 5.0, line1 - 8.0, 16.0, 16.0);
        let visible = st.dialog.is_none() && st.palette.is_none();
        let frame = st.tabs.activity.scout_frame(flags.working, visible, icon_rect);
        crate::scout_icon::draw(p, icon_rect, under, frame);
    } else {
        let account = row_account(st, s);
        let c = account.as_deref().map_or(pal.accent, |acct| st.account_color(acct));
        if account.is_some() {
            p.rbox(Rect::new(rr.x + 9.0, line1 - 4.0, 8.0, 8.0), 4.0, c);
        }
        if flags.running {
            p.ring(rr.x + 13.0, line1, 6.5, 1.5, c, 1.0);
        }
    }
    let star = Rect::new(right - 23.0, line1 - 10.0, 24.0, 22.0);
    let when = ago(now, s.last_active_ms);
    let time_right = star.x - 5.0;
    let ww = p.text_right(Face::Ui, 11.5, time_right, line1, &when, pal.muted);
    let title_c = if s.archived || archived { pal.muted } else { pal.text };
    p.text(Face::Semibold, 13.0, x, line1, st.title_of(s), title_c, (time_right - ww - 10.0 - x).max(0.0));
    let prompt = if s.last_prompt.is_empty() { "No prompt in the transcript tail" } else { &s.last_prompt };
    if let Some(hits) = snippets {
        crate::conversation_draw::snippets(st, p, Rect::new(x, line2, right - x, 0.0), hits, selected);
    } else {
        p.text(Face::Ui, 12.0, x, line2, prompt, pal.muted, right - x);
    }
    let mut states = Vec::new();
    if archived {
        states.push("Archived");
    }
    if flags.waiting {
        states.push("Waiting for you");
    } else if flags.running {
        states.push("Running");
    }
    if flags.unseen {
        states.push("Unseen");
    }
    if flags.hidden {
        states.push("Hidden");
    }
    let fg = legible(pal.accent, if selected { pal.on } else { pal.pane }, 4.5);
    let status = states.join("  ·  ");
    let status_w =
        if status.is_empty() { 0.0 } else { p.text_right(Face::Semibold, 11.0, right, line3, &status, fg) + 12.0 };
    let mut x = x;
    st.hits.push((r, Target::Entry(i)));
    if grouping && let Some(&count) = st.grouping.earlier.get(&si) {
        let searching = !search::is_blank(st.search.text());
        let expanded = searching || st.thread_key(si).is_some_and(|key| st.grouping.expanded.contains(&key));
        let label = format!("{count} earlier");
        let target = Target::ThreadToggle(si);
        glyph::draw_disclosure(p, x + 5.0, line3, 9.0, f32::from(u8::from(expanded)), pal.muted);
        let label_w = p.text(
            Face::Semibold,
            11.0,
            x + 14.0,
            line3,
            &label,
            if st.hover == Some(target) { pal.accent } else { pal.text },
            95.0,
        );
        if !searching {
            st.hits.push((Rect::new(x - 4.0, line3 - 9.0, label_w + 23.0, 20.0), target));
        }
        x += label_w + 25.0;
    }
    let mut location = crate::session_marks::folder_label(s);
    if grouping
        && st.list_mode() == Mode::Projects
        && !st.config.group_by_folder
        && let Some(project) = st.project(si)
    {
        location = project.location.clone().unwrap_or_default();
        if let Some(branch) = s.branch.as_deref().filter(|b| Some(*b) != project.branch.as_deref()) {
            if !location.is_empty() {
                location.push_str(" · ");
            }
            location.push_str(branch);
        }
    }
    let label = st.marks.handover_from(&s.id).map_or(location.clone(), |from| {
        if location.is_empty() { format!("From {from}") } else { format!("From {from} · {location}") }
    });
    let label = if let Some(to_id) = st.marks.handed_over_to(&s.id) {
        let to_name = st
            .by_id
            .get(to_id)
            .and_then(|&j| st.sessions.get(j))
            .map(|dest| st.title_of(dest).to_owned())
            .or_else(|| st.marks.name(to_id).map(str::to_owned));
        let prefix = match to_name {
            Some(name) if !name.is_empty() => format!("Handed over to {name}"),
            _ => "Handed over".to_owned(),
        };
        if label.is_empty() { prefix } else { format!("{prefix} · {label}") }
    } else {
        label
    };
    let archive_w = if st.handover_archive_ready(s) {
        let target = Target::ArchiveHandover(i);
        let tw = p.measure(Face::Semibold, 11.0, "Archive");
        let bw = tw + 14.0;
        let bx = (right - status_w - bw).max(x);
        let br = Rect::new(bx, line3 - 9.0, bw, 18.0);
        if st.hover == Some(target) {
            p.rbox(br, 4.0, pal.hover);
        }
        p.text_center(Face::Semibold, 11.0, br, "Archive", fg);
        st.hits.push((br, target));
        bw + 10.0
    } else {
        0.0
    };
    p.text(Face::Ui, 11.0, x, line3, &label, pal.muted, (right - status_w - archive_w - x).max(0.0));
    if archived && st.filter == Filter::Archived {
        let target = Target::ArchivePick(i);
        let checked = st.archive_picks.contains(&s.id);
        // The toolkit's check box (2026-12-01); it has no hover state, so the hover fill is the
        // cell's, as the pin's is, and the whole cell stays the hit.
        if st.hover == Some(target) && !checked {
            p.rbox(star, 5.0, pal.hover);
        }
        mdshared_ui::table::draw_check(p, &pal, star, mdshared_ui::check::Tick::new(checked));
        st.hits.push((star, target));
    } else if !archived && (hovered || flags.pinned) {
        if st.hover == Some(Target::Pin(i)) {
            p.rbox(star, 5.0, pal.hover);
        }
        p.text_center(
            Face::Ui,
            16.0,
            star,
            if flags.pinned { "★" } else { "☆" },
            if flags.pinned { fg } else { pal.muted },
        );
        st.hits.push((star, Target::Pin(i)));
    }
    moving
}

/// A key for the list. True when it was used.
pub fn key(st: &mut AppState, k: &mdshared_ui::keys::KeyName) -> bool {
    use mdshared_ui::keys::KeyName;
    if matches!(k, KeyName::Left | KeyName::Right)
        && st.list_mode() == Mode::Threads
        && !st.conversation_search.on
        && search::is_blank(st.search.text())
        && let Some(i) = st.selected.as_ref().and_then(|id| st.by_id.get(id)).copied()
        && st.grouping.earlier.contains_key(&i)
        && let Some(key) = st.thread_key(i)
    {
        if st.grouping.expanded.contains(&key) != (*k == KeyName::Right) {
            st.toggle_thread(i);
        }
        return true;
    }
    let nav = match k {
        KeyName::Up => Nav::Up,
        KeyName::Down => Nav::Down,
        KeyName::PageUp => Nav::PageUp,
        KeyName::PageDown => Nav::PageDown,
        KeyName::Home => Nav::Home,
        KeyName::End => Nav::End,
        _ => return false,
    };
    let cursor = st.selected.clone().and_then(|id| st.entry_of(&id)).or_else(|| st.history_cursor());
    if let Some(e) = st.sections.nav(cursor, nav) {
        click(st, e);
        st.sections.scroll = st.sections.reveal(e);
    }
    true
}

#[derive(PartialEq, Eq)]
pub(crate) enum RowPress {
    Claude(String),
    OpenCode(opencode::Choice),
}

// The host counts clicks by position. A background refresh can put a
// different session under that same position between the two presses.
pub(crate) fn press_entry(st: &mut AppState, entry: usize, clicks: u32, shift: bool) -> Option<u32> {
    let row = st
        .session_at(entry)
        .map(|i| RowPress::Claude(st.sessions[i].id.clone()))
        .or_else(|| st.history_at(entry).map(|r| RowPress::OpenCode(st.oc_history.choice(r))));
    if clicks == 2 && st.list_press.take() != row {
        return None;
    }
    click(st, entry);
    if clicks == 1 {
        st.list_press = row;
        return None;
    }
    if clicks != 2 {
        return None;
    }
    match row? {
        RowPress::Claude(id) => {
            if st.by_id.get(&id).and_then(|&i| st.sessions.get(i)).is_some_and(claude_switch_core::Session::is_native) {
                Some(crate::actions::OPEN_LAST)
            } else {
                Some(crate::actions::row_double_click(shift))
            }
        }
        RowPress::OpenCode(_) => Some(crate::actions::OPEN_LAST),
    }
}

/// A click on an entry: a heading folds its folder, a row is selected.
pub fn click(st: &mut AppState, entry: usize) {
    match st.sections.entry(entry) {
        Some(Entry::Heading(g)) => {
            st.sections.toggle(g);
            if let Some(vg) = st.groups.get(g) {
                let key = vg.key.clone();
                if !st.collapsed.remove(&key) {
                    st.collapsed.insert(key);
                }
            }
        }
        Some(Entry::Row { .. }) => {
            if !st.select_history(entry)
                && let Some(si) = st.session_at(entry)
            {
                let id = st.sessions[si].id.clone();
                st.select(&id);
            }
        }
        None => {}
    }
}

/// What the list says when it has no rows. A search with no word yet (`in:`) is no search.
fn empty_list_text(st: &AppState) -> &'static str {
    if !st.scanned {
        "Reading the sessions\u{2026}"
    } else if search::is_blank(st.search.text()) && st.filter == Filter::All {
        "No sessions to show."
    } else {
        "No sessions match this view."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_list_with_a_filter_waiting_for_its_word_reads_as_no_search() {
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
        st.scanned = true;
        for blank in ["", "in:", "title:\"\""] {
            st.search.set_text(blank);
            assert_eq!(empty_list_text(&st), "No sessions to show.", "{blank}");
        }
        st.search.set_text("in:x");
        assert_eq!(empty_list_text(&st), "No sessions match this view.");
    }

    #[test]
    fn a_stopped_sessions_dot_is_the_account_it_last_ran_as() {
        let scratch = crate::testing::Scratch::new("cs-row-account");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
        st.apply_scan(crate::demo::scan(&st.config));
        st.source = crate::source::Source::Real(roots.clone());
        let mut session = st.sessions.iter().find(|s| !st.row_flags(s).running).unwrap().clone();
        session.desktop_account = None;
        let slug = st.config.accounts[1].slug.clone();
        refresh_last_accounts(&mut st);
        assert_eq!(row_account(&st, &session), None, "nothing says where it ran");
        session.desktop_account = Some(st.config.accounts[0].slug.clone());
        assert_eq!(row_account(&st, &session), session.desktop_account, "the Desktop index");
        std::fs::write(
            claude_switch_core::launch::history_file(&roots),
            serde_json::json!({ session.id.to_ascii_uppercase(): {"account": slug, "at": 1} }).to_string(),
        )
        .unwrap();
        refresh_last_accounts(&mut st);
        assert_eq!(row_account(&st, &session).as_deref(), Some(slug.as_str()), "the verified launch first");
        // An account removed: neither the history nor the Desktop index may name it (review of
        // 5182f36), and the history is read again for the accounts there are now.
        let removed = st.config.accounts.remove(1);
        assert_eq!(removed.slug, slug);
        refresh_last_accounts(&mut st);
        assert!(st.last_accounts.by_id.is_empty(), "read again against the accounts left");
        assert_eq!(row_account(&st, &session), session.desktop_account, "the Desktop index, a known account");
        session.desktop_account = Some(slug.clone());
        assert_eq!(row_account(&st, &session), None, "a removed account is no dot");
        // Added back: the history names it again without the file changing.
        st.config.accounts.push(removed);
        refresh_last_accounts(&mut st);
        assert_eq!(row_account(&st, &session).as_deref(), Some(slug.as_str()));
    }

    #[test]
    fn times_read_as_a_person_says_them() {
        let now = 10_000_000_000;
        assert_eq!(ago(now, now - 5_000), "just now");
        assert_eq!(ago(now, now - 5 * 60_000), "5 min ago");
        assert_eq!(ago(now, now - 3 * 3_600_000), "3 h ago");
        assert_eq!(ago(now, now - 30 * 3_600_000), "yesterday");
        assert_eq!(ago(now, now - 4 * 86_400_000), "4 days ago");
        let east = |minutes| move |secs| mdshared_app::fmt::Civil::from_unix(secs, minutes);
        assert_eq!(ago_by(now, now - 40 * 86_400_000, east(0)), "1970-03-17");
        // Late in the evening in UTC is the next day east of it.
        let late = 1_764_191_400_000; // 2025-11-26 21:10 UTC
        assert_eq!(ago_by(late + 40 * 86_400_000, late, east(0)), "2025-11-26");
        assert_eq!(ago_by(late + 40 * 86_400_000, late, east(180)), "2025-11-27");
        // The offset is the one of the day that is shown, not of today.
        let summer = |secs| east(if secs < 1_764_191_400 + 86_400 { 60 } else { 180 })(secs);
        assert_eq!(ago_by(late + 40 * 86_400_000, late, summer), "2025-11-26");
        assert_eq!(ago(now, 0), "unknown");
        assert_eq!(ago(0, 5), "just now");
    }

    #[test]
    fn a_search_that_finds_nothing_offers_to_look_in_conversations_with_the_same_text() {
        use mdshared_text::bitmap::Bitmap;
        use mdshared_ui::gfx::Gfx;
        let mut s = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
        s.apply_scan(crate::demo::scan(&s.config));
        let drawn = |s: &mut AppState| {
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(400, 400));
            s.hits.clear();
            draw_in(
                s,
                &mut Animator::new(),
                &mut Painter::new(&mut bmp, &mut gfx, 1.0),
                Rect::new(0.0, 0.0, 400.0, 400.0),
            );
            s.hits.iter().any(|(r, t)| *t == Target::SearchInConversations && r.w > 100.0)
        };
        s.search.set_text("splitter");
        s.rebuild_view();
        assert!(!s.groups.is_empty() && !s.offers_conversation_search() && !drawn(&mut s));
        // Scattered letters of a long prompt no longer count as a match.
        s.search.set_text("caustica");
        s.rebuild_view();
        assert!(s.groups.is_empty() && s.offers_conversation_search() && drawn(&mut s));
        s.toggle_conversation_search(std::time::Instant::now());
        assert!(s.conversation_search.on && !s.offers_conversation_search());
        assert_eq!(s.search.text(), "caustica");
        s.toggle_conversation_search(std::time::Instant::now());
        s.search.clear();
        s.filter = Filter::Pinned;
        s.rebuild_view();
        assert!(!s.offers_conversation_search(), "only for a search");
        let tip = crate::topbar::tip_of(Target::Search).unwrap();
        assert!(["title:", "name:", "folder:", "in:", "prompt:", "branch:"].iter().all(|f| tip.contains(f)));
    }

    #[test]
    fn field_chips_show_only_while_searching_fit_a_narrow_column_and_drop_prompt_in_conversations() {
        use crate::list::search::Field;
        use mdshared_text::bitmap::Bitmap;
        use mdshared_ui::gfx::Gfx;
        let mut s = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
        s.apply_scan(crate::demo::scan(&s.config));
        let area = Rect::new(0.0, 0.0, 240.0, 400.0);
        let chips = |s: &mut AppState| {
            let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(240, 400));
            s.hits.clear();
            draw_in(s, &mut Animator::new(), &mut Painter::new(&mut bmp, &mut gfx, 1.0), area);
            let found: Vec<_> = s
                .hits
                .iter()
                .filter_map(|(r, t)| match t {
                    Target::SearchField(f) => Some((*r, *f)),
                    _ => None,
                })
                .collect();
            (found, s.list_area.y)
        };
        let (none, top) = chips(&mut s);
        assert!(none.is_empty() && top == CONTROLS_H, "the list stays as it is without a search");
        s.search.set_text("splitter");
        s.after_search();
        let (row, top) = chips(&mut s);
        assert_eq!(
            row.iter().map(|c| c.1).collect::<Vec<_>>(),
            [None].into_iter().chain(Field::ALL.map(Some)).collect::<Vec<_>>()
        );
        assert_eq!(top, CONTROLS_H + field_chips::ROW_H);
        for (r, _) in &row {
            assert!(r.x >= area.x + 12.0 - 0.5 && r.right() <= area.right() - 12.0 + 0.5, "{r:?}");
            assert!(r.y >= CONTROLS_H - 2.0 && r.bottom() < top);
        }
        s.toggle_conversation_search(std::time::Instant::now());
        let (row, _) = chips(&mut s);
        assert_eq!(row.len(), 5);
        assert!(row.iter().all(|c| c.1 != Some(Field::Prompt)));
    }

    #[test]
    fn the_arrow_keys_move_the_selection_across_folders_and_a_heading_click_folds_its_folder() {
        use mdshared_ui::keys::KeyName;
        let mut s = AppState::new(crate::source::Source::Demo, Some(false), crate::winfile::WindowFile::default());
        s.apply_scan(crate::demo::scan(&s.config));
        let first = s.selected.clone();
        for _ in 0..s.groups[0].rows.len() {
            assert!(key(&mut s, &KeyName::Down));
        }
        assert_eq!(s.selected.as_deref(), Some(s.sessions[s.groups[1].rows[0]].id.as_str()));
        key(&mut s, &KeyName::Home);
        assert_eq!(s.selected, first);
        assert!(!key(&mut s, &KeyName::Enter));
        click(&mut s, 0);
        assert!(s.sections.is_collapsed(0));
        assert!(s.collapsed.contains(&s.groups[0].key));
        click(&mut s, 0);
        assert!(!s.sections.is_collapsed(0));
    }

    #[test]
    fn controls_and_virtual_rows_fit_at_760_by_480_in_every_mode() {
        use mdshared_ui::splitter::Axis;
        let mut s = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        s.apply_scan(crate::demo::scan(&s.config));
        // Title bar, tab strip, and demo restore offer are all visible at this size.
        let top = mdshared_ui::chrome::TITLE_H + crate::tabs::STRIP_H + 38.0;
        let pane = s.splitter.rects(Rect::new(0.0, top, 760.0, 480.0 - top), Axis::Horizontal).0;
        let (mode, option, archive) = control_rects(pane);
        assert!(mode.bottom() < option.y && option.right() < archive.x);
        assert!(archive.right() <= pane.right() && (mode.w - 4.0) / 4.0 >= 60.0);
        let rows = Rect::new(pane.x, pane.y + CONTROLS_H, pane.w, pane.h - CONTROLS_H);
        assert_eq!(rows.bottom(), 480.0);
        for mode in Mode::ALL {
            s.config.sessions_mode = mode;
            s.sections.view = rows.h;
            s.rebuild_view();
            let visible = s.sections.visible();
            assert!((3..=10).contains(&visible.len()), "{mode:?}: {visible:?}");
            assert!(visible.iter().copied().all(|i| {
                let r = s.sections.rect(rows, i);
                r.bottom() > rows.y && r.y < rows.bottom() && r.h > 0.0
            }));
            assert!(s.sections.len() > visible.len() * 20);
        }
    }
}
