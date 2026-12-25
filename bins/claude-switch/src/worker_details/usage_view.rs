//! "Usage" in worker details: what the selected job used, its session and its branch,
//! side by side. The counting is core's (`bridge::ledger`): it runs on a worker thread a little at
//! a time, and the numbers are the workers' own reports. What they leave out is said under them.

use std::time::Duration;

use claude_switch_core::bridge::Job as BridgeJob;
use claude_switch_core::bridge::ledger::{self, Book, Facts, Key, Totals};
use claude_switch_core::bridge::usage::Tokens;
use mdshared_app::job::Job;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::theme::Palette;

/// How long one run reads before what it has is shown.
const BUDGET: Duration = Duration::from_millis(250);

/// The reading of what jobs used, while the tab shows.
#[derive(Default)]
pub(super) struct Reads {
    path: Option<std::path::PathBuf>,
    /// The records, while no run holds them.
    book: Option<Book>,
    run: Option<Job<(Book, Option<Facts>, bool)>>,
    pub facts: Option<Facts>,
    /// The job the last run was for.
    asked: Option<Key>,
    /// Runs in a row that did not come back (a panic), and the polls to let go by.
    failures: u32,
    wait: u32,
}

impl Reads {
    /// Keeps the records in `path` from now on.
    pub fn kept_in(path: std::path::PathBuf) -> Self {
        Self { path: Some(path), ..Self::default() }
    }

    #[cfg(test)]
    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// The feed timer's turn.
    pub fn poll(
        &mut self,
        jobs: &std::sync::Arc<Vec<BridgeJob>>,
        selected: Option<&BridgeJob>,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        self.start(jobs, selected, wake);
    }

    /// Another job was selected: count it now, not at the next tick.
    pub fn follow(
        &mut self,
        jobs: &std::sync::Arc<Vec<BridgeJob>>,
        selected: Option<&BridgeJob>,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if self.wait == 0 && selected.is_some_and(|j| self.asked.as_ref() != Some(&ledger::key(&j.dir, &j.id))) {
            self.start(jobs, selected, wake);
        }
    }

    fn start(
        &mut self,
        jobs: &std::sync::Arc<Vec<BridgeJob>>,
        selected: Option<&BridgeJob>,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        let Some(selected) = selected.filter(|_| self.run.is_none()) else { return };
        let key = ledger::key(&selected.dir, &selected.id);
        self.asked = Some(key.clone());
        let jobs = jobs.clone();
        let mut book = self.book.take().unwrap_or_else(|| Book::new(self.path.clone()));
        self.run = Job::start(wake, move |_, _| {
            let (facts, more) = book.refresh(&jobs, &key, BUDGET);
            (book, facts, more)
        })
        .ok();
    }

    /// Takes a finished run and goes on with the next when more waits. True when what is shown
    /// changed.
    pub fn take(
        &mut self,
        jobs: &std::sync::Arc<Vec<BridgeJob>>,
        selected: Option<&BridgeJob>,
        wake: Option<impl Fn() + Send + Sync + 'static>,
    ) -> bool {
        let Some(run) = self.run.as_ref().filter(|j| !j.running()) else { return false };
        let result = run.take();
        self.run = None;
        let Some((book, facts, more)) = result else {
            // The records in memory went with it; those on disk are read again.
            self.failures = self.failures.saturating_add(1);
            self.wait = super::backoff(self.failures);
            return false;
        };
        (self.book, self.failures) = (Some(book), 0);
        let changed = facts != self.facts;
        self.facts = facts;
        if let Some(wake) = wake {
            if more {
                self.start(jobs, selected, wake);
            } else {
                self.follow(jobs, selected, wake);
            }
        }
        changed
    }

    /// What is known of `job`, once it was looked at.
    pub fn of(&self, job: &BridgeJob) -> Option<&Facts> {
        self.facts.as_ref().filter(|f| {
            f.key == ledger::key(&job.dir, &job.id)
                && f.job.started_ms == job.running_ms.unwrap_or(job.started_ms)
                && f.live == job.live()
        })
    }
}

