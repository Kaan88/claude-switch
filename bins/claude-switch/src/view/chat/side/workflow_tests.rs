//! Workflow rows: what they say, what their targets name, and what a press does. The runs are real
//! files (a session with `Workflow` calls and run folders with journals and agent transcripts),
//! read by the model's own worker, so the rows are the ones Chat paints; the pictures
//! (`chat/shots.rs`) use the same files.

use std::fs;
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::workflows::{RunState, agent_hash, agent_mark, run_state};
use super::*;
use crate::state::Target;
use crate::view::agent_status::Parent;
use crate::view::chat::Control;
use crate::view::model::Source;
use claude_switch_core::transcript::{AgentRun, Subagent, TaskStatus, WorkflowEnd, WorkflowRun};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::theme::DARK;

const TAB: u64 = 7;

pub(in crate::view) const RUNNING: &str = "wf_aaaa1111-001";
pub(in crate::view) const AUDIT: &str = "wf_bbbb2222-002";
pub(in crate::view) const FLAKES: &str = "wf_cccc3333-003";
/// The agent of the running run that is at work with a call in its file.
pub(in crate::view) const IME: &str = concat!("a100000000000000", "3");

fn agent_id(group: u8, n: u8) -> String {
    format!("a{group}00000000000000{n}")
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

fn iso(ms: i64) -> String {
    let at = ms / 1000;
    let minute = mdshared_app::fmt::date_time(at, 0).replace(' ', "T");
    format!("{minute}:{:02}Z", at.rem_euclid(60))
}

fn script(name: &str, description: &str, phases: &str) -> String {
    format!(
        "export const meta = {{\n  name: '{name}',\n  description: '{description}',\n  phases: [{phases}],\n}}\nphase('x')\n"
    )
}

fn started(label: &str, phase: &str, id: &str) -> Value {
    json!({"type":"started","key":format!("v2:{label}"),"agentId":id,"label":label,"phase":phase})
}

fn done(label: &str, id: &str) -> Value {
    json!({"type":"result","key":format!("v2:{label}"),"agentId":id,"result":"ok"})
}

fn failed(label: &str, id: &str) -> Value {
    json!({"type":"failed","key":format!("v2:{label}"),"agentId":id})
}

fn lines(values: &[Value]) -> String {
    values.iter().map(|v| v.to_string() + "\n").collect()
}

/// Three runs in the demo session: one running (two phases at work, one agent failed, one phase
/// still to come), one completed, one failed with an agent that never reported. The running run's
/// agents that are at work have files, with a call in them.
pub(in crate::view) fn write_demo_runs(demo: &crate::demo::Transcript) {
    let now = now_ms();
    let dir = demo.path().with_extension("").join("subagents").join("workflows");
    let mut session = fs::OpenOptions::new().append(true).open(demo.path()).unwrap();
    let launch = |session: &mut fs::File,
                  tool: &str,
                  task: &str,
                  run: &str,
                  name: &str,
                  description: &str,
                  phases: &str,
                  ago: i64| {
        let at = iso(now - ago);
        let input = json!({"script": script(name, description, phases)});
        let call = json!({"type":"assistant","timestamp":at,"message":{"role":"assistant","content":[
            {"type":"tool_use","id":tool,"name":"Workflow","input":input}]}});
        let result = json!({"type":"user","timestamp":at,
            "toolUseResult":{"status":"async_launched","taskId":task,"taskType":"local_workflow","workflowName":name,
                "runId":run,"summary":description},
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tool,"content":[
                {"type":"text","text":format!("Workflow launched in background. Task ID: {task}")}]}]}});
        writeln!(session, "{call}\n{result}").unwrap();
    };
    let ended = |session: &mut fs::File, task: &str, status: &str, ago: i64| {
        let note = json!({"type":"user","timestamp":iso(now - ago),"turnOrigin":"task_notification",
            "origin":{"kind":"task-notification"},"message":{"role":"user","content":format!(
                "<task-notification>\n<task-id>{task}</task-id>\n<status>{status}</status>\n<summary>Dynamic workflow {status}</summary>\n</task-notification>")}});
        writeln!(session, "{note}").unwrap();
    };
    launch(
        &mut session,
        "wf1",
        "w1running",
        RUNNING,
        "v27-shell-settings",
        "Build the shell settings page, then review and verify it",
        "{ title: 'Build', detail: 'one agent per page', model: 'sonnet' }, { title: 'Review' }, { title: 'Verify' }",
        724_000,
    );
    launch(
        &mut session,
        "wf2",
        "w2audit",
        AUDIT,
        "public-repo-audit",
        "Audit the full history for anything that must not become public",
        "{ title: 'Scan' }, { title: 'Critic' }",
        3_600_000,
    );
    ended(&mut session, "w2audit", "completed", 3_600_000 - 842_000);
    launch(
        &mut session,
        "wf3",
        "w3flakes",
        FLAKES,
        "linux-e2e-flakes",
        "Find the root cause of two intermittent Linux CI failures",
        "{ title: 'Investigate' }, { title: 'Verify' }",
        2_000_000,
    );
    ended(&mut session, "w3flakes", "failed", 2_000_000 - 300_000);
    let make = |run: &str, journal: String| {
        let folder = dir.join(run);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("journal.jsonl"), journal).unwrap();
        folder
    };
    let a = |n: u8| agent_id(1, n);
    let running = make(
        RUNNING,
        lines(&[
            json!({"type":"launched"}),
            started("build:cal", "Build", &a(1)),
            started("build:rail", "Build", &a(2)),
            started("build:ime", "Build", &a(3)),
            started("build:tray", "Build", &a(4)),
            done("build:cal", &a(1)),
            done("build:rail", &a(2)),
            failed("build:tray", &a(4)),
            started("review:cal", "Review", &a(5)),
            started("review:rail", "Review", &a(6)),
        ]),
    );
    for (n, call) in [(3, "cargo test -p claude-switch side::"), (5, "git diff --stat"), (6, "src/view/chat/side.rs")] {
        let tool = if n == 6 { "Read" } else { "Bash" };
        let input = if n == 6 { json!({"file_path": call}) } else { json!({"command": call}) };
        let line = json!({"isSidechain":true,"type":"assistant","timestamp":iso(now - 4_000),
            "message":{"role":"assistant","stop_reason":"tool_use","content":[
                {"type":"tool_use","id":format!("t{n}"),"name":tool,"input":input}]}});
        fs::write(running.join(format!("agent-{}.jsonl", a(n))), line.to_string() + "\n").unwrap();
        let model = if n == 3 { json!({"model":"sonnet"}) } else { json!({"pickedEffortModel":"claude-opus-5-5"}) };
        fs::write(running.join(format!("agent-{}.meta.json", a(n))), model.to_string()).unwrap();
    }
    let b = |n: u8| agent_id(2, n);
    make(
        AUDIT,
        lines(&[
            json!({"type":"launched"}),
            started("scan:secrets", "Scan", &b(1)),
            started("scan:personal", "Scan", &b(2)),
            started("scan:infra", "Scan", &b(3)),
            started("critic", "Critic", &b(4)),
            done("scan:secrets", &b(1)),
            done("scan:personal", &b(2)),
            done("scan:infra", &b(3)),
            done("critic", &b(4)),
        ]),
    );
    let c = |n: u8| agent_id(3, n);
    make(
        FLAKES,
        lines(&[
            json!({"type":"launched"}),
            started("trace:one", "Investigate", &c(1)),
            started("trace:two", "Investigate", &c(2)),
            started("trace:three", "Investigate", &c(3)),
            done("trace:one", &c(1)),
            done("trace:two", &c(2)),
            failed("trace:three", &c(3)),
            started("trace:four", "Investigate", &c(4)),
        ]),
    );
}

