//! One `Msg::OpenCode` at a time. Every agent event wakes the window, up to a hundred times a
//! second while an answer streams, and each message makes the window drain every chat tab. While
//! one message already waits in the loop, another says nothing new: the drain takes everything
//! queued since. Nothing waits longer for it: a wake with no message waiting sends at once, and
//! the flag clears when the message is handled, before the drain reads anything, so an event that
//! arrives after that sends its own message (an empty drain at worst, never a lost one).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The window's `Msg::OpenCode`, one at a time. Clone it into every wake.
#[derive(Clone, Default)]
pub(crate) struct Once(Arc<AtomicBool>);

impl Once {
    /// Wakes the window through `send`, unless a message of its kind already waits there: false
    /// then, and when `send` could not (the loop has ended), which lets the next wake try again.
    pub(crate) fn post(&self, send: impl FnOnce() -> bool) -> bool {
        if self.0.swap(true, Ordering::AcqRel) {
            return false;
        }
        if send() {
            return true;
        }
        self.0.store(false, Ordering::Release);
        false
    }

    /// The message came: the next wake sends again.
    pub(crate) fn take(&self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Wakes that come while a message waits send nothing more; the drain that handles the
    /// message takes everything queued since, and the next wake sends again.
    #[test]
    fn wakes_join_into_one_message_until_it_is_handled() {
        let once = Once::default();
        let sent = AtomicUsize::new(0);
        let wake = |once: &Once| {
            once.post(|| {
                sent.fetch_add(1, Ordering::Relaxed);
                true
            })
        };
        assert!(wake(&once), "the first wake sends");
        assert!(!wake(&once) && !wake(&once), "more wakes while the message waits send nothing");
        assert_eq!(sent.load(Ordering::Relaxed), 1);
        once.take();
        assert!(wake(&once));
        assert_eq!(sent.load(Ordering::Relaxed), 2);
    }

    /// A message the loop could not take (it is ending) is not held back for good.
    #[test]
    fn a_message_the_loop_did_not_take_is_sent_again_by_the_next_wake() {
        let once = Once::default();
        assert!(!once.post(|| false));
        assert!(once.post(|| true));
    }

    /// Every clone is the same flag: a wake made by any tab's pane and the window's handler agree.
    #[test]
    fn clones_share_one_flag() {
        let once = Once::default();
        assert!(once.clone().post(|| true));
        assert!(!once.clone().post(|| true));
        once.take();
        assert!(once.post(|| true));
    }
}
