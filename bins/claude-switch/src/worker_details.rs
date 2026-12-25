//! Worker details opened from the current chat's Agents list. Scans, usage and
//! output reads run off the window thread.
//! Nothing here writes the bridge's files; Cancel ends the worker's process tree after a confirm,
//! only while the pid its file names is still the job's, and a message goes through its bridge.
//! A native chat's subagent has its page here too (`agent_view`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_agent::redact::Redactor;
use claude_switch_core::bridge::{self, Ended, Job as BridgeJob, Refused, Scanner, log};
use mdshared_app::job::Job;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::infobar::{InfoBar, Severity, draw_infobar};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::draw_dialog_button;

use mdshared_ui::theme::Palette;

use crate::dialogs::{Dialog, Pending};
use crate::list::now_ms;
use crate::state::{AppState, Target};

pub(crate) mod agent_view;
mod go_on;
pub(crate) mod message;
mod review_view;
mod usage_view;

/// How often the jobs and the shown output are read while the tab shows.
pub const POLL: Duration = Duration::from_secs(1);
/// How many ended jobs the list keeps under the pending ones.
const ENDED: usize = 150;
const PAD: f32 = 24.0;
const LABEL_W: f32 = 104.0;

/// Every job, and the listed ones.
type Jobs = (Arc<Vec<BridgeJob>>, Vec<BridgeJob>, Option<Redactor>, Vec<PathBuf>);
/// The folders read, whether one of them exists, and their jobs.
type ScanResult = (Vec<PathBuf>, bool, io::Result<Jobs>);

/// A job as the tab knows it: its state folder and its id.
pub type JobKey = (PathBuf, String);

fn key(job: &BridgeJob) -> JobKey {
    (job.dir.clone(), job.id.clone())
}

/// The review ledger, table and copied briefs see only the masked values.
fn mask_job(job: &mut BridgeJob, masks: &Redactor) {
    for value in [
        &mut job.label,
        &mut job.worker,
        &mut job.model,
        &mut job.effort,
        &mut job.session,
        &mut job.in_flight,
        &mut job.last_tool,
        &mut job.waiting,
    ] {
        if value.as_ref().is_some_and(|s| masks.worker_text(s) != *s) {
            *value = None;
        }
    }
    if let Some(reply) = &mut job.reply {
        *reply = masks.worker_text(reply);
    }
    if let Some(review) = &mut job.review {
        for line in &mut Arc::make_mut(review).lines {
            // A text is cut to its length before it comes here, perhaps inside a key.
            line.text = masks.ended_text(&masks.text(&line.text));
            line.evidence = masks.ended_text(&masks.text(&line.evidence));
        }
    }
}

/// How long until keys that could not be read are asked for again: the system may ask the user.
const KEYS_AGAIN: Duration = Duration::from_secs(60);

/// The keys to take out of the jobs' texts: the open tabs', and those saved in Settings.
#[derive(Default)]
struct Keys {
    /// Those known so far; a closed tab's stay.
    masks: Redactor,
    /// The lists of findings that were there when the saved keys were last read.
    seen: HashSet<(JobKey, Option<u64>, Option<u64>)>,
    /// When the saved keys could not be read.
    failed: Option<Instant>,
    checked: Option<Instant>,
}

impl Keys {
    /// Hides the keys in `jobs`. `saved` reads those of Settings; it is asked when there is a list
    /// not seen before. While that fails the list is left out, so that it is not saved with a key.
    fn hide(&mut self, jobs: &mut [BridgeJob], open: &Redactor, saved: impl FnOnce() -> Result<Redactor, String>) {
        self.masks.also(open);
        // Running jobs also have a log. Recheck a replaced reply even if the
        // bridge retained the original completion timestamp.
        let version = |job: &BridgeJob| (key(job), job.finished_ms, job.reply.as_ref().map(|_| job.saved_ms));
        if self.failed.is_none_or(|at| at.elapsed() >= KEYS_AGAIN)
            && !jobs.is_empty()
            && (self.failed.is_some()
                || self.checked.is_none_or(|at| at.elapsed() >= KEYS_AGAIN)
                || jobs.iter().map(version).any(|l| !self.seen.contains(&l)))
        {
            match saved() {
                Ok(saved) => {
                    self.masks.also(&saved);
                    self.seen = jobs.iter().map(version).collect();
                    self.failed = None;
                    self.checked = Some(Instant::now());
                }
                Err(e) => {
                    eprintln!("claude-switch: a review's findings are not saved: {e}");
                    self.failed = Some(Instant::now());
                }
            }
        }
        for job in jobs {
            if self.failed.is_some() || !self.seen.contains(&version(job)) {
                job.review = None;
                job.reply = None;
            }
            mask_job(job, &self.masks);
        }
    }
}

/// The keys saved in Settings, by any window.
fn saved_keys(roots: &claude_switch_core::Roots) -> Result<Redactor, String> {
    let (config, damaged) = claude_switch_core::config::load_checked(roots);
    if damaged {
        return Err("The settings could not be read.".into());
    }
    claude_switch_agent::keys::stored(roots, &config.native_agent)
}

#[derive(Default)]
pub struct WorkerDetails {
    /// The state folders read: the default and those the configs set, as last looked up; one
    /// made-up folder in the demo and the tests.
    pub dirs: Vec<PathBuf>,
    /// The folders follow the configs (`bridge_folders`); otherwise `dirs` stays as given.
    configured: bool,
    project: Vec<PathBuf>,
    // A direct chat row only scans configured folders and its own approved project.
    configured_dirs: Vec<PathBuf>,
    chat_project: Vec<PathBuf>,
    /// A look at the configs for the folders, while the tab is hidden.
    look: Option<Job<(Vec<PathBuf>, bool)>>,
    /// One of the folders existed when last looked at (off the window's thread).
    present: bool,
    demo: Option<DemoFolder>,
    scanners: Arc<Mutex<HashMap<PathBuf, Scanner>>>,
    scan: Option<Job<ScanResult>>,
    pub jobs: Vec<BridgeJob>,
    /// Every job read, those too old for the list included: a session or a branch may hold them.
    all: Arc<Vec<BridgeJob>>,
    usage: usage_view::Reads,
    masks: Redactor,
    keys: Arc<Mutex<Keys>>,
    output_masks: Option<Redactor>,
    /// Whose saved keys are hidden too; the demo has none.
    roots: Option<claude_switch_core::Roots>,
    /// The folder was read at least once.
    pub scanned: bool,
    pub error: Option<String>,
    pub selected: Option<String>,
    /// The selected job's folder, when known (a job asked for by id alone has none).
    pub selected_dir: Option<PathBuf>,