/// A model reading the demo session through its own worker, until the runs are in.
fn model_of(demo: &crate::demo::Transcript) -> Model {
    let (wake, events) = std::sync::mpsc::channel();
    let mut model = Model::new(Source::File(demo.path().into()), demo.cwd().into(), move || {
        let _ = wake.send(());
    });
    model.poll();
    events.recv_timeout(Duration::from_secs(5)).expect("the transcript was read");
    assert!(model.collect());
    model
}

fn settle(model: &mut Model, mut done: impl FnMut(&Model) -> bool) {
    for _ in 0..100 {
        if done(model) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
        model.poll();
        model.collect();
    }
    panic!("the worker did not deliver");
}

fn demo() -> crate::demo::Transcript {
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    write_demo_runs(&demo);
    demo
}

fn draw(details: &mut Details, model: &Model, side: Side, sections: bool, h: u32) -> Vec<(Rect, Target)> {
    let (w, h) = (300u32, h);
    let (mut bmp, mut gfx) = (Bitmap::new(w, h), Gfx::new());
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let area = Rect::new(0.0, 0.0, w as f32, h as f32);
    let cwd = std::path::Path::new(".");
    let frame = Frame { sections, ..Frame::page(TAB, area, side, model, cwd, None) };
    details.draw(&mut p, &DARK, frame)
}

