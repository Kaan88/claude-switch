//! Automatic cleanup of handed-over sessions once their successor is done.
//!
//! Automatic handover keeps the old session at handover time so the new session can read the old
//! transcript for details. Once the successor no longer needs it — its tab has ended (not running
//! or open in a tab) or it has itself handed over to a started session — the old session is moved
//! to the Recycle Bin using [`crate::delete::delete_unattended`] and the same checks as Delete
//! session. Pinned sessions, originals that gained conversation turns after the handover, and
//! sessions whose successor never started stay. See `docs/DESIGN.md`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::delete::{Bin, delete_unattended, is_link};
use crate::duplicates::MAX_TRANSCRIPT;
use crate::marks::Marks;
use crate::sessions::Stamp;
use crate::{Config, Roots, Session};

/// Minimal session metadata needed to evaluate handed-over cleanup candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub file: PathBuf,
}

impl Entry {
    pub fn from_sessions(sessions: &[Session]) -> Vec<Self> {
        sessions.iter().map(|s| Self { id: s.id.clone(), file: s.file.clone() }).collect()
    }
}

/// Why a handed-over session's successor no longer needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyReason {
    /// The successor is neither running nor open in any tab.
    SuccessorEnded,
    /// The successor has itself handed over to a started session.
    SuccessorHandedOver,
}

/// Why a handed-over session was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepReason {
    Pinned,
    OriginalRunning,
    OriginalOpenInTab,
    Ambiguous,
    OutsideAccountRoot,
    SuccessorNeverStarted,
    SuccessorActive,
    OriginalChanged,
    OriginalUnverifiable,
}

impl KeepReason {
    pub fn text(self) -> &'static str {
        match self {
            Self::Pinned => "it is pinned",
            Self::OriginalRunning => "it is running",
            Self::OriginalOpenInTab => "it is open in a tab",
            Self::Ambiguous => "its session id exists at more than one transcript path",
            Self::OutsideAccountRoot => "its transcript is outside configured account folders",
            Self::SuccessorNeverStarted => "its successor has no started transcript",
            Self::SuccessorActive => "its successor is still active",
            Self::OriginalChanged => "it has conversation turns after the handover",
            Self::OriginalUnverifiable => "its transcript could not be verified as unchanged",
        }
    }

    /// True when the session should not be retried until its state changes.
    pub fn permanent_for_state(self) -> bool {
        matches!(self, Self::Ambiguous | Self::OutsideAccountRoot | Self::OriginalChanged | Self::OriginalUnverifiable)
    }
}

/// A handed-over session eligible to be moved to the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub id: String,
    pub file: PathBuf,
    pub successor_id: String,
    pub reason: ReadyReason,
    /// The original transcript's stamp when verified unchanged; re-checked under the delete lock.
    pub stamp: Stamp,
}

/// A handed-over session that was kept and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub id: String,
    pub successor_id: String,
    pub reason: KeepReason,
}

/// The decision for every handed-over session in the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub ready: Vec<Ready>,
    pub kept: Vec<Kept>,
}

/// A session moved to the Recycle Bin by the cleanup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub id: String,
    pub folder_error: Option<String>,
    pub linked_folder: Option<PathBuf>,
    pub marks_error: Option<String>,
    pub meaning_error: Option<String>,
}

/// A ready session whose deletion was refused at the last moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub id: String,
    pub successor_id: String,
    pub reason: String,
}

/// What one cleanup pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub removed: Vec<Removed>,
    pub kept: Vec<Kept>,
    pub failed: Vec<Failed>,
}

/// Non-conversation record types that do not count as new user/assistant turns.
const NON_CONVERSATION: &[&str] = &[
    "progress",
    "summary",
    "ai-title",
    "agent-name",
    "cost-state",
    "file-history-snapshot",
    "turn_duration",
    "custom-title",
    "last-prompt",
    "agent-setting",
    "session-owner",
    "derived-from",
];

fn is_non_conversation(kind: &str, v: &Value) -> bool {
    match kind {
        "system" => matches!(v["subtype"].as_str(), Some("turn_duration" | "bridge_status")),
        "queue-operation" => matches!(v["operation"].as_str(), Some("remove" | "dequeue" | "popAll")),
        _ => NON_CONVERSATION.contains(&kind),
    }
}

#[derive(Clone, Copy, Debug)]
struct Turns {
    first_turn_ms: Option<i64>,
    last_turn_ms: Option<i64>,
    has_undated_turn: bool,
    stamp: Stamp,
}

