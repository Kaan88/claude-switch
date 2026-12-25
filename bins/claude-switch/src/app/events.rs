use super::*;
use crate::dialogs::PeekInput;
use crate::windowlook;
use mdshared_ui::gfx::Painter;
use mdshared_ui::host::{App, Event};
use std::sync::{Arc, Mutex};

impl App for AppState {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.proxy = Some(Arc::new(Mutex::new(cx.proxy())));
        self.shell_queue.set_wake(self.wake_fn());
        crate::dialogs::start_key_jobs(self);
        if let Some(place) = &self.win_file.place {
            winfile::apply(cx.window(), place);
        }
        self.start_switch_update();
        if !self.switch_update.holds_start() {
            self.start_cc_update(cx.now());
        }
        self.load_tab_restore();
        windowlook::apply(self, cx);
        let now = cx.now();
        self.refresh(now);
        self.refresh_native_models_on_start();
        self.tell_handover_scale();
        self.request_usage(now, Demand::Automatic, None);
        self.resume_polling(now);
        self.start_debug(cx);
        self.start_demo_session();
        self.start_workers();
        self.start_usage_hover_demo(now);
        self.start_compact();
        self.serve_handovers();
        self.setup_notifications(cx);
        self.install_menu_bar();
        self.autosave_start(now);
        self.configure_remote();
        self.timers(cx);
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let (what, key) = match &event {
            Event::Key(_) => ("key", true),
            Event::Text(_) => ("text", true),
            Event::Wake(_) => ("wake", false),
            Event::PointerMove { .. } => ("move", false),
            Event::Press { .. } => ("press", false),
            Event::Release { .. } => ("release", false),
            Event::Wheel { .. } => ("wheel", false),
            _ => ("event", false),
        };
        crate::keytrace::begin(what, key);
        self.handle_event(cx, event);
        self.oc_history.end_event();
        if self.release_held_open(cx.now()) {
            cx.request_redraw_all();
        }
        crate::keytrace::end();
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, m: Msg) {
        let what = match &m {
            Msg::Woke => "msg:woke",
            Msg::Term => "msg:term",
            Msg::Stream => "msg:stream",
            Msg::OpenCode => "msg:opencode",
            Msg::SessionView => "msg:session",
            Msg::ChatClipboard => "msg:clipboard",
            _ => "msg",
        };
        crate::keytrace::begin(what, false);
        self.handle_message(cx, m);
        crate::keytrace::end();
    }

    fn raw(&mut self, cx: &mut Cx<'_, Msg>, event: &winit::event::WindowEvent) {
        crate::keytrace::begin("raw", false);
        self.handle_raw(cx, event);
        crate::keytrace::end();
    }

    fn presented(&mut self, _cx: &mut Cx<'_, Msg>, _report: &mdshared_ui::host::Presented) {
        crate::keytrace::presented();
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        self.tabs.activity_timer(cx, name);
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        crate::keytrace::begin_draw();
        let start = std::time::Instant::now();
        let now = cx.now();
        let (w, h) = cx.size();
        if let Some(regions) = self.draw_activity(p, cx.anim(), now, Rect::new(0., 0., w, h), damage) {
            for &r in regions {
                cx.animating(r);
            }
            self.tabs.activity.schedule(cx);
            crate::keytrace::drawn(start.elapsed());
            return;
        }
        // A key that only changed the message box's text: its field alone, when nothing else
        // asked for a frame meanwhile and the box is as the last full frame left it (`typing`).
        let field = self.typing.field.take().filter(|field| within(damage, *field));
        if field.is_some_and(|field| self.draw_chat_field(cx, p, field)) {
            // The rest of the window was not drawn: what moves there is kept, not forgotten (a
            // toast at rest would enter again), and while something moves the animator's next
            // frame draws the window whole.
            cx.anim().keep_group(WINDOW);
            if cx.anim().animating() {
                let (w, h) = cx.size();
                cx.animating(Rect::new(0.0, 0.0, w, h));
            }
            self.timers(cx);
            crate::keytrace::drawn(start.elapsed());
            return;
        }
        // Everything a whole frame asks of the animator, in one group a field-only frame keeps.
        cx.anim().group(WINDOW);
        crate::app_draw::draw(self, cx, p);
        for &r in &self.animation.regions {
            cx.animating(r);
        }
        // Popup bounds are known only after placement. On entry, paint the
        // reduced-motion working shapes once underneath the overlay.
        if self.sync_activity_visibility() {
            cx.request_redraw(crate::tabs::strip_rect(mdshared_ui::chrome::TITLE_H, w));
        }
        self.tabs.activity.schedule(cx);
        if field.is_some() {
            // This frame shows only the field's pixels: the box changed more than its text.
            cx.request_redraw_all();
        }
        // The frame just rebuilt the hit map. A tab or overlay can move under a stationary pointer.
        if self.refresh_pointer(cx) {
            cx.request_redraw_all();
        }
        self.timers(cx);
        crate::keytrace::drawn(start.elapsed());
    }
}

/// The animator's group of everything a whole frame draws (`keep_group` in a field-only frame).
const WINDOW: &str = "window";