fn run<'a>(model: &'a Model, id: &str) -> &'a WorkflowRun {
    model.workflows.iter().find(|r| r.run_id == id).unwrap_or_else(|| panic!("run {id}"))
}

fn flow(model: &Model, id: &str, part: Part) -> Hit {
    Hit::flow(model, TAB, Side::Agents, run(model, id).at, part)
}

fn has(hits: &[(Rect, Target)], hit: Hit) -> bool {
    hits.iter().any(|(_, t)| *t == Target::Chat(Control::Detail(hit)))
}

#[test]
fn runs_are_one_row_each_with_their_state_time_and_counts_and_no_agent_of_theirs_is_an_ordinary_one() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    assert!(model.agents.is_empty(), "a workflow's agents are in its row and nowhere else");
    // Running first, then the newest first.
    let order: Vec<_> = model.workflows.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(order, [RUNNING, FLAKES, AUDIT]);
    let running = run(&model, RUNNING);
    assert_eq!(run_state(&model, running), RunState::Running);
    assert_eq!(run_state(&model, run(&model, AUDIT)), RunState::Completed);
    assert_eq!(run_state(&model, run(&model, FLAKES)), RunState::Failed);
    assert_eq!(running.phases.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Build", "Review", "Verify"]);
    assert_eq!(
        (running.active(), running.count(AgentRun::Done), running.count(AgentRun::Failed)),
        (3, 2, 1),
        "3 running, 2 of 6 done, 1 failed"
    );
    assert_eq!(super::workflows::counts_text(running, RunState::Running), "3 running · 2 of 6 done · 1 failed");
    assert_eq!(super::workflows::counts_text(run(&model, AUDIT), RunState::Completed), "4 of 4 done");
    // The run that failed has an agent that never reported: stopped, and the run's end is the notice's.
    let flakes = run(&model, FLAKES);
    assert_eq!(flakes.end, Some(WorkflowEnd::Failed));
    assert_eq!(super::workflows::counts_text(flakes, RunState::Failed), "2 of 4 done · 1 failed · 1 stopped");
    let mut details = Details::default();
    let hits = draw(&mut details, &model, Side::Agents, false, 520);
    for id in [RUNNING, AUDIT, FLAKES] {
        assert!(has(&hits, flow(&model, id, Part::Expand)), "{id} has a row that expands");
    }
    assert!(!has(&hits, flow(&model, RUNNING, Part::WfAgent(agent_hash(IME)))), "collapsed: no agent rows");
    assert!(details.visible_workflows.is_empty());
}

#[test]
fn a_row_expands_into_its_phases_and_agents_and_each_agent_opens_its_transcript() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let mut details = Details::default();
    details.refresh(&model, std::path::Path::new("."), Side::Agents);
    let action =
        |details: &Details, model: &Model, part| details.action(model, TAB, Side::Agents, flow(model, RUNNING, part));
    let Some(Action::Expand(key)) = action(&details, &model, Part::Expand) else { panic!("expected a disclosure") };
    assert_eq!(key, Key::Workflow(RUNNING.into()));
    assert_eq!(action(&details, &model, Part::WfAgent(agent_hash(IME))), None, "an agent opens from an open row");
    assert!(action(&details, &model, Part::Call).is_none(), "its call can be shown from an open row only");
    details.toggle(key);
    let hits = draw(&mut details, &model, Side::Agents, false, 900);
    assert_eq!(details.visible_workflows, [RUNNING], "only the open run has its agents read");
    for agent in run(&model, RUNNING).agents() {
        let hit = flow(&model, RUNNING, Part::WfAgent(agent_hash(&agent.id)));
        assert!(has(&hits, hit), "{} has a row", agent.label);
        // Only an agent with a file of its own opens; the others have nothing to show.
        let opens = agent.has_transcript.then(|| Action::AgentTranscript(agent.id.clone()));
        assert_eq!(details.action(&model, TAB, Side::Agents, hit), opens);
    }
    assert!(has(&hits, flow(&model, RUNNING, Part::Call)), "its call can be shown");
    assert_eq!(action(&details, &model, Part::Call), run(&model, RUNNING).call.map(Action::Jump));
    let files: Vec<_> = run(&model, RUNNING).agents().map(|a| a.has_transcript).collect();
    assert!(files.contains(&true) && files.contains(&false), "the demo has agents with and without a file");
    // In an agent's view the call (an item of the main transcript) cannot be shown.
    model.agent = Some(IME.into());
    assert!(action(&details, &model, Part::Call).is_none(), "no jump from inside an agent");
    model.agent = None;
    // The other rows stay closed.
    assert!(!has(&hits, flow(&model, AUDIT, Part::Call)));
}

