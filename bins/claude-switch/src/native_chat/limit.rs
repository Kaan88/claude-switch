//! Only an explicit choice in this tab may start one continuation.
//! A saved choice belongs to the same account, session and failed turn.
use super::{Inner, Session};
use crate::native_chat_tab::NativeTab;
use claude_switch_agent::Config;
use ring::digest::{Context, SHA256};
use std::time::{Duration, Instant};

pub(crate) const TRY: u32 = 3;
pub(crate) const ARM: u32 = 4;
pub(crate) const CANCEL: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct Scheduled {
    at: i64,
    proof: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub time: Option<String>,
    pub armed: bool,
}

#[derive(Default)]
pub(crate) struct Limit {
    account: Option<[u8; 32]>,
    deferred: Option<NativeTab>,
    stop: Option<(usize, i64)>,
    at: Option<i64>,
    pub scheduled: Option<Scheduled>,
    pub deadline: Option<Instant>,
    pub ready: bool,
}

pub(crate) fn now() -> i64 {
    (crate::list::now_ms() / 1000) as i64
}

const GRACE: i64 = 30 * 60;
const MAX_WAIT: i64 = 8 * 86400;

fn label(at: i64, now: i64) -> String {
    let today = crate::local_clock::at(now);
    let day = crate::local_clock::at(at);
    let hm = crate::view::chat::goal::local_hm(at);
    if (day.year, day.month, day.day) == (today.year, today.month, today.day) {
        hm
    } else {
        format!("{:04}-{:02}-{:02} {hm}", day.year, day.month, day.day)
    }
}

fn clock_reset(text: &str, now: i64) -> Option<i64> {
    use claude_switch_core::limit::reset_from_text;
    let lower = text.to_ascii_lowercase();
    // Split an offset attached directly to a wall clock before the shared
    // parser strips punctuation. ISO timestamps were parsed by reset().
    if let Some((_, tail)) = lower.split_once("reset") {
        for token in tail.split_whitespace() {
            if let Some(i) = token.find(['+', '-'])
                && token[..i].contains(':')
                && !token[..i].contains('t')
            {
                let mut separated = lower.clone();
                separated.insert(lower.len() - tail.len() + tail.find(token)? + i, ' ');
                return clock_reset(&separated, now);
            }
        }
    }
    let mut time = false;
    for word in lower.split_once("reset").map_or("", |(_, s)| s).split_whitespace() {
        let word = word.trim_matches(['(', ')', ',', '.']);
        if !time {
            time = word.contains(':') || word.ends_with("pm") || word.ends_with("am");
            continue;
        }
        if matches!(word, "am" | "pm") {
            continue;
        }
        if word == "local" {
            break;
        }
        let offset = word.strip_prefix("utc").or_else(|| word.strip_prefix("gmt")).unwrap_or(word);
        if offset.starts_with(['+', '-']) {
            let digits = &offset[1..];
            let (h, m) = if digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()) {
                digits.split_at(2)
            } else {
                digits.split_once(':').unwrap_or((digits, "0"))
            };
            let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
            if h > 23 || m > 59 {
                return None;
            }
            let secs = i64::from(h * 3600 + m * 60) * if offset.starts_with('-') { -1 } else { 1 };
            return reset_from_text(&lower.replace(word, ""), Some(now), &|_| secs);
        }
        if matches!(word, "utc" | "gmt" | "z") {
            return reset_from_text(text, Some(now), &|_| 0);
        }
        if !word.contains('/') {
            return None;
        }
        let zone = jiff::tz::TimeZone::get(word).ok()?;
        return reset_from_text(text, Some(now), &|s| {
            i64::from(zone.to_offset(jiff::Timestamp::from_second(s).unwrap()).seconds())
        });
    }
    reset_from_text(text, Some(now), &crate::view::chat::limit_wait::offset_at)
}

