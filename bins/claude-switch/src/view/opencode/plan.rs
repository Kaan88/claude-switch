//! Shared document in a native tab. Every action refers to the revision on screen.
//! A concurrent edit leaves the old draft in its own editor until the user compares it.
use super::*;
use crate::opencode_chat::types::RunState;
use mdshared_ui::textarea::{Area, AreaColors, TextArea};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Fold,
    Save,
    Latest,
    Restore,
    Discard,
    Reject,
    Send,
    Back,
    Accept,
    Start(NativeMode),
}

#[derive(Default)]
pub(super) struct Card {
    revision: Option<u64>,
    original: String,
    submitted: Option<String>,
    all_tools: bool,
    button_focus: Option<Act>,
    doc: TextArea,
    draft: Option<TextArea>,
    reason: TextArea,
    rejecting: bool,
    accepting: bool,
    folded: bool,
    pub(super) focused: bool,
    pub(super) caret: Option<Rect>,
    frame: Rect,
    area: Option<Area>,
    hits: Vec<(Rect, Act, u64)>,
    held: Option<(Act, u64)>,
}

fn editor(text: &str) -> TextArea {
    let mut e = TextArea::new().labels(EditLabels::ENGLISH).undo_labels("Undo", "Redo");
    e.set_text(text);
    e
}

