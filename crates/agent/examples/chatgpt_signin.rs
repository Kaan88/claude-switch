//! Checks "Sign in with ChatGPT" against the real OpenAI service (roadmap M4 A9), with the crate's own
//! functions: sign in, the plan's scope, two turns of a native session, what OpenAI caches of a system
//! text sent in two ways, a token refresh, and the sign-in's end. The user presses Allow in the browser.
//!
//! `cargo run -p claude-switch-agent --example chatgpt_signin -- [options]`
//!
//! Options: `--model <id>`, `--cache-only` (only the sign-in, the cache comparison and the sign-out),
//! `--max-input <tokens>` (the shared inference input budget, 310000), `--pause <seconds>` (before each
//! of its requests, 5), `--port <n>`, `--localhost`, `--no-browser`.
//!
//! The tokens stay in memory: nothing is saved, and no token, code, verifier or email is printed.
//! The sign-in is always revoked at the end, also after a failed step. Exit code 0: every step ok.
//! (`--issuer` and `--api` point it at a stand-in server, for a test of this program.)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::chatgpt::{self, Grant, InputBudget, Return, Signed};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session, Usage, probe, prompt, runtime};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

#[path = "chatgpt_signin/control.rs"]
mod control;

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
        let (input, cached) = (sum(|u| u.input), sum(|u| u.cache_read.unwrap_or(0)));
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
fn turn(
    session: &Session,
    wake: &mpsc::Receiver<()>,
    text: &str,
    cancelled: &impl Fn() -> bool,
) -> Result<Turn, String> {
    let deadline = Instant::now() + TURN_LIMIT;
    let mut turn = Turn::default();
    let (mut names, mut asks) = (Vec::new(), Vec::new());
    if cancelled() {
        return Err("interrupted".into());
    }
    session.send(text);
    loop {
        if cancelled() {
            session.stop();
            return Err("interrupted".into());
        }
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
fn choose_model(config: &mut Config, wanted: Option<&str>, report: &mut Report<'_>, cancelled: &impl Fn() -> bool) {
    let listed = runtime::get()
        .block_on(async {
            tokio::select! {
                biased;
                () = control::wait(cancelled) => Err("interrupted".into()),
                result = probe::models_async(config) => result,
            }
        })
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
fn turns(config: &Config, report: &mut Report<'_>, cancelled: &impl Fn() -> bool) {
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
        cancelled,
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
    let second = turn(&session, &rx, "Which code word was it? Answer with only the word, without a tool.", cancelled)
        .and_then(|t| {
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
    input: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
    /// The routing token Codex sends back with a turn's later requests, when one came.
    turn_state: Option<String>,
}

/// One streamed request with the signed-in token. Remote text stays out of the report.
async fn direct(api: &str, signed: &Arc<Signed>, body: &Value, headers: &[(&str, String)]) -> Result<Counts, NoCounts> {
    let other = |_| NoCounts::Other("the model endpoint could not be reached".into());
    let token = signed.access().await.map_err(|_| NoCounts::Other("no access token was available".into()))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(other)?;
    let mut request = client.post(format!("{}/responses", api.trim_end_matches('/'))).bearer_auth(token).json(body);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = request.send().await.map_err(other)?;
    let status = response.status();
    let turn_state = response.headers().get(TURN_STATE).and_then(|v| v.to_str().ok()).map(str::to_owned);
    if !status.is_success() {
        let what = format!("HTTP {}", status.as_u16());
        let refused = matches!(status.as_u16(), 400 | 422)
            && response.json::<Value>().await.ok().is_some_and(|error| {
                claude_switch_agent::provider::refused_prompt_form(&error, body.get("instructions").is_some())
            });
        return Err(if refused { NoCounts::Refused(what) } else { NoCounts::Other(what) });
    }
    let text = response.text().await.map_err(other)?;
    let events = text.lines().filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:")?.trim()).ok());
    for e in events {
        match e["type"].as_str() {
            Some("response.completed") => {
                let u = &e["response"]["usage"];
                return Ok(Counts {
                    input: u["input_tokens"].as_u64(),
                    cached: u["input_tokens_details"]["cached_tokens"].as_u64(),
                    output: u["output_tokens"].as_u64(),
                    turn_state,
                });
            }
            Some("response.failed" | "error") => return Err(NoCounts::Other("the model call failed".into())),
            _ => {}
        }
    }
    Err(NoCounts::Other("the answer ended early".into()))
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
/// one `prompt_cache_key` and a text of its own, so that nothing is shared with another way.
fn cache_run(
    config: &Config,
    signed: &Arc<Signed>,
    (size, way): (u64, Way),
    pause: Duration,
    budget: &Arc<InputBudget>,
    report: &mut Report<'_>,
    cancelled: &impl Fn() -> bool,
) -> Vec<Option<f64>> {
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
    let mut shares = Vec::new();
    for n in 1..=CACHE_REQUESTS {
        if budget.remaining() < size + REQUEST_OVERHEAD {
            report.line("skipped the rest of this case because of the input budget");
            break;
        }
        control::pause(pause, cancelled);
        if cancelled() {
            break;
        }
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
        let Some(mut reservation) = budget.reserve(size + REQUEST_OVERHEAD) else { break };
        let result = runtime::get().block_on(async {
            tokio::select! {
                biased;
                () = control::wait(cancelled) => Err(NoCounts::Other("interrupted".into())),
                result = direct(&config.base_url, signed, &body, &headers) => result,
            }
        });
        match result {
            Ok(c) => {
                if let Some(input) = c.input {
                    reservation.report(input);
                }
                let share = c
                    .cached
                    .zip(c.input)
                    .filter(|(cached, input)| *input > 0 && cached <= input)
                    .map(|(cached, input)| 100.0 * cached as f64 / input as f64);
                shares.push(share);
                let count = |n: Option<u64>| n.map_or_else(|| "missing".into(), |n| n.to_string());
                let mut note = format!(
                    "input {}, cached {} ({}), output {}",
                    count(c.input),
                    count(c.cached),
                    show_share(share),
                    count(c.output)
                );
                if way == Way::LikeCodex && !headers.iter().any(|(h, _)| *h == TURN_STATE) {
                    note.push_str(if c.turn_state.is_some() { ", a routing token came" } else { ", no routing token" });
                    headers.extend(c.turn_state.map(|t| (TURN_STATE, t)));
                }
                report.step(&step, Ok(((), note)));
            }
            Err(NoCounts::Refused(why)) => {
                report.line(&format!("result  {step}: refused ({why})"));
                break;
            }
            Err(NoCounts::Other(why)) => {
                report.step::<()>(&step, Err(why));
                break;
            }
        }
        input.push(message("assistant", "OK"));
    }
    shares
}

fn show_share(share: Option<f64>) -> String {
    share.map_or_else(|| "missing".into(), |value| format!("{value:.1}%"))
}

type Case = (u64, Way, Vec<Option<f64>>);

/// What OpenAI caches of a long system text, by size and by the way it is sent.
fn cache_comparison(
    config: &Config,
    signed: &Arc<Signed>,
    options: &Options,
    budget: &Arc<InputBudget>,
    report: &mut Report<'_>,
    cancelled: &impl Fn() -> bool,
) -> Vec<String> {
    let mut results = Vec::new();
    for (size, way) in PLAN {
        if cancelled() {
            break;
        }
        if (size + REQUEST_OVERHEAD) * CACHE_REQUESTS as u64 > budget.remaining() {
            report.line(&format!("skipped cache, {size} tokens, {}: input budget", way.name()));
            continue;
        }
        let failed = report.failed;
        let shares = cache_run(config, signed, (size, way), options.pause, budget, report, cancelled);
        results.push((size, way, shares));
        if failed != report.failed {
            break;
        }
    }
    verdict(&results)
}

fn verdict(results: &[Case]) -> Vec<String> {
    let mut lines = Vec::new();
    for (size, way, shares) in results {
        let shares = (0..CACHE_REQUESTS)
            .map(|n| shares.get(n).map_or_else(|| "unavailable".into(), |s| show_share(*s)))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("{size} tokens, {}: {shares}", way.name()));
    }
    let find = |size, way| results.iter().find(|(s, w, _)| *s == size && *w == way).map(|(_, _, shares)| shares);
    let mut paired = Vec::new();
    for (size, _) in PLAN.iter().filter(|(_, way)| *way == Way::Developer) {
        let (Some(instructions), Some(developer)) = (find(*size, Way::Instructions), find(*size, Way::Developer))
        else {
            continue;
        };
        if instructions.len() == CACHE_REQUESTS && developer.len() == CACHE_REQUESTS {
            let shares: Option<Vec<_>> = (1..CACHE_REQUESTS).map(|i| Some((instructions[i]?, developer[i]?))).collect();
            if let Some(shares) = shares {
                paired.extend(shares);
            }
        }
    }
    lines.push(if paired.is_empty() {
        "NO CONCLUSION: no size had complete comparable cache shares".into()
    } else if paired.iter().all(|&(i, d)| i == 0.0 && d == 0.0) {
        "CONCLUSION: neither form read cached input in the complete comparisons".into()
    } else if paired.iter().all(|&(i, d)| (i - d).abs() <= 5.0) {
        "CONCLUSION: the two forms cached about as well as each other in the complete comparisons".into()
    } else {
        "CONCLUSION: cache shares differed in the complete comparisons. See the shares above.".into()
    });
    lines
}
/// Step e: a forced refresh, then a short request with the new token.
fn renew(
    config: &Config,
    signed: &Arc<Signed>,
    newest: &Mutex<Grant>,
    report: &mut Report<'_>,
    cancelled: &impl Fn() -> bool,
) {
    const REQUEST: &str = "request with the new token";
    let before = newest.lock().unwrap().clone();
    let forced = runtime::get()
        .block_on(async {
            tokio::select! {
                biased;
                () = control::wait(cancelled) => Err("interrupted".into()),
                result = signed.force() => result.map_err(|_| "the refresh failed".into()),
            }
        })
        .and_then(|()| {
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
        runtime::get()
            .block_on(async {
                tokio::select! {
                    biased;
                    () = control::wait(cancelled) => Err("interrupted".into()),
                    result = probe::test_async(config) => result,
                }
            })
            .map(|_| ((), "answered".to_owned()))
            .map_err(|_| "the request with the new token failed".to_owned()),
    );
}

fn revoke(url: &str, grant: &Grant, cancelled: &impl Fn() -> bool) -> Result<((), String), String> {
    for attempt in 0..3 {
        if chatgpt::revoke_with_timeout(url, grant, Duration::from_secs(3)).is_ok() {
            return Ok(((), "OpenAI ended the sign-in".into()));
        }
        if attempt < 2 {
            control::pause(Duration::from_secs(1), cancelled);
        }
    }
    Err("revocation failed after three attempts".into())
}

/// End the sign-in and check that the revoked token cannot refresh.
fn end(
    endpoints: &chatgpt::Endpoints,
    revoke_url: &str,
    grant: &Grant,
    report: &mut Report<'_>,
    cancelled: &impl Fn() -> bool,
) {
    if report.step("sign-out (revoke)", revoke(revoke_url, grant, cancelled)).is_none() {
        report.line(control::SIGN_OUT_HELP);
        return;
    }
    if cancelled() {
        return;
    }
    let dead = match chatgpt::refresh_checked(&endpoints.token, grant) {
        Ok(new) => {
            if report.step("revoke the replacement token", revoke(revoke_url, &new, cancelled)).is_none() {
                report.line(control::SIGN_OUT_HELP);
            }
            Err("the revoked refresh token still gave a new token".to_owned())
        }
        Err(why) if why.invalid_grant => Ok(((), "the refresh token was invalidated".into())),
        Err(_) => Err("the server did not confirm that the refresh token was refused".into()),
    };
    report.step("refresh after the sign-out", dead);
}

/// Runs every step and returns the number that failed.
pub fn run(options: &Options, out: &mut dyn Write) -> usize {
    run_until(options, out, control::interrupted)
}

pub fn run_until(options: &Options, out: &mut dyn Write, cancelled: impl Fn() -> bool) -> usize {
    let mut report = Report { out, failed: 0 };
    let endpoints = chatgpt::discover(&options.issuer)
        .map_err(|_| "the sign-in endpoints could not be read".to_owned())
        .and_then(|e| {
            let revoke_url = e.revoke.clone().ok_or("the sign-in server gave no revocation address")?;
            Ok(((e, revoke_url), "found the sign-in and revocation endpoints".into()))
        });
    let Some((endpoints, revoke_url)) = report.step("discovery", endpoints) else { return report.failed };
    if cancelled() {
        report.line("Interrupted before opening sign-in.");
        return 1;
    }

    let started = chatgpt::begin_at(&endpoints, None, &chatgpt::new_host_id(), options.back)
        .map(|p| (p, "waiting for the browser on loopback".into()))
        .map_err(|_| "the sign-in listener could not start".into());
    let Some(pending) = report.step("listener", started) else { return report.failed };
    report.line("If this window closes before sign-out, check https://chatgpt.com/settings/usage and disconnect Claude Switch if it is still connected.");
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
        .finish_until(SIGN_IN_LIMIT, &cancelled)
        .map(|g| (g, "the browser came back and the code was exchanged".into()))
        .map_err(|_| "the callback or code exchange failed".to_owned());
    drop(manual_link);
    let Some(grant) = report.step("sign-in", grant) else {
        report.line(control::SIGN_OUT_HELP);
        return report.failed;
    };

    let newest = Arc::new(Mutex::new(grant.clone()));
    let keep = newest.clone();
    let budget = Arc::new(InputBudget::new(options.max_input));
    let signed = Signed::with_budget(
        grant.clone(),
        endpoints.token.clone(),
        move |g| {
            *keep.lock().unwrap() = g.clone();
        },
        Some(budget.clone()),
    );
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
            choose_model(&mut config, options.model.as_deref(), &mut report, &cancelled);
        }
        if !options.cache_only && !cancelled() {
            turns(&config, &mut report, &cancelled);
        }
        let conclusion = cache_comparison(&config, &signed, options, &budget, &mut report, &cancelled);
        if !options.cache_only && !cancelled() && budget.remaining() > 0 {
            renew(&config, &signed, &newest, &mut report, &cancelled);
        }
        conclusion
    }));
    let grant = runtime::get().block_on(signed.end_with_grant());
    end(&endpoints, &revoke_url, &grant, &mut report, &cancelled);
    report.line(&format!(
        "{} input tokens charged to the budget, including estimates where usage was unavailable",
        budget.charged()
    ));
    if cancelled() {
        report.failed += 1;
        report.line("Interrupted.");
    }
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
        Ok(o) if control::install() => i32::from(run(&o, &mut std::io::stdout()) > 0),
        Ok(_) => {
            eprintln!("Could not install interrupt handlers. Sign-in did not start.");
            2
        }
        Err(why) => {
            eprintln!(
                "{why}\nusage: chatgpt_signin [--model <id>] [--cache-only] [--max-input <tokens>] [--pause <seconds>] \
                 [--port <n>] [--localhost] [--no-browser]"
            );
            2
        }
    };
    control::finished();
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

#[cfg(test)]
#[test]
fn comparisons_keep_missing_counts_and_distinguish_a_single_hit() {
    let results = vec![
        (2600, Way::Instructions, vec![Some(0.0), Some(80.0), Some(0.0)]),
        (2600, Way::Developer, vec![Some(0.0), Some(80.0), Some(80.0)]),
        (14000, Way::Developer, vec![Some(0.0), None, Some(80.0)]),
    ];
    let lines = verdict(&results);
    assert!(lines.iter().any(|line| line.contains("0.0%, missing, 80.0%")));
    assert!(lines.last().unwrap().contains("cache shares differed"));
}
