//! Reviews and fixes as one list per change. The brief Switch writes names the change and asks the
//! reviewer to end its reply with a list ([`Review::parse`]):
//!
//! ```text
//! REVIEW chg_ab12_3            (or CHECK, for a check of the fixes)
//! COMMIT 1111111..2222222
//! F1 | fixed | what shows it   (CHECK: a finding of the list, by Switch's number)
//! new | open | finding | file:line, evidence
//! END REVIEW                   (or END CHECK)
//! ```
//!
//! Only that name links a job to a change: a later job in the same folder may be about something
//! else. A finding stays open until a reviewer calls it fixed or withdrawn; one that a later list
//! leaves out stays as it was. What reviewers said is kept in Switch's own `worker-reviews.json`,
//! since the bridge deletes old jobs. Nothing here says a change may be merged.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::ledger::{Key, key, read_file};
use super::{GONE, Job, State, protected};
use crate::Refusal;

/// The most lines of one list.
const LINES: usize = 60;
/// The passes kept, of the changes reviewed last: a change is kept or dropped whole.
const KEPT: usize = 400;
/// The bytes those may take: well under what the file may hold to be read again.
const KEPT_BYTES: usize = crate::APP_FILE_LIMIT / 2;
/// Checks in a row that left an earlier finding open before the two sides should settle it.
pub const STUCK: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// The whole change.
    Review,
    /// The fixes of what a review found.
    Check,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Open,
    Fixed,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// The finding of the list it judges; `None` for a new one.
    pub number: Option<usize>,
    pub status: Status,
    pub text: String,
    pub evidence: String,
}

/// The list at the end of a reviewer's reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub change: String,
    pub kind: Kind,
    /// The commits looked at: where the range starts, when it says so, and where it ends.
    pub commits: Option<(Option<String>, String)>,
    pub lines: Vec<Line>,
    /// Lines of it that say nothing Switch can read.
    pub unread: usize,
    /// It has its end, nothing was cut out of it, and its job was done.
    pub whole: bool,
}

/// The name of the change a job made.
pub fn change_of(job: &str) -> String {
    let id = job.strip_prefix("job_").unwrap_or(job);
    format!("chg_{}", id.split('-').next().unwrap_or(id))
}

