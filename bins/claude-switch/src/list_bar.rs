//! The session list's scrollbar under the mouse: it widens while the pointer is over it, the thumb
//! is held where it was taken, the track pages once and again while held (toolkit
//! `scroll::BarPointer`, as the folder list's).

use mdshared_ui::scroll::{BarPointer, Bars};
use mdshared_ui::viewport::Viewport;
use std::time::Instant;

use crate::state::AppState;

impl AppState {
    /// Runs `f` on the bar with the list's viewport and keeps the offset it leaves.
    fn with_list_bar<R>(&mut self, f: impl FnOnce(&mut BarPointer, &mut Viewport, Bars) -> R) -> R {
        let mut vp = Viewport {
            content: (0.0, self.sections.content()),
            view: (0.0, f64::from(self.sections.view)),
            offset: (0.0, self.sections.scroll),
        };
        let out = f(&mut self.list_bar, &mut vp, (self.list_scroll_track, None));
        self.sections.scroll = self.sections.clamp_scroll(vp.offset.1);
        out
    }

    /// A press on the list's scrollbar; true when the bar took it.
    pub(crate) fn list_bar_press(&mut self, x: f32, y: f32, now: Instant) -> bool {
        self.list_scroll_track.is_some_and(|(track, _)| track.contains(x, y))
            && self.with_list_bar(|bar, vp, bars| bar.press(vp, bars, x, y, now).over)
    }

    /// The pointer moved while the bar holds a press: `Some(true)`, the thumb follows it.
    pub(crate) fn list_bar_drag(&mut self, x: f32, y: f32) -> Option<bool> {
        self.list_bar.held()?;
        let _ = self.with_list_bar(|bar, vp, bars| bar.pointer_move(vp, bars, x, y));
        Some(true)
    }

    /// The pointer moved with nothing held: the bar widens while the pointer is over it, as the
    /// other scrollbars do. `front` is false while something is over the list (a dialog, a menu):
    /// the bar is then not hovered. True when that changed (draw again).
    pub(crate) fn list_bar_hover(&mut self, x: f32, y: f32, front: bool) -> bool {
        if self.list_bar.held().is_some() {
            return false;
        }
        if !front {
            return self.list_bar.leave();
        }
        self.with_list_bar(|bar, vp, bars| bar.pointer_move(vp, bars, x, y).changed)
    }

    /// Whether to draw the bar wide: hovered or held.
    pub(crate) fn list_bar_active(&self) -> bool {
        self.list_bar.active().0
    }

    /// The button went up; true when the bar held the press.
    pub(crate) fn list_bar_release(&mut self, x: f32, y: f32) -> bool {
        let held = self.list_bar.held().is_some();
        let _ = self.list_bar.release((self.list_scroll_track, None), x, y);
        held
    }

    /// The held track's next page, when due; true when the list moved.
    pub(crate) fn list_bar_tick(&mut self, now: Instant) -> bool {
        self.list_bar.deadline().is_some_and(|due| due <= now)
            && self.with_list_bar(|bar, vp, bars| bar.tick(vp, bars, now).scrolled)
    }
}

#[cfg(test)]
mod tests {
    use mdshared_ui::gfx::Rect;
    use mdshared_ui::sections::Sections;
    use std::time::Instant;

    fn app() -> crate::state::AppState {
        let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        st.sections = Sections::from_heights(100.0, [20.0; 50]);
        let (track, thumb) = st.sections.thumb(Rect::new(0.0, 0.0, 200.0, 100.0)).unwrap();
        st.list_scroll_track = Some((track, thumb));
        st
    }

    #[test]
    fn the_thumb_drags_the_list_and_the_track_pages() {
        let mut st = app();
        let (track, thumb) = st.list_scroll_track.unwrap();
        let (x, y) = (track.cx(), thumb.y + 2.0);
        assert!(st.list_bar_press(x, y, Instant::now()));
        assert_eq!(st.list_bar_drag(x, y + 30.0), Some(true));
        assert!(st.sections.scroll > 0.0);
        assert!(st.list_bar_release(x, y + 30.0));
        assert_eq!(st.list_bar_drag(x, y), None);

        let mut st = app();
        assert!(st.list_bar_press(x, track.bottom() - 1.0, Instant::now()));
        assert!(st.sections.scroll > 0.0);
        assert!(!st.list_bar_press(track.x - 20.0, 10.0, Instant::now()));
    }

