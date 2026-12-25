//! The workers bridge's jobs (`claude-workers`, installed at
//! `~/.claude/mcp-servers/workers`), read from the state folder its server instances share:
//! `%TEMP%\claude-workers`. Each job has `<id>.json`, its state, which the bridge replaces whole
//! (a temporary file renamed over it), and `<id>.jsonl`, the worker's raw event stream, which only
//! grows. Switch only reads them: it never writes, renames or deletes a file of the bridge's. The
//! one file it adds is a user's message to a running job ([`message`]), which it takes away again.
//!
//! The state's fields, as the bridge writes them: `id`, `owner` (the pid of the server instance
//! that runs it), `status` (`queued`, `running`, `done`, `failed`, `cancelled`, `timeout`),
//! `started`, `running` and `finished` (ms since 1970), `directory`, `label`, `worker`, `model`,
//! `session` (the worker's own, empty until known), `effort` (optional, from bridge 4.5.1 when
//! the run passed one or the worker defines one;
//! bridge 0.6.0 also writes it for a runner default alongside `effortDefault: true`),
//! `lastTool`, `inFlight` (`{label, since}` or null), `waiting` (why it is queued), `childPid` (the
//! worker process it started), `lastEvent`, `reply` (the final text). A job whose owner has exited stays `running` or
//! `queued` in its file; the bridge then calls it lost, and so does Switch ("owner gone").
//!
//! A bridge started with `WORKERS_STATE_DIR` writes to that folder instead (OpenCode's
//! `cliworkers` server does): [`folders`] finds every folder the configs set, and the jobs of all
//! of them are read together, each known by its folder and id ([`scan_all`], [`Watch`]).

pub mod branch;
pub mod calls;
pub mod folders;
pub mod ledger;
pub mod log;
pub mod message;
pub mod process;
pub mod reviews;
pub mod usage;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::util::str_field;

/// The largest job file read: the bridge caps a job's reply at 20 000 characters.
pub const MAX_JOB_FILE: usize = 1 << 20;

/// Recognized MCP server names for the workers bridge (`workers` and `cliworkers`), used as the
/// single shared rule across transcript parsing, handover carry, and bridge detection (B5).
pub fn is_bridge_server_name(name: &str) -> bool {
    matches!(name, "workers" | "cliworkers")
}

/// Splits an MCP tool name `mcp__<server>__<tool>` when `<server>` is a recognized workers bridge
/// (`workers` or `cliworkers`), returning `Some((server, tool))`.
pub fn worker_mcp_tool(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    is_bridge_server_name(server).then_some((server, tool))
}

/// True when `name` is the workers bridge's job-launch tool (`mcp__workers__run` or `mcp__cliworkers__run`).
pub fn is_worker_run_tool(name: &str) -> bool {
    matches!(worker_mcp_tool(name), Some((_, "run")))
}

/// True when `name` is the workers bridge's job-result lookup tool (`mcp__workers__result` or `mcp__cliworkers__result`).
pub fn is_worker_result_tool(name: &str) -> bool {
    matches!(worker_mcp_tool(name), Some((_, "result")))
}

/// True when `name` is the workers bridge's job-cancel tool (`mcp__workers__cancel` or `mcp__cliworkers__cancel`).
pub fn is_worker_cancel_tool(name: &str) -> bool {
    matches!(worker_mcp_tool(name), Some((_, "cancel")))
}

/// The bridge's state folder: `claude-workers` in Node's temporary folder (`TEMP`, then `TMP`).
pub fn folder() -> PathBuf {
    let temp = ["TEMP", "TMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    temp.join("claude-workers")
}

/// Valid job ids written anywhere in `text`, each once, at most `max`.
pub fn bare_jobs(text: &str, max: usize) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (at, _) in text.match_indices("job_") {
        if text[..at].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let rest = &text[at..];
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'));
        let id = rest[..end.unwrap_or(rest.len())].trim_end_matches('-');
        if job_id(&format!("{id}.json")).is_some() && !found.iter().any(|j| j == id) {
            found.push(id.to_owned());
            if found.len() == max {
                break;
            }
        }
    }
    found
}