#[test]
fn the_expanded_running_agents_show_their_model_and_last_call_once_the_worker_has_read_them() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    assert!(run(&model, RUNNING).agents().all(|a| a.last_tool.is_none() && a.model.is_none() || a.model.is_some()));
    assert_eq!(run(&model, RUNNING).agents().find(|a| a.id == IME).unwrap().last_tool, None);
    model.watch_workflows([RUNNING.to_owned()].into());
    settle(&mut model, |m| run(m, RUNNING).agents().find(|a| a.id == IME).unwrap().last_tool.is_some());
    let ime = run(&model, RUNNING).agents().find(|a| a.id == IME).unwrap().clone();
    assert_eq!(ime.last_tool.as_deref(), Some("cargo test -p claude-switch side::"));
    assert_eq!(ime.model.as_deref(), Some("sonnet"));
    let review = run(&model, RUNNING).agents().find(|a| a.label == "review:cal").unwrap();
    assert_eq!(review.model.as_deref(), Some("opus-5-5"));
    // Closed again: the calls are let go.
    model.watch_workflows(Default::default());
    settle(&mut model, |m| run(m, RUNNING).agents().all(|a| a.last_tool.is_none()));
}

#[test]
fn a_runs_targets_name_the_run_and_the_agent_not_a_place_in_the_list() {
    // Review of 2026-12-01, F51: an index past the agents moves with every new order. A run's
    // press stays good while the runs start and end, and goes stale only with its run.
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let (audit, hash) = (flow(&model, AUDIT, Part::Expand), agent_hash(&agent_id(2, 4)));
    let agent = flow(&model, AUDIT, Part::WfAgent(hash));
    assert!(audit.current(&model) && agent.current(&model));
    model.revision += 1;
    model.workflows.reverse();
    assert!(audit.current(&model) && agent.current(&model), "reordered and repainted: still that run");
    let mut details = Details::default();
    details.refresh(&model, std::path::Path::new("."), Side::Agents);
    details.toggle(Key::Workflow(AUDIT.into()));
    assert!(details.action(&model, TAB, Side::Agents, audit).is_some());
    model.workflows.retain(|r| r.run_id != AUDIT);
    assert!(!audit.current(&model) && !agent.current(&model), "its run is gone");
    assert_eq!(details.action(&model, TAB, Side::Agents, audit), None);
    // An MCP task's index is still the agents' plus its own place: the runs take none of it.
    model.agents = vec![Subagent { id: "a".into(), ..Default::default() }];
    model.recount();
    let mcp = Hit::new(&model, TAB, Side::Agents, 1, Part::Open);
    assert_eq!(details.action(&model, TAB, Side::Agents, mcp), None, "no MCP task here");
}

#[test]
fn a_failed_run_of_the_running_claude_code_leads_to_its_list_of_runs() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let start = run(&model, FLAKES).start_ms.unwrap();
    model.set_agent_parent(Parent::Running(start - 1));
    let mut details = Details { panels: true, ..Default::default() };
    details.refresh(&model, std::path::Path::new("."), Side::Agents);
    for id in [RUNNING, AUDIT, FLAKES] {
        details.toggle(Key::Workflow(id.into()));
    }
    let offered = |details: &mut Details, model: &Model, id: &str| {
        let hit = flow(model, id, Part::Resume);
        let drawn = has(&draw(details, model, Side::Agents, false, 1200), hit);
        let action = details.action(model, TAB, Side::Agents, hit);
        assert_eq!(drawn, action.is_some(), "{id}: drawn as it acts");
        assert!(action.is_none_or(|action| action == Action::Command("/workflows")));
        drawn
    };
    assert!(offered(&mut details, &model, FLAKES));
    assert!(!offered(&mut details, &model, RUNNING) && !offered(&mut details, &model, AUDIT));
    assert!(Details::tip(&model, flow(&model, FLAKES, Part::Resume)).unwrap().contains("press p"));
    // Not where no terminal of this Claude Code can show the list.
    details.panels = false;
    assert!(!offered(&mut details, &model, FLAKES));
    details.panels = true;
    for parent in [Parent::Exited, Parent::Unverified, Parent::Running(start + 1)] {
        model.set_agent_parent(parent);
        assert!(!offered(&mut details, &model, FLAKES), "{parent:?}");
    }
}

