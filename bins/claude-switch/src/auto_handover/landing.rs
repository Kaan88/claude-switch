//! How an automatic handover lands in a chat that background reports keep waking.
//!
//! The writer's summary is the only part that costs a model call. It is kept ([`Finished`]) until
//! the session is handed over, and each try to continue reads the transcript again and adds what
//! came in since, word for word: a report that arrives while the summary is written or waits for
//! `/clear` costs nothing and is not lost. A new summary is written only when there is none, when
//! too much came in for the old one, or when Claude Code replaced the conversation, with growing
//! pauses ([`paid_pause`]). At the hard limit the last summary goes, whatever came in.
//!
//! The first one is written ahead ([`Ahead`]), once the context is near its point and while the
//! chat works on, so that the handover itself is a matter of seconds.
use super::*;
use claude_switch_core::compact::{Finished, Handover};
use std::sync::atomic::{AtomicBool, Ordering};

const PAID_PAUSE: Duration = Duration::from_secs(2 * 60);
const PAID_PAUSE_MAX: Duration = Duration::from_secs(60 * 60);
/// What may come in after a summary before it is written anew: one part of a summary.
const ADDED: usize = compact::PART_CHARS;
/// The recent messages kept word for word beside a summary, at least and at most (tokens; the
/// most is a native chat's, `compaction::recent_tokens`).
const RECENT_MIN: usize = 2_000;
const RECENT: usize = 15_000;
/// The whole text stays below what is pasted rather than read from its file
/// (`compact_open::IN_PLACE_INLINE`), unless what came in since alone is more.
const ROOM: usize = 96_000;
/// After this many failures at the hard limit the agent's own note goes without a summary.
const FAILURES: u32 = 3;
/// Between two free tries, and between two looks while a paid one has to wait.
pub(crate) const LAND_AGAIN: Duration = Duration::from_secs(10);
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// The same reason is written to the start log again only after this long.
const LOG_AGAIN: Duration = Duration::from_secs(10 * 60);

pub(crate) const WENT_ON: &str = "the chat went on; what came in is added at its next pause";
const OUTGROWN: &str = "too much came in since the summary; a new one is written after a pause";
const REPLACED: &str = "Claude Code compacted the chat since the summary; a new one is written after a pause";
const FAILED: &str = "the summary could not be written; Switch tries again after a pause";
const WRITING: &str = "its summary is being written";

/// The wait after the `n`th summary paid for (from 1) before the next: 2 minutes, doubling to an
/// hour. A chat whose handover never lands costs at most five summaries in its first hour (at 0,
/// 2, 6, 14 and 30 minutes) and one an hour after that.
pub(super) fn paid_pause(n: u32) -> Duration {
    PAID_PAUSE.saturating_mul(1 << n.saturating_sub(1).min(5)).min(PAID_PAUSE_MAX)
}

/// The tries to hand over one session.
#[derive(Debug, Default)]
pub(super) struct Landing {
    session: String,
    /// The last finished summary.
    pub finished: Option<Finished>,
    /// The kept one was looked for on disk.
    looked: bool,
    paid: u32,
    failed: u32,
    /// No summary is paid for before this.
    until: Option<Instant>,
    /// Nothing is tried before this.
    again: Option<Instant>,
    /// Too much came in for the finished one: it goes only at the hard limit.
    outgrown: bool,
    /// Why the last try did not continue: for the tab's mark, until it lands.
    pub why: Option<&'static str>,
    logged: Option<(String, Instant)>,
}

impl Landing {
    pub fn of(&mut self, session: &str) -> &mut Self {
        if !self.session.eq_ignore_ascii_case(session) {
            *self = Self { session: session.to_owned(), ..Self::default() };
        }
        self
    }

    pub fn is_of(&self, session: &str) -> bool {
        self.session.eq_ignore_ascii_case(session)
    }

    fn may_pay(&self, now: Instant) -> bool {
        self.until.is_none_or(|at| now >= at)
    }

    /// Whether a try may start now (`hard`: at the hard limit); otherwise the tab is looked at
    /// again later.
    fn due(&self, now: Instant, hard: bool) -> bool {
        let lands = self.finished.is_some() && (hard || !self.outgrown);
        self.again.is_none_or(|at| now >= at) && (lands || self.may_pay(now))
    }

