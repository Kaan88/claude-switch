//! A second opinion before Chat says that Claude Code may be waiting (`Reason::Tool`). That is a
//! guess from a silent terminal, so Claude Code itself is asked (`agents_list`): while it says it is
//! busy Chat says nothing, and when it says what it waits for the terminal card names that. Without
//! an answer (an older Claude Code, a failed call) everything is as it was, at most [`HOLD`] later.
use std::path::Path;
use std::time::{Duration, Instant};

use claude_switch_core::Account;
use claude_switch_core::agents_list::{self, Status};
use mdshared_app::job::Job;

/// How long Chat waits with its guess for the answer.
const HOLD: Duration = Duration::from_secs(2);
/// How long an answer holds while the terminal stays silent, and after it drew something.
const SILENT: Duration = Duration::from_secs(15);
const DREW: Duration = Duration::from_secs(4);
/// The most one call may take.
const LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct CliState {
    /// The question on its way: when it was asked, and the output it was asked after.
    asked: Option<(Instant, u64)>,
    job: Option<Job<Option<Status>>>,
    /// The last answer (`None`: there was none to have), with its question.
    answer: Option<(Option<Status>, Instant, u64)>,
}

impl CliState {
    /// Notes a question when none is on its way and the last answer is too old. True when the
    /// caller is to [`start`](Self::start) it.
    pub(super) fn ask(&mut self, epoch: u64, now: Instant) -> bool {
        if self.asked.is_some() || self.known(epoch, now).is_some() {
            return false;
        }
        self.asked = Some((now, epoch));
        true
    }

    /// The question is noted and its call not started yet.
    pub(super) fn unasked(&self) -> bool {
        self.asked.is_some() && self.job.is_none()
    }

    pub(super) fn start(&mut self, account: Account, session: String, wake: impl Fn() + Send + Sync + 'static) {
        let job = Job::start(wake, move |_, _| {
            let list = claude_switch_core::mcp_edit::run(Path::new("claude"), &agents_list::call(&account), LIMIT);
            agents_list::status(&list.ok()?, &session)
        });
        match job {
            Ok(job) => self.job = Some(job),
            Err(_) => self.answered(None),
        }
    }

    /// Takes the answer once it is there.
    pub(super) fn collect(&mut self) -> bool {
        let Some(answer) = self.job.as_ref().and_then(Job::finished) else { return false };
        self.answered(answer.flatten());
        true
    }

    pub(super) fn answered(&mut self, status: Option<Status>) {
        self.job = None;
        if let Some((at, epoch)) = self.asked.take() {
            self.answer = Some((status, at, epoch));
        }
    }

    /// The tab follows another session: nothing asked or answered is about it.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }

    fn until(&self, epoch: u64) -> Option<Instant> {
        self.answer.as_ref().map(|(_, at, asked)| *at + if *asked == epoch { SILENT } else { DREW })
    }

    fn known(&self, epoch: u64, now: Instant) -> Option<&Option<Status>> {
        self.until(epoch).filter(|until| now < *until)?;
        self.answer.as_ref().map(|(status, ..)| status)
    }

    /// Chat's guess is not said: Claude Code is busy, or has just been asked and nothing is
    /// `said` yet.
    pub(super) fn overrules(&self, epoch: u64, said: bool, now: Instant) -> bool {
        match self.known(epoch, now) {
            Some(status) => *status == Some(Status::Busy),
            None => !said && self.asked.is_some_and(|(at, _)| now < at + HOLD),
        }
    }

    /// When [`overrules`](Self::overrules) can next change by itself.
    pub(super) fn deadline(&self, epoch: u64) -> [Option<Instant>; 2] {
        [self.asked.map(|(at, _)| at + HOLD), self.until(epoch)]
    }

