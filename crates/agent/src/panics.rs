//! A fault in one piece of work ends that piece, and nothing waits for it for ever. What the work
//! leaves behind (a running turn, an unanswered call, a waiting parent) is settled by whoever calls
//! [`caught`]. The words of a panic can hold anything the code had in hand, a key or a message
//! included: they are dropped here, and the user reads [`TURN`] or a sentence like it.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{LockResult, MutexGuard, TryLockError, TryLockResult};

use futures::FutureExt as _;

/// What a turn that a fault ended says.
pub(crate) const TURN: &str = "The turn ended because of an internal fault in Switch. The conversation is saved.";
/// What a call that a fault ended says to the model.
pub(crate) const CALL: &str = "The tool stopped because of an internal fault in Switch. What it did before that stands: \
                               check before you run it again.";
/// What a side request (a review, a side question) that a fault ended says.
pub(crate) const SIDE: &str = "The request ended because of an internal fault in Switch.";

thread_local! {
    /// Where this thread's newest panic was, for [`Panicked`].
    static PLACE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Makes a panic of this process say where it was and not what it says: the words go to stderr
/// otherwise, which a terminal or a log keeps. Call it first in `main`. The place is also in what
/// the chat says of the fault: the Windows app has no stderr.
pub fn hide_words() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write as _;
        let thread = std::thread::current();
        let place = info.location().map(|at| place(at.file(), at.line()));
        let at = place.as_ref().map_or_else(String::new, |place| format!(" at {place}"));
        let _ = PLACE.try_with(|kept| kept.replace(place));
        let _ = writeln!(std::io::stderr(), "thread '{}' panicked{at}", thread.name().unwrap_or("unnamed"));
    }));
}

/// The source file from its crate on: what comes before is a folder of the computer that built it.
fn place(file: &str, line: u32) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    let from =
        parts.iter().rposition(|part| *part == "src" || *part == "tests").map_or(parts.len() - 1, |at| at.max(1) - 1);
    format!("{}:{line}", parts[from..].join("/"))
}

/// The work panicked, at `place` where [`hide_words`] is on.
#[derive(Debug, Default)]
pub(crate) struct Panicked {
    place: Option<String>,
}

impl Panicked {
    fn here() -> Self {
        Self { place: PLACE.try_with(|kept| kept.take()).ok().flatten() }
    }

    /// `text` ([`TURN`], [`CALL`]) with the place after it.
    pub(crate) fn told(&self, text: &str) -> String {
        match &self.place {
            Some(place) => format!("{text} (Fault at {place}.)"),
            None => text.to_owned(),
        }
    }

    /// Goes on with a panic that was caught on another thread, as one of this thread.
    pub(crate) fn again(self) -> ! {
        let _ = PLACE.try_with(|kept| kept.replace(self.place));
        std::panic::resume_unwind(Box::new("a fault on another thread"))
    }
}

/// Runs `work` to its end or its panic. What it borrowed must be sound without it: the locks of
/// this module are, as each change made under one is whole or is checked again when read.
pub(crate) async fn caught<T>(work: impl Future<Output = T>) -> Result<T, Panicked> {
    AssertUnwindSafe(work).catch_unwind().await.map_err(|_| Panicked::here())
}

pub(crate) fn caught_now<T>(work: impl FnOnce() -> T) -> Result<T, Panicked> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|_| Panicked::here())
}

/// `std::sync::Mutex` that a panic does not poison: the next holder takes the value as it is.
/// Otherwise one fault would make every later use panic, on the window's thread too. The result is
/// always `Ok`; it is one so that the callers read as with the standard lock.
#[derive(Default)]
pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn into_inner(self) -> LockResult<T> {
        Ok(self.0.into_inner().unwrap_or_else(|e| e.into_inner()))
    }
}

impl<T: ?Sized> Mutex<T> {
    pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
        Ok(self.0.held())
    }

    pub fn try_lock(&self) -> TryLockResult<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Err(TryLockError::Poisoned(e)) => {
                self.0.clear_poison();
                Ok(e.into_inner())
            }
            other => other,
        }
    }

    pub fn get_mut(&mut self) -> LockResult<&mut T> {
        Ok(self.0.get_mut().unwrap_or_else(|e| e.into_inner()))
    }
}

impl<T: ?Sized + std::fmt::Debug> std::fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// The same for a standard lock shared with code that names its type.
pub(crate) trait Held<T: ?Sized> {
    fn held(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> Held<T> for std::sync::Mutex<T> {
    fn held(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| {
            self.clear_poison();
            e.into_inner()
        })
    }
}

impl<T: ?Sized> Held<T> for Mutex<T> {
    fn held(&self) -> MutexGuard<'_, T> {
        self.0.held()
    }
}

/// For tests: makes the work of session `session` panic when it next comes to `point`, once. A
/// `session` that ends in `*` is the start of an id (a subagent's has a random end).
#[cfg(any(test, feature = "fake"))]
pub fn inject(session: &str, point: &'static str) {
    FAULTS.held().push((session.to_owned(), point));
}

/// What an injected panic says: words that must reach nobody.
#[cfg(any(test, feature = "fake"))]
pub const INJECTED: &str = "injected fault with sk-secret-in-a-panic";

#[cfg(any(test, feature = "fake"))]
static FAULTS: std::sync::Mutex<Vec<(String, &'static str)>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(test, feature = "fake"))]
pub(crate) fn point(session: &str, point: &str) {
    let mut faults = FAULTS.held();
    let here = |(id, at): &(String, &str)| {
        *at == point && id.strip_suffix('*').map_or(id == session, |start| session.starts_with(start))
    };
    if let Some(at) = faults.iter().position(here) {
        faults.remove(at);
        drop(faults);
        panic!("{INJECTED}");
    }
}

#[cfg(not(any(test, feature = "fake")))]
#[inline(always)]
pub(crate) fn point(_session: &str, _point: &str) {}
