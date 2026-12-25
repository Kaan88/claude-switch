//! Workflows (docs/NATIVE-WORKFLOWS.md): the Workflow tool runs a plan in the background. Steps
//! without a model cost nothing, an agent gets a few lines of instructions and only its step's
//! tools, and only the result step's output comes back into the chat. Limits, Stop, pause, undo,
//! the tab's closing and a restart each have one outcome, checked here against the fake endpoint.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::subagents::ChildState;
use claude_switch_agent::workflows::{FlowInfo, FlowState, StepState};
use claude_switch_agent::{Answer, Config, Effort, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-agent-flow-{name}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(model: &FakeModel, dir: &Path) -> Config {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Parent prompt.".into();
    config.context_window = Some(272_000);
    config.subagent_models = vec!["haiku".into()];
    config.claude_home = None;
    config
}

fn waker() -> (claude_switch_agent::Wake, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (wake, rx)
}

/// A chat kept in memory.
fn open(model: &FakeModel, dir: &Path, change: impl FnOnce(&mut Config)) -> (Session, mpsc::Receiver<()>) {
    let (wake, rx) = waker();
    let mut config = config(model, dir);
    change(&mut config);
    (Session::open("parent", config, Conversation::empty(), wake).unwrap(), rx)
}

/// A chat with a file, as a tab has: its workflows keep their state beside it.
fn open_saved(model: &FakeModel, dir: &Path, change: impl FnOnce(&mut Config)) -> (Session, mpsc::Receiver<()>) {
    let (wake, rx) = waker();
    let mut config = config(model, dir);
    change(&mut config);
    (Session::open_file("parent", config, &dir.join("parent.jsonl"), wake).unwrap(), rx)
}

/// The call lets its run go on in the background at once.
fn no_wait(config: &mut Config) {
    config.workflow_wait = Some(Duration::ZERO);
}

fn until(s: &Session, wake: &mpsc::Receiver<()>, what: &str, done: impl Fn(&[Event], &Session) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if done(&all, s) {
            return all;
        }
        assert!(Instant::now() < deadline, "{what}: {all:?} {:?}", s.workflows());
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn idle(events: &[Event], s: &Session) -> bool {
    events.iter().any(|e| matches!(e, Event::Idle(_))) && !s.is_running()
}

/// The session told the model of a run's end by itself, and that turn is over.
fn told(events: &[Event], s: &Session) -> bool {
    let woke = events.iter().position(|e| matches!(e, Event::Woke));
    woke.is_some_and(|at| events[at..].iter().any(|e| matches!(e, Event::Idle(_)))) && !s.is_running()
}

/// What the session does in the next moments, for what must not happen in them.
fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let end = Instant::now() + Duration::from_millis(1_200);
    let mut all = Vec::new();
    while Instant::now() < end {
        all.extend(s.drain());
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
    all
}

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn said(text: &str, input: u64, output: u64) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input, output, ..Tokens::default() })
}

fn workflow(id: &str, input: Value) -> Reply {
    fake::anthropic_turn(&[], &[Call(id, "Workflow", input)], Tokens::default())
}

fn refused(status: u16, kind: &str, message: &str) -> Reply {
    Reply::status_with(
        status,
        &[("x-should-retry", "false")],
        json!({"type": "error", "error": {"type": kind, "message": message}}),
    )
}

fn is_agent(body: &Value) -> bool {
    body["system"].to_string().contains("one step of a larger job")
}

fn asked(body: &Value) -> String {
    body["messages"].to_string()
}

fn tools_of(body: &Value) -> Vec<String> {
    body["tools"].as_array().into_iter().flatten().map(|t| t["name"].as_str().unwrap().to_owned()).collect()
}

/// The chat answers from `chat` in order, and each agent of a workflow by what it was asked: the
/// agents of a step reach the endpoint in any order.
fn model(chat: Vec<Reply>, agent: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> FakeModel {
    let chat = Mutex::new(VecDeque::from(chat));
    FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            agent(&body)
        } else {
            chat.lock().unwrap().pop_front().unwrap_or_else(|| say("Nothing more."))
        }
    })
}

/// The requests so far: the chat's, and the workflows' agents'.
fn requests(model: &FakeModel) -> (Vec<Value>, Vec<Value>) {
    model.model_requests().iter().map(|r| r.json()).partition(|r| !is_agent(r))
}

/// How many agents were asked about `what`.
fn asked_about(model: &FakeModel, what: &str) -> usize {
    requests(model).1.iter().filter(|r| asked(r).contains(what)).count()
}

