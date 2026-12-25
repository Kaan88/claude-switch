//! Subagents (roadmap M4 A1, decision E10): the Task tool starts a child session for one piece of
//! work and answers with the child's last message. A child runs on the tab's model unless the
//! call names another (a higher or lower one on the same endpoint), with the tab's folder, rules
//! and tools but no Task of its own. At most `limit` children run at once (4 unless the tab sets
//! another); only workflows wait for a place. A child's questions and permission asks go to the user
//! through the parent's session. Calls run one at a time in a step, so the first Task call of a
//! step starts every Task call of that step, and each waits for its own child.
//!
//! A child's history is a file of its own beside the parent's (`<session>.agents/<child>.jsonl`),
//! so the sessions list, which reads only the top of each folder, does not show it. The parent's
//! file records which Task call started which child ([`ChildRecord`]), so a reopened session still
//! lists its children and opens them, to read.

use std::path::PathBuf;
mod live;
mod panel;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::MessageContent;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::agents::AgentFile;
use crate::config::{Config, Effort, Parts};
use crate::event::{End, Event};
use crate::panics::{self, Held as _, Mutex};
use crate::session::{Answer, Session};

use crate::tools::shells::{Background, Shells, WILL_HEAR, WaitingFor};

pub(crate) const STARTED: &str = "Subagent running in the background with ID: ";

pub const NAME: &str = "Task";
pub const DEFAULT_LIMIT: usize = claude_switch_core::config::NativeAgent::DEFAULT_SUBAGENTS;
pub const MAX_LIMIT: usize = claude_switch_core::config::NativeAgent::MAX_SUBAGENTS;

const CHILD_PROMPT: &str = "\n\nYou are a subagent: another agent started you for the one task \
below. Do it with your tools, then end with a reply that holds everything that agent needs, \
since it sees only your last message. You cannot ask that agent anything; ask the user only \
when the task cannot go on without them. Say nothing about long instruction files: the other \
agent does.";

/// What the chat's model can do when a subagent's faster version left the list: a running or ended
/// subagent takes no other model.
pub(crate) const NEW_SUBAGENT: &str = "Start a new subagent on another model.";

fn model_default(default: &str) -> String {
    format!("If left out, model defaults to {default} unless the named agent specifies a model.")
}

pub fn description(default: &str, models: &[String], agents: &[AgentFile], wake: bool) -> String {
    let mut text = "Starts a subagent for one self-contained task: searching or reading widely, or \
         work that can go on beside other work. It has the same tools except Task, works in the same \
         folder, and answers with one final message, which is this call's result. Several Task calls \
         in one reply run at the same time. Give it everything it needs in prompt: it sees nothing \
         of this conversation. description is a few words for the user."
        .to_owned();
    if wake {
        text.push_str(
            " Pass resume with a returned subagent ID to continue its conversation in this session \
        with the same model and tools. The call waits by default. Set run_in_background to true to return \
        immediately and receive the result later without polling.",
        );
    }
    if !models.is_empty() {
        text.push_str(&format!(" Choose model from {}. {}", models.join(", "), model_default(default)));
    }
    if !agents.is_empty() {
        text.push_str(" subagent_type picks an agent with its own instructions (general-purpose if left out):");
        for a in agents {
            text.push_str(&format!("\n- {}: {}", a.name, a.description));
        }
    }
    text
}

/// What Task says of the faster versions among its models, with the list's own words for each.
pub(crate) fn versions_note(config: &Config) -> String {
    let offered: Vec<String> = config
        .versions_offered()
        .into_iter()
        .map(|v| v.note.map_or(v.name.clone(), |note| format!("{} ({})", v.name, note.trim_end_matches('.'))))
        .collect();
    if offered.is_empty() {
        return String::new();
    }
    format!(
        " These are faster versions of a model: {}. Set one only when the user or an agent file asks for that speed.",
        offered.join(", ")
    )
}

/// The levels at least one model of the endpoint takes, low to max: what Task offers.
pub(crate) fn efforts(config: &Config) -> Vec<&'static str> {
    [Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max]
        .map(Effort::wire)
        .into_iter()
        .filter(|level| config.subagent_efforts.values().flatten().any(|l| l == level))
        .collect()
}

pub fn schema(default: &str, models: &[String], efforts: &[&str], wake: bool) -> Value {
    let mut model = json!({"type": "string", "description": model_default(default)});
    if !models.is_empty() {
        model["enum"] = json!(models);
    }
    let mut schema = json!({
        "type": "object",
        "properties": {
            "description": {"type": "string", "description": "The task in a few words"},
            "prompt": {"type": "string", "description": "The whole task, with what the subagent needs to know"},
            "subagent_type": {"type": "string", "description": "The kind of agent; general-purpose if left out"},
            "model": model
        },
        "required": ["description", "prompt"],
        "additionalProperties": false
    });
    if !efforts.is_empty() {
        schema["properties"]["effort"] = json!({
            "type": "string",
            "enum": efforts,
            "description": "How hard it thinks; yours if left out. A model takes only some of these."
        });
    }
    if wake {
        schema["properties"]["resume"] =
            json!({"type":"string","description":"A finished subagent ID from this session"});
        schema["properties"]["run_in_background"] = json!({"type":"boolean"});
    }
    schema
}

/// Where a child stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildState {
    /// Waiting for a place: as many run as the limit allows.
    Waiting,
    Running,
    /// Waiting for the user's answer to one of its calls.
    Asking,
    Done,
    Failed,
    Stopped,
}

/// A child's call that waits for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildAsk {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// One Task call and the child it started or went on with, as the parent's file records it: once
/// when it starts and again when it ends. The call is named by its message's own mark
/// (`news::launch`) and its id, as providers use call ids again.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ChildRecord {
    pub(crate) id: String,
    pub(crate) launch: String,
    pub(crate) call: String,
    kind: String,
    title: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    pub(crate) started_ms: i64,
    /// How and when it ended; without them the session was closed while it ran.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "end_state")]
    state: Option<ChildState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_ms: Option<i64>,
    /// The place of the call's message in the conversation, for an undo.
    #[serde(skip)]
    position: usize,
}

/// Only ends are recorded, so any other word, a newer version's, says that it ended too.
fn end_state<'de, D: serde::Deserializer<'de>>(record: D) -> Result<Option<ChildState>, D::Error> {
    let word: Value = serde::Deserialize::deserialize(record)?;
    Ok((!word.is_null()).then(|| match word.as_str() {
        Some("done") => ChildState::Done,
        Some("failed") => ChildState::Failed,
        _ => ChildState::Stopped,
    }))
}

impl ChildRecord {
    pub(crate) fn same_call(&self, other: &ChildRecord) -> bool {
        self.is_of(&other.launch, &other.call)
    }

    fn is_of(&self, launch: &str, call: &str) -> bool {
        self.launch == launch && self.call == call
    }
}

/// What a child did and used since its latest start, for the window. A child of an earlier opening
/// of the session has none of it: its transcript has the rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChildWork {
    /// Its last tool call: the tool and what it was for, in one line.
    pub last_tool: Option<String>,
    /// The start of the text it writes, or wrote last, with "…" where it is cut.
    pub start: Option<Arc<str>>,
    /// The end of that text, which is its latest, with "…" where it is cut.
    pub text: Option<Arc<str>>,
    /// Its last message, or why there is none, once it ended.
    pub result: Option<Arc<str>>,
    /// The sum of its model calls.
    pub usage: Option<crate::Usage>,
    /// What those cost, by the catalogue's prices; `None` when one has no price.
    pub cost_nanos: Option<u64>,
}

impl ChildWork {
    fn count(&mut self, usage: crate::Usage, nanos: Option<u64>) {
        self.cost_nanos = match self.usage {
            None => nanos,
            Some(_) => self.cost_nanos.zip(nanos).map(|(a, b)| a.saturating_add(b)),
        };
        self.usage = Some(self.usage.map_or(usage, |before| before.plus(usage)));
    }
}

/// One child as the Agents tab shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildInfo {
    pub id: String,
    /// A live workflow controls this child, even before its step has published the child ID.
    pub workflow_managed: bool,
    /// The Task call that started it.
    pub call: String,
    pub kind: String,
    pub title: String,
    pub model: String,
    pub effort: Option<Effort>,
    pub state: ChildState,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub asks: Vec<ChildAsk>,
    /// Its model call waits this long for a busy gateway ([`Event::Busy`]).
    pub busy: Option<std::time::Duration>,
    pub work: ChildWork,
}

struct Child {
    // Last Task that contributed to this context, including a resume.
    position: usize,
    id: String,
    call: String,
    launch: Option<String>,
    kind: String,
    title: String,
    model: String,
    effort: Option<Effort>,
    prompt: String,
    /// The agent file's instructions and tools, for a `subagent_type` other than general-purpose.
    agent: Option<AgentFile>,
    /// Why it cannot start (an agent that does not exist).
    refused: Option<String>,
    started_ms: i64,
    anchor: Option<String>,
    session: Arc<OnceLock<Arc<Session>>>,
    woke: Arc<tokio::sync::Notify>,
    background: OnceLock<Arc<Background>>,
    run: Mutex<Run>,
    stop: AtomicBool,
    finished: tokio::sync::Notify,
    /// A workflow's agent: what it has in place of the tab's instructions and tools.
    lean: Option<LeanPart>,
}

