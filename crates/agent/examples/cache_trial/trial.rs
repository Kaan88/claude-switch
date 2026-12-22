//! The trials of `cache_trial`, apart from its command line so that a test can run them against
//! the scripted server.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::prompt::{self, Environment};
use claude_switch_agent::{Config, Effort, End, Event, Format, RequestGuard, Secret, Session, Usage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use serde_json::{Value, json};

/// The most requests of one trial.
pub const MAX_REQUESTS: usize = 3;
/// The most trials of a run, of [`MAX_REQUESTS`] each: a run sends at most nine requests.
pub const MAX_TRIALS: usize = 3;
/// The budget for reported input and estimated input of requests without a count.
pub const MAX_INPUT: u64 = 600_000;
/// The size the trials are about: below it a warning says the run measured something else.
pub const WANTED: u64 = 60_000;
const FIRST_BYTES_PER_TOKEN: u64 = 2;
const PROSE_BYTES_PER_TOKEN: usize = 5;
// Allow for tools and other fields outside the measured message content and prompt.
const REQUEST_OVERHEAD_BYTES: usize = 8_192;
const MARGIN_PERCENT: u64 = 15;
/// The longest wait for one turn.
const LIMIT: Duration = Duration::from_secs(900);

pub struct Options {
    pub format: Format,
    pub base_url: String,
    pub key: Secret,
    pub model: String,
    pub effort: Effort,
    pub trials: usize,
    /// The planned number of input tokens per request.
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
            trials: MAX_TRIALS,
            tokens: WANTED as usize,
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
                // Not more however it is asked: more trials would be more requests than a run may send.
                "--trials" => {
                    let n = number()?;
                    if !(1..=MAX_TRIALS as u64).contains(&n) {
                        return Err(format!("--trials {value}: 1 to {MAX_TRIALS}."));
                    }
                    o.trials = n as usize;
                }
                "--tokens" => {
                    let n = number()?;
                    if !(1_000..=MAX_INPUT).contains(&n) {
                        return Err(format!("--tokens must be between 1000 and {MAX_INPUT}."));
                    }
                    o.tokens = n as usize;
                }
                "--seed" => o.seed = number()?,
                _ => return Err(format!("{flag} is not a flag of this tool.")),
            }
        }
        if o.base_url.is_empty() || o.model.is_empty() {
            return Err("--base-url and --model are required.".into());
        }
        o.check_plan()?;
        Ok(o)
    }

    fn check_plan(&self) -> Result<(), String> {
        let tokens = self.tokens as u64;
        let plan = tokens * (self.trials * MAX_REQUESTS) as u64;
        // A reported count replaces its estimate, so only the next request needs the margin.
        if plan + (tokens * MARGIN_PERCENT).div_ceil(100) > MAX_INPUT {
            return Err(format!(
                "--tokens plan of {plan} input tokens plus the next request's margin would pass {MAX_INPUT}."
            ));
        }
        Ok(())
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
    if let Err(why) = o.check_plan() {
        return (rows, Some(why));
    }
    say("Input budget: 600000 tokens, using reported input and estimates for requests without usage.");
    say("First request: one token per two measured bytes. Later requests: last measured rate plus 15%.");
    say(&format!("{:?} format, model {}, {} trials, seed {}", o.format, o.model, o.trials, o.seed));
    let root = root(o);
    let spent = Arc::new(Mutex::new(Spent::default()));
    let mut failed = None;
    for trial in 1..=o.trials {
        if let Err(why) = one(o, trial, &root.join(format!("trial-{trial}")), &spent, &mut rows, say) {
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

/// The bytes a request carries of `conversation`: the content of each message, as the wire
/// has it, without the ids and notes Switch keeps to itself.
fn carried(conversation: &Conversation) -> usize {
    conversation.messages().iter().map(|m| serde_json::to_string(&m.content).map_or(0, |c| c.len())).sum()
}

/// What a run sent. The provider's client asks of it before every request, oi-kit's own new tries
/// of a failed one included, and a request beyond a limit is refused: nothing goes out for it.
#[derive(Default)]
struct Spent {
    /// The requests of the trial running, and of the whole run.
    trial: usize,
    all: usize,
    /// Reported input plus reservations for attempts without reported input.
    input: u64,
    bytes: u64,
    /// The measured bytes and reported tokens of the last counted request.
    measured: Option<(u64, u64)>,
    latest_reservation: Option<u64>,
    /// Why the last request was refused.
    refused: Option<String>,
}

impl Spent {
    /// A request is about to be made: counted, or refused with the reason.
    fn ask(&mut self) -> Result<(), String> {
        let too_many = if self.trial >= MAX_REQUESTS {
            Some(format!("a trial makes at most {MAX_REQUESTS} requests"))
        } else if self.all >= MAX_TRIALS * MAX_REQUESTS {
            Some(format!("a run makes at most {} requests", MAX_TRIALS * MAX_REQUESTS))
        } else {
            None
        };
        let reserve = self.measured.map_or_else(
            || self.bytes.div_ceil(FIRST_BYTES_PER_TOKEN),
            |(bytes, tokens)| {
                (u128::from(self.bytes) * u128::from(tokens) * u128::from(100 + MARGIN_PERCENT))
                    .div_ceil(u128::from(bytes) * 100)
                    .min(u128::from(u64::MAX)) as u64
            },
        );
        let too_much = (self.input.saturating_add(reserve) > MAX_INPUT).then(|| {
            format!(
                "{} input tokens accounted for, and the next request's estimate of {reserve} would pass {MAX_INPUT}",
                self.input,
            )
        });
        match too_many.or(too_much) {
            Some(why) => {
                self.refused = Some(why.clone());
                Err(why)
            }
            None => {
                self.trial += 1;
                self.all += 1;
                self.input += reserve;
                self.latest_reservation = Some(reserve);
                Ok(())
            }
        }
    }

    /// Replace the last attempt's reservation. Earlier retries have unknown usage, so their
    /// reservations stay charged to the budget.
    fn counted(&mut self, u: &Usage) {
        if u.input > 0
            && let Some(reserved) = self.latest_reservation.take()
        {
            self.input = (self.input - reserved).saturating_add(u.input);
            self.measured = Some((self.bytes, u.input));
        }
    }
}

fn one(
    o: &Options,
    trial: usize,
    folder: &Path,
    spent: &Arc<Mutex<Spent>>,
    rows: &mut Vec<Row>,
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    spent.lock().unwrap().trial = 0;
    let mut words = Words::new(o.seed.wrapping_mul(1_000_003).wrapping_add(trial as u64));
    let mut conversation = history(&mut words, o.tokens * PROSE_BYTES_PER_TOKEN);
    let id = format!("cache-trial-{}-{trial}", o.seed);
    let questions = [
        ("a turn's start", "Without using a tool, say in one sentence what the first note above is about."),
        ("the next turn", "Without using a tool, say in one sentence what the last note above is about."),
        ("the turn after", "Without using a tool, say in one sentence what the note before the last is about."),
    ];
    for (request, (what, question)) in questions.into_iter().enumerate() {
        // Opened again for each turn, as a tab is when it is closed and opened, and one request
        // each: the provider's client refuses what goes beyond, tries again included.
        let config = config(o, folder, spent);
        spent.lock().unwrap().bytes =
            (carried(&conversation) + config.system_prompt.len() + question.len() + REQUEST_OVERHEAD_BYTES) as u64;
        let (tx, wake) = mpsc::channel();
        let tx = Mutex::new(tx);
        let told = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = Session::open(id.clone(), config, conversation, told).map_err(|e| e.to_string())?;
        session.send(question);
        let result = turn(&session, &wake, spent, &mut |usage, first, total, again| {
            let what = if again { "its tool result" } else { what };
            let row = Row { trial, request: request + 1, what, usage, first, total };
            say(&row.line());
            if let Some(u) = row.usage.filter(|u| u.calls <= 1 && u.input < WANTED) {
                say(&format!("  note: {} tokens is less than the {WANTED} wanted", u.input));
            }
            rows.push(row);
        });
        conversation = session.conversation();
        result?;
        if rows.last().and_then(|row| row.usage).is_none_or(|usage| usage.input == 0) {
            return Err("the endpoint reported no input tokens for the last request".into());
        }
        if spent.lock().unwrap().input > MAX_INPUT {
            return Err(format!("reported input and outstanding estimates passed the {MAX_INPUT} token budget"));
        }
    }
    Ok(())
}

fn config(o: &Options, folder: &Path, spent: &Arc<Mutex<Spent>>) -> Config {
    let mut c = Config::new(o.format, o.base_url.clone(), o.key.clone(), o.model.clone());
    c.effort = Some(o.effort);
    c.cwd = folder.to_path_buf();
    c.claude_home = None;
    // One model call a turn: a call for a tool ends the trial below, whatever the model goes on to.
    c.max_turns = 1;
    // Offered, as a tab's are, so the start of a request is a tab's. None runs: a call could read
    // any file of this computer, by an absolute path or `..`.
    c.tools_only = Some(["Read", "Grep", "Glob"].map(str::to_owned).to_vec());
    c.tools_without = vec![claude_switch_agent::subagents::NAME.to_owned()];
    c.refuse_tools = true;
    // Asked of the run's limits before every request, at the client where oi-kit tries a failed
    // one again by itself.
    let asking = spent.clone();
    c.request_guard = Some(RequestGuard(Arc::new(move || asking.lock().unwrap().ask().map_err(anyhow::Error::msg))));
    // A tab's own system prompt, without the instruction files of folders above this one.
    let system = prompt::system(&Environment::here(folder));
    let end = [system.find("\n\n# Global instructions"), system.find("\n\n# Project instructions")];
    c.system_prompt = system[..end.into_iter().flatten().min().unwrap_or(system.len())].to_owned();
    c
}

type Ended<'a> = &'a mut dyn FnMut(Option<Usage>, Option<Duration>, Duration, bool);

/// Follows one turn to its end; `ended` hears of each request.
fn turn(session: &Session, wake: &mpsc::Receiver<()>, spent: &Arc<Mutex<Spent>>, ended: Ended) -> Result<(), String> {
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
            if let Some(u) = usage {
                spent.lock().unwrap().counted(&u);
            }
            match &e {
                Event::Calling => (started, first) = (Some(now), None),
                // No tool runs in a trial: the call was refused before anything happened, and the
                // trial ends with what was measured to here.
                Event::ToolCall { name, .. } => {
                    session.stop();
                    return Err(format!(
                        "the model called {name}. No tool runs in a trial, so it ended at this request."
                    ));
                }
                Event::Text { .. } | Event::Reasoning { .. } => first = first.or(started.map(|s| now - s)),
                // Tried again by itself it would be one request more.
                Event::Retry(_) => {
                    session.stop();
                    return Err("a request failed, and was not tried again".into());
                }
                Event::Idle(End::Failed { message, .. }) => {
                    return Err(spent.lock().unwrap().refused.clone().unwrap_or_else(|| message.clone()));
                }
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
        // A request the limits refused. oi-kit would try it again by itself, each refused the same
        // way; nothing more goes out, so the trial ends now.
        if let Some(why) = spent.lock().unwrap().refused.clone() {
            session.stop();
            return Err(why);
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

/// Turns of a user's note, two tool calls with their results and an answer, up to about `chars`.
fn history(w: &mut Words, chars: usize) -> Conversation {
    let mut messages = Vec::new();
    let mut size = 0;
    let mut turn = 0;
    while size < chars {
        turn += 1;
        let file = format!("src/{}_{}.rs", w.pick(NOUNS), w.below(90));
        let note = format!("Note {turn}. {}", paragraph(w, 6));
        let (read, found) = (paragraph(w, 60), paragraph(w, 15));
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
