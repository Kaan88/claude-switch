//! Workflow runs: the meta literal, the journal, a resumed run, and which files are read when.
//! The fixtures are shaped as Claude Code 2.1.333 wrote them (journal lines, a sidecar, a script's
//! head), with their content made up.

use super::workflow::{is_agent_path, valid_run};
use super::*;
use serde_json::json;
use std::io::Write;

const SCRIPT: &str = include_str!("fixtures/workflow-2.1.333/script.js");
const LIVE: &str = include_str!("fixtures/workflow-2.1.333/journal-live.jsonl");
const RESUMED: &str = include_str!("fixtures/workflow-2.1.333/journal-resumed.jsonl");
const RUNNING_AGENT: &str = include_str!("fixtures/workflow-2.1.333/agent-running.jsonl");
const SIDECAR: &str = include_str!("fixtures/workflow-2.1.333/agent.meta.json");
const WAITING_AGENT: &str = include_str!("fixtures/waiting-2.1.332/agent-ae1935788bf934973.jsonl");

const RUN: &str = "wf_c19bc0dc-e95";
const ENGINE: &str = "a8b757d399eee7be8";
const HOST: &str = "af7b06e1528cc19b7";
const VIEWS: &str = "a11dcbf6971d88c25";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("cs-workflow-{name}-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn session(&self) -> PathBuf {
        self.0.join("session.jsonl")
    }

    fn run(&self, run: &str) -> PathBuf {
        let dir = self.0.join("session").join("subagents").join("workflows").join(run);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

fn rows(values: Vec<Value>) -> String {
    values.into_iter().map(|v| v.to_string() + "\n").collect()
}

/// A `Workflow` call and its result, as 2.1.333 records them (`toolUseResult`).
fn launch(tool: &str, task: &str, run: &str, script: Option<&str>, at: &str) -> Vec<Value> {
    let mut input = json!({});
    if let Some(script) = script {
        input = json!({"script": script});
    }
    vec![
        json!({"type":"assistant","timestamp":at,"message":{"content":[
            {"type":"tool_use","id":tool,"name":"Workflow","input":input}]}}),
        json!({"type":"user","timestamp":at,
            "toolUseResult":{"status":"async_launched","taskId":task,"taskType":"local_workflow","workflowName":"fixture-review",
                "runId":run,"summary":"Review the change","transcriptDir":"C:\\elsewhere\\subagents\\workflows\\wf_zzz",
                "scriptPath":"C:\\elsewhere\\workflows\\scripts\\fixture-review.js"},
            "message":{"content":[{"type":"tool_result","tool_use_id":tool,"content":[{"type":"text","text":
                format!("Workflow launched in background. Task ID: {task}")}]}]}}),
    ]
}

fn notice(task: &str, status: &str, at: &str) -> Value {
    json!({"type":"user","timestamp":at,"turnOrigin":"task_notification","origin":{"kind":"task-notification"},
        "message":{"content":format!("<task-notification>\n<task-id>{task}</task-id>\n<status>{status}</status>\n<summary>Dynamic workflow \"Review the change\" {status}</summary>\n</task-notification>")}})
}

fn open(folder: &Folder, session: Vec<Value>, journal: &str) -> Reader {
    fs::write(folder.session(), rows(session)).unwrap();
    fs::write(folder.run(RUN).join("journal.jsonl"), journal).unwrap();
    Reader::open(folder.session(), 1024 * 1024).unwrap()
}

fn states(run: &WorkflowRun) -> Vec<(String, String, AgentRun)> {
    run.phases.iter().flat_map(|p| p.agents.iter().map(|a| (p.title.clone(), a.label.clone(), a.state))).collect()
}

#[test]
fn the_meta_literal_of_a_script_is_read_without_running_it() {
    let meta = parse_meta(SCRIPT).unwrap();
    assert_eq!(meta.name.as_deref(), Some("fixture-review"));
    assert_eq!(meta.description.as_deref(), Some("Review the change, then verify each finding (the skeptic's round)"));
    let phases: Vec<_> =
        meta.phases.iter().map(|p| (p.title.as_str(), p.detail.as_deref(), p.model.as_deref())).collect();
    assert_eq!(
        phases,
        [
            ("Triage", Some("one agent per area"), Some("sonnet")),
            ("Fix", None, None),
            ("Verify", Some("a skeptic re-checks"), None)
        ]
    );
}

#[test]
fn anything_that_is_not_a_plain_literal_gives_no_meta() {
    for script in [
        "export const meta = { name: NAME, phases: [] }",
        "export const meta = { name: 'a' + 'b', phases: [] }",
        "export const meta = { name: `a${b}`, phases: [] }",
        "export const meta = { name: 'a', phases: PHASES }",
        "export const meta = { ...base, name: 'a' }",
        "export const meta = { name: f('a') }",
        "export const meta = { name: 'a'",
        "export const meta = [1]",
        "const meta = { name: 'a' }",
        "",
    ] {
        assert_eq!(parse_meta(script), None, "{script:?}");
    }
    // Comments, trailing commas, double quotes, escapes and a template without code are plain.
    let meta = parse_meta(
        "// the head\nexport const meta = /* x */ { \"name\": \"q\\u0041\", description: `plain`, phases: ['One', { title: 'Two', }, ], n: 3, ok: true, }\n",
    )
    .unwrap();
    assert_eq!(meta.name.as_deref(), Some("qA"));
    assert_eq!(meta.description.as_deref(), Some("plain"));
    assert_eq!(meta.phases.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
    // Deep nesting is refused, not followed.
    assert_eq!(parse_meta(&format!("export const meta = {}0{}", "[".repeat(40), "]".repeat(40))), None);
}

#[test]
fn a_run_is_listed_with_its_phases_and_the_state_each_journal_line_gives() {
    let folder = Folder::new("live");
    let reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    let [run] = reader.workflows().try_into().unwrap();
    assert_eq!((run.name.as_str(), run.run_id.as_str(), run.task_id.as_str()), ("fixture-review", RUN, "w1"));
    assert_eq!(run.description, "Review the change, then verify each finding (the skeptic's round)");
    assert!(run.found && !run.resumed && run.end.is_none());
    // The meta's phases in its order (Verify has no agent yet); the journal's own phases after
    // them; an agent that failed before it started has no phase and no label.
    let titles: Vec<_> = run.phases.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["Triage", "Fix", "Verify", ""]);
    assert_eq!(
        states(&run),
        [
            ("Triage".into(), "triage:engine".into(), AgentRun::Running),
            ("Triage".into(), "triage:runtime".into(), AgentRun::Failed),
            ("Triage".into(), "triage:host".into(), AgentRun::Done),
            ("Triage".into(), "triage:views".into(), AgentRun::Running),
            ("Fix".into(), "fix:engine".into(), AgentRun::Running),
            ("".into(), "Agent that did not start".into(), AgentRun::Failed),
        ]
    );
    assert_eq!((run.count(AgentRun::Running), run.count(AgentRun::Done), run.count(AgentRun::Failed)), (3, 1, 2));
    assert_eq!(run.phases[0].count(AgentRun::Done), 1);
    // None of it is an ordinary agent.
    assert_eq!(reader.subagents().count(), 0);
}

#[test]
fn the_journal_is_followed_from_where_it_was_read_and_a_half_written_line_waits() {
    let folder = Folder::new("follow");
    let at = LIVE.find("triage:host").unwrap();
    let (head, tail) = LIVE.split_at(at);
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), head);
    assert_eq!(reader.workflows()[0].agents().count(), 2, "the cut line is not read yet");
    let journal = folder.run(RUN).join("journal.jsonl");
    append(&journal, tail);
    let changes = reader.poll().unwrap();
    assert!(changes.background_changed, "the panel is told its rows changed");
    assert_eq!(reader.workflows()[0].agents().count(), 6);
    assert!(!reader.poll().unwrap().background_changed, "nothing new: nothing changed");
}

