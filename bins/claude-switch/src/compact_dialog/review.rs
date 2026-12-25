//! Destination and keyboard state of the handover review.

use super::*;
use mdshared_ui::host::{Cx, Event};

impl Compact {
    pub(super) fn can_delete(&self) -> bool {
        self.import.is_none() && !self.session.is_native()
    }

    pub(super) fn claude_cli(&self) -> bool {
        self.destination == CLAUDE_DESTINATION && !self.use_desktop
    }

    pub(super) fn destination_available(&self, id: u32) -> bool {
        match id {
            CLAUDE_DESTINATION => true,
            NATIVE_DESTINATION => self.native,
            CODEX_DESTINATION => self.offers.codex,
            _ => false,
        }
    }

    pub(super) fn select_destination(&mut self, id: u32) {
        if self.destination_available(id) {
            self.destination = id;
            self.focus_review(CLAUDE_DESTINATION);
        }
    }

    pub(super) fn focus_review(&mut self, id: u32) {
        self.review_focus = Some(id);
        self.name_focused = id == NAME_FIELD;
        self.unfocused = false;
    }

    pub(super) fn summary_focused(&self) -> bool {
        self.name_editable() && !self.unfocused && !self.name_focused && self.review_focus.is_none_or(|id| id == EDITOR)
    }

    pub(super) fn review_target(&self) -> u32 {
        match self.destination {
            NATIVE_DESTINATION if self.native => NATIVE,
            CODEX_DESTINATION if self.offers.codex => CODEX,
            _ if self.use_desktop && self.desktop => DESKTOP,
            _ => OK,
        }
    }

    pub(super) fn review_key(&mut self, key: &KeyName, mods: Mods, text: Option<&str>) -> Option<u32> {
        if mods.alt && !mods.ctrl {
            return match key {
                KeyName::Char('a' | 'A') if self.claude_cli() => Some(AGENT),
                KeyName::Char('d' | 'D') if self.claude_cli() && self.can_delete() => Some(DELETE_ORIGINAL),
                KeyName::Char('j' | 'J') if self.json_enabled() => Some(JSON_BOX),
                _ => None,
            };
        }
        if *key == KeyName::Tab && !mods.ctrl {
            // The first Tab after a review appeared focuses the name, even if direct text input
            // is enabled (a review requested by the user, not the auto-opened one).
            let stops = if self.review_stops.is_empty() { &[NAME_FIELD, EDITOR][..] } else { &self.review_stops };
            let step = if mods.shift { stops.len() - 1 } else { 1 };
            let i = self.review_focus.and_then(|id| stops.iter().position(|&stop| stop == id));
            let id = i.map_or_else(
                || if mods.shift { stops[stops.len() - 1] } else { stops[0] },
                |i| stops[(i + step) % stops.len()],
            );
            self.focus_review(id);
            if id == NAME_FIELD {
                self.new_name.select_all();
            }
            return None;
        }
        let focus = self.review_focus;
        if focus == Some(CLAUDE_DESTINATION)
            && matches!(key, KeyName::Left | KeyName::Up | KeyName::Right | KeyName::Down)
        {
            let ids = [CLAUDE_DESTINATION, NATIVE_DESTINATION, CODEX_DESTINATION];
            let i = ids.iter().position(|&id| id == self.destination).unwrap_or(0);
            let step = if matches!(key, KeyName::Left | KeyName::Up) { 2 } else { 1 };
            if let Some(id) =
                (1..=ids.len()).map(|n| ids[(i + n * step) % ids.len()]).find(|&id| self.destination_available(id))
            {
                self.select_destination(id);
            }
            return None;
        }
        if self.name_focused {
            if *key == KeyName::Enter {
                self.focus_review(EDITOR);
            } else {
                self.new_name.handle_key(key, mods, text, true);
            }
        } else if matches!(key, KeyName::Enter | KeyName::Space) {
            if let Some(id) = focus.filter(|id| !matches!(*id, EDITOR | CLAUDE_DESTINATION)) {
                return Some(id);
            }
            if focus.is_none() && self.unfocused && *key == KeyName::Enter {
                return Some(OK);
            }
        }
        None
    }

    pub(crate) fn summary_event(&mut self, cx: &mut Cx<'_, crate::state::Msg>, event: &Event) -> bool {
        if mdshared_ui::press::is_lost(event) {
            if self.preview.cancel() {
                cx.request_redraw_all();
            }
            return false;
        }
        if !self.name_editable() || self.review_busy || self.settling(cx.now()) {
            return false;
        }
        let Some(area) = self.summary_area else { return false };
        let focused = self.summary_focused();
        let outcome = self.preview.on_event(cx, area, focused, event);
        if matches!(outcome, mdshared_ui::textarea::Outcome::Focus) {
            self.focus_review(EDITOR);
        }
        if outcome.redraw() {
            cx.request_redraw_all();
        }
        outcome.taken()
    }

