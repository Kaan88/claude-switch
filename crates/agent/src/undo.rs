//! Undo and redo (roadmap M3 S3, decision E1): before Write or Edit first changes a file in a
//! prompt's turn, the file as it was is kept, by the prompt. Undoing to a prompt puts each file
//! back as it was before the earliest of the undone turns touched it; Redo puts back what the undo
//! replaced. Changes made by commands are not tracked, and a file changed since the turn (by hand,
//! or by a command) is never overwritten: it is left as it is and listed as kept.
//!
//! Everything lives in a folder beside the session's history: `log.jsonl` (one line per first
//! touch and per later write), `staged.json` (a staged undo, so Redo works after a restart) and
//! `blobs/` (file contents, and a mark `<copy>.removed` while the undo that removed that file is not
//! saved to its end). Nothing here reads or writes the history itself.

use crate::panics::Mutex;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// A file's length and content hash: enough to tell whether it is as a turn left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sum {
    len: u64,
    hash: u64,
}

impl Sum {
    // FNV-1a: stable across builds, which the saved log needs.
    pub(crate) const EMPTY: Sum = Sum { len: 0, hash: 0xcbf2_9ce4_8422_2325 };

    pub(crate) fn of_bytes(bytes: &[u8]) -> Sum {
        Sum::EMPTY.and(bytes)
    }

    /// With `bytes` after what it is of.
    pub(crate) fn and(self, bytes: &[u8]) -> Sum {
        let mut hash = self.hash;
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        Sum { len: self.len + bytes.len() as u64, hash }
    }

    fn to_json(s: Option<Sum>) -> Value {
        s.map_or(Value::Null, |s| json!([s.len, format!("{:016x}", s.hash)]))
    }

    fn from_json(v: &Value) -> Option<Sum> {
        let a = v.as_array()?;
        Some(Sum { len: a.first()?.as_u64()?, hash: u64::from_str_radix(a.get(1)?.as_str()?, 16).ok()? })
    }
}

/// A file as it was before a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Before {
    /// The log does not tell, or not clearly: never put back.
    Unknown,
    /// There was no file.
    Absent,
    Blob(String, Option<Sum>),
}

/// One file in one prompt's turn: as it was before and as the turn's last write left it (`None`: no
/// file).
#[derive(Debug, Clone)]
struct Entry {
    anchor: String,
    path: PathBuf,
    /// Where the path led when the turn wrote there ([`leads`]); `None` in logs of earlier versions.
    leads: Option<String>,
    before: Before,
    after: Option<Sum>,
    intervening_edit: bool,
}

impl Entry {
    /// The file it is of; in a log of an earlier version, by where its path leads today.
    fn file(&self) -> String {
        self.leads.clone().unwrap_or_else(|| leads(&self.path))
    }

    fn record(&self) -> Value {
        let mut row = json!({
            "anchor": self.anchor, "path": self.path, "after": Sum::to_json(self.after),
            "intervening_edit": self.intervening_edit,
        });
        match &self.before {
            Before::Unknown => {}
            Before::Absent => row["before"] = Value::Null,
            Before::Blob(name, sum) => {
                row["before"] = json!(name);
                row["before_sum"] = Sum::to_json(*sum);
            }
        }
        if let Some(leads) = &self.leads {
            row["leads"] = json!(leads);
        }
        row
    }
}

/// What one turn did to one file. A log of an earlier version can hold several entries for it, one
/// for each spelling of the path.
struct Touched {
    file: String,
    path: PathBuf,
    before: Before,
    /// How the turn left it. Several: the log does not tell which was last.
    after: Vec<Option<Sum>>,
    intervening_edit: bool,
}

/// What a staged undo did to one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    pub path: PathBuf,
    pub change: FileChange,
    pub additions: u32,
    pub deletions: u32,
    pub intervening_edit: bool,
    /// What the undo replaced, for Redo: a blob, or `None` when there was no file.
    redo: Option<String>,
    redo_sum: Option<Sum>,
    /// The file as the undo left it, so Redo can tell whether it was changed since.
    left: Option<Sum>,
    /// Where the path led then ([`leads`]); `None` when kept, or staged by an earlier version.
    leads: Option<String>,
    /// The prompt whose turn it was put back to before; `None` when kept, or staged by an earlier
    /// version.
    to: Option<String>,
    /// Read from a plan that was not saved again after its files were put back: what happened to
    /// this one is not known.
    unfinished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// Put back as it was.
    Restored,
    /// The turn made it: removed.
    Removed,
    /// The turn removed it: made again (no tool removes files today; kept for completeness).
    Recreated,
    /// Changed since the turn: left as it is.
    Kept,
}

impl FileChange {
    pub fn word(self) -> &'static str {
        match self {
            FileChange::Restored => "modified",
            FileChange::Removed => "deleted",
            FileChange::Recreated => "added",
            FileChange::Kept => "kept",
        }
    }

    fn parse(s: &str) -> FileChange {
        match s {
            "deleted" => FileChange::Removed,
            "added" => FileChange::Recreated,
            "kept" => FileChange::Kept,
            _ => FileChange::Restored,
        }
    }
}

impl StagedFile {
    /// The file it is of ([`Entry::file`]).
    fn file(&self) -> String {
        self.leads.clone().unwrap_or_else(|| leads(&self.path))
    }

    fn changed(&self) -> bool {
        self.change != FileChange::Kept
    }

    /// Whether `now` is as the undo left it. A file that is gone, in an undo whose end was not saved
    /// and that did not remove it, is not: the user removed it.
    fn as_left(&self, now: &There) -> bool {
        now.is(self.left) && !(self.unfinished && *now == There::Nothing)
    }

    /// Whether `now` is what the undo replaced.
    fn replaced(&self, now: &There) -> bool {
        (self.redo.is_none() || self.redo_sum.is_some()) && now.is(self.redo_sum)
    }
}

/// An undo waiting for Redo or for the next prompt, which makes it final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// Include even turns whose first write is still waiting for the edits lock.
    anchors: Vec<String>,
    /// The prompt undone to: it and everything after it are hidden.
    pub message_id: String,
    /// The last undo's first: one that went on to an earlier prompt can name a file again. Earlier
    /// versions redo them in this order.
    pub files: Vec<StagedFile>,
}

pub struct Undo {
    dir: PathBuf,
    state: Mutex<State>,
    pub(crate) edits: Mutex<()>,
    /// Tests: runs before each file is put back, and before and after a tool writes one.
    #[cfg(test)]
    pub(crate) meanwhile: Mutex<Option<Meanwhile>>,
    /// Tests: the plan cannot be saved, as on a full disk.
    #[cfg(test)]
    disk_full: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(test)]
type Meanwhile = Box<dyn FnMut(&Path) + Send>;

impl std::fmt::Debug for Undo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Undo").finish_non_exhaustive()
    }
}

/// What an undo does to a file it does not keep: the file's sum when that was planned, and what to
/// put there.
type Change = (Option<Sum>, Vec<u8>);

/// The last save of a staged undo failed: the plan on the disk still says `unfinished`.
#[derive(Clone)]
struct Owed {
    why: String,
    /// Copies that only the plan on the disk names.
    unused: Vec<String>,
}

#[derive(Clone, Default)]
struct State {
    entries: Vec<Entry>,
    /// Every row of the log was read: it may be written anew from `entries`, and copies that no
    /// entry names may go.
    whole: bool,
    staged: Option<Staged>,
    /// Workers from discarded turns can still be waiting for the edits lock after commit.
    discarded: std::collections::HashSet<String>,
    owed: Option<Owed>,
    next_blob: u64,
}

impl State {
    /// The copies the log and the staged undo name.
    fn named(&self) -> impl Iterator<Item = &str> {
        let kept = self.entries.iter().filter_map(|e| match &e.before {
            Before::Blob(name, _) => Some(name.as_str()),
            Before::Absent | Before::Unknown => None,
        });
        kept.chain(self.staged.iter().flat_map(|s| &s.files).filter_map(|f| f.redo.as_deref()))
    }

    /// The files the turn of prompt `anchor` changed, in the order first changed.
    fn turn(&self, anchor: &str) -> Vec<Touched> {
        let mut files: Vec<Touched> = Vec::new();
        for e in self.entries.iter().filter(|e| e.anchor == anchor) {
            let file = e.file();
            let Some(t) = files.iter_mut().find(|t| t.file == file) else {
                files.push(Touched {
                    file,
                    path: e.path.clone(),
                    before: e.before.clone(),
                    after: vec![e.after],
                    intervening_edit: e.intervening_edit,
                });
                continue;
            };
            t.before = match (&t.before, &e.before) {
                (Before::Absent, Before::Absent) => Before::Absent,
                // An earlier version gave a second spelling an entry that says "no file before".
                (Before::Blob(name, sum), Before::Absent) | (Before::Absent, Before::Blob(name, sum))
                    if folded(&t.path) == folded(&e.path) =>
                {
                    Before::Blob(name.clone(), *sum)
                }
                // Perhaps two files that a link makes one today.
                _ => Before::Unknown,
            };
            t.after.push(e.after);
            t.intervening_edit |= e.intervening_edit;
        }
        files
    }
}

fn io(e: std::io::Error) -> String {
    format!("Undo could not keep its files: {e}")
}

impl Undo {
    pub(crate) fn reload(&self) {
        *self.state.lock().unwrap() = Self::open(self.dir.clone()).state.into_inner().unwrap();
    }

    /// The undo folder for a history file: beside it, with `.undo` in place of `.jsonl`.
    pub fn dir_for(history: &Path) -> PathBuf {
        history.with_extension("undo")
    }

