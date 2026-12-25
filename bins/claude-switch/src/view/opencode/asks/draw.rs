//! Painting for native permission and question cards, matching Claude Switch's Chat card style.
//!
//! Draws the outer raised box, header (with queue badge, subagent badge and close button),
//! scrollable body (monospace resource well or multi-field form), pinned footer/actions,
//! focus rings, scrollbars, and finally any open `FieldInput` edit menu on top.

use mdshared_ui::focus::draw_ring;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::textfield::{FieldArea, FieldColors, FieldHit};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{Ask, Choice, Field, FieldKind, FormAsk, PermissionAsk};
use crate::view::look;

use super::layout::{
    self, BODY_SIZE, BOTTOM_PAD, BUTTON_GAP, BUTTON_H, CHIP_SIZE, CHOICE_MIN_H, CHOICE_NOTE_GAP, CHOICE_PAD_Y,
    CHOICE_SIZE, FIELD_GAP, FIELD_H, FOOT_H, HEAD_GAP, HEAD_H, INCOMPLETE_SCOPE_TEXT, INSET, MONO_SIZE, NOTE_SIZE,
    STATUS_H, SUBAGENT_GAP, SUBAGENT_H, TITLE_SIZE, TOP_PAD, UNAVAILABLE_TEXT, WELL_BAR_H, WELL_GAP, WELL_LINE,
    WELL_PAD_X, WELL_PAD_Y, YESNO_H,
};
use super::{AskDraftKey, Asks, FieldDraft, FocusTarget, Hit, PaintedLayout, draft_key};

