//! Workflows (docs/NATIVE-WORKFLOWS.md): the model writes a plan, the engine here runs it in the
//! background, and only the result comes back into the chat. Steps that need no model (finding,
//! searching, reading, filtering) cost nothing; steps that need one start agents through
//! [`Subagents`], so the tab's subagent limit, its permission rules, Stop, undo and the tab's
//! closing hold for them as for a Task's child. An agent here is lean: it gets a few lines of
//! instructions and only the tools its step names, in place of the tab's whole prompt.
//!
//! Where it stands is kept beside the children's files (`<session>.agents/<flow id>.json`): the
//! plan and every finished agent's reply. A run that was cut off goes on from there, and an agent
//! whose prompt is still the same is not run again.

mod plan;
mod steps;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::Usage;
use crate::panics::{self, Mutex};
use crate::subagents::{Lean, LeanRun, NoStart, Subagents};
use crate::tools::shells::{Background, WILL_HEAR};
use crate::tools::{Context, Until};

use plan::{AgentSpec, Kind, Phase, Plan, Source, Step};
use steps::Out;

pub use plan::{DEFAULT_AGENTS, DEFAULT_TOKENS, MAX_AGENTS, MAX_TOKENS};

pub const NAME: &str = "Workflow";
pub(crate) const STARTED: &str = "Workflow running in the background with ID: ";
/// What the model reads of a run that the session's closing cut off.
pub(crate) const LOST: &str = "It can go on where it was, but only if the user asks for that: then call Workflow with its \
     id and action resume. Agents that had finished are not run again.";
/// And of a result too long for one notice.
pub(crate) const CUT: &str = "Only the end of its result is here. Workflow with its id, action read and a step gives that \
     step's whole output.";
const CLOSED: &str = "The session closed while it ran.";
/// What the model reads of a run that ended at its limit.
const PAST_LIMIT: &str = "Only the user can let it go on past the limit, with Resume on its card in the Agents tab; \
     agents that answered are not run again. Say what is missing and let the user decide.";
/// And of one whose next step is sized above its whole limit: going on cannot help.
const TOO_LARGE: &str = "Going on would end the same way. Say what it needs, and send the plan again with a higher \
     budget.tokens or with fewer or smaller items.";
/// And of one the user stopped or paused on its card: the model's own resume does not lift that.
const USER_STOPPED: &str = "The user stopped it. Only the user lets it go on, with Resume on its card in the Agents tab; \
     agents that answered are not run again.";
const USER_PAUSED: &str = "The user paused it. Only the user lets it go on, with Resume on its card in the Agents tab.";
/// The file, beside the runs' own, that keeps whether the user turned workflows on for the chat.
const CHOICE: &str = "workflows-mode.json";
/// The folder under `.claude`, in the project and in the user's home, that holds saved workflows.
/// Not Claude Code's own `workflows` folder: the files there are scripts of another kind.
const SAVED: &str = "switch-workflows";

/// The tool's description: every request of every chat carries it, so it is a few sentences and
/// the plan's form is given on demand ([`plan::help`]). It names Task, because a model that is
/// asked for a workflow otherwise takes the tool it knows, and it says who reads the files,
/// because a model that has read them sees no use in a workflow any more: in the measurement a
/// small model read the files and gave each to a subagent, and with Task ruled out read them and
/// answered alone (docs/NATIVE-WORKFLOWS.md, "What was measured").
const ASKED: &str = "Runs a workflow, a plan of steps and agents, in the background and returns only its result. When the \
     user asks for a workflow, use this and not Task, and read no files for it yourself: its steps read them for its \
     agents. Otherwise do not use it. Call it with {\"help\": true} first for the plan's form.";
/// The same where the user turned workflows on for the chat: the model decides by itself.
const FREE: &str = "Runs a workflow, a plan of steps and agents, in the background and returns only its result. Use it by \
     yourself in place of several Task calls for wide work: many files or items for independent agents, or several \
     checks of the same material. Read no files for it yourself: its steps read them for its agents, which costs far \
     less. Not for what a few tool calls do. Call it with {\"help\": true} first for the plan's form.";

/// What an agent is told in place of the tab's prompt.
const LEAN: &str = "You do one step of a larger job that a program runs. Do exactly what the message asks and reply with \
     the result only: no greeting, no account of what you did, and nothing about what you could not do unless it \
     changes the result. Only the program reads your reply, and it reads only your last message.";

/// Characters of a reply that are kept, of the result that goes into the chat, and of a step's
/// output that one `read` call gives.
const REPLY_MAX: usize = 24_000;
const RESULT_MAX: usize = 8_000;
const READ_MAX: usize = 30_000;
/// From this many characters shared by the agents of a step, the shared part goes into their
/// instructions, where a provider's cache can hold it: about a thousand tokens, below which no
/// provider caches a prefix.
const SHARE_CHARS: usize = 4_000;
/// And from this many the first agent starts alone and the others wait for its first answer:
/// they then read the shared part from the cache.
const WARM_CHARS: usize = 16_000;
/// How long the call that starts a run waits for it: a run that ends within this answers in the
/// call itself, which saves the model call a later notice costs. A longer one goes on in the
/// background.
const QUICK: Duration = Duration::from_secs(30);
/// What an estimate takes a reply, a tool's definition and a tool call's round for, in tokens.
const REPLY_TOKENS: u64 = 700;
const TOOL_TOKENS: u64 = 450;
const ROUND_TOKENS: u64 = 1_200;
/// How long a step without a model may take: a folder that does not answer ends the step, not
/// the run's way to an end.
const STEP_TIME: Duration = Duration::from_secs(135);

pub fn description(free: bool) -> &'static str {
    if free { FREE } else { ASKED }
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "help": {"type": "boolean"},
            "plan": {"type": "object"},
            "saved": {"type": "string"},
            "args": {"type": "object"},
            "dry_run": {"type": "boolean"},
            "id": {"type": "string"},
            "action": {"type": "string", "enum": ["status", "read", "stop", "pause", "resume"]},
            "step": {"type": "string"}
        },
        "additionalProperties": false
    })
}

/// Where a workflow stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowState {
    Running,
    /// No new agent starts; those that run finish.
    Paused,
    Done,
    Failed,
    Stopped,
    /// It reached its limit of tokens or agents and ended with what it had.
    Limit,
    /// The session closed while it ran.
    Interrupted,
}

impl FlowState {
    pub fn word(self) -> &'static str {
        match self {
            FlowState::Running => "running",
            FlowState::Paused => "paused",
            FlowState::Done => "done",
            FlowState::Failed => "failed",
            FlowState::Stopped => "stopped",
            FlowState::Limit => "limit reached",
            FlowState::Interrupted => "interrupted",
        }
    }

    /// It does not run and can go on ([`Workflows::resume`]).
    pub fn resumable(self) -> bool {
        matches!(self, FlowState::Failed | FlowState::Stopped | FlowState::Limit | FlowState::Interrupted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Waiting,
    Running,
    Done,
    Failed,
    Stopped,
    /// Its `if` or `unless` said no.
    Skipped,
}

impl StepState {
    pub fn word(self) -> &'static str {
        match self {
            StepState::Waiting => "waiting",
            StepState::Running => "running",
            StepState::Done => "done",
            StepState::Failed => "failed",
            StepState::Stopped => "stopped",
            StepState::Skipped => "skipped",
        }
    }
}

/// One workflow as the window shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowInfo {
    pub id: String,
    pub name: String,
    /// The tool call that started it.
    pub call: String,
    pub state: FlowState,
    /// Why it ended as it did.
    pub note: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    /// The model calls of all its agents, summed.
    pub usage: Usage,
    /// What counts against its limit of tokens: input not read from the cache, plus output, over
    /// its runs since the user last resumed it.
    pub spent: u64,
    pub limit_tokens: u64,
    /// The agents it started, over all its runs.
    pub agents: u32,
    /// Those that count against its limit of agents: since the user last resumed it.
    pub counted_agents: u32,
    pub limit_agents: u32,
    /// What the run under way is sized at, once its steps without a model have run on the side.
    pub expected: Option<Expected>,
    /// It ended because a step is sized above its whole limit: going on would end the same way.
    pub too_large: bool,
    pub phases: Vec<Vec<StepInfo>>,
}

/// What a run is expected to start and use. Both are the least it will when it runs through: a
/// loop is counted for one round, a step that reads agents' replies is sized without them, a step
/// whose items are replies counts no agents, a step whose `if` or `unless` waits for a reply is
/// not counted, and neither are the agents' replies and tool calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    /// The agents the plan's steps would start with what they found.
    pub agents: u32,
    /// The most the plan can start at all.
    pub most_agents: u32,
    /// Tokens of the kind the limit counts.
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepInfo {
    pub id: String,
    pub kind: &'static str,
    pub state: StepState,
    /// 0, or 1 for a step inside a repeat.
    pub depth: u8,
    /// What it gave or why it failed, in a few words.
    pub detail: String,
    pub agents: Vec<AgentInfo>,
    /// The agents it started before those: in an earlier round of its loop, or in a run that
    /// ended before the one that goes on. They are the run's all the same, each with a session to
    /// open, and none of them is among `agents` too.
    pub earlier: Vec<AgentInfo>,
}

impl StepInfo {
    /// The agents it has are of a round or a run that is over: those that started stay with it
    /// as earlier ones, as they ended.
    fn retire(&mut self) {
        for mut agent in std::mem::take(&mut self.agents) {
            let known = |a: &AgentInfo| a.child.is_some() && a.child == agent.child;
            if agent.child.is_none() || self.earlier.iter().any(known) {
                continue;
            }
            if matches!(agent.state, StepState::Waiting | StepState::Running) {
                agent.state = StepState::Stopped;
            }
            self.earlier.push(agent);
        }
    }

    /// The agent with the session `child` is one of those it has now, and so no earlier one.
    fn has_again(&mut self, child: &str) {
        self.earlier.retain(|a| a.child.as_deref() != Some(child));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentInfo {
    /// Its session, to open ([`crate::Session::child`]); none before it started.
    pub child: Option<String>,
    pub label: String,
    pub model: String,
    pub state: StepState,
    pub usage: Usage,
    /// Its reply was kept from an earlier run.
    pub kept: bool,
}

/// What ends a run early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    Stop,
    Limit,
    /// The session closes: the run stays as it is, to go on later.
    Closing,
    /// Its prompt was undone.
    Gone,
}

/// The user's own word on a run's card, which the model's resume does not lift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Stopped,
    Paused,
}

impl Held {
    fn said(self) -> &'static str {
        match self {
            Held::Stopped => USER_STOPPED,
            Held::Paused => USER_PAUSED,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ctl {
    paused: bool,
    halt: Option<Halt>,
}

enum End {
    Halt(Halt),
    Failed(String),
    Limit(String),
}

enum Fail {
    Halt(Halt),
    Own(String),
}

/// A finished agent, as the state file keeps it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Saved {
    /// Of what it was asked, so that a changed prompt runs again.
    hash: String,
    out: String,
    child: String,
    model: String,
}

/// An agent that started, as the state file keeps it for the run's card: one that gave no reply
/// to keep, or gave it in an earlier round, has no other place there.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Seen {
    step: String,
    child: String,
    label: String,
    #[serde(default)]
    model: String,
    /// [`StepState::word`].
    state: String,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct SavedUsage {
    input: u64,
    output: u64,
    reasoning: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    calls: u32,
}

impl From<Usage> for SavedUsage {
    fn from(u: Usage) -> Self {
        SavedUsage {
            input: u.input,
            output: u.output,
            reasoning: u.reasoning,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
            calls: u.calls,
        }
    }
}

impl From<SavedUsage> for Usage {
    fn from(u: SavedUsage) -> Self {
        Usage {
            input: u.input,
            output: u.output,
            reasoning: u.reasoning,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
            calls: u.calls,
        }
    }
}

/// The state file.
#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    v: u32,
    id: String,
    call: String,
    #[serde(default)]
    launch: Option<String>,
    plan: Value,
    state: String,
    #[serde(default)]
    note: String,
    started_ms: i64,
    #[serde(default)]
    ended_ms: Option<i64>,
    #[serde(default)]
    runs: u32,
    #[serde(default)]
    usage: SavedUsage,
    #[serde(default)]
    agents: u32,
    /// What its limits have counted so far: tokens and agents.
    #[serde(default)]
    spent: u64,
    #[serde(default)]
    counted: u32,
    #[serde(default)]
    done: HashMap<String, Saved>,
    /// Every agent that started. A file from before this was kept has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen: Vec<Seen>,
    #[serde(default)]
    result: Option<String>,
    /// "stopped" or "paused": the user's own word on its card ([`Held`]).
    #[serde(default)]
    held: Option<String>,
    #[serde(default)]
    too_large: bool,
}

