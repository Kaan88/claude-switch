//! Only the front layer gets hover. Cursor choice is a total query of the current hit map,
//! independent of which controls handled the last motion event.
use super::*;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::tooltip::Over;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Palette,
    Accounts,
    Menu,
    Dialog,
    Picture,
    Usage,
    Base,
}

impl Layer {
    fn accepts(self, target: Target) -> bool {
        let usage = matches!(target, Target::UsagePopup | Target::UsageRefresh | Target::UsageOpenAs);
        match self {
            Self::Dialog => matches!(target, Target::Dialog(_)),
            Self::Usage => usage || matches!(target, Target::Account | Target::UsageLines),
            Self::Base => !usage && !matches!(target, Target::Dialog(_)),
            _ => false, // These layers own their own geometry, not app targets.
        }
    }
}

impl AppState {
    /// The wheel over an open list that covers the window: the palette, the accounts or a menu.
    /// The event's `dy` is positive upwards; the toolkit's lists take it positive towards their
    /// end. False when none is open.
    pub(super) fn list_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if let Some(p) = &mut self.palette {
            if !p.edit_menu_open() {
                p.wheel(-dy);
            }
        } else if self.accounts_dd.is_open() {
            self.accounts_dd.wheel(x, y, -dy);
        } else if let Some((_, menu)) = &mut self.menu {
            menu.scroll_by(-dy);
        } else {
            return false;
        }
        true
    }

    fn pointer_layer(&self) -> Layer {
        if self.palette.is_some() {
            Layer::Palette
        } else if self.accounts_dd.is_open() {
            Layer::Accounts
        } else if self.menu.is_some() {
            Layer::Menu
        } else if self.dialog.is_some() {
            Layer::Dialog
        } else if self.picture_overlay() {
            Layer::Picture
        } else if self.usage.popup.open {
            Layer::Usage
        } else {
            Layer::Base
        }
    }

    fn hover_target(&self, layer: Layer) -> Option<Target> {
        let (x, y) = self.mouse;
        self.target_in(layer, x, y)
    }

    fn target_in(&self, layer: Layer, x: f32, y: f32) -> Option<Target> {
        self.hits.iter().rev().find(|(r, t)| layer.accepts(*t) && r.contains(x, y)).map(|(_, t)| *t)
    }

    /// The target at `(x, y)` in the front layer only.
    pub(crate) fn front_target_at(&self, x: f32, y: f32) -> Option<Target> {
        self.target_in(self.pointer_layer(), x, y)
    }

    fn pointer_for(&self, layer: Layer) -> (f32, f32) {
        if self.pointer_layer() == layer { self.mouse } else { (-1.0, -1.0) }
    }

    pub(crate) fn background_pointer(&self) -> (f32, f32) {
        self.pointer_for(Layer::Base)
    }

    pub(crate) fn picture_pointer(&self) -> (f32, f32) {
        self.pointer_for(Layer::Picture)
    }

    /// Drop covered hover before any part of the frame paints. The fresh hit map is used after paint.
    pub(crate) fn mask_covered_hover(&mut self, now: std::time::Instant) {
        let layer = self.pointer_layer();
        self.hover = self.hover.filter(|&t| layer.accepts(t));
        // A tooltip stays only while the layer of its control is in front.
        let tip = self.tip.shown().or(self.tip.waiting());
        // Settings' Peek button is drawn by the dialog, as its rows are.
        let home = |t: Target| match t {
            Target::Dialog(_) | Target::SettingsPeek => Layer::Dialog,
            Target::MenuItem(_) => Layer::Menu,
            _ => Layer::Base,
        };
        let own = tip.is_some_and(|o| home(o.key) == layer);
        if !own && (layer != Layer::Base || tip.is_some()) {
            self.tip.hover(now, None);
        }
    }

    pub(super) fn moved(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32) -> bool {
        self.mouse = (x, y);
        if let Some(changed) = self.field_drag(x, y, cx.now()) {
            return changed | self.refresh_pointer(cx);
        }
        let moved = self.move_in_layer(cx, x, y);
        let list_bar = self.list_bar_hover(x, y, self.pointer_layer() == Layer::Base);
        let usage = self.usage_hover(cx.now(), self.hover_target(self.pointer_layer()));
        moved | list_bar | usage | self.refresh_pointer(cx)
    }

    fn move_in_layer(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32) -> bool {
        match self.pointer_layer() {
            Layer::Palette => {
                return crate::fieldmouse::with_gfx(|gfx| {
                    self.palette.as_mut().unwrap().pointer_motion((x, y), cx.now(), gfx)
                });
            }
            Layer::Accounts => return self.accounts_dd.pointer(x, y),
            Layer::Menu => return self.menu.as_mut().unwrap().1.pointer(x, y),
            Layer::Dialog => {
                return if let Some(Dialog::Settings(form)) = &mut self.dialog {
                    form.pointer_move(x, y)
                } else {
                    self.folder_scroll_drag(x, y)
                };
            }
            Layer::Usage => return false,
            Layer::Picture => return self.session_move(x, y).unwrap_or(false),
            Layer::Base => {}
        }
        if let Some(changed) = self.list_bar_drag(x, y) {
            return changed;
        }
        if let Some(changed) = self.chat_move(x, y) {
            return changed;
        }
        if self.tabs.drag.is_some() {
            return self.move_tab_drag(x, y);
        }
        if self.divider_dragging() {
            return self.drag_divider(x, y);
        }
        if self.opencode_chat_active() {
            return self.opencode_chat_move(cx, x, y);
        }
        let terminal_drag = self.tabs.shown().is_some_and(|tab| {
            let t = tab.focused_term();
            t.selecting || t.reported.is_some()
        });
        if !terminal_drag
            && y >= TITLE_H
            && let Some(changed) = self.session_move(x, y)
        {
            return changed;
        }
        if self.splitter.dragging() {
            return self.splitter.drag(self.main_area(cx.size()), Axis::Horizontal, x, y);
        }
        self.terminal_shown() && self.term_move(x, y, cx.mods())
    }

    pub(super) fn refresh_pointer(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let layer = self.pointer_layer();
        let hover = self.hover_target(layer);
        let mut changed = std::mem::replace(&mut self.hover, hover) != hover;
        let over = hover
            .and_then(|key| {
                let text = match layer {
                    Layer::Base => {
                        // The search box's tip describes the list's search, not In conversations.
                        let list_search = key != Target::Search || !self.conversation_search.on;
                        let bar = topbar::tip_of(key).filter(|_| list_search);
                        bar.map(Into::into)
                            .or_else(|| self.field_chip_tip(key))
                            .or_else(|| self.grouping_tip(key))
                            .or_else(|| self.session_tip(key))
                            .or_else(|| {
                                let Target::Tab(id) = key else { return None };
                                let tab = self.tabs.get(id)?;
                                if let Some(chat) = &tab.opencode_chat {
                                    if let Some(native) = &tab.native {
                                        let who = if native.model.is_empty() {
                                            "Native agent".into()
                                        } else {
                                            claude_switch_core::config::shown_model(&native.model)
                                        };
                                        let base = if chat.running() {
                                            format!("{who} is working · closing this tab ends its turn")
                                        } else if chat.background_running() {
                                            format!("Background work runs ({who}) · closing this tab ends it")
                                        } else if chat.unsent_count() > 0 {
                                            "Unsent message waiting · closing asks first".to_owned()
                                        } else {
                                            format!("{who} · native agent")
                                        };
                                        let status = chat.attention_status();
                                        let limit = status.and_then(|s| s.native_limit.as_ref()).map(|line| {
                                            match (&line.time, line.armed) {
                                                (Some(time), true) => format!("Usage limit · Will continue at {time}"),
                                                (Some(time), false) => format!("Usage limit · Available at {time}"),
                                                _ => "Usage limit".to_owned(),
                                            }
                                        });
                                        let goal = status
                                            .and_then(|s| s.native_goal.as_ref())
                                            .map(|line| format!("{} · {}", line.title, line.detail))
                                            .or_else(|| {
                                                self.native_goal(id).filter(|g| !g.is_empty()).map(|g| {
                                                    if self.native_goal_active(id) {
                                                        format!("Goal: {g}")
                                                    } else {
                                                        format!("Goal (paused): {g}")
                                                    }
                                                })
                                            });
                                        let handover = tab.auto.point.map(|p| {
                                            format!(
                                                "Hand over at {} (tab override)",
                                                crate::auto_handover::point_short_label(p)
                                            )
                                        });
                                        let parts: Vec<String> =
                                            [Some(base), limit, goal, handover].into_iter().flatten().collect();
                                        return Some(parts.join(" · "));
                                    }
                                    return None;
                                }
                                let working = tab.busy(self.tabs.active == Some(id)).map(|busy| match busy {
                                    crate::tabs::Busy::Turn => "Claude is working",
                                    crate::tabs::Busy::Background => "Background work runs",
                                });
                                let with_state = |tip: &str| match working {
                                    Some(state) => format!("{tip} · {state}"),
                                    None => tip.to_owned(),
                                };
                                if let Some(waiting) = tab.handover_waiting() {
                                    return Some(with_state(waiting));
                                }
                                if let Some((status, why)) = tab.auto.waiting_status(tab.resume_id.as_deref()) {
                                    return Some(with_state(&format!("{status} · {why}")));
                                }
                                if let Some(tip) = self.limit_tab_tip(tab) {
                                    return Some(with_state(&tip));
                                }
                                let limit = self.config.chat.goal_nudges;
                                let goal = tab.goal.as_ref().map(|goal| {
                                    crate::view::chat::goal::tab_tip(
                                        goal,
                                        limit,
                                        self.config.chat.goal_wait_minutes,
                                        crate::view::chat::goal::Watch::of(tab.pane.as_ref()),
                                    )
                                });
                                let status = tab.cli_rename_status.map(|status| {
                                    if tab.cli_rename.is_some() {
                                        format!("Claude Code name waiting · {status}")
                                    } else {
                                        status.to_owned()
                                    }
                                });
                                // The rename's word first: it is the one that asks for something.
                                let version = self.cc_tab_version_tip(tab);
                                let handover = tab.auto.point.map(|p| {
                                    format!(
                                        "Hand over at {} (tab override)",
                                        crate::auto_handover::point_short_label(p)
                                    )
                                });
                                let continue_in = tab.auto.continue_in.map(|_| {
                                    let effective = tab.effective_continue_in(self.config.compact.continue_in());
                                    format!("Continues in: {} (tab override)", effective.label())
                                });
                                let parts: Vec<String> =
                                    [status.or(goal), working.map(str::to_owned), handover, continue_in, version]
                                        .into_iter()
                                        .flatten()
                                        .collect();
                                (!parts.is_empty()).then(|| parts.join(" · "))
                            })?
                    }
                    Layer::Dialog => self.dialog_tip(key)?,
                    _ => return None,
                };
                Some(Over { key, text, anchor: self.rect_of(key)? })
            })
            .or_else(|| {
                let anchor = self.settings_peek_tip().filter(|_| layer == Layer::Dialog)?;
                Some(Over { key: Target::SettingsPeek, text: crate::dialogs::PEEK_TIP.into(), anchor })
            })
            .or_else(|| self.sent_link_over(layer))
            .or_else(|| self.menu_item_over(layer));
        changed |= self.tip.hover_at(cx.now(), over, self.mouse);
        cx.set_cursor(self.pointer_cursor(layer, hover, cx.size()));
        changed
    }

    /// The tooltip over a row of the open popup menu that has one (`menu_tips`). Disabled rows
    /// are found here too: the menu highlights only enabled ones, and a disabled row's tip says
    /// why it is off.
    fn menu_item_over(&self, layer: Layer) -> Option<Over<Target>> {
        if layer != Layer::Menu {
            return None;
        }
        let (kind, menu) = self.menu.as_ref()?;
        let (_, tips) = self.menu_tips.as_ref().filter(|(k, _)| k == kind)?;
        let (x, y) = self.mouse;
        if !menu.contains(x, y) {
            return None;
        }
        let index = (0..menu.items.len()).find(|&i| menu.row_rect(i).contains(x, y))?;
        let id = menu.items[index].id;
        let text = tips.iter().find(|(tip, _)| *tip == id)?.1.clone();
        Some(Over { key: Target::MenuItem(id), text, anchor: menu.row_rect(index) })
    }

    /// The tooltip text the open menu gives with the pointer at `(x, y)`, for tests.
    #[cfg(test)]
    pub(crate) fn menu_tip_at(&mut self, x: f32, y: f32) -> Option<String> {
        self.mouse = (x, y);
        self.menu_item_over(self.pointer_layer()).map(|over| over.text)
    }

    /// The tooltip over a link in one of the user's own messages in Chat: where it goes, as its
    /// title may say something else (review of 2026-12-02). Keyed by the address, so moving to
    /// another link shows that one's.
    fn sent_link_over(&self, layer: Layer) -> Option<Over<Target>> {
        if layer != Layer::Base {
            return None;
        }
        let (text, anchor) = self.sent_link_tip(self.mouse.0, self.mouse.1)?;
        let key = Target::SentLink(sent_link_key(&text));
        Some(Over { key, text, anchor })
    }

    fn pointer_cursor(&self, layer: Layer, hover: Option<Target>, (w, h): (f32, f32)) -> Cursor {
        let (x, y) = self.mouse;
        if !Rect::new(0.0, 0.0, w, h).contains(x, y) {
            return Cursor::Default;
        }
        if layer == Layer::Palette {
            return self.palette.as_ref().and_then(|p| p.cursor_at((x, y))).unwrap_or(Cursor::Default);
        }
        if self.field_mouse.held().is_some() || self.over_field(x, y) {
            return Cursor::Text;
        }
        if (layer == Layer::Picture
            || layer == Layer::Base && !matches!(hover, Some(Target::Chat(_) | Target::Terminal)) && y >= self.main_top)
            && let Some(cursor) = self.session_pointer_cursor(x, y)
        {
            return cursor;
        }
        if layer == Layer::Base
            && hover.is_none()
            && let Some(cursor) = self.opencode_chat_cursor(x, y)
        {
            return cursor;
        }
        match hover {
            Some(Target::Splitter) => Cursor::ResizeEw,
            Some(Target::PaneDivider(i)) => match self.pane_divider_axis(i) {
                Some(crate::panes::Axis::Down) => Cursor::ResizeNs,
                _ => Cursor::ResizeEw,
            },
            Some(Target::Chat(crate::view::chat::Control::Editor)) => Cursor::Text,
            Some(Target::Chat(crate::view::chat::Control::Grip)) => Cursor::ResizeNs,
            Some(Target::Chat(
                crate::view::chat::Control::Detail(_)
                | crate::view::chat::Control::SideTab(_)
                | crate::view::chat::Control::Shells,
            )) => Cursor::Hand,
            Some(Target::Dialog(crate::compact_dialog::EDITOR)) if matches!(self.dialog, Some(Dialog::Compact(_))) => {
                Cursor::Text
            }
            _ => Cursor::Default,
        }
    }
}

