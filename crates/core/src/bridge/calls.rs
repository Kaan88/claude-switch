//! What each worker job's `run` call named (its worker, label, effort and folder), kept per
//! session and job id in Switch's own `worker-calls.json`. Only the `run` call's input says these,
//! and a session that follows a handover holds no `run` call: it knows the job from the session it
//! left, or only from a later `result` call. The left transcript may be gone by then (the original
//! of a handover goes to the Recycle Bin), so the call is written down the first time a transcript
//! shows it, and read back only for that session and the sessions that follow it by handover
//! (`marks.json`), never for an unrelated session that happens to mention the same job id.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{MAX_PATH, WorkerCall, plain};
use crate::Roots;
use crate::marks::Marks;
use crate::util::str_field;

/// The entries kept: the newest by when each call was first seen. A job runs a few hours at most,
/// so this is many days of work.
pub const KEPT: usize = 500;

/// How many handover hops are followed when matching a session to an earlier session's job.
const FOLLOWS: usize = 16;

/// The calls by `(session_id_lowercase, job_id)`, with when each was first seen (ms since 1970).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Calls {
    calls: BTreeMap<(String, String), (u64, Arc<WorkerCall>)>,
}

fn session_id(s: &str) -> Option<String> {
    crate::launch::validate_session_id(s).ok().map(|_| s.to_ascii_lowercase())
}

impl Calls {
    pub fn path(roots: &Roots) -> PathBuf {
        roots.config_file().with_file_name("worker-calls.json")
    }

    fn decode(path: &Path, bytes: &[u8]) -> Result<Self, crate::Refusal> {
        let v: Value = serde_json::from_slice(bytes).map_err(|e| crate::util::io_refusal("decode", path, &e))?;
        if v["version"].as_u64() != Some(2) {
            return Err(crate::Refusal::Io(format!("The structure of {} is not recognized.", path.display())));
        }
        let Some(sessions) = v["sessions"].as_object() else {
            return Err(crate::Refusal::Io(format!("The structure of {} is not recognized.", path.display())));
        };
        let mut calls = Self::default();
        for (session, jobs) in sessions {
            let Some(session) = session_id(session) else { continue };
            for (job, c) in jobs.as_object().into_iter().flatten() {
                if super::job_id(&format!("{job}.json")).is_none() {
                    continue;
                }
                let field = |key, max| str_field(c, key).map(|s| plain(s, max)).filter(|s| !s.is_empty());
                let call = WorkerCall {
                    label: field("label", 200),
                    worker: field("worker", 200),
                    effort: field("effort", 200),
                    directory: field("directory", MAX_PATH),
                };
                if call == WorkerCall::default() {
                    continue;
                }
                calls.calls.insert((session.clone(), job.clone()), (c["seenMs"].as_u64().unwrap_or(0), Arc::new(call)));
            }
        }
        calls.trim();
        Ok(calls)
    }

