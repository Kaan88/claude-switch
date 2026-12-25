use super::*;
use crate::dialogs::Draw;
use mdshared_ui::gfx::{Face, Painter, Wrap};
use mdshared_ui::overlay::{DIALOG_PAD, dialog_card};
use mdshared_ui::textfield::FieldColors;

pub(super) const LINE: f32 = 18.0;
const FONT: f32 = 12.5;

pub fn draw_history_row(st: &mut AppState, p: &mut Painter, id: &str, x: f32, y: f32, w: f32, area: Rect) -> f32 {
    let pal = *st.pal();
    let files = st.compact.history.as_ref().filter(|(sid, _)| sid == id).map(|(_, files)| files.clone());
    let files = files.as_deref();
    let label =
        files.filter(|f| !f.is_empty()).map_or_else(|| "Handovers…".into(), |f| format!("Handovers ({})…", f.len()));
    let r = Rect::new(x, y - 13.0, 132.0, 27.0);
    let target = Target::Handovers;
    mdshared_ui::overlay::draw_dialog_button(
        p,
        &pal,
        r,
        &label,
        false,
        st.hover == Some(target),
        st.pressed == Some(target),
    );
    if r.bottom() <= area.bottom() {
        st.hits.push((r, target));
        // A handover of this session being written, written or failed in the background.
        let line = (w - r.w - 12.0).max(0.0);
        crate::handover_jobs::draw_details_line(st, p, id, r.right() + 12.0, r.cy(), line, Instant::now());
    }
    if let Some(latest) = files.and_then(|f| f.first()).and_then(|p| p.file_name()).and_then(|p| p.to_str()) {
        p.text(Face::Mono, 11.0, x, y + 29.0, latest, pal.muted, w);
        y + 55.0
    } else {
        y + 35.0
    }
}

