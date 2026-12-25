//! Carrying on after Claude Code's usage limit: reading the reset time from the limit's notice
//! and deciding when Switch may send its continue. See DESIGN.md, "Continue after a usage limit".
//!
//! No recorded limit notice exists in the repository. The formats below were checked against
//! the strings of the 2.1.335 binary (2026-12-04): `You've hit your <limit> · resets <time>
//! (<zone>)`, the older forms kept. There, Claude Code's own continue (`autoContinueAtUsageLimit`,
//! on unless set off) is started only by the interactive screen, so a `-p` run never continues
//! by itself.

use serde_json::{Value, json};

/// The continue goes this long after the reset (and after the computer woke from sleep).
pub const GRACE: i64 = 120;
/// A continue that started no turn in this time may go once more.
pub const RETRY: i64 = 180;
/// How many continues one limit notice gets.
pub const TRIES: u8 = 3;
/// A notice that names a clock time at most this long before its own timestamp means today (it
/// was written just after the reset), not tomorrow.
pub const LATE_NOTICE: i64 = 15 * 60;
/// The wall clock moved this much further than the awake clock between two looks: the computer
/// slept.
pub const WAKE_GAP: i64 = 30;
/// With Claude Code's own continue on, Switch only shows the stop; if no turn has started this
/// long after the reset, Claude Code did not continue and the row offers Continue.
pub const CLAUDE_CODE_FALLBACK: i64 = 600;

/// What Switch sends. As Claude Code's own continuation reads (2.1.335).
pub const TEXT: &str = "Your claude.ai usage limit has reset. Continue the task you were working on when the limit \
                        was reached; do not repeat work that is already complete.";

/// Whether an API error notice is the usage limit (not an overloaded server or a bad request).
pub fn is_limit_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    if !t.contains("limit") {
        return false;
    }
    // "You've used 90% of your 5-hour limit", "Approaching usage limit": warnings, not a stop.
    if t.contains("you've used") || t.contains("you have used") || t.contains("approaching") {
        return false;
    }
    t.contains("limit reached") || t.contains("hit your") || t.contains("usage limit") || t.contains("resets")
}