    pub(crate) fn draw_summary_menu(
        &mut self,
        p: &mut mdshared_ui::gfx::Painter,
        pal: &mdshared_ui::theme::Palette,
        window: Rect,
    ) -> Option<Rect> {
        self.preview.draw_menu(p, pal, window);
        self.preview.edit_menu_bounds()
    }

    pub(crate) fn summary_timer(&mut self, cx: &mut Cx<'_, crate::state::Msg>, name: &str) {
        if let Some(area) = self.summary_area.filter(|_| self.name_editable()) {
            self.preview.on_timer(cx, area, name);
        }
    }

    pub(super) fn execute_review(&mut self, st: &mut AppState, now: Instant, target: u32) -> bool {
        let result = match target {
            OK => self.open(st, now).map(|()| (true, true)),
            NATIVE => {
                let model = self.native_targets.get(self.native_target).cloned();
                self.open_in_native(st, model).map(|()| (true, true))
            }
            DESKTOP => self.open_in_desktop(st, now).map(|ready| (ready, ready)),
            CODEX | CHATGPT => self.open_elsewhere(st, now, target == CHATGPT).map(|ready| (true, ready)),
            _ => return true,
        };
        self.prepared = None;
        match result {
            Ok((true, ready)) => {
                self.acted = true;
                if ready {
                    self.opened(st);
                }
                false
            }
            Ok((false, _)) => true,
            Err(e) => {
                self.error(e);
                true
            }
        }
    }

    /// Persist the exact text being opened before invoking the existing launch paths. The
    /// window neither waits on the write nor accepts another action against this snapshot.
    pub(super) fn queue_review(&mut self, st: &AppState, target: u32) -> bool {
        let Source::Real(roots) = &st.source else { return false };
        if crate::save_queue::inline() {
            return false;
        }
        if let Err(e) = compact_open::validate_prompt(self.preview.text()) {
            self.error(e);
            return true;
        }
        let (roots, id, text, previous) = (
            roots.clone(),
            self.session.id.clone(),
            self.preview.text().to_owned(),
            self.arrived.clone().or_else(|| self.saved.clone()),
        );
        let ticket = crate::save_queue::submit(st.wake_fn(), move || {
            compact_open::keep_unopened(&roots, &id, &text, previous.as_deref())
        });
        self.review_write = Some((target, ticket));
        self.review_busy = true;
        self.message = Some(("Saving handover…".into(), false));
        true
    }

    /// The quit path may wait. Preserve the edited review without ever dispatching it on exit.
    pub(crate) fn keep_review_at_exit(&mut self, roots: &claude_switch_core::Roots) -> Result<(), String> {
        if !self.parkable() {
            return Ok(());
        }
        if let Some((_, ticket)) = self.review_write.take() {
            self.review_busy = false;
            if let Some(Ok(file)) = ticket.wait() {
                self.saved = Some(file.clone());
                self.arrived = Some(file);
                return Ok(());
            }
        }
        let file = self.take_review_text(roots)?;
        self.saved = Some(file.clone());
        self.arrived = Some(file);
        Ok(())
    }

    pub(super) fn take_review_text(&mut self, roots: &claude_switch_core::Roots) -> Result<PathBuf, String> {
        if let Some(file) = self.prepared.take() {
            return Ok(file);
        }
        compact_open::keep_unopened(
            roots,
            &self.session.id,
            self.preview.text(),
            self.arrived.as_deref().or(self.saved.as_deref()),
        )
    }
}

impl AppState {
    pub(crate) fn take_review_launch(&mut self, now: Instant) -> bool {
        use crate::save_queue::Poll;
        let Some(Dialog::Compact(dialog)) = &self.dialog else { return false };
        let Some((target, ticket)) = &dialog.review_write else { return false };
        let target = *target;
        let saved = match ticket.poll() {
            Poll::Pending => return false,
            Poll::Done(result) => result,
            Poll::Lost => Err("Could not save the handover: the writer stopped.".into()),
        };
        let Some(Dialog::Compact(mut dialog)) = self.dialog.take() else { unreachable!() };
        dialog.review_write = None;
        dialog.review_busy = false;
        match saved {
            Ok(saved) => {
                dialog.saved = Some(saved.clone());
                dialog.arrived = Some(saved.clone());
                dialog.prepared = Some(saved);
                dialog.message = None;
                if !dialog.execute_review(self, now, target) {
                    self.compact_closed(dialog, now);
                    return true;
                }
            }
            Err(e) => dialog.error(e),
        }
        self.dialog = Some(Dialog::Compact(dialog));
        true
    }
}
