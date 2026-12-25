//! How an automatic handover lands in a chat that background reports keep waking.
//!
//! The writer's summary is the only part that costs a model call. It is kept ([`Finished`]) until
//! the session is handed over, and each try to continue reads the transcript again and adds what
//! came in since, word for word: a report that arrives while the summary is written or waits for
//! `/clear` costs nothing and is not lost. A new summary is written only when there is none, when
//! too much came in for the old one, or when Claude Code replaced the conversation, with growing
//! pauses ([`paid_pause`]). At the hard limit the last summary goes, whatever came in, and after
//! [`FAILURES`] failed tries the prompts and newest messages go without one. What cannot pass by
//! itself (a transcript that cannot be read) is not tried again: the user is asked.
//!
//! The first one is written ahead ([`Ahead`]), once the context is near its point and while the
//! chat works on, so that the handover itself is a matter of seconds.
use super::*;
use claude_switch_core::compact::{Finished, Fit, Handover, Newest};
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
/// After this many failures at the hard limit the handover goes without a summary, or, if that
/// fails too, the user is asked.
const FAILURES: u32 = 3;
/// Between two free tries, and between two looks while a paid one has to wait.
pub(crate) const LAND_AGAIN: Duration = Duration::from_secs(10);
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// The same reason is written to the start log again only after this long.
const LOG_AGAIN: Duration = Duration::from_secs(10 * 60);

pub(crate) const WENT_ON: &str = "the chat went on; what came in is added at its next pause";
const OUTGROWN: &str = "too much came in since the summary; a new one is written after a pause";
const REPLACED: &str = "Claude Code compacted the chat since the summary; a new one is written after a pause";
const UNDONE: &str = "work the summary covers was undone in the chat; a new one is written after a pause";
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
    /// How often it could not be read.
    unread: u32,
    paid: u32,
    failed: u32,
    /// The user was told that the tries fail.
    told: bool,
    /// No summary is paid for before this.
    until: Option<Instant>,
    /// Nothing is tried before this.
    again: Option<Instant>,
    /// Too much came in for the finished one: it goes only at the hard limit.
    outgrown: bool,
    /// Why the last try did not continue: for the tab's mark, until it lands.
    pub why: Option<&'static str>,
    logged: Option<(String, Instant)>,
    /// How many damaged records the start log was told of.
    damaged: usize,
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
        let without = hard && self.finished.is_none() && self.failed >= FAILURES;
        let lands = without || self.finished.is_some() && (hard || !self.outgrown);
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
            note_at: None,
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

    /// A try failed: the wait before the next. One that cost nothing waits as long as a paid one.
    fn fail(&mut self, now: Instant, paid: bool) -> Duration {
        self.failed += 1;
        if paid {
            return paid_pause(self.paid);
        }
        let pause = paid_pause(self.failed);
        self.until = self.until.max(Some(now + pause));
        pause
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
    /// Where the turn that gave the note is recorded.
    pub note_at: Option<u64>,
    pub finished: Option<Finished>,
    /// The recent messages kept word for word (tokens).
    pub recent: usize,
    pub may_pay: bool,
    /// The context is at the hard limit.
    pub hard: bool,
    pub failed: u32,
}

/// What a try found out, however it ended.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// A summary was asked for: what the try costs.
    pub paid: AtomicBool,
    /// The agent's note is of work that was undone, or of a conversation that was replaced since.
    pub note_gone: AtomicBool,
    /// Where the transcript has damaged records that were left out.
    pub damaged: std::sync::Mutex<Vec<u64>>,
}

impl Found {
    fn read(&self, data: &Handover) {
        *self.damaged.lock().unwrap_or_else(|e| e.into_inner()) = data.damaged().to_vec();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub why: String,
    /// Trying again does not help: the user is asked.
    pub ask: bool,
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Self { why, ask: false }
    }
}

/// Whether reading the transcript again gives the same error.
fn lasting(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{InvalidData, InvalidInput};
    matches!(e.kind(), InvalidData | InvalidInput)
}

