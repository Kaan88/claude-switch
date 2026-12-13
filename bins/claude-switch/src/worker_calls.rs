//! The worker, label and effort of each worker job, for MCP tasks whose `run` call the transcript
//! at hand does not hold (a session that follows a handover, in a new tab or in place). Every
//! `run` call a pane reads is kept by session and job id in `worker-calls.json` (core's
//! `bridge::calls`), so it outlives the transcript it was read from and applies only to that
//! session and the sessions that follow it by handover (`marks.json`). A job with no kept call
//! takes what the bridge's own state file says of it (label, worker and folder, no effort). Shared
//! by every pane of the window.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use claude_switch_core::Roots;
use claude_switch_core::bridge::{self, WorkerCall, calls::Calls};
use claude_switch_core::marks::Marks;
use claude_switch_core::transcript::McpTask;

/// How long a same-stamp miss is remembered before rereading both JSON files again.
const MISS_RETRY_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MissReload {
    calls: Option<FileStamp>,
    marks: Option<FileStamp>,
    at_ms: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp { modified: meta.modified().ok(), len: meta.len() })
}

pub(crate) struct Store {
    roots: Roots,
    calls: Option<Calls>,
    calls_stamp: Option<FileStamp>,
    /// Calls read in this window that have not yet been saved to disk (kept across a busy lock).
    pending: Calls,
    marks: Option<Marks>,
    marks_stamp: Option<FileStamp>,
    /// What the bridge's file said of a job without a kept call, cached with its file stamp so
    /// appearance, edits and removal all invalidate it.
    bridge: HashMap<String, (Option<FileStamp>, Option<Arc<WorkerCall>>)>,
    /// The last time a missing-job lookup forced a reread of unchanged files at a given
    /// `(calls_stamp, marks_stamp)` pair. One value rather than per job, so any number of
    /// unresolved jobs stays throttled to at most one forced reread per [`MISS_RETRY_MS`].
    last_miss_reload: Option<MissReload>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static HAS_PENDING: AtomicBool = AtomicBool::new(false);

/// Keeps the calls under `roots` from now on. Never called in the demo, which then fills nothing.
pub(crate) fn init(roots: Roots) {
    if let Ok(mut store) = STORE.lock() {
        *store = Some(Store::new(roots));
        HAS_PENDING.store(false, Ordering::Release);
    }
}

fn has_pending() -> bool {
    HAS_PENDING.load(Ordering::Acquire)
}

fn is_job(job: &str) -> bool {
    bridge::job_id(&format!("{job}.json")).is_some()
}

/// Keeps the calls `tasks` carry (under `session`) when `record` is true (a transcript change or
/// rebuild), and gives the others the call kept for their job in `session` or its handover
/// ancestors. On idle polls (`record == false`), only refreshes displayed details and retries
/// pending writes so panes with over `KEPT` calls never evict and rewrite on every poll.
pub(crate) fn fill(tasks: &mut [McpTask], session: Option<&str>, record: bool) {
    if tasks.is_empty() && !has_pending() {
        return;
    }
    let Ok(mut guard) = STORE.lock() else { return };
    if let Some(store) = guard.as_mut() {
        store.fill(tasks, session, record, &bridge::folder(), claude_switch_core::usage::now_ms());
        HAS_PENDING.store(store.has_pending(), Ordering::Release);
    }
}

/// Copies any saved calls reachable through `removed` onto its direct handover children while
/// holding the `worker-calls.json` lock. Returns `true` when the copy is durable on disk (or
/// there is no handover child / nothing to copy), and `false` when the lock is busy or writing
/// fails.
pub(crate) fn carry_forward(roots: &Roots, removed: &str, marks: &Marks) -> bool {
    if !Calls::has_handover_children(removed, marks) {
        return true;
    }
    let now_ms = claude_switch_core::usage::now_ms();
    if let Ok(mut guard) = STORE.lock()
        && let Some(store) = guard.as_mut()
        && store.roots == *roots
    {
        let durable = store.carry_forward(removed, marks, now_ms);
        HAS_PENDING.store(store.has_pending(), Ordering::Release);
        return durable;
    }
    let path = Calls::path(roots);
    match Calls::carry_forward_file(&path, &Calls::default(), removed, marks, now_ms) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("claude-switch: worker-calls.json: {e}");
            false
        }
    }
}