#[test]
fn the_run_ends_with_its_notification_and_what_never_reported_is_stopped() {
    let folder = Folder::new("end");
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    append(&folder.session(), &rows(vec![notice("w1", "failed", "2026-12-01T10:05:00Z")]));
    assert!(reader.poll().unwrap().background_changed);
    let [run] = reader.workflows().try_into().unwrap();
    assert_eq!(run.end, Some(WorkflowEnd::Failed));
    assert_eq!(run.end_ms.unwrap() - run.start_ms.unwrap(), 300_000);
    let agent_states: Vec<_> = run.agents().map(|a| a.state).collect();
    assert_eq!(
        agent_states,
        [AgentRun::Stopped, AgentRun::Failed, AgentRun::Done, AgentRun::Stopped, AgentRun::Stopped, AgentRun::Failed]
    );
    assert_eq!(run.active(), 0);
}

#[test]
fn a_stop_ends_a_run_as_stopped_and_a_completed_notification_as_completed() {
    let folder = Folder::new("stop");
    let mut reader = open(&folder, launch("t1", "w1", RUN, None, "2026-12-01T10:00:00Z"), LIVE);
    let stop = json!({"type":"assistant","timestamp":"2026-12-01T10:01:00Z","message":{"content":[
        {"type":"tool_use","id":"t2","name":"TaskStop","input":{"task_id":"w1"}}]}});
    let result = json!({"type":"user","timestamp":"2026-12-01T10:01:01Z",
        "toolUseResult":{"message":"Successfully stopped task: w1","task_id":"w1","task_type":"local_workflow","command":"review"},
        "message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"Successfully stopped task: w1"}]}]}});
    append(&folder.session(), &rows(vec![stop, result]));
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].end, Some(WorkflowEnd::Stopped));
    let folder = Folder::new("done");
    let mut reader = open(&folder, launch("t1", "w1", RUN, None, "2026-12-01T10:00:00Z"), LIVE);
    append(&folder.session(), &rows(vec![notice("w1", "completed", "2026-12-01T10:05:00Z")]));
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].end, Some(WorkflowEnd::Completed));
}

