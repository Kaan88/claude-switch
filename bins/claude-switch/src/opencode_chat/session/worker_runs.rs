//! The worker jobs a chat's calls started. OpenCode reaches the workers bridge through its MCP
//! server (`cliworkers` in the owner's config): a Code Mode script calls `tools.cliworkers.run`,
//! which shows only as an inner call of the `execute` part (`metadata.toolCalls`, with the run's
//! input and no answer of its own), or the model calls the MCP tool `cliworkers_run` directly. Either
//! way the job id is only in the answer: "started job_… on worker … (…)", the script's own answer
//! for a run inside it (several when it ran several). A script that returns something else gives
//! its jobs through the `job`/`jobs` of its own `result` calls, else the bare job ids in its answer,
//! at most one per run call. Each id found is paired with the run call that started it: by its
//! worker and the label its id spells (exactly, or cut as the bridge cuts it), else by either; a
//! call that names neither pairs only with an id that spells no label.

use claude_switch_core::bridge::{self, WorkerCall};

use super::tools::{InnerCall, ToolPart};
use crate::opencode_chat::panels::WorkerRun;

/// The most jobs one call is taken to have started.
const MAX_PER_CALL: usize = 32;
/// How many characters of a label's slug the bridge keeps in a job id.
const LABEL_CUT: usize = 32;

/// A run call: a script's inner `<server>.run`, or a direct `<server>_run`.
fn is_run(name: &str) -> bool {
    name.ends_with(".run") || name.ends_with("_run")
}

/// The jobs an answer says were started, with the worker each runs on.
pub(crate) fn started_jobs(text: &str) -> Vec<(String, Option<String>)> {
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    for (at, _) in text.match_indices("started job_") {
        let rest = &text[at + "started ".len()..];
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'));
        let id = &rest[..end.unwrap_or(rest.len())];
        if bridge::job_id(&format!("{id}.json")).is_none() || found.iter().any(|(j, _)| j == id) {
            continue;
        }
        let worker = rest[id.len()..].strip_prefix(" on worker ").and_then(|w| {
            let end = w.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/')));
            let name = w[..end.unwrap_or(w.len())].trim_end_matches(['.', ':']);
            (!name.is_empty()).then(|| name.to_owned())
        });
        found.push((id.to_owned(), worker));
        if found.len() == MAX_PER_CALL {
            break;
        }
    }
    found
}

/// The label as a job id spells it: lower case, runs of other characters as one `-`.
fn slug(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The label part of a job id `job_<instance>_<n>-<label>`.
fn spelt(job: &str) -> Option<&str> {
    job.strip_prefix("job_").and_then(|r| r.split_once('-')).map(|(_, l)| l).filter(|l| !l.is_empty())
}

/// Whether the job id spells `label`: its slug, cut to the bridge's length (so "Lint" never
/// matches a job of "Lint all").
fn spells(job: &str, label: Option<&str>) -> bool {
    let (Some(spelt), Some(label)) = (spelt(job), label) else { return false };
    let cut: String = slug(label).chars().take(LABEL_CUT).collect();
    cut.trim_end_matches('-') == spelt
}

/// Valid job ids written anywhere in `text`, each once, at most `max`.
fn bare_jobs(text: &str, max: usize) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (at, _) in text.match_indices("job_") {
        if text[..at].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let rest = &text[at..];
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'));
        let id = rest[..end.unwrap_or(rest.len())].trim_end_matches('-');
        if bridge::job_id(&format!("{id}.json")).is_some() && !found.iter().any(|j| j == id) {
            found.push(id.to_owned());
            if found.len() == max {
                break;
            }
        }
    }
    found
}

/// The jobs a script's own `result` calls waited on (`job`, or `jobs`).
fn waited_jobs(tool: &ToolPart) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for call in tool.inner_calls.iter().filter(|c| c.tool.ends_with(".result")) {
        let Some(input) = call.input.as_ref() else { continue };
        let named = input["job"]
            .as_str()
            .into_iter()
            .chain(input["jobs"].as_array().into_iter().flatten().filter_map(|v| v.as_str()));
        for id in named {
            if bridge::job_id(&format!("{id}.json")).is_some() && !found.iter().any(|j| j == id) {
                found.push(id.to_owned());
            }
        }
    }
    found
}