fn sent_link_key(address: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    address.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn a_dialog_row_tooltip_stays_under_its_dialog_and_goes_with_it() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.dialog = Some(Dialog::About);
        let (key, now) = (Target::Dialog(1000), std::time::Instant::now());
        let anchor = Rect::new(0.0, 0.0, 10.0, 10.0);
        app.tip.hover(now, Some(Over { key, text: "path".into(), anchor }));
        app.mask_covered_hover(now);
        assert!(app.tip.waiting().is_some());
        app.dialog = None;
        app.mask_covered_hover(now);
        assert!(app.tip.waiting().is_none() && app.tip.shown().is_none());
    }

    #[test]
    fn the_peek_tooltip_stays_while_settings_is_open() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.dialog = Some(Dialog::About);
        let now = std::time::Instant::now();
        let over =
            Over { key: Target::SettingsPeek, text: dialogs::PEEK_TIP.into(), anchor: Rect::new(0.0, 0.0, 10.0, 10.0) };
        app.tip.hover(now, Some(over));
        app.mask_covered_hover(now);
        assert!(app.tip.waiting().is_some(), "the dialog is in front: its Peek tip stays");
        app.dialog = None;
        app.mask_covered_hover(now);
        assert!(app.tip.waiting().is_none() && app.tip.shown().is_none());
    }

    #[test]
    fn newly_opened_overlays_mask_existing_row_hover_even_before_the_pointer_moves() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let now = std::time::Instant::now();
        let area = Rect::new(0.0, 0.0, 120.0, 100.0);
        app.mouse = (30.0, 40.0);
        app.hits = vec![(area, Target::Entry(1)), (area, Target::Dialog(dialogs::OK))];
        assert_eq!(app.hover_target(app.pointer_layer()), Some(Target::Entry(1)));
        app.hover = Some(Target::Entry(1));
        app.main_menu(area);
        app.mask_covered_hover(now);
        assert_eq!(app.hover, None);
        assert_eq!(app.background_pointer(), (-1.0, -1.0));
        assert_eq!(app.hover_target(app.pointer_layer()), None);
        app.menu = None;
        app.open_palette();
        assert_eq!(app.hover_target(app.pointer_layer()), None);
        app.palette = None;
        app.dialog = Some(Dialog::About);
        assert_eq!(app.hover_target(app.pointer_layer()), Some(Target::Dialog(dialogs::OK)));
        app.dialog = None;
        assert_eq!(app.hover_target(app.pointer_layer()), Some(Target::Entry(1)));
    }

    #[test]
    fn losing_focus_ends_the_splitters_where_they_were_dragged_to_and_the_account_press() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let area = Rect::new(0.0, 40.0, 1200.0, 600.0);
        for split in [&mut app.splitter, &mut app.session_view.splitter] {
            let grip = split.rects(area, Axis::Horizontal).1;
            assert!(split.press(area, Axis::Horizontal, grip.cx(), grip.cy()));
            assert!(split.drag(area, Axis::Horizontal, grip.cx() - 40.0, grip.cy()));
        }
        let field = Bar::layout(area.w).account;
        app.accounts_dd.press(field, field.cx(), field.cy());
        assert!(app.accounts_dd.pressed());
        let moved = (app.splitter.position(area.w), app.session_view.splitter.position(area.w));
        app.pointer_lost();
        assert!(!app.splitter.dragging(), "the next plain move must not drag the list's divider");
        assert!(!app.session_view.splitter.dragging(), "nor the session view's");
        assert_eq!((app.splitter.position(area.w), app.session_view.splitter.position(area.w)), moved);
        assert!(!app.accounts_dd.pressed(), "a later release must not open the accounts");
    }

    #[test]
    fn losing_focus_ends_a_terminal_selection_and_keeps_it() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let tab = crate::tabs::NewTab { label: "t".into(), color: [0; 3], account: None, session: None };
        app.tabs.open(tab, crate::term::Term::empty((10, 3)));
        let area = Rect::new(0.0, 0.0, 400.0, 180.0);
        app.layout_terminals(area, area, 1.0);
        app.tabs.shown_mut().unwrap().term.feed(b"one\r\ntwo");
        let cell = |app: &AppState, row, col| app.metrics.unwrap().cell_rect(app.term_area, row, col);
        let (from, to, past) = (cell(&app, 0, 0), cell(&app, 0, 2), cell(&app, 1, 2));
        let plain = mdshared_ui::keys::Mods::default();
        app.term_press(from.cx(), from.cy(), Button::Left, 1, plain);
        assert!(app.term_move(to.cx(), to.cy(), plain));
        app.pointer_lost();
        assert!(!app.term_move(past.cx(), past.cy(), plain), "no button is down any more");
        assert_eq!(app.tabs.shown().unwrap().term.selected_text().as_deref(), Some("one"));
    }

    #[test]
    fn lost_press_disarms_a_button() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.pressed = Some(Target::NewSession);
        app.pointer_lost();
        assert_eq!(app.pressed, None);
    }

    #[test]
    fn lost_press_dismisses_the_palette_edit_menu() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.open_palette();
        let pal = *app.pal();
        let (mut gfx, mut bitmap) = (mdshared_ui::gfx::Gfx::new(), mdshared_text::Bitmap::new(900, 600));
        let palette = app.palette.as_mut().unwrap();
        palette.draw(
            &mut mdshared_ui::gfx::Painter::new(&mut bitmap, &mut gfx, 1.0),
            &pal,
            Rect::new(0.0, 0.0, 900.0, 600.0),
            TITLE_H,
            true,
        );
        let field = palette.field_rect();
        palette.secondary_press((field.cx(), field.cy()), std::time::Instant::now(), &mut gfx);
        assert!(palette.edit_menu_open());
        app.pointer_lost();
        assert!(!app.palette.unwrap().edit_menu_open());
    }

    /// Turning the wheel towards you (negative `dy`) goes down each open list, and away goes back.
    #[test]
    fn the_wheel_scrolls_the_palette_and_the_accounts_the_right_way_round() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let pal = *app.pal();
        let (mut gfx, mut bitmap) = (mdshared_ui::gfx::Gfx::new(), mdshared_text::Bitmap::new(900, 600));
        let mut p = mdshared_ui::gfx::Painter::new(&mut bitmap, &mut gfx, 1.0);

        app.open_palette();
        app.palette.as_mut().unwrap().draw(&mut p, &pal, Rect::new(0.0, 0.0, 900.0, 600.0), TITLE_H, true);
        assert!(app.list_wheel(450.0, 300.0, -40.0));
        assert_eq!(app.palette.as_ref().unwrap().scroll(), 40.0);
        app.list_wheel(450.0, 300.0, 40.0);
        assert_eq!(app.palette.as_ref().unwrap().scroll(), 0.0);
        app.palette = None;

        let options = (0..40).map(|i| (format!("account-{i}"), format!("Account {i}")));
        app.accounts_dd = mdshared_ui::dropdown::Dropdown::new(options.collect::<Vec<_>>(), 0);
        app.accounts_dd
            .open_menu(Bar::layout(900.0).account)
            .unwrap()
            .place_in(&mut p, Rect::new(0.0, 0.0, 900.0, 600.0));
        let menu = app.accounts_dd.menu().unwrap();
        let (x, y, at_rest) = (menu.rect().cx(), menu.rect().cy(), menu.row_rect(0).y);
        let top = |app: &AppState| app.accounts_dd.menu().unwrap().row_rect(0).y;
        assert!(app.list_wheel(x, y, -40.0));
        assert_eq!(top(&app), at_rest - 40.0);
        app.list_wheel(x, y, 40.0);
        assert_eq!(top(&app), at_rest);
    }

    #[test]
    fn losing_focus_ends_a_drag_in_the_palette_field() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.open_palette();
        let pal = *app.pal();
        let (mut gfx, mut bitmap) = (mdshared_ui::gfx::Gfx::new(), mdshared_text::Bitmap::new(900, 600));
        let mut p = mdshared_ui::gfx::Painter::new(&mut bitmap, &mut gfx, 1.0);
        let window = Rect::new(0.0, 0.0, 900.0, 600.0);
        let palette = app.palette.as_mut().unwrap();
        palette.set_query("alpha beta");
        palette.draw(&mut p, &pal, window, TITLE_H, true);
        let field = palette.field_rect();
        let now = std::time::Instant::now();
        palette.pointer_press((field.x + 2.0, field.cy()), Default::default(), 1, now, &mut gfx);
        app.pointer_lost();
        let palette = app.palette.as_mut().unwrap();
        assert!(!palette.pointer_motion((field.right() - 2.0, field.cy()), now, &mut gfx), "the move selects nothing");
    }

    #[test]
    fn cursor_follows_current_hit_after_tab_or_menu_changes_and_on_leave() {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        let window = (640.0, 480.0);
        let at = Rect::new(100.0, 100.0, 200.0, 150.0);
        app.mouse = (125.0, 130.0);
        let cursor = |app: &AppState| {
            let layer = app.pointer_layer();
            app.pointer_cursor(layer, app.hover_target(layer), window)
        };
        app.hits = vec![(at, Target::Terminal)];
        assert_eq!(cursor(&app), Cursor::Default, "the terminal always has an arrow");
        app.hits = vec![(at, Target::Tab(2))];
        assert_eq!(cursor(&app), Cursor::Default, "same point, but the new layout is not a terminal");
        app.hits = vec![(at, Target::Chat(crate::view::chat::Control::Editor))];
        assert_eq!(cursor(&app), Cursor::Text);
        app.main_menu(at);
        assert_eq!(cursor(&app), Cursor::Default);
        app.menu = None;
        assert_eq!(cursor(&app), Cursor::Text);
        app.hits = vec![(at, Target::Terminal)];
        assert_eq!(cursor(&app), Cursor::Default);
        app.session_pointer_left();
        assert_eq!(cursor(&app), Cursor::Default);
    }
}