    #[test]
    fn a_tab_switch_lets_go_of_the_lists_scrollbar_and_splitter() {
        use mdshared_ui::splitter::Axis;
        let mut st = app();
        let tab = crate::tabs::NewTab { label: "t".into(), color: [0; 3], account: None, session: None };
        let id = st.tabs.open_background(tab, crate::term::Term::empty((10, 3)));
        let (track, thumb) = st.list_scroll_track.unwrap();
        assert!(st.list_bar_press(track.cx(), thumb.cy(), Instant::now()));
        let area = Rect::new(0.0, 40.0, 1200.0, 600.0);
        let grip = st.splitter.rects(area, Axis::Horizontal).1;
        assert!(st.splitter.press(area, Axis::Horizontal, grip.cx(), grip.cy()));
        st.show_tab(id);
        assert!(st.list_bar.held().is_none(), "the scrollbar");
        assert!(!st.splitter.dragging(), "the splitter");
    }

    /// A button of Sessions or Workers held over Ctrl+Tab there and back does nothing when it is let
    /// go. One of the window, as the tab strip's, still does.
    #[test]
    fn a_tab_switch_lets_go_of_the_buttons_of_sessions_and_workers() {
        use crate::state::Target;
        use mdshared_ui::host::{Button, Event};
        for (from, target, kept) in [
            (crate::tabs::SESSIONS, Target::OpenCopy, false),
            (crate::tabs::SESSIONS, Target::WorkerCancel, false),
            (crate::tabs::SESSIONS, Target::MenuButton, true),
        ] {
            let mut st = app();
            let tab = crate::tabs::NewTab { label: "t".into(), color: [0; 3], account: None, session: None };
            let id = st.tabs.open_background(tab, crate::term::Term::empty((10, 3)));
            st.show_tab(from);
            st.list_scroll_track = None;
            let (x, y) = (900.0, 300.0);
            st.hits.push((Rect::new(x - 20.0, y - 10.0, 40.0, 20.0), target));
            let size = (1200.0, 700.0);
            st.offscreen_mouse(size, Event::Press { x, y, button: Button::Left, clicks: 1 });
            assert_eq!(st.pressed, Some(target));
            st.show_tab(id);
            st.show_tab(from);
            assert_eq!(st.pressed, kept.then_some(target));
            if !kept {
                // An action would come back from this as one to run, which it refuses.
                st.offscreen_mouse(size, Event::Release { x, y, button: Button::Left });
            }
        }
    }

    #[test]
    fn the_bar_widens_while_the_pointer_is_over_it_not_only_while_pressed() {
        let mut st = app();
        let (track, thumb) = st.list_scroll_track.unwrap();
        assert!(!st.list_bar_active());
        // Onto the thumb, then the track: wide, drawn again once.
        assert!(st.list_bar_hover(track.cx(), thumb.cy(), true));
        assert!(st.list_bar_active());
        assert!(!st.list_bar_hover(track.cx(), track.bottom() - 1.0, true), "still on the bar");
        assert!(st.list_bar_active());
        assert_eq!(st.sections.scroll, 0.0, "hovering scrolls nothing");
        // Off the bar, onto the rows: thin again.
        assert!(st.list_bar_hover(track.x - 20.0, thumb.cy(), true));
        assert!(!st.list_bar_active());
        // A dialog or menu over the list takes the hover away.
        assert!(st.list_bar_hover(track.cx(), thumb.cy(), true));
        assert!(st.list_bar_hover(track.cx(), thumb.cy(), false));
        assert!(!st.list_bar_active());
        // While the thumb is held the drag decides; the window losing the pointer ends the hover.
        assert!(st.list_bar_hover(track.cx(), thumb.cy(), true));
        assert!(st.list_bar_press(track.cx(), thumb.cy(), Instant::now()));
        assert!(!st.list_bar_hover(track.x - 20.0, thumb.cy(), true));
        assert!(st.list_bar_active(), "held");
        assert!(st.list_bar_release(track.x - 20.0, thumb.cy()));
        st.list_bar_hover(track.cx(), thumb.cy(), true);
        assert!(st.list_bar.leave() && !st.list_bar_active());
    }
}
