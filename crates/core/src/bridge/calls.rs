//! What each worker job's `run` call named (its worker, label, effort and folder), kept per job id
//! in Switch's own `worker-calls.json`. Only the `run` call's input says these, and a session that
//! follows a handover holds no `run` call: it knows the job from the session it left, or only from
//! a later `result` call. The left transcript may be gone by then (the original of a handover goes
//! to the Recycle Bin), so the call is written down the first time a transcript shows it, and read
//! back by job id. A missing or unreadable file is an empty store: it is only a cache.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{MAX_PATH, WorkerCall, plain};
use crate::Roots;
use crate::util::str_field;

/// The jobs kept: the newest by when their call was first seen. A job runs a few hours at most, so
/// this is many days of work.
pub const KEPT: usize = 500;

/// The calls by job id, with when each was first seen (ms since 1970).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Calls {
    calls: BTreeMap<String, (u64, Arc<WorkerCall>)>,
}

impl Calls {
    pub fn path(roots: &Roots) -> PathBuf {
        roots.config_file().with_file_name("worker-calls.json")
    }

    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = crate::read_bounded(path, crate::APP_FILE_LIMIT) else { return Self::default() };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return Self::default() };
        if v["version"].as_u64() != Some(1) {
            return Self::default();
        }
        let mut calls = Self::default();
        for (job, c) in v["jobs"].as_object().into_iter().flatten() {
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
            calls.calls.insert(job.clone(), (c["seenMs"].as_u64().unwrap_or(0), Arc::new(call)));
        }
        calls.trim();
        calls
    }

    pub fn save(&self, path: &Path) -> Result<(), crate::Refusal> {
        let jobs: serde_json::Map<_, _> = self
            .calls
            .iter()
            .map(|(job, (seen, c))| {
                let mut entry = json!({ "seenMs": seen });
                for (key, value) in
                    [("label", &c.label), ("worker", &c.worker), ("effort", &c.effort), ("directory", &c.directory)]
                {
                    if let Some(value) = value {
                        entry[key] = json!(value);
                    }
                }
                (job.clone(), entry)
            })
            .collect();
        crate::util::write_private(path, &crate::util::json_bytes(path, &json!({ "version": 1, "jobs": jobs }))?)
    }

    pub fn get(&self, job: &str) -> Option<Arc<WorkerCall>> {
        self.calls.get(job).map(|(_, call)| call.clone())
    }

    /// Keeps `call` for `job`, first seen at `now_ms`. True when that changed what is kept: a job
    /// not kept before, or a call that now says something else (the newest reading wins). An
    /// empty call is not kept: it would say nothing.
    pub fn remember(&mut self, job: &str, call: &Arc<WorkerCall>, now_ms: u64) -> bool {
        if **call == WorkerCall::default() || super::job_id(&format!("{job}.json")).is_none() {
            return false;
        }
        match self.calls.get_mut(job) {
            Some((_, kept)) if kept == call => false,
            Some((_, kept)) => {
                *kept = call.clone();
                true
            }
            None => {
                self.calls.insert(job.to_owned(), (now_ms, call.clone()));
                self.trim();
                self.calls.contains_key(job)
            }
        }
    }

    /// Takes in what another window kept that this one has not.
    pub fn merge(&mut self, other: Self) {
        for (job, entry) in other.calls {
            self.calls.entry(job).or_insert(entry);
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
        let mut seen: Vec<(u64, String)> = self.calls.iter().map(|(job, (at, _))| (*at, job.clone())).collect();
        seen.sort_unstable();
        for (_, job) in seen.into_iter().take(self.calls.len() - KEPT) {
            self.calls.remove(&job);
        }
    }
}

/// What the bridge's own state file says of a job (the same as its `list`): its label, worker and
/// folder. The file names no effort. `None` when the file is gone or says nothing of these.
pub fn from_job_file(dir: &Path, job: &str) -> Option<WorkerCall> {
    let job = super::Job::read(dir, job).ok()?;
    let directory = job.directory.to_str().filter(|d| !d.is_empty()).map(str::to_owned);
    let call = WorkerCall { label: job.label, worker: job.worker, effort: None, directory };
    (call != WorkerCall::default()).then_some(call)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};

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
        assert!(calls.remember("job_k3x_2-card-fixes", &call("flash", Some("high")), 10));
        assert!(!calls.remember("job_k3x_2-card-fixes", &call("flash", Some("high")), 20), "the same call again");
        assert!(calls.remember("job_k3x_2-card-fixes", &call("deep", None), 30), "a newer reading wins");
        assert!(!calls.remember("not a job", &call("flash", None), 10));
        assert!(!calls.remember("job_k3x_3", &Arc::new(WorkerCall::default()), 10), "an empty call says nothing");
        calls.save(&path).unwrap();
        let back = Calls::load(&path);
        assert_eq!(back, calls);
        assert_eq!(back.get("job_k3x_2-card-fixes"), Some(call("deep", None)));
        assert_eq!(back.get("job_k3x_4"), None);
    }

    #[test]
    fn a_bad_file_is_an_empty_store_and_bad_entries_are_dropped() {
        let t = TempDir::new("worker-calls-bad");
        let path = t.0.join("worker-calls.json");
        assert!(Calls::load(&path).is_empty(), "no file");
        put(&path, "not json");
        assert!(Calls::load(&path).is_empty());
        put(&path, r#"{"version":2,"jobs":{"job_a_1":{"worker":"x"}}}"#);
        assert!(Calls::load(&path).is_empty(), "another version");
        put(&path, r#"{"version":1,"jobs":{"../x":{"worker":"x"},"job_a_1":{"worker":"x\ny","seenMs":5}}}"#);
        let calls = Calls::load(&path);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls.get("job_a_1").unwrap().worker.as_deref(), Some("x y"), "one line, as drawn");
    }

    #[test]
    fn the_oldest_go_first_and_a_merge_keeps_both_windows_calls() {
        let mut calls = Calls::default();
        for n in 0..KEPT + 5 {
            calls.remember(&format!("job_a_{n}"), &call("flash", None), n as u64);
        }
        assert_eq!(calls.len(), KEPT);
        assert!(calls.get("job_a_4").is_none() && calls.get("job_a_5").is_some());
        let mut other = Calls::default();
        other.remember("job_b_1", &call("deep", None), u64::MAX);
        calls.merge(other);
        assert!(calls.get("job_b_1").is_some());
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
        assert_eq!(from_job_file(&t.0, "job_k3x_9"), None);
    }
}