impl Card {
    pub(super) fn feedback_open(&self) -> bool {
        self.rejecting
    }
    pub(super) fn clear_preedits(&mut self) -> bool {
        self.reason.set_preedit(None) | self.doc.set_preedit(None)
    }
    pub(super) fn field(&self) -> &TextArea {
        if self.rejecting { &self.reason } else { &self.doc }
    }
    pub(super) fn field_mut(&mut self) -> &mut TextArea {
        if self.rejecting { &mut self.reason } else { &mut self.doc }
    }
    pub(super) fn has_draft(&self) -> bool {
        self.dirty() || self.draft.is_some() || !self.reason.is_empty() || self.reason.preedit().is_some()
    }
    pub(super) fn sync_rules(&mut self, all_tools: bool) {
        if self.all_tools != all_tools {
            self.all_tools = all_tools;
            self.accepting = false;
            self.held = None;
            self.button_focus = None;
        }
    }
    fn dirty(&self) -> bool {
        self.doc.text() != self.original || self.doc.preedit().is_some()
    }
    fn load(&mut self, revision: u64, text: &str) {
        self.revision = Some(revision);
        self.original = text.into();
        let caret = self.doc.caret().0;
        self.doc = editor(text).read_only(self.draft.is_some());
        if self.focused {
            self.doc.set_caret(caret.min(text.len()));
        }
        self.accepting = false;
        self.button_focus = None;
        self.held = None;
    }
    fn mask(field: &mut TextArea, port: &dyn Port) {
        if !field.is_empty() {
            let text = port.mask_plan_text(field.text());
            if text != field.text() {
                // Wipe undo too, so the old secret cannot be restored.
                *field = editor(&text).read_only(field.is_read_only());
            }
        }
    }
    pub(super) fn sync(&mut self, status: &Status, port: &dyn Port) {
        let Some(plan) = &status.native_plan else {
            self.hide();
            return;
        };
        Self::mask(&mut self.doc, port);
        Self::mask(&mut self.reason, port);
        if let Some(draft) = &mut self.draft {
            Self::mask(draft, port);
        }
        self.original = port.mask_plan_text(&self.original);
        if let Some(text) = &mut self.submitted {
            *text = port.mask_plan_text(text);
        }
        if self.revision != Some(plan.revision) || (!self.dirty() && self.original != plan.text) {
            self.held = None;
            self.accepting = false;
            self.button_focus = None;
            // Feedback belongs to the revision the user saw. Show the change
            // before letting them reopen their notes and submit them again.
            if self.rejecting {
                self.reason.cancel();
                self.rejecting = false;
            }
            // Acknowledge the submitted snapshot, not the potentially newer text
            // in the editor. Keeping the TextArea also keeps undo, caret and scroll.
            let submitted = self.submitted.take();
            if (self.revision.is_some() && self.doc.text() == plan.text)
                || (submitted.as_ref() == Some(&plan.text)
                    && self.revision.and_then(|r| r.checked_add(1)) == Some(plan.revision))
            {
                self.revision = Some(plan.revision);
                self.original.clone_from(&plan.text);
            } else if !self.dirty() {
                self.load(plan.revision, &plan.text);
            }
        }
    }
    pub(super) fn cancel(&mut self) -> bool {
        self.held.take().is_some() | self.field_mut().cancel()
    }
    fn hide(&mut self) {
        self.cancel();
        self.focused = false;
        self.button_focus = None;
        self.frame = Rect::default();
        self.area = None;
        self.caret = None;
        self.hits.clear();
    }
    fn actions(&self, status: &Status) -> Vec<(Act, &'static str)> {
        let Some(plan) = &status.native_plan else { return vec![] };
        if self.folded || self.field().preedit().is_some() {
            return vec![];
        }
        if self.revision != Some(plan.revision) {
            return vec![(Act::Latest, "View latest and keep draft")];
        }
        let idle = status.run == RunState::Idle
            && status.asks.is_empty()
            && !status.native_switch_waiting
            && !status.native_writing
            && !status.session_sync_pending
            && !status.wrong_location
            && matches!(status.link, LinkState::Ready { .. });
        if self.rejecting {
            let mut actions = vec![(Act::Back, "Back")];
            if idle && !self.reason.text().trim().is_empty() {
                actions.push((Act::Send, "Send feedback"));
            }
            return actions;
        }
        if self.dirty() || !plan.saved {
            return vec![(Act::Save, "Save plan")];
        }
        if self.draft.is_some() {
            return vec![(Act::Restore, "Restore my draft"), (Act::Discard, "Discard draft")];
        }
        if plan.text.trim().is_empty() || !idle {
            return vec![];
        }
        if self.accepting {
            vec![
                (Act::Back, "Back"),
                (Act::Start(NativeMode::Ask), if self.all_tools { "Start · Ask · all allowed" } else { "Start · Ask" }),
                (
                    Act::Start(NativeMode::Edits),
                    if self.all_tools { "Start · Edits · all allowed" } else { "Start · Edits" },
                ),
            ]
        } else {
            vec![(Act::Reject, "Request changes"), (Act::Accept, "Accept plan")]
        }
    }
    fn title(&self, status: &Status) -> String {
        let Some(plan) = &status.native_plan else { return String::new() };
        if self.revision != Some(plan.revision) {
            "Plan changed · Your draft is here".into()
        } else if self.draft.is_some() {
            "Latest plan · Read only".into()
        } else if self.rejecting {
            "Tell the agent what to change".into()
        } else if self.dirty() {
            "Plan · Unsaved edits".into()
        } else if !plan.saved {
            "Plan · Not saved".into()
        } else if self.accepting {
            "Accept plan · Choose how to start".into()
        } else {
            format!("Plan · Revision {}", plan.revision)
        }
    }
    fn hit(&self, pos: (f32, f32)) -> Option<(Act, u64)> {
        self.hits.iter().find_map(|(r, a, v)| r.contains(pos.0, pos.1).then_some((*a, *v)))
    }
    pub(super) fn contains(&self, pos: (f32, f32)) -> bool {
        self.frame.h > 0. && self.frame.contains(pos.0, pos.1)
    }
    pub(super) fn cursor(&self, pos: (f32, f32)) -> Option<Cursor> {
        if self.hit(pos).is_some() {
            Some(Cursor::Hand)
        } else if self.area.is_some_and(|area| area.rect.contains(pos.0, pos.1)) {
            Some(Cursor::Text)
        } else {
            None
        }
    }
    pub(super) fn press(&mut self, pos: (f32, f32), button: Button, mods: Mods, now: Instant) -> bool {
        self.button_focus = None;
        let menu = self.field().menu_open();
        if !menu && !self.contains(pos) {
            self.cancel();
            self.focused = false;
            return false;
        }
        self.held = None;
        if !menu && let Some(hit) = self.hit(pos) {
            if button == Button::Left {
                self.held = Some(hit);
            }
            return true;
        }
        if let Some(area) = self.area {
            self.focused = menu || area.rect.contains(pos.0, pos.1);
            let field = self.field_mut();
            with_gfx(|gfx| match button {
                Button::Left => {
                    field.press(gfx, area, pos, mods, now);
                }
                Button::Right => {
                    field.secondary_press(gfx, area, pos);
                }
                _ => {
                    field.close_menu();
                }
            });
        }
        true
    }
    pub(super) fn release(
        &mut self,
        pos: (f32, f32),
        now: Instant,
        status: &Status,
        port: &dyn Port,
    ) -> Option<PaneEvent> {
        if let Some(area) = self.area
            && self.field().is_dragging()
        {
            with_gfx(|gfx| self.field_mut().release(gfx, area, pos, now));
            return Some(PaneEvent::Redraw);
        }
        let (act, revision) = self.held.take()?;
        let plan = status.native_plan.as_ref()?;
        if self.hit(pos) != Some((act, revision))
            || revision != plan.revision
            || (act != Act::Fold && !self.actions(status).iter().any(|(a, _)| *a == act))
        {
            return Some(PaneEvent::Redraw);
        }
        self.activate(act, status, port)
    }
    fn activate(&mut self, act: Act, status: &Status, port: &dyn Port) -> Option<PaneEvent> {
        let plan = status.native_plan.as_ref()?;
        let revision = plan.revision;
        self.button_focus = None;
        match act {
            Act::Fold => {
                self.folded = !self.folded;
                self.focused = false;
            }
            Act::Save => {
                // A refusal leaves the draft editable. Only a matching status update
                // confirms a successful save and advances the local revision.
                self.focused = true;
                let text = self.doc.text().to_owned();
                if port.send(Command::SavePlan { revision, text: text.clone() }) && text != self.original {
                    self.submitted = Some(text);
                    let _ = self.doc.end_undo_step();
                }
            }
            Act::Latest => {
                self.draft = Some(std::mem::take(&mut self.doc));
                self.load(plan.revision, &plan.text);
            }
            Act::Restore => {
                if let Some(draft) = self.draft.take() {
                    self.doc = draft;
                }
            }
            Act::Discard => {
                self.draft = None;
                self.doc.set_read_only(false);
            }
            Act::Back => {
                self.accepting = false;
                self.rejecting = false;
                self.focused = false;
            }
            Act::Reject => {
                if self.reason.is_empty() {
                    self.reason = editor("");
                }
                self.rejecting = true;
                self.focused = true;
            }
            Act::Send => {
                if port.send(Command::RejectPlan { revision, reason: self.reason.text().to_owned() }) {
                    self.reason = editor("");
                    self.rejecting = false;
                    self.focused = false;
                }
            }
            Act::Accept => {
                self.accepting = true;
                self.focused = true;
                self.button_focus = Some(Act::Back);
            }
            Act::Start(mode) => {
                // Back keeps feedback available until the user chooses execution.
                self.reason = editor("");
                self.accepting = false;
                self.focused = false;
                return Some(PaneEvent::AcceptPlan { revision, mode });
            }
        }
        Some(PaneEvent::Redraw)
    }
    pub(super) fn enter_editor(&mut self) -> bool {
        if self.frame.h <= 0. {
            return false;
        }
        self.folded = false;
        self.focused = true;
        self.accepting = false;
        self.button_focus = None;
        true
    }
    pub(super) fn editing(&self) -> bool {
        self.focused && self.button_focus.is_none()
    }
    pub(super) fn focused_key(&mut self, key: &KeyPress, status: &Status, port: &dyn Port) -> Option<PaneEvent> {
        let name = key.name.as_ref();
        let mods = key.mods;
        if self.field().preedit().is_none() {
            let actions = self.actions(status);
            let index = actions.iter().position(|(act, _)| Some(*act) == self.button_focus);
            if name == Some(&KeyName::Tab) && !mods.ctrl && !mods.alt {
                let next = match (index, mods.shift) {
                    (Some(i), true) => i.checked_sub(1),
                    (Some(i), false) => Some(i + 1),
                    (None, true) => actions.len().checked_sub(1),
                    (None, false) => Some(0),
                };
                self.button_focus = next.and_then(|i| actions.get(i)).map(|a| a.0);
                return Some(PaneEvent::Redraw);
            }
            if matches!(name, Some(KeyName::Char('s' | 'S'))) && mods.ctrl && !mods.alt && !mods.shift {
                if !key.repeat && actions.iter().any(|a| a.0 == Act::Save) {
                    return self.activate(Act::Save, status, port);
                }
                return Some(PaneEvent::Redraw);
            }
            if self.button_focus.is_some() && name != Some(&KeyName::Escape) {
                if !key.repeat
                    && mods.none()
                    && matches!(name, Some(KeyName::Enter | KeyName::Space))
                    && let Some(i) = index
                {
                    return self.activate(actions[i].0, status, port);
                }
                return Some(PaneEvent::Redraw);
            }
        }
        self.key(name, mods, key.text.as_deref(), key.repeat);
        Some(PaneEvent::Redraw)
    }
    pub(super) fn key(&mut self, name: Option<&KeyName>, mods: Mods, text: Option<&str>, repeat: bool) {
        let Some(area) = self.area else { return };
        match name {
            Some(KeyName::Escape) if !self.field().menu_open() => {
                self.focused = false;
                self.button_focus = None;
                self.accepting = false;
                self.rejecting = false;
            }
            Some(name) => {
                with_gfx(|gfx| self.field_mut().key_with_repeat(gfx, area, name, mods, text, repeat));
            }
            None => {
                if let Some(text) = text {
                    self.field_mut().text_input(text);
                }
            }
        }
    }
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        self.area.is_some_and(|a| {
            self.field().deadline().is_some() && with_gfx(|g| self.field_mut().tick(g, a, now)).redraw()
        })
    }
    pub(super) fn pointer(&mut self, pos: (f32, f32), now: Instant) -> bool {
        self.area.is_some_and(|a| {
            if self.field().is_dragging() || self.field().menu_open() {
                with_gfx(|g| self.field_mut().pointer_move(g, a, pos, now));
                true
            } else {
                false
            }
        })
    }
    pub(super) fn wheel(&mut self, pos: (f32, f32), delta: (f32, f32)) -> bool {
        self.area.is_some_and(|a| {
            if self.field().menu_open() || self.contains(pos) {
                with_gfx(|g| self.field_mut().wheel(g, a, pos, delta));
                true
            } else {
                false
            }
        })
    }
}