#[test]
fn without_an_inline_script_the_phases_come_from_the_script_file_and_then_from_the_journal() {
    let folder = Folder::new("file");
    let mut session = launch("t1", "w1", RUN, None, "2026-12-01T10:00:00Z");
    // The script file the result names.
    let script = folder.0.join("fixture-review.js");
    fs::write(&script, SCRIPT).unwrap();
    session[1]["toolUseResult"]["scriptPath"] = json!(script.to_string_lossy());
    let reader = open(&folder, session, LIVE);
    let [run] = reader.workflows().try_into().unwrap();
    assert_eq!(run.phases.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Triage", "Fix", "Verify", ""]);
    assert_eq!(run.name, "fixture-review");
    // No script at all: the journal's phase names, in the order they first appear, and the
    // result's own name and summary.
    let folder = Folder::new("journal");
    let reader = open(&folder, launch("t1", "w1", RUN, None, "2026-12-01T10:00:00Z"), LIVE);
    let [run] = reader.workflows().try_into().unwrap();
    assert_eq!(run.phases.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Triage", "Fix", ""]);
    assert_eq!((run.name.as_str(), run.description.as_str()), ("fixture-review", "Review the change"));
}

#[test]
fn a_resumed_run_is_one_row_in_its_old_folder_and_its_restarted_agents_count_once() {
    let folder = Folder::new("resumed");
    let mut session = launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z");
    session.push(notice("w1", "failed", "2026-12-01T10:30:00Z"));
    // The resume: a new task for the same run id (`resumeFromRunId`), no new folder.
    session.extend(launch("t2", "w2", RUN, Some(SCRIPT), "2026-12-01T11:00:00Z"));
    let mut reader = open(&folder, session, RESUMED);
    let [run] = reader.workflows().try_into().unwrap();
    assert_eq!((run.task_id.as_str(), run.resumed, run.end), ("w2", true, None));
    assert_eq!(run.start_ms, timestamp_ms("2026-12-01T11:00:00Z"), "its time is the resume's");
    assert_eq!(
        states(&run).into_iter().map(|(_, label, state)| (label, state)).collect::<Vec<_>>(),
        [("impl:a".into(), AgentRun::Done), ("impl:b".into(), AgentRun::Done), ("impl:c".into(), AgentRun::Running),],
        "each key once, in the order it first started, with the agent that started it last"
    );
    assert_eq!(run.agents().next().unwrap().id, "a326dcda2e39d91fc");
    // The old launch ending later does not end the resumed run.
    append(&folder.session(), &rows(vec![notice("w1", "completed", "2026-12-01T11:00:30Z")]));
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].end, None);
    append(&folder.session(), &rows(vec![notice("w2", "completed", "2026-12-01T11:05:00Z")]));
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].end, Some(WorkflowEnd::Completed));
}

