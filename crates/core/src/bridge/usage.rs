//! What a job used, counted from its event stream (`<id>.jsonl`).
//!
//! The number a worker ends its reply with is its session's: a session used by many jobs shows
//! many times what the last one did. So the stream is read from its first byte, on its own (the
//! output's [`super::log::Tail`] starts near the end), and only requests of the turns this job
//! started count, each once:
//!
//! - **Codex** (app-server frames) reports `thread/tokenUsage/updated` with the session's running
//!   `total` and the `last` request. A resumed session first repeats the balance it left with,
//!   under the turn it left with: that is where this job starts, not its use. What the total grew
//!   by afterwards is the job's. A report that repeats the total adds nothing. A sub-agent the
//!   job starts is a thread of its own in the same stream, with its own counter: each is counted
//!   the same way and added to the job. The request Codex makes to compact a conversation is in
//!   neither number (checked on 2026-12-22 against the response records of 283 jobs: equal in all
//!   230 without a compaction, low in all 53 with one).
//! - **Antigravity** reports each step's usage once; its closing `result` is the conversation's.
//! - **OpenCode** reports each step's tokens when it ends.
//!
//! Other streams (Claude Code, `codex exec --json`) are not counted: nothing is guessed for them.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::log::MAX_LINE;
use crate::util::str_field;

/// The most stream data read in one piece.
pub const STEP: usize = 1024 * 1024;

/// Tokens as the providers bill them apart: no token is in two of `fresh`, `cached` and `output`.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    /// Input read for the first time, cache writes included.
    pub fresh: u64,
    /// Input read again from the provider's cache.
    pub cached: u64,
    /// Everything written, reasoning included.
    pub output: u64,
    /// The part of `output` that was reasoning.
    pub reasoning: u64,
}

impl Tokens {
    pub fn input(&self) -> u64 {
        self.fresh.saturating_add(self.cached)
    }

    pub fn total(&self) -> u64 {
        self.input().saturating_add(self.output)
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    pub fn add(&mut self, other: &Self) {
        self.fresh = self.fresh.saturating_add(other.fresh);
        self.cached = self.cached.saturating_add(other.cached);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }

    /// What grew since `before`; `None` when anything fell.
    pub(super) fn since(&self, before: &Self) -> Option<Self> {
        Some(Self {
            fresh: self.fresh.checked_sub(before.fresh)?,
            cached: self.cached.checked_sub(before.cached)?,
            output: self.output.checked_sub(before.output)?,
            reasoning: self.reasoning.checked_sub(before.reasoning)?,
        })
    }

    /// Codex's: cached input and reasoning are inside input and output.
    fn codex(v: &Value) -> Option<Self> {
        let n = |key: &str| v.get(key).and_then(Value::as_u64);
        let (input, cached) = (n("inputTokens")?, n("cachedInputTokens").unwrap_or(0));
        let output = n("outputTokens")?;
        let reasoning = n("reasoningOutputTokens").unwrap_or(0);
        if reasoning > output || n("totalTokens").is_some_and(|n| Some(n) != input.checked_add(output)) {
            return None;
        }
        Some(Self { fresh: input.checked_sub(cached)?, cached, output, reasoning })
    }

    /// Antigravity's: cached input beside input, thinking inside output.
    fn agy(v: &Value) -> Option<Self> {
        let n = |key: &str| v.get(key).and_then(Value::as_u64);
        Some(Self {
            fresh: n("input_tokens")?,
            cached: n("cache_read_tokens").unwrap_or(0),
            output: n("output_tokens")?,
            reasoning: n("thinking_tokens").unwrap_or(0),
        })
    }

    /// OpenCode's: cached input beside input, reasoning beside output.
    fn opencode(v: &Value) -> Option<Self> {
        let n = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64);
        let cache = &v["cache"];
        let reasoning = n(v, "reasoning").unwrap_or(0);
        Some(Self {
            fresh: n(v, "input")?.saturating_add(n(cache, "write").unwrap_or(0)),
            cached: n(cache, "read").unwrap_or(0),
            output: n(v, "output")?.saturating_add(reasoning),
            reasoning,
        })
    }
}

