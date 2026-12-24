//! What each worker job used, kept in Switch's own `worker-usage.json`, and the sums for a job's
//! session and branch. The bridge deletes old jobs, and a finished branch's worktree goes, so what
//! was once read is written down: numbers, the model, the effort, the session's id and the branch,
//! nothing of what was said. [`Book`] does the reading, a little at a time, away from the window's
//! thread.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::branch::{self, Branch};
use super::reviews::{self, Change};
use super::usage::{Meter, Stamp, Tokens, Usage};
use super::{Job, State};

use crate::{Refusal, Roots};

/// The records kept: the jobs that started last.
pub const KEPT: usize = 2_000;
/// Input of a session's last request from which going on is worth a second thought. The study of
/// 2026-12-20 set it: a wide mark for a hint, not a limit of any provider.
pub const LARGE: u64 = 200_000;
/// How long a run may go on without saving what it read.
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// A job: its state folder (as a comparable key) and its id.
pub type Key = (String, String);

pub(super) fn folder_key(dir: &Path) -> String {
    if cfg!(windows) { crate::sessions::folder_key(dir) } else { dir.to_string_lossy().into_owned() }
}

pub fn key(dir: &Path, id: &str) -> Key {
    (folder_key(dir), id.to_owned())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub started_ms: u64,
    pub session: Option<String>,
    /// A manual tag in the job label, such as `task:tiles check the cache`.
    #[serde(default)]
    pub task: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub branch: Option<Branch>,
    /// What was counted, once anything was.
    pub usage: Option<Usage>,
    /// It ended before its work did (cancelled, failed, timed out, its server gone): a request
    /// under way then reported nothing.
    pub stopped: bool,
    /// The stream's length when the count was final; `None` while the job may go on.
    pub counted_to: Option<u64>,
    /// A rotation may leave the length unchanged.
    #[serde(default)]
    pub stamp: Option<Stamp>,
}

impl Record {
    fn started_s(&self) -> u64 {
        self.started_ms / 1000
    }

    /// Takes over what `other` knows and this does not.
    fn fill_from(&mut self, other: Self) {
        if self.started_ms != other.started_ms {
            return;
        }
        self.session = self.session.take().or(other.session);
        self.branch = self.branch.take().or(other.branch);
        if self.counted_to.is_none() && other.counted_to.is_some() {
            self.stamp = other.stamp;
            (self.usage, self.counted_to, self.stopped) = (other.usage, other.counted_to, other.stopped);
        }
    }
}

type Records = BTreeMap<Key, Record>;

#[derive(Serialize, Deserialize)]
struct Line {
    dir: String,
    id: String,
    // Not flattened: serde_json's arbitrary_precision cannot read numbers back through that.
    record: Record,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    jobs: Vec<Line>,
}

pub fn path(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("worker-usage.json")
}

/// Reads one of Switch's own files; `None` when it does not exist. A damaged file is an error, so
/// that it is never written over.
pub(super) fn read_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, Refusal> {
    crate::util::regular_target(path)?;
    let bytes = match crate::read_bounded(path, crate::APP_FILE_LIMIT) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::util::io_refusal("read", path, &e)),
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|e| crate::util::io_refusal("decode", path, &e))
}

fn load(path: &Path) -> Result<Records, Refusal> {
    let Some(file) = read_file::<File>(path)? else { return Ok(Records::new()) };
    if file.version != 1 {
        return Err(Refusal::Io(format!("The structure of {} is not recognized.", path.display())));
    }
    let ok = |line: &Line| super::job_id(&format!("{}.json", line.id)).is_some();
    Ok(file.jobs.into_iter().filter(ok).map(|line| ((line.dir, line.id), line.record)).collect())
}

/// Puts `mine` on what the file holds, under the lock the windows share, and returns both.
fn save(path: &Path, mine: Records) -> Result<Records, Refusal> {
    let _lock = crate::util::lock_beside(path)?;
    let mut all = load(path)?;
    for (key, mut record) in mine {
        if let Some(old) = all.remove(&key) {
            record.fill_from(old);
        }
        all.insert(key, record);
    }
    if all.len() > KEPT {
        let mut newest: Vec<_> = all.iter().map(|(k, r)| (std::cmp::Reverse(r.started_ms), k.clone())).collect();
        newest.sort_unstable();
        for (_, key) in newest.into_iter().skip(KEPT) {
            all.remove(&key);
        }
    }
    let jobs = all.iter().map(|((dir, id), r)| Line { dir: dir.clone(), id: id.clone(), record: r.clone() }).collect();
    let bytes =
        serde_json::to_vec(&File { version: 1, jobs }).map_err(|e| crate::util::io_refusal("encode", path, &e))?;
    if bytes.len() > crate::APP_FILE_LIMIT {
        return Err(crate::util::io_refusal("write", path, &"it would be too large to read again"));
    }
    crate::util::write_private(path, &bytes)?;
    Ok(all)
}

