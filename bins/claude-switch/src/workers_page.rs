//! Settings › Workers, with a short "How Switch works" at its end.
//!
//! Workers are the claude-workers bridge's (https://github.com/Kaan88/claude-workers): other Claude
//! accounts, the Codex CLI, or OpenCode agents a session hands background jobs to. Switch only
//! reads `workers.json`; adding and changing workers is claude-workers' own (`node workers.mjs`).
//! The page lists each worker with what runs it, whose bill it is, its model and the effort its
//! jobs run at, and a Test that runs `node workers.mjs test <name>` on the user's press.
//!
//! What was read is also kept for this thread, so the Agents panel can show the effort a worker
//! job ran at when the call named none ([`job_effort`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::WorkersUse;
use claude_switch_core::helpers::WORKERS_REPO;
use claude_switch_core::usage::Reading;
use claude_switch_core::workers::advice::{self, Advice, OLD_MS, Plans, Room, Task};
use claude_switch_core::workers::{self, Defaults, Runs, Worker};
use mdshared_app::job::Job;
use mdshared_ui::settings::{Form, Row};

use crate::state::AppState;

pub const WORKERS: &str = "Workers";

/// The ids of both pages: notes and values first, then the buttons.
const FIRST: u32 = 8900;
// Up to MAX network warnings plus the advice, setup and handover notes.
const NOTE: u32 = FIRST;
const NOTES: u32 = 9100;
const VALUE: u32 = 9100;
const VALUES: u32 = 9300;
/// The pieces list (`pieces`), after the workers' values (at most [`MAX`]).
const PIECE: u32 = 9200;
const TEST: u32 = 9300;
const TESTS: u32 = 9500;
const COPY_GUIDE: u32 = 9500;
/// The suggestions' Copy buttons, one per [`Task`].
const COPY_ADVICE: u32 = 9501;
const ESTIMATE: u32 = COPY_ADVICE + Task::ALL.len() as u32;
const LAST: u32 = ESTIMATE + MAX as u32;
const REMAINING: [&str; 5] = ["Unknown", "Over 40%", "21–40%", "6–20%", "0–5%"];
const ROOMS: [Room; 5] = [Room::Unknown, Room::Free, Room::Finish, Room::Single, Room::Hold];
/// The most workers the page lists.
const MAX: usize = 100;
/// How long a test may take before it counts as failed.
const TEST_LIMIT: Duration = Duration::from_secs(300);

pub(crate) fn owns(id: u32) -> bool {
    (FIRST..LAST).contains(&id)
}

/// A row drawn as plain information (a note or a read-only value), not a stop.
pub(crate) fn is_plain(id: u32) -> bool {
    (NOTE..VALUES).contains(&id)
}

/// What was read: the workers and the engines' default efforts.
#[derive(Clone, Debug, Default)]
pub struct Known {
    pub installed: bool,
    pub workers: Vec<Worker>,
    pub defaults: Defaults,
    /// The bridge's readings of the workers' own plans.
    pub plans: Plans,
    pub unavailable: Vec<String>,
}

thread_local! {
    static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) };
}

/// The bridge files and installed runners are checked together on a worker thread. `dirs`: the
/// bridge's state folders, for the plans' readings.
fn read(roots: &claude_switch_core::Roots, show_usage: bool, dirs: &[PathBuf]) -> (Known, Vec<String>) {
    let json = |path: PathBuf| std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let file: serde_json::Value = json(roots.workers_file()).unwrap_or_default();
    let settings: serde_json::Value = json(roots.primary_cli_dir().join("settings.json")).unwrap_or_default();
    let codex_home = std::env::var_os("CODEX_HOME").map_or_else(|| roots.home.join(".codex"), PathBuf::from);
    let codex = std::fs::read_to_string(codex_home.join("config.toml")).unwrap_or_default();
    let pieces = crate::worker_details::pieces(roots);
    let workers: Vec<_> = workers::list(&file).into_iter().take(MAX).collect();
    let agy = crate::compact_runner::on_path("agy").is_some();
    let unavailable = workers
        .iter()
        .filter(|w| match w.runs {
            Runs::Codex => !pieces.codex,
            Runs::OpenCode => !pieces.opencode,
            Runs::Antigravity => !agy,
            Runs::Claude => false,
            Runs::Other(_) => true,
        })
        .map(|w| w.name.clone())
        .collect();
    (
        Known {
            installed: pieces.workers,
            workers,
            unavailable,
            defaults: Defaults { claude: workers::claude_default(&settings), codex: workers::codex_default(&codex) },
            plans: if show_usage {
                Plans::read(dirs, &codex_home, claude_switch_core::usage::now_ms())
            } else {
                Plans::default()
            },
        },
        claude_switch_core::helpers::workers_notes(&pieces),
    )
}