#[test]
fn when_nobody_is_running_it_any_more_a_run_without_an_end_reads_unknown_and_its_agents_a_question_mark() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let running = run(&model, RUNNING).clone();
    assert!(model.workflow_running(&running));
    model.set_agent_parent(Parent::Exited);
    assert!(!model.workflow_running(&running));
    assert_eq!(run_state(&model, &running), RunState::Unknown);
    assert_eq!(agent_mark(AgentRun::Running, RunState::Unknown), ("?", "Unknown"));
    // The words say the same as the marks: nobody is running them.
    let words = super::workflows::counts_text(&running, RunState::Unknown);
    assert!(words.starts_with("3 unknown") && !words.contains("running"), "{words}");
    let phase = running.phases.iter().find(|p| p.active() > 0).unwrap();
    assert!(!super::workflows::phase_note(phase, RunState::Unknown).contains("running"));
    model.select_agent(Some(IME));
    settle(&mut model, |m| m.agent.as_deref() == Some(IME));
    let (_, mark, word, active) = agent_header(&model, IME).unwrap();
    assert_eq!((mark, word, active), ("?", "Unknown", false), "no accent for a run nobody runs");
    model.select_agent(None);
    assert_eq!(agent_mark(AgentRun::Done, RunState::Unknown), ("✓", "Done"), "a result is a result");
    // A launch from before this process started is no longer running either.
    let start = running.start_ms.unwrap();
    model.set_agent_parent(Parent::Running(start + 1));
    assert_eq!(run_state(&model, &running), RunState::Unknown);
    model.set_agent_parent(Parent::Running(start - 1));
    assert_eq!(run_state(&model, &running), RunState::Running);
    // A recorded end stands whatever the process does.
    assert_eq!(run_state(&model, run(&model, AUDIT)), RunState::Completed);
}

#[test]
fn a_workflow_agents_waiting_state_has_its_own_mark_and_counts_with_the_running() {
    assert_eq!(agent_mark(AgentRun::Waiting, RunState::Running), ("◐", "Waiting"));
    assert_eq!(agent_mark(AgentRun::Stopped, RunState::Failed), ("■", "Stopped"));
    assert_eq!(agent_mark(AgentRun::Failed, RunState::Running), ("■", "Failed"));
}

#[test]
fn chats_background_section_counts_the_runs_and_the_agents_page_and_tabs_count_them_too() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let mut details = Details::default();
    assert!(details.wants_panel(&model, demo.cwd()), "runs alone open the panel");
    assert_eq!(details.first_side(&model), Some(Side::Tasks), "the showcase's plan comes first");
    model.tasks.clear();
    assert_eq!(details.first_side(&model), Some(Side::Agents));
    // Panel: one Background section (1 of 3 runs is running), with the runs in it.
    let hits = draw(&mut details, &model, Side::Agents, true, 700);
    assert!(has(&hits, flow(&model, RUNNING, Part::Expand)));
    assert!(hits.iter().any(|(_, t)| matches!(t, Target::Chat(Control::Detail(h)) if h.part == Part::Fold)));
    // A tooltip says why an agent reads as it does.
    details.toggle(Key::Workflow(RUNNING.into()));
    let tip = Details::tip(&model, flow(&model, RUNNING, Part::WfAgent(agent_hash(&agent_id(1, 4))))).unwrap();
    assert_eq!(tip, "Failed. The journal says it failed (it does not say why).");
    let tip = Details::tip(&model, flow(&model, RUNNING, Part::WfAgent(agent_hash(IME)))).unwrap();
    assert_eq!(tip, "Running. The journal has its start and no result yet.");
}

