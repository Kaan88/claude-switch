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
//!   by afterwards is the job's. A report that repeats the total adds nothing. The request Codex
//!   makes to compact a conversation is in neither number (checked on 2026-12-22 against the
//!   response records of 283 jobs: equal in all 230 without a compaction, low in all 53 with one).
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    fn since(&self, before: &Self) -> Option<Self> {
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
        Some(Self {
            fresh: input.checked_sub(cached)?,
            cached,
            output: n("outputTokens")?,
            reasoning: n("reasoningOutputTokens").unwrap_or(0),
        })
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
}

/// Reads one job's stream from its start, then what was appended.
pub struct Meter {
    path: PathBuf,
    offset: u64,
    carry: Vec<u8>,
    skipping: bool,
    created: Option<std::time::SystemTime>,
    /// Turns this job started, by id.
    turns: HashSet<String>,
    /// Codex's running total at the last report.
    total: Option<Tokens>,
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
            created: None,
            turns: HashSet::new(),
            total: None,
            steps: HashMap::new(),
            parts: HashSet::new(),
            usage: Usage::default(),
        }
    }

    pub fn usage(&self) -> &Usage {
        &self.usage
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
        let (len, created) = (meta.len(), meta.created().ok());
        if len < self.offset || (self.created.is_some() && created != self.created) {
            *self = Self::new(&self.path);
        }
        self.created = created;
        if len > self.offset {
            file.seek(SeekFrom::Start(self.offset))?;
            let want = (len - self.offset).min(STEP as u64);
            let mut bytes = Vec::with_capacity(want as usize);
            file.take(want).read_to_end(&mut bytes)?;
            self.offset += bytes.len() as u64;
            self.feed(&bytes);
            if bytes.is_empty() {
                return Ok(false);
            }
        }
        if self.offset < len {
            return Ok(true);
        }
        if finished && !self.skipping && serde_json::from_slice::<serde::de::IgnoredAny>(&self.carry).is_ok() {
            let line = std::mem::take(&mut self.carry);
            self.line(&line);
        }
        Ok(false)
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let newline = bytes.iter().position(|&b| b == b'\n');
            if !self.skipping {
                self.carry.extend_from_slice(&bytes[..newline.unwrap_or(bytes.len())]);
                // No report is near this long: it is a tool's output.
                if self.carry.len() > MAX_LINE {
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
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        if let Some(method) = str_field(&v, "method") {
            self.codex(method, &v["params"]);
        } else if let Some(event) = str_field(&v, "event") {
            self.agy(event, &v);
        } else if str_field(&v, "type") == Some("step_finish") {
            self.opencode(&v["part"]);
        }
    }

    fn count(&mut self, tokens: Tokens) {
        self.usage.own.add(&tokens);
        self.usage.requests += 1;
    }

    fn codex(&mut self, method: &str, params: &Value) {
        match method {
            "turn/started" => {
                if let Some(id) = str_field(&params["turn"], "id") {
                    self.turns.insert(id.to_owned());
                }
            }
            "item/completed" if str_field(&params["item"], "type") == Some("contextCompaction") => {
                self.usage.compactions += 1;
                self.usage.compacted = true;
            }
            "thread/tokenUsage/updated" => {
                let usage = &params["tokenUsage"];
                let Some(total) = Tokens::codex(&usage["total"]) else { return };
                let before = self.total.replace(total);
                self.usage.session = Some(total);
                if !str_field(params, "turnId").is_some_and(|id| self.turns.contains(id)) {
                    return;
                }
                let last = Tokens::codex(&usage["last"]);
                let grew = match before {
                    Some(before) => total.since(&before),
                    None if last == Some(total) => last,
                    None => None,
                };
                let grew = match (grew, last) {
                    (Some(grew), _) => grew,
                    (None, Some(last)) => {
                        self.usage.unsure = true;
                        last
                    }
                    (None, None) => {
                        self.usage.unsure = true;
                        return;
                    }
                };
                // The total said again (a limit's update, a compaction): no request.
                if grew.is_zero() {
                    return;
                }
                self.count(grew);
                self.usage.last = last.filter(|l| l.input() > 0);
                self.usage.compacted = false;
            }
            _ => {}
        }
    }

    fn agy(&mut self, event: &str, v: &Value) {
        let data = &v[event];
        let Some(tokens) = Tokens::agy(&data["usage"]) else { return };
        match event {
            "step_update" => {
                let (Some(conversation), Some(step)) =
                    (str_field(data, "conversation_id"), data["step_index"].as_u64())
                else {
                    return;
                };
                match self.steps.insert((conversation.to_owned(), step), tokens) {
                    None => self.count(tokens),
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
        let Some(tokens) = Tokens::opencode(&part["tokens"]) else { return };
        if str_field(part, "id").is_some_and(|id| !self.parts.insert(id.to_owned())) {
            return;
        }
        self.count(tokens);
        self.usage.last = Some(tokens);
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
