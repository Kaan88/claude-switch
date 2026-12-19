//! The trials of `cache_trial`, apart from its command line so that a test can run them against
//! the scripted server.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::prompt::{self, Environment};
use claude_switch_agent::{Config, Effort, End, Event, Format, Secret, Session, Usage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use serde_json::{Value, json};

/// The most requests of one trial.
pub const MAX_REQUESTS: usize = 3;
/// The size the trials are about: below it a warning says the run measured something else.
pub const WANTED: u64 = 61_000;
/// About as many characters as a token of plain text has. The listings have fewer, so the
/// conversation comes out longer than asked rather than shorter.
const CHARS_PER_TOKEN: usize = 4;
/// The longest wait for one turn.
const LIMIT: Duration = Duration::from_secs(900);

pub struct Options {
    pub format: Format,
    pub base_url: String,
    pub key: Secret,
    pub model: String,
    pub effort: Effort,
    pub trials: usize,
    /// About how many tokens of conversation each trial starts with.
    pub tokens: usize,
    pub seed: u64,
}

impl Options {
    /// Reads the command line; `variable` looks a variable up, for the key.
    pub fn parse(
        args: impl Iterator<Item = String>,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<Options, String> {
        // Other text at every run, so that one run's cache does not serve the next.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64 & 0xffff_ffff);
        let mut o = Options {
            format: Format::OpenAi,
            base_url: String::new(),
            key: Secret::new(""),
            model: String::new(),
            effort: Effort::Low,
            trials: 3,
            tokens: 66_000,
            seed,
        };
        let mut args = args;
        while let Some(flag) = args.next() {
            let value = args.next().ok_or_else(|| format!("{flag} needs a value."))?;
            let number = || value.parse::<u64>().map_err(|_| format!("{flag} {value}: not a number."));
            match flag.as_str() {
                "--base-url" => o.base_url = value,
                "--model" => o.model = value,
                "--key-env" => {
                    let key = variable(&value).filter(|k| !k.trim().is_empty());
                    o.key = Secret::new(key.ok_or_else(|| format!("The variable {value} is not set."))?.trim());
                }
                "--format" => {
                    o.format = match value.as_str() {
                        "openai" => Format::OpenAi,
                        "anthropic" => Format::Anthropic,
                        "responses" => Format::Responses,
                        _ => return Err(format!("--format {value}: openai, anthropic or responses.")),
                    }
                }
                "--effort" => o.effort = Effort::from_wire(&value).ok_or_else(|| format!("--effort {value}?"))?,
                "--trials" => o.trials = number()?.clamp(1, 10) as usize,
                "--tokens" => o.tokens = number()?.clamp(1_000, 500_000) as usize,
                "--seed" => o.seed = number()?,
                _ => return Err(format!("{flag} is not a flag of this tool.")),
            }
        }
        if o.base_url.is_empty() || o.model.is_empty() {
            return Err("--base-url and --model are required.".into());
        }
        Ok(o)
    }
}

/// One request: what it was for, its counts and its times.
#[derive(Debug, Clone)]
pub struct Row {
    pub trial: usize,
    pub request: usize,
    pub what: &'static str,
    /// `None` when the endpoint gave no count for it.
    pub usage: Option<Usage>,
    /// To the first piece of the answer (text, reasoning or a tool call).
    pub first: Option<Duration>,
    /// To the answer's end.
    pub total: Duration,
}

impl Row {
    fn line(&self) -> String {
        let counts = match &self.usage {
            None => "tokens not reported for this request".to_owned(),
            Some(u) => {
                let cached = match u.cache_read {
                    None => "cached not reported".to_owned(),
                    Some(n) => format!("cached {n} ({:.1}%)", 100.0 * n as f64 / u.input.max(1) as f64),
                };
                let written = u.cache_write.map(|n| format!(", written to the cache {n}")).unwrap_or_default();
                let sum = if u.calls > 1 { format!(" [the sum of {} requests]", u.calls) } else { String::new() };
                format!("input {}: {cached}, uncached {}{written}; output {}{sum}", u.input, u.uncached(), u.output)
            }
        };
        format!(
            "trial {} request {} ({}): {counts}; first token {}, total {}",
            self.trial,
            self.request,
            self.what,
            self.first.map_or("none".into(), seconds),
            seconds(self.total),
        )
    }
}

fn seconds(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

/// Runs the trials, telling `say` each request as it ends. Stops at the first failure.
pub fn run(o: &Options, say: &mut dyn FnMut(&str)) -> (Vec<Row>, Option<String>) {
    let mut rows = Vec::new();
    say(&format!("{:?} format, model {}, {} trials, seed {}", o.format, o.model, o.trials, o.seed));
    let root = root(o);
    let mut failed = None;
    for trial in 1..=o.trials {
        if let Err(why) = one(o, trial, &root.join(format!("trial-{trial}")), &mut rows, say) {
            let key = o.key.expose();
            failed = Some(if key.is_empty() { why } else { why.replace(key, "<key>") });
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    (rows, failed)
}

/// The folder the trials work in, removed at the end.
pub fn root(o: &Options) -> PathBuf {
    std::env::temp_dir().join(format!("cs-cache-trial-{}-{}", std::process::id(), o.seed))
}

fn one(o: &Options, trial: usize, folder: &Path, rows: &mut Vec<Row>, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut words = Words::new(o.seed.wrapping_mul(1_000_003).wrapping_add(trial as u64));
    let code = format!("{}-{}", words.pick(NOUNS), words.below(9_000) + 1_000);
    std::fs::write(folder.join("release-code.txt"), format!("The code of this release is {code}.\n"))
        .map_err(|e| e.to_string())?;
    let mut conversation = history(&mut words, o.tokens * CHARS_PER_TOKEN);
    let id = format!("cache-trial-{}-{trial}", o.seed);
    let mut sent = 0;
    let questions = [
        ("a turn's start", "Read release-code.txt once with the Read tool, then answer with only the code in it."),
        ("the next turn", "Without using a tool, say in one sentence what the first note above is about."),
        ("the turn after", "Without using a tool, say in one sentence what the last note above is about."),
    ];
    for (i, (what, question)) in questions.into_iter().enumerate() {
        if sent == MAX_REQUESTS {
            break;
        }
        // Opened again for each turn, as a tab is when it is closed and opened: the first turn may
        // make two requests, the others one, so the trial never makes more than it may.
        let mut config = config(o, folder);
        config.max_turns = if i == 0 { 2 } else { 1 };
        let (tx, wake) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let told = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = Session::open(id.clone(), config, conversation, told).map_err(|e| e.to_string())?;
        session.send(question);
        let result = turn(&session, &wake, &mut |usage, first, total, again| {
            sent += 1;
            let what = if again { "its tool result" } else { what };
            let row = Row { trial, request: sent, what, usage, first, total };
            say(&row.line());
            if let Some(u) = row.usage.filter(|u| u.calls <= 1 && u.input < WANTED) {
                say(&format!("  note: {} tokens is less than the {WANTED} wanted; raise --tokens", u.input));
            }
            rows.push(row);
        });
        conversation = session.conversation();
        result?;
    }
    Ok(())
}

fn config(o: &Options, folder: &Path) -> Config {
    let mut c = Config::new(o.format, o.base_url.clone(), o.key.clone(), o.model.clone());
    c.effort = o.effort;
    c.cwd = folder.to_path_buf();
    c.claude_home = None;
    c.tools_only = Some(["Read", "Grep", "Glob"].map(str::to_owned).to_vec());
    c.tools_without = vec![claude_switch_agent::subagents::NAME.to_owned()];
    // A tab's own system prompt, without the instruction files of folders above this one.
    let system = prompt::system(&Environment::here(folder));
    let end = [system.find("\n\n# Global instructions"), system.find("\n\n# Project instructions")];
    c.system_prompt = system[..end.into_iter().flatten().min().unwrap_or(system.len())].to_owned();
    c
}

type Ended<'a> = &'a mut dyn FnMut(Option<Usage>, Option<Duration>, Duration, bool);

/// Follows one turn to its end; `ended` hears of each request.
fn turn(session: &Session, wake: &mpsc::Receiver<()>, ended: Ended) -> Result<(), String> {
    let deadline = Instant::now() + LIMIT;
    let mut started: Option<Instant> = None;
    let mut first = None;
    let mut requests = 0;
    loop {
        let _ = wake.recv_timeout(Duration::from_millis(50));
        let events = session.drain();
        let now = Instant::now();
        for e in events {
            let usage = match &e {
                Event::Usage(u) => Some(*u),
                _ => None,
            };
            match &e {
                Event::Calling => (started, first) = (Some(now), None),
                Event::Text { .. } | Event::Reasoning { .. } | Event::ToolCall { .. } => {
                    first = first.or(started.map(|s| now - s))
                }
                // Tried again by itself it would be one request more.
                Event::Retry(_) => {
                    session.stop();
                    return Err("a request failed, and was not tried again".into());
                }
                Event::Idle(End::Failed { message, .. }) => return Err(message.clone()),
                // The answer is whole: with its usage, or, when that was not given, with what follows.
                Event::Usage(_) | Event::ToolResult { .. } | Event::Idle(_) => {
                    if let Some(s) = started.take() {
                        ended(usage, first, now - s, requests > 0);
                        requests += 1;
                    }
                }
                _ => {}
            }
            if matches!(e, Event::Idle(_)) {
                return Ok(());
            }
        }
        if now > deadline {
            session.stop();
            return Err(format!("no end after {} s", LIMIT.as_secs()));
        }
    }
}

/// The median and the worst of the times, for every request and for each place in a trial.
pub fn summary(rows: &[Row]) -> String {
    let mut out = String::from("\nmedian and worst:");
    let mut line = |name: String, rows: Vec<&Row>| {
        if rows.is_empty() {
            return;
        }
        let of = |mut v: Vec<Duration>| {
            v.sort();
            match v.len() {
                0 => "none".to_owned(),
                n => {
                    let median = (v[(n - 1) / 2] + v[n / 2]) / 2;
                    format!("{} / {}", seconds(median), seconds(v[n - 1]))
                }
            }
        };
        let first = of(rows.iter().filter_map(|r| r.first).collect());
        let total = of(rows.iter().map(|r| r.total).collect());
        out.push_str(&format!("\n  {name} ({}): first token {first}, total {total}", rows.len()));
    };
    for n in 1..=MAX_REQUESTS {
        line(format!("request {n}"), rows.iter().filter(|r| r.request == n).collect());
    }
    line("all requests".into(), rows.iter().collect());
    // Summed only over the requests that said: not reported is not none.
    let told: Vec<&Usage> = rows.iter().filter_map(|r| r.usage.as_ref()).filter(|u| u.cache_read.is_some()).collect();
    let input: u64 = told.iter().map(|u| u.input).sum();
    let cached: u64 = told.iter().filter_map(|u| u.cache_read).sum();
    let silent = rows.iter().filter(|r| r.usage.is_none()).count();
    if told.is_empty() {
        out.push_str("\ncached tokens: never reported");
    } else {
        let share = 100.0 * cached as f64 / input.max(1) as f64;
        out.push_str(&format!("\ncached tokens reported: {cached} of {input} input ({share:.1}%)"));
    }
    if silent > 0 {
        out.push_str(&format!("\n{silent} of {} requests came without a count", rows.len()));
    }
    out
}

// ---- the invented conversation ---------------------------------------------------------------

/// A small generator of its own, so that a seed gives the same text everywhere (xorshift).
struct Words(u64);

impl Words {
    /// Spread first (splitmix64), so that seeds next to each other give unlike text.
    fn new(seed: u64) -> Words {
        let z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Words((z ^ (z >> 31)).max(1))
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    fn pick(&mut self, from: &[&'static str]) -> &'static str {
        from[self.below(from.len() as u64) as usize]
    }
}

const NOUNS: &[&str] = &[
    "harbour",
    "ledger",
    "scheduler",
    "invoice",
    "telescope",
    "archive",
    "orchard",
    "beacon",
    "manifest",
    "courier",
    "gallery",
    "reservoir",
    "compass",
    "workshop",
    "registry",
    "timetable",
    "lantern",
    "catalogue",
    "greenhouse",
];
const VERBS: &[&str] =
    &["rejects", "delays", "duplicates", "reorders", "drops", "rounds", "renames", "merges", "forgets", "repeats"];
const THINGS: &[&str] = &[
    "late bookings",
    "empty rows",
    "weekend shifts",
    "partial refunds",
    "old addresses",
    "return trips",
    "shared folders",
    "draft labels",
    "spare parts",
    "night readings",
    "foreign postcodes",
    "split deliveries",
];
const WHEN: &[&str] = &[
    "after a restart",
    "when two people save at once",
    "at the end of the month",
    "if the network is slow",
    "before the first import",
    "once the list is longer than a page",
    "while a backup runs",
];

fn sentence(w: &mut Words) -> String {
    let (a, b) = (w.pick(NOUNS), w.pick(NOUNS));
    let (verb, thing, when, n) = (w.pick(VERBS), w.pick(THINGS), w.pick(WHEN), w.below(900) + 12);
    match w.below(4) {
        0 => format!("The {a} {verb} {thing} {when}, which {n} people noticed in the {b}."),
        1 => format!("I looked at the {a} and the {b}: one of them {verb} {thing} {when}, about {n} times a week."),
        2 => {
            format!("Nobody has changed the {a} since it started to share {thing} with the {b}; it {verb} them {when}.")
        }
        _ => format!("We keep {n} {thing} in the {a} for now, because the {b} {verb} them {when}."),
    }
}

fn paragraph(w: &mut Words, sentences: usize) -> String {
    (0..sentences).map(|_| sentence(w)).collect::<Vec<_>>().join(" ")
}

/// A source file as Read shows one: numbered lines of code and comments.
fn listing(w: &mut Words, lines: usize) -> String {
    let mut out = String::new();
    for n in 1..=lines {
        let (a, b, k) = (w.pick(NOUNS), w.pick(NOUNS), w.below(5_000));
        let line = match w.below(5) {
            0 => format!("// {}", sentence(w)),
            1 => format!("pub fn {a}_{b}(limit: usize) -> Result<Vec<Entry>, Error> {{"),
            2 => format!("    let {a} = self.{b}.entries(limit.min({k}))?;"),
            3 => format!("    if {a}.len() > {k} {{ return Err(Error::TooLong(\"{b}\")); }}"),
            _ => format!("    log::debug!(\"{a}: {{}} of {k} entries from the {b}\", count);"),
        };
        out.push_str(&format!("{n:>6}\t{line}\n"));
    }
    out
}

/// Turns of a user's note, two tool calls with their results and an answer, up to about `chars`.
fn history(w: &mut Words, chars: usize) -> Conversation {
    let mut messages = Vec::new();
    let mut size = 0;
    let mut turn = 0;
    while size < chars {
        turn += 1;
        let file = format!("src/{}_{}.rs", w.pick(NOUNS), w.below(90));
        let note = format!("Note {turn}. {}", paragraph(w, 6));
        let (read, found) = (listing(w, 60), listing(w, 15));
        let plan = paragraph(w, 2);
        let answer = paragraph(w, 8);
        size += note.len() + read.len() + found.len() + plan.len() + answer.len();
        let call = |name: &'static str, input: Value| {
            CallToolRequestParams::new(name).with_arguments(input.as_object().unwrap().clone())
        };
        let result = |text: String| CallToolResult::success(vec![ContentBlock::text(text)]);
        let (one, two) = (format!("call_{turn}a"), format!("call_{turn}b"));
        messages.extend([
            Message::user().with_text(note),
            Message::assistant()
                .with_text(plan)
                .with_tool_request(one.clone(), Ok(call("Read", json!({"file_path": file}))))
                .with_tool_request(two.clone(), Ok(call("Grep", json!({"pattern": "entries", "path": "src"})))),
            Message::user().with_tool_response(one, Ok(result(read))).with_tool_response(two, Ok(result(found))),
            Message::assistant().with_text(answer),
        ]);
    }
    Conversation::new_unvalidated(messages.into_iter().map(Message::with_generated_id_if_missing))
}