#[test]
fn an_agent_of_a_run_opens_in_the_subagent_view_with_its_label_and_state_in_the_header() {
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let (label, mark, word, active) = agent_header(&model, IME).expect("the run's agent");
    assert_eq!((label.as_str(), mark, word, active), ("build:ime", "◉", "Running", true));
    assert_eq!(agent_header(&model, "nobody"), None);
    model.select_agent(Some(IME));
    settle(&mut model, |m| m.agent.as_deref() == Some(IME));
    assert!(!model.items.is_empty(), "its own transcript is the conversation shown");
    // The child reader has no runs of its own: the rows and the header stay.
    assert_eq!(model.workflows.len(), 3, "the runs stay while an agent is viewed");
    assert_eq!(agent_header(&model, IME).map(|h| h.0), Some("build:ime".to_owned()));
    // Going back leaves the runs where they were.
    model.select_agent(None);
    settle(&mut model, |m| m.agent.is_none() && m.workflows.len() == 3);
}

#[test]
fn replacing_a_model_at_the_same_revision_rebuilds_the_cards_and_their_hits() {
    use claude_switch_core::transcript::McpStatus;
    let old_demo = demo();
    let mut old = model_of(&old_demo);
    settle(&mut old, |m| m.workflows.len() == 3);
    old.agents.push(Subagent { id: "previous".into(), ..Default::default() });
    old.mcp_tasks.push(super::tests::mcp_task(88, "build", McpStatus::Running, None));
    old.recount();

    let new_demo = crate::demo::Transcript::new().unwrap();
    let mut new =
        Model::after(Source::File(new_demo.path().into()), new_demo.cwd().into(), old.generation, false, || {});
    settle(&mut new, |m| m.loaded);
    assert_ne!(old.generation, new.generation);
    assert!(!new.agents.is_empty() && new.workflows.is_empty() && new.mcp_tasks.is_empty());
    old.revision = new.revision;
    let mut details = Details::default();
    let previous = draw(&mut details, &old, Side::Agents, false, 1200);
    assert!(has(&previous, flow(&old, RUNNING, Part::Expand)));
    // Missing model rows must not paint or create targets, even with the old cache still in place.
    old.agents.clear();
    old.mcp_tasks.clear();
    old.workflows.clear();
    old.recount();
    let empty = draw(&mut details, &old, Side::Agents, false, 1200);
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].1, Target::OtherJobs);
    // Exercise the cache's own key, even if Details has already adopted the new generation.
    details.generation = Some(new.generation);
    let current = draw(&mut details, &new, Side::Agents, false, 1200);
    assert_eq!(current.len(), new.agents.len() + 1);
    assert_eq!(current.last().unwrap().1, Target::OtherJobs);
    for (i, agent) in new.agents.iter().enumerate() {
        let hit = Hit::new(&new, TAB, Side::Agents, i, Part::Open);
        assert!(has(&current, hit));
        assert_eq!(details.action(&new, TAB, Side::Agents, hit), Some(Action::AgentTranscript(agent.id.clone())));
    }
}

#[test]
fn running_cards_sort_first_then_newest_start() {
    use claude_switch_core::transcript::{AgentEnd, EndSource};
    let demo = demo();
    let mut model = model_of(&demo);
    settle(&mut model, |m| m.workflows.len() == 3);
    let agents_badge = |m: &Model| Side::Agents.tab(m, None).1.unwrap().text();
    assert!(run(&model, RUNNING).active() > 1);
    assert_eq!(agents_badge(&model), "1 / 3", "only the workflow itself counts toward the badge");
    model.agents = vec![
        Subagent {
            id: "busy".into(),
            started_at: Some(iso(now_ms() - 900_000)),
            description: Some("Busy".into()),
            ..Default::default()
        },
        Subagent {
            id: "done".into(),
            started_at: Some(iso(now_ms() - 2_500_000)),
            description: Some("Done".into()),
            end: Some((AgentEnd::Finished, EndSource::Notification)),
            ..Default::default()
        },
    ];
    use claude_switch_core::transcript::McpStatus;
    let mut task = super::tests::mcp_task(88, "build", McpStatus::Running, None);
    task.start_ms = Some(now_ms() - 800_000);
    model.mcp_tasks.push(task);
    model.recount();
    assert_eq!(agents_badge(&model), "2 / 6");
    model.set_listed([("busy".into(), crate::view::agent_status::Listed::Running)].into());
    assert_eq!(agents_badge(&model), "3 / 6", "the running agent, workflow and MCP cards");
    model.revision += 1;
    let mut details = Details::default();
    let hits = draw(&mut details, &model, Side::Agents, false, 1200);
    let y = |hit: Hit| {
        hits.iter().find(|(_, t)| *t == Target::Chat(Control::Detail(hit))).map(|(r, _)| r.y).expect("drawn")
    };
    let card = |i| y(Hit::new(&model, TAB, Side::Agents, i, Part::Open));
    let row = |id| y(flow(&model, id, Part::Expand));
    assert!(row(RUNNING) < card(2) && card(2) < card(0));
    assert!(card(0) < row(FLAKES) && row(FLAKES) < card(1) && card(1) < row(AUDIT));

    let tied = run(&model, RUNNING).start_ms;
    model.agents[0].started_at = tied.map(iso);
    model.mcp_tasks[0].start_ms = tied;
    use crate::view::agent_card::{Entry, entries};
    let order: Vec<_> = entries(&model).into_iter().map(|(e, _)| e).collect();
    assert!(matches!(order[..3], [Entry::Agent(0), Entry::Flow { .. }, Entry::Mcp(0)]));
    model.mcp_tasks[0].status = McpStatus::Reported;
    model.recount();
    assert_eq!(agents_badge(&model), "2 / 6");
    assert_eq!(crate::view::agent_card::mcp_status(&model.mcp_tasks[0], false).mark(), "?");
}

