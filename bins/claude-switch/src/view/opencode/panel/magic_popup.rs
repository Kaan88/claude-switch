//! Modal status-detail popup for Magic Context (`POST /rpc/status-detail`, survey §7).
//! Mirrors Magic Context's `status-view.ts` sections, breakdown bar, and unavailable states.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use super::{
    CategorySegment, draw_stacked_bar, format_bytes, format_compact_tokens, format_relative_ms, format_remaining_ms,
    format_tenths_pct, magic_segments, pressure_color,
};
use crate::opencode_chat::magic_context::StatusDetail;
use crate::opencode_chat::panels::MagicContextDetailState;
use crate::view::look;
use crate::view::scroll::{GUTTER, Press, Scrollbar, Visibility};

const HEADER_H: f32 = 44.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PopupAction {
    None,
    Redraw,
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopupHit {
    Close,
    Refresh,
    Scroll,
}

#[derive(Default)]
pub(super) struct MagicContextPopup {
    pub open: bool,
    offset: f32,
    max: f32,
    scrollbar: Option<Scrollbar>,
    grab: Option<f32>,
    pub visibility: Visibility,
    card: Rect,
    body: Rect,
    hits: Vec<(Rect, PopupHit)>,
    hover: Option<PopupHit>,
    pressed: Option<PopupHit>,
}

impl MagicContextPopup {
    pub fn open(&mut self) {
        self.open = true;
        self.offset = 0.0;
        self.grab = None;
        self.pressed = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.offset = 0.0;
        self.grab = None;
        self.pressed = None;
        self.scrollbar = None;
        self.hits.clear();
    }

    pub fn cancel(&mut self) -> bool {
        self.grab.take().is_some() || self.pressed.take().is_some()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.visibility.deadline()
    }

    pub fn cursor(&self, x: f32, y: f32) -> Cursor {
        if self.hit(x, y).is_some_and(|h| h != PopupHit::Scroll) { Cursor::Hand } else { Cursor::Default }
    }

    fn hit(&self, x: f32, y: f32) -> Option<PopupHit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        if let (Some(bar), Some(grab)) = (self.scrollbar, self.grab) {
            let next = bar.drag(y, grab);
            let changed = (next - self.offset).abs() > 0.1;
            self.offset = next;
            return changed;
        }
        let next = self.hit(x, y);
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button) -> PopupAction {
        if button != Button::Left {
            return PopupAction::Redraw;
        }
        if !self.card.contains(x, y) {
            self.close();
            return PopupAction::Redraw;
        }
        if let Some(bar) = self.scrollbar
            && bar.track.contains(x, y)
        {
            match bar.press(y, self.offset) {
                Press::Thumb(frac) => self.grab = Some(frac),
                Press::Page(off) => self.offset = off,
            }
            return PopupAction::Redraw;
        }
        if let Some(h) = self.hit(x, y) {
            self.pressed = Some(h);
        }
        PopupAction::Redraw
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button) -> PopupAction {
        if button != Button::Left {
            return PopupAction::None;
        }
        if self.grab.take().is_some() {
            return PopupAction::Redraw;
        }
        if let Some(pressed) = self.pressed.take() {
            if self.hit(x, y) == Some(pressed) {
                match pressed {
                    PopupHit::Close => {
                        self.close();
                        return PopupAction::Redraw;
                    }
                    PopupHit::Refresh => return PopupAction::Refresh,
                    PopupHit::Scroll => {}
                }
            }
            return PopupAction::Redraw;
        }
        PopupAction::None
    }

    pub fn wheel(&mut self, dy: f32) -> bool {
        let next = (self.offset - dy).clamp(0.0, self.max);
        let changed = (next - self.offset).abs() > 0.1;
        self.offset = next;
        changed
    }

    pub fn key(&mut self, name: Option<&KeyName>, _mods: Mods) -> PopupAction {
        let Some(name) = name else { return PopupAction::Redraw };
        match name {
            KeyName::Escape => self.close(),
            KeyName::Up => self.offset = (self.offset - 48.0).clamp(0.0, self.max),
            KeyName::Down => self.offset = (self.offset + 48.0).clamp(0.0, self.max),
            KeyName::PageUp => self.offset = (self.offset - (self.body.h * 0.85).max(48.0)).clamp(0.0, self.max),
            KeyName::PageDown => self.offset = (self.offset + (self.body.h * 0.85).max(48.0)).clamp(0.0, self.max),
            _ => {}
        }
        PopupAction::Redraw
    }

    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        state: &MagicContextDetailState,
        now: Instant,
        motion: bool,
    ) {
        self.hits.clear();
        if !self.open {
            return;
        }

        // Dimmed backdrop.
        p.rbox_a(area, 0.0, if pal.dark { mdshared_ui::gfx::rgb(0x000000) } else { pal.text }, 0.42);

        let margin = 24.0;
        let card_w = (area.w - 2.0 * margin).clamp(320.0, 760.0).min(area.w.max(100.0));
        let card_h = (area.h - 2.0 * margin).clamp(240.0, 720.0).min(area.h.max(100.0));
        let card = Rect::new(
            (area.x + (area.w - card_w) * 0.5).round(),
            (area.y + (area.h - card_h) * 0.5).round(),
            card_w,
            card_h,
        );
        self.card = card;

        let ground = pal.field;
        p.shadow_with(card, 12.0, false, if pal.dark { 0.45 } else { 0.25 });
        p.frame(card, 12.0, ground, look::edge(pal));

        let head = Rect::new(card.x, card.y, card.w, HEADER_H);
        let close_r = Rect::new(head.right() - 34.0, head.y + 9.0, 26.0, 26.0);
        let close_hot = self.hover == Some(PopupHit::Close);
        if close_hot {
            p.rbox(close_r, 6.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 13.0, close_r.cx(), close_r.cy(), if close_hot { pal.text } else { pal.muted });
        self.hits.push((close_r, PopupHit::Close));

        let ref_w = (p.measure(Face::Semibold, 11.0, "Refresh") + 16.0).ceil();
        let ref_r = Rect::new(close_r.x - ref_w - 6.0, head.y + 10.0, ref_w, 24.0);
        let ref_hot = self.hover == Some(PopupHit::Refresh);
        p.frame(ref_r, 5.0, if ref_hot { pal.hover } else { pal.bar }, look::edge(pal));
        p.text_center(Face::Semibold, 11.0, ref_r, "Refresh", if ref_hot { pal.text } else { pal.muted });
        self.hits.push((ref_r, PopupHit::Refresh));

        let version_badge = match state {
            MagicContextDetailState::Ready(d) => {
                d.plugin_version.as_deref().map(|v| format!("v{v}")).unwrap_or_else(|| "older server".into())
            }
            MagicContextDetailState::Unavailable { server_version: Some(v), .. } => format!("v{v}"),
            _ => String::new(),
        };
        let title_x = head.x + 16.0;
        let tw = p.text(Face::Semibold, 14.0, title_x, head.cy(), "Magic Context Status", pal.text, 220.0);
        if !version_badge.is_empty() {
            let vx = title_x + tw + 10.0;
            if vx + 40.0 < ref_r.x {
                p.text(Face::Ui, 11.5, vx, head.cy(), &version_badge, pal.muted, (ref_r.x - vx - 8.0).max(0.0));
            }
        }
        p.fill(Rect::new(card.x + 1.0, head.bottom(), card.w - 2.0, p.px()), pal.line);

        let body = Rect::new(
            card.x + 1.0,
            head.bottom() + 1.0,
            (card.w - 2.0 - GUTTER).max(1.0),
            (card.h - HEADER_H - 2.0).max(1.0),
        );
        self.body = body;

        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);

        // Compute content height & paint inside clip.
        let inner_w = (body.w - 32.0).max(120.0);
        let content_h = match state {
            MagicContextDetailState::Idle | MagicContextDetailState::Loading => 60.0,
            MagicContextDetailState::Unavailable { reason, .. } => {
                let msg = reason.summary();
                54.0 + p.paragraph_height(Face::Ui, 12.0, inner_w, &msg) + 16.0
            }
            MagicContextDetailState::Ready(detail) => measure_detail(p, detail, inner_w, now_ms),
        };
        self.max = (content_h - body.h).max(0.0);
        self.offset = self.offset.clamp(0.0, self.max);

        let clip = p.clip(body);
        let x0 = body.x + 16.0;
        let y0 = body.y + 12.0 - self.offset;
        match state {
            MagicContextDetailState::Idle | MagicContextDetailState::Loading => {
                p.text(Face::Ui, 12.5, x0, y0 + 14.0, "Loading Magic Context status…", pal.muted, inner_w);
            }
            MagicContextDetailState::Unavailable { reason, server_version } => {
                let box_h = 34.0 + p.paragraph_height(Face::Ui, 12.0, (inner_w - 24.0).max(60.0), &reason.summary());
                let box_r = Rect::new(x0, y0, inner_w, box_h);
                p.frame(box_r, 8.0, mix(ground, pal.warn, 0.12), mix(pal.line, pal.warn, 0.5));
                p.text(
                    Face::Semibold,
                    12.5,
                    x0 + 12.0,
                    y0 + 14.0,
                    "Magic Context unavailable",
                    pal.warn,
                    inner_w - 24.0,
                );
                p.paragraph(
                    Face::Ui,
                    12.0,
                    x0 + 12.0,
                    y0 + 28.0,
                    (inner_w - 24.0).max(60.0),
                    &reason.summary(),
                    pal.text,
                );
                if let Some(ver) = server_version {
                    let note = format!("Server version: {ver}");
                    p.text(Face::Ui, 11.0, x0, box_r.bottom() + 14.0, &note, pal.muted, inner_w);
                }
            }
            MagicContextDetailState::Ready(detail) => {
                draw_detail(p, pal, x0, y0, inner_w, detail, now_ms);
            }
        }
        p.restore(clip);

        let track = Rect::new(body.right() + 1.0, body.y, GUTTER - 1.0, body.h);
        self.scrollbar = Scrollbar::new(track, self.max);
        if let Some(bar) = self.scrollbar {
            let dragging = self.grab.is_some();
            let hot = dragging || self.hover == Some(PopupHit::Scroll);
            let alpha = self.visibility.observe(self.offset, hot, now, motion);
            bar.draw(p, pal, self.offset, hot, dragging, alpha);
            self.hits.push((track, PopupHit::Scroll));
        }
    }
}