    pub fn brief(
        &self,
        session: Session,
        name: String,
        goal: Option<String>,
        note: Option<String>,
        hard: bool,
    ) -> Brief {
        Brief {
            session,
            name,
            goal,
            note,
            finished: self.finished.clone(),
            recent: RECENT,
            may_pay: self.may_pay(Instant::now()),
            hard,
            failed: self.failed,
        }
    }

    /// A summary was asked for, whatever became of it.
    pub fn paid(&mut self, now: Instant) {
        self.paid += 1;
        self.until = Some(now + paid_pause(self.paid));
        self.outgrown = false;
    }

    /// A try was cancelled: what it asked for counts all the same.
    pub fn cancelled(&mut self, paid: &AtomicBool) {
        if paid.load(Ordering::Relaxed) {
            self.paid(Instant::now());
        }
    }
}

/// What a try works from.
pub(super) struct Brief {
    pub session: Session,
    pub name: String,
    pub goal: Option<String>,
    pub note: Option<String>,
    pub finished: Option<Finished>,
    /// The recent messages kept word for word (tokens).
    pub recent: usize,
    pub may_pay: bool,
    /// The context is at the hard limit.
    pub hard: bool,
    pub failed: u32,
}

#[derive(Debug)]
pub(super) struct Done {
    pub text: String,
    /// The transcript as `text` covers it.
    pub stamp: Stamp,
    pub finished: Option<Finished>,
    /// The writer failed, and an earlier summary (or the agent's note alone) went instead.
    pub fell_back: Option<String>,
}

