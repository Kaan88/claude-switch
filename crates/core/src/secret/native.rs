use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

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
        if !removals.contains(&name)
            && let Some(value) = super::read(roots, &name)?
            && let Some(bound) = bind_legacy(&value, &origin)
        {
            super::save(roots, &name, &bound)?;
        }
    }
    util::write_json(&marker, &serde_json::json!(true)).map_err(io::Error::other)
}

pub fn read_at(roots: &Roots, name: &str, origin: &str) -> io::Result<Option<String>> {
    if pending(&journal(roots))?.contains(name) {
        return Ok(None);
    }
    super::read(roots, name)?.map(|v| at_origin(&v, origin)).transpose()
}

pub fn read_unbound(roots: &Roots, name: &str) -> io::Result<Option<String>> {
    if pending(&journal(roots))?.contains(name) {
        return Ok(None);
    }
    Ok(super::read(roots, name)?.filter(|value| !value.starts_with(PREFIX)))
}

pub fn save_at(roots: &Roots, name: &str, origin: Option<&str>, key: &str) -> io::Result<()> {
    let path = journal(roots);
    let _held = util::lock_beside(&path.with_extension("work")).map_err(io::Error::other)?;
    if pending(&path)?.contains(name) {
        return Err(io::Error::other("The key is waiting to be removed."));
    }
    let bound = origin.map(|origin| record(origin, key));
    let value = bound.as_deref().unwrap_or(key);
    super::save(roots, name, value)?;
    // Settings announces the replacement as soon as this worker returns.
    // A newly opened tab must already be able to read the same record.
    #[cfg(windows)]
    super::imp::confirm_save(|| super::read(roots, name), value, std::time::Duration::from_millis(300))?;
    Ok(())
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

fn remove_pending(roots: &Roots, path: &Path, name: &str) -> io::Result<()> {
    if pending(path)?.contains(name) {
        super::remove(roots, name)?;
        let _held = util::lock_beside(path).map_err(io::Error::other)?;
        let mut names = pending(path)?;
        names.remove(name);
        keep(path, &names)?;
    }
    Ok(())
}

pub fn remove_queued(roots: &Roots, name: &str) -> io::Result<()> {
    let path = journal(roots);
    let _held = util::lock_beside(&path.with_extension("work")).map_err(io::Error::other)?;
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

    #[test]
    fn pending_removals_are_available_to_the_next_process() {
        let temp = util::testing::TempDir::new("key-removal-intent");
        let roots = temp.roots();
        queue_remove(&roots, "provider/test").unwrap();
        assert!(pending(&journal(&roots)).unwrap().contains("provider/test"));
        assert!(read_at(&roots, "provider/test", "https://old.invalid").unwrap().is_none());
        assert!(save_at(&roots, "provider/test", Some("https://old.invalid"), "fixture").is_err());
        assert!(pending(&journal(&roots)).unwrap().contains("provider/test"));
    }
}