impl Compact {
    pub fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let (width, height) = if self.phase == Phase::Preview { (840.0_f32, 608.0_f32) } else { (660.0, 410.0) };
        self.summary_area = None;
        let card = dialog_card(width.min(w - 28.0), height.min(h - 24.0), w, h);
        let footer = d.card(p, card);
        let body = Rect::new(card.x + DIALOG_PAD, card.y + 51.0, card.w - DIALOG_PAD * 2.0, footer.y - card.y - 51.0);
        d.title(
            p,
            card,
            match self.phase {
                Phase::Setup => "Hand over",
                Phase::Consent => "Allow this provider?",
                Phase::Preview => "Review handover",
                Phase::History => "Handovers",
            },
        );
        if self.phase != Phase::Preview || self.choice.is_some() {
            p.text(Face::Ui, FONT, body.x, body.y + 8.0, &self.name, d.pal.muted, body.w);
        }
        match self.phase {
            Phase::Setup => self.draw_setup(d, p, body, footer),
            Phase::Consent => self.draw_consent(d, p, body, footer),
            Phase::Preview => self.draw_preview(d, p, body, footer),
            Phase::History => self.draw_history(d, p, body, footer),
        }
        if let Some((message, error)) = &self.message {
            p.text(
                Face::Ui,
                12.0,
                body.x,
                footer.y - 12.0,
                message,
                if *error { d.pal.danger } else { d.pal.muted },
                body.w,
            );
        }
    }

    fn draw_setup(&mut self, d: &mut Draw<'_>, p: &mut Painter, body: Rect, footer: Rect) {
        if self.choice.is_some() {
            p.text(
                Face::Ui,
                FONT,
                body.x,
                body.y + 34.0,
                if self.choice == Some(Choice::Model) { "Choose who writes the handover" } else { "Choose an account" },
                d.pal.text,
                body.w,
            );
            self.draw_options(d, p, body, body.y + 50.0);
            d.footer(p, footer, &[("‹ Back", false, if self.choice == Some(Choice::Model) { MODEL } else { ACCOUNT })]);
            return;
        }
        let account = self.account_label(self.account).into_owned();
        if self.compact_in_place {
            let y = body.y + 54.0;
            p.text(Face::Ui, FONT, body.x, y - 13.0, "Open as", d.pal.muted, body.w);
            d.button(p, Rect::new(body.x, y, body.w.min(280.0), 32.0), &format!("{account}   ▾"), false, ACCOUNT);
            let h = p.paragraph_wrapped(
                Face::Ui,
                13.0,
                body.x,
                y + 52.0,
                body.w,
                "Claude Code will run /compact in this tab, keeping the same session ID, Chrome tab groups, and background jobs. No handover summary is written.",
                d.pal.text,
                Wrap::Words,
            );
            p.paragraph_wrapped(
                Face::Ui,
                12.0,
                body.x,
                y + 64.0 + h,
                body.w,
                "Pick another account above to write a handover and open a new tab instead.",
                d.pal.muted,
                Wrap::Words,
            );
            let mut buttons = vec![("Compact here", true, OK), ("Cancel", false, CANCEL)];
            if self.has_review {
                buttons.push(("Return to review", false, RESUME_REVIEW));
            }
            d.footer(p, footer, &buttons);
            return;
        }
        let busy = self.job.is_some();
        let ready = !busy && !self.models.is_empty();
        let model = self.models.get(self.model).map_or("No model selected".into(), |_| self.writer(self.model));
        let half = (body.w - 16.0) / 2.0;
        let y = body.y + 54.0;
        p.text(Face::Ui, FONT, body.x, y - 13.0, "Written by", d.pal.muted, half);
        p.text(Face::Ui, FONT, body.x + half + 16.0, y - 13.0, "Open as", d.pal.muted, half);
        if ready {
            d.button(p, Rect::new(body.x, y, half, 32.0), &format!("{model}   ▾"), false, MODEL);
            d.button(p, Rect::new(body.x + half + 16.0, y, half, 32.0), &format!("{account}   ▾"), false, ACCOUNT);
        } else {
            p.text(Face::Ui, FONT, body.x, y + 16.0, &model, d.pal.muted, half);
            p.text(Face::Ui, FONT, body.x + half + 16.0, y + 16.0, &account, d.pal.muted, half);
        }
        p.text(Face::Semibold, 13.0, body.x, body.y + 115.0, &self.focus_label(), d.pal.text, body.w);
        let blocked = self.make_blocked();
        if ready {
            self.draw_focus(d, p, Rect::new(body.x, body.y + 131.0, body.w, (body.h - 183.0).max(36.0)));
        } else if let Some(why) = blocked {
            p.paragraph_wrapped(Face::Ui, 13.0, body.x, body.y + 140.0, body.w, why, d.pal.text, Wrap::Words);
        }
        if ready && let Some(note) = &self.note {
            p.text(Face::Ui, 12.0, body.x, body.y + 97.0, note, d.pal.muted, body.w);
        }
        let note = if busy {
            if self.data.is_some() && !self.models.is_empty() {
                "Working… You can cancel without opening a new session."
            } else {
                "Reading the transcript…"
            }
        } else {
            "Focus changes emphasis only. You’ll review the handover before opening it."
        };
        p.text(Face::Ui, 12.0, body.x, footer.y - 33.0, note, d.pal.muted, body.w);
        // Shown even when it cannot run, so the user sees what is missing rather than no button.
        let mut buttons = vec![("Hand over", true, OK), ("Cancel", false, CANCEL)];
        if !busy {
            buttons.push(("Refresh models", false, REFRESH));
            if self.has_review {
                buttons.push(("Return to review", false, RESUME_REVIEW));
            }
        }
        d.footer_disabled(p, footer, &buttons, if ready { &[] } else { &[OK] });
    }

    fn draw_consent(&self, d: &mut Draw<'_>, p: &mut Painter, body: Rect, footer: Rect) {
        let entry = self.models.get(self.model).map(String::as_str).unwrap_or_default();
        let prompt = match super::native_writer(entry) {
            Some((endpoint, _)) => {
                format!("Assistant text and optional focus are sent to {endpoint}, the native agent's endpoint.")
            }
            None => {
                let provider = compact::provider(entry).unwrap_or("the provider");
                format!("Assistant text and optional focus are sent to {provider} through OpenCode.")
            }
        };
        let next = p.paragraph_wrapped(Face::Ui, 15.0, body.x, body.y + 43.0, body.w, &prompt, d.pal.text, Wrap::Words);
        p.paragraph_wrapped(
            Face::Ui,
            13.0,
            body.x,
            body.y + 64.0 + next,
            body.w,
            "The request also includes fixed tool categories, not tool arguments, command bodies or file paths from tool records. \
             Assistant text and your focus can themselves contain private details. Verbatim user prompts are added locally. \
             You can forget this consent in Settings.",
            d.pal.muted,
            Wrap::Words,
        );
        d.footer(p, footer, &[("Allow and hand over", true, OK), ("Back", false, BACK), ("Cancel", false, CANCEL)]);
    }

    fn draw_preview(&mut self, d: &mut Draw<'_>, p: &mut Painter, body: Rect, footer: Rect) {
        if let Some(choice) = self.choice {
            let title = match choice {
                Choice::Agent if self.job.is_some() => "Reading CLI agents…",
                Choice::Agent if self.agents.is_empty() => "No custom CLI agents found",
                Choice::Agent => "Choose an agent for the CLI session",
                Choice::NativeTarget => "Choose a native agent model",
                _ => "Choose an account",
            };
            p.text(Face::Ui, FONT, body.x, body.y + 18.0, title, d.pal.text, body.w);
            self.draw_options(d, p, body, body.y + 38.0);
            d.footer(p, footer, &[("‹ Back", false, BACK)]);
            return;
        }
        let start = d.hits.len();
        let narrow = body.w < 424.0;
        // With all CLI options present, reserve an editable line even at the minimum height.
        let compact = narrow || body.h < 385.0;
        let row_h = if compact { 24.0 } else { 30.0 };
        let step = row_h + if compact { 3.0 } else { 6.0 };
        let claude = self.destination == CLAUDE_DESTINATION;
        let cli = claude && !self.use_desktop;
        let native = self.destination == NATIVE_DESTINATION;
        let delete = cli && self.can_delete();
        let json = cli && self.json_offered;
        let option_rows =
            usize::from(claude) + usize::from(cli) + usize::from(native) + usize::from(delete) + usize::from(json);
        let gap = if compact { 33.0 } else { 48.0 };
        let option_top = footer.y - gap - (if narrow { 31.0 } else { 0.0 }) - option_rows as f32 * step - row_h;
        let line = |y| Rect::new(body.x, y, body.w, row_h);

        p.text(Face::Ui, FONT, body.x, body.y + 5.0, "New session name", d.pal.muted, body.w);
        let field = line(body.y + 17.0);
        p.frame(field, 5.0, d.pal.field, if self.name_has_keys() { d.pal.accent } else { d.pal.line });
        let inner = field.inset(7.0);
        self.name_hit = crate::fieldmouse::hit(p, inner, FONT);
        let colors =
            FieldColors { text: d.pal.text, placeholder: d.pal.muted, selection: d.pal.selection, caret: d.pal.text };
        let name_focused = self.name_has_keys();
        self.new_name.draw(p, inner, Face::Ui, FONT, &colors, "Enter a name", name_focused, true);
        d.hits.push((field, Target::Dialog(NAME_FIELD)));

        let y = field.bottom() + 16.0;
        let (chars, tokens) = compact::size(self.preview.text());
        p.text(Face::Ui, FONT, body.x, y, "Handover preview", d.pal.muted, body.w);
        let size = format!("{chars} chars · ~{tokens} tokens");
        if body.w > 120.0 + p.measure(Face::Ui, 11.5, &size) {
            p.text_right(Face::Ui, 11.5, body.right(), y, &size, d.pal.muted);
        }
        let editor = Rect::new(body.x, y + 11.0, body.w, (option_top - y - 36.0).max(32.0));
        let focused = self.summary_focused();
        p.frame(editor, 6.0, d.pal.field, if focused { d.pal.accent } else { d.pal.line });
        let area = mdshared_ui::textarea::Area::new(editor.inset(8.0), Face::Ui, 13.0, p.scale);
        self.summary_area = Some(area);
        self.preview.draw(p, area, &mdshared_ui::textarea::AreaColors::from_palette(&d.pal), focused, true);
        self.preview.draw_bars(p, &d.pal, area, focused);
        d.hits.push((editor, Target::Dialog(EDITOR)));

        p.text(Face::Ui, FONT, body.x, option_top - 11.0, "Continue in", d.pal.muted, body.w);
        let third = (body.w - 12.0) / 3.0;
        for (i, (label, id)) in
            [("Claude", CLAUDE_DESTINATION), ("Native", NATIVE_DESTINATION), ("Codex", CODEX_DESTINATION)]
                .into_iter()
                .enumerate()
        {
            let r = Rect::new(body.x + i as f32 * (third + 6.0), option_top, third, row_h);
            if !self.destination_available(id) {
                p.frame(r, 5.0, d.pal.field, d.pal.line);
                p.text_center(Face::Ui, FONT, r, label, d.pal.muted);
            } else {
                d.button(p, r, label, false, id);
                if self.destination == id {
                    p.frame(r, 5.0, d.pal.selection, d.pal.accent);
                    p.text_center(Face::Semibold, 13.0, r, label, d.pal.text);
                }
            }
        }

        let mut y = option_top + step;
        if claude {
            let account = format!("Account: {}  ▾", self.account_label(self.account));
            let row = line(y);
            let account_w = if self.desktop { row.w * 0.58 } else { row.w };
            d.button(p, Rect::new(row.x, row.y, account_w, row.h), &account, false, ACCOUNT);
            if self.desktop {
                let r = Rect::new(row.x + account_w + 6.0, row.y, row.w - account_w - 6.0, row.h);
                let label = if self.use_desktop { "Desktop → CLI" } else { "CLI → Desktop" };
                d.button(p, r, label, false, SWITCH_APP);
            }
            y += step;
        }
        if cli {
            d.button(p, line(y), &format!("Agent: {}  ▾", self.agent_label()), false, AGENT);
            y += step;
        }
        if native {
            let label = self.native_targets.get(self.native_target).map_or_else(
                || "No model available".into(),
                |(endpoint, model)| format!("Model: {model} · {endpoint}  ▾"),
            );
            d.button(p, line(y), &label, false, NATIVE_MODEL);
            y += step;
        }
        if json {
            self.draw_review_check(
                d,
                p,
                line(y),
                JSON_BOX,
                self.json,
                self.json_enabled(),
                if self.in_place { "JSON mode · new tabs only" } else { "Open in JSON mode · Alt+J" },
            );
            y += step;
        }
        if delete {
            self.draw_review_check(
                d,
                p,
                line(y),
                DELETE_ORIGINAL,
                self.delete_original,
                true,
                "Delete original after creation · Alt+D",
            );
            y += step;
        }
        let note = if cli {
            if crate::compact_open::uses_file(self.preview.text()) {
                "The summary is too long to pass directly: the session will read it from a file.".into()
            } else {
                self.agent_note()
            }
        } else if claude {
            "Paste the copied summary into Claude Desktop. The original is kept.".into()
        } else {
            "Opens a new tab and keeps the original.".into()
        };
        p.text(Face::Ui, 11.5, body.x, y + 8.0, &note, d.pal.muted, body.w);

        let right = [
            (
                if self.review_busy {
                    "Opening…"
                } else if cli && self.in_place {
                    "Continue here"
                } else {
                    "Continue"
                },
                true,
                OK,
            ),
            ("Cancel", false, CANCEL),
            ("Back", false, BACK),
        ];
        let mut left = vec![("Copy", false, COPY), ("Save as…", false, SAVE)];
        if self.offers.chatgpt {
            left.push(("ChatGPT", false, CHATGPT));
        }
        if narrow {
            let r = Rect::new(body.x, footer.y - 43.0, body.w, 26.0);
            d.button(p, r, "Copy, save or share  ▾", false, MORE);
            self.more_at = Some(r);
            d.footer(p, footer, &right);
        } else {
            self.more_at = d.footer_split(p, footer, &right, &left, MORE);
        }
        // Tab order follows the form, not the order in which the footer paints its right side.
        self.review_stops = [
            NAME_FIELD,
            EDITOR,
            CLAUDE_DESTINATION,
            ACCOUNT,
            SWITCH_APP,
            AGENT,
            NATIVE_MODEL,
            JSON_BOX,
            DELETE_ORIGINAL,
            COPY,
            SAVE,
            CHATGPT,
            MORE,
            BACK,
            CANCEL,
            OK,
        ]
        .into_iter()
        .filter(|&id| d.hits[start..].iter().any(|(_, t)| *t == Target::Dialog(id)))
        .collect();
        if let Some(id) = self.review_focus.filter(|&id| id != EDITOR && id != NAME_FIELD) {
            let id = if id == CLAUDE_DESTINATION { self.destination } else { id };
            if let Some((r, _)) = d.hits[start..].iter().find(|(_, t)| *t == Target::Dialog(id)) {
                mdshared_ui::focus::draw_ring(p, &d.pal, *r, 5.0);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_review_check(
        &self,
        d: &mut Draw<'_>,
        p: &mut Painter,
        r: Rect,
        id: u32,
        set: bool,
        enabled: bool,
        label: &str,
    ) {
        use mdshared_ui::check::{TICK, Tick, draw_tick};
        if enabled {
            d.button(p, r, "", false, id);
        }
        let tick = if enabled { Tick::new(set) } else { Tick::disabled(set) };
        draw_tick(p, &d.pal, Rect::new(r.x + 8.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
        p.text(
            Face::Ui,
            FONT,
            r.x + TICK + 16.0,
            r.cy(),
            label,
            if enabled { d.pal.text } else { d.pal.muted },
            r.w - TICK - 24.0,
        );
    }

    fn draw_history(&self, d: &mut Draw<'_>, p: &mut Painter, body: Rect, footer: Rect) {
        if self.history.is_empty() {
            p.text(Face::Ui, 13.0, body.x, body.y + 44.0, "No handovers saved for this session.", d.pal.muted, body.w);
        } else {
            self.draw_options(d, p, body, body.y + 28.0);
        }
        d.footer(p, footer, &[("Close", true, CANCEL)]);
    }

    fn draw_options(&self, d: &mut Draw<'_>, p: &mut Painter, body: Rect, mut y: f32) {
        for i in self.scroll..(self.scroll + PAGE).min(self.count()) {
            let row = Rect::new(body.x, y, body.w, 27.0);
            if self.choice == Some(Choice::Agent) {
                let info = i.checked_sub(1).and_then(|i| self.agents.get(i));
                let (name, description) =
                    info.map_or((agents::DEFAULT, "No agent override"), |a| (a.name.as_str(), a.description.as_str()));
                d.button(p, row, "", self.agent_focus == i, OPTION + i as u32);
                let color = if self.agent_focus == i { d.pal.on_accent } else { d.pal.text };
                let mark = if self.agent == i { "✓  " } else { "" };
                // Give the name its own line so descriptions never push it out of view.
                p.text(Face::Semibold, 11.5, row.x + 9.0, row.y + 7.0, &format!("{mark}{name}"), color, row.w - 18.0);
                p.text(Face::Ui, 10.5, row.x + 9.0, row.y + 20.0, description, color, row.w - 18.0);
                y += 29.0;
                continue;
            }
            let (label, selected) = match self.choice {
                Some(Choice::Model) => (self.writer(i), self.model == i),
                Some(Choice::Account) => {
                    let selected = if self.phase == Phase::Preview { self.native_target_focus } else { self.account };
                    (self.account_label(i), selected == i)
                }
                Some(Choice::NativeTarget) => {
                    let (ep, model) = &self.native_targets[i];
                    (format!("{model} · {ep}").into(), self.native_target_focus == i)
                }
                Some(Choice::Agent) => unreachable!(),
                None => (self.history[i].file_name().and_then(|n| n.to_str()).unwrap_or("Handover").into(), false),
            };
            d.button(p, row, &label, selected, OPTION + i as u32);
            y += 29.0;
        }
        if self.scroll > 0 {
            d.button(p, Rect::new(body.x, y + 4.0, 103.0, 27.0), "‹ Previous", false, PREV);
        }
        if self.scroll + PAGE < self.count() {
            d.button(p, Rect::new(body.x + 111.0, y + 4.0, 103.0, 27.0), "Next ›", false, NEXT);
        }
    }

    fn draw_focus(&mut self, d: &mut Draw<'_>, p: &mut Painter, r: Rect) {
        p.frame(r, 5.0, d.pal.field, d.pal.line);
        let inner = r.inset(9.0);
        let cell = p.measure(Face::Mono, FONT, "M").max(1.0);
        self.edit_area = inner;
        self.cell_width = cell;
        // A review that opened by itself shows no caret until the editor is clicked.
        let caret = !self.unfocused;
        let editor = &mut self.focus;
        editor.visible = ((inner.h / LINE).floor() as usize).max(1);
        editor.wrap(((inner.w / cell) as usize).max(1));
        let clip = p.clip(inner);
        let selection = editor.selection();
        let caret_row = editor.row_at(editor.caret);
        if editor.text.is_empty() {
            p.text(
                Face::Ui,
                FONT,
                inner.x,
                inner.y + LINE / 2.0,
                "What should the handover keep?",
                d.pal.muted,
                inner.w,
            );
        }
        for (i, row) in editor.rows.iter().enumerate().skip(editor.scroll).take(editor.visible) {
            let y = inner.y + (i - editor.scroll) as f32 * LINE;
            let prefix_w = |p: &mut Painter, end| p.measure(Face::Mono, FONT, &editor.text[row.start..end]);
            let (start, end) = (selection.start.max(row.start), selection.end.min(row.end));
            if start < end {
                let a = prefix_w(p, start);
                let b = prefix_w(p, end);
                p.fill(Rect::new(inner.x + a, y, b - a, LINE), d.pal.selection);
            }
            let text = &editor.text[row.clone()];
            // The spaces a row breaks after hang past the edge: drawn, they would make a full row
            // too wide and cut its last word with an ellipsis. The clip is the edge.
            p.text(Face::Mono, FONT, inner.x, y + LINE / 2.0, text.trim_end(), d.pal.text, inner.w + cell);
            if i == caret_row && caret {
                let x = inner.x + prefix_w(p, editor.caret.min(row.end));
                p.fill(Rect::new(x, y + 2.0, p.px().max(1.0), LINE - 4.0), d.pal.accent);
            }
        }
        p.restore(clip);
        if editor.rows.len() > editor.visible {
            let height = (r.h * editor.visible as f32 / editor.rows.len() as f32).max(12.0);
            let fraction = editor.scroll as f32 / (editor.rows.len() - editor.visible) as f32;
            p.rbox(Rect::new(r.right() - 5.0, r.y + fraction * (r.h - height), 3.0, height), 1.5, d.pal.muted);
        }
        d.hits.push((r, Target::Dialog(EDITOR)));
    }
}
