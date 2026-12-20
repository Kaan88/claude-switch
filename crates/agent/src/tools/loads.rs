//! Files a session loads by itself, with no tool call and no question between: the instruction
//! files and the skills. They are checked as a read is ([`Context::is_private`]), and a project's
//! file harder: it may not lead out of the project (review of #170). An untrusted folder could
//! otherwise link its `AGENTS.md`, a `SKILL.md` or a skills folder to a key file, and have it sent
//! to the model or returned by the Skill tool without asking. The file read is the one that was
//! checked: it is opened at its real path, and that path still is the file when the reading ends.

use std::io::{self, Read as _, Seek as _};
use std::path::{Path, PathBuf};

use super::Context;

/// A file the session loads itself, opened where it really is once that place was checked.
#[derive(Debug)]
pub struct Open {
    /// The file's real path, links resolved.
    pub real: PathBuf,
    file: std::fs::File,
    size: u64,
}

/// The start of a file's text, and whether the file goes on after it.
#[derive(Debug)]
pub struct Text {
    pub text: String,
    pub more: bool,
}

/// The user's folders a context knows: those it never reads ([`Context::with_private`]), what it
/// may read of them ([`Context::with_own`]) and where a project's file may lead to
/// ([`Context::with_places`]), each as given and as the system resolves it. Another context takes
/// them as they are ([`Context::with_folders`]): nothing is looked up a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folders {
    private: Vec<PathBuf>,
    readable: Vec<PathBuf>,
    places: Vec<PathBuf>,
}

impl Folders {
    /// As the configuration names them, looked up nowhere: for an opening whose lookup did not
    /// answer in time, since what did not answer is not asked again.
    pub(crate) fn given(config: &crate::Config, global: Option<&Path>) -> Folders {
        use crate::instructions::{OWN_FILE, OWN_SKILLS};
        let places = match &config.load_places {
            Some(places) => places.clone(),
            None => config
                .own_folder
                .iter()
                .cloned()
                .chain(config.claude_home.iter().map(|h| h.join(".claude")))
                .chain(global.map(Path::to_path_buf))
                .collect(),
        };
        Folders {
            private: config.private_folders.clone(),
            readable: config.own_folder.iter().flat_map(|d| [d.join(OWN_FILE), d.join(OWN_SKILLS)]).collect(),
            places,
        }
    }
}

impl Context {
    /// Where a file of the project may lead to although it is outside the project: the global
    /// places the user chose, each as given and as the system resolves it.
    pub fn with_places(mut self, places: &[PathBuf]) -> Context {
        for p in places {
            self.places.push(p.clone());
            if let Ok(real) = std::fs::canonicalize(p) {
                self.places.push(real);
            }
        }
        self
    }

    /// The folders this context knows ([`Context::with_private`], [`Context::with_own`],
    /// [`Context::with_places`]), to give them to another context as they are.
    pub fn folders(&self) -> Folders {
        Folders { private: self.private.clone(), readable: self.readable.clone(), places: self.places.clone() }
    }

    /// The folders another context looked up, as they are: nothing is looked up again.
    pub fn with_folders(mut self, folders: &Folders) -> Context {
        self.private.extend(folders.private.iter().cloned());
        self.readable.extend(folders.readable.iter().cloned());
        self.places.extend(folders.places.iter().cloned());
        self
    }

    pub(crate) fn load_places(&self) -> &[PathBuf] {
        &self.places
    }

    pub(crate) fn with_resolved_places(mut self, places: Vec<PathBuf>) -> Context {
        self.places = places;
        self
    }

    /// Opens the file `path` names for the session to load itself. `Ok(None)` when it may not:
    /// it is a private file ([`Context::is_private`], the check Read makes), or, with `within`
    /// (a project's file), its real place is neither inside `within` nor in a place the user
    /// chose. `Err(NotFound)` when there is no file there.
    pub fn open_load(&self, path: &Path, within: Option<&Path>) -> io::Result<Option<Open>> {
        let real = std::fs::canonicalize(path)?;
        let named = [real.as_path(), path];
        if named.iter().any(|p| self.is_private(p)) {
            return Ok(None);
        }
        if let Some(within) = within {
            // The real place counts: the path as named is inside `within` by construction.
            let around = std::fs::canonicalize(within).unwrap_or_else(|_| within.to_path_buf());
            if !real.starts_with(&around) && !self.places.iter().any(|place| real.starts_with(place)) {
                return Ok(None);
            }
        }
        if !std::fs::metadata(&real)?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The path is not a regular file."));
        }
        let file = std::fs::File::open(&real)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Ok(None);
        }
        Ok(Some(Open { real, file, size: meta.len() }))
    }
}

