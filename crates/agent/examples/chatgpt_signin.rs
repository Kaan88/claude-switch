//! Checks "Sign in with ChatGPT" against the real OpenAI service (roadmap M4 A9), with the crate's own
//! functions: sign in, the plan's scope, two turns of a native session, what OpenAI caches of a system
//! text sent in two ways, a token refresh, and the sign-in's end. The user presses Allow in the browser.
//!
//! `cargo run -p claude-switch-agent --example chatgpt_signin -- [--model <id>] [--port <n>] [--localhost] [--no-browser]`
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
/// Requests of each way to send the system text, and the lines of filler in it (about 3000 tokens).
const CACHE_REQUESTS: usize = 3;
const FILLER_LINES: usize = 150;

type Open = Box<dyn Fn(&str) -> Result<(), String>>;

pub struct Options {
    pub issuer: String,
    pub api: String,
    pub model: Option<String>,
    pub back: Return,
    /// Between two requests of the cache comparison.
    pub pause: Duration,
    /// Opens the sign-in address in the browser.
    pub open: Open,
}

/// The lines for the user, each flushed at once, with everything secret taken out.
struct Report<'a> {
    out: &'a mut dyn Write,
    /// The newest grant and what must never be printed of it and of those before.
    secrets: Arc<Mutex<Vec<String>>>,
    failed: usize,
}

