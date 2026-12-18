//! The effort an agent runs at, as cards and rows show it: `high`, or `high (default)` when it
//! was nobody's choice but the runner's default. One place for the words, shared by the Claude
//! and OpenCode chats' cards and the Workers tab.

use claude_switch_core::bridge::{self, WorkerCall};

/// `effort` as shown, `(default)` after it when it is a default; nothing for an empty one.
pub(crate) fn shown(effort: Option<&str>, default: bool) -> Option<String> {
    let effort = effort.map(str::trim).filter(|e| !e.is_empty())?;
    Some(if default && !effort.ends_with("(default)") { format!("{effort} (default)") } else { effort.to_owned() })
}

/// The pieces that are there, joined as a card's detail line (`worker · high · label`).
pub(crate) fn join<'a>(pieces: impl IntoIterator<Item = Option<&'a str>>) -> String {
    pieces.into_iter().flatten().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// The effort a worker job runs at: the bridge's state file's once read (`effort`, marked when
/// `effortDefault`: what the job really got); else the one its `run` call named; else the
/// worker's default from `workers.json` (`workers_page::job_effort`). `None` while nothing says.
///
/// "medium (default)" names a default level that is known; where a runner names no level for a
/// default run (OpenCode's subagents), callers show plain "default" instead: both meanings stay.
pub(crate) fn worker_job(call: Option<&WorkerCall>, job: Option<&bridge::Job>) -> Option<String> {
    if let Some(job) = job
        && let Some(effort) = shown(job.effort.as_deref(), job.effort_default)
    {
        return Some(effort);
    }
    if let Some(effort) = shown(call.and_then(|c| c.effort.as_deref()), false) {
        return Some(effort);
    }
    let worker = call.and_then(|c| c.worker.as_deref()).or(job.and_then(|j| j.worker.as_deref()));
    crate::workers_page::job_effort(None, worker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_effort_then_the_bridges_then_the_workers_default() {
        assert_eq!(shown(Some(" high "), false).as_deref(), Some("high"));
        assert_eq!(shown(Some("medium"), true).as_deref(), Some("medium (default)"));
        assert_eq!(shown(Some("medium (default)"), true).as_deref(), Some("medium (default)"));
        assert_eq!(shown(Some(""), true), None);
        assert_eq!(join([Some("sol"), None, Some("high"), Some("")]), "sol · high");

        let dir = std::env::temp_dir();
        let file = r#"{"id":"job_gew_1-x","status":"running","worker":"codex-gpt-6.2-sol","effort":"medium","effortDefault":true}"#;
        let job = bridge::Job::parse("job_gew_1-x", file.as_bytes(), &dir, 1).unwrap();
        let call =
            WorkerCall { worker: Some("codex-gpt-6.2-sol".into()), effort: Some("xhigh".into()), ..Default::default() };
        assert_eq!(worker_job(Some(&call), None).as_deref(), Some("xhigh"), "the call's own while no file is read");
        assert_eq!(worker_job(Some(&call), Some(&job)).as_deref(), Some("medium (default)"), "the bridge's, once read");
        let call = WorkerCall { effort: None, ..call };
        assert_eq!(worker_job(None, Some(&job)).as_deref(), Some("medium (default)"));
        // Nothing known of an unnamed worker here: nothing said.
        assert_eq!(worker_job(Some(&call), None), None);
    }
}