fn record_of(job: &Job) -> Record {
    let task = job
        .label
        .as_deref()
        .and_then(|label| label.strip_prefix("task:"))
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|tag| {
            tag.len() <= 64
                && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && super::protected(tag, 64) == *tag
        })
        .map(str::to_owned);
    Record {
        task,
        started_ms: job.running_ms.unwrap_or(job.started_ms),
        session: job.session.clone(),
        model: job.model.clone(),
        effort: job.effort.clone(),
        stopped: !job.live() && job.state != State::Done,
        ..Record::default()
    }
}

/// Writes down the branch of a job that just started, while its folder is still on it. `false`
/// when the job has not started yet or the file is busy: ask again later.
pub fn note_branch(path: &Path, dir: &Path, id: &str) -> bool {
    let Ok(job) = Job::read(dir, id) else { return false };
    if job.state == State::Queued {
        return false;
    }
    let mut record = record_of(&job);
    record.branch = branch::at(&job.directory, record.started_s());
    record.branch.is_none() || save(path, Records::from([(key(dir, id), record)])).is_ok()
}

/// What some jobs used together, and what is missing from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub tokens: Tokens,
    /// The part of `tokens` that the jobs' sub-agents used.
    pub agents: Tokens,
    /// `tokens` is the worker's own counter of the session, which holds more than these jobs, with
    /// `agents`, which it leaves out.
    pub counter: bool,
    pub jobs: usize,
    /// Jobs with no count: a stream of another kind, gone, or without a report.
    pub uncounted: usize,
    pub live: usize,
    pub stopped: usize,
    pub unsure: usize,
    pub compactions: u64,
    /// By model and effort, the most tokens first: jobs and what they used.
    pub models: Vec<(String, Option<String>, usize, Tokens)>,
}

impl Totals {
    fn of<'a>(records: impl Iterator<Item = (&'a Key, &'a Record)>) -> Self {
        let mut totals = Self::default();
        // One job seen through two names of its folder counts once.
        let mut seen = HashSet::new();
        for ((_, id), r) in records {
            if !seen.insert((id, r.started_ms, &r.session, r.usage.as_ref().map(|u| u.own))) {
                continue;
            }
            totals.jobs += 1;
            let Some(usage) = r.usage.as_ref().filter(|u| !u.is_empty()) else {
                totals.uncounted += 1;
                continue;
            };
            totals.tokens.add(&usage.own);
            totals.agents.add(&usage.agents());
            totals.live += usize::from(r.counted_to.is_none());
            totals.stopped += usize::from(r.stopped);
            totals.unsure += usize::from(usage.unsure);
            totals.compactions += usage.compactions;
            let model = r.model.clone().unwrap_or_else(|| "unknown model".into());
            match totals.models.iter_mut().find(|(m, e, ..)| *m == model && *e == r.effort) {
                Some((.., jobs, tokens)) => {
                    *jobs += 1;
                    tokens.add(&usage.own);
                }
                None => totals.models.push((model, r.effort.clone(), 1, usage.own)),
            }
        }
        totals.models.sort_by_key(|(.., tokens)| std::cmp::Reverse(tokens.total()));
        totals
    }
}

/// What is known of the selected job, its session and its branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub key: Key,
    pub job: Record,
    /// The job alone, as the sums below count it.
    pub own: Totals,
    /// `None` while the job's session is not known.
    pub session: Option<Totals>,
    /// The named branch it ran on, and its jobs.
    pub branch: Option<(String, Totals)>,
    /// Known jobs explicitly tagged with the same task, across working folders.
    pub task: Option<(String, Totals)>,
    /// The session's last request, when it was a large one that a next job would go on from.
    pub large: Option<Tokens>,
    /// Streams are still being read: the sums are not whole yet.
    pub reading: bool,
    /// The job still runs, or waits to.
    pub live: bool,
    /// The change it made or reviewed, and what the reviews of it found.
    pub change: Change,
    /// Switch's own files that cannot be read: they are not written over, so nothing is saved.
    pub damaged: Vec<&'static str>,
}