/// The job id of a state file's name (`job_<base36>_<n>[-label].json`), as the bridge checks it.
pub fn job_id(name: &str) -> Option<&str> {
    let id = name.strip_suffix(".json")?;
    let rest = id.strip_prefix("job_")?;
    let (instance, rest) = rest.split_once('_')?;
    let (number, label) = rest.split_once('-').map_or((rest, None), |(n, l)| (n, Some(l)));
    let lower = |s: &str, extra: &[u8]| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
    };
    let ok = lower(instance, b"")
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && label.is_none_or(|l| lower(l, b"-"));
    ok.then_some(id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
    TimedOut,
    /// A status this version does not know.
    Other(String),
}

impl State {
    fn parse(status: &str) -> Self {
        match status {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "timeout" => Self::TimedOut,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn word(&self) -> &str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "Timed out",
            Self::Other(s) => s,
        }
    }
}

/// Display fields from a workers tool call in a transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerCall {
    pub label: Option<String>,
    pub worker: Option<String>,
    pub effort: Option<String>,
    pub directory: Option<String>,
}

impl WorkerCall {
    /// The fields of a `run` call's input (`label`, `worker`, `effort`, `directory`).
    pub fn from_input(input: &Value) -> Self {
        let field = |key, max| str_field(input, key).map(|s| plain(s, max)).filter(|s| !s.is_empty());
        Self {
            label: field("label", 200),
            worker: field("worker", 200),
            effort: field("effort", 200),
            directory: field("directory", MAX_PATH),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub label: Option<String>,
    pub worker: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// True when `effort` was resolved from the runner's default (`effortDefault: true`) rather
    /// than set on the call or worker.
    pub effort_default: bool,
    pub directory: PathBuf,
    /// The worker's own session, which later jobs may go on with. Empty in the file until known.
    pub session: Option<String>,
    /// The state folder the file was read from: with the id, what tells one job from another.
    pub dir: PathBuf,
    pub state: State,
    /// Its server instance has exited while the file still says queued or running: the job can
    /// no longer finish (the bridge calls it lost).
    pub owner_gone: bool,
    pub started_ms: u64,
    pub running_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub last_event_ms: Option<u64>,
    pub last_tool: Option<String>,
    /// The tool call under way, as the bridge labels it.
    pub in_flight: Option<String>,
    /// Why a queued job waits.
    pub waiting: Option<String>,
    pub owner: Option<u32>,
    pub child_pid: Option<u32>,
    /// Its bridge takes a message for it from outside ([`message::send`]) while it runs.
    pub takes_messages: bool,
    /// When the bridge last saved the state (the file's modification time, ms since 1970).
    pub saved_ms: u64,
    /// The job's event stream: `<id>.jsonl` beside the state, never a path the file names.
    pub log: PathBuf,
    /// A finished job's bounded plain-text reply. Mask known keys before displaying it.
    pub reply: Option<String>,
    /// The list of findings its reply ends with, when it reviewed a change.
    pub review: Option<std::sync::Arc<reviews::Review>>,
}

// Jobs are also nested in debug-printable snapshots. Never print a reply or its findings.
impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").field("id", &self.id).field("state", &self.state).finish_non_exhaustive()
    }
}

impl Job {
    /// Queued or running by its file, whether or not its owner is still there.
    pub fn pending(&self) -> bool {
        matches!(self.state, State::Queued | State::Running)
    }

    /// Queued or running, with its owner there.
    pub fn live(&self) -> bool {
        self.pending() && !self.owner_gone
    }

    /// What the list says it is.
    pub fn state_word(&self) -> &str {
        if self.pending() && self.owner_gone { "Owner gone" } else { self.state.word() }
    }

