//! The worker, label and effort of each worker job, for MCP tasks whose `run` call the transcript
//! at hand does not hold (a session that follows a handover, in a new tab or in place). Every
//! `run` call a pane reads is kept by job id in `worker-calls.json` (core's `bridge::calls`), so
//! it outlives the transcript it was read from; a job with no kept call takes what the bridge's own
//! state file says of it (label, worker and folder, no effort). Shared by every pane of the window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use claude_switch_core::bridge::{self, WorkerCall, calls::Calls};
use claude_switch_core::transcript::McpTask;

struct Store {
    path: PathBuf,
    calls: Option<Calls>,
    /// What the bridge's file said of a job without a kept call, read once per job.
    bridge: HashMap<String, Option<Arc<WorkerCall>>>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// Keeps the calls in `path` from now on. Never called in the demo, which then fills nothing.
pub(crate) fn init(path: PathBuf) {
    if let Ok(mut store) = STORE.lock() {
        *store = Some(Store { path, calls: None, bridge: HashMap::new() });
    }
}

fn is_job(job: &str) -> bool {
    bridge::job_id(&format!("{job}.json")).is_some()
}

/// Keeps the calls `tasks` carry and gives the others the call kept for their job.
pub(crate) fn fill(tasks: &mut [McpTask]) {
    if tasks.is_empty() {
        return;
    }
    let Ok(mut guard) = STORE.lock() else { return };
    if let Some(store) = guard.as_mut() {
        store.fill(tasks, &bridge::folder(), claude_switch_core::usage::now_ms());
    }
}

impl Store {
    fn fill(&mut self, tasks: &mut [McpTask], bridge_dir: &Path, now_ms: u64) {
        let path = self.path.clone();
        let calls = self.calls.get_or_insert_with(|| Calls::load(&path));
        let mut changed = false;
        for task in tasks.iter().filter(|t| is_job(&t.job)) {
            if let Some(call) = &task.worker_call {
                changed |= calls.remember(&task.job, call, now_ms);
            }
        }
        if changed {
            // Another window may have kept calls since this one read the file.
            calls.merge(Calls::load(&path));
            if let Err(e) = calls.save(&path) {
                eprintln!("claude-switch: worker-calls.json: {e}");
            }
        }
        for task in tasks.iter_mut().filter(|t| t.worker_call.is_none() && is_job(&t.job)) {
            task.worker_call = calls.get(&task.job).or_else(|| {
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
    use claude_switch_core::transcript::{ItemId, McpStatus};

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

    fn store(dir: &Path) -> Store {
        Store { path: dir.join("worker-calls.json"), calls: None, bridge: HashMap::new() }
    }

    #[test]
    fn a_job_whose_run_call_is_elsewhere_gets_the_call_kept_or_the_bridges_file() {
        let dir = std::env::temp_dir().join(format!("cs-worker-calls-{}", std::process::id()));
        let bridge_dir = dir.join("bridge");
        std::fs::create_dir_all(&bridge_dir).unwrap();
        let call = WorkerCall {
            label: Some("review".into()),
            worker: Some("deep".into()),
            effort: Some("high".into()),
            directory: None,
        };
        // The pane of the session that ran it keeps its call.
        let mut first = [task("job_ab_1-review", Some(call.clone()))];
        store(&dir).fill(&mut first, &bridge_dir, 5);
        // Another window, or this one after a restart, with only a `result` call on it: the
        // transcript that held the `run` call may be gone.
        let mut later = [task("job_ab_1-review", None), task("job_ab_2", None), task("not a job", None)];
        std::fs::write(
            bridge_dir.join("job_ab_2.json"),
            r#"{"id":"job_ab_2","status":"running","label":"tests","worker":"flash"}"#,
        )
        .unwrap();
        store(&dir).fill(&mut later, &bridge_dir, 6);
        assert_eq!(later[0].worker_call.as_deref(), Some(&call));
        let from_bridge = later[1].worker_call.as_deref().unwrap();
        assert_eq!((from_bridge.worker.as_deref(), from_bridge.effort.as_deref()), (Some("flash"), None));
        assert_eq!(later[2].worker_call, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