/// Whether a limit notice stops the whole account (its session, week or spending), not one model
/// only ("You've hit your Opus limit").
pub fn is_account_limit_text(text: &str) -> bool {
    if !is_limit_text(text) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    let Some((_, said)) = lower.split_once("hit your ") else { return true };
    let Some((name, _)) = said.split_once("limit") else { return true };
    const WHOLE: [&str; 11] = [
        "5-hour",
        "session",
        "daily",
        "weekly",
        "monthly",
        "usage",
        "spend",
        "spending",
        "plan",
        "org's",
        "organization's",
    ];
    name.split_whitespace().all(|word| WHOLE.contains(&word))
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// Unix seconds of a civil date and time read as UTC (for a local clock's offset).
pub fn civil_seconds(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn year_of(days: i64) -> i64 {
    civil_from_days(days).0
}

/// The inverse of [`days_from_civil`]: year, month, day.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

/// "3pm", "3:30pm", "3 pm", "15:00": hour and minute.
fn clock(words: &[&str]) -> Option<(i64, i64)> {
    let first = *words.first()?;
    let (digits, mut rest) =
        first.split_at(first.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(first.len()));
    if rest.is_empty()
        && let Some(next) = words.get(1)
        && (next.starts_with("am") || next.starts_with("pm"))
    {
        rest = next;
    }
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
        None => (digits.parse::<i64>().ok()?, 0),
    };
    let h = match (rest.starts_with("am"), rest.starts_with("pm")) {
        (true, _) if (1..=12).contains(&h) => h % 12,
        (_, true) if (1..=12).contains(&h) => h % 12 + 12,
        (false, false) if digits.contains(':') && h < 24 => h,
        _ => return None,
    };
    (m < 60).then_some((h, m))
}

/// The reset time (Unix seconds) a limit notice names. `at` is when the notice was written (with
/// none, only the Unix-seconds form is read; the
/// clock time it names is the next one after it, or one just before it); `offset_at(t)` is the
/// local zone's offset in seconds at instant `t`, so a reset across a daylight-saving change is
/// read with that date's rules. The time is read as local time, as Claude Code shows it ("(local
/// time)" or the machine's own zone name); a zone other than the machine's is not converted
/// (DESIGN.md says why); "UTC" is.
pub fn reset_from_text(text: &str, at: Option<i64>, offset_at: &dyn Fn(i64) -> i64) -> Option<i64> {
    // The older form: "Claude AI usage limit reached|1735000000" (seconds, or milliseconds).
    if let Some((_, tail)) = text.rsplit_once('|')
        && let Ok(epoch) = tail.trim().parse::<i64>()
        && epoch > 1_000_000_000
    {
        return Some(if epoch > 1_000_000_000_000 { epoch / 1000 } else { epoch });
    }
    // A clock time needs the notice's own time: without it the day is unknown.
    let at = at?;
    let lower = text.to_ascii_lowercase();
    let start = lower.find("reset")?;
    let tail = &lower[start..];
    let cleaned: String =
        tail.chars().map(|c| if c.is_ascii_alphanumeric() || c == ':' || c == '/' { c } else { ' ' }).collect();
    let words: Vec<&str> = cleaned.split_whitespace().skip(1).filter(|w| !matches!(*w, "at" | "on" | "will")).collect();
    let utc = words.contains(&"utc");
    let offset = |t: i64| if utc { 0 } else { offset_at(t) };
    let today = (at + offset(at)).div_euclid(86_400);
    let (day, words) = match words.first().and_then(|w| MONTHS.iter().position(|m| w.starts_with(m))) {
        Some(month) => {
            let d: i64 = words.get(1)?.parse().ok()?;
            if !(1..=31).contains(&d) {
                return None;
            }
            let year = year_of(today);
            let mut day = days_from_civil(year, month as i64 + 1, d);
            if day < today - 1 {
                day = days_from_civil(year + 1, month as i64 + 1, d);
            }
            (Some(day), &words[2..])
        }
        None => (None, &words[..]),
    };
    let (h, m) = clock(words)?;
    // Local wall seconds to an instant, with the offset in force at that instant.
    let instant = |local: i64| {
        let guess = local - offset(local - offset(at));
        local - offset(guess)
    };
    let local = day.unwrap_or(today) * 86_400 + h * 3600 + m * 60;
    let mut when = instant(local);
    if day.is_none() && when <= at - LATE_NOTICE {
        when = instant(local + 86_400);
    }
    Some(when)
}

/// The session stopped on the limit: its notice's position (the key), when it was written, and
/// the reset, if known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub key: u64,
    pub resets: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Switch continues at this time (the reset plus [`GRACE`], or a wake plus it).
    Waiting { at: i64 },
    /// Time to send.
    Due,
    /// First read already past its reset (a restart, an old session): nothing goes by itself; the
    /// row offers Continue.
    Late,
    /// Claude Code continues by itself (`autoContinueAtUsageLimit` on): Switch only shows it.
    ClaudeCode { resets: i64 },
    /// A continue went for this stop; waiting for its turn.
    Sent,
    /// The notice names no time Switch can read: nothing is sent.
    Unknown,
    /// The user cancelled the continue for this stop.
    Cancelled,
    /// The limit hit again right after Switch's continue, with nothing done in between.
    Again,
    /// [`TRIES`] continues started no turn.
    GaveUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sent {
    key: u64,
    at: i64,
    tries: u8,
}

/// Per tab: what Switch did about the limit. Everything else is read afresh from the transcript.
/// The cancel and the continues are kept per session (`saved`, `restore`; marks.json).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tracker {
    /// The session the kept part belongs to.
    pub session: Option<String>,
    cancelled: Option<u64>,
    sent: Option<Sent>,
    /// The stop this run first read, and when: only one read before its reset continues by itself.
    seen: Option<(u64, i64)>,
    /// The user pressed Continue on a late stop.
    released: Option<u64>,
    /// The wall and the awake clock at the last look, and the last wake from sleep.
    last: Option<(i64, i64)>,
    woke: Option<i64>,
    /// The state last shown, so a change can be redrawn.
    pub shown: Option<State>,
    /// The tab is looked at while hidden: a continue is pending.
    pub watch: bool,
    /// Claude Code's own `autoContinueAtUsageLimit` for the tab, and when it was read.
    pub claude_code: Option<(i64, bool)>,
    /// The stop that was last due: a goal's reminder that goes in counts for it even when its
    /// prompt record was read before the count (`reminded`).
    pub due: Option<u64>,
}

