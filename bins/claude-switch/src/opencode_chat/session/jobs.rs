//! OpenCode's own record of the shells and Code Mode scripts it runs (`shell.created`,
//! `shell.exited`, `experimental.job.updated`, and the list of running background jobs). A
//! shell the shell tool left running in the background, or a script still at work, runs on
//! after its tool call has settled: the tool parts alone cannot say so, these can. OpenCode's
//! app counts the same jobs ("4 scripts · 8 shells").
//!
//! A job in its call's foreground runs while the call does, and its end events end it. Once it
//! is in the background, OpenCode's list is the authority: a list read after the job went there
//! that leaves it out ends it (as `Unknown`: how it ended is not known), and a later list that
//! names it brings it back. Only an end event is final.

use serde_json::Value;

use crate::opencode_chat::panels::ChildState;

/// Jobs kept per chat; the oldest finished ones go first.
const MAX_JOBS: usize = 256;
/// Code Mode runs tied to their script calls (`session.tool.durable`'s `runID`) kept per chat.
const MAX_RUNS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Job {
    pub id: String,
    pub script: bool,
    /// The tool call that started it: a shell's `metadata.callID` (a Code Mode call for its
    /// inner shells), or the script call a Code Mode job runs for.
    pub call: Option<String>,
    /// The command's first line, or the script's title.
    pub title: String,
    pub state: ChildState,
    pub started: Option<i64>,
    pub ended: Option<i64>,
    /// [`Jobs::mark`]'s count when it was seen out of its call's foreground: a list read after
    /// that names it while it runs.
    background: Option<u64>,
    /// `call` was found by the job's start, not named by OpenCode's run ID.
    call_inferred: bool,
}

impl Job {
    pub(crate) fn in_background(&self) -> bool {
        self.background.is_some()
    }

    /// An end event ended it (not only a list's silence).
    pub(crate) fn ended_for_good(&self) -> bool {
        !self.state.active() && self.state != ChildState::Unknown
    }
}

#[derive(Default)]
pub(crate) struct Jobs {
    /// Oldest first.
    list: Vec<Job>,
    marks: u64,
    /// Code Mode run IDs and the script calls they run for, oldest first.
    runs: Vec<(String, String)>,
}

impl Jobs {
    /// The event stream broke: an end event may have been missed, so a job still marked running
    /// is no longer known to run until OpenCode's list (read after the sync) names it again.
    pub(crate) fn on_reconnect(&mut self) {
        for job in self.list.iter_mut().filter(|j| j.state.active()) {
            job.state = ChildState::Unknown;
        }
    }

    /// The point a read of OpenCode's list is sent at, for [`Jobs::apply_list`].
    pub(crate) fn mark(&mut self) -> u64 {
        self.marks += 1;
        self.marks
    }

    /// The job is out of its call's foreground from now on. Returns whether that is news.
    pub(crate) fn set_background(&mut self, script: bool, id: &str) -> bool {
        let marks = self.marks;
        match self.list.iter_mut().find(|j| j.script == script && j.id == id) {
            Some(job) if job.background.is_none() => {
                job.background = Some(marks);
                true
            }
            _ => false,
        }
    }

    /// Applies OpenCode's list of this session's running background jobs
    /// (`GET /api/experimental/job`), read at `mark`. A job it names runs (and is added when
    /// new); a running job that was in the background before `mark` and is not named has ended.
    /// OpenCode 2.5.1 leaves out shells in their call's foreground. Returns whether anything
    /// changed.
    pub(crate) fn apply_list(&mut self, body: &Value, mark: u64, main: impl Fn(&str) -> bool) -> bool {
        let Some(items) = body.get("data").and_then(Value::as_array) else { return false };
        let mut changed = false;
        let mut listed = Vec::with_capacity(items.len());
        for info in items.iter().filter(|i| i["status"].as_str().is_none_or(|s| state_of(s).active())) {
            changed |= self.on_event("experimental.job.updated", &serde_json::json!({ "info": info }), None, &main);
            let script = info["kind"].as_str() == Some("codemode");
            let id = if script { info["id"].as_str() } else { info["shellID"].as_str().or(info["id"].as_str()) };
            if let Some(id) = id {
                // It is in the background: only lists hold it.
                self.set_background(script, id);
                listed.push((script, id.to_owned()));
            }
        }
        for job in &mut self.list {
            if job.state == ChildState::Running
                && job.background.is_some_and(|at| at < mark)
                && !listed.iter().any(|(s, id)| *s == job.script && *id == job.id)
            {
                // How it ended is not known; its call's row keeps its own state.
                job.state = ChildState::Unknown;
                changed = true;
            }
        }
        changed
    }