    /// Opens (or starts) the folder. What cannot be read is left out: those changes cannot be
    /// undone, nothing else is lost.
    pub fn open(dir: PathBuf) -> Undo {
        let mut state = State::default();
        let log = std::fs::read_to_string(dir.join("log.jsonl"));
        state.whole = log.as_ref().err().is_none_or(|e| e.kind() == std::io::ErrorKind::NotFound);
        if let Ok(text) = log {
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    state.whole = false;
                    continue;
                };
                let (Some(anchor), Some(path)) = (v["anchor"].as_str(), v["path"].as_str()) else {
                    state.whole = false;
                    continue;
                };
                let path = PathBuf::from(path);
                let entry = Entry {
                    anchor: anchor.to_owned(),
                    path,
                    leads: v["leads"].as_str().map(str::to_owned),
                    before: match v.get("before") {
                        None => Before::Unknown,
                        Some(before) => before.as_str().map_or(Before::Absent, |name| {
                            Before::Blob(name.to_owned(), Sum::from_json(&v["before_sum"]))
                        }),
                    },
                    after: Sum::from_json(&v["after"]),
                    intervening_edit: v["intervening_edit"].as_bool().unwrap_or(false),
                };
                // Only a later write is of an entry before it. A row with its own "before" stays its own.
                match (entry.before == Before::Unknown).then(|| written_before(&state.entries, &entry)).flatten() {
                    Some(at) => {
                        let e = &mut state.entries[at];
                        e.after = entry.after;
                        e.intervening_edit |= entry.intervening_edit;
                    }
                    None => state.entries.push(entry),
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("staged.json"))
            && let Ok(v) = serde_json::from_str::<Value>(&text)
            && let Some(message_id) = v["message_id"].as_str()
        {
            // Of the plan, in one of an earlier version.
            let unfinished = v["unfinished"].as_bool().unwrap_or(false);
            let removed = |f: &Value| f["redo"].as_str().is_some_and(|name| mark(&dir, name).exists());
            let mut files: Vec<StagedFile> = v["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| {
                    Some(StagedFile {
                        path: PathBuf::from(f["path"].as_str()?),
                        change: FileChange::parse(f["change"].as_str()?),
                        additions: f["additions"].as_u64().unwrap_or(0) as u32,
                        deletions: f["deletions"].as_u64().unwrap_or(0) as u32,
                        redo: f["redo"].as_str().map(str::to_owned),
                        redo_sum: Sum::from_json(&f["redo_sum"]),
                        left: Sum::from_json(&f["left"]),
                        leads: f["leads"].as_str().map(str::to_owned),
                        intervening_edit: f["intervening_edit"].as_bool().unwrap_or(false),
                        to: f["to"].as_str().map(str::to_owned),
                        unfinished: f["unfinished"].as_bool().unwrap_or(unfinished) && !removed(f),
                    })
                })
                .collect();
            if v["last_first"] != true {
                files.reverse();
            }
            let anchors = serde_json::from_value(v["anchors"].clone()).unwrap_or_else(|_| vec![message_id.to_owned()]);
            state.staged = Some(Staged { anchors, message_id: message_id.to_owned(), files });
        }
        // Above the names in use too: a copy that was lost must not come back as another file's.
        let there = std::fs::read_dir(dir.join("blobs")).into_iter().flatten().flatten();
        state.next_blob = there
            .filter_map(|f| f.file_name().into_string().ok())
            .chain(state.named().map(str::to_owned))
            .filter_map(|name| name.parse::<u64>().ok())
            .max()
            .map_or(0, |n| n + 1);
        Undo {
            dir,
            state: Mutex::new(state),
            edits: Mutex::default(),
            #[cfg(test)]
            meanwhile: Mutex::default(),
            #[cfg(test)]
            disk_full: Default::default(),
        }
    }

    pub fn dir(undo: &Undo) -> &Path {
        &undo.dir
    }

    /// The files the turn of prompt `anchor` changed, each with its content before the turn
    /// (`None`: there was none), in the order first changed.
    pub fn turn_files(&self, anchor: &str) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let state = self.state.lock().unwrap();
        state
            .turn(anchor)
            .into_iter()
            .filter_map(|t| match t.before {
                Before::Unknown => None,
                Before::Absent => Some((t.path, None)),
                Before::Blob(name, sum) => Some((t.path, self.copy_bytes(&name, sum).ok())),
            })
            .collect()
    }

    pub fn staged(&self) -> Option<Staged> {
        self.state.lock().unwrap().staged.clone()
    }

    pub(crate) fn staged_message_id(&self) -> Option<String> {
        self.state.lock().unwrap().staged.as_ref().map(|staged| staged.message_id.clone())
    }

    #[cfg(test)]
    fn run_meanwhile(&self, path: &Path) {
        if let Some(run) = self.meanwhile.lock().unwrap().as_mut() {
            run(path);
        }
    }

    fn blob_path(&self, name: &str) -> PathBuf {
        self.dir.join("blobs").join(name)
    }

    // Older records lack the check. Every newly saved copy is verified before use.
    fn copy_bytes(&self, name: &str, expected: Option<Sum>) -> std::io::Result<Vec<u8>> {
        let bytes = std::fs::read(self.blob_path(name))?;
        if expected.is_some_and(|sum| Sum::of_bytes(&bytes) != sum) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Damaged undo copy"));
        }
        Ok(bytes)
    }

    fn keep(&self, state: &mut State, bytes: &[u8]) -> Result<String, String> {
        std::fs::create_dir_all(self.dir.join("blobs")).map_err(io)?;
        loop {
            let name = state.next_blob.to_string();
            state.next_blob += 1;
            // Never over a copy that is there: the folder may not have been listed whole.
            match std::fs::File::create_new(self.blob_path(&name)) {
                Ok(mut f) => {
                    let _ = std::fs::remove_file(mark(&self.dir, &name));
                    return f.write_all(bytes).and_then(|()| f.sync_all()).map(|()| name).map_err(io);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
    }

    fn drop_copy(&self, name: &str) {
        let _ = std::fs::remove_file(self.blob_path(name));
        let _ = std::fs::remove_file(mark(&self.dir, name));
    }

    /// Puts one file of a plan back. `false`: not put back, or changed since the plan was made.
    fn put_back(&self, f: &StagedFile, (now, target): &Change) -> bool {
        #[cfg(test)]
        self.run_meanwhile(&f.path);
        let place = Place::plain(f.leads.clone().unwrap_or_default());
        let Some(copy) = f.redo.as_ref().filter(|_| f.change == FileChange::Removed) else {
            return matches!(put(&f.path, &place, *now, Some(target)), Ok(true));
        };
        // Known before the file goes: if the end of the undo is not saved, a file that is not there
        // could else be one the user removed.
        let mark = mark(&self.dir, copy);
        let gone = std::fs::File::create(&mark).and_then(|f| f.sync_all()).is_ok()
            && matches!(put(&f.path, &place, *now, None), Ok(true));
        if !gone {
            let _ = std::fs::remove_file(&mark);
        }
        gone
    }

    /// Takes out of `done` what is not undone, since that undo or a Redo stopped part way. The copies
    /// nothing needs then come back.
    fn take_redone(&self, done: &mut Vec<StagedFile>) -> Vec<String> {
        let mut unused = Vec::new();
        let files: HashSet<String> = done.iter().filter(|f| f.changed()).map(StagedFile::file).collect();
        for file in files {
            let of_file = |f: &StagedFile| f.changed() && f.file() == file;
            let Some(last) = done.iter().find(|f| of_file(f)) else { continue };
            let Ok(now) = there(&last.path, &Place::plain(file.clone())) else { continue };
            if now.is(last.left) {
                continue;
            }
            let Some(at) = done.iter().rposition(|f| of_file(f) && f.replaced(&now)) else { continue };
            let mut i = 0;
            done.retain_mut(|f| {
                i += 1;
                let gone = i <= at + 1 && of_file(f);
                if gone {
                    unused.extend(f.redo.take());
                }
                !gone
            });
        }
        unused
    }

    fn log(&self, record: &Value) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        let mut f =
            std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("log.jsonl")).map_err(io)?;
        let mut line = record.to_string();
        line.push('\n');
        f.write_all(line.as_bytes()).map_err(io)
    }

    /// Before a tool changes `path` in the turn of prompt `anchor`: the file as it is, the first
    /// time only. The caller holds `edits`, so no other tool and no undo changes files meanwhile.
    pub fn before_change(&self, anchor: &str, path: &Path) -> Result<(), String> {
        // A link can lead to a name that the JSON log cannot represent. Reject it before
        // recording a copy or serializing the path while holding the state lock.
        if path.to_str().is_none() {
            return Err("Undo cannot save this file because its path is not UTF-8. No file was changed.".into());
        }
        #[cfg(test)]
        self.run_meanwhile(path);
        // Read before the state is taken: a drive may not answer for long, and a closing chat and a
        // turn that wakes by itself ask for the state.
        let place = Place::of(path);
        let bytes = match there(path, &place) {
            Ok(There::File(bytes)) => Some(bytes),
            Ok(There::Nothing) => None,
            Ok(There::Other) => return Err(format!("Undo could not keep {}: not a regular file.", path.display())),
            Err(e) => return Err(format!("Undo could not read {} to keep it: {e}", path.display())),
        };
        let after = bytes.as_deref().map(Sum::of_bytes);
        let file = place.leads;
        let mut state = self.state.lock().unwrap();
        // A child may already be waiting for edits when its parent undoes the turn.
        if state.discarded.contains(anchor)
            || state.staged.as_ref().is_some_and(|s| s.anchors.iter().any(|a| a == anchor))
        {
            return Err("The chat has a pending undo. No file was changed.".into());
        }
        if let Some(entry) = state.entries.iter_mut().find(|e| e.anchor == anchor && e.file() == file) {
            if !entry.intervening_edit && entry.after != after {
                self.log(&json!({
                    "anchor": anchor, "path": entry.path, "leads": entry.leads, "after": Sum::to_json(entry.after),
                    "intervening_edit": true,
                }))?;
                entry.intervening_edit = true;
            }
            return Ok(());
        }
        let before = match &bytes {
            Some(bytes) => Before::Blob(self.keep(&mut state, bytes)?, after),
            // A link that leads nowhere, which the write replaces.
            None if place.link.is_some() => Before::Unknown,
            None => Before::Absent,
        };
        let entry = Entry {
            anchor: anchor.to_owned(),
            path: path.to_path_buf(),
            leads: Some(file),
            before,
            after,
            intervening_edit: false,
        };
        self.log(&entry.record())?;
        state.entries.push(entry);
        Ok(())
    }

    /// After a tool wrote `written` to `path`: how the turn left it. The file is not read again: a
    /// save of the user's may have come since.
    pub fn after_change(&self, anchor: &str, path: &Path, written: &[u8]) {
        #[cfg(test)]
        self.run_meanwhile(path);
        let after = Some(Sum::of_bytes(written));
        let file = leads(path);
        let mut state = self.state.lock().unwrap();
        if let Some(e) = state.entries.iter_mut().find(|e| e.anchor == anchor && e.file() == file) {
            let row = json!({"anchor": anchor, "path": e.path, "leads": e.leads, "after": Sum::to_json(after)});
            let _ = self.log(&row);
            e.after = after;
        }
    }

    /// Undoes to `message_id`, the first of `anchors` (the prompts from it on, oldest first). With
    /// `files`, puts the files back; without, only the conversation is hidden.
    ///
    /// The plan, with a copy of every file it will replace, is saved before the first file is
    /// touched, so a failure or a crash part way leaves a staged undo that Redo can take back. A
    /// file that cannot be put back is left as it is and listed as kept.
    ///
    /// A staged undo goes on to an earlier prompt: each file goes on from the turn it was put back to,
    /// with a copy of its own for this undo, and Redo takes both back.
    pub fn stage(&self, message_id: &str, anchors: &[String], files: bool) -> Result<Staged, String> {
        let _edit = self.edits.lock().unwrap();
        // The edits lock excludes writers. Readers can still see the previous
        // boundary while the file work runs, until we publish the new one.
        let mut state = self.state.lock().unwrap().clone();
        let before = state.staged.take();
        // The turns this undo is the first to take back.
        let earlier = match &before {
            None => anchors.len(),
            Some(staged) => match anchors.iter().position(|a| *a == staged.message_id) {
                Some(at) if at > 0 => at,
                _ => return Err("That message is undone already.".into()),
            },
        };
        let mut done = before.map_or_else(Vec::new, |staged| staged.files);
        // The copies only the plan before named, if its end could not be saved.
        let mut unused = state.owed.take().map(|owed| owed.unused).unwrap_or_default();
        let mut plan: Vec<(StagedFile, Option<Change>)> = Vec::new();
        if files {
            unused.extend(self.take_redone(&mut done));
            // The last undo that put the file back.
            let undone = |file: &str| done.iter().find(|f| f.changed() && f.file() == file);
            // Each file once: back to before the earliest undone turn that touched it, if it is as
            // the latest left it and nobody changed it between the undone turns either. With an undo
            // before, that is the latest before the turn it was put back to.
            let mut files: Vec<(&String, Vec<Touched>)> = Vec::new();
            for (i, anchor) in anchors.iter().enumerate() {
                for t in state.turn(anchor) {
                    let to = |f: &StagedFile| anchors.iter().position(|a| Some(a) == f.to.as_ref()).unwrap_or(earlier);
                    if undone(&t.file).is_some_and(|f| i >= to(f)) {
                        continue;
                    }
                    match files.iter_mut().find(|(_, f)| f[0].file == t.file) {
                        Some((_, f)) => f.push(t),
                        None => files.push((anchor, vec![t])),
                    }
                }
            }
            let kept = |path: PathBuf, intervening_edit| StagedFile {
                path,
                change: FileChange::Kept,
                additions: 0,
                deletions: 0,
                redo: None,
                redo_sum: None,
                left: None,
                leads: None,
                intervening_edit,
                to: None,
                unfinished: false,
            };
            // Changed since an undo before put it back, and in no turn that this one adds.
            let mut seen: HashSet<String> = files.iter().map(|(_, t)| t[0].file.clone()).collect();
            for f in done.iter().filter(|f| f.changed()) {
                let file = f.file();
                if seen.insert(file.clone()) && !there(&f.path, &Place::plain(file)).is_ok_and(|now| f.as_left(&now)) {
                    plan.push((kept(f.path.clone(), false), None));
                }
            }
            for (to, touched) in &files {
                let path = touched[0].path.clone();
                if touched.iter().any(|e| e.intervening_edit) {
                    plan.push((kept(path, true), None));
                    continue;
                }
                let (first, last) = (&touched[0], &touched[touched.len() - 1]);
                let now = there(&path, &Place::plain(first.file.clone()));
                // Changed by hand since the undo before, though perhaps to what the turn had left.
                let by_hand = undone(&first.file).is_some_and(|f| !now.as_ref().is_ok_and(|now| f.as_left(now)));
                let now = match now {
                    Ok(There::File(bytes)) => Some(bytes),
                    Ok(There::Nothing) => None,
                    // Another file, which no turn wrote, or one that cannot be read: not "no file",
                    // so left alone.
                    Ok(There::Other) | Err(_) => {
                        plan.push((kept(path, false), None));
                        continue;
                    }
                };
                // Each later turn must have started from what the one before it left: otherwise
                // the file was changed by hand in between, and that change would be lost.
                let unbroken = touched.windows(2).all(|w| {
                    let started = match &w[1].before {
                        Before::Blob(name, sum) => self.copy_bytes(name, *sum).ok().map(|b| Some(Sum::of_bytes(&b))),
                        Before::Absent => Some(None),
                        Before::Unknown => None,
                    };
                    started.is_some_and(|started| w[0].after.contains(&started))
                });
                let target = match &first.before {
                    Before::Blob(name, sum) => self.copy_bytes(name, *sum).ok().map(Some),
                    Before::Absent => Some(None),
                    Before::Unknown => None,
                };
                let sum = now.as_deref().map(Sum::of_bytes);
                let Some(target) = target.filter(|_| unbroken && !by_hand && last.after.contains(&sum)) else {
                    plan.push((kept(path, false), None));
                    continue;
                };
                if now.is_none() && target.is_none() {
                    // Never written: nothing to put back.
                    continue;
                }
                let redo = match &now {
                    Some(bytes) => Some(self.keep(&mut state, bytes)?),
                    None => None,
                };
                let (additions, deletions) =
                    lines_changed(now.as_deref().unwrap_or_default(), target.as_deref().unwrap_or_default());
                let change = match (&now, &target) {
                    (Some(_), None) => FileChange::Removed,
                    (None, Some(_)) => FileChange::Recreated,
                    _ => FileChange::Restored,
                };
                let left = target.as_deref().map(Sum::of_bytes);
                plan.push((
                    StagedFile {
                        path,
                        change,
                        additions,
                        deletions,
                        redo,
                        redo_sum: sum,
                        left,
                        leads: Some(first.file.clone()),
                        intervening_edit: false,
                        to: Some((*to).clone()),
                        unfinished: true,
                    },
                    Some((sum, target.unwrap_or_default())),
                ));
            }
            // What the undo before left alone was looked at again, over all the undone turns.
            done.retain(StagedFile::changed);
        }
        let changes = plan.iter().any(|(_, change)| change.is_some()) || !unused.is_empty();
        let mut staged = Staged {
            anchors: anchors.to_vec(),
            message_id: message_id.to_owned(),
            files: plan.iter().map(|(f, _)| f.clone()).chain(done).collect(),
        };
        {
            let mut shared = self.state.lock().unwrap();
            self.save_staged(Some(&staged))?;
            // A chat that closes now must not save the plan before over this one.
            shared.owed = None;
        }
        for (file, (f, change)) in staged.files.iter_mut().zip(&plan) {
            let Some(change) = change else { continue };
            file.unfinished = false;
            if !self.put_back(f, change) {
                // Redo has nothing to do.
                unused.extend(file.redo.take());
                file.redo_sum = None;
                file.change = FileChange::Kept;
                file.left = None;
                file.leads = None;
                file.to = None;
            }
        }
        // Files were changed, so the undo stands also when this save fails. The plan saved first is
        // then still right for Redo, with the copies it names: it keeps a file that is not as it says.
        state.staged = Some(staged.clone());
        if changes {
            state.owed = Some(Owed { why: String::new(), unused });
            let _ = self.save_owed(&mut state);
        }
        *self.state.lock().unwrap() = state;
        Ok(staged)
    }

    /// Saves the end of a staged undo whose last save failed, if there is one.
    pub(crate) fn save_again(&self) -> Result<(), String> {
        self.save_owed(&mut self.state.lock().unwrap())
    }

    /// The same for a chat that closes. It does not wait long for an undo or a Redo that still puts
    /// files back, perhaps on a drive that does not answer.
    pub(crate) fn save_at_close(&self) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            match self.state.try_lock() {
                Ok(mut state) => {
                    let _ = self.save_owed(&mut state);
                    return;
                }
                Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    }

    /// Why the end of the staged undo is not saved, if it is not.
    pub(crate) fn unsaved(&self) -> Option<String> {
        self.state.lock().unwrap().owed.as_ref().map(|owed| owed.why.clone())
    }

    fn save_owed(&self, state: &mut State) -> Result<(), String> {
        let State { staged: Some(staged), owed: Some(owed), .. } = &mut *state else { return Ok(()) };
        if let Err(e) = self.save_staged(Some(staged)) {
            owed.why.clone_from(&e);
            return Err(e);
        }
        owed.unused.iter().for_each(|name| self.drop_copy(name));
        // The plan says now that the undo removed them.
        for copy in staged.files.iter().filter(|f| f.change == FileChange::Removed).filter_map(|f| f.redo.as_ref()) {
            let _ = std::fs::remove_file(mark(&self.dir, copy));
        }
        state.owed = None;
        Ok(())
    }

    /// A staged undo whose prompt is no longer in the conversation (it was made final, and the
    /// app stopped before this folder knew): dropped, so Redo cannot put back turns that are gone.
    /// Copies nothing names go too. Only for the session that writes the chat: another one may read
    /// the folder just before a new copy is logged.
    pub fn forget_staged_unless(&self, present: impl Fn(&str) -> bool) {
        let gone = self.state.lock().unwrap().staged.as_ref().is_some_and(|s| !present(&s.message_id));
        if gone {
            let _ = self.commit(&[]);
        }
        let state = self.state.lock().unwrap();
        // One that is there and could not be read may name copies.
        if state.staged.is_some() || matches!(self.dir.join("staged.json").try_exists(), Ok(false)) {
            prune_blobs(&self.dir, &state);
        }
    }

    fn save_staged(&self, staged: Option<&Staged>) -> Result<(), String> {
        #[cfg(test)]
        if self.disk_full.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("The disk is full.".into());
        }
        let path = self.dir.join("staged.json");
        let Some(s) = staged else {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
                _ => Ok(()),
            };
        };
        let files: Vec<Value> = s
            .files
            .iter()
            .map(|f| {
                json!({
                    "path": f.path, "change": f.change.word(), "additions": f.additions,
                    "deletions": f.deletions, "redo": f.redo, "redo_sum":Sum::to_json(f.redo_sum), "left": Sum::to_json(f.left), "leads": f.leads,
                    "intervening_edit": f.intervening_edit, "to": f.to, "unfinished": f.unfinished,
                })
            })
            .collect();
        // For earlier versions, which give up the copy of a file that is not there: not after an undo
        // that ended.
        let mut changed = s.files.iter().filter(|f| f.changed()).peekable();
        let unfinished = changed.peek().is_some() && changed.all(|f| f.unfinished);
        let plan = json!({
            "message_id": s.message_id, "anchors": s.anchors, "files": files, "unfinished": unfinished,
            "last_first": true,
        });
        crate::tools::write_atomic(&path, plan.to_string().as_bytes())
    }

    /// Redo: the conversation shows again and, with `restore_files`, each file the undo changed
    /// goes back to what it replaced, unless it was changed since. The files left as they are
    /// come back. When one cannot be replaced the others still are, and Redo can be tried again.
    pub fn redo(&self, restore_files: bool) -> Result<Vec<PathBuf>, String> {
        let _edit = self.edits.lock().unwrap();
        let Some(staged) = self.staged() else { return Ok(Vec::new()) };
        let mut kept: Vec<PathBuf> = Vec::new();
        let mut failed = None;
        if restore_files {
            let mut seen = HashSet::new();
            for (i, f) in staged.files.iter().enumerate().filter(|(_, f)| f.changed()) {
                let file = f.file();
                if !seen.insert(file.clone()) {
                    continue;
                }
                let undos: Vec<_> = staged.files[i..].iter().filter(|u| u.changed() && u.file() == file).collect();
                match self.redo_file(file, &undos) {
                    Ok(true) => {}
                    Ok(false) => kept.push(f.path.clone()),
                    Err(e) => {
                        failed.get_or_insert(e);
                    }
                }
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        // Under the lock, so that a chat that closes does not save the plan again.
        let mut state = self.state.lock().unwrap();
        self.save_staged(None)?;
        state.staged = None;
        let unused = state.owed.take().map(|owed| owed.unused).unwrap_or_default();
        drop(state);
        staged.files.iter().filter_map(|f| f.redo.as_ref()).chain(&unused).for_each(|name| self.drop_copy(name));
        Ok(kept)
    }

    /// A file that Redo put back is out of the plan at once: if Redo stops before its end, what the
    /// user then does to the file is not taken for the undo's work. Its copies go once that is saved.
    fn redone(&self, file: &str) {
        let mut state = self.state.lock().unwrap();
        let Some(staged) = &mut state.staged else { return };
        let mut unused = Vec::new();
        staged.files.retain_mut(|f| {
            let gone = f.changed() && f.file() == file;
            if gone {
                unused.extend(f.redo.take());
            }
            !gone
        });
        state.owed.get_or_insert_with(|| Owed { why: String::new(), unused: Vec::new() }).unused.extend(unused);
        let _ = self.save_owed(&mut state);
    }

    /// Puts back what the first of `undos` of a file (the last of them first) replaced. `false`: the
    /// file was changed since, or that copy is gone for good, so trying again would not help.
    fn redo_file(&self, file: String, undos: &[&StagedFile]) -> Result<bool, String> {
        let (Some(last), Some(first)) = (undos.first(), undos.last()) else { return Ok(true) };
        let bytes = match first.redo.as_ref().map(|name| self.copy_bytes(name, first.redo_sum)).transpose() {
            Ok(bytes) => bytes,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData) => {
                return Ok(false);
            }
            Err(e) => return Err(io(e)),
        };
        let place = Place::plain(file);
        let now = there(&last.path, &place).map_err(|e| format!("Redo could not read {}: {e}", last.path.display()))?;
        if now.is(bytes.as_deref().map(Sum::of_bytes)) {
            // Done by a Redo that stopped part way.
            return Ok(true);
        }
        // As the last undo left it, or one before if the last did not come to it.
        let Some(left) = undos.iter().find(|u| u.as_left(&now)) else { return Ok(false) };
        #[cfg(test)]
        self.run_meanwhile(&last.path);
        let done = put(&last.path, &place, left.left, bytes.as_deref())?;
        if done {
            self.redone(&place.leads);
        }
        Ok(done)
    }

    /// The next prompt makes the staged undo final: the undone turns' records go, and with them
    /// the files kept for them.
    pub fn commit(&self, undone: &[String]) -> Result<(), String> {
        let _edit = self.edits.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        if state.staged.is_none() {
            return Ok(());
        }
        // A log that was not read whole stays: the undone turns' rows do no harm there.
        if state.whole {
            let kept = state.entries.iter().filter(|e| !undone.contains(&e.anchor));
            let text: String = kept.map(|e| format!("{}\n", e.record())).collect();
            crate::tools::write_atomic(&self.dir.join("log.jsonl"), text.as_bytes())?;
        }
        state.entries.retain(|e| !undone.contains(&e.anchor));
        self.save_staged(None)?;
        state.discarded.extend(undone.iter().cloned());
        state.staged = None;
        state.owed = None;
        prune_blobs(&self.dir, &state);
        Ok(())
    }
}

