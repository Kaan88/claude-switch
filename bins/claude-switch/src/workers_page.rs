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
use claude_switch_core::workers::{self, Defaults, Worker};
use mdshared_app::job::Job;
use mdshared_ui::settings::{Form, Row};

use crate::state::AppState;

pub const WORKERS: &str = "Workers";

/// The ids of both pages: notes and values first, then the buttons.
const FIRST: u32 = 9000;
const NOTE: u32 = 9000;
const NOTES: u32 = 9100;
const VALUE: u32 = 9100;
const VALUES: u32 = 9300;
const TEST: u32 = 9300;
const TESTS: u32 = 9500;
const COPY_GUIDE: u32 = 9500;
const LAST: u32 = 9501;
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
}

thread_local! {
    static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) };
}

/// Reads `workers.json` and the engines' settings (small files; on the window's thread).
pub(crate) fn read(roots: &claude_switch_core::Roots) -> Known {
    let json = |path: PathBuf| std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let file: serde_json::Value = json(roots.workers_file()).unwrap_or_default();
    let settings: serde_json::Value = json(roots.primary_cli_dir().join("settings.json")).unwrap_or_default();
    let codex_home = std::env::var_os("CODEX_HOME").map_or_else(|| roots.home.join(".codex"), PathBuf::from);
    let codex = std::fs::read_to_string(codex_home.join("config.toml")).unwrap_or_default();
    Known {
        installed: roots.primary_cli_dir().join("mcp-servers").join("workers").is_dir(),
        workers: workers::list(&file).into_iter().take(MAX).collect(),
        defaults: Defaults { claude: workers::claude_default(&settings), codex: workers::codex_default(&codex) },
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

fn known() -> Known {
    KNOWN.with(|k| k.borrow().clone()).unwrap_or_default()
}

/// The tests run from the page, by worker, and how each ended.
#[derive(Default)]
pub struct Tests {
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

fn note(id: &mut u32, text: impl Into<String>) -> Row {
    *id += 1;
    Row::toggle(*id - 1, text, false)
}

/// The rows of Settings › Workers.
pub(crate) fn rows(st: &AppState) -> Vec<Row> {
    let k = known();
    let mut n = NOTE;
    let mut rows = vec![Row::header("Workers")];
    if !k.installed && !st.source.is_demo() {
        rows.extend([
            note(&mut n, "claude-workers is not installed, so there are no workers."),
            note(&mut n, "Everything else in Switch works with Claude Code alone."),
        ]);
    } else if k.workers.is_empty() {
        rows.push(note(&mut n, "No workers are set up yet."));
    } else if !st.config.helpers.workers_on() {
        rows.push(note(&mut n, "Off: switch on \u{201c}Use claude-workers\u{201d} in Settings › OpenCode."));
    }
    let account = account_words(st);
    for (i, w) in k.workers.iter().enumerate() {
        let name = if w.is_default { format!("{} (default)", w.name) } else { w.name.clone() };
        let mut help = format!("{} · effort {}", w.bills(&account), w.effort_shown(&k.defaults));
        if w.read_only {
            help.push_str(" · read-only");
        }
        rows.push(Row::text(VALUE + i as u32, name, w.engine()).help(help));
        if let Some(warning) = w.warning() {
            rows.push(note(&mut n, format!("{}: {}", w.name, warning)));
        }
        rows.push(Row::action(TEST + i as u32, st.worker_tests.line(&w.name), "Test"));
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
        note(&mut n, "Agents are Claude Code's own helpers inside a session (Agents panel)."),
        note(&mut n, "Workers run background jobs a session hands them, through claude-workers."),
        note(&mut n, "A worker is another Claude account, the Codex CLI or an OpenCode agent."),
        note(&mut n, "Their jobs show in the Workers tab; Settings › Workers lists them."),
    ]);
    rows.push(Row::header("What Switch needs"));
    rows.extend([
        note(&mut n, "Claude Code alone: everything else is optional."),
        note(&mut n, "OpenCode: its tabs, and handover notes by a model of your choice."),
        note(&mut n, "claude-workers (with Node.js): workers and the Workers tab."),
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
    if let Some(roots) = st.source.roots() {
        remember(read(roots));
    } else if st.source.is_demo() {
        remember(demo());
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
    use std::io::Read;
    let node = crate::compact_runner::native_program("node").ok_or("Node.js is not installed")?;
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
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| "Node.js could not be started")?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.by_ref().take(4096).read_to_string(&mut err);
                }
                return Err(first_line(&err));
            }
            Ok(None) if started.elapsed() < TEST_LIMIT && !cancelled() => {
                std::thread::sleep(Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the worker did not answer in time".into());
            }
        }
    }
}

/// The reason a test gives, short: its first line.
fn first_line(err: &str) -> String {
    let line = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("the test failed");
    line.chars().take(160).collect()
}

fn refresh(st: &mut AppState) {
    crate::dialogs::refresh_helper_rows(st);
}

impl AppState {
    /// The worker tests that ended: said, and shown on the page. True when one ended.
    pub fn take_worker_tests(&mut self) -> bool {
        let (done, running): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.worker_tests.running).into_iter().partition(|(_, j)| !j.running());
        self.worker_tests.running = running;
        if done.is_empty() {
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
        assert!(joined.contains("releases/latest") && joined.contains("node workers.mjs add"));
        assert!(joined.contains("docs/configuration.md"));
        for word in ["gateway", "Studio", "OpenCode worker"] {
            assert!(!joined.contains(word), "{word}");
        }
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
        KNOWN.with(|k| *k.borrow_mut() = None);
    }

    #[test]
    fn a_failed_test_gives_its_first_line_short() {
        assert_eq!(first_line("\n  Error: no PONG\nLog: x"), "Error: no PONG");
        assert_eq!(first_line(""), "the test failed");
        assert_eq!(first_line(&"x".repeat(500)).len(), 160);
    }

    #[test]
    fn only_the_pages_own_ids_are_plain_or_owned() {
        assert!(owns(NOTE) && owns(COPY_GUIDE) && !owns(LAST) && !owns(FIRST - 1));
        assert!(is_plain(NOTE) && is_plain(VALUE + 3) && !is_plain(TEST) && !is_plain(COPY_GUIDE));
    }
}
