//! One entry of the store, as this process reads and changes it: every read and change of the
//! store goes through here.
//!
//! Credential Manager goes on showing the value an entry had before, or none, for a moment after
//! `CredWriteW` or `CredDeleteW` returned, sometimes after it had shown the new one. Measured on
//! Windows 11 (build 26300) with nobody else writing and with other processes taking turns: up to
//! 258 ms after the change, always the value just replaced, never for an entry nobody changed, and
//! no change was lost. A session keeps the key it reads, so one such read right after a key was
//! replaced left a tab on the old one. What this process wrote last is therefore known here for a
//! while, and what it replaced is not given out.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::imp;
use crate::Roots;

/// How long after a change the value before it is not believed: eight times the longest seen. The
/// other systems' stores show a change at once.
const SETTLES: Duration = Duration::from_secs(if cfg!(windows) { 2 } else { 0 });

/// The last change of an entry by this process.
struct Change {
    /// The value written; `None`: the entry was removed.
    now: Option<String>,
    /// The values it had shortly before.
    before: Vec<String>,
    at: Instant,
}

struct Changes {
    settles: Duration,
    by_target: BTreeMap<String, Change>,
}

static CHANGES: Mutex<Changes> = Mutex::new(Changes { settles: SETTLES, by_target: BTreeMap::new() });

fn changes() -> MutexGuard<'static, Changes> {
    CHANGES.lock().unwrap_or_else(|e| e.into_inner())
}

impl Changes {
    fn note(&mut self, target: &str, before: Option<String>, now: Option<&str>, at: Instant) {
        // Nothing is kept for longer than it is needed: these are keys.
        self.by_target.retain(|_, change| at < change.at + self.settles);
        if self.settles.is_zero() {
            return;
        }
        let mut earlier = self.by_target.remove(target).map_or_else(Vec::new, |change| {
            let mut earlier = change.before;
            earlier.extend(change.now);
            earlier
        });
        earlier.extend(before);
        self.by_target.insert(target.to_owned(), Change { now: now.map(str::to_owned), before: earlier, at });
    }

    /// What the entry holds when the store showed `found` to a read begun at `asked`. A value that
    /// is neither the one written here nor one it replaced is another process's, and newer.
    fn settled(&self, target: &str, found: Option<String>, asked: Instant) -> Option<String> {
        let Some(change) = self.by_target.get(target).filter(|change| asked < change.at + self.settles) else {
            return found;
        };
        match &found {
            Some(value) if change.now.as_ref() != Some(value) && !change.before.contains(value) => found,
            _ => change.now.clone(),
        }
    }
}

/// What the store shows, right or not: for watching that a removed entry stays away.
pub(super) fn shown(roots: &Roots, target: &str) -> io::Result<Option<String>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(value) = fixture::read(target) {
        return value;
    }
    imp::read(roots, target)
}

pub(super) fn read(roots: &Roots, target: &str) -> io::Result<Option<String>> {
    let asked = Instant::now();
    let found = shown(roots, target)?;
    Ok(changes().settled(target, found, asked))
}

/// Called by the one that holds the turn ([`super::writing`]), as is [`remove`].
pub(super) fn save(roots: &Roots, target: &str, value: &str) -> io::Result<()> {
    change(roots, target, Some(value), || imp::save(roots, target, value))
}

pub(super) fn remove(roots: &Roots, target: &str) -> io::Result<()> {
    change(roots, target, None, || imp::remove(roots, target))
}

fn change(roots: &Roots, target: &str, now: Option<&str>, make: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // A value that cannot be read is replaced all the same.
    let before = if SETTLES.is_zero() { None } else { shown(roots, target).ok().flatten() };
    make()?;
    let at = Instant::now();
    changes().note(target, before, now, at);
    #[cfg(any(test, feature = "test-support"))]
    fixture::changed(target, at);
    Ok(())
}

/// A store that reads an entry wrongly, for the tests ([`super::testing::Keys::unreliable_reads`]).
#[cfg(any(test, feature = "test-support"))]
pub(super) mod fixture {
    use super::*;

    struct Wrong {
        /// The value shown; `None`: the read fails.
        value: Option<String>,
        until: Option<Instant>,
    }

    static WRONG: Mutex<BTreeMap<String, Wrong>> = Mutex::new(BTreeMap::new());

    fn wrong() -> MutexGuard<'static, BTreeMap<String, Wrong>> {
        WRONG.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn begin(target: &str, value: Option<String>) {
        wrong().insert(target.to_owned(), Wrong { value, until: None });
    }