/// `damage` lies within `field` (the host rounds it out to whole device pixels).
fn within(damage: Rect, field: Rect) -> bool {
    damage.x >= field.x - 1.0
        && damage.y >= field.y - 1.0
        && damage.right() <= field.right() + 1.0
        && damage.bottom() <= field.bottom() + 1.0
}

impl AppState {
    // The host joins simultaneous damage into one draw. A future blink
    // deadline can wait. A due animation or wider damage needs the scene.
    pub(crate) fn draw_activity(
        &self,
        p: &mut Painter,
        anim: &mut mdshared_ui::anim::Animator,
        now: Instant,
        window: Rect,
        damage: Rect,
    ) -> Option<&[Rect]> {
        if anim.animates()
            && !anim.group_due(WINDOW, now)
            && !self.tabs.activity.paused
            && self.tabs.activity.surface_scouts.is_empty()
            && self.tabs.activity.repaint(p, self.pal(), damage, |p| windowlook::draw_tip(self, p, window))
        {
            anim.keep_group(WINDOW);
            return Some(&self.animation.regions);
        }
        None
    }

    pub(crate) fn sync_activity_visibility(&mut self) -> bool {
        let covered = self.animation.strip_covered || self.dialog.is_some() && !self.settings_peeking();
        self.tabs.activity.pause(covered)
    }