struct LeanPart {
    /// The Workflow call its run began with: whoever hears what it was declined hears it of that.
    parent: String,
    /// The level its step names, which is what its requests are given. Without one they are
    /// built from the chat's own choice, and the child's `effort` only says what that comes to.
    effort: Option<Effort>,
    system: String,
    tools: Vec<String>,
    usage: UsageSink,
    calls: Arc<LeanCalls>,
    may_start: MayStart,
    started: HasPlace,
}

/// The model calls a workflow's agent may make. Asked before each one, where nothing is sent yet
/// ([`crate::config::CallGate`]), so that a limit holds to the call and not to about the call.
struct LeanCalls {
    max: u32,
    goes_on: GoesOn,
    made: Mutex<Made>,
}

/// The model calls a workflow's agent has made.
#[derive(Default)]
struct Made {
    /// The calls it was let make, each by what its request held that the one before it had not,
    /// in tokens ([`fresh`]): what such a call is taken for if it gives no counts.
    calls: Vec<u64>,
    /// The request of the newest of them, part by part.
    last: Parts,
    /// The request before that one: the newest again if the newest is refused.
    before: Parts,
    /// The requests of its summary writer that gave no counts, each by its size in tokens.
    aside: Vec<u64>,
    /// Why it was let make no more.
    barred: Option<String>,
}

impl Made {
    /// What it sent without token counts, when `counted` of its calls gave them: the summary
    /// requests, then the newest of the calls, since counts that come late are one sum for the
    /// calls before them.
    fn uncounted(&self, counted: u32) -> Vec<u64> {
        let calls = &self.calls[self.calls.len().min(counted as usize)..];
        self.aside.iter().chain(calls).copied().collect()
    }
}

const ENDED: &str = "Its workflow ended before it was done.";

/// `counted`: how many of its calls have given token counts. Every call it was let make has ended
/// when it asks for the next, so the others gave none.
impl crate::config::Gate for LeanCalls {
    fn call(&self, counted: u32, parts: &dyn Fn() -> Parts) -> Result<(), String> {
        let mut made = self.made.lock().unwrap();
        let why = if !(self.goes_on)(&made.uncounted(counted)) {
            ENDED.to_owned()
        } else if made.calls.len() >= self.max as usize {
            format!("It was ended after {} model calls, its step's limit.", self.max)
        } else {
            let parts = parts();
            let new = fresh(&made.last, &parts);
            made.calls.push(new);
            made.before = std::mem::replace(&mut made.last, parts);
            return Ok(());
        };
        made.barred = Some(why.clone());
        Err(why)
    }

    fn refused(&self) {
        let mut made = self.made.lock().unwrap();
        // The endpoint has nothing of that request in its cache either: the next one is measured
        // against the one before it.
        if made.calls.pop().is_some() {
            made.last = std::mem::take(&mut made.before);
        }
    }

    fn aside(&self, counted: u32) -> Result<(), String> {
        let mut made = self.made.lock().unwrap();
        if (self.goes_on)(&made.uncounted(counted)) {
            return Ok(());
        }
        made.barred = Some(ENDED.to_owned());
        Err(ENDED.to_owned())
    }

    fn aside_uncounted(&self, sent: u64) {
        self.made.lock().unwrap().aside.push(sent);
    }
}

impl LeanCalls {
    fn barred(&self) -> Option<String> {
        self.made.lock().unwrap().barred.clone()
    }
}

/// What the request `now` holds that the agent's request before it, `last`, did not, in tokens:
/// all that follows the start the two share, which the endpoint is taken to read from its cache
/// as it reads it for the calls it counts. The whole request where they share nothing of the
/// conversation: the first call, and one after a summary or whatever else changed the start.
fn fresh(last: &[(u64, u64)], now: &[(u64, u64)]) -> u64 {
    let size = |parts: &[(u64, u64)]| parts.iter().map(|(_, tokens)| tokens).sum::<u64>();
    let shared = last.iter().zip(now).take_while(|(before, after)| before == after).count();
    // The first part is the instructions and tools: a start is shared from the first message on.
    if shared < 2 { size(now) } else { size(&now[shared..]) }
}

type UsageSink = Arc<dyn Fn(crate::Usage) + Send + Sync>;
type GoesOn = Arc<dyn Fn(&[u64]) -> bool + Send + Sync>;
type MayStart = Arc<dyn Fn() -> bool + Send + Sync>;
type HasPlace = Arc<dyn Fn() + Send + Sync>;

/// What a workflow gives for one of its agents ([`crate::workflows`]): a child with its own short
/// instructions and only the tools its step names, in place of the tab's. It takes a place like
/// any child, its questions reach the user the same way, and Stop, an undo and the tab's closing
/// end it as they end any other.
pub(crate) struct Lean {
    /// A name of its own among the calls: the workflow's call and the agent's place in the plan.
    pub call: String,
    /// The Workflow call itself.
    pub parent: String,
    pub launch: Option<String>,
    pub position: usize,
    pub anchor: Option<String>,
    pub title: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub system: String,
    pub tools: Vec<String>,
    pub prompt: String,
    /// The model calls it may make before it is ended with what it has.
    pub max_calls: u32,
    /// Told the counts of each model call as it ends.
    pub usage: UsageSink,
    /// Asked before each of its model calls, a summary's too, with what it sent so far without
    /// token counts: for each call what its request held that the one before had not, in tokens
    /// (its whole request for the first, and after a summary), and each summary request whole.
    /// `false` once its workflow lets no agent call the model again (it reached a limit): the
    /// call under way ends and counts, the next is not made.
    pub goes_on: GoesOn,
    /// Asked while it waits for a place. `false` while its workflow is paused: it takes no place
    /// then, and [`Subagents::places_changed`] has it ask again.
    pub may_start: MayStart,
    /// Told when it has its place and runs.
    pub started: HasPlace,
}

/// Why a workflow's agent did not start.
pub(crate) enum NoStart {
    /// The user's Stop holds automatic work, until their next message.
    Stopped,
    /// The session closes or is replaced.
    Closing,
    Why(String),
}

/// A workflow's agent that was started.
pub(crate) struct LeanRun(Arc<Child>);

impl LeanRun {
    pub(crate) fn id(&self) -> &str {
        &self.0.id
    }

    pub(crate) fn model(&self) -> &str {
        &self.0.model
    }

    /// Its last message, or why there is none.
    pub(crate) async fn wait(&self) -> Result<String, String> {
        loop {
            let finished = self.0.finished.notified();
            if let Some(result) = self.0.run.lock().unwrap().result.clone() {
                return result;
            }
            finished.await;
        }
    }

    /// Whether it was told to stop: by its workflow, the user's Stop, an undo or the tab's closing.
    pub(crate) fn stopped(&self) -> bool {
        self.0.stop.load(Ordering::SeqCst)
    }

    /// What it sent without token counts, as [`Lean::goes_on`] is told it. For one that has ended.
    pub(crate) fn uncounted_calls(&self) -> Vec<u64> {
        let Some(lean) = &self.0.lean else { return Vec::new() };
        let counted = self.0.session.get().map_or(0, |s| s.counted_calls());
        lean.calls.made.lock().unwrap().uncounted(counted)
    }
}

struct Run {
    finishing: bool,
    report_stop: bool,
    state: ChildState,
    ended_ms: Option<i64>,
    asks: Vec<ChildAsk>,
    result: Option<Result<String, String>>,
    busy: Option<std::time::Duration>,
    work: ChildWork,
}

const FAULT: &str = "The subagent ended because of an internal fault in Switch.";
/// What stands for the last message of a child that ended without one.
pub(crate) const NO_REPLY: &str = "(The subagent ended without a reply.)";