impl Tracker {
    /// The stop Switch last continued from: what came after it decides whether a new stop is the
    /// same limit hitting again.
    pub fn sent_key(&self) -> Option<u64> {
        self.sent.map(|s| s.key)
    }

    /// One look at `stop` (or none) at `wall`, with `awake` a clock that does not run while the
    /// computer sleeps: notes the first read of a stop and a wake (the wall clock ran ahead of the
    /// awake clock). However far apart the looks are, an awake computer is no wake.
    pub fn observe(&mut self, stop: Option<Stop>, wall: i64, awake: i64) {
        if self.last.is_some_and(|(lw, la)| (wall - lw) - (awake - la) > WAKE_GAP) {
            self.woke = Some(wall);
        }
        self.last = Some((wall, awake));
        if let Some(stop) = stop
            && self.seen.is_none_or(|(key, _)| key != stop.key)
        {
            self.seen = Some((stop.key, wall));
        }
    }

    /// `progressed`: Claude did something (an answer, a tool call) between the stop Switch last
    /// continued from and `stop`. `claude_code`: Claude Code's own continue is on.
    pub fn state(&self, stop: Stop, progressed: bool, wall: i64, claude_code: bool) -> State {
        if self.cancelled == Some(stop.key) {
            return State::Cancelled;
        }
        let released = self.released == Some(stop.key);
        // This run read the stop before `at`.
        let seen_before = |at: i64| self.seen.is_some_and(|(key, seen)| key == stop.key && seen < at);
        if let Some(sent) = self.sent {
            if sent.key == stop.key {
                if wall < sent.at + RETRY {
                    return State::Sent;
                }
                if sent.tries >= TRIES {
                    return State::GaveUp;
                }
                // Another try only by a click, or for a continue this run saw go unanswered.
                return if released || !claude_code && seen_before(sent.at + RETRY) { State::Due } else { State::Late };
            }
            if sent.key < stop.key && !progressed {
                return State::Again;
            }
        }
        let Some(resets) = stop.resets else { return State::Unknown };
        if released {
            return State::Due;
        }
        if claude_code {
            return if wall < resets + CLAUDE_CODE_FALLBACK { State::ClaudeCode { resets } } else { State::Late };
        }
        let due = resets + GRACE;
        if wall < due {
            return State::Waiting { at: due };
        }
        // Only a stop this run read before it was due goes by itself.
        if !seen_before(due) {
            return State::Late;
        }
        match self.woke.map(|w| w + GRACE) {
            Some(at) if wall < at => State::Waiting { at },
            _ => State::Due,
        }
    }

    pub fn cancel(&mut self, key: u64) {
        self.cancelled = Some(key);
    }

    /// Continue pressed on a late stop.
    pub fn release(&mut self, key: u64) {
        self.released = Some(key);
    }

    pub fn sent(&mut self, key: u64, wall: i64) {
        // A click lets one continue go; another try needs another click or this run's own wait.
        if self.released == Some(key) {
            self.released = None;
            self.seen = Some((key, wall));
        }
        let tries = self.sent.filter(|s| s.key == key).map_or(0, |s| s.tries) + 1;
        self.sent = Some(Sent { key, at: wall, tries });
    }

    /// Whether the cancel may still be pressed: before the continue went, or after it while it
    /// may go again.
    pub fn may_cancel(state: State, tries_left: bool) -> bool {
        matches!(state, State::Waiting { .. } | State::Due | State::Late) || state == State::Sent && tries_left
    }

