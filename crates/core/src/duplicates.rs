//! "Clean up duplicates…": sessions whose every turn another session also holds.
//!
//! Copies still collect (Open a copy, forks, `--fork-session`, account copies from before
//! `account_copy`). A session is read as the ordered list of its `user` and `assistant`
//! records, each by its content (its role and `message.content`, never its uuid, which a copy
//! changes). Two kinds are found:
//!
//! - **Copy:** session A begins with the same record as session B, every record of A is also
//!   in B, and B has more records. With the same records, the later changed file is the copy.
//!   Two sessions that went on separately from one handover note hold turns the other lacks,
//!   so neither is one.
//! - **Handed over:** a handover note in session N names session O (`## Source session`,
//!   `ID: O`), and O has no turn after the note was written. N holds O's summary; O is an older
//!   leftover from before handovers deleted their originals.
//!
//! A running session, and a transcript changed in the last [`QUIET_MS`], is never listed.
//! Whole transcripts are read: callers run [`scan`] off the window's thread. Nothing here
//! deletes anything; the app sends the ticked ones through `delete::delete`.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A transcript changed this recently may still be written to: it is left out.
pub const QUIET_MS: u64 = 15 * 60 * 1000;

/// What a listed session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every turn of it is in the holder, which has more (or began earlier).
    Copy,
    /// A handover note in the holder names it, and it has no turn after the note.
    HandedOver,
}

/// A session that can go, and the session that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub holder: String,
    pub kind: Kind,
}

/// A handover note found in a transcript: the session it names and when it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub original: String,
    pub at_ms: i64,
}

/// What the scan needs of one transcript.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub id: String,
    /// The file's modification time, milliseconds since 1970; 0 when unknown.
    pub modified_ms: u64,
    /// The `user` and `assistant` records, in file order, each as a hash of its content.
    pub turns: Vec<u64>,
    /// The newest timestamp of those records.
    pub last_turn_ms: Option<i64>,
    /// The first handover note among its prompts.
    pub note: Option<Note>,
}

/// Reads one transcript whole. `None` when it cannot be opened.
pub fn read(id: &str, file: &Path) -> Option<Transcript> {
    let f = std::fs::File::open(file).ok()?;
    let mut t = Transcript { id: id.to_owned(), modified_ms: crate::modified_ms(file), ..Transcript::default() };
    for line in BufReader::new(f).split(b'\n') {
        let Ok(line) = line else { break };
        // Cheap test first: most lines of a long transcript are tool output inside a record
        // that is read anyway, but progress and summary lines need no parse.
        if !contains(&line, b"\"message\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        t.add(&v);
    }
    Some(t)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

impl Transcript {
    /// Takes one record of the transcript; records other than `user` and `assistant` are skipped.
    pub fn add(&mut self, v: &Value) {
        let role = v["type"].as_str().unwrap_or("");
        if role != "user" && role != "assistant" {
            return;
        }
        let content = &v["message"]["content"];
        if content.is_null() {
            return;
        }
        let mut h = DefaultHasher::new();
        role.hash(&mut h);
        hash_value(content, &mut h);
        self.turns.push(h.finish());
        let at = v["timestamp"].as_str().and_then(crate::transcript::timestamp_ms);
        if let Some(at) = at {
            self.last_turn_ms = Some(self.last_turn_ms.map_or(at, |l| l.max(at)));
        }
        if role == "user"
            && self.note.is_none()
            && let (Some(original), Some(at_ms)) = (note_names(content), at)
        {
            self.note = Some(Note { original, at_ms });
        }
    }
}

/// Hashes a JSON value with its objects' keys in sorted order, so that two copies written
/// with their keys in another order still match.
fn hash_value(v: &Value, h: &mut DefaultHasher) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => (1u8, b).hash(h),
        Value::Number(n) => (2u8, n.to_string()).hash(h),
        Value::String(s) => (3u8, s).hash(h),
        Value::Array(a) => {
            (4u8, a.len()).hash(h);
            for item in a {
                hash_value(item, h);
            }
        }
        Value::Object(o) => {
            (5u8, o.len()).hash(h);
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            for k in keys {
                k.hash(h);
                hash_value(&o[k], h);
            }
        }
    }
}