    pub fn end(target: &str) {
        wrong().remove(target);
    }

    /// The old value is shown for longer than Windows was seen to, and for less than is allowed
    /// for, however late a loaded computer gets to its reads.
    pub fn changed(target: &str, at: Instant) {
        if let Some(wrong) = wrong().get_mut(target) {
            wrong.until = wrong.value.is_some().then(|| at + SETTLES / 2);
        }
    }

    pub fn read(target: &str) -> Option<io::Result<Option<String>>> {
        let all = wrong();
        let wrong = all.get(target).filter(|wrong| wrong.until.is_none_or(|until| Instant::now() < until))?;
        Some(wrong.value.clone().map(Some).ok_or_else(|| io::Error::other("Fixture read failed")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(2);

    fn some(value: &str) -> Option<String> {
        Some(value.to_owned())
    }

    #[test]
    fn a_replaced_value_is_not_given_out_while_the_store_still_shows_it() {
        let start = Instant::now();
        let mut changes = Changes { settles: LIMIT, by_target: BTreeMap::new() };
        changes.note("a", some("one"), Some("two"), start);
        let soon = start + LIMIT / 2;
        assert_eq!(changes.settled("a", some("one"), soon), some("two"), "the value replaced");
        assert_eq!(changes.settled("a", None, soon), some("two"), "a gap");
        assert_eq!(changes.settled("a", some("two"), soon), some("two"));
        assert_eq!(changes.settled("a", some("theirs"), soon), some("theirs"), "another process saved since");
        assert_eq!(changes.settled("b", some("one"), soon), some("one"), "another entry");
        // Afterwards the store is right, whatever it shows.
        assert_eq!(changes.settled("a", some("one"), start + LIMIT), some("one"));
        assert_eq!(changes.settled("a", None, start + LIMIT), None);
    }

    #[test]
    fn changes_right_after_one_another_leave_the_last_one() {
        let start = Instant::now();
        let mut changes = Changes { settles: LIMIT, by_target: BTreeMap::new() };
        changes.note("a", some("one"), Some("two"), start);
        // The store still showed the first value when the third was written.
        changes.note("a", some("one"), Some("three"), start + LIMIT / 4);
        for old in [some("one"), some("two"), None] {
            assert_eq!(changes.settled("a", old, start + LIMIT / 2), some("three"));
        }
        // Back to the first value: it counts again.
        changes.note("a", some("three"), Some("one"), start + LIMIT / 2);
        assert_eq!(changes.settled("a", some("one"), start + LIMIT), some("one"));
        assert_eq!(changes.settled("a", some("three"), start + LIMIT), some("one"));
        // Removed: shown again for a moment, it stays removed.
        changes.note("a", some("one"), None, start + LIMIT);
        assert_eq!(changes.settled("a", some("one"), start + LIMIT * 3 / 2), None);
    }

    #[test]
    fn no_key_is_kept_once_it_is_not_needed() {
        let start = Instant::now();
        let mut changes = Changes { settles: LIMIT, by_target: BTreeMap::new() };
        changes.note("a", some("one"), Some("two"), start);
        changes.note("b", None, Some("three"), start + LIMIT);
        assert_eq!(changes.by_target.keys().collect::<Vec<_>>(), ["b"]);
        // Where a store shows a change at once, nothing is kept at all.
        let mut changes = Changes { settles: Duration::ZERO, by_target: BTreeMap::new() };
        changes.note("a", some("one"), Some("two"), start);
        assert!(changes.by_target.is_empty());
    }

    /// Through the store itself, which goes on showing the old key after the save.
    #[cfg(windows)]
    #[test]
    fn a_read_right_after_a_save_gives_the_saved_key() {
        let temp = crate::util::testing::TempDir::new("key-shown-late");
        let keys = super::super::testing::Keys::new(&temp.roots());
        keys.save_at("A", Some("https://a.invalid"), "old").unwrap();
        let shows_old = keys.unreliable_reads("A", true);
        keys.save_at("A", Some("https://a.invalid"), "new").unwrap();
        let target = super::super::target(&keys.endpoint("A"));
        assert!(shown(&temp.roots(), &target).unwrap().unwrap().ends_with("old"), "the store shows the old one");
        assert!(keys.read_at("A", "https://a.invalid").unwrap().as_deref() == Some("new"));
        drop(shows_old);
        assert!(keys.read_at("A", "https://a.invalid").unwrap().as_deref() == Some("new"));
    }
}
