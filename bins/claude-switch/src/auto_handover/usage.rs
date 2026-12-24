//! A handover of a tab whose account is out of usage (owner, 2026-12-18). That account can neither
//! write the summary nor go on in place, so nothing is tried on it: the handover dialog opens with
//! another account chosen, and that one writes. The dialog's own questions stay as they are.
use std::time::Instant;

use claude_switch_core::limit;
use claude_switch_core::usage::{Slot, now_ms};

use super::{log_decided, log_handover};
use crate::dialogs::Dialog;
use crate::source::Source;
use crate::state::AppState;

const NOWHERE: &str = "its account is out of usage, and no other account has included usage left";
/// What a failed summary says before the account's name and Claude's own words (`compact_runner`).
const WRITER_FAILED: &str = "Claude did not write the summary on ";

/// Another account to go on as, and whether a reading says that it has usage left.
struct Elsewhere {
    slug: String,
    known: bool,
}

impl AppState {
    /// The tab's account has used up its session or week, as far as is known: the tab stopped on
    /// that limit, or the account's usage says so (with paid extra usage left: Claude refused it) and
    /// the tab got no answer since.
    pub(crate) fn tab_out_of_usage(&self, tab: u64) -> bool {
        let Some(t) = self.tabs.get(tab) else { return false };
        let Some(account) = t.account.as_deref() else { return false };
        let clock = now_ms();
        if crate::view::chat::limit_wait::account_stopped(t, (clock / 1000) as i64) {
            return true;
        }
        let answered = t.pane.as_ref().and_then(|p| p.chat_info().usage_ms);
        self.usage.out_since(account, clock).is_some_and(|at| answered.is_none_or(|ms| ms <= at as i64))
    }

    /// The account with the most usage left. One whose usage was never read comes after those that
    /// are known to have some; one known to be out or to have only paid extra usage left, or signed
    /// in as `out` too, is never taken.
    fn account_with_usage(&self, out: &str) -> Option<Elsewhere> {
        let clock = now_ms();
        let login = |slug: &str| self.statuses.get(slug).and_then(|s| s.account_uuid.as_deref());
        let mut found: Vec<_> = (self.config.accounts.iter())
            .filter(|a| a.slug != out && self.statuses.get(&a.slug).is_none_or(|s| s.cli_logged_in))
            .filter(|a| login(&a.slug).is_none() || login(&a.slug) != login(out))
            .filter(|a| self.usage.out_since(&a.slug, clock).is_none() && !self.usage.only_paid(&a.slug))
            .map(|a| {
                let used = self.usage.reading(&a.slug).and_then(|r| {
                    let open = |l: &&claude_switch_core::usage::Limit| {
                        l.slot != Slot::Other && l.reset.is_none_or(|at| at > (clock / 1000) as i64)
                    };
                    r.limits.iter().filter(open).map(|l| l.used).max_by(f64::total_cmp)
                });
                (used, a.slug.clone())
            })
            .collect();
        found.sort_by(|(a, _), (b, _)| a.unwrap_or(f64::MAX).total_cmp(&b.unwrap_or(f64::MAX)));
        found.into_iter().next().map(|(used, slug)| Elsewhere { slug, known: used.is_some() })
    }

    /// The account a handover starts with when nobody named one: the current one, or while that has
    /// only paid extra usage left another one or none, with what to tell the user.
    pub(crate) fn account_to_start(&self) -> (Option<String>, Option<String>) {
        let current = &self.current().slug;
        if !self.usage.only_paid(current) {
            return (Some(current.clone()), None);
        }
        let to = self.account_with_usage(current);
        let notice = self.go_on_as(&format!("{} has only paid extra usage left", self.account_name(current)), &to);
        (to.map(|to| to.slug), Some(notice))
    }

    /// For a question before Claude is asked on `slug`: that it costs extra, if it does.
    pub(crate) fn paid_note(&self, slug: &str) -> String {
        if !self.usage.only_paid(slug) {
            return String::new();
        }
        format!("\n\n{} has only paid extra usage left, so this costs extra.", self.account_name(slug))
    }

    /// Why another account is chosen, or that none is.
    fn go_on_as(&self, why: &str, to: &Option<Elsewhere>) -> String {
        let Some(to) = to else {
            return format!("{why}, and no other account has included usage left. Choose an account.");
        };
        let name = self.account_name(&to.slug);
        let unread = if to.known { String::new() } else { format!(" How much {name} has left is not known.") };
        format!("{why}. Continue as {name}.{unread}")
    }

