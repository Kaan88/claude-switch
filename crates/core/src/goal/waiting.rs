use std::time::Duration;

pub const DEFAULT_MINUTES: u8 = 30;
pub const MAX_MINUTES: u8 = 240;
pub(super) const LIMIT: u8 = 6;
const MONITOR_WAIT: i64 = 2 * 3600;
const GRACE: Duration = Duration::from_secs(5 * 60);
const BACKOFF_CAP: Duration = Duration::from_secs(2 * 60 * 60);
const HEAD: &str = "[Claude Switch: at ";
const WAITING_FOR: &str = " you said you were waiting for: ";
const NOW: &str = " It is now ";
const TAIL: &str = "Check on it, carry on if it is done, and end with a GOAL STATUS line.]";

pub(super) fn is_prompt(text: &str) -> bool {
    let Some((said, body)) = text.strip_prefix(HEAD).and_then(|s| s.split_once(WAITING_FOR)) else {
        return false;
    };
    let Some((reason, now)) =
        body.strip_suffix(TAIL).and_then(|s| s.strip_suffix(". ")).and_then(|s| s.rsplit_once(NOW))
    else {
        return false;
    };
    let clock =
        |s: &str| s <= "23:59" && matches!(s.as_bytes(), [b'0'..=b'2', b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9']);
    clock(said) && clock(now) && !reason.is_empty()
}

/// Seconds in one `unit`: whole words in any case, single letters in lower case only (so
/// "5 M rows" is no duration).
fn unit_seconds(unit: &str) -> Option<u64> {
    match unit {
        "s" => return Some(1),
        "m" => return Some(60),
        "h" => return Some(3600),
        _ => {}
    }
    match unit.to_ascii_lowercase().as_str() {
        "sec" | "secs" | "second" | "seconds" => Some(1),
        "min" | "mins" | "minute" | "minutes" => Some(60),
        "hr" | "hrs" | "hour" | "hours" => Some(3600),
        _ => None,
    }
}

/// "1h30m", "2h15m30s": whole numbers each with a lower-case single-letter unit.
fn compound(word: &str) -> Option<u64> {
    let mut rest = word;
    let mut total = 0u64;
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let n = rest[..digits].parse::<u64>().ok()?;
        let unit = rest[digits..].chars().next()?;
        total = total.checked_add(n.checked_mul(unit_seconds(unit.encode_utf8(&mut [0; 4]))?)?)?;
        rest = &rest[digits + unit.len_utf8()..];
    }
    Some(total)
}

/// The first positive whole number followed by an English time unit. Read whole tokens:
/// an issue number, clock time, decimal, range or identifier never supplies a partial number.
/// Also "40-minute", "30+ min", "1h30m" and "an hour".
fn duration(reason: &str) -> Option<Duration> {
    const TRAIL: [char; 7] = ['.', ',', ';', '!', '?', ')', ']'];
    let all: Vec<&str> = reason.split_whitespace().collect();
    let lower = |i: usize| all.get(i).map(|w| w.trim_end_matches(TRAIL).to_ascii_lowercase()).unwrap_or_default();
    let mut words = all.iter().copied().enumerate().peekable();
    while let Some((i, word)) = words.next() {
        let word = word.trim_start_matches(['~', '(', '[']);
        if word.eq_ignore_ascii_case("a") || word.eq_ignore_ascii_case("an") {
            // After an article only a minute or an hour ("a second reviewer" is no duration):
            // "half an hour" is 30 minutes, "an hour and a half" 90.
            let seconds = match lower(i + 1).as_str() {
                "minute" => 60,
                "hour" => 3600,
                _ => continue,
            };
            let seconds = if i > 0 && lower(i - 1) == "half" {
                seconds / 2
            } else if (lower(i + 2), lower(i + 3), lower(i + 4)) == ("and".into(), "a".into(), "half".into()) {
                seconds * 3 / 2
            } else {
                seconds
            };
            return Some(Duration::from_secs(seconds));
        }
        let digits = word.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(n @ 1..) = word[..digits].parse::<u32>() else { continue };
        let attached = word[digits..].trim_end_matches(TRAIL);
        if let Some(total @ 1..) = compound(word.trim_end_matches(TRAIL)).filter(|_| attached.len() > 1)
            && attached.starts_with(|c: char| c.is_ascii_lowercase())
        {
            return Some(Duration::from_secs(total));
        }
        let attached = attached.strip_prefix(['-', '+']).filter(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()));
        let unit = match attached.unwrap_or(&word[digits..]) {
            "" => words.peek().map_or("", |(_, w)| *w),
            attached => attached,
        }
        .trim_end_matches(TRAIL);
        let Some(seconds) = unit_seconds(unit) else { continue };
        return Some(Duration::from_secs(u64::from(n) * seconds));
    }
    None
}

/// One WAITING answer and the back-off inherited from the check it answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Waiting {
    reason: String,
    wall: i64,
    said: i64,
    fixed_delay: Option<Duration>,
    pub count: u8,
    staged_delay: Option<Duration>,
    /// Due, at an idle input after the turn, but the send gate holds it (a draft, a dialog, a
    /// minimized window): what holds it, for the goal's line.
    pub held: Option<&'static str>,
}

