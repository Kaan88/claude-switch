//! `recorder stream`: Claude Code's JSON mode (`-p --input-format stream-json --output-format
//! stream-json`) over pipes, started as Claude Switch starts a session (the account's environment,
//! every session variable removed through `core::launch::child_removals`), following a script and
//! writing the raw exchange. No ConPTY. See README.md, "Stream recordings".
//!
//! recorder stream <script> <workdir> <outdir> [claude args...]

use claude_switch_core::{Launch, Place};
use claude_switch_stream::wire::{self, Answer, Content, Outgoing, Part, Raw, Request};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The flags every stream recording starts with, before the script's and the command line's.
/// `--permission-prompt-tool stdio` follows unless `REC_NO_PROMPT_TOOL=1`.
const STREAM_FLAGS: [&str; 6] = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"];

pub fn main(args: &[String]) -> i32 {
    if args.len() < 3 {
        eprintln!("recorder stream <script> <workdir> <outdir> [claude args...]   (see README.md)");
        return 2;
    }
    let script = PathBuf::from(&args[0]);
    let workdir = PathBuf::from(&args[1]);
    let out = PathBuf::from(&args[2]);
    let text = match std::fs::read_to_string(&script) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{}: {e}", script.display());
            return 2;
        }
    };
    let ops = match parse_script(&text) {
        Ok(ops) => ops,
        Err(e) => {
            eprintln!("{}: {e}", script.display());
            return 2;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("{}: {e}", out.display());
        return 2;
    }
    let _ = std::fs::create_dir_all(&workdir);
    let work = std::fs::canonicalize(&workdir)
        .map(|p| p.to_string_lossy().trim_start_matches(r"\\?\").to_owned())
        .unwrap_or_default();
    let mut extra: Vec<String> = header_args(&text, &script, &work);
    extra.extend(args[3..].iter().cloned());
    let name = script.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stream".into());
    let copies: Vec<&str> = ops
        .iter()
        .filter_map(|op| match op {
            Op::TsCopy(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let manifest = out.join(format!("{name}.transcripts.json"));
    let save_manifest = |complete| std::fs::write(&manifest, json!({"copies":copies, "complete":complete}).to_string());
    if let Err(e) = save_manifest(false) {
        eprintln!("{}: {e}", manifest.display());
        return 1;
    }
    let mut run = match Run::start(&workdir, &out, &name, extra) {
        Ok(run) => run,
        Err(e) => {
            eprintln!("start: {e}");
            return 1;
        }
    };
    let code = match run.play(&ops) {
        Ok(()) => 0,
        Err(e) => {
            run.note(&format!("ended: {e}"));
            1
        }
    };
    run.finish();
    // What the recording wrote holds no secret given through REC_ENV, even if something printed it.
    let secrets: Vec<String> = rec_env().into_iter().filter(|(k, _)| secret_var(k)).map(|(_, v)| v).collect();
    let done = crate::record::scrub(&out, &secrets.iter().map(String::as_str).collect::<Vec<_>>());
    if done.changed > 0 {
        eprintln!("the sign-in secret was found in {} file(s) and replaced with [secret]", done.changed);
    }
    for why in done.failed {
        eprintln!("not scrubbed: {why}");
    }
    if code == 0
        && let Err(e) = save_manifest(true)
    {
        eprintln!("{}: {e}", manifest.display());
        return 1;
    }
    code
}

pub(crate) fn transcript_name(name: &str) -> Option<String> {
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then(|| format!("{name}.transcript.jsonl"))
}

/// `REC_ENV`'s `NAME=value` pairs, separated by `;`.
fn rec_env() -> Vec<(String, String)> {
    let all = std::env::var("REC_ENV").unwrap_or_default();
    all.split(';').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

/// A variable that holds a sign-in secret: an API key or a subscription token.
fn secret_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == crate::compat::KEY_VAR || upper == crate::compat::TOKEN_VAR
}

/// `#: args ...` lines: more arguments for `claude`; `{scripts}` is the script's folder, `{work}`
/// the work folder.
fn header_args(text: &str, script: &Path, work: &str) -> Vec<String> {
    let folder = script.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    text.lines()
        .filter_map(|l| l.strip_prefix("#: args "))
        .flat_map(|l| {
            l.split_whitespace().map(|a| a.replace("{scripts}", &folder).replace("{work}", work)).collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Debug, Clone)]
enum Op {
    /// A user message with a fresh uuid, kept under the label (`-`: none).
    Say {
        label: String,
        text: String,
    },
    /// A user message with an extra field set (`priority`, `shouldQuery`): `sayx LABEL JSON TEXT`.
    SayWith {
        label: String,
        extra: String,
        text: String,
    },
    /// A user message whose content is a picture block from a file in the work folder.
    Picture {
        label: String,
        file: String,
        text: String,
    },
    /// A control request: `request SUBTYPE {fields}`; its id is kept as `$req`. One the app sends
    /// goes as the app writes it, and fields the app writes otherwise end the run; `requestx`
    /// sends it as the script has it, on purpose (an exploration), and notes that.
    Request {
        subtype: String,
        fields: String,
        own: bool,
    },
    /// A raw line, with `$label` replaced by the label's uuid.
    Raw(String),
    /// Until a line from the CLI matches, at most MS. `need` ends the script when none does.
    Expect {
        pattern: String,
        ms: u64,
        need: bool,
    },
    /// Answers the oldest unanswered `can_use_tool`.
    Answer {
        how: String,
        rest: String,
    },
    /// Until no line came for MS, at most MAX.
    Quiet {
        ms: u64,
        max: u64,
    },
    Sleep(u64),
    /// Closes stdin and waits for the exit, at most MS.
    Close(u64),
    Kill,
    /// Copies the session's transcript (and its `subagents` folder) as it is now.
    TsCopy(String),
    /// The CLI's live record `sessions/<pid>.json`, as it is now.
    Live(String),
    /// The child's process tree: names, pids, windows, memory.
    Procs(String),
    /// A file in the work folder: `write NAME TEXT` (`\n` for new lines).
    WriteFile {
        name: String,
        text: String,
    },
    /// Ends the process (stdin closed, then killed after 10 s) and starts it again with
    /// `--resume <session>` and the script's arguments, plus these.
    Resume(Vec<String>),
    Note(String),
    /// `grab LABEL PATTERN /json/pointer`: the value at the pointer in the latest line that
    /// matches PATTERN (as `expect`), kept under the label: a task's id for `stop_task`.
    Grab {
        label: String,
        pattern: String,
        pointer: String,
    },
    /// `find NAME TEXT`: every process on the computer whose command line holds TEXT (what an end
    /// left running).
    Find {
        name: String,
        text: String,
    },
}

fn parse_script(text: &str) -> Result<Vec<Op>, String> {
    let mut ops = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
        let num = |s: &str| s.parse::<u64>().map_err(|_| format!("line {}: not a number: {s}", n + 1));
        let mut words = rest.splitn(2, ' ');
        let mut word = || words.next().unwrap_or("").to_owned();
        ops.push(match op {
            "say" => {
                let label = word();
                Op::Say { label, text: unescape(&word()) }
            }
            "sayx" => {
                let label = word();
                let rest = word();
                let (extra, text) = rest.split_once(' ').unwrap_or((&rest, ""));
                Op::SayWith { label, extra: extra.to_owned(), text: unescape(text) }
            }
            "picture" => {
                let label = word();
                let rest = word();
                let (file, text) = rest.split_once(' ').unwrap_or((&rest, ""));
                Op::Picture { label, file: file.to_owned(), text: unescape(text) }
            }
            "request" | "requestx" => {
                let subtype = word();
                let fields = word();
                let fields = if fields.is_empty() { "{}".into() } else { fields };
                Op::Request { subtype, fields, own: op == "requestx" }
            }
            "raw" => Op::Raw(rest.to_owned()),
            "expect" | "need" => {
                let (pattern, ms) = rest.rsplit_once(' ').ok_or(format!("line {}: expect PATTERN MS", n + 1))?;
                Op::Expect { pattern: pattern.to_owned(), ms: num(ms)?, need: op == "need" }
            }
            "answer" => {
                let how = word();
                Op::Answer { how, rest: word() }
            }
            "quiet" => {
                let ms = num(&word())?;
                Op::Quiet { ms, max: num(&word())? }
            }
            "sleep" => Op::Sleep(num(rest)?),
            "close" => Op::Close(num(rest)?),
            "kill" => Op::Kill,
            "tscopy" => Op::TsCopy(rest.to_owned()),
            "live" => Op::Live(rest.to_owned()),
            "procs" => Op::Procs(rest.to_owned()),
            "write" => {
                let name = word();
                Op::WriteFile { name, text: unescape(&word()) }
            }
            "resume" => Op::Resume(rest.split_whitespace().map(str::to_owned).collect()),
            "note" => Op::Note(rest.to_owned()),
            "grab" => {
                let label = word();
                let rest = word();
                let (pattern, pointer) =
                    rest.rsplit_once(' ').ok_or(format!("line {}: grab LABEL PATTERN POINTER", n + 1))?;
                Op::Grab { label, pattern: pattern.to_owned(), pointer: pointer.to_owned() }
            }
            "find" => {
                let name = word();
                Op::Find { name, text: word() }
            }
            _ => return Err(format!("line {}: unknown op {op}", n + 1)),
        });
    }
    Ok(ops)
}

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t")
}

/// A line from the child, as it came.
struct Line {
    at: Duration,
    text: String,
}

struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Line>,
    stderr: Arc<Mutex<Vec<u8>>>,
    started: Instant,
}

struct Run {
    workdir: PathBuf,
    out: PathBuf,
    name: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    session: String,
    proc: Proc,
    start: Instant,
    /// Every line from the child so far (stdout), for `expect`'s cursor.
    seen: Vec<Line>,
    cursor: usize,
    /// Requests from the CLI not answered yet: the raw line.
    asks: Vec<Value>,
    labels: BTreeMap<String, String>,
    request_n: u32,
    log: String,
    stdout_file: std::fs::File,
    stdin_file: std::fs::File,
    exchange_file: std::fs::File,
    starts: u32,
}

impl Run {
    fn start(workdir: &Path, out: &Path, name: &str, mut args: Vec<String>) -> std::io::Result<Run> {
        std::fs::create_dir_all(workdir)?;
        let workdir = std::fs::canonicalize(workdir)?;
        let workdir = PathBuf::from(workdir.to_string_lossy().trim_start_matches(r"\\?\"));
        // A new session gets its id from the recorder, as the app gives one; `--resume` keeps its own.
        let session = match args.iter().position(|a| a == "--resume" || a == "--session-id") {
            Some(at) => args.get(at + 1).cloned().unwrap_or_default(),
            None => {
                let id = uuid();
                args.extend(["--session-id".to_owned(), id.clone()]);
                id
            }
        };
        let mut env = BTreeMap::new();
        // As `core::launch::account_env`: a further account's folder is passed on, the first
        // account's variable removed.
        if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
            env.insert("CLAUDE_CONFIG_DIR".to_owned(), dir);
        }
        // As `core::launch::stream`: file checkpointing on, for the rewind's `rewind_files`.
        let (key, value) = claude_switch_core::launch::FILE_CHECKPOINTING;
        env.insert(key.to_owned(), value.to_owned());
        for (k, v) in rec_env() {
            env.insert(k, v);
        }
        let file = |ext: &str| std::fs::File::create(out.join(format!("{name}{ext}")));
        let proc = spawn(&workdir, &args, &env)?;
        let mut run = Run {
            workdir,
            out: out.to_owned(),
            name: name.to_owned(),
            args,
            env,
            session,
            proc,
            start: Instant::now(),
            seen: Vec::new(),
            cursor: 0,
            asks: Vec::new(),
            labels: BTreeMap::new(),
            request_n: 0,
            log: String::new(),
            stdout_file: file(".jsonl")?,
            stdin_file: file(".stdin.jsonl")?,
            exchange_file: file(".exchange.jsonl")?,
            starts: 1,
        };
        run.labels.insert("sid".into(), run.session.clone());
        run.note(&format!("start pid {} args {}", run.proc.child.id(), run.args.join(" ")));
        Ok(run)
    }

    fn elapsed(&self) -> u128 {
        self.start.elapsed().as_millis()
    }

    fn note(&mut self, text: &str) {
        let line = format!("{:>7} note {text}\n", self.elapsed());
        eprint!("{line}");
        self.log.push_str(&line);
        let _ = writeln!(self.exchange_file, "{}", json!({"t": self.elapsed(), "note": text}));
    }

    /// Takes every line that has arrived, logging each.
    fn pump(&mut self, wait: Duration) -> bool {
        let first = match self.proc.lines.recv_timeout(wait) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => return false,
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(wait.min(Duration::from_millis(50)));
                return false;
            }
        };
        let mut batch = vec![first];
        while let Ok(line) = self.proc.lines.try_recv() {
            batch.push(line);
        }
        for line in batch {
            self.take(line);
        }
        true
    }

    fn take(&mut self, line: Line) {
        let at = self.start.elapsed();
        let _ = writeln!(self.stdout_file, "{}", line.text);
        let value: Option<Value> = serde_json::from_str(&line.text).ok();
        let kind = value.as_ref().map(kind_of).unwrap_or_else(|| "(not json)".into());
        let summary = value.as_ref().map(summary_of).unwrap_or_default();
        let entry = format!("{:>7} <    {kind} {}B{summary}\n", at.as_millis(), line.text.len());
        if !kind.starts_with("system/thinking") && kind != "rate_limit_event" {
            eprint!("{entry}");
        }
        self.log.push_str(&entry);
        let raw: Box<serde_json::value::RawValue> = serde_json::value::RawValue::from_string(line.text.clone())
            .unwrap_or_else(|_| serde_json::value::to_raw_value(&line.text).expect("a string"));
        let _ = writeln!(self.exchange_file, r#"{{"t":{},"dir":"in","line":{}}}"#, at.as_millis(), raw.get());
        if let Some(v) = &value
            && v["type"] == "control_request"
        {
            self.asks.push(v.clone());
        }
        if let Some(v) = &value
            && v["type"] == "control_cancel_request"
        {
            let id = v["request_id"].clone();
            self.asks.retain(|a| a["request_id"] != id);
        }
        self.seen.push(Line { at: line.at, text: line.text });
    }

    fn write(&mut self, line: &str) -> Result<(), String> {
        let at = self.elapsed();
        let value: Option<Value> = serde_json::from_str(line).ok();
        let kind = value.as_ref().map(kind_of).unwrap_or_default();
        let entry = format!("{at:>7}    > {kind} {}B\n", line.len());
        eprint!("{entry}");
        self.log.push_str(&entry);
        let _ = writeln!(self.stdin_file, "{line}");
        let _ = writeln!(self.exchange_file, r#"{{"t":{at},"dir":"out","line":{line}}}"#);
        let stdin = self.proc.stdin.as_mut().ok_or("stdin is closed")?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("write: {e}"))
    }

    fn fill(&self, text: &str) -> String {
        let mut text = text.to_owned();
        // Longest labels first, so `$m10` is not read as `$m1` and a `0`.
        let mut labels: Vec<_> = self.labels.iter().collect();
        labels.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
        for (label, value) in labels {
            text = text.replace(&format!("${label}"), value);
        }
        text
    }

    /// A user message, written as the app writes it (`wire::encode`). With `extra` fields (a
    /// script's `sayx`, which the app never sends) the app's line gets them added at its end.
    fn say(&mut self, label: &str, content: Content, extra: Option<Value>) -> Result<(), String> {
        let id = uuid();
        if label != "-" {
            self.labels.insert(label.to_owned(), id.clone());
        }
        let line = wire::encode(&Outgoing::Say { uuid: id, content, pastes: Vec::new() });
        let Some(Value::Object(extra)) = extra else { return self.write(&line) };
        let mut message: Value = serde_json::from_str(&line).map_err(|e| format!("say: {e}"))?;
        if let Value::Object(m) = &mut message {
            m.extend(extra);
        }
        self.write(&message.to_string())
    }

    fn play(&mut self, ops: &[Op]) -> Result<(), String> {
        for op in ops {
            self.pump(Duration::from_millis(1));
            match op {
                Op::Say { label, text } => self.say(label, Content::Text(text.clone()), None)?,
                Op::SayWith { label, extra, text } => {
                    let extra: Value = serde_json::from_str(&self.fill(extra)).map_err(|e| format!("sayx: {e}"))?;
                    self.say(label, Content::Text(text.clone()), Some(extra))?
                }
                Op::Picture { label, file, text } => {
                    let path = self.workdir.join(file);
                    let bytes =
                        std::fs::read(&path).map_err(|e| format!("picture: could not read {}: {e}", path.display()))?;
                    let media = if file.ends_with(".png") { "image/png" } else { "image/jpeg" };
                    // As the app sends a picture: the text first, then the image block.
                    let content = Content::Parts(vec![
                        Part::Text(text.clone()),
                        Part::Image { media_type: media.into(), data: wire::base64(&bytes) },
                    ]);
                    self.say(label, content, None)?
                }
                Op::Request { subtype, fields, own } => {
                    self.request_n += 1;
                    let id = format!("req_{}_{}", self.request_n, &uuid()[..8]);
                    self.labels.insert("req".into(), id.clone());
                    let mut request: Map<String, Value> = match serde_json::from_str(&self.fill(fields)) {
                        Ok(Value::Object(m)) => m,
                        _ => return Err(format!("request {subtype}: fields are not a JSON object")),
                    };
                    request.insert("subtype".into(), Value::String(subtype.clone()));
                    // As the app writes it. One the app never sends, or one the script sends in
                    // its own form on purpose (`requestx`), as the script says, and noted. A
                    // request the app sends, written otherwise by mistake, ends the run: the
                    // recording would pass for a line the app does not send (review 2,
                    // 2026-12-03).
                    let script_form = |request: Map<String, Value>| {
                        json!({"type": "control_request", "request_id": id, "request": request}).to_string()
                    };
                    let line = match (app_request(&request), own) {
                        (_, true) => {
                            self.note(&format!("request {subtype}: written as the script has it (requestx)"));
                            script_form(request)
                        }
                        (AppForm::App(body), false) => {
                            wire::encode(&Outgoing::Request { request_id: id.clone(), body })
                        }
                        (AppForm::NotSent, false) => {
                            self.note(&format!(
                                "request {subtype}: not one the app sends; written as the script has it"
                            ));
                            script_form(request)
                        }
                        (AppForm::Differs, false) => {
                            return Err(format!(
                                "request {subtype}: the app writes it with other fields; use requestx to send it as the script has it"
                            ));
                        }
                    };
                    self.write(&line)?
                }
                Op::Raw(text) => {
                    let line = self.fill(text);
                    self.write(&line)?
                }
                Op::Expect { pattern, ms, need } => {
                    if !self.expect(pattern, Duration::from_millis(*ms)) {
                        self.note(&format!("not seen in {ms} ms: {pattern}"));
                        if *need {
                            return Err(format!("needed: {pattern}"));
                        }
                    }
                }
                Op::Answer { how, rest } => self.answer(how, rest)?,
                Op::Quiet { ms, max } => {
                    let end = Instant::now() + Duration::from_millis(*max);
                    while Instant::now() < end {
                        if !self.pump(Duration::from_millis(*ms)) {
                            break;
                        }
                    }
                }
                Op::Sleep(ms) => {
                    let end = Instant::now() + Duration::from_millis(*ms);
                    while let Some(left) = end.checked_duration_since(Instant::now()) {
                        self.pump(left.min(Duration::from_millis(100)));
                    }
                }
                Op::Close(ms) => self.close(Duration::from_millis(*ms)),
                Op::Kill => {
                    let _ = self.proc.child.kill();
                    let status = self.proc.child.wait().ok().and_then(|s| s.code());
                    self.note(&format!("killed; exit {status:?}"));
                }
                Op::TsCopy(name) => self.tscopy(name)?,
                Op::Live(name) => self.live(name),
                Op::Procs(name) => self.procs(name),
                Op::WriteFile { name, text } => {
                    let path = self.workdir.join(name);
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&path, text).map_err(|e| format!("write {name}: {e}"))?;
                }
                Op::Resume(extra) => self.resume(extra)?,
                Op::Note(text) => self.note(text),
                Op::Grab { label, pattern, pointer } => {
                    let (kind, text) = pattern.split_once('~').unwrap_or((pattern, ""));
                    let found = self.seen.iter().rev().find_map(|l| {
                        let v: Value = serde_json::from_str(&l.text).ok()?;
                        let k = kind_of(&v);
                        let ok =
                            (kind == "*" || k == kind || k.starts_with(&format!("{kind}/"))) && l.text.contains(text);
                        ok.then(|| v.pointer(pointer).cloned()).flatten()
                    });
                    match found {
                        Some(Value::String(s)) => {
                            self.note(&format!("grab {label} = {s}"));
                            self.labels.insert(label.clone(), s);
                        }
                        other => self.note(&format!("grab {label}: nothing ({other:?})")),
                    }
                }
                Op::Find { name, text } => self.find(name, text),
            }
        }
        Ok(())
    }

    /// Whether a line after the cursor matches `pattern` within `wait`; moves the cursor past it.
    /// A pattern is `type[/subtype][~text]`, `*` for any kind: `result`,
    /// `control_request/can_use_tool`, `system/init~"session_id"`, `*~Interrupted`.
    fn expect(&mut self, pattern: &str, wait: Duration) -> bool {
        let (kind, text) = pattern.split_once('~').unwrap_or((pattern, ""));
        let end = Instant::now() + wait;
        loop {
            while self.cursor < self.seen.len() {
                let line = &self.seen[self.cursor].text;
                self.cursor += 1;
                let k = serde_json::from_str::<Value>(line).map(|v| kind_of(&v)).unwrap_or_default();
                let kind_ok = kind == "*" || k == kind || k.starts_with(&format!("{kind}/"));
                if kind_ok && line.contains(text) {
                    return true;
                }
            }
            let Some(left) = end.checked_duration_since(Instant::now()) else { return false };
            self.pump(left.min(Duration::from_millis(200)));
        }
    }

    /// `allow`: the input back unchanged; `allow-input JSON`: another input (a question's answers);
    /// `allow-grant N`: unchanged, with the request's suggestion N as granted; `deny TEXT`,
    /// `deny! TEXT` (interrupt); `raw JSON`: the whole `response` object; `error TEXT`.
    fn answer(&mut self, how: &str, rest: &str) -> Result<(), String> {
        let at =
            self.asks.iter().position(|a| a["request"]["subtype"] == "can_use_tool" || how == "error" || how == "raw");
        let Some(at) = at else {
            self.note(&format!("answer {how}: nothing asked"));
            return Ok(());
        };
        let ask = self.asks.remove(at);
        let id = ask["request_id"].clone();
        let input = ask["request"]["input"].clone();
        let raw = |v: &Value| Raw::from_text(&v.to_string()).ok_or_else(|| format!("answer {how}: not JSON"));
        // Allow and Deny as the app writes them (`wire::encode`); `raw` and `error` are the
        // script's own, for what the app never sends.
        let answer = match how {
            "allow" => Answer::Allow { input: raw(&input)?, grant: Vec::new() },
            "allow-input" => {
                let input: Value = serde_json::from_str(&self.fill(rest)).map_err(|e| format!("allow-input: {e}"))?;
                Answer::Allow { input: raw(&input)?, grant: Vec::new() }
            }
            // A question's answers: the request's input with `answers` added, as the app's card does.
            "allow-merge" => {
                let extra: Value = serde_json::from_str(&self.fill(rest)).map_err(|e| format!("allow-merge: {e}"))?;
                let mut input = input;
                if let (Value::Object(m), Value::Object(extra)) = (&mut input, extra) {
                    m.extend(extra);
                }
                Answer::Allow { input: raw(&input)?, grant: Vec::new() }
            }
            "allow-grant" => {
                let n: usize = rest.trim().parse().map_err(|_| "allow-grant N")?;
                let grant = raw(&ask["request"]["permission_suggestions"][n])?;
                Answer::Allow { input: raw(&input)?, grant: vec![grant] }
            }
            "deny" => Answer::Deny { message: unescape(rest), interrupt: false },
            "deny!" => Answer::Deny { message: unescape(rest), interrupt: true },
            "raw" => {
                let body: Value = serde_json::from_str(&self.fill(rest)).map_err(|e| format!("raw: {e}"))?;
                let line = json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": body}});
                return self.write(&line.to_string());
            }
            "error" => {
                let line = json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": rest}});
                return self.write(&line.to_string());
            }
            _ => return Err(format!("answer: unknown {how}")),
        };
        let request_id = id.as_str().ok_or("answer: the request has no id")?.to_owned();
        self.write(&wire::encode(&Outgoing::Answer { request_id, answer }))
    }

    fn close(&mut self, wait: Duration) {
        let closed = Instant::now();
        drop(self.proc.stdin.take());
        self.note("stdin closed");
        let end = closed + wait;
        loop {
            self.pump(Duration::from_millis(50));
            if let Ok(Some(status)) = self.proc.child.try_wait() {
                let ms = closed.elapsed().as_millis();
                self.note(&format!("exited {ms} ms after stdin closed; exit {:?}", status.code()));
                return;
            }
            if Instant::now() > end {
                self.note(&format!("still running {} ms after stdin closed", wait.as_millis()));
                return;
            }
        }
    }

    fn config_dir(&self) -> PathBuf {
        self.env
            .get("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".claude"))
    }

    fn project_dir(&self) -> PathBuf {
        let folder: String =
            self.workdir.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        self.config_dir().join("projects").join(folder)
    }

    /// The session of the latest `system/init`, or the one the recorder chose.
    fn current_session(&self) -> String {
        self.seen
            .iter()
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(&l.text).ok())
            .find(|v| v["type"] == "system" && v["subtype"] == "init")
            .and_then(|v| v["session_id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| self.session.clone())
    }

    fn tscopy(&mut self, name: &str) -> Result<(), String> {
        let project = self.project_dir();
        let session = self.current_session();
        let source = project.join(format!("{session}.jsonl"));
        let target = self.out.join(transcript_name(name).ok_or("Invalid transcript copy name.")?);
        let n = std::fs::copy(&source, &target)
            .map_err(|e| format!("tscopy {name}: could not copy {} ({e})", source.display()))?;
        self.note(&format!("tscopy {name}: {session}.jsonl, {n} bytes"));
        let agents = project.join(&session).join("subagents");
        if agents.is_dir() {
            let dir = self.out.join(format!("{name}.subagents"));
            let _ = std::fs::create_dir_all(&dir);
            for entry in std::fs::read_dir(&agents).into_iter().flatten().flatten() {
                let _ = std::fs::copy(entry.path(), dir.join(entry.file_name()));
            }
        }
        // Every transcript of the work folder, by name and size: a reset writes a new one.
        let mut list = String::new();
        for entry in std::fs::read_dir(&project).into_iter().flatten().flatten() {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            list.push_str(&format!("{} {len}\n", entry.file_name().to_string_lossy()));
        }
        let _ = std::fs::write(self.out.join(format!("{name}.project.txt")), list);
        Ok(())
    }

    fn live(&mut self, name: &str) {
        let pid = self.proc.child.id();
        let path = self.config_dir().join("sessions").join(format!("{pid}.json"));
        let record = std::fs::read_to_string(&path).ok();
        let others: Vec<String> = std::fs::read_dir(self.config_dir().join("sessions"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{pid}.")))
            .collect();
        let body = json!({"pid": pid, "record": record.as_deref().and_then(|r| serde_json::from_str::<Value>(r).ok()), "files": others});
        let _ = std::fs::write(
            self.out.join(format!("{name}.live.json")),
            serde_json::to_string_pretty(&body).unwrap_or_default(),
        );
        self.note(&format!("live {name}: {}", if record.is_some() { "a record" } else { "none" }));
    }

    fn procs(&mut self, name: &str) {
        let pid = self.proc.child.id();
        let script = format!(
            "$all = Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,WorkingSetSize,PrivatePageCount; \
             $tree = @({pid}); $more = $true; \
             while ($more) {{ $more = $false; foreach ($p in $all) {{ if ($tree -contains $p.ParentProcessId -and -not ($tree -contains $p.ProcessId)) {{ $tree += $p.ProcessId; $more = $true }} }} }}; \
             foreach ($p in $all) {{ if ($tree -contains $p.ProcessId) {{ \
               $w = (Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue).MainWindowHandle; \
               '{{0}} {{1}} {{2}} ws={{3}}MB private={{4}}MB window={{5}}' -f $p.ProcessId,$p.ParentProcessId,$p.Name,[math]::Round($p.WorkingSetSize/1MB),[math]::Round($p.PrivatePageCount/1MB),$w }} }}"
        );
        let output = crate::record::without_secrets(&mut Command::new("powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .output();
        let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_else(|e| e.to_string());
        let _ = std::fs::write(self.out.join(format!("{name}.procs.txt")), &text);
        self.note(&format!("procs {name}:\n{}", text.trim_end()));
    }

    fn find(&mut self, name: &str, text: &str) {
        let script = "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.Contains($env:CS_FIND) } |              ForEach-Object { '{0} {1} {2}' -f $_.ProcessId,$_.ParentProcessId,$_.Name }";
        let output = crate::record::without_secrets(&mut Command::new("powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("CS_FIND", text)
            .stdin(Stdio::null())
            .output();
        let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_else(|e| e.to_string());
        let mine = std::process::id().to_string();
        let lines: Vec<&str> = text.lines().filter(|l| !l.contains("powershell") && !l.starts_with(&mine)).collect();
        let _ = std::fs::write(
            self.out.join(format!("{name}.find.txt")),
            lines.join(
                "
",
            ),
        );
        self.note(&format!("find {name}: {}", if lines.is_empty() { "none".to_owned() } else { lines.join("; ") }));
    }

    fn resume(&mut self, extra: &[String]) -> Result<(), String> {
        let session = self.current_session();
        drop(self.proc.stdin.take());
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && !matches!(self.proc.child.try_wait(), Ok(Some(_))) {
            self.pump(Duration::from_millis(50));
        }
        let _ = self.proc.child.kill();
        let _ = self.proc.child.wait();
        // Lines still in the old reader's channel.
        while self.pump(Duration::from_millis(100)) {}
        let mut args: Vec<String> = Vec::new();
        let mut skip = false;
        for a in &self.args {
            if skip {
                skip = false;
                continue;
            }
            if a == "--session-id" || a == "--resume" {
                skip = true;
                continue;
            }
            args.push(a.clone());
        }
        args.extend(["--resume".to_owned(), session.clone()]);
        args.extend(extra.iter().cloned());
        self.proc = spawn(&self.workdir, &args, &self.env).map_err(|e| format!("resume: {e}"))?;
        self.starts += 1;
        self.note(&format!("started again (pid {}) with --resume {session} {}", self.proc.child.id(), extra.join(" ")));
        Ok(())
    }

    fn finish(&mut self) {
        if self.proc.stdin.is_some() {
            self.close(Duration::from_secs(10));
        }
        if matches!(self.proc.child.try_wait(), Ok(None)) {
            let _ = self.proc.child.kill();
            self.note("killed at the end");
        }
        let _ = self.proc.child.wait();
        while self.pump(Duration::from_millis(100)) {}
        let stderr = self.proc.stderr.lock().map(|e| e.clone()).unwrap_or_default();
        let _ = std::fs::write(self.out.join(format!("{}.stderr.txt", self.name)), stderr);
        let _ = std::fs::write(self.out.join(format!("{}.log", self.name)), &self.log);
        let _ = self.proc.started;
        let _ = self.starts;
    }
}

fn spawn(workdir: &Path, args: &[String], env: &BTreeMap<String, String>) -> std::io::Result<Proc> {
    let program = native_claude()?;
    let mut all: Vec<String> = STREAM_FLAGS.iter().map(|s| s.to_string()).collect();
    if std::env::var("REC_NO_PROMPT_TOOL").as_deref() != Ok("1") {
        all.extend(["--permission-prompt-tool".to_owned(), "stdio".to_owned()]);
    }
    all.extend(args.iter().cloned());
    // The app's own removal list: a launch for the first account removes `CLAUDE_CONFIG_DIR`,
    // every launch removes the session's variables and every `CLAUDE_*` and `ANTHROPIC_*` one.
    let launch = Launch {
        program: program.clone(),
        args: all.clone(),
        cwd: Some(workdir.to_owned()),
        env: env.clone(),
        env_remove: vec!["CLAUDE_CONFIG_DIR".into()],
        place: Place::Detached,
        label: String::new(),
    };
    let mut command = Command::new(&program);
    command.args(&all).current_dir(workdir);
    for name in claude_switch_core::launch::child_removals(&launch) {
        command.env_remove(name);
    }
    // The recorder's own variable may carry an API key or a subscription token: `claude` gets
    // the one it needs by name below, and nothing it runs sees REC_ENV.
    command.env_remove("REC_ENV");
    for (k, v) in env {
        command.env(k, v);
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let started = Instant::now();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped");
    let mut stderr_pipe = child.stderr.take().expect("piped");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::with_capacity(1 << 20, stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                        buf.pop();
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if tx.send(Line { at: started.elapsed(), text }).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let sink = stderr.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stderr_pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut all) = sink.lock() {
                all.extend_from_slice(&chunk[..n]);
                let len = all.len();
                if len > 64 * 1024 {
                    all.drain(..len - 64 * 1024);
                }
            }
        }
    });
    Ok(Proc { child, stdin, lines: rx, stderr, started })
}

/// The native `claude.exe` on `PATH`, as the app requires (`run::native_program`).
fn native_claude() -> std::io::Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("claude.exe"))
        .find(|p| p.is_file())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no claude.exe on PATH"))
}

/// `type/subtype` of a line (`control_request/can_use_tool`, `control_response/success`).
fn kind_of(v: &Value) -> String {
    let t = v["type"].as_str().unwrap_or("?");
    let sub = match t {
        "control_request" => v["request"]["subtype"].as_str(),
        "control_response" => v["response"]["subtype"].as_str(),
        _ => v["subtype"].as_str(),
    };
    match sub {
        Some(s) => format!("{t}/{s}"),
        None => t.to_owned(),
    }
}

/// A few words of what a line holds, for the log (never message text).
fn summary_of(v: &Value) -> String {
    let mut out = String::new();
    if let Some(s) = v["session_id"].as_str() {
        out.push_str(&format!(" sid={}", &s[..s.len().min(8)]));
    }
    if let Some(u) = v["uuid"].as_str() {
        out.push_str(&format!(" uuid={}", &u[..u.len().min(8)]));
    }
    if let Some(id) = v["request_id"].as_str().or(v["response"]["request_id"].as_str()) {
        out.push_str(&format!(" rid={id}"));
    }
    if let Some(t) = v["request"]["tool_name"].as_str() {
        out.push_str(&format!(" tool={t}"));
    }
    if let Some(blocks) = v["message"]["content"].as_array() {
        let kinds: Vec<&str> = blocks.iter().filter_map(|b| b["type"].as_str()).collect();
        out.push_str(&format!(" [{}]", kinds.join(",")));
    }
    for key in ["user_message_uuid", "terminal_reason", "state", "trigger", "status", "permissionMode"] {
        if let Some(s) = v[key].as_str() {
            out.push_str(&format!(" {key}={s}"));
        }
    }
    if let Some(list) = v["user_message_uuids"].as_array() {
        let ids: Vec<String> = list.iter().filter_map(|u| u.as_str()).map(|u| u[..u.len().min(8)].to_owned()).collect();
        out.push_str(&format!(" user_message_uuids=[{}]", ids.join(",")));
    }
    out
}

/// A version 4 uuid from the system's random hasher keys and the clock.
fn uuid() -> String {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut bytes = [0u8; 16];
    for half in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
        );
        h.write_u8(half);
        bytes[half as usize * 8..half as usize * 8 + 8].copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// What the app makes of a script's `request` object.
#[derive(Debug, PartialEq)]
enum AppForm {
    /// The app's request that writes exactly these fields (checked by encoding it and comparing).
    App(Request),
    /// A subtype the app never sends.
    NotSent,
    /// A subtype the app sends, but never with these fields.
    Differs,
}

fn app_request(request: &Map<String, Value>) -> AppForm {
    match request.get("subtype").and_then(Value::as_str) {
        Some(subtype) if APP_SUBTYPES.contains(&subtype) => app_body(request).map_or(AppForm::Differs, AppForm::App),
        _ => AppForm::NotSent,
    }
}

/// The subtypes of the requests the app sends (`wire::Request`; Send now is an `interrupt`).
const APP_SUBTYPES: [&str; 12] = [
    "initialize",
    "interrupt",
    "cancel_async_message",
    "stop_task",
    "background_tasks",
    "set_permission_mode",
    "set_model",
    "rename_session",
    "mcp_status",
    "get_settings",
    "rewind_files",
    "rewind_conversation",
];

/// The app's request for a script's `request` object, when the app has one that writes exactly
/// these fields; `None` otherwise.
fn app_body(request: &Map<String, Value>) -> Option<Request> {
    let text = |key: &str| request.get(key).and_then(Value::as_str).map(str::to_owned);
    let texts = |key: &str| -> Option<Vec<String>> {
        request.get(key)?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect()
    };
    let flag = |key: &str| request.get(key) == Some(&Value::Bool(true));
    let body = match request.get("subtype")?.as_str()? {
        "initialize" => Request::Initialize,
        "interrupt" if flag("send_now") => Request::SendNow { message_uuid: text("message_uuid")? },
        "interrupt" => Request::Interrupt {
            turn: texts("for_user_message_uuids").unwrap_or_default(),
            spare_background: flag("spare_background_tasks"),
            cancel_queued: flag("cancel_queued"),
        },
        "cancel_async_message" => Request::CancelMessage { message_uuid: text("message_uuid")? },
        "stop_task" => Request::StopTask { task_id: text("task_id")? },
        "background_tasks" => Request::BackgroundTasks { tool_use_id: text("tool_use_id") },
        "set_permission_mode" => Request::SetPermissionMode { mode: text("mode")? },
        "set_model" => Request::SetModel { model: text("model") },
        "rename_session" => Request::RenameSession { title: text("title")? },
        "mcp_status" => Request::McpStatus,
        "get_settings" => Request::GetSettings,
        "rewind_files" => Request::RewindFiles { user_message_id: text("user_message_id")?, dry_run: flag("dry_run") },
        "rewind_conversation" => Request::RewindConversation {
            target: text("target_message_uuid")?,
            last_seen: text("last_seen_user_message_uuid")?,
        },
        _ => return None,
    };
    let line = wire::encode(&Outgoing::Request { request_id: String::new(), body: body.clone() });
    let written: Value = serde_json::from_str(&line).ok()?;
    (written["request"].as_object() == Some(request)).then_some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_version_4_and_differ() {
        let (a, b) = (uuid(), uuid());
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
    }

    /// A script's request goes as the app writes it when the app has it with those fields, and
    /// an exploratory one as the script has it (review, 2026-12-03: the recorder wrote its own
    /// JSON, so a recording could pass for a line the app does not send).
    #[test]
    fn requests_the_app_sends_are_written_by_the_apps_own_encoder() {
        let map = |text: &str| match serde_json::from_str::<Value>(text).unwrap() {
            Value::Object(m) => m,
            _ => panic!(),
        };
        assert_eq!(
            app_request(&map(r#"{"perTaskStopAffordance":true,"subtype":"initialize"}"#)),
            AppForm::App(Request::Initialize)
        );
        assert_eq!(
            app_request(&map(
                r#"{"for_user_message_uuids":["u1"],"cancel_queued":true,"spare_background_tasks":true,"subtype":"interrupt"}"#
            )),
            AppForm::App(Request::Interrupt { turn: vec!["u1".into()], spare_background: true, cancel_queued: true })
        );
        assert_eq!(app_request(&map(r#"{"subtype":"get_context_usage"}"#)), AppForm::NotSent, "not one the app sends");
        // One the app sends, with fields it never writes: a mistake, unless the script says so.
        assert_eq!(app_request(&map(r#"{"subtype":"initialize","hooks":{}}"#)), AppForm::Differs);
        assert_eq!(app_request(&map(r#"{"subtype":"initialize"}"#)), AppForm::Differs);
        assert_eq!(app_request(&map(r#"{"subtype":"stop_task"}"#)), AppForm::Differs, "a field missing");
    }

    /// Every `request` in the stream scripts is one the app never sends or is in the app's own
    /// form; one sent otherwise on purpose says so (`requestx`). A script that would fail its run
    /// for a mistaken form fails here first (review 2, 2026-12-03).
    #[test]
    fn every_scripts_request_is_the_apps_or_marked_as_its_own() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("stream");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "txt") {
                continue;
            }
            let ops = parse_script(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for op in ops {
                let Op::Request { subtype, fields, own: false } = op else { continue };
                // `$label` stands for a uuid or an id the run fills in.
                let fields = fields.split('$').enumerate().fold(String::new(), |mut out, (n, part)| {
                    if n == 0 {
                        out.push_str(part);
                    } else {
                        out.push('x');
                        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_alphanumeric()));
                    }
                    out
                });
                let Ok(Value::Object(mut request)) = serde_json::from_str::<Value>(&fields) else {
                    panic!("{}: {subtype}: {fields}", path.display())
                };
                request.insert("subtype".into(), Value::String(subtype.clone()));
                assert_ne!(app_request(&request), AppForm::Differs, "{}: request {subtype} {fields}", path.display());
                checked += 1;
            }
        }
        assert!(checked > 30, "the scripts were read: {checked}");
    }

    #[test]
    fn scripts_read_every_op() {
        let ops = parse_script("say m1 hello\\nworld\nexpect result 1000\nanswer deny! no\nrequest interrupt {\"for_user_message_uuids\":[\"$m1\"]}\n# c\nclose 8000").unwrap();
        assert_eq!(ops.len(), 5);
        assert!(matches!(&ops[0], Op::Say { label, text } if label == "m1" && text == "hello\nworld"));
        assert!(parse_script("bogus").is_err());
    }
}
