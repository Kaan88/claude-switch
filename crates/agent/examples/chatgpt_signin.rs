//! Checks "Sign in with ChatGPT" against the real OpenAI service (roadmap M4 A9), with the crate's own
//! functions: sign in, the plan's scope, two turns of a native session, what OpenAI caches of a system
//! text sent in two ways, a token refresh, and the sign-in's end. The user presses Allow in the browser.
//!
//! `cargo run -p claude-switch-agent --example chatgpt_signin -- [options]`
//!
//! Options: `--model <id>`, `--cache-only` (only the sign-in, the cache comparison and the sign-out),
//! `--max-input <tokens>` (the comparison's estimated budget, 310000), `--pause <seconds>` (before each
//! of its requests, 5), `--port <n>`, `--localhost`, `--no-browser`.
//!
//! The tokens stay in memory: nothing is saved, and no token, code, verifier or email is printed.
//! The sign-in is always revoked at the end, also after a failed step. Exit code 0: every step ok.
//! (`--issuer` and `--api` point it at a stand-in server, for a test of this program.)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::chatgpt::{self, Grant, Return, Signed};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session, Usage, probe, prompt, runtime};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

/// The user has this long to sign in and press Allow.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(600);
const TURN_LIMIT: Duration = Duration::from_secs(300);
/// Used when the model list cannot be read: the model in OpenAI's own examples.
const FALLBACK_MODEL: &str = "gpt-6.2-sol";
/// Requests of each way to send the system text, at each size.
const CACHE_REQUESTS: usize = 3;
/// Measured on 2026-12-20: 150 lines were about 2600 tokens.
const TOKENS_IN_TEN_LINES: u64 = 173;
/// What the whole comparison is planned to use is just under this.
const MAX_INPUT: u64 = 310_000;
const REQUEST_OVERHEAD: u64 = 100;
const TURN_STATE: &str = "x-codex-turn-state";

type Open = Box<dyn Fn(&str) -> Result<(), String>>;

pub struct Options {
    pub issuer: String,
    pub api: String,
    pub model: Option<String>,
    pub back: Return,
    /// Before each request of the cache comparison.
    pub pause: Duration,
    /// The estimated input token budget.
    pub max_input: u64,
    /// Only the sign-in, the comparison and the sign-out.
    pub cache_only: bool,
    /// Opens the sign-in address in the browser.
    pub open: Open,
}

/// Only local descriptions and selected counts go into the report.
struct Report<'a> {
    out: &'a mut dyn Write,
    failed: usize,
}

impl Report<'_> {
    fn line(&mut self, text: &str) {
        let _ = writeln!(self.out, "{text}");
        let _ = self.out.flush();
    }

    /// One step's line; its value when it went well.
    fn step<T>(&mut self, name: &str, result: Result<(T, String), String>) -> Option<T> {
        match result {
            Ok((value, note)) => {
                self.line(&format!("ok      {name}: {note}"));
                Some(value)
            }
            Err(why) => {
                self.failed += 1;
                self.line(&format!("failed  {name}: {why}"));
                None
            }
        }
    }
}

/// The temporary folder with the small file the model reads; removed when dropped.
struct Folder {
    path: PathBuf,
    word: String,
}

