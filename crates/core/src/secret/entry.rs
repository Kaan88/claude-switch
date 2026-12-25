//! One entry of the store, as this process reads and changes it: every read and change of the
//! store goes through here.
//!
//! Credential Manager goes on showing the value an entry had before, or none, for a moment after
//! `CredWriteW` or `CredDeleteW` returned, sometimes after it had shown the new one. Measured on
//! Windows 11 (build 26300) with nobody else writing and with other processes taking turns: up to
//! 258 ms after the change, always the value just replaced, never for an entry nobody changed, and
//! no change was lost. A session keeps the key it reads, so one such read right after a key was
//! replaced left a tab on the old one. What this process wrote last is therefore known here for a
//! while.
//!
//! The date Credential Manager gives an entry tells an old value from a newer one of another
//! process, also when that one put back the very value replaced here: of 85 000 old values read
//! in that measurement each was dated before the change, and no new one was. Two things stay open.
//! An entry shown as missing has no date, so one another process removed within the two seconds
//! after a save here is believed to be there until they are over. And a process knows of its own
//! changes only: another one may read the old value for that quarter of a second.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::imp;
use crate::Roots;

/// How long after a change the store is not believed when it shows an older state: eight times
/// the longest seen. The other systems' stores show a change at once.
const SETTLES: Duration = Duration::from_secs(if cfg!(windows) { 2 } else { 0 });

/// The store's clock, in the steps of 100 ns Windows dates an entry with. Only Windows' is asked.
#[cfg(windows)]
pub(super) fn clock() -> u64 {
    // SAFETY: a plain call; the result is a value.
    let now = unsafe {
        let mut now = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut now);
        now
    };
    (u64::from(now.dwHighDateTime) << 32) | u64::from(now.dwLowDateTime)
}
#[cfg(not(windows))]
fn clock() -> u64 {
    0
}
const SECOND: u64 = 10_000_000;

/// What the store shows for an entry.
pub(super) struct Shown {
    pub value: String,
    /// When it was written, by [`clock`]; `None` where the store does not say.
    pub written: Option<u64>,
}

/// The last change of an entry, by this process or by another one it was seen from.
struct Change {
    /// The value written; `None`: the entry was removed.
    now: Option<String>,
    /// By [`clock`]: what is dated later is newer than this change.
    dated: u64,
    at: Instant,
}

struct Changes {
    settles: Duration,
    by_target: BTreeMap<String, Change>,
    /// A thread waits to drop what is no longer needed.
    sweeping: bool,
}

static CHANGES: Mutex<Changes> = Mutex::new(Changes::new(SETTLES));

fn changes() -> MutexGuard<'static, Changes> {
    CHANGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Windows takes names that differ only by case for one entry.
pub(super) fn id(target: &str) -> String {
    if cfg!(windows) { target.to_lowercase() } else { target.to_owned() }
}

/// Whether a test makes the store show `id` wrongly: its last change counts for as long.
fn shown_wrongly(id: &str) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    return fixture::active(id);
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let _ = id;
        false
    }
}

impl Changes {
    const fn new(settles: Duration) -> Self {
        Self { settles, by_target: BTreeMap::new(), sweeping: false }
    }

    /// These are keys: none is kept for longer than it is needed.
    fn drop_settled(&mut self, now: Instant) {
        let settles = self.settles;
        self.by_target.retain(|id, change| now < change.at + settles || shown_wrongly(id));
    }

    fn note(&mut self, target: &str, now: Option<&str>, dated: u64, at: Instant) {
        self.by_target.insert(id(target), Change { now: now.map(str::to_owned), dated, at });
        self.drop_settled(at);
    }

    /// What the entry holds when the store showed `found` to a read begun at `asked` and ended
    /// at `clock`.
    fn settled(&mut self, target: &str, found: Option<Shown>, asked: Instant, clock: u64) -> Option<Shown> {
        self.drop_settled(asked);
        let Some(change) = self.by_target.get_mut(&id(target)) else { return found };
        // Newer: written here, or since then by another process, whose change counts from now on.
        // A date ahead of the clock tells nothing: the clock was put back.
        if let Some(Shown { value, written }) = &found
            && written.is_none_or(|written| written > change.dated && written <= clock + SECOND)
        {
            // The same value again counts from its new date, but is not kept for longer.
            let at = if change.now.as_ref() == Some(value) { change.at } else { asked };
            *change = Change { now: Some(value.clone()), dated: written.unwrap_or(change.dated), at };
            return found;
        }
        change.now.clone().map(|value| Shown { value, written: Some(change.dated) })
    }
}

