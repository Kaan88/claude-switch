//! OpenCode's own record of the shells and Code Mode scripts it runs (`shell.created`,
//! `shell.exited`, `experimental.job.updated`). A shell the shell tool left running in the
//! background, or a script still at work, runs on after its tool call has settled: the tool parts
//! alone cannot say so, these events can. OpenCode's app counts the same jobs ("4 scripts · 8
//! shells").

use serde_json::Value;

use crate::opencode_chat::panels::ChildState;

/// Jobs kept per chat; the oldest finished ones go first.
const MAX_JOBS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Job {
    pub id: String,
    pub script: bool,
    /// The tool call that started it (`metadata.callID`); a Code Mode call for its inner shells.
    pub call: Option<String>,
    /// The command's first line, or the script's title.
    pub title: String,
    pub state: ChildState,
    pub started: Option<i64>,
    pub ended: Option<i64>,
    /// [`Jobs::mark`]'s count when this chat first heard of it: a list of running jobs read
    /// after that names it if it still runs.
    known: u64,
    /// Its call has ended and OpenCode's list was asked whether it still runs.
    pub(super) asked: bool,
}

#[derive(Default)]
pub(crate) struct Jobs {
    /// Oldest first.
    list: Vec<Job>,
    marks: u64,
}

impl Jobs {
    /// The event stream broke: an exit may have been missed, so a job still marked running is
    /// no longer known to run. Finished ones keep their times. Returns whether any was running.
    pub(crate) fn forget_running(&mut self) -> bool {
        let before = self.list.len();
        self.list.retain(|job| !job.state.active());
        self.list.len() != before
    }

    /// The point a read of OpenCode's running jobs is sent at, for [`Jobs::apply_list`].
    pub(crate) fn mark(&mut self) -> u64 {
        self.marks += 1;
        self.marks - 1
    }

    /// Applies OpenCode's list of this session's running background jobs
    /// (`GET /api/experimental/job`), read after `mark`. The list leaves out a shell or script
    /// still in its call's `foreground` (OpenCode 2.5.1), whose call says it runs; any other job
    /// known before `mark` that the list leaves out has ended, even if both of its end events
    /// were lost. One the list names and this chat lacks is added. Returns whether anything
    /// changed.
    pub(crate) fn apply_list(
        &mut self,
        body: &Value,
        mark: u64,
        main: impl Fn(&str) -> bool,
        foreground: impl Fn(&Job) -> bool,
    ) -> bool {
        let Some(items) = body.get("data").and_then(Value::as_array) else { return false };
        let mut changed = false;
        let mut listed = Vec::with_capacity(items.len());
        for info in items.iter().filter(|i| i["status"].as_str().is_none_or(|s| state_of(s).active())) {
            changed |= self.on_event("experimental.job.updated", &serde_json::json!({ "info": info }), None, &main);
            let script = info["kind"].as_str() == Some("codemode");
            let id = if script { info["id"].as_str() } else { info["shellID"].as_str().or(info["id"].as_str()) };
            listed.extend(id.map(|id| (script, id.to_owned())));
        }
        for job in &mut self.list {
            if job.state.active()
                && job.known <= mark
                && !listed.iter().any(|(s, id)| *s == job.script && *id == job.id)
                && !foreground(job)
            {
                // How it ended is not known; its call's row keeps its own state.
                job.state = ChildState::Unknown;
                changed = true;
            }
        }
        changed
    }

    /// OpenCode refused to list its jobs: a background job known before the read is no longer
    /// known to run (one in its call's `foreground` runs while the call does).
    pub(crate) fn forget_running_known_by(&mut self, mark: u64, foreground: impl Fn(&Job) -> bool) {
        self.list.retain(|job| !job.state.active() || job.known > mark || foreground(job));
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

    pub(crate) fn set_asked(&mut self, script: bool, id: &str) {
        if let Some(job) = self.list.iter_mut().find(|j| j.script == script && j.id == id) {
            job.asked = true;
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
                    known: 0,
                    asked: false,
                };
                self.upsert(job)
            }
            // OpenCode's own app drops a shell on either; a deleted shell no longer runs.
            "shell.deleted" => {
                let Some(id) = data["id"].as_str() else { return false };
                let Some(job) = self.list.iter_mut().find(|j| !j.script && j.id == id && j.state.active()) else {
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
                    known: 0,
                    asked: false,
                };
                self.upsert(job)
            }
            _ => false,
        }
    }

    fn upsert(&mut self, mut job: Job) -> bool {
        if let Some(old) = self.list.iter_mut().find(|j| j.script == job.script && j.id == job.id) {
            // A job's end is final: a late "running" does not bring it back.
            if !old.state.active() && job.state.active() {
                return false;
            }
            (job.known, job.asked) = (old.known, old.asked);
            let changed = *old != job;
            *old = job;
            return changed;
        }
        job.known = self.marks;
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
        jobs.forget_running();
        assert_eq!(jobs.running().count(), 0, "after a reconnect an exit may have been missed");
        assert_eq!(jobs.all().len(), 1, "the ended shell stays");
    }
}
