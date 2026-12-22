//! Checks "Sign in with ChatGPT" against the real OpenAI service (roadmap M4 A9), with the crate's own
//! functions: sign in, the plan's scope, native session turns, what OpenAI caches of a system
//! prompt across a restart, a token refresh, and the sign-in's end. The user presses Allow in the browser.
//!
//! `cargo run -p claude-switch-agent --example chatgpt_signin -- [options]`
//!
//! Options: `--model <id>`, `--cache-only` (only the sign-in, the cache comparison and the sign-out),
//! `--max-input <tokens>` (the shared inference input budget, 150000), `--pause <seconds>` (before each
//! of its requests, 5), `--port <n>`, `--localhost`, `--no-browser`.
//!
//! The tokens stay in memory: the temporary session is removed, and the report omits authorization data.
//! The sign-in is always revoked at the end, also after a failed step. Exit code 0: every step ok.
//! (`--issuer` and `--api` point it at a stand-in server, for a test of this program.)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::chatgpt::{self, Grant, InputBudget, Return, Signed};
use claude_switch_agent::{Answer, Config, Effort, End, Event, Format, Secret, Session, Usage, probe, prompt, runtime};
use oi_kit_provider_types::conversation::Conversation;

#[path = "chatgpt_signin/control.rs"]
mod control;

/// The user has this long to sign in and press Allow.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(600);
const TURN_LIMIT: Duration = Duration::from_secs(300);
/// Used when the model list cannot be read: the model in OpenAI's own examples.
const FALLBACK_MODEL: &str = "gpt-6.2-sol";
/// Measured on 2026-12-20: 150 lines were about 2600 tokens.
const TOKENS_IN_TEN_LINES: u64 = 173;
const SAMPLE_TOKENS: u64 = 13_500;
const MAX_INPUT: u64 = 150_000;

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
    text.replace(folder.to_string_lossy().as_ref(), ".")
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
        config.tools_only = Some(vec!["Read".into()]);
        config.child = true;
        config.read_files = Some(vec![folder.path.join("note.txt")]);
        config.max_turns = 8;
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = Session::open(check_session_id(), config, Conversation::empty(), wake)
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

/// Add measured filler to the app prompt and Read definition, for about 14,000 tokens in all.
fn sample() -> String {
    let mut text = format!("\n\nReference sheet {}.\n", chatgpt::new_host_id());
    for n in 1..=SAMPLE_TOKENS * 10 / TOKENS_IN_TEN_LINES {
        let (entry, shelf, boxes) = (n % 1000, n * 7 % 1000, n * 3 % 1000);
        text.push_str(&format!("Entry {entry}: shelf {shelf} holds {boxes} plain boxes and one empty tray.\n"));
    }
    text
}

const FIXTURES: [&str; 3] = ["note.txt", "shelf.txt", "tray.txt"];

fn check_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn cache_turns(
    config: &Config,
    budget: &InputBudget,
    report: &mut Report<'_>,
    cancelled: &impl Fn() -> bool,
) -> Result<(), String> {
    let folder = Folder::new()?;
    let files = FIXTURES.map(|name| folder.path.join(name));
    for (file, text) in files[1..].iter().zip(["The shelf is blue.\n", "The tray is round.\n"]) {
        std::fs::write(file, text).map_err(|_| "a fixture file could not be written".to_owned())?;
    }
    let mut config = config.clone();
    config.system_prompt = system_prompt(&folder.path) + &sample();
    config.effort = Some(Effort::Low);
    config.cwd = folder.path.clone();
    config.claude_home = None;
    config.tools_only = Some(vec!["Read".into()]);
    config.child = true;
    config.read_files = Some(files.into());
    config.max_turns = 8;
    let id = check_session_id();
    let path = folder.path.join("check.jsonl");
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let open = || {
        Session::open_file(&id, config.clone(), &path, wake.clone())
            .map_err(|_| "the temporary native session could not be opened".to_owned())
    };
    let mut session = open()?;
    let prompts = [
        "Read note.txt, then shelf.txt, then tray.txt. Make one Read call at a time, waiting for its result before the next. Then say what the three files contain.",
        "Recall the three files from our conversation. Answer briefly without making another tool call.",
        "Give a one-line recap of the three files from this conversation, without using tools.",
    ];
    for (index, prompt) in prompts.into_iter().enumerate() {
        if index == 2 {
            drop(session);
            session = open()?;
        }
        let mut calls = 0;
        let turn = turn(&session, &rx, prompt, cancelled);
        while let Some(usage) = budget.take_usage() {
            calls += 1;
            let display = |count: Option<u64>| count.map_or_else(|| "missing".into(), |n| n.to_string());
            report.line(&format!(
                "turn {}, model call {calls}: input {}, cached {}",
                index + 1,
                display(usage.input),
                display(usage.cached)
            ));
        }
        if budget.missing_usage() {
            return Err("the model did not report input tokens. The cache check stopped.".into());
        }
        let turn = turn?;
        if index == 0 && (calls < 4 || turn.tools.iter().filter(|(name, failed)| name == "Read" && !failed).count() < 3)
        {
            return Err("the first turn did not read three files in separate model steps".into());
        }
        if index > 0 && !turn.tools.is_empty() {
            return Err("a follow-up turn unexpectedly used a tool".into());
        }
    }
    Ok(())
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
    let budget = Arc::new(InputBudget::new(options.max_input).with_pause(if options.cache_only {
        options.pause
    } else {
        Duration::ZERO
    }));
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
            return;
        }
        let mut config = Config::new(Format::Responses, options.api.clone(), Secret::new(""), "");
        config.signed = Some(signed.clone());
        if let (true, Some(model)) = (options.cache_only, &options.model) {
            config.model.clone_from(model);
        } else {
            choose_model(&mut config, options.model.as_deref(), &mut report, &cancelled);
        }
        if cancelled() {
            return;
        }
        if options.cache_only && budget.remaining() > 0 {
            let result = cache_turns(&config, &budget, &mut report, &cancelled)
                .map(|()| ((), "three turns completed, including the reopened session".into()));
            report.step("native cache check", result);
        } else if !options.cache_only {
            turns(&config, &mut report, &cancelled);
            if !cancelled() && budget.remaining() > 0 && !budget.missing_usage() {
                renew(&config, &signed, &newest, &mut report, &cancelled);
            }
        }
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
fn check_sessions_get_fresh_ids() {
    assert_ne!(check_session_id(), check_session_id());
}
