use std::time::{Duration, Instant};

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

/// The first positive whole number followed by an English time unit. Read whole tokens:
/// an issue number, clock time, decimal, range or identifier never supplies a partial number.
fn duration(reason: &str) -> Option<Duration> {
    let mut words = reason.split_whitespace().peekable();
    while let Some(word) = words.next() {
        let word = word.trim_start_matches(['~', '(', '[']);
        let digits = word.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(n @ 1..) = word[..digits].parse::<u32>() else { continue };
        let unit = match &word[digits..] {
            "" => words.peek().copied().unwrap_or(""),
            attached => attached,
        }
        .trim_end_matches(['.', ',', ';', '!', '?', ')', ']']);
        let seconds = match unit.to_ascii_lowercase().as_str() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            _ => continue,
        };
        return Some(Duration::from_secs(u64::from(n) * seconds));
    }
    None
}

/// One WAITING answer and the back-off inherited from the check it answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Waiting {
    reason: String,
    observed: Instant,
    wall: i64,
    said: i64,
    fixed_delay: Option<Duration>,
    pub count: u8,
    staged_delay: Option<Duration>,
    monitor_deadline: i64,
}

impl Waiting {
    pub fn new(reason: &str, now: Instant, wall: i64, said: Option<i64>, previous: Option<Self>) -> Self {
        let hint = duration(reason).map(|d| d + GRACE);
        let said = said.unwrap_or(wall).min(wall);
        let monitor_deadline =
            previous.as_ref().map_or_else(|| said.saturating_add(MONITOR_WAIT), |w| w.monitor_deadline);
        let (count, last_delay) = previous.map_or((0, None), |w| (w.count, w.staged_delay));
        let fixed_delay = match last_delay {
            Some(delay) => Some(hint.unwrap_or(delay * 2).min(BACKOFF_CAP)),
            None => hint,
        };
        Self {
            reason: super::clean(reason).unwrap_or_else(|| "a result".into()),
            observed: now,
            wall,
            said,
            monitor_deadline,
            fixed_delay,
            count,
            staged_delay: None,
        }
    }

    fn delay(&self, minutes: u8) -> Duration {
        self.fixed_delay.unwrap_or(Duration::from_secs(u64::from(minutes) * 60))
    }

    pub fn deadline(&self, minutes: u8) -> i64 {
        self.said.saturating_add(self.delay(minutes).as_secs() as i64)
    }

    fn wall_at(&self, now: Instant) -> i64 {
        self.wall.saturating_add(now.saturating_duration_since(self.observed).as_secs() as i64)
    }

    pub fn due(&self, minutes: u8, monitored: bool, now: Instant) -> bool {
        let deadline = if monitored { self.monitor_deadline } else { self.deadline(minutes) };
        minutes != 0 && self.wall_at(now) >= deadline
    }

    pub fn sent(&mut self, now: Instant) {
        self.count += 1;
        self.monitor_deadline = self.wall_at(now).saturating_add(MONITOR_WAIT);
    }

    pub fn prepare(&mut self, minutes: u8, now: Instant, clock: impl Fn(i64) -> String) -> String {
        let reason = &self.reason;
        let stop = if reason.ends_with(['.', '!', '?']) { "" } else { "." };
        let text =
            format!("{HEAD}{}{WAITING_FOR}{reason}{stop}{NOW}{}. {TAIL}", clock(self.said), clock(self.wall_at(now)));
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
        ] {
            assert_eq!(duration(reason), None, "{reason}");
        }
    }

    #[test]
    fn time_already_spent_waiting_counts_and_the_first_delay_can_exceed_two_hours() {
        let now = Instant::now();
        let waiting = Waiting::new("CI estimated 2h", now, 1000, Some(400), None);
        assert_eq!(waiting.deadline(1), 400 + 125 * 60);
        assert!(!waiting.due(1, false, now + Duration::from_secs(115 * 60 - 1)));
        assert!(waiting.due(1, false, now + Duration::from_secs(115 * 60)));
        assert_eq!(Waiting::new("CI", now, 1000, None, None).deadline(240), 1000 + 240 * 60);
    }
}