struct Inner {
    state: FlowState,
    note: String,
    ended_ms: Option<i64>,
    view: Vec<Vec<StepInfo>>,
    outs: HashMap<String, Out>,
    /// What its limits count: over its runs, since the user last resumed it.
    spent: u64,
    agents: u32,
    /// Over every run.
    usage: Usage,
    all_agents: u32,
    done: HashMap<String, Saved>,
    failures: Vec<String>,
    active: Vec<Arc<LeanRun>>,
    runs: u32,
    work: Option<Arc<Background>>,
    result: Option<String>,
    /// An engine task drives it.
    running: bool,
    /// The call that started the run still waits for it ([`QUICK`]).
    caller_waits: bool,
    /// The run ended while its call waited: the call gives the result, and no notice does.
    delivered: bool,
    /// The user stopped or paused it: only the user lets it go on.
    held: Option<Held>,
    /// A step is sized above the whole limit.
    too_large: bool,
    /// What the agent steps that run now were sized at and have used of it, by step: the part
    /// not used yet is not there for a step that starts beside them.
    reserved: HashMap<String, (u64, u64)>,
    /// The model calls, by agent, that gave no token counts, each with the estimate it was taken
    /// for (the size of its request, and a reply), and the tokens of `spent` that are such
    /// estimates.
    guesses: HashMap<String, Vec<u64>>,
    guessed: u64,
    /// What the run under way is sized at: agents and tokens ([`Expected`]).
    expected: Option<(u32, u64)>,
    /// In a sizing for the card ([`Flow::least`]): the steps whose output hangs on a reply that
    /// no agent has given yet. What they give here is at most what they will give in the run.
    open: std::collections::HashSet<String>,
}

struct Flow {
    id: String,
    call: String,
    launch: Option<String>,
    position: usize,
    /// The prompt whose turn started the run under way: undo files its agents' changes under that.
    anchor: Mutex<Option<String>>,
    plan: Plan,
    raw: Value,
    started_ms: i64,
    /// Checks and estimates only: no agent starts and nothing is kept.
    dry: bool,
    /// A dry run that sizes a run for its card ([`Workflows::size`]): it counts only what the run
    /// is sure to take, so that the card's "or more" is true. A step whose running hangs on a
    /// reply that is not there yet is not counted, whichever way its condition reads, and
    /// neither are the allowances a limit is sized with ([`estimate`]).
    least: bool,
    ctl: tokio::sync::watch::Sender<Ctl>,
    cancel: Mutex<CancellationToken>,
    gate: tokio::sync::Semaphore,
    inner: Mutex<Inner>,
    ended: tokio::sync::Notify,
    /// Held while the state file is written. True once an undo that is final took the run away:
    /// nothing writes its file again.
    gone: Mutex<bool>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// FNV-1a: the same on every build, which the standard hasher does not promise.
fn hash(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.bytes().chain(std::iter::once(0xff)) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

fn tokens(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// What a call's counts add to a run's limit: input not read from the cache, plus output.
fn counted(u: &Usage) -> u64 {
    u.input.saturating_sub(u.cache_read.unwrap_or(0)) + u.output
}

fn kind_word(kind: &Kind) -> &'static str {
    match kind {
        Kind::Glob { .. } => "glob",
        Kind::Grep { .. } => "grep",
        Kind::Read { .. } => "read",
        Kind::List(_) => "list",
        Kind::Text(_) => "text",
        Kind::Lines { .. } => "lines",
        Kind::Agent(_) => "agent",
        Kind::Agents { .. } => "agents",
        Kind::Repeat { .. } => "repeat",
    }
}

/// The steps whose output `step` reads: in its text or prompt, as its lines or as its list.
fn reads(step: &Step) -> Vec<&str> {
    fn named(text: &str) -> Vec<&str> {
        plan::placeholders(text).into_iter().map(|(_, name)| name).filter(|name| *name != "item").collect()
    }
    match &step.kind {
        Kind::Text(text) => named(text),
        Kind::Lines { from, .. } => from.iter().map(String::as_str).collect(),
        Kind::Read { files: Source::Step(id), .. } => vec![id],
        Kind::Agent(spec) => named(&spec.prompt),
        Kind::Agents { each, spec, .. } => {
            let mut ids = named(&spec.prompt);
            if let Source::Step(id) = each {
                ids.push(id);
            }
            ids
        }
        // What a loop gives hangs on the steps inside it, which have not run when it starts.
        Kind::Repeat { phases, .. } => phases.iter().flatten().map(|inside| inside.id.as_str()).collect(),
        _ => Vec::new(),
    }
}

fn view_of(phases: &[Phase], depth: u8, into: &mut Vec<StepInfo>) {
    for step in phases.iter().flatten() {
        into.push(StepInfo {
            id: step.id.clone(),
            kind: kind_word(&step.kind),
            state: StepState::Waiting,
            depth,
            detail: String::new(),
            agents: Vec::new(),
            earlier: Vec::new(),
        });
        if let Kind::Repeat { phases, .. } = &step.kind {
            view_of(phases, depth + 1, into);
        }
    }
}

fn view(plan: &Plan) -> Vec<Vec<StepInfo>> {
    plan.phases
        .iter()
        .map(|phase| {
            let mut steps = Vec::new();
            view_of(std::slice::from_ref(phase), 0, &mut steps);
            steps
        })
        .collect()
}

impl Flow {
    /// A run of `plan` that nothing has started yet. Where it stands in the conversation, and
    /// whether it is a dry run, is set by who makes it.
    fn new(id: String, call: &str, plan: Plan, raw: Value) -> Flow {
        Flow {
            id,
            call: call.to_owned(),
            launch: None,
            position: 0,
            anchor: Mutex::new(None),
            gate: tokio::sync::Semaphore::new(plan.budget.parallel),
            inner: Mutex::new(Inner {
                state: FlowState::Running,
                note: String::new(),
                ended_ms: None,
                view: view(&plan),
                outs: HashMap::new(),
                spent: 0,
                agents: 0,
                usage: Usage::default(),
                all_agents: 0,
                done: HashMap::new(),
                failures: Vec::new(),
                active: Vec::new(),
                runs: 1,
                work: None,
                result: None,
                running: false,
                caller_waits: false,
                delivered: false,
                held: None,
                too_large: false,
                reserved: HashMap::new(),
                guesses: HashMap::new(),
                guessed: 0,
                expected: None,
                open: std::collections::HashSet::new(),
            }),
            plan,
            raw,
            started_ms: now_ms(),
            dry: false,
            least: false,
            ctl: tokio::sync::watch::channel(Ctl { paused: false, halt: None }).0,
            cancel: Mutex::new(CancellationToken::new()),
            ended: tokio::sync::Notify::new(),
            gone: Mutex::new(false),
        }
    }

    fn halted(&self) -> Option<Halt> {
        self.ctl.borrow().halt
    }

    /// Waits while the run is paused. An error when it was told to end.
    async fn go(&self) -> Result<(), Halt> {
        let mut ctl = self.ctl.subscribe();
        let now = ctl.wait_for(|c| !c.paused || c.halt.is_some()).await.map(|c| *c);
        match now {
            Ok(Ctl { halt: Some(halt), .. }) => Err(halt),
            Ok(_) => Ok(()),
            Err(_) => Err(Halt::Stop),
        }
    }

    fn step(&self, id: &str, change: impl FnOnce(&mut StepInfo)) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(step) = inner.view.iter_mut().flatten().find(|s| s.id == id) {
            change(step);
        }
    }

    fn agent(&self, id: &str, index: usize, change: impl FnOnce(&mut AgentInfo)) {
        self.step(id, |step| {
            if let Some(agent) = step.agents.get_mut(index) {
                change(agent);
            }
        });
    }

    fn out(&self, id: &str) -> Out {
        self.inner.lock().unwrap().outs.get(id).cloned().unwrap_or_default()
    }

    /// In a sizing for the card: whether what one of the steps `ids` gives hangs on a reply that
    /// no agent has given yet. Never in a run or in a dry run the model asked for.
    fn hangs_on(&self, ids: &[&str]) -> bool {
        self.least && {
            let inner = self.inner.lock().unwrap();
            ids.iter().any(|id| inner.open.contains(*id))
        }
    }

    /// And `step` gives what hangs on one too, as every step inside it does.
    fn hang(&self, step: &Step) {
        fn ids(step: &Step, into: &mut Vec<String>) {
            into.push(step.id.clone());
            if let Kind::Repeat { phases, .. } = &step.kind {
                phases.iter().flatten().for_each(|inside| ids(inside, into));
            }
        }
        if self.least {
            let mut all = Vec::new();
            ids(step, &mut all);
            self.inner.lock().unwrap().open.extend(all);
        }
    }

    /// `text` with every `{{id}}` put in, and `{{item}}` where there is one.
    fn fill(&self, text: &str, item: Option<&str>) -> String {
        let inner = self.inner.lock().unwrap();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (range, name) in plan::placeholders(text) {
            out.push_str(&text[at..range.start]);
            match (name, item) {
                ("item", Some(item)) => out.push_str(item),
                ("item", None) => {}
                (id, _) => {
                    let joined = inner.outs.get(id).map(Out::joined).unwrap_or_default();
                    out.push_str(&steps::cut(joined, plan::MAX_ITEM));
                }
            }
            at = range.end;
        }
        out.push_str(&text[at..]);
        out
    }

    fn info(&self) -> FlowInfo {
        let inner = self.inner.lock().unwrap();
        let state = match inner.state {
            FlowState::Running if self.ctl.borrow().paused && inner.running => FlowState::Paused,
            other => other,
        };
        FlowInfo {
            id: self.id.clone(),
            name: self.plan.name.clone(),
            call: self.call.clone(),
            state,
            note: inner.note.clone(),
            started_ms: self.started_ms,
            ended_ms: inner.ended_ms,
            usage: inner.usage,
            spent: inner.spent,
            limit_tokens: self.plan.budget.tokens,
            agents: inner.all_agents,
            counted_agents: inner.agents,
            limit_agents: self.plan.budget.agents,
            expected: inner.expected.filter(|_| inner.running).map(|(agents, tokens)| Expected {
                agents,
                most_agents: self.plan.most_agents().max(agents),
                tokens,
            }),
            too_large: inner.too_large,
            phases: inner.view.clone(),
        }
    }

    /// Takes an agent's model calls that ended without token counts for what they sent, and a
    /// reply each: what was taken for the agent before is put right, up or down. `sent` has for
    /// each call what its request held that the agent's request before it had not, since the
    /// rest is taken to be read from the cache, as it is where the endpoint counts; the whole
    /// request where there is no such start ([`Lean::goes_on`]). Whether the run is over its
    /// limit with that.
    fn guess(&self, key: &str, sent: &[u64]) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let taken: Vec<u64> = sent.iter().map(|request| request + REPLY_TOKENS).collect();
        let now: u64 = taken.iter().sum();
        let had: u64 = inner.guesses.get(key).map_or(0, |had| had.iter().sum());
        if now >= had {
            (inner.spent, inner.guessed) = (inner.spent + (now - had), inner.guessed + (now - had));
        } else {
            let less = had - now;
            (inner.spent, inner.guessed) = (inner.spent.saturating_sub(less), inner.guessed.saturating_sub(less));
        }
        if taken.is_empty() {
            inner.guesses.remove(key);
        } else {
            inner.guesses.insert(key.to_owned(), taken);
        }
        inner.spent > self.plan.budget.tokens
    }
}