    fn handle_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        if self.oc_history.hold_input(&event) {
            cx.request_redraw_all();
            return;
        }
        if matches!(event, Event::Wake(_)) {
            self.chat_clipboard_tick(cx);
        }
        if matches!(event, Event::Key(_) | Event::Text(_)) {
            self.compact.jobs.typed = Some(cx.now());
        }
        match self.peek_event(&event) {
            PeekInput::Swallow => return,
            PeekInput::Redraw => {
                self.refresh_pointer(cx);
                self.session_tick(cx, false);
                cx.request_redraw_all();
                return;
            }
            PeekInput::Pass => {}
        }
        let checkpoint = matches!(event, Event::Key(_) | Event::Text(_) | Event::Press { .. } | Event::Release { .. });
        // A typed key does its input work and draws first; the rest waits (`typing`).
        let typed = matches!(event, Event::Key(_) | Event::Text(_));
        let tabs_before = typed.then(|| self.tab_ids());
        self.typing.frame = crate::typing::KeyFrame::All;
        match event {
            Event::PointerMove { x, y } => {
                if self.moved(cx, x, y) {
                    // A drag can start or grow a selection, which the gate reads.
                    self.session_tick(cx, false);
                    cx.request_redraw_all();
                }
                self.timers(cx);
                return;
            }
            Event::PointerLeave => {
                self.tabs.drag = None;
                self.list_bar.leave();
                self.usage_hover(cx.now(), None);
                self.session_pointer_left();
                self.opencode_chat_pointer_leave();
                self.refresh_pointer(cx);
                cx.request_redraw_all();
            }
            Event::Press { .. } | Event::Release { .. } => {
                let input = Mouse { size: cx.size(), scale: cx.scale(), now: cx.now(), mods: cx.mods() };
                match self.mouse_event(input, event) {
                    MouseAction::Ignore => return,
                    MouseAction::Done => {}
                    MouseAction::Title(2) => cx.title_double_click(),
                    MouseAction::Title(_) => cx.drag_window(),
                    MouseAction::Activate(t, x) => self.activate(cx, t, x),
                    MouseAction::Session(x, y) => {
                        self.session_release(cx, x, y);
                    }
                    MouseAction::Redraw => cx.request_redraw_all(),
                    MouseAction::Menu(kind, id) => self.host_menu(cx, kind, id),
                }
            }
            Event::Wheel { dx, dy, precise }
                if self.nothing_over() && self.terminal_shown() && !self.usage.popup.open =>
            {
                let (x, y) = self.mouse;
                if self.opencode_chat_active() {
                    self.opencode_chat_wheel(cx, x, y, dx, dy, precise);
                } else if !self.picture_overlay() && self.drawer_wheel_sideways(x, y, dx) {
                    // A shell in Chat's drawer, wider than the drawer, moved sideways.
                } else if dy != 0.0
                    && !(!self.picture_overlay() && self.chat_wheel(x, y, dy))
                    && !self.session_wheel(cx.size().0, x, y, dy, precise)
                    && !self.wheel_other_pane(x, y, dy)
                    && self.term_area.contains(x, y)
                    && self.term_region.contains(x, y)
                {
                    self.term_wheel(dy, cx.mods());
                }
            }
            Event::Wheel { dy, .. } => {
                let (x, y) = self.mouse;
                if dy == 0.0 {
                    // Turned sideways: these scroll up and down only.
                } else if self.list_wheel(x, y, dy) {
                    // An open list over everything else has it.
                } else if self.dialog.is_some() {
                    dialogs::wheel(self, x, y, dy);
                } else if self.usage.popup.open {
                    self.usage.popup.scroll = (self.usage.popup.scroll - dy).max(0.0);
                } else if self.tabs.workers_shown() {
                    if self.workers.wheel(x, y, dy) {
                        self.moved(cx, x, y);
                    }
                } else if self.list_area.contains(x, y) {
                    self.sections.scroll = self.sections.clamp_scroll(self.sections.scroll - f64::from(dy));
                    self.moved(cx, x, y);
                } else if self.details_scroll.area.contains(x, y) {
                    // The conversation scrolls first; at its end the details around it do.
                    if !self.details_wheel(x, y, dy) {
                        self.details_scroll.wheel(dy);
                    }
                    self.moved(cx, x, y);
                }
            }
            Event::Key(k) => crate::keytrace::time("handle", || self.key(cx, k)),
            Event::FilesDropped(drop) => {
                if !self.files_dropped(&drop.paths) {
                    return;
                }
            }
            // The Menu key does what Shift+F10 does (`key`); the palette takes it as that key.
            Event::MenuKey { .. } => {
                if let Some(p) = &mut self.palette {
                    let shift = Mods { shift: true, ..Mods::default() };
                    let o = crate::fieldmouse::with_gfx(|gfx| p.key_with_menu(&KeyName::F(10), shift, None, gfx));
                    self.palette_outcome(cx.now(), o);
                } else if !self.context_key() {
                    return;
                }
            }
            Event::Text(t) => crate::keytrace::time("handle", || {
                if self.dialog.is_some() {
                    dialogs::text_input(self, &t);
                } else if self.find_focused() {
                    self.find_text(&t);
                } else if self.terminal_shown() && self.nothing_over() && !self.picture_overlay() {
                    if self.opencode_chat_active() {
                        self.opencode_chat_text(cx.now(), &t);
                    } else if !self.chat_text(cx, &t) {
                        self.term_text(&t);
                    }
                } else if self.focus == Focus::Search
                    && self.palette.is_none()
                    && !self.tabs.workers_shown()
                    && self.search.insert(&t)
                {
                    self.after_search();
                }
            }),
            Event::ImeEnabled | Event::Preedit(_) | Event::ImeDisabled => return,
            Event::PressLost { .. } => {
                self.pointer_lost();
            }
            Event::Focus(false) => {
                self.pointer_lost();
                self.usage.popup = Default::default();
                self.term_focus(false);
            }
            Event::Focus(true) => {
                self.term_focus(true);
                self.follow_native_settings();
                self.see_shown();
                self.retheme();
                let now = cx.now();
                if self.last_scan.is_none_or(|t| now.duration_since(t).as_secs() >= 3) {
                    self.refresh(now);
                }
                self.resume_polling(now);
            }
            Event::Resize { w, h } => {
                if !cx.maximized() && w > 0.0 && h > 0.0 {
                    self.win_file.w = w;
                    self.win_file.h = h;
                }
                self.capture_window(cx);
                self.resume_polling(cx.now());
            }
            Event::Theme { .. } | Event::Contrast(_) => {
                self.retheme();
            }
            Event::Wake(now) => {
                use crate::keytrace::time;
                if self.oc_history.deadline().is_some_and(|at| now >= at) && self.collect_opencode_history() {
                    cx.request_redraw_all();
                }
                if self.palette.as_mut().is_some_and(|p| crate::fieldmouse::with_gfx(|gfx| p.tick_text(now, gfx))) {
                    cx.request_redraw_all();
                }
                if time("list_bar_tick", || self.list_bar_tick(now)) {
                    cx.request_redraw_all();
                }
                if self.folder_scroll_tick(now) {
                    cx.request_redraw_all();
                }
                if self.opencode_chat_tick(cx, now) {
                    cx.request_redraw_all();
                }
                if self.scroll_wake_due(now) {
                    cx.request_redraw_all();
                }
                if time("sync_usage_setting", || self.sync_usage_setting()) {
                    cx.request_redraw_all();
                }
                time("follow_native_settings", || self.follow_native_settings());
                time("attention_tick", || self.attention_tick(cx));
                time("auto_handover_tick", || self.auto_handover_tick(cx));
                time("usage_warning_tick", || self.usage_warning_tick(now));
                time("memory_tick", || self.memory_tick(now, cx.window().is_minimized() == Some(true)));
                if time("conversation_search", || self.start_conversation_search(now)) {
                    cx.request_redraw_all();
                }
                // Also the tick a key or terminal output put off (`typing`).
                let output = self.typing.take(now).unwrap_or(false);
                time("session_tick", || self.session_tick(cx, output));
                // A written handover held while the keyboard was in use.
                if time("handover", || self.open_finished_handover(now)) {
                    cx.request_redraw_all();
                }
                if let Some(at) = self.typed_due(now) {
                    cx.wake_at(at);
                }
                if self.tip.tick(now)
                    | self.toasts.tick(now)
                    | self.field_tick(now)
                    | time("cc_update_tick", || self.cc_update_tick(now))
                {
                    cx.request_redraw_all();
                }
                time("release_held", || self.release_held_handovers(cx));
                if self.rect_of(Target::IdleHandoverAccept).is_some() != self.shown_idle_offer(now).is_some() {
                    cx.request_redraw_all();
                }
                if self.native_cold_deadline().is_some_and(|at| at <= now) {
                    time("native_points", || self.check_native_points(now));
                }
                if self.usage_hover_due(now) {
                    cx.request_redraw_all();
                }
                if self.usage.repaint_at.take_if(|at| *at <= now).is_some() {
                    cx.request_redraw_all();
                }
                if self.config.show_usage && self.usage.cache_retry_at().is_some_and(|at| at <= now) {
                    time("take_usage_jobs", || self.take_usage_jobs(now));
                }
                if self.undo_hide.take_if(|undo| undo.until <= now).is_some() {
                    cx.request_redraw_all();
                }
                if self.tick_copy_undo(now) {
                    cx.request_redraw_all();
                }
                // A resize alone sends no move: the window's place is read again before a check
                // that is due (not while minimized or hidden, where what Windows reports is not
                // the place to come back to).
                if self.autosave.due.is_some_and(|due| due <= now)
                    && cx.window().is_minimized() != Some(true)
                    && cx.window().is_visible() != Some(false)
                {
                    time("capture_window", || self.capture_window(cx));
                }
                if time("autosave_tick", || self.autosave_tick(now)) {
                    cx.request_redraw_all();
                }
                if time("take_native_open_jobs", || self.take_native_open_jobs(now)) {
                    cx.request_redraw_all();
                }
                if time("remote_tick", || self.remote_tick(now)) {
                    cx.request_redraw_all();
                }
                if self.marks_flush_at.is_some_and(|at| at <= now) {
                    time("save_marks", || self.save_marks_soon());
                    if self.info.is_some() {
                        cx.request_redraw_all();
                    }
                }
                if self.feed_poll.is_some_and(|t| t <= now) {
                    self.feed_poll = None;
                    time("take_workers", || self.take_workers());
                    if cx.window().is_minimized() != Some(true)
                        && (time("poll_details", || self.poll_details()) | time("poll_workers", || self.poll_workers()))
                    {
                        self.feed_poll = Some(now + crate::view::reader::POLL);
                    }
                }
                if self.next_poll.is_some_and(|t| t <= now) {
                    // A new or forked tab still needs its verified transcript identity while minimized.
                    if cx.window().is_minimized() == Some(true)
                        && !self.tabs.list.iter().any(|tab| tab.pane.is_some() && tab.term.running())
                        && !self.pending_external_ownership()
                    {
                        self.next_poll = None;
                    } else {
                        time("poll_running", || self.poll_running());
                        time("recount_if_due", || self.recount_if_due(now));
                        if time("check_workers_folder", || self.check_workers_folder()) {
                            cx.request_redraw_all();
                        }
                        time("poll_workers", || self.poll_workers());
                        if time("check_copy_deletes", || self.check_copy_deletes(now)) {
                            cx.request_redraw_all();
                        }
                        self.next_poll = Some(now + POLL);
                    }
                }
                time("timers", || self.timers(cx));
                return;
            }
            Event::CloseRequested => self.request_window_close(cx),
            _ => {}
        }
        if self.exit_if_requested(cx) {
            return;
        }
        use crate::keytrace::time;
        time("take_launch_profiles", || self.take_launch_profiles(cx.now()));
        time("restore", || self.restore_tabs_if_always(cx.now()));
        // A New session asked for during Claude Code's update check, once nothing is over the window.
        self.cc_after_event(cx.now());
        self.release_held_handovers(cx);
        // A sleeping tab this event showed wakes before the frame (`tab_memory`).
        time("wake_wanted", || self.wake_wanted(cx.now()));
        // A key that only typed text is saved by the check below, on its own thread: since 0.1.10
        // every key wrote and flushed the saved tabs (its draft changed) before it was drawn.
        if checkpoint && tabs_before.is_none_or(|before| before != self.tab_ids()) {
            time("checkpoint", || self.checkpoint_input(cx.now()));
        }
        // Input can open, close, move or split a tab, or move the window: the saved tabs and
        // window.ini follow shortly after.
        self.autosave_soon(cx.now());
        if typed {
            self.typing.last_key = Some(cx.now());
            windowlook::apply(self, cx);
            // The attention and usage checks, a held handover and the session tick run at the
            // wake after the frame (the Wake event runs them all).
            self.defer_tick(cx, false);
            match self.typing.frame {
                crate::typing::KeyFrame::All => cx.request_redraw_all(),
                crate::typing::KeyFrame::Terminal => cx.request_redraw(self.term_region),
                crate::typing::KeyFrame::Field => match self.chat_field_rect() {
                    Some(field) => {
                        self.typing.field = Some(field);
                        cx.request_redraw(field);
                    }
                    None => cx.request_redraw_all(),
                },
            }
            self.timers(cx);
            return;
        }
        // A written handover waits for whatever modal thing this event may have closed.
        time("handover", || self.open_finished_handover(cx.now()));
        time("attention", || self.attention_tick(cx));
        time("usage_warn", || self.usage_warning_tick(cx.now()));
        time("look", || windowlook::apply(self, cx));
        // What the frame used to run first: Chat's gate and the Session view see the input
        // before it is drawn (a send from Enter goes now, not at the next wake).
        time("session_tick", || self.session_tick(cx, false));
        cx.request_redraw_all();
        time("timers", || self.timers(cx));
    }

    fn handle_raw(&mut self, cx: &mut Cx<'_, Msg>, event: &winit::event::WindowEvent) {
        if let winit::event::WindowEvent::KeyboardInput { event, is_synthetic: false, .. } = event {
            self.oc_history.physical_key(event.physical_key, event.state.is_pressed(), event.repeat);
        }
        // The host reduces only key presses; a held Space's peek ends on its release.
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && event.state == winit::event::ElementState::Released
            && (event.physical_key == winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Space)
                || event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Space))
            && self.space_released()
        {
            self.refresh_pointer(cx);
            self.session_tick(cx, false);
            cx.request_redraw_all();
        }
        // The row menu's open entries follow Shift live (`row_menu_shift`).
        if let winit::event::WindowEvent::ModifiersChanged(m) = event
            && matches!(self.menu, Some((MenuKind::Row, _)))
        {
            self.row_menu_shift(m.state().shift_key());
            cx.request_redraw_all();
        }
        if matches!(event, winit::event::WindowEvent::Moved(_)) {
            self.capture_window(cx);
            self.autosave_soon(cx.now());
        }
    }

    fn handle_message(&mut self, cx: &mut Cx<'_, Msg>, m: Msg) {
        // A finished job can open a tab or learn a tab's session (the running poll does); terminal
        // output and the clipboard cannot, and the slow check covers what else comes.
        if !matches!(m, Msg::Term | Msg::Stream | Msg::ChatClipboard | Msg::OpenCode) {
            self.autosave_soon(cx.now());
        }
        // These tick themselves (the terminal's, the Session view's and the clipboard's wakes) or,
        // for a worker's wake, when it changed something; every other message is followed by a
        // frame, and the tick that a frame used to run comes here instead.
        let tick =
            !matches!(m, Msg::Term | Msg::Stream | Msg::SessionView | Msg::ChatClipboard | Msg::Woke | Msg::OpenCode);
        match m {
            Msg::Woke => {
                use crate::keytrace::time;
                let changed = time("take_switch_update", || self.take_switch_update(cx.now()))
                    | time("collect_config", || self.collect_config())
                    | time("remote_tick", || self.remote_tick(cx.now()))
                    | time("take_jobs", || self.take_jobs())
                    | time("take_launch_profiles", || self.take_launch_profiles(cx.now()))
                    | time("take_workers", || self.take_workers())
                    | time("take_usage_jobs", || self.take_usage_jobs(cx.now()))
                    | time("take_desktop_job", || self.take_desktop_job(cx.now()))
                    | time("take_welcome_job", || self.take_welcome_job())
                    | time("take_helper_probe", || self.take_helper_probe())
                    | time("take_worker_tests", || self.take_worker_tests())
                    | time("take_compact_jobs", || self.take_compact_jobs())
                    | time("take_background_handovers", || self.take_background_handovers())
                    | time("autosave_collect", || self.autosave_collect(cx.now()))
                    | time("collect_marks", || self.collect_marks())
                    | time("take_opencode_job", || self.take_opencode_job(cx.now()))
                    | time("take_new_session_job", || self.take_new_session_job(cx.now()))
                    | time("take_codex_openings", || self.take_codex_openings(cx.now()))
                    | time("take_duplicates_jobs", || self.take_duplicates_jobs(cx.now()))
                    | time("take_housekeeping_jobs", || self.take_housekeeping_jobs(cx.now()))
                    | time("take_delete_jobs", || self.take_delete_jobs(cx.now()))
                    | time("take_claude_code_jobs", || crate::dialogs::take_claude_code_jobs(self))
                    | time("take_native_handovers", || self.take_native_handovers())
                    | time("take_native_open_jobs", || self.take_native_open_jobs(cx.now()))
                    | time("take_native_model_refreshes", || self.take_native_model_refreshes(cx.now()))
                    | time("cc_update_tick", || self.cc_update_tick(cx.now()))
                    | time("cc_after_event", || self.cc_after_event(cx.now()))
                    | time("shell_open_failures", || self.shell_open_failures());
                let changed = changed | time("open_finished_handover", || self.open_finished_handover(cx.now()));
                time("release_held", || self.release_held_handovers(cx));
                time("handover_attention", || self.handover_attention(cx));
                let changed = changed
                    | time("restore_tabs_if_always", || self.restore_tabs_if_always(cx.now()))
                    | time("wake_wanted", || self.wake_wanted(cx.now()));
                let changed = changed | time("offer_unopened_handovers", || self.offer_unopened_handovers(cx.now()));
                time("attention_tick", || self.attention_tick(cx));
                time("auto_handover_tick", || self.auto_handover_tick(cx));
                time("usage_warning_tick", || self.usage_warning_tick(cx.now()));
                if self.exit_if_requested(cx) {
                    return;
                }
                if changed {
                    time("session_tick", || self.session_tick(cx, false));
                    cx.request_redraw_all();
                }
                time("timers", || self.timers(cx));
            }
            Msg::Term => self.term_woke(cx),
            Msg::Stream => self.stream_woke(cx),
            Msg::OpenCode => self.opencode_chat_woke(cx),
            Msg::Tray(event) => {
                self.sync_usage_setting();
                self.tray_event(cx, event);
                if !self.exit_if_requested(cx) {
                    self.timers(cx);
                }
            }
            Msg::MenuBar(command) => {
                self.menu_bar_command(cx, command);
                if !self.exit_if_requested(cx) {
                    self.timers(cx);
                }
                cx.request_redraw_all();
            }
            Msg::SessionView => self.session_ready(cx),
            Msg::ChatClipboard => {
                self.chat_clipboard_tick(cx);
                self.chat_input_tick(cx);
            }
            Msg::ThemeFile(result) => {
                self.theme_file(result);
                cx.request_redraw_all();
            }
            // The ticket claims the request (`Held::arrive`); a request the pipe thread already
            // gave up on, having told the caller it was not opened, is not acted on. While Claude
            // Code's installer changes the program, it waits.
            Msg::Handover(request, reply, ticket) => {
                let holding = self.cc_update.changes_program();
                if let Some((request, reply)) = self.compact.held.arrive((request, reply), ticket, holding) {
                    self.answer_handover(cx, request, reply);
                }
            }
            Msg::HandoverCompact(probe, reply, ticket) => {
                if ticket.take() {
                    self.answer_handover_compact(cx, *probe, reply);
                }
            }
            Msg::HandoverNotice(notice) => {
                let text = match notice {
                    crate::compact_cli::Notice::Failed(text) => {
                        self.error("Could not open handover", text.clone());
                        text
                    }
                    crate::compact_cli::Notice::Note(text) => {
                        self.note("Handover opened", text.clone());
                        text
                    }
                };
                self.external_handover_attention(cx, &text);
                cx.request_redraw_all();
                self.timers(cx);
            }
            Msg::ArchiveReportSaved(result) => {
                self.report_saved(result);
                cx.request_redraw_all();
            }
            Msg::FolderPicked(folder) => {
                self.new_session_folder_picked(&folder);
                self.import_folder_picked(&folder);
                cx.request_redraw_all();
            }
            Msg::AutoWritableFolderPicked(folder) => {
                self.add_auto_writable_folder(&folder);
                crate::dialogs::refresh_native_page(self);
                cx.request_redraw_all();
            }
            Msg::SessionFolderPicked(id, folder, then) => {
                self.session_folder_picked(cx.now(), id, folder, then);
                cx.request_redraw_all();
            }
            Msg::OpenSettled(intent) => {
                self.open_settled(cx.now(), intent);
                cx.request_redraw_all();
            }
            Msg::Housekeeping(update) => {
                self.housekeeping_update(*update);
                cx.request_redraw_all();
            }
            Msg::HousekeepingCopied { generation, result } => {
                self.housekeeping_copied(generation, result);
                cx.request_redraw_all();
            }
            Msg::BranchWritten(job, written) => {
                self.branch_jobs -= 1;
                self.branch_written(cx.now(), *job, written);
                cx.request_redraw_all();
            }
            Msg::AttachPictures(id, files, chat) => {
                if chat {
                    self.chat_attach(id, &files);
                    cx.request_redraw_all();
                } else if self.paste_paths(id, &files) {
                    cx.request_redraw_all();
                }
            }
        }
        if tick && !self.quit {
            self.session_tick(cx, false);
        }
    }
}