impl Waiting {
    pub fn new(reason: &str, wall: i64, said: Option<i64>, previous: Option<Self>) -> Self {
        let hint = duration(reason).map(|d| d + GRACE);
        let said = said.unwrap_or(wall).min(wall);
        let (count, last_delay) = previous.map_or((0, None), |w| (w.count, w.staged_delay));
        let fixed_delay = match last_delay {
            // After [`LIMIT`] checks Claude's own estimate no longer sets the pace: each check
            // waits at least twice as long as the one before, up to two hours apart (review of
            // 0.1.21: "about 1 minute" every time made a check every six minutes for ever).
            Some(delay) if count >= LIMIT => Some(hint.unwrap_or_default().max(delay * 2).min(BACKOFF_CAP)),
            Some(delay) => Some(hint.unwrap_or(delay * 2).min(BACKOFF_CAP)),
            None => hint,
        };
        Self {
            reason: super::clean(reason).unwrap_or_else(|| "a result".into()),
            wall,
            said,
            fixed_delay,
            count,
            staged_delay: None,
            held: None,
        }
    }

    fn delay(&self, minutes: u8) -> Duration {
        self.fixed_delay.unwrap_or(Duration::from_secs(u64::from(minutes) * 60))
    }

    pub fn deadline(&self, minutes: u8) -> i64 {
        self.said.saturating_add(self.delay(minutes).as_secs() as i64)
    }

    /// The deadline a running monitor stretches to: the ordinary one, or two hours after WAITING.
    pub fn monitored_deadline(&self, minutes: u8) -> i64 {
        self.deadline(minutes).max(self.said.saturating_add(MONITOR_WAIT))
    }

    /// `wall` is the real wall clock now (Unix seconds), not one derived from an `Instant`, which
    /// stops in sleep and does not follow a stepped clock.
    pub fn due(&self, minutes: u8, monitored: bool, wall: i64) -> bool {
        let deadline = if monitored { self.monitored_deadline(minutes) } else { self.deadline(minutes) };
        minutes != 0 && wall >= deadline
    }

    pub fn prepare(&mut self, minutes: u8, wall: i64, clock: impl Fn(i64) -> String) -> String {
        let reason = &self.reason;
        let stop = if reason.ends_with(['.', '!', '?']) { "" } else { "." };
        let text = format!("{HEAD}{}{WAITING_FOR}{reason}{stop}{NOW}{}. {TAIL}", clock(self.said), clock(wall));
        self.staged_delay = Some(self.delay(minutes));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_first_whole_english_duration() {
        for (reason, secs) in [
            ("CI on batch PR #210, about 40 minutes", 2400),
            ("~15 min", 900),
            ("in 1 hour.", 3600),
            ("(2h)", 7200),
            ("90 seconds", 90),
            ("5 MINUTES, then 1 hour", 300),
            ("PR #210 in 30secs", 30),
            ("a 40-minute build", 2400),
            ("an hour", 3600),
            ("about an hour.", 3600),
            ("half an hour", 1800),
            ("an hour and a half", 5400),
            ("a minute or two", 60),
            ("1h30m", 5400),
            ("CI (1h30m)", 5400),
            ("30+ min", 1800),
            ("30+min", 1800),
            ("5 m", 300),
        ] {
            assert_eq!(duration(reason), Some(Duration::from_secs(secs)), "{reason}");
        }
        for reason in [
            "PR #210",
            "#210 min",
            "04:14",
            "v2h",
            "1.5 hours",
            "10-20 minutes",
            "0 min",
            "-2 hours",
            "1msec",
            "3 builds",
            "40 dakika",
            "one minute",
            "5 M rows",
            "2 H",
            "a h",
            "5–10 minutes",
            "1h30x",
            "a second reviewer",
            "a few seconds",
        ] {
            assert_eq!(duration(reason), None, "{reason}");
        }
    }

    #[test]
    fn time_already_spent_waiting_counts_and_the_first_delay_can_exceed_two_hours() {
        let waiting = Waiting::new("CI estimated 2h", 1000, Some(400), None);
        assert_eq!(waiting.deadline(1), 400 + 125 * 60);
        assert!(!waiting.due(1, false, 1000 + 115 * 60 - 1));
        assert!(waiting.due(1, false, 1000 + 115 * 60));
        assert_eq!(Waiting::new("CI", 1000, None, None).deadline(240), 1000 + 240 * 60);
    }

    #[test]
    fn after_six_checks_the_checks_back_off_whatever_claude_estimates() {
        let mut previous: Option<Waiting> = None;
        let mut delays = Vec::new();
        for _ in 0..12 {
            let mut waiting = Waiting::new("CI, about 1 minute", 0, None, previous.take());
            waiting.prepare(30, 0, |s| s.to_string());
            delays.push(waiting.staged_delay.unwrap().as_secs() / 60);
            waiting.count += 1;
            previous = Some(waiting);
        }
        assert_eq!(delays, [6, 6, 6, 6, 6, 6, 12, 24, 48, 96, 120, 120], "then two hours apart");
    }

    #[test]
    fn the_due_time_and_the_said_now_follow_the_real_wall_clock() {
        let mut waiting = Waiting::new("CI, about 10 minutes", 1000, None, None);
        // A clock stepped forward (or a sleep an Instant did not count) makes it due at once.
        assert!(!waiting.due(30, false, 1000 + 15 * 60 - 1));
        assert!(waiting.due(30, false, 1000 + 15 * 60));
        assert!(!waiting.due(30, true, 1000 + 15 * 60), "a monitor stretches it to two hours");
        assert!(waiting.due(30, true, 1000 + 2 * 3600));
        assert!(!waiting.due(0, false, i64::MAX), "off");
        let text = waiting.prepare(30, 5000, |s| format!("<{s}>"));
        assert!(text.contains("It is now <5000>."), "{text}");
    }
}
