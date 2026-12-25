use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{Roots, util};

const PREFIX: &str = "\tcs-origin-v1 ";

fn record(origin: &str, key: &str) -> String {
    format!("{PREFIX}{origin} {key}")
}

fn bind_legacy(value: &str, origin: &str) -> Option<String> {
    (!value.starts_with(PREFIX)).then(|| record(origin, value))
}

fn at_origin(value: &str, origin: &str) -> io::Result<String> {
    match value.strip_prefix(PREFIX).and_then(|s| s.split_once(' ')) {
        Some((saved, key)) if saved == origin => Ok(key.to_owned()),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "Enter the API key again for this address.")),
    }
}

/// Bind a legacy credential while the original endpoint settings are still in place.
pub fn bind_endpoints(roots: &Roots, endpoints: impl IntoIterator<Item = (String, String)>) -> io::Result<()> {
    let marker = roots.config_file().with_file_name("key-origins-v1.json");
    let _migration = util::lock_beside(&marker).map_err(io::Error::other)?;
    if marker.is_file() {
        return Ok(());
    }
    let work = journal(roots).with_extension("work");
    let _held = util::lock_beside(&work).map_err(io::Error::other)?;
    let removals = pending(&journal(roots))?;
    for (name, origin) in endpoints {
        if !waits(&removals, &name)
            && let Some(value) = super::read(roots, &name)?
            && let Some(bound) = bind_legacy(&value, &origin)
        {
            super::save(roots, &name, &bound)?;
        }
    }
    util::write_json(&marker, &serde_json::json!(true)).map_err(io::Error::other)
}

pub fn read_at(roots: &Roots, name: &str, origin: &str) -> io::Result<Option<String>> {
    if waits(&pending(&journal(roots))?, name) {
        return Ok(None);
    }
    super::read(roots, name)?.map(|v| at_origin(&v, origin)).transpose()
}

pub fn read_unbound(roots: &Roots, name: &str) -> io::Result<Option<String>> {
    if waits(&pending(&journal(roots))?, name) {
        return Ok(None);
    }
    Ok(super::read(roots, name)?.filter(|value| !value.starts_with(PREFIX)))
}

/// The key alone, whatever address it was saved for and though its removal waits: to take it out
/// of a text, never to send it.
pub fn read_key(roots: &Roots, name: &str) -> io::Result<Option<String>> {
    Ok(super::read(roots, name)?.map(|value| match value.strip_prefix(PREFIX).and_then(|s| s.split_once(' ')) {
        Some((_, key)) => key.to_owned(),
        None => value,
    }))
}

/// Takes a lock another window may hold for the moment its own change takes.
fn in_turn(path: &Path) -> io::Result<util::Held> {
    util::lock_beside_until(path, Instant::now() + super::LONGEST_WAIT, || true).map_err(|e| match e {
        util::LockError::Busy => io::Error::other("Another window is changing the saved keys."),
        util::LockError::Refused(e) => io::Error::other(e),
    })
}

/// Whether a removal of the key is not done yet. Settings offers Remove for it again.
pub fn removal_pending(roots: &Roots, name: &str) -> bool {
    pending(&journal(roots)).is_ok_and(|names| waits(&names, name))
}

pub fn save_at(roots: &Roots, name: &str, origin: Option<&str>, key: &str) -> io::Result<()> {
    let path = journal(roots);
    let _held = in_turn(&path.with_extension("work"))?;
    if waits(&pending(&path)?, name) {
        return Err(io::Error::other("The key is waiting to be removed."));
    }
    // Settings refreshes open tabs on success. A later read cannot undo a
    // successful write and must not turn it into a reported save failure.
    match origin {
        Some(origin) => super::save(roots, name, &record(origin, key)),
        None => super::save(roots, name, key),
    }
}

fn journal(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("pending-key-removals.json")
}

fn pending(path: &Path) -> io::Result<BTreeSet<String>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e),
    }
}

/// Whether the entry of `name` waits to be removed, under this name or one Windows takes for it.
fn waits(names: &BTreeSet<String>, name: &str) -> bool {
    names.iter().any(|n| super::same_entry(n, name))
}

fn keep(path: &Path, names: &BTreeSet<String>) -> io::Result<()> {
    util::write_json(path, &serde_json::json!(names)).map_err(io::Error::other)
}

pub fn queue_remove(roots: &Roots, name: &str) -> io::Result<()> {
    let path = journal(roots);
    let _held = util::lock_beside(&path).map_err(io::Error::other)?;
    let mut names = pending(&path)?;
    names.insert(name.to_owned());
    keep(&path, &names)
}

/// How long a removed key must stay away. Credential Manager was seen to show one again right
/// after it had reported it gone (on GitHub's Windows Server), for a reason not found.
const STAYS_AWAY: Duration = Duration::from_millis(if cfg!(windows) { 150 } else { 0 });

/// A test's entries are in a file, where nothing comes back.
fn stays_away(target: &str) -> Duration {
    #[cfg(all(windows, any(test, feature = "test-support")))]
    if super::imp::of_a_test(target) {
        return Duration::ZERO;
    }
    let _ = target;
    STAYS_AWAY
}