/// What stopped the exit's saves: the close does not go on.
pub(crate) enum ExitStop {
    NativeHistory(String),
    Key(String),
    Handover(String),
    Window(claude_switch_core::Refusal),
    Tabs(claude_switch_core::Refusal),
}

impl AppState {
    fn exit_if_requested(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        if !self.quit {
            return false;
        }
        if self.switch_update.restarting {
            if let Err(why) = self.switch_restart_allowed() {
                self.switch_update.restarting = false;
                self.quit = false;
                self.toast(why, cx.now());
                cx.request_redraw_all();
                return true;
            }
            self.finish_exit(cx);
            return true;
        }
        if self.switch_update.applying() {
            return true;
        }
        if self.opencode.restart_pending() {
            return true;
        }
        if self.cancel_compact_work() {
            return true;
        }
        if let Some(job) = &self.desktop_job {
            job.cancel();
            if job.running() {
                return true;
            }
        }
        if let Some(job) = &self.naming_job {
            job.cancel();
            if job.running() {
                return true;
            }
        }
        for opening in &self.codex_openings {
            opening.job.cancel();
        }
        self.duplicates.cancel_scan();
        if self.duplicates.changing() | self.housekeeping_holds_close(cx.now()) {
            return true;
        }
        self.finish_exit(cx);
        true
    }