    /// Reads and decodes `path`, returning an empty store only when the file does not exist
    /// (`NotFound`). Read errors and malformed or unrecognized JSON fail so callers that reload
    /// keep their last good cache and callers that save never overwrite a damaged file.
    pub fn try_load(path: &Path) -> Result<Self, crate::Refusal> {
        crate::util::regular_target(path)?;
        let bytes = match crate::read_bounded(path, crate::APP_FILE_LIMIT) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(crate::util::io_refusal("read", path, &e)),
        };
        Self::decode(path, &bytes)
    }

    /// Best-effort read for display: a missing, unreadable or unrecognized file reads as empty.
    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_default()
    }

    /// Saves `self` to `path` under the cross-process lock (`lock_beside`), merging in any entries
    /// another window wrote before this save. Refuses on a read error so existing entries are
    /// never wiped.
    pub fn save(&mut self, path: &Path) -> Result<(), crate::Refusal> {
        let _lock = crate::util::lock_beside(path)?;
        self.merge(Self::try_load(path)?);
        self.write_locked(path)
    }

    /// Merges `additions` (what this window just read) onto what is on disk under the cross-process
    /// lock (`lock_beside`), writes the combined store, and returns it. Refused while another
    /// window holds the lock or if reading the existing file fails; nothing is written then.
    pub fn save_additions(path: &Path, additions: &Self) -> Result<Self, crate::Refusal> {
        let _lock = crate::util::lock_beside(path)?;
        let mut merged = additions.clone();
        merged.merge(Self::try_load(path)?);
        merged.write_locked(path)?;
        Ok(merged)
    }

    fn write_locked(&self, path: &Path) -> Result<(), crate::Refusal> {
        let mut sessions = serde_json::Map::new();
        for ((session, job), (seen, c)) in &self.calls {
            let mut entry = json!({ "seenMs": seen });
            for (key, value) in
                [("label", &c.label), ("worker", &c.worker), ("effort", &c.effort), ("directory", &c.directory)]
            {
                if let Some(value) = value {
                    entry[key] = json!(value);
                }
            }
            let jobs = sessions
                .entry(session.clone())
                .or_insert_with(|| Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("object");
            jobs.insert(job.clone(), entry);
        }
        crate::util::write_private(
            path,
            &crate::util::json_bytes(path, &json!({ "version": 2, "sessions": sessions }))?,
        )
    }

    pub fn get(&self, session: &str, job: &str) -> Option<Arc<WorkerCall>> {
        let session = session_id(session)?;
        self.calls.get(&(session, job.to_owned())).map(|(_, call)| call.clone())
    }

    /// The call kept for `job` in the first matching session of `sessions` (typically [`lineage`]:
    /// the pane's own session, then each handover parent in turn).
    pub fn get_for(&self, sessions: &[String], job: &str) -> Option<Arc<WorkerCall>> {
        sessions.iter().find_map(|session| self.get(session, job))
    }

    /// Keeps `call` for `(session, job)`, first seen at `now_ms`. True when that changed what is
    /// kept: a pair not kept before, or a call that now says something else (the newest reading
    /// wins). An empty call or an invalid session/job id is not kept.
    pub fn remember(&mut self, session: &str, job: &str, call: &Arc<WorkerCall>, now_ms: u64) -> bool {
        if **call == WorkerCall::default() || super::job_id(&format!("{job}.json")).is_none() {
            return false;
        }
        let Some(session) = session_id(session) else { return false };
        let key = (session, job.to_owned());
        match self.calls.get_mut(&key) {
            Some((_, kept)) if kept == call => false,
            Some((_, kept)) => {
                *kept = call.clone();
                true
            }
            None => {
                self.calls.insert(key.clone(), (now_ms, call.clone()));
                self.trim();
                self.calls.contains_key(&key)
            }
        }
    }

    /// Takes in what another window kept that this one has not.
    pub fn merge(&mut self, other: Self) {
        for (key, entry) in other.calls {
            self.calls.entry(key).or_insert(entry);
        }
        self.trim();
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    fn trim(&mut self) {
        if self.calls.len() <= KEPT {
            return;
        }
        let mut seen: Vec<(u64, (String, String))> =
            self.calls.iter().map(|(key, (at, _))| (*at, key.clone())).collect();
        seen.sort_unstable();
        for (_, key) in seen.into_iter().take(self.calls.len() - KEPT) {
            self.calls.remove(&key);
        }
    }
}

/// Parent links from `marks`, indexed case-insensitively with cyclic edges dropped using the
/// thread grouper's cycle detector (`grouping::thread_roots`).
fn acyclic_parents(marks: &Marks) -> BTreeMap<String, String> {
    let links = marks.parent_links();
    let nodes: Vec<&str> = links.keys().map(String::as_str).collect();
    let index: HashMap<&str, usize> = nodes.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let parents: Vec<Option<usize>> =
        nodes.iter().map(|&id| links.get(id).and_then(|p| index.get(p.as_str()).copied())).collect();
    let roots = crate::grouping::thread_roots(&parents);
    // In `thread_roots`, a node with a parent inside `nodes` gets `roots[i] == i` iff it lies on
    // a cycle; dropping those outgoing edges matches how the thread grouper isolates cycles.
    nodes
        .into_iter()
        .enumerate()
        .filter(|&(i, _)| !(parents[i].is_some() && roots[i] == i))
        .filter_map(|(_, id)| Some((id.to_owned(), links.get(id)?.clone())))
        .collect()
}

fn lineage_from(first_lower: &str, parents: &BTreeMap<String, String>) -> Vec<String> {
    let mut ids = vec![first_lower.to_owned()];
    let mut current = first_lower;
    while ids.len() <= FOLLOWS {
        let Some(parent) = parents.get(current) else { break };
        if ids.contains(parent) {
            break;
        }
        ids.push(parent.clone());
        current = parent;
    }
    ids
}

/// The session and the sessions it follows by handover (`parentSessionId` in `marks`), newest
/// first, lowercased. Empty when `session` is missing or not a session UUID; mixed-case mark keys
/// are matched case-insensitively, cyclic edges are dropped, and walks are bounded.
pub fn lineage(session: Option<&str>, marks: &Marks) -> Vec<String> {
    let Some(first_lower) = session.and_then(session_id) else { return Vec::new() };
    lineage_from(&first_lower, &acyclic_parents(marks))
}

/// What the bridge's own state file says of a job (the same as its `list`): its label, worker,
/// effort (when written by bridge 4.5.1+) and folder. `None` when the file is gone or says nothing
/// of these.
pub fn from_job_file(dir: &Path, job: &str) -> Option<WorkerCall> {
    let job = super::Job::read(dir, job).ok()?;
    let directory = job.directory.to_str().filter(|d| !d.is_empty()).map(str::to_owned);
    let effort = job.effort.map(|e| if job.effort_default { format!("{e} (default)") } else { e });
    let call = WorkerCall { label: job.label, worker: job.worker, effort, directory };
    (call != WorkerCall::default()).then_some(call)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};

    const S1: &str = "11111111-1111-4111-8111-111111111111";
    const S2: &str = "22222222-2222-4222-8222-222222222222";
    const S3: &str = "33333333-3333-4333-8333-333333333333";
    const S4: &str = "44444444-4444-4444-8444-444444444444";
    const S9: &str = "99999999-9999-4999-8999-999999999999";

    fn call(worker: &str, effort: Option<&str>) -> Arc<WorkerCall> {
        Arc::new(WorkerCall {
            label: Some("card fixes".into()),
            worker: Some(worker.into()),
            effort: effort.map(str::to_owned),
            directory: Some("C:\\work\\demo".into()),
        })
    }

    #[test]
    fn a_kept_call_comes_back_from_the_file() {
        let t = TempDir::new("worker-calls");
        let path = t.0.join("worker-calls.json");
        let mut calls = Calls::default();
        assert!(calls.remember(S1, "job_k3x_2-card-fixes", &call("flash", Some("high")), 10));
        assert!(!calls.remember(S1, "job_k3x_2-card-fixes", &call("flash", Some("high")), 20), "the same call again");
        assert!(
            calls.remember(&S1.to_uppercase(), "job_k3x_2-card-fixes", &call("deep", None), 30),
            "a newer reading wins"
        );
        assert!(!calls.remember("not-a-session", "job_k3x_2-card-fixes", &call("flash", None), 10));
        assert!(!calls.remember(S1, "not a job", &call("flash", None), 10));
        assert!(!calls.remember(S1, "job_k3x_3", &Arc::new(WorkerCall::default()), 10), "an empty call says nothing");
        calls.save(&path).unwrap();
        let back = Calls::load(&path);
        assert_eq!(back, calls);
        assert_eq!(back.get(S1, "job_k3x_2-card-fixes"), Some(call("deep", None)));
        assert_eq!(back.get(S9, "job_k3x_2-card-fixes"), None);
        assert_eq!(back.get(S1, "job_k3x_4"), None);
    }

    #[test]
    fn saved_details_apply_only_to_the_same_session_or_its_handover() {
        let mut calls = Calls::default();
        let first = call("deep", Some("high"));
        let other = call("flash", Some("low"));
        assert!(calls.remember(S1, "job_ab_1-review", &first, 10));

        let mut marks = Marks::default();
        assert!(marks.set_parent(S2, S1));
        assert!(marks.set_parent(S3, S2));

        assert_eq!(calls.get_for(&lineage(Some(S1), &marks), "job_ab_1-review"), Some(first.clone()));
        assert_eq!(calls.get_for(&lineage(Some(S2), &marks), "job_ab_1-review"), Some(first.clone()));
        assert_eq!(calls.get_for(&lineage(Some(S3), &marks), "job_ab_1-review"), Some(first.clone()));
        assert_eq!(
            calls.get_for(&lineage(Some(S9), &marks), "job_ab_1-review"),
            None,
            "unrelated session gets nothing"
        );
        assert_eq!(calls.get_for(&lineage(None, &marks), "job_ab_1-review"), None);

        // An unrelated session reusing the same job id keeps its own details without overwriting S1's.
        assert!(calls.remember(S9, "job_ab_1-review", &other, 20));
        assert_eq!(calls.get_for(&lineage(Some(S2), &marks), "job_ab_1-review"), Some(first));
        assert_eq!(calls.get_for(&lineage(Some(S9), &marks), "job_ab_1-review"), Some(other));
    }

    #[test]
    fn lineage_indexes_mixed_case_marks_and_drops_cycles() {
        let t = TempDir::new("worker-calls-marks-case-cycle");
        let roots = t.roots();
        let mixed_b = "AaAaAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA";
        let marks_path = roots.config_file().with_file_name("marks.json");
        put(
            &marks_path,
            &json!({
                "sessions": {
                    mixed_b: { "parentSessionId": S1.to_uppercase() },
                    S3: { "parentSessionId": mixed_b.to_ascii_lowercase() },
                }
            })
            .to_string(),
        );
        let marks = Marks::load(&roots).unwrap();
        assert_eq!(
            lineage(Some(S3), &marks),
            vec![S3.to_owned(), mixed_b.to_ascii_lowercase(), S1.to_owned()],
            "lowercased parent id finds mixed-case key in marks.json"
        );

        // A -> B -> A is a cycle: neither A nor B inherits the other's call, and D -> A stops at A.
        put(
            &marks_path,
            &json!({
                "sessions": {
                    S1: { "parentSessionId": S2 },
                    S2: { "parentSessionId": S1 },
                    S4: { "parentSessionId": S1 },
                }
            })
            .to_string(),
        );
        let cyclic = Marks::load(&roots).unwrap();
        let mut calls = Calls::default();
        let call_a = call("deep", Some("high"));
        let call_b = call("flash", Some("low"));
        calls.remember(S1, "job_a_1", &call_a, 10);
        calls.remember(S2, "job_b_1", &call_b, 10);
        assert_eq!(lineage(Some(S1), &cyclic), vec![S1.to_owned()]);
        assert_eq!(lineage(Some(S2), &cyclic), vec![S2.to_owned()]);
        assert_eq!(lineage(Some(S4), &cyclic), vec![S4.to_owned(), S1.to_owned()]);
        assert_eq!(calls.get_for(&lineage(Some(S1), &cyclic), "job_b_1"), None, "A must not inherit B in a cycle");
        assert_eq!(calls.get_for(&lineage(Some(S2), &cyclic), "job_a_1"), None, "B must not inherit A in a cycle");
        assert_eq!(calls.get_for(&lineage(Some(S4), &cyclic), "job_a_1"), Some(call_a));
        assert_eq!(calls.get_for(&lineage(Some(S4), &cyclic), "job_b_1"), None);
    }

    #[test]
    fn saving_refuses_while_another_window_holds_the_lock() {
        let t = TempDir::new("worker-calls-locked");
        let path = t.0.join("worker-calls.json");
        let mut calls = Calls::default();
        calls.remember(S1, "job_a_1", &call("deep", Some("high")), 10);

        let lock = crate::util::lock_beside(&path).unwrap();
        assert!(calls.save(&path).is_err(), "save must not bypass lock_beside");
        assert!(Calls::save_additions(&path, &calls).is_err(), "save_additions must not bypass lock_beside");
        assert!(!path.exists(), "nothing was written while locked");
        drop(lock);

        calls.save(&path).unwrap();
        assert_eq!(Calls::load(&path), calls);
    }

    #[test]
    fn read_error_fails_load_and_save_instead_of_treating_file_as_empty() {
        let t = TempDir::new("worker-calls-read-err");
        // Missing file -> NotFound -> empty store.
        let missing = t.0.join("missing.json");
        assert_eq!(Calls::try_load(&missing).unwrap(), Calls::default());

        // Non-regular target (directory) -> read error on all platforms, never treated as empty.
        let as_dir = t.0.join("as-dir.json");
        std::fs::create_dir_all(&as_dir).unwrap();
        assert!(Calls::try_load(&as_dir).is_err());
        let mut fresh = Calls::default();
        fresh.remember(S2, "job_b_1", &call("flash", None), 20);
        assert!(fresh.save(&as_dir).is_err());
        assert!(Calls::save_additions(&as_dir, &fresh).is_err());

        // Oversized file -> read_bounded fails with InvalidData (not NotFound), never wiped on save.
        let big = t.0.join("oversized.json");
        std::fs::write(&big, vec![b' '; crate::APP_FILE_LIMIT + 1]).unwrap();
        assert!(Calls::try_load(&big).is_err());
        assert!(fresh.save(&big).is_err());
        assert!(Calls::save_additions(&big, &fresh).is_err());
        assert_eq!(std::fs::metadata(&big).unwrap().len(), (crate::APP_FILE_LIMIT + 1) as u64);

        // Windows sharing violation on an existing valid file: save must fail and leave it intact.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let existing = t.0.join("worker-calls.json");
            let mut initial = Calls::default();
            initial.remember(S1, "job_a_1", &call("deep", Some("high")), 10);
            initial.save(&existing).unwrap();

            let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&existing).unwrap();
            assert!(Calls::try_load(&existing).is_err(), "sharing violation must fail try_load");
            assert!(fresh.save(&existing).is_err(), "save must not wipe existing entries on read error");
            assert!(Calls::save_additions(&existing, &fresh).is_err());
            drop(held);

            assert_eq!(Calls::load(&existing), initial, "existing entry stays intact after failed save");
        }
    }

    #[test]
    fn malformed_json_fails_try_load_and_save_while_display_load_returns_empty() {
        let t = TempDir::new("worker-calls-malformed");
        let path = t.0.join("worker-calls.json");
        let mut fresh = Calls::default();
        fresh.remember(S2, "job_b_1", &call("flash", None), 20);

        for damaged in ["{not valid json", r#"{"version":1,"jobs":{}}"#, r#"{"version":2,"sessions":[]}"#] {
            put(&path, damaged);
            assert!(Calls::try_load(&path).is_err(), "try_load must fail on {damaged}");
            assert!(Calls::load(&path).is_empty(), "display-only load keeps empty fallback for {damaged}");
            assert!(fresh.save(&path).is_err(), "save must not overwrite damaged file {damaged}");
            assert!(Calls::save_additions(&path, &fresh).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged, "damaged file left untouched");
        }
    }

    #[test]
    fn a_bad_file_is_an_empty_store_and_bad_entries_are_dropped() {
        let t = TempDir::new("worker-calls-bad");
        let path = t.0.join("worker-calls.json");
        assert!(Calls::load(&path).is_empty(), "no file");
        put(&path, "not json");
        assert!(Calls::load(&path).is_empty());
        put(&path, r#"{"version":1,"jobs":{"job_a_1":{"worker":"x"}}}"#);
        assert!(Calls::load(&path).is_empty(), "older unscoped version is ignored");
        put(
            &path,
            &format!(
                r#"{{"version":2,"sessions":{{"not-a-uuid":{{"job_a_1":{{"worker":"x"}}}},"{S1}":{{"../x":{{"worker":"x"}},"job_a_1":{{"worker":"x\ny","seenMs":5}},"job_a_2":{{"seenMs":6}}}}}}}}"#
            ),
        );
        let calls = Calls::load(&path);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls.get(S1, "job_a_1").unwrap().worker.as_deref(), Some("x y"), "one line, as drawn");
    }

    #[test]
    fn the_oldest_go_first_and_a_merge_keeps_both_windows_calls() {
        let mut calls = Calls::default();
        for n in 0..KEPT + 5 {
            calls.remember(S1, &format!("job_a_{n}"), &call("flash", None), n as u64);
        }
        assert_eq!(calls.len(), KEPT);
        assert!(calls.get(S1, "job_a_4").is_none() && calls.get(S1, "job_a_5").is_some());
        let mut other = Calls::default();
        other.remember(S2, "job_b_1", &call("deep", None), u64::MAX);
        calls.merge(other);
        assert!(calls.get(S2, "job_b_1").is_some());
        assert_eq!(calls.len(), KEPT);
    }

    #[test]
    fn the_bridges_file_gives_label_worker_and_folder() {
        let t = TempDir::new("worker-calls-bridge");
        put(
            &t.0.join("job_k3x_2.json"),
            r#"{"id":"job_k3x_2","status":"running","label":"card fixes","worker":"flash","directory":"C:\\work"}"#,
        );
        let got = from_job_file(&t.0, "job_k3x_2").unwrap();
        assert_eq!(got.label.as_deref(), Some("card fixes"));
        assert_eq!(got.worker.as_deref(), Some("flash"));
        assert_eq!(got.effort, None);
        assert_eq!(got.directory.as_deref(), Some("C:\\work"));
        put(
            &t.0.join("job_k3x_3.json"),
            r#"{"id":"job_k3x_3","status":"running","label":"effort test","worker":"agy-neon-edit","effort":"xhigh"}"#,
        );
        let with_effort = from_job_file(&t.0, "job_k3x_3").unwrap();
        assert_eq!(with_effort.effort.as_deref(), Some("xhigh"));
        put(
            &t.0.join("job_k3x_4.json"),
            r#"{"id":"job_k3x_4","status":"running","worker":"agy-neon-edit","effort":"high","effortDefault":true}"#,
        );
        assert_eq!(from_job_file(&t.0, "job_k3x_4").unwrap().effort.as_deref(), Some("high (default)"));
        put(
            &t.0.join("job_k3x_5.json"),
            r#"{"id":"job_k3x_5","status":"running","worker":"agy-neon-edit","effort":"high","effortDefault":false}"#,
        );
        assert_eq!(from_job_file(&t.0, "job_k3x_5").unwrap().effort.as_deref(), Some("high"));
        assert_eq!(from_job_file(&t.0, "job_k3x_9"), None);
    }
}