fn is_change(name: &str) -> bool {
    name.len() <= 80
        && name.strip_prefix("chg_").is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// The same commit, one of them perhaps shortened.
pub fn same_commit(a: &str, b: &str) -> bool {
    let n = a.len().min(b.len());
    n >= 7 && a.is_char_boundary(n) && b.is_char_boundary(n) && a[..n].eq_ignore_ascii_case(&b[..n])
}

fn commits(text: &str) -> Option<(Option<String>, String)> {
    let sha = |s: &str| {
        let s = s.trim_matches(['.', ' ', '`']);
        ((7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_owned())
    };
    match text.split_once("..") {
        Some((from, to)) => Some((Some(sha(from)?), sha(to)?)),
        None => Some((None, sha(text)?)),
    }
}

impl Review {
    /// The last list in `reply`; `None` when it has none.
    pub fn parse(reply: &str, done: bool) -> Option<Self> {
        // Models put such a list in a code block or make its first line bold.
        let lines: Vec<&str> = reply.lines().map(|l| l.trim_matches([' ', '\t', '\r', '`', '*'])).collect();
        let head = |line: &str| {
            let (word, change) = line.split_once(' ')?;
            let kind = match word {
                "REVIEW" => Kind::Review,
                "CHECK" => Kind::Check,
                _ => return None,
            };
            is_change(change.trim()).then(|| (kind, change.trim().to_owned()))
        };
        let (at, (kind, change)) = lines.iter().enumerate().rev().find_map(|(i, l)| Some((i, head(l)?)))?;
        let mut review = Self { change, kind, commits: None, lines: Vec::new(), unread: 0, whole: false };
        for line in &lines[at + 1..] {
            if matches!(*line, "END REVIEW" | "END CHECK") {
                review.whole =
                    done && matches!((kind, *line), (Kind::Review, "END REVIEW") | (Kind::Check, "END CHECK"));
                break;
            }
            // How the bridge says that it left the middle of a long reply out: verdicts may be in it.
            if line.starts_with("[\u{2026}") && line.contains("characters cut") {
                break;
            }
            if line.is_empty() || line.eq_ignore_ascii_case("none") || matches!(*line, "text" | "---") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("COMMIT ") {
                review.commits = commits(rest.trim());
                continue;
            }
            match review.line(line).filter(|_| review.lines.len() < LINES) {
                Some(line) => review.lines.push(line),
                None => review.unread += 1,
            }
        }
        Some(review)
    }

    fn line(&self, line: &str) -> Option<Line> {
        let mut parts = line.trim_matches('|').splitn(4, '|').map(str::trim);
        let id = parts.next()?;
        let status = match parts.next()?.trim_matches(['*', '`']).to_ascii_lowercase().as_str() {
            "open" => Status::Open,
            "fixed" => Status::Fixed,
            "withdrawn" => Status::Withdrawn,
            _ => return None,
        };
        let text = protected(parts.next().unwrap_or(""), 300);
        let evidence = protected(parts.next().unwrap_or(""), 500);
        // A review numbers its own findings as it likes: only a check speaks of Switch's numbers.
        let number = id.trim_matches(['*', '`']).strip_prefix(['F', 'f']).and_then(|n| n.parse().ok());
        let number = number.filter(|_| self.kind == Kind::Check);
        // What is new can only be open, and has to say what it is.
        let ok = number.is_some() || (status == Status::Open && !text.is_empty());
        ok.then_some(Line { number, status, text, evidence })
    }
}

/// One job's list, and who gave it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    pub finished_ms: u64,
    pub session: Option<String>,
    pub worker: Option<String>,
    pub model: Option<String>,
    pub directory: PathBuf,
    pub review: Review,
}

/// Whether `text` says nothing that `other` does not: the pieces around its removed keys stand in
/// `other` in their order.
fn hides_as_much(text: &str, other: &str) -> bool {
    let Some((head, rest)) = text.split_once(GONE) else { return text == other };
    let Some(mut left) = other.strip_prefix(head) else { return false };
    let (between, tail) = rest.rsplit_once(GONE).map_or((None, rest), |(between, tail)| (Some(between), tail));
    for piece in between.into_iter().flat_map(|b| b.split(GONE)) {
        let Some(at) = left.find(piece) else { return false };
        left = &left[at + piece.len()..];
    }
    left.ends_with(tail)
}

/// One text read twice, with the keys known each time taken out: the reading that hides more, and
/// nothing of it when each hides something the other shows.
fn more_hidden(old: &str, new: String) -> String {
    if hides_as_much(&new, old) {
        new
    } else if hides_as_much(old, &new) {
        old.to_owned()
    } else {
        GONE.into()
    }
}

impl Pass {
    /// This list, read again as `new`, perhaps by a window that knows fewer keys: what either
    /// reading hides stays hidden. A list of another time is another job's and stands as it is.
    fn read_again(&self, mut new: Self) -> Self {
        if new.finished_ms != self.finished_ms {
            return new;
        }
        let known = |old: &Option<String>, new: Option<String>| new.filter(|_| old.is_some());
        new.session = known(&self.session, new.session);
        new.worker = known(&self.worker, new.worker);
        new.model = known(&self.model, new.model);
        let (old, lines) = (&self.review.lines, &mut new.review.lines);
        let same = old.len() == lines.len()
            && old.iter().zip(lines.iter()).all(|(a, b)| (a.number, a.status) == (b.number, b.status));
        if same {
            for (old, line) in old.iter().zip(lines) {
                line.text = more_hidden(&old.text, std::mem::take(&mut line.text));
                line.evidence = more_hidden(&old.evidence, std::mem::take(&mut line.evidence));
            }
        } else if old.iter().any(|l| l.text.contains(GONE) || l.evidence.contains(GONE)) {
            // Another version read other lines: there is no telling which text hid the key.
            return self.clone();
        }
        new
    }
}

/// Puts `new` in `passes`, hiding what is hidden there already.
fn put_in(passes: &mut Passes, key: Key, new: Pass) {
    let new = match passes.get(&key) {
        Some(old) => old.read_again(new),
        None => new,
    };
    passes.insert(key, new);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub number: usize,
    pub text: String,
    pub evidence: String,
    pub status: Status,
    /// It was called fixed or withdrawn, and then open again.
    pub reopened: bool,
    /// What the last check that named it said.
    pub said: Option<String>,
    /// Open, and the last whole check said nothing of it.
    pub unnamed: bool,
}

/// What the reviews of one change found, and what became of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub id: String,
    /// Whole lists, and lists that were cut, have no end or came from a job that did not finish.
    pub passes: usize,
    pub partial: usize,
    /// Lists by the session that did the work: they count for nothing.
    pub own: usize,
    pub unread: usize,
    /// By number.
    pub findings: Vec<Finding>,
    /// Checks in a row, up to the last, that left an earlier finding open.
    pub failed: usize,
    /// The last whole pass.
    pub last: Option<Pass>,
    /// Where the pass before ended, when the last check started somewhere else.
    pub skipped_from: Option<String>,
    /// Where the last pass's folder is now, when that can be read.
    pub head: Option<String>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.passes + self.partial + self.own == 0
    }

    pub fn open(&self) -> usize {
        self.findings.iter().filter(|f| f.status == Status::Open).count()
    }

    pub fn stuck(&self) -> bool {
        self.failed >= STUCK && self.open() > 0
    }

    /// The commit the last pass looked at.
    pub fn reviewed(&self) -> Option<&str> {
        self.last.as_ref()?.review.commits.as_ref().map(|(_, to)| to.as_str())
    }

    /// `passes` in the order they ended, so that a number once given stays. `builder` is the
    /// session that did the work.
    fn of(id: &str, passes: &[(&Key, &Pass)], builder: Option<&str>) -> Self {
        let mut change = Self { id: id.to_owned(), ..Self::default() };
        // One job seen through two names of its folder counts once.
        let mut seen = HashSet::new();
        for ((_, job), pass) in passes {
            if !seen.insert((job, pass.finished_ms)) {
                continue;
            }
            if change_of(job) == id || (builder.is_some() && pass.session.as_deref() == builder) {
                change.own += 1;
            } else {
                change.take(pass);
            }
        }
        change
    }

    fn take(&mut self, pass: &Pass) {
        let review = &pass.review;
        let known = self.findings.len();
        let from = review.commits.as_ref().and_then(|(from, _)| from.as_deref());
        let gap = matches!((review.kind,from,self.reviewed()), (Kind::Check,Some(from),Some(before)) if !same_commit(from,before));
        let opened: BTreeSet<usize> =
            review.lines.iter().filter(|l| l.status == Status::Open).filter_map(|l| l.number).collect();
        let mut named = HashSet::new();
        for line in &review.lines {
            let old = line.number.and_then(|n| n.checked_sub(1)).filter(|&i| i < known);
            if let Some(finding) = old.map(|i| &mut self.findings[i]) {
                // A list with a part missing opens findings and closes none, and of two verdicts
                // in one list the open one counts.
                let closes = line.status != Status::Open;
                if closes && (gap || !review.whole || review.unread > 0 || opened.contains(&finding.number)) {
                    continue;
                }
                finding.reopened = !closes && (finding.reopened || finding.status != Status::Open);
                finding.status = line.status;
                let said = [line.text.as_str(), line.evidence.as_str()];
                let said = said.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
                finding.said = (!said.is_empty()).then_some(said);
                named.insert(finding.number);
            } else if line.status == Status::Open && !line.text.is_empty() {
                self.findings.push(Finding {
                    number: self.findings.len() + 1,
                    text: line.text.clone(),
                    evidence: line.evidence.clone(),
                    status: Status::Open,
                    reopened: false,
                    said: None,
                    unnamed: false,
                });
            } else {
                self.unread += 1;
            }
        }
        self.unread += review.unread;
        if !review.whole {
            self.partial += 1;
            return;
        }
        self.passes += 1;
        if review.kind == Kind::Check {
            for finding in &mut self.findings[..known] {
                finding.unnamed = finding.status == Status::Open && !named.contains(&finding.number);
            }
            let left = self.findings[..known].iter().any(|f| f.status == Status::Open);
            self.failed = if left { self.failed + 1 } else { 0 };
        }
        self.skipped_from = self.reviewed().filter(|_| gap).map(str::to_owned);
        self.last = Some(pass.clone());
    }
}