/// A count as the table shows it: 812, 70.2K, 30.05M.
pub(super) fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => format!("{:.1}K", n as f64 / 1e3),
        999_950..999_995_000 => format!("{:.2}M", n as f64 / 1e6),
        _ => format!("{:.2}B", n as f64 / 1e9),
    }
}

/// The model's name without the runner's prefix, and its effort.
fn model_name(model: &str, effort: Option<&str>) -> String {
    let model = model.rsplit('/').next().unwrap_or(model);
    effort.map_or_else(|| model.to_owned(), |e| format!("{model} {e}"))
}

fn known(totals: &Totals) -> bool {
    totals.counter || totals.uncounted < totals.jobs
}

/// The table's rows: the label, then job, session and branch. A count nobody reported is a dash.
pub(super) fn rows(facts: &Facts) -> Vec<(&'static str, [String; 3])> {
    let columns = [Some(&facts.own), facts.session.as_ref(), facts.branch.as_ref().map(|(_, t)| t)];
    let row = |of: &dyn Fn(&Tokens) -> u64| {
        columns.map(|t| t.filter(|t| known(t)).map_or_else(|| "\u{2013}".to_owned(), |t| count(of(&t.tokens))))
    };
    vec![
        ("Fresh input", row(&|t| t.fresh)),
        ("Cached input", row(&|t| t.cached)),
        ("Output", row(&|t| t.output)),
        ("Reasoning in it", row(&|t| t.reasoning)),
        ("Total", row(&Tokens::total)),
        ("Jobs", columns.map(|t| t.map_or_else(|| "\u{2013}".to_owned(), |t| t.jobs.to_string()))),
    ]
}

pub(super) fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// What is missing from the numbers, in plain words; empty when nothing is known to be.
pub(super) fn gaps(facts: &Facts) -> Vec<String> {
    let mut out = Vec::new();
    if facts.reading {
        out.push("Still counting: the numbers will change.".to_owned());
    }
    if !facts.reading && !known(&facts.own) {
        out.push(if facts.live {
            "This job has reported no request yet.".into()
        } else {
            "This job's log has no token counts Switch can read.".into()
        });
    } else if facts.own.live > 0 {
        out.push("This job is still running: its numbers so far.".into());
    }
    if facts.own.stopped > 0 {
        out.push("This job was stopped: a request under way then is not counted.".into());
    }
    if facts.own.unsure > 0 {
        out.push("This job's counter does not add up, so its numbers may be off.".into());
    }
    if facts.own.compactions > 0 {
        let times = plural(facts.own.compactions as usize, "request", "requests");
        out.push(format!("Codex compacted this conversation and leaves that out of its counts ({times})."));
    }
    let of = |name: &str, t: &Totals, out: &mut Vec<String>| {
        let mut parts = Vec::new();
        if t.uncounted > 0 && !facts.reading && t.jobs > 1 {
            parts.push(format!("no count for {} of {} jobs", t.uncounted, t.jobs));
        }
        if t.live > facts.own.live {
            parts.push(format!("{} still running", plural(t.live - facts.own.live, "other job", "other jobs")));
        }
        if t.stopped > facts.own.stopped {
            parts.push(format!("{} stopped early", plural(t.stopped - facts.own.stopped, "other job", "other jobs")));
        }
        if t.unsure > facts.own.unsure {
            parts.push("a counter that does not add up".into());
        }
        if t.compactions > facts.own.compactions {
            let more = plural((t.compactions - facts.own.compactions) as usize, "more compaction", "more compactions");
            parts.push(format!("{more} left out"));
        }
        if !parts.is_empty() {
            out.push(format!("{name}: {}.", parts.join(", ")));
        }
    };
    match &facts.session {
        Some(t) => of("Session", t, &mut out),
        None => out.push("Session: not known yet.".into()),
    }
    if let Some((_, t)) = &facts.task {
        of("Task", t, &mut out);
    }
    match &facts.branch {
        Some((_, t)) => of("Branch", t, &mut out),
        None => out.push(match &facts.job.branch {
            Some(_) => "Branch: the folder was on no branch when the job started.".into(),
            None => "Branch: not known. The folder is gone, is not in Git, or its history does not reach back.".into(),
        }),
    }
    if !facts.damaged.is_empty() {
        let names = facts.damaged.join(" and ");
        out.push(format!(
            "{names} cannot be read. Switch does not write over a damaged file, so nothing new is saved until you move it out of Switch's settings folder."
        ));
    }
    out
}