    /// Its name: the label it was given, else its id.
    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.id)
    }

    /// How long it has run (or waited, while queued), at `now_ms`: up to its end once ended,
    /// and up to its last saved state once its owner is gone.
    pub fn elapsed_ms(&self, now_ms: u64) -> u64 {
        let from = self.running_ms.unwrap_or(self.started_ms);
        let to = match (self.finished_ms, self.owner_gone) {
            (Some(end), _) => end,
            (None, true) => self.last_event_ms.unwrap_or(self.saved_ms).max(self.saved_ms),
            (None, false) => now_ms,
        };
        to.saturating_sub(from)
    }

    /// Reads a state file's JSON. `None` when it is not a job's state.
    pub fn parse(id: &str, bytes: &[u8], dir: &Path, saved_ms: u64) -> Option<Self> {
        if bytes.len() > MAX_JOB_FILE {
            return None;
        }
        let v: Value = serde_json::from_slice(bytes).ok()?;
        if str_field(&v, "id") != Some(id) {
            return None;
        }
        let ms = |key: &str| v.get(key).and_then(Value::as_u64).filter(|&t| t > 0);
        let pid = |key: &str| v.get(key).and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()).filter(|&p| p > 0);
        let text = |key: &str| str_field(&v, key).map(|s| protected(s, 200)).filter(|s| !s.is_empty());
        // Display names can be clipped. A changed session id could join unrelated jobs.
        let session = text("session").filter(|s| str_field(&v, "session") == Some(s.as_str()));
        let state = State::parse(str_field(&v, "status").unwrap_or(""));
        Some(Self {
            id: id.to_owned(),
            reply: str_field(&v, "reply").and_then(|text| finished_reply(text, &state)),
            review: reviews::in_reply(str_field(&v, "reply"), &state),
            label: text("label"),
            worker: text("worker"),
            model: text("model"),
            effort: text("effort"),
            effort_default: v.get("effortDefault").and_then(Value::as_bool).unwrap_or(false),
            directory: str_field(&v, "directory").map(|s| PathBuf::from(plain(s, MAX_PATH))).unwrap_or_default(),
            session,
            dir: dir.to_path_buf(),
            state,
            owner_gone: false,
            started_ms: ms("started").unwrap_or(saved_ms),
            running_ms: ms("running"),
            finished_ms: ms("finished"),
            last_event_ms: ms("lastEvent"),
            last_tool: text("lastTool"),
            in_flight: v.get("inFlight").and_then(|f| str_field(f, "label")).map(|s| plain(s, 200)),
            waiting: text("waiting"),
            owner: pid("owner"),
            child_pid: pid("childPid"),
            takes_messages: message::relayed(&v),
            saved_ms,
            log: dir.join(format!("{id}.jsonl")),
        })
    }

    /// Reads a job's state file now (bounded, regular non-link file, single handle).
    pub fn read(dir: &Path, id: &str) -> io::Result<Self> {
        let path = dir.join(format!("{id}.json"));
        let (bytes, meta) = crate::util::read_regular_bounded(&path, MAX_JOB_FILE)?;
        let saved = meta.modified().map(unix_ms).unwrap_or(0);
        Self::parse(id, &bytes, dir, saved)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a job's state"))
    }
}

/// The longest folder shown: Windows' long-path limit.
const MAX_PATH: usize = 1024;

/// What stands where a key was, here and where the agent's `Redactor` took one out.
const GONE: &str = "[key removed]";

/// Whether `text`, which names a key from `start` to `end`, goes on with that key's value. In doubt
/// it does: with anything after a `=`, `:` or `>` or a command's option, and with a word that looks
/// random.
fn value_follows(text: &str, start: usize, end: usize) -> bool {
    let rest = &text[end..];
    let is_word = |c: char| c.is_ascii_alphanumeric() || "_-+/=.~".contains(c);
    // The name's own end (`api_key_2`), and what closes it.
    let after = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    let after = after.trim_start_matches(|c: char| c.is_whitespace() || "\"'`\\])*".contains(c));
    let option = text[..start].rsplit(|c: char| !is_word(c)).next().is_some_and(|word| word.starts_with("--"));
    if (option || after.starts_with(['=', ':', '>'])) && after.contains(char::is_alphanumeric) {
        return true;
    }
    rest.split(|c: char| !is_word(c)).filter(|word| !word.is_empty()).enumerate().any(|(i, word)| {
        let mixed = word.contains(|c: char| c.is_ascii_digit()) && word.contains(|c: char| c.is_ascii_alphabetic());
        let one_run = word.bytes().all(|b| b.is_ascii_alphanumeric());
        (mixed && (word.len() >= 16 || (i < 4 && word.len() >= 8))) || (one_run && word.len() >= 20)
    })
}

/// Check a worker's finding or evidence before clipping or storing any part of it.
fn protected(text: &str, max: usize) -> String {
    plain(&redact_worker_text(text), max)
}

/// Only the bridge's final reply is a result. Ignore malformed overlong values instead
/// of retaining a fragment that could cut a key in half. Keep indentation and newlines.
fn finished_reply(text: &str, state: &State) -> Option<String> {
    if !matches!(state, State::Done | State::Failed | State::Cancelled | State::TimedOut)
        || text.chars().nth(20_000).is_some()
    {
        return None;
    }
    let clean: String = text
        .replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if c.is_control() => ' ',
            _ => c,
        })
        .collect();
    if clean.trim().is_empty() {
        return None;
    }
    Some(redact_worker_text(&clean).into_owned())
}