/// Keeps what was written, and sees to it that it goes when it is no longer needed, also when
/// nobody reads or changes an entry again.
fn remember(target: &str, now: Option<&str>, dated: u64) {
    let mut all = changes();
    all.note(target, now, dated, Instant::now());
    if !all.sweeping && !all.by_target.is_empty() {
        // Without the thread the next read or change drops them.
        all.sweeping = std::thread::Builder::new().name("settled keys".into()).spawn(sweep).is_ok();
    }
}

fn sweep() {
    loop {
        let wait = {
            let mut all = changes();
            let now = Instant::now();
            all.drop_settled(now);
            let Some(first) = all.by_target.values().map(|change| change.at).min() else {
                all.sweeping = false;
                return;
            };
            (first + all.settles).saturating_duration_since(now)
        };
        std::thread::sleep(wait.max(Duration::from_millis(10)));
    }
}

/// What the store shows, right or not: for watching that a removed entry stays away.
pub(super) fn shown(roots: &Roots, target: &str) -> io::Result<Option<Shown>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(shown) = fixture::read(target) {
        return shown;
    }
    #[cfg(windows)]
    return imp::read(roots, target);
    #[cfg(not(windows))]
    Ok(imp::read(roots, target)?.map(|value| Shown { value, written: None }))
}

pub(super) fn read(roots: &Roots, target: &str) -> io::Result<Option<String>> {
    Ok(read_dated(roots, target)?.map(|shown| shown.value))
}

pub(super) fn read_dated(roots: &Roots, target: &str) -> io::Result<Option<Shown>> {
    let asked = Instant::now();
    let found = shown(roots, target)?;
    Ok(changes().settled(target, found, asked, clock()))
}

/// Called by the one that holds the turn ([`super::writing`]), as is [`remove`].
pub(super) fn save(roots: &Roots, target: &str, value: &str) -> io::Result<()> {
    let dated = clock();
    imp::save(roots, target, value)?;
    changed(target, Some(value), dated);
    Ok(())
}

pub(super) fn remove(roots: &Roots, target: &str) -> io::Result<()> {
    let dated = clock();
    if let Err(e) = imp::remove(roots, target) {
        // It may be gone all the same: what was saved here before is not given out for it.
        changes().by_target.remove(&id(target));
        return Err(e);
    }
    changed(target, None, dated);
    Ok(())
}

fn changed(target: &str, now: Option<&str>, dated: u64) {
    if !SETTLES.is_zero() || shown_wrongly(&id(target)) {
        remember(target, now, dated);
    }
}

/// A store that reads an entry wrongly, for the tests ([`super::testing::Keys::unreliable_reads`]).
#[cfg(any(test, feature = "test-support"))]
pub(super) mod fixture {
    use super::*;

    struct Wrong {
        /// The value shown, dated long ago; `None`: the read fails.
        value: Option<String>,
        reads: usize,
    }

    static WRONG: Mutex<BTreeMap<String, Wrong>> = Mutex::new(BTreeMap::new());

    fn wrong() -> MutexGuard<'static, BTreeMap<String, Wrong>> {
        WRONG.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Until [`end`], however late a loaded computer gets to its reads.
    pub fn begin(target: &str, value: Option<String>) {
        wrong().insert(id(target), Wrong { value, reads: 0 });
    }

    pub fn end(target: &str) {
        wrong().remove(&id(target));
    }

    pub fn active(id: &str) -> bool {
        wrong().contains_key(id)
    }

    /// How often the entry was read wrongly.
    pub fn reads(target: &str) -> usize {
        wrong().get(&id(target)).map_or(0, |wrong| wrong.reads)
    }