/// What the sums are of.
fn remarks(facts: &Facts) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((tag, totals)) = &facts.task {
        let n = if known(totals) { count(totals.tokens.total()) } else { "unknown".into() };
        out.push(format!("Task {tag}: {n} tokens across {}.", plural(totals.jobs, "known job", "known jobs")));
    }
    if let Some(branch) = &facts.job.branch
        && let Some(at) = &branch.revision
    {
        out.push(format!("Started at commit {}.", at.get(..9).unwrap_or(at)));
    }
    if let Some((name, totals)) = &facts.branch {
        out.push(format!("Branch {name}: known worker jobs only. Earlier jobs may be missing."));
        if totals.models.len() > 1 {
            let models: Vec<_> = totals
                .models
                .iter()
                .map(|(model, effort, jobs, t)| {
                    let jobs = plural(*jobs, "job", "jobs");
                    format!("{} {} ({jobs})", model_name(model, effort.as_deref()), count(t.total()))
                })
                .collect();
            out.push(format!("By model: {}.", models.join(", ")));
        }
    }
    if let Some(session) = facts.session.as_ref().filter(|s| known(s)) {
        out.push(if session.counter && !session.agents.is_zero() {
            "Session: the worker's own counter and what the known jobs' sub-agents used.".into()
        } else if session.counter {
            "Session: the worker's own counter.".into()
        } else {
            "Session: the sum of the jobs Switch knows.".into()
        });
    }
    out
}

const ROW: f32 = 20.0;