fn result_of(events: &[Event], call: &str) -> (String, bool) {
    events
        .iter()
        .find_map(|e| match e {
            Event::ToolResult { id, output, is_error } if id == call => Some((output.clone(), *is_error)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result of {call}: {events:?}"))
}

/// A gate for one reply: the first time it is taken the reply waits for the sender.
fn gate() -> (mpsc::Sender<()>, Mutex<Option<mpsc::Receiver<()>>>) {
    let (open, gate) = mpsc::channel();
    (open, Mutex::new(Some(gate)))
}

fn held(gate: &Mutex<Option<mpsc::Receiver<()>>>, reply: Reply) -> Reply {
    match gate.lock().unwrap().take() {
        Some(gate) => Reply::Gate(gate, Box::new(reply)),
        None => reply,
    }
}

/// One agent for each of `one`, `two`, ...: at most one at a time, so that they run in order.
fn checks(items: &[&str]) -> Value {
    json!({
        "name": "checks",
        "budget": {"parallel": 1},
        "steps": [
            {"id": "kinds", "list": items},
            {"id": "check", "agents": {"each": "kinds", "prompt": "Check {{item}}"}}
        ]
    })
}

/// The reply to a `Check <kind>` agent: `checked <kind>`.
fn checked(body: &Value) -> Reply {
    let asked = asked(body);
    let kind = asked.split("Check ").nth(1).and_then(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric()).next());
    said(&format!("checked {}", kind.unwrap_or("nothing")), 1_600, 100)
}

fn prompt_id(s: &Session, text: &str) -> String {
    use claude_switch_agent::shown::ShownKind;
    let mut prompts = s.shown().into_iter().filter(|r| matches!(&r.kind, ShownKind::Prompt(t) if t == text));
    prompts.next_back().unwrap().message_id.unwrap()
}

#[test]
fn a_workflow_runs_its_plan_and_only_its_result_comes_back() {
    let dir = scratch("plan");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
    let plan = json!({
        "name": "review",
        "steps": [
            {"id": "files", "glob": "*.rs"},
            {"id": "src", "read": "files"},
            {"id": "review", "agents": {"each": "src", "prompt": "Review this file.\n{{item}}", "model": "haiku"}},
            {"id": "high", "lines": {"from": "review", "match": "^HIGH", "sort": true}}
        ]
    });
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |body| {
        if asked(body).contains("fn a()") {
            said("HIGH a.rs:1 - wrong\nLOW a.rs:1 - style", 1_000, 50)
        } else {
            said("LOW b.rs:1 - style\nHIGH b.rs:1 - worse", 1_000, 50)
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("review the files with a workflow");
    let events = until(&s, &wake, "idle", idle);
    let (chat, agents) = requests(&model);
    assert_eq!((chat.len(), agents.len()), (2, 2), "the run ended while its call waited: no notice, no third call");
    assert!(!events.iter().any(|e| matches!(e, Event::Woke)));
    // An agent has a few lines in place of the tab's prompt, no tools, and the file already read.
    for agent in &agents {
        assert_eq!(agent["model"], "haiku");
        assert!(tools_of(agent).is_empty(), "{:?}", tools_of(agent));
        let system = agent["system"].to_string();
        assert!(!system.contains("Parent prompt.") && system.len() < 1_000, "{system}");
        assert!(asked(agent).contains("Review this file."));
    }
    assert_eq!(asked_about(&model, "fn a()"), 1);
    assert_eq!(asked_about(&model, "fn b()"), 1);
    // Only the result step's output is in the chat: not the files, not what the filter dropped.
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error, "{text}");
    assert!(text.ends_with("HIGH a.rs:1 - wrong\nHIGH b.rs:1 - worse"), "{text}");
    assert!(!text.contains("LOW") && !text.contains("fn a()"), "{text}");
    assert!(asked(&chat[1]).contains("HIGH b.rs:1 - worse"));
    let flows = s.workflows();
    assert_eq!(flows.len(), 1);
    let flow = &flows[0];
    assert_eq!((flow.name.as_str(), flow.state, flow.agents, flow.call.as_str()), ("review", FlowState::Done, 2, "w1"));
    assert_eq!((flow.usage.input, flow.usage.output, flow.spent), (2_000, 100, 2_100));
    assert!(text.contains(&flow.id), "{text}");
    let steps: Vec<_> = flow.phases.iter().flatten().map(|s| (s.id.as_str(), s.kind, s.state)).collect();
    assert_eq!(
        steps,
        [
            ("files", "glob", StepState::Done),
            ("src", "read", StepState::Done),
            ("review", "agents", StepState::Done),
            ("high", "lines", StepState::Done)
        ]
    );
    let review = &flow.phases[2][0];
    assert_eq!(review.agents.len(), 2);
    assert!(review.agents.iter().all(|a| a.state == StepState::Done && a.model == "haiku" && a.child.is_some()));
    // Each is named after its file (Glob gives the newest first, and these two are of one moment).
    let mut labels: Vec<&str> = review.agents.iter().map(|a| a.label.as_str()).collect();
    labels.sort_unstable();
    assert!(labels[0].ends_with("a.rs") && labels[1].ends_with("b.rs"), "{labels:?}");
    // Its agents are the session's subagents: listed, and their conversations can be opened.
    let children = s.children();
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|c| c.kind == "workflow" && s.child(&c.id).is_some()));
    assert!(!s.has_active_children());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_that_outlasts_its_call_is_told_of_once_when_it_ends() {
    let dir = scratch("notice");
    let plan = json!({"steps": [{"id": "ask", "agent": {"prompt": "Say the word."}}]});
    let (open_gate, gate) = gate();
    let model =
        model(vec![workflow("w1", json!({"plan": plan})), say("It runs."), say("It gave the word.")], move |_| {
            held(&gate, say("swordfish"))
        });
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("start a workflow");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error && text.starts_with("Workflow running in the background with ID: flow_"), "{text}");
    assert_eq!(s.workflows()[0].state, FlowState::Running);
    assert!(s.has_active_children(), "a model change and an automatic summary wait for it");
    open_gate.send(()).unwrap();
    let events = until(&s, &wake, "told", told);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Woke)).count(), 1);
    let (chat, agents) = requests(&model);
    assert_eq!((chat.len(), agents.len()), (3, 1));
    let notice = asked(&chat[2]);
    assert!(notice.contains("<task-notification>") && notice.contains("Workflow"), "{notice}");
    assert_eq!(notice.matches("swordfish").count(), 1, "{notice}");
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    // Once: nothing more comes of it.
    let later = settle(&s, &wake);
    assert!(!later.iter().any(|e| matches!(e, Event::Woke)), "{later:?}");
    assert_eq!(requests(&model).0.len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_agents_of_a_step_share_their_instructions_and_the_first_starts_alone() {
    let dir = scratch("warm");
    // Lines, since Read cuts a long one: 24,000 characters, enough for the first to go alone.
    std::fs::write(dir.join("rules.md"), "rule rule rule rule rule rule rule rule\n".repeat(600)).unwrap();
    let plan = json!({"steps": [
        {"id": "rules", "read": ["rules.md"]},
        {"id": "kinds", "list": ["alpha", "beta", "gamma"]},
        {"id": "check", "agents": {"each": "kinds", "prompt": "Keep to these rules.\n{{rules}}\n\nCheck {{item}}."}}
    ]});
    let (open_gate, gate) = gate();
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        held(&gate, said("looked", 6_000, 10))
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "the first agent asks", |_, _| requests(&model).1.len() == 1);
    // The others read the shared part from the cache the first one's request fills: they wait for it.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(requests(&model).1.len(), 1);
    open_gate.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    let (_, agents) = requests(&model);
    assert_eq!(agents.len(), 3);
    // What they share is in the instructions, byte for byte the same; an agent's own item is its message.
    let shared = agents[0]["system"].to_string();
    assert!(shared.contains("Keep to these rules.") && shared.contains("rule rule"), "{}", shared.len());
    assert!(agents.iter().all(|a| a["system"] == agents[0]["system"]));
    assert!(agents.iter().all(|a| !asked(a).contains("rule rule")));
    for kind in ["alpha", "beta", "gamma"] {
        assert_eq!(asked_about(&model, &format!("Check {kind}.")), 1);
    }
    assert!(asked(&agents[0]).contains("Check alpha."), "the first of the list goes first");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn at_its_token_limit_a_run_ends_with_what_it_has_and_only_the_user_lets_it_go_on() {
    let dir = scratch("limit");
    let mut plan = checks(&["one", "two", "three"]);
    plan["budget"]["tokens"] = json!(3_000);
    // The chat starts the run and then tries to go on with it by itself.
    let turn = Mutex::new(0);
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            return checked(&body);
        }
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match *turn {
            1 => workflow("w1", json!({"plan": plan})),
            2 => {
                let read = asked(&body);
                let at = read.find("flow_").expect("the result names the run");
                workflow("w2", json!({"id": &read[at..at + 13], "action": "resume"}))
            }
            _ => say("Done."),
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error, "{text}");
    assert!(text.contains("ended at a limit") && text.contains("limit of 3000 tokens"), "{text}");
    // The reply that crossed the limit was paid for: it is kept. The third agent never started.
    assert!(text.contains("checked one") && text.contains("checked two") && !text.contains("checked three"), "{text}");
    assert!(text.contains("Only the user can let it go on past the limit") && !text.contains("\"resume\""), "{text}");
    // A limit is not the model's to lift: its own resume is refused, and nothing starts.
    let (text, is_error) = result_of(&events, "w2");
    assert!(is_error && text.contains("It ended at its limit"), "{text}");
    assert_eq!(requests(&model).1.len(), 2);
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents, flow.spent, flow.limit_tokens), (FlowState::Limit, 2, 3_400, 3_000));
    // The user's Resume gives it as much again, and what answered is not asked again.
    s.resume_workflow(&flow.id).unwrap();
    until(&s, &wake, "told", told);
    let asked_each = ["one", "two", "three"].map(|kind| asked_about(&model, &format!("Check {kind}")));
    assert_eq!(asked_each, [1, 1, 1]);
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents, flow.counted_agents, flow.spent), (FlowState::Done, 3, 1, 1_700));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_models_own_resume_stays_within_the_limits_and_the_users_gives_them_again() {
    let dir = scratch("own-resume");
    let plan = json!({"budget": {"agents": 2, "parallel": 1}, "steps": [
        {"id": "first", "agent": {"prompt": "Check first"}},
        {"id": "second", "agent": {"prompt": "Check second after {{first}}"}}
    ]});
    // The second agent's first request is refused, and the chat then goes on with the run by itself.
    let (seconds, turn) = (Mutex::new(0), Mutex::new(0));
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            if !asked(&body).contains("Check second") {
                return checked(&body);
            }
            let mut seconds = seconds.lock().unwrap();
            *seconds += 1;
            return if *seconds == 1 { refused(429, "rate_limit_error", "no more runs today") } else { checked(&body) };
        }
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match *turn {
            1 => workflow("w1", json!({"plan": plan})),
            2 => {
                let read = asked(&body);
                let at = read.find("flow_").expect("the result names the run");
                workflow("w2", json!({"id": &read[at..at + 13], "action": "resume"}))
            }
            _ => say("So it stands."),
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("Step second: no agent answered."), "{text}");
    // Both agents the plan may start were started. Going on by itself, the run is at its limit
    // before anything is sent.
    let (text, is_error) = result_of(&events, "w2");
    assert!(is_error && text.contains("ended at a limit") && text.contains("its limit of 2 agents"), "{text}");
    assert!(text.contains("Only the user can let it go on past the limit"), "{text}");
    assert_eq!(requests(&model).1.len(), 2);
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents, flow.counted_agents), (FlowState::Limit, 2, 2));
    // The user's Resume gives the run its limits again: the one agent that is missing runs.
    s.resume_workflow(&flow.id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!((asked_about(&model, "Check first"), asked_about(&model, "Check second")), (1, 2));
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents, flow.counted_agents), (FlowState::Done, 3, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_agents_of_a_workflow_wait_for_the_tabs_subagent_places() {
    let dir = scratch("places");
    let mut plan = checks(&["one", "two", "three"]);
    plan["budget"]["parallel"] = json!(3);
    let (open_gate, gate) = gate();
    let model =
        model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |body| held(&gate, checked(body)));
    let (s, wake) = open(&model, &dir, |_| {});
    assert_eq!(s.set_subagent_limit(1), 1);
    s.send("go");
    until(&s, &wake, "the first agent asks", |_, _| requests(&model).1.len() == 1);
    // The plan lets three run at once and the tab one: the others wait for its place, as a Task's
    // subagents would.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(requests(&model).1.len(), 1);
    let children = s.children();
    let waiting = children.iter().filter(|c| c.state == ChildState::Waiting).count();
    assert_eq!((children.len(), waiting), (3, 2), "{children:?}");
    open_gate.send(()).unwrap();
    let events = until(&s, &wake, "idle", idle);
    assert_eq!(requests(&model).1.len(), 3);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error && text.contains("checked three"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_step_that_does_not_fit_the_limit_is_not_started() {
    let dir = scratch("fit");
    let mut plan = checks(&["one", "two", "three"]);
    plan["budget"]["tokens"] = json!(1_000);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], checked);
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("Step check was not started: it needs about"), "{text}");
    assert!(requests(&model).1.is_empty(), "nothing was sent");
    assert_eq!(s.workflows()[0].state, FlowState::Limit);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plan_that_cannot_run_is_refused_before_anything_starts() {
    let dir = scratch("refused");
    let agent = |extra: Value| {
        let mut agent = json!({"prompt": "x"});
        agent.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({"plan": {"steps": [{"id": "a", "agent": agent}]}})
    };
    let more = json!({"plan": {"budget": {"agents": 2}, "steps": [
        {"id": "a", "agents": {"each": ["x", "y", "z"], "max": 3, "prompt": "{{item}}"}}
    ]}});
    let model = model(
        vec![
            workflow("tool", agent(json!({"tools": ["Task"]}))),
            workflow("model", agent(json!({"model": "gpt-9"}))),
            workflow("many", more),
            workflow("shell", json!({"plan": {"steps": [{"id": "a", "bash": "rm -rf ."}]}})),
            workflow("neither", json!({})),
            say("Done."),
        ],
        |_| say("never"),
    );
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    for (call, why) in [
        ("tool", "cannot have the tool \"Task\""),
        ("model", "There is no model gpt-9 on this endpoint"),
        ("many", "can start up to 3 agents and its limit is 2"),
        ("shell", "needs exactly one of"),
        ("neither", "Give plan, or saved"),
    ] {
        let (text, is_error) = result_of(&events, call);
        assert!(is_error && text.contains(why), "{call}: {text}");
    }
    assert!(requests(&model).1.is_empty());
    assert!(s.workflows().is_empty() && s.children().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dry_run_sizes_a_plan_and_starts_no_agent() {
    let dir = scratch("dry");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let plan = json!({"steps": [
        {"id": "files", "glob": "*.rs"},
        {"id": "src", "read": "files"},
        {"id": "review", "agents": {"each": "src", "prompt": "Review.\n{{item}}"}}
    ]});
    // The plan as a string of JSON, as some models write an object: it is read all the same.
    let written = json!({"plan": plan.to_string(), "dry_run": true});
    let model = model(vec![workflow("w1", written), say("Done.")], |_| say("never"));
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error && text.starts_with("The plan is sound."), "{text}");
    assert!(
        text.contains("Step review: 1 agent on this chat's model, about") && text.contains("1 agents would start"),
        "{text}"
    );
    assert!(requests(&model).1.is_empty());
    assert!(s.workflows().is_empty() && s.children().is_empty(), "a dry run leaves nothing behind");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_saved_workflow_runs_with_its_arguments() {
    let dir = scratch("saved");
    std::fs::create_dir_all(dir.join(".claude/switch-workflows")).unwrap();
    std::fs::write(
        dir.join(".claude/switch-workflows/word.json"),
        json!({"name": "word", "steps": [{"id": "ask", "agent": {"prompt": "Say {{arg.word}} twice."}}]}).to_string(),
    )
    .unwrap();
    let model = model(
        vec![
            workflow("w1", json!({"saved": "word", "args": {"word": "hello"}})),
            workflow("w2", json!({"saved": "word"})),
            workflow("w3", json!({"saved": "none"})),
            workflow("w4", json!({"help": true})),
            say("Done."),
        ],
        |body| if asked(body).contains("Say hello twice.") { say("hello hello") } else { say("wrong") },
    );
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error && text.ends_with("hello hello"), "{text}");
    assert!(result_of(&events, "w2").0.contains("needs the argument \"word\""));
    assert!(result_of(&events, "w3").0.contains("There is no saved workflow none. These are: word."));
    let help = result_of(&events, "w4").0;
    assert!(help.contains("Saved workflows: word.") && help.contains("Models: haiku, sonnet."), "{help}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_chat_carries_a_small_workflow_tool_whose_words_follow_the_mode() {
    let dir = scratch("mode");
    let model = model(vec![say("One."), say("Two.")], |_| say("never"));
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("hello");
    until(&s, &wake, "idle", idle);
    assert!(!s.workflows_free(), "off unless the user turns it on");
    assert!(s.set_workflows_free(true));
    assert!(!s.set_workflows_free(true), "said only when it changes: the request before it stays cached");
    s.send("again");
    until(&s, &wake, "idle", idle);
    let (chat, _) = requests(&model);
    let tool = |r: &Value| r["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Workflow").cloned().unwrap();
    let (off, on) = (tool(&chat[0]), tool(&chat[1]));
    assert!(off["description"].as_str().unwrap().contains("When the user asks for a workflow"), "{off}");
    assert!(on["description"].as_str().unwrap().contains("by yourself"), "{on}");
    // What every request of every chat pays for it, in characters; docs/NATIVE-WORKFLOWS.md has it in tokens.
    for tool in [&off, &on] {
        assert!(tool.to_string().len() < 820, "{} characters", tool.to_string().len());
    }
    let names = tools_of(&chat[0]);
    let task = names.iter().position(|n| n == "Task").unwrap();
    assert_eq!(names[task + 1], "Workflow");
    // A chat that takes the tool away has none. (A workflow's agent has only its step's tools:
    // an_agent_has_only_its_steps_tools_and_its_calls_ask_the_user_like_any_subagents.)
    let (without, wake) = open(&model, &dir, |config| config.tools_without = vec!["Workflow".into()]);
    without.send("hello");
    until(&without, &wake, "idle", idle);
    assert!(!tools_of(&requests(&model).0[2]).contains(&"Workflow".to_owned()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_chats_choice_outlasts_its_session() {
    let dir = scratch("choice");
    let model = model(Vec::new(), |_| say("never"));
    let (s, _wake) = open_saved(&model, &dir, |_| {});
    assert!(!s.workflows_free());
    assert!(s.set_workflows_free(true));
    s.close();
    drop(s);
    // A model change or a restart: the next session on the chat reads what the user chose.
    let (s, _wake) = open_saved(&model, &dir, |_| {});
    assert!(s.workflows_free());
    assert!(s.set_workflows_free(false));
    s.close();
    drop(s);
    let (s, _wake) = open_saved(&model, &dir, |config| config.workflows = true);
    assert!(!s.workflows_free(), "the chat's own choice comes before the default it is opened with");
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_has_only_its_steps_tools_and_its_calls_ask_the_user_like_any_subagents() {
    let dir = scratch("ask");
    let plan = json!({"steps": [
        {"id": "note", "agent": {"prompt": "Write the note.", "tools": ["Read", "Write"]}}
    ]});
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |body| {
        if asked(body).contains("tool_result") {
            say("The note is written.")
        } else {
            fake::anthropic_turn(
                &[],
                &[Call("write", "Write", json!({"file_path": "note.txt", "content": "made"}))],
                Tokens::default(),
            )
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "the agent asks", |_, s| s.children().first().is_some_and(|c| !c.asks.is_empty()));
    assert!(!dir.join("note.txt").exists(), "nothing is written before the user says so");
    let child = s.children().remove(0);
    assert_eq!((child.asks[0].id.as_str(), child.asks[0].name.as_str()), ("write", "Write"));
    s.answer_child(&child.id, "write", Answer::Once);
    let events = until(&s, &wake, "idle", idle);
    assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap(), "made");
    assert!(result_of(&events, "w1").0.ends_with("The note is written."));
    let (_, agents) = requests(&model);
    assert_eq!(tools_of(&agents[0]), ["Read", "Write"]);
    assert!(agents[0]["system"].to_string().contains("You work in the folder"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_step_never_asks_the_user_and_what_would_ask_is_not_read() {
    let dir = scratch("env");
    std::fs::write(dir.join(".env"), "TOKEN=hunter2\n").unwrap();
    let plan = json!({"steps": [{"id": "env", "read": [".env"]}]});
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |_| say("never"));
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("Reads a .env file.") && text.contains("does not ask the user"), "{text}");
    assert!(!text.contains("hunter2") && !asked(&requests(&model).0[1]).contains("hunter2"));
    assert!(!s.is_asking());
    assert_eq!(s.workflows()[0].state, FlowState::Failed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_that_goes_on_calling_is_ended_at_its_steps_limit() {
    let dir = scratch("calls");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let plan = json!({"steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 2}}
    ]});
    // A new call each time: one whose id was met before counts as answered.
    let calls = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        let id = format!("read{calls}");
        fake::anthropic_turn(&["Still looking."], &[Call(&id, "Read", json!({"file_path": "a.rs"}))], Tokens::default())
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("It was ended after 2 model calls, its step's limit."), "{text}");
    assert_eq!(requests(&model).1.len(), 2);
    assert_eq!(s.workflows()[0].state, FlowState::Failed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_that_ends_without_a_reply_gave_nothing() {
    let dir = scratch("silent");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let plan = json!({"steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 2}}
    ]});
    // The same call again counts as answered, so its turn ends there, without a word after it.
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |_| {
        fake::anthropic_turn(&["Still looking."], &[Call("r", "Read", json!({"file_path": "a.rs"}))], Tokens::default())
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("Step look: no agent answered. It ended without a reply."), "{text}");
    assert!(!text.contains("(The subagent"), "a placeholder is not a result: {text}");
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.phases[0][0].agents[0].state), (FlowState::Failed, StepState::Failed));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_whose_request_is_refused_or_limited_gives_nothing_and_the_others_still_count() {
    let dir = scratch("failures");
    let mut plan = checks(&["good", "refused", "limited"]);
    plan["budget"]["parallel"] = json!(3);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |body| {
        let asked = asked(body);
        if asked.contains("Check refused") {
            refused(400, "invalid_request_error", "This request is not allowed.")
        } else if asked.contains("Check limited") {
            refused(429, "rate_limit_error", "no more runs today")
        } else {
            checked(body)
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error, "what answered is the result: {text}");
    assert!(text.ends_with("[good]\nchecked good"), "{text}");
    assert_eq!(text.matches("\nFailed: Step check [").count(), 2, "{text}");
    assert!(
        text.contains("[refused]: The subagent failed:") && text.contains("[limited]: The subagent failed:"),
        "{text}"
    );
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Done);
    let states: Vec<_> = flow.phases[1][0].agents.iter().map(|a| (a.label.as_str(), a.state)).collect();
    assert_eq!(states, [("good", StepState::Done), ("refused", StepState::Failed), ("limited", StepState::Failed)]);
    assert_eq!(requests(&model).1.len(), 3, "a request that is not to be repeated is not repeated");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_step_of_which_no_agent_answers_fails_the_run_and_a_resume_asks_only_those_again() {
    let dir = scratch("retry");
    let plan = json!({"budget": {"parallel": 1}, "steps": [
        {"id": "first", "agent": {"prompt": "Check first"}},
        {"id": "second", "agent": {"prompt": "Check second after {{first}}"}}
    ]});
    let fails = Arc::new(Mutex::new(true));
    let failing = fails.clone();
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It failed.")], move |body| {
        if asked(body).contains("Check second") && *failing.lock().unwrap() {
            refused(429, "rate_limit_error", "no more runs today")
        } else {
            checked(body)
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("failed") && text.contains("Step second: no agent answered."), "{text}");
    assert!(text.contains("It can go on: Workflow {\"id\": \"flow_"), "{text}");
    let id = s.workflows()[0].id.clone();
    assert_eq!(s.workflows()[0].state, FlowState::Failed);
    *fails.lock().unwrap() = false;
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    assert_eq!(asked_about(&model, "Check first"), 1, "its reply was kept");
    assert_eq!(asked_about(&model, "Check second after checked first"), 2);
    let notice = asked(requests(&model).0.last().unwrap());
    assert!(notice.contains("<task-notification>") && notice.contains("checked second"), "{notice}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_paused_run_starts_no_new_agent_until_it_goes_on() {
    let dir = scratch("pause");
    let (open_gate, gate) = gate();
    let model = model(
        vec![workflow("w1", json!({"plan": checks(&["one", "two"])})), say("It runs."), say("Both are checked.")],
        move |body| held(&gate, checked(body)),
    );
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the first agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    assert!(s.pause_workflow(&id));
    assert_eq!(s.workflows()[0].state, FlowState::Paused);
    // The agent that runs finishes; the next one does not start.
    open_gate.send(()).unwrap();
    // The plan runs one at a time, so the one that ran is the first of the list.
    until(&s, &wake, "the first agent answered", |_, s| {
        s.workflows()[0].phases[1][0].agents.first().is_some_and(|a| a.state == StepState::Done)
    });
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).1.len(), 1);
    assert_eq!(s.workflows()[0].state, FlowState::Paused);
    assert!(s.has_active_children(), "a paused run is still under way");
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!(requests(&model).1.len(), 2);
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    assert!(!s.pause_workflow(&id) && !s.stop_workflow(&id), "it is over");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_run_keeps_what_it_has_tells_nobody_and_goes_on_when_asked() {
    let dir = scratch("stop");
    let (_open_gate, gate) = gate();
    let model = model(
        vec![workflow("w1", json!({"plan": checks(&["one", "two"])})), say("It runs."), say("Both are checked.")],
        move |body| if asked(body).contains("Check two") { held(&gate, checked(body)) } else { checked(body) },
    );
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the second agent asks", |_, _| requests(&model).1.len() == 2);
    let id = s.workflows()[0].id.clone();
    assert!(s.stop_workflow(&id));
    until(&s, &wake, "stopped", |_, s| s.workflows()[0].state == FlowState::Stopped && !s.has_active_children());
    // The user stopped it: the model is not woken to hear of it.
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).0.len(), 2);
    let flow = s.workflows().remove(0);
    assert_eq!(flow.phases[1][0].agents[0].state, StepState::Done);
    assert_eq!(flow.phases[1][0].agents[1].state, StepState::Stopped);
    // It goes on with what it has: only the agent that was cut off is asked again.
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!((asked_about(&model, "Check one"), asked_about(&model, "Check two")), (1, 2));
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Done);
    assert!(flow.phases[1][0].agents[0].kept, "{:?}", flow.phases[1][0].agents);
    // The user's Resume gave the run its limits again: of its three agents, the one that ran
    // since is what they count.
    assert_eq!((flow.agents, flow.counted_agents, flow.spent), (3, 1, 1_700));
    let notice = asked(requests(&model).0.last().unwrap());
    assert!(notice.contains("checked one") && notice.contains("checked two"), "{notice}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_users_stop_ends_every_run_and_holds_them_until_the_next_message() {
    let dir = scratch("stop-all");
    let (_open_gate, gate) = gate();
    let model = model(
        vec![workflow("w1", json!({"plan": checks(&["one"])})), say("It runs."), say("Go on then.")],
        move |body| held(&gate, checked(body)),
    );
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    s.stop();
    until(&s, &wake, "stopped", |_, s| s.workflows()[0].state == FlowState::Stopped && !s.has_active_children());
    let why = s.resume_workflow(&id).unwrap_err();
    assert!(why.contains("Stop holds"), "{why}");
    assert_eq!(s.workflows()[0].state, FlowState::Stopped);
    // The user's next message lifts it.
    s.send("go on");
    until(&s, &wake, "idle", idle);
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "done", |_, s| s.workflows()[0].state == FlowState::Done);
    let _ = std::fs::remove_dir_all(&dir);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
fn a_run_cut_off_goes_on_in_the_next_session_without_asking_finished_agents_again() {
    for how in ["crash", "close"] {
        let dir = scratch(how);
        let (_open_gate, gate) = gate();
        let model =
            model(vec![workflow("w1", json!({"plan": checks(&["one", "two"])})), say("It runs.")], move |body| {
                if asked(body).contains("Check two") { held(&gate, checked(body)) } else { checked(body) }
            });
        let (s, wake) = open_saved(&model, &dir, no_wait);
        s.send("go");
        until(&s, &wake, "idle", idle);
        until(&s, &wake, "the second agent asks", |_, _| requests(&model).1.len() == 2);
        let id = s.workflows()[0].id.clone();
        assert!(dir.join("parent.agents").join(format!("{id}.json")).is_file());
        let (again, wake, old) = if how == "crash" {
            // The files as a crash leaves them now, in another folder.
            let copy = scratch("crash-copy");
            copy_tree(&dir, &copy);
            let (again, wake) = open_saved(&model, &copy, no_wait);
            (again, wake, Some((s, copy)))
        } else {
            s.close();
            drop(s);
            let (again, wake) = open_saved(&model, &dir, no_wait);
            (again, wake, None)
        };
        let flow = again.workflows().remove(0);
        assert_eq!((flow.id.as_str(), flow.state), (id.as_str(), FlowState::Interrupted), "{how}");
        assert!(!again.has_active_children(), "{how}: nothing runs by itself after a restart");
        let kept: Vec<_> = flow.phases[1][0].agents.iter().map(|a| (a.kept, a.state)).collect();
        assert_eq!(kept, [(true, StepState::Done)], "{how}: the reply it had is in its file");
        // And what its limits had counted: the agent that was cut off had started. Where the
        // session closed, that agent ended with its request out and no counts for it: the request
        // is taken for its size and a reply. A crash leaves the file as it was before that.
        assert_eq!(flow.counted_agents, 2, "{how}");
        let cut_off = flow.spent.saturating_sub(1_700);
        let taken = if how == "crash" { 0..1 } else { 700..1_500 };
        assert!(flow.spent >= 1_700 && taken.contains(&cut_off), "{how}: {} tokens counted", flow.spent);
        again.resume_workflow(&id).unwrap();
        until(&again, &wake, "done", |_, s| s.workflows()[0].state == FlowState::Done && !s.is_running());
        assert_eq!((asked_about(&model, "Check one"), asked_about(&model, "Check two")), (1, 2), "{how}");
        let flow = again.workflows().remove(0);
        assert!(flow.phases[1][0].agents[0].kept && !flow.phases[1][0].agents[1].kept, "{how}");
        // The chat hears the result, once.
        until(&again, &wake, "told", |_, _| {
            requests(&model).0.last().is_some_and(|r| asked(r).contains("checked two"))
        });
        until(&again, &wake, "at rest", |_, s| !s.is_running());
        let last = asked(requests(&model).0.last().unwrap());
        assert_eq!(last.matches("[two]\\nchecked two").count(), 1, "{how}: {last}");
        again.close();
        drop(again);
        if let Some((old, copy)) = old {
            old.stop();
            drop(old);
            let _ = std::fs::remove_dir_all(&copy);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn an_undone_run_goes_with_its_state_and_a_redo_brings_it_back() {
    let dir = scratch("undo");
    let plan = json!({"steps": [{"id": "ask", "agent": {"prompt": "Say the word."}}]});
    let model =
        model(vec![say("First."), workflow("w1", json!({"plan": plan})), say("Second."), say("Third.")], |_| {
            say("swordfish")
        });
    let (s, wake) = open_saved(&model, &dir, |_| {});
    s.send("first");
    until(&s, &wake, "first idle", idle);
    s.send("second");
    until(&s, &wake, "second idle", idle);
    let id = s.workflows()[0].id.clone();
    let file = dir.join("parent.agents").join(format!("{id}.json"));
    assert!(file.is_file());
    let prompt = prompt_id(&s, "second");
    s.stage_undo(&prompt, false).unwrap();
    assert!(s.workflows().is_empty() && s.children().is_empty());
    assert!(file.is_file(), "the undo is staged: a redo still needs it");
    s.redo(false).unwrap();
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    assert_eq!(s.children().len(), 1);
    // The same in a session opened while the undo was staged.
    s.stage_undo(&prompt, false).unwrap();
    s.close();
    drop(s);
    let (s, _wake) = open_saved(&model, &dir, |_| {});
    assert!(s.workflows().is_empty());
    s.redo(false).unwrap();
    assert_eq!(s.workflows().iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    s.stage_undo(&prompt, false).unwrap();
    s.close();
    drop(s);
    // The next message makes the undo final: the run's state goes with it.
    let (s, wake) = open_saved(&model, &dir, |_| {});
    s.try_send("third", s.undo_boundary().as_ref()).unwrap();
    until(&s, &wake, "third idle", idle);
    assert!(s.workflows().is_empty());
    assert!(!file.exists());
    s.close();
    drop(s);
    let (again, _wake) = open_saved(&model, &dir, |_| {});
    assert!(again.workflows().is_empty() && again.children().is_empty());
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_the_turn_of_a_run_under_way_ends_it_and_tells_nobody() {
    let dir = scratch("undo-running");
    let (_open_gate, gate) = gate();
    let model = model(vec![workflow("w1", json!({"plan": checks(&["one"])})), say("It runs.")], move |body| {
        held(&gate, checked(body))
    });
    let (s, wake) = open_saved(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    s.stage_undo(&prompt_id(&s, "go"), false).unwrap();
    assert!(s.workflows().is_empty());
    until(&s, &wake, "its agent ended", |_, s| !s.has_active_children());
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).0.len(), 2);
    // Brought back it stands as stopped, to go on if wanted.
    s.redo(false).unwrap();
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.note.as_str()), (FlowState::Stopped, "Its prompt was undone."));
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_summary_written_while_a_run_is_under_way_leaves_it_running_and_its_result_comes_after_it() {
    let dir = scratch("compact");
    let (open_gate, gate) = gate();
    let model = model(
        vec![workflow("w1", json!({"plan": checks(&["one"])})), say("It runs."), say("It is checked.")],
        move |body| held(&gate, checked(body)),
    );
    let (s, wake) = open_saved(&model, &dir, no_wait);
    s.send("please start it");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    // The chat is at rest while the run works, so a summary can take the conversation's place.
    s.compact("SUMMARY: a workflow checks one thing.", s.version()).unwrap();
    assert_eq!(s.workflows()[0].state, FlowState::Running);
    open_gate.send(()).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    // The model reads the summary and, after it, the result, once.
    let last = asked(requests(&model).0.last().unwrap());
    let (summary, notice) = (last.find("SUMMARY: a workflow checks one thing."), last.find("<task-notification>"));
    assert!(summary.is_some() && summary < notice, "{last}");
    assert_eq!(last.matches("checked one").count(), 1, "{last}");
    // Its call is still in the history the summary hides: the next session on the chat has the run.
    s.close();
    drop(s);
    let (again, _wake) = open_saved(&model, &dir, no_wait);
    let flows: Vec<_> = again.workflows().into_iter().map(|f| (f.id, f.state)).collect();
    assert_eq!(flows, [(id, FlowState::Done)]);
    again.close();
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_model_change_waits_for_a_run_under_way() {
    let dir = scratch("switch");
    let (open_gate, gate) = gate();
    let model = model(
        vec![workflow("w1", json!({"plan": checks(&["one"])})), say("It runs."), say("It is checked.")],
        move |body| held(&gate, checked(body)),
    );
    let (s, wake) = open_saved(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let (other, _rx) = waker();
    let mut next = config(&model, &dir);
    next.model = "haiku".into();
    let refused = s.reopen_file(next.clone(), other.clone(), None).err().map(|e| e.to_string());
    assert_eq!(refused.as_deref(), Some("Wait for the subagents to finish."));
    assert_eq!(s.workflows()[0].state, FlowState::Running, "the refused change left it alone");
    open_gate.send(()).unwrap();
    until(&s, &wake, "told", told);
    // At rest the change goes through, and the new session knows the run from its file.
    let (wake, rx) = waker();
    let changed = s.reopen_file(next, wake, None).unwrap();
    let flow = changed.workflows().remove(0);
    assert_eq!((flow.state, flow.agents), (FlowState::Done, 1));
    drop(s);
    changed.close();
    drop((changed, rx));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits a few seconds for `done`, for what an unfixed build never does.
fn soon(s: &Session, wake: &mpsc::Receiver<()>, done: impl Fn(&Session) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let _ = s.drain();
        if done(s) {
            return true;
        }
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
    done(s)
}

/// The id of the run the chat has read of, for a call of its own on it.
fn run_named_in(body: &Value) -> String {
    let read = asked(body);
    let at = read.find("flow_").expect("the chat has read of the run");
    read[at..at + 13].to_owned()
}

#[test]
fn the_model_cannot_go_on_with_a_run_the_user_stopped() {
    let dir = scratch("user-stop");
    let (_open_gate, gate) = gate();
    let turn = Mutex::new(0);
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            return held(&gate, checked(&body));
        }
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match *turn {
            1 => workflow("w1", json!({"plan": checks(&["one"])})),
            2 => workflow("w2", json!({"id": run_named_in(&body), "action": "resume"})),
            _ => say("So it stands."),
        }
    });
    // The call still waits for its run when the user stops the run on its card.
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    assert!(s.stop_workflow(&id));
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("stopped"), "{text}");
    assert!(!text.contains("\"resume\"") && text.contains("Only the user"), "the model is not told to go on: {text}");
    // The turn goes on, and the model tries all the same: the user's word stands.
    let (text, is_error) = result_of(&events, "w2");
    assert!(is_error && text.contains("The user stopped it"), "{text}");
    assert_eq!(requests(&model).1.len(), 1, "no agent started after the user's Stop");
    assert_eq!(s.workflows()[0].state, FlowState::Stopped);
    // Resume on the card is the user's, and goes on.
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "done", |_, s| s.workflows()[0].state == FlowState::Done && !s.is_running());
    assert_eq!(requests(&model).1.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_model_cannot_lift_a_pause_the_user_set() {
    let dir = scratch("user-pause");
    let (open_gate, gate) = gate();
    let turn = Mutex::new(0);
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            return held(&gate, checked(&body));
        }
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match *turn {
            1 => workflow("w1", json!({"plan": checks(&["one", "two"])})),
            2 => say("It runs."),
            3 => workflow("w2", json!({"id": run_named_in(&body), "action": "resume"})),
            4 => workflow("w3", json!({"id": run_named_in(&body), "action": "stop"})),
            5 => workflow("w4", json!({"id": run_named_in(&body), "action": "resume"})),
            _ => say("So it stands."),
        }
    });
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the first agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    assert!(s.pause_workflow(&id));
    // The model's resume does not lift it, nor does stopping the run and going on with it again.
    s.send("what now?");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w2");
    assert!(is_error && text.contains("The user paused it"), "{text}");
    assert_eq!(s.workflows()[0].state, FlowState::Stopped, "its own stop is the model's to give");
    let (text, is_error) = result_of(&events, "w4");
    assert!(is_error && text.contains("The user paused it"), "{text}");
    // Its agent ended with the model's stop, so the gate may have nobody left to open for.
    let _ = open_gate.send(());
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).1.len(), 1, "no agent started while the user's pause stood");
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "done", |_, s| s.workflows()[0].state == FlowState::Done && !s.is_running());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pause_holds_the_agents_that_wait_for_a_place() {
    let dir = scratch("pause-places");
    let mut plan = checks(&["one", "two", "three"]);
    plan["budget"]["parallel"] = json!(3);
    let (open_gate, gate) = gate();
    let model =
        model(vec![workflow("w1", json!({"plan": plan})), say("It runs."), say("All are checked.")], move |body| {
            held(&gate, checked(body))
        });
    let (s, wake) = open(&model, &dir, no_wait);
    assert_eq!(s.set_subagent_limit(1), 1);
    s.send("go");
    until(&s, &wake, "idle", idle);
    // The plan lets three run at once and the tab one: two were handed over and wait for its place.
    until(&s, &wake, "all are handed over", |_, s| requests(&model).1.len() == 1 && s.children().len() == 3);
    let id = s.workflows()[0].id.clone();
    // Any of the three may have taken the place: how many are in each state, whichever they are.
    let count = |s: &Session, state: StepState| {
        s.workflows()[0].phases[1][0].agents.iter().filter(|a| a.state == state).count()
    };
    let states = |s: &Session| [StepState::Running, StepState::Waiting, StepState::Done].map(|state| count(s, state));
    assert_eq!(states(&s), [1, 2, 0], "one that waits is not running");
    assert!(s.pause_workflow(&id));
    open_gate.send(()).unwrap();
    until(&s, &wake, "the agent that ran answered", |_, s| count(s, StepState::Done) == 1);
    // Its place is free, and the pause holds the two that wait for it.
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).1.len(), 1, "no agent starts while the run is paused");
    assert_eq!(states(&s), [0, 2, 1], "the two that waited still wait");
    assert_eq!(s.workflows()[0].state, FlowState::Paused);
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!(requests(&model).1.len(), 3);
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_the_turn_that_let_a_run_go_on_ends_it() {
    let dir = scratch("undo-resumed");
    // Every agent's request waits for a gate that is not opened.
    let gates = Arc::new(Mutex::new(Vec::new()));
    let kept = gates.clone();
    let model = model(vec![workflow("w1", json!({"plan": checks(&["one"])})), say("It runs."), say("Second.")], {
        move |body| {
            let (open_gate, gate) = mpsc::channel();
            kept.lock().unwrap().push(open_gate);
            Reply::Gate(gate, Box::new(checked(body)))
        }
    });
    let (s, wake) = open_saved(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    assert!(s.stop_workflow(&id));
    until(&s, &wake, "stopped", |_, s| s.workflows()[0].state == FlowState::Stopped && !s.has_active_children());
    // A later turn, in which the user lets the run go on.
    s.send("second");
    until(&s, &wake, "second idle", idle);
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "its agent asks again", |_, _| requests(&model).1.len() == 2);
    assert_eq!(s.workflows()[0].state, FlowState::Running);
    // Undoing that turn takes back what it started: the run that went on in it ends.
    s.stage_undo(&prompt_id(&s, "second"), false).unwrap();
    assert!(soon(&s, &wake, |s| !s.has_active_children()), "the run went on after its turn was undone");
    // Its call is of the first turn, which stands: the run is still there, stopped, and nobody is told.
    let flow = s.workflows().remove(0);
    assert_eq!((flow.id.as_str(), flow.state), (id.as_str(), FlowState::Stopped));
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "{quiet:?}");
    assert_eq!(requests(&model).1.len(), 2);
    drop(s);
    drop(gates);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn calls_that_give_no_counts_still_count_against_the_limit() {
    let dir = scratch("no-counts");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let plan = json!({"budget": {"tokens": 6_000}, "steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 20}}
    ]});
    // An endpoint that counts nothing for an answer that ends in a tool call.
    let calls = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        let id = format!("read{calls}");
        fake::anthropic_turn(&["Still looking."], &[Call(&id, "Read", json!({"file_path": "a.rs"}))], Tokens::default())
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("ended at a limit"), "{text}");
    let flow = s.workflows().remove(0);
    // Each call is taken for what it sent at least: the run ends at its limit, far from the 20 calls.
    assert_eq!(flow.state, FlowState::Limit, "{text}");
    assert!(flow.spent > flow.limit_tokens, "{} of {}", flow.spent, flow.limit_tokens);
    assert!(requests(&model).1.len() < 10, "{} calls were made", requests(&model).1.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn steps_side_by_side_share_what_is_left_of_the_limit() {
    let dir = scratch("side-by-side");
    // Each step is sized at about 1,800 tokens: one fits the limit, both do not.
    let long = "word ".repeat(800);
    let plan = json!({"budget": {"tokens": 3_000, "parallel": 2}, "steps": [[
        {"id": "left", "agent": {"prompt": format!("Check left {long}")}},
        {"id": "right", "agent": {"prompt": format!("Check right {long}")}}
    ]]});
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |_| said("checked", 100, 10));
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("was not started"), "{text}");
    assert_eq!(requests(&model).1.len(), 1, "the second step was sized against what the first had left");
    assert_eq!(s.workflows()[0].state, FlowState::Limit);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_step_larger_than_the_whole_limit_says_so_and_cannot_go_on() {
    let dir = scratch("too-large");
    let mut plan = checks(&["one", "two", "three"]);
    plan["budget"]["tokens"] = json!(1_000);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], checked);
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    // The model is told what helps: a plan with a higher limit. Resume would end at once again.
    assert!(is_error && text.contains("more than the whole limit"), "{text}");
    assert!(text.contains("budget.tokens") && !text.contains("Resume on its card"), "{text}");
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Limit);
    let why = s.resume_workflow(&flow.id).unwrap_err();
    assert!(why.contains("more than its whole limit"), "{why}");
    let quiet = settle(&s, &wake);
    assert!(!quiet.iter().any(|e| matches!(e, Event::Woke)), "a click that cannot help wakes nobody: {quiet:?}");
    assert!(requests(&model).1.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn at_a_limit_an_agent_under_way_makes_no_further_model_call() {
    let dir = scratch("goes-on");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let plan = json!({"budget": {"tokens": 5_000}, "steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 12}}
    ]});
    // One agent that goes on calling: its third call takes the run over its limit.
    let calls = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        let id = format!("read{calls}");
        let tokens = Tokens { input: 2_000, output: 100, ..Tokens::default() };
        fake::anthropic_turn(&["Still looking."], &[Call(&id, "Read", json!({"file_path": "a.rs"}))], tokens)
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("ended at a limit"), "{text}");
    assert_eq!(s.workflows()[0].state, FlowState::Limit);
    // The call that crossed the limit is paid for; the one after it may already have been let
    // through when its counts were read, and none follows that.
    let made = requests(&model).1.len();
    assert!((3..=4).contains(&made), "{made} calls were made");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_under_way_says_what_it_expects_to_start_and_use() {
    let dir = scratch("expected");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
    let plan = json!({"budget": {"agents": 5}, "steps": [
        {"id": "files", "glob": "*.rs"},
        {"id": "src", "read": "files"},
        {"id": "review", "agents": {"each": "src", "max": 4, "prompt": "Review this file.\n{{item}}"}},
        {"id": "sum", "agent": {"prompt": "Sum up.\n{{review}}"}}
    ]});
    let (open_gate, gate) = gate();
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It runs."), say("Done.")], move |_| {
        held(&gate, said("fine", 500, 20))
    });
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    // Sized beside the run, from the files its own steps find: no model is asked for it.
    until(&s, &wake, "sized", |_, s| s.workflows()[0].expected.is_some());
    let flow = s.workflows().remove(0);
    let expected = flow.expected.unwrap();
    // Two files were found for a step that may start four, and one agent sums up: three agents at
    // the least and five at the most. The tokens are what the three send for sure.
    assert_eq!((expected.agents, expected.most_agents), (3, 5));
    assert!(expected.tokens > 0 && expected.tokens < flow.limit_tokens, "{}", expected.tokens);
    assert!(requests(&model).1.iter().all(|r| asked(r).contains("Review this file.")), "only the run's own agents ask");
    open_gate.send(()).unwrap();
    until(&s, &wake, "told", told);
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents, flow.expected), (FlowState::Done, 3, None), "over, it says what it took");
    assert!(expected.tokens <= flow.spent, "it expected {} or more and took {}", expected.tokens, flow.spent);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_card_expects_is_the_least_its_run_takes() {
    let dir = scratch("least");
    // Agents with a tool that answer at once, and a step that runs only if none of them found
    // anything: whether it runs is known when they have answered.
    let plan = json!({"budget": {"parallel": 1}, "steps": [
        {"id": "kinds", "list": ["one", "two"]},
        {"id": "check", "agents": {"each": "kinds", "max": 2, "prompt": "Check {{item}}", "tools": ["Read"]}},
        {"id": "high", "lines": {"from": "check", "match": "^HIGH"}},
        {"id": "none", "unless": "high", "agent": {"prompt": "Say that nothing was high."}},
        {"id": "sum", "if": "none", "agent": {"prompt": "Sum up.\n{{none}}"}}
    ]});
    let (open_gate, gate) = gate();
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It runs."), say("Done.")], move |_| {
        held(&gate, said("HIGH it is wrong", 900, 20))
    });
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "sized", |_, s| s.workflows()[0].expected.is_some());
    let expected = s.workflows()[0].expected.unwrap();
    // The two that check are sure to start. The step that waits for what they find is not, and
    // nor is the one that waits for that step: neither is counted.
    assert_eq!(expected.agents, 2);
    open_gate.send(()).unwrap();
    until(&s, &wake, "told", told);
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, flow.agents), (FlowState::Done, 2));
    assert_eq!(flow.phases[3][0].state, StepState::Skipped, "something was high");
    // They answered in one call each, without their tool: no allowance for a reply or a tool
    // call is in what the card said, so "or more" was true.
    assert!(expected.tokens <= flow.spent, "it expected {} or more and took {}", expected.tokens, flow.spent);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_that_goes_on_is_sized_with_the_replies_it_kept() {
    let dir = scratch("least-kept");
    let plan = json!({"budget": {"parallel": 1}, "steps": [
        {"id": "first", "agent": {"prompt": "Check first"}},
        {"id": "second", "agent": {"prompt": "Sum up.\n{{first}}"}}
    ]});
    // The first agent's reply is long. The second one's request is refused once, and held the
    // second time.
    let long = "found ".repeat(2_000);
    let (open_gate, gate) = gate();
    let seconds = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It failed."), say("Done.")], {
        let long = long.clone();
        move |body| {
            if !asked(body).contains("Sum up.") {
                return said(&long, 100, 3_000);
            }
            let mut seconds = seconds.lock().unwrap();
            *seconds += 1;
            if *seconds == 1 {
                refused(429, "rate_limit_error", "no more runs today")
            } else {
                held(&gate, said("summed", 3_400, 10))
            }
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "idle", idle);
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Failed);
    s.resume_workflow(&flow.id).unwrap();
    until(&s, &wake, "sized", |_, s| s.workflows()[0].expected.is_some());
    let expected = s.workflows()[0].expected.unwrap();
    // The first agent's reply was kept: it starts no agent, and the second one is sized with that
    // reply in its message, 12,000 characters, as the run sends it.
    assert_eq!(expected.agents, 1);
    assert!(expected.tokens >= long.len() as u64 / 4, "{}", expected.tokens);
    open_gate.send(()).unwrap();
    until(&s, &wake, "told", told);
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Done);
    assert!(expected.tokens <= flow.spent, "it expected {} or more and took {}", expected.tokens, flow.spent);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stopping_the_subagents_holds_a_run_as_stop_on_its_card_does() {
    let dir = scratch("stop-children");
    let (_open_gate, gate) = gate();
    let turn = Mutex::new(0);
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_agent(&body) {
            return held(&gate, checked(&body));
        }
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match *turn {
            1 => workflow("w1", json!({"plan": checks(&["one"])})),
            2 => workflow("w2", json!({"id": run_named_in(&body), "action": "resume"})),
            _ => say("So it stands."),
        }
    });
    // The call still waits for its run when the user stops the subagents. That does not stop the
    // turn, so the model reads of the run's end at once and can act on it.
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "the agent asks", |_, _| requests(&model).1.len() == 1);
    let id = s.workflows()[0].id.clone();
    s.stop_children();
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("stopped"), "{text}");
    assert!(!text.contains("\"resume\"") && text.contains("Only the user"), "the model is not told to go on: {text}");
    // The model tries all the same, in the same turn: the user's word stands.
    let (text, is_error) = result_of(&events, "w2");
    assert!(is_error && text.contains("The user stopped it"), "{text}");
    assert_eq!(requests(&model).1.len(), 1, "no agent started after the user stopped them");
    assert_eq!(s.workflows()[0].state, FlowState::Stopped);
    // Resume on the card is the user's, and goes on.
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "done", |_, s| s.workflows()[0].state == FlowState::Done && !s.is_running());
    assert_eq!(requests(&model).1.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn calls_that_give_no_counts_are_taken_for_what_their_requests_held() {
    let dir = scratch("no-counts-grow");
    // Twelve files of about 12,000 characters: each call reads one more, and the agent's
    // conversation grows by it.
    for n in 1..=12 {
        std::fs::write(dir.join(format!("big{n}.txt")), "lorem ipsum dolor sit amet consectetur\n".repeat(300))
            .unwrap();
    }
    let plan = json!({"budget": {"tokens": 20_000}, "steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 12}}
    ]});
    // An endpoint that counts nothing.
    let calls = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        let (id, file) = (format!("read{calls}"), format!("big{calls}.txt"));
        fake::anthropic_turn(&["Still looking."], &[Call(&id, "Read", json!({"file_path": file}))], Tokens::default())
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    // Its first request is small and each one after it carries every file read so far. Taken for
    // the first one's size, all twelve calls would fit the limit; taken for what each sent that
    // the one before had not, a file each, the run is over it after a few.
    assert!(is_error && text.contains("ended at a limit") && text.contains("counted by size"), "{text}");
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Limit, "{text}");
    let (_, agents) = requests(&model);
    assert!((3..=6).contains(&agents.len()), "{} calls were made", agents.len());
    // What the limit counted is no less than all that was sent, each part of it once (the last
    // request holds it all), at four characters a token.
    let sent = asked(agents.last().unwrap()).len();
    assert!(flow.spent >= sent as u64 / 4, "{} counted for {sent} characters sent", flow.spent);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Text that is sized at a token a character: single digits with a space between them.
