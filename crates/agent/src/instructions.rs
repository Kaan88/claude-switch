//! The user's instruction files a session starts with (owner, 2026-12-20): one global file for every
//! project, and the project's AGENTS.md or CLAUDE.md files. The global one is Switch's own
//! (`AGENTS.md` in its settings folder) or, while that does not exist, Claude Code's
//! `~/.claude/CLAUDE.md`, so nothing depends on Claude being installed. Each part has its own
//! allowance: a long project file never pushes the global one out. Read once, when the session
//! opens; what was cut, left out, is long or was not loaded is kept as [`Note`]s for the tab to
//! show.

use std::io;
use std::path::{Path, PathBuf};

use crate::tools::{Context, Open};

/// The most project instructions sent, in bytes, all files together.
pub const PROJECT_LIMIT: usize = 64 * 1024;
const MEMORY_LIMIT: usize = 25 * 1024;
/// The most of the global file sent, in bytes.
pub const GLOBAL_LIMIT: usize = 32 * 1024;
/// A file over this many bytes is long: the agent and the user are told.
pub const LONG: u64 = 16 * 1024;

/// The global file's name in Switch's settings folder.
pub const OWN_FILE: &str = "AGENTS.md";
/// The skills folder's name in Switch's settings folder.
pub const OWN_SKILLS: &str = "skills";

/// Which global file a session reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum Global {
    #[default]
    None,
    /// Switch's own file, else Claude Code's.
    Own,
    /// A file the user named.
    File(PathBuf),
}

impl Global {
    /// The file it stands for now. `own` is Switch's settings folder, `home` the user's home folder.
    /// Only an absent default permits fallback. An unreadable candidate is reported.
    pub fn file(&self, own: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
        match self {
            Global::None => None,
            Global::File(path) => Some(path.clone()),
            Global::Own => {
                let own = own.map(|d| d.join(OWN_FILE)).filter(|p| !absent(p));
                own.or_else(|| home.map(claude_file).filter(|p| !absent(p)))
            }
        }
    }

    /// The file it names, looked up nowhere: for a notice when [`Global::file`] did not answer in
    /// time, since what did not answer is not asked again.
    pub fn named(&self, own: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
        match self {
            Global::None => None,
            Global::File(path) => Some(path.clone()),
            Global::Own => Some(own.map(|d| d.join(OWN_FILE)).or_else(|| home.map(claude_file)).unwrap_or_default()),
        }
    }
}

/// An entry that exists but cannot be reached (including a broken link) is unreadable.
fn absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn open(cx: &Context, path: &Path, within: Option<&Path>) -> Result<Open, NoteKind> {
    match cx.open_load(path, within) {
        Ok(Some(file)) => Ok(file),
        Ok(None) if within.is_some() => Err(NoteKind::Outside),
        Err(e) if e.kind() == io::ErrorKind::NotFound && absent(path) => Err(NoteKind::Missing),
        _ => Err(NoteKind::Unreadable),
    }
}

/// The global file's size if a session can actually load its instructions.
pub fn global_size(cx: &Context, path: &Path) -> Result<u64, NoteKind> {
    let file = open(cx, path, None)?;
    file.text(GLOBAL_LIMIT as u64 + 8).map_err(|_| NoteKind::Unreadable)?;
    Ok(file.size())
}

/// Claude Code's global file under `home`.
pub fn claude_file(home: &Path) -> PathBuf {
    home.join(".claude").join("CLAUDE.md")
}

/// Something the user should know about an instruction file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub path: PathBuf,
    /// The whole file's size in bytes.
    pub size: u64,
    pub kind: NoteKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    Memory,
    /// Only its first part is sent; the allowance it went over.
    Cut(usize),
    /// Nothing of it is sent; the allowance that was used up.
    LeftOut(usize),
    /// Sent whole, but long ([`LONG`]).
    Long,
    TimedOut,
    /// The project's own files took too long to read ([`load_project`] was abandoned): nothing
    /// of them is sent.
    ProjectTimedOut,
    /// Project memory took too long to read: project instructions are kept, only memory is omitted.
    MemoryTimedOut,
    Missing,
    Unreadable,
    /// Nothing of it is sent: the project's file is a link to one outside the project, or to a
    /// private file.
    Outside,
}

impl Note {
    /// The tab's line: what happened first, the place last, since a narrow tab cuts its end.
    pub fn text(&self) -> String {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let (size, place) = (kib(self.size), self.path.display());
        match self.kind {
            NoteKind::Memory => format!("Loaded project memory from {place}"),
            NoteKind::Cut(limit) => {
                format!("{name} is {size}: only its start is sent, the limit is {}. {place}", kib(limit as u64))
            }
            NoteKind::LeftOut(limit) => {
                format!("{name} ({size}) is not sent: project files are over {}. {place}", kib(limit as u64))
            }
            NoteKind::Long => format!("{name} is {size} and goes with every request; consider shortening it. {place}"),
            NoteKind::TimedOut if self.path.as_os_str().is_empty() => {
                "Global instructions took too long to read. This session continues without them.".into()
            }
            NoteKind::TimedOut => {
                format!("Global instructions took too long to read. This session continues without them. {place}")
            }
            NoteKind::ProjectTimedOut => {
                format!("Project instructions took too long to read. This session continues without them. {place}")
            }
            NoteKind::MemoryTimedOut => {
                format!("Project memory took too long to read. This session continues without it. {place}")
            }
            NoteKind::Missing => format!("{name} was not found, so its instructions are not sent. {place}"),
            NoteKind::Unreadable if self.path.as_os_str().is_empty() => {
                "Global instructions could not be read. This session continues without them.".into()
            }
            NoteKind::Unreadable => format!("{name} could not be read, so its instructions are not sent. {place}"),
            NoteKind::Outside => {
                format!(
                    "{name} is a link to a file outside the project, or to a private file, so it is not sent. {place}"
                )
            }
        }
    }