type Passes = BTreeMap<Key, Pass>;

#[derive(Serialize, Deserialize)]
struct Entry {
    dir: String,
    id: String,
    // Not flattened: serde_json's arbitrary_precision cannot read numbers back through that.
    pass: Pass,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    passes: Vec<Entry>,
}

fn load(path: &Path) -> Result<Passes, Refusal> {
    let Some(file) = read_file::<File>(path)? else { return Ok(Passes::new()) };
    if file.version != 1 {
        return Err(Refusal::Io(format!("The structure of {} is not recognized.", path.display())));
    }
    Ok(file.passes.into_iter().map(|e| ((e.dir, e.id), e.pass)).collect())
}

/// The entries of the changes reviewed last, each change with all its passes.
fn trimmed(all: &Passes, most: usize, most_bytes: usize) -> Vec<Entry> {
    let mut changes: BTreeMap<&str, (u64, usize, usize)> = BTreeMap::new();
    for pass in all.values() {
        let (newest, count, bytes) = changes.entry(&pass.review.change).or_default();
        *newest = (*newest).max(pass.finished_ms);
        *count += 1;
        *bytes += serde_json::to_vec(pass).map_or(0, |b| b.len() + 300);
    }
    let mut order: Vec<_> = changes.into_iter().collect();
    order.sort_by_key(|(_, (newest, ..))| std::cmp::Reverse(*newest));
    let (mut count, mut bytes) = (0, 0);
    let kept: HashSet<&str> = order
        .into_iter()
        .enumerate()
        .take_while(|(i, (_, (_, n, b)))| {
            (count, bytes) = (count + n, bytes + b);
            *i == 0 || (count <= most && bytes <= most_bytes)
        })
        .map(|(_, (change, _))| change)
        .collect();
    let keep = all.iter().filter(|(_, p)| kept.contains(p.review.change.as_str()));
    keep.map(|((dir, id), pass)| Entry { dir: dir.clone(), id: id.clone(), pass: pass.clone() }).collect()
}