/// Reads conversation turn timestamps from a transcript, refusing symlinks, oversized files,
/// malformed lines, and files modified while being read.
fn read_turns(file: &Path) -> Option<Turns> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || is_link(&meta) {
        return None;
    }
    let f = File::open(file).ok()?;
    let before = Stamp::of_file(&f)?;
    if before.size() > MAX_TRANSCRIPT {
        return None;
    }
    let mut reader = BufReader::new((&f).take(MAX_TRANSCRIPT.saturating_add(1)));
    let mut line = Vec::new();
    let mut total = 0u64;
    let mut first_turn_ms: Option<i64> = None;
    let mut last_turn_ms: Option<i64> = None;
    let mut has_undated_turn = false;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_TRANSCRIPT {
            return None;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { return None };
        if !v.is_object() {
            return None;
        }
        let kind = v.get("type").and_then(Value::as_str)?;
        if is_non_conversation(kind, &v) {
            continue;
        }
        if let Some(at) = v["timestamp"].as_str().and_then(crate::transcript::timestamp_ms) {
            first_turn_ms = Some(first_turn_ms.map_or(at, |cur| cur.min(at)));
            last_turn_ms = Some(last_turn_ms.map_or(at, |cur| cur.max(at)));
        } else {
            has_undated_turn = true;
        }
    }
    let same_handle = Stamp::of_file(&f) == Some(before);
    let path_meta = std::fs::symlink_metadata(file).ok()?;
    if !path_meta.is_file() || is_link(&path_meta) {
        return None;
    }
    let reopened = File::open(file).ok()?;
    let same_path = Stamp::of_file(&reopened) == Some(before);
    if !same_handle || !same_path || total != before.size() {
        return None;
    }
    Some(Turns { first_turn_ms, last_turn_ms, has_undated_turn, stamp: before })
}

fn account_projects_roots(config: &Config) -> Vec<PathBuf> {
    config.accounts.iter().filter_map(|a| std::fs::canonicalize(a.cli_dir.join("projects")).ok()).collect()
}

fn in_account_projects(file: &Path, projects_roots: &[PathBuf]) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(file) else { return false };
    if !meta.is_file() || is_link(&meta) {
        return false;
    }
    let Ok(canonical) = std::fs::canonicalize(file) else { return false };
    let in_projects_dir =
        canonical.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|n| n == "projects");
    in_projects_dir && projects_roots.iter().any(|root| canonical.starts_with(root))
}

fn read_cached(cache: &mut HashMap<String, Option<Turns>>, key: &str, file: &Path) -> Option<Turns> {
    if let Some(cached) = cache.get(key) {
        return *cached;
    }
    let parsed = read_turns(file);
    cache.insert(key.to_owned(), parsed);
    parsed
}

fn started_first_ms(
    id: &str,
    marks: &Marks,
    by_id: &HashMap<String, &Entry>,
    all_ambiguous: &HashSet<String>,
    turns_cache: &mut HashMap<String, Option<Turns>>,
) -> Option<i64> {
    if marks.has_pending_handover_pin(id) {
        return None;
    }
    let key = id.to_ascii_lowercase();
    if all_ambiguous.contains(&key) {
        return None;
    }
    let entry = by_id.get(&key)?;
    let turns = read_cached(turns_cache, &key, &entry.file)?;
    turns.first_turn_ms
}

/// Evaluates all handed-over sessions in `entries` and classifies each as ready to recycle or
/// kept (with the reason).
pub fn plan(
    config: &Config,
    entries: &[Entry],
    marks: &Marks,
    running_ids: &HashSet<String>,
    open_tab_ids: &HashSet<String>,
    ambiguous_ids: &HashSet<String>,
) -> Plan {
    let mut by_id: HashMap<String, &Entry> = HashMap::new();
    let mut all_ambiguous: HashSet<String> = ambiguous_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    for entry in entries {
        let key = entry.id.to_ascii_lowercase();
        if by_id.insert(key.clone(), entry).is_some() {
            all_ambiguous.insert(key);
        }
    }
    let running: HashSet<String> = running_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    let open_tabs: HashSet<String> = open_tab_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    let projects_roots = account_projects_roots(config);
    let mut turns_cache: HashMap<String, Option<Turns>> = HashMap::new();

    let mut out = Plan::default();
    for entry in entries {
        let Some(successor_id) = marks.handed_over_to(&entry.id) else { continue };
        let o_key = entry.id.to_ascii_lowercase();
        let s_key = successor_id.to_ascii_lowercase();

        let keep = |reason: KeepReason| Kept { id: entry.id.clone(), successor_id: successor_id.to_owned(), reason };

        if all_ambiguous.contains(&o_key) {
            out.kept.push(keep(KeepReason::Ambiguous));
            continue;
        }
        if marks.pinned(&entry.id) {
            out.kept.push(keep(KeepReason::Pinned));
            continue;
        }
        if running.contains(&o_key) {
            out.kept.push(keep(KeepReason::OriginalRunning));
            continue;
        }
        if open_tabs.contains(&o_key) {
            out.kept.push(keep(KeepReason::OriginalOpenInTab));
            continue;
        }
        if !in_account_projects(&entry.file, &projects_roots) {
            out.kept.push(keep(KeepReason::OutsideAccountRoot));
            continue;
        }

        let Some(successor_first_ms) = started_first_ms(successor_id, marks, &by_id, &all_ambiguous, &mut turns_cache)
        else {
            out.kept.push(keep(KeepReason::SuccessorNeverStarted));
            continue;
        };

        // Condition 2: the successor has itself handed over to a started session (chain).
        // Guard against cycles by requiring the next session to differ from both original and successor.
        let successor_handed_over = marks.handed_over_to(successor_id).is_some_and(|next_id| {
            !next_id.eq_ignore_ascii_case(&entry.id)
                && !next_id.eq_ignore_ascii_case(successor_id)
                && started_first_ms(next_id, marks, &by_id, &all_ambiguous, &mut turns_cache).is_some()
        });

        // Condition 1: the successor's tab has ended (not running and not open/sleeping in a tab).
        let reason = if successor_handed_over {
            ReadyReason::SuccessorHandedOver
        } else if !running.contains(&s_key) && !open_tabs.contains(&s_key) {
            ReadyReason::SuccessorEnded
        } else {
            out.kept.push(keep(KeepReason::SuccessorActive));
            continue;
        };

        let Some(orig_turns) = read_cached(&mut turns_cache, &o_key, &entry.file) else {
            out.kept.push(keep(KeepReason::OriginalUnverifiable));
            continue;
        };
        if orig_turns.has_undated_turn {
            out.kept.push(keep(KeepReason::OriginalUnverifiable));
            continue;
        }
        let Some(last_turn_ms) = orig_turns.last_turn_ms else {
            out.kept.push(keep(KeepReason::OriginalUnverifiable));
            continue;
        };
        if last_turn_ms > successor_first_ms {
            out.kept.push(keep(KeepReason::OriginalChanged));
            continue;
        }

        out.ready.push(Ready {
            id: entry.id.clone(),
            file: entry.file.clone(),
            successor_id: successor_id.to_owned(),
            reason,
            stamp: orig_turns.stamp,
        });
    }
    out
}