/// The entry that `later`, a row without a "before", wrote to again, if the log tells clearly.
fn written_before(entries: &[Entry], later: &Entry) -> Option<usize> {
    let of_turn = || entries.iter().enumerate().filter(|(_, e)| e.anchor == later.anchor);
    if let Some((at, _)) = of_turn().find(|(_, e)| e.path == later.path && e.leads == later.leads) {
        return Some(at);
    }
    // Earlier versions logged a write under the spelling it was given.
    let file = later.file();
    let mut same = of_turn().filter(|(_, e)| e.file() == file);
    let (at, _) = same.next()?;
    same.next().is_none().then_some(at)
}

/// The mark that an undo removed the file that `copy` is of.
fn mark(dir: &Path, copy: &str) -> PathBuf {
    dir.join("blobs").join(format!("{copy}.removed"))
}

fn prune_blobs(dir: &Path, state: &State) {
    if !state.whole {
        return;
    }
    let used: HashSet<&str> = state.named().collect();
    for entry in std::fs::read_dir(dir.join("blobs")).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let copy = name.to_str().map(|s| s.strip_suffix(".removed").unwrap_or(s));
        if copy.is_some_and(|s| s.parse::<u64>().is_ok() && !used.contains(s)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Where `path` leads now, to compare: its folder as the system resolves it, also one that is not
/// made yet, and without regard to case on Windows and macOS, except for a name in a folder that keeps
/// two apart which differ only in that.
fn leads(path: &Path) -> String {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else { return folded(path) };
    let file = crate::path_policy::resolve_path(Path::new(""), folder).join(name);
    // A folder link can resolve to a non-UTF-8 path even when the tool's path is UTF-8.
    // Keep the exact bytes apart from normal paths (which cannot contain NUL) and from
    // older logs that replaced invalid bytes with U+FFFD. A mismatch leaves the file alone.
    if file.to_str().is_none_or(|s| s.contains('\u{fffd}')) {
        return format!("\0{:x?}", file.as_os_str().as_encoded_bytes());
    }
    if ignores_case() { folded_but(&file, heeds_case) } else { folded(&file) }
}

/// `path` in lower case, but for each name in a folder that `heeds` case.
fn folded_but(path: &Path, heeds: impl Fn(&Path) -> bool) -> String {
    let (mut folder, mut out) = (PathBuf::new(), PathBuf::new());
    for part in path.components() {
        let name = part.as_os_str().to_string_lossy();
        let lower = name.to_lowercase();
        let own = matches!(part, std::path::Component::Normal(_)) && *name != lower && heeds(&folder);
        out.push(if own { &*name } else { &lower });
        folder.push(part);
    }
    out.to_string_lossy().into_owned()
}

fn folded(path: &Path) -> String {
    let path = path.to_string_lossy();
    if ignores_case() { path.to_lowercase() } else { path.into_owned() }
}

#[cfg(test)]
thread_local!(static IGNORES_CASE: std::cell::Cell<bool> = const { std::cell::Cell::new(cfg!(any(windows, target_os = "macos"))) });

/// Whether this system's file systems mostly ignore case.
fn ignores_case() -> bool {
    #[cfg(test)]
    return IGNORES_CASE.get();
    #[cfg(not(test))]
    return cfg!(any(windows, target_os = "macos"));
}

/// Whether names that differ only in case are two files in `folder`. One that is not made yet takes it
/// from the folder it will be in.
fn heeds_case(folder: &Path) -> bool {
    let Some(folder) = folder.ancestors().find(|folder| folder.is_dir()) else { return false };
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FileCaseSensitiveInfo,
            GetFileInformationByHandleEx,
        };
        let opened = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder);
        let Ok(opened) = opened else { return false };
        let mut info = FILE_CASE_SENSITIVE_INFO { Flags: 0 };
        // SAFETY: the handle is open for the call, which fills no more than the structure's size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                opened.as_raw_handle(),
                FileCaseSensitiveInfo,
                (&raw mut info).cast(),
                size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
            )
        };
        // FILE_CS_FLAG_CASE_SENSITIVE_DIR.
        ok != 0 && info.Flags & 1 != 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(folder) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { return false };
        // SAFETY: a string that ends in a zero byte.
        unsafe { libc::pathconf(folder.as_ptr(), libc::_PC_CASE_SENSITIVE) == 1 }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = folder;
        true
    }
}

