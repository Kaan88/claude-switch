//! The writer's finished summary of a session that has not been handed over yet, kept in the
//! handover folder until it is: a session that went on meanwhile, a failed writer or a restart
//! of Switch then costs no new summary. Only what the writer wrote is kept; the rest of the
//! handover is read from the transcript anew each time.
use crate::Roots;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const EXTENSION: &str = "summary";
/// One no window came back for: its session was closed or went on by hand.
const LEFT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LIMIT: usize = 2 * 1024 * 1024;
/// How much before the summary's end is compared, to know the transcript was only appended to.
const COMPARED: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub session: String,
    /// The summary's own sections ([`super::Handover::append_context`] adds the rest).
    pub body: String,
    /// The transcript's length as the summary read it.
    pub basis: u64,
    /// The agent's rollover note it was made with.
    pub note: Option<String>,
    mark: String,
}

fn mark(file: &Path, basis: u64) -> io::Result<String> {
    let from = basis.saturating_sub(COMPARED);
    let mut handle = fs::File::open(file)?;
    handle.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    handle.take(basis - from).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != basis - from {
        return Err(io::Error::other("the transcript got shorter"));
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    Ok(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

impl Finished {
    /// `body` as the summary of the first `basis` bytes of `file`.
    pub fn new(session: &str, file: &Path, basis: u64, body: String, note: Option<String>) -> io::Result<Self> {
        Ok(Self { session: session.to_owned(), body, basis, note, mark: mark(file, basis)? })
    }

    /// Whether `file` still starts with what the summary read.
    pub fn fits(&self, file: &Path) -> bool {
        mark(file, self.basis).is_ok_and(|now| now == self.mark)
    }

    pub fn save(&self, roots: &Roots) -> io::Result<()> {
        let path = path(roots, &self.session, true)?;
        for old in fs::read_dir(path.parent().expect("a file in a folder"))?.flatten() {
            let aged = || SystemTime::now().duration_since(old.metadata().ok()?.modified().ok()?).ok();
            if old.path().extension().is_some_and(|e| e == EXTENSION) && aged().is_some_and(|age| age > LEFT) {
                let _ = fs::remove_file(old.path());
            }
        }
        let value = json!({"version": 1, "session": self.session, "basis": self.basis, "mark": self.mark,
            "note": self.note, "body": self.body});
        crate::util::write_private(&path, value.to_string().as_bytes()).map_err(|e| io::Error::other(e.to_string()))
    }

    pub fn load(roots: &Roots, session: &str) -> Option<Self> {
        let (bytes, _) = crate::util::read_regular_bounded(&path(roots, session, false).ok()?, LIMIT).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        (value["version"] == 1 && value["session"] == session).then_some(())?;
        Some(Self {
            session: session.to_owned(),
            body: text("body")?,
            basis: value["basis"].as_u64()?,
            note: text("note"),
            mark: text("mark")?,
        })
    }

    /// The session was handed over: nothing goes on from this summary any more.
    pub fn forget(roots: &Roots, session: &str) {
        if let Ok(path) = path(roots, session, false) {
            let _ = fs::remove_file(path);
        }
    }
}

fn path(roots: &Roots, session: &str, create: bool) -> io::Result<PathBuf> {
    if !super::storage::valid_id(session) {
        return Err(io::Error::other("not a session id"));
    }
    Ok(super::storage::directory(roots, create)?.join(format!("{session}.{EXTENSION}")))
}
