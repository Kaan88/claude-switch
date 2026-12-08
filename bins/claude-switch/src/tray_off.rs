//! The notification area off this platform: no icon, no balloons, no menu. Phase P2 of the Linux
//! port (docs/LINUX-PORT.md) puts a StatusNotifierItem here. `enabled` stays false, so the app
//! never hides its window to a tray it does not have.

use std::time::Instant;

use winit::window::Window;

#[derive(Clone, Copy)]
#[allow(dead_code)] // Only the Windows tray sends these.
pub enum Event {
    Menu(Option<(i32, i32)>),
    Open,
    BalloonClick,
    BalloonDone,
    ExplorerRestarted,
}

#[derive(Default)]
pub struct Tray;

impl Tray {
    pub fn attach(&mut self, _window: &Window, _send: impl Fn(Event) + 'static) {}

    pub fn enabled(&self) -> bool {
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

    pub fn menu(&self, _at: Option<(i32, i32)>, _labels: &[String]) -> Option<usize> {
        None
    }
}

pub fn flash(window: &Window) {
    window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
}

pub fn show(window: &Window) {
    window.set_visible(true);
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
    window.focus_window();
}