#[derive(Debug)]
pub(super) enum End {
    Ready(Box<Done>),
    /// The transcript was being written meanwhile: tried again at no cost.
    Moved(Option<Finished>),
    /// Needs a new summary, which has to wait.
    Later(&'static str),
}

enum Land {
    Ready(Done),
    Moved,
    Not(&'static str),
}

/// Whether the first `len` bytes of `file` end with a whole record.
fn whole(file: &std::path::Path, len: u64) -> bool {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut last = [0];
    len == 0
        || std::fs::File::open(file).is_ok_and(|mut f| {
            f.seek(SeekFrom::Start(len - 1)).is_ok() && f.read_exact(&mut last).is_ok() && last == *b"\n"
        })
}

fn read(brief: &Brief, cancelled: &dyn Fn() -> bool) -> Result<Option<(Handover, Stamp)>, String> {
    let file = &brief.session.file;
    let sampled = stamp(file).ok_or("The transcript could not be read.")?;
    let data = Handover::read_cancel(brief.session.clone(), brief.name.clone(), cancelled)
        .map_err(|e| format!("Could not read the transcript: {e}"))?
        .with_goal(brief.goal.as_deref());
    let settled = data.basis() == sampled.1 && whole(file, sampled.1) && stamp(file) == Some(sampled);
    Ok(settled.then_some((data, sampled)))
}

/// `finished` with the transcript as it is now. `any`: however much came in since.
fn land(brief: &Brief, finished: &Finished, any: bool, cancelled: &dyn Fn() -> bool) -> Result<Land, String> {
    let file = &brief.session.file;
    let Some((data, sampled)) = read(brief, cancelled)? else { return Ok(Land::Moved) };
    if !finished.fits(file) {
        return Ok(Land::Not(REPLACED));
    }
    let note = brief.note.as_deref();
    let data = data.with_newest(String::new());
    let base = data.append_context(finished.body.clone()).len() + note.map_or(0, str::len);
    let recent = brief.recent.min(ROOM.saturating_sub(base) / 4).max(RECENT_MIN);
    // Unreadable now: read again at the next try, as one that is being written.
    let Ok(newest) = compact::newest(file, sampled.1, finished.basis, recent, ADDED, note) else {
        return Ok(Land::Moved);
    };
    if newest.replaced {
        return Ok(Land::Not(REPLACED));
    }
    if !any && newest.added > ADDED {
        return Ok(Land::Not(OUTGROWN));
    }
    let text = rollover::compose(note, &data.with_newest(newest.text).append_context(finished.body.clone()));
    if stamp(file) != Some(sampled) {
        return Ok(Land::Moved);
    }
    Ok(Land::Ready(Done { text, stamp: sampled, finished: Some(finished.clone()), fell_back: None }))
}

/// A new summary of the transcript as far as it can be read now, kept on disk. The chat may work
/// on meanwhile: what it writes after that is added by [`land`]. `None`: read in the middle of a
/// record, tried again at no cost.
fn summarize(
    brief: &Brief,
    roots: Option<&Roots>,
    write: impl FnOnce(Handover) -> Result<String, String>,
    paid: &AtomicBool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Finished>, String> {
    let file = &brief.session.file;
    let data = Handover::read_cancel(brief.session.clone(), brief.name.clone(), cancelled)
        .map_err(|e| format!("Could not read the transcript: {e}"))?
        .with_goal(brief.goal.as_deref());
    if !whole(file, data.basis()) {
        return Ok(None);
    }
    let finished =
        Finished::of(&data, brief.note.clone()).map_err(|e| format!("Could not read the transcript: {e}"))?;
    paid.store(true, Ordering::Relaxed);
    let finished = finished.with_body(write(data)?);
    if let Some(roots) = roots {
        // Only a restart or a crash needs the file; without it the summary is written again.
        let _ = finished.save(roots);
    }
    Ok(Some(finished))
}

/// One try, off the window's thread: the kept summary with what came in since, else a new one
/// from `write`, else (at the hard limit, or when the writer fails) whatever there is.
pub(super) fn make(
    brief: &Brief,
    roots: Option<&Roots>,
    write: impl FnOnce(Handover) -> Result<String, String>,
    paid: &AtomicBool,
    cancelled: &dyn Fn() -> bool,
) -> Result<End, String> {
    let file = &brief.session.file;
    let mut kept = brief.finished.clone();
    let mut why = None;

    if let Some(finished) = &kept {
        match land(brief, finished, brief.hard, cancelled)? {
            Land::Ready(done) => return Ok(End::Ready(Box::new(done))),
            Land::Moved => return Ok(End::Moved(kept)),
            Land::Not(reason) => {
                why = Some(reason);
                if reason == REPLACED {
                    kept = None;
                }
            }
        }
    }
    if !brief.may_pay {
        return Ok(End::Later(why.unwrap_or(FAILED)));
    }
    let failure = match summarize(brief, roots, write, paid, cancelled) {
        Ok(None) => return Ok(End::Moved(kept)),
        Ok(Some(finished)) => {
            return Ok(match land(brief, &finished, true, cancelled) {
                Ok(Land::Ready(done)) => End::Ready(Box::new(done)),
                // Paid for: it stays for the next try, whatever kept this one.
                _ => End::Moved(Some(finished)),
            });
        }
        Err(why) => why,
    };
    if cancelled() {
        return Err(failure);
    }
    // The writer failed: the last summary with everything that came in since, else at the hard
    // limit the agent's own note over the same local facts.
    let last = match kept {
        Some(finished) => finished,
        None if brief.hard && brief.note.is_some() && brief.failed + 1 >= FAILURES => {
            let Some((_, sampled)) = read(brief, cancelled)? else { return Ok(End::Moved(None)) };
            Finished::new(&brief.session.id, file, sampled.1, compact::THIN_SUMMARY.into(), brief.note.clone())
                .map_err(|e| format!("{failure} ({e})"))?
        }
        None => return Err(failure),
    };
    match land(brief, &last, true, cancelled)? {
        Land::Ready(done) => Ok(End::Ready(Box::new(Done { fell_back: Some(failure), ..done }))),
        Land::Moved => Ok(End::Moved(Some(last))),
        Land::Not(_) => Err(failure),
    }
}

/// The summary kept on disk for `session` (Switch was restarted since), if it still goes with
/// `file`: one of a transcript that was rewritten or compacted since is no use, nor is the note it
/// was made with. Reads both files: not for the window's thread.
pub(super) fn kept(roots: &Roots, session: &str, file: &std::path::Path) -> Option<Finished> {
    let finished = Finished::load(roots, session)?;
    let end = stamp(file)?.1;
    let replaced = || compact::newest(file, end, finished.basis, 0, ADDED, None).map(|newest| newest.replaced);
    (finished.fits(file) && matches!(replaced(), Ok(false))).then_some(finished)
}

/// A summary being written ahead of its handover.
pub(super) struct Ahead {
    pub tab: u64,
    pub session: String,
    pub job: Job<Result<Option<Finished>, String>>,
    pub paid: Arc<AtomicBool>,
    pub fell_back: Fallback,
}

impl TabAuto {
    /// Whether the finished summary of `session` is there for the next try.
    pub(crate) fn keeps_summary(&self, session: &str) -> bool {
        self.landing.is_of(session) && self.landing.finished.is_some()
    }

    /// Why the handover of `session` that is due has not continued yet, for the tab's mark.
    pub(super) fn landing_status(&self, session: Option<&str>) -> Option<(&'static str, &'static str)> {
        session.is_some_and(|s| self.landing.is_of(s)).then_some(())?;
        Some(("Automatic handover waiting", self.landing.why?))
    }

    /// Whether [`kept`] is still to be looked for.
    pub(super) fn may_recall(&self, session: &str) -> bool {
        !self.landing.is_of(session) || !self.landing.looked && self.landing.finished.is_none()
    }

    /// What was looked for ([`kept`]), taken once, with the note it was made with when the
    /// handover is due (`due`): the agent is not asked for another one. Below its point a session
    /// only reopened is not handed over for an old note.
    pub(super) fn recall_finished(&mut self, session: &str, kept: Option<Finished>, prompt: Option<u64>, due: bool) {
        let landing = self.landing.of(session);
        if std::mem::replace(&mut landing.looked, true) || landing.finished.is_some() {
            return;
        }
        let Some(finished) = kept else { return };
        // A message of the user's since then: the note is old, the summary with it added is not.
        if due && self.note.is_none() && finished.note.is_some() && prompt.is_none_or(|at| at < finished.basis) {
            self.note = Some(Note::Ready { session: session.to_owned(), note: finished.note.clone(), elapsed: None });
            self.note_turn = Some(finished.basis);
        }
        self.landing.finished = Some(finished);
    }
}

impl AppState {
    /// Whether a try for `session` may start; if not, it is looked at again at the next poll.
    pub(super) fn landing_due(&mut self, tab: u64, session: &str, now: Instant) -> bool {
        let of = |d: &Decided| d.hard && d.session.eq_ignore_ascii_case(session);
        let hard = self.tabs.get(tab).and_then(|t| t.auto.decided.as_ref()).is_some_and(of);
        let writing = self.compact.auto.ahead.as_ref().is_some_and(|a| a.session.eq_ignore_ascii_case(session));
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let landing = t.auto.landing.of(session);
        if writing {
            landing.why = Some(WRITING);
        }
        let due = !writing && landing.due(now, hard);
        if !due {
            t.auto.stamp = None;
        }
        due
    }

    /// Writes the summary of a session near its handover point while the chat works on, once: it
    /// is one of the summaries [`paid_pause`] counts. One is written at a time.
    pub(super) fn write_ahead(&mut self, tab: u64, session: &str, now: Instant) {
        if self.compact.auto.ahead.is_some() || self.compact.auto.making.is_some() {
            return;
        }
        let busy = self.compact.jobs.of(session).is_some() || self.handover_continuing(session).is_some();
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let Some(t) = self.tabs.get_mut(tab).filter(|_| !busy) else { return };
        let landing = t.auto.landing.of(session);
        if landing.finished.is_some() || !landing.due(now, false) {
            return;
        }
        let Some(account) = t.account.clone() else { return };
        let Some(source) = self.by_id.get(session).and_then(|&i| self.sessions.get(i)).cloned() else { return };
        let name = self.title_of(&source).to_owned();
        let goal = self.marks.goal(session).map(str::to_owned);
        let (writer, fell_back) = self.summary_writer(&roots, &account);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let brief = t.auto.landing.of(session).brief(source, name, goal, None, false);
        let paid = Arc::new(AtomicBool::new(false));
        let paying = paid.clone();
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            let cancelled = || cancel.cancelled();
            summarize(&brief, Some(&roots), |data| writer(data, &cancelled), &paying, &cancelled)
        });
        if let Ok(job) = job {
            self.compact.auto.ahead = Some(Ahead { tab, session: session.to_owned(), job, paid, fell_back });
        }
    }