/// Reads and keeps what jobs used. Held by one thread at a time.
#[derive(Default)]
pub struct Book {
    /// Where the records are kept; `None` keeps them in memory (the demo).
    path: Option<PathBuf>,
    stamp: Option<(u64, SystemTime)>,
    /// The file is there and cannot be read.
    damaged: bool,
    records: Records,
    /// Records not saved yet.
    dirty: BTreeSet<Key>,
    saved: Option<Instant>,
    meters: HashMap<Key, Meter>,
    /// Work already done during this poll. Another live stream can be ready on every pass.
    caught_up: HashSet<Key>,
    /// Jobs whose branch cannot be known.
    no_branch: HashSet<Key>,
    reviews: reviews::Store,
}

impl Book {
    pub fn new(path: Option<PathBuf>) -> Self {
        // The findings lie beside the numbers: this file holds nothing of what was said.
        let reviews = path.as_ref().map(|p| p.with_file_name("worker-reviews.json"));
        Self { path, reviews: reviews::Store::new(reviews), ..Self::default() }
    }

    /// Reads on for at most about `budget`: the selected job first, then its session's jobs, then
    /// its branch's. The bool: more is waiting, ask again at once.
    pub fn refresh(&mut self, jobs: &[Job], selected: &Key, budget: Duration) -> (Option<Facts>, bool) {
        let from = Instant::now();
        self.load();
        self.reviews.refresh(jobs);
        let by_key: BTreeMap<Key, &Job> = jobs.iter().map(|j| (key(&j.dir, &j.id), j)).collect();
        let mut more = false;
        for (key, job) in &by_key {
            self.update(key, job);
        }
        // The selected job's branch first; the others' as time allows, but at least one a run: a
        // slow run must not leave them waiting for ever.
        let mut looked = false;
        for key in std::iter::once(selected).chain(by_key.keys()) {
            let Some(job) = by_key.get(key).filter(|job| self.lacks_branch(key, job)) else { continue };
            if looked && from.elapsed() >= budget {
                more = true;
                break;
            }
            self.find_branch(key, job);
            looked = true;
        }
        let mut others = false;
        for key in self.wanted(selected) {
            let Some(job) = by_key.get(&key) else { continue };
            if self.caught_up.contains(&key) || self.is_final(&key, job) {
                continue;
            }
            let own = key == *selected;
            if (!own && others && from.elapsed() >= budget) || self.count(&key, job, from, budget) {
                more = true;
                break;
            }
            self.caught_up.insert(key);
            others |= !own;
        }
        if !more {
            self.caught_up.clear();
        }
        self.meters.retain(|key, _| by_key.contains_key(key));
        if !self.dirty.is_empty() && (!more || self.saved.is_none_or(|at| at.elapsed() >= SAVE_EVERY)) {
            self.save();
        }
        let live = by_key.get(selected).is_some_and(|job| job.live());
        (self.facts(selected, more, live), more)
    }

    fn load(&mut self) {
        let Some(path) = &self.path else { return };
        let stamp = std::fs::metadata(path).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        if stamp.is_none() || stamp == self.stamp {
            self.damaged = false;
            return;
        }
        let disk = load(path);
        self.damaged = disk.is_err();
        if let Ok(disk) = disk {
            self.take_in(disk);
            self.stamp = stamp;
        }
    }

    fn take_in(&mut self, disk: Records) {
        for (key, record) in disk {
            match self.records.get_mut(&key) {
                Some(mine) => mine.fill_from(record),
                None => {
                    self.records.insert(key, record);
                }
            }
        }
    }

    fn save(&mut self) {
        self.saved = Some(Instant::now());
        let Some(path) = &self.path else {
            self.dirty.clear();
            return;
        };
        let mine = self.dirty.iter().filter_map(|k| Some((k.clone(), self.records.get(k)?.clone()))).collect();
        match save(path, mine) {
            Ok(all) => {
                self.dirty.clear();
                self.take_in(all);
            }
            // Another window holds the lock, or the disk refused: the next run tries again.
            Err(e) => eprintln!("claude-switch: worker-usage.json: {e}"),
        }
    }