/// What an agent step was sized at is kept from the steps beside it for as long as it runs.
struct Reserved<'a>(&'a Flow, &'a str);

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.0.inner.lock() {
            inner.reserved.remove(self.1);
        }
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct Workflows {
    subagents: Arc<Subagents>,
    cx: Arc<Context>,
    /// Where the state files are kept: the folder of the children's files. None in a session
    /// without a file, whose runs cannot go on after it.
    dir: Option<PathBuf>,
    /// The model hears of a run's end, so a run does not hold its call ([`crate::Config::wake`]).
    wake: bool,
    /// How long a call waits for the run it started ([`QUICK`]).
    quick: Duration,
    home: Option<PathBuf>,
    /// The user turned workflows on for the chat: the model decides by itself.
    free: AtomicBool,
    flows: Mutex<Vec<Arc<Flow>>>,
    /// Those a staged undo took away, for a redo.
    undone: Mutex<Vec<Arc<Flow>>>,
    notify: OnceLock<Notify>,
}

impl Workflows {
    /// The workflows of a session with `config`, whose agents `subagents` runs and whose state
    /// files `dir` holds.
    pub(crate) fn new(
        subagents: Arc<Subagents>,
        cx: Arc<Context>,
        dir: Option<PathBuf>,
        config: &crate::Config,
    ) -> Workflows {
        #[cfg(any(test, feature = "fake"))]
        let quick = config.workflow_wait.unwrap_or(QUICK);
        #[cfg(not(any(test, feature = "fake")))]
        let quick = QUICK;
        // What the user chose for this chat, where a session before this one kept it.
        let chosen = dir
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(CHOICE)).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|choice| choice["free"].as_bool());
        Workflows {
            subagents,
            cx,
            dir,
            wake: config.wake,
            quick,
            home: config.claude_home.clone(),
            free: AtomicBool::new(chosen.unwrap_or(config.workflows)),
            flows: Mutex::default(),
            undone: Mutex::default(),
            notify: OnceLock::new(),
        }
    }

    pub(crate) fn set_notify(&self, notify: Notify) {
        let _ = self.notify.set(notify);
    }

    fn changed(&self) {
        if let Some(notify) = self.notify.get() {
            notify();
        }
    }

    pub(crate) fn free(&self) -> bool {
        self.free.load(Ordering::Acquire)
    }

    /// The chat's choice, kept beside its runs' files for the next session on it (a model change,
    /// a restart). A failure costs only that this session's choice ends with it.
    pub(crate) fn set_free(&self, free: bool) {
        self.free.store(free, Ordering::Release);
        if let Some(dir) = &self.dir {
            let _ = crate::tools::write_atomic(&dir.join(CHOICE), json!({"free": free}).to_string().as_bytes());
        }
    }

    pub(crate) fn list(&self) -> Vec<FlowInfo> {
        self.flows.lock().unwrap().iter().map(|f| f.info()).collect()
    }

    /// A run is under way: the session is not replaced meanwhile.
    pub(crate) fn has_active(&self) -> bool {
        self.flows.lock().unwrap().iter().any(|f| f.inner.lock().unwrap().running)
    }

    /// The workflow `id` names: its own id, or the id of one of its runs in the background.
    fn find(&self, id: &str) -> Option<Arc<Flow>> {
        let id = id.trim();
        self.flows
            .lock()
            .unwrap()
            .iter()
            .find(|f| id == f.id || id.strip_prefix(f.id.as_str()).is_some_and(|rest| rest.starts_with('_')))
            .cloned()
    }

    fn file(&self, id: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(format!("{id}.json")))
    }

    /// Writes where `flow` stands. A failure costs only that the run cannot go on after a restart.
    fn save(&self, flow: &Flow) {
        if flow.dry {
            return;
        }
        let Some(path) = self.file(&flow.id) else { return };
        let text = {
            let inner = flow.inner.lock().unwrap();
            let state = match inner.state {
                FlowState::Running | FlowState::Paused | FlowState::Interrupted => "running",
                FlowState::Done => "done",
                FlowState::Failed => "failed",
                FlowState::Stopped => "stopped",
                FlowState::Limit => "limit",
            };
            serde_json::to_string(&File {
                v: 1,
                id: flow.id.clone(),
                call: flow.call.clone(),
                launch: flow.launch.clone(),
                plan: flow.raw.clone(),
                state: state.into(),
                note: inner.note.clone(),
                started_ms: flow.started_ms,
                ended_ms: inner.ended_ms,
                runs: inner.runs,
                usage: inner.usage.into(),
                agents: inner.all_agents,
                spent: inner.spent,
                counted: inner.agents,
                done: inner.done.clone(),
                seen: seen(&inner.view),
                result: inner.result.clone(),
                held: inner.held.map(|held| if held == Held::Paused { "paused" } else { "stopped" }.to_owned()),
                too_large: inner.too_large,
            })
        };
        let Ok(text) = text else { return };
        // The plan is the model's own writing and may repeat a key it met.
        let text = self.subagents.masked(&text);
        let gone = flow.gone.lock().unwrap();
        if !*gone {
            let _ = crate::tools::write_atomic(&path, text.as_bytes());
        }
    }

    /// Takes the runs the session's folder holds: of the tool calls the conversation still has.
    /// One that was running when the session closed is interrupted, and can go on. `undone`, the
    /// first message a staged undo hides, keeps what it hides for a redo. Read again when the
    /// session takes its file over from another window: a run no engine drives here is then as
    /// its file has it now, since that window may have gone on with it.
    pub(crate) fn restore(&self, conversation: &Conversation, undone: Option<&str>) {
        let Some(dir) = &self.dir else { return };
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut places = HashMap::new();
        let mut cut = usize::MAX;
        for (i, m) in conversation.messages().iter().enumerate() {
            if undone.is_some() && m.id.as_deref() == undone {
                cut = cut.min(i);
            }
            if !crate::history::inherited(m)
                && let Some(launch) = crate::news::launch(m)
            {
                places.insert(launch, i);
            }
        }
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !(name.starts_with("flow_") && name.ends_with(".json")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Ok(file) = serde_json::from_str::<File>(&text) else { continue };
            // One whose call is gone was undone or cleared away with its conversation.
            let Some(&position) = file.launch.as_ref().and_then(|launch| places.get(launch)) else { continue };
            let Ok(plan) = Plan::parse(&file.plan) else { continue };
            if file.v != 1 || format!("{}.json", file.id) != name {
                continue;
            }
            let mut flow = Flow::new(file.id, &file.call, plan, file.plan);
            (flow.launch, flow.position, flow.started_ms) = (file.launch, position, file.started_ms);
            {
                let mut inner = flow.inner.lock().unwrap();
                (inner.state, inner.note) = match file.state.as_str() {
                    "done" => (FlowState::Done, file.note),
                    "failed" => (FlowState::Failed, file.note),
                    "stopped" => (FlowState::Stopped, file.note),
                    "limit" => (FlowState::Limit, file.note),
                    _ => (FlowState::Interrupted, "The session closed while it ran.".to_owned()),
                };
                inner.ended_ms = file.ended_ms;
                inner.runs = file.runs.max(1);
                inner.usage = file.usage.into();
                inner.all_agents = file.agents;
                (inner.spent, inner.agents) = (file.spent, file.counted);
                inner.done = file.done;
                inner.result = file.result;
                inner.held = match file.held.as_deref() {
                    Some("paused") => Some(Held::Paused),
                    Some(_) => Some(Held::Stopped),
                    None => None,
                };
                inner.too_large = file.too_large && inner.state == FlowState::Limit;
                kept_view(&flow.plan, &mut inner, &file.seen);
            }
            found.push(Arc::new(flow));
        }
        found.sort_by_key(|f| (f.position, f.started_ms));
        let mut flows = self.flows.lock().unwrap();
        let mut undone = self.undone.lock().unwrap();
        // One that an engine drives here stays. Any other gives way to what its file says now.
        let drives = |live: &Arc<Flow>| live.inner.lock().unwrap().running;
        found.retain(|f| !flows.iter().chain(undone.iter()).any(|live| live.id == f.id && drives(live)));
        flows.retain(|live| !found.iter().any(|f| f.id == live.id));
        undone.retain(|live| !found.iter().any(|f| f.id == live.id));
        let hidden: Vec<Arc<Flow>> = found.extract_if(.., |f| f.position >= cut).collect();
        flows.extend(found);
        flows.sort_by_key(|f| (f.position, f.started_ms));
        undone.extend(hidden);
    }

    /// The turns of `prompts` are undone: a run that one of them let go on ends with them, as
    /// what a turn started does. Its call is of an earlier turn, so the run itself stays, stopped.
    /// Its agents of those turns end too, also where the run itself is over. What they left in
    /// the background the session ends by the turn it was started in
    /// ([`crate::tools::shells::Shells::kill_undone_turns`]): no command of an undone turn runs on.
    pub(crate) fn undone_turns(&self, prompts: &[String]) {
        let went_on: Vec<Arc<Flow>> = {
            let flows = self.flows.lock().unwrap();
            let of_them = |f: &&Arc<Flow>| {
                f.inner.lock().unwrap().running
                    && f.anchor.lock().unwrap().as_ref().is_some_and(|a| prompts.contains(a))
            };
            flows.iter().filter(of_them).cloned().collect()
        };
        for flow in &went_on {
            self.halt(flow, Halt::Gone);
        }
        self.subagents.discard_lean_of(prompts);
        if !went_on.is_empty() {
            self.changed();
        }
    }

    /// The runs the turns from `at` started go, as their agents do ([`Subagents::discard_from`]).
    /// Until the undo is `last` a redo brings them back, to go on.
    pub(crate) fn discard_from(&self, at: usize, last: bool) {
        let gone: Vec<Arc<Flow>> = {
            let mut flows = self.flows.lock().unwrap();
            flows.extract_if(.., |f| f.position >= at).collect()
        };
        for flow in &gone {
            self.halt(flow, Halt::Gone);
        }
        let mut undone = self.undone.lock().unwrap();
        undone.extend(gone);
        if last {
            for flow in undone.drain(..) {
                // Under the lock a write of the file holds, so that none comes after this.
                let mut no_file = flow.gone.lock().unwrap();
                *no_file = true;
                if let Some(file) = self.file(&flow.id) {
                    let _ = std::fs::remove_file(file);
                }
            }
        }
        drop(undone);
        self.changed();
    }

    /// Every run that is under way stops, as every subagent does: at the user's Stop of the turn,
    /// which holds automatic work by itself until their next message, or (`held`) at the user's
    /// stop of the subagents alone, where the turn goes on. There the runs are held as the card's
    /// Stop holds one ([`Self::stop`]), or the model would let them go on in the same turn.
    pub(crate) fn stop_all(&self, held: bool) {
        let running: Vec<Arc<Flow>> = {
            let flows = self.flows.lock().unwrap();
            let stops = |f: &&Arc<Flow>| {
                let mut inner = f.inner.lock().unwrap();
                if inner.running && held {
                    inner.held = Some(Held::Stopped);
                }
                inner.running
            };
            flows.iter().filter(stops).cloned().collect()
        };
        for flow in &running {
            self.halt(flow, Halt::Stop);
        }
        if !running.is_empty() {
            self.changed();
        }
    }

    /// The session closes or is replaced: what runs is left as it stands in its file, to go on in
    /// the next session on it.
    pub(crate) fn close(&self) {
        let running: Vec<Arc<Flow>> =
            self.flows.lock().unwrap().iter().filter(|f| f.inner.lock().unwrap().running).cloned().collect();
        for flow in &running {
            self.halt(flow, Halt::Closing);
        }
    }

    /// Waits, at most `limit`, until the runs that [`Self::close`] ended have written their
    /// state: the last save has what the limits counted of an agent that was cut off, and the
    /// next session on the file would else read the run as it stood before. Not on a thread of
    /// the runtime, which the runs end on.
    pub(crate) fn wait_closed(&self, limit: Duration) {
        let deadline = std::time::Instant::now() + limit;
        let running = || self.flows.lock().unwrap().iter().any(|f| f.inner.lock().unwrap().running);
        while running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn bring_back(&self) {
        let back: Vec<Arc<Flow>> = self.undone.lock().unwrap().drain(..).collect();
        let mut flows = self.flows.lock().unwrap();
        flows.extend(back);
        flows.sort_by_key(|f| (f.position, f.started_ms));
        drop(flows);
        self.changed();
    }

    /// Tells `flow` to end. Its agents that run are stopped, except at a limit: there a model call
    /// under way ends and its reply counts, since it is paid for either way, and no agent is let
    /// make another ([`Lean::goes_on`]). A stop or an undo that comes while it ends at a limit
    /// takes the limit's place: the run then ends stopped, and nobody is told of it.
    fn halt(&self, flow: &Flow, why: Halt) {
        flow.ctl.send_modify(|c| {
            if c.halt.is_none() || (c.halt == Some(Halt::Limit) && matches!(why, Halt::Stop | Halt::Gone)) {
                c.halt = Some(why);
            }
        });
        flow.cancel.lock().unwrap().cancel();
        if why == Halt::Limit {
            return;
        }
        let active = flow.inner.lock().unwrap().active.clone();
        for run in active {
            match why {
                Halt::Gone => self.subagents.discard_lean(&run),
                _ => self.subagents.stop_lean(&run),
            }
        }
    }

    /// Stops the run of `id`: what it has so far stays, and it can go on later. `user`: on its
    /// card, not by the model's call. Only the user then lets it go on.
    pub(crate) fn stop(&self, id: &str, user: bool) -> bool {
        let Some(flow) = self.find(id) else { return false };
        {
            let mut inner = flow.inner.lock().unwrap();
            if !inner.running {
                return false;
            }
            if user {
                inner.held = Some(Held::Stopped);
            }
        }
        self.halt(&flow, Halt::Stop);
        self.changed();
        true
    }

    /// No new agent of `id` starts until [`Self::resume`]; those that run finish. `user` as for
    /// [`Self::stop`].
    pub(crate) fn pause(&self, id: &str, user: bool) -> bool {
        let Some(flow) = self.find(id) else { return false };
        {
            let mut inner = flow.inner.lock().unwrap();
            if !inner.running || flow.halted().is_some() {
                return false;
            }
            if user {
                inner.held = Some(Held::Paused);
            }
        }
        flow.ctl.send_modify(|c| c.paused = true);
        self.save(&flow);
        self.changed();
        true
    }

    /// The user goes on with `id`: a paused run starts agents again, and one that ended without
    /// being done runs again from its plan, with the replies it already has and its limits afresh.
    /// That is the user's to give: the model's own resume ([`Self::act`]) goes on within what the
    /// limits have left, and is refused once the run ended at one.
    /// `anchor` is the prompt whose turn the new run belongs to.
    pub(crate) fn resume(self: &Arc<Self>, id: &str, anchor: Option<String>) -> Result<String, String> {
        match self.go_on(id, false, anchor, true)? {
            Some(flow) => Ok(format!("Workflow {} goes on in the background where it was. {WILL_HEAR}", flow.id)),
            None => Ok("The workflow goes on.".into()),
        }
    }

    /// [`Self::resume`]. A run that ended is started again and given back; a paused one only goes
    /// on (`None`). With `waits` the caller waits for the new run ([`Self::started`]). `user`: the
    /// user asked, not the model.
    fn go_on(
        self: &Arc<Self>,
        id: &str,
        waits: bool,
        anchor: Option<String>,
        user: bool,
    ) -> Result<Option<Arc<Flow>>, String> {
        self.subagents.check_workflow_mode()?;
        let flow = self.find(id).ok_or("There is no workflow with that id in this session.")?;
        let fresh = {
            let mut inner = flow.inner.lock().unwrap();
            // What the user stopped or paused on its card is the user's to let go on.
            let held = inner.held.filter(|_| !user);
            if inner.running {
                if flow.halted().is_some() {
                    return Err("It is ending. Try again in a moment.".into());
                }
                if let Some(held) = held {
                    return Err(held.said().to_owned());
                }
                inner.held = None;
                drop(inner);
                flow.ctl.send_modify(|c| c.paused = false);
                // Its agents that wait for a place ask again whether they may take one.
                self.subagents.places_changed();
                self.save(&flow);
                self.changed();
                return Ok(None);
            }
            if !inner.state.resumable() {
                return Err("It is done: there is nothing to go on with.".into());
            }
            if let Some(held) = held {
                return Err(held.said().to_owned());
            }
            if inner.too_large {
                let limit = tokens(flow.plan.budget.tokens);
                return Err(if user {
                    format!(
                        "Its next step needs more than its whole limit of {limit} tokens, so going on would end at \
                         once again. It needs a plan with a higher limit: ask for that in the chat."
                    )
                } else {
                    format!("Its next step needs more than its whole limit of {limit} tokens. {TOO_LARGE}")
                });
            }
            if inner.state == FlowState::Limit && !user {
                return Err(format!("It ended at its limit, and a limit is not yours to lift. {PAST_LIMIT}"));
            }
            // The user's word gives the run its limits again; the model's goes on within what is left.
            user
        };
        self.launch(&flow, true, fresh, waits, anchor)?;
        Ok(Some(flow))
    }

    /// Starts the engine for `flow`: its first run, or one more (`again`), whose limits go on
    /// counting from where they were unless they start over (`fresh`). With `waits` the call that
    /// starts it waits for a quick end ([`Self::started`]).
    fn launch(
        self: &Arc<Self>,
        flow: &Arc<Flow>,
        again: bool,
        fresh: bool,
        waits: bool,
        anchor: Option<String>,
    ) -> Result<(), String> {
        self.subagents.check_workflow_mode()?;
        if let Some(why) = self.subagents.not_now() {
            return Err(why);
        }
        let runs = {
            let mut inner = flow.inner.lock().unwrap();
            if inner.running {
                return Err("It runs already.".into());
            }
            // Taken before the ledger is asked, so that two calls cannot both start it.
            inner.running = true;
            inner.runs + u32::from(again)
        };
        if again {
            // What a session's end cut off of it is not told of any more: this run tells of the whole.
            self.cx.shells.flow_goes_on(&flow.id);
        }
        let work = if self.wake && !flow.dry {
            let id = if runs > 1 { format!("{}_{runs}", flow.id) } else { flow.id.clone() };
            let listed = self.cx.shells.flow(id, flow.plan.name.clone(), &flow.call, flow.launch.clone());
            if listed.is_none() {
                flow.inner.lock().unwrap().running = false;
                return Err("The session is closing: nothing starts now.".into());
            }
            listed
        } else {
            None
        };
        {
            let mut inner = flow.inner.lock().unwrap();
            if again {
                // The agents of the run that ended stay with their steps, as earlier ones: one
                // whose reply was kept is among a step's agents again when that step runs.
                let mut before = std::mem::replace(&mut inner.view, view(&flow.plan));
                for old in before.iter_mut().flatten() {
                    old.retire();
                    if let Some(step) = inner.view.iter_mut().flatten().find(|s| s.id == old.id) {
                        step.earlier = std::mem::take(&mut old.earlier);
                    }
                }
                inner.outs.clear();
                inner.failures.clear();
                if fresh {
                    (inner.spent, inner.agents, inner.guessed) = (0, 0, 0);
                    // The user's own word: what they stopped or paused goes on.
                    inner.held = None;
                }
                inner.guesses.clear();
                inner.reserved.clear();
                (inner.too_large, inner.expected) = (false, None);
                (inner.note, inner.ended_ms, inner.result) = (String::new(), None, None);
                flow.ctl.send_modify(|c| *c = Ctl { paused: false, halt: None });
                *flow.cancel.lock().unwrap() = CancellationToken::new();
            }
            inner.runs = runs;
            inner.state = FlowState::Running;
            inner.work = work;
            (inner.caller_waits, inner.delivered) = (waits, false);
        }
        *flow.anchor.lock().unwrap() = anchor;
        self.save(flow);
        let (this, flow) = (self.clone(), flow.clone());
        crate::runtime::get().spawn(async move { this.drive(flow).await });
        self.changed();
        Ok(())
    }

    /// Sizes the run of `flow` that starts, for its card: the plan runs once more beside it as a
    /// dry run does, with the replies the run has kept, so its steps without a model find and
    /// read what the real ones do and no agent starts. No model is asked, the run does not wait
    /// for it, and what ends the run ends this too. Unlike a dry run it counts only what the run
    /// is sure to take ([`Flow::least`]): the card says "or more" of it.
    fn size(self: &Arc<Self>, flow: &Arc<Flow>) {
        let mut dry = Flow::new(flow.id.clone(), &flow.call, flow.plan.clone(), Value::Null);
        (dry.position, dry.dry, dry.least) = (flow.position, true, true);
        let cancel = flow.cancel.lock().unwrap().clone();
        *dry.cancel.lock().unwrap() = cancel.clone();
        let run = {
            let inner = flow.inner.lock().unwrap();
            let mut sized = dry.inner.lock().unwrap();
            sized.done = inner.done.clone();
            sized.running = true;
            inner.runs
        };
        let (this, flow, dry) = (self.clone(), flow.clone(), Arc::new(dry));
        crate::runtime::get().spawn(async move {
            let sized = tokio::select! {
                ended = panics::caught(this.phases(&dry, &dry.plan.phases, 0)) => matches!(ended, Ok(Ok(()))),
                () = cancel.cancelled() => false,
            };
            if !sized {
                return;
            }
            let expected = {
                let sized = dry.inner.lock().unwrap();
                (sized.agents, sized.spent)
            };
            {
                let mut inner = flow.inner.lock().unwrap();
                if !inner.running || inner.runs != run {
                    return;
                }
                inner.expected = Some(expected);
            }
            this.changed();
        });
    }

    /// Runs `flow` to its end and tells of it.
    async fn drive(self: Arc<Self>, flow: Arc<Flow>) {
        if !flow.dry {
            self.size(&flow);
        }
        let outcome = panics::caught(self.phases(&flow, &flow.plan.phases, 0)).await;
        let (state, note) = match outcome {
            Err(fault) => (FlowState::Failed, fault.told("The workflow ended because of an internal fault in Switch.")),
            Ok(Ok(())) => (FlowState::Done, String::new()),
            Ok(Err(End::Failed(why))) => (FlowState::Failed, why),
            Ok(Err(End::Limit(why))) => (FlowState::Limit, why),
            Ok(Err(End::Halt(Halt::Limit))) => {
                let budget = flow.plan.budget;
                let mut inner = flow.inner.lock().unwrap();
                let note = std::mem::take(&mut inner.note);
                let said =
                    if note.is_empty() { format!("It reached its limit of {} tokens.", budget.tokens) } else { note };
                (FlowState::Limit, said)
            }
            Ok(Err(End::Halt(Halt::Stop))) => (FlowState::Stopped, "It was stopped.".to_owned()),
            Ok(Err(End::Halt(Halt::Gone))) => (FlowState::Stopped, "Its prompt was undone.".to_owned()),
            Ok(Err(End::Halt(Halt::Closing))) => {
                // It stays a run under way in its file, with what it has used: the next session on
                // it lets the run go on.
                let mut inner = flow.inner.lock().unwrap();
                inner.state = FlowState::Interrupted;
                inner.work = None;
                drop(inner);
                // Written before it is no longer running: the closing session waits for that
                // ([`Self::wait_closed`]), so the next one on the file reads this and not less.
                self.save(&flow);
                flow.inner.lock().unwrap().running = false;
                flow.ended.notify_waiters();
                return;
            }
        };
        // A stop or an undo that came while it ended at a limit: it ends stopped, and nobody is told.
        let (state, note) = match (state, flow.halted()) {
            (FlowState::Limit, Some(Halt::Stop)) => (FlowState::Stopped, "It was stopped.".to_owned()),
            (FlowState::Limit, Some(Halt::Gone)) => (FlowState::Stopped, "Its prompt was undone.".to_owned()),
            _ => (state, note),
        };
        let gone = flow.halted() == Some(Halt::Gone);
        let (work, text, direct) = {
            let mut inner = flow.inner.lock().unwrap();
            for step in inner.view.iter_mut().flatten() {
                if step.state == StepState::Running {
                    step.state = if state == FlowState::Failed { StepState::Failed } else { StepState::Stopped };
                }
            }
            inner.state = state;
            inner.note = note;
            inner.too_large &= state == FlowState::Limit;
            inner.ended_ms = Some(now_ms());
            let text = report(&flow, &inner);
            inner.result = Some(text.clone());
            // Decided here, under the lock the waiting call reads it under: the result goes back
            // through the call or through a notice, never both and never neither.
            inner.delivered = inner.caller_waits;
            (inner.work.take(), text, inner.delivered)
        };
        self.save(&flow);
        if let Some(work) = work {
            let answer = if state == FlowState::Done { Ok(text) } else { Err(text) };
            // One that was stopped on purpose is not told of, as with any other work; nor one whose
            // call gives the result itself.
            let quiet = gone || direct || state == FlowState::Stopped;
            let shells = self.cx.shells.clone();
            let _ = tokio::task::spawn_blocking(move || shells.answered(&work, &answer, quiet)).await;
        }
        flow.inner.lock().unwrap().running = false;
        flow.ended.notify_waiters();
        self.changed();
    }

    /// The phases in order: the steps of each at the same time.
    fn phases<'a>(
        self: &'a Arc<Self>,
        flow: &'a Arc<Flow>,
        phases: &'a [Phase],
        round: u32,
    ) -> Pin<Box<dyn Future<Output = Result<(), End>> + Send + 'a>> {
        Box::pin(async move {
            for phase in phases {
                if let Some(halt) = flow.halted() {
                    return Err(End::Halt(halt));
                }
                let ends = futures::future::join_all(phase.iter().map(|step| self.step(flow, step, round))).await;
                // What ends the run comes before what only failed.
                let mut failed = None;
                for end in ends {
                    match end {
                        Ok(()) => {}
                        Err(End::Halt(halt)) => return Err(End::Halt(flow.halted().unwrap_or(halt))),
                        Err(other) if failed.is_none() => failed = Some(other),
                        Err(_) => {}
                    }
                }
                if let Some(failed) = failed {
                    return Err(failed);
                }
            }
            Ok(())
        })
    }

    async fn step(self: &Arc<Self>, flow: &Arc<Flow>, step: &Step, round: u32) -> Result<(), End> {
        // For the card, a step whose running hangs on a reply that is not there yet is not counted,
        // whichever way its condition reads: an `unless` would else count as running for as long
        // as the agent it waits for has not answered.
        let unsure = step.when.as_ref().is_some_and(|(on, _)| flow.hangs_on(&[on]));
        if unsure {
            flow.hang(step);
        }
        if let Some((on, want)) = &step.when
            && (unsure || flow.out(on).is_empty() == *want)
        {
            flow.inner.lock().unwrap().outs.insert(step.id.clone(), Out::default());
            flow.step(&step.id, |s| (s.state, s.detail) = (StepState::Skipped, String::new()));
            self.changed();
            return Ok(());
        }
        flow.step(&step.id, |s| {
            s.state = StepState::Running;
            s.detail = if round > 0 { format!("round {round}") } else { String::new() };
            // Those of the round before stay reachable from the run's card.
            s.retire();
        });
        self.changed();
        // For the card: what it reads hangs on a reply that is not there yet, so what it gives
        // here is at most what it will give in the run.
        let hangs = !matches!(step.kind, Kind::Repeat { .. }) && flow.hangs_on(&reads(step));
        if hangs {
            flow.hang(step);
        }
        let done = match &step.kind {
            Kind::List(list) => Ok(Out { items: list.clone(), ..Out::default() }),
            Kind::Text(text) => Ok(Out::text(flow.fill(text, None))),
            // A filter can give less for more lines (its limit takes others), so it gives nothing.
            Kind::Lines { .. } if hangs => Ok(Out::default()),
            Kind::Lines { from, matching, not, unique, sort, limit } => {
                let outs: Vec<Out> = from.iter().map(|id| flow.out(id)).collect();
                let outs: Vec<&Out> = outs.iter().collect();
                steps::lines(&outs, matching.as_deref(), not.as_deref(), *unique, *sort, *limit)
                    .map_err(|why| End::Failed(format!("Step {}: {why}", step.id)))
            }
            Kind::Glob { .. } | Kind::Grep { .. } | Kind::Read { .. } => {
                let files = match &step.kind {
                    Kind::Read { files: Source::Step(id), .. } => Some(flow.out(id).items),
                    Kind::Read { files: Source::Given(list), .. } => Some(list.clone()),
                    _ => None,
                };
                let (cx, kind) = (self.cx.clone(), step.kind.clone());
                let cancel = flow.cancel.lock().unwrap().clone();
                let until = Until::stopped_by(cancel.clone());
                let work = tokio::task::spawn_blocking(move || {
                    panics::caught_now(|| steps::run(&cx, &kind, files.as_deref(), &until))
                        .unwrap_or_else(|fault| Err(fault.told(panics::CALL)))
                });
                // The run does not wait for a disk that does not answer: what ends it ends the
                // wait, and so does the step's time. The read itself is left to end by itself.
                tokio::select! {
                    done = work => match done {
                        Ok(Ok(mut out)) => {
                            for note in &mut out.notes {
                                *note = format!("Step {}: {note}", step.id);
                            }
                            Ok(out)
                        }
                        Ok(Err(why)) => Err(End::Failed(format!("Step {}: {why}", step.id))),
                        Err(_) => Err(End::Failed(format!("Step {}: {}", step.id, panics::CALL))),
                    },
                    () = cancel.cancelled() => Err(End::Halt(flow.halted().unwrap_or(Halt::Stop))),
                    () = tokio::time::sleep(STEP_TIME) => Err(End::Failed(format!(
                        "Step {}: it did not end within {} seconds. A folder it reads may not answer.",
                        step.id,
                        STEP_TIME.as_secs()
                    ))),
                }
            }
            Kind::Agent(spec) => self.agents(flow, step, vec![None], spec, round, hangs).await,
            Kind::Agents { each, max, spec } => {
                let mut items = match each {
                    Source::Step(id) => flow.out(id).items,
                    Source::Given(list) => list.clone(),
                };
                items.retain(|i| !i.trim().is_empty());
                let all = items.len();
                items.truncate(*max as usize);
                let items = items.into_iter().map(Some).collect();
                let mut out = self.agents(flow, step, items, spec, round, hangs).await;
                if let Ok(out) = &mut out
                    && all > *max as usize
                {
                    out.notes.push(format!(
                        "Step {}: {} of {all} items were left out (max {max}).",
                        step.id,
                        all - *max as usize
                    ));
                }
                out
            }
            Kind::Repeat { max, until, phases } => {
                let mut rounds = 0;
                let mut ended = Ok(());
                for round in 1..=*max {
                    rounds = round;
                    flow.step(&step.id, |s| s.detail = format!("round {round} of {max}"));
                    ended = self.phases(flow, phases, round).await;
                    if ended.is_err() || flow.out(until).is_empty() {
                        break;
                    }
                }
                if flow.hangs_on(&reads(step)) {
                    flow.hang(step);
                }
                ended.map(|()| Out::text(format!("{rounds} of {max} rounds")))
            }
        };
        match done {
            Ok(out) => {
                let detail = match &step.kind {
                    Kind::Repeat { .. } => Some(out.joined()),
                    // A dry run keeps what the step would start.
                    Kind::Agent(_) | Kind::Agents { .. } if flow.dry => None,
                    Kind::Agent(_) | Kind::Agents { .. } => {
                        let ok = out.items.iter().filter(|i| !i.trim().is_empty()).count();
                        Some(format!("{ok} of {} answered", out.items.len()))
                    }
                    _ => Some(format!("{} items, {} characters", out.items.len(), out.chars())),
                };
                flow.step(&step.id, |s| {
                    s.state = StepState::Done;
                    if let Some(detail) = detail {
                        s.detail = detail;
                    }
                });
                flow.inner.lock().unwrap().outs.insert(step.id.clone(), out);
                self.changed();
                Ok(())
            }
            Err(end) => {
                let (state, detail) = match &end {
                    End::Failed(why) | End::Limit(why) => (StepState::Failed, why.clone()),
                    End::Halt(_) => (StepState::Stopped, String::new()),
                };
                flow.step(&step.id, |s| (s.state, s.detail) = (state, detail));
                self.changed();
                Err(end)
            }
        }
    }

    /// One agent for each of `items` (`None`: the step's single agent), as many at once as the
    /// run and the tab allow. Their replies in the items' order; one that failed gives nothing.
    /// `hangs`, in a sizing for the card only: what they are asked reads a reply that is not
    /// there yet.
    async fn agents(
        self: &Arc<Self>,
        flow: &Arc<Flow>,
        step: &Step,
        items: Vec<Option<String>>,
        spec: &AgentSpec,
        round: u32,
        hangs: bool,
    ) -> Result<Out, End> {
        if items.is_empty() {
            return Ok(Out::default());
        }
        // What every agent of the step shares stands before the line that holds `{{item}}`. From a
        // size a provider's cache takes, it goes into the instructions, which are cached once and
        // then read by the others. A smaller one stays where it was written, and the line with the
        // item is never split: an agent's own message reads as the plan wrote it.
        let line = plan::placeholders(&spec.prompt)
            .into_iter()
            .find(|(_, name)| *name == "item")
            .and_then(|(at, _)| spec.prompt[..at.start].rfind('\n'))
            .map_or(0, |end| end + 1);
        let shared = flow.fill(&spec.prompt[..line], None);
        let (shared, line) = if shared.len() >= SHARE_CHARS { (shared, line) } else { (String::new(), 0) };
        let mut system = LEAN.to_owned();
        if !spec.tools.is_empty() {
            system.push_str(&format!(
                "\nYou work in the folder {} on {}; commands run in {}.",
                crate::tools::shown(&self.cx.cwd),
                std::env::consts::OS,
                crate::tools::bash::shell_name()
            ));
        }
        if !shared.trim().is_empty() {
            system.push_str("\n\n");
            system.push_str(shared.trim_end());
        }
        let tails: Vec<String> = items.iter().map(|item| flow.fill(&spec.prompt[line..], item.as_deref())).collect();
        let labels: Vec<String> =
            items.iter().map(|item| item.as_deref().map(steps::label).unwrap_or_else(|| step.id.clone())).collect();
        // An agent whose reply an earlier run left, asked the same, is not run again: it costs
        // nothing, and it is not the one that goes first.
        let keys: Vec<String> = (0..tails.len()).map(|index| format!("{}#{round}.{index}", step.id)).collect();
        let hashes: Vec<String> = tails.iter().map(|tail| asked(&system, tail, spec)).collect();
        let kept: Vec<bool> = {
            let inner = flow.inner.lock().unwrap();
            keys.iter()
                .zip(&hashes)
                .map(|(key, hash)| inner.done.get(key).is_some_and(|saved| &saved.hash == hash))
                .collect()
        };
        // For the card, an agent that has a reply and is asked again only because what it reads is
        // not there yet may be asked the same in the run, and then starts no agent.
        let may_keep: Vec<bool> = {
            let inner = flow.inner.lock().unwrap();
            keys.iter().map(|key| hangs && inner.done.contains_key(key)).collect()
        };
        let starts = kept.iter().zip(&may_keep).map(|(kept, may_keep)| !kept && !may_keep);
        let new: Vec<usize> =
            tails.iter().zip(starts).filter(|(_, starts)| *starts).map(|(tail, _)| tail.len()).collect();
        let first = kept.iter().position(|kept| !kept);
        let warm = new.len() > 1 && shared.len() >= WARM_CHARS;
        let estimate = estimate(&system, &new, spec, warm, flow.least);
        let model = spec.model.as_deref().unwrap_or(self.subagents.unnamed_model());
        let mut said = format!(
            "Step {}: {} agent{} on {model}, about {} tokens.",
            step.id,
            new.len(),
            if new.len() == 1 { "" } else { "s" },
            tokens(estimate)
        );
        if new.len() < tails.len() {
            said.push_str(&format!(" {} kept from before.", tails.len() - new.len()));
        }
        {
            let mut inner = flow.inner.lock().unwrap();
            let limit = flow.plan.budget.tokens;
            if !flow.dry && estimate > limit {
                // No resume helps here: the limits start over and the step is still larger.
                inner.too_large = true;
                return Err(End::Limit(format!(
                    "Step {} was not started: it needs about {} tokens, more than the whole limit of {}.",
                    step.id,
                    tokens(estimate),
                    tokens(limit)
                )));
            }
            // What the steps that run beside this one were sized at and have not used yet is theirs.
            let theirs: u64 = inner.reserved.values().map(|(sized, used)| sized.saturating_sub(*used)).sum();
            let left = limit.saturating_sub(inner.spent).saturating_sub(theirs);
            if !flow.dry && estimate > left {
                let beside = if theirs > 0 { " beside the steps that run now" } else { "" };
                return Err(End::Limit(format!(
                    "Step {} was not started: it needs about {} tokens and {} of the limit of {} are left{beside}.",
                    step.id,
                    tokens(estimate),
                    tokens(left),
                    tokens(limit)
                )));
            }
            if !flow.dry {
                inner.reserved.insert(step.id.clone(), (estimate, 0));
            }
            if let Some(view) = inner.view.iter_mut().flatten().find(|s| s.id == step.id) {
                view.agents = labels
                    .iter()
                    .map(|label| AgentInfo {
                        child: None,
                        label: label.clone(),
                        model: spec.model.clone().unwrap_or_default(),
                        state: StepState::Waiting,
                        usage: Usage::default(),
                        kept: false,
                    })
                    .collect();
                view.detail = said;
            }
        }
        self.changed();
        if flow.dry {
            // Summed, so that the dry run can say what the whole plan is sized at. A reply an
            // earlier run left is what the run will have too; the others are not there yet.
            let replies: Vec<String> = {
                let mut inner = flow.inner.lock().unwrap();
                inner.spent += estimate;
                inner.agents += new.len() as u32;
                let reply = |(key, kept): (&String, &bool)| {
                    inner.done.get(key).filter(|_| *kept).map(|saved| saved.out.clone()).unwrap_or_default()
                };
                keys.iter().zip(&kept).map(reply).collect()
            };
            if kept.contains(&false) {
                flow.hang(step);
            }
            let labels = if items.len() == 1 && items[0].is_none() { Vec::new() } else { labels };
            return Ok(Out { items: replies, labels, notes: Vec::new() });
        }
        let _reserved = Reserved(flow, &step.id);
        // The others wait for the first one's first answer when there is a shared part worth it.
        let warmed = Arc::new(tokio::sync::watch::channel(!warm).0);
        let runs = tails.iter().enumerate().map(|(index, tail)| {
            let (warmed, system, label) = (warmed.clone(), &system, &labels[index]);
            let (key, ask, leads) = (&keys[index], &hashes[index], first == Some(index));
            let waits = !leads && !kept[index];
            async move {
                if waits {
                    let mut go = warmed.subscribe();
                    let _ = go.wait_for(|go| *go).await;
                }
                let lead = leads.then(|| warmed.clone());
                let reply = self.agent(flow, &step.id, key, ask, index, label, system, tail, spec, lead).await;
                if leads {
                    warmed.send_replace(true);
                }
                reply
            }
        });
        let replies = futures::future::join_all(runs).await;
        let mut out = Out { items: Vec::with_capacity(replies.len()), labels: labels.clone(), notes: Vec::new() };
        let (mut halt, mut why) = (None, None);
        for (index, reply) in replies.into_iter().enumerate() {
            match reply {
                Ok(text) => out.items.push(text),
                Err(Fail::Halt(h)) => {
                    halt = Some(h);
                    out.items.push(String::new());
                }
                Err(Fail::Own(reason)) => {
                    let said = format!("Step {} [{}]: {reason}", step.id, labels[index]);
                    flow.inner.lock().unwrap().failures.push(said);
                    why.get_or_insert(reason);
                    out.items.push(String::new());
                }
            }
        }
        if let Some(halt) = halt.or(flow.halted()) {
            // What answered before the end is part of what the run has so far.
            flow.inner.lock().unwrap().outs.insert(step.id.clone(), out);
            return Err(End::Halt(flow.halted().unwrap_or(halt)));
        }
        if out.is_empty()
            && let Some(why) = why
        {
            return Err(End::Failed(format!("Step {}: no agent answered. {why}", step.id)));
        }
        if items.len() == 1 && items[0].is_none() {
            out.labels.clear();
        }
        Ok(out)
    }

    /// One agent, to its reply.
    #[allow(clippy::too_many_arguments)]
    async fn agent(
        self: &Arc<Self>,
        flow: &Arc<Flow>,
        step: &str,
        key: &str,
        asked: &str,
        index: usize,
        label: &str,
        system: &str,
        tail: &str,
        spec: &AgentSpec,
        lead: Option<Arc<tokio::sync::watch::Sender<bool>>>,
    ) -> Result<String, Fail> {
        let kept = flow.inner.lock().unwrap().done.get(key).filter(|saved| saved.hash == asked).cloned();
        if let Some(kept) = kept {
            flow.agent(step, index, |a| {
                (a.state, a.kept) = (StepState::Done, true);
                (a.child, a.model) = (Some(kept.child.clone()), kept.model.clone());
            });
            flow.step(step, |s| s.has_again(&kept.child));
            self.changed();
            return Ok(kept.out);
        }
        let _place = flow.gate.acquire().await.map_err(|_| Fail::Halt(Halt::Stop))?;
        flow.go().await.map_err(Fail::Halt)?;
        let run_number = {
            let mut inner = flow.inner.lock().unwrap();
            if inner.agents >= flow.plan.budget.agents {
                inner.note = format!("It reached its limit of {} agents.", flow.plan.budget.agents);
                drop(inner);
                self.halt(flow, Halt::Limit);
                return Err(Fail::Halt(Halt::Limit));
            }
            inner.agents += 1;
            inner.all_agents += 1;
            inner.runs
        };
        // Counted before it runs: a run that is cut off has started it all the same.
        self.save(flow);
        // A model call of this agent for which the endpoint gives no counts is taken for what it
        // sent ([`Flow::guess`]): what its request has that the one before had not, which is
        // every tool call's result once, and a reply. Else such calls would be free, and the
        // limit would never act.
        let usage = {
            let (this, flow, step, key) = (Arc::downgrade(self), flow.clone(), step.to_owned(), key.to_owned());
            Arc::new(move |used: Usage| {
                let over = {
                    let mut inner = flow.inner.lock().unwrap();
                    inner.usage = inner.usage.plus(used);
                    inner.spent += counted(&used);
                    // Counts that come as one sum for several calls stand for what those were taken
                    // for: the newest of the agent's calls that had given none.
                    let summed = used.calls.saturating_sub(1) as usize;
                    let mut taken = inner.guesses.remove(&key).unwrap_or_default();
                    let less: u64 = taken.drain(taken.len().saturating_sub(summed)..).sum();
                    if !taken.is_empty() {
                        inner.guesses.insert(key.clone(), taken);
                    }
                    (inner.spent, inner.guessed) =
                        (inner.spent.saturating_sub(less), inner.guessed.saturating_sub(less));
                    if let Some((_, of_it)) = inner.reserved.get_mut(&step) {
                        *of_it += counted(&used);
                    }
                    if let Some(agent) =
                        inner.view.iter_mut().flatten().find(|s| s.id == step).and_then(|s| s.agents.get_mut(index))
                    {
                        agent.usage = agent.usage.plus(used);
                    }
                    inner.spent > flow.plan.budget.tokens
                };
                if let Some(lead) = &lead {
                    lead.send_replace(true);
                }
                if let Some(this) = this.upgrade() {
                    if over && flow.halted().is_none() {
                        this.halt(&flow, Halt::Limit);
                    }
                    this.changed();
                }
            })
        };
        let lean = Lean {
            // Of this run: an agent that runs again in a later one is a call of its own.
            call: format!("{}#{key}@{run_number}", flow.call),
            parent: flow.call.clone(),
            launch: flow.launch.clone(),
            position: flow.position,
            anchor: flow.anchor.lock().unwrap().clone(),
            title: format!("{} · {label}", flow.plan.name),
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            system: system.to_owned(),
            tools: spec.tools.clone(),
            prompt: tail.to_owned(),
            max_calls: spec.max_calls,
            usage,
            goes_on: {
                let (this, flow, key) = (Arc::downgrade(self), flow.clone(), key.to_owned());
                Arc::new(move |uncounted: &[u64]| {
                    // Its calls so far that gave no counts are counted now, before the next is
                    // sent: also in a run that has ended, which they were sent in all the same.
                    let over = flow.guess(&key, uncounted);
                    if flow.halted().is_some() {
                        return false;
                    }
                    if !over {
                        return true;
                    }
                    if let Some(this) = this.upgrade() {
                        this.halt(&flow, Halt::Limit);
                        this.changed();
                    }
                    false
                })
            },
            may_start: {
                let flow = flow.clone();
                Arc::new(move || {
                    let ctl = *flow.ctl.borrow();
                    !ctl.paused || ctl.halt.is_some()
                })
            },
            started: {
                let (this, flow, step) = (Arc::downgrade(self), flow.clone(), step.to_owned());
                Arc::new(move || {
                    flow.agent(&step, index, |a| {
                        if a.state == StepState::Waiting {
                            a.state = StepState::Running;
                        }
                    });
                    if let Some(this) = this.upgrade() {
                        this.changed();
                    }
                })
            },
        };
        let run = match self.subagents.start_lean(lean) {
            Ok(run) => Arc::new(run),
            Err(why) => {
                // It did not start, so it is not one of the run's agents.
                let mut inner = flow.inner.lock().unwrap();
                (inner.agents, inner.all_agents) = (inner.agents.saturating_sub(1), inner.all_agents.saturating_sub(1));
                drop(inner);
                let halt = match why {
                    NoStart::Stopped => Halt::Stop,
                    NoStart::Closing => Halt::Closing,
                    NoStart::Why(why) => {
                        flow.agent(step, index, |a| a.state = StepState::Failed);
                        return Err(Fail::Own(why));
                    }
                };
                self.halt(flow, halt);
                return Err(Fail::Halt(halt));
            }
        };
        flow.inner.lock().unwrap().active.push(run.clone());
        // An end that came while it started.
        if flow.halted().is_some() {
            self.subagents.stop_lean(&run);
        }
        // It is running once it has a place among the tab's subagents ([`Lean::started`]): one
        // that waits for a place, or for its paused run to go on, still waits.
        flow.agent(step, index, |a| (a.child, a.model) = (Some(run.id().to_owned()), run.model().to_owned()));
        // With its session: the run's card has it from here on, also after a restart.
        self.save(flow);
        self.changed();
        let reply = match run.wait().await {
            // No reply is nothing to keep or to hand on: it failed, and a later run asks it again.
            Ok(text) if text == crate::subagents::NO_REPLY => Err("It ended without a reply.".to_owned()),
            other => other,
        };
        flow.inner.lock().unwrap().active.retain(|r| !Arc::ptr_eq(r, &run));
        // It was stopped, or its run ended under it (at a limit it is let make no further model
        // call): by the run itself, else from outside, when the tab closes or the user stops all.
        let cut = run.stopped() || flow.halted().is_some();
        // Its last call too, where that gave no counts, and whether or not it came to a reply: one
        // that was stopped or failed sent its request all the same.
        if flow.guess(key, &run.uncounted_calls()) && flow.halted().is_none() {
            self.halt(flow, Halt::Limit);
        }
        match reply {
            Ok(text) => {
                let out = steps::cut(text, REPLY_MAX);
                let saved = Saved {
                    hash: asked.to_owned(),
                    out: out.clone(),
                    child: run.id().to_owned(),
                    model: run.model().to_owned(),
                };
                flow.inner.lock().unwrap().done.insert(key.to_owned(), saved);
                flow.agent(step, index, |a| a.state = StepState::Done);
                self.save(flow);
                self.changed();
                Ok(out)
            }
            Err(_) if cut => {
                let halt =
                    flow.halted().unwrap_or(if self.subagents.is_closing() { Halt::Closing } else { Halt::Stop });
                self.halt(flow, halt);
                flow.agent(step, index, |a| a.state = StepState::Stopped);
                Err(Fail::Halt(halt))
            }
            Err(why) => {
                flow.agent(step, index, |a| a.state = StepState::Failed);
                self.changed();
                Err(Fail::Own(why))
            }
        }
    }

    /// The saved workflows: the project's `.claude/switch-workflows/*.json`, then the user's.
    fn saved_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let folders = [Some(self.cx.cwd.clone()), self.home.clone()];
        for folder in folders.into_iter().flatten() {
            let Ok(entries) = std::fs::read_dir(folder.join(".claude").join(SAVED)) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|x| x == "json")
                    && let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned())
                    && plan::is_id(&stem.replace('-', "_"))
                    && !names.contains(&stem)
                {
                    names.push(stem);
                }
            }
        }
        names.sort();
        names
    }

    fn saved(&self, name: &str, args: &Map<String, Value>) -> Result<Value, String> {
        if !plan::is_id(&name.replace('-', "_")) {
            return Err(format!("{name:?} is not a saved workflow's name."));
        }
        let cwd = &self.cx.cwd;
        let places = [(Some(cwd.as_path()), Some(cwd.clone())), (None, self.home.clone())];
        for (within, folder) in places {
            let Some(folder) = folder else { continue };
            let path = folder.join(".claude").join(SAVED).join(format!("{name}.json"));
            let Ok(Some(open)) = self.cx.open_load(&path, within) else { continue };
            let text = open.whole_text(256 * 1024).map_err(|e| format!("{} could not be read: {e}", path.display()))?;
            let plan: Value =
                serde_json::from_str(&text).map_err(|e| format!("The saved workflow {name} is not JSON: {e}"))?;
            return plan::with_args(&plan, args);
        }
        let names = self.saved_names();
        Err(if names.is_empty() {
            format!("There are no saved workflows: .claude/{SAVED} holds none.")
        } else {
            format!("There is no saved workflow {name}. These are: {}.", names.join(", "))
        })
    }

    /// The models and efforts the plan names exist, before anything runs.
    fn check(&self, plan: &Plan) -> Result<(), String> {
        fn specs<'a>(phases: &'a [Phase], into: &mut Vec<(&'a str, &'a AgentSpec)>) {
            for step in phases.iter().flatten() {
                match &step.kind {
                    Kind::Agent(spec) | Kind::Agents { spec, .. } => into.push((&step.id, spec)),
                    Kind::Repeat { phases, .. } => specs(phases, into),
                    _ => {}
                }
            }
        }
        let mut all = Vec::new();
        specs(&plan.phases, &mut all);
        for (id, spec) in all {
            self.subagents
                .lean_model(spec.model.as_deref(), spec.effort.as_deref())
                .map_err(|why| format!("Step {id}: {why}"))?;
        }
        Ok(())
    }

    /// The Workflow tool's call.
    pub(crate) async fn call(
        self: &Arc<Self>,
        conversation: Option<&Conversation>,
        call: &str,
        input: &Map<String, Value>,
        anchor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let keys = ["help", "plan", "saved", "args", "dry_run", "id", "action", "step"];
        if let Some(key) = input.keys().find(|k| !keys.contains(&k.as_str())) {
            return Err(format!("Workflow has no {key:?}. It takes: {}.", keys.join(", ")));
        }
        let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let flag = |key: &str| input.get(key).and_then(Value::as_bool) == Some(true);
        if flag("help") {
            let agents = &self.subagents;
            let (models, versions) = (agents.model_names(), agents.versions_note());
            return Ok(plan::help(&models, &self.saved_names(), agents.unnamed_model(), &versions));
        }
        if let Some(id) = text("id") {
            return self.act(id, text("action").unwrap_or("status"), text("step"), anchor, cancel).await;
        }
        let raw = match (input.get("plan").filter(|p| !p.is_null()), text("saved")) {
            // Some models write an object as a string of JSON: it is read as what it holds.
            (Some(Value::String(written)), None) => serde_json::from_str(written)
                .map_err(|e| format!("plan is a string that is not JSON ({e}). Give the plan as an object."))?,
            (Some(plan), None) => plan.clone(),
            (None, Some(name)) => {
                let none = Map::new();
                self.saved(name, input.get("args").and_then(Value::as_object).unwrap_or(&none))?
            }
            _ => {
                return Err(
                    "Give plan, or saved with a workflow's name. {\"help\": true} gives the plan's form.".into()
                );
            }
        };
        let plan = Plan::parse(&raw)?;
        self.check(&plan)?;
        let messages = conversation.map(|c| c.messages().as_slice()).unwrap_or_default();
        let last = messages.iter().rfind(|m| m.role == rmcp::model::Role::Assistant);
        let launch = last.and_then(crate::news::launch);
        let position = messages.len().saturating_sub(1);
        if flag("dry_run") {
            let mut flow = Flow::new("dry".into(), call, plan, raw);
            (flow.position, flow.dry) = (position, true);
            let flow = Arc::new(flow);
            flow.inner.lock().unwrap().running = true;
            let stopped = async {
                cancel.cancelled().await;
                self.halt(&flow, Halt::Stop);
            };
            tokio::select! {
                () = self.clone().drive(flow.clone()) => {}
                () = stopped => {}
            }
            return Ok(dry_text(&flow));
        }
        let taken = |id: &str| self.find(id).is_some() || self.file(id).is_some_and(|f| f.exists());
        let id = loop {
            let id = format!("flow_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            if !taken(&id) {
                break id;
            }
        };
        let mut flow = Flow::new(id, call, plan, raw);
        (flow.launch, flow.position) = (launch, position);
        let flow = Arc::new(flow);
        self.flows.lock().unwrap().push(flow.clone());
        if let Err(why) = self.launch(&flow, false, false, self.wake, anchor) {
            self.flows.lock().unwrap().retain(|f| !Arc::ptr_eq(f, &flow));
            return Err(why);
        }
        self.started(&flow, cancel).await
    }

    /// What the call that started a run of `flow` answers. Where the model hears of work that
    /// ends later it waits a moment ([`QUICK`]): a run that ends within it answers here, and a
    /// longer one goes on in the background. Elsewhere the call is the run.
    async fn started(self: &Arc<Self>, flow: &Arc<Flow>, cancel: &CancellationToken) -> Result<String, String> {
        if !self.wake {
            return self.wait(flow, cancel).await;
        }
        let quick = tokio::time::sleep(self.quick);
        tokio::pin!(quick);
        loop {
            let ended = flow.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if let Some(result) = for_its_call(flow, false) {
                return result;
            }
            tokio::select! {
                () = &mut ended => {}
                () = &mut quick => break,
                // The turn was stopped. Stop itself ends the runs ([`Self::stop_all`]).
                () = cancel.cancelled() => break,
            }
        }
        // From here a notice tells of its end.
        if let Some(result) = for_its_call(flow, true) {
            return result;
        }
        let sized: Vec<String> = flow
            .info()
            .phases
            .iter()
            .flatten()
            .filter(|s| !s.agents.is_empty() && s.detail.starts_with("Step "))
            .map(|s| s.detail.clone())
            .collect();
        let sized = if sized.is_empty() { String::new() } else { format!(" So far: {}", sized.join(" ")) };
        Ok(format!(
            "{STARTED}{}. {}{sized} A step that would not fit the limit is not started. {WILL_HEAR}",
            flow.id,
            shape(&flow.plan)
        ))
    }

    /// Waits for the run of `flow` to end and gives its result; a stopped call stops the run.
    async fn wait(self: &Arc<Self>, flow: &Arc<Flow>, cancel: &CancellationToken) -> Result<String, String> {
        loop {
            let ended = flow.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            {
                let inner = flow.inner.lock().unwrap();
                if !inner.running {
                    let text = inner.result.clone().unwrap_or_else(|| CLOSED.to_owned());
                    return if inner.state == FlowState::Done { Ok(text) } else { Err(text) };
                }
            }
            tokio::select! {
                () = &mut ended => {}
                () = cancel.cancelled(), if flow.halted().is_none() => self.halt(flow, Halt::Stop),
            }
        }
    }

    async fn act(
        self: &Arc<Self>,
        id: &str,
        action: &str,
        step: Option<&str>,
        anchor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let flow = self.find(id).ok_or("There is no workflow with that id in this session.")?;
        match action {
            "status" => Ok(status(&flow.info(), self.subagents.unnamed_model())),
            "read" => {
                let step = step.ok_or("read needs step: the id of a step of the plan.")?;
                let inner = flow.inner.lock().unwrap();
                let out = inner.outs.get(step).ok_or_else(|| {
                    let mut known: Vec<&str> = inner.outs.keys().map(String::as_str).collect();
                    known.sort_unstable();
                    format!("Step {step} has given nothing in this run. These have: {}.", known.join(", "))
                })?;
                let mut text = steps::cut(out.joined(), READ_MAX);
                if text.is_empty() {
                    text = "(It gave nothing.)".into();
                }
                for note in &out.notes {
                    text.push_str(&format!("\n[{note}]"));
                }
                Ok(text)
            }
            "stop" => {
                if !self.stop(&flow.id, false) {
                    return Err(format!("It does not run: it is {}.", flow.info().state.word()));
                }
                let ended = tokio::time::timeout(Duration::from_secs(20), self.wait(&flow, cancel)).await;
                match ended {
                    Ok(Ok(text) | Err(text)) => Ok(text),
                    Err(_) => Ok("It is stopping: its agents are ending.".into()),
                }
            }
            "pause" => {
                if !self.pause(&flow.id, false) {
                    return Err(format!("It does not run: it is {}.", flow.info().state.word()));
                }
                Ok(format!("Workflow {} is paused: the agents that run finish, and no new one starts.", flow.id))
            }
            "resume" => match self.go_on(&flow.id, self.wake, anchor, false)? {
                Some(flow) => self.started(&flow, cancel).await,
                None => Ok(format!("Workflow {} goes on.", flow.id)),
            },
            other => Err(format!("There is no action {other:?}. These are: status, read, stop, pause, resume.")),
        }
    }
}