#[test]
fn agent_files_are_read_only_for_a_run_that_is_watched_and_only_while_the_agent_runs() {
    let folder = Folder::new("watch");
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    let dir = folder.run(RUN);
    fs::write(dir.join(format!("agent-{ENGINE}.jsonl")), RUNNING_AGENT).unwrap();
    fs::write(dir.join(format!("agent-{ENGINE}.meta.json")), SIDECAR).unwrap();
    // Collapsed: nothing of the agent's files is read.
    reader.poll().unwrap();
    let agent = |reader: &Reader, id: &str| reader.workflows()[0].agents().find(|a| a.id == id).unwrap().clone();
    assert_eq!((agent(&reader, ENGINE).last_tool, agent(&reader, ENGINE).model), (None, Some("sonnet".into())));
    // Expanded: its model from the sidecar (the phase's is only the default) and its last call.
    assert!(reader.watch_workflows([RUN.to_owned()].into()).unwrap());
    assert!(!reader.watch_workflows([RUN.to_owned()].into()).unwrap());
    let engine = agent(&reader, ENGINE);
    assert_eq!(engine.last_tool.as_deref(), Some("unsafe"));
    assert_eq!(engine.model.as_deref(), Some("opus-5-5"));
    assert_eq!(engine.state, AgentRun::Running);
    // A new call shows on the next poll; one that is done shows its model but no call.
    append(
        &dir.join(format!("agent-{ENGINE}.jsonl")),
        &(json!({"isSidechain":true,"type":"assistant","message":{"stop_reason":"tool_use","content":[
            {"type":"tool_use","id":"toolu_three","name":"Bash","input":{"command":"cargo test"}}]}})
        .to_string()
            + "\n"),
    );
    assert!(reader.poll().unwrap().background_changed);
    assert_eq!(agent(&reader, ENGINE).last_tool.as_deref(), Some("cargo test"));
    assert_eq!(agent(&reader, HOST).last_tool, None);
    // Folded again: the call goes.
    assert!(reader.watch_workflows(BTreeSet::new()).unwrap());
    assert_eq!(agent(&reader, ENGINE).last_tool, None);
}

#[test]
fn an_agents_effort_comes_from_its_records_and_the_head_is_read_once() {
    let folder = Folder::new("effort");
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    let dir = folder.run(RUN);
    let reply = |effort: &str| {
        json!({"isSidechain":true,"type":"assistant","effort":effort,"message":{"stop_reason":"tool_use","content":[
            {"type":"tool_use","id":format!("toolu_{effort}"),"name":"Bash","input":{"command":"ls"}}]}})
        .to_string()
            + "
"
    };
    // An agent that is not followed: its effort from the head of its file, once.
    fs::write(dir.join(format!("agent-{HOST}.jsonl")), reply("medium")).unwrap();
    fs::write(dir.join(format!("agent-{ENGINE}.jsonl")), RUNNING_AGENT).unwrap();
    let agent = |reader: &Reader, id: &str| reader.workflows()[0].agents().find(|a| a.id == id).unwrap().clone();
    reader.poll().unwrap();
    assert_eq!(agent(&reader, HOST).effort, None, "nothing is read for a folded run");
    reader.watch_workflows([RUN.to_owned()].into()).unwrap();
    assert_eq!(agent(&reader, HOST).effort.as_deref(), Some("medium"));
    fs::write(dir.join(format!("agent-{HOST}.jsonl")), reply("max")).unwrap();
    reader.poll().unwrap();
    reader.watch_workflows(BTreeSet::new()).unwrap();
    reader.watch_workflows([RUN.to_owned()].into()).unwrap();
    assert_eq!(agent(&reader, HOST).effort.as_deref(), Some("medium"), "the head is read once");
    // A followed agent: each assistant record's effort through `agent_line`.
    append(&dir.join(format!("agent-{ENGINE}.jsonl")), &reply("xhigh"));
    reader.poll().unwrap();
    assert_eq!(agent(&reader, ENGINE).effort.as_deref(), Some("xhigh"));
}