    fn capture_window(&mut self, cx: &Cx<'_, Msg>) {
        if !self.source.is_demo()
            && let Some(place) = winfile::capture(cx.window())
        {
            self.win_file.place = Some(place);
        }
    }

    /// The exit's writes, in their order: `window.ini`, then (a second window first takes the
    /// first window's place when its channel can be claimed) the saved tabs. Each is tried once
    /// per close: after a failure the next close skips it, as its message says.
    pub(crate) fn exit_saves(&mut self) -> Result<(), ExitStop> {
        for tab in &self.tabs.list {
            self.flush_native_history(tab.id).map_err(ExitStop::NativeHistory)?;
        }
        self.keep_finished_auto_on_exit();
        if let crate::source::Source::Real(roots) = &self.source {
            while let Some((id, text)) = self.compact.unsaved.last() {
                claude_switch_core::compact::save_unopened(roots, id, text)
                    .map_err(|e| ExitStop::Handover(e.to_string()))?;
                self.compact.unsaved.pop();
            }
            for job in self.tabs.list.iter_mut().filter_map(|t| t.in_place.as_mut()) {
                if job.pending_auto.as_ref().is_some_and(|p| p.current()) {
                    job.save_auto(roots).map_err(ExitStop::Handover)?;
                }
            }
        }
        if self.restore.second_window && !self.source.is_demo() {
            self.claim_first_window();
        }
        let restarting = self.switch_update.restarting;
        if (restarting || !self.restore.window_save_failed)
            && let Err(error) = self.write_window()
        {
            self.restore.window_save_failed = true;
            return Err(ExitStop::Window(error));
        }
        // The first window has gone if its channel can be claimed: this one is then the last to
        // close and its tabs are the ones to restore. Should the exit stop below, it serves the
        // channel like a first window.
        if (restarting || !self.restore.save_failed)
            && let Err(error) = self.save_tab_restore()
        {
            self.restore.save_failed = true;
            return Err(ExitStop::Tabs(error));
        }
        if (self.restore.second_window || self.autosave.unread || self.autosave.blocked || self.restore.save_failed)
            && self.win_file.restore_tabs != crate::winfile::RestoreTabs::Never
            && let Err(error) = self.flush_private_tabs()
        {
            // Refuse the first failed private write as well, even if the main file was unread.
            if !self.restore.private_save_failed {
                self.restore.private_save_failed = true;
                return Err(ExitStop::Tabs(error));
            }
        }
        Ok(())
    }