    /// The handover dialog for `tab`, with the other account chosen, or none when there is none.
    fn ask_elsewhere(&mut self, tab: u64, to: &Option<Elsewhere>) {
        let out = self.tabs.get(tab).and_then(|t| t.account.as_deref()).map(|a| self.account_name(a));
        let why = format!("{} is out of usage", out.unwrap_or_default());
        self.ask_tab_compact(tab, to.as_ref().map(|to| to.slug.as_str()));
        let Some(Dialog::Compact(mut dialog)) = self.dialog.take_if(|d| matches!(d, Dialog::Compact(_))) else {
            return;
        };
        if to.is_none() {
            dialog.choose_no_account(self);
        }
        self.dialog = Some(Dialog::Compact(dialog));
        self.compact_notice(self.go_on_as(&why, to));
    }

    /// A handover of `session` is due while its account is out of usage. True when it was dealt
    /// with here: the dialog opened, or the handover waits.
    pub(super) fn due_out_of_usage(&mut self, tab: u64, session: &str, automatic: bool) -> bool {
        if !self.tab_out_of_usage(tab) {
            return false;
        }
        let Some(account) = self.tabs.get(tab).and_then(|t| t.account.clone()) else { return false };
        let to = self.account_with_usage(&account);
        // Asking is still right where the user is asked anyway; by itself nothing can run now.
        if to.is_none() && automatic {
            self.auto_wait_blocked(tab, session, NOWHERE);
            return true;
        }
        let covered = !self.nothing_over();
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        if covered {
            // Read again at the next poll, as a handover that asks first does.
            t.auto.stamp = None;
            return true;
        }
        (t.auto.blocked, t.auto.chat_off, t.auto.background) = (None, None, None);
        t.auto.done = Some(session.to_owned());
        let decided = t.auto.decided.take().filter(|d| d.session.eq_ignore_ascii_case(session));
        let set = t.auto.effective_point(self.config.compact.auto_point);
        if let Source::Real(roots) = &self.source {
            const HOW: &str = "automatic, out of usage, asks first";
            if let Some(dir) = crate::rollover_hook::state_dir(roots) {
                crate::rollover_hook::forget(&dir, session);
            }
            if let Some(decided) = &decided {
                log_decided(roots, HOW, decided, set);
            } else if let Some(&i) = self.by_id.get(session) {
                let cli_dir = claude_switch_core::account(&self.config, &account).ok().map(|a| a.cli_dir.clone());
                log_handover(roots, HOW, &self.sessions[i], cli_dir.as_deref(), set);
            }
        }
        self.go_elsewhere(tab, session, &to);
        true
    }

    /// Opens the dialog and watches the tab again once its context has grown: the user may close
    /// the dialog and go on here after the reset.
    fn go_elsewhere(&mut self, tab: u64, session: &str, to: &Option<Elsewhere>) {
        if let Some(t) = self.tabs.get_mut(tab) {
            t.auto.note = None;
        }
        self.auto_retry(tab, session);
        self.auto_hold_until_grown(tab, session);
        self.ask_elsewhere(tab, to);
    }

    /// "Hand over" on the idle offer of a tab whose account is out of usage. True when it was
    /// dealt with here.
    pub(super) fn idle_out_of_usage(&mut self, now: Instant, tab: u64, offer: (&str, i64)) -> bool {
        if !self.tab_out_of_usage(tab) {
            return false;
        }
        let to = self.tabs.get(tab).and_then(|t| t.account.clone()).and_then(|a| self.account_with_usage(&a));
        if to.is_some() {
            if let Some(t) = self.tabs.get_mut(tab) {
                t.auto.idle_dismissed = Some((offer.0.to_owned(), offer.1));
            }
            self.ask_elsewhere(tab, &to);
        } else {
            self.toast(format!("Cannot start handover yet: {NOWHERE}."), now);
        }
        true
    }

    /// A background writer may finish after the tab changed sessions.
    /// Remember the refusal against the account the writer actually used.
    pub(super) fn remember_writer_limit(&mut self, account: &str, why: &str) -> bool {
        let Some((_, said)) = why.split_once(WRITER_FAILED).filter(|(_, said)| limit::is_account_limit_text(said))
        else {
            return false;
        };
        let clock = now_ms();
        let resets =
            limit::reset_from_text(said, Some((clock / 1000) as i64), &crate::view::chat::limit_wait::offset_at);
        self.usage.refused(account, clock, resets);
        true
    }

    /// A summary failed. Remember a usage refusal and open the account dialog
    /// only for a handover which is actually due.
    pub(super) fn failed_out_of_usage(&mut self, tab: u64, session: &str, why: &str) -> bool {
        let Some(account) = self.tabs.get(tab).and_then(|t| t.account.clone()) else { return false };
        if !self.remember_writer_limit(&account, why) {
            return false;
        }
        if let Some(t) = self.tabs.get_mut(tab) {
            t.handover_card = None;
        }
        self.auto_retry(tab, session);
        self.due_out_of_usage(tab, session, true)
    }
}

#[cfg(test)]
mod tests;