impl Open {
    /// The file's whole size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Compares the checked handles byte for byte with bounded memory.
    pub(crate) fn same_contents(&self, other: &Open) -> io::Result<bool> {
        if self.size != other.size {
            return Ok(false);
        }
        let (mut a, mut b) = (&self.file, &other.file);
        a.seek(io::SeekFrom::Start(0))?;
        b.seek(io::SeekFrom::Start(0))?;
        let (mut left, mut right) = ([0; 8192], [0; 8192]);
        let mut remaining = self.size;
        while remaining != 0 {
            let n = remaining.min(left.len() as u64) as usize;
            a.read_exact(&mut left[..n])?;
            b.read_exact(&mut right[..n])?;
            if left[..n] != right[..n] {
                return Ok(false);
            }
            remaining -= n as u64;
        }
        self.check_path()?;
        other.check_path()?;
        Ok(a.read(&mut left[..1])? == 0 && b.read(&mut right[..1])? == 0)
    }

    /// Reads a complete UTF-8 file within the caller's size limit.
    pub(crate) fn whole_text(&self, limit: u64) -> io::Result<String> {
        if self.size > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The file is too large."));
        }
        let mut bytes = Vec::new();
        (&self.file).take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The file is too large."));
        }
        self.check_path()?;
        String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn check_path(&self) -> io::Result<()> {
        if std::fs::canonicalize(&self.real).is_ok_and(|now| now == self.real) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "The file changed while it was read."))
        }
    }

    /// The start of the text, at most `most` bytes, and `more` when the file goes on after it.
    /// The read never ends inside a character (what is left of one would be U+FFFD at the end of
    /// what is sent), and the file is still the one that was checked when the reading ends.
    pub fn text(&self, most: u64) -> io::Result<Text> {
        // From the start of the file, whenever it is called.
        (&self.file).seek(io::SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        (&self.file).take(most).read_to_end(&mut bytes)?;
        if bytes.len() as u64 == most
            && let Err(e) = std::str::from_utf8(&bytes)
            && e.error_len().is_none()
        {
            bytes.truncate(e.valid_up_to());
        }
        // No folder of the real path was swapped for a link while the file was read: the path
        // still resolves to itself.
        self.check_path()?;
        let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned();
        Ok(Text { text, more: self.size > most })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cs-loads-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn file(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The text ends at a character's end and says when there is more; a swapped file is not
    /// returned as the checked one.
    #[test]
    fn the_text_ends_at_a_character_and_comes_from_the_checked_file() {
        let root = tree("text");
        let path = root.join("a.md");
        file(&path, &format!("\u{feff}{}", "日".repeat(10)));
        let cx = Context::new(root.clone());
        let open = cx.open_load(&path, Some(&root)).unwrap().unwrap();
        assert_eq!(open.real, std::fs::canonicalize(&path).unwrap());
        assert_eq!(open.size(), 3 + 30);
        let whole = open.text(33).unwrap();
        assert_eq!((whole.text.len(), whole.more), (30, false), "the byte-order mark is not text");
        let part = open.text(11).unwrap();
        assert_eq!((part.text.as_str(), part.more), ("日日", true), "11 bytes: the mark, two characters, 2 of a third");
        // The path is no longer the file that was opened.
        std::fs::remove_file(&path).unwrap();
        assert!(open.text(33).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_file_is_missing_and_a_folder_is_not_loaded() {
        let root = tree("missing");
        let cx = Context::new(root.clone());
        assert_eq!(cx.open_load(&root.join("none.md"), None).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(cx.open_load(&root.join("sub"), None).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::create_dir(root.join("sub")).unwrap();
        assert!(!matches!(cx.open_load(&root.join("sub"), None), Ok(Some(_))), "a folder is not a file to load");
        let _ = std::fs::remove_dir_all(root);
    }
}