    /// Brings a job's record up to what its state file says now.
    fn update(&mut self, key: &Key, job: &Job) {
        let mut now = record_of(job);
        match self.records.get_mut(key) {
            Some(old) => {
                // An id used again names another job.
                if old.started_ms == now.started_ms {
                    if (now.session.is_some() && now.session != old.session)
                        || now.task != old.task
                        || now.stopped != old.stopped
                    {
                        self.dirty.insert(key.clone());
                    }
                    now.session = now.session.or(old.session.take());
                    now.branch = old.branch.take();
                    now.stamp = old.stamp.take();
                    (now.usage, now.counted_to) = (old.usage.take(), old.counted_to);
                    if !job.live() && now.counted_to.is_none() && now.usage.is_some() {
                        self.caught_up.remove(key);
                    }
                } else {
                    self.dirty.insert(key.clone());
                    self.meters.remove(key);
                    self.caught_up.remove(key);
                    self.no_branch.remove(key);
                }
                *old = now;
            }
            None => {
                // Even a worker that reports no tokens can be the author of a change.
                if now.session.is_some() || now.task.is_some() {
                    self.dirty.insert(key.clone());
                }
                self.records.insert(key.clone(), now);
            }
        }
    }

    fn lacks_branch(&self, key: &Key, job: &Job) -> bool {
        job.state != State::Queued
            && !self.no_branch.contains(key)
            && self.records.get(key).is_some_and(|r| r.branch.is_none())
    }

    fn find_branch(&mut self, key: &Key, job: &Job) {
        let Some(record) = self.records.get_mut(key) else { return };
        record.branch = branch::at(&job.directory, record.started_s());
        if record.branch.is_some() {
            self.dirty.insert(key.clone());
        } else {
            self.no_branch.insert(key.clone());
        }
    }

    /// The jobs whose use is asked for, in the order they are read.
    fn wanted(&self, selected: &Key) -> Vec<Key> {
        let Some(job) = self.records.get(selected) else { return Vec::new() };
        let mut keys = vec![selected.clone()];
        let mut seen = HashSet::from([selected.clone()]);
        let mut add = |test: &dyn Fn(&Record) -> bool| {
            for (key, _) in self.records.iter().filter(|(_, r)| test(r)) {
                if seen.insert(key.clone()) {
                    keys.push(key.clone());
                }
            }
        };
        add(&|r| r.session.is_some() && r.session == job.session);
        add(&|r| on_branch(job, r));
        add(&|r| r.task.is_some() && r.task == job.task);
        keys
    }

    /// A final count stays valid while its stream is unchanged or the bridge has removed it.
    fn is_final(&self, key: &Key, job: &Job) -> bool {
        let Some(record) = self.records.get(key) else { return false };
        !job.live()
            && record.counted_to.is_some_and(|len| {
                record.stamp.as_ref().map_or_else(|| !job.log.exists(), |stamp| stamp.matches(&job.log, len))
            })
    }

    /// Reads a job's stream on. True while more of it waits.
    fn count(&mut self, key: &Key, job: &Job, from: Instant, budget: Duration) -> bool {
        let ended = !job.live();
        let meter = self.meters.entry(key.clone()).or_insert_with(|| Meter::new(&job.log));
        loop {
            match meter.read(ended) {
                Ok(true) if from.elapsed() >= budget => return true,
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    if let Some(usage) = self.records.get_mut(key).and_then(|r| r.usage.as_mut()) {
                        usage.unsure = true;
                    }
                    return false;
                }
            }
        }
        let Some(record) = self.records.get_mut(key) else { return false };
        record.usage = Some(meter.usage().clone());
        record.counted_to = ended.then_some(meter.offset());
        record.stamp = meter.stamp();
        if ended {
            self.meters.remove(key);
            self.dirty.insert(key.clone());
        }
        false
    }

    fn facts(&self, selected: &Key, reading: bool, live: bool) -> Option<Facts> {
        let records = without_replays(&self.records);
        let (key, job) = records.get_key_value(selected)?;
        let session = job.session.as_ref().map(|session| {
            let of: Vec<_> = records.iter().filter(|(_, r)| r.session.as_ref() == Some(session)).collect();
            session_totals(&of)
        });
        let branch = job
            .branch
            .as_ref()
            .and_then(|b| b.name.clone())
            .map(|name| (name, Totals::of(records.iter().filter(|(k, r)| *k == key || on_branch(job, r)))));
        let task = job.task.clone().map(|tag| (tag, Totals::of(records.iter().filter(|(_, r)| r.task == job.task))));
        let change = self.reviews.change_id(key);
        let builder = self.records.iter().find(|((_, id), _)| reviews::change_of(id) == change);
        let builder = builder.and_then(|(_, r)| r.session.as_deref());
        let damaged = [(self.damaged, "worker-usage.json"), (self.reviews.damaged(), "worker-reviews.json")];
        Some(Facts {
            key: key.clone(),
            job: job.clone(),
            own: Totals::of(std::iter::once((key, job))),
            session,
            branch,
            task,
            large: if reading { None } else { self.large(job) },
            reading,
            live,
            change: self.reviews.change(&change, builder),
            damaged: damaged.into_iter().filter_map(|(is, name)| is.then_some(name)).collect(),
        })
    }

    /// The size a next job of `job`'s session starts from, when that is large: its last request's
    /// input, never the lifetime count. `None` for a job that still runs, that another job went on
    /// from, or whose conversation was compacted since (its size is then not known).
    fn large(&self, job: &Record) -> Option<Tokens> {
        let session = job.session.as_ref()?;
        let went_on = |r: &Record| r.session.as_ref() == Some(session) && r.started_ms > job.started_ms;
        let usage =
            job.usage.as_ref().filter(|u| job.counted_to.is_some() && !job.stopped && !u.compacted && !u.unsure)?;
        usage.last.filter(|last| last.input() >= LARGE && !self.records.values().any(went_on))
    }
}

