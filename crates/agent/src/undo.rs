//! Undo and redo (roadmap M3 S3, decision E1): before Write or Edit first changes a file in a
//! prompt's turn, the file as it was is kept, by the prompt. Undoing to a prompt puts each file
//! back as it was before the earliest of the undone turns touched it; Redo puts back what the undo
//! replaced. Changes made by commands are not tracked, and a file changed since the turn (by hand,
//! or by a command) is never overwritten: it is left as it is and listed as kept.
//!
//! Everything lives in a folder beside the session's history: `log.jsonl` (one line per first
//! touch and per later write), `staged.json` (a staged undo, so Redo works after a restart) and
//! `blobs/` (file contents). Nothing here reads or writes the history itself.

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
    fn of_bytes(bytes: &[u8]) -> Sum {
        // FNV-1a: stable across builds, which the saved log needs.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        Sum { len: bytes.len() as u64, hash }
    }

    /// The file's sum; `None` when there is no file.
    fn of(path: &Path) -> Option<Sum> {
        std::fs::read(path).ok().map(|b| Sum::of_bytes(&b))
    }

    fn to_json(s: Option<Sum>) -> Value {
        s.map_or(Value::Null, |s| json!([s.len, format!("{:016x}", s.hash)]))
    }

    fn from_json(v: &Value) -> Option<Sum> {
        let a = v.as_array()?;
        Some(Sum { len: a.first()?.as_u64()?, hash: u64::from_str_radix(a.get(1)?.as_str()?, 16).ok()? })
    }
}

/// One file in one prompt's turn: as it was before (a blob, or `None`: there was no file) and as
/// the turn's last write left it (`None`: no file).
#[derive(Debug, Clone)]
struct Entry {
    anchor: String,
    path: PathBuf,
    before: Option<String>,
    after: Option<Sum>,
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
    /// The file as the undo left it, so Redo can tell whether it was changed since.
    left: Option<Sum>,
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

/// An undo waiting for Redo or for the next prompt, which makes it final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// The prompt undone to: it and everything after it are hidden.
    pub message_id: String,
    pub files: Vec<StagedFile>,
}

pub struct Undo {
    dir: PathBuf,
    state: Mutex<State>,
    pub(crate) edits: Mutex<()>,
}