fn reset(text: &str, now: i64) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    let stamp = lower.split_once("reset").and_then(|(_, tail)| {
        let (label, value) = tail.split_at(tail.find(|c: char| c.is_ascii_digit())?);
        let label: String = label.chars().filter(char::is_ascii_alphabetic).collect();
        if !matches!(label.as_str(), "" | "s" | "at" | "sat" | "time" | "timeat") {
            return None;
        }
        let token = value.split_whitespace().next()?.trim_end_matches(['.', ',', '"', ')', '}']);
        if token.contains('t') {
            return claude_switch_core::usage::timestamp(token);
        }
        let epoch = token.parse::<i64>().ok()?;
        match token.len() {
            10 => Some(epoch),
            13 => Some(epoch / 1000),
            _ => None,
        }
    });
    stamp.or_else(|| clock_reset(text, now)).filter(|at| *at > now && *at <= now.saturating_add(MAX_WAIT))
}

// The saved row never contains the credential or account name. A different
// endpoint, API key, sign-in, folder or session invalidates the choice.
fn account(config: &Config, native: &NativeTab, demo: bool) -> Option<[u8; 32]> {
    let identity = match &config.signed {
        Some(s) => s.account()?,
        None if config.api_key.is_empty() && !demo => return None,
        None => config.api_key.expose(),
    };
    let mut digest = Context::new(&SHA256);
    for part in [
        native.session.as_str(),
        &native.endpoint,
        &native.model,
        &config.base_url,
        &format!("{:?}", config.format),
        config.cwd.to_string_lossy().as_ref(),
        if config.signed.is_some() { "signed" } else { "api" },
        identity,
    ] {
        digest.update(&(part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    digest.finish().as_ref().try_into().ok()
}

impl Limit {
    pub fn open(config: &Config, native: &NativeTab, session: &Session, demo: bool) -> Self {
        let mut this = Self { account: account(config, native, demo), ..Self::default() };
        if !demo && config.api_key.is_empty() && config.signed.is_none() {
            this.deferred = Some(native.clone());
        }
        if let Some(saved) = &native.scheduled {
            this.stop = session.last_usage_stop();
            if saved.at <= now() + MAX_WAIT && this.choice(saved.at).as_ref() == Some(saved) {
                if now().saturating_sub(saved.at) > GRACE {
                    return this;
                }
                this.at = Some(saved.at);
                this.scheduled = Some(saved.clone());
                this.deadline = Some(Instant::now());
            } else {
                this.stop = None;
            }
        }
        this
    }

    pub(crate) fn defer_identity(&mut self, native: &NativeTab) {
        self.deferred = Some(native.clone());
    }

    pub fn same_account(&self, config: &Config, native: &NativeTab, demo: bool) -> bool {
        self.account.is_some() && self.account == account(config, native, demo)
    }

    pub(super) fn choice(&self, at: i64) -> Option<Scheduled> {
        let (count, created) = self.stop?;
        let mut digest = Context::new(&SHA256);
        digest.update(&self.account?);
        digest.update(&(count as u64).to_le_bytes());
        digest.update(&created.to_le_bytes());
        digest.update(&at.to_le_bytes());
        Some(Scheduled { at, proof: digest.finish().as_ref().try_into().ok()? })
    }

    pub fn waiting(&self) -> bool {
        self.stop.is_some()
    }

    pub fn clear(&mut self) {
        *self = Self { account: self.account, deferred: self.deferred.take(), ..Self::default() };
    }

    pub fn choose(&mut self, item: u32) {
        if self.stop.is_none() {
            return;
        }
        match item {
            TRY if self.scheduled.is_none() => self.ready = true,
            ARM if self.scheduled.is_none() => {
                self.ready = false;
                let now = now();
                self.scheduled = self.at.filter(|at| *at > now && *at <= now + MAX_WAIT).and_then(|at| self.choice(at));
                self.deadline = self.scheduled.as_ref().map(|_| Instant::now());
            }
            CANCEL => self.clear(),
            _ => {}
        }
    }

    // Keep the failed turn for a manual retry, even after suspend or a busy tab.
    pub fn expire(&mut self, seconds: i64) -> bool {
        if self.scheduled.as_ref().is_some_and(|s| seconds.saturating_sub(s.at) > GRACE) {
            self.scheduled = None;
            self.at = None;
            self.ready = false;
            self.deadline = None;
            return true;
        }
        false
    }

    pub fn due(&mut self, now: Instant, seconds: i64) -> bool {
        if self.expire(seconds) {
            return false;
        }
        let Some(s) = &self.scheduled else { return false };
        let wait = s.at.saturating_sub(seconds).clamp(0, 30);
        self.deadline = Some(now + Duration::from_secs(wait.max(1) as u64));
        wait == 0 && !self.ready
    }
}

impl Inner {
    pub(super) fn exhausted(&mut self, message: &str) {
        let mut l = self.meter.limit.lock().unwrap();
        l.clear();
        if let Some(native) = &l.deferred {
            l.account = self.session.loaded_config().and_then(|c| account(&c, native, false));
        }
        l.stop = self.session.last_usage_stop();
        l.at = reset(message, now());
    }

    pub(super) fn advance_limit(&mut self, idle: bool) {
        let mut l = self.meter.limit.lock().unwrap();
        l.expire(now());
        let mut started = false;
        if idle && l.ready && self.status.revert.is_none() {
            if self.session.last_usage_stop() == l.stop && l.stop.is_some() {
                started = self
                    .session
                    .send_if_idle("Continue the task that reached the usage limit. Do not repeat completed work.");
            }
            l.clear();
        }
        let now = now();
        let line = l.stop.map(|_| Line {
            time: l
                .at
                .filter(|at| l.account.is_some() && (l.scheduled.is_some() || *at > now))
                .map(|at| label(at, now)),
            armed: l.scheduled.is_some(),
        });
        drop(l);
        if started {
            self.start_turn()
        }
        if line != self.status.native_limit {
            self.status.native_limit = line;
            self.status_changed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_limit_late_choice_becomes_manual() {
        let mut l = Limit { account: Some([1; 32]), stop: Some((1, 2)), at: Some(10), ..Default::default() };
        l.scheduled = l.choice(10);
        assert!(l.due(Instant::now(), 1810));
        l.ready = true;
        assert!(!l.due(Instant::now(), 1811));
        assert!(l.waiting() && l.deadline.is_none() && l.scheduled.is_none() && !l.ready);
        l.choose(TRY);
        assert!(l.ready);
        l.at = Some(now() + 3600);
        l.choose(ARM);
        assert!(!l.ready, "arming a schedule clears ready");
        assert!(l.scheduled.is_some());
    }

    #[test]
    fn native_limit_only_explicit_reset_times() {
        let now = 1800000000;
        assert_eq!(reset("usage limit reached |1800000060", now), Some(now + 60));
        assert_eq!(reset("resets at 1800000060000", now), Some(now + 60));
        assert_eq!(reset("reset at 2027-01-15T08:01:00Z", now), Some(now + 60));
        assert_eq!(reset("retry after 60 seconds", now), None);
        assert_eq!(reset("no reset time, retry after 1800000001", now), None);
        assert_eq!(reset("reset at 1799999999", now), None);
        assert_eq!(reset("limit reached", now), None);
        assert_eq!(reset("resets 15:00+02:00", now), Some(now + 5 * 3600));
        assert_eq!(reset("resets 15:00-0230", now), Some(now + 9 * 3600 + 1800));
        assert_eq!(reset("resets 15:00+25:00", now), None);
        assert_eq!(reset("resets 3pm (UTC)", now), Some(now + 7 * 3600));
        assert_eq!(reset("resets 3pm (Europe/Istanbul)", now), Some(now + 4 * 3600));
        assert_eq!(reset("resets 3pm (UTC+03:00)", now), Some(now + 4 * 3600));
        assert_eq!(reset("resets 3pm (unknown)", now), None);
        assert_eq!(reset("reset at 1800691200", now), Some(now + MAX_WAIT));
        assert_eq!(reset("reset at 1800691201", now), None);
        assert_eq!(label(now, now).len(), 5);
        assert!(label(now + 86400, now).len() > 5);
    }
}