    pub fn tries_left(&self) -> bool {
        self.sent.is_none_or(|s| s.tries < TRIES)
    }

    /// What is kept for the session: the cancel and the continues.
    pub fn saved(&self) -> Option<Value> {
        let mut v = json!({});
        if let Some(key) = self.cancelled {
            v["cancelled"] = json!(key);
        }
        if let Some(sent) = self.sent {
            v["sent"] = json!(sent.key);
            v["sentAt"] = json!(sent.at);
            v["tries"] = json!(sent.tries);
        }
        (v.as_object().is_some_and(|o| !o.is_empty())).then_some(v)
    }

    /// A session in the tab: what was kept for it, nothing of a session before. What was done
    /// before any session was known (a cancel, a continue) is the session's and is kept.
    pub fn restore(&mut self, session: &str, saved: Option<&Value>) {
        let first = self.session.is_none();
        let old = std::mem::take(self);
        *self = Tracker {
            session: Some(session.to_owned()),
            last: old.last,
            claude_code: old.claude_code,
            ..Tracker::default()
        };
        if first {
            self.cancelled = old.cancelled;
            self.sent = old.sent;
            self.seen = old.seen;
            self.released = old.released;
            self.woke = old.woke;
        }
        let Some(v) = saved else { return };
        if let Some(key) = v["cancelled"].as_u64() {
            self.cancelled = Some(key);
        }
        if let (Some(key), Some(at)) = (v["sent"].as_u64(), v["sentAt"].as_i64())
            && self.sent.is_none_or(|s| s.at < at)
        {
            let tries = v["tries"].as_u64().unwrap_or(1).min(u64::from(TRIES)) as u8;
            self.sent = Some(Sent { key, at, tries });
        }
    }