impl std::fmt::Debug for Undo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Undo").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    staged: Option<Staged>,
    next_blob: u64,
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
        let mut can_prune = log.as_ref().err().is_none_or(|e| e.kind() == std::io::ErrorKind::NotFound);
        if let Ok(text) = log {
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    can_prune = false;
                    continue;
                };
                let (Some(anchor), Some(path)) = (v["anchor"].as_str(), v["path"].as_str()) else {
                    can_prune = false;
                    continue;
                };
                let path = PathBuf::from(path);
                let after = Sum::from_json(&v["after"]);
                match state.entries.iter_mut().find(|e| e.anchor == anchor && e.path == path) {
                    Some(e) => {
                        e.after = after;
                        e.intervening_edit |= v["intervening_edit"].as_bool().unwrap_or(false);
                    }
                    None => state.entries.push(Entry {
                        anchor: anchor.to_owned(),
                        path,
                        before: v["before"].as_str().map(str::to_owned),
                        after,
                        intervening_edit: v["intervening_edit"].as_bool().unwrap_or(false),
                    }),
                }
            }
        }
        let staged = std::fs::read_to_string(dir.join("staged.json"));
        let no_staged = staged.as_ref().err().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if let Ok(text) = staged
            && let Ok(v) = serde_json::from_str::<Value>(&text)
            && let Some(message_id) = v["message_id"].as_str()
        {
            let files = v["files"]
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
                        left: Sum::from_json(&f["left"]),
                        intervening_edit: f["intervening_edit"].as_bool().unwrap_or(false),
                    })
                })
                .collect();
            state.staged = Some(Staged { message_id: message_id.to_owned(), files });
        }
        state.next_blob = std::fs::read_dir(dir.join("blobs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| f.file_name().to_str()?.parse::<u64>().ok())
            .max()
            .map_or(0, |n| n + 1);
        if can_prune && (no_staged || state.staged.is_some()) {
            prune_blobs(&dir, &state);
        }
        Undo { dir, state: Mutex::new(state), edits: Mutex::default() }
    }

    pub fn dir(undo: &Undo) -> &Path {
        &undo.dir
    }

    /// The files the turn of prompt `anchor` changed, each with its content before the turn
    /// (`None`: there was none), in the order first changed.
    pub fn turn_files(&self, anchor: &str) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let state = self.state.lock().unwrap();
        state
            .entries
            .iter()
            .filter(|e| e.anchor == anchor)
            .map(|e| (e.path.clone(), e.before.as_ref().and_then(|b| std::fs::read(self.blob_path(b)).ok())))
            .collect()
    }

    pub fn staged(&self) -> Option<Staged> {
        self.state.lock().unwrap().staged.clone()
    }

    pub(crate) fn staged_message_id(&self) -> Option<String> {
        self.state.lock().unwrap().staged.as_ref().map(|staged| staged.message_id.clone())
    }

    fn blob_path(&self, name: &str) -> PathBuf {
        self.dir.join("blobs").join(name)
    }

    fn keep(&self, state: &mut State, bytes: &[u8]) -> Result<String, String> {
        let name = state.next_blob.to_string();
        state.next_blob += 1;
        std::fs::create_dir_all(self.dir.join("blobs")).map_err(io)?;
        std::fs::write(self.blob_path(&name), bytes).map_err(io)?;
        Ok(name)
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
    /// time only.
    pub fn before_change(&self, anchor: &str, path: &Path) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        let bytes = match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Undo could not read {} to keep it: {e}", path.display())),
        };
        let after = bytes.as_deref().map(Sum::of_bytes);
        if let Some(entry) = state.entries.iter_mut().find(|e| e.anchor == anchor && same_file(&e.path, path)) {
            if !entry.intervening_edit && entry.after != after {
                self.log(&json!({
                    "anchor": anchor, "path": entry.path, "after": Sum::to_json(entry.after), "intervening_edit": true,
                }))?;
                entry.intervening_edit = true;
            }
            return Ok(());
        }
        let before = bytes.as_deref().map(|bytes| self.keep(&mut state, bytes)).transpose()?;
        self.log(&json!({"anchor": anchor, "path": path, "before": before, "after": Sum::to_json(after)}))?;
        state.entries.push(Entry {
            anchor: anchor.to_owned(),
            path: path.to_path_buf(),
            before,
            after,
            intervening_edit: false,
        });
        Ok(())
    }

    /// After a tool changed `path`: how the turn left it.
    pub fn after_change(&self, anchor: &str, path: &Path) {
        let mut state = self.state.lock().unwrap();
        let after = Sum::of(path);
        let _ = self.log(&json!({"anchor": anchor, "path": path, "after": Sum::to_json(after)}));
        if let Some(e) = state.entries.iter_mut().find(|e| e.anchor == anchor && same_file(&e.path, path)) {
            e.after = after;
        }
    }

    /// Undoes to `message_id`, the first of `anchors` (the prompts from it on, oldest first). With
    /// `files`, puts the files back; without, only the conversation is hidden.
    ///
    /// The plan, with a copy of every file it will replace, is saved before the first file is
    /// touched, so a failure or a crash part way leaves a staged undo that Redo can take back. A
    /// file that cannot be put back is left as it is and listed as kept.
    pub fn stage(&self, message_id: &str, anchors: &[String], files: bool) -> Result<Staged, String> {
        let _edit = self.edits.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        if state.staged.is_some() {
            return Err("An undo is already staged: redo it or send a new prompt first.".into());
        }
        let mut plan: Vec<(StagedFile, Option<Vec<u8>>)> = Vec::new();
        if files {
            // Each file once: back to before the earliest undone turn that touched it, if it is as
            // the latest left it and nobody changed it between the undone turns either.
            let mut paths: Vec<PathBuf> = Vec::new();
            for a in anchors {
                for e in state.entries.iter().filter(|e| &e.anchor == a) {
                    if !paths.iter().any(|p| same_file(p, &e.path)) {
                        paths.push(e.path.clone());
                    }
                }
            }
            for path in paths {
                let touched: Vec<Entry> = anchors
                    .iter()
                    .filter_map(|a| state.entries.iter().find(|e| &e.anchor == a && same_file(&e.path, &path)))
                    .cloned()
                    .collect();
                let kept = |path: PathBuf, intervening_edit| StagedFile {
                    path,
                    change: FileChange::Kept,
                    additions: 0,
                    deletions: 0,
                    redo: None,
                    left: None,
                    intervening_edit,
                };
                if touched.iter().any(|e| e.intervening_edit) {
                    plan.push((kept(path, true), None));
                    continue;
                }
                let (first, last) = (&touched[0], &touched[touched.len() - 1]);
                let now = match std::fs::read(&path) {
                    Ok(b) => Some(b),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    // Locked or unreadable: not "no file", so left alone.
                    Err(_) => {
                        plan.push((kept(path, false), None));
                        continue;
                    }
                };
                // Each later turn must have started from what the one before it left: otherwise
                // the file was changed by hand in between, and that change would be lost.
                let unbroken = touched.windows(2).all(|w| {
                    let started = match &w[1].before {
                        Some(name) => std::fs::read(self.blob_path(name)).ok().map(|b| Some(Sum::of_bytes(&b))),
                        None => Some(None),
                    };
                    started == Some(w[0].after)
                });
                let target = match &first.before {
                    Some(name) => match std::fs::read(self.blob_path(name)) {
                        Ok(b) => Some(b),
                        Err(_) => {
                            plan.push((kept(path, false), None));
                            continue;
                        }
                    },
                    None => None,
                };
                if now.as_deref().map(Sum::of_bytes) != last.after || !unbroken {
                    plan.push((kept(path, false), None));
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
                    StagedFile { path, change, additions, deletions, redo, left, intervening_edit: false },
                    Some(target.unwrap_or_default()),
                ));
            }
        }
        let mut staged =
            Staged { message_id: message_id.to_owned(), files: plan.iter().map(|(f, _)| f.clone()).collect() };
        self.save_staged(Some(&staged))?;
        let mut failed = false;
        for (i, (f, target)) in plan.iter().enumerate() {
            let Some(target) = target else { continue };
            let bytes = (f.change != FileChange::Removed).then_some(target.as_slice());
            if put(&f.path, bytes).is_err() {
                // Not put back: the file still holds the turn's version, so Redo has nothing to do.
                let file = &mut staged.files[i];
                if let Some(name) = file.redo.take() {
                    let _ = std::fs::remove_file(self.blob_path(&name));
                }
                file.change = FileChange::Kept;
                file.left = None;
                failed = true;
            }
        }
        if failed {
            self.save_staged(Some(&staged))?;
        }
        state.staged = Some(staged.clone());
        Ok(staged)
    }

    /// A staged undo whose prompt is no longer in the conversation (it was made final, and the
    /// app stopped before this folder knew): dropped, so Redo cannot put back turns that are gone.
    pub fn forget_staged_unless(&self, present: impl Fn(&str) -> bool) {
        let gone = self.state.lock().unwrap().staged.as_ref().is_some_and(|s| !present(&s.message_id));
        if gone {
            let _ = self.commit(&[]);
        }
    }

    fn save_staged(&self, staged: Option<&Staged>) -> Result<(), String> {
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
                    "deletions": f.deletions, "redo": f.redo, "left": Sum::to_json(f.left), "intervening_edit": f.intervening_edit,
                })
            })
            .collect();
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        std::fs::write(path, json!({"message_id": s.message_id, "files": files}).to_string()).map_err(io)
    }

    /// Redo: the conversation shows again and, with `restore_files`, each file the undo changed
    /// goes back to what it replaced, unless it was changed since. The files left as they are
    /// come back.
    pub fn redo(&self, restore_files: bool) -> Result<Vec<PathBuf>, String> {
        let _edit = self.edits.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        let Some(staged) = state.staged.clone() else { return Ok(Vec::new()) };
        let mut kept = Vec::new();
        if restore_files {
            for f in staged.files.iter().filter(|f| f.change != FileChange::Kept) {
                if Sum::of(&f.path) != f.left {
                    kept.push(f.path.clone());
                    continue;
                }
                let bytes = match &f.redo {
                    Some(name) => Some(std::fs::read(self.blob_path(name)).map_err(io)?),
                    None => None,
                };
                put(&f.path, bytes.as_deref())?;
            }
        }
        self.save_staged(None)?;
        for f in &staged.files {
            if let Some(name) = &f.redo {
                let _ = std::fs::remove_file(self.blob_path(name));
            }
        }
        state.staged = None;
        Ok(kept)
    }

    /// The next prompt makes the staged undo final: the undone turns' records go, and with them
    /// the files kept for them.
    pub fn commit(&self, undone: &[String]) -> Result<(), String> {
        let _edit = self.edits.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        if state.staged.is_none() {
            return Ok(());
        }
        let text: String = state
            .entries
            .iter()
            .filter(|e| !undone.contains(&e.anchor))
            .map(|e| {
                let mut line =
                    json!({"anchor": e.anchor, "path": e.path, "before": e.before, "after": Sum::to_json(e.after)})
                        .to_string();
                line.push('\n');
                line
            })
            .collect();
        crate::tools::write_atomic(&self.dir.join("log.jsonl"), text.as_bytes())?;
        state.entries.retain(|e| !undone.contains(&e.anchor));
        self.save_staged(None)?;
        state.staged = None;
        prune_blobs(&self.dir, &state);
        Ok(())
    }
}

fn prune_blobs(dir: &Path, state: &State) {
    let used: HashSet<&str> = state
        .entries
        .iter()
        .filter_map(|e| e.before.as_deref())
        .chain(state.staged.iter().flat_map(|s| &s.files).filter_map(|f| f.redo.as_deref()))
        .collect();
    for entry in std::fs::read_dir(dir.join("blobs")).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(|s| s.parse::<u64>().is_ok() && !used.contains(s)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether two paths name one file: compared through their folders as the system resolves them,
/// and without regard to case on Windows and macOS, whose file systems mostly ignore it.
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let key = |p: &Path| -> PathBuf {
        let parent = p
            .parent()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .unwrap_or_else(|| p.parent().map(Path::to_path_buf).unwrap_or_default());
        let joined = parent.join(p.file_name().unwrap_or_default());
        if cfg!(any(windows, target_os = "macos")) {
            PathBuf::from(joined.to_string_lossy().to_lowercase())
        } else {
            joined
        }
    };
    key(a) == key(b)
}

/// Writes `bytes` to `path`, or removes it for `None`.
fn put(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    match bytes {
        Some(b) => crate::tools::write_atomic(path, b),
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Undo could not remove {}: {e}", path.display()))
            }
            _ => Ok(()),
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