/// Removes an entry and watches that it stays away for `watch`; one that comes back is removed
/// again, three times in all.
fn remove_for_good(
    mut remove: impl FnMut() -> io::Result<()>,
    mut present: impl FnMut() -> io::Result<bool>,
    watch: Duration,
) -> io::Result<()> {
    let mut failed = None;
    'again: for _ in 0..3 {
        if let Err(e) = remove() {
            failed = Some(e);
            continue;
        }
        let until = Instant::now() + watch;
        loop {
            if present()? {
                failed = None;
                continue 'again;
            }
            if Instant::now() >= until {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Err(failed.unwrap_or_else(|| io::Error::other("The credential store still shows the removed key.")))
}

/// Removes the entries `targets` in their order, up to the first that fails, watched together: a
/// long value is kept in several.
pub(super) fn remove_entries(roots: &Roots, targets: &[String]) -> io::Result<()> {
    let Some(first) = targets.first() else { return Ok(()) };
    remove_for_good(
        || targets.iter().try_for_each(|target| super::entry::remove(roots, target)),
        || {
            for target in targets {
                if super::entry::shown(roots, target)?.is_some() {
                    return Ok(true);
                }
            }
            Ok(false)
        },
        stays_away(first),
    )
}

fn remove_pending(roots: &Roots, path: &Path, name: &str) -> io::Result<()> {
    if waits(&pending(path)?, name) {
        // While its removal is pending the key is not used, so one that comes back does no harm.
        let target = super::target(name);
        remove_for_good(
            || super::remove(roots, name),
            || Ok(super::entry::shown(roots, &target)?.is_some()),
            stays_away(&target),
        )?;
        let _held = in_turn(path)?;
        let mut names = pending(path)?;
        names.retain(|n| !super::same_entry(n, name));
        keep(path, &names)?;
    }
    Ok(())
}

pub fn remove_queued(roots: &Roots, name: &str) -> io::Result<()> {
    let path = journal(roots);
    let _held = in_turn(&path.with_extension("work"))?;
    remove_pending(roots, &path, name)
}

pub fn finish_removals(roots: &Roots) {
    if let Ok(names) = pending(&journal(roots)) {
        for name in names {
            let _ = remove_queued(roots, &name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_record_is_only_usable_at_its_origin() {
        let saved = record("https://old.invalid", "fixture");
        assert_eq!(at_origin(&saved, "https://old.invalid").unwrap(), "fixture");
        assert!(at_origin(&saved, "https://new.invalid").is_err());
        assert!(at_origin("legacy", "https://new.invalid").is_err());
        let migrated = bind_legacy("fixture", "https://old.invalid").unwrap();
        assert_eq!(at_origin(&migrated, "https://old.invalid").unwrap(), "fixture");
        assert!(bind_legacy(&migrated, "https://new.invalid").is_none());
    }

    /// The store shows the entry again at the looks numbered in `back`, until it is removed again.
    fn removal(back: &[usize]) -> (io::Result<()>, usize) {
        let (removed, looks) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let result = remove_for_good(
            || {
                removed.set(removed.get() + 1);
                Ok(())
            },
            || {
                looks.set(looks.get() + 1);
                Ok(back.contains(&looks.get()))
            },
            Duration::from_millis(500),
        );
        (result, removed.get())
    }

    #[test]
    fn a_removed_key_that_comes_back_is_removed_again() {
        let (result, removed) = removal(&[]);
        assert!(result.is_ok() && removed == 1);
        // Gone at the first look, back at the second.
        let (result, removed) = removal(&[2]);
        assert!(result.is_ok() && removed == 2, "{result:?}, removed {removed} times");
        // Back every time: an error, so that the removal stays pending.
        let (result, removed) = removal(&[1, 2, 3]);
        assert!(result.is_err() && removed == 3, "{result:?}, removed {removed} times");
    }

    /// Another window that is changing a key at the same moment is waited for.
    #[test]
    fn a_save_waits_for_another_windows_change() {
        let temp = util::testing::TempDir::new("key-work-turn");
        let roots = temp.roots();
        let keys = super::super::testing::Keys::new(&roots);
        let other = util::lock_beside(&journal(&roots).with_extension("work")).unwrap();
        std::thread::scope(|scope| {
            let save = scope.spawn(|| keys.save_at("A", Some("https://a.invalid"), "fixture"));
            std::thread::sleep(Duration::from_millis(200));
            drop(other);
            save.join().unwrap().unwrap();
        });
        assert_eq!(keys.read_at("A", "https://a.invalid").unwrap().as_deref(), Some("fixture"));
    }

    /// The removal of "Gateway" is not done yet. Finished later, it would take the key saved
    /// meanwhile for "gateway" with it.
    #[cfg(windows)]
    #[test]
    fn a_waiting_removal_is_one_for_every_name_of_its_entry() {
        let temp = util::testing::TempDir::new("key-removal-case");
        let roots = temp.roots();
        let keys = super::super::testing::Keys::new(&roots);
        keys.queue_remove("Gateway").unwrap();
        assert!(keys.save_at("gateway", None, "fixture").is_err(), "it would be removed");
        assert!(removal_pending(&roots, &keys.endpoint("gateway")));
        keys.remove_queued("gateway").unwrap();
        keys.save_at("gateway", None, "fixture").unwrap();
        finish_removals(&roots);
        assert!(keys.read("gateway").unwrap().as_deref() == Some("fixture"));
    }

    #[test]
    fn pending_removals_are_available_to_the_next_process() {
        let temp = util::testing::TempDir::new("key-removal-intent");
        let roots = temp.roots();
        queue_remove(&roots, "provider/test").unwrap();
        assert!(removal_pending(&roots, "provider/test") && !removal_pending(&roots, "provider/other"));
        assert!(read_at(&roots, "provider/test", "https://old.invalid").unwrap().is_none());
        assert!(save_at(&roots, "provider/test", Some("https://old.invalid"), "fixture").is_err());
        assert!(pending(&journal(&roots)).unwrap().contains("provider/test"));
    }
}