/// One of the places for children that run at once; the next child takes it when this goes.
struct Place(Arc<Subagents>, Arc<str>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.running.lock().unwrap().retain(|name| !Arc::ptr_eq(name, &self.1));
        self.0.place.notify_waiters();
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;
type Relay = Arc<dyn Fn(Event) + Send + Sync>;
type Save = Box<dyn Fn(&ChildRecord) + Send + Sync>;

/// Takes out every call of the children that a message from `at` on started or went on with.
fn take_from(calls: &mut Vec<ChildRecord>, at: usize) -> Vec<ChildRecord> {
    let gone: Vec<String> = calls.iter().filter(|c| c.position >= at).map(|c| c.id.clone()).collect();
    calls.extract_if(.., |c| gone.contains(&c.id)).collect()
}

#[derive(Default)]
struct Step {
    message: Option<(Option<String>, usize)>,
    calls: std::collections::HashMap<String, Started>,
}

type Started = Result<Arc<Child>, String>;

pub struct Subagents {
    shells: Arc<Shells>,
    step: Mutex<Step>,
    parent: String,
    config: Config,
    /// Live `(parent_window, subagent_windows)`, read when a subagent starts or is resumed.
    windows: Mutex<(Option<u64>, std::collections::HashMap<String, u64>)>,
    key_loader: Option<crate::KeyLoader>,
    /// Every key the parent used: kept out of a child's file and of what it shows too.
    used: Arc<std::sync::Mutex<crate::redact::Redactor>>,
    dir: Option<PathBuf>,
    pub(crate) costs: crate::history::child_cost::Shared,
    undo: Arc<crate::undo::Undo>,
    limit: Mutex<usize>,
    running: Mutex<Vec<Arc<str>>>,
    place: tokio::sync::Notify,
    children: Mutex<Vec<Arc<Child>>>,
    /// The Task calls with a child, oldest first. Locked after `children` where both are. A child
    /// only named here is one from before the session was opened: it can be read, not resumed.
    calls: Mutex<Vec<ChildRecord>>,
    /// Those a staged undo took away, for a redo. Locked after `calls`.
    undone: Mutex<Vec<ChildRecord>>,
    /// Writes a record to the parent's file.
    save: OnceLock<Save>,
    notify: Mutex<Option<Notify>>,
    /// Told when a child's last card went: the parent's automatic work waited for it.
    settled: OnceLock<Notify>,
    /// Takes a child's events that belong in the parent's own stream.
    relay: OnceLock<Relay>,
    /// The agent files of the folder and the user, read when the session opens.
    agents: Vec<AgentFile>,
    images: Mutex<std::collections::HashMap<String, bool>>,
    /// Live search provider inherited by newly spawned subagents.
    search: Mutex<(Option<crate::tools::SearchProvider>, Vec<crate::tools::SearchProvider>)>,
    /// The session closes or is replaced: what ends now was not stopped by the user.
    closing: AtomicBool,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl Subagents {
    /// `config` is the parent's, its system prompt assembled; children's files go in `dir`.
    pub(crate) fn new(
        parent: &str,
        config: Config,
        dir: Option<PathBuf>,
        key_loader: Option<crate::KeyLoader>,
        used: Arc<std::sync::Mutex<crate::redact::Redactor>>,
        undo: Arc<crate::undo::Undo>,
        cx: &crate::tools::Context,
    ) -> Subagents {
        let agents = crate::agents::load(cx, config.claude_home.as_deref());
        let shells = cx.shells.clone();
        let search = Mutex::new((config.search.clone(), config.search_more.clone()));
        let windows = Mutex::new((config.context_window, config.subagent_windows.clone()));
        Subagents {
            shells,
            step: Mutex::default(),
            parent: parent.to_owned(),
            images: Mutex::new(config.model_images.clone()),
            config,
            windows,
            key_loader,
            used,
            dir,
            costs: Arc::default(),
            undo,
            limit: Mutex::new(DEFAULT_LIMIT),
            running: Mutex::default(),
            place: tokio::sync::Notify::new(),
            children: Mutex::default(),
            calls: Mutex::default(),
            undone: Mutex::default(),
            save: OnceLock::new(),
            notify: Mutex::default(),
            settled: OnceLock::new(),
            relay: OnceLock::new(),
            agents,
            search,
            closing: AtomicBool::new(false),
        }
    }

    /// Whether the session closes or is replaced ([`Self::close_all`]).
    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// The models an agent may run on, the tab's own among them, by name.
    pub(crate) fn model_names(&self) -> Vec<String> {
        self.config.model_names()
    }

    /// What Task says of the faster versions, for the workflows' help.
    pub(crate) fn versions_note(&self) -> String {
        versions_note(&self.config)
    }

    /// What an agent runs on when nothing names a model for it, in words. The speed is the chat's
    /// alone: an agent is fast only where a version is named.
    pub(crate) fn unnamed_model(&self) -> &'static str {
        if self.config.split_version(&self.config.model).is_some() {
            "this chat's model at normal speed"
        } else {
            "this chat's model"
        }
    }

    /// Whether `child` can go on: on its own model and at its own speed, or not at all.
    fn can_go_on(&self, child: &Child, asked: &str) -> Result<(), String> {
        let own = self.config.model_name(&child.model);
        if !asked.is_empty()
            && !asked.eq_ignore_ascii_case(&own)
            && self.find_model(Some(asked)).as_ref() != Some(&child.model)
        {
            return Err(format!(
                "That subagent runs on {own}, not on {asked}. Leave model out to go on with it, or start a new subagent."
            ));
        }
        match self.config.split_version(&child.model) {
            Some(_) if !self.config.versions.offers(&child.model) => {
                Err(format!("{} {NEW_SUBAGENT}", crate::config::not_listed(&own)))
            }
            _ => Ok(()),
        }
    }

    /// The listed model or the faster version `asked` for. An alias finds a model only: a version
    /// is run where it is named in full.
    fn find_model(&self, asked: Option<&str>) -> Option<String> {
        if let Some(version) = asked.and_then(|name| self.config.version_named(name.trim())) {
            return Some(version);
        }
        crate::agents::resolve_model(asked, &self.config.subagent_models)
    }

    /// A workflow can schedule agents without another model tool call or approval.
    pub(crate) fn check_workflow_mode(&self) -> Result<(), String> {
        if self.config.rules.read().unwrap().plan_denies(crate::workflows::NAME) {
            return Err(crate::rules::PLAN_ONLY.into());
        }
        Ok(())
    }

    /// Why no automatic work starts now, where it does not: the user's Stop holds it until their
    /// next message, or the turn's budget is spent.
    pub(crate) fn not_now(&self) -> Option<String> {
        let calls = self.config.calls.as_ref()?;
        let why = calls.allowed().err()?;
        Some(if calls.held_by_stop() {
            "Stop holds automatic work until the user's next message.".to_owned()
        } else {
            why.to_owned()
        })
    }

    /// A tool call in one line: the tool, and what its input says it is for.
    fn tool_line(&self, name: &str, input: &Value) -> String {
        let about = ["description", "command", "file_path", "pattern", "query", "url", "path"]
            .iter()
            .find_map(|key| input.get(key)?.as_str())
            .unwrap_or("");
        let line = self.masked(&format!("{name} {about}"));
        line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect()
    }

    /// What the parent keeps out of its files, kept out of `text` too.
    pub(crate) fn masked(&self, text: &str) -> String {
        self.used.held().text(text).into_owned()
    }

    /// The model and effort a workflow's agent runs with when its step asks for these, or why it
    /// cannot: the same choice and the same words as a Task call's.
    pub(crate) fn lean_model(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<(String, Option<Effort>), String> {
        let model = match model {
            None => self.config.base_model().to_owned(),
            Some(asked) => self.find_model(Some(asked)).ok_or_else(|| {
                self.config.version_gone(asked).unwrap_or_else(|| {
                    format!("There is no model {asked} on this endpoint. These are: {}.", self.model_names().join(", "))
                })
            })?,
        };
        let Some(asked) = effort else { return Ok((model, None)) };
        let levels = self.levels(&model);
        let name = self.config.model_name(&model);
        match Effort::from_wire(asked).filter(|e| levels.iter().any(|l| l == e.wire())) {
            Some(level) => Ok((model, Some(level))),
            None if levels.is_empty() => Err(format!("{name} has no effort levels to choose. Leave effort out.")),
            None => Err(format!("{name} has no effort {asked}. It takes: {}.", levels.join(", "))),
        }
    }

    /// The effort levels `model` takes; a faster version takes its model's.
    fn levels(&self, model: &str) -> &[String] {
        self.config.subagent_efforts.get(self.config.base_of(model)).map(Vec::as_slice).unwrap_or_default()
    }

    /// The level a child on `model` runs at when nothing names one for it: the chat's own choice,
    /// else the one the model stands for.
    fn inherited_effort(&self, model: &str) -> Option<Effort> {
        if let Some(level) = self.config.effort {
            Some(level)
        } else if model == self.config.model {
            self.config.effective_effort()
        } else {
            // A level in the selected model id belongs to that model, not the parent.
            let mut selected = self.config.clone();
            selected.model = model.to_owned();
            selected.effective_effort()
        }
    }

    /// Starts a workflow's agent. Unlike Task, it waits for a place.
    pub(crate) fn start_lean(self: &Arc<Self>, lean: Lean) -> Result<LeanRun, NoStart> {
        self.check_workflow_mode().map_err(NoStart::Why)?;
        let mut children = self.children.lock().unwrap();
        if self.is_closing() {
            return Err(NoStart::Closing);
        }
        if let Some(calls) = &self.config.calls
            && let Err(why) = calls.allowed()
        {
            return Err(if calls.held_by_stop() { NoStart::Stopped } else { NoStart::Why(why.to_owned()) });
        }
        let (model, asked) = self.lean_model(lean.model.as_deref(), lean.effort.as_deref()).map_err(NoStart::Why)?;
        // What its card and its record say it runs at, as a Task's child says it: a step that
        // names no level runs at the chat's.
        let effort = asked.or_else(|| self.inherited_effort(&model));
        let child = Arc::new(Child {
            position: lean.position,
            id: format!("{}-agent-{}", self.parent, uuid::Uuid::new_v4().simple()),
            background: OnceLock::new(),
            call: lean.call,
            launch: lean.launch,
            kind: "workflow".into(),
            title: lean.title,
            model,
            effort,
            prompt: lean.prompt,
            agent: None,
            refused: None,
            started_ms: now_ms(),
            anchor: lean.anchor,
            session: Arc::default(),
            woke: Arc::default(),
            run: Mutex::new(Run {
                finishing: false,
                report_stop: false,
                state: ChildState::Waiting,
                ended_ms: None,
                asks: Vec::new(),
                result: None,
                busy: None,
                work: ChildWork::default(),
            }),
            stop: AtomicBool::new(false),
            finished: tokio::sync::Notify::new(),
            lean: Some(LeanPart {
                parent: lean.parent,
                effort: asked,
                system: lean.system,
                tools: lean.tools,
                usage: lean.usage,
                calls: Arc::new(LeanCalls { max: lean.max_calls, goes_on: lean.goes_on, made: Mutex::default() }),
                may_start: lean.may_start,
                started: lean.started,
            }),
        });
        children.push(child.clone());
        let record = child.launch.clone().map(|launch| ChildRecord {
            id: child.id.clone(),
            launch,
            call: child.call.clone(),
            kind: child.kind.clone(),
            title: child.title.clone(),
            model: child.model.clone(),
            effort: child.effort.map(|e| e.wire().to_owned()),
            started_ms: child.started_ms,
            state: None,
            ended_ms: None,
            position: child.position,
        });
        self.calls.lock().unwrap().extend(record.clone());
        drop(children);
        self.launch(child.clone(), record, None);
        self.changed();
        Ok(LeanRun(child))
    }

    /// Ends one workflow agent, also while it waits for a place.
    pub(crate) fn stop_lean(&self, run: &LeanRun) {
        {
            let _run = run.0.run.lock().unwrap();
            run.0.stop.store(true, Ordering::SeqCst);
            if let Some(s) = run.0.session.get() {
                s.stop();
            }
        }
        self.place.notify_waiters();
    }

    /// Ends one workflow agent whose turn was undone: as [`Self::stop_lean`], and the background
    /// work it started ends with it, as for a Task's child ([`Self::discard_from`]).
    pub(crate) fn discard_lean(&self, run: &LeanRun) {
        {
            let _run = run.0.run.lock().unwrap();
            run.0.stop.store(true, Ordering::SeqCst);
            if let Some(s) = run.0.session.get() {
                s.discard_child();
            }
        }
        self.place.notify_waiters();
    }

    /// The workflow agents that ran in the turns of `prompts`, which are undone: each ends as by
    /// [`Self::discard_lean`], also one that has finished. A run that went on in such a turn
    /// stays with its earlier turn, so [`Self::discard_from`] does not reach its agents. What
    /// they started in the background is the ledger's to end, by the turn it was started in
    /// ([`Shells::kill_undone_turns`]): a child's own closing leaves it in the parent's list, and
    /// after a model change no child is here to ask.
    pub(crate) fn discard_lean_of(&self, prompts: &[String]) {
        let of_them: Vec<Arc<Child>> = {
            let children = self.children.lock().unwrap();
            let ran_there =
                |c: &&Arc<Child>| c.lean.is_some() && c.anchor.as_ref().is_some_and(|anchor| prompts.contains(anchor));
            children.iter().filter(ran_there).cloned().collect()
        };
        if of_them.is_empty() {
            return;
        }
        for child in &of_them {
            let _run = child.run.lock().unwrap();
            child.stop.store(true, Ordering::SeqCst);
            if let Some(s) = child.session.get() {
                s.discard_child();
            }
        }
        self.place.notify_waiters();
    }

    /// What a waiting agent asks before it takes a place changed ([`Lean::may_start`]): its
    /// workflow goes on after a pause.
    pub(crate) fn places_changed(&self) {
        self.place.notify_waiters();
    }

    pub(crate) fn set_model_images(&self, images: std::collections::HashMap<String, bool>) {
        let mut current = self.images.lock().unwrap();
        *current = images;
        let sessions: Vec<_> = self.children.lock().unwrap().iter().filter_map(|c| c.session.get().cloned()).collect();
        for session in sessions {
            session.set_model_images(current.clone());
        }
    }

    pub(crate) fn set_search(
        &self,
        provider: Option<crate::tools::SearchProvider>,
        more: Vec<crate::tools::SearchProvider>,
    ) {
        *self.search.lock().unwrap() = (provider.clone(), more.clone());
        let sessions: Vec<Arc<Session>> =
            self.children.lock().unwrap().iter().filter_map(|c| c.session.get().cloned()).collect();
        for session in sessions {
            session.set_search_providers(provider.clone(), more.clone());
        }
    }

    pub(crate) fn agents(&self) -> &[AgentFile] {
        &self.agents
    }

    pub(crate) fn set_notify(&self, notify: Notify) {
        *self.notify.lock().unwrap() = Some(notify);
    }

    pub(crate) fn set_save(&self, save: Save) {
        let _ = self.save.set(save);
    }

    /// Takes the calls the parent's file recorded. A child whose Task call, or a later one that
    /// went on with it, was undone is gone, as in the session that undid it; `undone`, the first
    /// message a staged undo hides, keeps what it hides for a redo. One without a recorded end
    /// does not run here: it was cut off.
    pub(crate) fn restore(&self, records: Vec<ChildRecord>, conversation: &Conversation, undone: Option<&str>) {
        let mut places = std::collections::HashMap::new();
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
        let mut calls: Vec<ChildRecord> = Vec::new();
        let mut gone = std::collections::HashSet::new();
        for mut record in records {
            match places.get(&record.launch) {
                Some(&at) => record.position = at,
                None => {
                    gone.insert(record.id);
                    continue;
                }
            }
            match calls.iter_mut().find(|c| c.same_call(&record)) {
                Some(old) => *old = record,
                None => calls.push(record),
            }
        }
        // One written late, after its first try failed, still stands where it was made.
        calls.sort_by_key(|c| c.position);
        let children = self.children.lock().unwrap();
        let mut current = self.calls.lock().unwrap();
        calls.retain(|c| !gone.contains(&c.id) && !children.iter().any(|live| live.id == c.id) && self.has_file(&c.id));
        *self.undone.lock().unwrap() = take_from(&mut calls, cut);
        calls.extend(current.drain(..).filter(|c| children.iter().any(|live| live.id == c.id)));
        *current = calls;
    }

    fn has_file(&self, id: &str) -> bool {
        self.file(id).is_some_and(|f| f.is_file())
    }

    /// A redo: the children the staged undo took away are there again, to read.
    pub(crate) fn bring_back(&self) {
        let mut calls = self.calls.lock().unwrap();
        calls.extend(self.undone.lock().unwrap().drain(..).filter(|c| self.has_file(&c.id)));
        calls.sort_by_key(|c| c.position);
        drop(calls);
        self.changed();
    }

    /// A child's own file. Its id came from the parent's: it is a name, never a path.
    fn file(&self, id: &str) -> Option<PathBuf> {
        let name = !id.is_empty() && !id.contains(['/', '\\', ':']);
        self.dir.as_ref().filter(|_| name).map(|dir| dir.join(format!("{id}.jsonl")))
    }

    /// The Task calls whose child can be opened: the mark of the call's message, its id, the child.
    /// One that ended before it had a conversation (an agent that does not exist) has none: the
    /// call's own row says why.
    pub(crate) fn openable(&self) -> Vec<(String, String, String)> {
        let children = self.children.lock().unwrap();
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| {
                children
                    .iter()
                    .find(|live| live.id == c.id)
                    .is_none_or(|live| live.session.get().is_some() || live.run.lock().unwrap().result.is_none())
            })
            .map(|c| (c.launch.clone(), c.call.clone(), c.id.clone()))
            .collect()
    }

    /// The conversation of a child from before the session was opened.
    pub(crate) fn past(&self, id: &str) -> Option<std::io::Result<Conversation>> {
        if self.find(id).is_some() || !self.calls.lock().unwrap().iter().any(|c| c.id == id) {
            return None;
        }
        Some(crate::history::conversation(&self.file(id)?))
    }

    /// Records how the run of `child` ended, unless an undo that is final took it away.
    fn ended(&self, child: &Child, state: ChildState, at: i64) {
        let record = {
            let mut calls = self.calls.lock().unwrap();
            let mut undone = self.undone.lock().unwrap();
            let Some(launch) = &child.launch else { return };
            let mut all = calls.iter_mut().chain(undone.iter_mut());
            let Some(record) = all.find(|c| c.is_of(launch, &child.call)) else { return };
            (record.state, record.ended_ms) = (Some(state), Some(at));
            record.clone()
        };
        self.write(&record);
    }

    fn write(&self, record: &ChildRecord) {
        if let Some(save) = self.save.get() {
            save(record);
        }
    }

    pub(crate) fn set_settled(&self, settled: Notify) {
        let _ = self.settled.set(settled);
    }

    /// Takes the card of `call` away; with the last one the child works on, and the parent hears.
    fn card_gone(&self, child: &Child, call: &str) {
        let last = {
            let mut run = child.run.lock().unwrap();
            let before = run.asks.len();
            run.asks.retain(|a| a.id != call);
            if run.asks.is_empty() && run.state == ChildState::Asking {
                run.state = ChildState::Running;
            }
            before > 0 && run.asks.is_empty()
        };
        if last && let Some(settled) = self.settled.get() {
            settled();
        }
    }

    pub(crate) fn set_relay(&self, relay: Relay) {
        let _ = self.relay.set(relay);
    }

    fn changed(&self) {
        let n = self.notify.lock().unwrap().clone();
        if let Some(n) = n {
            n();
        }
    }

    pub fn limit(&self) -> usize {
        *self.limit.lock().unwrap()
    }

    /// How many children may run at once, from 1 to `MAX_LIMIT`.
    pub fn set_limit(&self, n: usize) -> usize {
        let n = n.clamp(1, MAX_LIMIT);
        *self.limit.lock().unwrap() = n;
        self.place.notify_waiters();
        n
    }

    pub(crate) fn asking(&self) -> bool {
        self.children.lock().unwrap().iter().any(|c| !c.run.lock().unwrap().asks.is_empty())
    }

    pub fn has_active(&self) -> bool {
        self.children.lock().unwrap().iter().any(|c| {
            matches!(c.run.lock().unwrap().state, ChildState::Waiting | ChildState::Running | ChildState::Asking)
        })
    }

    pub fn list(&self) -> Vec<ChildInfo> {
        let children = self.children.lock().unwrap();
        let mut list: Vec<ChildInfo> = Vec::new();
        for c in self.calls.lock().unwrap().iter() {
            if children.iter().any(|live| live.id == c.id) {
                continue;
            }
            // The newest call of a child says where it stands.
            list.retain(|old| old.id != c.id);
            list.push(ChildInfo {
                id: c.id.clone(),
                workflow_managed: false,
                call: c.call.clone(),
                kind: c.kind.clone(),
                title: c.title.clone(),
                model: c.model.clone(),
                effort: c.effort.as_deref().and_then(Effort::from_wire),
                state: c.state.unwrap_or(ChildState::Stopped),
                started_ms: c.started_ms,
                ended_ms: c.ended_ms,
                asks: Vec::new(),
                busy: None,
                work: ChildWork::default(),
            });
        }
        list.extend(children.iter().map(|c| {
            let run = c.run.lock().unwrap();
            ChildInfo {
                id: c.id.clone(),
                workflow_managed: c.lean.is_some(),
                call: c.call.clone(),
                kind: c.kind.clone(),
                title: c.title.clone(),
                model: c.model.clone(),
                effort: c.effort,
                state: run.state,
                started_ms: c.started_ms,
                ended_ms: run.ended_ms,
                asks: run.asks.clone(),
                busy: run.busy,
                work: run.work.clone(),
            }
        }));
        list
    }

    fn find(&self, id: &str) -> Option<Arc<Child>> {
        self.children.lock().unwrap().iter().find(|c| c.id == id).cloned()
    }

    /// Take a snapshot directly. Dropping a temporary Session handle
    /// could cancel a running child.
    pub(crate) fn history(&self, call: &str) -> Option<Conversation> {
        let child = self.children.lock().unwrap().iter().rfind(|c| c.call == call).cloned()?;
        Some(child.session.get()?.conversation())
    }

    /// A child's session, to read or answer.
    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        self.find(id).and_then(|c| c.session.get().cloned())
    }

    /// The user's answer to child `child`'s call `call`.
    pub fn answer(&self, child: &str, call: &str, answer: Answer) {
        let policy = self.session(child).and_then(|session| session.bash_approval_label(call));
        self.answer_card(child, call, policy, answer, || {});
    }

    pub(crate) fn answer_card(
        &self,
        child: &str,
        call: &str,
        policy: Option<&str>,
        answer: Answer,
        on_answer: impl FnOnce(),
    ) -> bool {
        self.finish_card(child, call, |session| session.answer_card(call, policy, answer, on_answer))
    }

    pub(crate) fn finish_card(&self, child: &str, call: &str, answer: impl FnOnce(&crate::Session) -> bool) -> bool {
        let Some(c) = self.find(child) else { return false };
        let Some(session) = c.session.get() else { return false };
        if !answer(session) {
            return false;
        }
        self.card_gone(&c, call);
        self.changed();
        true
    }

    /// The children the turns from `at` started go: they are stopped and forgotten. A run in the
    /// background ends in the ledger as killed, so it is not told of. Until the undo is `last` a
    /// redo can bring them back.
    pub(crate) fn discard_from(&self, at: usize, last: bool) {
        *self.step.lock().unwrap() = Step::default();
        self.children.lock().unwrap().retain(|c| {
            if c.position < at {
                return true;
            }
            let mut run = c.run.lock().unwrap();
            run.report_stop = false;
            c.stop.store(true, Ordering::SeqCst);
            if let Some(s) = c.session.get() {
                s.discard_child();
            }
            false
        });
        let mut calls = self.calls.lock().unwrap();
        let taken = take_from(&mut calls, at);
        let mut undone = self.undone.lock().unwrap();
        undone.extend(taken);
        if last {
            undone.clear();
        }
        drop((calls, undone));
        self.place.notify_waiters();
        self.changed();
    }

    /// Stops every child that has not ended, and those still waiting for a place.
    pub fn stop_all(&self) {
        for c in self.children.lock().unwrap().iter() {
            let mut run = c.run.lock().unwrap();
            run.report_stop = false;
            c.stop.store(true, Ordering::SeqCst);
            if let Some(s) = c.session.get() {
                s.stop();
            }
        }
        self.place.notify_waiters();
    }

    /// Closes every retained child session (running and finished) using the same unified close
    /// sequence, ending any background shells or work owned by the children.
    pub fn close_all(&self, background: bool) {
        self.closing.store(true, Ordering::SeqCst);
        for c in self.children.lock().unwrap().iter() {
            let mut run = c.run.lock().unwrap();
            run.report_stop = false;
            c.stop.store(true, Ordering::SeqCst);
            if let Some(s) = c.session.get() {
                s.close_child(background);
            }
        }
        self.place.notify_waiters();
    }

    /// The Task call `call_id` of the newest step: starts every Task call of that step that has
    /// not started, then waits for this one's child and gives its last message.
    pub(crate) async fn run(
        self: &Arc<Self>,
        conversation: Option<&Conversation>,
        call_id: &str,
        anchor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let messages = conversation
            .and_then(|c| oi_kit_agent::operation::messages_since_kickoff(c).ok())
            .ok_or("The subagent could not be started.")?;
        let (index, last) = messages
            .iter()
            .enumerate()
            .rfind(|(_, m)| m.role == rmcp::model::Role::Assistant)
            .ok_or("The subagent could not be started.")?;
        // Providers may reuse message ids as well as call ids. Use the kickoff's local id and
        // the requesting message's position within that turn.
        let message = (messages[0].id.clone(), index);
        let child = {
            let mut step = self.step.lock().unwrap();
            if step.message.as_ref() != Some(&message) {
                step.message = Some(message);
                step.calls.clear();
                let launch = crate::news::launch(last);
                for (id, input) in task_calls(last) {
                    let result = self.start(
                        anchor.clone(),
                        cancel,
                        &id,
                        launch.clone(),
                        &input,
                        conversation.unwrap().messages().len().saturating_sub(1),
                    );
                    step.calls.insert(id, result);
                }
            }
            step.calls.get(call_id).cloned().ok_or("The subagent could not be started.")??
        };
        if let Some(work) = child.background.get() {
            return Ok(format!("{STARTED}{}. Subagent ID: {}. {WILL_HEAR}", work.id(), child.id));
        }
        let mut request = self.config.wake.then(|| self.shells.foreground(WaitingFor::Task, conversation));
        loop {
            let finished = child.finished.notified();
            if let Some(result) = child.run.lock().unwrap().result.clone() {
                if !self.config.wake {
                    return result;
                }
                return result.map(|text| format!("Subagent ID: {}\n\n{text}", child.id));
            }
            let Some(signal) = &mut request else {
                finished.await;
                continue;
            };
            tokio::select! {
                biased;
                () = finished => {},
                Ok(()) = signal.changed() => {
                    // Publication and promotion have one winner. Never register a
                    // background job after its answer has already been published.
                    let run = child.run.lock().unwrap();
                    if !run.finishing {
                        let work = child.background.get_or_init(|| self.shells.agent(child.title.clone(), &child.call, child.launch.clone()));
                        return Ok(format!("{STARTED}{}. Subagent ID: {}. {WILL_HEAR}", work.id(), child.id));
                    }
                }
            }
        }
    }

    fn task(&self, id: &str) -> Option<Arc<Child>> {
        self.children
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.lean.is_none() && (c.id == id || c.background.get().is_some_and(|b| b.id() == id)))
            .cloned()
    }

    pub(crate) fn stop_one(&self, id: &str) -> bool {
        self.task(id).is_some_and(|child| self.stop_task(&child))
    }

    /// Ends this start of a Task, and lets the parent hear of it.
    fn stop_task(&self, child: &Child) -> bool {
        let mut run = child.run.lock().unwrap();
        if run.finishing || child.stop.swap(true, Ordering::SeqCst) {
            return false;
        }
        run.report_stop = true;
        if let Some(session) = child.session.get() {
            session.stop();
        }
        self.place.notify_waiters();
        true
    }

    pub(crate) fn message(&self, id: &str, text: &str, user: bool) -> bool {
        let Some(child) = self.task(id) else { return false };
        let run = child.run.lock().unwrap();
        !run.finishing
            && !child.stop.load(Ordering::SeqCst)
            && child.session.get().is_some_and(|session| session.queue_child_message(&self.masked(text), user))
    }

    fn reserve(self: &Arc<Self>, title: &str) -> Result<Place, String> {
        let mut running = self.running.lock().unwrap();
        let limit = self.limit();
        if running.len() >= limit {
            let names = running.join(", ");
            return Err(format!(
                "Not started: {} of {limit} subagents are running. Wait for one to end, then call Task again. Running: {names}.",
                running.len()
            ));
        }
        let name: Arc<str> = if title.is_empty() { "untitled" } else { title }.into();
        running.push(name.clone());
        Ok(Place(self.clone(), name))
    }

    fn start(
        self: &Arc<Self>,
        anchor: Option<String>,
        cancel: &CancellationToken,
        call: &str,
        launch: Option<String>,
        input: &serde_json::Map<String, Value>,
        position: usize,
    ) -> Started {
        let mut children = self.children.lock().unwrap();
        if cancel.is_cancelled() {
            return Err("The subagent was stopped.".into());
        }
        if let Some(calls) = &self.config.calls {
            calls.allowed()?;
        }
        let text = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_owned();
        // Reserve before removing a resumed child or registering background work.
        let place = self.reserve(&text("description"))?;
        let resume = text("resume");
        let previous = if self.config.wake && input.get("resume").is_some_and(|id| !id.is_null()) {
            let old = children
                .iter()
                .position(|c| c.lean.is_none() && c.id == resume)
                .ok_or("Unknown subagent ID in this session.")?;
            if children[old].run.lock().unwrap().result.is_none() {
                return Err("That subagent is still working.".into());
            }
            self.can_go_on(&children[old], &text("model"))?;
            Some(children.remove(old))
        } else {
            None
        };
        let kind = previous
            .as_ref()
            .map(|c| c.kind.clone())
            .or_else(|| Some(text("subagent_type")))
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| "general-purpose".into());
        let agent = self.agents.iter().find(|a| a.name == kind).cloned();
        let mut refused = (agent.is_none() && kind != "general-purpose").then(|| {
            let names: Vec<&str> =
                std::iter::once("general-purpose").chain(self.agents.iter().map(|a| a.name.as_str())).collect();
            format!("There is no agent named {kind}. These are: {}.", names.join(", "))
        });
        let in_file = agent.as_ref().and_then(|a| a.model.as_deref());
        let named = Some(text("model")).filter(|m| !m.is_empty());
        if previous.is_none()
            && let Some(gone) = named.as_deref().or(in_file).and_then(|name| self.config.version_gone(name))
        {
            refused.get_or_insert(gone);
        }
        let model = previous
            .as_ref()
            .map(|c| c.model.clone())
            .or_else(|| named.map(|name| self.config.version_named(&name).unwrap_or(name)))
            .or_else(|| self.find_model(in_file))
            .unwrap_or_else(|| self.config.base_model().to_owned());
        let mut effort = agent.as_ref().and_then(|a| a.effort);
        // One that goes on keeps its own, as it keeps its model.
        let asked = text("effort");
        if previous.is_none() && !asked.is_empty() {
            let levels = self.levels(&model);
            let name = self.config.model_name(&model);
            match Effort::from_wire(&asked).filter(|e| levels.iter().any(|l| l == e.wire())) {
                Some(level) => effort = Some(level),
                None if levels.is_empty() => {
                    refused.get_or_insert_with(|| format!("{name} has no effort levels to choose. Leave effort out."));
                }
                None => {
                    let levels = levels.join(", ");
                    refused.get_or_insert_with(|| format!("{name} has no effort {asked}. It takes: {levels}."));
                }
            }
        }
        // A resume reuses the original session, including the choice inherited at launch.
        let effort =
            if let Some(child) = &previous { child.effort } else { effort.or_else(|| self.inherited_effort(&model)) };
        let child = Arc::new(Child {
            position,
            id: previous
                .as_ref()
                .map(|c| c.id.clone())
                .unwrap_or_else(|| format!("{}-agent-{}", self.parent, uuid::Uuid::new_v4().simple())),
            background: (self.config.wake && input.get("run_in_background").and_then(Value::as_bool) == Some(true))
                .then(|| self.shells.agent(text("description"), call, launch.clone()))
                .map(OnceLock::from)
                .unwrap_or_default(),
            call: call.to_owned(),
            launch,
            kind,
            title: text("description"),
            model,
            effort,
            prompt: text("prompt"),
            agent,
            refused,
            started_ms: now_ms(),
            anchor,
            session: previous.as_ref().map(|c| c.session.clone()).unwrap_or_default(),
            woke: previous.as_ref().map(|c| c.woke.clone()).unwrap_or_default(),
            run: Mutex::new(Run {
                finishing: false,
                report_stop: false,
                state: ChildState::Waiting,
                ended_ms: None,
                asks: Vec::new(),
                result: None,
                busy: None,
                work: ChildWork::default(),
            }),
            stop: AtomicBool::new(false),
            finished: tokio::sync::Notify::new(),
            lean: None,
        });
        children.push(child.clone());
        // One that cannot start has no conversation to open.
        let record =
            child.launch.clone().filter(|_| child.refused.is_none() && !child.prompt.is_empty()).map(|launch| {
                ChildRecord {
                    id: child.id.clone(),
                    launch,
                    call: child.call.clone(),
                    kind: child.kind.clone(),
                    title: child.title.clone(),
                    model: child.model.clone(),
                    effort: child.effort.map(|e| e.wire().to_owned()),
                    started_ms: child.started_ms,
                    state: None,
                    ended_ms: None,
                    position,
                }
            });
        self.calls.lock().unwrap().extend(record.clone());
        drop(children);
        self.launch(child.clone(), record, Some(place));
        self.changed();
        Ok(child)
    }

    /// Runs `child` to its end on the runtime, and records how it ended.
    fn launch(self: &Arc<Self>, child: Arc<Child>, record: Option<ChildRecord>, place: Option<Place>) {
        let this = self.clone();
        crate::runtime::get().spawn(async move {
            if let Some(record) = &record {
                this.write(record);
            }
            let result = panics::caught(this.drive(&child, place)).await.unwrap_or_else(|fault| {
                // Its turn may still run, with nobody left to read it.
                if let Some(session) = child.session.get() {
                    let _ = panics::caught_now(|| session.stop());
                }
                Err(fault.told(FAULT))
            });
            let clean = |text: String| {
                panics::point(&child.id, "mask");
                this.used.held().text(&text).into_owned()
            };
            // Without its words when they could not be masked.
            let result =
                panics::caught_now(|| result.map(clean).map_err(clean)).unwrap_or_else(|fault| Err(fault.told(FAULT)));
            // Publishing the ending briefly borrows the parent (and its writer).
            // Finish that callback before a reader sees the child as stopped
            // and can close and immediately reopen the session.
            let suppress = {
                let mut run = child.run.lock().unwrap();
                run.finishing = true;
                child.stop.load(Ordering::SeqCst) && !run.report_stop
            };
            if let Some(work) = child.background.get() {
                this.shells.answered(work, &result, suppress);
            }
            let state = match &result {
                Ok(_) => ChildState::Done,
                Err(_) if child.stop.load(Ordering::SeqCst) => ChildState::Stopped,
                Err(_) => ChildState::Failed,
            };
            let ended = now_ms();
            this.ended(&child, state, ended);
            let mut run = child.run.lock().unwrap();
            run.state = state;
            run.ended_ms = Some(ended);
            run.asks.clear();
            run.busy = None;
            run.work.result = Some(match &result {
                Ok(text) | Err(text) => text.as_str().into(),
            });
            run.result = Some(result);
            drop(run);
            child.finished.notify_waiters();
            this.changed();
        });
    }

    /// Waits for a place, runs the child to its end and gives its last message.
    async fn drive(self: &Arc<Self>, child: &Child, place: Option<Place>) -> Result<String, String> {
        if let Some(why) = &child.refused {
            return Err(why.clone());
        }
        if child.prompt.is_empty() {
            return Err("prompt is required.".into());
        }
        let _place = match place {
            Some(place) => place,
            None => loop {
                let ready = self.place.notified();
                if child.stop.load(Ordering::SeqCst) {
                    return Err("The subagent was stopped before it started.".into());
                }
                // Paused workflows leave every free place available to other work.
                if child.lean.as_ref().is_none_or(|lean| (lean.may_start)())
                    && let Ok(place) = self.reserve(&child.title)
                {
                    break place;
                }
                ready.await;
            },
        };
        if let Some(lean) = &child.lean {
            // The mode may have changed while this step waited for a place.
            self.check_workflow_mode()?;
            (lean.started)();
        }
        self.run_child(child).await
    }

    pub(crate) fn set_windows(&self, parent: Option<u64>, subagent_windows: std::collections::HashMap<String, u64>) {
        let mut windows = self.windows.lock().unwrap();
        let mut changed = Vec::new();
        if parent.is_some() && windows.0 != parent {
            windows.0 = parent;
            changed.push(self.config.base_model().to_owned());
        }
        for (model, size) in subagent_windows {
            if windows.1.get(&model) != Some(&size) {
                changed.push(self.config.base_of(&model).to_owned());
                windows.1.insert(model, size);
            }
        }
        drop(windows);
        if changed.is_empty() {
            return;
        }
        let children = self.children.lock().unwrap().clone();
        for child in children {
            if changed.iter().any(|model| model == self.config.base_of(&child.model))
                && let Some(session) = child.session.get()
            {
                session.set_context_window(self.window_for(&child.model));
            }
        }
    }

    /// A model's window is the same at every speed, so an agent on the chat's model has the chat's.
    pub(crate) fn window_for(&self, model: &str) -> Option<u64> {
        let (parent, subagent_windows) = &*self.windows.lock().unwrap();
        let model = self.config.base_of(model);
        if model == self.config.base_model() { *parent } else { subagent_windows.get(model).copied() }
    }

    async fn run_child(&self, child: &Child) -> Result<String, String> {
        let woke = &child.woke;
        panics::point(&child.id, "child");
        if child.session.get().is_none() {
            let mut config = self.config.clone();
            (config.search, config.search_more) = self.search.lock().unwrap().clone();
            config.model_images = self.images.lock().unwrap().clone();
            config.context_window = self.window_for(&child.model);
            config.model = child.model.clone();
            config.system_prompt = format!("{}{CHILD_PROMPT}", self.config.system_prompt);
            if let Some(lean) = &child.lean {
                config.system_prompt.clone_from(&lean.system);
                config.tools_only = Some(lean.tools.clone());
                config.call_gate = Some(crate::config::CallGate(lean.calls.clone()));
            }
            if let Some(agent) = &child.agent {
                config
                    .system_prompt
                    .push_str(&format!("\n\nYour instructions, as the {} agent:\n\n{}", agent.name, agent.prompt));
                config.tools_only = agent.tools.clone();
            }
            // A workflow's agent is given the level its step names and no other: the one worked
            // out for its card is what the chat's own choice comes to, and is not put in its place.
            if let Some(effort) = child.lean.as_ref().map_or(child.effort, |lean| lean.effort) {
                config.effort = Some(effort);
            }
            config.subagent_models = Vec::new();
            config.subagent_windows.clear();
            config.child = true;
            if let Some(scope) = &mut config.capture_scope {
                scope.push(uuid::Uuid::parse_str(&child.id).unwrap_or_else(|_| uuid::Uuid::new_v4()));
            }
            config.wake = false;
            config.parent_undo = child.anchor.as_ref().map(|anchor| (self.undo.clone(), anchor.clone()));
            config.child_shells = Some((self.shells.clone(), child.call.clone(), child.launch.clone()));

            let wake: crate::session::Wake = {
                let woke = woke.clone();
                Arc::new(move || woke.notify_one())
            };
            let file = self.file(&child.id);
            let session = Session::open_tab(child.id.clone(), config, file.as_deref(), wake, self.key_loader.clone())
                .map_err(|e| format!("The subagent could not be started: {e}"))?;
            let _ = child.session.set(Arc::new(session));
        }
        let session = child.session.get().unwrap();
        // A refresh may have arrived between cloning the config and publishing the session.
        // Serialize this update with refreshes so an older snapshot cannot win.
        session.set_model_images(self.images.lock().unwrap().clone());
        // Ensure a resumed or freshly created child sees the latest search configuration.
        {
            let search = self.search.lock().unwrap();
            session.set_search_providers(search.0.clone(), search.1.clone());
        }
        // Resuming reuses the writer and conversation, but the saved key and the model's window may
        // have changed.
        session.follow_context_window(self.window_for(&child.model));
        session.prepare_child()?;
        let child_keys = session.used_keys();
        let used = {
            let mut used = self.used.held();
            used.also(&child_keys);
            used.clone()
        };
        session.keep_out(&used);
        session.resume_on(child.anchor.clone(), Some((child.call.clone(), child.launch.clone())));
        #[cfg(test)]
        wait_before_child_send();
        {
            let mut run = child.run.lock().unwrap();
            if child.stop.load(Ordering::SeqCst) {
                return Err("The subagent was stopped.".into());
            }
            run.state = ChildState::Running;
            session.send(session.mask_text(&child.prompt));
        }
        self.changed();
        let mut missed = false;
        // A queued note can start another turn before this reader drains the preceding Idle.
        // Retain the text after the last tool call separately for each completed turn.
        let mut answers = Vec::new();
        let mut live = live::Live::default();
        loop {
            let notified = woke.notified();
            let mut end = None;
            let (events, idle) = session.drain_child();
            // Anything new: the parent's window may be showing this child.
            let mut changed = !events.is_empty();
            for e in events {
                match e {
                    Event::Usage(usage) | Event::OtherUsage(usage) => {
                        if let Some(lean) = &child.lean {
                            (lean.usage)(usage);
                        }
                        let nanos = crate::history::child_cost::price(session.catalogue(), &child.model, &usage);
                        self.costs.lock().unwrap().note(&child.id, nanos);
                        child.run.lock().unwrap().work.count(usage, nanos);
                        if matches!(e, Event::OtherUsage(_))
                            && !session.record_child_extra(nanos)
                            && let Some(relay) = self.relay.get()
                        {
                            relay(Event::Warning(
                                "Could not save extra subagent cost; reopened totals may be incomplete.".into(),
                            ));
                        }
                    }
                    Event::Ask { id, name, input } => {
                        let mut run = child.run.lock().unwrap();
                        if !run.asks.iter().any(|a| a.id == id) {
                            run.asks.push(ChildAsk { id, name, input });
                        }
                        run.state = ChildState::Asking;
                        changed = true;
                    }
                    // Settled without this side: nobody answered the card in time.
                    Event::ToolResult { id, .. } => self.card_gone(child, &id),
                    Event::Text { text: piece, .. } => live.push(&piece),
                    Event::ToolCall { name, input, .. } => {
                        self.tell(child, &mut live, true);
                        live.end();
                        child.run.lock().unwrap().work.last_tool = Some(self.tool_line(&name, &input));
                    }
                    Event::Idle(e) => {
                        self.tell(child, &mut live, true);
                        let text = live.end();
                        if e == End::Done {
                            answers.push(text);
                        }
                        end = Some(e);
                    }
                    Event::Unsent(prompts) => {
                        for p in prompts {
                            if p.id.starts_with("child-message-") {
                                if let Some(relay) = self.relay.get() {
                                    relay(Event::Warning(format!(
                                        "Subagent ended without reading: {}",
                                        self.masked(&p.text)
                                    )));
                                }
                                missed = true;
                            }
                        }
                    }
                    Event::Busy(wait) => child.run.lock().unwrap().busy = wait,
                    Event::Declined { id, name, input, .. } => {
                        if let Some(relay) = self.relay.get() {
                            let parent = child.lean.as_ref().map_or(&child.call, |lean| &lean.parent).clone();
                            relay(Event::Declined { id, name, input, parent: Some(parent) });
                        }
                    }
                    Event::Retry(r) => {
                        if let Some(relay) = self.relay.get() {
                            relay(Event::Retry(r));
                        }
                    }
                    _ => {}
                }
            }
            changed |= self.tell(child, &mut live, false);
            if changed {
                self.changed();
            }
            // An earlier Idle can precede a queued follow-up, including a permission pause.
            if let Some(end) = end
                && idle
            {
                // A workflow's agent that was let make no further model call.
                let barred = child.lean.as_ref().and_then(|lean| lean.calls.barred());
                let result = match (end, barred) {
                    (End::Done, _) => {
                        // The final turn is still in the transcript, including its full formatting.
                        answers.pop();
                        answers.push(last_answer(session));
                        Ok(())
                    }
                    (End::Stopped, _) => Err("The subagent was stopped.".into()),
                    (End::TurnLimit, Some(why)) => Err(format!("{why} What it had: {}", last_answer(session))),
                    (End::TurnLimit, None) => Err(format!(
                        "{} {}. What it had: {}",
                        crate::session::RESERVED,
                        session.budget_notice(),
                        last_answer(session)
                    )),
                    (End::Failed { message, .. }, _) => Err(format!("The subagent failed: {message}")),
                };
                let failed = result.is_err();
                if let Err(reason) = result {
                    answers.push(reason);
                }
                if missed {
                    answers.push("The subagent ended before reading a queued message.".into());
                }
                let report = answers.join("\n\n");
                return if failed || missed { Err(report) } else { Ok(report) };
            }
            if session.is_closed() && !session.is_running() {
                return Err("The subagent was stopped.".into());
            }
            match live.due() {
                // The last piece shows though no other one comes to wake this.
                Some(due) => tokio::select! {
                    () = notified => {}
                    () = tokio::time::sleep_until(due.into()) => {}
                },
                None => notified.await,
            }
        }
    }

    /// Gives the window what the child writes, when it is time or `last`: true when it did.
    fn tell(&self, child: &Child, live: &mut live::Live, last: bool) -> bool {
        let Some(text) = live.take(std::time::Instant::now(), last) else { return false };
        // The whole of it is masked before a cut can leave half a key, and its end may be one.
        let text = self.masked(text);
        let text = self.used.held().ended_text(&text);
        let mut run = child.run.lock().unwrap();
        run.work.start = Some(live::start(&text));
        run.work.text = Some(live::end(&text));
        true
    }
}

