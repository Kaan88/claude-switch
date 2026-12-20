//! Reads Magic Context's store (`context.db`) for each session, read only. Tables and columns are
//! looked up first, since older stores lack some of them; a missing one counts as nothing there.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use crate::report::{McStats, Tokens};

/// Where Magic Context keeps its store: `MAGIC_CONTEXT_STORAGE_DIR`, then
/// `$XDG_DATA_HOME/cortexkit/magic-context`, then `~/.local/share/cortexkit/magic-context` (on
/// Windows `%USERPROFILE%\.local\share\...`), each with `context.db` in it.
pub fn default_path() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = env("MAGIC_CONTEXT_STORAGE_DIR")
        .or_else(|| env("XDG_DATA_HOME").map(|d| d.join("cortexkit").join("magic-context")))
        .or_else(|| {
            env("HOME")
                .or_else(|| env("USERPROFILE"))
                .map(|h| h.join(".local").join("share").join("cortexkit").join("magic-context"))
        })?;
    Some(dir.join("context.db"))
}

pub struct Store {
    db: Connection,
    columns: HashMap<String, HashSet<String>>,
}

impl Store {
    /// Opens the store read only: SQLite then never writes to it.
    pub fn open(path: &Path) -> Result<Self, String> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags).map_err(|e| e.to_string())?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
        let mut columns = HashMap::new();
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect())
            .map_err(|e| e.to_string())?;
        for t in tables {
            let cols: HashSet<String> = db
                .prepare(&format!("PRAGMA table_info(\"{}\")", t.replace('"', "")))
                .and_then(|mut q| q.query_map([], |r| r.get::<_, String>(1))?.collect())
                .map_err(|e| e.to_string())?;
            columns.insert(t, cols);
        }
        Ok(Self { db, columns })
    }

    fn has(&self, table: &str, cols: &[&str]) -> bool {
        self.columns.get(table).is_some_and(|c| cols.iter().all(|k| c.contains(*k)))
    }

    /// `harness = 'opencode'` where the table has the column (Pi and others share the store).
    fn opencode(&self, table: &str) -> &'static str {
        if self.has(table, &["harness"]) { " AND harness = 'opencode'" } else { "" }
    }

    fn count(&self, table: &str, extra: &str, id: &str) -> u64 {
        if !self.has(table, &["session_id"]) {
            return 0;
        }
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE session_id = ?1{}{extra}", self.opencode(table));
        self.db.query_row(&sql, [id], |r| r.get::<_, i64>(0)).map(|n| n.max(0) as u64).unwrap_or(0)
    }

    pub fn session(&self, id: &str) -> McStats {
        let mut s = McStats {
            seen: self.count("session_meta", "", id) > 0,
            tags: self.count("tags", "", id),
            compartments: self.count("compartments", "", id),
            ..Default::default()
        };
        if self.has("transform_decisions", &["materialized"]) {
            s.rewrites = self.count("transform_decisions", " AND materialized = 1", id);
        }
        let cols = ["input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens"];
        if self.has("subagent_invocations", &cols) {
            let sql = format!(
                "SELECT COUNT(*), TOTAL(input_tokens), TOTAL(output_tokens), TOTAL(cache_read_tokens), \
                 TOTAL(cache_write_tokens) FROM subagent_invocations WHERE session_id = ?1{}",
                self.opencode("subagent_invocations")
            );
            if let Ok((n, i, o, r, w)) = self.db.query_row(&sql, [id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            }) {
                s.runs = n.max(0) as u64;
                s.run_tokens = Tokens {
                    input: i.max(0.0) as u64,
                    output: o.max(0.0) as u64,
                    reasoning: 0,
                    cache_read: r.max(0.0) as u64,
                    cache_write: w.max(0.0) as u64,
                };
            }
        } else if self.has("historian_runs", &["session_id"]) {
            s.runs = self.count("historian_runs", "", id);
        }
        s
    }

    /// Which of the tables this report reads are there, for the note under the report.
    pub fn found(&self) -> String {
        let names = ["session_meta", "tags", "compartments", "transform_decisions", "subagent_invocations"];
        let have: Vec<&str> = names.iter().copied().filter(|t| self.columns.contains_key(*t)).collect();
        let missing: Vec<&str> = names.iter().copied().filter(|t| !self.columns.contains_key(*t)).collect();
        if missing.is_empty() {
            format!("Magic Context store read ({}).", have.join(", "))
        } else {
            format!("Magic Context store read; not in it: {} (counted as none).", missing.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_session_and_never_writes() {
        let dir = std::env::temp_dir().join(format!("mcdb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("context.db");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE session_meta (session_id TEXT PRIMARY KEY, harness TEXT NOT NULL DEFAULT 'opencode');
                 CREATE TABLE tags (id INTEGER PRIMARY KEY, session_id TEXT, harness TEXT NOT NULL DEFAULT 'opencode');
                 CREATE TABLE subagent_invocations (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, harness TEXT NOT NULL,
                   input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER);
                 INSERT INTO session_meta VALUES ('ses_1', 'opencode');
                 INSERT INTO tags(session_id) VALUES ('ses_1'), ('ses_1');
                 INSERT INTO tags(session_id, harness) VALUES ('ses_1', 'pi');
                 INSERT INTO subagent_invocations(session_id, harness, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
                   VALUES ('ses_1', 'opencode', 1000, 50, 0, 200), ('ses_1', 'opencode', 10, 5, 0, 0);",
            )
            .unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let store = Store::open(&path).unwrap();
        let s = store.session("ses_1");
        assert!(s.seen);
        assert_eq!((s.tags, s.compartments, s.rewrites, s.runs), (2, 0, 0, 2));
        assert_eq!(s.run_tokens.input, 1010);
        assert_eq!(s.run_tokens.cache_write, 200);
        assert!(!store.session("ses_2").seen);
        assert!(store.found().contains("compartments"));
        drop(store);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