impl Report<'_> {
    fn line(&mut self, text: &str) {
        let mut text = text.replace(['\r', '\n'], " ");
        for s in self.secrets.lock().unwrap().iter() {
            text = text.replace(s.as_str(), "<hidden>");
        }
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

fn secrets_of(grant: &Grant) -> impl Iterator<Item = String> {
    [Some(&grant.access), Some(&grant.refresh), grant.id_token.as_ref(), grant.email.as_ref()]
        .into_iter()
        .flatten()
        .filter(|s| s.len() >= 4)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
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
                Event::Idle(End::Failed { message, .. }) => return Err(message),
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
        .and_then(|l| if l.is_empty() { Err("the list is empty".to_owned()) } else { Ok(l) })
        .map(|l| {
            let note = format!("{} listed, the first is {}", l.len(), l[0].id);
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
    report.line(&format!("        using {}", config.model));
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
            .map_err(|e| format!("the session did not open: {e}"))?;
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

/// One streamed request with the signed-in token; its token counts. Only an error's code and words
/// are kept of a refusal, never the body whole.
fn direct(api: &str, signed: &Signed, body: &Value) -> Result<Usage, NoCounts> {
    let words = |e: &Value| {
        let part = |k: &str| e[k].as_str().unwrap_or_default();
        format!("{} {}", part("code"), part("message")).trim().chars().take(300).collect::<String>()
    };
    runtime::install_crypto();
    runtime::get().block_on(async {
        let other = |e: reqwest::Error| NoCounts::Other(e.without_url().to_string());
        let token = signed.access().await.map_err(NoCounts::Other)?;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(120)).build().map_err(other)?;
        let url = format!("{}/responses", api.trim_end_matches('/'));
        let response = client.post(url).bearer_auth(token).json(body).send().await.map_err(other)?;
        let status = response.status();
        let text = response.text().await.map_err(other)?;
        if !status.is_success() {
            let v: Value = serde_json::from_str(&text).unwrap_or_default();
            let what = v["detail"].as_str().map_or_else(|| words(&v["error"]), str::to_owned);
            let what = format!("{status}: {what}");
            return Err(if matches!(status.as_u16(), 400 | 422) {
                NoCounts::Refused(what)
            } else {
                NoCounts::Other(what)
            });
        }
        let events = text.lines().filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:")?.trim()).ok());
        for e in events {
            match e["type"].as_str() {
                Some("response.completed") => {
                    let u = &e["response"]["usage"];
                    let n = |v: &Value| v.as_u64().unwrap_or(0);
                    if u["input_tokens"].is_null() {
                        return Err(NoCounts::Other("the answer held no token counts".into()));
                    }
                    return Ok(Usage {
                        input: n(&u["input_tokens"]),
                        output: n(&u["output_tokens"]),
                        cache_read: n(&u["input_tokens_details"]["cached_tokens"]),
                        cache_write: 0,
                    });
                }
                Some("response.failed") => return Err(NoCounts::Other(words(&e["response"]["error"]))),
                Some("error") => return Err(NoCounts::Other(words(&e))),
                _ => {}
            }
        }
        Err(NoCounts::Other("the answer ended early".into()))
    })
}

/// What OpenAI caches of a long system text sent as `instructions` (as provider.rs does) and as a
/// leading developer message. The requests of one way are a short conversation that grows, as a turn's
/// steps do, under one `prompt_cache_key`; each way's text starts with its own random line, so the
/// two share nothing.
fn cache_comparison(config: &Config, signed: &Signed, pause: Duration, report: &mut Report<'_>) {
    for (name, developer) in [("instructions", false), ("developer message", true)] {
        let mut system = format!("Reference sheet {}.\n", chatgpt::new_host_id());
        for n in 1..=FILLER_LINES {
            system.push_str(&format!("Entry {n}: shelf {} holds {} plain boxes and one empty tray.\n", n * 7, n + 3));
        }
        let key = chatgpt::new_host_id();
        let mut input = Vec::new();
        system.push_str("Answer every question with the single word OK.");
        for n in 1..=CACHE_REQUESTS {
            if n > 1 {
                std::thread::sleep(pause);
            }
            if developer && n == 1 {
                input.push(json!({"role": "developer", "content": system}));
            }
            input.push(json!({"role": "user", "content": format!("Question {n}: ready?")}));
            let mut body = json!({"model": config.model, "store": false, "stream": true, "input": input,
                                  "prompt_cache_key": key, "reasoning": {"effort": "low"}});
            if !developer {
                body["instructions"] = json!(system);
            }
            input.push(json!({"role": "assistant", "content": "OK"}));
            let step = format!("cache, {name}, request {n}");
            match direct(&config.base_url, signed, &body) {
                Ok(u) => {
                    let note =
                        format!("accepted; input {}, of it cached {}, output {}", u.input, u.cache_read, u.output);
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
        }
    }
}

/// Step e: a forced refresh, then a short request with the new token.
fn renew(config: &Config, signed: &Signed, newest: &Mutex<Grant>, report: &mut Report<'_>) {
    const REQUEST: &str = "request with the new token";
    let before = newest.lock().unwrap().clone();
    let forced = runtime::get().block_on(signed.force()).and_then(|()| {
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
    report.step(REQUEST, probe::test(config).map(|_| ((), "answered".to_owned())));
}

/// Step f: ends the sign-in at OpenAI and checks that its refresh token is dead.
fn end(endpoints: &chatgpt::Endpoints, newest: &Mutex<Grant>, report: &mut Report<'_>) {
    const DEAD: &str = "refresh after the sign-out";
    let grant = newest.lock().unwrap().clone();
    let revoke = || {
        let url = endpoints.revoke.as_deref().ok_or("OpenAI's sign-in names no address to revoke at")?;
        let mut tries = 0;
        loop {
            match chatgpt::revoke(url, &grant) {
                Ok(()) => return Ok(((), "OpenAI ended the sign-in".to_owned())),
                Err(why) if tries >= 2 => return Err(why),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    };
    if report.step("sign-out (revoke)", revoke()).is_none() {
        report.line(&format!("skipped {DEAD}: the sign-in was not revoked"));
        report.line("        Disconnect Claude Switch yourself in ChatGPT's settings.");
        return;
    }
    let dead = match chatgpt::refresh(&endpoints.token, &grant) {
        Ok(new) => {
            report.secrets.lock().unwrap().extend(secrets_of(&new));
            if let Some(url) = &endpoints.revoke {
                let _ = chatgpt::revoke(url, &new);
            }
            Err("the revoked refresh token still gave a new token".to_owned())
        }
        // A refusal (4xx); anything else says nothing about the token.
        Err(why) if why.contains("answered 4") => Ok(((), format!("refused as it should be ({why})"))),
        Err(why) => Err(format!("no clear answer: {why}")),
    };
    report.step(DEAD, dead);
}

/// Runs every step; the number that failed.
pub fn run(options: &Options, out: &mut dyn Write) -> usize {
    let secrets: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut report = Report { out, secrets: secrets.clone(), failed: 0 };

    let endpoints = chatgpt::discover(&options.issuer).map(|e| {
        let note = format!("authorize at {}", e.authorize);
        (e, note)
    });
    let Some(endpoints) = report.step("discovery", endpoints) else { return report.failed };

    let started = chatgpt::begin_at(&endpoints, None, &chatgpt::new_host_id(), options.back).map(|p| {
        let back = url::Url::parse(p.url())
            .ok()
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "redirect_uri").map(|(_, v)| v.into_owned()))
            .unwrap_or_default();
        (p, format!("waiting for the browser on {back}"))
    });
    let Some(pending) = report.step("listener", started) else { return report.failed };
    report.line(&format!("        Sign in and press Allow at: {}", pending.url()));
    if let Err(why) = (options.open)(pending.url()) {
        report.line(&format!("        The browser could not be opened ({why}): open the address yourself."));
    }
    let grant = pending.finish(SIGN_IN_LIMIT).map(|g| {
        secrets.lock().unwrap().extend(secrets_of(&g));
        let left = if g.id_token.is_some() { "with" } else { "without" };
        (g, format!("the browser came back and the code was exchanged, {left} an ID token"))
    });
    let Some(grant) = report.step("sign-in", grant) else {
        report.line("        If the browser showed an error about the address, try --port 1455.");
        return report.failed;
    };
    report.line("        Leave this running until the sign-out line: it ends the sign-in again.");

    let newest = Arc::new(Mutex::new(grant.clone()));
    let keep = (newest.clone(), secrets);
    let signed = Signed::new(grant.clone(), endpoints.token.clone(), move |g| {
        keep.1.lock().unwrap().extend(secrets_of(g));
        *keep.0.lock().unwrap() = g.clone();
    });
    // Whatever goes wrong in these steps, the sign-in is ended after them.
    let steps = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let plan = if grant.uses_plan() {
            Ok(((), format!("granted: {}", grant.scope)))
        } else {
            Err(format!("{} was not granted, only: {}", chatgpt::PLAN_SCOPE, grant.scope))
        };
        if report.step("plan scope", plan).is_none() {
            report.line("skipped the turns and the refresh: Switch may not use the plan");
            return;
        }
        let mut config = Config::new(Format::Responses, options.api.clone(), Secret::new(""), "");
        config.signed = Some(signed.clone());
        choose_model(&mut config, options.model.as_deref(), &mut report);
        turns(&config, &mut report);
        cache_comparison(&config, &signed, options.pause, &mut report);
        renew(&config, &signed, &newest, &mut report);
    }));
    if steps.is_err() {
        report.failed += 1;
        report.line("failed  the program itself broke in the step above");
    }
    signed.end();
    end(&endpoints, &newest, &mut report);
    let failed = report.failed;
    report.line(&if failed == 0 { "All steps ok.".to_owned() } else { format!("{failed} step(s) failed.") });
    failed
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
        pause: Duration::from_secs(4),
        open: Box::new(open_browser),
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--model" => o.model = Some(value()?),
            "--port" => o.back.port = value()?.parse().map_err(|_| "--port needs a number from 1 to 65535")?,
            "--localhost" => o.back.localhost = true,
            "--no-browser" => o.open = Box::new(|_| Ok(())),
            "--issuer" => o.issuer = value()?,
            "--api" => o.api = value()?,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if (o.issuer == chatgpt::ISSUER) != (o.api == chatgpt::API) {
        return Err("--issuer and --api go together".into());
    }
    Ok(o)
}

fn main() {
    let code = match options(std::env::args().skip(1)) {
        Ok(o) => i32::from(run(&o, &mut std::io::stdout()) > 0),
        Err(why) => {
            eprintln!("{why}\nusage: chatgpt_signin [--model <id>] [--port <n>] [--localhost] [--no-browser]");
            2
        }
    };
    std::process::exit(code);
}