    /// Says why the window did not close, also over Settings.
    fn say_why_open(&mut self, stop: ExitStop, restarting: bool) {
        let (title, text) = match stop {
            ExitStop::NativeHistory(error) | ExitStop::Key(error) => ("The window was not closed", error),
            ExitStop::Handover(error) => ("Could not keep the automatic handover", error),
            ExitStop::Window(error) | ExitStop::Tabs(error) if restarting => {
                ("Could not save before restarting", error.to_string())
            }
            ExitStop::Window(error) => {
                ("Could not save window settings", format!("{error} Close again to exit without saving them."))
            }
            ExitStop::Tabs(error) => {
                ("Could not save terminal tabs", format!("{error} Close again to leave the saved snapshot unchanged."))
            }
        };
        self.error(title, text);
        self.info_over_dialog.title = Some(title);
    }

    fn finish_exit(&mut self, cx: &mut Cx<'_, Msg>) {
        // Saves still under way on the writer thread land first, in their order.
        self.drain_config();
        let keys = crate::dialogs::finish_key_jobs(self).map_err(ExitStop::Key);
        self.drain_marks();
        self.drain_config();
        if self.marks_flush_at.is_some() {
            self.save_marks();
        }
        self.capture_window(cx);
        if let Err(stop) = keys.and_then(|()| self.exit_saves()) {
            self.quit = false;
            self.park_cancelled_codex_reviews(cx.now());
            let restarting = std::mem::take(&mut self.switch_update.restarting);
            self.say_why_open(stop, restarting);
            cx.request_redraw_all();
            return;
        }
        if !self.finish_chat_clipboard() {
            self.quit = false;
            self.park_cancelled_codex_reviews(cx.now());
            self.switch_update.restarting = false;
            self.error(
                "Chat could not put your clipboard back",
                "Close again to exit. The clipboard may still contain a staged picture or only part of its earlier contents."
                    .into(),
            );
            cx.request_redraw_all();
            return;
        }
        self.remote.stop();
        let restarting = std::mem::take(&mut self.switch_update.restarting);
        if restarting {
            let forced_dark = self.forced_dark;
            // The marker first: no other window takes the saved rows before the new process.
            let result = self.mark_restart_pending().and_then(|()| {
                self.switch_update.ready_target().map_or_else(
                    || Err(std::io::Error::other("The updated executable is missing.")),
                    |target| crate::switch_update::restart_command(target, forced_dark).spawn().map(drop),
                )
            });
            if let Err(error) = result {
                if let Some(file) = self.source.window_file() {
                    crate::resume_tabs::restart::clear(&file.with_file_name("terminal-tabs.json"));
                }
                self.quit = false;
                self.park_cancelled_codex_reviews(cx.now());
                self.configure_remote();
                self.error("Could not restart Claude Switch", error.to_string());
                cx.request_redraw_all();
                return;
            }
        }
        // The OpenCode server this process started goes when the last window quits (not for an
        // update restart, nor while another window may use it); `main` stops it, bounded, once
        // the window has gone (docs/OPENCODE-CHAT.md, "Decisions", item 8).
        if !restarting && self.last_switch_window() {
            crate::opencode_chat::link::exit::arm();
        }
        self.autosave_closed();
        // Every JSON tab's Claude Code ends as a closed tab's does (the user confirmed "Its program
        // ends"); `main` waits for that, the window gone, before Switch's process goes.
        for tab in &mut self.tabs.list {
            if let Some(st) = tab.stream.as_mut() {
                st.end();
            }
        }
        self.close_all_native_tabs();
        // Handovers left unopened are no longer this window's: the next start offers them.
        if let crate::source::Source::Real(roots) = &self.source {
            claude_switch_core::compact::release_owner(roots);
        }
        // Nothing handed to the writer thread is left behind when the process ends.
        crate::save_queue::flush();
        cx.exit();
    }

