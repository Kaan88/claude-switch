//! Bounded prefix on disk. The end is kept separately in the work record.
//! Handovers link an already published file. Closed archives keep no handles.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;

pub(super) const PREVIEW: usize = 32 * 1024;
#[cfg(test)]
thread_local! {
    pub(crate) static READ_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
const LIMIT: usize = 200_000_000 - PREVIEW;

enum Backing {
    Writing(NamedTempFile),
    Saved(PathBuf),
    Missing,
}

struct State {
    backing: Backing,
    len: usize,
}

#[derive(Clone)]
pub(crate) struct Archive(Arc<Mutex<State>>);

fn directory(history: &Path) -> PathBuf {
    history.with_extension("undo").join("work")
}

pub(crate) fn prune(history: &Path) {
    let Ok(files) = std::fs::read_dir(directory(history)) else { return };
    for entry in files.flatten() {
        if uuid::Uuid::parse_str(&entry.file_name().to_string_lossy()).is_ok()
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d.as_secs() >= 7 * 86400)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

impl Archive {
    pub(super) fn new(bytes: &[u8]) -> io::Result<Self> {
        let archive = Self(Arc::new(Mutex::new(State { backing: Backing::Writing(NamedTempFile::new()?), len: 0 })));
        archive.append(bytes)?;
        Ok(archive)
    }

    pub(super) fn append(&self, bytes: &[u8]) -> io::Result<()> {
        self.append_up_to(bytes, LIMIT)
    }

    fn append_up_to(&self, bytes: &[u8], limit: usize) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        let n = limit.saturating_sub(state.len).min(bytes.len());
        if n == 0 {
            return Ok(());
        }
        let Backing::Writing(file) = &mut state.backing else { return Err(io::Error::other("Archive closed.")) };
        file.as_file_mut().seek(SeekFrom::End(0))?;
        file.write_all(&bytes[..n])?;
        state.len += n;
        Ok(())
    }

    pub(super) fn kept(&self) -> usize {
        self.0.lock().unwrap().len
    }

    pub(super) fn range(&self, from: usize, len: usize) -> io::Result<Vec<u8>> {
        let mut state = self.0.lock().unwrap();
        let n = state.len.saturating_sub(from).min(len);
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut saved;
        let file = match &mut state.backing {
            Backing::Writing(f) => f.as_file_mut(),
            Backing::Saved(path) => {
                saved = File::open(path)?;
                &mut saved
            }
            Backing::Missing => return Err(io::ErrorKind::NotFound.into()),
        };
        file.seek(SeekFrom::Start(from as u64))?;
        let mut bytes = vec![0; n];
        file.read_exact(&mut bytes)?;
        #[cfg(test)]
        READ_BYTES.set(READ_BYTES.get() + n);
        Ok(bytes)
    }

    pub(crate) fn open(history: &Path, name: &str) -> io::Result<Self> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let path = directory(history).join(id.to_string());
        let len = std::fs::metadata(&path)?.len() as usize;
        Ok(Self(Arc::new(Mutex::new(State { backing: Backing::Saved(path), len }))))
    }

    pub(super) fn for_transfer(&self) -> Self {
        let state = self.0.lock().unwrap();
        if let Backing::Saved(path) = &state.backing {
            Self(Arc::new(Mutex::new(State { backing: Backing::Saved(path.clone()), len: state.len })))
        } else {
            self.clone()
        }
    }

    pub(crate) fn save(&self, history: &Path, name: &str) -> bool {
        let mut state = self.0.lock().unwrap();
        let previous = std::mem::replace(&mut state.backing, Backing::Missing);
        let publish = || -> io::Result<PathBuf> {
            let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
            let dir = directory(history);
            std::fs::create_dir_all(&dir)?;
            let dest = dir.join(id.to_string());
            match previous {
                Backing::Writing(temp) => {
                    temp.persist_noclobber(&dest).map_err(|e| e.error)?;
                }
                Backing::Saved(path) if path != dest => std::fs::hard_link(path, &dest)?,
                Backing::Saved(_) => {}
                Backing::Missing => return Err(io::ErrorKind::NotFound.into()),
            }
            Ok(dest)
        };
        match publish() {
            Ok(path) => {
                state.backing = Backing::Saved(path);
                true
            }
            Err(_) => {
                state.len = 0;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overflow_is_bounded_moved_closed_and_pruned() {
        let temp = tempfile::tempdir().unwrap();
        let history = temp.path().join("s.jsonl");
        let name = uuid::Uuid::new_v4().to_string();
        let file = Archive::new(b"first").unwrap();
        file.append_up_to(b"123456789", 8).unwrap();
        file.append_up_to(b"extra", 8).unwrap();
        assert_eq!(file.range(0, 20).unwrap(), b"first123");
        assert!(file.save(&history, &name));
        let path = directory(&history).join(&name);
        assert!(matches!(file.0.lock().unwrap().backing, Backing::Saved(_)));
        let restored = Archive::open(&history, &name).unwrap();
        assert!(matches!(restored.0.lock().unwrap().backing, Backing::Saved(_)));
        assert_eq!(restored.range(2, 3).unwrap(), b"rst");
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400))
            .unwrap();
        prune(&history);
        assert!(!path.exists());
    }

    #[test]
    fn a_notice_after_an_archive_gap_leaves_every_available_byte_for_bash_output() {
        use super::super::{BashOutput, Context, Ending};
        use crate::news::{self, Scan};
        use oi_kit_provider_types::conversation::Conversation;

        for capped in [false, true] {
            let cx = Context::new(std::env::temp_dir());
            let b = cx.shells.fixture(false);
            // Exercise the archive limit with a small cap. The other case
            // has the same retained tail but no archive at all.
            let prefix = if capped { "first" } else { "" };
            {
                let mut out = b.out.lock().unwrap();
                out.at = 100;
                out.total = out.at;
                out.push(b"tail starts here");
                out.push(&[b'.'; 5000]);
                if capped {
                    let file = Archive::new(&[]).unwrap();
                    file.append_up_to(b"first and more", prefix.len()).unwrap();
                    out.archive = Some(file);
                }
            }
            b.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            let mut history = Conversation::empty();
            history.push(news::message(std::slice::from_ref(&b), false, &Scan::default()));
            let mut scan = news::scan(&history);
            assert_eq!(scan.offset(b.id()), 0);
            assert!(scan.told.contains(b.id()));
            let args = serde_json::json!({"bash_id": b.id()});
            let mut next = || BashOutput::read(&cx, args.as_object().unwrap(), "page", &mut scan).unwrap();
            if capped {
                assert!(next().contains(prefix));
            }
            assert!(next().contains("tail starts here"));
            assert!(next().contains("(no new output)"));
            assert_eq!(scan.offset(b.id()), b.total());
        }
    }
}
