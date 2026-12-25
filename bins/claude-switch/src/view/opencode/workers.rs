//! The live state of the worker jobs an OpenCode chat started (`PanelSnapshot::workers`), read
//! from the bridge's state files in any of its folders (`bridge_folders`) off the window's thread:
//! once a second while one runs with its owner there, every 15 seconds while the only open ones
//! have no file yet (for three minutes, then no more), and not again once each has ended or lost
//! its owner. OpenCode's folders are searched first: an id in two folders is taken from there. The
//! rows show it in the Agents tab, the working line counts the running ones, and a row opens the
//! job in the chat.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::bridge::{self, Watch};
use mdshared_app::job::Job;

use crate::opencode_chat::panels::WorkerRun;
use crate::opencode_chat::types::{Activity, Step, StepKind};

/// How often a running job's file is read.
const POLL: Duration = Duration::from_secs(1);
/// How often a job whose file was not found is looked for again.
const MISSING: Duration = Duration::from_secs(15);
/// How many looks a job whose file is not found gets before it is no longer looked for.
const MISSING_LOOKS: u32 = 12;

type Dirs = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;
type Alive = Arc<dyn Fn(u32, u64) -> bool + Send + Sync>;

pub(super) struct WorkerWatch {
    watch: Arc<Mutex<Watch>>,
    snapshot: std::collections::HashMap<String, Arc<bridge::Job>>,
    ids: Vec<String>,
    reading: Option<Job<()>>,
    next: Option<Instant>,
    /// Looks in a row that found only missing files open.
    missing_looks: u32,
    pub(super) wake: Option<crate::opencode_chat_tab::Wake>,
    project: Vec<PathBuf>,
    dirs: Dirs,
    alive: Alive,
}

impl Default for WorkerWatch {
    fn default() -> Self {
        Self::with(Arc::new(crate::bridge_folders::opencode_first), Arc::new(bridge::process::owner_alive))
    }
}

impl WorkerWatch {
    /// Reads from the folders `dirs` gives, with `alive` judging a pending job's owner (tests).
    pub(super) fn with(dirs: Dirs, alive: Alive) -> Self {
        Self {
            watch: Arc::default(),
            snapshot: Default::default(),
            ids: Vec::new(),
            reading: None,
            next: None,
            missing_looks: 0,
            wake: None,
            project: Vec::new(),
            dirs,
            alive,
        }
    }

    pub(super) fn set_dirs(&mut self, approved: &[PathBuf]) {
        if self.project != approved {
            self.project = approved.to_vec();
            self.watch = Arc::default();
            self.snapshot.clear();
            self.missing_looks = 0;
            self.next = (!self.ids.is_empty()).then(Instant::now);
        }
    }

    /// The jobs to follow, from a new status: a read is due at once when they changed.
    pub(super) fn want(&mut self, runs: &[WorkerRun], now: Instant) {
        let ids: Vec<String> = runs.iter().map(|r| r.job.clone()).collect();
        if ids != self.ids {
            self.ids = ids;
            self.missing_looks = 0;
            self.next = (!self.ids.is_empty()).then_some(now);
        }
    }

    /// Starts a read when one is due and none runs.
    pub(super) fn tick(&mut self, now: Instant) {
        if self.reading.is_some() || self.next.is_none_or(|at| now < at) {
            return;
        }
        self.next = None;
        let (watch, ids, dirs, alive) = (self.watch.clone(), self.ids.clone(), self.dirs.clone(), self.alive.clone());
        let mut project = self.project.clone();
        let wake = self.wake.clone();
        let started = Job::start(
            move || {
                if let Some(wake) = &wake {
                    wake();
                }
            },
            move |_, _| {
                project.extend(dirs());
                let dirs = project;
                watch.lock().unwrap_or_else(|e| e.into_inner()).refresh(&ids, &dirs, |pid, at| alive(pid, at));
            },
        );
        self.reading = started.ok();
    }