/// Assign a replayed turn to the first job that ran it. Keep the raw counts on disk
/// so the order in which the logs are read cannot change the result.
fn without_replays(records: &Records) -> std::borrow::Cow<'_, Records> {
    let turned = |u: &Usage| !u.turns.is_empty() || !u.agent_turns.is_empty();
    let mut ordered: Vec<_> = records.iter().filter(|(_, r)| r.usage.as_ref().is_some_and(turned)).collect();
    ordered.sort_by_key(|(_, r)| r.started_ms);
    let mut seen = HashMap::new();
    let mut result = std::borrow::Cow::Borrowed(records);
    for (key, record) in ordered {
        let Some(usage) = &record.usage else { continue };
        for (id, &(tokens, count)) in usage.turns.iter().chain(&usage.agent_turns) {
            if let Some((previous, at, job)) = seen.insert(id, (tokens, record.started_ms, &key.1)) {
                if job == &key.1 && at == record.started_ms {
                    continue;
                }
                // Only the exact same contribution is a proven replay. Differing
                // counts mean one copy is incomplete, so no precise claim is safe.
                let Some(u) = result.to_mut().get_mut(key).and_then(|r| r.usage.as_mut()) else { continue };
                if tokens == previous {
                    u.own = u.own.since(&tokens).unwrap_or_default();
                    u.agent_turns.remove(id);
                    u.requests = u.requests.saturating_sub(count);
                    if u.requests == 0 {
                        u.last = None;
                    }
                } else {
                    u.unsure = true;
                }
                u.unsure |= at == record.started_ms;
            }
        }
    }
    result
}

fn on_branch(job: &Record, other: &Record) -> bool {
    match (&job.branch, &other.branch) {
        (Some(a), Some(b)) => a.same(job.started_s(), b, other.started_s()),
        _ => false,
    }
}

/// A session's sum: the worker's own counter where it has one (it also holds jobs the bridge has
/// forgotten), with what started after it and what the known jobs' sub-agents used, which have
/// counters of their own; else the sum of the jobs known.
fn session_totals(records: &[(&Key, &Record)]) -> Totals {
    let mut totals = Totals::of(records.iter().copied());
    let counter = |r: &Record| r.usage.as_ref().and_then(|u| u.session);
    let Some((_, newest)) = records.iter().filter(|(_, r)| counter(r).is_some()).max_by_key(|(_, r)| r.started_ms)
    else {
        return totals;
    };
    let later = Totals::of(records.iter().copied().filter(|(_, r)| r.started_ms > newest.started_ms));
    let mut whole = counter(newest).unwrap_or_default();
    whole.add(&later.tokens);
    whole.add(&totals.agents.since(&later.agents).unwrap_or_default());
    // A counter can reset below an earlier session balance while still exceeding the sum
    // of our own jobs. Compare every component, including cache and reasoning, independently.
    let of_thread = |r: &Record| r.usage.as_ref().and_then(|u| u.own.since(&u.agents()));
    let mut by_time: Vec<_> =
        records.iter().filter_map(|(_, r)| Some((r.started_ms, counter(r)?, of_thread(r)?))).collect();
    by_time.sort_by_key(|&(start, ..)| start);
    let consistent = by_time.windows(2).all(|pair| {
        let [(start, before, _), (next, after, own)] = pair else { return false };
        start == next || after.since(before).is_some_and(|delta| delta.since(own).is_some())
    });
    if consistent && whole.since(&totals.tokens).is_some() {
        (totals.tokens, totals.counter) = (whole, true);
    } else if totals.live == 0 {
        // The two disagree: the jobs' own sum is shown, and said to be unsure.
        totals.unsure = totals.unsure.max(1);
    }
    totals
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;