    /// The summary written ahead, once it is finished: kept for the handover.
    pub(super) fn take_ahead(&mut self, now: Instant) {
        let Some(Ahead { tab, session, job, paid, fell_back }) =
            self.compact.auto.ahead.take_if(|ahead| !ahead.job.running())
        else {
            return;
        };
        self.say_fell_back(&fell_back);
        let end = job.take().unwrap_or_else(|| Err("The handover worker stopped.".into()));
        // A closed tab, or one that went on elsewhere: the file is there if the session comes back.
        let Some(t) = self.tabs.get_mut(tab).filter(|t| t.resume_id.as_deref() == Some(session.as_str())) else {
            return;
        };
        t.auto.stamp = None;
        let landing = t.auto.landing.of(&session);
        if paid.load(Ordering::Relaxed) {
            landing.paid(now);
        }
        landing.why = None;
        match end {
            Ok(Some(finished)) => landing.finished = Some(finished),
            Ok(None) => {}
            // Said to the user only if it is still so when the handover is due.
            Err(why) => {
                landing.why = Some(FAILED);
                self.log_not_landed(tab, &session, &format!("written ahead: {why}"), now);
            }
        }
    }

    /// The summary written ahead for `session` or `tab` is of no use any more.
    pub(super) fn cancel_ahead(&mut self, tab: Option<u64>, session: Option<&str>) {
        let of = |a: &mut Ahead| {
            tab == Some(a.tab) || session.is_some_and(|session| session.eq_ignore_ascii_case(&a.session))
        };
        let Some(ahead) = self.compact.auto.ahead.take_if(of) else { return };
        ahead.job.cancel();
        if let Some(t) = self.tabs.get_mut(ahead.tab) {
            t.auto.landing.of(&ahead.session).cancelled(&ahead.paid);
        }
    }