impl OpenCodePane {
    /// Reserve the top of the conversation column, keeping the composer and permissions below it.
    pub(super) fn draw_plan(&mut self, p: &mut Painter, pal: &Palette, main: Rect, focused: bool) -> Rect {
        let popup = self.popup_open();
        let b = &mut self.plan;
        let Some(doc) = self
            .status
            .native_plan
            .as_ref()
            .filter(|_| self.native && self.model.agent.is_none() && main.w >= 270. && main.h >= 300.)
        else {
            b.hide();
            return main;
        };
        b.sync_rules(self.composer.native_prefs.all_tools);
        if b.focused {
            Card::mask(b.field_mut(), self.port.as_ref());
        }
        let (x, w) = Composer::column_box(main, self.ui.column_for(main.x, main.w));
        let actions = b.actions(&self.status);
        if !actions.iter().any(|a| Some(a.0) == b.button_focus) {
            b.button_focus = None;
        }
        let stacked = actions.len() > 1 && w < if b.accepting && b.all_tools { 525. } else { 305. };
        let footer = if actions.is_empty() {
            0.
        } else if stacked {
            32. * actions.len() as f32 + 5.
        } else {
            37.
        };
        let h = if b.folded { 34. } else { (main.h * 0.36).clamp(132_f32.max(footer + 74.), 340.) };
        let frame = Rect::new(x, main.y + 4., w, h);
        b.frame = frame;
        b.hits.clear();
        p.frame(frame, 7., pal.pane, look::edge(pal));
        let fold = Rect::new(x, frame.y, w, 32.);
        let help =
            if w >= 570. { if b.focused { "Tab · Actions    Esc · Chat" } else { "F7 · Edit plan" } } else { "" };
        let reserve = if help.is_empty() { 0. } else { 170. };
        p.text(Face::Semibold, 14., x + 12., fold.cy(), &b.title(&self.status), pal.text, w - 86. - reserve);
        if !help.is_empty() {
            p.text(Face::Ui, 12., frame.right() - 70. - reserve, fold.cy(), help, pal.text, reserve);
        }
        p.text(Face::Ui, 13., frame.right() - 58., fold.cy(), if b.folded { "Show" } else { "Hide" }, pal.accent, 52.);
        b.hits.push((fold, Act::Fold, doc.revision));
        b.area = None;
        b.caret = None;
        if !b.folded {
            let rect = Rect::new(x + 12., frame.y + 33., w - 24., h - 40. - footer);
            let area = Area::new(rect, Face::Ui, 14., p.scale);
            b.area = Some(area);
            let focused = focused && b.editing() && !popup && !self.asks.has_focus() && self.outgoing_focus.is_none();
            let hint =
                if b.rejecting { "Describe the changes you want" } else { "Write a plan here or ask the agent below" };
            let field = b.field_mut();
            field.set_placeholder(hint);
            let caret = field.blink_caret(&mut self.anim, "native-plan", self.blink, focused);
            let at = field.draw_highlighted(
                p,
                area,
                &AreaColors::from_palette(pal),
                mdshared_ui::tokens::highlight_pair(pal, self.high_contrast),
                focused,
                caret,
            );
            field.draw_bars(p, pal, area, rect.contains(self.mouse.0, self.mouse.1));
            b.caret = at;
            if !actions.is_empty() {
                let width = if stacked { w - 16. } else { ((w - 16.) / actions.len() as f32).min(215.) };
                let start = frame.right() - 8. - width * actions.len() as f32;
                for (i, (act, label)) in actions.into_iter().enumerate() {
                    let r = if stacked {
                        Rect::new(x + 10., frame.bottom() - footer + 2. + i as f32 * 32., width - 4., 28.)
                    } else {
                        Rect::new(start + i as f32 * width + 2., frame.bottom() - 35., width - 4., 28.)
                    };
                    let held = b.held == Some((act, doc.revision));
                    let selected = b.focused && b.button_focus == Some(act);
                    p.frame(
                        r,
                        5.,
                        if held || selected { pal.hover } else { pal.bar },
                        if selected { pal.accent } else { look::edge(pal) },
                    );
                    p.text_center(Face::Semibold, 12., r, label, pal.accent);
                    b.hits.push((r, act, doc.revision));
                }
            }
        }
        Rect::new(main.x, main.y + h + 8., main.w, main.h - h - 8.)
    }
}

#[cfg(test)]
impl Card {
    pub(super) fn button(&self, label: &str, status: &Status) -> Option<Rect> {
        let actions = self.actions(status);
        self.hits.iter().find_map(|(r, act, _)| actions.contains(&(*act, label)).then_some(*r))
    }
    pub(super) fn editor_rect(&self) -> Rect {
        self.area.unwrap().rect
    }
}