/// What a job's stream says it used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// This job's own requests.
    pub own: Tokens,
    /// A resumed stream may replay whole turns, including their starts. Keep their
    /// contributions by opaque thread and turn identity, never their contents.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(super) turns: HashMap<String, (Tokens, u64)>,
    /// The same for the turns of the job's sub-agents. `own` holds them too, `session` does not.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(super) agent_turns: HashMap<String, (Tokens, u64)>,
    pub requests: u64,
    /// The worker's own counter of the whole session, at the job's last report.
    pub session: Option<Tokens>,
    /// The job's latest request: how large the conversation it continues is.
    pub last: Option<Tokens>,
    /// The conversation was compacted after `last`, so the next request is smaller.
    pub compacted: bool,
    /// Requests to compact the conversation, which Codex leaves out of its counter.
    pub compactions: u64,
    /// The counter fell, or started without the balance it goes on from: `own` may be off.
    pub unsure: bool,
}

impl Usage {
    /// Nothing in the stream was a count this module reads.
    pub fn is_empty(&self) -> bool {
        self.requests == 0
    }

    /// The part of `own` that the job's sub-agents used.
    pub(super) fn agents(&self) -> Tokens {
        let mut sum = Tokens::default();
        self.agent_turns.values().for_each(|(tokens, _)| sum.add(tokens));
        sum
    }

    fn count(&mut self, tokens: Tokens) {
        self.own.add(&tokens);
        self.requests += 1;
    }
}

/// One Codex thread's part of a stream: the job's own, or that of a sub-agent it started. Each
/// has a counter and turns of its own.
#[derive(Default)]
struct Thread {
    /// Turns this job started, by id.
    turns: HashSet<String>,
    /// The running total at the last report.
    total: Option<Tokens>,
    /// A replay may repeat an entire earlier turn, even after a newer balance.
    reports: HashSet<(String, Tokens)>,
    /// With no running total there is no reliable identity, so a repeat is uncertain.
    missing: Option<Tokens>,
    compactions: HashSet<String>,
}

/// A stream can be replaced by another of exactly the same length.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    id: Option<String>,
    modified: Option<std::time::SystemTime>,
}

impl Stamp {
    fn of(file: &std::fs::File, meta: &std::fs::Metadata) -> Self {
        Self { id: crate::util::file_id(file).map(|id| id.key()), modified: meta.modified().ok() }
    }

    pub(super) fn matches(&self, path: &Path, len: u64) -> bool {
        let file = match crate::util::open_regular_file(path) {
            Ok(file) => file,
            Err(e) => return e.kind() == io::ErrorKind::NotFound,
        };
        file.metadata().is_ok_and(|m| m.len() == len && Self::of(&file, &m) == *self)
    }
}

/// Reads one job's stream from its start, then what was appended.
pub struct Meter {
    path: PathBuf,
    offset: u64,
    carry: Vec<u8>,
    skipping: bool,
    stamp: Option<Stamp>,
    /// Codex: the job's own thread, the first one named, and its sub-agents' by id.
    main: Option<String>,
    thread: Thread,
    agents: HashMap<String, Thread>,
    /// Antigravity: what each step was counted as, so that a step reported again replaces it.
    steps: HashMap<(String, u64), Tokens>,
    /// OpenCode: the steps counted.
    parts: HashSet<String>,
    usage: Usage,
}