/// Which file a path names: where it leads, and, for a link, what the link says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Place {
    leads: String,
    link: Option<PathBuf>,
}

impl Place {
    pub(crate) fn of(path: &Path) -> Place {
        Place { leads: leads(path), link: std::fs::read_link(path).ok() }
    }

    /// A file, or nothing, that is no link itself.
    fn plain(leads: String) -> Place {
        Place { leads, link: None }
    }
}

/// What is at a path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum There {
    Nothing,
    File(Vec<u8>),
    /// No longer the same place, or no regular file.
    Other,
}

impl There {
    fn is(&self, expected: Option<Sum>) -> bool {
        match self {
            There::Nothing => expected.is_none(),
            There::File(bytes) => expected == Some(Sum::of_bytes(bytes)),
            There::Other => false,
        }
    }
}

/// What is at `path` now, when it still names `place`. The check to make just before a file is
/// replaced or removed. One that cannot be read is an error, not "no file".
pub(crate) fn there(path: &Path, place: &Place) -> std::io::Result<There> {
    if Place::of(path) != *place {
        return reached(path).map(|()| There::Other);
    }
    let meta = if place.link.is_some() { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) };
    match meta.and_then(|m| if m.is_file() { std::fs::read(path).map(There::File) } else { Ok(There::Other) }) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => reached(path).map(|()| There::Nothing),
        there => there,
    }
}

/// An error when nothing `path` leads through is there, not even its drive: one that is offline or
/// not plugged in tells nothing about the file.
fn reached(path: &Path) -> std::io::Result<()> {
    let real = crate::path_policy::resolve_path(Path::new(""), path);
    if real.is_relative() || real.ancestors().any(|folder| std::fs::canonicalize(folder).is_ok()) {
        return Ok(());
    }
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "its drive or share cannot be reached"))
}

/// Writes `bytes` to `path`, or removes it for `None`. `false`: the file is no longer as `expected`,
/// and is left as it is.
fn put(path: &Path, place: &Place, expected: Option<Sum>, bytes: Option<&[u8]>) -> Result<bool, String> {
    let still = || there(path, place).map(|now| now.is(expected));
    match bytes {
        Some(b) => crate::tools::write_atomic_if(path, b, still),
        None if !still().map_err(|e| format!("Undo could not read {}: {e}", path.display()))? => Ok(false),
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Undo could not remove {}: {e}", path.display()))
            }
            _ => Ok(true),
        },
    }
}

/// Lines in `to` that `from` lacks, and lines in `from` that `to` lacks, counted as multisets:
/// the card's +/- numbers, not a diff.
fn lines_changed(from: &[u8], to: &[u8]) -> (u32, u32) {
    let (from, to) = (String::from_utf8_lossy(from), String::from_utf8_lossy(to));
    let mut count: HashMap<&str, i64> = HashMap::new();
    for l in from.lines() {
        *count.entry(l).or_default() += 1;
    }
    for l in to.lines() {
        *count.entry(l).or_default() -= 1;
    }
    let deletions: i64 = count.values().filter(|&&n| n > 0).sum();
    let additions: i64 = -count.values().filter(|&&n| n < 0).sum::<i64>();
    (additions as u32, deletions as u32)
}

