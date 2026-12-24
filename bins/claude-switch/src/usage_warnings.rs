//! Threshold notices and an account suggestion; all input is already sanitized usage data.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use claude_switch_core::config::{
    WarningWindow, WarningWindows, claim_warning, load_warning_windows, prune_warning_windows, same_warning_window,
    warning_threshold,
};
use claude_switch_core::usage::{Demand, Limit, Reading, Slot};
use claude_switch_core::{Account, sessions};
use mdshared_ui::host::Cx;

use crate::{
    source::Source,
    state::{AppState, Msg},
};

const THRESHOLDS: [u8; 2] = [80, 95];
const FRESH_MS: u64 = 300_000;

#[derive(Default)]
pub struct Warnings {
    // Keep the highest threshold per account, slot, label and reset window. A reading that
    // moves down does not re-arm a notice. Unknown resets conservatively share a single window.
    seen: WarningWindows,
    pub next: Option<Instant>,
    /// Toasts waiting for the window to come in front: usage warnings, and the attention signals
    /// of [`AppState::signal_attention`], when no notice could say them.
    pub(crate) deferred: Deferred,
    pending: VecDeque<(String, Limit, u8)>,
    flash: bool,
}

/// What a deferred toast is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Topic {
    /// A usage warning, dropped when usage warnings are turned off.
    Usage,
    /// A tab's session: dropped once that tab is closed or shown.
    Tab(u64),
    /// Anything else (a handover with no tab open).
    Other,
}

/// Toasts that could not be said when they happened and wait for the window to come in front.
#[derive(Default)]
pub(crate) struct Deferred(VecDeque<(Topic, String)>);

impl Deferred {
    const KEPT: usize = 16;

    /// Queues a toast. The same text about the same tab is said once: the older one goes.
    pub(crate) fn push(&mut self, topic: Topic, text: String) {
        if matches!(topic, Topic::Tab(_)) {
            self.0.retain(|(t, old)| !(*t == topic && *old == text));
        }
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back((topic, text));
    }

    fn forget_usage(&mut self) {
        self.0.retain(|(topic, _)| *topic != Topic::Usage);
    }

