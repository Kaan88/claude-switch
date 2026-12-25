use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::Cx;
use mdshared_ui::theme::Palette;

use super::{Control, Drawer, Layout, Reason, composer};
use crate::state::{AppState, Msg, Target};

pub const STRIP_RESERVE: f32 = 143.0;

pub fn strip_button(
    p: &mut Painter,
    pal: &Palette,
    strip: Rect,
    chat: bool,
    hover: Option<Target>,
    hits: &mut Vec<(Rect, Target)>,
) {
    let x = strip.right() - STRIP_RESERVE;
    for (label, enabled, w, x) in [("Chat", true, 52.0, x), ("Terminal", false, 75.0, x + 53.0)] {
        let r = Rect::new(x, strip.y + 7.0, w, strip.h - 14.0);
        let target = Target::ChatMode(enabled);
        button(p, pal, r, label, hover == Some(target), enabled == chat);
        hits.push((r, target));
    }
}

impl AppState {
    pub fn layout_chat(&mut self, area: Rect) -> Rect {
        let reading = crate::view::Reading::from_key(&self.win_file.chat_reading);
        // A tab whose drawer was never dragged takes the height last dragged (window.ini).
        let saved_drawer = self.win_file.chat_drawer;
        // The display scale, as the terminal's cells were last measured for it.
        let scale = self.metrics.map_or(1.0, |m| m.scale());
        // The goal Switch keeps for the session has its chip in the row the running shells' has.
        let limit = self.config.chat.goal_nudges;
        let goal = self.tabs.shown().and_then(|t| {
            // Stopped on the usage limit: that line, with its Cancel, in place of the goal's.
            if let Some(line) = self.limit_line(t, super::goal::wall_now(std::time::Instant::now())) {
                return Some(line);
            }
            Some(super::goal::line(
                t.goal.as_ref()?,
                limit,
                self.config.chat.goal_wait_minutes,
                super::goal::Watch::of(t.pane.as_ref()),
            ))
        });
        let cut = self
            .tabs
            .shown()
            .map(|tab| {
                let card = self.progress_card(tab);
                let id = tab.pane.as_ref().and_then(|p| p.pinned_id());
                let before = card.as_ref().is_some_and(|c| {
                    Some(c.source.as_str()) != id && c.destination.as_deref().is_some_and(|s| Some(s) == id)
                });
                let rename = id.and_then(|id| self.marks.handover_rename(id));
                let hidden = rename.and_then(|r| {
                    let claude_switch_core::marks::HandoverRename::Terminal(r) = r else { return None };
                    let model = &tab.pane.as_ref()?.model;
                    (model.agent.is_none() && model.chat.first_rename_since(r.command) == Some(r))
                        .then_some([claude_switch_core::transcript::ItemId { offset: r.command, block: 0 }, r.reply])
                });
                let divider = id.and_then(|id| self.marks.completed_handover(id)).map(|(source, percent)| {
                    let at = percent.map_or_else(String::new, |p| format!(" at {p}%"));
                    crate::view::ui::Divider {
                        heading: format!("Handed over{at}"),
                        name: rename.map(|r| r.name().to_owned()),
                        source: source.chars().take(8).collect(),
                        open: self.by_id.get(source).copied(),
                    }
                });
                crate::view::ui::Cut { card, before, divider, hidden, in_place: tab.in_place.is_some() }
            })
            .unwrap_or_default();
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return Rect::default() };
        let chat = &mut pane.chat;
        pane.ui.set_cut(cut);
        chat.goal_line = goal;
        chat.shell_count = pane.model.running.commands();
        // The panel opens when it has a first section to show and closes when none is left,
        // unless the user opened or closed it. Its lists are brought up to date only while it
        // shows.
        let (details, model, cwd) = (&mut chat.details, &pane.model, &pane.cwd);
        chat.side_hidden = !chat.side_choice.unwrap_or_else(|| details.wants_panel(model, cwd));
        if !chat.side_hidden {
            chat.details.refresh_all(&pane.model, &pane.cwd);
            if !chat.side_picked
                && let Some(first) = chat.details.first_side(&pane.model)
            {
                chat.side = first;
            }
        }
        let running = chat.shell_count != 0 || chat.goal_line.is_some();
        let reveal = chat.side_reveal;
        let (panel, drawer, chips, notice) = (
            !chat.side_hidden,
            chat.drawer != Drawer::Closed,
            !chat.chips.is_empty() || chat.pasted(),
            if chat.notice(&pane.model.chat).is_none() {
                0.0
            } else if chat.notice_h > 0.0 {
                chat.notice_h
            } else {
                composer::NOTICE_ESTIMATE
            },
        );
        // The draft's wrapped rows as last flowed; `draw_chat` flows again first and re-lays.
        let lines = chat.editor.rows.len().max(1);
        chat.laid_lines = lines;
        let left = composer::left_group(&composer::chips_of(&self.config.chat));
        // A session with no message yet has its box in the middle, under a greeting.
        let welcome = chat.welcome(&pane.model) && pane.ui.cut.card.is_none() && pane.ui.cut.divider.is_none();
        // The composer and the cards go on the conversation's reading column.
        pane.ui.set_chat_reading(reading);
        let main_w = (area.w - Layout::panel_width(area, panel, reveal)).max(0.0);
        let column = Some(pane.ui.column_for(area.x, main_w));
        chat.layout = Layout::with_shells(
            area,
            panel,
            drawer,
            chat.drawer_height.or(saved_drawer),
            chips,
            notice,
            running,
            reveal,
            lines,
            left,
            column,
            welcome,
        );
        super::question::place(chat, &pane.model);
        super::terminal_card::place(chat, scale);
        super::screen_context::place(chat, scale);
        self.session_view.pane_area = chat.layout.conversation;
        chat.layout.drawer
    }

    /// The message box's text field of the tab shown, where a key's field-only frame draws.
    pub fn chat_field_rect(&self) -> Option<Rect> {
        let pane = self.tabs.shown()?.pane.as_ref()?;
        let field = pane.chat.layout.editor;
        (self.chat_active() && !pane.chat.question.docked() && field.w > 0.0 && field.h > 0.0).then_some(field)
    }

    /// The frame of a key that only changed the message box's text (owner, 2026-12-02: "a key
    /// does only input work"): the text field alone, on the box's own ground, with its caret,
    /// selection and placeholder. False, with nothing drawn, unless the window is as the last
    /// full frame left it but for that text: nothing over it (dialog, menu, palette, popup,
    /// tooltip, toast, overlay), the field where it was, the draft on as many rows, no command
    /// or file list, and the same notice, Send look, shell mode and attachments. The chips, Send
    /// and the notices drawn from the draft come with the next full frame, which the deferred
    /// tick asks for when they change.
    pub fn draw_chat_field(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, field: Rect) -> bool {
        self.draw_chat_field_with(p, field, cx.focused())
    }

    /// [`draw_chat_field`](Self::draw_chat_field) without a window, in one that has the keyboard
    /// when `window_focused`.
    pub fn draw_chat_field_with(&mut self, p: &mut Painter, field: Rect, window_focused: bool) -> bool {
        if !self.chat_active()
            || !self.nothing_over()
            || self.picture_overlay()
            || self.usage.popup.open
            || self.undo_hide.is_some()
            || self.tip.shown().is_some()
            || !self.toasts.is_empty()
        {
            return false;
        }
        let focused = window_focused && self.chat_takes_input();
        let pal = *self.pal();
        let hover = self.hover;
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return false };
        if pane.ui.overlay_open() {
            return false;
        }
        let chat = &mut pane.chat;
        let Some(look) = chat.field_look.clone() else { return false };
        if chat.layout.editor != field
            || chat.question.docked()
            || chat.layout.suggestions != Rect::default()
            || look.focused != focused
        {
            return false;
        }
        let width = composer::editor_text_width(field, chat.shell_mode);
        chat.editor.flow(p, width, field.h);
        if chat.editor.rows.len().max(1) != chat.laid_lines
            || chat.suggestion_plan(&self.win_file.chat_pins).is_some()
            || chat.popup_plan(&pane.model).is_some()
            || composer::FieldBasis::of(chat, &pane.model.chat) != look.basis
        {
            return false;
        }
        // The field's hits are drawn again; the rest of the window's stay as they are.
        self.hits.retain(|(r, _)| {
            !(r.x >= field.x && r.y >= field.y && r.right() <= field.right() && r.bottom() <= field.bottom())
        });
        composer::Draw {
            pal: &pal,
            focused,
            wide: look.wide,
            hover,
            hits: &mut self.hits,
            pins: &self.win_file.chat_pins,
            chips: &[],
            own: &[],
            stop: look.stop,
            welcome: look.welcome,
            agent: look.agent,
            handover_override: None,
        }
        .field(p, chat);
        true
    }

    pub fn draw_chat(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, area: Rect, pal: &Palette) {
        let (now, motion, focused) = (cx.now(), cx.anim().animates(), cx.focused());
        let (blink, keyed) = (self.blink, focused && self.find_focused() && self.chat_find_mode());
        self.chat_find_caret = self
            .chat_find_field()
            .map(|field| field.blink_caret(cx.anim(), "chat-find-caret", blink, keyed))
            .unwrap_or(false);
        if keyed && blink.is_some() && motion {
            self.animation.regions.push(area);
        }
        let moving =
            crate::view::draw_chat_frame(cx, |enabled| self.draw_chat_with(p, area, pal, now, enabled, focused));
        self.animation.regions.extend(moving);
    }

    /// [`draw_chat`](Self::draw_chat) without a window, at `now`, in a window that has the
    /// keyboard when `window_focused`: the transcript's next scroll deadline, and what moves.
    pub fn draw_chat_with(
        &mut self,
        p: &mut Painter,
        area: Rect,
        pal: &Palette,
        now: std::time::Instant,
        motion: bool,
        window_focused: bool,
    ) -> (Option<std::time::Instant>, Option<Rect>) {
        let motion = motion && window_focused;
        let mut frame = (None, None);
        let Some(tab_id) = self.tabs.active else { return frame };
        let details_active = self.nothing_over() && !self.picture_overlay() && !self.usage.popup.open;
        let hover = self.hover;
        let mouse = self.background_pointer();
        let find_hidden = !self.chat_find_mode();
        let diff = crate::view::look::Diff::from_ansi(&self.term_colours.0.ansi);
        let scheme = self.term_colours.0;
        let focused = window_focused
            && self.chat_takes_input()
            && self.nothing_over()
            && !self.picture_overlay()
            && !self.find_focused();
        // A split tab's drawer has a switcher between its panes, the shown one picked.
        let switcher = self
            .tabs
            .shown()
            .map(|t| (super::drawer_panes::labels(t), t.focused_pane()))
            .filter(|(entries, _)| !entries.is_empty());
        let Some(tab) = self.tabs.shown_mut() else { return frame };
        let Some(pane) = tab.pane.as_mut() else { return frame };
        if pane.model.loaded
            && tab.memory.asleep().is_none()
            && !tab.stream.as_ref().is_some_and(|s| s.waiting.is_some())
            && let Some(anchor) = &tab.chat_anchor
        {
            if pane.pinned_id() == Some(anchor.session.as_str()) {
                pane.ui.restore_history(&pane.model, &mut tab.chat_anchor);
            } else {
                tab.chat_anchor = None;
            }
        }
        let chat = &mut pane.chat;
        // The box grows with the draft: wrap it at the box's width, then lay out for its rows.
        let before = chat.editor.rows.len();
        let width = composer::editor_text_width(chat.layout.editor, chat.shell_mode);
        chat.editor.flow(p, width, chat.layout.editor.h);
        if chat.editor.rows.len() != before {
            self.layout_chat(area);
        }
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return frame };
        let chat = &mut pane.chat;
        // The notice is a wrapping bar: measure it at the box's width and lay out again when its
        // height is not the one the layout holds.
        let notice_h = composer::notice_height(p, chat, &pane.model.chat, chat.layout.notice.w);
        if notice_h != chat.notice_h {
            chat.notice_h = notice_h;
            self.layout_chat(area);
        }
        // A new session's greeting says what Claude Code's banner on the screen says.
        let greets = |t: &&crate::tabs::Tab| t.pane.as_ref().is_some_and(|p| p.chat.layout.greeting.h > 0.0);
        let banner = self.tabs.shown().filter(greets).and_then(|t| super::welcome::banner(&t.term.screen));
        // An asleep JSON tab has no terminal drawer either (it wakes as a JSON tab).
        let stream = self.tabs.shown().is_some_and(|t| t.stream.is_some() || t.memory.asleep().is_some_and(|a| a.json));
        let servers = self.tabs.shown().and_then(|t| t.stream.as_ref()?.session.mcp_servers.clone());
        let handover_override = self.tabs.shown().and_then(|t| t.auto.point);
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return frame };
        let chat = &mut pane.chat;
        let l = chat.layout;
        // A card that waits for an answer stands where the composer is: the composer is not
        // drawn then, and its draft is kept.
        let docked = chat.question.docked();
        let suggestions = if docked { None } else { chat.suggestion_plan(&self.win_file.chat_pins) };
        let popup = if suggestions.is_none() && !docked { chat.popup_plan(&pane.model) } else { None };
        let transcript_mouse = suggestions.as_ref().map_or(mouse, |popup| popup.pointer_behind(mouse));
        let transcript_mouse = popup.as_ref().map_or(transcript_mouse, |popup| popup.pointer_behind(transcript_mouse));
        pane.ui.set_find_hidden(find_hidden);
        pane.ui.set_chat_reading(crate::view::Reading::from_key(&self.win_file.chat_reading));
        // A card that asks says what Claude waits for; the working line does not repeat it.
        let asking = chat.question.visible() && !chat.question.only_denials();
        let waiting = pane.ui.working().is_some_and(|w| super::question::waits_for_user(&w.label));
        pane.ui.hide_working(asking && waiting);
        pane.ui.working_covered = !details_active || suggestions.is_some() || popup.is_some();
        // Stop is the composer's: beside Send while a turn runs, dimmed while its checks fail.
        let info = &pane.model.chat;
        let running = chat.last_gate == Some(super::Gate::Running) || pane.ui.working().is_some() && !waiting;
        let stop_ready = pane.ui.working().is_some_and(|w| w.stop.is_some())
            || chat.last_gate == Some(super::Gate::Running) && chat.can_stop(info);
        let stop = running.then_some(stop_ready);
        // The turn this Stop is drawn for: a click stops that turn only, never one that started
        // since (the working line's Stop carries its turn the same way).
        chat.stop_turn = if stop_ready && running {
            pane.ui
                .working()
                .and_then(|w| w.stop)
                .or_else(|| info.prompt.map(|prompt| crate::view::working::Turn(info.generation, prompt)))
        } else {
            None
        };
        pane.ui.set_offer(chat.question.background_inline());
        let queued = chat.queued_shown();
        let card = if chat.question.visible() {
            Some(mdshared_ui::anim::Id::new(("question", chat.question.appearance_gen)))
        } else {
            chat.terminal_card.shown().then(|| mdshared_ui::anim::Id::new("terminal"))
        };
        let visible = !pane.ui.working_covered && !pane.ui.overlay_open() && chat.drawer == Drawer::Closed;
        pane.ui.motion.begin(now, motion && visible, &pane.model, queued.messages.len() + queued.pending.len(), card);
        pane.ui.set_queued(queued);
        chat.queued_painted = chat.stream_queued.iter().map(|q| q.uuid.clone()).collect();
        // An empty conversation: the greeting of a new session (drawn below), or a quiet line
        // while there is nothing to read yet.
        let welcome = l.greeting.h > 0.0 && !docked;
        pane.ui.set_empty_line(match () {
            _ if welcome || pane.model.loaded || chat.awaiting_transcript => None,
            _ if chat.identity_unverified => Some("The conversation appears here when its transcript is available."),
            _ => Some("Reading the conversation…"),
        });
        // With the panel closed the working line shows the task list's progress, which opens it;
        // not where the window has no room for the panel (the click could not show it).
        pane.ui.show_progress(l.side.w <= 0.0 && l.panel_room);
        // The call the card asks about has not started: its line says it waits.
        pane.ui.set_awaiting(super::question::awaited(&chat.question, &pane.model).filter(|_| asking));
        pane.ui.set_diff_colours(diff);
        pane.ui.set_terminal_colours(scheme);
        if std::mem::take(&mut pane.chat.just_sent) {
            pane.ui.sent();
        }
        pane.ui.draw(p, pal, l.conversation, &mut pane.model, transcript_mouse, now, motion);
        let caret = self.chat_find_caret;
        self.draw_chat_find_bar(p, l.conversation, caret);
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return frame };
        let chat = &mut pane.chat;
        if welcome {
            super::welcome::Welcome::read(chat, &pane.cwd, banner.as_ref(), &self.win_file.chat_pins).draw(
                p,
                pal,
                (l.greeting, l.starts),
                hover,
                &mut self.hits,
                stream,
            );
        }
        if let Some(r) = pane.ui.progress_rect() {
            // "2 of 3" on the working line opens the panel, as its own button does.
            self.hits.push((r, Target::Chat(Control::Panel)));
        }
        if let Some(r) = pane.ui.queued_rect() {
            // Send now under the messages waiting in Claude Code's queue.
            self.hits.push((r, Target::Chat(Control::SendQueued)));
        }
        for (i, (now_r, cancel_r)) in pane.ui.queued_each().iter().enumerate() {
            // A JSON tab's queued message: its own Send now and Cancel.
            if let Some(r) = now_r {
                self.hits.push((*r, Target::Chat(Control::QueuedNow(i))));
            }
            if let Some(r) = cancel_r {
                self.hits.push((*r, Target::Chat(Control::QueuedCancel(i))));
            }
        }
        for &(id, rect) in &pane.ui.pending_cancel {
            self.hits.push((rect, Target::Chat(Control::CancelPending(id))));
        }
        if let Some(r) = pane.ui.offer_rect() {
            // "Run in background" on the command's line: the same click as the card's button.
            self.hits.push((r, Target::Chat(Control::Question(super::question::Hit::Background))));
        }
        self.hits.extend(pane.ui.cut_hits.iter().map(|(r, c)| (*r, Target::Chat(*c))));
        frame.0 = pane.ui.scroll_deadline().into_iter().chain(pane.ui.cut_deadline).min();
        if pane.ui.animating() && motion {
            frame.1 = Some(l.conversation);
        }
        // Where the command's line could not show "Run in background", the card offers it: laid
        // out in the next frame, which is asked for at once. Without an offer the flag rests at
        // "on its line", so that the next offer lays out no card before its line is drawn.
        let off_line = chat.question.background_inline().is_some() && !pane.ui.offer_drawn();
        if chat.question.offer_off_line != off_line {
            chat.question.offer_off_line = off_line;
            frame.1 = Some(area);
        }
        let mut detail_hits = Vec::new();
        if l.side.w > 0.0 {
            let clip = p.clip(l.side);
            p.fill(l.side, pal.pane);
            p.fill(Rect::new(l.side.x, l.side.y, p.px(), l.side.h), pal.line);
            chat.details.refresh_all(&pane.model, &pane.cwd);
            let mut panel = super::side::Frame {
                tab: tab_id,
                area: l.side,
                side: chat.side,
                sections: false,
                now,
                motion,
                diff,
                model: &pane.model,
                cwd: &pane.cwd,
                hover: hover.filter(|_| details_active),
            };
            chat.details.draw_tabs(p, pal, &mut panel, self.pressed, &mut self.hits);
            chat.details.panels = chat.stream_gate.is_none();
            chat.details.claude = true;
            chat.details.servers = servers;
            detail_hits = chat.details.draw(p, pal, panel);
            if let Some(deadline) = chat.details.visibility.deadline() {
                let wake = if let Some(start) = chat.details.visibility.fade_start().filter(|&at| motion && at > now) {
                    pane.ui.hold_scroll_until(start);
                    start
                } else {
                    if motion {
                        frame.1 = Some(if frame.1.is_some() { area } else { l.side });
                    }
                    deadline
                };
                frame.0 = Some(frame.0.map_or(wake, |d| d.min(wake)));
            }
            p.restore(clip);
        } else {
            chat.details.hide_scrollbar();
            chat.details.visible_shells.clear();
            chat.details.visible_workflows.clear();
        }
        if l.grip.h > 0.0 {
            // Opaque backing for the drawer label, resize handle and Focus terminal button.
            p.fill(l.grip, pal.bar);
            p.fill(Rect::new(l.grip.x, l.grip.y, l.grip.w, p.px()), pal.line);
            p.rbox(Rect::new(l.grip.cx() - 18.0, l.grip.y + 3.0, 36.0, 2.0), 1.0, pal.thumb);
            // The switcher of a split tab, at the right (left of Focus terminal when shown).
            let right = l.grip.right() - if chat.reason == Some(Reason::Tool) { 136.0 } else { 12.0 };
            let (placed, numbered) = switcher
                .as_ref()
                .map(|(entries, _)| super::drawer_panes::place(p, l.grip, right, entries))
                .unwrap_or_default();
            let label_w = placed.first().map_or(l.grip.w - 150.0, |(_, r)| r.x - l.grip.x - 26.0);
            p.text(
                Face::Ui,
                11.5,
                l.grip.x + 14.0,
                l.grip.cy() + 2.0,
                chat.reason.map_or("Terminal drawer", Reason::label),
                pal.muted,
                label_w.max(0.0),
            );
            self.hits.push((l.grip, Target::Chat(Control::Grip)));
            if let Some((entries, shown)) = &switcher {
                let locked = chat.claude_wants_drawer();
                super::drawer_panes::draw(p, pal, entries, &placed, numbered, *shown, locked, hover, &mut self.hits);
            }
            if chat.reason == Some(Reason::Tool) {
                let r = Rect::new(l.grip.right() - 128.0, l.grip.y + 2.0, 116.0, 20.0);
                let target = Target::Chat(Control::Open);
                button(p, pal, r, "Focus terminal", hover == Some(target), false);
                self.hits.push((r, target));
            }
        } else if chat.reason == Some(Reason::Tool)
            && !chat.terminal_card.shown()
            && (!chat.question.visible() || chat.question.only_denials())
            && l.conversation.h > 25.0
        {
            // In the conversation's reading column, like the working line under it.
            let (x, w) = pane.ui.column();
            let row = Rect::new(
                x,
                l.conversation.bottom() - pane.ui.footer_height(l.conversation.w, pane.model.agent.is_none()) - 26.0,
                w.max(0.0),
                24.0,
            );
            p.fill(row, pal.page);
            p.text(Face::Ui, 11.5, row.x, row.cy(), Reason::Tool.label(), pal.muted, (row.w - 122.0).max(0.0));
            let r = Rect::new(row.right() - 120.0, row.y, 120.0, 22.0);
            let target = Target::Chat(Control::Open);
            button(p, pal, r, "Open terminal", hover == Some(target), false);
            self.hits.push((r, target));
        }
        chat.question.colours = Some(diff);
        super::screen_context::draw(&chat.screen_context, p, pal);
        let entrance = pane.ui.motion.card();
        let bounds = if chat.terminal_card.shown() { chat.terminal_card.rect } else { chat.question.rect };
        if entrance.moving() {
            frame.1 = Some(area);
        }
        let before_card = self.hits.len();
        entrance.draw(p, bounds, |p| {
            super::question::Draw { pal, scheme, hover, focused, now }.card(p, chat, &pane.model, &mut self.hits);
            super::terminal_card::draw(chat, p, pal, scheme, hover, &mut self.hits);
        });
        // Keep the card's own paint/arming logic intact, but don't expose
        // settled pointer targets until the pixels have reached them.
        if entrance.moving() {
            self.hits.truncate(before_card);
        }
        if std::mem::take(&mut chat.question.relayout) {
            // The card was measured at another scale: the next frame lays it out at this one.
            frame.1 = Some(area);
        }
        if details_active {
            self.hits.extend(detail_hits);
        }
        if docked {
            chat.layout.suggestions = Rect::default();
            return frame;
        }
        // The slash picker sits above the transcript, including its footer and the closed-drawer hint.
        composer::Draw {
            pal,
            focused,
            wide: area.w >= 900.0 || l.side.w > 0.0,
            hover,
            hits: &mut self.hits,
            pins: &self.win_file.chat_pins,
            chips: &composer::chips_of(&self.config.chat),
            own: &self.config.chat.commands,
            stop,
            welcome,
            agent: super::question::agent_send::target(&pane.model).map(|a| {
                (a.agent_type.clone().unwrap_or_else(|| "the agent".into()), crate::view::agent_status::colour(a))
            }),
            handover_override,
        }
        .composer(p, chat, &pane.model.chat, suggestions, popup, stream);
        frame
    }
}

pub(in crate::view) fn button(p: &mut Painter, pal: &Palette, r: Rect, label: &str, hot: bool, selected: bool) {
    p.rbox(
        r,
        5.0,
        if hot {
            pal.hover
        } else if selected {
            pal.on
        } else {
            pal.bar
        },
    );
    p.text_center(Face::Semibold, 11.5, r, label, if selected { pal.accent } else { pal.text });
}
