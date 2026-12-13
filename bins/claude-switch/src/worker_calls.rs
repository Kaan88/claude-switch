//! The worker, label and effort of each worker job, for MCP tasks whose `run` call the transcript
//! at hand does not hold (a session that follows a handover, in a new tab or in place). Every
//! `run` call a pane reads is kept by session and job id in `worker-calls.json` (core's
//! `bridge::calls`), so it outlives the transcript it was read from and applies only to that
//! session and the sessions that follow it by handover (`marks.json`). A job with no kept call
//! takes what the bridge's own state file says of it (label, worker and folder, no effort). Shared
//! by every pane of the window.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use claude_switch_core::Roots;
use claude_switch_core::bridge::{self, WorkerCall, calls::Calls};
use claude_switch_core::marks::Marks;
use claude_switch_core::transcript::McpTask;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp { modified: meta.modified().ok(), len: meta.len() })
}

struct Store {
    roots: Roots,
    calls: Option<Calls>,
    calls_stamp: Option<FileStamp>,
    /// Calls read in this window that have not yet been saved to disk (kept across a busy lock).
    pending: Calls,
    marks: Option<Marks>,
    marks_stamp: Option<FileStamp>,
    /// What the bridge's file said of a job without a kept call, read once per job.
    bridge: HashMap<String, Option<Arc<WorkerCall>>>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// Keeps the calls under `roots` from now on. Never called in the demo, which then fills nothing.
pub(crate) fn init(roots: Roots) {
    if let Ok(mut store) = STORE.lock() {
        *store = Some(Store::new(roots));
    }
}

fn is_job(job: &str) -> bool {
    bridge::job_id(&format!("{job}.json")).is_some()
}

/// Keeps the calls `tasks` carry (under `session`) and gives the others the call kept for their
/// job in `session` or its handover ancestors.
pub(crate) fn fill(tasks: &mut [McpTask], session: Option<&str>) {
    if tasks.is_empty() {
        return;
    }
    let Ok(mut guard) = STORE.lock() else { return };
    if let Some(store) = guard.as_mut() {
        store.fill(tasks, session, &bridge::folder(), claude_switch_core::usage::now_ms());
    }
}

impl Store {
    fn new(roots: Roots) -> Self {
        Self {
            roots,
            calls: None,
            calls_stamp: None,
            pending: Calls::default(),
            marks: None,
            marks_stamp: None,
            bridge: HashMap::new(),
        }
    }

    fn reload_calls(&mut self, path: &Path, stamp: Option<FileStamp>) {
        let mut disk = Calls::load(path);
        if !self.pending.is_empty() {
            let mut combined = self.pending.clone();
            combined.merge(disk);
            disk = combined;
        }
        self.calls = Some(disk);
        self.calls_stamp = stamp;
    }

    fn reload_marks(&mut self, stamp: Option<FileStamp>) {
        self.marks = Some(Marks::load(&self.roots).unwrap_or_default());
        self.marks_stamp = stamp;
    }

