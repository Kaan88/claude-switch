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

const RETURN: &str = "Return to review";

/// Whether the footer's buttons fit in it, each at least as wide as its label.
fn fits(p: &mut Painter, footer: Rect, buttons: &[(&str, bool, u32)]) -> bool {
    let start = footer.x + mdshared_ui::overlay::DIALOG_PAD;
    crate::dialogs::footer_layout(p, footer, buttons, &[]).right.last().is_none_or(|b| b.0 >= start)
}

/// In a narrow window with a wide font the way back to the review has a shorter name.
fn shorten_return(p: &mut Painter, footer: Rect, buttons: &mut [(&str, bool, u32)]) {
    if !fits(p, footer, buttons) {
        buttons.iter_mut().filter(|b| b.2 == RESUME_REVIEW).for_each(|b| b.0 = "Review");
    }
}

impl Compact {
    pub fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let (width, height) = if self.phase == Phase::Preview { (840.0_f32, 608.0_f32) } else { (660.0, 410.0) };
        self.summary_area = None;
        let card = dialog_card(width.min(w - 28.0), height.min(h - 24.0), w, h);
        let footer = d.card(p, card);
        let head = if self.phase != Phase::Preview || self.choice.is_some() {
            51.0
        } else if card.h < 520.0 {
            57.0
        } else {
            65.0
        };
        let body = Rect::new(card.x + DIALOG_PAD, card.y + head, card.w - DIALOG_PAD * 2.0, footer.y - card.y - head);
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
                if *error { d.danger_ink() } else { d.pal.muted },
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
                buttons.push((RETURN, false, RESUME_REVIEW));
                shorten_return(p, footer, &mut buttons);
            }
            d.footer(p, footer, &buttons);
            self.setup_ring(d, p);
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
            const REFRESH_LABEL: &str = "Refresh models";
            buttons.push((REFRESH_LABEL, false, REFRESH));
            if self.has_review {
                buttons.push((RETURN, false, RESUME_REVIEW));
                if !fits(p, footer, &buttons) {
                    // No room for four: this one goes over the box, on its label's line.
                    buttons.retain(|b| b.2 != REFRESH);
                    let w = (p.measure(Face::Semibold, 13.0, REFRESH_LABEL) + 20.0).ceil();
                    d.button(p, Rect::new(body.right() - w, body.y + 104.0, w, 23.0), REFRESH_LABEL, false, REFRESH);
                    shorten_return(p, footer, &mut buttons);
                }
            }
        }
        d.footer_disabled(p, footer, &buttons, if ready { &[] } else { &[OK] });
        self.setup_ring(d, p);
    }

    /// The setup step's focused button (`setup_key`).
    fn setup_ring(&self, d: &Draw<'_>, p: &mut Painter) {
        let Some(id) = self.review_focus else { return };
        if let Some((r, _)) = d.hits.iter().rev().find(|(_, t)| *t == Target::Dialog(id)) {
            mdshared_ui::focus::draw_ring(p, &d.pal, *r, 5.0);
        }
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
            p.text(Face::Ui, FONT, body.x, body.y + 34.0, title, d.pal.text, body.w);
            self.draw_options(d, p, body, body.y + 50.0);
            d.footer(p, footer, &[("‹ Back", false, BACK)]);
            return;
        }
        let start = d.hits.len();
        let narrow = body.w < 424.0;
        // With all CLI options present, reserve an editable line even at the minimum height.
        let tight = body.h < 330.0;
        let (row_h, step) = if tight {
            (21.0, 23.0)
        } else if narrow || body.h < 385.0 {
            (24.0, 27.0)
        } else {
            (30.0, 36.0)
        };
        let claude = self.destination == CLAUDE_DESTINATION;
        let cli = claude && !self.use_desktop;
        let native = self.destination == NATIVE_DESTINATION;
        let delete = cli && self.can_delete();
        let json = cli && self.json_offered;
        let option_rows =
            usize::from(claude) + usize::from(cli) + usize::from(native) + usize::from(delete) + usize::from(json);
        // Up from the footer: the line a message is shown on, More where it has a row of its own,
        // the note under the choices, the choices. In a tight window a message takes the note's place.
        let note = match &self.message {
            Some(_) if tight => String::new(),
            _ => self.review_note(),
        };
        let line_h = p.paragraph_height_wrapped(Face::Ui, 11.5, body.w, "A", Wrap::Words);
        let mut note_h = p.paragraph_height_wrapped(Face::Ui, 11.5, body.w, &note, Wrap::Words);
        // A tight window has room for two lines. More, with a very long agent's name, are one cut off.
        let cut = tight && note_h > line_h * 2.5;
        if cut {
            note_h = line_h;
        }
        let (more_h, more_gap) = if tight { (24.0, 4.0) } else { (26.0, 6.0) };
        let bottom = match &self.message {
            None if tight => 6.0,
            None if !narrow => 14.0,
            _ => 20.0,
        };
        let below = bottom + if narrow { more_h + more_gap } else { 0.0 };
        let note_top = footer.y - below - note_h;
        let option_top = note_top - if tight { 4.0 } else { 5.0 } - option_rows as f32 * step - row_h;
        let line = |y| Rect::new(body.x, y, body.w, row_h);

        p.text(Face::Ui, FONT, body.x, body.y + 5.0, "New session name", d.pal.muted, body.w);
        let field = line(body.y + 17.0);
        p.frame(field, 5.0, d.pal.field, if self.name_has_keys() { d.pal.accent } else { d.pal.line });
        let inner = crate::fieldmouse::text_area(field);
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
        let editor = Rect::new(body.x, y + 11.0, body.w, (option_top - y - if tight { 31.0 } else { 37.0 }).max(32.0));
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
                d.choice(p, r, label, self.destination == id, id);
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
            let label = self
                .native_label(self.native_targets.at)
                .map_or_else(|| "No model available".into(), |(model, _)| format!("Model: {model}  ▾"));
            d.button(p, line(y), &label, false, NATIVE_MODEL);
            y += step;
        }
        if json {
            let label = if self.in_place { "JSON mode · new tabs only" } else { "Open in JSON mode · Alt+J" };
            d.tick_row(p, line(y), label, self.json, self.json_enabled(), JSON_BOX);
            y += step;
        }
        if delete {
            let label = "Delete original after creation · Alt+D";
            d.tick_row(p, line(y), label, self.delete_original, true, DELETE_ORIGINAL);
        }
        if cut {
            p.text(Face::Ui, 11.5, body.x, note_top + line_h / 2.0, &note, d.pal.muted, body.w);
        } else {
            p.paragraph_wrapped(Face::Ui, 11.5, body.x, note_top, body.w, &note, d.pal.muted, Wrap::Words);
        }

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
            let r = Rect::new(body.x, note_top + note_h + more_gap, body.w, more_h);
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

    /// A native model of the list as shown, and what its list says of its speed.
    pub(super) fn native_label(&self, i: usize) -> Option<(String, Option<&str>)> {
        let model = self.native_targets.list.get(i)?;
        Some((format!("{} · {}", model.shown_name(), model.provider), model.note.as_deref()))
    }

    /// The line under the choices: what continuing there means.
    fn review_note(&self) -> String {
        if self.claude_cli() {
            if crate::compact_open::uses_file(self.preview.text()) {
                "The summary is too long to pass directly: the session will read it from a file.".into()
            } else {
                self.agent_note()
            }
        } else if self.destination == CLAUDE_DESTINATION {
            "Paste the copied summary into Claude Desktop. The original is kept.".into()
        } else {
            let speed = self.native_targets.current().filter(|_| self.destination == NATIVE_DESTINATION);
            let speed = speed.and_then(|model| model.note.as_deref());
            let speed = speed.map_or_else(String::new, |note| format!("{}. ", note.trim_end_matches('.')));
            format!("{speed}Opens a new tab and keeps the original.")
        }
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
                d.button(p, row, "", false, OPTION + i as u32);
                let color = if self.agent_focus == i { d.mark_chosen(p, row, OPTION + i as u32) } else { d.pal.text };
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
                    let (model, note) = self.native_label(i).unwrap_or_default();
                    let noted = note.map(|note| format!("{model} · {note}"));
                    // What the list says of its speed, where the row has the room.
                    let noted = noted.filter(|label| p.measure(Face::Semibold, 13.0, label) <= row.w - 20.0);
                    (noted.unwrap_or(model).into(), self.native_target_focus == i)
                }
                Some(Choice::Agent) => unreachable!(),
                None => (self.history[i].file_name().and_then(|n| n.to_str()).unwrap_or("Handover").into(), false),
            };
            d.choice(p, row, &label, selected, OPTION + i as u32);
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
        let caret = !self.unfocused && self.review_focus.is_none();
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
