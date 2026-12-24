//! The writer's finished summary of a session that has not been handed over yet, kept in the
//! handover folder until it is: a session that went on meanwhile, a failed writer or a restart
//! of Switch then costs no new summary. Only what the writer wrote is kept; the rest of the
//! handover is read from the transcript anew each time.
use crate::Roots;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const EXTENSION: &str = "summary";
/// One no window came back for: its session was closed or went on by hand.
const LEFT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const VERSION: u32 = 3;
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
    pub note_at: Option<u64>,
    /// The digest of those bytes.
    mark: String,
}

/// What became of the conversation a summary was made from ([`Finished::fits`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Fits,
    /// The transcript no longer begins as the summary read it, or Claude Code compacted it since.
    Replaced,
    /// Work the summary covers was undone by a rewind.
    Undone,
}

impl Finished {
    /// A summary of what `data` read, still without its `body`: made before the writer starts, so
    /// that a transcript rewritten meanwhile does not pass for the one it read.
    pub fn of(data: &super::Handover, note: Option<String>) -> Self {
        let (session, mark) = (data.session.id.clone(), data.read.digest.clone());
        Self { session, body: String::new(), basis: data.basis(), note, note_at: None, mark }
    }
    pub fn with_body(self, body: String) -> Self {
        Self { body, ..self }
    }

    /// Whether the summary still goes with the conversation, by a later reading of its transcript
    /// ([`super::Handover::read_since`] with this summary's `basis`).
    pub fn fits(&self, data: &super::Handover) -> Fit {
        let read = &data.read;
        if read.since.digest.as_ref() != Some(&self.mark) || read.compacted_since(self.basis) {
            Fit::Replaced
        } else if read.since.undone {
            Fit::Undone
        } else {
            Fit::Fits
        }
    }

    pub fn save(&self, roots: &Roots) -> io::Result<()> {
        let path = path(roots, &self.session, true)?;
        for old in fs::read_dir(path.parent().expect("a file in a folder"))?.flatten() {
            if old.path().extension().is_some_and(|e| e == EXTENSION) && left(&old.path()) {
                let _ = fs::remove_file(old.path());
            }
        }
        let value = json!({"version": VERSION, "session": self.session, "basis": self.basis, "mark": self.mark,
            "note": self.note, "note_at":self.note_at, "body": self.body});
        crate::util::write_private(&path, value.to_string().as_bytes()).map_err(|e| io::Error::other(e.to_string()))
    }

    /// The one kept for `session`. An error is one of reading it: it may still be there.
    pub fn load(roots: &Roots, session: &str) -> io::Result<Option<Self>> {
        let path = match path(roots, session, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            path => path?,
        };
        if !path.try_exists()? || left(&path) {
            return Ok(None);
        }
        let (bytes, _) =
            crate::util::read_regular_bounded(&path, LIMIT).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self::parse(&bytes, session))
    }

    fn parse(bytes: &[u8], session: &str) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        (value["version"] == VERSION && value["session"] == session).then_some(())?;
        Some(Self {
            session: session.to_owned(),
            body: text("body")?,
            basis: value["basis"].as_u64()?,
            note: text("note"),
            note_at: value["note_at"].as_u64(),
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
    fn a_summary_written_before_the_reader_understood_rewinds_is_not_reused() {
        let old = json!({"version":2,"session":S,"basis":3,"mark":"m","body":"old"});
        assert_eq!(Finished::parse(&serde_json::to_vec(&old).unwrap(), S), None);
    }

    #[test]
    fn a_summary_nobody_came_back_for_in_a_week_is_not_loaded() {
        let dir = TempDir::new("finished-left");
        let roots = Roots { home: dir.0.join("home"), appdata: dir.0.join("appdata") };
        let kept = Finished {
            session: S.into(),
            body: "## Goal".into(),
            basis: 3,
            note: None,
            note_at: None,
            mark: "m".into(),
        };
        kept.save(&roots).unwrap();
        assert_eq!(Finished::load(&roots, S).unwrap(), Some(kept));
        let file = fs::File::options().write(true).open(path(&roots, S, false).unwrap()).unwrap();
        file.set_modified(SystemTime::now() - LEFT - Duration::from_secs(60)).unwrap();
        drop(file);
        assert_eq!(Finished::load(&roots, S).unwrap(), None);
    }
}