#[test]
fn the_last_agents_completion_in_the_transcript_clears_the_badge() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = model_of(&demo);
    let badge = |m: &Model| Side::Agents.tab(m, None).1.unwrap().text();
    let caption = |m: &Model| m.agent_status(m.agents.iter().find(|a| a.id == "caption").unwrap());
    assert!(caption(&model).active());
    assert_eq!(badge(&model), "1 / 3");

    let mut file = fs::OpenOptions::new().append(true).open(demo.path()).unwrap();
    let notice = json!({"type":"system","subtype":"task_notification","task_id":"caption","status":"completed"});
    writeln!(file, "{notice}").unwrap();
    settle(&mut model, |m| caption(m).state == crate::view::agent_status::State::Finished);
    assert_eq!(badge(&model), "3");
}

#[test]
fn task_and_shell_badges_follow_transcript_updates_while_files_and_outputs_only_show_totals() {
    let demo = crate::demo::Transcript::new_details().unwrap();
    let mut model = model_of(&demo);
    let mut details = Details::default();
    details.refresh_all(&model, demo.cwd());
    let files = details.file_count(&model);
    let badge = |side: Side, m: &Model| side.tab(m, files).1.unwrap().text();
    use crate::view::model::TaskState;
    let doing = model.tasks.iter().position(|t| t.status == TaskStatus::InProgress).unwrap();
    for (parent, state, count) in [
        (Parent::Unverified, TaskState::Inactive, "3"),
        (Parent::Running(0), TaskState::Running, "1 / 3"),
        (Parent::Exited, TaskState::Inactive, "3"),
        (Parent::Running(0), TaskState::Running, "1 / 3"),
    ] {
        model.set_agent_parent(parent);
        assert_eq!(model.task_state(&model.tasks[doing]), state);
        assert_eq!(badge(Side::Tasks, &model), count);
    }
    assert_eq!(badge(Side::Shells, &model), "1 / 3");
    assert!(files.unwrap() > 0 && !model.output_list.is_empty());
    assert_eq!(badge(Side::Files, &model), files.unwrap().to_string());
    assert_eq!(badge(Side::Outputs, &model), model.output_list.len().to_string());

    let mut file = fs::OpenOptions::new().append(true).open(demo.path()).unwrap();
    let todos: Vec<_> = model.tasks.iter().map(|t| json!({"content":t.content,"status":"completed"})).collect();
    let done = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"done","name":"TodoWrite","input":{"todos":todos}}]}});
    let exit = json!({"type":"user","message":{"content":"<task-notification><task-id>b7watch</task-id><status>completed</status><exit-code>0</exit-code></task-notification>"}});
    writeln!(file, "{done}\n{exit}").unwrap();
    settle(&mut model, |m| {
        m.tasks.iter().all(|t| t.status == TaskStatus::Completed) && m.shells.iter().all(|s| !m.shell_running(s))
    });
    assert_eq!(badge(Side::Tasks, &model), "3");
    assert_eq!(badge(Side::Shells, &model), "3");
}