impl Meter {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            offset: 0,
            carry: Vec::new(),
            skipping: false,
            stamp: None,
            main: None,
            thread: Thread::default(),
            agents: HashMap::new(),
            steps: HashMap::new(),
            parts: HashSet::new(),
            usage: Usage::default(),
        }
    }

    pub fn usage(&self) -> &Usage {
        &self.usage
    }

    pub(super) fn stamp(&self) -> Option<Stamp> {
        self.stamp.clone()
    }

    /// How far the stream was read.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Reads at most [`STEP`] more bytes. True while more is waiting. `finished`: the job ended, so
    /// a last line without its newline is whole. A stream that shrank or was replaced is counted
    /// again from its start.
    pub fn read(&mut self, finished: bool) -> io::Result<bool> {
        let mut file = crate::util::open_regular_file(&self.path)?;
        let meta = file.metadata()?;
        let (len, stamp) = (meta.len(), Stamp::of(&file, &meta));
        let replaced = self
            .stamp
            .as_ref()
            .is_some_and(|old| old.id != stamp.id || (len == self.offset && old.modified != stamp.modified));
        if len < self.offset || replaced {
            *self = Self::new(&self.path);
        }
        self.stamp = Some(stamp);
        if len > self.offset {
            file.seek(SeekFrom::Start(self.offset))?;
            let want = (len - self.offset).min(STEP as u64);
            let mut bytes = Vec::with_capacity(want as usize);
            file.take(want).read_to_end(&mut bytes)?;
            self.offset += bytes.len() as u64;
            self.feed(&bytes);
            if bytes.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        if self.offset < len {
            return Ok(true);
        }
        // A line being skipped was judged by its start.
        if finished && !self.carry.iter().all(u8::is_ascii_whitespace) {
            if serde_json::from_slice::<serde::de::IgnoredAny>(&self.carry).is_ok() {
                let line = std::mem::take(&mut self.carry);
                self.line(&line);
            } else {
                self.usage.unsure = true;
            }
        }
        Ok(false)
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let newline = bytes.iter().position(|&b| b == b'\n');
            if !self.skipping {
                self.carry.extend_from_slice(&bytes[..newline.unwrap_or(bytes.len())]);
                // No report is near this long: it is a tool's output, or the history a resumed
                // session begins with.
                if self.carry.len() > MAX_LINE {
                    self.usage.unsure |= may_count(&self.carry);
                    self.carry = Vec::new();
                    self.skipping = true;
                }
            }
            let Some(end) = newline else { break };
            if !std::mem::take(&mut self.skipping) {
                let line = std::mem::take(&mut self.carry);
                self.line(&line);
                self.carry = line;
                self.carry.clear();
            }
            bytes = &bytes[end + 1..];
        }
    }

    fn line(&mut self, line: &[u8]) {
        // Most lines are the worker's text and its tools' output: they are not parsed.
        const MARKS: [&[u8]; 5] =
            [b"tokenUsage/updated", b"turn/started", b"contextCompaction", b"step_finish", b"\"usage\""];
        if !MARKS.iter().any(|mark| line.windows(mark.len()).any(|w| w == *mark)) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            self.usage.unsure = true;
            return;
        };
        if let Some(method) = str_field(&v, "method") {
            self.codex(method, &v["params"]);
        } else if let Some(event) = str_field(&v, "event") {
            self.agy(event, &v);
        } else if str_field(&v, "type") == Some("step_finish") {
            self.opencode(&v["part"]);
        }
    }

    fn codex(&mut self, method: &str, params: &Value) {
        let named = str_field(params, "threadId");
        if self.main.is_none() {
            self.main = named.map(str::to_owned);
        }
        let agent = named.filter(|id| self.main.as_deref() != Some(id));
        let thread = match agent {
            Some(id) => self.agents.entry(id.to_owned()).or_default(),
            None => &mut self.thread,
        };
        let main = agent.is_none();
        match method {
            "turn/started" => {
                if let Some(id) = str_field(&params["turn"], "id") {
                    thread.turns.insert(id.to_owned());
                }
            }
            "item/completed" if str_field(&params["item"], "type") == Some("contextCompaction") => {
                if str_field(params, "turnId").is_some_and(|id| !thread.turns.contains(id))
                    || str_field(&params["item"], "id").is_some_and(|id| !thread.compactions.insert(id.to_owned()))
                {
                    return;
                }
                self.usage.compactions += 1;
                self.usage.compacted |= main;
            }
            "thread/tokenUsage/updated" => {
                let usage = &params["tokenUsage"];
                let Some(id) = str_field(params, "turnId").filter(|s| !s.is_empty()) else {
                    self.usage.unsure = true;
                    return;
                };
                let ours = thread.turns.contains(id);
                let last = Tokens::codex(&usage["last"]);
                let grew = if let Some(total) = Tokens::codex(&usage["total"]) {
                    if !thread.reports.insert((id.to_owned(), total)) {
                        return;
                    }
                    thread.missing = None;
                    let before = thread.total.replace(total);
                    if main {
                        self.usage.session = Some(total);
                    }
                    if !ours {
                        return;
                    }
                    match before {
                        Some(before) => total.since(&before).filter(|t| t.reasoning <= t.output),
                        None if last == Some(total) => last,
                        None => None,
                    }
                } else {
                    // Do not later charge this request again as part of a larger delta.
                    thread.total = None;
                    if main {
                        self.usage.session = None;
                    }
                    self.usage.unsure = true;
                    if !ours || thread.missing == last {
                        return;
                    }
                    thread.missing = last;
                    None
                };
                let grew = match grew {
                    Some(grew) => grew,
                    None => {
                        self.usage.unsure = true;
                        let Some(last) = last else { return };
                        last
                    }
                };
                // The total said again (a limit's update, a compaction): no request.
                if grew.is_zero() {
                    return;
                }
                if last.is_none() {
                    self.usage.unsure = true;
                }
                if let Some(thread) = agent.or(self.main.as_deref()) {
                    let key = crate::handed_over::prompt_digest(&format!("{thread}\0{id}"));
                    let turns = if main { &mut self.usage.turns } else { &mut self.usage.agent_turns };
                    let (tokens, requests) = turns.entry(key).or_default();
                    tokens.add(&grew);
                    *requests += 1;
                }
                self.usage.count(grew);
                // How large the job's own conversation is: a sub-agent's says nothing of that.
                if main {
                    self.usage.last = last.filter(|l| l.input() > 0);
                    self.usage.compacted = false;
                }
            }
            _ => {}
        }
    }

    fn agy(&mut self, event: &str, v: &Value) {
        let data = &v[event];
        let Some(tokens) = Tokens::agy(&data["usage"]).filter(|t| t.reasoning <= t.output) else {
            self.usage.unsure |= !data["usage"].is_null();
            return;
        };
        match event {
            "step_update" => {
                let (Some(conversation), Some(step)) =
                    (str_field(data, "conversation_id"), data["step_index"].as_u64())
                else {
                    return;
                };
                match self.steps.insert((conversation.to_owned(), step), tokens) {
                    None => self.usage.count(tokens),
                    Some(old) => {
                        // Reported again: the newer count stands for the older one.
                        self.usage.own = self.usage.own.since(&old).unwrap_or_default();
                        self.usage.own.add(&tokens);
                    }
                }
                if str_field(data, "step_type") == Some("agent_response") {
                    self.usage.last = Some(tokens);
                }
            }
            "result" => self.usage.session = Some(tokens),
            _ => {}
        }
    }

    fn opencode(&mut self, part: &Value) {
        let Some(tokens) = Tokens::opencode(&part["tokens"]) else {
            self.usage.unsure = true;
            return;
        };
        let Some(id) = str_field(part, "id").filter(|id| !id.is_empty()) else {
            self.usage.unsure = true;
            return;
        };
        if !self.parts.insert(id.to_owned()) {
            return;
        }
        self.usage.count(tokens);
        self.usage.last = Some(tokens);
    }
}