    /// What the last answer says Claude Code waits for, in the terminal card's words.
    pub(super) fn waits_for(&self) -> Option<&'static str> {
        let Some((Some(Status::Waiting(what)), ..)) = &self.answer else { return None };
        Some(match what.as_str() {
            "permission prompt" => "Claude Code waits for your permission in the terminal.",
            "input needed" => "Claude Code has a question for you in the terminal.",
            "sandbox request" => "Claude Code asks to go past its sandbox in the terminal.",
            _ => "Claude Code waits for your answer in the terminal.",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::submission::ready_tests::Live;
    use super::super::{Gate, Reason, terminal_card};
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A silent turn with a screen Chat cannot read.
    fn silent() -> Live {
        let mut f = Live::new();
        f.turn();
        let now = f.now;
        f.tab().term.screen = mdshared_term::Screen::new(100, 40, 0);
        f.tab().term.screen.feed(b"\x1b[?2004hOverwrite the file? [y/N] ");
        f.chat().output(now, true, false);
        f
    }

    fn answer(f: &mut Live, status: Option<Status>) {
        let (now, epoch) = (f.now, f.chat().output_epoch);
        assert!(f.chat().cli_state.ask(epoch, now));
        f.chat().cli_state.answered(status);
    }

    #[test]
    fn a_busy_claude_code_is_not_said_to_wait() {
        let mut f = silent();
        answer(&mut f, Some(Status::Busy));
        assert_eq!(f.pass(SECOND * 5), (Gate::Running, None));
        assert!(!terminal_card::waiting(f.chat()));
        // The answer is too old by then: Chat guesses again (and asks again).
        assert_eq!(f.pass(SECOND * 11), (Gate::Check, Some(Reason::Tool)));
        // The next answer puts the card away again.
        answer(&mut f, Some(Status::Busy));
        assert_eq!(f.pass(SECOND), (Gate::Running, None));
        assert!(!terminal_card::waiting(f.chat()));
    }

    #[test]
    fn any_other_answer_or_none_leaves_the_card_and_a_wait_is_named() {
        for (status, words) in [
            (None, None),
            (Some(Status::Idle), None),
            (Some(Status::Waiting("dialog open".into())), Some("Claude Code waits for your answer in the terminal.")),
            (
                Some(Status::Waiting("permission prompt".into())),
                Some("Claude Code waits for your permission in the terminal."),
            ),
        ] {
            let mut f = silent();
            answer(&mut f, status);
            assert_eq!(f.pass(SECOND * 5), (Gate::Check, Some(Reason::Tool)));
            assert!(terminal_card::waiting(f.chat()));
            assert_eq!(f.chat().cli_state.waits_for(), words);
        }
    }

    #[test]
    fn the_guess_waits_shortly_for_the_answer_and_a_shown_card_stays_meanwhile() {
        let mut f = silent();
        f.now += SECOND * 5;
        let (now, epoch) = (f.now, f.chat().output_epoch);
        assert!(f.chat().cli_state.ask(epoch, now) && !f.chat().cli_state.ask(epoch, now), "asked once");
        assert_eq!(f.pass(SECOND), (Gate::Running, None));
        assert_eq!(f.pass(SECOND), (Gate::Check, Some(Reason::Tool)), "no answer in time");
        // Asked again while the card shows: it does not blink.
        f.chat().cli_state.answered(None);
        f.now += SECOND * 20;
        let now = f.now;
        assert!(f.chat().cli_state.ask(epoch, now));
        assert_eq!(f.pass(SECOND / 2), (Gate::Check, Some(Reason::Tool)));
    }

    #[test]
    fn an_answer_holds_shorter_once_the_terminal_drew_something() {
        let now = Instant::now();
        let mut state = CliState::default();
        assert!(state.ask(1, now));
        state.answered(Some(Status::Busy));
        assert!(state.overrules(1, false, now + SECOND * 14) && !state.overrules(1, false, now + SECOND * 15));
        assert!(state.overrules(2, false, now + SECOND * 3) && !state.overrules(2, false, now + SECOND * 4));
        assert!(!state.ask(1, now + SECOND * 14) && state.ask(1, now + SECOND * 15));
    }
}