/// The worker jobs `tool` started.
pub(crate) fn from_tool(tool: &ToolPart) -> Vec<WorkerRun> {
    let started = tool.ran_ms.or(tool.created_ms);
    let run = |job: String, worker: Option<String>, input: Option<&serde_json::Value>, at: Option<i64>| {
        let mut input = input.map(WorkerCall::from_input).unwrap_or_default();
        if input.worker.is_none() {
            input.worker = worker;
        }
        WorkerRun { job, call: tool.id.clone(), input, started: at.or(started), state: None }
    };
    if is_run(&tool.raw_name) && !tool.raw_name.contains('.') {
        // The MCP tool itself (`cliworkers_run`): one job, its own input.
        return started_jobs(&tool.output)
            .into_iter()
            .take(1)
            .map(|(job, worker)| run(job, worker, tool.input.as_ref(), None))
            .collect();
    }
    let calls: Vec<&InnerCall> =
        tool.inner_calls.iter().filter(|c| is_run(&c.tool) && c.tool.contains('.') && c.status != "error").collect();
    // Only a script that called a run can have started a job: its answer is not searched otherwise
    // (status updates build this list again and again).
    if calls.is_empty() {
        return Vec::new();
    }
    let mut taken = vec![false; calls.len()];
    let mut runs = Vec::new();
    // A run's own answer, where OpenCode keeps one, names its job; the script's answer names the rest.
    let mut found: Vec<(String, Option<String>, Option<usize>)> = Vec::new();
    for (i, call) in calls.iter().enumerate() {
        if let Some((job, worker)) = started_jobs(&call.output).into_iter().next() {
            taken[i] = true;
            found.push((job, worker, Some(i)));
        }
    }
    for (job, worker) in started_jobs(&tool.output) {
        if !found.iter().any(|(j, ..)| *j == job) {
            found.push((job, worker, None));
        }
    }
    if found.is_empty() {
        // The script returned something else: the jobs it waited on, else the ids in its answer,
        // never more than it made run calls.
        let mut ids = waited_jobs(tool);
        if ids.is_empty() {
            ids = bare_jobs(&tool.output, calls.len());
        }
        found.extend(ids.into_iter().take(calls.len()).map(|id| (id, None, None)));
    }
    for (job, worker, own) in found {
        let index = own.or_else(|| {
            let free = |i: &usize| !taken[*i];
            let label = |i: usize| calls[i].input.as_ref().and_then(|v| v["label"].as_str());
            let same_worker = |i: usize| {
                let named = calls[i].input.as_ref().and_then(|v| v["worker"].as_str());
                worker.is_some() && named == worker.as_deref()
            };
            let unnamed = |i: usize| {
                let input = calls[i].input.as_ref();
                input.is_none_or(|v| v["label"].as_str().is_none() && v["worker"].as_str().is_none())
            };
            let all = || (0..calls.len()).filter(free);
            all()
                .find(|&i| same_worker(i) && spells(&job, label(i)))
                .or_else(|| all().find(|&i| spells(&job, label(i))))
                .or_else(|| all().find(|&i| same_worker(i) && label(i).is_none()))
                .or_else(|| all().find(|&i| unnamed(i) && spelt(&job).is_none()))
        });
        if let Some(i) = index {
            taken[i] = true;
        }
        let call = index.map(|i| calls[i]);
        runs.push(run(job, worker, call.and_then(|c| c.input.as_ref()), call.and_then(|c| c.started)));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The `execute` part of the session "idm port work" that started
    /// `job_gew_1-synthetic-state-fixture-roundtri`, as OpenCode's database keeps it (prompt cut).
    fn script_part() -> serde_json::Value {
        json!({
            "type": "tool", "id": "call_e34737c503cc4791be9adc1fd65acaa8", "name": "execute",
            "state": {
                "status": "completed",
                "input": {"code": "const directory=String.raw`C:\\\\Users\\\\demo\\\\rust-m0`\nreturn await tools.cliworkers.run({directory,worker:\"codex-gpt-6.2-sol\",label:\"Synthetic state fixture roundtrip\",allow_edits:true,prompt:`M0 PR3`})"},
                "content": [{"type": "text", "text": "started job_gew_1-synthetic-state-fixture-roundtri on worker codex-gpt-6.2-sol (codex/gpt-6.2-sol), limit 3600s, idle 1200s. Wait for it with one call: result { job: \"job_gew_1-synthetic-state-fixture-roundtri\" } (or several ids at once as `jobs`); it returns when the job ends."}],
                "metadata": {"toolCalls": [{"tool": "cliworkers.run", "status": "completed", "input": {
                    "directory": "C:\\Users\\demo\\rust-m0", "worker": "codex-gpt-6.2-sol",
                    "label": "Synthetic state fixture roundtrip", "allow_edits": true, "prompt": "M0 PR3"}}],
                    "truncated": false}
            },
            "time": {"created": 1797553700643_i64, "ran": 1797553700681_i64, "completed": 1797553700697_i64}
        })
    }

    #[test]
    fn a_run_inside_a_script_takes_its_job_from_the_scripts_answer_and_its_input_from_the_call() {
        let tool = ToolPart::from_snapshot(&script_part()).unwrap();
        let runs = from_tool(&tool);
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!(run.job, "job_gew_1-synthetic-state-fixture-roundtri");
        assert_eq!(run.call, "call_e34737c503cc4791be9adc1fd65acaa8");
        assert_eq!(run.input.worker.as_deref(), Some("codex-gpt-6.2-sol"));
        assert_eq!(run.input.label.as_deref(), Some("Synthetic state fixture roundtrip"));
        assert_eq!(run.input.effort, None, "the call named none");
        assert_eq!(run.started, Some(1797553700681));
    }

    #[test]
    fn several_runs_in_one_script_pair_by_worker_and_label_and_a_failed_run_starts_nothing() {
        let part = json!({
            "type": "tool", "id": "call_2", "name": "execute",
            "state": {"status": "completed", "input": {"code": "Promise.all([...])"},
                "content": [{"type": "text", "text": "[\"started job_gew_4-lint on worker flash (x), limit 60s.\",\"started job_gew_3-review-the-parser on worker deep (y).\"]"}],
                "metadata": {"toolCalls": [
                    {"tool": "cliworkers.run", "status": "error", "input": {"worker": "deep", "label": "Broken"}},
                    {"tool": "cliworkers.run", "status": "completed", "input": {"worker": "deep", "label": "Review the parser", "effort": "high"}},
                    {"tool": "cliworkers.run", "status": "completed", "input": {"label": "Lint"}},
                    {"tool": "cliworkers.result", "status": "completed", "input": {"job": "job_gew_3-review-the-parser"}}
                ]}}
        });
        let runs = from_tool(&ToolPart::from_snapshot(&part).unwrap());
        let got: Vec<_> = runs
            .iter()
            .map(|r| (r.job.as_str(), r.input.label.as_deref(), r.input.worker.as_deref(), r.input.effort.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("job_gew_4-lint", Some("Lint"), Some("flash"), None),
                ("job_gew_3-review-the-parser", Some("Review the parser"), Some("deep"), Some("high")),
            ]
        );
    }

    #[test]
    fn a_direct_mcp_run_takes_its_own_input_and_other_tools_start_nothing() {
        let part = json!({
            "type": "tool", "id": "call_3", "name": "cliworkers_run",
            "state": {"status": "completed", "input": {"worker": "agy-neon-read", "label": "Cross-platform check", "effort": "low", "prompt": "p"},
                "content": [{"type": "text", "text": "started job_gew_2-cross-platform-check on worker agy-neon-read (agy/neon), limit 3600s."}]}
        });
        let runs = from_tool(&ToolPart::from_snapshot(&part).unwrap());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].job, "job_gew_2-cross-platform-check");
        assert_eq!(runs[0].input.effort.as_deref(), Some("low"));
        // A result call that quotes the started line, a read and a script without runs: nothing.
        for (name, text) in [
            ("cliworkers_result", "job_gew_2 done"),
            ("read", "started job_gew_9 on worker x"),
            ("execute", "no jobs here"),
        ] {
            let part = json!({"type": "tool", "id": "c", "name": name, "state": {"status": "completed", "content": [{"type": "text", "text": text}]}});
            assert!(from_tool(&ToolPart::from_snapshot(&part).unwrap()).is_empty(), "{name}");
        }
    }

    #[test]
    fn the_answer_names_valid_job_ids_once() {
        assert_eq!(
            started_jobs(
                "started job_ab_1 on worker sol. started job_ab_1 again; started job_AB_2; started job_ab_3-x"
            ),
            [("job_ab_1".to_owned(), Some("sol".to_owned())), ("job_ab_3-x".to_owned(), None)]
        );
        assert!(spells("job_gew_1-synthetic-state-fixture-roundtri", Some("Synthetic state: fixture roundtrip!")));
        assert!(!spells("job_gew_1-other", Some("Synthetic")));
        // Not cut: equal only. "Lint" is not "Lint all", and the other way round.
        assert!(spells("job_gew_4-lint", Some("Lint")));
        assert!(!spells("job_gew_4-lint", Some("Lint all")));
        assert!(!spells("job_gew_4-lint-all", Some("Lint")));
        // Cut where the slug's dash fell: the dash goes.
        assert!(spells("job_gew_5-cross-platform-workspace-readine", Some("Cross-platform workspace readiness")));
    }

    #[test]
    fn a_script_without_the_started_line_takes_its_jobs_from_its_result_calls_or_bare_ids() {
        let part = |text: &str, calls: serde_json::Value| {
            json!({"type": "tool", "id": "call_9", "name": "execute",
                "state": {"status": "completed", "input": {"code": "..."},
                    "content": [{"type": "text", "text": text}], "metadata": {"toolCalls": calls}}})
        };
        let calls = json!([
            {"tool": "cliworkers.run", "status": "completed", "input": {"worker": "flash", "label": "Lint all"}},
            {"tool": "cliworkers.run", "status": "completed", "input": {"worker": "flash", "label": "Lint"}},
            {"tool": "cliworkers.result", "status": "completed", "input": {"jobs": ["job_gew_7-lint", "job_gew_6-lint-all"]}}
        ]);
        let runs = from_tool(&ToolPart::from_snapshot(&part("{\"done\": 2}", calls)).unwrap());
        let got: Vec<_> = runs.iter().map(|r| (r.job.as_str(), r.input.label.as_deref())).collect();
        assert_eq!(got, [("job_gew_7-lint", Some("Lint")), ("job_gew_6-lint-all", Some("Lint all"))]);
        // No result call: the bare ids of the answer, at most one per run call.
        let calls = json!([{"tool": "cliworkers.run", "status": "completed", "input": {"label": "Lint"}}]);
        let text = "{\"ids\":[\"job_gew_8-lint\",\"job_gew_1-old\"],\"x\":\"myjob_gew_2\"}";
        let runs = from_tool(&ToolPart::from_snapshot(&part(text, calls)).unwrap());
        assert_eq!(runs.iter().map(|r| r.job.as_str()).collect::<Vec<_>>(), ["job_gew_8-lint"]);
        assert_eq!(runs[0].input.label.as_deref(), Some("Lint"));
    }

    #[test]
    fn an_id_that_spells_another_label_is_never_paired_by_order() {
        // A quoted old job in the answer with a label no call has: a run of its own, no call's input.
        let part = json!({"type": "tool", "id": "call_8", "name": "execute",
            "state": {"status": "completed", "input": {"code": "..."},
                "content": [{"type": "text", "text": "started job_gew_9-fresh on worker deep. Earlier: started job_gew_1-old on worker deep."}],
                "metadata": {"toolCalls": [{"tool": "cliworkers.run", "status": "completed", "input": {"worker": "deep", "label": "Fresh", "effort": "high"}}]}}});
        let runs = from_tool(&ToolPart::from_snapshot(&part).unwrap());
        assert_eq!(runs[0].input.effort.as_deref(), Some("high"));
        assert_eq!(runs[1].job, "job_gew_1-old");
        assert_eq!(runs[1].input.effort, None, "the fresh call's input is not given to the old job");
    }
}