    /// Whether `files` (Claude Code's settings in its order of precedence, highest first: managed,
    /// project local, project, user) turn its own continue on: the first that sets
    /// `autoContinueAtUsageLimit` decides; none, it is on (Claude Code's default).
    pub fn claude_code_continues(files: &[Option<Value>]) -> bool {
        files.iter().flatten().find_map(|v| v.get("autoContinueAtUsageLimit").and_then(Value::as_bool)).unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 2026-12-04 10:00:00 UTC.
    const AT: i64 = 1_796_378_400;

    fn zone(offset: i64) -> impl Fn(i64) -> i64 {
        move |_| offset
    }

    #[test]
    fn the_limit_is_told_from_other_api_errors_and_warnings() {
        for text in [
            "Claude usage limit reached",
            "Claude AI usage limit reached|1796392800",
            "5-hour limit reached ∙ resets 3pm",
            "You've hit your limit · resets 3pm (Europe/Istanbul)",
            "You've hit your weekly limit · resets Dec 8, 9am (local time)",
        ] {
            assert!(is_limit_text(text), "{text}");
        }
        for text in [
            "API Error: 529 Overloaded",
            "unavailable",
            "You've used 90% of your 5-hour limit · resets 11pm (local time) · /usage-credits to keep u…",
            "Approaching usage limit · resets 3pm",
            "Prompt is too long",
        ] {
            assert!(!is_limit_text(text), "{text}");
        }
    }

    #[test]
    fn a_limit_of_one_model_does_not_stop_the_account() {
        for (text, whole) in [
            ("Claude AI usage limit reached|1796392800", true),
            ("You've hit your limit · resets 3pm", true),
            ("You've hit your weekly limit · resets Dec 8, 9am (local time)", true),
            ("You've hit your org's monthly usage limit", true),
            ("You've hit your Opus limit · resets 3pm", false),
            ("You've hit your weekly Fable limit · resets 3pm", false),
            ("API Error: 529 Overloaded", false),
        ] {
            assert_eq!(is_account_limit_text(text), whole, "{text}");
        }
    }

    #[test]
    fn the_reset_is_read_from_each_form() {
        let utc = |text: &str| reset_from_text(text, Some(AT), &zone(0));
        assert_eq!(utc("Claude AI usage limit reached|1796392800"), Some(1_796_392_800));
        assert_eq!(utc("Claude AI usage limit reached|1796392800000"), Some(1_796_392_800), "milliseconds");
        assert_eq!(utc("5-hour limit reached ∙ resets 3pm"), Some(AT + 5 * 3600));
        assert_eq!(utc("You've hit your limit · resets 3:30pm (local time)"), Some(AT + 5 * 3600 + 1800));
        assert_eq!(utc("Your limit will reset at 3 pm (Europe/Berlin)."), Some(AT + 5 * 3600));
        assert_eq!(utc("limit reached · resets 15:00"), Some(AT + 5 * 3600));
        // A time well past today is tomorrow's.
        assert_eq!(utc("limit reached · resets 9am"), Some(AT + 23 * 3600));
        assert_eq!(utc("limit reached · resets 12am"), Some(AT + 14 * 3600));
        assert_eq!(utc("weekly limit reached · resets Dec 8, 9am"), Some(AT + 4 * 86_400 - 3600));
        // In a zone three hours ahead, 3pm local is noon UTC.
        assert_eq!(reset_from_text("resets 3pm", Some(AT), &zone(3 * 3600)), Some(AT + 2 * 3600));
        // "UTC" named: the machine's offset does not apply.
        assert_eq!(reset_from_text("resets 3pm (UTC)", Some(AT), &zone(3 * 3600)), Some(AT + 5 * 3600));
        // A date early in the next year.
        assert_eq!(utc("resets Jan 2, 1am"), Some(1_798_851_600));
        // No time of its own: only the Unix-seconds form.
        assert_eq!(reset_from_text("resets 3pm", None, &zone(0)), None);
        assert_eq!(reset_from_text("limit reached|1796392800", None, &zone(0)), Some(1_796_392_800));
        for text in ["Claude usage limit reached", "resets soon", "resets 13pm", "resets 25:00", "resets Dec 40, 1am"] {
            assert_eq!(utc(text), None, "{text}");
        }
    }

    #[test]
    fn the_forms_in_claude_code_2_1_335_are_read() {
        // From the 2.1.335 binary (2026-12-04): `You've hit your <limit> · resets <time> (<zone>)`,
        // the limit named "5-hour limit", "weekly limit", "Opus limit", "Sonnet limit" or "Fable
        // limit", the time "3pm", "3:30pm" or, more than a day ahead, "Dec 8, 9am", and the zone
        // the machine's own IANA name; " · progress saved" may follow.
        let utc = |text: &str| reset_from_text(text, Some(AT), &zone(0));
        for (text, reset) in [
            ("You've hit your 5-hour limit · resets 3pm (Etc/UTC)", AT + 5 * 3600),
            ("You've hit your 5-hour limit · resets 3:30pm (Europe/Istanbul) · progress saved", AT + 5 * 3600 + 1800),
            ("You've hit your weekly limit · resets Dec 8, 9am (Europe/Istanbul)", AT + 4 * 86_400 - 3600),
            ("You've hit your Fable limit · resets 3pm (America/New_York)", AT + 5 * 3600),
        ] {
            assert!(is_limit_text(text), "{text}");
            assert_eq!(utc(text), Some(reset), "{text}");
        }
        // Its own continuation, sent as the user's prompt.
        assert!(TEXT.starts_with("Your claude.ai usage limit has reset. Continue the task"));
    }

    #[test]
    fn a_notice_written_just_after_the_time_it_names_means_today() {
        // Written at 10:05 naming 10am: the reset just passed, not tomorrow's.
        let at = AT + 300;
        assert_eq!(reset_from_text("limit reached · resets 10am", Some(at), &zone(0)), Some(AT));
        // Written at 10:20 naming 10am: tomorrow's.
        let at = AT + 20 * 60;
        assert_eq!(reset_from_text("limit reached · resets 10am", Some(at), &zone(0)), Some(AT + 86_400));
    }

    #[test]
    fn a_reset_across_a_daylight_saving_change_uses_that_dates_offset() {
        // A zone at +1 h until 12:00 UTC today, +2 h after. 3pm local after the change is 13:00 UTC.
        let change = AT + 2 * 3600;
        let offset = move |t: i64| if t < change { 3600 } else { 7200 };
        assert_eq!(reset_from_text("resets 3pm", Some(AT), &offset), Some(AT + 3 * 3600));
        // With the offset of the notice's time (+1 h) it would have read 14:00 UTC.
        assert_eq!(reset_from_text("resets 3pm", Some(AT), &zone(3600)), Some(AT + 4 * 3600));
    }

    fn seen(t: &mut Tracker, stop: Stop, wall: i64) {
        t.observe(Some(stop), wall, wall);
    }

    #[test]
    fn the_continue_waits_for_the_reset_goes_once_and_never_loops() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        seen(&mut t, stop, AT - 60);
        assert_eq!(t.state(stop, false, AT - 60, false), State::Waiting { at: AT + GRACE });
        assert_eq!(t.state(stop, false, AT + GRACE - 1, false), State::Waiting { at: AT + GRACE });
        assert_eq!(t.state(stop, false, AT + GRACE, false), State::Due);
        t.sent(100, AT + GRACE);
        assert_eq!(t.state(stop, false, AT + GRACE + 1, false), State::Sent);
        // Not taken: tried again, up to the limit.
        assert_eq!(t.state(stop, false, AT + GRACE + RETRY, false), State::Due);
        t.sent(100, AT + GRACE + RETRY);
        t.sent(100, AT + GRACE + 2 * RETRY);
        assert!(!t.tries_left());
        assert_eq!(t.state(stop, false, AT + GRACE + 3 * RETRY, false), State::GaveUp);
        // The limit again right after the continue: never another continue.
        let again = Stop { key: 200, resets: Some(AT + 3600) };
        seen(&mut t, again, AT + 3000);
        assert_eq!(t.state(again, false, AT + 7200, false), State::Again);
        // Claude worked in between: a new stop, continued as the first.
        assert_eq!(t.state(again, true, AT + 3600, false), State::Waiting { at: AT + 3600 + GRACE });
        assert_eq!(t.state(again, true, AT + 7200, false), State::Due);
    }

