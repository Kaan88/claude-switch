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
/// How long "busy" holds while the terminal draws nothing, and any answer after it drew something.
/// Any other answer holds until then: what is waited for cannot end unseen.
const SILENT: Duration = Duration::from_secs(15);
const DREW: Duration = Duration::from_secs(4);
/// The most one call may take.
const LIMIT: Duration = Duration::from_secs(10);

/// `Chat::last_output`: the title and the rows under the input box, which change by themselves, do
/// not count.
type Drawn = Option<Instant>;

#[derive(Default)]
pub(super) struct CliState {
    /// The question on its way: when it was asked, and when the terminal had last drawn something.
    asked: Option<(Instant, Drawn)>,
    job: Option<Job<Option<Status>>>,
    /// The last answer (`None`: there was none to have), with its question.
    answer: Option<(Option<Status>, Instant, Drawn)>,
}

impl CliState {
    /// Notes a question when none is on its way and the last answer is too old. True when the
    /// caller is to [`start`](Self::start) it.
    pub(super) fn ask(&mut self, drawn: Drawn, now: Instant) -> bool {
        if self.asked.is_some() || self.known(drawn, now).is_some() {
            return false;
        }
        self.asked = Some((now, drawn));
        true
    }

    /// The question is noted and its call not started yet.
    pub(super) fn unasked(&self) -> bool {
        self.asked.is_some() && self.job.is_none()
    }

    pub(super) fn start(&mut self, account: Account, session: String, wake: impl Fn() + Send + Sync + 'static) {
        let job = Job::start(wake, move |_, _| {
            let path = crate::run::native_program_worker(Path::new("claude")).ok()?;
            let cli = crate::cc_update::own::headless(&path).ok()?;
            let list = claude_switch_core::mcp_edit::run_program(cli.program(), &agents_list::call(&account), LIMIT);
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
        if let Some((at, drawn)) = self.asked.take() {
            self.answer = Some((status, at, drawn));
        }
    }

    /// The tab follows another session: nothing asked or answered is about it.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }

    /// When the last answer is too old; `None` while it holds for as long as nothing is drawn.
    fn until(&self, drawn: Drawn) -> Option<Instant> {
        let (status, at, asked) = self.answer.as_ref()?;
        if *asked != drawn {
            return Some(*at + DREW);
        }
        (*status == Some(Status::Busy)).then(|| *at + SILENT)
    }

    fn known(&self, drawn: Drawn, now: Instant) -> Option<&Option<Status>> {
        let (status, ..) = self.answer.as_ref()?;
        self.until(drawn).is_none_or(|until| now < until).then_some(status)
    }

    /// Chat's guess is not said: Claude Code is busy, or has just been asked and nothing is
    /// `said` yet.
    pub(super) fn overrules(&self, drawn: Drawn, said: bool, now: Instant) -> bool {
        match self.known(drawn, now) {
            Some(status) => *status == Some(Status::Busy),
            None => !said && self.asked.is_some_and(|(at, _)| now < at + HOLD),
        }
    }

    /// When [`overrules`](Self::overrules) can next change by itself.
    pub(super) fn deadline(&self, drawn: Drawn) -> [Option<Instant>; 2] {
        [self.asked.map(|(at, _)| at + HOLD), self.until(drawn)]
    }

    /// What Claude Code says it waits for on the screen as it is, in the terminal card's words.
    pub(super) fn waits_for(&self, drawn: Drawn) -> Option<&'static str> {
        let (Some(Status::Waiting(what)), _, asked) = self.answer.as_ref()? else { return None };
        if *asked != drawn {
            return None;
        }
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
        let (now, drawn) = (f.now, f.chat().last_output);
        assert!(f.chat().cli_state.ask(drawn, now));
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
            let (now, drawn) = (f.now, f.chat().last_output);
            assert_eq!(f.chat().cli_state.waits_for(drawn), words);
            assert!(!f.chat().cli_state.ask(drawn, now + SECOND * 600), "nothing was drawn: not asked again");
            // Another screen: the old answer names nothing on it.
            assert_eq!(f.chat().cli_state.waits_for(Some(now)), None);
        }
    }

    #[test]
    fn the_guess_waits_shortly_for_the_answer_and_a_shown_card_stays_meanwhile() {
        let mut f = silent();
        f.now += SECOND * 5;
        let (now, drawn) = (f.now, f.chat().last_output);
        assert!(f.chat().cli_state.ask(drawn, now) && !f.chat().cli_state.ask(drawn, now), "asked once");
        assert!(!f.chat().cli_state.overrules(drawn, true, now), "a card that shows already does not blink");
        assert_eq!(f.pass(SECOND), (Gate::Running, None));
        assert_eq!(f.pass(SECOND), (Gate::Check, Some(Reason::Tool)), "no answer in time");
    }

    #[test]
    fn an_old_busy_does_not_hold_back_a_question_a_card_answers() {
        let mut f = silent();
        let at = 500;
        f.tab().pane.as_mut().unwrap().model.chat.pending = Some(at);
        answer(&mut f, Some(Status::Busy));
        f.chat().question.answerable = Some(at);
        let (now, tab) = (f.now + SECOND * 5, f.tab());
        let pane = tab.pane.as_mut().unwrap();
        pane.chat.pending = Some((at, now - SECOND * 5));
        let decision = pane.chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
        assert_eq!(decision, (Gate::Check, Some(Reason::Question)));
    }

    #[test]
    fn an_answer_holds_shorter_once_the_terminal_drew_something() {
        let now = Instant::now();
        let mut state = CliState::default();
        let (before, after) = (Some(now), Some(now + SECOND));
        assert!(state.ask(before, now));
        state.answered(Some(Status::Busy));
        assert!(state.overrules(before, false, now + SECOND * 14));
        assert!(!state.overrules(before, false, now + SECOND * 15));
        assert!(state.overrules(after, false, now + SECOND * 3) && !state.overrules(after, false, now + SECOND * 4));
        assert!(!state.ask(before, now + SECOND * 14) && state.ask(before, now + SECOND * 15));
    }
}