/// Start-up and opening Settings share this read. No provider is queried.
pub(crate) fn start_read(st: &mut AppState) {
    if let Some(roots) = st.source.roots().cloned()
        && st.worker_tests.reading.is_none()
    {
        let show_usage = st.config.show_usage;
        st.worker_tests.reading =
            Job::start(st.wake_fn(), move |_, _| read(&roots, show_usage, &crate::bridge_folders::dirs_now())).ok();
    }
}

pub(crate) fn remember(known: Known) {
    KNOWN.with(|k| *k.borrow_mut() = Some(known));
}

/// The effort a worker job ran at, for the Agents panel: the call's own, else the worker's
/// default by name (`None` when the worker is not known here).
pub(crate) fn job_effort(call: Option<&str>, worker: Option<&str>) -> Option<String> {
    KNOWN.with(|k| {
        let k = k.borrow();
        let w = k.as_ref().and_then(|k| workers::find(&k.workers, worker));
        workers::job_effort(call, w, k.as_ref().map(|k| &k.defaults).unwrap_or(&Defaults::default()))
            .or_else(|| call.filter(|c| !c.is_empty()).map(str::to_owned))
    })
}

/// The effort a Workers tab job ran at: the state file's own `effort` (formatted as
/// `"<effort> (default)"` when `effort_default` is true), else the worker's `effort`
/// from `workers.json`, else the runner's known default (e.g. `"high (default)"` for Antigravity
/// Neon), else `"default"`. Never `"unknown"`.
pub(crate) fn bridge_job_effort(job: &claude_switch_core::bridge::Job) -> String {
    KNOWN.with(|k| {
        let k = k.borrow();
        let workers = k.as_ref().map(|k| k.workers.as_slice()).unwrap_or(&[]);
        workers::bridge_job_effort(
            job.effort.as_deref(),
            job.effort_default,
            job.worker.as_deref(),
            job.model.as_deref(),
            workers,
        )
    })
}

fn known() -> Known {
    KNOWN.with(|k| k.borrow().clone()).unwrap_or_default()
}

/// The tests run from the page, by worker, and how each ended.
#[derive(Default)]
pub struct Tests {
    reading: Option<Job<(Known, Vec<String>)>>,
    /// The user's estimates last only for this visit to the page.
    estimates: HashMap<String, usize>,
    minute: u64,
    running: Vec<(String, Job<Result<(), String>>)>,
    ended: HashMap<String, Result<(), String>>,
}

impl Tests {
    fn line(&self, name: &str) -> String {
        if self.running.iter().any(|(n, _)| n == name) {
            return format!("{name}: testing\u{2026}");
        }
        match self.ended.get(name) {
            None => format!("{name}: not tested"),
            Some(Ok(())) => format!("{name}: answered"),
            Some(Err(_)) => format!("{name}: test failed"),
        }
    }
}

fn account_words(st: &AppState) -> String {
    match &st.config.workers {
        WorkersUse::Same => "the session's account".into(),
        WorkersUse::Other => "the next account".into(),
        WorkersUse::Account(slug) => {
            st.config.accounts.iter().find(|a| &a.slug == slug).map_or_else(|| slug.clone(), |a| a.name.clone())
        }
    }
}

/// The account a Claude worker's jobs go on, when it is one Switch can name: its name and reading.
/// "The session's account" is the shown tab's; "the next account" is only known at launch.
fn claude_plan(st: &AppState) -> Option<(String, Option<&Reading>)> {
    let slug = match &st.config.workers {
        WorkersUse::Same => st.tabs.shown()?.account.clone()?,
        WorkersUse::Other => return None,
        WorkersUse::Account(slug) => slug.clone(),
    };
    let account = st.config.accounts.iter().find(|a| a.slug == slug || a.name == slug)?;
    Some((account.name.clone(), st.usage.reading(&account.slug)))
}

fn reading_of<'a>(st: &'a AppState, k: &'a Known, w: &Worker) -> Option<&'a Reading> {
    if !st.config.show_usage {
        return None;
    }
    if w.runs == Runs::Claude { claude_plan(st).and_then(|(_, reading)| reading) } else { k.plans.of(w) }
}