    fn fill(&mut self, tasks: &mut [McpTask], session: Option<&str>, bridge_dir: &Path, now_ms: u64) {
        let calls_path = Calls::path(&self.roots);
        let stamp = file_stamp(&calls_path);
        let mut reloaded_calls = false;
        if self.calls.is_none() || self.calls_stamp != stamp {
            self.reload_calls(&calls_path, stamp);
            reloaded_calls = true;
        }
        if let Some(session) = session {
            let calls = self.calls.as_mut().expect("loaded above");
            for task in tasks.iter().filter(|t| is_job(&t.job)) {
                if let Some(call) = &task.worker_call
                    && calls.remember(session, &task.job, call, now_ms)
                {
                    self.pending.remember(session, &task.job, call, now_ms);
                }
            }
        }
        if !self.pending.is_empty() {
            match Calls::save_additions(&calls_path, &self.pending) {
                Ok(merged) => {
                    self.calls = Some(merged);
                    self.pending = Calls::default();
                    self.calls_stamp = file_stamp(&calls_path);
                    reloaded_calls = true;
                }
                Err(e) => eprintln!("claude-switch: worker-calls.json: {e}"),
            }
        }
        if !tasks.iter().any(|t| t.worker_call.is_none() && is_job(&t.job)) {
            return;
        }
        let marks_path = self.roots.config_file().with_file_name("marks.json");
        let mut reloaded_marks = false;
        let mut lineage = if session.is_some() {
            let mstamp = file_stamp(&marks_path);
            if self.marks.is_none() || self.marks_stamp != mstamp {
                self.reload_marks(mstamp);
                reloaded_marks = true;
            }
            bridge::calls::lineage(session, self.marks.as_ref().expect("loaded above"))
        } else {
            Vec::new()
        };
        for task in tasks.iter_mut().filter(|t| t.worker_call.is_none() && is_job(&t.job)) {
            let mut found = self.calls.as_ref().expect("loaded above").get_for(&lineage, &task.job);
            if found.is_none() && (!reloaded_calls || (session.is_some() && !reloaded_marks)) {
                if !reloaded_calls {
                    let stamp = file_stamp(&calls_path);
                    self.reload_calls(&calls_path, stamp);
                    reloaded_calls = true;
                }
                if session.is_some() && !reloaded_marks {
                    let mstamp = file_stamp(&marks_path);
                    self.reload_marks(mstamp);
                    reloaded_marks = true;
                    lineage = bridge::calls::lineage(session, self.marks.as_ref().expect("loaded above"));
                }
                found = self.calls.as_ref().expect("loaded above").get_for(&lineage, &task.job);
            }
            task.worker_call = found.or_else(|| {
                self.bridge
                    .entry(task.job.clone())
                    .or_insert_with(|| bridge::calls::from_job_file(bridge_dir, &task.job).map(Arc::new))
                    .clone()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use claude_switch_core::transcript::{ItemId, McpStatus};

    const S1: &str = "11111111-1111-4111-8111-111111111111";
    const S2: &str = "22222222-2222-4222-8222-222222222222";
    const S9: &str = "99999999-9999-4999-8999-999999999999";

    struct TestEnv {
        dir: PathBuf,
        roots: Roots,
        bridge_dir: PathBuf,
    }

    impl TestEnv {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "cs-worker-calls-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let roots = Roots { home: dir.join("home"), appdata: dir.join("appdata") };
            let bridge_dir = dir.join("bridge");
            std::fs::create_dir_all(&bridge_dir).unwrap();
            Self { dir, roots, bridge_dir }
        }

        fn store(&self) -> Store {
            Store::new(self.roots.clone())
        }

        fn link_handover(&self, child: &str, parent: &str) {
            let mut marks = Marks::load(&self.roots).unwrap();
            assert!(marks.set_parent(child, parent));
            marks.save(&self.roots).unwrap();
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn task(job: &str, call: Option<WorkerCall>) -> McpTask {
        McpTask {
            tool: ItemId { offset: 0, block: 0 },
            id: job.into(),
            job: job.into(),
            name: "workers/run".into(),
            worker_call: call.map(Arc::new),
            status: McpStatus::Running,
            start_ms: None,
            end_ms: None,
            summary: None,
            result: None,
            expires_ms: None,
        }
    }

    #[test]
    fn a_job_whose_run_call_is_elsewhere_gets_the_call_kept_or_the_bridges_file() {
        let env = TestEnv::new("basic");
        env.link_handover(S2, S1);
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        // The pane of the session that ran it keeps its call.
        let mut first = [task("job_ab_1-review", Some(call.clone()))];
        env.store().fill(&mut first, Some(S1), &env.bridge_dir, 5);
        // Another window, or this one after a restart, in the handover session with only a `result`
        // call on it: the transcript that held the `run` call may be gone.
        let mut later = [task("job_ab_1-review", None), task("job_ab_2", None), task("not a job", None)];
        std::fs::write(
            env.bridge_dir.join("job_ab_2.json"),
            r#"{"id":"job_ab_2","status":"running","label":"tests","worker":"flash"}"#,
        )
        .unwrap();
        env.store().fill(&mut later, Some(S2), &env.bridge_dir, 6);
        assert_eq!(later[0].worker_call.as_deref(), Some(&call));
        let from_bridge = later[1].worker_call.as_deref().unwrap();
        assert_eq!((from_bridge.worker.as_deref(), from_bridge.effort.as_deref()), (Some("flash"), None));
        assert_eq!(later[2].worker_call, None);
    }

    #[test]
    fn a_save_blocked_by_another_windows_lock_keeps_both_entries_once_free() {
        let env = TestEnv::new("lock");
        let calls_path = Calls::path(&env.roots);
        let call_a = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let call_b = WorkerCall {
            label: Some("tests".into()),
            worker: Some("flash".into()),
            effort: Some("low".into()),
            directory: None,
        };

        // Window B holds the file lock while writing its own entry.
        let lock = claude_switch_core::lock_app_file(&calls_path).unwrap();
        let mut window_a = env.store();
        let mut tasks_a = [task("job_ab_1-review", Some(call_a.clone()))];
        window_a.fill(&mut tasks_a, Some(S1), &env.bridge_dir, 10);
        assert!(!calls_path.exists(), "blocked save must not write while another window holds the lock");

        // Window B finishes writing its entry and releases the lock.
        drop(lock);
        let mut window_b = env.store();
        let mut tasks_b = [task("job_ab_2-tests", Some(call_b.clone()))];
        window_b.fill(&mut tasks_b, Some(S2), &env.bridge_dir, 11);

        // Window A retries on its next fill and merges instead of losing Window B's entry.
        window_a.fill(&mut tasks_a, Some(S1), &env.bridge_dir, 12);
        let disk = Calls::load(&calls_path);
        assert_eq!(disk.get(S1, "job_ab_1-review").as_deref(), Some(&call_a));
        assert_eq!(disk.get(S2, "job_ab_2-tests").as_deref(), Some(&call_b));
    }

    #[test]
    fn an_already_open_window_reloads_when_the_file_changes_or_a_job_is_missing() {
        let env = TestEnv::new("reload");
        env.link_handover(S2, S1);
        std::fs::write(
            env.bridge_dir.join("job_ab_1-review.json"),
            r#"{"id":"job_ab_1-review","status":"running","label":"review","worker":"deep"}"#,
        )
        .unwrap();
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };

        // Window B is already open and sees the job before Window A writes worker-calls.json:
        // it falls back to the bridge file, which has no effort.
        let mut open_window = env.store();
        let mut initial = [task("job_ab_1-review", None)];
        open_window.fill(&mut initial, Some(S2), &env.bridge_dir, 5);
        assert_eq!(initial[0].worker_call.as_deref().and_then(|c| c.effort.as_deref()), None);

        // Window A saves the run call (with effort) to worker-calls.json.
        let mut writer = env.store();
        let mut run = [task("job_ab_1-review", Some(call.clone()))];
        writer.fill(&mut run, Some(S1), &env.bridge_dir, 6);

        // The already-open window reloads because the file changed and now shows the saved effort.
        let mut refreshed = [task("job_ab_1-review", None)];
        open_window.fill(&mut refreshed, Some(S2), &env.bridge_dir, 7);
        assert_eq!(refreshed[0].worker_call.as_deref(), Some(&call));

        // Even if the file's mtime and byte length match what the window last saw, a missing job
        // triggers a reload so the new entry is found.
        let calls_path = Calls::path(&env.roots);
        let original = std::fs::read_to_string(&calls_path).unwrap();
        let original_mtime = std::fs::metadata(&calls_path).unwrap().modified().unwrap();
        let replaced = original.replace("job_ab_1-review", "job_ab_9-review");
        assert_eq!(replaced.len(), original.len());
        std::fs::write(&calls_path, replaced).unwrap();
        std::fs::OpenOptions::new().write(true).open(&calls_path).unwrap().set_modified(original_mtime).unwrap();

        let mut missing_job = [task("job_ab_9-review", None)];
        open_window.fill(&mut missing_job, Some(S2), &env.bridge_dir, 8);
        assert_eq!(missing_job[0].worker_call.as_deref(), Some(&call));
    }

    #[test]
    fn an_unrelated_session_does_not_get_stale_worker_details_for_an_old_job_id() {
        let env = TestEnv::new("unrelated");
        env.link_handover(S2, S1);
        let call = WorkerCall {
            label: Some("old review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let mut run = [task("job_ab_1-review", Some(call.clone()))];
        env.store().fill(&mut run, Some(S1), &env.bridge_dir, 5);

        let mut handover = [task("job_ab_1-review", None)];
        env.store().fill(&mut handover, Some(S2), &env.bridge_dir, 6);
        assert_eq!(handover[0].worker_call.as_deref(), Some(&call), "the job's own handover gets its details");

        let mut unrelated = [task("job_ab_1-review", None)];
        env.store().fill(&mut unrelated, Some(S9), &env.bridge_dir, 7);
        assert_eq!(
            unrelated[0].worker_call, None,
            "an unrelated session does not inherit another session's saved call"
        );
    }
}