/// A URL can carry a password or access token before its host. An @ in a package
/// path, query or fragment is ordinary content.
fn url_credentials(text: &str) -> bool {
    text.match_indices("://").any(|(at, separator)| {
        let rest = &text[at + separator.len()..];
        let word = rest.split(char::is_whitespace).next().unwrap_or("");
        let authority = word.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((user, _)) = authority.rsplit_once('@') {
            let scheme = text[..at].rsplit(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c)).next();
            return !user.is_empty() && (scheme != Some("ssh") || user != "git");
        }
        // An unescaped delimiter can split a password before its @. A real host
        // can only have digits after its port colon. Skip the colons of IPv6.
        let host = authority.strip_prefix('[').and_then(|s| s.split_once(']')).map_or(authority, |(_, suffix)| suffix);
        word.contains('@') && host.split_once(':').is_some_and(|(_, port)| !port.bytes().all(|b| b.is_ascii_digit()))
    })
}

const KEY_NAMES: [&str; 5] = ["api_key", "apikey", "api-key", "access_token", "refresh_token"];

fn credential_line(line: &str) -> bool {
    if url_credentials(line) || ["github_pat_", "ghp_", "gho_"].iter().any(|prefix| line.contains(prefix)) {
        return true;
    }
    let key = line
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| (word.starts_with("sk-") || word.starts_with("aiza")) && word.len() >= 8);
    if key || KEY_NAMES.iter().any(|name| line.match_indices(name).any(|(i, _)| value_follows(line, i, i + name.len())))
    {
        return true;
    }
    for (name, delimiter) in [("authorization", ':'), ("password", '=')] {
        for (i, _) in line.match_indices(name) {
            let rest = &line[i + name.len()..];
            let Some(value) = rest.trim_start().strip_prefix(delimiter) else { continue };
            let value = value.trim_start();
            // A quoted marker such as `password=` is documentation. A quoted
            // value such as password='hunter' is still a credential.
            if let Some(quote @ ('`' | '\'' | '"')) = line[..i].chars().next_back()
                && let Some(after) = value.strip_prefix(quote)
                && (after.is_empty()
                    || after.starts_with(char::is_whitespace)
                    || matches!(after, "." | "," | ";" | ")"))
            {
                continue;
            }
            if value.is_empty() || matches!(value, "," | ";" | ")" | ".") {
                continue;
            }
            if name == "authorization" && (value == "bearer" || value == "header" || value.starts_with("header ")) {
                continue;
            }
            return true;
        }
    }
    line.match_indices("bearer").any(|(i, name)| {
        let rest = &line[i + name.len()..];
        if !rest.starts_with(char::is_whitespace) || line[..i].ends_with(char::is_alphanumeric) {
            return false;
        }
        let Some(value) = rest.split_whitespace().next() else { return false };
        if value == "token" {
            let end = line.len() - rest.trim_start().len() + value.len();
            return value_follows(line, i, end) || line[end..].trim_start().starts_with("eyj");
        }
        !matches!(value.trim_end_matches(['.', ',']), "authentication" | "scheme" | "token" | "tokens" | "header")
    })
}

/// A trailing pipe, angle bracket or backslash is a continuation only when
/// it directly follows a credential assignment or a command-line option.
fn wrapped_key(line: &str) -> bool {
    let Some((marker, prefix)) =
        ["|-", ">-", "|", ">", "\\"].iter().find_map(|m| line.strip_suffix(m).map(|before| (*m, before)))
    else {
        return false;
    };
    let prefix = prefix.trim_end();
    let assignment = prefix.strip_suffix([':', '=']);
    let Some(name) = assignment.unwrap_or(prefix).split_whitespace().next_back() else { return false };
    // Only a shell goes on after a bare option. A table row may end in one too.
    if assignment.is_none() && !(name.starts_with("--") && marker == "\\") {
        return false;
    }
    // PGPASSWORD= and the like.
    if prefix.ends_with('=') && name.ends_with("password") {
        return true;
    }
    // Keep environment prefixes and numbered keys such as OPENAI_API_KEY_2.
    let name = name.trim_matches(['"', '\'']).trim_end_matches(|c: char| c.is_ascii_digit() || c == '_');
    KEY_NAMES
        .iter()
        .chain(&["password", "authorization"])
        .any(|key| name.strip_suffix(key).is_some_and(|before| before.is_empty() || before.ends_with(['_', '-'])))
}