    /// The details pane scrolls when the window is too short for the facts and the output.
    details_area: Rect,
    details_scroll: f32,
    full_result: bool,
    details_max: f32,
    output: Option<Output>,
    /// The window's wake, kept from the last poll for reads started between polls.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    cancel: Option<(JobKey, Job<Result<Ended, Refused>>)>,
    /// What is missing for workers, with directions (`helpers::workers_notes`).
    pub notes: Vec<String>,
    /// What the last stop did, for the job it was for.
    notice: Option<(JobKey, Severity, &'static str, String)>,
    /// A job the panel's "Output" asked for by id: when the scan does not list it (old, removed or
    /// from another bridge folder) the tab says so instead of showing the newest job (review of
    /// 2026-12-01, F49).
    asked: Option<String>,
    pub(crate) message: message::Message,
    /// The subagent shown instead of a job.
    pub(crate) agent: Option<agent_view::AgentPage>,
}

impl WorkerDetails {
    pub(crate) fn cancel_pending(&self) -> bool {
        self.cancel.is_some()
    }
}

/// The selected job's output: its event log's tail, read off the window's thread.
struct Output {
    masks: Redactor,
    id: String,
    dir: PathBuf,
    path: PathBuf,
    /// The tail, while no read holds it.
    tail: Option<log::Tail>,
    reading: Option<Job<(log::Tail, io::Result<bool>, bool)>>,
    /// Shown until entries arrive. Polling keeps the last completed read's message visible.
    empty_message: String,
    /// What is drawn: a copy of the tail's entries, and their height at `width`, by push number.
    entries: VecDeque<log::Entry>,
    /// Pending rows follow the numbered history and can change without a new log event.
    history_len: usize,
    pending: log::Pending,
    live: bool,
    heights: VecDeque<f32>,
    first: u64,
    resets: u64,
    /// Reads in a row that did not return their tail (a panic), and the polls still to let go by
    /// before the next try.
    failures: u32,
    wait: u32,
    /// The last read left more of the file than it took: read again at once.
    behind: bool,
    width: f32,
    cut: bool,
    area: Rect,
    offset: f32,
    max: f32,
    follow: bool,
}

/// Polls to skip after the `failures`th failed read in a row.
fn backoff(failures: u32) -> u32 {
    (1u32 << failures.saturating_sub(1).min(5)).min(30)
}

impl Output {
    fn new(job: &BridgeJob) -> Self {
        Self {
            masks: Redactor::default(),
            id: job.id.clone(),
            dir: job.dir.clone(),
            path: job.log.clone(),
            tail: Some(log::Tail::new(&job.log)),
            reading: None,
            empty_message: "Reading…".into(),
            entries: VecDeque::new(),
            history_len: 0,
            pending: log::Pending::default(),
            live: job.live(),
            heights: VecDeque::new(),
            first: 0,
            resets: 0,
            failures: 0,
            wait: 0,
            behind: false,
            width: 0.0,
            cut: false,
            area: Rect::default(),
            offset: 0.0,
            max: 0.0,
            follow: true,
        }
    }

    /// Starts a read of what was appended, unless one runs.
    fn read(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        if self.tail.is_some() && self.wait > 0 {
            return;
        }
        let Some(mut tail) = self.tail.take() else { return };
        let live = self.live;
        match Job::start(wake, move |_, _| {
            let result = if live { tail.read() } else { tail.read_finished() };
            let behind = result.is_ok() && tail.behind();
            (tail, result, behind)
        }) {
            Ok(job) => self.reading = Some(job),
            Err(e) => {
                self.failed();
                self.restart(e.to_string());
            }
        }
    }

    /// The feed timer's turn: a back-off counts down here only, not on another job's wake.
    fn poll_read(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        if self.tail.is_some() && self.wait > 0 {
            self.wait -= 1;
            return;
        }
        self.read(wake);
    }

    /// A read that did not return: the next ones wait 1, 2, 4 ... up to 30 polls, so that a read
    /// that panics every time does not repeat the whole cold read each second.
    fn failed(&mut self) {
        self.failures = self.failures.saturating_add(1);
        self.wait = backoff(self.failures);
        self.behind = false;
    }

    /// A worker that did not return its tail also lost its push numbers and measured rows.
    fn restart(&mut self, message: String) {
        self.tail = Some(log::Tail::new(&self.path));
        self.entries.clear();
        self.history_len = 0;
        self.pending = log::Pending::default();
        self.heights.clear();
        self.first = 0;
        self.resets = 0;
        self.cut = false;
        self.empty_message = message;
    }

    /// Takes a finished read: true when what is drawn changed.
    fn take(&mut self) -> bool {
        let Some(job) = self.reading.as_ref().filter(|j| !j.running()) else { return false };
        let read = job.take();
        self.reading = None;
        let Some((tail, result, behind)) = read else {
            self.failed();
            self.restart("The output read did not finish.".into());
            return true;
        };
        let message = match &result {
            Ok(_) if behind && tail.entries.is_empty() => "Reading…".into(),
            Ok(_) => tail.empty_message().to_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => "No output yet.".into(),
            Err(e) => e.to_string(),
        };
        self.failures = 0;
        self.wait = 0;
        self.behind = behind;
        let changed = matches!(result, Ok(true)) || message != self.empty_message;
        self.empty_message = message;
        if matches!(result, Ok(true)) {
            self.sync(&tail);
        }
        self.tail = Some(tail);
        changed || behind
    }

    /// Copies the tail's entries; keeps the heights of those already measured.
    fn sync(&mut self, tail: &log::Tail) {
        self.trim_pending();
        let first = tail.pushed - tail.entries.len() as u64;
        if tail.resets != self.resets {
            self.resets = tail.resets;
            self.entries.clear();
            self.heights.clear();
            self.first = first;
        }
        while self.first < first && !self.entries.is_empty() {
            self.entries.pop_front();
            self.heights.pop_front();
            self.first += 1;
        }
        self.first = first;
        let have = self.entries.len();
        self.entries.extend(tail.entries.iter().skip(have).cloned());
        self.history_len = self.entries.len();
        self.pending.clone_from(&tail.pending);
        self.entries.extend(self.pending.rows(self.live));
        self.mask_from(have);
        self.cut = tail.cut;
    }

    fn mask_from(&mut self, start: usize) {
        for entry in self.entries.iter_mut().skip(start) {
            for field in [&mut entry.title, &mut entry.text] {
                *field = self.masks.worker_text(field);
            }
        }
    }

    fn trim_pending(&mut self) {
        self.entries.truncate(self.history_len);
        self.heights.truncate(self.history_len);
    }

    fn set_live(&mut self, live: bool) {
        if self.live != live {
            self.live = live;
            self.trim_pending();
            self.entries.extend(self.pending.rows(live));
            self.mask_from(self.history_len);
        }
    }

    fn wheel(&mut self, dy: f32) -> bool {
        let before = self.offset;
        self.offset = (self.offset - dy).clamp(0.0, self.max);
        self.follow = self.offset >= self.max - 1.0;
        self.offset != before
    }
}

impl WorkerDetails {
    /// Reads `dir` alone (the tests).
    #[cfg(test)]
    pub fn new(dir: PathBuf) -> Self {
        Self { present: dir.is_dir(), dirs: vec![dir], ..Default::default() }
    }

    /// Reads every folder the configs set, besides the default (`bridge_folders`).
    pub fn configured() -> Self {
        Self { dirs: vec![bridge::folder()], configured: true, ..Default::default() }
    }

    /// The demo's: made-up jobs in a temporary folder of their own, which goes with the tab.
    #[cfg(test)]
    pub fn demo() -> Self {
        match DemoFolder::write() {
            Ok(demo) => Self { dirs: vec![demo.0.clone()], demo: Some(demo), ..Default::default() },
            Err(e) => Self { error: Some(e.to_string()), ..Default::default() },
        }
    }

    /// A folder existed when last looked at. The look happens off
    /// the window's thread ([`WorkerDetails::look`], the scans): a folder may be slow to answer.
    pub fn available(&self) -> bool {
        self.demo.is_some() || self.present
    }

    pub(crate) fn reachable_from_chat(&self, dir: &Path) -> bool {
        self.configured_dirs.iter().chain(&self.chat_project).any(|d| bridge::folders::same_dir(d, dir))
    }

    pub(crate) fn inventory(&self) -> &[BridgeJob] {
        &self.all
    }

    fn set_project(&mut self, project: Vec<PathBuf>) {
        if self.project != project {
            self.project = project;
            self.invalidate();
        }
    }