    /// The try for `session` did not continue: said on the tab and in the start log, and tried
    /// again `after` a while, for as long as the context is past its point.
    pub(crate) fn auto_land_again(&mut self, tab: u64, session: &str, why: &'static str, after: Duration) {
        let now = Instant::now();
        self.log_not_landed(tab, session, why, now);
        if let Some(t) = self.tabs.get_mut(tab) {
            let landing = t.auto.landing.of(session);
            (landing.why, landing.again) = (Some(why), Some(now + after));
        }
        self.auto_retry(tab, session);
    }

    /// Why the handover did not go on, in the start log; also for a tab closed meanwhile.
    pub(crate) fn log_not_landed(&mut self, tab: u64, session: &str, why: &str, now: Instant) {
        let mut state = (0, false);
        if let Some(t) = self.tabs.get_mut(tab) {
            let landing = t.auto.landing.of(session);
            if landing.logged.as_ref().is_some_and(|(was, at)| was == why && now < *at + LOG_AGAIN) {
                return;
            }
            landing.logged = Some((why.to_owned(), now));
            state = (landing.paid, landing.finished.is_some());
        }
        let (paid, kept) = state;
        if let Source::Real(roots) = &self.source {
            // An error text of the writer's: one line, and no more than says what failed.
            let why: String = why.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect();
            write_start_log(roots, &format!("not continued session={session} summaries={paid} kept={kept} why={why}"));
        }
    }

    /// The end of a try. `paid`: a summary was asked for.
    pub(super) fn landing_ended(
        &mut self,
        tab: u64,
        session: &str,
        paid: bool,
        end: Result<End, String>,
    ) -> Option<Done> {
        let now = Instant::now();
        let landing = self.tabs.get_mut(tab)?.auto.landing.of(session);
        if paid {
            landing.paid(now);
        }
        match end {
            Ok(End::Ready(done)) => {
                if done.finished.is_some() {
                    landing.finished.clone_from(&done.finished);
                }
                landing.failed = if done.fell_back.is_some() { landing.failed + 1 } else { 0 };
                if let Some(why) = &done.fell_back {
                    let why = format!("the writer failed, an earlier summary goes instead: {why}");
                    self.log_not_landed(tab, session, &why, now);
                }
                return Some(*done);
            }
            Ok(End::Moved(finished)) => {
                landing.finished = finished;
                self.auto_land_again(tab, session, WENT_ON, LAND_AGAIN);
            }
            Ok(End::Later(why)) => {
                landing.outgrown = true;
                self.auto_land_again(tab, session, why, LOOK_AGAIN);
            }
            Err(why) => {
                landing.failed += 1;
                let first = landing.failed == 1;
                let minutes = paid_pause(landing.paid).as_secs() / 60;
                self.log_not_landed(tab, session, &why, now);
                self.auto_land_again(tab, session, FAILED, LAND_AGAIN);
                if first {
                    self.warn(
                        "Automatic handover waiting",
                        format!("{why} Switch tries again in {minutes} minutes, then with longer pauses."),
                    );
                }
            }
        }
        None
    }