/// Mask a credential-bearing line before clipping it for display. Keep the other
/// lines, including their indentation. PEM blocks and wrapped assignments can span
/// lines, so do not treat their contents as independent log messages.
pub fn redact_worker_text(text: &str) -> Cow<'_, str> {
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut copied = 0;
    let mut block = false;
    let mut continuation = false;
    let mut block_indent = None;
    let mut offset = 0;
    for part in lower.split_inclusive('\n') {
        let line = part.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_end();
        let begin = line.contains("-----begin ");
        let indent = line.len() - line.trim_start().len();
        // Only an actual header opens a folded value. A quoted name in prose
        // must not hide the example below it.
        let header = trimmed.match_indices("authorization").find_map(|(i, name)| {
            let value = trimmed[i + name.len()..].trim_start().strip_prefix(':')?.trim_start();
            if let Some(quote @ ('`' | '\'' | '"')) = trimmed[..i].chars().next_back()
                && value.starts_with(quote)
            {
                return None;
            }
            Some(value)
        });
        let folded_bearer = header == Some("bearer") && offset + part.len() < text.len();
        let wrapped = header.is_none() && wrapped_key(trimmed);
        let next = wrapped
            || trimmed.strip_suffix('=').is_some_and(|name| name.trim_end().ends_with("password"))
            || (trimmed.ends_with(['=', ':']) && KEY_NAMES.iter().any(|name| trimmed.contains(name)));
        // Keep the original indentation through all continuation lines. A
        // sibling header or a return to the surrounding code ends the block.
        let indented = block_indent.is_some_and(|base| indent > base);
        if !indented && !trimmed.is_empty() {
            block_indent = (header.is_some() || wrapped).then_some(indent);
        }
        if block || begin || continuation || indented || folded_bearer || credential_line(line) {
            out.push_str(&text[copied..offset]);
            out.push_str(GONE);
            copied = offset + line.len();
        }
        block = (block || begin) && !line.contains("-----end ");
        continuation = next || (continuation && trimmed.is_empty());
        offset += part.len();
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// A text of the job file as the window may draw it: one line, no control characters, at most
/// `max` characters.
fn plain(text: &str, max: usize) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    crate::util::squeeze(&text, max)
}

pub fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Reads the state folder again and again, parsing only the files that changed since.
#[derive(Default)]
pub struct Scanner {
    files: HashMap<String, (u64, SystemTime, Option<Job>)>,
}

impl Scanner {
    /// Every job in `dir`: the pending ones, then the `ended` most recent others; each group
    /// newest first. `alive(pid, started_ms)` says whether a pending job's owner is still there.
    pub fn scan(&mut self, dir: &Path, ended: usize, alive: impl Fn(u32, u64) -> bool) -> io::Result<Vec<Job>> {
        let mut seen = HashMap::with_capacity(self.files.len());
        for entry in std::fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(job_id) else { continue };
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(file) = crate::util::open_regular_file(&entry.path()) else { continue };
            let Ok(meta) = file.metadata() else { continue };
            let (len, modified) = (meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            let job = match self.files.remove(id) {
                Some((l, m, job)) if l == len && m == modified => job,
                _ => crate::util::read_file_bounded(&file, MAX_JOB_FILE)
                    .ok()
                    .and_then(|(bytes, _)| Job::parse(id, &bytes, dir, unix_ms(modified))),
            };
            seen.insert(id.to_owned(), (len, modified, job));
        }
        self.files = seen;
        Ok(order(self.files.values().filter_map(|(_, _, job)| job.clone()).collect(), ended, alive))
    }
}

/// The pending jobs, then the `ended` most recent others; each group newest first. Sets each
/// pending job's `owner_gone` from `alive`.
fn order(jobs: Vec<Job>, ended: usize, alive: impl Fn(u32, u64) -> bool) -> Vec<Job> {
    let (mut pending, mut done): (Vec<Job>, Vec<Job>) = jobs.into_iter().partition(Job::pending);
    for job in &mut pending {
        job.owner_gone = job.owner.is_none_or(|pid| !alive(pid, job.started_ms));
    }
    let tie = |a: &Job, b: &Job| b.id.cmp(&a.id).then_with(|| b.dir.cmp(&a.dir));
    pending.sort_by(|a, b| b.started_ms.cmp(&a.started_ms).then_with(|| tie(a, b)));
    done.sort_by(|a, b| {
        let end = |j: &Job| j.finished_ms.unwrap_or(j.saved_ms);
        end(b).cmp(&end(a)).then_with(|| tie(a, b))
    });
    done.truncate(ended);
    pending.extend(done);
    pending
}