    fn add_masks(&mut self, masks: &Redactor) {
        let previous = self.masks.clone();
        self.masks.also(masks);
        if self.masks != previous {
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.output_masks = None;
        self.scan = None;
        self.output = None;
        self.scanned = false;
        self.all = Arc::default();
        self.jobs.clear();
        self.usage = self
            .roots
            .as_ref()
            .map(|roots| usage_view::Reads::kept_in(bridge::ledger::path(roots)))
            .unwrap_or_default();
    }

    fn matching_jobs(&self) -> impl Iterator<Item = &BridgeJob> {
        let id = self.selected.as_deref();
        let dir = self.selected_dir.as_deref();
        self.all
            .iter()
            .filter(move |j| Some(j.id.as_str()) == id && dir.is_none_or(|d| bridge::folders::same_dir(&j.dir, d)))
    }

    fn selected_job(&self) -> Option<&BridgeJob> {
        self.selected.as_ref()?;
        let mut matches = self.matching_jobs();
        let job = matches.next()?;
        matches.next().is_none().then_some(job)
    }

    /// Looks up the folders the configs set, off the window's thread, unless a look or a read runs
    /// (a read looks them up too).
    pub fn look(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        if self.configured && self.look.is_none() && self.scan.is_none() {
            self.look = Job::start(wake, |_, _| {
                let dirs = crate::bridge_folders::dirs();
                let present = dirs.iter().any(|d| d.is_dir());
                (dirs, present)
            })
            .ok();
        }
    }

    /// Reads the folders and the shown output again (each unless a read runs).
    pub fn poll(&mut self, wake: impl Fn() + Send + Sync + Clone + 'static) {
        self.wake = Some(Arc::new(wake.clone()));
        if self.scan.is_none() {
            let (dirs, configured) = (self.dirs.clone(), self.configured);
            let project = self.project.clone();
            let (scanners, demo) = (self.scanners.clone(), self.demo.is_some());
            let (masks, keys, roots) = (self.masks.clone(), self.keys.clone(), self.roots.clone());
            self.scan = Job::start(wake.clone(), move |_, _| {
                let mut dirs = if configured { crate::bridge_folders::dirs() } else { dirs };
                let configured_dirs = dirs.clone();
                for dir in project {
                    if !dirs.iter().any(|d| bridge::folders::same_dir(d, &dir)) {
                        dirs.push(dir);
                    }
                }
                let present = dirs.iter().any(|d| d.is_dir());
                let mut scanners = scanners.lock().unwrap_or_else(|e| e.into_inner());
                let jobs = if demo {
                    bridge::scan_all(&mut scanners, &dirs, usize::MAX, |pid, _| pid != DEMO_GONE)
                } else {
                    bridge::scan_all(&mut scanners, &dirs, usize::MAX, bridge::process::owner_alive)
                };
                // The pending ones come first.
                let jobs = jobs.map(|mut all| {
                    let mut keys = keys.lock().unwrap_or_else(|e| e.into_inner());
                    keys.hide(&mut all, &masks, || roots.as_ref().map_or_else(|| Ok(Redactor::default()), saved_keys));
                    let pending = all.iter().take_while(|j| j.pending()).count();
                    let listed = all.iter().take(pending + ENDED).cloned().collect();
                    (Arc::new(all), listed, keys.failed.is_none().then(|| keys.masks.clone()), configured_dirs)
                });
                (dirs, present, jobs)
            })
            .ok();
        }
        if let Some(output) = &mut self.output {
            output.poll_read(wake.clone());
        }
        let selected = self.selected_job().cloned();
        self.usage.poll(&self.all, selected.as_ref(), wake);
    }

    /// Takes what the reads delivered: true when the tab needs drawing again.
    pub fn take(&mut self) -> bool {
        let mut changed = false;
        if let Some(job) = self.look.as_ref().filter(|j| !j.running()) {
            if let Some((dirs, present)) = job.take() {
                (self.dirs, self.present) = (dirs, present);
            }
            self.look = None;
        }
        if let Some(job) = self.scan.as_ref().filter(|j| !j.running()) {
            let result = job.take();
            self.scan = None;
            changed = true;
            match result {
                Some((dirs, present, Ok(jobs))) => {
                    (self.dirs, self.present) = (dirs, present);
                    (self.all, self.jobs, self.output_masks, self.configured_dirs) = jobs;
                    self.error = None;
                }
                Some((dirs, present, Err(e))) => {
                    (self.dirs, self.present) = (dirs, present);
                    self.jobs.clear();
                    self.all = Arc::default();
                    self.error = Some(e.to_string());
                }
                None => {}
            }
            self.scanned = true;
            let asked_and_gone = self.asked.is_some() && self.asked == self.selected;
            if self.selected_job().is_none() && !asked_and_gone {
                self.selected = self.jobs.first().map(|j| j.id.clone());
                self.selected_dir = self.jobs.first().map(|j| j.dir.clone());
            }
            self.follow_selection();
        }
        let selected = self.selected_job().cloned();
        let wake = self.wake.clone().map(|wake| move || wake());
        changed |= self.usage.take(&self.all, selected.as_ref(), wake);
        self.follow_usage();
        if let Some(output) = &mut self.output {
            changed |= output.take();
            // More of the log waits: do not leave it to the next tick of the feed timer.
            if output.behind
                && output.wait == 0
                && let Some(wake) = self.wake.clone()
            {
                output.read(move || wake());
            }
        }
        if let Some((id, job)) = self.cancel.as_ref().filter(|(_, j)| !j.running()) {
            let id = id.clone();
            let result = job.take();
            self.cancel = None;
            self.notice = Some(match result {
                Some(Ok(ended)) => (id, Severity::Info, "Job stopped", ended_text(&ended)),
                Some(Err(why)) => (id, Severity::Warning, "Not stopped", why.to_string()),
                None => (id, Severity::Warning, "Not stopped", "The stop did not finish.".into()),
            });
            changed = true;
        }
        changed | self.message.take()
    }

    /// The usage shown is the selected job's.
    fn follow_usage(&mut self) {
        if let Some(wake) = self.wake.clone() {
            let selected = self.selected_job().cloned();
            self.usage.follow(&self.all, selected.as_ref(), move || wake());
        }
    }

    /// The output shown is the selected job's.
    fn follow_selection(&mut self) {
        let Some(job) = self.selected_job() else {
            self.output = None;
            return;
        };
        let Some(masks) = &self.output_masks else {
            self.output = None;
            return;
        };
        let live = job.live();
        if self.output.as_ref().is_none_or(|o| o.id != job.id || o.dir != job.dir) {
            self.output = Some(Output::new(job));
        } else if let Some(output) = &mut self.output {
            output.set_live(live);
        }
        if let Some(o) = &mut self.output
            && &o.masks != masks
        {
            o.masks = masks.clone();
            o.mask_from(0);
            o.heights.clear();
        }
    }

    /// Selects the job a panel's "Output" button names (in `dir` when known); if it is not listed
    /// the tab says so.
    pub fn select_asked(&mut self, id: &str, dir: Option<&Path>) {
        self.select_in(id, dir);
        self.asked = Some(id.to_owned());
    }

    fn unavailable_message(&self) -> Option<&'static str> {
        let mut matches = self.matching_jobs();
        if matches.next().is_some() {
            if matches.next().is_some() {
                return Some("Multiple worker folders contain this job ID.");
            }
            // Only report a failed read after a scan found the job. Never display
            // the underlying error, which could itself contain sensitive text.
            return self
                .output_masks
                .is_none()
                .then_some("Output hidden because Switch could not read Settings or a saved key.");
        }
        if !self.available() {
            Some("Waiting for the worker folder…")
        } else if self.error.is_some() {
            Some("Could not read worker jobs.")
        } else if self.asked_is_gone() {
            Some("This job’s output is no longer kept.")
        } else {
            self.scanned.then_some("Job unavailable.")
        }
    }

    /// Whether the job asked for is not among the jobs read (only once they were read).
    fn asked_is_gone(&self) -> bool {
        self.scanned && self.asked.is_some() && self.asked == self.selected && self.matching_jobs().next().is_none()
    }

