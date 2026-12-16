//! Composes the app frame back to front.

use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::Cx;
use mdshared_ui::splitter::{self, Axis};

use crate::state::{AppState, Focus, Msg, Target};
use crate::topbar::{self, Bar};
use crate::{details, list, windowlook};

pub fn draw(st: &mut AppState, cx: &mut Cx<'_, Msg>, p: &mut Painter) {
    st.sync_usage_setting();
    st.mask_covered_hover(cx.now());
    let pal = *st.pal();
    let (w, h) = cx.size();
    let window = Rect::new(0.0, 0.0, w, h);
    st.hits.clear();
    p.fill(window, pal.page);

    let search_focus = cx.focused()
        && st.focus == Focus::Search
        && st.dialog.is_none()
        && st.palette.is_none()
        && !st.terminal_shown()
        && !st.tabs.workers_shown();
    let caret_on = st.search.blink_caret(cx.anim(), "search", st.blink, search_focus);
    if search_focus && st.blink.is_some() && cx.anim().animates() {
        cx.animating(Bar::layout(w).search);
    }
    let max = topbar::draw(st, p, w, cx.maximized(), search_focus, caret_on);
    cx.frost(p, Bar::layout(w).row);
    cx.set_maximize_button(max);
    let top = topbar::draw_below_title(st, cx, p, w);
    let top = st.draw_tab_restore(p, top, w);
    let top = st.draw_cc_update_bar(p, top, w, cx.now());
    let top = st.draw_idle_handover_bar(p, top, w, cx.now());
    st.main_top = top;

    let area = Rect::new(0.0, top, w, (h - top).max(0.0));
    let term_area = if st.opencode_chat_active() { Rect::default() } else { st.layout_session_view(area) };
    if !st.tabs.is_empty() {
        st.layout_terminals(term_area, area, cx.scale());
    }
    if st.terminal_shown() {
        if st.opencode_chat_active() {
            st.draw_opencode_chat(cx, p, area, &pal);
        } else if st.chat_active() {
            st.draw_chat(cx, p, area, &pal);
            if term_area.h > 0.0 {
                st.draw_terminal(cx, p, term_area);
            }
        } else {
            st.draw_terminal(cx, p, term_area);
            st.draw_session_view(cx, p, area, &pal);
        }
    } else if st.tabs.workers_shown() {
        crate::workers_tab::draw(st, p, area);
        let at = *st.feed_poll.get_or_insert(cx.now() + crate::workers_tab::POLL);
        cx.wake_at(at);
    } else {
        let rects = st.splitter.rects(area, Axis::Horizontal);
        list::draw(st, cx, p, rects.0);
        details::draw(st, p, rects.2);
        if let Some(reader) = st.shown_reader() {
            let deadline = reader.scroll_deadline();
            let at = *st.feed_poll.get_or_insert(cx.now() + crate::view::reader::POLL);
            cx.wake_at(at);
            if let Some(at) = deadline {
                cx.wake_at(at);
            }
        }
        let (x, y) = st.background_pointer();
        let hot = st.splitter.hit(area, Axis::Horizontal, x, y);
        splitter::draw(p, &pal, rects, Axis::Horizontal, hot);
        st.hits.push((rects.1, Target::Splitter));
    }

    crate::resume_tabs::draw_toasts(st, cx, p, window);
    list::draw_undo(st, p, window);
    // A dialog's tooltip is drawn above the dialog, with the overlays.
    if st.dialog.is_none() {
        windowlook::draw_tip(st, p, window);
    }
    st.draw_session_overlay(p, &pal, window);
    windowlook::draw_overlays(st, cx, p, window);
    st.opencode_ime_after_draw();
    st.sync_opencode_ime_transition(cx);
    if st.terminal_shown() && st.opencode_chat_active() && st.nothing_over() && !st.picture_overlay() {
        st.opencode_ime_managed = true;
        cx.set_ime_focus(st.opencode_chat_ime_caret());
    } else if st.opencode_ime_managed {
        // Keep IME commits enabled for Claude's Chat, terminals, search and dialogs once managed.
        cx.set_ime_focus(st.chat_field_rect().or(Some(Rect::new(0.0, 0.0, 1.0, 1.0))));
    }
    st.usage.repaint_at = if st.config.show_usage
        && (st.usage.popup.open || matches!(st.dialog, Some(crate::dialogs::Dialog::Accounts { .. })))
    {
        let now = cx.now();
        let at = *st.usage.repaint_at.get_or_insert(now + std::time::Duration::from_secs(5));
        cx.wake_at(at);
        Some(at)
    } else {
        None
    };
}