fn advised<'a>(st: &AppState, k: &'a Known, task: Task, now: u64) -> Option<Advice<'a>> {
    let cli_missing = matches!(crate::pieces::detected(st).cli, claude_switch_core::pieces::Found::Missing);
    let workers = k
        .workers
        .iter()
        .filter(|w| k.installed && !k.unavailable.contains(&w.name) && !(cli_missing && w.runs == Runs::Claude));
    advice::suggest_available(task, workers, |w| {
        let (room, limit) = advice::room(reading_of(st, k, w), w.model.as_deref(), now);
        if limit.is_none() { ROOMS[estimate(st, w)] } else { room }
    })
}

fn estimate(st: &AppState, w: &Worker) -> usize {
    st.worker_tests.estimates.get(&w.name).copied().unwrap_or_default()
}

pub(crate) fn set_estimate(st: &mut AppState, id: u32, i: usize) {
    if let Some(w) = id.checked_sub(ESTIMATE).and_then(|n| known().workers.get(n as usize).cloned())
        && i < REMAINING.len()
    {
        st.worker_tests.estimates.insert(w.name, i);
        refresh(st);
    }
}

/// A name as a one-line row has room for it.
fn short(name: &str) -> String {
    if name.chars().count() <= 26 { name.to_owned() } else { name.chars().take(25).chain(['\u{2026}']).collect() }
}

/// What is known of the plan a worker's jobs go on, in lines short enough for a note each.
fn plan_lines(st: &AppState, k: &Known, w: &Worker, now: u64) -> Vec<String> {
    let plan = match &w.runs {
        Runs::Claude => match claude_plan(st) {
            Some((name, _)) => format!("Claude plan of {}", short(&name)),
            None => format!("Claude plan of {}", short(&account_words(st))),
        },
        Runs::Codex => "Codex's own plan".into(),
        Runs::Antigravity => "Antigravity's own plan".into(),
        Runs::OpenCode => "OpenCode's provider".into(),
        Runs::Other(_) => "Its plan".into(),
    };
    let reading = reading_of(st, k, w);
    let (room, Some(limit)) = advice::room(reading, w.model.as_deref(), now) else {
        let i = estimate(st, w);
        let line = if i == 0 {
            format!("{plan}: no current usage reading in Switch.")
        } else {
            format!("Your estimate for {}: {} left.", short(&w.name), REMAINING[i])
        };
        return vec![line, ROOMS[i].advice().into()];
    };
    let read_at = reading.map_or(0, |r| r.read_at);
    let reset = limit.reset.map_or_else(String::new, |at| {
        let hours = (at - (now / 1000) as i64).max(0).saturating_add(1800) / 3600;
        if hours >= 48 { format!(", resets in {} days", (hours + 12) / 24) } else { format!(", resets in {hours} h") }
    });
    // Use only grows until the reset, so an old reading is the least it can be.
    let old = if now.saturating_sub(read_at) > OLD_MS { " It may be more by now." } else { "" };
    vec![
        format!("{plan}: {} {:.0}% used.", limit.label, limit.used),
        format!("Read {}{reset}.{old}", crate::list::ago(now, read_at)),
        room.advice().into(),
    ]
}

/// "Before you start a job": a worker and effort per kind of job, each plan's state said once.
fn advice_rows(st: &AppState, k: &Known, n: &mut u32, now: u64) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut plans: Vec<Vec<String>> = Vec::new();
    for (i, task) in Task::ALL.into_iter().enumerate() {
        let Some(a) = advised(st, k, task, now) else { continue };
        let effort = a.effort.map_or_else(|| "its own effort".to_owned(), |e| format!("{e} effort"));
        let label = format!("{}: {}, {effort}", task.label(), short(&a.worker.name));
        rows.push(Row::action(COPY_ADVICE + i as u32, label, "Copy"));
        let lines = plan_lines(st, k, a.worker, now);
        if !plans.contains(&lines) {
            plans.push(lines);
        }
    }
    if rows.is_empty() {
        return rows;
    }
    rows.insert(0, Row::header("Before you start a job"));
    rows.extend(plans.into_iter().flatten().map(|line| note(n, line)));
    rows.push(note(n, "A suggestion: Switch starts nothing and changes no worker or account."));
    for (i, w) in k.workers.iter().enumerate() {
        if !k.unavailable.contains(&w.name) && advice::room(reading_of(st, k, w), w.model.as_deref(), now).1.is_none() {
            rows.push(
                Row::choice(
                    ESTIMATE + i as u32,
                    format!("Week left for {}", short(&w.name)),
                    &REMAINING,
                    estimate(st, w),
                )
                .help("Your estimate for this visit only."),
            );
        }
    }
    rows
}
fn advice_text(a: &Advice) -> String {
    let effort = a.effort.map(|e| format!("\neffort: {e}")).unwrap_or_default();
    format!("worker: {}{effort}", a.worker.name)
}