    #[cfg(test)]
    pub fn select(&mut self, id: &str) {
        self.select_in(id, None);
    }

    /// Selects the job `id` of the folder `dir` (any folder's when `None`).
    pub fn select_in(&mut self, id: &str, dir: Option<&Path>) {
        if self.asked.as_deref() != Some(id) {
            self.asked = None;
        }
        let dir = dir.map(Path::to_path_buf);
        if self.selected.as_deref() != Some(id) || self.selected_dir != dir {
            self.selected = Some(id.to_owned());
            self.selected_dir = dir;
            self.details_scroll = 0.0;
            self.full_result = false;
            self.follow_selection();
            self.follow_usage();
        }
    }

    /// The wheel: the output scrolls first, and at its end the details around it.
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if let Some(page) = &mut self.agent {
            return page.wheel(x, y, dy);
        }
        if let Some(output) = self.output.as_mut().filter(|o| o.area.contains(x, y))
            && output.wheel(dy)
        {
            return true;
        }
        if self.details_area.contains(x, y) {
            let before = self.details_scroll;
            self.details_scroll = (self.details_scroll - dy).clamp(0.0, self.details_max);
            return self.details_scroll != before;
        }
        false
    }
}

fn ended_text(ended: &Ended) -> String {
    let under = match ended.count.saturating_sub(1) {
        0 => String::new(),
        1 => " and 1 process under it".into(),
        n => format!(" and {n} processes under it"),
    };
    let after = if ended.owner_there {
        "The bridge sees its worker end and marks the job ended."
    } else {
        "Its server is gone, so its file still says running."
    };
    let were = if under.is_empty() { "was" } else { "were" };
    format!("The worker (process {}){under} {were} stopped. {after}", ended.pid)
}

/// The demo's owner pid that is "gone".
const DEMO_GONE: u32 = 999_999;

/// The demo's made-up state folder, under the temporary folder, removed when the tab goes.
struct DemoFolder(PathBuf);

impl Drop for DemoFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
impl DemoFolder {
    fn write() -> io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let dir = loop {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("claude-switch-demo-workers-{}-{serial}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let demo = Self(dir);
        demo_jobs(&demo.0, now_ms())?;
        Ok(demo)
    }
}

/// Writes made-up jobs and logs into `dir`, as if the bridge had run them around `now`.
#[cfg(test)]
pub(crate) fn demo_jobs(dir: &Path, now: u64) -> io::Result<()> {
    use serde_json::json;
    let me = std::process::id();
    let jobs = [
        (
            "job_k3x_4-tile-cache",
            "running",
            "flash",
            "deepseek/deepseek-v4-flash",
            "trail-planner",
            95,
            me,
            None,
            "bash",
        ),
        ("job_k3x_3-readme", "running", "claude-sonnet", "claude-code/sonnet", "notes", 610, DEMO_GONE, None, "Edit"),
        ("job_k3x_5-lint", "queued", "flash", "deepseek/deepseek-v4-flash", "pixel-forge", 20, me, None, ""),
        (
            "job_k3x_2-search-fuzz",
            "done",
            "flash",
            "deepseek/deepseek-v4-flash",
            "pixel-forge",
            3_400,
            me,
            Some(2_900),
            "read",
        ),
        ("job_k3x_1-crlf", "failed", "pro", "deepseek/deepseek-v4-pro", "notes", 7_800, me, Some(7_000), "grep"),
    ];
    for (id, status, worker, model, folder, ago_s, owner, ended_ago_s, tool) in jobs {
        let started = now - ago_s * 1000;
        let label = id.split_once('-').map_or("", |(_, l)| l).replace('-', " ");
        let mut state = json!({
            "id": id, "owner": owner, "status": status, "started": started,
            "directory": format!("C:\\Users\\demo\\Desktop\\{folder}"), "label": label,
            "worker": worker, "model": model, "lastTool": tool, "files": [], "reply": "", "ok": status == "done",
            "session": if status == "queued" { String::new() } else { format!("demo-{folder}") },
        });
        if status != "queued" {
            state["running"] = json!(started + 2_000);
            state["childPid"] = json!(40_000 + ago_s);
            state["lastEvent"] = json!(now - 4_000);
        } else {
            state["waiting"] = json!("2 jobs run at once on this machine");
        }
        if let Some(ago) = ended_ago_s {
            state["finished"] = json!(now - ago * 1000);
        }
        if status == "running" && owner == me {
            state["inFlight"] = json!({"label": "bash cargo test -p tiles", "since": now - 9_000});
        }
        std::fs::write(dir.join(format!("{id}.json")), state.to_string())?;
    }
    let opencode = [
        json!({"type":"step_start","part":{"type":"step-start"}}),
        json!({"type":"text","part":{"type":"text","text":"I'll find where tiles are evicted, then run the cache tests."}}),
        json!({"type":"tool_use","part":{"tool":"grep","state":{"status":"completed","title":"evict","input":{"pattern":"evict"}}}}),
        json!({"type":"tool_use","part":{"tool":"read","state":{"status":"completed","title":"src/tiles/cache.rs","input":{}}}}),
        json!({"type":"step_finish","part":{"id":"p1","type":"step-finish","tokens":{"input":9_120,"output":412,"reasoning":260,"cache":{"read":14_336,"write":0}}}}),
        json!({"type":"text","part":{"type":"text","text":"Eviction picks the tile with the oldest file time. Two tiles written in the same tick get the same time on Windows, so the order is not exact. A use counter fixes that."}}),
        json!({"type":"tool_use","part":{"tool":"edit","state":{"status":"completed","title":"src/tiles/cache.rs","input":{}}}}),
        json!({"type":"tool_use","part":{"tool":"bash","state":{"status":"error","input":{"command":"cargo test -p tiles cache"},"error":"1 test failed"}}}),
        json!({"type":"text","part":{"type":"text","text":"One test still expects file times. I'll update it and run the suite again."}}),
        json!({"type":"tool_use","part":{"tool":"bash","state":{"status":"running","input":{"command":"cargo test -p tiles"}}}}),
    ];
    let claude = [
        json!({"type":"system","subtype":"init","model":"claude-sonnet"}),
        json!({"type":"assistant","message":{"content":[{"type":"text","text":"I'll rewrite the quick start, then add one example per endpoint."},{"type":"tool_use","name":"Read","input":{"file_path":"README.md"}}]}}),
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"README.md"}}]}}),
    ];
    let lines = |events: &[serde_json::Value]| events.iter().map(|e| format!("{e}\n")).collect::<String>();
    std::fs::write(dir.join("job_k3x_4-tile-cache.jsonl"), lines(&opencode))?;
    std::fs::write(dir.join("job_k3x_3-readme.jsonl"), lines(&claude))?;
    std::fs::write(dir.join("job_k3x_2-search-fuzz.jsonl"), lines(&opencode[..7]))?;
    std::fs::write(dir.join("job_k3x_1-crlf.jsonl"), lines(&opencode[..3]))?;
    Ok(())
}

/// What is installed for workers: claude-workers' folder, Node.js, the Codex and OpenCode CLIs,
/// and the saved workers by what runs them.
pub(crate) fn pieces(roots: &claude_switch_core::Roots) -> claude_switch_core::helpers::Pieces {
    let file = std::fs::read(roots.workers_file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let (codex_workers, opencode_workers, claude_workers) =
        claude_switch_core::helpers::count_workers(&file.unwrap_or_default());
    claude_switch_core::helpers::Pieces {
        workers: roots.primary_cli_dir().join("mcp-servers").join("workers").is_dir(),
        node: crate::compact_runner::on_path("node").is_some(),
        codex: std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path)
                .any(|dir| ["codex.exe", "codex.cmd", "codex"].iter().any(|n| dir.join(n).is_file()))
        }),
        opencode: crate::compact_runner::opencode().is_ok(),
        codex_workers,
        opencode_workers,
        claude_workers,
        windows: cfg!(windows),
        installer_released: claude_switch_core::helpers::INSTALLER_RELEASED,
    }
}