/// Every job of every folder in `dirs`, merged as [`Scanner::scan`] orders one folder's, with a
/// scanner kept per folder in `scanners` (those of folders no longer listed go). A folder that
/// does not exist adds nothing; an error is returned only when no folder could be read.
pub fn scan_all(
    scanners: &mut HashMap<PathBuf, Scanner>,
    dirs: &[PathBuf],
    ended: usize,
    alive: impl Fn(u32, u64) -> bool,
) -> io::Result<Vec<Job>> {
    scanners.retain(|dir, _| dirs.contains(dir));
    let mut jobs = Vec::new();
    let mut error = None;
    let mut read = false;
    for dir in dirs.iter().filter(|d| folders::local_dir(d)) {
        match scanners.entry(dir.clone()).or_default().scan(dir, ended, |_, _| true) {
            Ok(found) => {
                read = true;
                jobs.extend(found);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => error = error.or(Some(e)),
        }
    }
    match error {
        Some(e) if !read => Err(e),
        _ => Ok(order(jobs, ended, alive)),
    }
}

/// Reads the state files of named jobs (the jobs a chat's calls started) from whichever folder
/// holds them, each again only when its file changed, and an ended job not again at all.
#[derive(Default)]
pub struct Watch {
    jobs: HashMap<String, Watched>,
}

#[derive(Clone)]
struct Watched {
    file: Option<(PathBuf, u64, SystemTime)>,
    job: Option<Job>,
}

impl Watch {
    /// Reads `ids` from `dirs` (the first folder holding each); forgets the others. True when
    /// anything read changed. `alive(pid, started_ms)` says whether a pending job's owner is there.
    pub fn refresh(&mut self, ids: &[String], dirs: &[PathBuf], alive: impl Fn(u32, u64) -> bool) -> bool {
        self.jobs.retain(|id, _| ids.contains(id));
        let mut changed = false;
        for id in ids {
            if job_id(&format!("{id}.json")).is_none() {
                continue;
            }
            let old = self.jobs.get(id).cloned();
            // Ended, or its owner gone (it can no longer end): final.
            if old.as_ref().and_then(|w| w.job.as_ref()).is_some_and(|j| !j.live()) {
                continue;
            }
            let found = dirs.iter().filter(|d| folders::local_dir(d)).find_map(|dir| {
                let path = dir.join(format!("{id}.json"));
                let meta = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
                Some((dir.clone(), meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
            });
            let mut job = match (&old, &found) {
                (Some(w), Some(f)) if w.file.as_ref() == Some(f) => w.job.clone(),
                (_, Some((dir, ..))) => Job::read(dir, id).ok(),
                (_, None) => None,
            };
            if let Some(job) = job.as_mut().filter(|j| j.pending()) {
                job.owner_gone = job.owner.is_none_or(|pid| !alive(pid, job.started_ms));
            }
            let next = Watched { file: found, job };
            changed |= old.as_ref().and_then(|w| w.job.as_ref()) != next.job.as_ref();
            self.jobs.insert(id.clone(), next);
        }
        changed
    }

    /// The job's state as last read; `None` while no folder holds its file.
    pub fn get(&self, id: &str) -> Option<&Job> {
        self.jobs.get(id).and_then(|w| w.job.as_ref())
    }

    /// Whether any watched job may still change: not found yet, or running with its owner there.
    pub fn open(&self) -> bool {
        self.jobs.values().any(|w| w.job.as_ref().is_none_or(Job::live))
    }

    /// Whether `id` was looked for since it was asked for.
    pub fn knows(&self, id: &str) -> bool {
        self.jobs.contains_key(id)
    }
}

/// Why a job cannot be stopped from here, in words for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The file says it is not queued or running.
    NotRunning(String),
    /// Queued: no worker process yet. Only the bridge can take it out of its queue.
    Queued,
    /// The file names no worker process.
    NoProcess,
    /// The process it names has ended.
    Ended(u32),
    /// The pid now belongs to another program: Windows gave it out again.
    NotTheJobs(u32),
    /// Linux: the job's server instance has ended, so its worker has another parent now and
    /// cannot be told from a program given the same number.
    OwnerGone(u32),
    /// The process cannot be looked at (another user's, or an elevated one).
    Unknown(u32),
    /// It runs as another user, or elevated while Switch is: Switch does not end it.
    Protected(u32),
    /// It could not be ended (access denied).
    Denied(u32, String),
    /// The job's owner PID, worker PID, or process start time changed after confirmation.
    Changed { expected_pid: u32, current_pid: Option<u32> },
    /// The state file could not be read.
    Unreadable(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning(state) => write!(f, "The job is no longer running ({}).", state.to_lowercase()),
            Self::Queued => f.write_str(
                "The job is still queued and has no process to stop. Ask Claude to stop it with the bridge's cancel tool, which can take it out of the bridge's queue.",
            ),
            Self::NoProcess => f.write_str("The job's file names no worker process, so there is nothing to stop."),
            Self::Ended(pid) => write!(f, "Its process ({pid}) has already ended."),
            Self::NotTheJobs(pid) => write!(
                f,
                "Process {pid} is no longer the job's: the system has given its number to another program. Nothing was stopped."
            ),
            Self::OwnerGone(pid) => write!(
                f,
                "The bridge server that started process {pid} has ended, so Switch cannot tell whether the process is still the job's worker. Nothing was stopped."
            ),
            Self::Unknown(pid) => write!(
                f,
                "Process {pid} could not be checked (it may belong to another user or run elevated), so it was not stopped."
            ),
            Self::Protected(pid) => write!(
                f,
                "Process {pid} runs as another user or elevated, so Switch does not stop it. Nothing was stopped."
            ),
            Self::Denied(pid, why) => write!(f, "Process {pid} could not be stopped: {why}"),
            Self::Changed { expected_pid, current_pid: Some(now) } if *now != *expected_pid => write!(
                f,
                "The job now names process {now} instead of {expected_pid}. Nothing was stopped; choose Stop again to confirm the current process."
            ),
            Self::Changed { expected_pid, .. } => write!(
                f,
                "Process {expected_pid} changed after you were asked. Nothing was stopped; choose Stop again to confirm the current process."
            ),
            Self::Unreadable(why) => write!(f, "The job's file could not be read: {why}"),
        }
    }
}

/// What a cancel ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub pid: u32,
    /// Processes ended, the worker's own included.
    pub count: usize,
    /// Its owner was there: the bridge sees the worker end and marks the job itself.
    pub owner_there: bool,
}