fn note(id: &mut u32, text: impl Into<String>) -> Row {
    *id += 1;
    Row::toggle(*id - 1, text, false)
}

/// The rows of Settings › Workers.
pub(crate) fn rows(st: &AppState) -> Vec<Row> {
    let k = known();
    let mut n = NOTE;
    let mut rows = vec![Row::header("Workers")];
    if st.worker_tests.reading.is_some() && k.workers.is_empty() {
        rows.push(note(&mut n, "Reading worker settings…"));
    } else if !k.installed && !st.source.is_demo() {
        rows.extend([
            note(&mut n, "claude-workers is not installed, so there are no workers."),
            note(&mut n, "Everything else in Switch works with Claude Code alone."),
        ]);
    } else if k.workers.is_empty() {
        rows.push(note(&mut n, "No workers are set up yet."));
    } else if !st.config.helpers.workers_on() {
        rows.push(note(&mut n, "Off: switch on \u{201c}Use claude-workers\u{201d} in Settings › OpenCode."));
    }
    rows.extend(st.workers.notes.iter().map(|line| note(&mut n, line.clone())));
    let account = account_words(st);
    for (i, w) in k.workers.iter().enumerate() {
        let name = if w.is_default { format!("{} (default)", w.name) } else { w.name.clone() };
        let mut help = format!("{} · effort {}", w.bills(&account), w.effort_shown(&k.defaults));
        if w.read_only {
            help.push_str(" · read-only");
        }
        rows.push(Row::text(VALUE + i as u32, name, w.engine()).help(help));
        if let Some(warning) = w.warning() {
            rows.push(note(&mut n, format!("{}: {}", short(&w.name), warning)));
        }
        rows.push(Row::action(TEST + i as u32, st.worker_tests.line(&w.name), "Test"));
    }
    if st.config.helpers.workers_on() || st.source.is_demo() {
        rows.extend(advice_rows(st, &k, &mut n, claude_switch_core::usage::now_ms()));
    }
    rows.push(Row::header("Add or change workers"));
    rows.extend([
        note(&mut n, "Claude Code alone is enough: other Claude accounts can be workers."),
        note(&mut n, "GPT workers (Codex) and workers run by OpenCode are optional."),
        note(&mut n, "Windows: the installer from claude-workers' releases/latest."),
        note(&mut n, "Elsewhere: setup.sh, then node workers.mjs add."),
        note(&mut n, "Its guide, docs/configuration.md, says how to add and change them."),
        note(&mut n, "GPT workers with network on can push and post even in read-only jobs."),
    ]);
    rows.push(Row::action(COPY_GUIDE, "claude-workers' address", "Copy"));
    rows.extend(how_rows(n));
    rows.extend(crate::pieces::rows(st, PIECE));
    rows
}

/// The page's "How Switch works" part: what is what, in short lines.
fn how_rows(mut n: u32) -> Vec<Row> {
    let mut rows = vec![Row::header("How Switch works")];
    rows.extend([
        note(&mut n, "Switch keeps several Claude accounts and their sessions in one list."),
        note(&mut n, "A session opens in a tab, as Claude Code or as Chat, on its account."),
        note(&mut n, "When one account runs out, carry on in another: hand over or switch."),
    ]);
    rows.push(Row::header("Handovers"));
    rows.extend([
        note(&mut n, "A handover writes a note of the session and starts a fresh one from it."),
        note(&mut n, "It can start by itself when the context fills (Settings › Handovers)."),
    ]);
    rows.push(Row::header("Workers and agents"));
    rows.extend([
        note(&mut n, "Agents are helpers running inside a session (Agents panel)."),
        note(&mut n, "Workers run background jobs a session hands them, through claude-workers."),
        note(&mut n, "A worker is another Claude account, the Codex CLI or an OpenCode agent."),
        note(&mut n, "Open Agents in the chat to follow a job. Settings › Workers lists workers."),
    ]);
    rows
}