impl AppState {
    pub fn check_workers_folder(&mut self) -> bool {
        if !self.source.is_demo() {
            self.set_bridge_files();
            let wake = Arc::new(self.wake_fn());
            self.workers.look(move || wake());
        }
        self.tabs.workers_shown()
    }

    pub(crate) fn open_other_job(&mut self, job: &str, dir: &Path) {
        self.workers.agent = None;
        self.workers.message.focused = false;
        self.workers.select_asked(job, Some(dir));
        self.tabs.worker_details = true;
        self.poll_workers();
    }

    // Other jobs spans chats. A direct link from a row stays within that chat's approvals.
    fn worker_sessions(&self) -> Vec<Arc<claude_switch_agent::Session>> {
        self.native_lives
            .keys()
            .filter(|&&id| self.tabs.other_jobs.is_some() || self.tabs.active == Some(id))
            .filter_map(|&id| self.native_session(id))
            .collect()
    }

    pub(crate) fn open_worker_details(&mut self, tab: u64, job: &str, dir: Option<&Path>) {
        if self.tabs.active != Some(tab) {
            return;
        }
        self.tab_pointer_lost(Some(tab));
        self.workers.agent = None;
        self.workers.message.focused = false;
        self.workers.select_asked(job, dir);
        self.tabs.worker_details = true;
        self.poll_workers();
    }

    /// [`Self::open_worker_details`] with the whole result.
    pub(crate) fn open_worker_result(&mut self, tab: u64, job: &str, dir: Option<&Path>) {
        self.open_worker_details(tab, job, dir);
        self.workers.full_result = true;
    }

    /// [`Self::open_worker_details`] with the message box ready to type in.
    pub(crate) fn open_worker_message(&mut self, tab: u64, job: &str, dir: Option<&Path>) {
        self.open_worker_details(tab, job, dir);
        self.workers.message.focused = self.tabs.worker_details;
    }

    /// Whether a job's folder may still be acted in: one the configs name now, or one the chats
    /// shown approved. For a worker thread, since it reads the configs again.
    fn worker_folder_check(&self) -> impl Fn(&Path) -> bool + Send + use<> {
        let configured = self.workers.configured;
        let sessions = self.worker_sessions();
        move |dir: &Path| {
            !configured
                || crate::bridge_folders::dirs_now().iter().any(|d| bridge::folders::same_dir(d, dir))
                || sessions.iter().any(|s| s.worker_state_dirs().iter().any(|d| bridge::folders::same_dir(d, dir)))
        }
    }
    #[cfg(test)]
    pub fn start_demo_workers(&mut self) {
        self.workers = WorkerDetails::demo();
        self.tabs.open(
            crate::tabs::NewTab { label: "Chat".into(), color: [0; 3], session: None, account: None },
            crate::term::Term::empty((70, 24)),
        );
        self.tabs.worker_details = true;
    }

    /// The real bridge's folder, at start (the demo keeps its own or none).
    pub fn start_workers(&mut self) {
        if let Some(roots) = self.source.roots().cloned() {
            self.workers = WorkerDetails::configured();
            self.workers.usage = usage_view::Reads::kept_in(bridge::ledger::path(&roots));
            self.workers.roots = Some(roots);
            // The plans are read from the folders these files set.
            self.set_bridge_files();
            crate::workers_page::start_read(self);
        }
        self.check_workers_folder();
        self.poll_workers();
    }

    /// The feed timer's turn for the worker view and active Claude goals' verified worker launches.
    /// The global Workers inventory is only polled while the worker view is shown; active goals
    /// read their own verified job files directly via `GoalJobWatch`.
    pub fn poll_workers(&mut self) -> bool {
        let mut polled = false;
        let mut goal_ids: Vec<String> = self
            .tabs
            .list
            .iter()
            .filter_map(|t| {
                let goal = t.goal.as_ref().filter(|g| g.active())?;
                let pane = t.pane.as_ref()?;
                Some(pane.running_worker_job_ids(goal))
            })
            .flatten()
            .collect();
        goal_ids.sort();
        goal_ids.dedup();
        if !goal_ids.is_empty() {
            let wake = Arc::new(self.wake_fn());
            polled |= self.goal_jobs.poll(goal_ids, move || wake());
        } else {
            self.goal_jobs.clear();
        }
        if self.agent_page_tab().is_some() {
            return polled | self.agent_page_ticks();
        }
        if self.tabs.workers_shown() {
            let wake = Arc::new(self.wake_fn());
            let mut masks = Redactor::default();
            for session in self.native_lives.keys().filter_map(|&id| self.native_session(id)) {
                masks.also(&session.redactor());
            }
            let mut project: Vec<_> = self.worker_sessions().iter().flat_map(|s| s.worker_state_dirs()).collect();
            project.sort();
            project.dedup();
            self.workers.chat_project = self
                .tabs
                .active
                .and_then(|id| self.native_session(id))
                .map(|s| s.worker_state_dirs())
                .unwrap_or_default();
            self.workers.set_project(project);
            self.workers.add_masks(&masks);
            self.workers.poll(move || wake());
            polled = true;
        }
        polled
    }

    pub fn take_workers(&mut self) -> bool {
        let ending = self.workers.cancel.is_some();
        let changed = self.goal_jobs.take() | self.workers.take();
        // Asked from a box in the chat: its page, which says how it went, is not shown.
        if ending
            && self.workers.cancel.is_none()
            && !self.tabs.worker_details
            && let Some((_, _, title, text)) = &self.workers.notice
        {
            self.toast(format!("{title}. {text}"), Instant::now());
        }
        changed
    }

    /// The config files the bridge's folders are read from: OpenCode's, each account's
    /// `.claude.json` and the `.mcp.json` of the folders open in Claude tabs.
    fn set_bridge_files(&self) {
        let Some(roots) = self.source.roots() else { return };
        let accounts = &self.config.accounts;
        let mut projects: Vec<(PathBuf, claude_switch_core::Account)> = Vec::new();
        // Claude tabs only (they have a launch folder), each with the account it runs as: a
        // `.mcp.json` counts only for the servers that account approved for the folder.
        for tab in self.tabs.list.iter().filter(|t| t.cwd.is_some()) {
            let account = match tab.account.as_deref() {
                Some(a) => accounts.iter().find(|x| x.slug == a || x.name == a),
                None => accounts.iter().find(|x| x.primary),
            };
            let folder = tab.pane.as_ref().map(|p| p.folder().to_path_buf()).or_else(|| tab.cwd.clone());
            if let (Some(folder), Some(account)) = (folder, account)
                && !projects.iter().any(|(f, a)| *f == folder && a.slug == account.slug)
            {
                projects.push((folder, account.clone()));
            }
        }
        let files = crate::bridge_folders::files(roots, accounts, &projects);
        crate::bridge_folders::set_files(&roots.home, files);
    }

    pub fn workers_key(&mut self, name: &KeyName) -> bool {
        match name {
            KeyName::Escape => {
                self.tabs.back_from_workers();
                true
            }
            _ => false,
        }
    }