    /// Takes a finished read; schedules the next while a job may still change. True when one did.
    pub(super) fn collect(&mut self, now: Instant) -> bool {
        let Some(job) = self.reading.as_ref().filter(|j| !j.running()) else { return false };
        job.take();
        self.reading = None;
        let watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        self.snapshot =
            self.ids.iter().filter_map(|id| watch.get(id).map(|job| (id.clone(), Arc::new(job.clone())))).collect();
        // A job asked for while this read ran (not looked for yet) is read at once.
        let unread = self.ids.iter().any(|id| !watch.knows(id));
        let running = self.ids.iter().any(|id| watch.get(id).is_some_and(bridge::Job::live));
        let missing = watch.open() && !running;
        self.missing_looks = if missing { self.missing_looks + 1 } else { 0 };
        self.next = if unread {
            Some(now)
        } else if running {
            Some(now + POLL)
        } else if missing && self.missing_looks < MISSING_LOOKS {
            Some(now + MISSING)
        } else {
            None
        };
        true
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next.filter(|_| self.reading.is_none())
    }

    /// Puts what was read into `runs`. True when anything shown changed.
    pub(super) fn fill(&self, runs: &mut [WorkerRun]) -> bool {
        // Keep the last complete state while the next read owns the lock.
        let mut changed = false;
        for run in runs {
            let state = self.snapshot.get(&run.job);
            if run.state.as_ref() != state {
                run.state = state.cloned();
                changed = true;
            }
        }
        changed
    }
}