impl Folder {
    fn new() -> Result<Folder, String> {
        // The host id is the crate's own random value: its first part makes a word nobody can guess.
        let id = chatgpt::new_host_id();
        let word = id.trim_start_matches("urn:uuid:").chars().take(8).collect::<String>();
        let path = std::env::temp_dir().join(format!("cs-chatgpt-signin-{}-{word}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| format!("no temporary folder: {e}"))?;
        let folder = Folder { path, word };
        std::fs::write(folder.path.join("note.txt"), format!("The code word is {}.\n", folder.word))
            .map_err(|e| format!("the small file could not be written: {e}"))?;
        Ok(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The app's system prompt for the folder, without the AGENTS.md of the folders above it: the user's
/// own instructions are not this check's to send.
fn system_prompt(folder: &Path) -> String {
    let mut text = prompt::system(&prompt::Environment::here(folder));
    if let Some(at) = text.find("\n\n# Project instructions") {
        text.truncate(at);
    }
    text
}

#[derive(Default)]
struct Turn {
    text: String,
    /// The tools that ran, with whether each failed.
    tools: Vec<(String, bool)>,
    declined: usize,
    usage: Vec<Usage>,
}

impl Turn {
    fn tokens(&self) -> String {
        if self.usage.is_empty() {
            return "no token counts came".into();
        }
        let sum = |f: fn(&Usage) -> u64| self.usage.iter().map(f).sum::<u64>();
        let (input, cached) = (sum(|u| u.input), sum(|u| u.cache_read));
        format!(
            "{} model call(s), input {} cached + {} uncached, output {}",
            self.usage.len(),
            cached,
            input.saturating_sub(cached),
            sum(|u| u.output)
        )
    }
}

/// Sends `text` and waits for the turn's end. Every call that asks (a command, an edit, a fetch) is
/// declined, so only the reading tools ever run.
fn turn(session: &Session, wake: &mpsc::Receiver<()>, text: &str) -> Result<Turn, String> {
    let deadline = Instant::now() + TURN_LIMIT;
    let mut turn = Turn::default();
    let (mut names, mut asks) = (Vec::new(), Vec::new());
    session.send(text);
    loop {
        for event in session.drain() {
            match event {
                Event::Text { text, .. } => turn.text.push_str(&text),
                Event::ToolCall { id, name, .. } => names.push((id, name)),
                Event::ToolResult { id, is_error, .. } => {
                    let name = names.iter().find(|(i, _)| *i == id).map_or("?", |(_, n)| n).to_owned();
                    turn.tools.push((name, is_error));
                }
                Event::Ask { id, .. } => asks.push(id),
                Event::Usage(u) => turn.usage.push(u),
                Event::Idle(End::Done) => return Ok(turn),
                Event::Idle(End::Failed { .. }) => return Err("the model call failed".into()),
                Event::Idle(End::Stopped) => return Err("the turn was stopped".into()),
                Event::Idle(End::TurnLimit) => return Err("the model made too many calls".into()),
                _ => {}
            }
        }
        if session.is_asking() && !session.is_running() {
            for id in asks.drain(..) {
                turn.declined += 1;
                session.answer(&id, Answer::Reject);
            }
        }
        if Instant::now() >= deadline {
            session.stop();
            return Err(format!("no answer within {} seconds", TURN_LIMIT.as_secs()));
        }
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

/// The model a new tab would take: the first one listed.
fn choose_model(config: &mut Config, wanted: Option<&str>, report: &mut Report<'_>) {
    let listed = probe::models(config)
        .map_err(|_| "the model list could not be read".to_owned())
        .and_then(|l| if l.is_empty() { Err("the list is empty".to_owned()) } else { Ok(l) })
        .map(|l| {
            let note = format!("{} listed", l.len());
            (l, note)
        });
    let listed = report.step("model list", listed).unwrap_or_default();
    config.model = match (wanted, listed.first()) {
        (Some(m), _) => m.to_owned(),
        (None, Some(first)) => first.id.clone(),
        (None, None) => FALLBACK_MODEL.to_owned(),
    };
    config.context_window = listed.iter().find(|m| m.id == config.model).and_then(|m| m.window);
    config.subagent_models = listed.into_iter().map(|m| m.id).filter(|m| *m != config.model).collect();
}

/// Steps c and d: two turns in one session.
fn turns(config: &Config, report: &mut Report<'_>) {
    const FIRST: &str = "first turn with a tool";
    const SECOND: &str = "second turn, same session";
    let opened = Folder::new().and_then(|folder| {
        let mut config = config.clone();
        config.system_prompt = system_prompt(&folder.path);
        config.cwd = folder.path.clone();
        // The tools' texts are the app's; the user's own agents and skills stay out of it.
        config.claude_home = None;
        config.max_turns = 8;
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = Session::open("chatgpt-signin-check", config, Conversation::empty(), wake)
            .map_err(|_| "the session did not open".to_owned())?;
        Ok((folder, session, rx))
    });
    let (folder, session, rx) = match opened {
        Ok(o) => o,
        Err(why) => {
            report.step::<()>(FIRST, Err(why));
            return;
        }
    };
    let first = turn(
        &session,
        &rx,
        "Read the file note.txt in the working folder with the Read tool. Then answer with only the code word it names.",
    )
    .and_then(|t| {
        if !t.tools.iter().any(|(name, failed)| name == "Read" && !failed) {
            return Err(format!("the model answered without reading the file ({})", t.tokens()));
        }
        if !t.text.contains(&folder.word) {
            return Err(format!("the file was read but its word is not in the answer ({})", t.tokens()));
        }
        let declined = if t.declined > 0 { format!(", {} other call(s) declined", t.declined) } else { String::new() };
        let note = format!("Read ran and the answer is right{declined}; {}", t.tokens());
        Ok(((), note))
    });
    if report.step(FIRST, first).is_none() {
        report.line(&format!("skipped {SECOND}: the first turn failed"));
        return;
    }
    let second =
        turn(&session, &rx, "Which code word was it? Answer with only the word, without a tool.").and_then(|t| {
            if t.text.contains(&folder.word) {
                Ok(((), format!("the answer is right; {}", t.tokens())))
            } else {
                Err(format!("the model did not remember the word ({})", t.tokens()))
            }
        });
    report.step(SECOND, second);
}

/// Why a direct request gave no counts.
enum NoCounts {
    /// OpenAI turned this form of request down: an answer to the question.
    Refused(String),
    /// Anything else (the network, the plan's limit, the server).
    Other(String),
}

/// One request's token counts.
struct Counts {
    input: u64,
    cached: u64,
    output: u64,
    /// The routing token Codex sends back with a turn's later requests, when one came.
    turn_state: Option<String>,
}

/// One streamed request with the signed-in token. Remote text stays out of the report.
fn direct(api: &str, signed: &Signed, body: &Value, headers: &[(&str, String)]) -> Result<Counts, NoCounts> {
    runtime::install_crypto();
    runtime::get().block_on(async {
        let other = |_| NoCounts::Other("the model endpoint could not be reached".into());
        let token = signed.access().await.map_err(|_| NoCounts::Other("no access token was available".into()))?;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(120)).build().map_err(other)?;
        let mut request = client.post(format!("{}/responses", api.trim_end_matches('/'))).bearer_auth(token).json(body);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = request.send().await.map_err(other)?;
        let status = response.status();
        let turn_state = response.headers().get(TURN_STATE).and_then(|v| v.to_str().ok()).map(str::to_owned);
        if !status.is_success() {
            let what = format!("HTTP {}", status.as_u16());
            return Err(if matches!(status.as_u16(), 400 | 422) {
                NoCounts::Refused(what)
            } else {
                NoCounts::Other(what)
            });
        }
        let text = response.text().await.map_err(other)?;
        let events = text.lines().filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:")?.trim()).ok());
        for e in events {
            match e["type"].as_str() {
                Some("response.completed") => {
                    let u = &e["response"]["usage"];
                    let Some(input) = u["input_tokens"].as_u64() else {
                        return Err(NoCounts::Other("the answer held no token counts".into()));
                    };
                    return Ok(Counts {
                        input,
                        cached: u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
                        output: u["output_tokens"].as_u64().unwrap_or(0),
                        turn_state,
                    });
                }
                Some("response.failed" | "error") => return Err(NoCounts::Other("the model call failed".into())),
                _ => {}
            }
        }
        Err(NoCounts::Other("the answer ended early".into()))
    })
}

/// How the long system text is sent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// As `instructions`, as provider.rs does.
    Instructions,
    /// As a developer message at the start of `input`.
    Developer,
    /// The developer message with what else the open-source Codex client sends that could matter to
    /// a cache: its session headers, its routing token sent back, `include` and typed content.
    /// Nothing that would name Codex as the caller.
    LikeCodex,
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Way::Instructions => "instructions",
            Way::Developer => "developer message",
            Way::LikeCodex => "developer message, as Codex sends it",
        }
    }
}

/// What the comparison sends, in order: the system text's size in tokens and the way. Which way goes
/// first changes from size to size.
const PLAN: [(u64, Way); 7] = [
    (2_600, Way::Instructions),
    (2_600, Way::Developer),
    (14_000, Way::Developer),
    (14_000, Way::Instructions),
    (14_000, Way::LikeCodex),
    (26_000, Way::Instructions),
    (26_000, Way::Developer),
];

/// Harmless filler of about `tokens` tokens. Every line has numbers of at most three digits, so
/// that the lines stay the same length.
fn filler(tokens: u64) -> String {
    let mut text = format!("Reference sheet {}.\n", chatgpt::new_host_id());
    for n in 1..=tokens * 10 / TOKENS_IN_TEN_LINES {
        let (entry, shelf, boxes) = (n % 1000, n * 7 % 1000, n * 3 % 1000);
        text.push_str(&format!("Entry {entry}: shelf {shelf} holds {boxes} plain boxes and one empty tray.\n"));
    }
    text.push_str("Answer every question with the single word OK.");
    text
}

/// The requests of one way at one size: a short conversation that grows, as a turn's steps do, under
/// one `prompt_cache_key` and a text of its own, so that nothing is shared with another way. The
/// second value is whether the later requests read most of the text from the cache; none when they
/// did not all answer.
fn cache_run(
    config: &Config,
    signed: &Signed,
    (size, way): (u64, Way),
    pause: Duration,
    budget: u64,
    report: &mut Report<'_>,
) -> (u64, Option<bool>, bool) {
    let (system, key) = (filler(size), chatgpt::new_host_id());
    let message = |role: &str, text: &str| match way {
        Way::LikeCodex => {
            let content = if role == "assistant" {
                json!({"type": "output_text", "text": text, "annotations": []})
            } else {
                json!({"type": "input_text", "text": text})
            };
            json!({"type": "message", "role": role, "content": [content]})
        }
        _ => json!({"role": role, "content": text}),
    };
    let mut input = Vec::new();
    if way != Way::Instructions {
        input.push(message("developer", &system));
    }
    let mut headers = Vec::new();
    if way == Way::LikeCodex {
        headers.extend(["session-id", "thread-id", "x-client-request-id"].map(|h| (h, key.clone())));
    }
    let (mut spent, mut hits) = (0_u64, 0);
    for n in 1..=CACHE_REQUESTS {
        if budget.saturating_sub(spent) < size + REQUEST_OVERHEAD {
            report.line("skipped the rest of this case because of the input budget");
            return (spent, None, true);
        }
        std::thread::sleep(pause);
        input.push(message("user", &format!("Question {n}: ready?")));
        let mut body = json!({"model": config.model, "store": false, "stream": true, "input": input,
                              "prompt_cache_key": key, "reasoning": {"effort": "low"}});
        match way {
            Way::Instructions => body["instructions"] = json!(system),
            Way::Developer => {}
            Way::LikeCodex => {
                body["include"] = json!(["reasoning.encrypted_content"]);
                body["tool_choice"] = json!("auto");
            }
        }
        let step = format!("cache, {size} tokens, {}, request {n}", way.name());
        match direct(&config.base_url, signed, &body, &headers) {
            Ok(c) => {
                spent = spent.saturating_add(c.input);
                if n > 1 && c.cached >= size / 2 {
                    hits += 1;
                }
                let mut note = format!("input {}, cached {}, output {}", c.input, c.cached, c.output);
                if way == Way::LikeCodex && !headers.iter().any(|(h, _)| *h == TURN_STATE) {
                    note.push_str(if c.turn_state.is_some() { ", a routing token came" } else { ", no routing token" });
                    headers.extend(c.turn_state.map(|t| (TURN_STATE, t)));
                }
                report.step(&step, Ok(((), note)));
            }
            Err(NoCounts::Refused(why)) => {
                report.line(&format!("result  {step}: refused ({why})"));
                return (spent, None, true);
            }
            Err(NoCounts::Other(why)) => {
                report.step::<()>(&step, Err(why));
                return (spent, None, false);
            }
        }
        input.push(message("assistant", "OK"));
    }
    (spent, Some(hits > 0), true)
}

/// What OpenAI caches of a long system text, by size and by the way it is sent.
fn cache_comparison(config: &Config, signed: &Signed, options: &Options, report: &mut Report<'_>) -> Vec<String> {
    report.line(&format!(
        "        Cache comparison: {} requests of each kind, {} s before each, estimated budget {} input tokens",
        CACHE_REQUESTS,
        options.pause.as_secs(),
        options.max_input
    ));
    let mut spent = 0;
    let mut results = Vec::new();
    for (size, way) in PLAN {
        if (size + REQUEST_OVERHEAD) * CACHE_REQUESTS as u64 > options.max_input.saturating_sub(spent) {
            report.line(&format!(
                "skipped cache, {size} tokens, {}: it would go over the limit ({spent} used)",
                way.name()
            ));
            continue;
        }
        let (used, cached, usage_known) =
            cache_run(config, signed, (size, way), options.pause, options.max_input - spent, report);
        spent = spent.saturating_add(used);
        results.push((size, way, cached));
        if !usage_known {
            report.line("stopped the comparison because the last request gave no usage");
            break;
        }
    }
    report.line(&format!("        {spent} input tokens reported for the comparison"));
    verdict(&results)
}

/// The comparison in plain words: where each way was cached, then which of the cases holds.
fn verdict(results: &[(u64, Way, Option<bool>)]) -> Vec<String> {
    let sizes = |way: Way, cached: Option<bool>| {
        results.iter().filter(|(_, w, c)| *w == way && *c == cached).map(|(s, ..)| *s).collect::<Vec<_>>()
    };
    let list = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
    let mut lines = Vec::new();
    for way in [Way::Instructions, Way::Developer, Way::LikeCodex] {
        let parts: Vec<String> =
            [("cached at", Some(true)), ("not cached at", Some(false)), ("no full answer at", None)]
                .into_iter()
                .map(|(word, c)| (word, sizes(way, c)))
                .filter(|(_, v)| !v.is_empty())
                .map(|(word, v)| format!("{word} {} tokens", list(&v)))
                .collect();
        if !parts.is_empty() {
            lines.push(format!("{}: {}", way.name(), parts.join("; ")));
        }
    }
    // Only sizes both ways answered at are compared.
    let of = |way: Way, size: u64| results.iter().find(|(s, w, _)| *s == size && *w == way).and_then(|(.., c)| *c);
    let both: Vec<(bool, bool)> = PLAN
        .iter()
        .filter(|(_, w)| *w == Way::Developer)
        .filter_map(|(s, _)| Some((of(Way::Instructions, *s)?, of(Way::Developer, *s)?)))
        .collect();
    let instructions = both.iter().any(|(i, _)| *i);
    let developer = both.iter().any(|(_, d)| *d);
    let mut conclusion = if both.is_empty() {
        "NO CONCLUSION: at no size did both ways answer".to_owned()
    } else if both.iter().all(|(i, d)| i == d) && developer {
        "CONCLUSION: instructions are cached as well as a developer message".to_owned()
    } else if developer && !instructions {
        "CONCLUSION: only the developer message is cached".to_owned()
    } else if !developer && !instructions {
        "CONCLUSION: neither form read half the prompt from cache at the sizes compared".to_owned()
    } else {
        "CONCLUSION: mixed, see the sizes above".to_owned()
    };
    if of(Way::Developer, 14_000) == Some(false) && of(Way::LikeCodex, 14_000) == Some(true) {
        conclusion.push_str(". At 14,000 tokens the Codex variant read at least half the prompt from cache");
    }
    lines.push(conclusion);
    lines
}

/// Step e: a forced refresh, then a short request with the new token.
fn renew(config: &Config, signed: &Signed, newest: &Mutex<Grant>, report: &mut Report<'_>) {
    const REQUEST: &str = "request with the new token";
    let before = newest.lock().unwrap().clone();
    let forced = runtime::get().block_on(signed.force()).map_err(|_| "the refresh failed".to_owned()).and_then(|()| {
        let now = newest.lock().unwrap();
        if now.access == before.access {
            return Err("the same access token came back".into());
        }
        let rotated = if now.refresh == before.refresh { "kept" } else { "replaced" };
        Ok(((), format!("a new access token came, the refresh token was {rotated}")))
    });
    if report.step("token refresh", forced).is_none() {
        report.line(&format!("skipped {REQUEST}: there is none"));
        return;
    }
    report.step(
        REQUEST,
        probe::test(config)
            .map(|_| ((), "answered".to_owned()))
            .map_err(|_| "the request with the new token failed".to_owned()),
    );
}

fn revoke(url: &str, grant: &Grant) -> Result<((), String), String> {
    for attempt in 0..3 {
        if chatgpt::revoke(url, grant).is_ok() {
            return Ok(((), "OpenAI ended the sign-in".into()));
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    Err("revocation failed after three attempts".into())
}

/// End the sign-in and check that the revoked token cannot refresh.
fn end(endpoints: &chatgpt::Endpoints, revoke_url: &str, newest: &Mutex<Grant>, report: &mut Report<'_>) {
    let grant = newest.lock().unwrap().clone();
    let disconnect = "        Disconnect Claude Switch yourself in ChatGPT's settings.";
    if report.step("sign-out (revoke)", revoke(revoke_url, &grant)).is_none() {
        report.line(disconnect);
        return;
    }
    let dead = match chatgpt::refresh(&endpoints.token, &grant) {
        Ok(new) => {
            if report.step("revoke the replacement token", revoke(revoke_url, &new)).is_none() {
                report.line(disconnect);
            }
            Err("the revoked refresh token still gave a new token".to_owned())
        }
        Err(why) if why.starts_with("OpenAI's sign-in answered 400 ") => Ok(((), "the refresh was refused".into())),
        Err(_) => Err("the server did not confirm that the refresh token was refused".into()),
    };
    report.step("refresh after the sign-out", dead);
}

/// Runs every step and returns the number that failed.
pub fn run(options: &Options, out: &mut dyn Write) -> usize {
    let mut report = Report { out, failed: 0 };
    let endpoints = chatgpt::discover(&options.issuer)
        .map_err(|_| "the sign-in endpoints could not be read".to_owned())
        .and_then(|e| {
            let revoke_url = e.revoke.clone().ok_or("the sign-in server gave no revocation address")?;
            Ok(((e, revoke_url), "found the sign-in and revocation endpoints".into()))
        });
    let Some((endpoints, revoke_url)) = report.step("discovery", endpoints) else { return report.failed };

    let started = chatgpt::begin_at(&endpoints, None, &chatgpt::new_host_id(), options.back)
        .map(|p| (p, "waiting for the browser on loopback".into()))
        .map_err(|_| "the sign-in listener could not start".into());
    let Some(pending) = report.step("listener", started) else { return report.failed };
    let manual_link = if (options.open)(pending.url()).is_ok() {
        report.line("        Sign in and press Allow in the browser.");
        None
    } else {
        let file = SignInFile::new(pending.url()).map(|file| {
            let note = format!("copy the address from {} into the browser and press Allow", file.0.display());
            (file, note)
        });
        let Some(file) = report.step("manual sign-in", file) else { return report.failed };
        Some(file)
    };
    let grant = pending
        .finish(SIGN_IN_LIMIT)
        .map(|g| (g, "the browser came back and the code was exchanged".into()))
        .map_err(|_| "the callback or code exchange failed".to_owned());
    drop(manual_link);
    let Some(grant) = report.step("sign-in", grant) else {
        report.line("        If the browser showed an error about the address, try --port 1455.");
        return report.failed;
    };

    let newest = Arc::new(Mutex::new(grant.clone()));
    let keep = newest.clone();
    let signed = Signed::new(grant.clone(), endpoints.token.clone(), move |g| {
        *keep.lock().unwrap() = g.clone();
    });
    let steps = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        report.line("        Leave this running until it signs out.");
        let plan = if grant.uses_plan() {
            Ok(((), "the ChatGPT plan scope was granted".to_owned()))
        } else {
            Err("the ChatGPT plan scope was missing".to_owned())
        };
        if report.step("plan scope", plan).is_none() {
            return Vec::new();
        }
        let mut config = Config::new(Format::Responses, options.api.clone(), Secret::new(""), "");
        config.signed = Some(signed.clone());
        if let (true, Some(model)) = (options.cache_only, &options.model) {
            config.model.clone_from(model);
        } else {
            choose_model(&mut config, options.model.as_deref(), &mut report);
        }
        if !options.cache_only {
            turns(&config, &mut report);
        }
        let conclusion = cache_comparison(&config, &signed, options, &mut report);
        if !options.cache_only {
            renew(&config, &signed, &newest, &mut report);
        }
        conclusion
    }));
    signed.end();
    end(&endpoints, &revoke_url, &newest, &mut report);
    if steps.is_err() {
        report.failed += 1;
        report.line("failed  the program broke during a check");
    }
    let failed = report.failed;
    report.line(&if failed == 0 { "All steps ok.".to_owned() } else { format!("{failed} step(s) failed.") });
    for line in steps.unwrap_or_default() {
        report.line(&format!("result  {line}"));
    }
    failed
}

/// Keep the manual authorization link out of stdout and remove it after the callback.
struct SignInFile(PathBuf);

impl SignInFile {
    fn new(url: &str) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("claude-switch-sign-in-{}.txt", uuid::Uuid::new_v4()));
        let mut file = std::fs::File::create_new(&path).map_err(|_| "could not create the link file".to_owned())?;
        let link = Self(path);
        let result = writeln!(file, "{url}").map_err(|_| "could not write the link file".to_owned());
        drop(file);
        result.map(|()| link)
    }
}