/// Runs one handed-over cleanup pass off the window thread: evaluates candidates against fresh
/// `marks.json`, recycles each eligible session through [`delete_unattended`], and cleans up its
/// marks and kept summary.
#[allow(clippy::too_many_arguments)]
pub fn cleanup(
    roots: &Roots,
    config: &Config,
    entries: &[Entry],
    running_ids: &HashSet<String>,
    open_tab_ids: &HashSet<String>,
    ambiguous_ids: &HashSet<String>,
    bin: &dyn Bin,
    marks_read_only: bool,
) -> Report {
    let mut marks = match if marks_read_only { Marks::load_for_inventory(roots) } else { Marks::load(roots) } {
        Ok(m) => m,
        Err(_) => return Report::default(),
    };
    let planned = plan(config, entries, &marks, running_ids, open_tab_ids, ambiguous_ids);
    let projects_roots = account_projects_roots(config);
    let mut report = Report { kept: planned.kept, ..Report::default() };

    for item in planned.ready {
        let also = || -> Result<(), String> {
            let meta = std::fs::symlink_metadata(&item.file).map_err(|e| format!("could not read transcript: {e}"))?;
            if !meta.is_file() || is_link(&meta) {
                return Err("transcript is no longer a plain file".into());
            }
            let f = File::open(&item.file).map_err(|e| format!("could not open transcript: {e}"))?;
            if Stamp::of_file(&f) != Some(item.stamp) {
                return Err("the original transcript changed while checking".into());
            }
            if !in_account_projects(&item.file, &projects_roots) {
                return Err("transcript is outside configured account folders".into());
            }
            let saved = Marks::load_for_inventory(roots).map_err(|e| e.to_string())?;
            if saved.pinned(&item.id) {
                return Err("it is pinned".into());
            }
            if !saved.handed_over_to(&item.id).is_some_and(|to| to.eq_ignore_ascii_case(&item.successor_id)) {
                return Err("its handover link changed".into());
            }
            if item.reason == ReadyReason::SuccessorEnded {
                let (running, gap) = crate::running::scan_explained(roots, config);
                if let Some(gap) = gap {
                    return Err(format!("the running-session check was incomplete ({gap})"));
                }
                if crate::running::find(&running, &item.successor_id).is_some() {
                    return Err("its successor is running".into());
                }
            }
            Ok(())
        };

        match delete_unattended(roots, config, &item.id, &item.file, bin, also) {
            Ok(outcome) => {
                let marks_error = if marks_read_only {
                    None
                } else {
                    marks.forget_recycled(roots, &item.id).err().map(|e| e.to_string())
                };
                let meaning_error = forget_meaning_on_disk(roots, &item.id).err();
                report.removed.push(Removed {
                    id: item.id,
                    folder_error: outcome.folder_error,
                    linked_folder: outcome.plan.linked_folder,
                    marks_error,
                    meaning_error,
                });
            }
            Err(e) => {
                report.failed.push(Failed { id: item.id, successor_id: item.successor_id, reason: e.to_string() });
            }
        }
    }

    report
}

fn forget_meaning_on_disk(roots: &Roots, id: &str) -> Result<(), String> {
    let path = crate::meaning::Cache::path(roots);
    let mut cache = crate::meaning::Cache::load(&path);
    if cache.digests.remove(id).is_some() {
        cache.save(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
