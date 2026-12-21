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
    /// The review footer's left group: Copy and Save as…, and "Open in… ▾" for Claude Desktop,
    /// Codex CLI, ChatGPT app, and native agent where available (its menu is `elsewhere_actions`).
    pub(super) fn left_actions(&self) -> Vec<(&'static str, bool, u32)> {
        let mut items = vec![("Copy", false, COPY), ("Save as…", false, SAVE)];
        if self.desktop || self.offers.codex || self.offers.chatgpt || self.native {
            items.push((OPEN_IN_LABEL, false, OPEN_IN));
        }
        items
    }

    /// What "Open in… ▾" offers: only the installed / configured ones.
    pub(super) fn elsewhere_actions(&self) -> Vec<(&'static str, u32)> {
        let mut items = Vec::new();
        if self.desktop {
            items.push(("In Claude Desktop", DESKTOP));
        }
        if self.offers.codex {
            items.push(("In Codex CLI", CODEX));
        }
        if self.offers.chatgpt {
            items.push(("In ChatGPT app", CHATGPT));
        }
        if self.native {
            let label = if self.native_targets.len() > 1 { "In native agent…" } else { "In native agent" };
            items.push((label, NATIVE));
        }
        items
    }

    pub fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        // The review is wider when the window has room, so its footer actions fit in a row.
        // "Open in… ▾" needs a wider card to stay unfolded.
        let review_w =
            if self.desktop || self.offers.codex || self.offers.chatgpt || self.native { 880.0_f32 } else { 760.0 };
        let (width, height) = if self.phase == Phase::Preview { (review_w, 480.0_f32) } else { (660.0, 410.0) };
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
        p.text(Face::Ui, FONT, body.x, body.y + 8.0, &self.name, d.pal.muted, body.w);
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
        let account = self.accounts.get(self.account).map_or("No account", |a| a.1.as_str());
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
            d.footer(p, footer, &[("Compact here", true, OK), ("Cancel", false, CANCEL)]);
            return;
        }
        let busy = self.job.is_some();
        let ready = !busy && !self.models.is_empty();
        let model = self.models.get(self.model).map_or("No model selected".into(), |m| writer_label(m));
        let half = (body.w - 16.0) / 2.0;
        let y = body.y + 54.0;
        p.text(Face::Ui, FONT, body.x, y - 13.0, "Written by", d.pal.muted, half);
        p.text(Face::Ui, FONT, body.x + half + 16.0, y - 13.0, "Open as", d.pal.muted, half);
        if ready {
            d.button(p, Rect::new(body.x, y, half, 32.0), &format!("{model}   ▾"), false, MODEL);
            d.button(p, Rect::new(body.x + half + 16.0, y, half, 32.0), &format!("{account}   ▾"), false, ACCOUNT);
        } else {
            p.text(Face::Ui, FONT, body.x, y + 16.0, &model, d.pal.muted, half);
            p.text(Face::Ui, FONT, body.x + half + 16.0, y + 16.0, account, d.pal.muted, half);
        }
        p.text(Face::Semibold, 13.0, body.x, body.y + 115.0, &self.focus_label(), d.pal.text, body.w);
        let blocked = self.make_blocked();
        if ready {
            self.draw_editor(d, p, Rect::new(body.x, body.y + 131.0, body.w, (body.h - 183.0).max(36.0)), false);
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
            p.text(Face::Ui, FONT, body.x, body.y + 34.0, title, d.pal.text, body.w);
            self.draw_options(d, p, body, body.y + 50.0);
            d.footer(p, footer, &[("‹ Back", false, BACK)]);
            return;
        }
        let (chars, tokens) = compact::size(&self.preview.text);
        let account = self.accounts.get(self.account).map_or("no account", |a| a.1.as_str());
        p.text(
            Face::Ui,
            FONT,
            body.x,
            body.y + 33.0,
            &format!("{chars} characters  ·  about {tokens} tokens"),
            d.pal.text,
            body.w,
        );
        let half = (body.w - 12.0) / 2.0;
        let y = body.y + 47.0;
        d.button(p, Rect::new(body.x, y, half, 28.0), &format!("Open as: {account}   ▾"), false, ACCOUNT);
        d.button(
            p,
            Rect::new(body.x + half + 12.0, y, half, 28.0),
            &format!("Agent: {}   ▾", self.agent_label()),
            false,
            AGENT,
        );
        let field = Rect::new(body.x + 115.0, y + 34.0, (body.w - 115.0).max(1.0), 28.0);
        p.text(Face::Ui, FONT, body.x, field.y + 14.0, "New session name", d.pal.text, 111.0);
        p.frame(field, 5.0, d.pal.field, if self.name_focused { d.pal.accent } else { d.pal.line });
        let inner = field.inset(7.0);
        self.name_hit = crate::fieldmouse::hit(p, inner, FONT);
        let colors =
            FieldColors { text: d.pal.text, placeholder: d.pal.muted, selection: d.pal.selection, caret: d.pal.text };
        self.new_name.draw(p, inner, Face::Ui, FONT, &colors, "Enter a name", self.name_focused, true);
        d.hits.push((field, Target::Dialog(NAME_FIELD)));
        let note = p.paragraph_wrapped(
            Face::Ui,
            12.0,
            body.x,
            body.y + 115.0,
            body.w,
            &self.agent_note(),
            d.pal.muted,
            Wrap::Words,
        );
        let mut editor_y = 119.0 + note;
        if crate::compact_open::uses_file(&self.preview.text) {
            let h = p.paragraph_wrapped(
                Face::Ui,
                12.0,
                body.x,
                body.y + editor_y,
                body.w,
                "Too long to pass directly: the new session will read it from the file",
                d.pal.muted,
                Wrap::Words,
            );
            editor_y += h + 4.0;
        }
        self.draw_editor(d, p, Rect::new(body.x, body.y + editor_y, body.w, (body.h - 60.0 - editor_y).max(0.0)), true);
        let row = Rect::new(body.x, footer.y - 50.0, body.w, 20.0);
        let json_w = if self.json_offered { self.draw_json_box(d, p, row) } else { 0.0 };
        // An imported session's original is a copied file: it is never deleted.
        if self.import.is_none() {
            self.draw_delete_box(d, p, Rect::new(row.x, row.y, (row.w - json_w).max(0.0), row.h));
        }
        // Copy and Save as… keep the text without acting on it, and Open in… hands it to another
        // tool: their own group on the left, folded into “More ▾” when the card is too narrow.
        self.more_at = d.footer_split(
            p,
            footer,
            &[
                (if self.in_place { "Continue here" } else { "Open in CLI" }, true, OK),
                ("In OpenCode", false, OPENCODE),
                ("Cancel", false, CANCEL),
                ("Back", false, BACK),
            ],
            &self.left_actions(),
            MORE,
        );
        self.open_in_at = d.hits.iter().rev().find(|(_, t)| *t == Target::Dialog(OPEN_IN)).map(|(r, _)| *r);
    }

    /// "Open in JSON mode" (Alt+J) at the right of the delete box's row, as on New session; quiet
    /// and out of the hits while the handover continues in place. The width it took, with a gap.
    fn draw_json_box(&self, d: &mut Draw<'_>, p: &mut Painter, row: Rect) -> f32 {
        use mdshared_ui::check::{TICK, Tick, draw_tick};
        let enabled = self.json_enabled();
        let label = "Open in JSON mode  ·  Alt+J";
        let note = if enabled { "for this opening only" } else { "new tab only" };
        let (label_w, note_w) = (p.measure(Face::Ui, FONT, label), p.measure(Face::Ui, 12.0, note));
        let w = TICK + 8.0 + label_w + 10.0 + note_w;
        let x = (row.right() - w).max(row.x);
        let tick = if enabled { Tick::new(self.json) } else { Tick::disabled(self.json) };
        draw_tick(p, &d.pal, Rect::new(x, row.cy() - TICK / 2.0, TICK, TICK), tick);
        let text_x = x + TICK + 8.0;
        p.text(Face::Ui, FONT, text_x, row.cy(), label, if enabled { d.pal.text } else { d.pal.muted }, label_w);
        p.text(Face::Ui, 12.0, text_x + label_w + 10.0, row.cy(), note, d.pal.muted, note_w);
        if enabled {
            d.hits.push((Rect::new(x, row.y, TICK + 8.0 + label_w, row.h), Target::Dialog(super::JSON_BOX)));
        }
        w + 24.0
    }

    /// For native sources: "Archive the original session afterwards" (reversible archive mark,
    /// unticked by default, applied only once delivery is verified).
    /// For Claude sources: "Delete the original session afterwards" (Claude CLI only; native agent
    /// handovers never delete the original).
    fn draw_delete_box(&self, d: &mut Draw<'_>, p: &mut Painter, row: Rect) {
        let label = if self.session.is_native() {
            let full = "Archive the original session afterwards (reversible; once delivered)  ·  Alt+D";
            let short = "Archive the original session afterwards  ·  Alt+D";
            if p.measure(Face::Ui, FONT, full) <= row.w - 24.0 { full.to_owned() } else { short.to_owned() }
        } else {
            let full = format!(
                "{} (Recycle Bin: Claude CLI only; native agent, Desktop, OpenCode, Codex, ChatGPT keep the original)  ·  Alt+D",
                crate::delete::CHECKBOX
            );
            let short = format!("{} (Claude CLI only)  ·  Alt+D", crate::delete::CHECKBOX);
            if p.measure(Face::Ui, FONT, &full) <= row.w - 24.0 { full } else { short }
        };
        let box_ = Rect::new(row.x, row.cy() - 8.0, 16.0, 16.0);
        let hot = d.hover == Some(Target::Dialog(DELETE_ORIGINAL));
        p.frame(
            box_,
            3.0,
            if self.delete_original { d.pal.accent } else { d.pal.field },
            if hot { d.pal.accent } else { d.pal.line },
        );
        if self.delete_original {
            p.text_center(Face::Semibold, 11.0, box_, "✓", d.pal.on_accent);
        }
        let w = p.measure(Face::Ui, FONT, &label).min(row.w - 24.0);
        p.text(Face::Ui, FONT, box_.right() + 8.0, row.cy(), &label, d.pal.text, row.w - 24.0);
        d.hits.push((Rect::new(row.x, row.y, 24.0 + w, row.h), Target::Dialog(DELETE_ORIGINAL)));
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
                Some(Choice::Model) => (writer_label(&self.models[i]), self.model == i),
                Some(Choice::Account) => (self.accounts[i].1.as_str().into(), self.account == i),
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

    fn draw_editor(&mut self, d: &mut Draw<'_>, p: &mut Painter, r: Rect, preview: bool) {
        p.frame(r, 5.0, d.pal.field, d.pal.line);
        let inner = r.inset(9.0);
        let cell = p.measure(Face::Mono, FONT, "M").max(1.0);
        self.edit_area = inner;
        self.cell_width = cell;
        // A review that opened by itself shows no caret until the editor is clicked.
        let caret = !self.unfocused;
        let editor = self.editor();
        editor.visible = ((inner.h / LINE).floor() as usize).max(1);
        editor.wrap(((inner.w / cell) as usize).max(1));
        let clip = p.clip(inner);
        let selection = editor.selection();
        let caret_row = editor.row_at(editor.caret);
        if editor.text.is_empty() && !preview {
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
            let colour = if preview && text.starts_with("## ") { d.pal.accent } else { d.pal.text };
            // The spaces a row breaks after hang past the edge: drawn, they would make a full row
            // too wide and cut its last word with an ellipsis. The clip is the edge.
            p.text(Face::Mono, FONT, inner.x, y + LINE / 2.0, text.trim_end(), colour, inner.w + cell);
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