#[test]
fn a_running_workflow_agent_that_gave_its_answer_while_its_own_work_runs_is_waiting() {
    let folder = Folder::new("waiting");
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    fs::write(folder.run(RUN).join(format!("agent-{VIEWS}.jsonl")), WAITING_AGENT).unwrap();
    reader.watch_workflows([RUN.to_owned()].into()).unwrap();
    let views = reader.workflows()[0].agents().find(|a| a.id == VIEWS).unwrap().clone();
    assert_eq!((views.state, views.last_tool), (AgentRun::Waiting, None));
    // The Waiting agents count with the running ones.
    assert_eq!(reader.workflows()[0].active(), 3);
    // One whose result is in is done, whatever its file says.
    let done = reader.workflows()[0].agents().find(|a| a.id == HOST).unwrap().state;
    assert_eq!(done, AgentRun::Done);
}

#[test]
fn a_workflow_agents_transcript_opens_as_a_subagent_and_a_run_without_a_folder_has_no_agents() {
    let folder = Folder::new("open");
    let reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    let file = folder.run(RUN).join(format!("agent-{ENGINE}.jsonl"));
    fs::write(&file, RUNNING_AGENT).unwrap();
    assert!(reader.knows_agent(ENGINE) && !reader.knows_agent("nobody"));
    // Only an agent whose file is on disk can be opened from its row.
    let has = |reader: &Reader, id: &str| reader.workflows()[0].agents().find(|a| a.id == id).map(|a| a.has_transcript);
    assert_eq!(has(&reader, ENGINE), Some(true));
    assert_eq!(has(&reader, HOST), Some(false), "a journal line without a file");
    let agent = reader.open_subagent(ENGINE, 4096).unwrap();
    assert!(agent.view.is_agent && agent.subagent_dir.is_none(), "an agent, not a session with its own agents");
    assert!(reader.open_subagent("a../../escape", 4096).is_err());
    assert!(reader.open_subagent(HOST, 4096).is_err(), "no file for that one");
    // The path rule, with the real layout and without it.
    let nested = |p: &str| is_agent_path(Path::new(p));
    assert!(nested("C:/p/s/subagents/agent-a1.jsonl"));
    assert!(nested("C:/p/s/subagents/workflows/wf_c19bc0dc-e95/agent-a1.jsonl"));
    assert!(!nested("C:/p/s/workflows/wf_c19bc0dc-e95/agent-a1.jsonl"));
    assert!(!nested("C:/p/s/subagents/workflows/other/agent-a1.jsonl"));
    assert!(!nested("C:/p/s/subagents/x/wf_c19bc0dc-e95/agent-a1.jsonl"));
    assert!(!nested("C:/p/s/session.jsonl"));
    assert!(valid_run("wf_c19bc0dc-e95") && !valid_run("wf_") && !valid_run("wf_../x") && !valid_run("c19bc0dc"));
    // The result names a folder that is not there: a row with no agents, and it does not break.
    let folder = Folder::new("missing");
    fs::write(folder.session(), rows(launch("t1", "w1", "wf_0000", None, "2026-12-01T10:00:00Z"))).unwrap();
    let reader = Reader::open(folder.session(), 4096).unwrap();
    let [run] = reader.workflows().try_into().unwrap();
    assert!(!run.found && run.phases.is_empty());
}

