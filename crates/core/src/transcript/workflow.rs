//! Ultracode workflow runs, as Claude Code 2.1.330 to 2.1.333 write them. Read from files only;
//! nothing here is inferred from a process.
//!
//! What is on disk (checked against the 212 run folders in this account's projects folder, 2026-12-01):
//!
//! - The `Workflow` call's input holds a script that begins with `export const meta = { name,
//!   description, phases: [{ title, detail, model }] }`, a JavaScript literal (single quotes,
//!   unquoted keys, trailing commas), not JSON. [`parse_meta`] reads exactly that and nothing
//!   else; a script that is not a pure literal gives no meta, and the journal's own phase names
//!   are used instead.
//! - The call's result says `async_launched` with `taskId`, `runId`, `workflowName`, `summary`
//!   (the description), `transcriptDir` and `scriptPath`. The task ends with a
//!   `<task-notification>` (completed or failed) or a TaskStop, as for every background task.
//! - The run folder `<session>/subagents/workflows/<runId>/` holds `journal.jsonl` and each
//!   agent's `agent-<id>.jsonl` and `.meta.json`. The journal has four kinds of line and only
//!   these: `launched`, `started` (key, agentId, label, phase), `result` (key, agentId, result)
//!   and `failed` (key, agentId, which can be empty). A `started` line is matched to its end by
//!   `key`. The sidecar never carries `finished`, so no agent's end is read from it.
//! - A resumed run (`resumeFromRunId`) keeps its run id and its folder: the same journal goes on
//!   without a new `launched` line, and a key whose agent did not finish is `started` again with
//!   a new agent id (52 keys on this machine). Its new task id is a new launch of the same run
//!   id; the newest launch owns the run and the older ones are folded into it. The journal's
//!   latest `started` of a key is the agent that counts; the earlier attempt is not listed.
//!
//! The journal is tailed from where it was last read. An agent's own transcript is read only
//! while its run is expanded in the panel and the agent has no result yet, and then only the
//! end of the file (the last tool call and whether it waits on its own background work).
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use super::tail::Tail;
use super::{AgentFollow, ItemId, Subagent};

/// The most of a script read for its `meta`; the literal is at the top.
const SCRIPT_HEAD: usize = 256 * 1024;
/// The end of an agent's transcript read for its last tool call.
const AGENT_WINDOW: u64 = 256 * 1024;
/// How deep a literal may nest, and how many values it may hold.
const MAX_DEPTH: usize = 8;
const MAX_VALUES: usize = 4096;

/// What a workflow script's `meta` literal says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowMeta {
    pub name: Option<String>,
    pub description: Option<String>,
    pub phases: Vec<PhaseMeta>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhaseMeta {
    pub title: String,
    pub detail: Option<String>,
    pub model: Option<String>,
}

/// What the launching call's result says of a workflow task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowLaunch {
    pub run_id: String,
    /// `workflowName`, which is the meta's name.
    pub name: String,
    /// `summary`, which is the meta's description.
    pub summary: String,
    /// `transcriptDir`, as recorded (the folder is looked for next to the session first).
    pub dir: Option<PathBuf>,
    pub script_path: Option<PathBuf>,
    /// From the call's inline script, when it had one.
    pub meta: Option<WorkflowMeta>,
    /// The `Workflow` call that started it, in the conversation.
    pub call: Option<ItemId>,
}

impl WorkflowLaunch {
    pub(super) fn from_result(structured: &Value, call: Option<(ItemId, Option<WorkflowMeta>)>) -> Option<Self> {
        let (call, meta) = match call {
            Some((item, meta)) => (Some(item), meta),
            None => (None, None),
        };
        let run_id = structured["runId"].as_str().filter(|id| valid_run(id))?;
        let text = |key: &str| structured[key].as_str().unwrap_or_default().chars().take(2000).collect::<String>();
        let path = |key: &str| structured[key].as_str().filter(|p| !p.is_empty() && p.len() < 4096).map(PathBuf::from);
        Some(Self {
            run_id: run_id.into(),
            name: text("workflowName"),
            summary: text("summary"),
            dir: path("transcriptDir"),
            script_path: path("scriptPath"),
            meta,
            call,
        })
    }
}