    /// A click on a row or on Cancel.
    pub fn workers_activate(&mut self, t: Target) {
        if self.workers.agent.is_some() && self.tabs.worker_details {
            return self.agent_activate(t);
        }
        match t {
            Target::WorkerSend => self.send_worker_message(),
            Target::WorkerBack => self.tabs.back_from_workers(),
            Target::WorkerResult => self.workers.full_result = !self.workers.full_result,
            Target::WorkerCall => {
                let Some(job) = self.workers.selected_job() else { return };
                let Some(tab) = self.tabs.active.and_then(|id| self.tabs.get_mut(id)) else { return };
                if tab.opencode_chat.as_mut().is_some_and(|p| p.show_worker_call(&job.id))
                    || tab.pane.as_mut().is_some_and(|p| p.show_worker_call(&job.id))
                {
                    self.tabs.worker_details = false;
                    self.tabs.other_jobs = None;
                } else {
                    self.workers.notice = Some((
                        key(job),
                        Severity::Info,
                        "Call unavailable",
                        "The call is no longer in this chat.".into(),
                    ));
                }
            }
            Target::WorkerCancel => self.ask_cancel_worker(),
            Target::WorkerContinue | Target::WorkerFresh | Target::WorkerReview | Target::WorkerCheck => {
                let Some(job) = self.workers.selected_job() else { return };
                let Some(facts) = self.workers.usage.of(job) else { return };
                let branch = facts.branch.as_ref().map(|(name, _)| name.as_str());
                let (text, title) = match t {
                    Target::WorkerContinue => (go_on::continue_text(job), "Request to continue copied"),
                    Target::WorkerReview => (review_view::full_text(job, &facts.change), "Review brief copied"),
                    Target::WorkerCheck => (review_view::check_text(job, &facts.change), "Check brief copied"),
                    _ => (go_on::fresh_text(job, branch, &facts.change), "Brief copied"),
                };
                if !cfg!(test) && !mdshared_ui::platform::set_clipboard_text(&self.workers.masks.text(&text)) {
                    self.workers.notice = Some((key(job), Severity::Warning, "Could not copy", "Try again.".into()));
                    return;
                }
                let then = "Fill it in and paste it in the chat that starts your workers. Nothing was started.";
                self.workers.notice = Some((key(job), Severity::Info, title, then.into()));
            }
            Target::WorkerCopy => {
                if let Some(text) = self.worker_output_text() {
                    let copied = mdshared_ui::platform::set_clipboard_text(&text);
                    if let Some(job) = self.workers.selected_job().map(key) {
                        self.workers.notice = Some(if copied {
                            (job, Severity::Info, "Output copied", String::new())
                        } else {
                            (job, Severity::Warning, "Could not copy", "Try again.".into())
                        });
                    }
                }
            }
            _ => {}
        }
    }

    /// The selected job's output as the pane shows it, when there is any.
    pub(crate) fn worker_output_text(&self) -> Option<String> {
        let job = self.workers.selected_job()?;
        let o = self.workers.output.as_ref().filter(|o| o.id == job.id && o.dir == job.dir && !o.entries.is_empty())?;
        Some(self.workers.masks.text(&output_text(&o.entries, o.cut)).into_owned())
    }

    fn ask_cancel_worker(&mut self) {
        let Some(job) = self.workers.selected_job() else { return };
        let (dir, id) = key(job);
        let refused =
            |why: Refused| Some(((dir.clone(), id.clone()), Severity::Warning, "Not stopped", why.to_string()));
        // Only a job of a folder the configs still name (and `bridge::folders` allowed) is ended.
        if !self.workers.dirs.iter().any(|d| bridge::folders::same_dir(d, &dir)) {
            self.workers.notice = refused(Refused::Unreadable("its state folder is no longer one Switch reads".into()));
            return;
        }
        if job.state == bridge::State::Queued {
            self.workers.notice = refused(Refused::Queued);
            return;
        }
        let Some(pid) = job.child_pid else {
            self.workers.notice = refused(Refused::NoProcess);
            return;
        };
        let Some(owner_pid) = job.owner else {
            self.workers.notice = refused(Refused::NotTheJobs(pid));
            return;
        };
        let worker_started_ms = if self.workers.demo.is_some() {
            job.started_ms
        } else {
            match bridge::process::lookup(pid) {
                bridge::process::Lookup::Created(ms) => ms,
                bridge::process::Lookup::Gone => {
                    self.workers.notice = refused(Refused::Ended(pid));
                    return;
                }
                bridge::process::Lookup::Unknown => {
                    self.workers.notice = refused(Refused::Unknown(pid));
                    return;
                }
            }
        };
        let target = bridge::CancelTarget { dir, id: id.clone(), owner_pid, worker_pid: pid, worker_started_ms };
        let gone = if job.owner_gone {
            " Its server is gone, so its file will still say running."
        } else {
            " The bridge then marks it ended."
        };
        self.dialog = Some(Dialog::Confirm {
            title: "Stop this job?".into(),
            text: format!(
                "Stops the worker of \"{}\" (process {pid}) and the processes it started, if that process is still the job's. Edits it already made stay on disk.{gone}",
                job.name()
            ),
            ok: "Stop job".into(),
            then: Pending::CancelWorker(target),
        });
    }

    /// After the confirm: ends the job's process tree on a worker thread.
    pub fn cancel_worker(&mut self, target: bridge::CancelTarget) {
        let job = (target.dir.clone(), target.id.clone());
        if self.workers.demo.is_some() {
            self.workers.notice = Some((job, Severity::Info, "Not stopped", "The demo stops nothing.".into()));
            return;
        }
        self.end_worker(job, move || Ok(target));
    }

    /// Stop, confirmed in the job's box: the process with the number it had when the user was asked.
    pub(crate) fn stop_worker_job(&mut self, id: String, dir: PathBuf, owner_pid: u32, worker_pid: u32, now: Instant) {
        if self.workers.cancel.is_some() {
            self.toast("Another job is being stopped. Try again in a moment.".into(), now);
            return;
        }
        self.end_worker((dir.clone(), id.clone()), move || {
            use bridge::process::Lookup;
            let worker_started_ms = match bridge::process::lookup(worker_pid) {
                Lookup::Created(ms) => ms,
                Lookup::Gone => return Err(Refused::Ended(worker_pid)),
                Lookup::Unknown => return Err(Refused::Unknown(worker_pid)),
            };
            Ok(bridge::CancelTarget { dir, id, owner_pid, worker_pid, worker_started_ms })
        });
    }

    fn end_worker(
        &mut self,
        job: JobKey,
        target: impl FnOnce() -> Result<bridge::CancelTarget, Refused> + Send + 'static,
    ) {
        let approved = self.worker_folder_check();
        let dir = job.0.clone();
        if let Ok(j) = Job::start(self.wake_fn(), move |_, _| {
            if !approved(&dir) {
                return Err(Refused::Unreadable("the folder is no longer approved".into()));
            }
            bridge::cancel(&target()?, bridge::process::owner_alive)
        }) {
            self.workers.cancel = Some((job, j));
        }
    }
}

/// Keep the chat selected while its worker output and the job facts are open.
pub fn draw(st: &mut AppState, p: &mut Painter, area: Rect) {
    let pal = *st.pal();
    let back = Rect::new(area.x + 12., area.y + 6., 130., 30.);
    let target = Target::WorkerBack;
    draw_dialog_button(p, &pal, back, "‹ Agents", false, st.hover == Some(target), st.pressed == Some(target));
    st.hits.push((back, target));
    let area = Rect::new(area.x, area.y + 42., area.w, (area.h - 42.).max(0.));
    let wide = area.w >= 850.;
    let facts = if wide { (area.w * 0.4).clamp(380., 540.) } else { area.w };
    if st.workers.agent.is_some() {
        return agent_view::draw(st, p, &pal, area, wide, facts);
    }
    let area = message::draw(st, p, &pal, area);
    let side = Rect::new(area.right() - facts, area.y, facts, area.h);
    if wide {
        let main = Rect::new(area.x, area.y, area.w - facts, area.h);
        p.fill(main, pal.page);
        if let Some(job) = st.workers.selected_job().cloned() {
            p.text(Face::Semibold, 17., main.x + PAD, main.y + 24., job.name(), pal.text, main.w - 2. * PAD);
            output_section(st, p, &pal, main, &job, main.y + 50., 0.);
        }
        p.fill(Rect::new(main.right() - p.px(), main.y, p.px(), main.h), pal.line);
    }
    draw_details(st, p, &pal, side, !wide);
}