/// Every recorded script on this machine, when `CS_WORKFLOW_SCRIPTS` names the folder that holds
/// the projects (`~/.claude/projects`): all of them that have a meta read as a plain literal.
#[test]
#[ignore = "reads the recordings on this machine"]
fn every_recorded_script_head_is_a_plain_literal() {
    let Some(root) = std::env::var_os("CS_WORKFLOW_SCRIPTS") else { return };
    let (mut seen, mut plain) = (0, 0);
    for project in fs::read_dir(root).unwrap().flatten() {
        for session in fs::read_dir(project.path()).into_iter().flatten().flatten() {
            for script in fs::read_dir(session.path().join("workflows").join("scripts")).into_iter().flatten().flatten()
            {
                let text = fs::read_to_string(script.path()).unwrap_or_default();
                if text.contains("export const meta") {
                    seen += 1;
                    let meta = parse_meta(&text);
                    if meta.as_ref().is_some_and(|m| m.name.is_some() && !m.phases.is_empty()) {
                        plain += 1;
                    } else {
                        eprintln!("not read: {}", script.path().display());
                    }
                }
            }
        }
    }
    eprintln!("{plain} of {seen} script heads read");
    assert_eq!(plain, seen);
}

/// Every recorded session on this machine that launched a workflow: its runs are found, and the
/// states add up to what the journals hold.
#[test]
#[ignore = "reads the recordings on this machine"]
fn every_recorded_run_is_found_and_read() {
    let Some(root) = std::env::var_os("CS_WORKFLOW_SCRIPTS") else { return };
    let (mut runs, mut found, mut resumed, mut agents) = (0, 0, 0, 0);
    let mut by_end = BTreeMap::<String, usize>::new();
    for project in fs::read_dir(root).unwrap().flatten() {
        for session in fs::read_dir(project.path()).into_iter().flatten().flatten() {
            let path = session.path();
            if path.extension().is_none_or(|e| e != "jsonl") || !path.with_extension("").join("subagents").is_dir() {
                continue;
            }
            let Ok(reader) = Reader::open(&path, 64 * 1024 * 1024) else { continue };
            for run in reader.workflows() {
                runs += 1;
                found += usize::from(run.found);
                resumed += usize::from(run.resumed);
                agents += run.agents().count();
                *by_end.entry(format!("{:?}", run.end)).or_default() += 1;
                assert!(run.found || run.end.is_some(), "a live run without a folder: {}", run.run_id);
            }
        }
    }
    eprintln!("{runs} runs, {found} with a folder, {resumed} resumed, {agents} agents, ends {by_end:?}");
}

#[test]
fn a_run_that_ended_and_was_read_to_its_end_is_not_polled_until_it_is_resumed() {
    let folder = Folder::new("settled");
    let at = LIVE.find("triage:host").unwrap();
    let (head, tail) = LIVE.split_at(at);
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), head);
    append(&folder.session(), &rows(vec![notice("w1", "completed", "2026-12-01T10:05:00Z")]));
    reader.poll().unwrap();
    reader.poll().unwrap();
    append(&folder.run(RUN).join("journal.jsonl"), tail);
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].agents().count(), 2, "an ended run's journal is not read again");
    // A resume is a new launch without an end: the journal is followed again.
    append(&folder.session(), &rows(launch("t2", "w2", RUN, Some(SCRIPT), "2026-12-01T11:00:00Z")));
    reader.poll().unwrap();
    assert_eq!(reader.workflows()[0].agents().count(), 6);
}

#[test]
fn an_ended_run_with_no_folder_is_looked_for_once() {
    let folder = Folder::new("gone");
    fs::write(folder.session(), rows(launch("t1", "w1", "wf_0000", None, "2026-12-01T10:00:00Z"))).unwrap();
    append(&folder.session(), &rows(vec![notice("w1", "completed", "2026-12-01T10:05:00Z")]));
    let mut reader = Reader::open(folder.session(), 4096).unwrap();
    reader.poll().unwrap();
    // The folder turns up later: the run is over and was settled, so it is not read.
    fs::create_dir_all(folder.run("wf_0000")).unwrap();
    fs::write(folder.run("wf_0000").join("journal.jsonl"), LIVE).unwrap();
    reader.poll().unwrap();
    assert!(!reader.workflows()[0].found);
}