impl Drop for Subagents {
    fn drop(&mut self) {
        self.close_all(true);
    }
}

/// The child's final message: its last answer text, after its last tool call.
fn last_answer(session: &Session) -> String {
    let shown = session.shown();
    let last_tool = shown
        .iter()
        .rposition(|s| matches!(s.kind, crate::shown::ShownKind::Tool { .. } | crate::shown::ShownKind::Prompt(_)));
    let text: Vec<String> = shown
        .iter()
        .enumerate()
        .filter(|(i, _)| last_tool.is_none_or(|t| *i > t))
        .filter_map(|(_, s)| match &s.kind {
            crate::shown::ShownKind::Answer(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    let text = text.join("\n\n");
    if text.trim().is_empty() { NO_REPLY.into() } else { text }
}

/// The Task calls of the newest assistant message: their ids and inputs.
fn task_calls(
    last: &oi_kit_provider_types::conversation::message::Message,
) -> Vec<(String, serde_json::Map<String, Value>)> {
    last.content
        .iter()
        .filter_map(|c| match c {
            MessageContent::ToolRequest(r) => match &r.tool_call {
                Ok(call) if call.name == NAME => Some((r.id.clone(), call.arguments.clone().unwrap_or_default())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[cfg(test)]
static BEFORE_CHILD_SEND: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>> =
    Mutex::new(None);

#[cfg(test)]
fn wait_before_child_send() {
    let gate = BEFORE_CHILD_SEND.lock().unwrap().take();
    if let Some((arrived, release)) = gate {
        let _ = arrived.send(());
        let _ = release.recv();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{self, Call, FakeModel, Tokens};
    use std::time::{Duration, Instant};

    struct ClearGate;
    impl Drop for ClearGate {
        fn drop(&mut self) {
            *BEFORE_CHILD_SEND.lock().unwrap() = None;
        }
    }

    #[test]
    fn stop_all_between_check_and_send_admits_no_child_request() {
        let _clear = ClearGate;
        let model = FakeModel::start_dynamic(|rec| {
            let j = rec.json();
            let sys = j["system"].to_string();
            if sys.contains("You are a subagent:") {
                return fake::anthropic_turn(&["CHILD_LEAKED"], &[], Tokens::default());
            }
            if j["messages"].to_string().contains("tool_result") {
                return fake::anthropic_turn(&["Parent started child."], &[], Tokens::default());
            }
            fake::anthropic_turn(
                &[],
                &[Call(
                    "task_stop_race",
                    "Task",
                    json!({"description": "bg child", "prompt": "Do child work", "run_in_background": true}),
                )],
                Tokens::default(),
            )
        });
        let dir = std::env::temp_dir().join(format!("cs-agent-subagent-stop-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("parent.jsonl");
        let mut config = Config::new(crate::Format::Anthropic, &model.url, crate::Secret::new("k"), "m");
        config.cwd = dir.clone();
        config.wake = true;
        config.subagent_models = vec!["m".into()];
        let parent = Session::open_file("ses_stop_race_parent", config, &file, Arc::new(|| {})).unwrap();

        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *BEFORE_CHILD_SEND.lock().unwrap() = Some((arrived_tx, release_rx));

        parent.send("Start background child");
        arrived_rx.recv_timeout(Duration::from_secs(10)).expect("child must reach pre-send gate");

        // Parent Stop (and stop_all) completes while child sits right before session.send.
        parent.stop();
        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(5);
        while (parent.is_running() || parent.has_active_children()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!parent.is_running() && !parent.has_active_children());
        std::thread::sleep(Duration::from_millis(150));

        let child_reqs: Vec<_> = model
            .model_requests()
            .into_iter()
            .filter(|r| r.json()["system"].to_string().contains("You are a subagent:"))
            .collect();
        assert!(
            child_reqs.is_empty(),
            "no child model request may be admitted after stop_all returned, got {}",
            child_reqs.len()
        );
        if let Some(child_info) = parent.children().first()
            && let Some(child_session) = parent.child(&child_info.id)
        {
            assert!(
                child_session.conversation().messages().is_empty(),
                "stopped child must not submit its prompt after stop_all returned"
            );
        }
        parent.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_call_without_counts_is_taken_for_what_its_request_has_that_the_one_before_had_not() {
        use crate::config::Gate as _;
        // The instructions, the prompt, then what each call adds.
        let first = vec![(1, 900), (2, 12_000)];
        let second = [first.clone(), vec![(3, 40), (4, 300)]].concat();
        let third = [second.clone(), vec![(5, 40), (6, 2_000)]].concat();
        assert_eq!(fresh(&[], &first), 12_900, "the first call counts whole");
        assert_eq!(fresh(&first, &second), 340);
        assert_eq!(fresh(&second, &third), 2_040);
        assert_eq!(fresh(&third, &third), 0, "the same request again sends nothing new");
        // A summary took the place of the conversation: nothing of it was sent before.
        let summed = vec![(1, 900), (7, 1_500), (6, 2_000)];
        assert_eq!(fresh(&third, &summed), 4_400);
        // Other instructions or tools: the start itself changed.
        assert_eq!(fresh(&first, &[(8, 900), (2, 12_000)]), 12_900);
        // A message in the middle was replaced: what follows it is sent anew.
        let cut = vec![(1, 900), (2, 12_000), (3, 40), (9, 50), (5, 40), (6, 2_000)];
        assert_eq!(fresh(&third, &cut), 2_090);

        // The run is told each call by that, and each summary request that gave no counts whole.
        let told = Arc::new(Mutex::new(Vec::new()));
        let calls = LeanCalls {
            max: 3,
            goes_on: {
                let told = told.clone();
                Arc::new(move |uncounted: &[u64]| {
                    *told.lock().unwrap() = uncounted.to_vec();
                    true
                })
            },
            made: Mutex::default(),
        };
        calls.call(0, &|| first.clone()).unwrap();
        calls.call(0, &|| second.clone()).unwrap();
        assert_eq!(*told.lock().unwrap(), [12_900]);
        calls.aside(0).unwrap();
        assert_eq!(*told.lock().unwrap(), [12_900, 340], "a summary asks the run too");
        calls.aside_uncounted(13_500);
        calls.call(0, &|| summed.clone()).unwrap();
        assert_eq!(*told.lock().unwrap(), [13_500, 12_900, 340]);
        // Counts that came for the first two calls leave the summary and the newest call.
        let why = calls.call(2, &|| summed.clone()).unwrap_err();
        assert_eq!(*told.lock().unwrap(), [13_500, 4_400]);
        assert!(why.contains("3 model calls") && calls.barred().is_some(), "{why}");

        // A call whose request was refused is none of them, and what it would have sent is new
        // again for the call after it.
        let calls = LeanCalls { max: 5, goes_on: Arc::new(|_: &[u64]| true), made: Mutex::default() };
        calls.call(0, &|| first.clone()).unwrap();
        calls.call(0, &|| second.clone()).unwrap();
        calls.refused();
        assert_eq!(calls.made.lock().unwrap().uncounted(0), [12_900]);
        calls.call(0, &|| third.clone()).unwrap();
        assert_eq!(calls.made.lock().unwrap().uncounted(0), [12_900, 2_380]);
        // The first of all, refused: nothing was sent that counts.
        let calls = LeanCalls { max: 5, goes_on: Arc::new(|_: &[u64]| true), made: Mutex::default() };
        calls.call(0, &|| first.clone()).unwrap();
        calls.refused();
        assert!(calls.made.lock().unwrap().uncounted(0).is_empty());
        calls.call(0, &|| first.clone()).unwrap();
        assert_eq!(calls.made.lock().unwrap().uncounted(0), [12_900]);
    }
}