fn state_color(pal: &Palette, job: &BridgeJob) -> mdshared_ui::gfx::Rgb {
    use bridge::State;
    match &job.state {
        _ if job.pending() && job.owner_gone => pal.warn,
        State::Running => pal.accent,
        State::Failed | State::TimedOut => pal.warn,
        _ => pal.muted,
    }
}

fn row_who(job: &BridgeJob) -> String {
    let effort = crate::workers_page::bridge_job_effort(job);
    [job.worker.as_deref(), job.model.as_deref(), Some(effort.as_str())]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// One fact of a page: its label and its value; returns the height.
#[allow(clippy::too_many_arguments)]
fn fact_line(
    p: &mut Painter,
    pal: &Palette,
    x: f32,
    y: f32,
    w: f32,
    label: &str,
    value: &str,
    ink: mdshared_ui::gfx::Rgb,
) -> f32 {
    p.text(Face::Ui, 12., x, y + 9., label, pal.muted, LABEL_W - 8.);
    p.text(Face::Ui, 13., x + LABEL_W, y + 9., value, ink, w - LABEL_W);
    22.
}

/// A page's buttons from `y`, on as many lines as they need; returns where they end.
fn buttons(
    st: &mut AppState,
    p: &mut Painter,
    pal: &Palette,
    x: f32,
    mut y: f32,
    w: f32,
    row: &[(Target, &str)],
) -> f32 {
    let mut bx = x;
    for &(target, label) in row {
        let width = (p.measure(Face::Semibold, 13., label) + 28.).min(w);
        if bx + width > x + w {
            bx = x;
            y += 36.;
        }
        let r = Rect::new(bx, y, width, 30.);
        draw_dialog_button(p, pal, r, label, false, st.hover == Some(target), st.pressed == Some(target));
        st.hits.push((r, target));
        bx += width + 6.;
    }
    y + 30.
}

fn detail_facts(job: &BridgeJob, now: u64) -> [(&'static str, String); 8] {
    let mut state = job.state_word().to_owned();
    if let Some(waiting) = job.waiting.as_deref().filter(|_| job.state == bridge::State::Queued) {
        state = format!("{state} ({waiting})");
    }
    let tool = match (&job.in_flight, &job.last_tool) {
        (Some(now), _) if job.live() => format!("{now} (running)"),
        (_, Some(last)) => last.clone(),
        _ => "none".into(),
    };
    [
        ("Worker", job.worker.clone().unwrap_or_else(|| "unknown".into())),
        ("Model", job.model.clone().unwrap_or_else(|| "unknown".into())),
        ("Effort", crate::workers_page::bridge_job_effort(job)),
        ("Folder", job.directory.display().to_string()),
        ("State", state),
        (if job.live() { "Running for" } else { "Ran for" }, log::duration(job.elapsed_ms(now) / 1000)),
        ("Last tool", tool),
        ("Process", job.child_pid.map_or_else(|| "none yet".into(), |p| p.to_string())),
    ]
}

fn draw_details(st: &mut AppState, p: &mut Painter, pal: &Palette, area: Rect, inline: bool) {
    p.fill(area, pal.page);
    st.workers.details_area = area;
    let Some(job) = st.workers.selected_job().cloned() else {
        let text = st.workers.unavailable_message().unwrap_or_default();
        p.paragraph_wrapped(
            Face::Ui,
            13.0,
            area.x + PAD,
            area.y + 40.,
            (area.w - 2. * PAD).max(40.),
            text,
            pal.muted,
            Wrap::Words,
        );
        if let Some(o) = &mut st.workers.output {
            o.area = Rect::default();
        }
        return;
    };
    let clip = p.clip(area);
    let first_hit = st.hits.len();
    let x = area.x + PAD;
    let w = (area.w - 2.0 * PAD).max(40.0);
    let offset = st.workers.details_scroll;
    let mut y = area.y + 22.0 - offset;
    y += p.paragraph_wrapped(Face::Semibold, 18.0, x, y, w, job.name(), pal.text, Wrap::Words) + 4.0;
    p.text(Face::Mono, 11.5, x, y + 8.0, &job.id, pal.faint, w);
    y += 26.0;
    p.text(Face::Ui, 12., x, y, &row_who(&job), pal.muted, w);
    y += 20.;
    let now = now_ms();
    for (label, time) in [("Started", Some(job.started_ms)), ("Finished", job.finished_ms)] {
        if let Some(time) = time.filter(|t| *t != 0) {
            y += fact_line(p, pal, x, y, w, label, &crate::details::local_date_time(time), pal.text);
        }
    }
    let facts = detail_facts(&job, now);
    for (label, value) in facts {
        if matches!(value.as_str(), "" | "none" | "none yet" | "unknown") {
            continue;
        }
        let color = if label == "State" { state_color(pal, &job) } else { pal.text };
        y += fact_line(p, pal, x, y, w, label, &value, color);
    }
    y += 12.0;
    let mut row = Vec::new();
    if st.tabs.other_jobs.is_none() {
        row.push((Target::WorkerCall, "Show call"));
    }
    if job.reply.is_some() {
        row.push((Target::WorkerResult, if st.workers.full_result { "Less" } else { "Full result" }));
    }
    y = buttons(st, p, pal, x, y, w, &row) + 12.;
    if let Some(reply) = &job.reply {
        let preview;
        let text = if st.workers.full_result {
            reply.as_str()
        } else {
            preview = reply.lines().take(4).collect::<Vec<_>>().join("\n").chars().take(320).collect::<String>();
            &preview
        };
        y += p.paragraph_wrapped(Face::Ui, 13., x, y, w, text, pal.text, Wrap::Words) + 16.;
    }
    if let Some((_, severity, title, text)) =
        st.workers.notice.clone().filter(|((dir, id), ..)| *id == job.id && *dir == job.dir)
    {
        let bar = InfoBar::new(severity, title, text).closable(false);
        let h = bar.height(p, w);
        draw_infobar(p, pal, Rect::new(x, y, w, h), &bar, None);
        y += h + 12.0;
    }
    if job.pending() {
        let busy = st.workers.cancel.is_some();
        let label = if busy { "Stopping\u{2026}" } else { "Stop\u{2026}" };
        let r = Rect::new(x, y, (p.measure(Face::Semibold, 13.0, label) + 32.0).round(), 32.0);
        let t = Target::WorkerCancel;
        if busy {
            mdshared_ui::overlay::draw_dialog_button_disabled(p, pal, r, label, false);
        } else {
            draw_dialog_button(p, pal, r, label, false, st.hover == Some(t), st.pressed == Some(t));
            st.hits.push((r, t));
        }
        y += 32.0 + 22.0;
    }
    p.fill(Rect::new(x, y - 8.0, w, p.px()), pal.line);
    let usage = st.workers.usage.of(&job);
    y += usage_view::draw(p, pal, x, y, w, usage) + 18.0;
    if let Some((last, requests)) = usage.and_then(|f| Some((f.large?, f.job.usage.as_ref()?.requests))) {
        p.fill(Rect::new(x, y - 8.0, w, p.px()), pal.line);
        y += go_on::draw(st, p, pal, Rect::new(x, y, w, 0.0), &last, requests) + 18.0;
    }
    // Work that still goes on is not ready for a review.
    let change = st.workers.usage.of(&job).filter(|f| !f.live).map(|f| f.change.clone());
    if let Some(change) = change {
        p.fill(Rect::new(x, y - 8.0, w, p.px()), pal.line);
        y += review_view::draw(st, p, pal, Rect::new(x, y, w, 0.0), &change) + 18.0;
    }
    p.fill(Rect::new(x, y - 8.0, w, p.px()), pal.line);
    let bottom = if inline { output_section(st, p, pal, area, &job, y, offset) } else { y };
    let content = bottom + 12.0 + offset - area.y;
    st.workers.details_max = (content - area.h).max(0.0);
    for (r, _) in &mut st.hits[first_hit..] {
        let bottom = r.bottom().min(area.bottom());
        r.y = r.y.max(area.y);
        r.h = (bottom - r.y).max(0.0);
    }
    if let Some((track, thumb)) = mdshared_ui::scroll::scrollbar(area, content, area.h, offset) {
        mdshared_ui::scroll::draw_scrollbar(p, pal, track, thumb, false);
    }
    p.restore(clip);
}

fn output_section(
    st: &mut AppState,
    p: &mut Painter,
    pal: &Palette,
    area: Rect,
    job: &BridgeJob,
    mut y: f32,
    offset: f32,
) -> f32 {
    let x = area.x + PAD;
    let w = (area.w - 2. * PAD).max(40.);
    p.text(
        Face::Semibold,
        13.0,
        x,
        y + 10.0,
        if job.live() { "Live output" } else { "Output and result" },
        pal.text,
        w,
    );
    if st.workers.output.as_ref().is_some_and(|o| o.id == job.id && o.dir == job.dir && !o.entries.is_empty()) {
        let label = "Copy output";
        let bw = (p.measure(Face::Ui, 12.0, label) + 20.0).round();
        let r = Rect::new(x + w - bw, y - 2.0, bw, 24.0);
        let t = Target::WorkerCopy;
        draw_dialog_button(p, pal, r, label, false, st.hover == Some(t), st.pressed == Some(t));
        st.hits.push((r, t));
    }
    y += 26.0;
    // The rest of the pane, but never so short that the output has no room: in a short window
    // the details scroll to show it whole.
    let rest = area.bottom() - (y + offset) - 12.0;
    let region = Rect::new(x, y, w, rest.max((area.h - 60.0).min(240.0)).max(0.0));
    if let Some(output) = st.workers.output.as_mut().filter(|o| o.id == job.id && o.dir == job.dir) {
        draw_output(p, pal, region, area, output);
    } else if let Some(message) = st.workers.unavailable_message() {
        p.paragraph_wrapped(Face::Ui, 13., x, y, w, message, pal.warn, Wrap::Words);
    }
    region.bottom()
}

const ENTRY_TEXT: f32 = 13.0;
const LINE_H: f32 = 20.0;

/// The height an entry takes at `width`.
fn entry_height(p: &mut Painter, e: &log::Entry, width: f32) -> f32 {
    use log::Kind;
    match e.kind {
        Kind::Tool | Kind::Note => LINE_H,
        Kind::Text => p.paragraph_height_wrapped(Face::Ui, ENTRY_TEXT, width, &e.text, Wrap::Anywhere) + 10.0,
        Kind::Thought => p.paragraph_height_wrapped(Face::Ui, 12.0, width, &e.text, Wrap::Anywhere) + 8.0,
        Kind::Error => p.paragraph_height_wrapped(Face::Ui, 12.5, width, &entry_line(e), Wrap::Anywhere) + 8.0,
        Kind::Result => p.paragraph_height_wrapped(Face::Semibold, 12.5, width, &entry_line(e), Wrap::Anywhere) + 8.0,
    }
}

fn entry_line(e: &log::Entry) -> String {
    if e.text.is_empty() { e.title.clone() } else { format!("{}: {}", e.title, e.text) }
}

fn draw_output(p: &mut Painter, pal: &Palette, area: Rect, view: Rect, o: &mut Output) {
    // The pointer is the output's where it shows.
    let (top, bottom) = (area.y.max(view.y), area.bottom().min(view.bottom()));
    o.area = Rect::new(area.x, top, area.w, (bottom - top).max(0.0));
    let width = (area.w - 12.0).max(40.0);
    if o.width != width {
        o.width = width;
        o.heights.clear();
    }
    while o.heights.len() < o.entries.len() {
        let h = entry_height(p, &o.entries[o.heights.len()], width);
        o.heights.push_back(h);
    }
    let lead = if o.cut && !o.entries.is_empty() { 24.0 } else { 0.0 };
    let content = lead + o.heights.iter().sum::<f32>();
    o.max = (content - area.h).max(0.0);
    o.offset = if o.follow { o.max } else { o.offset.clamp(0.0, o.max) };
    let clip = p.clip(area);
    if o.entries.is_empty() {
        p.text(Face::Ui, 13.0, area.x, area.y + 10.0, &o.empty_message, pal.muted, area.w);
    }
    let mut y = area.y - o.offset;
    if lead > 0.0 {
        p.text(Face::Ui, 11.5, area.x, y + 10.0, "Earlier output is not shown.", pal.faint, width);
        y += lead;
    }
    use log::Kind;
    for (e, &h) in o.entries.iter().zip(&o.heights) {
        if y + h < area.y {
            y += h;
            continue;
        }
        if y > area.bottom() {
            break;
        }
        match e.kind {
            Kind::Tool => {
                let tw = p.text(Face::Semibold, 12.0, area.x + 14.0, y + 10.0, &e.title, pal.muted, width * 0.4);
                p.icon(mdshared_ui::glyph::RIGHT, 9.0, area.x + 5.0, y + 10.0, pal.faint);
                p.text(
                    Face::Mono,
                    11.5,
                    area.x + 22.0 + tw,
                    y + 10.0,
                    &e.text,
                    pal.faint,
                    (width - 22.0 - tw).max(0.0),
                );
            }
            Kind::Note => {
                let line = entry_line(e);
                p.text(Face::Ui, 12.0, area.x, y + 10.0, &line, pal.faint, width);
            }
            Kind::Text => {
                p.paragraph_wrapped(Face::Ui, ENTRY_TEXT, area.x, y + 4.0, width, &e.text, pal.text, Wrap::Anywhere);
            }
            Kind::Thought => {
                p.paragraph_wrapped(Face::Ui, 12.0, area.x, y + 3.0, width, &e.text, pal.muted, Wrap::Anywhere);
            }
            Kind::Error => {
                let c = mdshared_ui::tokens::legible(pal.warn, pal.page, 4.5);
                p.paragraph_wrapped(Face::Ui, 12.5, area.x, y + 3.0, width, &entry_line(e), c, Wrap::Anywhere);
            }
            Kind::Result => {
                p.paragraph_wrapped(
                    Face::Semibold,
                    12.5,
                    area.x,
                    y + 3.0,
                    width,
                    &entry_line(e),
                    pal.text,
                    Wrap::Anywhere,
                );
            }
        }
        y += h;
    }
    p.restore(clip);
    if let Some((track, thumb)) = mdshared_ui::scroll::scrollbar(area, content, area.h, o.offset) {
        mdshared_ui::scroll::draw_scrollbar(p, pal, track, thumb, false);
    }
}

#[cfg(test)]
mod tests;

/// The output as plain text, as the pane shows it: one paragraph per entry, a note first when
/// earlier output was cut.
pub(crate) fn output_text(entries: &VecDeque<log::Entry>, cut: bool) -> String {
    use log::Kind;
    let mut parts: Vec<String> = Vec::with_capacity(entries.len() + 1);
    if cut && !entries.is_empty() {
        parts.push("(Earlier output is not shown.)".into());
    }
    for e in entries {
        parts.push(match e.kind {
            Kind::Text | Kind::Thought => e.text.clone(),
            _ => entry_line(e),
        });
    }
    parts.join("\n\n")
}