    /// Summaries of sessions their tabs have left are not needed any more.
    pub(super) fn forget_landed(&mut self) {
        let Source::Real(roots) = &self.source else { return };
        for tab in &mut self.tabs.list {
            let Some(now) = tab.resume_id.as_deref().filter(|_| tab.in_place.is_none()) else { continue };
            if !tab.auto.landing.session.is_empty() && !tab.auto.landing.is_of(now) {
                let left = std::mem::take(&mut tab.auto.landing);
                Finished::forget(roots, &left.session);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write as _;

    const NOTE: &str = "Branch fix/x, job 7 runs, next: merge.";

    fn chat(name: &str) -> (std::path::PathBuf, Brief) {
        let root = std::env::temp_dir().join(format!("cs-landing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut session = crate::demo::scan(&crate::demo::config()).sessions.remove(0);
        (session.id, session.file) = ("9c43a701-c0d3-4305-bee8-237fb748723e".into(), root.join("s.jsonl"));
        let brief = Brief {
            session,
            name: "Coordinator".into(),
            goal: None,
            note: Some(NOTE.into()),
            finished: None,
            recent: RECENT,
            may_pay: true,
            hard: false,
            failed: 0,
        };
        add(
            &brief,
            json!({"type":"user","origin":{"kind":"human"},"message":{"role":"user","content":"Merge only with my yes."}}),
        );
        answer(&brief, "Understood.");
        (root, brief)
    }

    fn add(brief: &Brief, record: serde_json::Value) {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&brief.session.file).unwrap();
        writeln!(file, "{record}").unwrap();
    }

    fn answer(brief: &Brief, text: &str) {
        add(
            brief,
            json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":text}]}}),
        );
    }

    /// A worker's report as Claude Code records it: queued, taken off the queue, delivered.
    fn report(brief: &Brief, text: &str) {
        add(brief, json!({"type":"queue-operation","operation":"enqueue","content":text}));
        add(brief, json!({"type":"queue-operation","operation":"dequeue"}));
        add(
            brief,
            json!({"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":text}}),
        );
        answer(brief, "Noted.");
    }

    fn attempt(brief: &Brief, write: impl FnOnce(Handover) -> Result<String, String>) -> (Result<End, String>, bool) {
        let paid = AtomicBool::new(false);
        let end = make(brief, None, write, &paid, &|| false);
        (end, paid.load(Ordering::Relaxed))
    }

    fn ready(end: Result<End, String>) -> Done {
        match end {
            Ok(End::Ready(done)) => *done,
            other => panic!("not ready: {other:?}"),
        }
    }

    fn unpaid(_: Handover) -> Result<String, String> {
        panic!("a summary was paid for")
    }

    #[test]
    fn a_report_that_arrives_during_the_summary_is_in_the_handover_once() {
        let (root, brief) = chat("during");
        let (end, paid) = attempt(&brief, |_| {
            report(&brief, "Worker 3: the blocker is in parser.rs.");
            Ok("## Goal\n\n> Ship it.".into())
        });
        let done = ready(end);
        assert!(paid && covers(&brief.session.file, done.stamp), "up to date although the chat went on");
        assert_eq!(done.text.matches("the blocker is in parser.rs").count(), 1);
        assert!(done.text.contains("Ship it.") && done.text.contains("Merge only with my yes."));
        assert_eq!(done.text.matches(NOTE).count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_chat_woken_every_few_minutes_costs_five_summaries_in_the_first_hour_and_then_one() {
        let (root, mut brief) = chat("woken");
        let start = Instant::now();
        let mut landing = Landing::default();
        landing.of(&brief.session.id);
        let mut paid_at = Vec::new();
        // Every three minutes, more than a summary takes along each time, and it never lands.
        for wake in 0..160u64 {
            let now = start + Duration::from_secs(wake * 180);
            report(&brief, &"finding ".repeat(9_000));
            if !landing.due(now, false) {
                assert!(landing.finished.is_none() || landing.due(now, true), "at the hard limit it goes");
                continue;
            }
            (brief.finished, brief.may_pay) = (landing.finished.clone(), landing.may_pay(now));
            let (end, paid) = attempt(&brief, |_| Ok("## Goal\n\n> Ship it.".into()));
            if paid {
                landing.paid(now);
                paid_at.push(wake * 3);
            }
            match end.unwrap() {
                End::Ready(done) => landing.finished = done.finished,
                End::Later(why) => {
                    assert_eq!(why, OUTGROWN);
                    landing.outgrown = true;
                }
                End::Moved(_) => panic!("nothing was being written"),
            }
        }
        assert!(paid_at.iter().filter(|m| **m < 60).count() <= 5, "{paid_at:?}");
        assert!(paid_at.windows(2).filter(|w| w[0] >= 60).all(|w| w[1] - w[0] >= 60), "{paid_at:?}");
        assert!(paid_at.len() >= 8, "it never gives up: {paid_at:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_summary_written_while_the_turn_runs_on_is_there_when_the_handover_is_due() {
        let (root, mut brief) = chat("ahead");
        let paid = AtomicBool::new(false);
        brief.note = None;
        let write = |_: Handover| {
            answer(&brief, "Step two is done.");
            Ok("## Goal\n\n> Ship it.".to_owned())
        };
        let finished = summarize(&brief, None, write, &paid, &|| false).unwrap();
        assert!(finished.is_some() && paid.load(Ordering::Relaxed));
        // In the middle of a record nothing is asked for.
        let text = std::fs::read(&brief.session.file).unwrap();
        std::fs::write(&brief.session.file, [text.as_slice(), b"{\"type\":\"us"].concat()).unwrap();
        let paid = AtomicBool::new(false);
        assert_eq!(summarize(&brief, None, unpaid, &paid, &|| false), Ok(None));
        assert!(!paid.load(Ordering::Relaxed));
        std::fs::write(&brief.session.file, text).unwrap();
        (brief.finished, brief.note) = (finished, Some(NOTE.into()));
        let done = ready(attempt(&brief, unpaid).0);
        assert!(done.text.contains("Step two is done.") && done.text.contains("Ship it.") && done.text.contains(NOTE));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_outdated_summary_is_kept_and_goes_at_the_hard_limit_with_all_that_came_in() {
        let (root, mut brief) = chat("outdated");
        let first = ready(attempt(&brief, |_| Ok("## Goal\n\n> Ship it.".into())).0);
        brief.finished = first.finished;
        report(&brief, "A small report.");
        let done = ready(attempt(&brief, unpaid).0);
        assert!(done.text.contains("A small report.") && done.text.contains("Ship it."), "lands for nothing");
        for n in 0..12 {
            report(&brief, &format!("Late {n}: {}", "finding ".repeat(1_000)));
        }
        brief.may_pay = false;
        assert!(matches!(attempt(&brief, unpaid).0, Ok(End::Later(OUTGROWN))));
        brief.hard = true;
        let done = ready(attempt(&brief, unpaid).0);
        assert!((0..12).all(|n| done.text.matches(&format!("Late {n}: ")).count() == 1));
        assert_eq!(done.text.matches("finding").count(), 12_000, "no report is cut");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_writer_leaves_the_last_summary_and_at_the_hard_limit_the_note_alone() {
        let (root, mut brief) = chat("failed");
        let fails = |_: Handover| Err("usage limit reached".to_owned());
        let (end, paid) = attempt(&brief, fails);
        assert!(paid && end.unwrap_err().contains("usage limit"));
        (brief.hard, brief.failed) = (true, FAILURES - 1);
        let done = ready(attempt(&brief, fails).0);
        assert!(done.fell_back.is_some() && done.text.contains(NOTE) && done.text.contains("Merge only with my yes."));
        (brief.hard, brief.failed) = (false, 0);
        brief.finished = ready(attempt(&brief, |_| Ok("## Goal\n\n> Ship it.".into())).0).finished;
        for _ in 0..12 {
            report(&brief, &"finding ".repeat(1_000));
        }
        let done = ready(attempt(&brief, fails).0);
        assert!(done.fell_back.is_some() && done.text.contains("Ship it."));
        assert_eq!(done.text.matches("finding").count(), 12_000);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_restart_goes_on_from_the_kept_summary_and_a_replaced_chat_does_not() {
        let (root, mut brief) = chat("restart");
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let paid = AtomicBool::new(false);
        make(&brief, Some(&roots), |_| Ok("## Goal\n\n> Ship it.".into()), &paid, &|| false).unwrap();
        report(&brief, "While Switch was closed.");
        // A new window knows nothing but the file.
        let found = || kept(&roots, &brief.session.id, &brief.session.file);
        let mut auto = TabAuto::default();
        assert!(auto.may_recall(&brief.session.id));
        auto.recall_finished(&brief.session.id, found(), None, false);
        assert!(auto.note.is_none(), "one only reopened is not handed over for its old note");
        assert!(!auto.may_recall(&brief.session.id), "looked for once");
        let mut auto = TabAuto::default();
        auto.recall_finished(&brief.session.id, found(), None, true);
        assert!(matches!(&auto.note, Some(Note::Ready { note: Some(note), .. }) if note == NOTE), "not asked again");
        brief.finished = auto.landing.finished.clone();
        let done = ready(attempt(&brief, unpaid).0);
        assert!(done.text.contains("Ship it.") && done.text.contains("While Switch was closed."));
        // Claude Code compacted the chat: the old summary does not go with what follows.
        add(&brief, json!({"type":"system","subtype":"compact_boundary"}));
        // Nor is the note it was made with taken back.
        assert!(kept(&roots, &brief.session.id, &brief.session.file).is_none());
        brief.may_pay = false;
        assert!(matches!(attempt(&brief, unpaid).0, Ok(End::Later(REPLACED))));
        Finished::forget(&roots, &brief.session.id);
        assert!(Finished::load(&roots, &brief.session.id).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A transcript rewritten while the writer ran, with the same length and a longer tail, is not
    /// the one the summary read.
    #[test]
    fn a_transcript_rewritten_under_the_writer_does_not_pass_for_the_one_it_read() {
        let (root, mut brief) = chat("rewritten");
        for _ in 0..200 {
            answer(&brief, &"word ".repeat(100));
        }
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let rewrite = |_: Handover| {
            // Far from the end: everything the last records say is the same.
            let text = std::fs::read_to_string(&brief.session.file).unwrap();
            std::fs::write(&brief.session.file, text.replacen("Understood.", "Never mind.", 1)).unwrap();
            Ok("## Goal\n\n> Ship it.".to_owned())
        };
        let paid = AtomicBool::new(false);
        let finished = summarize(&brief, Some(&roots), rewrite, &paid, &|| false).unwrap().unwrap();
        assert!(!finished.fits(&brief.session.file));
        assert!(kept(&roots, &brief.session.id, &brief.session.file).is_none());
        (brief.finished, brief.may_pay) = (Some(finished), false);
        assert!(matches!(attempt(&brief, unpaid).0, Ok(End::Later(REPLACED))));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn at_the_hard_limit_the_summary_goes_however_much_was_written_since() {
        let (root, mut brief) = chat("huge");
        brief.finished = ready(attempt(&brief, |_| Ok("## Goal\n\n> Ship it.".into())).0).finished;
        report(&brief, "The first report since.");
        let output = "x".repeat(6 * 1024 * 1024);
        for n in 0..3 {
            add(
                &brief,
                json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":n.to_string(),"content":output}]}}),
            );
        }
        (brief.hard, brief.may_pay) = (true, false);
        let done = ready(attempt(&brief, unpaid).0);
        assert!(done.text.contains("Ship it.") && done.text.contains("The first report since."));
        let _ = std::fs::remove_dir_all(root);
    }
}