    /// Names the notice in the session's file, so that it is shown once: for good, or until its
    /// state passes for one that can ([`key_comes_and_goes`]).
    pub fn key(&self) -> String {
        let kind = match self.kind {
            NoteKind::Memory => "memory",
            NoteKind::Cut(_) => "cut",
            NoteKind::LeftOut(_) => "left-out",
            NoteKind::Long => "long",
            NoteKind::TimedOut => "timed-out",
            NoteKind::ProjectTimedOut => "project-timed-out",
            NoteKind::MemoryTimedOut => "memory-timed-out",
            NoteKind::Missing => "missing",
            NoteKind::Unreadable => "unreadable",
            NoteKind::Outside => "outside",
        };
        format!("{kind} {}", self.path.display())
    }
}

/// Whether a told key names a notice whose state can pass: a file cut, left out, too slow, not
/// found or not readable this time may be read well next time, and when it is not again after
/// that, that is told again.
pub fn key_comes_and_goes(key: &str) -> bool {
    ["cut ", "left-out ", "timed-out ", "project-timed-out ", "memory-timed-out ", "missing ", "unreadable "]
        .iter()
        .any(|word| key.starts_with(word))
}

/// A size in KiB, rounded up: a file just over a limit never shows as the limit.
pub fn kib(bytes: u64) -> String {
    format!("{} KiB", bytes.div_ceil(1024))
}

/// The instructions as the system prompt holds them, each file under its path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Loaded {
    pub global: String,
    pub project: String,
    pub notes: Vec<Note>,
    /// Every file over [`LONG`] and its size, for the prompt.
    pub long: Vec<(PathBuf, u64)>,
}

/// Reads `global` and the AGENTS.md (or, where a folder has none, CLAUDE.md) of `folder` and each
/// folder above it, nearest first, in one go. A session reads the two parts one after the other
/// with a time limit each ([`read_global`], [`load_project`]).
pub fn load(cx: &Context, folder: &Path, global: Option<&Path>) -> Loaded {
    let read = global.map(|path| read_global(cx, path));
    let mut out = load_project(cx, folder, read.as_ref());
    if let Some(read) = read {
        out.global = read.text;
        let mut notes = read.notes;
        notes.append(&mut out.notes);
        out.notes = notes;
        let mut long = read.long;
        long.append(&mut out.long);
        out.long = long;
    }
    out
}

/// The global file as it was read: its text for the prompt, what to tell about it, and the opened
/// file for [`load_project`] to tell the project's copies of it by.
#[derive(Debug, Default)]
pub struct GlobalRead {
    pub text: String,
    pub notes: Vec<Note>,
    pub long: Vec<(PathBuf, u64)>,
    /// The file, where it really is; `None` when its text was not read.
    opened: Option<Open>,
}

/// Reads the global file alone, through [`Context::open_load`]. The user's own choice may be a
/// link; to a private file it is still not read, and that is said in `notes`.
pub fn read_global(cx: &Context, path: &Path) -> GlobalRead {
    let mut loaded = Loaded::default();
    let mut opened = match open(cx, path, None) {
        Ok(opened) => Some(opened),
        Err(kind) => {
            loaded.notes.push(Note { path: path.to_path_buf(), size: 0, kind });
            None
        }
    };
    match opened.as_mut().and_then(|o| loaded.read(path, o, GLOBAL_LIMIT)) {
        Some(file) => {
            let mut left = GLOBAL_LIMIT;
            loaded.global = loaded.add(path, &file, &mut left, GLOBAL_LIMIT);
        }
        None => opened = None,
    }
    let Loaded { global: text, notes, long, project: _ } = loaded;
    GlobalRead { text, notes, long, opened }
}