/// The turn's activity with the running worker jobs as steps of their own: the working line names
/// the newest of all and counts the rest, as for shells.
pub(super) fn with_workers(activity: &Activity, runs: &[WorkerRun]) -> Activity {
    let mut out = activity.clone();
    let before = out.steps.len();
    out.steps.extend(runs.iter().filter(|r| r.live()).map(|r| Step {
        kind: StepKind::Worker,
        title: r.name().to_owned(),
        started: r.started_ms(),
    }));
    if out.steps.len() != before {
        out.steps.sort_by_key(|s| std::cmp::Reverse(s.started));
        out.writing = false;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_core::bridge::WorkerCall;

    fn run(job: &str, label: &str) -> WorkerRun {
        WorkerRun {
            job: job.into(),
            call: "call_1".into(),
            input: WorkerCall {
                label: Some(label.into()),
                worker: Some("codex-gpt-6.2-sol".into()),
                ..Default::default()
            },
            started: Some(1_000),
            state: None,
        }
    }

    fn state(id: &str, status: &str, owner: u32) -> String {
        serde_json::json!({"id": id, "owner": owner, "status": status, "started": 2_000, "running": 2_500,
            "worker": "codex-gpt-6.2-sol", "effort": "medium", "effortDefault": true, "directory": "C:\\w"})
        .to_string()
    }

    fn settle(w: &mut WorkerWatch, now: Instant) -> bool {
        w.tick(now);
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.reading.as_ref().is_some_and(Job::running) {
            assert!(Instant::now() < deadline, "the read finished");
            std::thread::sleep(Duration::from_millis(5));
        }
        w.collect(now)
    }

    #[test]
    fn a_project_only_bridge_follows_the_approved_directory() {
        let scratch = crate::testing::Scratch::created("native-job-folder");
        let dir = scratch.join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "job_gew_1-synthetic-state-fixture-roundtri";
        std::fs::write(dir.join(format!("{id}.json")), state(id, "running", 7)).unwrap();
        let mut watch = WorkerWatch::with(Arc::new(Vec::new), Arc::new(|pid, _| pid == 7));
        let mut runs = vec![run(id, "Synthetic state fixture roundtrip")];
        watch.set_dirs(std::slice::from_ref(&dir));
        watch.want(&runs, Instant::now());
        assert!(settle(&mut watch, Instant::now()));
        assert!(watch.fill(&mut runs) && runs[0].live());
        {
            let _reading = watch.watch.lock().unwrap();
            runs[0].state = None;
            assert!(watch.fill(&mut runs) && runs[0].live(), "a new status during a read still blocks restart");
        }
        watch.set_dirs(&[]);
        assert!(watch.fill(&mut runs) && !runs[0].live());
    }

    #[test]
    fn a_job_is_read_from_any_folder_counted_while_it_runs_and_ended_when_its_file_says_so() {
        let scratch = crate::testing::Scratch::created("cs-oc-workers");
        let (temp, opencode) = (scratch.join("claude-workers"), scratch.join("oc-state"));
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&opencode).unwrap();
        let id = "job_gew_1-synthetic-state-fixture-roundtri";
        let dirs = vec![temp, opencode.clone()];
        let mut w = WorkerWatch::with(Arc::new(move || dirs.clone()), Arc::new(|pid, _| pid == 7));
        let mut runs = vec![run(id, "Synthetic state fixture roundtrip")];
        let t0 = Instant::now();
        w.want(&runs, t0);
        assert_eq!(w.deadline(), Some(t0), "a read at once");
        // No file yet: not running, looked for again later.
        assert!(settle(&mut w, t0));
        assert!(!w.fill(&mut runs) && !runs[0].live());
        assert_eq!(w.deadline(), Some(t0 + MISSING));
        let file = opencode.join(format!("{id}.json"));
        std::fs::write(&file, state(id, "running", 7)).unwrap();
        assert!(settle(&mut w, t0 + MISSING));
        assert!(w.fill(&mut runs) && runs[0].live());
        assert_eq!(runs[0].state.as_ref().unwrap().dir, opencode, "found in OpenCode's folder");
        assert_eq!(
            crate::effort_label::worker_job(Some(&runs[0].input), runs[0].state.as_deref()).as_deref(),
            Some("medium (default)")
        );
        assert_eq!(w.deadline(), Some(t0 + MISSING + POLL), "read every second while it runs");
        let line = with_workers(&Activity::default(), &runs);
        assert_eq!(
            line.steps,
            [Step { kind: StepKind::Worker, title: "Synthetic state fixture roundtrip".into(), started: Some(2_500) }]
        );
        // The bridge says it ended: no more steps, no more reads.
        std::fs::write(&file, state(id, "done", 7).replace("\"started\"", "\"finished\":9000,\"started\"")).unwrap();
        assert!(settle(&mut w, t0 + MISSING + POLL));
        assert!(w.fill(&mut runs) && !runs[0].live());
        assert_eq!(runs[0].ended_ms(), Some(9_000));
        assert!(with_workers(&Activity::default(), &runs).steps.is_empty());
        assert_eq!(w.deadline(), None);
        // An owner that went: pending in its file, but not counted as running.
        let mut gone = vec![run("job_gew_2-x", "x")];
        std::fs::write(opencode.join("job_gew_2-x.json"), state("job_gew_2-x", "running", 8)).unwrap();
        w.want(&gone, t0);
        assert!(settle(&mut w, t0));
        w.fill(&mut gone);
        assert_eq!(gone[0].state.as_ref().unwrap().state_word(), "Owner gone");
        assert!(!gone[0].live());
        assert_eq!(w.deadline(), None, "an owner gone is final: no more reads");
    }

    #[test]
    fn a_job_asked_for_during_a_read_is_read_next_and_a_missing_file_is_given_up() {
        let scratch = crate::testing::Scratch::created("cs-oc-workers-race");
        let dir = scratch.to_path_buf();
        let dirs = vec![dir.clone()];
        let mut w = WorkerWatch::with(Arc::new(move || dirs.clone()), Arc::new(|_, _| true));
        let t0 = Instant::now();
        w.want(&[run("job_gew_1-a", "a")], t0);
        w.tick(t0);
        // A second job arrives while the first read runs.
        w.want(&[run("job_gew_1-a", "a"), run("job_gew_2-b", "b")], t0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.reading.as_ref().is_some_and(Job::running) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(w.collect(t0));
        assert_eq!(w.deadline(), Some(t0), "the new job is read at once");
        // Neither file ever appears: looked for every 15 s, then given up.
        let mut now = t0;
        for _ in 0..MISSING_LOOKS + 2 {
            if w.deadline().is_none() {
                break;
            }
            now = w.deadline().unwrap();
            settle(&mut w, now);
        }
        assert_eq!(w.deadline(), None, "given up after {MISSING_LOOKS} looks");
        assert!(now <= t0 + MISSING * MISSING_LOOKS);
    }
}