    /// Opens a request from the handover channel, its ticket taken, and answers the caller.
    fn answer_handover(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        request: Box<crate::compact_cli::Loaded>,
        reply: crate::compact_dialog::PipeReply,
    ) {
        let result = self.handover_requested(*request);
        match &result {
            Ok(crate::handover_pipe::Outcome::NewTab) => {
                self.external_handover_attention(cx, "A handover opened in a new tab.");
            }
            Ok(crate::handover_pipe::Outcome::Compacting) => {
                self.external_handover_attention(cx, "Compaction started in its tab.");
            }
            Ok(_) => self.external_handover_attention(cx, "A handover started in its tab."),
            Err(e) => self.external_handover_attention(cx, e),
        }
        let _ = reply.send(result);
        cx.request_redraw_all();
        self.timers(cx);
    }

    fn answer_handover_compact(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        probe: crate::compact_cli::CompactProbe,
        reply: crate::compact_dialog::PipeReply,
    ) {
        let result = self.handover_compact_requested(probe);
        match &result {
            Ok(crate::handover_pipe::Outcome::Compacting) => {
                self.external_handover_attention(cx, "Compaction started in its tab.");
            }
            Ok(crate::handover_pipe::Outcome::UseSummary) => {}
            Ok(_) => {}
            Err(e) => self.external_handover_attention(cx, e),
        }
        let _ = reply.send(result);
        cx.request_redraw_all();
        self.timers(cx);
    }