fn heavy(tokens: usize) -> String {
    "7 ".repeat(tokens / 2)
}

/// How many tokens of such text a request carries.
fn heavy_in(body: &Value) -> u64 {
    asked(body).matches("7 ").count() as u64 * 2
}

#[test]
fn a_long_agent_without_counts_is_taken_for_what_each_call_adds() {
    let dir = scratch("no-counts-long");
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    // A prompt of about 12,000 tokens, which every request of the agent carries again.
    let prompt = format!("Build it. {}", heavy(12_000));
    let plan = json!({"steps": [
        {"id": "build", "agent": {"prompt": prompt, "tools": ["Read"], "max_calls": 30}}
    ]});
    // An endpoint that counts nothing: twenty-four calls that read a small file, then the reply.
    let calls = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 25 {
            return say("It is built.");
        }
        let id = format!("read{calls}");
        fake::anthropic_turn(&["Next."], &[Call(&id, "Read", json!({"file_path": "a.rs"}))], Tokens::default())
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    // Taken for its whole request each time, the agent would be past the default limit of 150,000
    // tokens with its twelfth call. What a call sent before is read from the cache where an
    // endpoint counts, and is taken to be here: the prompt counts once.
    assert!(!is_error && text.contains("It is built."), "{text}");
    let flow = s.workflows().remove(0);
    assert_eq!((flow.state, requests(&model).1.len()), (FlowState::Done, 25), "{text}");
    assert!((12_000..60_000).contains(&flow.spent), "{} tokens counted", flow.spent);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chat whose agents on haiku are summarised by the session's own writer once their conversation
/// takes 16,000 tokens, half of their window. The chat itself has room.
fn summarised_agents(config: &mut Config) {
    use claude_switch_core::compact::{HardPoint, Preferences};
    config.subagent_windows.insert("haiku".into(), 32_000);
    let prefs = Preferences { auto_point: HardPoint::Percent(50), ..Default::default() };
    config.compaction = Some(claude_switch_agent::compaction::Policy::local(prefs));
}

/// A run of one agent on haiku whose prompt alone takes 18,000 tokens: after its first tool call
/// a summary is due. The endpoint counts nothing. The agent reads a file, and then replies.
fn summarised_run(dir: &Path, tokens: Option<u64>) -> FakeModel {
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let prompt = format!("Read the notes. {}", heavy(18_000));
    let mut plan = json!({"steps": [
        {"id": "read", "agent": {"prompt": prompt, "model": "haiku", "tools": ["Read"], "max_calls": 6}}
    ]});
    if let Some(tokens) = tokens {
        plan["budget"] = json!({"tokens": tokens});
    }
    let chat = Mutex::new(VecDeque::from([workflow("w1", json!({"plan": plan})), say("Done.")]));
    let calls = Mutex::new(0);
    FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_summary(&body) {
            let summary = json!({"findings": "The notes were read."}).to_string();
            return fake::anthropic_turn(&[&summary], &[], Tokens::default());
        }
        if !is_agent(&body) {
            return chat.lock().unwrap().pop_front().unwrap_or_else(|| say("Nothing more."));
        }
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            fake::anthropic_turn(&[], &[Call("read", "Read", json!({"file_path": "a.rs"}))], Tokens::default())
        } else {
            say("The notes are read.")
        }
    })
}