/// Marks the pages' notes and values as plain information (kept by id through `set_rows`).
pub(crate) fn mark(form: &mut Form) {
    for id in NOTE..NOTES {
        form.show_as_note(id);
    }
    for id in VALUE..VALUES {
        form.show_as_value(id);
    }
}

/// Fresh data before the Workers page shows.
pub(crate) fn load(st: &mut AppState) {
    st.worker_tests.estimates.clear();
    if st.source.roots().is_some() {
        start_read(st);
        crate::pieces::load(st);
    } else if st.source.is_demo() {
        remember(demo());
        crate::pieces::load(st);
    }
}

fn demo() -> Known {
    let file = serde_json::json!({"default": "cc-fable", "workers": {
        "cc-fable": {"runs": "claude", "model": "fable"},
        "gpt-6.2-astra": {"runs": "codex", "model": "gpt-6.2-astra", "network": true},
        "deepseek-flash": {"runs": "opencode", "agent": "deepseek-flash-worker"}
    }});
    Known {
        installed: true,
        workers: workers::list(&file),
        defaults: Defaults { claude: Some("high".into()), codex: None },
        plans: Plans::default(),
        unavailable: Vec::new(),
    }
}

/// A button of either page.
pub(crate) fn apply(st: &mut AppState, id: u32) {
    if id == COPY_GUIDE {
        if !cfg!(test) {
            mdshared_ui::platform::set_clipboard_text(WORKERS_REPO);
        }
        st.toast("Copied".into(), Instant::now());
        return;
    }
    if let Some(&task) = id.checked_sub(COPY_ADVICE).and_then(|i| Task::ALL.get(i as usize)) {
        if let Some(a) = advised(st, &known(), task, claude_switch_core::usage::now_ms()) {
            let copied = cfg!(test) || mdshared_ui::platform::set_clipboard_text(&advice_text(&a));
            let message = if copied { "Copied" } else { "Could not copy the suggestion." };
            st.toast(message.into(), Instant::now());
        }
        return;
    }
    if (TEST..TESTS).contains(&id)
        && let Some(w) = known().workers.get((id - TEST) as usize)
    {
        start_test(st, &w.name);
    }
}

fn start_test(st: &mut AppState, name: &str) {
    if st.worker_tests.running.iter().any(|(n, _)| n == name) {
        return;
    }
    let folder = st.source.roots().map(|r| r.primary_cli_dir().join("mcp-servers").join("workers"));
    let Some(folder) = folder.filter(|_| !cfg!(test)) else {
        // The demo and tests call nothing: a pass at once.
        st.worker_tests.ended.insert(name.into(), Ok(()));
        refresh(st);
        return;
    };
    let worker = name.to_owned();
    if let Ok(job) = Job::start(st.wake_fn(), move |cancel, _| test_worker(&folder, &worker, || cancel.cancelled())) {
        st.worker_tests.running.push((name.into(), job));
        refresh(st);
    }
}

/// `node workers.mjs test <name>`: a short read-only request to the worker (it can use quota).
fn test_worker(folder: &Path, name: &str, cancelled: impl Fn() -> bool) -> Result<(), String> {
    let node = crate::compact_runner::on_path("node").ok_or("Node.js is not installed")?;
    let script = folder.join("workers.mjs");
    if !script.is_file() {
        return Err("claude-workers is not installed".into());
    }
    let mut spec = claude_switch_core::launch::shell(folder);
    spec.program = node.clone();
    spec.place = claude_switch_core::Place::Detached;
    spec.args.clear();
    let mut cmd = crate::run::command_for(&spec, &node);
    cmd.arg(script).arg("test").arg(name).current_dir(folder);
    match run_drained(cmd, TEST_LIMIT, cancelled)? {
        (true, _) => Ok(()),
        (false, err) => Err(failure(&err)),
    }
}

