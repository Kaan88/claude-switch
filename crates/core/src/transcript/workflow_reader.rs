//! The reader's side of the workflow rows: which runs it follows, and the rows it hands out.
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use super::workflow::{Follow, WorkflowEnd, WorkflowRun};
use super::{Changes, Launched, McpStatus, Reader};

impl Reader {
    /// The runs whose agents are read: the ones expanded in the panel. Their rows then show each
    /// agent's model and, for a running one, its last tool call. True when that changed.
    pub fn watch_workflows(&mut self, runs: BTreeSet<String>) -> io::Result<bool> {
        if self.workflows.watched == runs {
            return Ok(false);
        }
        self.workflows.watched = runs;
        self.refresh_workflows(&mut Changes::default())?;
        Ok(true)
    }

    /// The newest launch of each run, with how many there were: a resumed run keeps its id and
    /// its folder, so it is one row, owned by its latest launch.
    fn workflow_launches(&self) -> BTreeMap<String, (Launched, usize)> {
        let mut runs: BTreeMap<String, (Launched, usize)> = BTreeMap::new();
        for task in self.launched() {
            let Some(run) = task.workflow.as_ref().map(|w| w.run_id.clone()) else { continue };
            match runs.get_mut(&run) {
                Some((newest, launches)) => {
                    *launches += 1;
                    if newest.at < task.at {
                        *newest = task;
                    }
                }
                None => {
                    runs.insert(run, (task, 1));
                }
            }
        }
        runs
    }

    pub(super) fn refresh_workflows(&mut self, changes: &mut Changes) -> io::Result<()> {
        let Some(base) = self.subagent_dir.as_ref().map(|dir| dir.join("workflows")) else { return Ok(()) };
        let launches = self.workflow_launches();
        let before = self.workflows.follows.len();
        self.workflows.follows.retain(|run, _| launches.contains_key(run));
        let mut changed = before != self.workflows.follows.len();
        for (run, (task, _)) in &launches {
            let launch = task.workflow.as_ref().expect("a workflow launch");
            if !self.workflows.follows.contains_key(run) {
                // The folder next to this session first, as Claude Code lays it out; the recorded
                // one only when that is not there (a session moved between machines).
                let derived = base.join(run);
                let dir = match &launch.dir {
                    Some(recorded) if !derived.is_dir() && recorded.file_name().is_some_and(|n| n == run.as_str()) => {
                        recorded.clone()
                    }
                    _ => derived,
                };
                self.workflows.follows.insert(run.clone(), Follow::new(dir, launch));
                changed = true;
            }
            let watched = self.workflows.watched.contains(run);
            let follow = self.workflows.follows.get_mut(run).expect("follow was inserted");
            let over = task.end.is_some();
            if over && follow.settled && !watched {
                continue;
            }
            let found = follow.found();
            changed |= follow.poll()?;
            changed |= found != follow.found();
            follow.resolve_meta();
            changed |= follow.follow_agents(watched, over)?;
            // An ended run is settled even without a folder (another machine, an older layout):
            // polling for it on every pass would cost a failed open each time. A launch of it
            // again or a click on its row (`watched`) looks once more.
            follow.settled = over && !watched;
        }
        changes.background_changed |= changed;
        Ok(())
    }

    /// The session's workflow runs: running ones first, then the newest first. Each is one row;
    /// its agents are listed in it and nowhere else.
    pub fn workflows(&self) -> Vec<WorkflowRun> {
        self.workflows_at(std::time::SystemTime::now())
    }

    /// [`Self::workflows`] as of `now`, which decides whether a run has stalled.
    pub fn workflows_at(&self, now: std::time::SystemTime) -> Vec<WorkflowRun> {
        let mut runs: Vec<WorkflowRun> = self
            .workflow_launches()
            .into_iter()
            .map(|(run_id, (task, launches))| {
                let launch = task.workflow.as_ref().expect("a workflow launch");
                let follow = self.workflows.follows.get(&run_id);
                let meta = follow.and_then(Follow::meta).or(launch.meta.as_ref());
                let pick = |from_meta: Option<&String>, recorded: &str| {
                    from_meta.filter(|t| !t.is_empty()).cloned().unwrap_or_else(|| recorded.to_owned())
                };
                WorkflowRun {
                    at: task.at,
                    call: launch.call,
                    task_id: task.id.clone(),
                    run_id,
                    name: pick(meta.and_then(|m| m.name.as_ref()), &launch.name),
                    description: pick(meta.and_then(|m| m.description.as_ref()), &launch.summary),
                    start_ms: task.start_ms,
                    end_ms: task.end.and_then(|(_, at)| at),
                    end: task.end.map(|(status, _)| match status {
                        McpStatus::Completed => WorkflowEnd::Completed,
                        McpStatus::Failed => WorkflowEnd::Failed,
                        McpStatus::Stopped => WorkflowEnd::Stopped,
                        _ => WorkflowEnd::Reported,
                    }),
                    resumed: launches > 1,
                    found: follow.is_some_and(Follow::found),
                    stalled: task.end.is_none() && follow.is_some_and(|f| f.stalled(now)),
                    phases: follow.map(|f| f.phases(task.end.is_some())).unwrap_or_default(),
                }
            })
            .collect();
        runs.sort_by_key(|run| (run.end.is_some(), std::cmp::Reverse(run.at)));
        runs
    }
}
