//! Very long output stays pageable without keeping an unbounded Vec. While
//! running, the overflow goes to an anonymous temporary file. The history
//! writer publishes a redacted copy before committing the end record.
use crate::redact::Redactor;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(crate) struct Archive(Arc<Mutex<File>>);

impl Archive {
    pub(super) fn new(bytes: &[u8]) -> io::Result<Self> {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        Ok(Self(Arc::new(Mutex::new(file))))
    }

    pub(super) fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let mut file = self.0.lock().unwrap();
        file.seek(SeekFrom::End(0))?;
        file.write_all(bytes)
    }

    pub(super) fn range(&self, from: usize, len: usize) -> io::Result<Vec<u8>> {
        let mut file = self.0.lock().unwrap();
        file.seek(SeekFrom::Start(from as u64))?;
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn open(history: &Path, name: &str) -> io::Result<Self> {
        // Never resolve a path supplied by the conversation.
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let path = history.with_extension("undo").join("work").join(id.to_string());
        Ok(Self(Arc::new(Mutex::new(File::open(path)?))))
    }

    pub(crate) fn save(&self, history: &Path, name: &str, redactor: &Redactor) -> io::Result<()> {
        let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
        let dir = history.with_extension("undo").join("work");
        std::fs::create_dir_all(&dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        let mut file = self.0.lock().unwrap();
        file.rewind()?;
        redactor.copy(&mut *file, &mut temp)?;
        temp.persist(dir.join(id.to_string())).map_err(|e| e.error)?;
        Ok(())
    }
}