/// Whether a line too long to be read may be one that is counted, by the fields it starts with.
/// True when they do not tell.
fn may_count(line: &[u8]) -> bool {
    fn value(rest: &mut &[u8]) -> Option<Value> {
        let mut values = serde_json::Deserializer::from_slice(rest).into_iter();
        let value = values.next()?.ok()?;
        *rest = &rest[values.byte_offset()..];
        Some(value)
    }
    fn mark(rest: &mut &[u8], mark: u8) -> Option<()> {
        *rest = rest.trim_ascii_start().strip_prefix(&[mark])?;
        Some(())
    }
    fn says(mut rest: &[u8]) -> Option<bool> {
        mark(&mut rest, b'{')?;
        loop {
            let Value::String(name) = value(&mut rest)? else { return None };
            mark(&mut rest, b':')?;
            // An answer to the bridge's own request, such as a resumed session's history.
            if matches!(name.as_str(), "result" | "error") {
                return Some(false);
            }
            if rest.trim_ascii_start().starts_with(b"{") {
                return None;
            }
            let value = value(&mut rest)?;
            match (name.as_str(), value.as_str()) {
                ("method", Some(method)) => {
                    return Some(matches!(method, "thread/tokenUsage/updated" | "turn/started"));
                }
                ("event", Some(event)) => return Some(matches!(event, "step_update" | "result")),
                ("type", Some(kind)) => return Some(kind == "step_finish"),
                _ => mark(&mut rest, b',')?,
            }
        }
    }
    says(&line[..line.len().min(4096)]).unwrap_or(true)
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