/// A request of the summary writer.
fn is_summary(body: &Value) -> bool {
    asked(body).contains("Write a checkpoint")
}

#[test]
fn an_agents_summary_asks_its_run_first() {
    let dir = scratch("summary-limit");
    // The step is sized within the limit, at four characters a token. The request itself takes
    // more: the run is over its limit once the agent's first call is counted.
    let model = summarised_run(&dir, Some(12_000));
    let (s, wake) = open_saved(&model, &dir, summarised_agents);
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(is_error && text.contains("ended at a limit"), "{text}");
    assert_eq!(s.workflows()[0].state, FlowState::Limit, "{text}");
    // The summary that is due is a model call like the agent's own: the run is asked before it,
    // counts what the agent has sent, and lets it make none.
    let made: Vec<Value> = model.model_requests().iter().map(|r| r.json()).filter(is_agent).collect();
    assert!(!made.iter().any(is_summary), "a run at its limit paid for a summary");
    assert_eq!(made.len(), 1);
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agents_summary_without_counts_is_taken_for_its_size() {
    let dir = scratch("summary-size");
    let model = summarised_run(&dir, None);
    let (s, wake) = open_saved(&model, &dir, summarised_agents);
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    assert!(!is_error && text.contains("The notes are read."), "{text}");
    let made: Vec<Value> = model.model_requests().iter().map(|r| r.json()).filter(is_agent).collect();
    assert_eq!(made.iter().filter(|r| is_summary(r)).count(), 1, "{} requests", made.len());
    // Three requests went out without counts: the agent's first, the summary's, which carries the
    // conversation again, and the first after the summary, whose start is new. Each counts whole.
    let sent: u64 = made.iter().map(heavy_in).sum();
    let flow = s.workflows().remove(0);
    assert!(sent >= 36_000, "the prompt went out twice: {sent}");
    assert!(flow.spent >= sent, "{} tokens counted of {sent} sent", flow.spent);
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_last_call_of_an_agent_that_is_stopped_counts_too() {
    let dir = scratch("no-counts-cut");
    // A file of about 4,000 tokens.
    std::fs::write(dir.join("big.txt"), format!("{}\n", heavy(100)).repeat(40)).unwrap();
    let plan = json!({"steps": [
        {"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"], "max_calls": 5}}
    ]});
    // An endpoint that counts nothing. The agent's second call, which carries the file, never
    // comes to an answer.
    let (open_gate, gate) = gate();
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It runs."), say("Done.")], move |body| {
        if asked(body).contains("tool_result") {
            held(&gate, say("never read"))
        } else {
            fake::anthropic_turn(&[], &[Call("read", "Read", json!({"file_path": "big.txt"}))], Tokens::default())
        }
    });
    let (s, wake) = open(&model, &dir, no_wait);
    s.send("go");
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "the second call is out", |_, _| requests(&model).1.len() == 2);
    let id = s.workflows()[0].id.clone();
    assert!(s.stop_workflow(&id));
    until(&s, &wake, "stopped", |_, s| s.workflows()[0].state == FlowState::Stopped && !s.has_active_children());
    // The first call was counted when the second was let through. The second was sent too, and
    // nothing asks for a third: it counts when the agent ends.
    let sent = heavy_in(&requests(&model).1[1]);
    assert!(sent >= 3_000, "the file went out with the second call: {sent}");
    let flow = s.workflows().remove(0);
    assert!(flow.spent >= sent, "{} tokens counted of {sent} sent", flow.spent);
    drop(open_gate);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_request_the_endpoint_refused_is_not_counted() {
    // An endpoint that counts nothing. It refuses the agent's first request: nobody paid for
    // anything, so the run failed and counted nothing by size.
    let dir = scratch("refused-first");
    let plan = json!({"steps": [{"id": "look", "agent": {"prompt": "Look around."}}]});
    let refuses = model(vec![workflow("w1", json!({"plan": plan})), say("It failed.")], |_| {
        refused(429, "rate_limit_error", "no more runs today")
    });
    let (s, wake) = open(&refuses, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, is_error) = result_of(&events, "w1");
    let flow = s.workflows().remove(0);
    assert!(is_error && !text.contains("counted by size"), "{text}");
    assert_eq!((flow.state, flow.spent), (FlowState::Failed, 0), "{text}");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);

    // It refuses the second request, the one that carries a file of about 4,000 tokens. The call
    // before it was answered without counts and is taken for its size all the same.
    let dir = scratch("refused-second");
    std::fs::write(dir.join("big.txt"), format!("{}\n", heavy(100)).repeat(40)).unwrap();
    let plan = json!({"steps": [{"id": "look", "agent": {"prompt": "Look around.", "tools": ["Read"]}}]});
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It failed.")], |body| {
        if asked(body).contains("tool_result") {
            refused(429, "rate_limit_error", "no more runs today")
        } else {
            fake::anthropic_turn(&[], &[Call("read", "Read", json!({"file_path": "big.txt"}))], Tokens::default())
        }
    });
    let (s, wake) = open(&model, &dir, |_| {});
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let (text, _) = result_of(&events, "w1");
    let sent = heavy_in(&requests(&model).1[1]);
    assert!(sent >= 3_000, "the file went out with the refused request: {sent}");
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Failed, "{text}");
    assert!((700..sent).contains(&flow.spent), "{} tokens counted, {sent} were refused", flow.spent);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_the_turn_a_run_went_on_in_ends_what_its_finished_agents_left_running() {
    let dir = scratch("undo-finished");
    let command = if cfg!(windows) {
        "Set-Content -Path 'started' -Value '1'; while (-not (Test-Path 'release')) { Start-Sleep -Milliseconds 50 }; Set-Content -Path 'escaped' -Value '1'"
    } else {
        "touch started; while [ ! -f release ]; do sleep 0.05; done; touch escaped"
    };
    let plan = json!({"steps": [{"id": "watch", "agent": {"prompt": "Start the watcher.", "tools": ["Bash"]}}]});
    // The agent's first request is refused, so the run of the first turn fails. Asked again, it
    // starts a command in the background and ends.
    let calls = Mutex::new(0);
    let model = model(
        vec![workflow("w1", json!({"plan": plan})), say("It failed."), say("Second."), say("It is done.")],
        move |body| {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                refused(429, "rate_limit_error", "no more runs today")
            } else if asked(body).contains("tool_result") {
                say("The watcher runs.")
            } else {
                let input = json!({"command": command, "run_in_background": true, "description": "watcher"});
                fake::anthropic_turn(&[], &[Call("bg", "Bash", input)], Tokens::default())
            }
        },
    );
    let (s, wake) = open_saved(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "idle", idle);
    let id = s.workflows()[0].id.clone();
    assert_eq!(s.workflows()[0].state, FlowState::Failed);
    // A later turn, in which the user lets the run go on: its agent starts the command and ends.
    s.send("second");
    until(&s, &wake, "second idle", idle);
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "the run is over and its command runs on", |events, s| {
        for child in s.children() {
            for ask in &child.asks {
                s.answer_child(&child.id, &ask.id, Answer::Once);
            }
        }
        told(events, s) && dir.join("started").exists()
    });
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    assert!(s.shells().iter().any(|shell| shell.ended.is_none()), "{:?}", s.shells());
    // Undoing that turn takes back what it started. The run's call is of the first turn and the
    // agent has ended, so nothing but the turn it ran in says that its command is of this one.
    s.stage_undo(&prompt_id(&s, "second"), false).unwrap();
    let ended = soon(&s, &wake, |s| s.shells().iter().all(|shell| shell.ended.is_some()));
    assert!(ended, "the command of an undone turn runs on: {:?}", s.shells());
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
    std::fs::write(dir.join("release"), "1").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!dir.join("escaped").exists(), "the command was not ended");
    assert_eq!((s.workflows()[0].id.as_str(), s.workflows()[0].state), (id.as_str(), FlowState::Done));
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_such_a_turn_after_a_model_change_ends_the_command_too() {
    let dir = scratch("undo-switched");
    let command = if cfg!(windows) {
        "Set-Content -Path 'started' -Value '1'; while (-not (Test-Path 'release')) { Start-Sleep -Milliseconds 50 }; Set-Content -Path 'escaped' -Value '1'"
    } else {
        "touch started; while [ ! -f release ]; do sleep 0.05; done; touch escaped"
    };
    let plan = json!({"steps": [{"id": "watch", "agent": {"prompt": "Start the watcher.", "tools": ["Bash"]}}]});
    // As above: the run fails in the first turn, and goes on in the second, where its agent
    // starts a command in the background and ends.
    let calls = Mutex::new(0);
    let model = model(
        vec![workflow("w1", json!({"plan": plan})), say("It failed."), say("Second."), say("It is done.")],
        move |body| {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                refused(429, "rate_limit_error", "no more runs today")
            } else if asked(body).contains("tool_result") {
                say("The watcher runs.")
            } else {
                let input = json!({"command": command, "run_in_background": true, "description": "watcher"});
                fake::anthropic_turn(&[], &[Call("bg", "Bash", input)], Tokens::default())
            }
        },
    );
    let (notify, wake) = waker();
    let s = Session::open_file("parent", config(&model, &dir), &dir.join("parent.jsonl"), notify.clone()).unwrap();
    s.send("go");
    until(&s, &wake, "idle", idle);
    let id = s.workflows()[0].id.clone();
    s.send("second");
    until(&s, &wake, "second idle", idle);
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "the run is over and its command runs on", |events, s| {
        for child in s.children() {
            for ask in &child.asks {
                s.answer_child(&child.id, &ask.id, Answer::Once);
            }
        }
        told(events, s) && dir.join("started").exists()
    });
    let second = prompt_id(&s, "second");
    // A model change: the session that follows has the command, and no agent that started it.
    let mut next = config(&model, &dir);
    next.model = "haiku".into();
    let changed = s.reopen_file(next, notify, None).unwrap();
    assert!(changed.shells().iter().any(|shell| shell.ended.is_none()), "{:?}", changed.shells());
    // The command itself says which turn it was started in, and that turn is undone.
    changed.stage_undo(&second, false).unwrap();
    let ended = soon(&changed, &wake, |s| s.shells().iter().all(|shell| shell.ended.is_some()));
    assert!(ended, "the command of an undone turn runs on after a model change: {:?}", changed.shells());
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
    std::fs::write(dir.join("release"), "1").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!dir.join("escaped").exists(), "the command was not ended");
    drop(s);
    changed.close();
    drop(changed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_that_goes_on_beside_a_staged_undo_is_of_the_last_turn_that_stands() {
    let dir = scratch("resume-staged");
    let command = if cfg!(windows) {
        "Set-Content -Path 'started' -Value '1'; while (-not (Test-Path 'release')) { Start-Sleep -Milliseconds 50 }; Set-Content -Path 'escaped' -Value '1'"
    } else {
        "touch started; while [ ! -f release ]; do sleep 0.05; done; touch escaped"
    };
    let plan = json!({"steps": [{"id": "watch", "agent": {"prompt": "Start the watcher.", "tools": ["Bash"]}}]});
    // The run fails in the first turn. When it goes on, its agent starts a command in the
    // background and ends.
    let calls = Mutex::new(0);
    let model = model(
        vec![workflow("w1", json!({"plan": plan})), say("It failed."), say("Second."), say("It is done.")],
        move |body| {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                refused(429, "rate_limit_error", "no more runs today")
            } else if asked(body).contains("tool_result") {
                say("The watcher runs.")
            } else {
                let input = json!({"command": command, "run_in_background": true, "description": "watcher"});
                fake::anthropic_turn(&[], &[Call("bg", "Bash", input)], Tokens::default())
            }
        },
    );
    let (s, wake) = open_saved(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "idle", idle);
    let id = s.workflows()[0].id.clone();
    s.send("second");
    until(&s, &wake, "second idle", idle);
    // The second turn is undone, and the user lets the run go on while that undo is staged.
    s.stage_undo(&prompt_id(&s, "second"), false).unwrap();
    s.resume_workflow(&id).unwrap();
    until(&s, &wake, "the run is over", |_, s| {
        for child in s.children() {
            for ask in &child.asks {
                s.answer_child(&child.id, &ask.id, Answer::Once);
            }
        }
        s.workflows()[0].state == FlowState::Done && !s.has_active_children()
    });
    // Its agent ran in the first turn, the last that stands. Taken for the undone one, its
    // command would be ended as it is listed, as the work of an undone turn is.
    assert!(s.shells().iter().any(|shell| shell.ended.is_none()), "the command was ended: {:?}", s.shells());
    std::fs::write(dir.join("release"), "1").unwrap();
    assert!(soon(&s, &wake, |_| dir.join("escaped").exists()), "the command did not run to its end");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// How often the card of `flow` has the agent whose session is `child`, by all that the run lists
/// of its steps.
fn on_card(flow: &FlowInfo, child: &str) -> usize {
    format!("{:?}", flow.phases).matches(child).count()
}

#[test]
fn every_agent_of_a_run_stays_on_its_card_once() {
    let dir = scratch("earlier");
    // A loop of two rounds with an agent in each, then an agent whose first request is refused.
    let plan = json!({"steps": [
        {"id": "loop", "repeat": {"max": 2, "until": "fix", "steps": [{"id": "fix", "agent": {"prompt": "Fix it."}}]}},
        {"id": "sum", "agent": {"prompt": "Sum up."}}
    ]});
    let sums = Mutex::new(0);
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("It failed."), say("Done.")], move |body| {
        if !asked(body).contains("Sum up.") {
            return say("Still broken.");
        }
        let mut sums = sums.lock().unwrap();
        *sums += 1;
        if *sums == 1 { refused(429, "rate_limit_error", "no more runs today") } else { say("All fixed.") }
    });
    let (s, wake) = open_saved(&model, &dir, |_| {});
    s.send("go");
    until(&s, &wake, "idle", idle);
    let every_child_once = |s: &Session, when: &str| {
        let flow = s.workflows().remove(0);
        let children: Vec<String> = s.children().into_iter().map(|child| child.id).collect();
        for child in &children {
            assert_eq!(on_card(&flow, child), 1, "{when}: {child} in {:?}", flow.phases);
        }
        children.len()
    };
    // The agent of the first round is no longer the one its step has, and is the run's all the
    // same: an agent the card does not have is listed as if it were nobody's.
    let flow = s.workflows().remove(0);
    assert_eq!(flow.state, FlowState::Failed, "{}", flow.note);
    assert_eq!(every_child_once(&s, "after two rounds"), 3);
    // The run goes on: the replies of both rounds are kept, and the last step's agent runs again.
    // The one that failed stays too.
    s.resume_workflow(&flow.id).unwrap();
    until(&s, &wake, "told", told);
    assert_eq!(s.workflows()[0].state, FlowState::Done);
    assert_eq!(every_child_once(&s, "after it went on"), 4);
    // And in the session that follows, which has the run from its file.
    s.close();
    drop(s);
    let (again, _wake) = open_saved(&model, &dir, |_| {});
    assert!(every_child_once(&again, "after a restart") >= 3);
    again.close();
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_whose_step_names_no_effort_shows_the_chats() {
    let dir = scratch("effort");
    let plan = json!({"steps": [{"id": "ask", "agent": {"prompt": "Say the word."}}]});
    let model = model(vec![workflow("w1", json!({"plan": plan})), say("Done.")], |_| say("swordfish"));
    let (s, wake) = open(&model, &dir, |config| config.effort = Some(Effort::High));
    s.send("go");
    until(&s, &wake, "idle", idle);
    // Its card says the level it runs at, as a Task's child's does: the chat's own.
    let children = s.children();
    assert_eq!((children.len(), children[0].effort), (1, Some(Effort::High)));
    // What is sent for it is as the chat's own requests have it.
    let (chat, agents) = requests(&model);
    for field in ["thinking", "output_config"] {
        assert_eq!(agents[0][field], chat[0][field], "{field}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_running_workflow_agent_honors_refreshed_picture_support() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP9sAAAAASUVORK5CYII=";
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("one.png"), STANDARD.decode(png).unwrap()).unwrap();
    for supported in [false, true] {
        let plan = json!({"steps": [{"id":"inspect", "agent":{
            "prompt":"Read one.png", "model":"haiku", "tools":["Read"]
        }}]});
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(Some(gate));
        let model = model(vec![workflow("run", json!({"plan":plan})), say("Finished.")], move |_| {
            if let Some(gate) = gate.lock().unwrap().take() {
                let read = fake::anthropic_turn(
                    &[],
                    &[Call("picture", "Read", json!({"file_path":"one.png"}))],
                    Tokens::default(),
                );
                Reply::Gate(gate, Box::new(read))
            } else {
                say("Checked.")
            }
        });
        let (s, wake) = open(&model, dir.path(), |config| {
            config.model_images.insert("sonnet".into(), true);
            config.model_images.insert("haiku".into(), !supported);
        });
        s.send("Run the workflow.");
        until(&s, &wake, "workflow agent request", |_, _| !requests(&model).1.is_empty());
        // The endpoint refresh arrives while the step is still waiting for its first answer.
        s.set_model_images(std::collections::HashMap::from([("sonnet".into(), true), ("haiku".into(), supported)]));
        release.send(()).unwrap();
        until(&s, &wake, "workflow finished", idle);
        let (chat, agents) = requests(&model);
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[1]["model"], "haiku");
        assert_eq!(tools_of(&agents[0]), ["Read"]);
        let wire = asked(&agents[1]);
        assert!(wire.contains("picture"));
        assert_eq!(wire.contains(png), supported);
        assert_eq!(wire.contains("image/png"), supported);
        assert_eq!(wire.contains("no confirmed picture support"), !supported);
        assert!(chat.iter().all(|body| !asked(body).contains(png)));
    }
}

