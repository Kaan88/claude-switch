//! The notification area off this platform: no icon, no balloons, no menu. Linux has its own
//! (`tray_linux.rs`, also used on macOS); this is for the other Unix systems. `enabled` stays false, so the app
//! never hides its window to a tray it does not have.

use std::time::Instant;

use winit::window::Window;

pub use crate::tray_menu::Event;

#[derive(Default)]
pub struct Tray;

impl Tray {
    pub fn attach(&mut self, _window: &Window, _send: impl Fn(Event) + 'static) {}

    pub fn enabled(&self) -> bool {
        false
    }

    pub fn pending(&self) -> bool {
        false
    }

    pub fn sync(&mut self, _enabled: bool, _tip: String, _force: bool) {}

    pub fn explorer_restarted(&mut self) {}

    pub fn notice(&mut self, _title: &str, _text: &str, _tab: Option<u64>) -> bool {
        false
    }

    pub fn usage_notice(&mut self, _title: &str, _text: &str) -> bool {
        false
    }

    pub fn stuck_wake(&self) -> Option<Instant> {
        None
    }

    pub fn discard_usage_notices(&mut self) {}

    pub fn balloon_done(&mut self) -> Option<Option<u64>> {
        None
    }

    pub fn set_menu(&mut self, _entries: Vec<(crate::tray_menu::Choice, String)>) {}

    pub fn events(&mut self) -> Vec<Event> {
        Vec::new()
    }

    pub fn menu(&self, _at: Option<(i32, i32)>, _labels: &[String]) -> Option<usize> {
        None
    }
}

pub fn flash(window: &Window) {
    window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
}

pub fn flash_signals(_window: &Window) -> bool {
    true
}

pub fn hide(window: &Window) -> bool {
    window.set_visible(false);
    true
}

pub fn show(window: &Window) {
    window.set_visible(true);
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
    window.focus_window();
}