#[cfg(test)]
mod random_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn read(p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }

    /// One Write of the agent's in the turn of `anchor`.
    fn agent(undo: &Undo, anchor: &str, path: &Path, text: &str) {
        undo.before_change(anchor, path).unwrap();
        std::fs::write(path, text).unwrap();
        undo.after_change(anchor, path, text.as_bytes());
    }

    #[test]
    fn only_undone_children_lose_write_access() {
        let dir = tempfile::tempdir().unwrap();
        let undo = Undo::open(dir.path().join("u"));
        let file = dir.path().join("file");
        agent(&undo, "kept", &file, "first");
        let anchors = ["cut".into(), "later".into()];
        undo.stage("cut", &anchors, true).unwrap();
        agent(&undo, "kept", &file, "still working");
        assert!(undo.before_change("later", &file).is_err());
        undo.commit(&anchors).unwrap();
        assert!(undo.before_change("cut", &file).is_err());
        assert!(undo.before_change("later", &file).is_err());
        agent(&undo, "new", &file, "new turn");
    }

    #[test]
    fn a_late_child_cannot_write_while_undo_is_staged() {
        let dir = tempfile::tempdir().unwrap();
        let undo = Undo::open(dir.path().join("u"));
        let file = dir.path().join("file");
        agent(&undo, "A", &file, "created");
        undo.stage("A", &["A".into()], true).unwrap();
        assert!(undo.before_change("A", &file).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn a_damaged_copy_never_replaces_a_file_on_undo_or_redo() {
        for redo in [false, true] {
            for corruption in ["", "xxxx"] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("u");
                let file = dir.path().join("file");
                std::fs::write(&file, "mine").unwrap();
                let undo = Undo::open(path.clone());
                agent(&undo, "A", &file, "edit");
                if redo {
                    undo.stage("A", &["A".into()], true).unwrap();
                }
                let name = undo.state.lock().unwrap().named().last().unwrap().to_owned();
                std::fs::write(undo.blob_path(&name), corruption).unwrap();
                let undo = Undo::open(path);
                if redo {
                    assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&file));
                    assert_eq!(read(&file).unwrap(), "mine");
                } else {
                    assert_eq!(undo.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Kept);
                    assert_eq!(read(&file).unwrap(), "edit");
                }
            }
        }
    }

    /// Turn A makes `made` and changes `file`, turn B changes `file` again and makes `late`.
    fn two_turns(dir: &Path) -> (Undo, [PathBuf; 3]) {
        let [file, made, late] = ["file", "made", "late"].map(|name| dir.join(name));
        std::fs::write(&file, "zero").unwrap();
        let undo = Undo::open(dir.join("u"));
        agent(&undo, "A", &file, "one");
        agent(&undo, "A", &made, "made");
        agent(&undo, "B", &file, "two");
        agent(&undo, "B", &late, "late");
        (undo, [file, made, late])
    }

    #[test]
    fn an_undo_that_goes_on_to_an_earlier_prompt_is_taken_back_whole() {
        let both = ["A".to_owned(), "B".to_owned()];
        // The files with neither undo, with one of them, with both.
        for (first, second, left) in [
            (true, true, [Some("zero"), None, None]),
            (false, true, [Some("zero"), None, None]),
            (true, false, [Some("one"), Some("made"), None]),
            (false, false, [Some("two"), Some("made"), Some("late")]),
        ] {
            for reopened in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (mut undo, files) = two_turns(dir.path());
                let now = || files.each_ref().map(|f| read(f));
                let is = |texts: [Option<&str>; 3]| texts.map(|t| t.map(str::to_owned));
                undo.stage("B", &both[1..], first).unwrap();
                assert!(undo.stage("B", &both[1..], first).is_err(), "undone already");
                let staged = undo.stage("A", &both, second).unwrap();
                assert_eq!(staged.message_id, "A");
                assert_eq!(now(), is(left), "{first} {second}");
                if reopened {
                    drop(undo);
                    undo = Undo::open(dir.path().join("u"));
                }
                assert_eq!(undo.redo(true).unwrap(), Vec::<PathBuf>::new());
                assert_eq!(now(), is([Some("two"), Some("made"), Some("late")]), "{first} {second}");
                assert!(undo.staged().is_none());
                // Nothing is left of either undo.
                undo.stage("A", &both, true).unwrap();
                assert_eq!(now(), is([Some("zero"), None, None]));
            }
        }
    }

    #[test]
    fn a_file_changed_after_the_first_of_two_undos_is_kept_by_both() {
        let dir = tempfile::tempdir().unwrap();
        let (undo, [file, made, _]) = two_turns(dir.path());
        let both = ["A".to_owned(), "B".to_owned()];
        undo.stage("B", &both[1..], true).unwrap();
        std::fs::write(&file, "mine").unwrap();
        let staged = undo.stage("A", &both, true).unwrap();
        assert!(staged.files.iter().any(|f| f.path == file && f.change == FileChange::Kept));
        assert_eq!((read(&file).as_deref(), read(&made)), (Some("mine"), None));
        assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&file));
        assert_eq!((read(&file).as_deref(), read(&made).as_deref()), (Some("mine"), Some("made")));
    }

    fn left_alone(staged: &Staged) -> Vec<&PathBuf> {
        staged.files.iter().filter(|f| !f.changed()).map(|f| &f.path).collect()
    }

    #[test]
    fn a_file_changed_after_an_undo_is_named_by_the_next_and_by_redo() {
        // One that both turns wrote, and one that only the later did.
        for (which, saved) in [(0, true), (0, false), (2, true), (2, false)] {
            let dir = tempfile::tempdir().unwrap();
            let (mut undo, files) = two_turns(dir.path());
            let both = ["A".to_owned(), "B".to_owned()];
            if !saved {
                fill_disk(&undo);
            }
            undo.stage("B", &both[1..], true).unwrap();
            assert_eq!(undo.unsaved().is_none(), saved);
            drop(undo);
            undo = Undo::open(dir.path().join("u"));
            std::fs::write(&files[which], "mine").unwrap();
            assert_eq!(left_alone(&undo.stage("A", &both, true).unwrap()), [&files[which]], "{which} {saved}");
            assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&files[which]), "{which} {saved}");
            let mut whole = [Some("two"), Some("made"), Some("late")];
            whole[which] = Some("mine");
            assert_eq!(files.each_ref().map(|f| read(f)).each_ref().map(Option::as_deref), whole);
        }
    }

    #[test]
    fn a_file_the_user_deleted_before_an_undo_that_stopped_came_to_it_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let (undo, [file, made, late]) = two_turns(dir.path());
        let both = ["A".to_owned(), "B".to_owned()];
        stop_before(&undo, 0);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo.stage("B", &both[1..], true))).unwrap_err();
        drop(undo);
        std::fs::remove_file(&late).unwrap();
        let undo = Undo::open(dir.path().join("u"));
        assert_eq!(left_alone(&undo.stage("A", &both, true).unwrap()), [&late]);
        assert_eq!((read(&file).as_deref(), read(&made)), (Some("zero"), None));
        assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&late));
        assert_eq!((read(&file).as_deref(), read(&made).as_deref()), (Some("two"), Some("made")));
        assert_eq!(read(&late), None);
    }

    /// The app stops just before file `at` of an undo is put back.
    pub(super) fn stop_before(undo: &Undo, at: usize) {
        let mut n = 0;
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| {
            if n == at {
                std::panic::resume_unwind(Box::new("the app stopped"));
            }
            n += 1;
        }));
    }

    /// No later save of the plan succeeds once the first file is put back.
    pub(super) fn fill_disk(undo: &Undo) {
        let full = undo.disk_full.clone();
        let fill = move |_: &Path| full.store(true, std::sync::atomic::Ordering::Relaxed);
        *undo.meanwhile.lock().unwrap() = Some(Box::new(fill));
    }

    #[test]
    fn a_crash_in_the_second_undo_leaves_a_plan_that_redo_takes_back() {
        // Before each of the two files, and with all put back and the end not saved.
        for stop in [Some(0), Some(1), None] {
            let dir = tempfile::tempdir().unwrap();
            let (undo, files) = two_turns(dir.path());
            let both = ["A".to_owned(), "B".to_owned()];
            undo.stage("B", &both[1..], true).unwrap();
            match stop {
                Some(at) => stop_before(&undo, at),
                None => fill_disk(&undo),
            }
            let staged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo.stage("A", &both, true)));
            assert_eq!(staged.is_err(), stop.is_some(), "{stop:?}");
            drop(undo);
            let undo = Undo::open(dir.path().join("u"));
            assert_eq!(undo.staged().unwrap().message_id, "A");
            assert_eq!(undo.redo(true).unwrap(), Vec::<PathBuf>::new(), "{stop:?}");
            let now = files.each_ref().map(|f| read(f));
            assert_eq!(now.each_ref().map(Option::as_deref), [Some("two"), Some("made"), Some("late")], "{stop:?}");
        }
    }

    /// The save of the first undo's end failed; the chat closes and the app ends when the second has
    /// put one file back.
    #[test]
    fn a_chat_that_closes_during_a_second_undo_keeps_its_plan() {
        let dir = tempfile::tempdir().unwrap();
        let (undo, files) = two_turns(dir.path());
        let undo = std::sync::Arc::new(undo);
        let both = ["A".to_owned(), "B".to_owned()];
        fill_disk(&undo);
        undo.stage("B", &both[1..], true).unwrap();
        assert!(undo.unsaved().is_some());
        undo.disk_full.store(false, std::sync::atomic::Ordering::Relaxed);
        let (closes, mut first) = (undo.clone(), true);
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| {
            if !std::mem::take(&mut first) {
                closes.save_at_close();
                std::panic::resume_unwind(Box::new("the app stopped"));
            }
        }));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo.stage("A", &both, true))).unwrap_err();
        *undo.meanwhile.lock().unwrap() = None;
        drop(undo);
        let undo = Undo::open(dir.path().join("u"));
        assert_eq!(undo.staged().unwrap().message_id, "A");
        assert_eq!(undo.redo(true).unwrap(), Vec::<PathBuf>::new());
        let now = files.each_ref().map(|f| read(f));
        assert_eq!(now.each_ref().map(Option::as_deref), [Some("two"), Some("made"), Some("late")]);
    }

    #[test]
    fn a_file_deleted_after_a_redo_that_stopped_put_it_back_stays_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (undo, _) = two_turns(dir.path());
        let both = ["A".to_owned(), "B".to_owned()];
        let staged = undo.stage("A", &both, true).unwrap();
        stop_before(&undo, staged.files.len() - 1);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo.redo(true))).unwrap_err();
        drop(undo);
        let made = |f: &&StagedFile| f.change == FileChange::Removed && f.path.exists();
        let back = staged.files.iter().find(made).unwrap().path.clone();
        std::fs::remove_file(&back).unwrap();
        let undo = Undo::open(dir.path().join("u"));
        assert_eq!(undo.redo(true).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(read(&back), None);
        assert!(staged.files.iter().all(|f| f.path == back || f.path.exists()));
    }
    #[test]
    fn a_file_goes_back_whole_after_an_undo_of_the_conversation_only_in_between() {
        for first_turn_too in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (x, y) = (dir.path().join("x"), dir.path().join("y"));
            std::fs::write(&x, "x0").unwrap();
            std::fs::write(&y, "y0").unwrap();
            let undo = Undo::open(dir.path().join("u"));
            agent(&undo, "A", if first_turn_too { &x } else { &y }, "a");
            agent(&undo, "B", &x, "xb");
            agent(&undo, "B", &y, "yb");
            agent(&undo, "C", &x, "xc");
            let turns = ["A", "B", "C"].map(str::to_owned);
            undo.stage("C", &turns[2..], true).unwrap();
            undo.stage("B", &turns[1..], false).unwrap();
            let staged = undo.stage("A", &turns, true).unwrap();
            assert_eq!((read(&x).as_deref(), read(&y).as_deref()), (Some("x0"), Some("y0")), "{first_turn_too}");
            assert!(staged.files.iter().all(|f| f.change != FileChange::Kept), "{staged:?}");
            assert_eq!(undo.redo(true).unwrap(), Vec::<PathBuf>::new());
            assert_eq!((read(&x).as_deref(), read(&y).as_deref()), (Some("xc"), Some("yb")));
        }
    }

    /// Redo as builds before this change do it: each file of the plan in the order it stands there.
    fn older_redo(u: &Path) {
        let plan: Value = serde_json::from_slice(&std::fs::read(u.join("staged.json")).unwrap()).unwrap();
        for f in plan["files"].as_array().unwrap().iter().filter(|f| f["change"] != "kept") {
            let path = Path::new(f["path"].as_str().unwrap());
            let copy = f["redo"].as_str().map(|name| std::fs::read(u.join("blobs").join(name)).unwrap());
            let now = std::fs::read(path).ok().as_deref().map(Sum::of_bytes);
            let unclear = plan["unfinished"] == true && now.is_none();
            if now == copy.as_deref().map(Sum::of_bytes) || unclear || now != Sum::from_json(&f["left"]) {
                continue;
            }
            copy.map_or_else(|| std::fs::remove_file(path).unwrap(), |copy| std::fs::write(path, copy).unwrap());
        }
    }

    #[test]
    fn an_older_version_redoes_a_file_undone_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (undo, files) = two_turns(dir.path());
        let both = ["A".to_owned(), "B".to_owned()];
        undo.stage("B", &both[1..], true).unwrap();
        undo.stage("A", &both, true).unwrap();
        drop(undo);
        older_redo(&dir.path().join("u"));
        let now = files.each_ref().map(|f| read(f));
        assert_eq!(now.each_ref().map(Option::as_deref), [Some("two"), Some("made"), Some("late")]);
    }

    /// A plan of a build before this change, and one of a build that kept the first of two undos first.
    #[test]
    fn plans_of_earlier_versions_are_redone() {
        for twice in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (undo, files) = two_turns(dir.path());
            let both = ["A".to_owned(), "B".to_owned()];
            if twice {
                undo.stage("B", &both[1..], true).unwrap();
            }
            undo.stage("A", &both, true).unwrap();
            drop(undo);
            let plan = dir.path().join("u/staged.json");
            let mut old: Value = serde_json::from_slice(&std::fs::read(&plan).unwrap()).unwrap();
            let first_undo_first = old.as_object_mut().unwrap().remove("last_first").is_none();
            let rows = old["files"].as_array_mut().unwrap();
            if !first_undo_first {
                rows.reverse();
            }
            for row in rows {
                row.as_object_mut().unwrap().retain(|name, _| !matches!(name.as_str(), "to" | "unfinished"));
            }
            std::fs::write(&plan, old.to_string()).unwrap();
            assert_eq!(Undo::open(dir.path().join("u")).redo(true).unwrap(), Vec::<PathBuf>::new());
            let now = files.each_ref().map(|f| read(f));
            assert_eq!(now.each_ref().map(Option::as_deref), [Some("two"), Some("made"), Some("late")], "{twice}");
        }
    }
    /// The user saves `mine` once the plan is made, just before that file is put back.
    fn save_meanwhile(undo: &Undo, mine: &Path) {
        let mine = mine.to_path_buf();
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |path| {
            if path == mine {
                std::fs::write(path, "mine").unwrap();
            }
        }));
    }

    #[test]
    fn a_hand_edit_inside_a_turn_is_kept_after_a_later_undo_is_final() {
        let dir = tempfile::tempdir().unwrap();
        let (f, g) = (dir.path().join("f.txt"), dir.path().join("g.txt"));
        let undo = Undo::open(dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        agent(&undo, "A", &f, "b");
        std::fs::write(&f, "by hand").unwrap();
        agent(&undo, "A", &f, "by hand, and c");
        agent(&undo, "B", &g, "made");
        undo.stage("B", &["B".into()], true).unwrap();
        undo.commit(&["B".into()]).unwrap();
        drop(undo);
        let undo = Undo::open(dir.path().join("u"));
        let staged = undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!((staged.files[0].change, staged.files[0].intervening_edit), (FileChange::Kept, true));
        assert_eq!(read(&f).as_deref(), Some("by hand, and c"));
    }

    #[test]
    fn a_file_saved_while_the_undo_runs_is_kept() {
        for made in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (f, g) = (dir.path().join("f.txt"), dir.path().join("g.txt"));
            let undo = Undo::open(dir.path().join("u"));
            std::fs::write(&f, "a").unwrap();
            if !made {
                std::fs::write(&g, "a").unwrap();
            }
            agent(&undo, "A", &f, "b");
            agent(&undo, "A", &g, "b");
            save_meanwhile(&undo, &g);
            let staged = undo.stage("A", &["A".into()], true).unwrap();
            assert_eq!(read(&g).as_deref(), Some("mine"), "made: {made}");
            assert_eq!(read(&f).as_deref(), Some("a"));
            let changes: Vec<_> = staged.files.iter().map(|f| f.change).collect();
            assert_eq!(changes, [FileChange::Restored, FileChange::Kept]);
            // Saved so too, and Redo leaves it.
            let undo = Undo::open(dir.path().join("u"));
            assert_eq!(undo.staged(), Some(staged));
            undo.redo(true).unwrap();
            assert_eq!((read(&f).as_deref(), read(&g).as_deref()), (Some("b"), Some("mine")));
        }
    }

    #[test]
    fn a_file_saved_while_the_redo_runs_is_kept() {
        for made in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (f, g) = (dir.path().join("f.txt"), dir.path().join("g.txt"));
            let undo = Undo::open(dir.path().join("u"));
            std::fs::write(&f, "a").unwrap();
            if !made {
                std::fs::write(&g, "a").unwrap();
            }
            agent(&undo, "A", &f, "b");
            agent(&undo, "A", &g, "b");
            undo.stage("A", &["A".into()], true).unwrap();
            save_meanwhile(&undo, &g);
            assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&g), "made: {made}");
            assert_eq!((read(&f).as_deref(), read(&g).as_deref()), (Some("b"), Some("mine")));
            assert!(undo.staged().is_none());
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn two_spellings_of_one_file_are_one_entry_when_the_log_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let (f, other) = (dir.path().join("f.txt"), dir.path().join("F.TXT"));
        let undo = Undo::open(dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        agent(&undo, "A", &f, "b");
        agent(&undo, "A", &other, "c");
        drop(undo);
        let undo = Undo::open(dir.path().join("u"));
        let staged = undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(staged.files.len(), 1);
        assert_eq!(staged.files[0].change, FileChange::Restored);
        assert_eq!(read(&f).as_deref(), Some("a"));
    }

    /// Logs of earlier versions: each write under the spelling it was given, and, once an undo was
    /// final, the two entries that made of one file.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_older_log_with_two_spellings_can_be_undone() {
        let sum = |text: &str| Sum::to_json(Some(Sum::of_bytes(text.as_bytes())));
        for rewritten in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (f, other) = (dir.path().join("f.txt"), dir.path().join("F.TXT"));
            std::fs::write(&f, "c").unwrap();
            let u = dir.path().join("u");
            std::fs::create_dir_all(u.join("blobs")).unwrap();
            std::fs::write(u.join("blobs").join("0"), "a").unwrap();
            let mut last = json!({"anchor": "A", "path": other, "after": sum("c")});
            if rewritten {
                last["before"] = Value::Null;
            }
            let first = json!({"anchor": "A", "path": f, "before": "0", "after": sum("b")});
            std::fs::write(u.join("log.jsonl"), format!("{first}\n{last}\n")).unwrap();
            let staged = Undo::open(u).stage("A", &["A".into()], true).unwrap();
            assert_eq!(staged.files.len(), 1);
            assert_eq!(staged.files[0].change, FileChange::Restored, "rewritten: {rewritten}");
            assert_eq!(read(&f).as_deref(), Some("a"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn redo_keeps_a_file_it_cannot_read() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        let undo = Undo::open(dir.path().join("u"));
        agent(&undo, "A", &f, "made");
        undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(read(&f), None);
        std::fs::write(&f, "mine").unwrap();
        // Others may replace or remove the file (FILE_SHARE_DELETE), not read it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(4).open(&f).unwrap();
        let redone = undo.redo(true);
        drop(held);
        redone.unwrap_err();
        assert_eq!(read(&f).as_deref(), Some("mine"));
        assert_eq!(std::fs::read_dir(dir.path().join("u").join("blobs")).unwrap().count(), 1, "its copy stays");
        assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&f), "tried again");
        assert_eq!(read(&f).as_deref(), Some("mine"));
    }

    #[test]
    fn a_save_right_after_the_agents_write_is_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        let undo = Undo::open(dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        undo.before_change("A", &f).unwrap();
        std::fs::write(&f, "b").unwrap();
        std::fs::write(&f, "mine").unwrap();
        undo.after_change("A", &f, b"b");
        let staged = undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(staged.files[0].change, FileChange::Kept);
        assert_eq!(read(&f).as_deref(), Some("mine"));
    }

    /// A junction on Windows, which needs no rights.
    fn link(at: &Path, target: &Path) {
        #[cfg(windows)]
        {
            let made =
                std::process::Command::new("cmd").args(["/D", "/C", "mklink", "/J"]).arg(at).arg(target).output();
            assert!(made.unwrap().status.success());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    fn unlink(at: &Path) {
        if cfg!(windows) { std::fs::remove_dir(at).unwrap() } else { std::fs::remove_file(at).unwrap() }
    }

    /// The log as earlier versions wrote it: without where each path led.
    fn as_older(u: &Path) {
        let log = u.join("log.jsonl");
        let rows = std::fs::read_to_string(&log).unwrap();
        let rows = rows.lines().map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            row.as_object_mut().unwrap().remove("leads");
            format!("{row}\n")
        });
        let rows: String = rows.collect();
        std::fs::write(log, rows).unwrap();
    }

    fn sum(text: &str) -> Value {
        Sum::to_json(Some(Sum::of_bytes(text.as_bytes())))
    }

    /// An undo folder with these rows in its log, and blob 0 with "a".
    fn logged(u: &Path, rows: &[Value]) {
        std::fs::create_dir_all(u.join("blobs")).unwrap();
        std::fs::write(u.join("blobs").join("0"), "a").unwrap();
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(u.join("log.jsonl"), rows).unwrap();
    }

    #[test]
    fn two_files_that_a_link_makes_one_for_a_while_stay_two() {
        for older in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (a, b, away, u) =
                (dir.path().join("A"), dir.path().join("B"), dir.path().join("away"), dir.path().join("u"));
            let (fa, fb) = (a.join("config.txt"), b.join("config.txt"));
            for (folder, file, text) in [(&a, &fa, "a0"), (&b, &fb, "b0")] {
                std::fs::create_dir(folder).unwrap();
                std::fs::write(file, text).unwrap();
            }
            let undo = Undo::open(u.clone());
            agent(&undo, "A", &fa, "a1");
            agent(&undo, "A", &fb, "b1");
            drop(undo);
            if older {
                as_older(&u);
            }
            std::fs::rename(&b, &away).unwrap();
            link(&b, &a);
            // Opened, and the log written anew, while B leads to A.
            let undo = Undo::open(u.clone());
            undo.stage("Z", &["Z".into()], true).unwrap();
            undo.commit(&["Z".into()]).unwrap();
            drop(undo);
            unlink(&b);
            std::fs::rename(&away, &b).unwrap();
            let staged = Undo::open(u).stage("A", &["A".into()], true).unwrap();
            let changes: Vec<_> = staged.files.iter().map(|f| f.change).collect();
            assert_eq!(changes, [FileChange::Restored; 2], "older: {older}");
            assert_eq!((read(&fa).as_deref(), read(&fb).as_deref()), (Some("a0"), Some("b0")));
        }
    }

    // A Mac's disk refuses names that are not UTF-8.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn undo_distinguishes_folders_whose_names_look_the_same_after_lossy_conversion() {
        use std::os::unix::ffi::OsStrExt as _;
        for redo in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let a = dir.path().join(std::ffi::OsStr::from_bytes(b"folder-\xff"));
            let b = dir.path().join(std::ffi::OsStr::from_bytes(b"folder-\xfe"));
            std::fs::create_dir(&a).unwrap();
            std::fs::create_dir(&b).unwrap();
            let alias = dir.path().join("alias");
            link(&alias, &a);
            let file = alias.join("file");
            std::fs::write(&file, "old").unwrap();
            let log = dir.path().join("u");
            let undo = Undo::open(log.clone());
            agent(&undo, "A", &file, "new");
            if redo {
                undo.stage("A", &["A".into()], true).unwrap();
            }
            drop(undo);
            unlink(&alias);
            link(&alias, &b);
            let mine = if redo { "old" } else { "new" };
            std::fs::write(&file, mine).unwrap();
            let reopened = Undo::open(log);
            if redo {
                assert_eq!(reopened.redo(true).unwrap(), std::slice::from_ref(&file));
            } else {
                assert_eq!(reopened.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Kept);
            }
            assert_eq!(read(&file).as_deref(), Some(mine));
        }
    }

    #[test]
    fn a_path_that_leads_elsewhere_now_is_kept() {
        for redo in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (a, b, l) = (dir.path().join("A"), dir.path().join("B"), dir.path().join("L"));
            std::fs::create_dir(&a).unwrap();
            std::fs::create_dir(&b).unwrap();
            link(&l, &a);
            let f = l.join("f.txt");
            std::fs::write(&f, "old").unwrap();
            let undo = Undo::open(dir.path().join("u"));
            agent(&undo, "A", &f, "new");
            if redo {
                undo.stage("A", &["A".into()], true).unwrap();
            }
            unlink(&l);
            link(&l, &b);
            // The other folder has the same text there.
            let same = if redo { "old" } else { "new" };
            std::fs::write(&f, same).unwrap();
            if redo {
                assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&f));
            } else {
                assert_eq!(undo.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Kept);
            }
            assert_eq!(read(&b.join("f.txt")).as_deref(), Some(same));
        }
    }

    #[test]
    fn an_undo_whose_later_save_fails_can_still_be_redone() {
        let dir = tempfile::tempdir().unwrap();
        let (f, g, u) = (dir.path().join("f.txt"), dir.path().join("g.txt"), dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        std::fs::write(&g, "a").unwrap();
        let undo = Undo::open(u.clone());
        agent(&undo, "A", &f, "b");
        agent(&undo, "A", &g, "b");
        let (mine, plan) = (g.clone(), u.join("staged.json"));
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |path| {
            if path == mine {
                std::fs::write(path, "mine").unwrap();
                std::fs::remove_file(&plan).unwrap();
                std::fs::create_dir_all(plan.join("in the way")).unwrap();
            }
        }));
        let staged = undo.stage("A", &["A".into()], true);
        assert_eq!(read(&f).as_deref(), Some("a"));
        assert_eq!(undo.staged(), Some(staged.unwrap()));
        assert_eq!(std::fs::read_dir(u.join("blobs")).unwrap().count(), 4, "the saved plan names both copies");
        std::fs::remove_dir_all(u.join("staged.json")).unwrap();
        *undo.meanwhile.lock().unwrap() = None;
        undo.redo(true).unwrap();
        assert_eq!((read(&f).as_deref(), read(&g).as_deref()), (Some("b"), Some("mine")));
    }

    #[test]
    fn a_staged_undo_is_never_half_written() {
        let dir = tempfile::tempdir().unwrap();
        let (f, u) = (dir.path().join("f.txt"), dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        let undo = Undo::open(u.clone());
        agent(&undo, "A", &f, "b");
        let (plan, first) = (u.join("staged.json"), dir.path().join("first.json"));
        let to = first.clone();
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |path| {
            std::fs::write(path, "mine").unwrap();
            std::fs::hard_link(&plan, &to).unwrap();
        }));
        undo.stage("A", &["A".into()], true).unwrap();
        assert!(read(&u.join("staged.json")).unwrap().contains("\"kept\""));
        assert!(!read(&first).unwrap().contains("\"kept\""), "a new file replaces the old one whole");
    }

    #[test]
    fn a_write_without_its_first_record_does_not_make_the_file_new() {
        let dir = tempfile::tempdir().unwrap();
        let (f, u) = (dir.path().join("f.txt"), dir.path().join("u"));
        std::fs::write(&f, "b").unwrap();
        logged(&u, &[json!({"anchor": "A", "path": f, "after": sum("b")})]);
        for _ in 0..2 {
            let undo = Undo::open(u.clone());
            let staged = undo.stage("A", &["A".into()], true).unwrap();
            assert_eq!(staged.files[0].change, FileChange::Kept);
            assert_eq!(read(&f).as_deref(), Some("b"));
            undo.redo(true).unwrap();
            // Unknown also in the log written anew.
            undo.stage("Z", &["Z".into()], true).unwrap();
            undo.commit(&["Z".into()]).unwrap();
        }
    }

    /// Rewritten by an earlier version, a log no longer tells which spelling was written last.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_older_log_with_alternating_spellings_accepts_what_the_agent_wrote_only() {
        for (now, change) in [("d", FileChange::Restored), ("c", FileChange::Restored), ("by hand", FileChange::Kept)] {
            let dir = tempfile::tempdir().unwrap();
            let (f, other, u) = (dir.path().join("f.txt"), dir.path().join("F.TXT"), dir.path().join("u"));
            std::fs::write(&f, now).unwrap();
            logged(
                &u,
                &[
                    json!({"anchor": "A", "path": f, "before": "0", "after": sum("d")}),
                    json!({"anchor": "A", "path": other, "before": null, "after": sum("c")}),
                ],
            );
            let staged = Undo::open(u).stage("A", &["A".into()], true).unwrap();
            assert_eq!((staged.files.len(), staged.files[0].change), (1, change), "{now}");
            assert_eq!(read(&f).as_deref(), Some(if change == FileChange::Kept { now } else { "a" }));
        }
    }

    #[test]
    fn a_file_that_was_never_there_is_not_made() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        let undo = Undo::open(dir.path().join("u"));
        // The write failed after its record was made.
        undo.before_change("A", &f).unwrap();
        undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(read(&f), None);
        undo.redo(true).unwrap();
        assert_eq!(read(&f), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_redo_goes_on_after_a_file_it_cannot_replace_and_can_be_tried_again() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let files = ["f.txt", "g.txt", "h.txt"].map(|name| dir.path().join(name));
        let undo = Undo::open(dir.path().join("u"));
        for f in &files {
            std::fs::write(f, "a").unwrap();
            agent(&undo, "A", f, "b");
        }
        undo.stage("A", &["A".into()], true).unwrap();
        // Others may read the file (FILE_SHARE_READ), not replace it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&files[1]).unwrap();
        undo.redo(true).unwrap_err();
        assert_eq!(files.each_ref().map(|f| read(f).unwrap()), ["b", "a", "b"]);
        drop(held);
        assert!(undo.redo(true).unwrap().is_empty(), "nothing changed after the undo");
        assert_eq!(files.each_ref().map(|f| read(f).unwrap()), ["b", "b", "b"]);
    }

    /// A tool context whose user saves "mine" at the `at`th moment: 1, before the tool writes; 2,
    /// right after.
    fn tools(dir: &Path, at: u32) -> crate::tools::Context {
        let undo = Undo::open(dir.join("u"));
        let mut n = 0;
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |path| {
            n += 1;
            if n == at {
                std::fs::write(path, "mine").unwrap();
            }
        }));
        let cx = crate::tools::Context::new(dir.to_path_buf()).with_undo(std::sync::Arc::new(undo));
        cx.set_anchor(Some("A".into()));
        cx
    }

    fn call(cx: &crate::tools::Context, edit: bool, f: &Path, old: &str, new: &str) -> Result<String, String> {
        use crate::tools::Handler as _;
        let input = if edit {
            json!({"file_path": f, "old_string": old, "new_string": new})
        } else {
            json!({"file_path": f, "content": new})
        };
        let input = input.as_object().unwrap();
        if edit { crate::tools::Edit.call(cx, input) } else { crate::tools::Write.call(cx, input) }
    }

    #[test]
    fn a_save_while_a_tool_writes_is_not_overwritten() {
        for (edit, existed) in [(true, true), (false, true), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("f.txt");
            let cx = tools(dir.path(), 1);
            if existed {
                std::fs::write(&f, "text").unwrap();
                cx.note_read(&f);
            }
            let why = call(&cx, edit, &f, "text", "agent").unwrap_err();
            assert!(why.contains("changed since it was read"), "{why}");
            assert_eq!(read(&f).as_deref(), Some("mine"), "edit: {edit}, existed: {existed}");
        }
    }

    #[test]
    fn a_save_right_after_a_tools_write_must_be_read_first() {
        for edit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("f.txt");
            let cx = tools(dir.path(), 2);
            std::fs::write(&f, "text").unwrap();
            cx.note_read(&f);
            call(&cx, edit, &f, "text", "agent").unwrap();
            let why = call(&cx, false, &f, "", "agent again").unwrap_err();
            assert!(why.contains("changed since it was read"), "{why}");
            assert_eq!(read(&f).as_deref(), Some("mine"), "edit: {edit}");
        }
    }

    /// `false`: the system does not make such a folder here.
    fn made_to_heed_case(dir: &Path) -> bool {
        #[cfg(windows)]
        let _ = std::process::Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(dir)
            .arg("enable")
            .output();
        std::fs::write(dir.join("Case"), "").unwrap();
        let heeds = !dir.join("case").exists();
        if !heeds {
            println!("skipped: this folder ignores case");
        }
        heeds
    }

    #[test]
    fn two_files_whose_names_differ_only_in_case_are_put_back_each() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("cs");
        std::fs::create_dir(&at).unwrap();
        if !made_to_heed_case(&at) {
            return;
        }
        // As on Windows and macOS, also where the test runs on another system.
        IGNORES_CASE.set(true);
        let (big, small) = (at.join("Notes.txt"), at.join("notes.txt"));
        std::fs::write(&big, "big").unwrap();
        std::fs::write(&small, "small").unwrap();
        let undo = Undo::open(dir.path().join("u"));
        agent(&undo, "A", &big, "new big");
        agent(&undo, "A", &small, "new small");
        let staged = undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(staged.files.len(), 2);
        assert_eq!((read(&big).as_deref(), read(&small).as_deref()), (Some("big"), Some("small")));
        undo.redo(true).unwrap();
        assert_eq!((read(&big).as_deref(), read(&small).as_deref()), (Some("new big"), Some("new small")));
        // Elsewhere two spellings are one file.
        IGNORES_CASE.set(cfg!(any(windows, target_os = "macos")));
    }

    /// `Film` and `film` in a folder that heeds case are two, also where they themselves do not.
    #[test]
    fn a_name_keeps_its_case_only_in_a_folder_that_heeds_it() {
        let heeds = |folder: &Path| folder.ends_with("Cs");
        let key = |path: &str| folded_but(&path.split('/').collect::<PathBuf>(), heeds);
        assert_ne!(key("Top/Cs/Film/Notes.txt"), key("Top/Cs/film/Notes.txt"));
        assert_eq!(key("Top/Cs/Film/Notes.txt"), key("top/Cs/Film/notes.txt"));
        // Elsewhere it is what an earlier version saved: the whole path in lower case.
        for path in ["Top/Film/Notes.TXT", "Çay/İki.txt"] {
            assert_eq!(key(path), path.split('/').collect::<PathBuf>().to_string_lossy().to_lowercase());
        }
        let real = tempfile::tempdir().unwrap().path().join("Notes.txt");
        assert_eq!(folded_but(&real, |_| false), real.to_string_lossy().to_lowercase());
    }

    /// The link of a write may change, and its file may be another's, before the tool looks where it led.
    #[test]
    fn a_file_written_through_a_link_that_broke_is_kept_and_named() {
        for (existed, others, gone) in
            [(false, false, false), (false, true, false), (true, false, false), (false, false, true)]
        {
            let dir = tempfile::tempdir().unwrap();
            let (f, l) = (dir.path().join("f.txt"), dir.path().join("l.txt"));
            if !file_link(&l, Path::new("f.txt")) {
                return;
            }
            let cx = tools(dir.path(), 0);
            if existed {
                std::fs::write(&f, "text").unwrap();
                cx.note_read(&f);
            }
            let (mut n, file, link) = (0, f.clone(), l.clone());
            *cx.undo.as_ref().unwrap().meanwhile.lock().unwrap() = Some(Box::new(move |_| {
                n += 1;
                if n == 2 {
                    std::fs::remove_file(&link).unwrap();
                    file_link(&link, Path::new("nowhere"));
                    if others {
                        std::fs::write(&file, "mine").unwrap();
                    }
                    if gone {
                        std::fs::remove_file(&file).unwrap();
                    }
                }
            }));
            let wrote = call(&cx, existed, &l, "text", "agent");
            if gone {
                assert!(wrote.as_ref().is_err_and(|why| why.contains("could not be found afterwards")), "{wrote:?}");
                continue;
            }
            let said = wrote.unwrap();
            assert!(said.contains("does not lead to this file") && said.contains("f.txt"), "{said}");
            assert_eq!(read(&f).as_deref(), Some(if others { "mine" } else { "agent" }));
            // Undo knows of the write, and leaves what is someone else's.
            cx.undo.as_ref().unwrap().stage("A", &["A".into()], true).unwrap();
            let left = match (existed, others) {
                (true, _) => Some("text"),
                (_, true) => Some("mine"),
                _ => None,
            };
            assert_eq!(read(&f).as_deref(), left);
        }
    }

    /// The chat's other window may have kept a file and not logged it yet.
    #[test]
    fn only_the_window_that_writes_the_chat_clears_unused_copies() {
        let dir = tempfile::tempdir().unwrap();
        let u = dir.path().join("u");
        logged(&u, &[]);
        let undo = Undo::open(u.clone());
        assert!(u.join("blobs").join("0").exists());
        undo.forget_staged_unless(|_| true);
        assert!(!u.join("blobs").join("0").exists());
    }

    #[test]
    fn a_log_that_was_not_read_whole_is_not_written_anew() {
        let dir = tempfile::tempdir().unwrap();
        let u = dir.path().join("u");
        logged(&u, &[json!({"anchor": "A", "path": "f.txt", "before": "0", "after": sum("b")})]);
        let mut log = std::fs::read(u.join("log.jsonl")).unwrap();
        log.extend_from_slice(b"\xFF\n");
        std::fs::write(u.join("log.jsonl"), &log).unwrap();
        let undo = Undo::open(u.clone());
        undo.stage("Z", &["Z".into()], true).unwrap();
        undo.commit(&["Z".into()]).unwrap();
        assert_eq!(std::fs::read(u.join("log.jsonl")).unwrap(), log);
        assert!(u.join("blobs").join("0").exists());
    }

    /// A symbolic link to a file. `false`: this user has not the right that Windows asks for.
    pub(crate) fn file_link(at: &Path, target: &Path) -> bool {
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(target, at);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, at);
        // ERROR_PRIVILEGE_NOT_HELD.
        if cfg!(windows) && made.as_ref().is_err_and(|e| e.raw_os_error() == Some(1314)) {
            println!("skipped: no right to make symbolic links");
            return false;
        }
        made.unwrap();
        true
    }

    fn is_link(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// A tool context in which `user` acts once, just before a tool writes.
    fn tools_and(dir: &Path, user: impl FnOnce() + Send + 'static) -> crate::tools::Context {
        let cx = tools(dir, 0);
        let mut user = Some(user);
        let hook = move |_: &Path| user.take().into_iter().for_each(|user| user());
        *cx.undo.as_ref().unwrap().meanwhile.lock().unwrap() = Some(Box::new(hook));
        cx
    }

    #[test]
    fn a_folder_link_that_changes_while_files_are_put_back_is_kept() {
        for redo in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (a, b, l) = (dir.path().join("A"), dir.path().join("B"), dir.path().join("L"));
            std::fs::create_dir(&a).unwrap();
            std::fs::create_dir(&b).unwrap();
            link(&l, &a);
            let f = l.join("f.txt");
            std::fs::write(&f, "old").unwrap();
            let undo = Undo::open(dir.path().join("u"));
            agent(&undo, "A", &f, "new");
            if redo {
                undo.stage("A", &["A".into()], true).unwrap();
            }
            let same = if redo { "old" } else { "new" };
            std::fs::write(b.join("f.txt"), same).unwrap();
            let to = b.clone();
            *undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| {
                unlink(&l);
                link(&l, &to);
            }));
            if redo {
                assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&f));
            } else {
                assert_eq!(undo.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Kept);
            }
            assert_eq!(read(&b.join("f.txt")).as_deref(), Some(same), "redo: {redo}");
        }
    }

    /// An undo may still put back a file on a drive that does not answer when its chat closes.
    #[test]
    fn a_closing_chat_does_not_wait_long_for_an_undo_that_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let undo = Undo::open(dir.path().join("undo"));
        let runs = undo.state.lock().unwrap();
        std::thread::scope(|scope| {
            let (done, closed) = std::sync::mpsc::channel();
            let undo = &undo;
            scope.spawn(move || {
                undo.save_at_close();
                done.send(()).unwrap();
            });
            let closed = closed.recv_timeout(std::time::Duration::from_secs(10));
            drop(runs);
            closed.expect("the close waited for the undo");
        });
    }

    #[test]
    fn a_folder_link_that_changes_while_a_tool_writes_is_not_followed() {
        for edit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (a, b, l) = (dir.path().join("A"), dir.path().join("B"), dir.path().join("L"));
            for folder in [&a, &b] {
                std::fs::create_dir(folder).unwrap();
                std::fs::write(folder.join("f.txt"), "text").unwrap();
            }
            link(&l, &a);
            let (at, to) = (l.clone(), b.clone());
            let cx = tools_and(dir.path(), move || {
                unlink(&at);
                link(&at, &to);
            });
            cx.note_read(&l.join("f.txt"));
            let why = call(&cx, edit, &l.join("f.txt"), "text", "agent").unwrap_err();
            assert!(why.contains("changed since it was read"), "{why}");
            assert_eq!(read(&b.join("f.txt")).as_deref(), Some("text"), "edit: {edit}");
        }
    }

    #[test]
    fn a_file_the_user_replaced_with_a_link_is_kept() {
        for meanwhile in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (f, other) = (dir.path().join("f.txt"), dir.path().join("other.txt"));
            std::fs::write(&other, "made").unwrap();
            if !file_link(&f, &other) {
                return;
            }
            std::fs::remove_file(&f).unwrap();
            let undo = Undo::open(dir.path().join("u"));
            agent(&undo, "A", &f, "made");
            let at = f.clone();
            let user = move || {
                std::fs::remove_file(&at).unwrap();
                assert!(file_link(&at, &other));
            };
            if meanwhile {
                *undo.meanwhile.lock().unwrap() = Some(Box::new(move |_| user()));
            } else {
                user();
            }
            assert_eq!(undo.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Kept);
            assert!(is_link(&f), "meanwhile: {meanwhile}");
        }
    }

    #[test]
    fn redo_keeps_a_link_that_leads_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        let undo = Undo::open(dir.path().join("u"));
        agent(&undo, "A", &f, "made");
        undo.stage("A", &["A".into()], true).unwrap();
        if !file_link(&f, &dir.path().join("nowhere")) {
            return;
        }
        assert_eq!(undo.redo(true).unwrap(), std::slice::from_ref(&f));
        assert!(is_link(&f));
    }

    #[test]
    fn a_file_replaced_with_a_link_while_a_tool_writes_is_kept() {
        for edit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (f, other) = (dir.path().join("f.txt"), dir.path().join("other.txt"));
            std::fs::write(&other, "text").unwrap();
            if !file_link(&f, &other) {
                return;
            }
            std::fs::remove_file(&f).unwrap();
            std::fs::write(&f, "text").unwrap();
            let at = f.clone();
            let cx = tools_and(dir.path(), move || {
                std::fs::remove_file(&at).unwrap();
                assert!(file_link(&at, &other));
            });
            cx.note_read(&f);
            let why = call(&cx, edit, &f, "text", "agent").unwrap_err();
            assert!(why.contains("changed since it was read"), "{why}");
            assert!(is_link(&f), "edit: {edit}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_non_utf8_name_does_not_break_undo() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        let target = dir.path().join(std::ffi::OsStr::from_bytes(b"target-\xff"));
        assert!(file_link(&link, &target));
        let cx = tools(dir.path(), 0);
        let why = call(&cx, false, &link, "", "agent").unwrap_err();
        assert!(why.contains("UTF-8"), "{why}");
        assert!(is_link(&link));
        assert!(!target.try_exists().unwrap());

        let other = dir.path().join("other");
        call(&cx, false, &other, "", "agent").unwrap();
        cx.undo.as_ref().unwrap().stage("A", &["A".into()], true).unwrap();
        assert!(!other.try_exists().unwrap());
    }

    /// Write and Edit change the file a link leads to, and Undo and Redo that same file. The link stays.
    #[test]
    fn a_write_through_a_file_link_changes_its_target() {
        for (edit, dangling) in [(false, false), (true, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("folder");
            std::fs::create_dir(&folder).unwrap();
            let (f, target) = (dir.path().join("f.txt"), folder.join("target.txt"));
            if !file_link(&f, &target) {
                return;
            }
            let cx = tools(dir.path(), 0);
            if !dangling {
                std::fs::write(&target, "text").unwrap();
                cx.note_read(&f);
            }
            call(&cx, edit, &f, "text", "agent").unwrap();
            assert!(is_link(&f), "edit: {edit}, dangling: {dangling}");
            assert_eq!(read(&target).as_deref(), Some("agent"));
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing is left beside it");
            // Known from the write, by either name.
            call(&cx, true, &target, "agent", "agent 2").unwrap();
            call(&cx, true, &f, "agent 2", "agent 3").unwrap();
            let undo = cx.undo.as_ref().unwrap();
            let staged = undo.stage("A", &["A".into()], true).unwrap();
            let (change, text) =
                if dangling { (FileChange::Removed, None) } else { (FileChange::Restored, Some("text")) };
            assert_eq!(staged.files.iter().map(|f| f.change).collect::<Vec<_>>(), [change]);
            assert_eq!((read(&target).as_deref(), is_link(&f)), (text, true));
            assert!(undo.redo(true).unwrap().is_empty());
            assert_eq!((read(&target).as_deref(), is_link(&f)), (Some("agent 3"), true));
        }
    }

    #[test]
    fn a_file_link_that_changes_while_a_tool_writes_is_not_followed() {
        for edit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (f, a, b) = (dir.path().join("f.txt"), dir.path().join("a.txt"), dir.path().join("b.txt"));
            std::fs::write(&a, "text").unwrap();
            std::fs::write(&b, "text").unwrap();
            if !file_link(&f, &a) {
                return;
            }
            let (at, to) = (f.clone(), b.clone());
            let cx = tools_and(dir.path(), move || {
                std::fs::remove_file(&at).unwrap();
                assert!(file_link(&at, &to));
            });
            cx.note_read(&f);
            let why = call(&cx, edit, &f, "text", "agent").unwrap_err();
            assert!(why.contains("changed since it was read"), "{why}");
            assert_eq!((read(&a).as_deref(), read(&b).as_deref()), (Some("text"), Some("text")), "edit: {edit}");
        }
    }

    #[test]
    fn a_copy_never_replaces_another() {
        let dir = tempfile::tempdir().unwrap();
        let (f, u) = (dir.path().join("f.txt"), dir.path().join("u"));
        std::fs::write(&f, "text").unwrap();
        let undo = Undo::open(u.clone());
        // One that was not seen when the folder was listed.
        logged(&u, &[]);
        agent(&undo, "A", &f, "agent");
        assert_eq!(read(&u.join("blobs").join("0")).as_deref(), Some("a"));
        undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!(read(&f).as_deref(), Some("text"));
    }

    #[test]
    fn a_file_made_in_a_new_folder_can_be_undone_however_its_path_is_written() {
        for raw in ["new/f.txt", "new//f.txt", "new/./f.txt", "new/../other/f.txt"] {
            let dir = tempfile::tempdir().unwrap();
            let f = PathBuf::from(format!("{}/{raw}", dir.path().display()));
            let cx = tools(dir.path(), 0);
            call(&cx, false, &f, "", "agent").unwrap();
            let undo = cx.undo.as_ref().unwrap();
            assert_eq!(undo.stage("A", &["A".into()], true).unwrap().files[0].change, FileChange::Removed, "{raw}");
            assert_eq!(read(&f), None);
            assert!(undo.redo(true).unwrap().is_empty());
            assert_eq!(read(&f).as_deref(), Some("agent"));
        }
    }

    /// As after a crash, or when the plan could not be saved again.
    #[test]
    fn a_file_deleted_while_an_undo_ran_that_was_not_saved_to_its_end_stays_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (f, g, u) = (dir.path().join("f.txt"), dir.path().join("g.txt"), dir.path().join("u"));
        std::fs::write(&f, "a").unwrap();
        let undo = Undo::open(u.clone());
        agent(&undo, "A", &f, "b");
        agent(&undo, "A", &g, "made");
        let (mine, plan, first) = (g.clone(), u.join("staged.json"), dir.path().join("first.json"));
        let (at, to) = (plan.clone(), first.clone());
        *undo.meanwhile.lock().unwrap() = Some(Box::new(move |path| {
            if path == mine {
                std::fs::remove_file(path).unwrap();
                std::fs::rename(&at, &to).unwrap();
                std::fs::create_dir_all(at.join("in the way")).unwrap();
            }
        }));
        undo.stage("A", &["A".into()], true).unwrap();
        drop(undo);
        std::fs::remove_dir_all(&plan).unwrap();
        std::fs::rename(&first, &plan).unwrap();
        assert_eq!(Undo::open(u).redo(true).unwrap(), std::slice::from_ref(&g));
        assert_eq!((read(&f).as_deref(), read(&g)), (Some("b"), None));
    }

    /// A copy that was lost leaves its number to nobody: the log still names it.
    #[test]
    fn a_new_copy_never_takes_the_number_of_a_lost_one() {
        let dir = tempfile::tempdir().unwrap();
        let (f, g, u) = (dir.path().join("f.txt"), dir.path().join("g.txt"), dir.path().join("u"));
        std::fs::write(&f, "f0").unwrap();
        std::fs::write(&g, "g0").unwrap();
        let undo = Undo::open(u.clone());
        agent(&undo, "A", &f, "f1");
        agent(&undo, "A", &g, "g1");
        drop(undo);
        std::fs::remove_file(u.join("blobs").join("1")).unwrap();
        let undo = Undo::open(u.clone());
        let staged = undo.stage("A", &["A".into()], true).unwrap();
        assert_eq!((read(&f).as_deref(), read(&g).as_deref()), (Some("f0"), Some("g1")));
        assert_eq!(staged.files.iter().map(|f| f.change).collect::<Vec<_>>(), [FileChange::Restored, FileChange::Kept]);
        drop(undo);
        // The staged plan names a copy too: 2, for Redo.
        std::fs::remove_file(u.join("blobs").join("2")).unwrap();
        let undo = Undo::open(u);
        assert_eq!(undo.keep(&mut undo.state.lock().unwrap(), b"new").unwrap(), "3");
    }

    /// Its own drive, and one that led to a share while it was there.
    #[cfg(windows)]
    #[test]
    fn redo_can_be_tried_again_when_a_drive_is_not_there() {
        let gone = ('D'..='Z').rev().map(|d| format!("{d}:\\")).find(|d| !Path::new(d).exists());
        let Some(gone) = gone else {
            println!("skipped: every drive letter is in use");
            return;
        };
        let f = PathBuf::from(gone).join("folder").join("f.txt");
        for place in [folded(&f), r"\\server\share\folder\f.txt".to_owned()] {
            let dir = tempfile::tempdir().unwrap();
            let u = dir.path().join("u");
            logged(&u, &[]);
            let file = json!({"path": f, "change": "modified", "redo": "0", "left": sum("old"), "leads": place});
            std::fs::write(u.join("staged.json"), json!({"message_id": "A", "files": [file]}).to_string()).unwrap();
            let undo = Undo::open(u.clone());
            undo.redo(true).unwrap_err();
            assert!(undo.staged().is_some());
            assert!(u.join("blobs").join("0").exists(), "its copy stays");
        }
    }

    #[test]
    fn a_temporary_file_is_removed_from_the_folder_it_was_written_in() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, l) = (dir.path().join("A"), dir.path().join("B"), dir.path().join("L"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        link(&l, &a);
        let count = |folder: &Path| std::fs::read_dir(folder).unwrap().count();
        let replaced = crate::tools::write_atomic_if(&l.join("f.txt"), b"text", || {
            if count(&a) == 0 {
                return Ok(true);
            }
            unlink(&l);
            link(&l, &b);
            Ok(false)
        });
        assert_eq!(replaced, Ok(false));
        assert_eq!((count(&a), count(&b)), (0, 0));
    }
}