/// The exact job and process identity confirmed by the user before cancelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelTarget {
    /// The state folder the job's file is in.
    pub dir: PathBuf,
    pub id: String,
    pub owner_pid: u32,
    pub worker_pid: u32,
    pub worker_started_ms: u64,
}

/// Ends the job's worker process tree, after reading its state again: only while the file says
/// it is running, still names the confirmed owner PID and worker PID, and the held process still
/// has the confirmed start time and satisfies `process::is_jobs`.
pub fn cancel(target: &CancelTarget, alive: impl Fn(u32, u64) -> bool) -> Result<Ended, Refused> {
    // Only a folder the rules of `folders` allow (a local drive) is ever read for a cancel.
    if !folders::local_dir(&target.dir) {
        return Err(Refused::Unreadable("its state folder is not on a local drive".into()));
    }
    let job = Job::read(&target.dir, &target.id).map_err(|e| Refused::Unreadable(e.to_string()))?;
    match job.state {
        State::Running => {}
        State::Queued => return Err(Refused::Queued),
        ref other => return Err(Refused::NotRunning(other.word().to_owned())),
    }
    let pid = job.child_pid.ok_or(Refused::NoProcess)?;
    if pid != target.worker_pid || job.owner != Some(target.owner_pid) {
        return Err(Refused::Changed { expected_pid: target.worker_pid, current_pid: Some(pid) });
    }
    let owner_there = job.owner.is_some_and(|owner| alive(owner, job.started_ms));
    let count = process::end_job_tree(&job, target.worker_started_ms)?;
    Ok(Ended { pid, count, owner_there })
}

#[cfg(test)]
#[path = "bridge/tests.rs"]
mod tests;
