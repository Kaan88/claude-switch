//! Pageable background results in the same quota-controlled cache as Bash logs.
#[cfg(test)]
thread_local! {
    pub(crate) static READ_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::super::{capture, capture_budget as budget, capture_space};

#[derive(Clone)]
pub(crate) struct Archive(Arc<Mutex<Backing>>);

enum Backing {
    Staging(Staging),
    Published(PathBuf),
}

impl Backing {
    fn path(&self) -> &Path {
        match self {
            Self::Staging(staging) => &staging.path,
            Self::Published(path) => path,
        }
    }
}

pub(super) const PREVIEW: usize = 32 * 1024;

struct Staging {
    root: PathBuf,
    path: PathBuf,
    lease: File,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Ok(_quota) = budget::lock(&self.root) {
            let _ = fs::remove_file(&self.path);
            let _ = self.lease.unlock();
            let _ = fs::remove_file(self.path.with_extension("active"));
        }
    }
}

fn path(dir: &Path, id: uuid::Uuid) -> PathBuf {
    dir.join(format!("ledger-{id}.log"))
}

fn stage(root: PathBuf, dir: &Path) -> io::Result<Staging> {
    let _quota = budget::lock(&root)?;
    let path = path(dir, uuid::Uuid::new_v4());
    let lease = budget::lease(&path)?;
    if let Err(error) = capture::private_file(&path) {
        drop(lease);
        let _ = fs::remove_file(path.with_extension("active"));
        return Err(error);
    }
    Ok(Staging { root, path, lease })
}

fn scope(root: &Path, history: &Path) -> io::Result<PathBuf> {
    capture_space::CaptureSpace::new(&capture_space::session_scope(Some(history))).output_dir(root)
}

impl Archive {
    pub(super) fn new(bytes: &[u8]) -> io::Result<Self> {
        let root = capture::directory()?;
        let archive = Self(Arc::new(Mutex::new(Backing::Staging(stage(root.clone(), &root)?))));
        archive.append(bytes)?;
        Ok(archive)
    }

    pub(super) fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let backing = self.0.lock().unwrap();
        let Backing::Staging(staging) = &*backing else {
            return Err(io::Error::other("background output is read-only"));
        };
        let mut file = OpenOptions::new().append(true).open(&staging.path)?;
        let room = budget::COMMAND.saturating_sub(file.metadata()?.len());
        let growth = room.min(bytes.len() as u64);
        if growth == 0 {
            return Ok(());
        }
        budget::grow(&staging.root, &staging.path, growth, || file.write_all(&bytes[..growth as usize]))
    }

    pub(super) fn kept(&self) -> usize {
        fs::metadata(self.0.lock().unwrap().path()).map_or(0, |metadata| metadata.len() as usize)
    }

    pub(super) fn range(&self, from: usize, len: usize) -> io::Result<Vec<u8>> {
        let backing = self.0.lock().unwrap();
        let mut file = File::open(backing.path())?;
        let n = (file.metadata()?.len() as usize).saturating_sub(from).min(len);
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        file.seek(SeekFrom::Start(from as u64))?;
        let mut bytes = vec![0; n];
        file.read_exact(&mut bytes)?;
        #[cfg(test)]
        READ_BYTES.set(READ_BYTES.get() + n);
        Ok(bytes)
    }

    pub(crate) fn open(history: &Path, name: &str) -> io::Result<Self> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        capture::existing_roots()
            .find_map(|root| {
                let dir =
                    capture_space::CaptureSpace::new(&capture_space::session_scope(Some(history))).output_path(&root);
                let path = path(&dir, id);
                (fs::symlink_metadata(&path).ok()?.is_file() && fs::canonicalize(&path).ok()? == path)
                    .then(|| Self(Arc::new(Mutex::new(Backing::Published(path)))))
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the background archive is unavailable"))
    }

    pub(super) fn for_transfer(&self) -> Self {
        match &*self.0.lock().unwrap() {
            Backing::Published(path) => Self(Arc::new(Mutex::new(Backing::Published(path.clone())))),
            Backing::Staging(_) => self.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_path(&self) -> PathBuf {
        self.0.lock().unwrap().path().to_owned()
    }
    #[cfg(test)]
    pub(crate) fn evict_fixture(&self) -> io::Result<()> {
        let backing = self.0.lock().unwrap();
        fs::remove_file(backing.path())
    }

    /// False only when eviction already removed the published source.
    pub(crate) fn save(&self, history: &Path, name: &str) -> io::Result<bool> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let mut backing = self.0.lock().unwrap();
        if let Ok(published) = Self::open(history, name) {
            *backing = Backing::Published(published.0.lock().unwrap().path().to_owned());
            return Ok(true);
        }
        let root = match &*backing {
            Backing::Staging(staging) => staging.root.clone(),
            Backing::Published(_) => capture::directory()?,
        };
        let dir = scope(&root, history)?;
        let target = path(&dir, id);
        let publish = |staging: &Staging| {
            let _quota = budget::lock(&staging.root)?;
            fs::rename(&staging.path, &target)
        };
        match &*backing {
            Backing::Staging(staging) => publish(staging)?,
            Backing::Published(source) => {
                let quota = budget::lock(&root)?;
                if !source.try_exists()? {
                    return Ok(false);
                }
                match fs::hard_link(source, &target) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                        // Pin the source while grow takes the quota lock again.
                        let pin = budget::lease(source)?;
                        drop(quota);
                        let copied = (|| {
                            let staging = stage(root.clone(), &dir)?;
                            let mut input = File::open(source)?;
                            let len = input.metadata()?.len();
                            if len > budget::COMMAND {
                                return Err(io::Error::other("oversized ledger archive"));
                            }
                            budget::grow(&root, &staging.path, len, || {
                                let mut output = OpenOptions::new().write(true).open(&staging.path)?;
                                if io::copy(&mut Read::by_ref(&mut input).take(len), &mut output)? != len {
                                    return Err(io::ErrorKind::UnexpectedEof.into());
                                }
                                Ok(())
                            })?;
                            publish(&staging)
                        })();
                        let _quota = budget::lock(&root)?;
                        drop(pin);
                        let _ = fs::remove_file(source.with_extension("active"));
                        copied?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        *backing = Backing::Published(target);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_keeps_one_private_archive_without_a_staging_lease() {
        let folder = tempfile::tempdir().unwrap();
        let first = folder.path().join("one.jsonl");
        let other = folder.path().join("two.jsonl");
        let id = uuid::Uuid::new_v4().to_string();
        let archive = Archive::new(b"sample fixture-key").unwrap();
        let root = capture::directory().unwrap();
        let staged = archive.0.lock().unwrap().path().to_owned();
        assert!(budget::logs(&root).unwrap().contains(&staged));
        archive.save(&first, &id).unwrap();
        archive.save(&first, &id).unwrap();
        let saved = Archive::open(&first, &id).unwrap();
        let published = saved.0.lock().unwrap().path().to_owned();
        let logs = budget::logs(&root).unwrap();
        assert!(logs.contains(&published));
        assert!(!logs.contains(&staged));
        assert!(!staged.with_extension("active").exists());
        assert_eq!(archive.range(0, 32).unwrap(), b"sample fixture-key");
        assert_eq!(saved.range(0, 32).unwrap(), b"sample fixture-key");
        assert!(Archive::open(&other, &id).is_err());
        fs::remove_file(published).unwrap();
    }
}
