//! One admission check for automatic sends, wake-ups and tool-free reviews.
//! The dispatch counter is shared with child sessions, including resumed ones.
use super::{Arc, AtomicBool, History, Inner, Mutex, Ordering, Session, State};
use std::sync::Weak;

const LIMIT: &str = "Model call limit reached";
const STALE: &str = "Session changed. Reopen the tab.";

pub(crate) struct Calls {
    used: Mutex<u32>,
    limit: u32,
    history: Option<Weak<History>>,
    reviewing: Arc<AtomicBool>,
    pub(super) stopped: AtomicBool,
}

impl std::fmt::Debug for Calls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session call budget")
    }
}

impl Calls {
    pub(crate) fn new(limit: u32, file: Option<&Arc<History>>, previous: Option<&Calls>) -> Arc<Self> {
        Arc::new(Self {
            used: Mutex::new(file.map_or(0, |f| f.calls)),
            limit,
            history: file.map(Arc::downgrade),
            reviewing: previous.map(|p| p.reviewing.clone()).unwrap_or_default(),
            stopped: AtomicBool::new(previous.is_some_and(|p| p.stopped.load(Ordering::Acquire))),
        })
    }

    pub(super) fn reset(&self) {
        *self.used.lock().unwrap() = 0;
        if let Some(history) = self.history.as_ref().and_then(Weak::upgrade) {
            let _ = history.save_calls(0);
        }
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.limit != 0 && *self.used.lock().unwrap() >= self.limit
    }

    pub(crate) fn allowed(&self) -> Result<(), &'static str> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("Paused");
        }
        if self.exhausted() {
            return Err(LIMIT);
        }
        if let Some(history) = &self.history
            && !history.upgrade().is_some_and(|h| h.current())
        {
            return Err(STALE);
        }
        Ok(())
    }

    // Same dispatch boundary as #174's Budget::calling. All clients share this
    // reservation, even when several children reach the provider together.
    pub(crate) fn calling(&self) -> Result<(), &'static str> {
        self.allowed()?;
        let mut used = self.used.lock().unwrap();
        if self.limit != 0 && *used >= self.limit {
            return Err(LIMIT);
        }
        *used = used.saturating_add(1);
        if let Some(history) = &self.history {
            history.upgrade().ok_or(STALE)?.save_calls(*used).map_err(|_| "Could not save the call count")?;
        }
        Ok(())
    }
}

/// Held by the worker until the provider returns, even when a goal was edited.
pub struct Review(Arc<AtomicBool>);
impl Drop for Review {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Inner {
    pub(super) fn admission(&self, state: &State) -> Result<(), &'static str> {
        if state.closed || state.stopped || state.switching {
            return Err("Paused");
        }
        if !state.asking.is_empty() || self.subagents.as_ref().is_some_and(|s| s.asking()) {
            return Err("Waiting for your answer");
        }
        if self.undo.staged().is_some() {
            return Err("Undo pending");
        }
        self.calls.allowed()
    }
}

impl Session {
    /// An explicit goal action may lift Stop. Only the separately labelled
    /// fresh-budget action can replenish an exhausted allowance.
    pub fn request_goal(&self, fresh: bool) -> bool {
        let mut state = self.inner.state.lock().unwrap();
        if state.closed || self.inner.config.child {
            return false;
        }
        if fresh {
            if state.running || !self.inner.calls.exhausted() {
                return false;
            }
            self.inner.calls.reset();
        }
        state.stopped = false;
        self.inner.calls.stopped.store(false, Ordering::Release);
        true
    }

    pub fn automatic(&self) -> Result<(), &'static str> {
        let state = self.inner.state.lock().unwrap();
        self.inner.admission(&state)
    }

    pub fn begin_review(&self) -> Result<Option<Review>, &'static str> {
        let state = self.inner.state.lock().unwrap();
        if state.running {
            return Ok(None);
        }
        self.inner.admission(&state)?;
        let calls = &self.inner.calls;
        if calls.reviewing.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        let guard = Review(calls.reviewing.clone());
        calls.calling()?;
        Ok(Some(guard))
    }

    pub fn reviewer(&self) -> crate::Config {
        self.inner.config.clone()
    }
}
