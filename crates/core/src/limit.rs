//! Carrying on after Claude Code's usage limit: reading the reset time from the limit's notice and deciding when Switch may send its continue. See DESIGN.md,
//! "Continue after a usage limit".
//!
//! No recorded limit notice exists in the repository: the formats below are the ones Claude Code
//! is documented (and was seen in the field) to write. The live check is open.

/// The continue goes this long after the reset: Claude Code's own `autoContinueAtUsageLimit`
/// (on by default for claude.ai plans) continues at the reset itself, and its turn wins.
pub const GRACE: i64 = 120;
/// A continue that started no turn in this time may go once more.
pub const RETRY: i64 = 180;
/// How many continues one limit notice gets.
pub const TRIES: u8 = 3;

/// What Switch sends. As Claude Code's own continuation reads.
pub const TEXT: &str = "Your usage limit has reset. Continue the task you were working on.";

/// Whether an API error notice is the usage limit (not an overloaded server or a bad request).
pub fn is_limit_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    if !t.contains("limit") {
        return false;
    }
    // "You've used 90% of your 5-hour limit" is a warning, not a stop.
    if t.contains("you've used") || t.contains("you have used") {
        return false;
    }
    t.contains("limit reached") || t.contains("hit your") || t.contains("usage limit") || t.contains("resets")
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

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
    // Inverse of days_from_civil, year only.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(m <= 2)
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

/// The reset time (Unix seconds) a limit notice names. `at` is when the notice was written (the
/// clock time it names is the next one after it), `offset_minutes` the local zone's offset. The
/// time is read as local time, as Claude Code shows it ("(local time)" or the machine's own zone
/// name); a zone other than the machine's is not converted (DESIGN.md says why).
pub fn reset_from_text(text: &str, at: i64, offset_minutes: i32) -> Option<i64> {
    // The older form: "Claude AI usage limit reached|1735000000".
    if let Some((_, tail)) = text.rsplit_once('|')
        && let Ok(epoch) = tail.trim().parse::<i64>()
        && epoch > 1_000_000_000
    {
        return Some(epoch);
    }
    let lower = text.to_ascii_lowercase();
    let start = lower.find("reset")?;
    let tail = &lower[start..];
    let cleaned: String =
        tail.chars().map(|c| if c.is_ascii_alphanumeric() || c == ':' || c == '/' { c } else { ' ' }).collect();
    let words: Vec<&str> = cleaned.split_whitespace().skip(1).filter(|w| !matches!(*w, "at" | "on" | "will")).collect();
    let utc = words.contains(&"utc");
    let offset = if utc { 0 } else { i64::from(offset_minutes) * 60 };
    let local = at + offset;
    let today = local.div_euclid(86_400);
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
    let mut when = day.unwrap_or(today) * 86_400 + h * 3600 + m * 60 - offset;
    if day.is_none() && when <= at {
        when += 86_400;
    }
    Some(when)
}

/// The session stopped on the limit: its notice's position (the key) and the reset, if known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub key: u64,
    pub resets: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Switch continues at this time (the reset plus [`GRACE`]).
    Waiting { at: i64 },
    /// Time to send.
    Due,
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tracker {
    cancelled: Option<u64>,
    sent: Option<Sent>,
    /// The state last shown, so a change can be redrawn.
    pub shown: Option<State>,
}

impl Tracker {
    /// The stop Switch last continued from: what came after it decides whether a new stop is the
    /// same limit hitting again.
    pub fn sent_key(&self) -> Option<u64> {
        self.sent.map(|s| s.key)
    }

    /// `progressed`: Claude did something (an answer, a tool call) between the stop Switch last
    /// continued from and `stop`.
    pub fn state(&self, stop: Stop, progressed: bool, wall: i64) -> State {
        if self.cancelled == Some(stop.key) {
            return State::Cancelled;
        }
        if let Some(sent) = self.sent {
            if sent.key == stop.key {
                if wall < sent.at + RETRY {
                    return State::Sent;
                }
                return if sent.tries >= TRIES { State::GaveUp } else { State::Due };
            }
            if sent.key < stop.key && !progressed {
                return State::Again;
            }
        }
        match stop.resets {
            None => State::Unknown,
            Some(r) if wall < r + GRACE => State::Waiting { at: r + GRACE },
            Some(_) => State::Due,
        }
    }