/// The AGENTS.md (or, where a folder has none, CLAUDE.md) of `folder` and each folder above it,
/// nearest first, under [`PROJECT_LIMIT`]. A file the walk reaches that is the global one
/// ([`read_global`]), or a copy of it, is not read twice. Every file is opened through
/// [`Context::open_load`]: a private file is never read, and a project's file may not lead out of
/// its folder.
pub fn load_project(cx: &Context, folder: &Path, global: Option<&GlobalRead>) -> Loaded {
    let mut out = Loaded::default();
    let global_file = global.and_then(|g| g.opened.as_ref());
    let mut seen: Vec<PathBuf> = global_file.map(|o| vec![o.real.clone()]).unwrap_or_default();
    let mut left = PROJECT_LIMIT;
    let mut dir = Some(folder);
    while let Some(d) = dir {
        dir = d.parent();
        let Some(path) = ["AGENTS.md", "CLAUDE.md"].iter().map(|n| d.join(n)).find(|p| !absent(p)) else {
            continue;
        };
        let open = match open(cx, &path, Some(d)) {
            Ok(open) => open,
            Err(kind) => {
                out.notes.push(Note { path, size: 0, kind });
                continue;
            }
        };
        if seen.contains(&open.real) {
            continue;
        }
        seen.push(open.real.clone());
        let Some(file) = out.read(&path, &open, PROJECT_LIMIT) else { continue };
        let copy = global_file.is_some_and(|g| g.same_contents(&open).unwrap_or(false));
        if !copy {
            let text = out.add(&path, &file, &mut left, PROJECT_LIMIT);
            out.project.push_str(&text);
        }
    }
    out
}

/// A file's text, up to a little over the limit it was read for, and its whole size.
struct File {
    text: String,
    size: u64,
    /// The file goes on after `text`.
    more: bool,
}

const MAX_IDENTITY_TRANSCRIPTS: usize = 20;
const MAX_IDENTITY_READ_BYTES: u64 = 64 * 1024;

fn memory_key(folder: &Path) -> Option<String> {
    Some(folder.to_str()?.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect())
}

/// The path where Claude Code stores project memory for `folder`, without touching the filesystem.
pub(crate) fn memory_file(folder: &Path, home: &Path) -> Option<PathBuf> {
    Some(home.join(".claude/projects").join(memory_key(folder)?).join("memory").join("MEMORY.md"))
}

enum CandidateOutcome {
    Matches,
    Conflicts,
    Skip,
}

/// Reads at most the first [`MAX_IDENTITY_READ_BYTES`] of a `.jsonl` transcript and returns the
/// first non-empty `cwd` found. Torn/unreadable lines and later `cwd` values are ignored.
fn first_transcript_cwd(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_IDENTITY_READ_BYTES).read_to_end(&mut buf).ok()?;
    for line in buf.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if let Some(cwd) = v.get("cwd").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()) {
            return Some(cwd.to_owned());
        }
    }
    None
}

/// Verifies with bounded reading that `project_dir` belongs to `folder` (B21, B1):
/// - Checks `sessions-index.json` if readable valid JSON (skipping unreadable/missing entries).
/// - Checks at most the [`MAX_IDENTITY_TRANSCRIPTS`] newest `.jsonl` transcripts, reading at most
///   [`MAX_IDENTITY_READ_BYTES`] from the start of each for its first `cwd` record (ignoring later
///   `cwd` changes and skipping torn/unreadable lines or files without an early `cwd`).
/// - A candidate `cwd` whose folder no longer exists is skipped.
/// - Returns `true` only when at least one candidate resolves to `folder` and none resolves to a
///   different existing folder (preventing lossy key collisions such as `a\b` vs `a-b`).
fn project_dir_matches_folder(project_dir: &Path, folder: &Path, mut on_transcript_open: impl FnMut(&Path)) -> bool {
    let Some(expected_key) = claude_switch_core::config::permission_folder_key(folder) else {
        return false;
    };
    let mut matched = false;
    let check_candidate = |raw: &str| -> CandidateOutcome {
        if raw.is_empty() {
            return CandidateOutcome::Skip;
        }
        let Some(cand_key) = claude_switch_core::config::permission_folder_key(Path::new(raw)) else {
            return CandidateOutcome::Skip;
        };
        if cand_key == expected_key { CandidateOutcome::Matches } else { CandidateOutcome::Conflicts }
    };

    // 1. Check `sessions-index.json` if readable; skip missing/unreadable/malformed entries.
    let index_path = project_dir.join("sessions-index.json");
    if let Ok(bytes) = std::fs::read(&index_path)
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        if let Some(p) = v.get("originalPath").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()) {
            match check_candidate(p) {
                CandidateOutcome::Matches => matched = true,
                CandidateOutcome::Conflicts => return false,
                CandidateOutcome::Skip => {}
            }
        }
        if let Some(entries) = v["entries"].as_array() {
            for e in entries {
                if let Some(p) = e["projectPath"].as_str().filter(|s| !s.is_empty()) {
                    match check_candidate(p) {
                        CandidateOutcome::Matches => matched = true,
                        CandidateOutcome::Conflicts => return false,
                        CandidateOutcome::Skip => {}
                    }
                }
            }
        }
    }

    // 2. Check at most the 20 newest `.jsonl` transcripts, reading only the start of each for its
    //    first `cwd` record.
    let Ok(rd) = std::fs::read_dir(project_dir) else {
        return false;
    };
    let mut transcripts: Vec<(PathBuf, Option<std::time::SystemTime>)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        transcripts.push((path, meta.modified().ok()));
    }
    transcripts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    transcripts.truncate(MAX_IDENTITY_TRANSCRIPTS);

    for (path, _) in transcripts {
        on_transcript_open(&path);
        let Some(cwd) = first_transcript_cwd(&path) else {
            continue;
        };
        match check_candidate(&cwd) {
            CandidateOutcome::Matches => matched = true,
            CandidateOutcome::Conflicts => return false,
            CandidateOutcome::Skip => {}
        }
    }
    matched
}