    /// OpenCode has no list of jobs: a background job can no longer be known to run.
    pub(crate) fn forget_background(&mut self) {
        for job in self.list.iter_mut().filter(|j| j.state == ChildState::Running && j.background.is_some()) {
            job.state = ChildState::Unknown;
        }
    }

    /// The history says how a shell's call ended and that its shell ended with it.
    pub(crate) fn end_shell(&mut self, id: &str, state: ChildState, at: Option<i64>) -> bool {
        let Some(job) = self.list.iter_mut().find(|j| !j.script && j.id == id && j.state.active()) else {
            return false;
        };
        job.state = state;
        job.ended = job.ended.or(at);
        true
    }

    /// Ties a Code Mode run (a script job's ID) to the script call it runs for
    /// (`session.tool.durable`). This is OpenCode's word: it replaces a call found by the start.
    pub(crate) fn link_run(&mut self, run: &str, call: &str) {
        if !self.runs.iter().any(|(r, _)| r == run) {
            self.runs.push((run.to_owned(), call.to_owned()));
            if self.runs.len() > MAX_RUNS {
                self.runs.remove(0);
            }
        }
        if let Some(job) = self.list.iter_mut().find(|j| j.script && j.id == run) {
            (job.call, job.call_inferred) = (Some(call.to_owned()), false);
        }
    }

    /// A Code Mode job's script call, found by its start (no run ID named one).
    pub(crate) fn infer_call(&mut self, run: &str, call: &str) {
        if let Some(job) = self.list.iter_mut().find(|j| j.script && j.id == run && j.call.is_none()) {
            (job.call, job.call_inferred) = (Some(call.to_owned()), true);
        }
    }