    pub fn read(target: &str) -> Option<io::Result<Option<Shown>>> {
        let mut all = wrong();
        let wrong = all.get_mut(&id(target))?;
        wrong.reads += 1;
        let shown = wrong.value.clone().map(|value| Some(Shown { value, written: Some(0) }));
        Some(shown.ok_or_else(|| io::Error::other("Fixture read failed")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(2);

    fn some(value: &str) -> Option<String> {
        Some(value.to_owned())
    }

    fn dated(value: &str, written: u64) -> Option<Shown> {
        Some(Shown { value: value.to_owned(), written: Some(written) })
    }

    fn says(changes: &mut Changes, target: &str, found: Option<Shown>, asked: Instant, clock: u64) -> Option<String> {
        changes.settled(target, found, asked, clock).map(|shown| shown.value)
    }

    #[test]
    fn a_replaced_value_is_not_given_out_while_the_store_still_shows_it() {
        let start = Instant::now();
        let mut changes = Changes::new(LIMIT);
        // "one" was written at 100; nobody read it before it was replaced at 200.
        changes.note("a", Some("two"), 200, start);
        let soon = start + LIMIT / 2;
        assert_eq!(says(&mut changes, "a", dated("one", 100), soon, 300), some("two"), "the value replaced");
        assert_eq!(says(&mut changes, "a", None, soon, 300), some("two"), "a gap");
        assert_eq!(says(&mut changes, "a", dated("two", 201), soon, 300), some("two"));
        assert_eq!(says(&mut changes, "b", dated("one", 100), soon, 300), some("one"), "another entry");
        // Afterwards the store is right, whatever it shows.
        assert_eq!(says(&mut changes, "a", dated("one", 100), start + LIMIT, 300), some("one"));
        assert_eq!(says(&mut changes, "a", None, start + LIMIT, 300), None);
    }

    #[test]
    fn another_process_change_since_is_believed_and_stays() {
        let start = Instant::now();
        let soon = start + LIMIT / 2;
        for theirs in ["one", "three"] {
            let mut changes = Changes::new(LIMIT);
            changes.note("a", Some("two"), 200, start);
            // They may also have put back the value replaced here.
            assert_eq!(says(&mut changes, "a", dated(theirs, 250), soon, 300), some(theirs));
            // The store falls back for a moment, to this process's value or to none.
            assert_eq!(says(&mut changes, "a", dated("two", 201), soon, 300), some(theirs));
            assert_eq!(says(&mut changes, "a", None, soon, 300), some(theirs));
        }
        // Removed here, saved again there.
        let mut changes = Changes::new(LIMIT);
        changes.note("a", None, 200, start);
        assert_eq!(says(&mut changes, "a", dated("one", 100), soon, 300), None, "still shown");
        assert_eq!(says(&mut changes, "a", dated("one", 250), soon, 300), some("one"));
        // The clock was put back by a day after "one" was written: its date tells nothing.
        let mut changes = Changes::new(LIMIT);
        changes.note("a", Some("two"), 200, start);
        assert_eq!(says(&mut changes, "a", dated("one", 200 + 86_400 * SECOND), soon, 300), some("two"));
    }

    /// Another process saved "two" and then "one" again, which this process had saved itself: what
    /// was between them is old, and "one" is kept no longer for it.
    #[test]
    fn the_same_value_with_a_newer_date_makes_what_came_between_old() {
        let start = Instant::now();
        let soon = start + LIMIT / 2;
        let mut changes = Changes::new(LIMIT);
        changes.note("a", Some("one"), 100, start);
        assert_eq!(says(&mut changes, "a", dated("one", 300), soon, 350), some("one"));
        assert_eq!(says(&mut changes, "a", dated("two", 200), soon, 350), some("one"), "it fell back for a moment");
        says(&mut changes, "b", None, start + LIMIT, 350);
        assert!(changes.by_target.is_empty(), "kept for longer");
    }

    #[test]
    fn changes_right_after_one_another_leave_the_last_one() {
        let start = Instant::now();
        let mut changes = Changes::new(LIMIT);
        changes.note("a", Some("two"), 200, start);
        changes.note("a", Some("three"), 300, start + LIMIT / 4);
        for old in [dated("one", 100), dated("two", 201), None] {
            assert_eq!(says(&mut changes, "a", old, start + LIMIT / 2, 350), some("three"));
        }
        // Back to the first value: it counts again.
        changes.note("a", Some("one"), 400, start + LIMIT / 2);
        assert_eq!(says(&mut changes, "a", dated("one", 100), start + LIMIT, 450), some("one"));
        assert_eq!(says(&mut changes, "a", dated("three", 301), start + LIMIT, 450), some("one"));
        // Removed: shown again for a moment, it stays removed.
        changes.note("a", None, 500, start + LIMIT);
        assert_eq!(says(&mut changes, "a", dated("one", 401), start + LIMIT * 3 / 2, 550), None);
    }

    /// With one save and nothing after it, neither a read nor another change.
    #[test]
    fn no_key_is_kept_once_it_is_not_needed() {
        let temp = crate::util::testing::TempDir::new("key-forgotten");
        let keys = super::super::testing::Keys::new(&temp.roots());
        let id = id(&super::super::target(&keys.endpoint("A")));
        keys.save("A", "one").unwrap();
        let held = || changes().by_target.contains_key(&id);
        assert!(held() || SETTLES.is_zero(), "or this test proves nothing");
        let deadline = Instant::now() + SETTLES + Duration::from_secs(30);
        while held() {
            assert!(Instant::now() < deadline, "the key is still in memory");
            std::thread::sleep(Duration::from_millis(20));
        }
        // A read drops the others' too, should the thread not have started.
        let start = Instant::now();
        let mut changes = Changes::new(LIMIT);
        changes.note("a", Some("two"), 200, start);
        says(&mut changes, "b", None, start + LIMIT, 300);
        assert!(changes.by_target.is_empty());
    }

    /// Through the store itself, which goes on showing the old key after the save. The old one
    /// could not be read before it was replaced, so nothing but its date tells it is old.
    #[test]
    fn a_read_right_after_a_save_gives_the_saved_key() {
        let temp = crate::util::testing::TempDir::new("key-shown-late");
        let keys = super::super::testing::Keys::new(&temp.roots());
        keys.save("A", "old").unwrap();
        let target = super::super::target(&keys.endpoint("A"));
        // As if saved long ago.
        changes().by_target.remove(&id(&target));
        fixture::begin(&target, None);
        keys.save("A", "new").unwrap();
        let shows_old = keys.shows("A", "old");
        assert!(shown(&temp.roots(), &target).unwrap().unwrap().value == "old", "the store shows the old one");
        assert!(keys.read("A").unwrap().as_deref() == Some("new"));
        drop(shows_old);
        assert!(keys.read("A").unwrap().as_deref() == Some("new"));
    }

    /// Credential Manager keeps one entry for names that differ only by case.
    #[cfg(windows)]
    #[test]
    fn names_that_differ_by_case_are_one_entry() {
        let temp = crate::util::testing::TempDir::new("key-case");
        let roots = temp.roots();
        let keys = super::super::testing::Keys::new(&roots);
        keys.save("Gateway", "one").unwrap();
        keys.save("gateway", "two").unwrap();
        // The store still shows the first save.
        let _shows_old = keys.shows("Gateway", "one");
        assert!(keys.read("Gateway").unwrap().as_deref() == Some("two"));
        assert!(keys.read("gateway").unwrap().as_deref() == Some("two"));
    }

    /// Windows deleted the entry but went on showing it for too long: an error, and the key saved
    /// just before is not given out when it is gone.
    #[cfg(windows)]
    #[test]
    fn a_failed_removal_leaves_no_key_behind() {
        let temp = crate::util::testing::TempDir::new("key-removal-failed");
        let roots = temp.roots();
        let keys = super::super::testing::Keys::new(&roots);
        keys.save("A", "one").unwrap();
        let target = super::super::target(&keys.endpoint("A"));
        imp::FAIL_REMOVAL.with(|fail| fail.set(true));
        let result = remove(&roots, &target);
        imp::FAIL_REMOVAL.with(|fail| fail.set(false));
        assert!(result.is_err());
        // Gone from the store by now.
        let deadline = Instant::now() + Duration::from_secs(30);
        while shown(&roots, &target).unwrap().is_some() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(read(&roots, &target).unwrap().is_none());
    }
}