/// What the call that waits for a run of `flow` gives once the run is over; `None` while it runs.
/// With `leave` the call stops waiting, under the lock the run's end is decided under: a run that
/// is not over is from then on told of by a notice.
fn for_its_call(flow: &Flow, leave: bool) -> Option<Result<String, String>> {
    let mut inner = flow.inner.lock().unwrap();
    if inner.delivered {
        let text = inner.result.clone().unwrap_or_default();
        return Some(if inner.state == FlowState::Done { Ok(text) } else { Err(text) });
    }
    if !inner.running {
        return Some(Err(CLOSED.to_owned()));
    }
    if leave {
        inner.caller_waits = false;
    }
    None
}

/// What a dry run found: each step, and what the steps with a model would start.
fn dry_text(flow: &Flow) -> String {
    let info = flow.info();
    let mut text = format!("The plan is sound. {} Nothing was started.\n", shape(&flow.plan));
    if info.state != FlowState::Done {
        text.push_str(&format!("It would end early: {}\n", info.note));
    }
    for step in info.phases.iter().flatten() {
        let pad = if step.depth > 0 { "  " } else { "" };
        text.push_str(&format!("{pad}{} [{}] {}\n", step.id, step.kind, step.detail));
    }
    let agents: usize = info.phases.iter().flatten().map(|s| s.agents.len()).sum();
    let over = if info.spent > info.limit_tokens { " That is over its limit: the run would end early." } else { "" };
    text.push_str(&format!(
        "{agents} agents would start, sized at about {} tokens of the limit of {}.{over} A step that reads an agent's \
         reply was sized without it, and a step after an if or a repeat may run less or more.",
        tokens(info.spent),
        tokens(info.limit_tokens)
    ));
    text
}