    /// A job a reconnect left `Unknown` whose call then said it went to the background (its
    /// final `metadata.status` is "running"): it runs until OpenCode's list says otherwise.
    pub(crate) fn revive(&mut self, script: bool, id: &str) -> bool {
        match self.list.iter_mut().find(|j| j.script == script && j.id == id) {
            Some(job) if job.state == ChildState::Unknown && job.background.is_none() => {
                job.state = ChildState::Running;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn running(&self) -> impl Iterator<Item = &Job> {
        self.list.iter().filter(|job| job.state.active())
    }

    pub(crate) fn all(&self) -> &[Job] {
        &self.list
    }

    /// Applies one event; `main` says whether a session ID is this chat's. Returns whether
    /// anything changed.
    pub(crate) fn on_event(
        &mut self,
        ty: &str,
        data: &Value,
        created_ms: Option<i64>,
        main: impl Fn(&str) -> bool,
    ) -> bool {
        match ty {
            "shell.created" => {
                let info = &data["info"];
                let (Some(id), Some(sid)) = (info["id"].as_str(), info["metadata"]["sessionID"].as_str()) else {
                    return false;
                };
                if !main(sid) {
                    return false;
                }
                let job = Job {
                    id: id.to_owned(),
                    script: false,
                    call: info["metadata"]["callID"].as_str().map(str::to_owned),
                    title: first_line(info["command"].as_str().unwrap_or_default()),
                    state: state_of(info["status"].as_str().unwrap_or("running")),
                    started: info["time"]["started"].as_i64().or(created_ms),
                    ended: info["time"]["completed"].as_i64(),
                    background: None,
                    call_inferred: false,
                };
                self.upsert(job)
            }
            // OpenCode's own app drops a shell on either; a deleted shell no longer runs.
            "shell.deleted" => {
                let Some(id) = data["id"].as_str() else { return false };
                let Some(job) = self
                    .list
                    .iter_mut()
                    .find(|j| !j.script && j.id == id && (j.state.active() || j.state == ChildState::Unknown))
                else {
                    return false;
                };
                job.state = ChildState::Stopped;
                job.ended = created_ms;
                true
            }
            "shell.exited" => {
                let Some(id) = data["id"].as_str() else { return false };
                let Some(job) = self.list.iter_mut().find(|j| !j.script && j.id == id) else { return false };
                let before = job.clone();
                job.state = match (data["status"].as_str().unwrap_or("exited"), data["exit"].as_i64()) {
                    ("exited", Some(0) | None) => ChildState::Finished,
                    ("exited", Some(_)) => ChildState::Failed,
                    _ => ChildState::Stopped,
                };
                job.ended = job.ended.or(created_ms);
                *job != before
            }
            "experimental.job.updated" => {
                let info = &data["info"];
                let script = match info["kind"].as_str() {
                    Some("shell") => false,
                    Some("codemode") => true,
                    _ => return false,
                };
                let Some(sid) = info["sessionID"].as_str() else { return false };
                let id = if script { info["id"].as_str() } else { info["shellID"].as_str().or(info["id"].as_str()) };
                let Some(id) = id.filter(|_| main(sid)) else { return false };
                let known = self.list.iter().find(|j| j.script == script && j.id == id);
                let title = info["command"].as_str().or(info["title"].as_str()).map(first_line);
                let job = Job {
                    id: id.to_owned(),
                    script,
                    call: info["callID"].as_str().map(str::to_owned).or_else(|| known.and_then(|j| j.call.clone())),
                    title: title.or_else(|| known.map(|j| j.title.clone())).unwrap_or_default(),
                    state: state_of(info["status"].as_str().unwrap_or("running")),
                    started: info["time"]["started"].as_i64().or_else(|| known.and_then(|j| j.started)),
                    ended: info["time"]["completed"].as_i64(),
                    background: None,
                    call_inferred: false,
                };
                self.upsert(job)
            }
            _ => false,
        }
    }

    fn upsert(&mut self, mut job: Job) -> bool {
        if job.script && job.call.is_none() {
            job.call = self.runs.iter().find(|(run, _)| *run == job.id).map(|(_, call)| call.clone());
        }
        if let Some(old) = self.list.iter_mut().find(|j| j.script == job.script && j.id == job.id) {
            // An end event is final: a late "running" does not bring it back, and a generic
            // job completion after a shell's exit (07-stop-interrupt: killed, then "completed")
            // does not replace how it ended. A job only a list ended (Unknown) runs again when a
            // later list or event says so.
            if !old.state.active() && old.state != ChildState::Unknown {
                if job.state.active() {
                    return false;
                }
                (job.state, job.ended) = (old.state, old.ended.or(job.ended));
            }
            job.background = old.background;
            if job.call.is_none() {
                (job.call, job.call_inferred) = (old.call.clone(), old.call_inferred);
            }
            let changed = *old != job;
            *old = job;
            return changed;
        }
        self.list.push(job);
        while self.list.len() > MAX_JOBS {
            match self.list.iter().position(|j| !j.state.active()) {
                Some(i) => self.list.remove(i),
                None => self.list.remove(0),
            };
        }
        true
    }
}

fn state_of(status: &str) -> ChildState {
    match status {
        "running" | "pending" | "starting" => ChildState::Running,
        "completed" | "exited" | "succeeded" => ChildState::Finished,
        "failed" | "error" => ChildState::Failed,
        _ => ChildState::Stopped,
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    super::tools::short_chars(line, 140)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shells_and_scripts_of_this_session_run_until_their_end_which_is_final() {
        let mut jobs = Jobs::default();
        let main = |sid: &str| sid == "ses_1";
        let created = |id: &str, sid: &str| json!({"info":{"id":id,"status":"running","command":"gh run watch 7\n--exit-status","metadata":{"sessionID":sid,"callID":"call_1"},"time":{"started":5}}});
        assert!(!jobs.on_event("shell.created", &created("sh_9", "ses_other"), None, main), "another session's");
        assert!(jobs.on_event("shell.created", &created("sh_1", "ses_1"), None, main));
        let job = jobs.running().next().unwrap();
        assert_eq!((job.title.as_str(), job.call.as_deref(), job.started), ("gh run watch 7", Some("call_1"), Some(5)));
        assert!(jobs.on_event("shell.exited", &json!({"id":"sh_1","exit":1,"status":"exited"}), Some(9), main));
        assert_eq!((jobs.all()[0].state, jobs.all()[0].ended), (ChildState::Failed, Some(9)));
        // A late "running" for an ended job does not bring it back.
        let late = json!({"info":{"kind":"shell","id":"sh_1","shellID":"sh_1","sessionID":"ses_1","status":"running"}});
        assert!(!jobs.on_event("experimental.job.updated", &late, None, main));
        assert_eq!(jobs.running().count(), 0);

        let script = json!({"info":{"kind":"codemode","id":"cm_1","sessionID":"ses_1","status":"running","title":"Code Mode script","time":{"started":7}}});
        assert!(jobs.on_event("experimental.job.updated", &script, None, main));
        let subagent = json!({"info":{"kind":"subagent","id":"ses_2","sessionID":"ses_1","status":"running"}});
        assert!(!jobs.on_event("experimental.job.updated", &subagent, None, main), "the Agents tab's");
        assert!(!jobs.on_event("shell.exited", &json!({"id":"sh_2","status":"killed"}), None, main), "unknown shell");
        assert_eq!(jobs.running().map(|j| j.script).collect::<Vec<_>>(), [true]);
        jobs.on_reconnect();
        assert_eq!(jobs.running().count(), 0, "after a reconnect an exit may have been missed");
        assert_eq!(jobs.all().len(), 2, "both stay, the ended shell with its end");
    }

    #[test]
    fn the_list_judges_a_job_from_when_it_went_to_the_background_and_both_ways() {
        let main = |sid: &str| sid == "ses_1";
        let shell = |id: &str| json!({"info":{"id":id,"status":"running","command":"x","metadata":{"sessionID":"ses_1","callID":"c"}}});
        let list = |ids: &[&str]| json!({"data": ids.iter().map(|id| json!({"kind":"shell","id":id,"shellID":id,"sessionID":"ses_1","status":"running","command":"x"})).collect::<Vec<_>>()});
        let state = |jobs: &Jobs, id: &str| jobs.all().iter().find(|j| j.id == id).unwrap().state;
        let mut jobs = Jobs::default();
        jobs.on_event("shell.created", &shell("sh_a"), None, main);
        jobs.on_event("shell.created", &shell("sh_b"), None, main);
        jobs.set_background(false, "sh_a");
        // A list for A is sent while B is still in the foreground; B goes to the background
        // before the reply, which (taken before) leaves it out.
        let first = jobs.mark();
        jobs.set_background(false, "sh_b");
        jobs.apply_list(&list(&["sh_a"]), first, main);
        assert_eq!((state(&jobs, "sh_a"), state(&jobs, "sh_b")), (ChildState::Running, ChildState::Running));
        // A later list that leaves B out ends it; one after that naming it brings it back.
        let second = jobs.mark();
        jobs.apply_list(&list(&["sh_a"]), second, main);
        assert_eq!(state(&jobs, "sh_b"), ChildState::Unknown);
        let third = jobs.mark();
        jobs.apply_list(&list(&["sh_a", "sh_b"]), third, main);
        assert_eq!(state(&jobs, "sh_b"), ChildState::Running);
        // An end event is final.
        jobs.on_event("shell.exited", &json!({"id":"sh_b","exit":0,"status":"exited"}), Some(9), main);
        let fourth = jobs.mark();
        jobs.apply_list(&list(&["sh_a", "sh_b"]), fourth, main);
        assert_eq!(state(&jobs, "sh_b"), ChildState::Finished);
    }
}