fn unreadable(e: std::io::Error) -> Failure {
    Failure { why: format!("Could not read the transcript: {e}."), ask: lasting(&e) }
}

#[derive(Debug)]
pub(super) struct Done {
    pub text: String,
    /// The transcript as `text` covers it.
    pub stamp: Stamp,
    pub finished: Option<Finished>,
    /// The writer failed, and an earlier summary (or none) went instead.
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

fn incomplete(brief: &Brief) -> Failure {
    Failure { why: "The transcript ends in an incomplete message.".into(), ask: brief.failed + 1 >= FAILURES }
}

/// The transcript with what is new since `since`; `None` while it is being written.
fn read(
    brief: &Brief,
    since: u64,
    found: &Found,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<(Handover, Stamp)>, Failure> {
    let file = &brief.session.file;
    let sampled = stamp(file).ok_or_else(|| "The transcript could not be read.".to_owned())?;
    let data = Handover::read_since(brief.session.clone(), brief.name.clone(), since, cancelled)
        .map_err(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { incomplete(brief) } else { unreadable(e) })?
        .with_goal(brief.goal.as_deref());
    found.read(&data);
    if !whole(file, data.basis()) {
        return Err(incomplete(brief));
    }
    let settled = data.basis() == sampled.1 && covers(file, sampled);
    Ok(settled.then_some((data, sampled)))
}

/// The agent's note, unless what it tells of is gone: recorded `before` this in a transcript that
/// is another one now, or no longer part of the conversation.
fn note<'a>(brief: &'a Brief, data: &Handover, before: u64, found: &Found) -> Option<&'a str> {
    let note = brief.note.as_deref()?;
    if brief.note_at.is_none_or(|at| at < before || !data.current_note(at, note)) {
        found.note_gone.store(true, Ordering::Relaxed);
    }
    (!found.note_gone.load(Ordering::Relaxed)).then_some(note)
}

