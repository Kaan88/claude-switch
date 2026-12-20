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
    stop: Option<(usize, i64)>,
    at: Option<i64>,
    pub scheduled: Option<Scheduled>,
    pub deadline: Option<Instant>,
    pub ready: bool,
}

pub(crate) fn now() -> i64 {
    (crate::list::now_ms() / 1000) as i64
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
    stamp
        .or_else(|| {
            claude_switch_core::limit::reset_from_text(text, Some(now), &crate::view::chat::limit_wait::offset_at)
        })
        .filter(|at| *at > now && *at < 253402300800)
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
        if let Some(saved) = &native.scheduled {
            this.stop = session.last_usage_stop();
            if this.choice(saved.at).as_ref() == Some(saved) {
                this.at = Some(saved.at);
                this.scheduled = Some(saved.clone());
                this.deadline = Some(Instant::now());
            } else {
                this.stop = None;
            }
        }
        this
    }

    pub fn same_account(&self, config: &Config, native: &NativeTab, demo: bool) -> bool {
        self.account.is_some() && self.account == account(config, native, demo)
    }

    fn choice(&self, at: i64) -> Option<Scheduled> {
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
        *self = Self { account: self.account, ..Self::default() };
    }

    pub fn choose(&mut self, item: u32) {
        if self.stop.is_none() {
            return;
        }
        match item {
            TRY if self.scheduled.is_none() => self.ready = true,
            ARM if self.scheduled.is_none() => {
                self.scheduled = self.at.and_then(|at| self.choice(at));
                self.deadline = self.scheduled.as_ref().map(|_| Instant::now());
            }
            CANCEL => self.clear(),
            _ => {}
        }
    }

    pub fn due(&mut self, now: Instant, seconds: i64) -> bool {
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
        l.stop = self.session.last_usage_stop();
        l.at = reset(message, now());
    }

    pub(super) fn advance_limit(&mut self, idle: bool) {
        let mut l = self.meter.limit.lock().unwrap();
        let mut started = false;
        if idle && l.ready && self.status.revert.is_none() {
            if self.session.last_usage_stop() == l.stop && l.stop.is_some() {
                started = self
                    .session
                    .send_if_idle("Continue the task that reached the usage limit. Do not repeat completed work.");
            }
            l.clear();
        }
        let line = l.stop.map(|_| Line {
            time: l.at.filter(|_| l.account.is_some()).map(crate::view::chat::goal::local_hm),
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
    fn native_limit_only_explicit_reset_times() {
        let now = 1800000000;
        assert_eq!(reset("usage limit reached |1800000060", now), Some(now + 60));
        assert_eq!(reset("resets at 1800000060000", now), Some(now + 60));
        assert_eq!(reset("reset at 2027-01-15T08:01:00Z", now), Some(now + 60));
        assert_eq!(reset("retry after 60 seconds", now), None);
        assert_eq!(reset("no reset time, retry after 1800000001", now), None);
        assert_eq!(reset("reset at 1799999999", now), None);
        assert_eq!(reset("limit reached", now), None);
    }
}