/// Records of ordinary conversation, `bytes` long or a little more, to push a launch out of the
/// first read.
fn filler(bytes: usize) -> Vec<Value> {
    let text = "Working on it. ".repeat(60);
    (0..bytes / text.len() + 1)
        .map(|i| {
            json!({"type":"assistant","timestamp":"2026-12-01T23:30:00.000Z","uuid":format!("f{i}"),
                "message":{"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}})
        })
        .collect()
}

#[test]
fn a_run_launched_before_the_first_read_keeps_its_row_and_its_end() {
    // The s46 case (owner, 2026-12-02): launched 790 KB before the end of a 10 MB transcript, still
    // running, gone from the Agents page once the tab was read afresh from its last 256 KB.
    let folder = Folder::new("before-tail");
    let mut session = launch("toolu_wf", "w45bj218p", RUN, Some(SCRIPT), "2026-12-01T20:18:00.000Z");
    session.extend(filler(400 * 1024));
    let reader = open_with_chunk(&folder, session.clone(), LIVE, 256 * 1024);
    assert!(reader.tail.has_earlier(), "the launch is before the first read");
    let runs = reader.workflows();
    assert_eq!(runs.len(), 1, "the run keeps its row");
    assert_eq!(runs[0].run_id, RUN);
    assert_eq!(runs[0].name, "fixture-review");
    assert_eq!(runs[0].end, None, "nothing ended it");
    assert!(runs[0].found, "its folder is read");
    assert!(reader.items().all(|(id, _)| id.offset >= reader.tail.head()), "no item from before the tail");
    // Its end notice, also before the tail, ends it.
    let mut ended = launch("toolu_wf", "w45bj218p", RUN, Some(SCRIPT), "2026-12-01T20:18:00.000Z");
    ended.push(notice("w45bj218p", "completed", "2026-12-01T21:00:00.000Z"));
    ended.extend(filler(400 * 1024));
    let folder = Folder::new("before-tail-ended");
    let reader = open_with_chunk(&folder, ended, LIVE, 256 * 1024);
    assert_eq!(reader.workflows()[0].end, Some(WorkflowEnd::Completed));
    // Paging the history in finds the same run, once.
    let folder = Folder::new("before-tail-paged");
    let mut reader = open_with_chunk(&folder, session, LIVE, 256 * 1024);
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    let runs = reader.workflows();
    assert_eq!((runs.len(), runs[0].end, runs[0].resumed), (1, None, false));
}

/// Review of f21d7a2: the window gets the tail first and the head scan's runs after it, and a
/// replaced transcript is scanned again.
#[test]
fn the_tail_comes_first_and_a_replaced_file_is_scanned_again() {
    let folder = Folder::new("tail-first");
    let mut session = launch("toolu_wf", "w45bj218p", RUN, Some(SCRIPT), "2026-12-01T20:18:00.000Z");
    session.extend(filler(400 * 1024));
    fs::write(folder.session(), rows(session.clone())).unwrap();
    fs::write(folder.run(RUN).join("journal.jsonl"), LIVE).unwrap();
    let mut reader = Reader::open_tail_first(folder.session(), 256 * 1024, 256 * 1024).unwrap();
    assert!(reader.head_pending());
    assert!(reader.workflows().is_empty(), "the tail alone has no launch");
    assert!(reader.scan_head_pending().unwrap().background_changed);
    assert!(!reader.head_pending());
    assert_eq!(reader.workflows().len(), 1);
    assert!(!reader.scan_head_pending().unwrap().background_changed, "once");
    // The file is replaced by a shorter one: a reset reads its tail and scans its head again.
    let mut shorter = launch("toolu_wf2", "w2", "wf_d00d0000-001", None, "2026-12-01T21:00:00.000Z");
    shorter.extend(filler(300 * 1024));
    fs::write(folder.session(), rows(shorter)).unwrap();
    assert!(reader.poll().unwrap().reset);
    assert!(reader.head_pending());
    reader.scan_head_pending().unwrap();
    assert_eq!(reader.workflows().iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(), ["wf_d00d0000-001"]);
}

fn open_with_chunk(folder: &Folder, session: Vec<Value>, journal: &str, chunk: usize) -> Reader {
    fs::write(folder.session(), rows(session)).unwrap();
    fs::write(folder.run(RUN).join("journal.jsonl"), journal).unwrap();
    Reader::open(folder.session(), chunk).unwrap()
}

/// The time to open a recorded session from its last 256 KB, the history before it scanned for
/// background work, when `CS_TRANSCRIPT` names one; prints its runs.
#[test]
#[ignore = "reads a recording on this machine"]
fn opening_a_recorded_session_with_its_head_scanned() {
    let Some(path) = std::env::var_os("CS_TRANSCRIPT") else { return };
    let start = std::time::Instant::now();
    let reader = Reader::open(&path, 256 * 1024).unwrap();
    eprintln!("opened in {:?}, {} bytes before the tail", start.elapsed(), reader.tail.head());
    for run in reader.workflows() {
        eprintln!("{} {} {:?} found={}", run.run_id, run.name, run.end, run.found);
    }
}

#[test]
fn a_run_with_no_end_whose_folder_stays_unwritten_for_two_minutes_has_stalled() {
    use std::time::{Duration, SystemTime};
    let folder = Folder::new("stall");
    let mut reader = open(&folder, launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"), LIVE);
    let journal = folder.run(RUN).join("journal.jsonl");
    let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    fs::OpenOptions::new().write(true).open(&journal).unwrap().set_modified(written).unwrap();
    reader.poll().unwrap();
    let at = |secs: u64| reader.workflows_at(written + Duration::from_secs(secs)).remove(0).stalled;
    assert!(!at(0) && !at(119), "written within two minutes: running");
    assert!(at(120) && at(3600), "quiet for two minutes: taken as over");
    // An agent's transcript written later keeps the run live.
    let agent = folder.run(RUN).join(format!("agent-{ENGINE}.jsonl"));
    fs::write(&agent, RUNNING_AGENT).unwrap();
    fs::OpenOptions::new().write(true).open(&agent).unwrap().set_modified(written + Duration::from_secs(100)).unwrap();
    reader.poll().unwrap();
    let at = |secs: u64| reader.workflows_at(written + Duration::from_secs(secs)).remove(0).stalled;
    assert!(!at(220), "the agent's tool call is open: a long command writes nothing");
    assert!(at(100 + 1800), "a call open half an hour: taken as over");
    // Once its result is written, two quiet minutes again.
    let mut text = fs::read_to_string(&agent).unwrap();
    text.push_str("{\"isSidechain\":true,\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_two\",\"content\":\"\"}]}}\n");
    fs::write(&agent, text).unwrap();
    fs::OpenOptions::new().write(true).open(&agent).unwrap().set_modified(written + Duration::from_secs(100)).unwrap();
    reader.poll().unwrap();
    let at = |secs: u64| reader.workflows_at(written + Duration::from_secs(secs)).remove(0).stalled;
    assert!(!at(200) && at(220), "the newest write in the folder counts");
    // A run with its end is over, not stalled.
    append(&folder.session(), &rows(vec![notice("w1", "completed", "2026-12-01T10:05:00Z")]));
    reader.poll().unwrap();
    let [run] = reader.workflows_at(written + Duration::from_secs(3600)).try_into().unwrap();
    assert!(run.end.is_some() && !run.stalled);
}

#[test]
fn a_run_whose_folder_was_never_found_is_not_stalled() {
    let folder = Folder::new("stall-nofolder");
    fs::write(folder.session(), rows(launch("t1", "w1", RUN, Some(SCRIPT), "2026-12-01T10:00:00Z"))).unwrap();
    let reader = Reader::open(folder.session(), 1024 * 1024).unwrap();
    let far = std::time::SystemTime::now() + std::time::Duration::from_secs(86_400);
    let [run] = reader.workflows_at(far).try_into().unwrap();
    assert!(!run.found && !run.stalled);
}