#[test]
fn plan_mode_blocks_a_workflow_agent_already_waiting_for_a_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut plan = checks(&["one", "two"]);
    plan["budget"]["parallel"] = json!(2);
    let (release, gate) = gate();
    let model =
        model(vec![workflow("w", json!({"plan":plan})), say("Started.")], move |body| held(&gate, checked(body)));
    let (s, wake) = open(&model, dir.path(), no_wait);
    s.set_subagent_limit(1);
    s.send("run the workflow");
    until(&s, &wake, "one running and one waiting", |_, s| requests(&model).1.len() == 1 && s.children().len() == 2);
    let waiting = s.children().into_iter().find(|c| c.state == ChildState::Waiting).unwrap();
    // Simulate a live policy change after admission, before the waiting child gets its slot.
    s.rules().write().unwrap().plan = true;
    release.send(()).unwrap();
    until(&s, &wake, "workflow settled", |_, s| !s.has_active_children());
    assert_eq!(requests(&model).1.len(), 1, "a queued agent made a request in Plan mode");
    assert!(s.child(&waiting.id).is_none(), "the waiting child opened a session");
}

#[test]
fn plan_mode_blocks_a_workflows_next_agent_step_before_registration() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({"steps":[
        {"id":"first", "agent":{"prompt":"Check first"}},
        {"id":"later", "agent":{"prompt":"Check later"}}
    ]});
    let (release, gate) = gate();
    let model =
        model(vec![workflow("w", json!({"plan":plan})), say("Started.")], move |body| held(&gate, checked(body)));
    let (s, wake) = open(&model, dir.path(), no_wait);
    s.send("run the workflow");
    until(&s, &wake, "first step running", |_, _| asked_about(&model, "Check first") == 1);
    assert_eq!(s.children().len(), 1);
    s.rules().write().unwrap().plan = true;
    release.send(()).unwrap();
    until(&s, &wake, "workflow settled", |_, s| !s.has_active_children());
    assert_eq!(asked_about(&model, "Check later"), 0, "the next step ran in Plan mode");
    assert_eq!(s.children().len(), 1, "the denied step registered a child");
    assert_ne!(s.workflows()[0].state, FlowState::Done);
}