/// Runs `cmd` to its end, reading its output all the while (a full pipe would stall it), and
/// gives whether it succeeded and the first [`KEPT`] bytes of its error output. Killed after
/// `limit` or when `cancelled`.
fn run_drained(
    mut cmd: std::process::Command,
    limit: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<(bool, String), String> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| "the test could not be started")?;
    let out = child.stdout.take().map(|r| std::thread::spawn(move || drain(r)));
    let err = child.stderr.take().map(|r| std::thread::spawn(move || drain(r)));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < limit && !cancelled() => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if let Some(out) = out {
        let _ = out.join();
    }
    let err = err.and_then(|e| e.join().ok()).unwrap_or_default();
    match status {
        Some(status) => Ok((status.success(), String::from_utf8_lossy(&err).into_owned())),
        None => Err("the worker did not answer in time".into()),
    }
}

/// How much of the error output is kept to tell why a test failed.
const KEPT: usize = 4096;

/// Reads `r` to its end, keeping its first [`KEPT`] bytes.
fn drain(mut r: impl std::io::Read) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 {
            break;
        }
        let room = KEPT.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    kept
}

/// Why a test failed, in fixed words: the worker's own output can carry a key, a token, an
/// address with a password or the answer of a service, so none of it is shown. Only a known
/// kind of failure is named.
fn failure(err: &str) -> String {
    let err = err.to_ascii_lowercase();
    let kinds: [(&[&str], &str); 6] = [
        (&["did not return pong"], "it answered, but not as asked"),
        (&["unknown worker"], "it is not in workers.json"),
        (
            &["401", "403", "unauthorized", "forbidden", "not logged in", "login", "sign in", "authenticat"],
            "its sign-in was refused",
        ),
        (&["429", "rate limit", "quota", "usage limit"], "it hit a usage limit"),
        (&["timed out", "timeout"], "it timed out"),
        (&["not installed", "not found", "enoent"], "a program it needs was not found"),
    ];
    match kinds.iter().find(|(words, _)| words.iter().any(|w| err.contains(w))) {
        Some((_, why)) => format!("the test failed: {why}"),
        None => "the test failed".into(),
    }
}

fn refresh(st: &mut AppState) {
    crate::dialogs::refresh_helper_rows(st);
}