/// The agents of `view` that started, for the state file.
fn seen(view: &[Vec<StepInfo>]) -> Vec<Seen> {
    let of = |step: &StepInfo, agent: &AgentInfo| {
        Some(Seen {
            step: step.id.clone(),
            child: agent.child.clone()?,
            label: agent.label.clone(),
            model: agent.model.clone(),
            state: agent.state.word().to_owned(),
        })
    };
    view.iter()
        .flatten()
        .flat_map(|step| step.agents.iter().chain(&step.earlier).filter_map(move |agent| of(step, agent)))
        .collect()
}

/// The view of a run that does not run: its steps as the plan has them, with the agents whose
/// replies were kept (of a loop, those of its last round) and, as earlier ones, every other agent
/// that started (`seen`, and the kept replies of the rounds before).
fn kept_view(plan: &Plan, inner: &mut Inner, seen: &[Seen]) {
    inner.view = view(plan);
    let done = inner.done.clone();
    for step in inner.view.iter_mut().flatten() {
        let mut kept: Vec<(usize, u32, &Saved)> = done
            .iter()
            .filter_map(|(key, saved)| {
                let (id, rest) = key.split_once('#')?;
                let (round, index) = rest.split_once('.')?;
                (id == step.id).then_some((index.parse().ok()?, round.parse().ok()?, saved))
            })
            .collect();
        // The newest round first for each place.
        kept.sort_by_key(|(index, round, _)| (*index, std::cmp::Reverse(*round)));
        let agent = |label: String, saved: &Saved| AgentInfo {
            child: Some(saved.child.clone()),
            label,
            model: saved.model.clone(),
            state: StepState::Done,
            usage: Usage::default(),
            kept: true,
        };
        let mut place = None;
        for (index, _, saved) in kept {
            let label = format!("{}", index + 1);
            if place.replace(index) == Some(index) {
                step.earlier.push(agent(label, saved));
            } else {
                step.agents.push(agent(label, saved));
            }
        }
        for one in seen.iter().filter(|one| one.step == step.id) {
            let known = |a: &AgentInfo| a.child.as_deref() == Some(one.child.as_str());
            if step.agents.iter().any(known) {
                continue;
            }
            // What the file says of it is newer than a reply kept from before.
            step.earlier.retain(|a| !known(a));
            step.earlier.push(AgentInfo {
                child: Some(one.child.clone()),
                label: one.label.clone(),
                model: one.model.clone(),
                state: match one.state.as_str() {
                    "done" => StepState::Done,
                    "failed" => StepState::Failed,
                    _ => StepState::Stopped,
                },
                usage: Usage::default(),
                kept: false,
            });
        }
        if !step.agents.is_empty() {
            step.detail = format!("{} answered", step.agents.len());
        }
    }
}