struct DetailSection {
    title: &'static str,
    rows: Vec<(&'static str, String, RowTone)>,
}

#[derive(Clone, Copy)]
enum RowTone {
    Normal,
    Muted,
    Accent,
    Warn,
    Error,
}

impl RowTone {
    fn color(self, pal: &Palette) -> Rgb {
        match self {
            RowTone::Normal => pal.text,
            RowTone::Muted => pal.muted,
            RowTone::Accent => pal.accent,
            RowTone::Warn => pal.warn,
            RowTone::Error => pal.danger,
        }
    }
}

fn build_sections(d: &StatusDetail, now_ms: i64) -> Vec<DetailSection> {
    let s = &d.sidebar;
    let compaction_on = s.compaction_enabled != Some(false);
    let mut out = Vec::new();

    if !compaction_on {
        let mut rows = vec![
            ("Memories", s.memory_count.to_string(), RowTone::Accent),
            ("Notes", s.session_note_count.to_string(), RowTone::Muted),
        ];
        if s.archived_compartment_count > 0 {
            rows.push(("Archived compartments", s.archived_compartment_count.to_string(), RowTone::Muted));
        }
        if s.ready_smart_note_count > 0 {
            rows.push(("Smart Notes", format!("{} ready", s.ready_smart_note_count), RowTone::Accent));
        }
        if let Some(ts) = s.last_dreamer_run_at {
            rows.push(("Dreamer", format!("last {}", format_relative_ms(ts, now_ms)), RowTone::Muted));
        }
        out.push(DetailSection { title: "Knowledge", rows });
        if let Some(generation) = d.config_generation {
            let mut cfg = vec![("Generation", generation.to_string(), RowTone::Muted)];
            if let Some(prof) = &d.active_profile {
                cfg.push(("Profile", prof.clone(), RowTone::Normal));
            }
            out.push(DetailSection { title: "Config", rows: cfg });
        }
        return out;
    }

    // 1. Tags
    let auth = d.tag_counts_authoritative;
    out.push(DetailSection {
        title: "Tags",
        rows: vec![
            (
                "Active",
                if auth { format!("{} (~{})", d.active_tags, format_bytes(d.active_bytes)) } else { "n/a".into() },
                RowTone::Normal,
            ),
            ("Dropped", if auth { d.dropped_tags.to_string() } else { "n/a".into() }, RowTone::Normal),
            ("Total", d.total_tags.to_string(), RowTone::Muted),
        ],
    });

    // 2. Reductions
    let thresh = format!(
        "{}{}",
        format_tenths_pct(s.execute_threshold_tenths),
        if s.execute_threshold_clamped { "*" } else { "" }
    );
    let mut red_rows = vec![
        ("Execute threshold", thresh, RowTone::Normal),
        ("Last reduce anchor", format!("{} tok", format_compact_tokens(d.last_nudge_tokens)), RowTone::Normal),
    ];
    if let Some(tok) = d.execute_threshold_tokens {
        red_rows.push(("Threshold tokens", format_compact_tokens(tok), RowTone::Muted));
    }
    out.push(DetailSection { title: "Reductions", rows: red_rows });

    // 3. Pending Queue
    let marker_val = match &d.compaction_marker {
        Some(m) if m.code.is_some() => format!("{} · {} attempts", m.code.as_deref().unwrap_or("err"), m.attempts),
        _ => "healthy".to_owned(),
    };
    let marker_tone =
        if d.compaction_marker.as_ref().is_some_and(|m| m.code.is_some()) { RowTone::Warn } else { RowTone::Muted };
    out.push(DetailSection {
        title: "Pending Queue",
        rows: vec![
            (
                "Drops",
                s.pending_ops_count.to_string(),
                if s.pending_ops_count > 0 { RowTone::Warn } else { RowTone::Muted },
            ),
            ("Marker", marker_val, marker_tone),
        ],
    });

    // 4. Context Details
    let win_src = d
        .window_geometry
        .as_ref()
        .map(|g| format!("{} ({})", g.window_source, g.geometry))
        .unwrap_or_else(|| "default".to_owned());
    out.push(DetailSection {
        title: "Context Details",
        rows: vec![
            ("Protected tags", d.protected_tag_count.to_string(), RowTone::Muted),
            ("Subagent", if d.is_subagent { "yes" } else { "no" }.into(), RowTone::Muted),
            ("Denominator", format!("{} tokens", s.context_limit), RowTone::Muted),
            ("Window source", win_src, RowTone::Muted),
        ],
    });

    // 5. Cache TTL
    let mut cache_rows = vec![
        ("Configured", d.cache_ttl.clone(), RowTone::Normal),
        (
            "Last response",
            if d.last_response_time > 0 { format_relative_ms(d.last_response_time, now_ms) } else { "never".into() },
            RowTone::Normal,
        ),
    ];
    if !d.cache_never_expires {
        cache_rows.push((
            "Remaining",
            if d.cache_expired { "expired".into() } else { format_remaining_ms(d.cache_remaining_ms) },
            if d.cache_expired { RowTone::Warn } else { RowTone::Muted },
        ));
    }
    cache_rows.push(("Auto-execute", format!("at ≥{}", format_tenths_pct(s.execute_threshold_tenths)), RowTone::Muted));
    out.push(DetailSection { title: "Cache TTL", rows: cache_rows });

    // 6. History Compression
    let mut hist_rows = vec![
        ("History block", format!("~{} tok", format_compact_tokens(d.history_block_tokens)), RowTone::Normal),
        ("Compartments", s.compartment_count.to_string(), RowTone::Normal),
        (
            "Historian",
            if s.historian_running { "running" } else { "idle" }.into(),
            if s.historian_running { RowTone::Warn } else { RowTone::Muted },
        ),
    ];
    if let Some(budget) = d.compression_budget {
        let usage = d.compression_usage.as_deref().unwrap_or("?");
        hist_rows.push(("Budget", format!("~{} tok ({usage})", format_compact_tokens(budget)), RowTone::Normal));
    }
    if let Some(ts) = s.last_dreamer_run_at {
        hist_rows.push(("Dreamer", format!("last {}", format_relative_ms(ts, now_ms)), RowTone::Muted));
    }
    if let Some((stage, at)) = &d.dreamer_tick_failure {
        hist_rows.push(("Dreamer blocked", format!("{stage} {}", format_relative_ms(*at, now_ms)), RowTone::Error));
    }
    if !d.dreamer_unsupported_tasks.is_empty() {
        hist_rows.push(("Unsupported", d.dreamer_unsupported_tasks.join(", "), RowTone::Warn));
    }
    if let Some((rows, toks)) = d.checkpoint_instructions {
        hist_rows.push(("Instructions", format!("{rows} rows (~{} tok)", format_compact_tokens(toks)), RowTone::Muted));
    }
    out.push(DetailSection { title: "History Compression", rows: hist_rows });

    // 7. Memory
    let mut mem_rows = vec![
        ("Active", s.memory_count.to_string(), RowTone::Accent),
        ("Injected", s.memory_block_count.to_string(), RowTone::Muted),
    ];
    if s.session_note_count > 0 {
        mem_rows.push(("Notes", s.session_note_count.to_string(), RowTone::Muted));
    }
    if s.ready_smart_note_count > 0 {
        mem_rows.push(("Smart Notes", format!("{} ready", s.ready_smart_note_count), RowTone::Accent));
    }
    if let Some((state, idx, tot)) = &d.embedding {
        mem_rows.push(("Embedding", format!("{state} ({idx}/{tot})"), RowTone::Muted));
    }
    out.push(DetailSection { title: "Memory", rows: mem_rows });

    // 8. Config
    if d.config_generation.is_some() || d.active_profile.is_some() {
        let mut cfg_rows = Vec::new();
        if let Some(generation) = d.config_generation {
            cfg_rows.push(("Generation", generation.to_string(), RowTone::Muted));
        }
        if let Some(prof) = &d.active_profile {
            cfg_rows.push(("Profile", prof.clone(), RowTone::Normal));
        }
        out.push(DetailSection { title: "Config", rows: cfg_rows });
    }
    out
}

fn measure_detail(p: &mut Painter, d: &StatusDetail, w: f32, now_ms: i64) -> f32 {
    let s = &d.sidebar;
    let segments = magic_segments(s);
    let mut h = 24.0; // headline
    if d.window_geometry.is_some() {
        h += 18.0;
    }
    h += 18.0; // bar + gap
    let legend_rows = segments.len().div_ceil(2);
    h += legend_rows as f32 * 18.0 + 8.0;
    if s.tail_hygiene.is_some() {
        h += 22.0;
    }
    h += 12.0; // rule

    let sections = build_sections(d, now_ms);
    let two_col = w >= 520.0;
    if two_col {
        let mut idx = 0;
        while idx < sections.len() {
            let left_h = section_height(&sections[idx]);
            let right_h = sections.get(idx + 1).map_or(0.0, section_height);
            h += left_h.max(right_h) + 12.0;
            idx += 2;
        }
    } else {
        for sec in &sections {
            h += section_height(sec) + 10.0;
        }
    }

    for warn in &d.warnings {
        h += p.paragraph_height(Face::Ui, 11.5, (w - 20.0).max(60.0), warn) + 8.0;
    }
    h + 24.0
}

fn section_height(sec: &DetailSection) -> f32 {
    20.0 + sec.rows.len() as f32 * 19.0
}

fn draw_detail(p: &mut Painter, pal: &Palette, x0: f32, mut y: f32, w: f32, d: &StatusDetail, now_ms: i64) {
    let s = &d.sidebar;
    let compaction_off = s.compaction_enabled == Some(false);
    let headline_color = if compaction_off { pal.accent } else { pressure_color(pal, s.usage_pct_tenths) };

    let left_head = if compaction_off {
        if s.context_limit > 0 {
            let pct = ((s.input_tokens as f64 / s.context_limit as f64) * 1000.0).round() as u32;
            format!("Context: {} · native compaction", format_tenths_pct(pct))
        } else {
            "Context: unknown · native compaction".to_owned()
        }
    } else {
        format!(
            "{} / {}{}",
            format_tenths_pct(s.usage_pct_tenths),
            format_tenths_pct(s.execute_threshold_tenths),
            if s.execute_threshold_clamped { "*" } else { "" }
        )
    };
    let right_head = format!(
        "{} / {} tokens",
        format_compact_tokens(s.input_tokens),
        if s.context_limit > 0 { format_compact_tokens(s.context_limit) } else { "?".into() }
    );
    let rw = p.text_right(Face::Semibold, 12.5, x0 + w, y + 10.0, &right_head, headline_color);
    p.text(Face::Semibold, 13.0, x0, y + 10.0, &left_head, headline_color, (w - rw - 12.0).max(40.0));
    y += 24.0;

    if let Some(g) = &d.window_geometry {
        let wline = format!(
            "Window {} − reserve {} ({}) = {} usable",
            format_compact_tokens(g.window),
            format_compact_tokens(g.reserve),
            g.reserve_source,
            format_compact_tokens(g.usable_soft),
        );
        p.text(Face::Ui, 11.0, x0, y + 7.0, &wline, pal.muted, w);
        y += 18.0;
    }

    let segments: Vec<CategorySegment> = magic_segments(s);
    draw_stacked_bar(p, pal, Rect::new(x0, y, w, 10.0), &segments);
    y += 18.0;

    let total = s.input_tokens.max(1) as f64;
    let col_gap = 20.0;
    let half_w = ((w - col_gap) * 0.5).max(80.0);
    for pair in segments.chunks(2) {
        for (col, seg) in pair.iter().enumerate() {
            let cx = x0 + col as f32 * (half_w + col_gap);
            p.rbox(Rect::new(cx, y + 4.0, 8.0, 8.0), 4.0, seg.color);
            let pct = (seg.tokens as f64 / total) * 100.0;
            let val = format!("{} ({pct:.1}%)", format_compact_tokens(seg.tokens));
            let vw = p.text_right(Face::Ui, 11.0, cx + half_w, y + 8.0, &val, pal.muted);
            p.text(Face::Ui, 11.5, cx + 14.0, y + 8.0, seg.label, pal.text, (half_w - vw - 18.0).max(20.0));
        }
        y += 18.0;
    }
    y += 8.0;

    if let Some(h) = &s.tail_hygiene {
        let sev = h.severity_bps as f64 / 100.0;
        let val = format!(
            "{sev:.1}% · {} / {}{}",
            format_compact_tokens(h.u_tokens),
            format_compact_tokens(h.t_tokens),
            if h.evaluable { "" } else { " (stale)" }
        );
        let tone = if h.evaluable { pal.accent } else { pal.warn };
        p.text(Face::Semibold, 11.5, x0, y + 8.0, "Hygiene", pal.muted, 80.0);
        p.text_right(Face::Semibold, 11.5, x0 + w, y + 8.0, &val, tone);
        y += 22.0;
    }

    p.fill(Rect::new(x0, y + 4.0, w, p.px()), pal.line);
    y += 12.0;

    let sections = build_sections(d, now_ms);
    let two_col = w >= 520.0;
    if two_col {
        let mut idx = 0;
        while idx < sections.len() {
            let left_h = draw_section(p, pal, x0, y, half_w, &sections[idx]);
            let right_h =
                sections.get(idx + 1).map_or(0.0, |sec| draw_section(p, pal, x0 + half_w + col_gap, y, half_w, sec));
            y += left_h.max(right_h) + 12.0;
            idx += 2;
        }
    } else {
        for sec in &sections {
            y += draw_section(p, pal, x0, y, w, sec) + 10.0;
        }
    }

    for warn in &d.warnings {
        p.icon(glyph::WARN, 11.5, x0 + 6.0, y + 8.0, pal.warn);
        let h = p.paragraph(Face::Ui, 11.5, x0 + 18.0, y, (w - 18.0).max(60.0), warn, pal.warn);
        y += h + 8.0;
    }
}

fn draw_section(p: &mut Painter, pal: &Palette, x: f32, mut y: f32, w: f32, sec: &DetailSection) -> f32 {
    let start_y = y;
    p.text(Face::Semibold, 12.0, x, y + 8.0, sec.title, pal.text, w);
    y += 20.0;
    for (label, value, tone) in &sec.rows {
        let vw = p.text_right(Face::Ui, 11.5, x + w, y + 8.0, value, tone.color(pal));
        p.text(Face::Ui, 11.5, x, y + 8.0, label, pal.muted, (w - vw - 8.0).max(20.0));
        y += 19.0;
    }
    y - start_y
}