/// The session a handover note names: a prompt's text (not a tool result) with a
/// `## Source session` section whose `ID:` line gives the id.
pub fn note_names(content: &Value) -> Option<String> {
    let texts: Vec<&str> = match content {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => {
            blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect()
        }
        _ => return None,
    };
    texts.into_iter().find_map(|text| {
        let mut lines = text.lines().skip_while(|l| l.trim_end() != "## Source session").skip(1);
        lines.by_ref().take_while(|l| !l.starts_with("## ")).find_map(|l| {
            let id = l.strip_prefix("ID: ")?.trim();
            let plain = !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            plain.then(|| id.to_owned())
        })
    })
}

/// Whether `t` may be listed: not running, and not changed in the last [`QUIET_MS`].
fn quiet(t: &Transcript, running: &HashSet<String>, now_ms: u64) -> bool {
    t.modified_ms != 0
        && t.modified_ms.saturating_add(QUIET_MS) <= now_ms
        && !running.contains(&t.id.to_ascii_lowercase())
}

/// The sessions that can go, each with the session that holds it. `running` holds the running
/// sessions' ids in lower case. A session is listed once: as a copy if it is one, else as
/// handed over.
pub fn find(all: &[Transcript], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    let mut by_first: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, t) in all.iter().enumerate() {
        if let Some(&first) = t.turns.first() {
            by_first.entry(first).or_default().push(i);
        }
    }
    let sets: Vec<HashSet<u64>> = all.iter().map(|t| t.turns.iter().copied().collect()).collect();
    // Which of two transcripts holding the same turns is the original: more turns, else the
    // earlier changed, else the smaller id.
    let rank = |i: usize| {
        let t = &all[i];
        (std::cmp::Reverse(t.turns.len()), t.modified_ms, t.id.as_str())
    };
    let mut out = Vec::new();
    let mut listed = HashSet::new();
    for (a, t) in all.iter().enumerate() {
        let Some(first) = t.turns.first() else { continue };
        if !quiet(t, running, now_ms) {
            continue;
        }
        let holder = by_first[first]
            .iter()
            .copied()
            .filter(|&b| b != a && rank(b) < rank(a) && t.turns.iter().all(|h| sets[b].contains(h)))
            .min_by(|&x, &y| rank(x).cmp(&rank(y)));
        if let Some(b) = holder {
            listed.insert(a);
            out.push(Found { id: t.id.clone(), holder: all[b].id.clone(), kind: Kind::Copy });
        }
    }
    let index: HashMap<String, usize> = all.iter().enumerate().map(|(i, t)| (t.id.to_ascii_lowercase(), i)).collect();
    let mut handed = HashSet::new();
    for n in all {
        let Some(note) = &n.note else { continue };
        let Some(&o) = index.get(&note.original.to_ascii_lowercase()) else { continue };
        let original = &all[o];
        if original.id.eq_ignore_ascii_case(&n.id) || listed.contains(&o) || !handed.insert(o) {
            continue;
        }
        let ended = original.last_turn_ms.is_some_and(|last| last <= note.at_ms);
        if ended && quiet(original, running, now_ms) {
            out.push(Found { id: original.id.clone(), holder: n.id.clone(), kind: Kind::HandedOver });
        } else {
            handed.remove(&o);
        }
    }
    out
}

/// Reads every transcript and finds what can go. `files` are the sessions' ids and transcripts.
pub fn scan(files: &[(String, PathBuf)], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    let all: Vec<Transcript> = files.iter().filter_map(|(id, file)| read(id, file)).collect();
    find(&all, running, now_ms)
}

#[cfg(test)]
mod tests;
