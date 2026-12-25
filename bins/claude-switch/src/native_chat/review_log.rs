//! Local comparisons only. Neither commands nor free text from the reviewer belong in this file.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use claude_switch_core::{lock_app_file, read_bounded, write_recovery_file};
use serde::{Deserialize, Serialize};

const FILE: &str = "review-comparisons.json";
const LIMIT: usize = 200;
const CATEGORIES: &[&str] = &[
    "Bash",
    "Git",
    "Delete",
    "Build",
    "Read",
    "Write",
    "Edit",
    "WebFetch",
    "WebSearch",
    "WebResearch",
    "MCP",
    "Other",
];

fn category_name(input: &str) -> &'static str {
    CATEGORIES.iter().copied().find(|&name| name == input).unwrap_or("Other")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    category: String,
    suggested: Option<bool>,
    approved: bool,
}

// Disk access and formatting run on workers. A window only copies finished rows.
static CACHE: Mutex<BTreeMap<PathBuf, Vec<String>>> = Mutex::new(BTreeMap::new());

pub(crate) fn lines(folder: &Path) -> Vec<String> {
    CACHE
        .try_lock()
        .ok()
        .and_then(|cache| cache.get(folder).cloned())
        .unwrap_or_else(|| vec!["Loading local reviews…".into()])
}

/// On the Settings worker, including when a different window may have saved an answer.
pub(crate) fn refresh(folder: &Path) {
    ready(folder);
}

/// Called on a worker after the user decides. A missing suggestion never counts as disagreement.
#[cfg(test)]
pub(crate) fn record(folder: &Path, category: &'static str, suggested: Option<bool>, approved: bool) {
    record_since(folder, SystemTime::now(), category, suggested, approved);
}

pub(crate) fn record_since(
    folder: &Path,
    started: SystemTime,
    category: &'static str,
    suggested: Option<bool>,
    approved: bool,
) {
    update(folder, Some(Entry { category: category_name(category).into(), suggested, approved }), false, Some(started));
}

pub(crate) fn ready(folder: &Path) -> bool {
    update(folder, None, false, None)
}

pub(crate) fn clear(folder: &Path) {
    update(folder, None, true, None);
}

fn update(folder: &Path, entry: Option<Entry>, clear: bool, started: Option<SystemTime>) -> bool {
    let path = folder.join(FILE);
    let deadline = Instant::now() + Duration::from_secs(2);
    // Hold the same lock through publication so a slow refresh cannot overwrite newer rows.
    let lock = loop {
        match lock_app_file(&path) {
            Ok(guard) => break Some(guard),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    // Keep only a deletion boundary, never review data, across windows. A card
    // already showing at deletion must not recreate the history when answered.
    let boundary = folder.join("review-cleared");
    let result = if lock.is_none() {
        Err("locked or read-only")
    } else if clear {
        match write_recovery_file(&boundary, b"").map_err(|_| ()).and_then(|_| match std::fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r.map_err(|_| ()),
        }) {
            Ok(()) => Ok(summary(&[])),
            Err(_) => Err("could not be deleted"),
        }
    } else {
        if let Some(when) = started {
            match boundary.symlink_metadata() {
                Ok(m) if m.modified().is_ok_and(|cutoff| cutoff < when) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return false,
            }
        }
        load(&path, entry)
    };
    let ok = result.is_ok();
    let rows = result.unwrap_or_else(|why| vec![format!("Local review log: {why}."), "Paid reviews paused.".into()]);
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.to_owned(), rows);
    ok
}

fn load(path: &Path, entry: Option<Entry>) -> Result<Vec<String>, &'static str> {
    if path.parent().and_then(|p| p.metadata().ok()).is_some_and(|m| m.permissions().readonly()) {
        return Err("read-only");
    }
    let mut entries: Vec<Entry> = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            if meta.permissions().readonly() || std::fs::OpenOptions::new().write(true).open(path).is_err() {
                return Err("read-only");
            }
            serde_json::from_slice(&read_bounded(path, 32 * 1024).map_err(|_| "unreadable")?).map_err(|_| "damaged")?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        _ => return Err("unreadable"),
    };
    // Leave an unknown or damaged file alone. Never display its text or copy it to a new file.
    if entries.len() > LIMIT || entries.iter().any(|e| !CATEGORIES.contains(&e.category.as_str())) {
        return Err("damaged");
    }
    if let Some(next) = entry {
        if entries.len() == LIMIT {
            entries.remove(0);
        }
        entries.push(next);
        write_recovery_file(path, &serde_json::to_vec(&entries).map_err(|_| "invalid")?).map_err(|_| "write failed")?;
    }
    Ok(summary(&entries))
}

