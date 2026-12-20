//! Pageable background results in the same quota-controlled cache as Bash logs.
use crate::redact::Redactor;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::super::{capture, capture_budget as budget, capture_space};

#[derive(Clone)]
pub(crate) struct Archive {
    path: PathBuf,
    staging: Option<Arc<Staging>>,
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
    capture::private_file(&path)?;
    Ok(Staging { root, path, lease })
}

fn scope(root: &Path, history: &Path) -> io::Result<PathBuf> {
    capture_space::CaptureSpace::new(&capture_space::session_scope(Some(history))).output_dir(root)
}

impl Archive {
    pub(super) fn new(bytes: &[u8]) -> io::Result<Self> {
        let root = capture::directory()?;
        let staging = Arc::new(stage(root.clone(), &root)?);
        let archive = Self { path: staging.path.clone(), staging: Some(staging) };
        archive.append(bytes)?;
        Ok(archive)
    }

    pub(super) fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let staging = self.staging.as_ref().ok_or_else(|| io::Error::other("background output is read-only"))?;
        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        let growth = bytes.len() as u64;
        if file.metadata()?.len().saturating_add(growth) > budget::COMMAND {
            return Err(io::Error::other("background output reached the per-result limit"));
        }
        budget::grow(&staging.root, &self.path, growth, || file.write_all(bytes))
    }

    pub(super) fn kept(&self) -> usize {
        fs::metadata(&self.path).map_or(0, |metadata| metadata.len() as usize)
    }

    pub(super) fn range(&self, from: usize, len: usize) -> io::Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(from as u64))?;
        let mut bytes = vec![0; n];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn open(history: &Path, name: &str) -> io::Result<Self> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let root = capture::directory()?;
        let path = path(&scope(&root, history)?, id);
        if !fs::symlink_metadata(&path)?.is_file() || fs::canonicalize(&path)? != path {
            return Err(io::Error::other("background output is outside its cache scope"));
        }
        Ok(Self { path, staging: None })
    }

    pub(crate) fn save(&self, history: &Path, name: &str, redactor: &Redactor) -> io::Result<()> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let root = capture::directory()?;
        let dir = scope(&root, history)?;
        let target = path(&dir, id);
        if self.path == target || Self::open(history, name).is_ok() {
            return Ok(());
        }
        let mut source = File::open(&self.path)?;
        let growth = source.metadata()?.len();
        let staging = stage(root, &dir)?;
        let mut file = OpenOptions::new().write(true).open(&staging.path)?;
        budget::grow(&staging.root, &staging.path, growth, || redactor.copy(&mut source, &mut file))?;
        drop(file);
        fs::rename(&staging.path, target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_archive_uses_the_shared_cache_and_scope() {
        let folder = tempfile::tempdir().unwrap();
        let first = folder.path().join("one.jsonl");
        let other = folder.path().join("two.jsonl");
        let id = uuid::Uuid::new_v4().to_string();
        let archive = Archive::new(b"sample").unwrap();
        let root = capture::directory().unwrap();
        assert!(budget::logs(&root).unwrap().contains(&archive.path));
        archive.save(&first, &id, &Redactor::default()).unwrap();
        let saved = Archive::open(&first, &id).unwrap();
        assert!(budget::logs(&root).unwrap().contains(&saved.path));
        assert_eq!(saved.range(0, 6).unwrap(), b"sample");
        assert!(Archive::open(&other, &id).is_err());
        fs::remove_file(saved.path).unwrap();
    }
}