/// The plan in a sentence.
fn shape(plan: &Plan) -> String {
    let budget = plan.budget;
    format!(
        "{} phases, {} steps, at most {} agents. Limits: {} agents, {} tokens.",
        plan.phases.len(),
        plan.steps(),
        plan.most_agents(),
        budget.agents,
        tokens(budget.tokens)
    )
}

/// What an agent is asked, as one value: a reply is kept for as long as this stays the same.
fn asked(system: &str, tail: &str, spec: &AgentSpec) -> String {
    hash(&[
        system,
        tail,
        spec.model.as_deref().unwrap_or_default(),
        spec.effort.as_deref().unwrap_or_default(),
        &spec.tools.join(","),
    ])
}

/// What the agents of a step will cost, in the tokens the limit counts: each one's instructions
/// and message once (the shared part once for all when the first warms the cache), a round for
/// each tool call it may make, and its reply. `tails`: the length of each one's own message.
///
/// With `least` it is what they are sure to take, for the card's "or more": the rounds and the
/// replies are allowances that an agent may stay under, so they are left out, and what the agents
/// share is counted once, since all but the one that asks first may read it from a cache.
fn estimate(system: &str, tails: &[usize], spec: &AgentSpec, warm: bool, least: bool) -> u64 {
    let size = |chars: usize| chars as u64 / 4;
    let tools = spec.tools.len() as u64 * TOOL_TOKENS;
    let rounds = if spec.tools.is_empty() { 0 } else { 2 * ROUND_TOKENS };
    let allowed = if least { 0 } else { rounds + REPLY_TOKENS };
    let own: u64 = tails.iter().map(|tail| size(*tail) + allowed).sum();
    let once = warm || least;
    let shared = (size(system.len()) + tools) * if once { tails.len().min(1) } else { tails.len() } as u64;
    own + shared
}

