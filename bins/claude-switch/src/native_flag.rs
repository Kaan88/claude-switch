//! `--native-agent`: shows the native agent's Settings page and menu entry while the tab is being
//! built (docs/NATIVE-AGENT-PLAN.md, D9). Set once at start, read wherever a page or menu is built.
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

pub fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}