impl Drop for SignInFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn open_browser(url: &str) -> Result<(), String> {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32.exe", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    std::process::Command::new(program).args(args).arg(url).spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn options(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut o = Options {
        issuer: chatgpt::ISSUER.to_owned(),
        api: chatgpt::API.to_owned(),
        model: None,
        back: Return::default(),
        pause: Duration::from_secs(5),
        max_input: MAX_INPUT,
        cache_only: false,
        open: Box::new(open_browser),
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--model" => o.model = Some(value()?),
            "--port" => o.back.port = value()?.parse().map_err(|_| "--port needs a number from 1 to 65535")?,
            "--cache-only" => o.cache_only = true,
            "--max-input" => o.max_input = value()?.parse().map_err(|_| "--max-input needs a number of tokens")?,
            "--pause" => {
                o.pause = Duration::from_secs(value()?.parse().map_err(|_| "--pause needs a number of seconds")?)
            }
            "--localhost" => o.back.localhost = true,
            "--no-browser" => o.open = Box::new(|_| Err("browser not requested".into())),
            "--issuer" => o.issuer = value()?,
            "--api" => o.api = value()?,
            _ => return Err("unknown option".into()),
        }
    }
    if (o.issuer == chatgpt::ISSUER) != (o.api == chatgpt::API) {
        return Err("--issuer and --api go together".into());
    }
    Ok(o)
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let code = match options(std::env::args().skip(1)) {
        Ok(o) => i32::from(run(&o, &mut std::io::stdout()) > 0),
        Err(why) => {
            eprintln!(
                "{why}\nusage: chatgpt_signin [--model <id>] [--cache-only] [--max-input <tokens>] [--pause <seconds>] \
                 [--port <n>] [--localhost] [--no-browser]"
            );
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
#[test]
fn cache_flags_are_read_from_the_command_line() {
    let args = ["--cache-only", "--max-input", "10000", "--pause", "2"];
    let options = options(args.into_iter().map(str::to_owned)).unwrap();
    assert!(options.cache_only);
    assert_eq!(options.max_input, 10_000);
    assert_eq!(options.pause, Duration::from_secs(2));
}