/// Puts `mine` on what the file holds, under the lock the windows share, and returns both.
fn save(path: &Path, mine: Passes) -> Result<Passes, Refusal> {
    let _lock = crate::util::lock_beside(path)?;
    let mut all = load(path)?;
    mine.into_iter().for_each(|(key, pass)| put_in(&mut all, key, pass));
    let file = File { version: 1, passes: trimmed(&all, KEPT, KEPT_BYTES) };
    let bytes = serde_json::to_vec(&file).map_err(|e| crate::util::io_refusal("encode", path, &e))?;
    if bytes.len() > crate::APP_FILE_LIMIT {
        return Err(crate::util::io_refusal("write", path, &"it would be too large to read again"));
    }
    crate::util::write_private(path, &bytes)?;
    Ok(all)
}

/// The passes known, from the jobs that are there and from Switch's file. Used away from the
/// window's thread.
#[derive(Default)]
pub struct Store {
    /// `None` keeps them in memory (the demo).
    path: Option<PathBuf>,
    stamp: Option<(u64, SystemTime)>,
    /// The file is there and cannot be read.
    damaged: bool,
    passes: Passes,
    /// Passes not saved yet.
    dirty: BTreeSet<Key>,
}

impl Store {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path, ..Self::default() }
    }

    pub fn damaged(&self) -> bool {
        self.damaged
    }

    /// Takes in the lists of `jobs`, and writes down those that are new.
    pub fn refresh(&mut self, jobs: &[Job]) {
        self.load();
        for job in jobs {
            let Some(review) = &job.review else { continue };
            let finished_ms = job.finished_ms.unwrap_or(job.saved_ms);
            let key = key(&job.dir, &job.id);
            // An id used again names another job.
            let pass = Pass {
                finished_ms,
                session: job.session.clone(),
                worker: job.worker.clone(),
                model: job.model.clone(),
                directory: job.directory.clone(),
                review: Review::clone(review),
            };
            let before = self.passes.get(&key).cloned();
            put_in(&mut self.passes, key.clone(), pass);
            if self.passes.get(&key) != before.as_ref() {
                self.dirty.insert(key);
            }
        }
        let Some(path) = self.path.as_ref().filter(|_| !self.dirty.is_empty()) else { return };
        let mine = self.dirty.iter().filter_map(|k| Some((k.clone(), self.passes.get(k)?.clone()))).collect();
        match save(path, mine) {
            Ok(all) => {
                self.passes.extend(all);
                self.dirty.clear();
            }
            // Another window holds the lock, or the disk refused: the next run tries again.
            Err(e) => eprintln!("claude-switch: worker-reviews.json: {e}"),
        }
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
            for (key, pass) in disk {
                // One of another time is an older job's, or one this window has yet to read.
                let pass = match self.passes.get(&key) {
                    Some(mine) => pass.read_again(mine.clone()),
                    None => pass,
                };
                self.passes.insert(key, pass);
            }
            self.stamp = stamp;
        }
    }

    /// The change a job is about: the one its list names, else the one it made itself.
    pub fn change_id(&self, job: &Key) -> String {
        self.passes.get(job).map_or_else(|| change_of(&job.1), |pass| pass.review.change.clone())
    }

    /// What is known of the change `id`; empty when nobody reviewed it.
    pub fn change(&self, id: &str, builder: Option<&str>) -> Change {
        let mut passes: Vec<_> = self.passes.iter().filter(|(_, p)| p.review.change == id).collect();
        passes.sort_by(|(a, x), (b, y)| (x.finished_ms, &a.1).cmp(&(y.finished_ms, &b.1)));
        let mut change = Change::of(id, &passes, builder);
        change.head = change.last.as_ref().and_then(|last| super::branch::head_commit(&last.directory));
        change
    }
}

/// The list in a job's reply, once the job ended.
pub(super) fn in_reply(reply: Option<&str>, state: &State) -> Option<std::sync::Arc<Review>> {
    let reply = reply.filter(|r| r.contains(" chg_") && !matches!(state, State::Queued | State::Running))?;
    Review::parse(reply, *state == State::Done).map(std::sync::Arc::new)
}

#[cfg(test)]
#[path = "reviews_tests.rs"]
mod tests;