/// How a run ended, for the chat: a line of what it took, what went wrong, and the result.
fn report(flow: &Flow, inner: &Inner) -> String {
    let done = inner.view.iter().flatten().filter(|s| matches!(s.state, StepState::Done | StepState::Skipped)).count();
    let all = inner.view.iter().flatten().count();
    let lasted = inner.ended_ms.map_or(0, |end| (end - flow.started_ms).max(0) / 1_000);
    let how = match inner.state {
        FlowState::Done => "finished".to_owned(),
        FlowState::Limit => "ended at a limit".to_owned(),
        other => other.word().to_owned(),
    };
    let usage = inner.usage;
    let mut text = format!(
        "Workflow {} ({}) {how}: {done} of {all} steps, {} agents, {} tokens counted ({} input not from the cache, {} \
         output), {} more read from the cache, {lasted} s.",
        flow.plan.name,
        flow.id,
        inner.all_agents,
        tokens(counted(&usage)),
        tokens(usage.input.saturating_sub(usage.cache_read.unwrap_or(0))),
        tokens(usage.output),
        tokens(usage.cache_read.unwrap_or(0)),
    );
    if !inner.note.is_empty() {
        text.push_str(&format!("\n{}", inner.note));
    }
    if inner.guessed > 0 {
        text.push_str(&format!(
            "\n{} tokens of its limit were counted by size: the endpoint gave no token counts for some model calls.",
            tokens(inner.guessed)
        ));
    }
    for failure in inner.failures.iter().take(5) {
        text.push_str(&format!("\nFailed: {}", steps::cut(failure.clone(), 400)));
    }
    if inner.failures.len() > 5 {
        text.push_str(&format!("\n({} more failed.)", inner.failures.len() - 5));
    }
    let mut notes: Vec<&String> = inner.outs.values().flat_map(|o| o.notes.iter()).collect();
    notes.sort();
    for note in notes.iter().take(5) {
        text.push_str(&format!("\nNote: {note}"));
    }
    let result = inner.outs.get(&flow.plan.result).map(Out::joined).unwrap_or_default();
    if result.trim().is_empty() {
        text.push_str(&format!("\n\n(The result step {} gave nothing.)", flow.plan.result));
    } else {
        let whole = result.len();
        text.push_str("\n\n");
        text.push_str(&steps::cut(result, RESULT_MAX));
        if whole > RESULT_MAX {
            text.push_str(&format!(
                "\nThe rest: Workflow {{\"id\": \"{}\", \"action\": \"read\", \"step\": \"{}\"}}.",
                flow.id, flow.plan.result
            ));
        }
    }
    if inner.state == FlowState::Limit && inner.too_large {
        text.push_str(&format!("\n\n{TOO_LARGE}"));
    } else if inner.state == FlowState::Limit {
        text.push_str(&format!("\n\n{PAST_LIMIT}"));
    } else if let Some(held) = inner.held.filter(|_| inner.state.resumable()) {
        text.push_str(&format!("\n\n{}", held.said()));
    } else if inner.state.resumable() {
        text.push_str(&format!(
            "\n\nIt can go on: Workflow {{\"id\": \"{}\", \"action\": \"resume\"}}. Agents that answered are not run again.",
            flow.id
        ));
    }
    text
}

