//! The summary parts that are written beside a session's turns have one owner, [`Preparation`]:
//! it says who may start a writer, what ends it, and when the next one may start. The writing
//! itself is in `running.rs`.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::Policy;

/// How much the conversation's file grows before the next look for finished parts.
const GROWTH: u64 = 48_000;

#[derive(Default)]
pub(crate) struct Preparation {
    state: crate::panics::Mutex<State>,
    /// The next reads of the transcript that fail as one beside an append does, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub lost_reads: std::sync::atomic::AtomicUsize,
}

#[derive(Default)]
struct State {
    /// Ends the writer under way: one at a time. It can outlive its turn.
    writer: Option<CancellationToken>,
    /// The summaries of the conversation that are being written. Meanwhile the writer under way
    /// makes no further request, and none starts.
    summaries: usize,
    closed: bool,
    /// A restored file alone must not pay for a writer on the first prompt.
    awaiting_answer: bool,
    /// How long the file was when a writer last read it.
    scanned: u64,
    /// The writer that failed. It is not tried again, only the one other settings give.
    failed: Option<Policy>,
}

impl State {
    fn due(&self, size: u64) -> bool {
        !self.awaiting_answer
            && self.writer.is_none()
            && self.summaries == 0
            && !self.closed
            && size >= self.scanned.saturating_add(GROWTH)
    }

    fn end_writer(&self) {
        if let Some(writer) = &self.writer {
            writer.cancel();
        }
    }
}

impl Preparation {
    pub fn restored(&self) {
        self.state.lock().unwrap().awaiting_answer = true;
    }

    pub fn answered(&self) {
        self.state.lock().unwrap().awaiting_answer = false;
    }

    pub fn writing(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.writer.is_some() || state.summaries != 0
    }

    /// Whether a writer may start for a file of `size`. Cheap: asked before each inference.
    pub fn due(&self, size: u64) -> bool {
        self.state.lock().unwrap().due(size)
    }

    /// Starts `policy`'s writer for a file of `size`. `turn` ends it, and so does all below.
    pub fn start(self: &Arc<Self>, size: u64, policy: &Policy, turn: &CancellationToken) -> Option<Ticket> {
        // Settings are read outside the lock, which the window takes too.
        let failed = self.state.lock().unwrap().failed.clone();
        if failed.is_some_and(|failed| failed.is_current()) {
            return None;
        }
        let mut state = self.state.lock().unwrap();
        if !state.due(size) {
            return None;
        }
        let cancel = turn.child_token();
        state.writer = Some(cancel.clone());
        state.failed = None;
        let before = std::mem::replace(&mut state.scanned, size);
        Some(Ticket {
            owner: self.clone(),
            policy: policy.clone(),
            cancel,
            before,
            yielded: Default::default(),
            end: End::Failed,
        })
    }

    /// Ends the writer under way, with its request.
    pub fn stop(&self) {
        self.state.lock().unwrap().end_writer();
    }

    /// The same for good: the session closes, or another one takes its place.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.end_writer();
    }

    /// Turns were undone: the writer under way may read them. The next one starts over, whether
    /// they are taken back or not.
    pub fn undone(&self) {
        let mut state = self.state.lock().unwrap();
        state.end_writer();
        state.scanned = 0;
    }

    /// Keeps the background still for as long as a summary is written.
    pub fn hold(self: &Arc<Self>) -> Hold {
        self.state.lock().unwrap().summaries += 1;
        Hold(self.clone())
    }

    /// Waits until no part is written any more, so that the next session on the file finds its
    /// parts free. A writer that does not end in time is left to its own end.
    pub fn ended(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while self.state.lock().unwrap().writer.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Held for as long as a summary of the conversation is written.
#[must_use]
pub struct Hold(Arc<Preparation>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().summaries -= 1;
    }
}

enum End {
    /// All finished parts are written.
    Done,
    /// It was ended or had to give way: the next inference may start again.
    Later,
    Failed,
}

/// The right to write parts, held until the writer has ended. One that panics has failed.
pub(crate) struct Ticket {
    owner: Arc<Preparation>,
    policy: Policy,
    cancel: CancellationToken,
    before: u64,
    /// A request was held back for a summary of the conversation.
    yielded: Arc<AtomicBool>,
    end: End,
}

impl Ticket {
    pub fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Asked before each request.
    pub fn check(&self) -> impl Fn() -> Result<(), String> + Send + Sync + 'static {
        let (owner, cancel, yielded) = (self.owner.clone(), self.cancel.clone(), self.yielded.clone());
        move || {
            if cancel.is_cancelled() {
                return Err("Stopped.".into());
            }
            if owner.state.lock().unwrap().summaries > 0 {
                yielded.store(true, Ordering::Release);
                return Err("A summary is written.".into());
            }
            Ok(())
        }
    }

    pub fn yielded(&self) -> bool {
        self.yielded.load(Ordering::Acquire)
    }

    pub fn done(mut self) {
        self.end = End::Done;
    }

    pub fn later(mut self) {
        self.end = End::Later;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.owner.state.lock().unwrap();
        state.writer = None;
        match self.end {
            End::Done => {}
            End::Later => state.scanned = state.scanned.min(self.before),
            End::Failed => state.failed = Some(self.policy.clone()),
        }
    }
}