    /// The requests held while Claude Code's installer ran, once it has ended.
    fn release_held_handovers(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.compact.held.is_empty() {
            return;
        }
        let holding = self.cc_update.changes_program();
        for (request, reply) in self.compact.held.release(holding) {
            self.answer_handover(cx, request, reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::Gfx;

    /// Settings covers the bars below the title, also in the smallest window: the reason why the
    /// window did not close is drawn over it, and can be closed there. Other messages stay below.
    #[test]
    fn why_the_window_did_not_close_is_seen_and_closed_over_settings() {
        let shots = std::env::var_os("CS_CLOSE_SHOTS").map(std::path::PathBuf::from);
        for (dark, w, h) in [(true, 760.0, 480.0), (false, 1280.0, 800.0)] {
            let mut st = AppState::new(crate::source::Source::Demo, Some(dark), Default::default());
            st.dialog = Some(dialogs::settings_page(&mut st, Some(dialogs::NATIVE_AGENT)));
            let (mut gfx, mut anim) = (Gfx::new(), mdshared_ui::anim::Animator::new());
            let mut frame = |st: &mut AppState| {
                let mut bmp = Bitmap::new(w as u32, h as u32);
                let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                p.fill(Rect::new(0.0, 0.0, w, h), st.pal().page);
                anim.begin_frame(Instant::now());
                topbar::draw_below_title_with(st, &mut anim, &mut p, w);
                dialogs::draw_with(st, &mut anim, Instant::now(), &mut p, Rect::new(0.0, 0.0, w, h), 1.0);

                let below = p.bmp.pixels.clone();
                topbar::draw_info_over_dialog(st, &mut p, w);
                let over = p.bmp.pixels != below;
                (bmp, over)
            };
            st.error("The settings were not saved", "Another message.".into());
            assert!(!frame(&mut st).1, "only that one is drawn over Settings");
            st.say_why_open(ExitStop::Key("The key store is busy. Close again to exit without it.".into()), false);
            let (bmp, over) = frame(&mut st);
            assert!(over);
            if let Some(dir) = &shots {
                bmp.write_png(&dir.join(format!("close-over-settings-{w}.png"))).unwrap();
            }
            let bar = st.info_over_dialog_rects().0;
            assert!(bar.y >= TITLE_H && bar.bottom() < h / 2.0 && bar.w > w * 0.9);
            let click = |st: &mut AppState, x: f32, y: f32| {
                let button = Button::Left;
                st.offscreen_mouse((w, h), Event::Press { x, y, button, clicks: 1 });
                st.offscreen_mouse((w, h), Event::Release { x, y, button });
            };
            click(&mut st, bar.x + 40.0, bar.cy());
            assert!(st.info.is_some(), "a press on its text does nothing, here or below");
            let close = st.info_over_dialog_rects().1;
            click(&mut st, close.cx(), close.cy());
            assert!(st.info.is_none() && matches!(st.dialog, Some(Dialog::Settings(_))), "Settings stays");
            assert!(!frame(&mut st).1);
        }
    }
}