/// `finished` with the transcript as it is now. `any`: however much came in since.
fn land(
    brief: &Brief,
    finished: &Finished,
    any: bool,
    found: &Found,
    cancelled: &dyn Fn() -> bool,
) -> Result<Land, Failure> {
    let Some((data, sampled)) = read(brief, finished.basis, found, cancelled)? else { return Ok(Land::Moved) };
    let fit = finished.fits(&data);
    let note = note(brief, &data, if fit == Fit::Replaced { finished.basis } else { 0 }, found);
    match fit {
        Fit::Replaced => return Ok(Land::Not(REPLACED)),
        Fit::Undone => return Ok(Land::Not(UNDONE)),
        Fit::Fits => {}
    }
    let mut data = data.with_newest(Newest::default());
    let base = data.append_context(finished.body.clone()).len() + note.map_or(0, str::len);
    let recent = brief.recent.min(ROOM.saturating_sub(base) / 4).max(RECENT_MIN);
    let newest = data.newest(finished.basis, recent, ADDED, note);
    if !any && newest.added > ADDED {
        return Ok(Land::Not(OUTGROWN));
    }
    let text = rollover::compose(note, &data.with_newest(newest).append_context(finished.body.clone()));
    if !covers(&brief.session.file, sampled) {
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
    found: &Found,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Finished>, Failure> {
    let data = Handover::read_since(brief.session.clone(), brief.name.clone(), 0, cancelled)
        .map_err(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { incomplete(brief) } else { unreadable(e) })?
        .with_goal(brief.goal.as_deref());
    found.read(&data);
    if !whole(&brief.session.file, data.basis()) {
        return Ok(None);
    }
    let mut finished = Finished::of(&data, note(brief, &data, 0, found).map(str::to_owned));
    finished.note_at = finished.note.as_ref().and(brief.note_at);
    found.paid.store(true, Ordering::Relaxed);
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
    found: &Found,
    cancelled: &dyn Fn() -> bool,
) -> Result<End, Failure> {
    let last = brief.hard && brief.failed + 1 >= FAILURES;
    make_once(brief, roots, write, found, cancelled).map_err(|e| Failure { ask: e.ask || last, ..e })
}

fn make_once(
    brief: &Brief,
    roots: Option<&Roots>,
    write: impl FnOnce(Handover) -> Result<String, String>,
    found: &Found,
    cancelled: &dyn Fn() -> bool,
) -> Result<End, Failure> {
    let mut kept = brief.finished.clone();
    let mut why = None;

    if let Some(finished) = &kept {
        match land(brief, finished, brief.hard, found, cancelled)? {
            Land::Ready(done) => return Ok(End::Ready(Box::new(done))),
            Land::Moved => return Ok(End::Moved(kept)),
            Land::Not(reason) => {
                why = Some(reason);
                if reason != OUTGROWN {
                    kept = None;
                }
            }
        }
    }
    let without = brief.hard && kept.is_none();
    let failure = if brief.may_pay {
        match summarize(brief, roots, write, found, cancelled) {
            Ok(None) => return Err(incomplete(brief)),
            Ok(Some(finished)) => {
                return Ok(match land(brief, &finished, true, found, cancelled) {
                    Ok(Land::Ready(done)) => End::Ready(Box::new(done)),
                    // Paid for: it stays for the next try, whatever kept this one.
                    _ => End::Moved(Some(finished)),
                });
            }
            Err(failure) => failure,
        }
    } else if without && brief.failed >= FAILURES {
        "the last tries to write a summary failed".to_owned().into()
    } else {
        return Ok(End::Later(why.unwrap_or(FAILED)));
    };
    if failure.ask || cancelled() {
        return Err(failure);
    }
    // The writer failed: the last summary with everything that came in since, else at the hard
    // limit the prompts and newest messages alone, under the agent's note if there is one.
    let last = match &kept {
        Some(finished) => finished.clone(),
        None if without && brief.failed + 1 >= FAILURES => {
            let Some((data, _)) = read(brief, 0, found, cancelled)? else { return Ok(End::Moved(None)) };
            Finished::of(&data, None).with_body(compact::THIN_SUMMARY.into())
        }
        None => return Err(failure),
    };
    match land(brief, &last, true, found, cancelled)? {
        // No summary is none to go on from: the next try asks the writer again.
        Land::Ready(done) => Ok(End::Ready(Box::new(Done { finished: kept, fell_back: Some(failure.why), ..done }))),
        Land::Moved => Ok(End::Moved(kept)),
        Land::Not(_) => Err(failure),
    }
}

/// The summary kept on disk for `session` (Switch was restarted since), if it still goes with its
/// transcript, and whether the user wrote something since: the note it was made with is old then.
/// One of a transcript that was rewritten, compacted or taken back since is no use, nor is its
/// note. An error may pass: the summary may still be there. Reads both files: not for the
/// window's thread.
pub(super) fn kept(
    roots: &Roots,
    session: &Session,
    cancelled: &dyn Fn() -> bool,
) -> std::io::Result<Option<(Finished, bool)>> {
    let Some(finished) = Finished::load(roots, &session.id)? else { return Ok(None) };
    match Handover::read_since(session.clone(), String::new(), finished.basis, cancelled) {
        Ok(data) => {
            let user = data.user_since(finished.basis)
                || finished
                    .note
                    .as_deref()
                    .is_some_and(|note| finished.note_at.is_none_or(|at| !data.current_note(at, note)));
            Ok((finished.fits(&data) == Fit::Fits).then_some((finished, user)))
        }
        // It stays so: the handover itself will say what is wrong with the transcript.
        Err(e) if lasting(&e) => Ok(None),
        Err(e) => Err(e),
    }
}
/// `body` as the finished summary of `file` as it is now.
#[cfg(test)]
pub(super) fn finished_for_test(session: &str, file: &std::path::Path, body: &str) -> Finished {
    let mut source = crate::demo::scan(&crate::demo::config()).sessions.remove(0);
    (source.id, source.file) = (session.into(), file.into());
    Finished::of(&Handover::read(source, String::new()).unwrap(), None).with_body(body.into())
}

/// A summary being written ahead of its handover.
pub(super) struct Ahead {
    pub tab: u64,
    pub account: String,
    pub session: String,
    pub job: Job<Result<Option<Finished>, Failure>>,
    pub found: Arc<Found>,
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
    /// only reopened is not handed over for an old note. False when it could not be read and is to
    /// be looked for again before anything is paid for; a few times only.
    pub(super) fn recall_finished(
        &mut self,
        session: &str,
        kept: std::io::Result<Option<(Finished, bool)>>,
        due: bool,
    ) -> bool {
        let landing = self.landing.of(session);
        if landing.looked || landing.finished.is_some() {
            return true;
        }
        landing.unread += u32::from(kept.is_err());
        if kept.is_err() && landing.unread < FAILURES {
            return false;
        }
        landing.looked = true;
        let Ok(Some((finished, user_since))) = kept else { return true };
        // A message of the user's since then: the note is old, the summary with it added is not.
        if due && self.note.is_none() && finished.note.is_some() && !user_since {
            self.note = Some(Note::Ready { session: session.to_owned(), note: finished.note.clone(), elapsed: None });
            self.note_turn = finished.note_at;
        }
        self.landing.finished = Some(finished);
        true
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
        if self.compact.auto.ahead.is_some() || self.compact.auto.making.is_some() || self.tab_out_of_usage(tab) {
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
        let found = Arc::new(Found::default());
        let finding = found.clone();
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            let cancelled = || cancel.cancelled();
            summarize(&brief, Some(&roots), |data| writer(data, &cancelled), &finding, &cancelled)
        });
        if let Ok(job) = job {
            self.compact.auto.ahead = Some(Ahead { tab, account, session: session.to_owned(), job, found, fell_back });
        }
    }

    /// The summary written ahead, once it is finished: kept for the handover.
    pub(super) fn take_ahead(&mut self, now: Instant) {
        let Some(Ahead { tab, account, session, job, found, fell_back }) =
            self.compact.auto.ahead.take_if(|ahead| !ahead.job.running())
        else {
            return;
        };
        self.say_fell_back(&fell_back);
        self.log_damaged(tab, &session, &found);
        let end = job.take().unwrap_or_else(|| Err("The handover worker stopped.".to_owned().into()));
        if let Err(failure) = &end {
            self.remember_writer_limit(&account, &failure.why);
        }
        // A closed tab, or one that went on elsewhere: the file is there if the session comes back.
        // One whose session is being checked again has none for a moment, and still takes it.
        let of = |t: &&mut crate::tabs::Tab| {
            t.auto.landing.is_of(&session) && t.resume_id.as_deref().is_none_or(|id| id == session)
        };
        let Some(t) = self.tabs.get_mut(tab).filter(of) else {
            return;
        };
        t.auto.stamp = None;
        let landing = t.auto.landing.of(&session);
        let paid = found.paid.load(Ordering::Relaxed);
        if paid {
            landing.paid(now);
        }
        landing.why = None;
        match end {
            Ok(Some(finished)) => (landing.finished, landing.failed) = (Some(finished), 0),
            Ok(None) => {}
            // Said to the user only if it is still so when the handover is due.
            Err(failure) => {
                landing.fail(now, paid);
                landing.why = Some(FAILED);
                self.log_not_landed(tab, &session, &format!("written ahead: {}", failure.why), now);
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
            t.auto.landing.of(&ahead.session).cancelled(&ahead.found.paid);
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

    /// Damaged records that a try left out, in the start log once: what they said is missing.
    fn log_damaged(&mut self, tab: u64, session: &str, found: &Found) {
        let damaged = found.damaged.lock().unwrap_or_else(|e| e.into_inner());
        let landing = self.tabs.get_mut(tab).map(|t| &mut t.auto.landing).filter(|l| l.is_of(session));
        let (Some(first), Some(landing)) = (damaged.first(), landing) else { return };
        let count = damaged.len();
        if std::mem::replace(&mut landing.damaged, count) != count
            && let Source::Real(roots) = &self.source
        {
            write_start_log(roots, &format!("damaged records left out session={session} count={count} first={first}"));
        }
    }

    /// The end of a try.
    pub(super) fn landing_ended(
        &mut self,
        tab: u64,
        session: &str,
        found: &Found,
        end: Result<End, Failure>,
    ) -> Option<Done> {
        let now = Instant::now();
        self.log_damaged(tab, session, found);
        let auto = &mut self.tabs.get_mut(tab)?.auto;
        if found.note_gone.load(Ordering::Relaxed) && auto.has_note(session) {
            (auto.note, auto.note_turn) = (None, None);
        }
        let paid = found.paid.load(Ordering::Relaxed);
        let landing = auto.landing.of(session);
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
                    if self.failed_out_of_usage(tab, session, why) {
                        return None;
                    }
                    let instead =
                        if done.finished.is_some() { "an earlier summary goes" } else { "it goes without one" };
                    let why = format!("the writer failed, {instead}: {why}");
                    self.log_not_landed(tab, session, &why, now);
                }
                return Some(*done);
            }
            Ok(End::Moved(finished)) => {
                if paid && finished.is_some() {
                    landing.failed = 0;
                }
                landing.finished = finished;
                self.auto_land_again(tab, session, WENT_ON, LAND_AGAIN);
            }
            Ok(End::Later(why)) => {
                landing.outgrown = why == OUTGROWN;
                if !landing.outgrown {
                    landing.finished = None;
                }
                self.auto_land_again(tab, session, why, LOOK_AGAIN);
            }
            Err(Failure { why, ask: true }) => {
                (landing.failed, landing.why) = (0, None);
                self.auto_failed(tab, session, &why);
            }
            Err(Failure { why, ask: false }) => {
                let pause = landing.fail(now, paid);
                let first = !std::mem::replace(&mut landing.told, true);
                let minutes = pause.as_secs() / 60;
                self.log_not_landed(tab, session, &why, now);
                if self.failed_out_of_usage(tab, session, &why) {
                    return None;
                }
                // A paid one is held by its own pause, unless the hard limit is reached meanwhile.
                self.auto_land_again(tab, session, FAILED, if paid { LAND_AGAIN } else { pause });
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

    /// A tab may have followed a manual resume. Detach its old summary but
    /// leave the cache for a window that reopens that session.
    pub(super) fn forget_landed(&mut self) {
        for tab in &mut self.tabs.list {
            let Some(now) = tab.resume_id.as_deref().filter(|_| tab.in_place.is_none()) else { continue };
            if !tab.auto.landing.session.is_empty() && !tab.auto.landing.is_of(now) {
                tab.auto.landing = Landing::default();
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
        let mut brief = Brief {
            session,
            name: "Coordinator".into(),
            goal: None,
            note: Some(NOTE.into()),
            note_at: Some(0),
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
        brief.note_at = Some(stamp(&brief.session.file).unwrap().1);
        answer(&brief, &format!("{NOTE}\n{}", rollover::MARKER));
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

    fn attempt(brief: &Brief, write: impl FnOnce(Handover) -> Result<String, String>) -> (Result<End, Failure>, bool) {
        let found = Found::default();
        let end = make(brief, None, write, &found, &|| false);
        (end, found.paid.load(Ordering::Relaxed))
    }

    fn ready(end: Result<End, Failure>) -> Done {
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
        let found = Found::default();
        brief.note = None;
        let write = |_: Handover| {
            answer(&brief, "Step two is done.");
            Ok("## Goal\n\n> Ship it.".to_owned())
        };
        let finished = summarize(&brief, None, write, &found, &|| false).unwrap();
        assert!(finished.is_some() && found.paid.load(Ordering::Relaxed));
        // In the middle of a record nothing is asked for.
        let text = std::fs::read(&brief.session.file).unwrap();
        std::fs::write(&brief.session.file, [text.as_slice(), b"{\"type\":\"us"].concat()).unwrap();
        let found = Found::default();
        assert_eq!(summarize(&brief, None, unpaid, &found, &|| false), Ok(None));
        assert!(!found.paid.load(Ordering::Relaxed));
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
        assert!(paid && end.unwrap_err().why.contains("usage limit"));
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
        let found = Found::default();
        make(&brief, Some(&roots), |_| Ok("## Goal\n\n> Ship it.".into()), &found, &|| false).unwrap();
        report(&brief, "While Switch was closed.");
        // A new window knows nothing but the file.
        let look = || kept(&roots, &brief.session, &|| false);
        let mut auto = TabAuto::default();
        assert!(auto.may_recall(&brief.session.id));
        auto.recall_finished(&brief.session.id, look(), false);
        assert!(auto.note.is_none(), "one only reopened is not handed over for its old note");
        assert!(!auto.may_recall(&brief.session.id), "looked for once");
        let mut auto = TabAuto::default();
        auto.recall_finished(&brief.session.id, look(), true);
        assert!(matches!(&auto.note, Some(Note::Ready { note: Some(note), .. }) if note == NOTE), "not asked again");
        brief.finished = auto.landing.finished.clone();
        let done = ready(attempt(&brief, unpaid).0);
        assert!(done.text.contains("Ship it.") && done.text.contains("While Switch was closed."));
        // Claude Code compacted the chat: the old summary does not go with what follows.
        add(&brief, json!({"type":"system","subtype":"compact_boundary"}));
        // Nor is the note it was made with taken back.
        assert!(kept(&roots, &brief.session, &|| false).unwrap().is_none());
        brief.may_pay = false;
        assert!(matches!(attempt(&brief, unpaid).0, Ok(End::Later(REPLACED))));
        Finished::forget(&roots, &brief.session.id);
        assert!(Finished::load(&roots, &brief.session.id).unwrap().is_none());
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
            let changed = text.replacen("Merge only", "Never push", 1);
            assert_ne!(text, changed);
            assert_eq!(text.len(), changed.len());
            std::fs::write(&brief.session.file, changed).unwrap();
            Ok("## Goal\n\n> Ship it.".to_owned())
        };
        let found = Found::default();
        let finished = summarize(&brief, Some(&roots), rewrite, &found, &|| false).unwrap().unwrap();
        let now = Handover::read_since(brief.session.clone(), String::new(), finished.basis, || false).unwrap();
        assert_eq!(finished.fits(&now), Fit::Replaced);
        assert!(kept(&roots, &brief.session, &|| false).unwrap().is_none());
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

    /// Review S4: a tab without a note (the fixed mode) goes on too, and nothing is tried for ever.
    #[test]
    fn after_three_failures_at_the_hard_limit_it_goes_without_a_summary_and_without_a_note() {
        let (root, mut brief) = chat("thin");
        (brief.note, brief.note_at) = (None, None);
        let fails = |_: Handover| Err("no writer".to_owned());
        assert!(!attempt(&brief, fails).0.unwrap_err().ask);
        (brief.hard, brief.failed) = (true, FAILURES - 1);
        let done = ready(attempt(&brief, fails).0);
        assert!(done.finished.is_none() && done.text.contains("Merge only with my yes."), "{}", done.text);
        // The failures were below the limit: it does not wait out their pause, nor asks the writer.
        let mut landing = Landing { failed: FAILURES, ..Landing::default() };
        landing.until = Some(Instant::now() + PAID_PAUSE_MAX);
        assert!(landing.due(Instant::now(), true) && !landing.due(Instant::now(), false));
        (brief.failed, brief.may_pay) = (FAILURES, false);
        assert!(ready(attempt(&brief, unpaid).0).finished.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_transcript_that_cannot_be_read_is_asked_about_and_one_that_may_be_is_tried_with_pauses() {
        let (root, mut brief) = chat("unreadable");
        let whole = std::fs::read(&brief.session.file).unwrap();
        let long = json!({"type":"user","message":{"role":"user","content":"x".repeat(49 * 1024 * 1024)}});
        add(&brief, long);
        let (end, paid) = attempt(&brief, unpaid);
        assert!(!paid && end.unwrap_err().ask, "a record over the limit stays so");
        std::fs::remove_file(&brief.session.file).unwrap();
        assert!(!attempt(&brief, unpaid).0.unwrap_err().ask);
        (brief.hard, brief.failed) = (true, FAILURES - 1);
        assert!(attempt(&brief, unpaid).0.unwrap_err().ask, "not at the hard limit for ever");
        // One that cost nothing waits as long as one that did.
        let (now, mut landing) = (Instant::now(), Landing::default());
        assert_eq!([(); 3].map(|()| landing.fail(now, false).as_secs() / 60), [2, 4, 8]);
        assert!(!landing.may_pay(now + Duration::from_secs(7 * 60)));
        std::fs::write(&brief.session.file, whole).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_damaged_record_in_the_middle_is_left_out_and_logged_and_a_damaged_last_one_is_asked_about() {
        let (root, brief) = chat("damaged");
        let damage = |brief: &Brief| {
            let mut file = std::fs::OpenOptions::new().append(true).open(&brief.session.file).unwrap();
            writeln!(file, "{{\"type\":\"user\",\"message\":").unwrap();
        };
        let at = stamp(&brief.session.file).unwrap().1;
        damage(&brief);
        let (end, paid) = attempt(&brief, unpaid);
        assert!(!paid && end.unwrap_err().ask);
        answer(&brief, "The work went on.");
        let found = Found::default();
        let end = make(&brief, None, |_| Ok("## Goal\n\n> Ship it.".into()), &found, &|| false);
        assert!(matches!(&end, Ok(End::Ready(done)) if done.text.contains("The work went on.")), "{end:?}");
        assert_eq!(*found.damaged.lock().unwrap(), [at]);

        // Said in the start log, once.
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let log = roots.config_file().with_file_name("handover-starts.log");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Real(roots), None, Default::default());
        let new = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
        let tab = st.tabs.open(new, crate::term::Term::empty((8, 4)));
        let session = brief.session.id.as_str();
        st.tabs.get_mut(tab).unwrap().auto.landing.of(session);
        for _ in 0..2 {
            assert!(st.landing_ended(tab, session, &found, Ok(End::Moved(None))).is_none());
        }
        let text = std::fs::read_to_string(log).unwrap();
        let line = format!("damaged records left out session={session} count=1 first={at}");
        assert_eq!(text.matches(&line).count(), 1, "{text}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review F4: the note of a conversation that is gone goes with the summary that is.
    #[test]
    fn a_note_from_before_a_compaction_or_of_undone_work_is_not_used_and_a_later_one_is() {
        let (root, mut brief) = chat("stale-note");
        brief.finished = ready(attempt(&brief, |_| Ok("## Goal\n\n> Old.".into())).0).finished;
        add(&brief, json!({"type":"system","subtype":"compact_boundary"}));
        answer(&brief, "The new work.");
        let found = Found::default();
        let done = ready(make(&brief, None, |_| Ok("## Goal\n\n> New.".into()), &found, &|| false));
        assert!(found.note_gone.load(Ordering::Relaxed) && !done.text.contains(NOTE) && done.text.contains("New."));
        assert_eq!(done.finished.unwrap().note, None);
        brief.note_at = Some(stamp(&brief.session.file).unwrap().1);
        answer(&brief, NOTE);
        assert!(ready(attempt(&brief, |_| Ok("x".into())).0).text.contains(rollover::NOTE_HEADING));
        // Undone, with no summary at all.
        let (other, mut brief) = chat("undone-note");
        let at = stamp(&brief.session.file).unwrap().1;
        let turn = |uuid: &str, parent: Option<&str>, text: &str| {
            add(
                &brief,
                json!({"type":"user","uuid":uuid,"parentUuid":parent,"message":{"role":"user","content":text}}),
            );
        };
        turn("a", None, "Begin.");
        let undone = stamp(&brief.session.file).unwrap().1;
        turn("b", Some("a"), "Delete it.");
        turn("c", Some("a"), "Keep it.");
        brief.note_at = Some(undone);
        assert!(!ready(attempt(&brief, |_| Ok("x".into())).0).text.contains(NOTE));
        brief.note_at = Some(at);
        assert!(!ready(attempt(&brief, |_| Ok("x".into())).0).text.contains(rollover::NOTE_HEADING));
        brief.note_at = Some(stamp(&brief.session.file).unwrap().1);
        answer(&brief, NOTE);
        assert!(ready(attempt(&brief, |_| Ok("x".into())).0).text.contains(rollover::NOTE_HEADING));
        for root in [root, other] {
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn later_instructions_while_the_writer_runs_override_a_ready_note() {
        let (root, brief) = chat("changed-instructions");
        let done = ready(
            attempt(&brief, |_| {
                add(&brief, json!({"type":"user","message":{"role":"user","content":"Do not merge."}}));
                Ok("## Goal\n\n> Work.".into())
            })
            .0,
        );
        assert!(
            done.text.contains("Do not merge.")
                && !done.text.contains(NOTE)
                && !done.text.contains(rollover::NOTE_HEADING)
                && !done.text.contains(rollover::CLOSING)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_partial_final_line_cannot_be_retried_forever_as_movement() {
        let (root, brief) = chat("truncated");
        let mut file = std::fs::OpenOptions::new().append(true).open(&brief.session.file).unwrap();
        file.write_all(b"{\"type\":\"user\"").unwrap();
        drop(file);
        assert!(attempt(&brief, unpaid).0.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Reviews F5 and F7.
    #[test]
    fn a_kept_summary_is_looked_for_again_after_an_error_and_its_note_is_old_once_the_user_wrote() {
        let (root, brief) = chat("recall");
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        make(&brief, Some(&roots), |_| Ok("## Goal\n\n> Ship it.".into()), &Found::default(), &|| false).unwrap();
        // The new instructions lie further back than the watcher's look at the file's end reads.
        add(&brief, json!({"type":"user","message":{"role":"user","content":"Do the other thing."}}));
        let output = "x".repeat(TAIL + 1);
        add(
            &brief,
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":output}]}}),
        );
        answer(&brief, "Doing it.");
        let id = &brief.session.id;
        let mut auto = TabAuto::default();
        assert!(auto.recall_finished(id, kept(&roots, &brief.session, &|| false), true));
        assert!(auto.note.is_none() && auto.keeps_summary(id), "the summary, without its old note");
        // Not there for a moment: an error, not a summary that does not fit.
        let away = root.join("away.jsonl");
        std::fs::rename(&brief.session.file, &away).unwrap();
        let mut auto = TabAuto::default();
        assert!(!auto.recall_finished(id, kept(&roots, &brief.session, &|| false), true), "nothing is started yet");
        assert!(auto.may_recall(id));
        std::fs::rename(&away, &brief.session.file).unwrap();
        assert!(auto.recall_finished(id, kept(&roots, &brief.session, &|| false), true) && auto.keeps_summary(id));
        // But not for ever.
        let gone = || Err(std::io::Error::other("locked"));
        let mut auto = TabAuto::default();
        assert_eq!([(); 3].map(|()| auto.recall_finished(id, gone(), true)), [false, false, true]);
        assert!(!auto.may_recall(id));
        let _ = std::fs::remove_dir_all(root);
    }
}