impl Asks {
    pub(super) fn draw_inner(&mut self, p: &mut Painter, area: Rect, pal: &Palette, uncovered: bool) {
        let Some(front) = self.asks.first().cloned() else {
            self.painted = PaintedLayout::default();
            if let Some(notice) = self.retained_notice() {
                let clip = p.clip(area);
                look::raised_box(p, pal, area, false);
                let w = (area.w - 2.0 * INSET).max(0.0);
                p.text(Face::Ui, BODY_SIZE, area.x + INSET, area.cy() - 10.0, notice, pal.text, w);
                p.text(
                    Face::Ui,
                    NOTE_SIZE,
                    area.x + INSET,
                    area.cy() + 10.0,
                    "Tab menu > Review unfinished work",
                    pal.muted,
                    w,
                );
                p.restore(clip);
            }
            return;
        };
        let ask_key = front.key().clone();
        let dkey = draft_key(&front);
        let mut painted = PaintedLayout { area, key: Some(ask_key.clone()), ..PaintedLayout::default() };
        let total_asks = self.asks.len();
        let enabled = !self.is_pending();
        let status = self.status_line();
        let strong = self.focus.is_some();
        look::raised_box(p, pal, area, strong);

        let card_clip = p.clip(area);
        let inner_x = area.x + INSET;
        let inner_w = (area.w - 2.0 * INSET).max(40.0);

        match &front {
            Ask::Permission(perm) => {
                self.draw_permission(
                    p,
                    pal,
                    area,
                    inner_x,
                    inner_w,
                    perm,
                    total_asks,
                    enabled,
                    status.as_ref(),
                    &mut painted,
                    uncovered,
                );
            }
            Ask::Form(form) => {
                self.draw_form(
                    p,
                    pal,
                    area,
                    inner_x,
                    inner_w,
                    form,
                    total_asks,
                    enabled,
                    status.as_ref(),
                    &mut painted,
                    uncovered,
                );
            }
        }

        p.restore(card_clip);
        clip_hits(&mut painted.hits, 0, area);

        // Draw any open text field edit menu last, outside the card's clip, bounded by the window.
        let window = Rect::new(0.0, 0.0, p.bmp.width as f32 / p.scale, p.bmp.height as f32 / p.scale);
        if let Some(entry) = self.reject_fields.get_mut(&dkey)
            && entry.input.menu_open()
        {
            entry.input.draw_menu(p, pal, window);
        }
        if let Some(draft) = self.drafts.get_mut(&dkey) {
            for field in &mut draft.fields {
                if let Some(entry) = field.text_entry_mut()
                    && entry.input.menu_open()
                {
                    entry.input.draw_menu(p, pal, window);
                }
            }
        }

        painted.card_scroll = self.card_scroll;
        painted.well_scroll = self.well_scroll;
        self.painted = painted;
        if self.focus.is_some_and(|target| !self.focus_reachable(target)) {
            self.clear_focus();
            // Scrolling a focused permission action out of view must keep Enter in the card.
            if matches!(front, Ask::Permission(_)) && self.focus_reachable(FocusTarget::Body) {
                self.focus = Some(FocusTarget::Body);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_permission(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        x: f32,
        w: f32,
        perm: &PermissionAsk,
        total_asks: usize,
        enabled: bool,
        status: Option<&(String, bool)>,
        painted: &mut PaintedLayout,
        uncovered: bool,
    ) {
        let (heading, icon) = layout::permission_heading(perm);
        let scale = p.scale;

        // Measure the whole card to decide whether the body needs vertical scrolling.
        let mut well = self.measured_well(area.w, p);
        let (mut natural, _, minimum) =
            layout::measure_card_height(&Ask::Permission(perm.clone()), None, well.as_ref(), status, area.w, p);
        let foot_h = FOOT_H
            + status.map_or(0.0, |(s, _)| layout::text_height(s, scale, w, NOTE_SIZE, false).max(STATUS_H) + 4.0);
        let foot_top = area.bottom() - BOTTOM_PAD - foot_h;
        if foot_top - 6.0 - area.y < CHOICE_MIN_H + WELL_LINE {
            let reject = Rect::new(area.right() - INSET - 80.0, area.cy() - BUTTON_H / 2.0, 80.0, BUTTON_H);
            p.text(
                Face::Ui,
                12.5,
                x,
                area.cy(),
                "Enlarge the window to review this request.",
                pal.text,
                (w - 90.0).max(0.0),
            );
            self.draw_pill_button(p, pal, reject, "No", false, enabled, Hit::Reject, FocusTarget::Reject, painted);
            return;
        }
        // In a short card use a single scroll coordinate for heading, resources
        // and choices so the resource list can use the full body height.
        if minimum > area.h
            && perm.preview.is_empty()
            && !perm.action.starts_with(claude_switch_agent::mcp::PREFIX)
            && let Some(well) = &mut well
        {
            natural += well.content_h - well.total_h;
            well.total_h = well.content_h;
            well.viewport_h = well.content_h;
            well.overflow = false;
        }
        let choices = layout::permission_choice_rows(perm, w, scale);
        let choice_w = (w - 28.0).max(40.0);
        let scope_fits = choices.scope_complete && (perm.save.is_empty() || choice_w <= w - 14.0);
        let title_w = head_title_width(p, Rect::new(x, area.y, w, HEAD_H), total_asks) - 34.0;
        painted.permission_scope_complete = !perm.incomplete
            && w <= area.w - INSET
            && p.measure(Face::Semibold, TITLE_SIZE, &heading) <= title_w
            && foot_top - 6.0 - area.y >= WELL_LINE
            && well
                .as_ref()
                .is_none_or(|well| well.complete && foot_top - 6.0 - area.y >= WELL_LINE + 2.0 * WELL_PAD_Y);
        let extra_warning = if !painted.permission_scope_complete && !perm.incomplete {
            layout::text_height(INCOMPLETE_SCOPE_TEXT, scale, w, NOTE_SIZE, false) + 8.0
        } else {
            0.0
        };
        let over = (natural + extra_warning - area.h).max(0.0);
        self.card_scroll = self.card_scroll.clamp(0.0, over);
        painted.card_over = over;

        let body_clip_rect =
            if over > 0.5 { Rect::new(area.x, area.y, area.w, (foot_top - 6.0 - area.y).max(0.0)) } else { area };
        painted.body_rect = body_clip_rect;
        let body_clip = p.clip(body_clip_rect);
        let first_body_hit = painted.hits.len();

        let body_origin_y = area.y + TOP_PAD;
        // Measure from the unscrolled card top. Translate only for paint:
        // subtracting and adding fractional offsets loses precision.
        let origin = area.y - self.card_scroll;
        let mut scope_end = TOP_PAD + HEAD_H + HEAD_GAP;

        // The operation kind and any message are part of the scope shown for both approvals.
        let scope_top = origin + TOP_PAD;
        let record = uncovered && !self.menu_open() && painted.permission_scope_complete;
        let viewport =
            intersect(body_clip_rect, Rect::new(0.0, 0.0, p.bmp.width as f32 / scale, p.bmp.height as f32 / scale));
        self.draw_head(p, pal, Rect::new(x, scope_top, w, HEAD_H), "", (&heading, icon), total_asks, enabled, painted);

        self.permission_review.heading |= record && contains_rect(viewport, Rect::new(x, scope_top, w, HEAD_H));
        let mut reviewed = record && self.permission_review.heading;
        if let Some(sub) = perm.subagent.as_deref().filter(|s| !s.is_empty()) {
            let label = format!("Subagent: {sub}");
            let width = w - 30.;
            let lines = layout::text_layout(&label, pal, pal.text, scale, width, CHIP_SIZE, true);
            let height = lines.height().ceil().max(SUBAGENT_H);
            let badge = Rect::new(x, origin + scope_end, w, height);
            let top = badge.y + (height - lines.height()) / 2.;
            let tint = mix(look::raised(pal), pal.accent, if pal.dark { 0.16 } else { 0.10 });
            p.rbox(Rect::new(x, badge.y, (lines.width() + 30.).min(w), height), SUBAGENT_H / 2., tint);
            p.icon(look::AGENT, 12., x + 12., badge.cy(), pal.accent);
            lines.draw(p, x + 22., top, None, pal);
            if record && lines.width() <= width {
                for (range, y0, y1) in lines.line_spans() {
                    if contains_rect(viewport, Rect::new(x, top + y0, w, y1 - y0)) {
                        self.permission_review.subagent.record(range);
                    }
                }
            }
            reviewed &= self.permission_review.subagent.covers(label.len());
            scope_end += height + SUBAGENT_GAP;
        }

        if let Some(msg) = perm.message.as_deref().filter(|m| !m.trim().is_empty()) {
            let msg_layout = layout::text_layout(msg, pal, look::soft(pal), scale, w, BODY_SIZE, false);
            let top = origin + scope_end;
            msg_layout.draw(p, x, top, None, pal);
            if record && msg_layout.width() <= w {
                for (range, y0, y1) in msg_layout.line_spans() {
                    if contains_rect(viewport, Rect::new(x, top + y0, w, y1 - y0)) {
                        self.permission_review.message.record(range);
                    }
                }
            }
            reviewed &= self.permission_review.message.covers(msg.len());
            scope_end += msg_layout.height().ceil() + 8.0;
        }

        if let Some(well) = well.as_ref() {
            let well_over = (well.content_h - well.viewport_h).max(0.0).floor();
            self.well_scroll = self.well_scroll.clamp(0.0, well_over);
            painted.well_over = well_over;
            let well_rect = Rect::new(x, origin + scope_end, w, well.total_h);
            painted.well_rect = Some(well_rect);
            self.draw_well(p, pal, well_rect, well, well_over, body_origin_y, painted, record.then_some(viewport));
            reviewed &= self.permission_review.resources.covers(well.resource_end);
            painted.page_past_preview = minimum > area.h && well.preview_count > 0 && !self.well_expanded && reviewed;
            scope_end += well.total_h + WELL_GAP;
        }

        let mut row_top = scope_end;
        if !painted.permission_scope_complete {
            let warn_layout = layout::text_layout(INCOMPLETE_SCOPE_TEXT, pal, pal.warn, scale, w, NOTE_SIZE, false);
            warn_layout.draw(p, x, origin + row_top, None, pal);
            row_top += warn_layout.height().ceil() + 8.0;
        }

        let prompt_layout = layout::text_layout("Do you want to proceed?", pal, pal.text, scale, w, CHOICE_SIZE, true);
        prompt_layout.draw(p, x, origin + row_top, None, pal);
        row_top += prompt_layout.height().ceil() + 8.0;

        // Permission choices list.
        let list_h: f32 = choices.rows.iter().map(|r| r.metrics.row_h).sum();
        let list_rect = Rect::new(x, origin + row_top, w, list_h);
        let edge = look::edge(pal);
        p.frame(list_rect, 10.0, pal.page, edge);

        for (i, choice) in choices.rows.iter().enumerate() {
            let (label, desc, m) = (&choice.label, &choice.desc, choice.metrics);
            let (hit, focus_id) = (choice.hit, choice.focus);
            let row_y = origin + row_top;
            let row = Rect::new(x, row_y, w, m.row_h);
            let label_fits = layout::text_layout(label, pal, pal.text, scale, choice_w, CHOICE_SIZE, true).width()
                <= (w - 28.0).max(0.0);
            // When the action and scope cannot fit together, give the
            // action its own page stop.
            let fits = row_top + m.row_h - TOP_PAD <= body_clip_rect.h;
            if hit != Hit::Reject && !fits && m.row_h <= body_clip_rect.h {
                painted.approval_pages.push(row_top - (body_clip_rect.h - m.row_h) / 2.0);
            }
            if hit != Hit::Reject && fits && row_top + m.row_h > body_clip_rect.h {
                painted.approval_at_top = true;
            }
            // The saved patterns are painted inside Always allow. Requiring
            // the complete row keeps every pattern visible together with its
            // action. They do not extend the scope of Allow once.
            let scope_ready = reviewed && (!matches!(hit, Hit::AlwaysAllow | Hit::AlwaysWide) || scope_fits);
            let row_enabled =
                enabled && contains_rect(viewport, row) && label_fits && (scope_ready || hit == Hit::Reject);
            let focused = row_enabled && self.focus == Some(focus_id);
            let hot = row_enabled && self.hover == Some(hit);
            if hot {
                p.rbox(row.inset(2.0), 8.0, pal.hover);
            }
            if i > 0 {
                p.fill(Rect::new(x + 1.0, row_y, w - 2.0, p.px()), edge);
            }
            let tx = x + 14.0;
            let text_w = (w - 28.0).max(40.0);
            let ink = if row_enabled { pal.text } else { pal.muted };
            let label_y = if desc.is_empty() { row.cy() - m.label_h / 2.0 } else { row_y + CHOICE_PAD_Y };
            layout::text_layout(label, pal, ink, scale, text_w, CHOICE_SIZE, true).draw(p, tx, label_y, None, pal);
            if !desc.is_empty() {
                let desc_y = label_y + m.label_h + CHOICE_NOTE_GAP;
                layout::text_layout(desc, pal, pal.muted, scale, text_w, NOTE_SIZE, false)
                    .draw(p, tx, desc_y, None, pal);
            }
            if focused {
                draw_ring(p, pal, row.inset(2.0), 8.0);
            }
            if row_enabled {
                painted.focus_spans.push((focus_id, row_top - TOP_PAD, row_top + m.row_h - TOP_PAD));
                painted.hits.push((row, hit));
            }
            row_top += m.row_h;
        }
        let mut y = origin + row_top + 10.0;

        let reject_rect = Rect::new(x, y, w, FIELD_H);
        let perm_dkey = (perm.key.session.clone(), perm.key.id.clone());
        self.draw_reject_box(p, pal, &perm_dkey, reject_rect, enabled, body_origin_y, body_clip_rect, painted);
        y += FIELD_H + 10.0;

        p.restore(body_clip);
        clip_hits(&mut painted.hits, first_body_hit, body_clip_rect);

        // Footer (pinned at bottom if scrolling).
        if over > 0.5 {
            p.fill(Rect::new(x, foot_top - 6.0, w, p.px()), edge);
            let track = Rect::new(area.right() - 7.0, area.y + 10.0, 3.0, (body_clip_rect.h - 20.0).max(0.0));
            if let Some(thumb) = layout::thumb_rect(track, body_clip_rect.h, over, self.card_scroll) {
                p.rbox(thumb, 1.5, pal.thumb);
            }
            y = foot_top;
        }

        if let Some((text, warn)) = status {
            let ink = if *warn { pal.warn } else { pal.muted };
            let sl = layout::text_layout(text, pal, ink, scale, w, NOTE_SIZE, false);
            sl.draw(p, x, y, None, pal);
            y += sl.height().ceil().max(STATUS_H) + 4.0;
        }

        // Quiet footer hint ("Esc to reject").
        let has_approval = painted
            .hits
            .iter()
            .any(|(_, hit)| matches!(hit, Hit::AllowOnce | Hit::AllowForSession | Hit::AlwaysAllow | Hit::AlwaysWide));
        let hint = if has_approval {
            "Esc to reject"
        } else if painted.permission_scope_complete {
            if !reviewed && painted.well_over > 0.0 {
                "Scroll through the whole request before approving"
            } else if !reviewed && self.card_scroll > 0.0 {
                "Scroll back to review the skipped scope"
            } else {
                "Scroll to review the full scope and choose an action"
            }
        } else {
            "Show the full scope to approve"
        };
        let hw = p.measure(Face::Ui, 12.0, hint);
        p.text(Face::Ui, 12.0, (x + w - hw).max(x), y + FOOT_H / 2.0, hint, pal.muted, w);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_well(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        rect: Rect,
        well: &layout::WellMetrics,
        well_over: f32,
        body_origin_y: f32,
        painted: &mut PaintedLayout,
        review_view: Option<Rect>,
    ) {
        let ground = if pal.dark { pal.field } else { pal.bar };
        let edge = look::edge(pal);
        p.frame(rect, 8.0, ground, edge);

        let text_view = Rect::new(
            rect.x + 1.0,
            rect.y + WELL_PAD_Y,
            (rect.w - 2.0).max(0.0),
            (well.viewport_h - 2.0 * WELL_PAD_Y).max(0.0),
        );
        let clip = p.clip(text_view);
        let text_x = rect.x + WELL_PAD_X;
        let text_w = well.text_w;

        // Paint only the lines intersecting the visible viewport (fast even for 200+ resources).
        let visible = intersect(text_view, painted.body_rect);
        let review_clip = review_view.map(|outer| intersect(text_view, outer));
        // Leave one full line of overlap even when the outer card clips the well.
        // With less than two lines visible, move the outer card first instead.
        let height = review_clip.unwrap_or(visible).h;
        painted.well_step = if height >= 2.0 * WELL_LINE { height - WELL_LINE } else { 0.0 };
        let first_line = ((self.well_scroll + (visible.y - text_view.y)) / WELL_LINE).floor().max(0.0) as usize;
        let visible_lines = (visible.h / WELL_LINE).ceil() as usize + 2;
        let end_line = (first_line + visible_lines).min(well.lines.len());
        let diff = look::Diff::fallback(pal).on(ground);
        let sep_color = mix(ground, pal.text, if pal.dark { 0.08 } else { 0.09 });

        for (i, line) in well.lines[first_line.min(end_line)..end_line].iter().enumerate() {
            let idx = first_line + i;
            let top = rect.y + WELL_PAD_Y + idx as f32 * WELL_LINE - self.well_scroll;
            if line.item_start && idx > 0 {
                p.fill(Rect::new(rect.x + 8.0, top, (rect.w - 16.0).max(0.0), p.px()), sep_color);
            }
            let cy = top + WELL_LINE / 2.0;
            let ink = match line.change {
                Some('+') => diff.add,
                Some('−') => diff.del,
                _ => pal.text,
            };
            p.text(Face::Mono, MONO_SIZE, text_x, cy, &line.text, ink, text_w);
            if line.content.start < well.resource_end
                && review_clip.is_some_and(|clip| contains_rect(clip, Rect::new(text_x, top, text_w, WELL_LINE)))
            {
                self.permission_review.resources.record(line.content.clone());
            }
        }
        p.restore(clip);

        if well_over > 0.5 {
            let track = Rect::new(rect.right() - 6.0, rect.y + 6.0, 3.0, (well.viewport_h - 12.0).max(0.0));
            if let Some(thumb) = layout::thumb_rect(track, well.viewport_h, well_over, self.well_scroll) {
                p.rbox(thumb, 1.5, pal.thumb);
            }
        }

        // Explicit overflow bar so nothing is ever shortened without saying so.
        if well.overflow {
            let bar_y = rect.y + well.viewport_h;
            p.fill(Rect::new(rect.x + 1.0, bar_y, (rect.w - 2.0).max(0.0), p.px()), edge);
            let bar = Rect::new(rect.x + WELL_PAD_X, bar_y, (rect.w - 2.0 * WELL_PAD_X).max(20.0), WELL_BAR_H);

            let toggle_label = if self.well_expanded {
                "Show less".to_owned()
            } else if well.preview_count > 0 {
                "Expand".to_owned()
            } else if well.resource_count > 1 {
                format!("Show all ({})", well.resource_count)
            } else {
                format!("Expand ({} lines)", well.lines.len())
            };
            let label_w = p.measure(Face::Semibold, 11.5, &toggle_label);
            let btn_w = (label_w + 14.0).min(bar.w);
            let btn = Rect::new(bar.right() - btn_w, bar.y + 3.0, btn_w, WELL_BAR_H - 6.0);
            let hot = self.hover == Some(Hit::ToggleExpand);
            let focused = self.focus == Some(FocusTarget::ToggleExpand);
            if hot {
                p.rbox(btn, 5.0, pal.hover);
            }
            p.text_center(Face::Semibold, 11.5, btn, &toggle_label, if hot { pal.text } else { pal.accent });
            if focused {
                draw_ring(p, pal, btn, 5.0);
            }
            if label_w + 8.0 <= btn.w {
                painted.hits.push((btn, Hit::ToggleExpand));
            }
            painted.focus_spans.push((
                FocusTarget::ToggleExpand,
                btn.y - body_origin_y + self.card_scroll,
                btn.bottom() - body_origin_y + self.card_scroll,
            ));

            let info_w = (btn.x - bar.x - 8.0).max(0.0);
            if info_w > 40.0 {
                let info = if well.preview_count > 0 {
                    format!("{} lines · scroll to read all", well.preview_count)
                } else if well.resource_count > 1 {
                    format!("{} items · scroll to read all", well.resource_count)
                } else {
                    format!("{} lines · scroll to read all", well.lines.len())
                };
                p.text(Face::Ui, 11.5, bar.x, bar.cy(), &info, pal.muted, info_w);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_form(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        x: f32,
        w: f32,
        form: &FormAsk,
        total_asks: usize,
        enabled: bool,
        status: Option<&(String, bool)>,
        painted: &mut PaintedLayout,
        uncovered: bool,
    ) {
        let scale = p.scale;
        let edge = look::edge(pal);
        let dkey = (form.key.session.clone(), form.key.id.clone());

        // Measure header + body + pinned footer.
        let mut head_total = HEAD_H + HEAD_GAP;
        if form.subagent.as_deref().is_some_and(|s| !s.is_empty()) {
            head_total += SUBAGENT_H + SUBAGENT_GAP;
        }
        let draft = self.drafts.get(&dkey);
        let body_h = layout::measure_form_body_height(form, draft, w, scale);
        let foot_h = layout::measure_form_footer_height(form, status, w, p);

        let foot_top = area.bottom() - BOTTOM_PAD - foot_h;
        let scroll_top = area.y + TOP_PAD + head_total;
        let scroll_room = (foot_top - 10.0 - scroll_top).max(0.0);
        let needs_scroll = body_h > foot_top - scroll_top;
        let body_w = if needs_scroll { (w - 8.0).max(24.0) } else { w };
        let painted_body_h =
            if needs_scroll { layout::measure_form_body_height(form, draft, body_w, scale) } else { body_h };
        let over = (painted_body_h - scroll_room).max(0.0);
        self.card_scroll = if needs_scroll { self.card_scroll.clamp(0.0, over) } else { 0.0 };
        painted.card_over = if needs_scroll { over } else { 0.0 };

        // Fixed head (always visible at top of card).
        let head_y = area.y + TOP_PAD;
        self.draw_head(
            p,
            pal,
            Rect::new(x, head_y, w, HEAD_H),
            if self.native { "Agent asks" } else { "Question" },
            ("", ""),
            total_asks,
            enabled,
            painted,
        );

        if let Some(sub) = form.subagent.as_deref().filter(|s| !s.is_empty()) {
            draw_subagent_badge(p, pal, Rect::new(x, head_y + HEAD_H + HEAD_GAP, w, SUBAGENT_H), sub);
        }

        // Scrollable body area (title + fields or unavailable question).
        let body_rect = if needs_scroll {
            Rect::new(area.x, scroll_top, area.w, scroll_room)
        } else {
            Rect::new(area.x, scroll_top, area.w, (foot_top - scroll_top).max(0.0))
        };
        painted.body_rect = body_rect;
        let body_clip = p.clip(body_rect);
        let first_body_hit = painted.hits.len();
        let body_origin_y = scroll_top;
        let mut y = scroll_top - self.card_scroll;

        let intro_top = y;
        let mut intro_fits = x >= body_rect.x && x + body_w <= body_rect.right();
        for (text, size, semibold) in layout::form_intro(form) {
            let tl = layout::text_layout(text, pal, pal.text, scale, body_w, size, semibold);
            intro_fits &= tl.width() <= body_w;
            tl.draw(p, x, y, None, pal);
            y += tl.height().ceil();
            painted.form_intro_h = y - intro_top;
            y += 10.0;
        }
        if self.focus == Some(FocusTarget::FormIntro) {
            let intro = intersect(Rect::new(x, intro_top, body_w, painted.form_intro_h), body_rect);
            if intro.h > 0.0 && intro.w > 0.0 {
                draw_ring(p, pal, intro, 5.0);
            }
        }

        match &form.fields {
            None => {
                let ml = layout::text_layout(UNAVAILABLE_TEXT, pal, look::soft(pal), scale, body_w, BODY_SIZE, false);
                ml.draw(p, x, y, None, pal);
            }
            Some(fields) => {
                for (fi, field) in fields.iter().enumerate() {
                    let fh = self.draw_field(
                        p,
                        pal,
                        &dkey,
                        fi,
                        field,
                        x,
                        y,
                        body_w,
                        body_origin_y,
                        enabled,
                        body_rect,
                        painted,
                    );
                    y += fh;
                    if fi + 1 < fields.len() {
                        y += FIELD_GAP;
                    }
                }
            }
        }

        p.restore(body_clip);
        clip_hits(&mut painted.hits, first_body_hit, body_rect);

        if needs_scroll {
            p.fill(Rect::new(x, foot_top - 7.0, w, p.px()), edge);
            let track = Rect::new(area.right() - 7.0, body_rect.y + 4.0, 3.0, (body_rect.h - 8.0).max(0.0));
            if let Some(thumb) = layout::thumb_rect(track, body_rect.h, over, self.card_scroll) {
                p.rbox(thumb, 1.5, pal.thumb);
            }
        }

        if uncovered {
            self.record_form_review(painted, body_w, scale, intro_fits);
        }

        // Pinned footer (status notice + Dismiss + Send answer).
        let mut fy = foot_top;
        if let Some((text, warn)) = status {
            let ink = if *warn { pal.warn } else { pal.muted };
            let sl = layout::text_layout(text, pal, ink, scale, w, NOTE_SIZE, false);
            sl.draw(p, x, fy, None, pal);
            fy += sl.height().ceil().max(STATUS_H) + 6.0;
        }

        if form.fields.is_none() {
            let width = (p.measure(Face::Semibold, 12.5, "Dismiss") + 28.0).min(w);
            self.draw_pill_button(
                p,
                pal,
                Rect::new(x + w - width, fy, width, BUTTON_H),
                "Dismiss",
                false,
                enabled,
                Hit::Dismiss,
                FocusTarget::Dismiss,
                painted,
            );
            return;
        }
        let primary_label = "Send answer";
        let secondary_label = "Dismiss";
        let pw = (p.measure(Face::Semibold, 12.5, primary_label) + 28.0).min(w);
        let sw = (p.measure(Face::Semibold, 12.5, secondary_label) + 28.0).min(w);
        let stacked = pw + sw + BUTTON_GAP > w;

        let (dismiss_rect, primary_rect) = if stacked {
            (Rect::new(x, fy + BUTTON_H + BUTTON_GAP, w, BUTTON_H), Rect::new(x, fy, w, BUTTON_H))
        } else {
            let pr = Rect::new(x + w - pw, fy, pw, BUTTON_H);
            let dr = Rect::new(pr.x - BUTTON_GAP - sw, fy, sw, BUTTON_H);
            (dr, pr)
        };

        if !stacked {
            let hint = "Esc to dismiss";
            let hw = p.measure(Face::Ui, 12.0, hint);
            if x + hw + 12.0 < dismiss_rect.x {
                p.text(Face::Ui, 12.0, x, fy + BUTTON_H / 2.0, hint, pal.muted, dismiss_rect.x - x - 12.0);
            }
        }

        self.draw_pill_button(
            p,
            pal,
            dismiss_rect,
            secondary_label,
            false,
            enabled,
            Hit::Dismiss,
            FocusTarget::Dismiss,
            painted,
        );
        self.draw_pill_button(
            p,
            pal,
            primary_rect,
            primary_label,
            true,
            enabled,
            Hit::SendAnswer,
            FocusTarget::SendAnswer,
            painted,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_field(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        ask_id: &AskDraftKey,
        fi: usize,
        field: &Field,
        x: f32,
        mut y: f32,
        w: f32,
        body_origin_y: f32,
        enabled: bool,
        body_clip: Rect,
        painted: &mut PaintedLayout,
    ) -> f32 {
        let start_y = y;
        let scale = p.scale;
        let edge = look::edge(pal);
        let missing = self.drafts.get(ask_id).is_some_and(|d| d.missing.get(fi).copied().unwrap_or(false));
        let metrics = layout::measure_field(field, missing, w, scale);

        // Field title + Required badge.
        let heading = layout::field_heading(field);
        let title_text = if field.required { format!("{heading} *") } else { heading };
        let title_w = if field.required { (w - 64.0).max(40.0) } else { w };
        layout::text_layout(&title_text, pal, pal.text, scale, title_w, CHOICE_SIZE, true).draw(p, x, y, None, pal);
        if field.required {
            let req = "Required";
            let rw = p.measure(Face::Semibold, 11.0, req);
            let ink = if missing { pal.warn } else { pal.muted };
            p.text(Face::Semibold, 11.0, x + w - rw, y + 9.0, req, ink, rw + 2.0);
        }
        y += metrics.title_h + 6.0;

        if !field.description.is_empty() {
            layout::text_layout(&field.description, pal, pal.muted, scale, w, NOTE_SIZE, false)
                .draw(p, x, y, None, pal);
            y += metrics.desc_h + 6.0;
        }

        let border = if missing { pal.warn } else { edge };

        match &field.kind {
            FieldKind::Text => {
                let rect = Rect::new(x, y, w, FIELD_H);
                self.draw_text_box(
                    p,
                    pal,
                    ask_id,
                    fi,
                    rect,
                    "Type your answer…",
                    enabled,
                    missing,
                    body_origin_y,
                    body_clip,
                    painted,
                );
                y += FIELD_H;
            }
            FieldKind::One { options, custom } | FieldKind::Many { options, custom } => {
                let multi = matches!(&field.kind, FieldKind::Many { .. });
                y = self.draw_choice_field(
                    p,
                    pal,
                    ask_id,
                    fi,
                    options,
                    &metrics.choices,
                    *custom,
                    multi,
                    x,
                    y,
                    w,
                    border,
                    enabled,
                    missing,
                    body_origin_y,
                    body_clip,
                    painted,
                );
            }
            FieldKind::YesNo => {
                let value = match self.drafts.get(ask_id).and_then(|d| d.fields.get(fi)) {
                    Some(FieldDraft::YesNo(v)) => *v,
                    _ => None,
                };
                let half = ((w - BUTTON_GAP) / 2.0).floor().max(40.0);
                for (is_yes, label, bx) in [(true, "Yes", x), (false, "No", x + half + BUTTON_GAP)] {
                    let r = Rect::new(bx, y, half, YESNO_H);
                    let on = value == Some(is_yes);
                    let hit = Hit::FieldYesNo(fi, is_yes);
                    let focus_id = FocusTarget::FieldYesNo(fi, is_yes);
                    let hot = enabled && self.hover == Some(hit);
                    let focused = self.focus == Some(focus_id);
                    let fill = match (on, hot) {
                        (_, true) => pal.hover,
                        (true, false) => selected_fill(pal),
                        (false, false) => pal.page,
                    };
                    let b_edge = if on { pal.accent } else { border };
                    p.frame(r, 10.0, fill, b_edge);
                    draw_radio(p, pal, r.x + 20.0, r.cy(), on, enabled);
                    let ink = if enabled { pal.text } else { pal.muted };
                    p.text(Face::Semibold, CHOICE_SIZE, r.x + 36.0, r.cy(), label, ink, (r.w - 44.0).max(0.0));
                    if focused {
                        draw_ring(p, pal, r, 10.0);
                    }
                    painted.focus_spans.push((
                        focus_id,
                        r.y - body_origin_y + self.card_scroll,
                        r.bottom() - body_origin_y + self.card_scroll,
                    ));
                    if enabled {
                        painted.hits.push((r, hit));
                    }
                }
                y += YESNO_H;
            }
        }

        // Keep the heading, description and controls in one span. The validation hint is
        // outside it because its appearance does not change what the user needs to review.
        let offset = self.card_scroll - body_origin_y;
        painted.field_spans.push((start_y + offset, y + offset));

        if missing {
            y += 4.0;
            layout::text_layout("This field is required.", pal, pal.warn, scale, w, NOTE_SIZE, false)
                .draw(p, x, y, None, pal);
            y += metrics.error_h;
        }

        y - start_y
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_choice_field(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        ask_id: &AskDraftKey,
        fi: usize,
        options: &[Choice],
        choices: &[layout::ChoiceMetrics],
        custom: bool,
        multi: bool,
        x: f32,
        mut y: f32,
        w: f32,
        border: mdshared_ui::gfx::Rgb,
        enabled: bool,
        missing: bool,
        body_origin_y: f32,
        body_clip: Rect,
        painted: &mut PaintedLayout,
    ) -> f32 {
        let scale = p.scale;
        let edge = look::edge(pal);
        if !options.is_empty() {
            let selected: Vec<bool> = match self.drafts.get(ask_id).and_then(|d| d.fields.get(fi)) {
                Some(FieldDraft::One { selected, .. }) => (0..options.len()).map(|oi| *selected == Some(oi)).collect(),
                Some(FieldDraft::Many { checked, .. }) => checked.clone(),
                _ => vec![false; options.len()],
            };
            let list_h: f32 = choices.iter().map(|c| c.row_h).sum();
            p.frame(Rect::new(x, y, w, list_h), 10.0, pal.page, border);
            let mut ry = y;
            for (oi, (opt, m)) in options.iter().zip(choices).enumerate() {
                let row = Rect::new(x, ry, w, m.row_h);
                let on = selected.get(oi).copied().unwrap_or(false);
                let hit = Hit::FieldOption(fi, oi);
                let focus_id = FocusTarget::FieldOption(fi, oi);
                let hot = enabled && self.hover == Some(hit);
                let focused = self.focus == Some(focus_id);
                if hot || on {
                    p.rbox(row.inset(2.0), 8.0, if hot { pal.hover } else { selected_fill(pal) });
                }
                if oi > 0 {
                    p.fill(Rect::new(x + 1.0, ry, w - 2.0, p.px()), edge);
                }
                let mark_cy = if opt.description.is_empty() { row.cy() } else { ry + CHOICE_PAD_Y + 9.0 };
                if multi {
                    draw_checkbox(p, pal, x + 12.0, mark_cy - 8.0, on, enabled);
                } else {
                    draw_radio(p, pal, x + 20.0, mark_cy, on, enabled);
                }
                let tx = x + 40.0;
                let tw = (w - 54.0).max(40.0);
                let ink = if enabled { pal.text } else { pal.muted };
                let ly = if opt.description.is_empty() { row.cy() - m.label_h / 2.0 } else { ry + CHOICE_PAD_Y };
                layout::text_layout(&opt.label, pal, ink, scale, tw, CHOICE_SIZE, true).draw(p, tx, ly, None, pal);
                if !opt.description.is_empty() {
                    layout::text_layout(&opt.description, pal, pal.muted, scale, tw, NOTE_SIZE, false).draw(
                        p,
                        tx,
                        ly + m.label_h + CHOICE_NOTE_GAP,
                        None,
                        pal,
                    );
                }
                if focused {
                    draw_ring(p, pal, row.inset(2.0), 8.0);
                }
                painted.focus_spans.push((
                    focus_id,
                    ry - body_origin_y + self.card_scroll,
                    ry + m.row_h - body_origin_y + self.card_scroll,
                ));
                if enabled {
                    // With a long option description, the label and its control still have a
                    // row of their own. The form review covers the rest of the description.
                    let hit_row = if row.h > body_clip.h && !opt.description.is_empty() {
                        Rect::new(row.x, row.y, row.w, m.label_h + 2.0 * CHOICE_PAD_Y)
                    } else {
                        row
                    };
                    // A wheel step may straddle two options. Only the painted part
                    // is interactive. Permission rows still require full visibility.
                    let visible = intersect(hit_row, body_clip);
                    if visible.h > 0.0 && visible.w > 0.0 {
                        painted.hits.push((visible, hit));
                    }
                }
                ry += m.row_h;
            }
            y = ry;
        }
        if custom {
            if !options.is_empty() {
                y += 6.0;
            }
            let placeholder = if multi { "Add your own answer…" } else { "Or type your own answer…" };
            self.draw_text_box(
                p,
                pal,
                ask_id,
                fi,
                Rect::new(x, y, w, FIELD_H),
                placeholder,
                enabled,
                missing,
                body_origin_y,
                body_clip,
                painted,
            );
            y += FIELD_H;
        }
        y
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_box(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        ask_id: &AskDraftKey,
        fi: usize,
        rect: Rect,
        placeholder: &str,
        enabled: bool,
        missing: bool,
        body_origin_y: f32,
        body_clip: Rect,
        painted: &mut PaintedLayout,
    ) {
        let edge = look::edge(pal);
        let focus_id = FocusTarget::FieldText(fi);
        let focused = enabled && self.focus == Some(focus_id);
        let border = if missing {
            pal.warn
        } else if focused {
            mix(edge, pal.text, 0.45)
        } else {
            edge
        };
        p.frame(rect, 10.0, pal.page, border);
        if focused {
            draw_ring(p, pal, rect, 10.0);
        }
        let text_rect = Rect::new(rect.x + 12.0, rect.y + 7.0, (rect.w - 24.0).max(0.0), (rect.h - 14.0).max(0.0));
        if let Some(entry) =
            self.drafts.get_mut(ask_id).and_then(|d| d.fields.get_mut(fi)).and_then(FieldDraft::text_entry_mut)
        {
            paint_text_entry(p, pal, entry, rect, rect, text_rect, placeholder, enabled, focused, body_clip, painted);
        }
        painted.focus_spans.push((
            focus_id,
            rect.y - body_origin_y + self.card_scroll,
            rect.bottom() - body_origin_y + self.card_scroll,
        ));
        if enabled {
            painted.hits.push((rect, Hit::FieldText(fi)));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_reject_box(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        ask_id: &AskDraftKey,
        rect: Rect,
        enabled: bool,
        body_origin_y: f32,
        body_clip: Rect,
        painted: &mut PaintedLayout,
    ) {
        let edge = look::edge(pal);
        let focus_id = FocusTarget::RejectField;
        let enabled = enabled && contains_rect(body_clip, rect);
        let focused = enabled && self.focus == Some(focus_id);
        let border = if focused { mix(edge, pal.text, 0.45) } else { edge };
        p.frame(rect, 10.0, pal.page, border);
        if focused {
            draw_ring(p, pal, rect, 10.0);
        }

        let btn = Rect::new(rect.right() - 34.0, rect.cy() - 14.0, 28.0, 28.0);
        let typed = self.reject_fields.get(ask_id).is_some_and(|e| !e.field.text().trim().is_empty());
        let btn_hot = enabled && self.hover == Some(Hit::RejectSend);
        let (fill, ink) = match (enabled, typed, btn_hot) {
            (false, _, _) => (look::quiet_fill(pal, pal.page), pal.muted),
            (true, true, _) => (pal.accent, pal.on_accent),
            (true, false, true) => (pal.hover, pal.text),
            (true, false, false) => (look::quiet_fill(pal, pal.page), pal.muted),
        };
        look::round_icon(p, btn, fill, look::ARROW_UP, 14.0, ink);

        let right = btn.x - 6.0;
        let field_frame = Rect::new(rect.x, rect.y, (right - rect.x).max(0.0), rect.h);
        let text_rect =
            Rect::new(rect.x + 12.0, rect.y + 7.0, (right - rect.x - 12.0).max(0.0), (rect.h - 14.0).max(0.0));
        if let Some(entry) = self.reject_fields.get_mut(ask_id) {
            paint_text_entry(
                p,
                pal,
                entry,
                rect,
                field_frame,
                text_rect,
                if self.native { "No, and tell the agent what to do instead…" } else { "No, and explain why…" },
                enabled,
                focused,
                body_clip,
                painted,
            );
        }
        painted.focus_spans.push((
            focus_id,
            rect.y - body_origin_y + self.card_scroll,
            rect.bottom() - body_origin_y + self.card_scroll,
        ));
        if enabled {
            painted.hits.push((field_frame, Hit::RejectField));
            painted.hits.push((btn, Hit::RejectSend));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_head(
        &self,
        p: &mut Painter,
        pal: &Palette,
        r: Rect,
        chip: &str,
        (title, icon): (&str, &str),
        total_asks: usize,
        enabled: bool,
        painted: &mut PaintedLayout,
    ) {
        let ground = look::raised(pal);
        let tint = mix(ground, pal.text, 0.09);

        // Close button (Esc / Reject / Dismiss).
        let close_rect = Rect::new(r.right() - HEAD_H, r.y, HEAD_H, HEAD_H);
        let close_hot = enabled && self.hover == Some(Hit::Close);
        if close_hot {
            p.rbox(close_rect, 6.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 13.0, close_rect.cx(), close_rect.cy(), if close_hot { pal.text } else { pal.muted });
        if enabled {
            painted.hits.push((close_rect, Hit::Close));
        }
        let mut right = close_rect.x - 8.0;

        // Queue counter ("1 of 3") when more requests wait.
        if let Some((count, cw)) = queue_badge(p, r, total_asks) {
            let badge = Rect::new(right - cw, r.y + 1.0, cw, 22.0);
            p.rbox(badge, 11.0, mix(ground, pal.text, 0.07));
            p.text_center(Face::Semibold, CHIP_SIZE, badge, &count, pal.muted);
            right = badge.x - 8.0;
        }

        let mut x = r.x;
        if !chip.is_empty() {
            let cw = (p.measure(Face::Semibold, CHIP_SIZE, chip) + 18.0).min((right - x).max(0.0));
            let pill = Rect::new(x, r.y + 1.0, cw, 22.0);
            p.rbox(pill, 11.0, tint);
            p.text(Face::Semibold, CHIP_SIZE, pill.x + 9.0, pill.cy(), chip, pal.muted, (cw - 16.0).max(0.0));
            x += cw + 10.0;
        }
        if !title.is_empty() {
            if !icon.is_empty() {
                let tile = Rect::new(x, r.y, 26.0, HEAD_H);
                p.rbox(tile, 7.0, tint);
                p.icon(icon, 14.0, tile.cx(), tile.cy(), pal.text);
                x += 34.0;
            }
            p.text(Face::Semibold, TITLE_SIZE, x, r.cy(), title, pal.text, (right - x).max(0.0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pill_button(
        &self,
        p: &mut Painter,
        pal: &Palette,
        rect: Rect,
        label: &str,
        primary: bool,
        enabled: bool,
        hit: Hit,
        focus_id: FocusTarget,
        painted: &mut PaintedLayout,
    ) {
        let enabled = enabled && p.measure(Face::Semibold, 12.5, label) <= rect.w - 12.0;
        let hot = enabled && self.hover == Some(hit);
        let focused = enabled && self.focus == Some(focus_id);
        let (fill, ink) = match (enabled, primary, hot) {
            (false, _, _) => (look::quiet_fill(pal, pal.page), pal.muted),
            (true, true, false) => (pal.accent, pal.on_accent),
            (true, true, true) => (mix(pal.accent, pal.text, 0.12), pal.on_accent),
            (true, false, true) => (pal.hover, pal.text),
            (true, false, false) => (look::quiet_fill(pal, pal.page), pal.text),
        };
        p.rbox(rect, rect.h / 2.0, fill);
        p.text_center(Face::Semibold, 12.5, rect, label, ink);
        if focused {
            draw_ring(p, pal, rect, rect.h / 2.0);
        }
        if enabled {
            painted.hits.push((rect, hit));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_entry(
    p: &mut Painter,
    pal: &Palette,
    entry: &mut super::TextEntry,
    outer_rect: Rect,
    field_frame: Rect,
    text_rect: Rect,
    placeholder: &str,
    enabled: bool,
    focused: bool,
    body_clip: Rect,
    painted: &mut PaintedLayout,
) {
    let colors = FieldColors {
        text: if enabled { pal.text } else { pal.muted },
        placeholder: pal.faint,
        selection: pal.selection,
        caret: pal.text,
    };
    let caret =
        entry.field.draw_with_caret(p, text_rect, Face::Ui, CHOICE_SIZE, &colors, placeholder, focused, focused);
    let visible = contains_rect(body_clip, outer_rect);
    let hit = FieldHit { area: text_rect, face: Face::Ui, size: CHOICE_SIZE, scale: p.scale };
    entry.area = visible.then(|| FieldArea::new(intersect(field_frame, body_clip), hit));
    entry.caret = (focused && visible).then_some(caret);
    if focused && visible {
        painted.ime_rect = Some(caret);
    }
}

fn queue_badge(p: &mut Painter, r: Rect, total: usize) -> Option<(String, f32)> {
    if total <= 1 {
        return None;
    }
    let count = format!("1 of {total}");
    let width = p.measure(Face::Semibold, CHIP_SIZE, &count) + 16.0;
    (r.w - HEAD_H - 8.0 - width > 20.0).then_some((count, width))
}

fn head_title_width(p: &mut Painter, r: Rect, total: usize) -> f32 {
    r.w - HEAD_H - 8.0 - queue_badge(p, r, total).map_or(0.0, |(_, width)| width + 8.0)
}

fn draw_subagent_badge(p: &mut Painter, pal: &Palette, r: Rect, subagent: &str) {
    let ground = look::raised(pal);
    let tint = mix(ground, pal.accent, if pal.dark { 0.16 } else { 0.10 });
    let label = format!("Subagent: {subagent}");
    let tw = p.measure(Face::Semibold, CHIP_SIZE, &label);
    let pw = (tw + 30.0).min(r.w);
    let pill = Rect::new(r.x, r.y, pw, r.h);
    p.rbox(pill, r.h / 2.0, tint);
    p.icon(look::AGENT, 12.0, pill.x + 12.0, pill.cy(), pal.accent);
    p.text(Face::Semibold, CHIP_SIZE, pill.x + 22.0, pill.cy(), &label, pal.text, (pw - 30.0).max(0.0));
}

fn selected_fill(pal: &Palette) -> mdshared_ui::gfx::Rgb {
    mix(pal.page, pal.accent, if pal.dark { 0.16 } else { 0.09 })
}

fn control_border(pal: &Palette) -> mdshared_ui::gfx::Rgb {
    mix(look::edge(pal), pal.muted, if pal.dark { 0.45 } else { 0.55 })
}

fn draw_radio(p: &mut Painter, pal: &Palette, cx: f32, cy: f32, on: bool, enabled: bool) {
    let outer = Rect::new(cx - 8.0, cy - 8.0, 16.0, 16.0);
    let edge = if on && enabled { pal.accent } else { control_border(pal) };
    p.frame(outer, 8.0, pal.page, edge);
    if on {
        let dot = Rect::new(cx - 4.0, cy - 4.0, 8.0, 8.0);
        p.rbox(dot, 4.0, if enabled { pal.accent } else { pal.muted });
    }
}

fn draw_checkbox(p: &mut Painter, pal: &Palette, x: f32, y: f32, on: bool, enabled: bool) {
    let r = Rect::new(x, y, 16.0, 16.0);
    if on {
        let fill = if enabled { pal.accent } else { pal.muted };
        p.rbox(r, 4.0, fill);
        p.icon(glyph::CHECK, 11.0, r.cx(), r.cy(), pal.on_accent);
    } else {
        p.frame(r, 4.0, pal.page, control_border(pal));
    }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 > x0 && y1 > y0 { Rect::new(x0, y0, x1 - x0, y1 - y0) } else { Rect::default() }
}

fn contains_rect(bounds: Rect, rect: Rect) -> bool {
    rect.w > 0.0
        && rect.h > 0.0
        && rect.x >= bounds.x
        && rect.y >= bounds.y
        && rect.right() <= bounds.right()
        && rect.bottom() <= bounds.bottom()
}

fn clip_hits(hits: &mut Vec<(Rect, Hit)>, first: usize, bounds: Rect) {
    let mut index = 0;
    hits.retain(|&(rect, _)| {
        let keep = index < first || contains_rect(bounds, rect);
        index += 1;
        keep
    });
}