impl Store {
    pub(crate) fn new(roots: Roots) -> Self {
        Self {
            roots,
            calls: None,
            calls_stamp: None,
            pending: Calls::default(),
            marks: None,
            marks_stamp: None,
            bridge: HashMap::new(),
            last_miss_reload: None,
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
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

    fn flush_pending(&mut self, calls_path: &Path) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        match Calls::save_additions(calls_path, &self.pending) {
            Ok(merged) => {
                self.calls = Some(merged);
                self.pending = Calls::default();
                self.calls_stamp = file_stamp(calls_path);
                true
            }
            Err(e) => {
                eprintln!("claude-switch: worker-calls.json: {e}");
                false
            }
        }
    }

    fn bridge_call(&mut self, bridge_dir: &Path, job: &str) -> Option<Arc<WorkerCall>> {
        let file = bridge_dir.join(format!("{job}.json"));
        let stamp = file_stamp(&file);
        if let Some((cached_stamp, cached)) = self.bridge.get(job)
            && *cached_stamp == stamp
        {
            return cached.clone();
        }
        let call = stamp.and_then(|_| bridge::calls::from_job_file(bridge_dir, job).map(Arc::new));
        self.bridge.insert(job.to_owned(), (stamp, call.clone()));
        call
    }

    fn carry_forward(&mut self, removed: &str, marks: &Marks, now_ms: u64) -> bool {
        let calls_path = Calls::path(&self.roots);
        match Calls::carry_forward_file(&calls_path, &self.pending, removed, marks, now_ms) {
            Ok(on_disk) => {
                self.calls = Some(on_disk);
                self.pending = Calls::default();
                self.calls_stamp = file_stamp(&calls_path);
                true
            }
            Err(e) => {
                eprintln!("claude-switch: worker-calls.json: {e}");
                false
            }
        }
    }

    pub(crate) fn fill(
        &mut self,
        tasks: &mut [McpTask],
        session: Option<&str>,
        record: bool,
        bridge_dir: &Path,
        now_ms: u64,
    ) {
        if tasks.is_empty() && self.pending.is_empty() {
            return;
        }
        let calls_path = Calls::path(&self.roots);
        let stamp = file_stamp(&calls_path);
        let mut reloaded_calls = false;
        let mut external_reload = false;
        if self.calls.is_none() || self.calls_stamp != stamp {
            self.reload_calls(&calls_path, stamp);
            reloaded_calls = true;
            external_reload = true;
        }
        if record && let Some(session) = session {
            let calls = self.calls.as_mut().expect("loaded above");
            for task in tasks.iter().filter(|t| is_job(&t.job)) {
                if let Some(call) = &task.worker_call
                    && calls.remember(session, &task.job, call, now_ms)
                {
                    self.pending.remember(session, &task.job, call, now_ms);
                }
            }
        }
        if self.flush_pending(&calls_path) {
            reloaded_calls = true;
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
                external_reload = true;
            }
            bridge::calls::lineage(session, self.marks.as_ref().expect("loaded above"))
        } else {
            Vec::new()
        };
        for task in tasks.iter_mut().filter(|t| t.worker_call.is_none() && is_job(&t.job)) {
            let mut found = self.calls.as_ref().expect("loaded above").get_for(&lineage, &task.job);
            if found.is_none() {
                let throttled = self.last_miss_reload.is_some_and(|m| {
                    m.calls == self.calls_stamp
                        && m.marks == self.marks_stamp
                        && now_ms.saturating_sub(m.at_ms) < MISS_RETRY_MS
                });
                if !throttled {
                    if !reloaded_calls {
                        let stamp = file_stamp(&calls_path);
                        self.reload_calls(&calls_path, stamp);
                        reloaded_calls = true;
                        external_reload = true;
                    }
                    if session.is_some() && !reloaded_marks {
                        let mstamp = file_stamp(&marks_path);
                        self.reload_marks(mstamp);
                        reloaded_marks = true;
                        external_reload = true;
                        lineage = bridge::calls::lineage(session, self.marks.as_ref().expect("loaded above"));
                    }
                    self.last_miss_reload =
                        Some(MissReload { calls: self.calls_stamp, marks: self.marks_stamp, at_ms: now_ms });
                    found = self.calls.as_ref().expect("loaded above").get_for(&lineage, &task.job);
                }
            }
            if let Some(call) = &found {
                // Persist inherited details under this descendant when recording or after a fresh
                // external reload, so recycling an intermediate session does not break a later
                // handover's lookup without rewriting on unchanged idle polls.
                if (record || external_reload)
                    && let Some(session) = session
                    && self.calls.as_ref().expect("loaded above").get(session, &task.job).is_none()
                    && self.calls.as_mut().expect("loaded above").remember(session, &task.job, call, now_ms)
                {
                    self.pending.remember(session, &task.job, call, now_ms);
                }
            }
            task.worker_call = found.or_else(|| self.bridge_call(bridge_dir, &task.job));
        }
        self.flush_pending(&calls_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    use claude_switch_core::bridge::calls::KEPT;
    use claude_switch_core::transcript::{ItemId, McpStatus};

    const S1: &str = "11111111-1111-4111-8111-111111111111";
    const S2: &str = "22222222-2222-4222-8222-222222222222";
    const S3: &str = "33333333-3333-4333-8333-333333333333";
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

        fn forget_mark(&self, id: &str) {
            let mut marks = Marks::load(&self.roots).unwrap();
            assert!(marks.forget(id));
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
        env.store().fill(&mut first, Some(S1), true, &env.bridge_dir, 5);
        // Another window, or this one after a restart, in the handover session with only a `result`
        // call on it: the transcript that held the `run` call may be gone.
        let mut later = [task("job_ab_1-review", None), task("job_ab_2", None), task("not a job", None)];
        std::fs::write(
            env.bridge_dir.join("job_ab_2.json"),
            r#"{"id":"job_ab_2","status":"running","label":"tests","worker":"flash"}"#,
        )
        .unwrap();
        env.store().fill(&mut later, Some(S2), true, &env.bridge_dir, 6);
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
        window_a.fill(&mut tasks_a, Some(S1), true, &env.bridge_dir, 10);
        assert!(!calls_path.exists(), "blocked save must not write while another window holds the lock");
        assert!(window_a.has_pending());

        // Window B finishes writing its entry and releases the lock.
        drop(lock);
        let mut window_b = env.store();
        let mut tasks_b = [task("job_ab_2-tests", Some(call_b.clone()))];
        window_b.fill(&mut tasks_b, Some(S2), true, &env.bridge_dir, 11);

        // Window A retries even on an empty idle poll and merges instead of losing Window B's entry.
        window_a.fill(&mut [], Some(S1), false, &env.bridge_dir, 12);
        assert!(!window_a.has_pending());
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
        open_window.fill(&mut initial, Some(S2), true, &env.bridge_dir, 5);
        assert_eq!(initial[0].worker_call.as_deref().and_then(|c| c.effort.as_deref()), None);

        // Window A saves the run call (with effort) to worker-calls.json.
        let mut writer = env.store();
        let mut run = [task("job_ab_1-review", Some(call.clone()))];
        writer.fill(&mut run, Some(S1), true, &env.bridge_dir, 6);

        // The already-open window reloads on an idle poll because the file changed and now shows effort.
        let mut refreshed = [task("job_ab_1-review", None)];
        open_window.fill(&mut refreshed, Some(S2), false, &env.bridge_dir, 7);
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
        open_window.fill(&mut missing_job, Some(S2), false, &env.bridge_dir, 8);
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
        env.store().fill(&mut run, Some(S1), true, &env.bridge_dir, 5);

        let mut handover = [task("job_ab_1-review", None)];
        env.store().fill(&mut handover, Some(S2), true, &env.bridge_dir, 6);
        assert_eq!(handover[0].worker_call.as_deref(), Some(&call), "the job's own handover gets its details");

        let mut unrelated = [task("job_ab_1-review", None)];
        env.store().fill(&mut unrelated, Some(S9), true, &env.bridge_dir, 7);
        assert_eq!(
            unrelated[0].worker_call, None,
            "an unrelated session does not inherit another session's saved call"
        );
    }

    #[test]
    fn inherited_calls_survive_recycling_an_intermediate_handover() {
        // Path 1: S1 -> S2 -> S3 where S2 displays the job before S2 is recycled.
        let env = TestEnv::new("chain-shown");
        env.link_handover(S2, S1);
        env.link_handover(S3, S2);
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let mut run = [task("job_ab_1-review", Some(call.clone()))];
        env.store().fill(&mut run, Some(S1), true, &env.bridge_dir, 5);

        let mut middle = [task("job_ab_1-review", None)];
        env.store().fill(&mut middle, Some(S2), true, &env.bridge_dir, 6);
        assert_eq!(middle[0].worker_call.as_deref(), Some(&call));

        // Recycling S2 removes S2's parentSessionId mark, leaving only S3 -> S2.
        env.forget_mark(S2);
        let mut grand = [task("job_ab_1-review", None)];
        env.store().fill(&mut grand, Some(S3), true, &env.bridge_dir, 7);
        assert_eq!(grand[0].worker_call.as_deref(), Some(&call), "S3 still gets S1's call via S2's persisted copy");

        // Path 2: S1 -> S2 -> S3 where S2 never viewed the job, and carry_forward runs before S2 is forgotten.
        let env2 = TestEnv::new("chain-carried");
        env2.link_handover(S2, S1);
        env2.link_handover(S3, S2);
        let mut run2 = [task("job_ab_1-review", Some(call.clone()))];
        env2.store().fill(&mut run2, Some(S1), true, &env2.bridge_dir, 5);

        let marks = Marks::load(&env2.roots).unwrap();
        assert!(carry_forward(&env2.roots, S2, &marks));
        env2.forget_mark(S2);

        let mut grand2 = [task("job_ab_1-review", None)];
        env2.store().fill(&mut grand2, Some(S3), true, &env2.bridge_dir, 7);
        assert_eq!(grand2[0].worker_call.as_deref(), Some(&call), "S3 gets the carried-forward call");
    }

    #[test]
    fn the_bridge_fallback_tracks_file_appearance_updates_and_removal() {
        let env = TestEnv::new("bridge-invalidation");
        let mut store = env.store();
        let file = env.bridge_dir.join("job_ab_5.json");

        // Initial miss: file does not exist yet.
        let mut first = [task("job_ab_5", None)];
        store.fill(&mut first, Some(S1), true, &env.bridge_dir, 100);
        assert_eq!(first[0].worker_call, None);

        // File appears later: must not stay invisible behind the cached miss.
        std::fs::write(&file, r#"{"id":"job_ab_5","status":"running","label":"first","worker":"flash"}"#).unwrap();
        let mut appeared = [task("job_ab_5", None)];
        store.fill(&mut appeared, Some(S1), false, &env.bridge_dir, 200);
        let c1 = appeared[0].worker_call.as_deref().expect("bridge file appeared");
        assert_eq!((c1.label.as_deref(), c1.worker.as_deref()), (Some("first"), Some("flash")));

        // File is replaced for a reused job id: must show the new label and worker.
        std::fs::write(&file, r#"{"id":"job_ab_5","status":"running","label":"reused job","worker":"deep"}"#).unwrap();
        let mut updated = [task("job_ab_5", None)];
        store.fill(&mut updated, Some(S1), false, &env.bridge_dir, 300);
        let c2 = updated[0].worker_call.as_deref().expect("bridge file updated");
        assert_eq!((c2.label.as_deref(), c2.worker.as_deref()), (Some("reused job"), Some("deep")));

        // File is removed: stale label/worker must disappear.
        std::fs::remove_file(&file).unwrap();
        let mut removed = [task("job_ab_5", None)];
        store.fill(&mut removed, Some(S1), false, &env.bridge_dir, 400);
        assert_eq!(removed[0].worker_call, None);
    }

    #[test]
    fn a_permanently_missing_job_does_not_reread_json_on_every_fill() {
        let env = TestEnv::new("miss-throttle");
        env.link_handover(S2, S1);
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let mut seed = [task("job_ab_1-review", Some(call.clone()))];
        env.store().fill(&mut seed, Some(S1), true, &env.bridge_dir, 100);

        let mut store = env.store();
        let mut miss = [task("job_ab_9-review", None)];
        store.fill(&mut miss, Some(S2), true, &env.bridge_dir, 1_000);
        assert_eq!(miss[0].worker_call, None);

        // Replace worker-calls.json with identical byte length and mtime so only a forced
        // miss-reload can discover `job_ab_9-review`.
        let calls_path = Calls::path(&env.roots);
        let original = std::fs::read_to_string(&calls_path).unwrap();
        let original_mtime = std::fs::metadata(&calls_path).unwrap().modified().unwrap();
        let replaced = original.replace("job_ab_1-review", "job_ab_9-review");
        assert_eq!(replaced.len(), original.len());
        std::fs::write(&calls_path, replaced).unwrap();
        std::fs::OpenOptions::new().write(true).open(&calls_path).unwrap().set_modified(original_mtime).unwrap();

        // Within MISS_RETRY_MS, the remembered same-stamp miss skips rereading the JSON files.
        let mut soon = [task("job_ab_9-review", None)];
        store.fill(&mut soon, Some(S2), false, &env.bridge_dir, 1_000 + MISS_RETRY_MS - 1);
        assert_eq!(soon[0].worker_call, None, "must not reread unchanged files on every fill");

        // Once MISS_RETRY_MS elapses, the same-stamp miss retries and picks up the entry.
        let mut later = [task("job_ab_9-review", None)];
        store.fill(&mut later, Some(S2), false, &env.bridge_dir, 1_000 + MISS_RETRY_MS);
        assert_eq!(later[0].worker_call.as_deref(), Some(&call));
    }

    #[test]
    fn miss_throttle_survives_more_than_256_unresolved_jobs() {
        let env = TestEnv::new("miss-throttle-many");
        env.link_handover(S2, S1);
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        let mut seed = [task("job_ab_001-review", Some(call.clone()))];
        env.store().fill(&mut seed, Some(S1), true, &env.bridge_dir, 100);

        let mut store = env.store();
        let mut unresolved: Vec<McpTask> = (2..=300).map(|n| task(&format!("job_ab_{n:03}-review"), None)).collect();
        store.fill(&mut unresolved, Some(S2), true, &env.bridge_dir, 1_000);
        assert!(unresolved.iter().all(|t| t.worker_call.is_none()));

        // Same-stamp replacement turning `job_ab_001-review` into `job_ab_300-review` (same length & mtime).
        let calls_path = Calls::path(&env.roots);
        let original = std::fs::read_to_string(&calls_path).unwrap();
        let original_mtime = std::fs::metadata(&calls_path).unwrap().modified().unwrap();
        let replaced = original.replace("job_ab_001-review", "job_ab_300-review");
        assert_eq!(replaced.len(), original.len());
        std::fs::write(&calls_path, replaced).unwrap();
        std::fs::OpenOptions::new().write(true).open(&calls_path).unwrap().set_modified(original_mtime).unwrap();

        // Even with > 256 unresolved jobs, the stamp-pair throttle still prevents a reread before MISS_RETRY_MS.
        let mut soon = [task("job_ab_300-review", None)];
        store.fill(&mut soon, Some(S2), false, &env.bridge_dir, 1_000 + MISS_RETRY_MS - 1);
        assert_eq!(soon[0].worker_call, None, "throttle must survive > 256 unresolved jobs");

        // Once MISS_RETRY_MS elapses, the forced reread finds it.
        let mut later = [task("job_ab_300-review", None)];
        store.fill(&mut later, Some(S2), false, &env.bridge_dir, 1_000 + MISS_RETRY_MS);
        assert_eq!(later[0].worker_call.as_deref(), Some(&call));
    }

    #[test]
    fn idle_polls_with_over_kept_calls_do_not_evict_and_rewrite_cache() {
        let env = TestEnv::new("idle-no-evict");
        let calls_path = Calls::path(&env.roots);
        let mut store = env.store();
        let mut tasks: Vec<McpTask> = (0..KEPT + 5)
            .map(|n| {
                task(
                    &format!("job_ab_{n}"),
                    Some(WorkerCall {
                        label: Some(format!("job {n}")),
                        worker: Some("deep".into()),
                        effort: Some("high".into()),
                        directory: None,
                    }),
                )
            })
            .collect();

        // Initial transcript read records and trims to KEPT.
        store.fill(&mut tasks, Some(S1), true, &env.bridge_dir, 100);
        assert_eq!(Calls::load(&calls_path).len(), KEPT);
        let snapshot = std::fs::read(&calls_path).unwrap();

        // Subsequent idle polls (record == false) must not re-add evicted calls or rewrite the cache.
        store.fill(&mut tasks, Some(S1), false, &env.bridge_dir, 200);
        store.fill(&mut tasks, Some(S1), false, &env.bridge_dir, 300);
        assert!(!store.has_pending());
        assert_eq!(std::fs::read(&calls_path).unwrap(), snapshot, "idle polls must not rewrite worker-calls.json");
    }
}