    pub fn cancel(&mut self, key: u64) {
        self.cancelled = Some(key);
    }

    pub fn sent(&mut self, key: u64, wall: i64) {
        let tries = self.sent.filter(|s| s.key == key).map_or(0, |s| s.tries) + 1;
        self.sent = Some(Sent { key, at: wall, tries });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-04 10:00:00 UTC.
    const AT: i64 = 1_796_378_400;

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
            "Prompt is too long",
        ] {
            assert!(!is_limit_text(text), "{text}");
        }
    }

    #[test]
    fn the_reset_is_read_from_each_form() {
        let utc = |text: &str| reset_from_text(text, AT, 0);
        assert_eq!(utc("Claude AI usage limit reached|1796392800"), Some(1_796_392_800));
        assert_eq!(utc("5-hour limit reached ∙ resets 3pm"), Some(AT + 5 * 3600));
        assert_eq!(utc("You've hit your limit · resets 3:30pm (local time)"), Some(AT + 5 * 3600 + 1800));
        assert_eq!(utc("Your limit will reset at 3 pm (Europe/Berlin)."), Some(AT + 5 * 3600));
        assert_eq!(utc("limit reached · resets 15:00"), Some(AT + 5 * 3600));
        // A time already past today is tomorrow's.
        assert_eq!(utc("limit reached · resets 9am"), Some(AT + 23 * 3600));
        assert_eq!(utc("limit reached · resets 12am"), Some(AT + 14 * 3600));
        assert_eq!(utc("weekly limit reached · resets Dec 8, 9am"), Some(AT + 4 * 86_400 - 3600));
        // In a zone three hours ahead, 3pm local is noon UTC.
        assert_eq!(reset_from_text("resets 3pm", AT, 180), Some(AT + 2 * 3600));
        // "UTC" named: the machine's offset does not apply.
        assert_eq!(reset_from_text("resets 3pm (UTC)", AT, 180), Some(AT + 5 * 3600));
        // A date early in the next year.
        assert_eq!(utc("resets Jan 2, 1am"), Some(1_798_851_600));
        for text in ["Claude usage limit reached", "resets soon", "resets 13pm", "resets 25:00", "resets Dec 40, 1am"] {
            assert_eq!(utc(text), None, "{text}");
        }
    }

    #[test]
    fn the_continue_waits_for_the_reset_goes_once_and_never_loops() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        assert_eq!(t.state(stop, false, AT - 60), State::Waiting { at: AT + GRACE });
        assert_eq!(t.state(stop, false, AT + GRACE - 1), State::Waiting { at: AT + GRACE });
        assert_eq!(t.state(stop, false, AT + GRACE), State::Due);
        t.sent(100, AT + GRACE);
        assert_eq!(t.state(stop, false, AT + GRACE + 1), State::Sent);
        // Not taken: tried again, up to the limit.
        assert_eq!(t.state(stop, false, AT + GRACE + RETRY), State::Due);
        t.sent(100, AT + GRACE + RETRY);
        t.sent(100, AT + GRACE + 2 * RETRY);
        assert_eq!(t.state(stop, false, AT + GRACE + 3 * RETRY), State::GaveUp);
        // The limit again right after the continue: never another continue.
        let again = Stop { key: 200, resets: Some(AT + 3600) };
        assert_eq!(t.state(again, false, AT + 7200), State::Again);
        // Claude worked in between: a new stop, continued as the first.
        assert_eq!(t.state(again, true, AT + 3600), State::Waiting { at: AT + 3600 + GRACE });
        assert_eq!(t.state(again, true, AT + 7200), State::Due);
    }

    #[test]
    fn a_cancel_holds_only_its_own_stop_and_an_unknown_reset_sends_nothing() {
        let mut t = Tracker::default();
        let stop = Stop { key: 100, resets: Some(AT) };
        t.cancel(100);
        assert_eq!(t.state(stop, false, AT + 3600), State::Cancelled);
        let next = Stop { key: 300, resets: Some(AT) };
        assert_eq!(t.state(next, false, AT + 3600), State::Due);
        assert_eq!(t.state(Stop { key: 400, resets: None }, false, AT), State::Unknown);
    }
}