/// `wf_` and the hex of a short id: the name of the run's folder, so nothing else can be one.
pub(super) fn valid_run(id: &str) -> bool {
    id.strip_prefix("wf_").is_some_and(|rest| {
        (1..=48).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_agent(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// ---------------------------------------------------------------------------------------------
// The meta literal

#[derive(Debug)]
enum Lit {
    Str(String),
    /// A number, true, false or null: accepted, never used.
    Other,
    Array(Vec<Lit>),
    Object(Vec<(String, Lit)>),
}

impl Lit {
    fn get(&self, key: &str) -> Option<&Lit> {
        match self {
            Lit::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Lit::Str(text) => Some(text.clone()).filter(|t| !t.is_empty()),
            _ => None,
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    values: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    /// Spaces and comments.
    fn skip(&mut self) {
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.at += rest.len() - trimmed.len();
            if trimmed.starts_with("//") {
                self.at += trimmed.find('\n').unwrap_or(trimmed.len());
            } else if let Some(body) = trimmed.strip_prefix("/*") {
                let Some(end) = body.find("*/") else {
                    self.at = self.text.len();
                    return;
                };
                self.at += 2 + end + 2;
            } else {
                return;
            }
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip();
        if self.peek() == Some(c) {
            self.at += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Option<Lit> {
        self.values += 1;
        if depth > MAX_DEPTH || self.values > MAX_VALUES {
            return None;
        }
        self.skip();
        match self.peek()? {
            '\'' | '"' => self.string().map(Lit::Str),
            // A template literal is a string only when nothing is spliced into it.
            '`' => self.string().map(Lit::Str),
            '[' => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    if self.eat(']') {
                        return Some(Lit::Array(items));
                    }
                    items.push(self.value(depth + 1)?);
                    if !self.eat(',') {
                        return self.eat(']').then_some(Lit::Array(items));
                    }
                }
            }
            '{' => {
                self.bump();
                let mut fields = Vec::new();
                loop {
                    if self.eat('}') {
                        return Some(Lit::Object(fields));
                    }
                    self.skip();
                    let key = match self.peek()? {
                        '\'' | '"' => self.string()?,
                        c if c.is_ascii_alphabetic() || c == '_' || c == '$' => self.ident(),
                        _ => return None,
                    };
                    if !self.eat(':') {
                        return None;
                    }
                    fields.push((key, self.value(depth + 1)?));
                    if !self.eat(',') {
                        return self.eat('}').then_some(Lit::Object(fields));
                    }
                }
            }
            c if c.is_ascii_digit() || c == '-' => {
                self.at +=
                    self.rest().find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')))?;
                Some(Lit::Other)
            }
            _ => {
                let word = self.ident();
                matches!(word.as_str(), "true" | "false" | "null").then_some(Lit::Other)
            }
        }
    }

    fn ident(&mut self) -> String {
        let rest = self.rest();
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
        self.at += end;
        rest[..end].to_owned()
    }

    fn string(&mut self) -> Option<String> {
        let quote = self.bump()?;
        let mut out = String::new();
        loop {
            let c = self.bump()?;
            match c {
                c if c == quote => return Some(out),
                '\\' => match self.bump()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '0' => out.push('\0'),
                    'u' => {
                        let hex: String = self.rest().chars().take(4).collect();
                        self.at += hex.len();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    'x' => {
                        let hex: String = self.rest().chars().take(2).collect();
                        self.at += hex.len();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    '\n' => {}
                    other => out.push(other),
                },
                // Code in a template literal: not a plain value.
                '$' if quote == '`' && self.peek() == Some('{') => return None,
                '\n' if quote != '`' => return None,
                c => out.push(c),
            }
            if out.len() > 8192 {
                return None;
            }
        }
    }
}

/// The workflow's `meta`, from the top of its script. `None` for anything that is not a plain
/// literal (an identifier, a call, a concatenation, a spread): the tool requires a pure literal,
/// and no code is ever run or guessed at here.
pub fn parse_meta(script: &str) -> Option<WorkflowMeta> {
    let head = &script[..script.floor_char_boundary(script.len().min(SCRIPT_HEAD))];
    let at = head.find("export const meta")?;
    let rest = &head[at + "export const meta".len()..];
    let rest = rest.trim_start().strip_prefix('=')?;
    let mut parser = Parser { text: rest, at: 0, values: 0 };
    let literal = parser.value(0)?;
    let Lit::Object(_) = literal else { return None };
    let phases = match literal.get("phases") {
        Some(Lit::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Lit::Str(title) => Some(PhaseMeta { title: title.clone(), ..PhaseMeta::default() }),
                Lit::Object(_) => Some(PhaseMeta {
                    title: item.get("title")?.text()?,
                    detail: item.get("detail").and_then(Lit::text),
                    model: item.get("model").and_then(Lit::text),
                }),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(WorkflowMeta {
        name: literal.get("name").and_then(Lit::text),
        description: literal.get("description").and_then(Lit::text),
        phases,
    })
}

// ---------------------------------------------------------------------------------------------
// What the panel shows

/// How a run ended, from its notification or a TaskStop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowEnd {
    Completed,
    Failed,
    Stopped,
    /// A notification came without a recognised outcome.
    Reported,
}

/// An agent of a run, as the journal and (while watched) its own transcript say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRun {
    Running,
    /// It gave its final answer while background work of its own still runs (the Waiting state
    /// of ordinary agents). Known only while its run is expanded and its transcript is read.
    Waiting,
    Done,
    Failed,
    /// Started, never reported, and the run is over.
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowAgent {
    pub id: String,
    pub label: String,
    /// The agent's model: its sidecar's (read while the run is expanded), else its phase's.
    pub model: Option<String>,
    /// The effort it ran at, from its own transcript (read while the run is expanded).
    pub effort: Option<String>,
    pub state: AgentRun,
    /// The newest tool call in its own transcript, for a running one in an expanded run.
    pub last_tool: Option<String>,
    /// Its transcript file is on disk: a failed agent may never have had one, and then there is
    /// nothing to open.
    pub has_transcript: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowPhase {
    pub title: String,
    pub detail: Option<String>,
    pub agents: Vec<WorkflowAgent>,
}

impl WorkflowPhase {
    pub fn count(&self, state: AgentRun) -> usize {
        self.agents.iter().filter(|a| a.state == state).count()
    }

    /// Running or waiting.
    pub fn active(&self) -> usize {
        self.agents.iter().filter(|a| matches!(a.state, AgentRun::Running | AgentRun::Waiting)).count()
    }
}

/// One workflow run as the session records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowRun {
    /// The launching call's result: stable for the run's row while the transcript is.
    pub at: ItemId,
    /// The `Workflow` call, when it is in the loaded part of the conversation.
    pub call: Option<ItemId>,
    pub task_id: String,
    pub run_id: String,
    pub name: String,
    pub description: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub end: Option<WorkflowEnd>,
    /// The run was resumed: this launch went on in the folder of an earlier one.
    pub resumed: bool,
    /// The run's folder was found.
    pub found: bool,
    /// No end is recorded, yet nothing in the run's folder (its journal, its agents' transcripts)
    /// was written for [`STALL_MS`]: the run is taken as over (a session that hung or crashed
    /// without its end notice), so the gates stop waiting on it. A write makes it live again.
    pub stalled: bool,
    pub phases: Vec<WorkflowPhase>,
}

/// How long a run's folder may go unwritten before a run with no end counts as over.
pub const STALL_MS: u128 = 120_000;
/// The same while the agent that wrote last has a tool call open: a single agent in a long
/// command (a build, a test run) writes nothing until it returns, so two quiet minutes say
/// nothing then (release review 2). A session that hung with a call open still ends the hold.
pub const STALL_OPEN_MS: u128 = 30 * 60_000;

impl WorkflowRun {
    pub fn agents(&self) -> impl Iterator<Item = &WorkflowAgent> {
        self.phases.iter().flat_map(|p| p.agents.iter())
    }

    pub fn count(&self, state: AgentRun) -> usize {
        self.agents().filter(|a| a.state == state).count()
    }

    pub fn active(&self) -> usize {
        self.agents().filter(|a| matches!(a.state, AgentRun::Running | AgentRun::Waiting)).count()
    }
}

// ---------------------------------------------------------------------------------------------
// Reading a run folder

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Open,
    Done,
    Failed,
}

struct Rec {
    id: String,
    label: String,
    phase: Option<String>,
    outcome: Outcome,
    /// The sidecar's model, once read (an expanded run only).
    model: Option<String>,
    effort: Option<String>,
    sidecar_read: bool,
    follow: Option<AgentFollow>,
    last_tool: Option<String>,
    waiting: bool,
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    key: String,
    #[serde(default, rename = "agentId")]
    agent: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    phase: Option<String>,
}

/// One run's folder, followed from where it was last read.
pub(super) struct Follow {
    pub(super) dir: PathBuf,
    journal: Option<Tail>,
    /// In the order the keys first started; a restarted key keeps its place.
    recs: Vec<Rec>,
    by_key: BTreeMap<String, usize>,
    meta: Option<WorkflowMeta>,
    script: Option<PathBuf>,
    script_tried: bool,
    /// The run has ended and one poll after that read its journal to the end: it is not read again
    /// until a new launch of the run (a resume) or a row opened in the panel asks.
    pub(super) settled: bool,
    /// The newest write in the run's folder, as of the last poll.
    pub(super) last_write: Option<std::time::SystemTime>,
    /// The agent transcript written last ends in a tool call with no result yet.
    pub(super) open_call: bool,
}

impl Follow {
    pub(super) fn new(dir: PathBuf, launch: &WorkflowLaunch) -> Self {
        Self {
            dir,
            journal: None,
            recs: Vec::new(),
            by_key: BTreeMap::new(),
            meta: launch.meta.clone(),
            script: launch.script_path.clone(),
            script_tried: false,
            settled: false,
            last_write: None,
            open_call: false,
        }
    }

    pub(super) fn found(&self) -> bool {
        self.journal.is_some()
    }

    pub(super) fn agent_path(&self, id: &str) -> Option<PathBuf> {
        (valid_agent(id) && self.recs.iter().any(|r| r.id == id)).then(|| self.dir.join(format!("agent-{id}.jsonl")))
    }

    pub(super) fn knows(&self, id: &str) -> bool {
        self.recs.iter().any(|r| r.id == id)
    }

    /// Read what the journal gained since the last call; true when the rows changed.
    pub(super) fn poll(&mut self) -> io::Result<bool> {
        if self.journal.is_none() {
            match Tail::open(&self.dir.join("journal.jsonl"), 0) {
                Ok(tail) => self.journal = Some(tail),
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(err),
            }
        }
        let journal = self.journal.as_mut().expect("journal opened");
        let mut changed = false;
        if journal.replaced()? {
            *journal = Tail::open(&self.dir.join("journal.jsonl"), 0)?;
            self.recs.clear();
            self.by_key.clear();
            changed = true;
        }
        let (recs, by_key) = (&mut self.recs, &mut self.by_key);
        journal.append(|_, line| changed |= apply(recs, by_key, line))?;
        self.last_write = newest_write(&self.dir);
        self.open_call = newest_agent(&self.dir).is_some_and(|file| ends_in_open_call(&file));
        Ok(changed)
    }

    /// Whether a run with no end has gone quiet: its folder was found and nothing in it was
    /// written for [`STALL_MS`] before `now`.
    pub(super) fn stalled(&self, now: std::time::SystemTime) -> bool {
        let limit = if self.open_call { STALL_OPEN_MS } else { STALL_MS };
        self.last_write.is_some_and(|at| now.duration_since(at).is_ok_and(|quiet| quiet.as_millis() >= limit))
    }

    /// The run's meta: the call's own, else the script file's, read once.
    pub(super) fn resolve_meta(&mut self) {
        if self.meta.is_none() && !self.script_tried {
            self.script_tried = true;
            self.meta = self.script.as_deref().and_then(read_script).and_then(|text| parse_meta(&text));
        }
    }

    pub(super) fn meta(&self) -> Option<&WorkflowMeta> {
        self.meta.as_ref()
    }

    /// Read each unfinished agent's own transcript while the run is `watched` and not over, and
    /// each agent's sidecar once; let go of both otherwise. True when something shown changed.
    pub(super) fn follow_agents(&mut self, watched: bool, over: bool) -> io::Result<bool> {
        let mut changed = false;
        for rec in &mut self.recs {
            if watched && !rec.sidecar_read && valid_agent(&rec.id) {
                rec.sidecar_read = true;
                let model = read_json(&self.dir.join(format!("agent-{}.meta.json", rec.id)))
                    .and_then(|meta| {
                        ["model", "pickedEffortModel"].iter().find_map(|k| meta[*k].as_str().map(str::to_owned))
                    })
                    .map(|m| m.strip_prefix("claude-").map_or(m.clone(), str::to_owned));
                changed |= model != rec.model;
                rec.model = model;
                let effort = first_effort(&self.dir.join(format!("agent-{}.jsonl", rec.id)));
                changed |= effort.is_some() && effort != rec.effort;
                rec.effort = effort.or(rec.effort.take());
            }
            let live = watched && !over && rec.outcome == Outcome::Open && valid_agent(&rec.id);
            if !live {
                changed |= rec.follow.take().is_some();
                changed |= rec.last_tool.take().is_some();
                changed |= rec.waiting;
                rec.waiting = false;
                continue;
            }
            let path = self.dir.join(format!("agent-{}.jsonl", rec.id));
            if rec.follow.is_none() {
                let tail = match fs::metadata(&path) {
                    Ok(meta) => Tail::from_offset(&path, meta.len().saturating_sub(AGENT_WINDOW)),
                    Err(err) => Err(err),
                };
                match tail {
                    Ok(tail) => rec.follow = Some(AgentFollow::new(tail, &rec.id)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                }
            }
            let follow = rec.follow.as_mut().expect("followed");
            if follow.tail.replaced()? {
                rec.follow = None;
                continue;
            }
            pump(follow)?;
            // Its answer is in, but its own shells, monitors or agents still run: waiting.
            let stopped = follow.transcript_end == Some(super::AgentEnd::Finished) || follow.turn_ended;
            let waiting = stopped && follow.sidechain.open();
            let last = follow.info.last_tool_summary.clone().filter(|_| !stopped);
            changed |= (last != rec.last_tool) || (waiting != rec.waiting);
            rec.last_tool = last;
            if follow.info.effort.is_some() && follow.info.effort != rec.effort {
                rec.effort = follow.info.effort.clone();
                changed = true;
            }
            rec.waiting = waiting;
        }
        Ok(changed)
    }

    /// The rows, with the phases in the order the meta names them and then the order the
    /// journal first shows them.
    pub(super) fn phases(&self, over: bool) -> Vec<WorkflowPhase> {
        let mut phases: Vec<(WorkflowPhase, Option<String>)> = self
            .meta
            .iter()
            .flat_map(|m| m.phases.iter())
            .map(|p| {
                (
                    WorkflowPhase { title: p.title.clone(), detail: p.detail.clone(), agents: Vec::new() },
                    p.model.clone(),
                )
            })
            .collect();
        for rec in &self.recs {
            let title = rec.phase.clone().unwrap_or_default();
            let index = phases.iter().position(|(p, _)| p.title == title).unwrap_or_else(|| {
                phases.push((WorkflowPhase { title, detail: None, agents: Vec::new() }, None));
                phases.len() - 1
            });
            let (phase, model) = &mut phases[index];
            let state = match rec.outcome {
                Outcome::Done => AgentRun::Done,
                Outcome::Failed => AgentRun::Failed,
                Outcome::Open if over => AgentRun::Stopped,
                Outcome::Open if rec.waiting => AgentRun::Waiting,
                Outcome::Open => AgentRun::Running,
            };
            phase.agents.push(WorkflowAgent {
                id: rec.id.clone(),
                label: rec.label.clone(),
                model: rec.model.clone().or_else(|| model.clone()),
                effort: rec.effort.clone(),
                state,
                last_tool: rec.last_tool.clone(),
                has_transcript: self.agent_path(&rec.id).is_some_and(|path| path.is_file()),
            });
        }
        phases.into_iter().map(|(p, _)| p).collect()
    }
}

/// The newest modification time of the journal and the agents' transcripts in a run's folder.
fn newest_write(dir: &Path) -> Option<std::time::SystemTime> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
}

/// The agent transcript in a run's folder written last (the journal aside).
fn newest_agent(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl") && e.file_name() != "journal.jsonl")
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(at, _)| *at)
        .map(|(_, path)| path)
}

/// Whether the last conversation record in the tail of `file` is an assistant's tool call (no
/// result after it yet).
fn ends_in_open_call(file: &Path) -> bool {
    use std::io::{Read as _, Seek as _};
    const TAIL: u64 = 64 * 1024;
    let Ok(mut handle) = fs::File::open(file) else { return false };
    let size = handle.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::new();
    if handle.seek(std::io::SeekFrom::Start(size.saturating_sub(TAIL))).is_err()
        || handle.read_to_end(&mut bytes).is_err()
    {
        return false;
    }
    let last = bytes.split(|&b| b == b'\n').rev().find_map(|line| {
        let record = serde_json::from_slice::<serde_json::Value>(line).ok()?;
        matches!(record["type"].as_str(), Some("user" | "assistant")).then_some(record)
    });
    last.is_some_and(|record| {
        record["type"] == "assistant"
            && record["message"]["content"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["type"] == "tool_use"))
    })
}

/// One journal line. True when it changed a row.
fn apply(recs: &mut Vec<Rec>, by_key: &mut BTreeMap<String, usize>, bytes: &[u8]) -> bool {
    let Ok(line) = serde_json::from_slice::<Line>(bytes) else { return false };
    if line.key.is_empty() {
        return false;
    }
    match line.kind.as_str() {
        "started" => {
            let rec = Rec {
                id: line.agent,
                label: line.label.unwrap_or_default().chars().take(200).collect(),
                phase: line.phase.filter(|p| !p.is_empty()),
                outcome: Outcome::Open,
                model: None,
                effort: None,
                sidecar_read: false,
                follow: None,
                last_tool: None,
                waiting: false,
            };
            match by_key.get(&line.key) {
                // A resume starts the key again with a new agent: that one counts.
                Some(&at) => recs[at] = rec,
                None => {
                    by_key.insert(line.key, recs.len());
                    recs.push(rec);
                }
            }
            true
        }
        kind @ ("result" | "failed") => {
            let outcome = if kind == "result" { Outcome::Done } else { Outcome::Failed };
            match by_key.get(&line.key) {
                Some(&at) => recs[at].outcome = outcome,
                // Seen on this machine: an agent that failed before it started.
                None if kind == "failed" => {
                    by_key.insert(line.key.clone(), recs.len());
                    recs.push(Rec {
                        id: line.agent,
                        label: "Agent that did not start".into(),
                        phase: None,
                        outcome,
                        model: None,
                        effort: None,
                        sidecar_read: false,
                        follow: None,
                        last_tool: None,
                        waiting: false,
                    });
                }
                None => return false,
            }
            true
        }
        _ => false,
    }
}

/// Feed an agent's new records to its follow, as the session's own agents are read.
fn pump(agent: &mut AgentFollow) -> io::Result<()> {
    let (info, end, turn_ended): (&mut Subagent, _, _) =
        (&mut agent.info, &mut agent.transcript_end, &mut agent.turn_ended);
    let floor = agent.read_floor_ms;
    agent.tail.append_until(
        || false,
        |_, line| {
            if let Some(line) = line {
                super::decode::agent_line(info, end, turn_ended, &mut agent.calls, floor, line);
                agent.sidechain.line(line);
            }
        },
    )?;
    agent.info.tool_pending = agent.calls.pending();
    Ok(())
}

fn read_script(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(SCRIPT_HEAD as u64).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_json(path: &Path) -> Option<Value> {
    if fs::metadata(path).ok()?.len() > super::MAX_SIDECAR {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The runs' folders a reader follows, by run id.
#[derive(Default)]
pub(super) struct Runs {
    pub(super) follows: BTreeMap<String, Follow>,
    /// The run ids whose agents are read: those expanded in the panel.
    pub(super) watched: BTreeSet<String>,
}

/// Where a transcript is a subagent's: in a session's `subagents` folder, or in a workflow run's
/// folder below it (`subagents/workflows/wf_<id>/`).
pub(super) fn is_agent_path(path: &Path) -> bool {
    fn name(p: Option<&Path>) -> Option<&str> {
        p.and_then(Path::file_name).and_then(|n| n.to_str())
    }
    fn up(p: Option<&Path>) -> Option<&Path> {
        p.and_then(Path::parent)
    }
    let parent = path.parent();
    name(parent) == Some("subagents")
        || (name(parent).is_some_and(valid_run)
            && name(up(parent)) == Some("workflows")
            && name(up(up(parent))) == Some("subagents"))
}

/// The effort of an agent's first reply: only the head of its transcript is read (once per agent,
/// for an expanded run), never the whole file.
fn first_effort(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    fs::File::open(path).ok()?.take(256 * 1024).read_to_end(&mut head).ok()?;
    head.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice::<Value>(line).ok()).find_map(|line| {
        if line["type"] != "assistant" {
            return None;
        }
        line["effort"].as_str().filter(|e| !e.is_empty()).map(|e| e.chars().take(20).collect())
    })
}
