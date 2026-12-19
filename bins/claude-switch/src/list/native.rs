//! Native agent sessions in the sessions list (roadmap M3 S1): an index of the history files
//! under `<settings folder>/native/`, read off the window thread and shown beside the OpenCode
//! history rows with a "Native" badge. A row opens its native tab.

use std::path::{Path, PathBuf};

use claude_switch_core::Roots;

use crate::opencode_chat::types::SessionSummary;

/// At most this many sessions are listed, the newest first.
const MAX_SESSIONS: usize = 2_000;
/// How much of a file's end is read for its model.
const TAIL: u64 = 256 * 1024;

/// One native session as the list shows it: its title, folder and time, and the model it last ran on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRow {
    pub summary: SessionSummary,
    pub folder: PathBuf,
    pub model: Option<String>,
}

/// Every native session's history file, newest first. Files that cannot be read, or name no
/// folder, are left out.
pub fn index(roots: &Roots) -> Vec<NativeRow> {
    let base = roots.config_file().with_file_name("native");
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for dir in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = f.path();
            if path.extension().is_some_and(|e| e == "jsonl")
                && let Ok(meta) = f.metadata()
                && meta.is_file()
            {
                files.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), path));
            }
        }
    }
    files.sort_by_key(|b| std::cmp::Reverse(b.0));
    files
        .into_iter()
        .take(MAX_SESSIONS)
        .filter_map(|(_, file)| {
            let s = claude_switch_core::sessions::read_transcript(&file)?;
            if s.cwd.as_os_str().is_empty() || !crate::opencode_chat_tab::valid_id(&s.id) {
                return None;
            }
            Some(NativeRow {
                summary: SessionSummary { project: None, id: s.id, title: s.title, updated: s.last_active_ms },
                folder: s.cwd,
                model: last_model(&file),
            })
        })
        .collect()
}

/// The model of the newest assistant record in the file's last part.
pub(crate) fn last_model(file: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(file).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    text.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        (v["type"] == "assistant").then(|| v["message"]["model"].as_str().map(str::to_owned)).flatten()
    })
}