    #[test]
    fn a_stop_first_read_past_its_reset_waits_for_a_click() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        seen(&mut t, stop, AT + GRACE + 5);
        assert_eq!(t.state(stop, false, AT + GRACE + 5, false), State::Late);
        assert_eq!(t.state(stop, false, AT + 86_400, false), State::Late, "however long");
        t.release(100);
        assert_eq!(t.state(stop, false, AT + 86_400, false), State::Due);
        // Positive control: read before the reset, it goes by itself.
        let mut t = Tracker::default();
        seen(&mut t, stop, AT - 1);
        assert_eq!(t.state(stop, false, AT + GRACE + 5, false), State::Due);
    }

    #[test]
    fn claude_codes_own_continue_is_shown_until_it_should_have_gone() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        seen(&mut t, stop, AT - 600);
        assert_eq!(t.state(stop, false, AT + 60, true), State::ClaudeCode { resets: AT });
        // No turn long after the reset: Claude Code did not continue; a click may.
        assert_eq!(t.state(stop, false, AT + CLAUDE_CODE_FALLBACK, true), State::Late);
        t.release(100);
        assert_eq!(t.state(stop, false, AT + CLAUDE_CODE_FALLBACK, true), State::Due);
    }

    #[test]
    fn sparse_looks_are_no_wake_but_a_sleep_is() {
        let stop = Stop { key: 100, resets: Some(AT) };
        // Awake, looking only at the reset (both clocks moved alike): it goes.
        let mut t = Tracker::default();
        t.observe(Some(stop), AT - 3000, 0);
        t.observe(Some(stop), AT + GRACE, 3000 + GRACE);
        assert_eq!(t.state(stop, false, AT + GRACE, false), State::Due);
        // Asleep across the reset: the wall clock ran 3000 s, the awake clock 10 s.
        let mut t = Tracker::default();
        t.observe(Some(stop), AT - 2400, 0);
        t.observe(Some(stop), AT + 600, 10);
        assert_eq!(t.state(stop, false, AT + 600, false), State::Waiting { at: AT + 600 + GRACE });
        t.observe(Some(stop), AT + 600 + GRACE, 10 + GRACE);
        assert_eq!(t.state(stop, false, AT + 600 + GRACE, false), State::Due);
    }

    #[test]
    fn a_continue_restored_from_marks_tries_again_only_on_a_click() {
        let mut t = Tracker::default();
        t.restore("a", None);
        t.sent(100, AT);
        let saved = t.saved();
        let stop = Stop { key: 100, resets: Some(AT - GRACE) };
        let mut back = Tracker::default();
        back.restore("a", saved.as_ref());
        seen(&mut back, stop, AT + RETRY + 60);
        assert_eq!(back.state(stop, false, AT + RETRY + 60, false), State::Late);
        assert_eq!(back.state(stop, false, AT + RETRY + 60, true), State::Late, "nor with Claude Code's on");
        back.release(100);
        assert_eq!(back.state(stop, false, AT + RETRY + 60, false), State::Due);
        // Positive control: this run's own continue, unanswered, is tried again by itself.
        let mut t = Tracker::default();
        seen(&mut t, stop, AT - 60);
        t.sent(100, AT);
        assert_eq!(t.state(stop, false, AT + RETRY, false), State::Due);
    }

    #[test]
    fn claude_codes_setting_is_read_in_its_order_of_precedence() {
        let off = Some(json!({"autoContinueAtUsageLimit": false}));
        let on = Some(json!({"autoContinueAtUsageLimit": true}));
        assert!(Tracker::claude_code_continues(&[None, None, None, None]), "Claude Code's default");
        assert!(!Tracker::claude_code_continues(&[None, None, None, off.clone()]));
        assert!(Tracker::claude_code_continues(&[None, on.clone(), None, off.clone()]), "local over user");
        assert!(!Tracker::claude_code_continues(&[off, on, None, None]), "managed over all");
        assert!(Tracker::claude_code_continues(&[Some(json!({"other": 1}))]));
    }

    #[test]
    fn a_cancel_made_before_the_session_was_known_is_the_sessions() {
        let mut t = Tracker::default();
        t.cancel(100);
        t.restore("a", None);
        assert_eq!(t.saved(), Some(json!({"cancelled": 100})));
        // A session after that one starts clean.
        t.restore("b", None);
        assert_eq!(t.saved(), None);
    }

    #[test]
    fn a_cancel_holds_only_its_own_stop_and_an_unknown_reset_sends_nothing() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        seen(&mut t, stop, AT - 1);
        t.cancel(100);
        assert_eq!(t.state(stop, false, AT + 3600, false), State::Cancelled);
        let next = Stop { key: 300, resets: Some(AT) };
        seen(&mut t, next, AT - 1);
        assert_eq!(t.state(next, false, AT + 3600, false), State::Due);
        assert_eq!(t.state(Stop { key: 400, resets: None }, false, AT, false), State::Unknown);
        // Cancel stays possible after a continue while it may go again.
        assert!(Tracker::may_cancel(State::Sent, true) && !Tracker::may_cancel(State::Sent, false));
    }

    #[test]
    fn the_cancel_and_the_continues_are_kept_for_their_session() {
        let mut t = Tracker::default();
        t.restore("a", None);
        t.cancel(100);
        t.sent(50, AT);
        t.sent(50, AT + 1);
        let saved = t.saved().unwrap();
        let mut back = Tracker::default();
        back.restore("a", Some(&saved));
        let stop = Stop { key: 100, resets: Some(AT) };
        assert_eq!(back.state(stop, false, AT + 3600, false), State::Cancelled);
        assert_eq!(back.sent_key(), Some(50));
        back.sent(50, AT + 2);
        assert!(!back.tries_left(), "the tries counted before are kept");
        back.restore("b", None);
        assert_eq!((back.saved(), back.session.as_deref()), (None, Some("b")));
    }
}