impl Loaded {
    /// Read only the index. Linked notes stay on disk until requested through Read.
    pub(crate) fn load_memory(&mut self, cx: &Context, folder: &Path, home: &Path) {
        self.load_memory_with(cx, folder, home, |_| {});
    }

    fn load_memory_with(&mut self, cx: &Context, folder: &Path, home: &Path, on_transcript_open: impl FnMut(&Path)) {
        let Some(key) = memory_key(folder) else { return };
        let project_dir = home.join(".claude/projects").join(key);
        let dir = project_dir.join("memory");
        let path = dir.join("MEMORY.md");
        // Without memory/MEMORY.md do no identity work at all (B1).
        if absent(&path) {
            return;
        }
        // Only attach project memory when the Claude project directory is positively and
        // unambiguously identified as belonging to `folder` (B21, B1).
        if !project_dir_matches_folder(&project_dir, folder, on_transcript_open) {
            return;
        }
        let opened = match open(cx, &path, Some(&dir)) {
            Ok(file) if file.real.parent() == std::fs::canonicalize(&dir).ok().as_deref() => file,
            Err(NoteKind::Missing) => return,
            Ok(_) => {
                self.notes.push(Note { path, size: 0, kind: NoteKind::Outside });
                return;
            }
            Err(kind) => {
                self.notes.push(Note { path, size: 0, kind });
                return;
            }
        };
        let Some(file) = self.read(&path, &opened, MEMORY_LIMIT) else { return };
        let mut left = MEMORY_LIMIT;
        let text = self.add(&path, &file, &mut left, MEMORY_LIMIT);
        if text.is_empty() {
            return;
        }
        self.project.push_str(&text);
        self.project.push_str("\nUse Read for details in the linked .md files in the same folder as MEMORY.md.\n");
        if file.size <= LONG {
            self.notes.push(Note { path, size: file.size, kind: NoteKind::Memory });
        }
    }

    /// The opened file's text for `limit`; [`NoteKind::Unreadable`] when it could not be read.
    fn read(&mut self, path: &Path, open: &Open, limit: usize) -> Option<File> {
        // Enough past the limit that a character cut here is never sent.
        let read = open.text(limit as u64 + 8).map(|t| File { text: t.text, size: open.size(), more: t.more });
        let file = read.ok();
        if file.is_none() {
            self.notes.push(Note { path: path.to_path_buf(), size: 0, kind: NoteKind::Unreadable });
        }
        file
    }

    /// The file under its path, within `left`; notes when it was cut, left out or is long.
    fn add(&mut self, path: &Path, file: &File, left: &mut usize, limit: usize) -> String {
        let text = file.text.trim();
        if text.is_empty() {
            return String::new();
        }
        let long = file.size > LONG;
        if long {
            self.long.push((path.to_path_buf(), file.size));
        }
        let mut note = |kind| self.notes.push(Note { path: path.to_path_buf(), size: file.size, kind });
        let (place, size, most) = (path.display(), kib(file.size), kib(limit as u64));
        let head = format!("\n## {place}\n\n");
        if *left <= head.len() {
            *left = 0;
            note(NoteKind::LeftOut(limit));
            return format!("\n[{place} ({size}) was left out: over the limit of {most}. Read it if needed.]\n");
        }
        *left -= head.len();
        let sent = start(text, *left);
        if sent.len() < text.len() || file.more {
            *left = 0;
            note(NoteKind::Cut(limit));
            return format!(
                "{head}{sent}\n\n[{place} is {size} and was cut here: the limit is {most}. Read the rest if needed.]\n"
            );
        }
        *left = left.saturating_sub(text.len() + 1);
        if long {
            note(NoteKind::Long);
        }
        format!("{head}{text}\n")
    }
}