/// The section with its title and nothing under the numbers; returns its height.
pub(super) fn table<const N: usize>(
    p: &mut Painter,
    pal: &Palette,
    x: f32,
    y: f32,
    w: f32,
    heads: [&str; N],
    rows: Vec<(&'static str, [String; N])>,
) -> f32 {
    p.text(Face::Semibold, 13.0, x, y + 10.0, "Usage", pal.text, w);
    26.0 + columns(p, pal, x, y + 26.0, w, heads, rows)
}

fn columns<const N: usize>(
    p: &mut Painter,
    pal: &Palette,
    x: f32,
    from: f32,
    w: f32,
    heads: [&str; N],
    rows: Vec<(&'static str, [String; N])>,
) -> f32 {
    let mut y = from;
    let label_w = super::LABEL_W.min(w * 0.31);
    let column = ((w - label_w) / N as f32).min(130.0);
    let right = |i: usize| x + label_w + column * (i + 1) as f32;
    for (i, head) in heads.into_iter().enumerate() {
        p.text_right(Face::Ui, 12.0, right(i), y + 9.0, head, pal.muted);
    }
    y += ROW + 1.0;
    p.fill(Rect::new(x, y - 2.0, label_w + column * N as f32, p.px()), pal.line);
    for (label, cells) in rows {
        let face = if label == "Total" { Face::Semibold } else { Face::Ui };
        p.text(Face::Ui, 12.0, x, y + 10.0, label, pal.muted, label_w - 6.0);
        for (i, cell) in cells.iter().enumerate() {
            p.text_right(face, 12.5, right(i), y + 10.0, cell, if i == 0 { pal.text } else { pal.muted });
        }
        y += ROW;
    }
    y - from
}

/// Draws the section at `y`; returns its height.
pub(super) fn draw(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32, facts: Option<&Facts>) -> f32 {
    let from = y;
    let mut y = y;
    p.text(Face::Semibold, 13.0, x, y + 10.0, "Usage", pal.text, w);
    y += 26.0;
    let Some(facts) = facts else {
        p.text(Face::Ui, 12.0, x, y + 9.0, "Counting\u{2026}", pal.muted, w);
        return y + ROW - from;
    };
    y += columns(p, pal, x, y, w, ["This job", "Session", "Branch"], rows(facts)) + 6.0;
    let gaps = gaps(facts).join(" ");
    if !gaps.is_empty() {
        let text = format!("Not complete. {gaps}");
        let color = mdshared_ui::tokens::legible(pal.warn, pal.page, 4.5);
        y += p.paragraph_wrapped(Face::Ui, 12.0, x, y, w, &text, color, Wrap::Words) + 4.0;
    }
    let remarks = remarks(facts).join(" ");
    if !remarks.is_empty() {
        y += p.paragraph_wrapped(Face::Ui, 12.0, x, y, w, &remarks, pal.muted, Wrap::Words) + 4.0;
    }
    y - from
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_core::bridge::branch::Branch;
    use claude_switch_core::bridge::ledger::Record;

    fn tokens(fresh: u64, cached: u64, output: u64) -> Tokens {
        Tokens { fresh, cached, output, reasoning: output / 2 }
    }

    fn facts() -> Facts {
        let own = Totals { tokens: tokens(70_238, 29_944_511, 34_024), jobs: 1, ..Totals::default() };
        let session =
            Totals { tokens: tokens(1_000_000, 450_000_000, 1_217_149), counter: true, jobs: 4, ..own.clone() };
        let branch =
            Branch { repo: "r".into(), name: Some("feat/one".into()), created_s: None, revision: None, worktree: None };
        Facts {
            key: ("d".into(), "job_a_1".into()),
            job: Record { branch: Some(branch), counted_to: Some(1), ..Record::default() },
            own: own.clone(),
            session: Some(session),
            task: None,
            branch: Some(("feat/one".into(), own)),
            large: None,
            reading: false,
            live: false,
            change: Default::default(),
            damaged: Vec::new(),
        }
    }

    #[test]
    fn the_jobs_own_use_stands_beside_the_sessions_and_unknown_counts_are_dashes() {
        let mut f = facts();
        let row = |f: &Facts, label: &str| rows(f).into_iter().find(|(l, _)| *l == label).unwrap().1;
        assert_eq!(row(&f, "Total"), ["30.05M", "452.22M", "30.05M"]);
        assert_eq!(row(&f, "Fresh input")[0], "70.2K");
        assert_eq!(gaps(&f), Vec::<String>::new(), "nothing missing, nothing said");
        f.own.uncounted = 1;
        (f.session, f.branch, f.job.branch) = (None, None, None);
        assert_eq!(row(&f, "Total"), ["\u{2013}"; 3], "never a zero for what is not known");
        let said = gaps(&f).join(" ");
        assert!(said.contains("no token counts") && said.contains("Branch: not known"), "{said}");
        // Ended with its log gone, so never counted: it has nothing left to report.
        f.job.counted_to = None;
        assert!(gaps(&f)[0].contains("no token counts"), "{:?}", gaps(&f));
        f.live = true;
        assert!(gaps(&f)[0].contains("no request yet"), "{:?}", gaps(&f));
    }

    #[test]
    fn what_is_missing_is_said() {
        let mut f = facts();
        (f.own.compactions, f.own.stopped) = (2, 1);
        let branch = &mut f.branch.as_mut().unwrap().1;
        (branch.jobs, branch.uncounted, branch.live) = (5, 2, 1);
        let said = gaps(&f).join(" ");
        for part in ["2 requests", "was stopped", "no count for 2 of 5 jobs", "1 other job still running"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        f.damaged = vec!["worker-usage.json"];
        assert!(gaps(&f).join(" ").contains("worker-usage.json cannot be read"), "{:?}", gaps(&f));
        f.reading = true;
        assert!(gaps(&f)[0].starts_with("Still counting"));
    }

    #[test]
    fn counts_keep_two_places_in_the_millions() {
        for (n, text) in [
            (0, "0"),
            (999, "999"),
            (70_238, "70.2K"),
            (999_949, "999.9K"),
            (999_950, "1.00M"),
            (30_048_773, "30.05M"),
            (2_027_862_606, "2.03B"),
        ] {
            assert_eq!(count(n), text);
        }
    }
}