fn summary(entries: &[Entry]) -> Vec<String> {
    if entries.is_empty() {
        return vec!["No reviews recorded yet.".into()];
    }
    let mut agreed = 0;
    let mut missing = 0;
    let mut differences = BTreeMap::<&str, [usize; 2]>::new();
    let mut recent = Vec::new();
    for entry in entries.iter().rev() {
        match entry.suggested {
            None => missing += 1,
            Some(answer) if answer == entry.approved => agreed += 1,
            Some(answer) => {
                let name = category_name(&entry.category);
                differences.entry(name).or_default()[usize::from(answer)] += 1;
                if recent.len() < 3 {
                    let direction = if answer {
                        "reviewer would allow, you declined"
                    } else {
                        "reviewer would decline, you allowed"
                    };
                    recent.push(format!("{name} — {direction}"));
                }
            }
        }
    }
    let total = entries.len();
    let compared = total - missing;
    let mut rows = vec![
        format!("Last {total} decisions on this PC. {missing} had no reviewer answer."),
        format!("Agreed on {agreed} of {compared} comparisons. Disagreed on {}.", compared - agreed),
    ];
    for (name, [decline, allow]) in differences {
        rows.push(format!("{name} — you allowed, reviewer declined ({decline})"));
        rows.push(format!("{name} — you declined, reviewer allowed ({allow})"));
    }
    if !recent.is_empty() {
        rows.push("Recent disagreements, newest first".into());
        rows.extend(recent);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached(folder: &Path) -> String {
        CACHE.lock().unwrap()[folder].join("\n")
    }

    #[test]
    fn a_read_only_log_stops_recording_and_explains_why() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, "[]").unwrap();
        let mut permissions = path.metadata().unwrap().permissions();
        let original = permissions.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        assert!(!ready(dir.path()));
        std::fs::set_permissions(&path, original).unwrap();
        assert!(cached(dir.path()).contains("read-only"));
    }

    #[test]
    fn concurrent_windows_keep_both_decisions_and_count_only_answers() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        std::thread::scope(|scope| {
            scope.spawn(|| record(folder, "Git", Some(true), false));
            scope.spawn(|| record(folder, "Git", Some(false), true));
        });
        record(folder, "WebResearch", None, true);
        record(folder, "secret input", Some(true), true);
        refresh(folder);
        let rows = cached(folder);
        assert!(rows.lines().all(|line| line.chars().count() <= 64), "{rows}");
        assert!(rows.contains("1 had no reviewer") && rows.contains("Agreed on 1 of 3"), "{rows}");
        assert!(
            rows.contains("reviewer would allow, you declined") && rows.contains("reviewer would decline, you allowed")
        );
        let file = folder.join(FILE);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("secret input"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn the_oldest_review_expires_and_untrusted_records_are_never_shown_or_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let file = folder.join(FILE);
        let entries: Vec<_> =
            (0..LIMIT).map(|i| Entry { category: "Read".into(), suggested: Some(true), approved: i != 0 }).collect();
        std::fs::write(&file, serde_json::to_vec(&entries).unwrap()).unwrap();
        record(folder, "Write", Some(false), false);
        assert!(cached(folder).contains("Agreed on 200 of 200"));
        let invalid = br#"[{"category":"untrusted","suggested":true,"approved":false}]"#;
        std::fs::write(&file, invalid).unwrap();
        refresh(folder);
        record(folder, "Read", Some(true), true);
        assert_eq!(std::fs::read(&file).unwrap().as_slice(), invalid);
        assert!(!cached(folder).contains("untrusted"));
        assert!(cached(folder).contains("damaged"));
        assert!(!ready(folder));
        let old = SystemTime::UNIX_EPOCH;
        clear(folder);
        record_since(folder, old, "Write", Some(true), true);
        assert!(!file.exists());
        assert!(ready(folder));
    }
}