/// The start of `text`, at most `max` bytes, ending at a character's end.
fn start(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Tree {
            let p = std::env::temp_dir().join(format!("cs-instructions-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tree(p)
        }
        fn file(&self, rel: &str, text: &str) -> PathBuf {
            let p = rel.split('/').fold(self.0.clone(), |p, part| p.join(part));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }
        /// A session's context for a tab in the tree, with nothing private.
        fn cx(&self) -> Context {
            Context::new(self.0.clone())
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn project_memory_uses_the_claude_folder_key_and_caps_the_index() {
        assert_eq!(
            memory_key(Path::new(r"C:\Users\kaank\Desktop\claude-switch")).as_deref(),
            Some("C--Users-kaank-Desktop-claude-switch")
        );
        let tree = Tree::new("memory");
        let folder = tree.0.join("claude-switch");
        std::fs::create_dir_all(&folder).unwrap();
        let key = memory_key(&folder).unwrap();
        let read = || {
            let mut loaded = Loaded::default();
            loaded.load_memory(&tree.cx(), &folder, &tree.0);
            loaded
        };
        assert_eq!(read(), Loaded::default());
        let rel = format!(".claude/projects/{key}/memory/MEMORY.md");
        tree.file(&rel, "[Note](detail.md)");
        tree.file(&format!(".claude/projects/{key}/memory/detail.md"), "detail body");
        tree.file(
            &format!(".claude/projects/{key}/11111111-0000-4000-8000-000000000001.jsonl"),
            &format!("{}\n", serde_json::json!({"type": "user", "cwd": folder})),
        );
        let short = read();
        assert!(short.project.contains("[Note](detail.md)") && short.project.contains("Use Read"));
        assert!(!short.project.contains("detail body"));
        assert_eq!(short.notes[0].kind, NoteKind::Memory);
        tree.file(&rel, &format!("begin{}end-marker", "界".repeat(MEMORY_LIMIT)));
        let long = read();
        assert!(long.project.contains("begin") && !long.project.contains("end-marker"));
        assert!(long.project.matches('界').count() * 3 <= MEMORY_LIMIT);
        assert_eq!(long.notes[0].kind, NoteKind::Cut(MEMORY_LIMIT));
    }

    #[test]
    fn the_global_file_is_switchs_own_then_claudes_then_none() {
        let t = Tree::new("choice");
        let (own, home) = (t.0.join("settings"), t.0.join("home"));
        let file = |g: Global| g.file(Some(&own), Some(&home));
        assert_eq!(file(Global::Own), None, "no ~/.claude at all");
        assert_eq!(Global::Own.file(None, None), None);
        let claude = t.file("home/.claude/CLAUDE.md", "Claude's.");
        assert_eq!(file(Global::Own), Some(claude));
        // Even an empty one of its own counts: the user made it.
        let mine = t.file("settings/AGENTS.md", "");
        assert_eq!(file(Global::Own), Some(mine));
        assert_eq!(file(Global::None), None);
        let other = t.0.join("other.md");
        assert_eq!(file(Global::File(other.clone())), Some(other.clone()), "named, though missing");
        let loaded = load(&t.cx(), &t.0.join("home"), Some(&other));
        assert_eq!(loaded.notes, [Note { path: other, size: 0, kind: NoteKind::Missing }]);
        assert_eq!(loaded.global, "");
    }

    #[test]
    fn unreadable_defaults_are_reported_instead_of_falling_back() {
        let t = Tree::new("unreadable");
        let (own, home, work) = (t.0.join("settings"), t.0.join("home"), t.0.join("work"));
        let global = own.join(OWN_FILE);
        let project = work.join(OWN_FILE);
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        t.file("home/.claude/CLAUDE.md", "Fallback global");
        t.file("work/CLAUDE.md", "Fallback project");
        assert_eq!(Global::Own.file(Some(&own), Some(&home)), Some(global.clone()));
        let loaded = load(&t.cx(), &work, Some(&global));
        assert!(loaded.global.is_empty() && loaded.project.is_empty());
        assert_eq!(
            loaded.notes,
            [
                Note { path: global, size: 0, kind: NoteKind::Unreadable },
                Note { path: project, size: 0, kind: NoteKind::Unreadable },
            ]
        );
    }

    #[test]
    fn a_long_project_file_never_pushes_the_global_one_out() {
        let t = Tree::new("allowances");
        let global = t.file("g/AGENTS.md", "Global rules.");
        let top = t.file("AGENTS.md", "Top rules.");
        let big = t.file("work/AGENTS.md", &"é".repeat(PROJECT_LIMIT));
        let loaded = load(&t.cx(), &t.0.join("work"), Some(&global));
        assert!(loaded.global.contains("Global rules."));
        assert!(loaded.project.len() < PROJECT_LIMIT + 1024, "{}", loaded.project.len());
        assert!(loaded.project.contains("is 128 KiB and was cut here: the limit is 64 KiB"));
        assert!(!loaded.project.contains("Top rules.") && !loaded.project.contains('\u{fffd}'));
        assert_eq!(
            loaded.notes,
            [
                Note { path: big.clone(), size: 2 * PROJECT_LIMIT as u64, kind: NoteKind::Cut(PROJECT_LIMIT) },
                Note { path: top.clone(), size: 10, kind: NoteKind::LeftOut(PROJECT_LIMIT) },
            ]
        );
        let texts: Vec<String> = loaded.notes.iter().map(Note::text).collect();
        assert_eq!(
            texts,
            [
                format!("AGENTS.md is 128 KiB: only its start is sent, the limit is 64 KiB. {}", big.display()),
                format!("AGENTS.md (1 KiB) is not sent: project files are over 64 KiB. {}", top.display()),
            ]
        );
        assert_eq!(loaded.long, [(big, 2 * PROJECT_LIMIT as u64)]);
        // The global file has its own limit.
        let global = t.file("g/AGENTS.md", &"x".repeat(GLOBAL_LIMIT + 1));
        let loaded = load(&t.cx(), &t.0.join("work"), Some(&global));
        assert!(loaded.global.contains("is 33 KiB and was cut here: the limit is 32 KiB"));
        assert_eq!(loaded.notes[0].kind, NoteKind::Cut(GLOBAL_LIMIT));
    }

    #[test]
    fn a_file_within_the_limit_is_whole_and_a_long_one_is_noted() {
        let t = Tree::new("long");
        let path = t.file("AGENTS.md", &"x".repeat(LONG as usize));
        assert_eq!(load(&t.cx(), &t.0, None).notes, []);
        t.file("AGENTS.md", &"x".repeat(LONG as usize + 1));
        let loaded = load(&t.cx(), &t.0, None);
        assert_eq!(loaded.notes, [Note { path, size: LONG + 1, kind: NoteKind::Long }]);
        assert!(loaded.project.contains(&"x".repeat(LONG as usize + 1)));
        assert!(loaded.notes[0].text().starts_with("AGENTS.md is 17 KiB and goes with every request"));
    }

    #[test]
    fn the_global_file_is_not_read_again_by_the_folder_walk() {
        let t = Tree::new("twice");
        let global = t.file("home/.claude/CLAUDE.md", "Only once.");
        let work = t.0.join("home/.claude/work");
        std::fs::create_dir_all(&work).unwrap();
        // Reached by the walk, and named another way.
        let odd = t.0.join("home/.claude/work/../CLAUDE.md");
        for named in [&global, &odd] {
            let loaded = load(&t.cx(), &work, Some(named));
            assert!(loaded.global.contains("Only once.") && !loaded.project.contains("Only once."));
        }
        assert!(load(&t.cx(), &work, None).project.contains("Only once."), "with no global file it is the project's");
        // A copy of it (or a hard link to it) is not sent twice either.
        let own = t.file("settings/AGENTS.md", "Only once.");
        assert_eq!(load(&t.cx(), &work, Some(&own)).project, "");
    }

    #[test]
    fn same_size_instructions_with_the_same_prefix_are_compared_to_the_end() {
        let t = Tree::new("copy-tail");
        let prefix = "x".repeat(PROJECT_LIMIT + 1);
        let global = t.file("settings/AGENTS.md", &format!("{prefix}A"));
        let work = t.0.join("work");
        t.file("work/AGENTS.md", &format!("{prefix}B"));
        assert!(!load(&t.cx(), &work, Some(&global)).project.is_empty());
        t.file("work/AGENTS.md", &format!("{prefix}A"));
        assert!(load(&t.cx(), &work, Some(&global)).project.is_empty());
    }

    /// A file over the limit is read a little past it. With leading whitespace all that was read
    /// is sent, so where the read stopped must be a character's end, never the inside of one.
    #[test]
    fn a_file_over_the_limit_never_ends_in_a_split_character() {
        let t = Tree::new("split");
        // 202 bytes of whitespace: the read of 64 KiB + 8 stops two bytes into a three-byte one.
        let chars = PROJECT_LIMIT / 3 + 100;
        let path = t.file("AGENTS.md", &format!("{}{}", "\n".repeat(202), "日".repeat(chars)));
        let loaded = load(&t.cx(), &t.0, None);
        assert_eq!(loaded.notes, [Note { path, size: 202 + 3 * chars as u64, kind: NoteKind::Cut(PROJECT_LIMIT) }]);
        assert!(
            loaded.project.contains("日\n\n[") && !loaded.project.contains('\u{fffd}'),
            "{}",
            &loaded.project[loaded.project.len() - 80..]
        );
        // The global file, read for its own limit.
        let t = Tree::new("split-global");
        let chars = GLOBAL_LIMIT / 3 + 100;
        let global = t.file("g/AGENTS.md", &format!("{}{}", " ".repeat(203), "日".repeat(chars)));
        let work = t.0.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let loaded = load(&t.cx(), &work, Some(&global));
        assert_eq!(
            loaded.notes,
            [Note { path: global, size: 203 + 3 * chars as u64, kind: NoteKind::Cut(GLOBAL_LIMIT) }]
        );
        assert!(
            loaded.global.contains("日\n\n[") && !loaded.global.contains('\u{fffd}'),
            "{}",
            &loaded.global[loaded.global.len() - 80..]
        );
    }

    #[test]
    fn b21_project_memory_never_loads_from_colliding_or_unverified_project_key() {
        let t = Tree::new("b21-memory-collision");
        let home = t.0.join("home");
        let client_hyphen = t.0.join("client-a");
        let client_under = t.0.join("client_a");
        std::fs::create_dir_all(&client_hyphen).unwrap();
        std::fs::create_dir_all(&client_under).unwrap();

        // Both `client-a` and `client_a` collapse to the exact same lossy Claude project key!
        let key_hyphen = memory_key(&client_hyphen).unwrap();
        let key_under = memory_key(&client_under).unwrap();
        assert_eq!(key_hyphen, key_under, "setup must collide on lossy memory_key");

        let proj_dir = home.join(".claude/projects").join(&key_hyphen);
        let mem_file = proj_dir.join("memory/MEMORY.md");
        std::fs::create_dir_all(mem_file.parent().unwrap()).unwrap();
        std::fs::write(&mem_file, "SECRET_MEMORY_OF_CLIENT_HYPHEN").unwrap();

        // 1. Unverified/empty project dir (no transcript or sessions-index identifying cwd):
        //    NEITHER project loads MEMORY.md (fail closed!).
        let mut loaded = Loaded::default();
        loaded.load_memory(&t.cx(), &client_hyphen, &home);
        assert!(
            !loaded.project.contains("SECRET_MEMORY_OF_CLIENT_HYPHEN"),
            "unattributed project directory must not load memory"
        );

        // 2. Attribute the project dir to `client-a` via a transcript's recorded `cwd`:
        //    `client-a` loads it, while `client_a` MUST NOT!
        std::fs::write(
            proj_dir.join("11111111-0000-4000-8000-000000000001.jsonl"),
            format!("{}\n", serde_json::json!({"type": "user", "cwd": client_hyphen})),
        )
        .unwrap();
        let mut loaded_hyphen = Loaded::default();
        loaded_hyphen.load_memory(&t.cx(), &client_hyphen, &home);
        assert!(
            loaded_hyphen.project.contains("SECRET_MEMORY_OF_CLIENT_HYPHEN"),
            "verified owner `client-a` must load its own MEMORY.md"
        );
        let mut loaded_under = Loaded::default();
        loaded_under.load_memory(&t.cx(), &client_under, &home);
        assert!(
            !loaded_under.project.contains("SECRET_MEMORY_OF_CLIENT_HYPHEN"),
            "colliding sibling `client_a` must NOT load `client-a`'s MEMORY.md"
        );

        // 3. If transcripts from BOTH projects exist in the same colliding dir, it is ambiguous -> SKIP BOTH!
        std::fs::write(
            proj_dir.join("22222222-0000-4000-8000-000000000002.jsonl"),
            format!("{}\n", serde_json::json!({"type": "user", "cwd": client_under})),
        )
        .unwrap();
        let mut loaded_ambig = Loaded::default();
        loaded_ambig.load_memory(&t.cx(), &client_hyphen, &home);
        assert!(
            !loaded_ambig.project.contains("SECRET_MEMORY_OF_CLIENT_HYPHEN"),
            "ambiguous colliding directory must not load memory for either project"
        );
    }

    #[test]
    fn no_transcript_is_opened_without_memory_md() {
        let t = Tree::new("no-memory-no-open");
        let home = t.0.join("home");
        let folder = t.0.join("project");
        std::fs::create_dir_all(&folder).unwrap();
        let key = memory_key(&folder).unwrap();
        let proj_dir = home.join(".claude/projects").join(&key);
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            proj_dir.join("11111111-0000-4000-8000-000000000001.jsonl"),
            format!("{}\n", serde_json::json!({"type": "user", "cwd": folder})),
        )
        .unwrap();

        let mut opened = 0usize;
        let mut loaded = Loaded::default();
        loaded.load_memory_with(&t.cx(), &folder, &home, |_| opened += 1);
        assert_eq!(opened, 0, "no transcript may be opened when MEMORY.md is absent");
        assert_eq!(loaded, Loaded::default());

        // Once MEMORY.md exists, identity verification opens the transcript and attaches memory.
        let mem = proj_dir.join("memory/MEMORY.md");
        std::fs::create_dir_all(mem.parent().unwrap()).unwrap();
        std::fs::write(&mem, "MEMORY_PRESENT").unwrap();
        loaded.load_memory_with(&t.cx(), &folder, &home, |_| opened += 1);
        assert_eq!(opened, 1);
        assert!(loaded.project.contains("MEMORY_PRESENT"));
    }

    #[test]
    fn large_transcript_loads_memory_well_within_limit() {
        use std::io::Write as _;
        let t = Tree::new("large-transcript-50mb");
        let home = t.0.join("home");
        let folder = t.0.join("large-proj");
        std::fs::create_dir_all(&folder).unwrap();
        let key = memory_key(&folder).unwrap();
        let proj_dir = home.join(".claude/projects").join(&key);
        let mem = proj_dir.join("memory/MEMORY.md");
        std::fs::create_dir_all(mem.parent().unwrap()).unwrap();
        std::fs::write(&mem, "LARGE_TRANSCRIPT_MEMORY").unwrap();

        // Generate a ~50 MB transcript whose first record carries `cwd`.
        let transcript = proj_dir.join("11111111-0000-4000-8000-000000000050.jsonl");
        {
            let mut f = std::fs::File::create(&transcript).unwrap();
            writeln!(f, "{}", serde_json::json!({"type": "user", "cwd": folder})).unwrap();
            let line = format!("{{\"type\":\"assistant\",\"text\":\"{}\"}}\n", "x".repeat(4000));
            let chunk = line.repeat(256); // ~1 MiB per write
            for _ in 0..50 {
                f.write_all(chunk.as_bytes()).unwrap();
            }
        }
        assert!(std::fs::metadata(&transcript).unwrap().len() >= 48 * 1024 * 1024);

        let started = std::time::Instant::now();
        let mut loaded = Loaded::default();
        loaded.load_memory(&t.cx(), &folder, &home);
        let elapsed = started.elapsed();
        assert!(loaded.project.contains("LARGE_TRANSCRIPT_MEMORY"), "memory must load from 50 MB project");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "bounded memory identity check took too long on 50 MB transcript: {elapsed:?}"
        );
    }

    #[test]
    fn bounded_memory_identity_skips_later_cwd_and_corrupt_entries_but_refuses_collisions() {
        let t = Tree::new("bounded-identity");
        let home = t.0.join("home");
        let proj_a = t.0.join("a").join("b");
        let proj_b = t.0.join("a-b");
        let deleted = t.0.join("gone-folder");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        let key = memory_key(&proj_a).unwrap();
        assert_eq!(key, memory_key(&proj_b).unwrap(), "a/b and a-b must collide on memory_key");
        let proj_dir = home.join(".claude/projects").join(&key);
        let mem_file = proj_dir.join("memory/MEMORY.md");
        std::fs::create_dir_all(mem_file.parent().unwrap()).unwrap();
        std::fs::write(&mem_file, "SECRET_MEMORY_BOUNDED").unwrap();

        // 1. A later different `cwd` inside the same transcript does NOT block memory loading,
        //    and a torn/corrupt leading line before the first `cwd` is skipped.
        let mut lines = String::from("{torn leading json\n");
        lines.push_str(&format!("{}\n", serde_json::json!({"type": "user", "cwd": proj_a})));
        for i in 0..30 {
            lines.push_str(&format!("{}\n", serde_json::json!({"type": "assistant", "seq": i})));
        }
        lines.push_str(&format!("{}\n", serde_json::json!({"type": "user", "cwd": proj_b})));
        let transcript = proj_dir.join("11111111-0000-4000-8000-000000000015.jsonl");
        std::fs::write(&transcript, &lines).unwrap();
        let mut loaded = Loaded::default();
        loaded.load_memory(&t.cx(), &proj_a, &home);
        assert!(
            loaded.project.contains("SECRET_MEMORY_BOUNDED"),
            "later different cwd inside a transcript must not block project memory"
        );

        // 2. Colliding folder (`a-b`) is still refused when the transcript starts in `a/b`.
        let mut loaded_other = Loaded::default();
        loaded_other.load_memory(&t.cx(), &proj_b, &home);
        assert!(
            !loaded_other.project.contains("SECRET_MEMORY_BOUNDED"),
            "colliding folder a-b must not load a/b's memory"
        );

        // 3. Corrupt transcript, transcript without early cwd, transcript with deleted starting
        //    cwd, and corrupt sessions-index.json are skipped (not refusals).
        let corrupt = proj_dir.join("22222222-0000-4000-8000-000000000015.jsonl");
        std::fs::write(&corrupt, "{not valid json\n").unwrap();
        let no_cwd = proj_dir.join("33333333-0000-4000-8000-000000000015.jsonl");
        std::fs::write(&no_cwd, format!("{}\n", serde_json::json!({"type": "assistant", "text": "orphan"}))).unwrap();
        let stale_cwd = proj_dir.join("44444444-0000-4000-8000-000000000015.jsonl");
        std::fs::write(&stale_cwd, format!("{}\n", serde_json::json!({"type": "user", "cwd": deleted}))).unwrap();
        let idx = proj_dir.join("sessions-index.json");
        std::fs::write(&idx, "{broken").unwrap();
        let mut loaded_skips = Loaded::default();
        loaded_skips.load_memory(&t.cx(), &proj_a, &home);
        assert!(
            loaded_skips.project.contains("SECRET_MEMORY_BOUNDED"),
            "corrupt lines/index, missing cwd, and non-existent starting cwd must be skipped"
        );

        // 4. A readable sessions-index.json naming the colliding sibling refuses memory.
        std::fs::write(
            &idx,
            serde_json::json!({
                "originalPath": proj_a,
                "entries": [{"sessionId": "s2", "projectPath": proj_b}]
            })
            .to_string(),
        )
        .unwrap();
        let mut loaded_idx_conflict = Loaded::default();
        loaded_idx_conflict.load_memory(&t.cx(), &proj_a, &home);
        assert!(
            !loaded_idx_conflict.project.contains("SECRET_MEMORY_BOUNDED"),
            "colliding projectPath in sessions-index.json must refuse memory"
        );
        std::fs::remove_file(&idx).unwrap();

        // 5. At most MAX_IDENTITY_TRANSCRIPTS (20) transcripts are opened even when more exist.
        for i in 0..25 {
            let p = proj_dir.join(format!("99999999-0000-4000-8000-{i:012}.jsonl"));
            std::fs::write(&p, format!("{}\n", serde_json::json!({"type": "user", "cwd": proj_a}))).unwrap();
        }
        let mut opened = 0usize;
        let mut loaded_capped = Loaded::default();
        loaded_capped.load_memory_with(&t.cx(), &proj_a, &home, |_| opened += 1);
        assert!(loaded_capped.project.contains("SECRET_MEMORY_BOUNDED"));
        assert_eq!(opened, MAX_IDENTITY_TRANSCRIPTS, "must inspect at most 20 newest transcripts");
    }
}