impl AppState {
    /// The worker tests that ended: said, and shown on the page. True when one ended.
    pub fn take_worker_tests(&mut self) -> bool {
        let loaded = self.worker_tests.reading.as_ref().and_then(Job::finished);
        let minute = claude_switch_core::usage::now_ms() / 60_000;
        let age_changed = self.worker_tests.minute != minute
            && matches!(&self.dialog,
            Some(crate::dialogs::Dialog::Settings(s)) if s.category() == WORKERS);
        self.worker_tests.minute = minute;
        let changed = loaded.is_some() || age_changed;
        if let Some(result) = loaded {
            self.worker_tests.reading = None;
            if let Some((workers, notes)) = result {
                self.workers.notes = notes;
                remember(workers);
            }
        }
        let (done, running): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.worker_tests.running).into_iter().partition(|(_, j)| !j.running());
        self.worker_tests.running = running;
        if done.is_empty() && !changed {
            return false;
        }
        for (name, job) in done {
            let result = job.take().unwrap_or_else(|| Err("the test stopped".into()));
            match &result {
                Ok(()) => self.toast(format!("{name} answered the test."), Instant::now()),
                Err(why) => self.error("Worker test failed", format!("{name}: {why}")),
            }
            self.worker_tests.ended.insert(name, result);
        }
        refresh(self);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn the_demo_page_lists_each_worker_with_engine_bill_effort_and_test() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        st.workers.notes = vec!["Install Node.js to run workers".into()];
        let rows = rows(&st);
        let text = |r: &Row| match r {
            Row::Text { label, value, help, .. } => format!("{label} = {value} [{help}]"),
            Row::Toggle { label, .. } | Row::Action { label, .. } => label.clone(),
            Row::Header(h) => format!("# {h}"),
            _ => String::new(),
        };
        let all: Vec<String> = rows.iter().map(text).collect();
        assert!(all.contains(&"cc-fable (default) = Claude Code, fable [Claude plan: the session's account · effort high (Claude Code's setting)]".to_owned()), "{all:#?}");
        assert!(all.iter().any(|l| l.starts_with("gpt-6.2-astra = Codex CLI, gpt-6.2-astra")));
        assert!(all.iter().any(|l| l.contains("gpt-6.2-astra: Network on") && l.contains("read-only jobs")));
        assert!(all.iter().any(|l| l.starts_with("deepseek-flash = OpenCode agent deepseek-flash-worker")));
        assert_eq!(all.iter().filter(|l| l.ends_with(": not tested")).count(), 3);
        let joined = all.join("\n");
        assert!(joined.contains("Claude Code alone is enough"));
        assert!(joined.contains("Install Node.js to run workers"));
        assert!(joined.contains("releases/latest") && joined.contains("node workers.mjs add"));
        assert!(joined.contains("docs/configuration.md"));
        for word in ["gateway", "Studio", "OpenCode worker"] {
            assert!(!joined.contains(word), "{word}");
        }
    }

    #[test]
    fn the_page_suggests_a_worker_and_says_which_plan_has_no_reading() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        st.usage.seed_notification_demo();
        let now = claude_switch_core::usage::now_ms();
        let labels_at = |st: &AppState, now: u64| {
            let (mut n, k) = (NOTE, known());
            let label = |r: Row| match r {
                Row::Toggle { label, .. } | Row::Action { label, .. } => label,
                Row::Header(h) => h.to_string(),
                _ => String::new(),
            };
            advice_rows(st, &k, &mut n, now).into_iter().map(label).collect::<Vec<_>>().join("\n")
        };
        let labels = |st: &AppState| labels_at(st, now);
        // The next account's plan is only known at launch: no reading, and the default stands.
        st.config.workers = WorkersUse::Other;
        let said = labels(&st);
        assert!(said.contains("Routine build: cc-fable, medium effort"), "{said}");
        assert!(said.contains("Review or hard problem: cc-fable, high effort"), "{said}");
        assert_eq!(said.matches("no current usage reading in Switch").count(), 1, "each plan once: {said}");
        // That account's week is 96% used: another worker is named, and its missing reading said.
        let main = st.config.accounts.iter().find(|a| a.slug == "main").expect("the demo's account").slug.clone();
        st.config.workers = WorkersUse::Account(main);
        let said = labels(&st);
        assert!(said.contains("Routine build: gpt-6.2-astra, medium effort"), "{said}");
        assert!(said.contains("Codex's own plan: no current usage reading in Switch."), "{said}");
        assert_eq!(st.config.workers, WorkersUse::Account("main".into()), "nothing is switched");
        apply(&mut st, COPY_ADVICE);
        // Its week is 27% used: the default stands, with the reading's age and reset.
        st.config.workers = WorkersUse::Account("work".into());
        let said = labels(&st);
        assert!(said.contains("Week 27% used.\nRead just now, resets in 3 days.\nRoom for a job."), "{said}");
        let said = labels_at(&st, now + 5 * 3_600_000);
        assert!(said.contains("Read 5 h ago, resets in 3 days. It may be more by now."), "{said}");
        assert_eq!(short("an-account-with-a-very-long-name"), "an-account-with-a-very-lo\u{2026}");
    }

    #[test]
    fn the_plans_are_read_from_every_state_folder() {
        let scratch = crate::testing::Scratch::created("cs-workers-page-plans");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let now = claude_switch_core::usage::now_ms();
        let dirs = [("default", None), ("old", Some((90, 0.01))), ("new", Some((1, 0.81)))].map(|(name, quota)| {
            let dir = scratch.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some((minutes, left)) = quota {
                let plan = serde_json::json!({"readAt": now - minutes * 60_000,
                    "windows": [{"name": "weekly", "remaining": left}]});
                let file = serde_json::json!({"antigravity/gemini": plan});
                std::fs::write(dir.join("quota.json"), file.to_string()).unwrap();
            }
            dir
        });
        let worker = workers::list(&serde_json::json!({"workers": {"neon": {"runs": "agy"}}})).remove(0);
        let used = |dirs: &[PathBuf]| {
            let known = read(&roots, true, dirs).0;
            known.plans.of(&worker).map(|r| r.limits[0].used.round())
        };
        assert_eq!((used(&dirs), used(&dirs[..2]), used(&dirs[..1])), (Some(19.0), Some(99.0), None));
    }

    #[test]
    fn test_marks_the_worker_and_copy_copies_nothing_in_tests() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        apply(&mut st, TEST);
        assert_eq!(st.worker_tests.line("cc-fable"), "cc-fable: answered");
        assert_eq!(st.worker_tests.line("deepseek-flash"), "deepseek-flash: not tested");
        apply(&mut st, COPY_GUIDE);
    }

    #[test]
    fn a_job_without_effort_shows_its_workers_default() {
        remember(demo());
        assert_eq!(job_effort(None, Some("cc-fable")).as_deref(), Some("high (Claude Code's setting)"));
        assert_eq!(job_effort(Some("low"), Some("cc-fable")).as_deref(), Some("low"));
        assert_eq!(job_effort(None, None).as_deref(), Some("high (Claude Code's setting)"), "the default worker");
        assert_eq!(job_effort(None, Some("unknown")), None);
        assert_eq!(job_effort(Some("max"), Some("unknown")).as_deref(), Some("max"));
        let agy_file = serde_json::json!({"workers": {
            "agy-neon-edit": {"runs": "antigravity", "model": "gemini-4-neon"},
            "agy-flash": {"runs": "agy", "model": "gemini-4-flash"},
            "custom": {"runs": "custom-cli"}
        }});
        remember(Known { installed: true, workers: workers::list(&agy_file), ..Default::default() });
        assert_eq!(job_effort(None, Some("agy-neon-edit")).as_deref(), Some("high (default)"));
        assert_eq!(job_effort(None, Some("agy-flash")).as_deref(), Some("medium (default)"));
        assert_eq!(job_effort(None, Some("custom")).as_deref(), Some("default"));
        assert_eq!(job_effort(Some("low"), Some("agy-neon-edit")).as_deref(), Some("low"));
        KNOWN.with(|k| *k.borrow_mut() = None);
    }

    #[test]
    fn a_failed_test_names_only_a_known_kind_and_never_echoes_the_output() {
        assert_eq!(failure(""), "the test failed");
        assert_eq!(
            failure(
                "Error: x answered, but did not return PONG: hi
Log: C:/x"
            ),
            "the test failed: it answered, but not as asked"
        );
        assert_eq!(failure("HTTP 401 Unauthorized"), "the test failed: its sign-in was refused");
        let secret =
            "Error: request to https://user:hunter2@api.example.com failed, key sk-ABCDEF123456, OPENAI_API_KEY=sk-zzz";
        let shown = failure(secret);
        for leak in ["hunter2", "sk-", "example.com", "OPENAI", "https"] {
            assert!(!shown.contains(leak), "{shown}");
        }
        assert_eq!(shown, "the test failed");
    }

    #[test]
    fn drain_reads_everything_and_keeps_the_head() {
        let big = vec![b'x'; 1 << 20];
        let kept = drain(&big[..]);
        assert_eq!(kept.len(), KEPT);
    }

    #[cfg(windows)]
    #[test]
    fn a_test_that_writes_much_to_stderr_ends_without_waiting_for_the_limit() {
        // About 200 KB on stderr: more than a pipe holds unread.
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/D", "/C", "for /L %i in (1,1,4000) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx 1>&2"]);
        let started = Instant::now();
        let (ok, err) = run_drained(cmd, Duration::from_secs(60), || false).unwrap();
        assert!(ok && err.len() == KEPT);
        assert!(started.elapsed() < Duration::from_secs(50));
    }

    #[test]
    fn only_the_pages_own_ids_are_plain_or_owned() {
        assert!(owns(NOTE) && owns(COPY_GUIDE) && !owns(LAST) && !owns(FIRST - 1));
        assert!(is_plain(NOTE) && is_plain(VALUE + 3) && !is_plain(TEST) && !is_plain(COPY_GUIDE));
    }

    #[test]
    fn estimates_only_apply_on_this_visit_and_missing_runners_are_excluded() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        let mut k = known();
        k.workers[2].model = Some("zai/glm-5.4".into());
        let selected = |st: &AppState, k: &Known| advised(st, k, Task::Build, 100).unwrap().worker.name.clone();
        assert_eq!(selected(&st, &k), "cc-fable");
        set_estimate(&mut st, ESTIMATE + 2, 1);
        assert_eq!(selected(&st, &k), "deepseek-flash");
        k.unavailable.push("deepseek-flash".into());
        assert_eq!(selected(&st, &k), "cc-fable");
        load(&mut st);
        assert!(st.worker_tests.estimates.is_empty());
        assert!(st.worker_tests.running.is_empty());
    }

    #[test]
    fn a_full_page_of_network_warnings_keeps_each_control_distinct() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        let mut k = known();
        let codex = k.workers[1].clone();
        k.workers = (0..MAX).map(|n| Worker { name: format!("worker-{n}"), ..codex.clone() }).collect();
        remember(k);
        for row in rows(&st) {
            if let Row::Toggle { id, .. } = row {
                assert!((NOTE..NOTES).contains(&id));
            }
        }
        remember(demo());
    }
}