/// Where a workflow stands, for the model: its steps, agents and usage.
pub(crate) fn status(info: &FlowInfo, unnamed: &str) -> String {
    let usage = info.usage;
    let mut text = format!(
        "Workflow {} ({}): {}. {} agents started ({} of {} against its limit). Tokens counted against its limit: {} of \
         {}; over all runs {} input not from the cache, {} output, {} read from the cache.",
        info.name,
        info.id,
        info.state.word(),
        info.agents,
        info.counted_agents,
        info.limit_agents,
        tokens(info.spent),
        tokens(info.limit_tokens),
        tokens(usage.input.saturating_sub(usage.cache_read.unwrap_or(0))),
        tokens(usage.output),
        tokens(usage.cache_read.unwrap_or(0)),
    );
    if !info.note.is_empty() {
        text.push_str(&format!(" {}", info.note));
    }
    for (number, phase) in info.phases.iter().enumerate() {
        for step in phase {
            let pad = if step.depth > 0 { "   " } else { "" };
            text.push_str(&format!("\n{pad}{}. {} [{}] {}", number + 1, step.id, step.kind, step.state.word()));
            if !step.detail.is_empty() {
                text.push_str(&format!(": {}", step.detail));
            }
            for agent in &step.agents {
                let kept = if agent.kept { ", kept" } else { "" };
                text.push_str(&format!(
                    "\n{pad}   - {}: {}{kept} ({}, {} in, {} out)",
                    agent.label,
                    agent.state.word(),
                    if agent.model.is_empty() {
                        unnamed.into()
                    } else {
                        claude_switch_core::config::shown_model(&agent.model)
                    },
                    tokens(agent.usage.input),
                    tokens(agent.usage.output)
                ));
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_description_every_chat_pays_for_stays_small() {
        // The description and the schema together, for each of the two descriptions. A request
        // counts more tokens for them than a quarter of the characters: a schema is mostly marks.
        let schema = schema().to_string();
        for (free, most) in [(false, 640), (true, 760)] {
            let size = description(free).len() + schema.len() + NAME.len();
            assert!(size < most, "{size} characters with free={free}");
        }
        // Each says which of the two tools that start agents is meant.
        assert!(description(false).contains("When the user asks for a workflow, use this and not Task"));
        assert!(description(true).contains("by yourself in place of several Task calls"));
    }

    #[test]
    fn an_estimate_counts_a_shared_part_once_when_the_first_agent_warms_the_cache() {
        let spec = AgentSpec { prompt: String::new(), model: None, effort: None, tools: Vec::new(), max_calls: 8 };
        let system = "s".repeat(40_000);
        let tails = vec![400; 4];
        let cold = estimate(&system, &tails, &spec, false, false);
        let warm = estimate(&system, &tails, &spec, true, false);
        assert_eq!(cold, 4 * (10_000 + 100 + REPLY_TOKENS));
        assert_eq!(warm, 10_000 + 4 * (100 + REPLY_TOKENS));
        let with_tools = AgentSpec { tools: vec!["Read".into(), "Grep".into()], ..spec };
        assert_eq!(
            estimate("", &tails[..1], &with_tools, false, false),
            100 + 2 * ROUND_TOKENS + REPLY_TOKENS + 2 * TOOL_TOKENS
        );
        // For the card: what the agents send for sure, with no allowance for a reply or a tool
        // call, and what they share once, whether or not the first one warms the cache.
        assert_eq!(estimate(&system, &tails, &with_tools, false, true), 10_000 + 2 * TOOL_TOKENS + 4 * 100);
        assert_eq!(estimate(&system, &[], &with_tools, false, true), 0);
    }

    #[test]
    fn the_hash_of_a_prompt_is_the_same_on_every_build() {
        assert_eq!(hash(&["a", "b"]), hash(&["a", "b"]));
        assert_ne!(hash(&["ab", ""]), hash(&["a", "b"]));
        assert_eq!(hash(&[]), "cbf29ce484222325");
    }
}
