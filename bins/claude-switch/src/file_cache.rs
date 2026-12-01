//! A value read from a small file that the UI thread consults often (the app's settings on every
//! event, an account's `settings.json` for each goal look): read again only when the file's write
//! time or length changed, and at the latest after [`REREAD`]. Found 2026-11-29: both files were
//! read and parsed on every frame; approved to cache by mtime 2026-12-01.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::auto_handover::{Stamp, stamp};

/// A rewrite that keeps the length within one tick of the file system's clock shows no change in
/// the stamp: the file is read again after this long all the same.
pub(crate) const REREAD: Duration = Duration::from_secs(2);

pub(crate) struct FileCached<T> {
    stamp: Option<Stamp>,
    read_at: Option<Instant>,
    value: Option<T>,
}

impl<T> Default for FileCached<T> {
    fn default() -> Self {
        Self { stamp: None, read_at: None, value: None }
    }
}

impl<T: Clone> FileCached<T> {
    /// The value for `path` as `read` makes it, read again only when the file changed or after
    /// [`REREAD`]. A file that cannot be stamped (missing, locked) is read every time.
    pub(crate) fn get(&mut self, path: &Path, now: Instant, read: impl FnOnce() -> T) -> T {
        // The stamp before the read: a change in between leaves an older stamp with the newer
        // value, and the next call reads again.
        let stamp = stamp(path);
        if let (Some(value), Some(at)) = (&self.value, self.read_at)
            && stamp.is_some()
            && stamp == self.stamp
            && now.saturating_duration_since(at) < REREAD
        {
            return value.clone();
        }
        let value = read();
        self.stamp = stamp;
        self.read_at = Some(now);
        self.value = Some(value.clone());
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;
    use std::cell::Cell;

    #[test]
    fn a_file_is_read_again_only_when_it_changed_or_after_the_reread_time() {
        let dir = Scratch::created("cs-file-cache");
        let path = dir.join("settings.json");
        std::fs::write(&path, "one").unwrap();
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            std::fs::read_to_string(&path).unwrap()
        };
        let mut cache = FileCached::default();
        let now = Instant::now();
        assert_eq!(cache.get(&path, now, read), "one");
        assert_eq!(cache.get(&path, now + REREAD / 2, read), "one");
        assert_eq!(reads.get(), 1, "an unchanged file is not read again");
        std::fs::write(&path, "three").unwrap();
        assert_eq!(cache.get(&path, now + REREAD / 2, read), "three", "a new length is seen at once");
        assert_eq!(reads.get(), 2);
        assert_eq!(cache.get(&path, now + REREAD * 2, read), "three");
        assert_eq!(reads.get(), 3, "read again after the reread time");
        std::fs::remove_file(&path).unwrap();
        let missing = || {
            reads.set(reads.get() + 1);
            String::new()
        };
        cache.get(&path, now + REREAD * 2, missing);
        cache.get(&path, now + REREAD * 2, missing);
        assert_eq!(reads.get(), 5, "a file without a stamp is read every time");
    }
}
