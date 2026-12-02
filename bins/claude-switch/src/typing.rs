//! A typed key's own path comes first (owner, 2026-12-02: "text input must be smooth, always").
//! A key does the input work (the key itself, the caret, the redraw of what it typed into) and
//! nothing else before its frame. The rest that input used to run at once, Chat's gate and the
//! Session view's tick, the attention and usage checks, the saved tabs' checkpoint, waits for a
//! wake that comes after the frame (the window draws before the event loop waits again), and is
//! coalesced while keys keep coming: at most one tick every [`TYPING_GAP`] while typing.
//! Terminal output that echoes a key draws its rows first and ticks the same way.

use std::time::{Duration, Instant};

use mdshared_ui::gfx::Rect;
use mdshared_ui::host::Cx;

use crate::state::{AppState, Msg};

/// How long after a key the window counts as being typed in.
pub const TYPING: Duration = Duration::from_millis(400);
/// The least time between two ticks while typing. An Enter that sends waits at most this long
/// for the gate; a tick that comes from anything else than typing is not held back.
pub const TYPING_GAP: Duration = Duration::from_millis(100);

/// What the key being handled changed on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyFrame {
    /// Anything: the whole window is drawn, as before.
    #[default]
    All,
    /// Only bytes for the terminal: its region is drawn (its echo draws the rows it changes).
    Terminal,
    /// Only Chat's message box text changed (typed, deleted, the caret or the selection moved):
    /// its text field is drawn alone, when the frame finds the box as the last full frame left
    /// it (`view::chat::paint`, `draw_chat_field`), else the whole window.
    Field,
}

#[derive(Default)]
pub struct Typing {
    /// When the put-off tick is due, and whether terminal output of the tab shown came meanwhile.
    due: Option<Instant>,
    output: bool,
    /// The newest key, and the newest tick.
    pub last_key: Option<Instant>,
    pub last_tick: Option<Instant>,
    pub frame: KeyFrame,
    /// The text field a field-only frame was asked for; the next frame takes it.
    pub field: Option<Rect>,
}

impl Typing {
    pub fn recent(&self, now: Instant) -> bool {
        self.last_key.is_some_and(|at| now.saturating_duration_since(at) < TYPING)
    }

    /// When a tick asked for now may run: now, or while typing no sooner than [`TYPING_GAP`] after
    /// the last one.
    pub fn tick_at(&self, now: Instant) -> Instant {
        match self.last_tick {
            Some(last) if self.recent(now) => (last + TYPING_GAP).max(now),
            _ => now,
        }
    }

    /// Puts off a tick until `at` (the earlier of two asks wins; output is kept).
    pub fn defer(&mut self, at: Instant, output: bool) {
        self.due = Some(self.due.map_or(at, |due| due.min(at)));
        self.output |= output;
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// The put-off tick when it is due: whether output came for it. Taken once.
    pub fn take(&mut self, now: Instant) -> Option<bool> {
        if self.due.is_some_and(|due| due <= now) {
            self.due = None;
            return Some(std::mem::take(&mut self.output));
        }
        None
    }
}

impl AppState {
    /// The session tick, after the frame this event leads to (see the module's comment).
    pub fn defer_tick(&mut self, cx: &mut Cx<'_, Msg>, output: bool) {
        let at = self.typing.tick_at(cx.now());
        self.typing.defer(at, output);
        cx.wake_at(at);
    }

    /// The ids of the tabs, in order: a key that changed them checkpoints the saved tabs at once.
    pub fn tab_ids(&self) -> Vec<u64> {
        self.tabs.list.iter().map(|tab| tab.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tick_waits_for_the_gap_only_while_typing() {
        let now = Instant::now();
        let mut t = Typing { last_tick: Some(now), ..Typing::default() };
        // Not typing: at once, whenever the last tick was.
        assert_eq!(t.tick_at(now), now);
        t.last_key = Some(now);
        assert_eq!(t.tick_at(now), now + TYPING_GAP);
        assert_eq!(t.tick_at(now + Duration::from_millis(250)), now + Duration::from_millis(250));
        // Typing stopped: no wait.
        assert_eq!(t.tick_at(now + TYPING), now + TYPING);
    }

    #[test]
    fn a_put_off_tick_is_taken_once_with_the_output_it_collected() {
        let now = Instant::now();
        let mut t = Typing::default();
        t.defer(now + TYPING_GAP, true);
        t.defer(now + Duration::from_millis(50), false);
        assert_eq!(t.due(), Some(now + Duration::from_millis(50)));
        assert_eq!(t.take(now), None);
        assert_eq!(t.take(now + Duration::from_millis(50)), Some(true));
        assert_eq!(t.take(now + TYPING_GAP), None);
    }
}