    /// Takes every queued toast, oldest first, leaving out those about a tab `stale` names (closed,
    /// or shown already, so the user has seen it).
    pub(crate) fn take(&mut self, stale: impl Fn(u64) -> bool) -> Vec<String> {
        let keep = |(topic, _): &(Topic, String)| !matches!(topic, Topic::Tab(id) if stale(*id));
        std::mem::take(&mut self.0).into_iter().filter(keep).map(|(_, text)| text).collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn active(limit: &Limit, now: u64) -> bool {
    limit.slot != Slot::Other && limit.reset.is_none_or(|at| at > (now / 1000) as i64)
}

fn window(slug: &str, limit: &Limit) -> WarningWindow {
    (slug.into(), limit.slot.id().into(), limit.label.clone(), limit.reset)
}

impl Warnings {
    pub fn new(source: &Source) -> Self {
        match source {
            Source::Real(roots) => Self { seen: load_warning_windows(roots), ..Self::default() },
            Source::Demo => Self::default(),
        }
    }

    fn observe(&mut self, slug: &str, reading: &Reading, previous: Option<&Reading>) -> Vec<(Limit, u8)> {
        let mut notices = Vec::new();
        let clock = reading.read_at;
        prune_warning_windows(&mut self.seen, (clock / 1000) as i64);
        for limit in reading.limits.iter().filter(|limit| active(limit, clock)) {
            let key = window(slug, limit);
            let same_window = |old: &&Limit| same_warning_window(&key, &window(slug, old));
            let prior_used = previous.and_then(|old| old.limits.iter().find(same_window)).map_or(0.0, |old| old.used);
            let baseline = THRESHOLDS.into_iter().rev().find(|&n| f64::from(n) <= prior_used).unwrap_or(0);
            let entry = warning_threshold(&mut self.seen, key, baseline);
            for threshold in THRESHOLDS {
                if threshold > *entry && limit.used >= f64::from(threshold) {
                    notices.push((limit.clone(), threshold));
                    *entry = threshold;
                }
            }
        }
        notices
    }
}

fn has_room(reading: &Reading, constrained: &[&Limit], now: u64) -> bool {
    let limits = reading.limits.iter().filter(|limit| active(limit, now)).collect::<Vec<_>>();
    now.saturating_sub(reading.read_at) <= FRESH_MS
        && !limits.is_empty()
        && limits.iter().all(|limit| limit.used < f64::from(THRESHOLDS[0]))
        && constrained.iter().all(|from| {
            limits.iter().any(|to| to.slot == from.slot && (from.slot != Slot::Model || to.label == from.label))
        })
}

impl AppState {
    pub fn usage_active_in_app(&self, slug: &str) -> bool {
        self.tabs
            .list
            .iter()
            .any(|tab| tab.account.as_deref() == Some(slug) && tab.pane.is_some() && tab.term.running())
    }

    pub fn usage_warning_tick(&mut self, now: Instant) {
        if self.source.is_demo() || !self.config.show_usage || !self.config.notifications.usage_warnings {
            self.usage_warnings.next = None;
            return;
        }
        if self.usage_warnings.next.is_some_and(|at| at > now) {
            return;
        }
        self.retry_usage_warnings(now);
        let slugs = self
            .config
            .accounts
            .iter()
            .filter(|a| self.usage_active_in_app(&a.slug))
            .map(|a| a.slug.clone())
            .collect::<Vec<_>>();
        self.usage_warnings.next =
            (!slugs.is_empty() || !self.usage_warnings.pending.is_empty()).then_some(now + Duration::from_secs(15));
        for slug in slugs {
            self.request_usage(now, Demand::Automatic, Some(&slug));
        }
    }

    pub fn usage_warning_reading(&mut self, now: Instant, slug: &str, previous: Option<&Reading>) {
        if !self.config.show_usage
            || !self.config.notifications.usage_warnings
            || !(self.usage_active_in_app(slug) || self.notifications.demo)
        {
            return;
        }
        let Some(reading) = self.usage.reading(slug) else { return };
        let notices = self.usage_warnings.observe(slug, reading, previous);
        self.usage_warnings.pending.extend(notices.into_iter().map(|(limit, n)| (slug.into(), limit, n)));
        self.retry_usage_warnings(now);
    }

    pub fn clear_usage_notices(&mut self) {
        self.usage_warnings.deferred.forget_usage();
        self.usage_warnings.pending.clear();
        self.usage_warnings.flash = false;
        self.notifications.tray.discard_usage_notices();
    }

    fn retry_usage_warnings(&mut self, now: Instant) {
        let clock = claude_switch_core::usage::now_ms();
        let pending = &mut self.usage_warnings.pending;
        pending.retain(|(slug, limit, _)| active(limit, clock) && self.config.accounts.iter().any(|a| &a.slug == slug));
        while let Some((slug, limit, threshold)) = self.usage_warnings.pending.front() {
            let claimed = match &self.source {
                Source::Demo => Ok(true),
                Source::Real(roots) => claim_warning(roots, window(slug, limit), *threshold),
            };
            let Ok(claimed) = claimed else {
                self.usage_warnings.next.get_or_insert(now + Duration::from_secs(15));
                break;
            };
            let (slug, limit, threshold) = self.usage_warnings.pending.pop_front().expect("pending claim");
            if !claimed {
                continue;
            }
            let window = match limit.slot {
                Slot::Session => "the session".into(),
                Slot::Week => "the week".into(),
                _ => limit.label,
            };
            let reset = limit.reset.map_or_else(
                || "reset time unavailable".into(),
                |at| {
                    let civil = crate::local_clock::at(at);
                    let day = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][usize::from(civil.weekday)];
                    format!("resets {day} {:02}:{:02}", civil.hour, civil.minute)
                },
            );
            let text = format!("{}: {threshold}% of {window} used, {reset}", self.account_name(&slug));
            let native = self.notifications.tray.usage_notice("Usage", &text);
            if self.window_focused || self.notifications.demo {
                self.toast(text, now);
            } else if !native {
                // No notification server: the toast waits for the window to come in front. The
                // taskbar flash is the only other signal, and there is none on Wayland
                // (`tray::flash`); nothing ever asks to activate the window for it.
                self.usage_warnings.deferred.push(Topic::Usage, text);
                self.usage_warnings.flash = true;
            }
        }
    }

    /// Says the deferred toasts once the window is in front (focused, not hidden, not minimized);
    /// until then a usage warning flashes the taskbar where that shows (not on Wayland).
    pub fn deferred_toasts_present(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.config.show_usage || !self.config.notifications.usage_warnings {
            self.clear_usage_notices();
        }
        if cx.focused() && !self.notifications.hidden && cx.window().is_minimized() != Some(true) {
            if self.toast_deferred(cx.now()) {
                cx.request_redraw_all();
            }
            self.usage_warnings.flash = false;
        } else if std::mem::take(&mut self.usage_warnings.flash) {
            crate::tray::flash(cx.window());
        }
    }

    /// Toasts what was deferred, now that the window is in front; true when anything was said. A
    /// toast about a tab that was closed, or that is the one shown, is dropped.
    pub(crate) fn toast_deferred(&mut self, now: Instant) -> bool {
        if self.usage_warnings.deferred.is_empty() {
            return false;
        }
        let (tabs, active) = (&self.tabs, self.tabs.active);
        let texts = self
            .usage_warnings
            .deferred
            .take(|id| active == Some(id) || tabs.get(id).is_none_or(|t| t.opencode.is_some() && !t.attention.marked));
        let said = !texts.is_empty();
        for text in texts {
            self.toast(text, now);
        }
        said
    }

    pub fn usage_constrained(&self, clock: u64) -> Option<(&str, Vec<&Limit>)> {
        if !self.config.notifications.usage_warnings || !self.config.show_usage {
            return None;
        }
        let tab = self.tabs.shown()?;
        if !self.notifications.demo && !tab.term.running() {
            return None;
        }
        if !(tab.session.as_ref().is_some_and(|id| self.by_id.contains_key(id))
            || tab.attention.transcript().is_some()
            || self.notifications.demo && tab.pane.is_some())
        {
            return None;
        }
        let slug = tab.account.as_deref()?;
        let constrained = self
            .usage
            .reading(slug)?
            .limits
            .iter()
            .filter(|limit| active(limit, clock) && limit.used >= f64::from(THRESHOLDS[0]))
            .collect::<Vec<_>>();
        (!constrained.is_empty()).then_some((slug, constrained))
    }

    pub fn usage_switch_account(&self, clock: u64) -> Option<&Account> {
        let (slug, constrained) = self.usage_constrained(clock)?;
        self.config.accounts.iter().find(|a| {
            a.slug != slug
                && self.statuses.get(&a.slug).is_none_or(|status| status.cli_logged_in || self.notifications.demo)
                && self.usage.reading(&a.slug).is_some_and(|r| has_room(r, &constrained, clock))
        })
    }

    pub fn usage_open_as(&mut self, clock: u64) {
        let Some(account) = self.usage_switch_account(clock).map(|a| a.slug.clone()) else { return };
        let Some(tab) = self.tabs.shown() else { return };
        if !self.source.is_demo() {
            let id = tab.id;
            self.usage.popup = Default::default();
            self.ask_tab_compact(id, Some(&account));
            return;
        }
        let session = tab
            .session
            .as_ref()
            .and_then(|id| self.by_id.get(id))
            .map(|&i| self.sessions[i].clone())
            .or_else(|| tab.attention.transcript().cloned())
            .or_else(|| {
                if !self.notifications.demo {
                    return None;
                }
                sessions::read_transcript(&tab.pane.as_ref()?.transcript_source.find_file()?)
            });
        self.usage.popup = Default::default();
        if let Some(session) = session {
            self.ask_compact_for(session, Some(&account), false);
        }
    }

    pub fn usage_tray_tip(&self) -> String {
        if !self.config.show_usage {
            return "Claude Switch · Usage off".into();
        }
        self.config
            .accounts
            .iter()
            .map(|a| {
                let name = a.name.split_whitespace().collect::<Vec<_>>().join(" ");
                let figures = crate::usage_ui::hairlines(self.usage.reading(&a.slug))
                    .iter()
                    .map(|l| format!("{} {:.0}%", l.label, l.used))
                    .collect::<Vec<_>>()
                    .join(", ");
                if figures.is_empty() { format!("{name}: no reading") } else { format!("{name}: {figures}") }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn week(used: f64, reset: i64) -> Reading {
        Reading {
            read_at: 0,
            limits: vec![Limit::legacy("seven_day", used, Some(reset))],
            breakdown: vec![],
            extra: false,
        }
    }

    #[test]
    fn reset_jitter_across_a_minute_preserves_the_previous_and_seen_thresholds() {
        let mut w = Warnings::default();
        let early = 1796313599;
        let late = 1796313600;
        assert!(w.observe("main", &week(81.0, late), Some(&week(80.0, early))).is_empty());
        assert_eq!(w.observe("main", &week(96.0, early), None)[0].1, 95);
        assert!(w.observe("main", &week(96.0, late), None).is_empty());
        assert_eq!(w.seen.len(), 1);
    }

    #[test]
    fn a_threshold_crossed_while_inactive_is_reported_once_on_return() {
        let mut w = Warnings::default();
        assert!(w.observe("main", &week(50.0, 1796313599), None).is_empty());
        // Usage was refreshed while the account had no active tab, so no notice was observed.
        let inactive = week(81.0, 1796313600);
        let current = week(82.0, 1796313600);
        let notices = w.observe("main", &current, Some(&inactive));
        assert_eq!(notices.into_iter().map(|(_, n)| n).collect::<Vec<_>>(), [80]);
        assert!(w.observe("main", &current, Some(&current)).is_empty());
    }

    #[test]
    fn threshold_steps_are_independent_and_only_rearm_after_reset() {
        let mut w = Warnings::default();
        let raised = |w: &mut Warnings, used, reset| {
            w.observe("main", &week(used, reset), None).into_iter().map(|(_, n)| n).collect::<Vec<_>>()
        };
        assert!(raised(&mut w, 79.9, 100).is_empty());
        assert_eq!(raised(&mut w, 80.0, 100), [80]);
        assert!(raised(&mut w, 81.0, 100).is_empty());
        assert_eq!(raised(&mut w, 95.0, 100), [95]);
        assert!(raised(&mut w, 21.0, 100).is_empty());
        assert!(raised(&mut w, 99.0, 100).is_empty());
        assert_eq!(raised(&mut w, 99.0, 200), [80, 95]);
        assert_eq!(w.observe("work", &week(99.0, 200), None).len(), 2);
    }

    #[test]
    fn cached_high_is_not_a_crossing_and_alternatives_must_be_current_and_comparable() {
        let mut w = Warnings::default();
        assert!(w.observe("main", &week(82.0, 100), Some(&week(80.0, 100))).is_empty());
        assert_eq!(w.observe("main", &week(96.0, 100), Some(&week(82.0, 100))).len(), 1);
        let high = week(95.0, 1000);
        assert!(has_room(&week(30.0, 1000), &[&high.limits[0]], 0));
        assert!(!has_room(&week(30.0, 1000), &[&high.limits[0]], FRESH_MS + 1));
        assert!(!has_room(&week(81.0, 1000), &[&high.limits[0]], 0));
        let model = Limit::legacy("seven_day_opus", 95.0, Some(1000));
        assert!(!has_room(&week(30.0, 1000), &[&model], 0));
    }

    #[test]
    fn failed_notice_claim_stays_pending_until_the_ledger_is_writable() {
        let scratch = crate::testing::Scratch::new("cs-w3-warning-retry");
        let folder = scratch.to_path_buf();
        let roots = claude_switch_core::Roots { home: folder.clone(), appdata: folder.clone() };
        let ledger = roots.config_file().with_file_name("usage-notices.json");
        std::fs::create_dir_all(&ledger).unwrap();
        let mut app = AppState::new(Source::Demo, None, crate::winfile::WindowFile::default());
        app.source = Source::Real(roots.clone());
        let limit = Limit::legacy("seven_day", 82.0, None);
        app.usage_warnings.pending.push_back(("main".into(), limit, 80));
        let now = Instant::now();
        app.retry_usage_warnings(now);
        assert_eq!(app.usage_warnings.pending.len(), 1);
        assert!(app.usage_warnings.next.is_some());
        std::fs::remove_dir(&ledger).unwrap();
        app.retry_usage_warnings(now);
        assert!(app.usage_warnings.pending.is_empty());
        assert_eq!(load_warning_windows(&roots).values().copied().collect::<Vec<_>>(), [80]);
    }

    #[test]
    fn demo_offer_opens_handover_for_the_visible_tab_without_starting_a_program() {
        let mut st = AppState::new(Source::Demo, Some(true), crate::winfile::WindowFile::default());
        st.notifications.demo = true;
        st.start_demo_session();
        st.usage.seed_notification_demo();
        let now = claude_switch_core::usage::now_ms();
        assert_eq!(st.usage_switch_account(now).map(|a| a.slug.as_str()), Some("work"));
        st.usage_open_as(now);
        assert!(matches!(st.dialog, Some(crate::dialogs::Dialog::Compact(_))));
        assert_eq!(st.tabs.running(), 0);
    }
}
