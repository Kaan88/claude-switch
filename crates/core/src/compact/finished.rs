//! The writer's finished summary of a session that has not been handed over yet, kept in the
//! handover folder until it is: a session that went on meanwhile, a failed writer or a restart
//! of Switch then costs no new summary. Only what the writer wrote is kept; the rest of the
//! handover is read from the transcript anew each time.
use crate::Roots;
use crate::handed_over::prefix_digest;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const EXTENSION: &str = "summary";
/// One no window came back for: its session was closed or went on by hand.
const LEFT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub session: String,
    /// The summary's own sections ([`super::Handover::append_context`] adds the rest).
    pub body: String,
    /// The transcript's length as the summary read it.
    pub basis: u64,
    /// The agent's rollover note it was made with.
    pub note: Option<String>,
    /// The digest of those bytes.
    mark: String,
}

impl Finished {
    /// A summary of what `data` read, still without its `body`: made before the writer starts, so
    /// that a transcript rewritten meanwhile does not pass for the one it read.
    pub fn of(data: &super::Handover, note: Option<String>) -> io::Result<Self> {
        let (session, basis) = (data.session.id.clone(), data.basis());
        let mark = match data.source_digest() {
            Some(read) => read.digest.clone(),
            // A transcript behind a link has none from its reading.
            None => prefix_digest(&data.session.file, basis)?,
        };
        Ok(Self { session, body: String::new(), basis, note, mark })
    }

    /// `body` as the summary of the first `basis` bytes of `file` as they are now.
    pub fn new(session: &str, file: &Path, basis: u64, body: String, note: Option<String>) -> io::Result<Self> {
        Ok(Self { session: session.to_owned(), body, basis, note, mark: prefix_digest(file, basis)? })
    }

    pub fn with_body(self, body: String) -> Self {
        Self { body, ..self }
    }

    /// Whether `file` still starts with what the summary read.
    pub fn fits(&self, file: &Path) -> bool {
        prefix_digest(file, self.basis).is_ok_and(|now| now == self.mark)
    }

    pub fn save(&self, roots: &Roots) -> io::Result<()> {
        let path = path(roots, &self.session, true)?;
        for old in fs::read_dir(path.parent().expect("a file in a folder"))?.flatten() {
            if old.path().extension().is_some_and(|e| e == EXTENSION) && left(&old.path()) {
                let _ = fs::remove_file(old.path());
            }
        }
        let value = json!({"version": 2, "session": self.session, "basis": self.basis, "mark": self.mark,
            "note": self.note, "body": self.body});
        crate::util::write_private(&path, value.to_string().as_bytes()).map_err(|e| io::Error::other(e.to_string()))
    }

    pub fn load(roots: &Roots, session: &str) -> Option<Self> {
        let path = path(roots, session, false).ok()?;
        if left(&path) {
            return None;
        }
        let (bytes, _) = crate::util::read_regular_bounded(&path, LIMIT).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        (value["version"] == 2 && value["session"] == session).then_some(())?;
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

/// Whether nobody came back for the summary at `path` for longer than [`LEFT`].
fn left(path: &Path) -> bool {
    let written = fs::metadata(path).and_then(|m| m.modified());
    written.ok().and_then(|at| SystemTime::now().duration_since(at).ok()).is_some_and(|age| age > LEFT)
}

fn path(roots: &Roots, session: &str, create: bool) -> io::Result<PathBuf> {
    if !super::storage::valid_id(session) {
        return Err(io::Error::other("not a session id"));
    }
    Ok(super::storage::directory(roots, create)?.join(format!("{session}.{EXTENSION}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::TempDir;

    const S: &str = "9c43a701-c0d3-4305-bee8-237fb748723e";

    #[test]
    fn a_summary_nobody_came_back_for_in_a_week_is_not_loaded() {
        let dir = TempDir::new("finished-left");
        let roots = Roots { home: dir.0.join("home"), appdata: dir.0.join("appdata") };
        let kept = Finished { session: S.into(), body: "## Goal".into(), basis: 3, note: None, mark: "m".into() };
        kept.save(&roots).unwrap();
        assert_eq!(Finished::load(&roots, S), Some(kept));
        let file = fs::File::options().write(true).open(path(&roots, S, false).unwrap()).unwrap();
        file.set_modified(SystemTime::now() - LEFT - Duration::from_secs(60)).unwrap();
        drop(file);
        assert_eq!(Finished::load(&roots, S), None);
    }
}
