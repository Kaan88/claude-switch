//! The Claude Code version each tab runs: Claude Code writes it into its record of the running
//! session (`<config folder>/sessions/<pid>.json`, `"version"`), which `running::scan` already
//! reads together with the session id (`Running::version`). Taking it from that record avoids
//! re-reading the file or caching by pid alone, which would credit another session's version to
//! the wrong tab if the system reused a process id. A tab that runs a version newer than the
//! newest one the compatibility check passed (Claude Code updated itself, or was updated by hand)
//! is said once per version: Chat may misread its screens. With the start-up update off, any
//! version the check has not passed is said instead, once per version across starts (remembered
//! in `claude-code-ok.json`).

use mdshared_app::update::Version;

use crate::state::AppState;
use crate::tabs::Tab;

/// Versions already warned of in this run.
#[derive(Default)]
pub struct Seen {
    warned: Vec<Version>,
}

impl AppState {
    /// Warns of any tab whose running-session record names a version newer than the newest
    /// checked one (or, with the start-up update off, one that has not passed the check).
    pub fn cc_note_versions(&mut self) {
        if self.source.is_demo() {
            return;
        }
        self.cc_warn_newer();
    }

    /// Says once per version that a tab runs one newer than the newest checked version (with the
    /// start-up update off: one the check has not passed).
    pub(super) fn cc_warn_newer(&mut self) {
        if !self.config.updates.claude_code {
            let mut tabs: Vec<Version> = self.tabs.list.iter().filter_map(|tab| self.cc_tab_version(tab)).collect();
            tabs.sort();
            tabs.dedup();
            for v in tabs {
                self.cc_say_unchecked(&v);
            }
            return;
        }
        let Some(newest) = self.cc_update.newest().cloned() else { return };
        let tabs: Vec<Version> = self
            .tabs
            .list
            .iter()
            .filter_map(|tab| self.cc_tab_version(tab))
            .filter(|v| *v > newest && !self.cc_update.seen.warned.contains(v))
            .collect();
        let Some(newer) = tabs.into_iter().max() else { return };
        self.cc_update.seen.warned.push(newer.clone());
        self.cc_notice(
            super::Notice::Warn,
            "A tab runs an unchecked Claude Code",
            format!(
                "A tab runs Claude Code {newer}, newer than {newest}, the newest version the compatibility check \
                 passed: Chat may misread its screens. Settings › Claude tabs › Updates can switch Claude Code's own \
                 updates off."
            ),
        );
    }

    /// With the start-up update off: says once per version, across starts and windows, that
    /// `version` has not passed the compatibility check, so Switch's screens were not checked
    /// against it. Nothing is blocked. Not while the start's lookup still reads (it rewrites the
    /// remembered file; its end says it), nor while no list is known (whether it passed is not
    /// known then). True when it was said now.
    pub(crate) fn cc_say_unchecked(&mut self, version: &Version) -> bool {
        let cc = &self.cc_update;
        let known = !cc.checked.passed.is_empty() || !cc.checked.withdrawn.is_empty();
        if self.config.updates.claude_code || cc.kept.is_some() || !known || cc.checked.passed.contains(version) {
            return false;
        }
        if cc.seen.warned.contains(version) {
            return false;
        }
        self.cc_update.seen.warned.push(version.clone());
        if let Some(path) = self.cc_update.remembered_path.clone() {
            let mut already_said = false;
            let _ = super::list::Remembered::update_locked(&path, |remembered| {
                if remembered.unchecked_said.contains(version) {
                    already_said = true;
                    return false;
                }
                remembered.unchecked_said.push(version.clone());
                true
            });
            if already_said {
                return false;
            }
        }
        let why = if self.cc_update.checked.withdrawn.contains(version) {
            "was withdrawn from the versions the compatibility check passed"
        } else {
            "has not passed the compatibility check"
        };
        self.cc_notice(
            super::Notice::Warn,
            "Claude Code not checked with Switch",
            format!(
                "Claude Code {version} {why}, so Switch's screens were not checked against it: Chat may misread \
                 them. Nothing is blocked: the update to the newest tested version is off in Settings › \
                 Claude tabs › Updates. This is said once for this version."
            ),
        );
        true
    }

    /// The version a tab's process runs, from the running-session record already read by the scan.
    pub fn cc_tab_version(&self, tab: &Tab) -> Option<Version> {
        let id = tab.resume_id.as_deref()?;
        let running = self.running.iter().find(|r| r.session_id == id && r.app == claude_switch_core::App::Cli)?;
        Version::parse(running.version.as_deref()?).ok()
    }

    /// The tab tip's line for its version: "Claude Code 2.1.333", and when it is newer than the
    /// newest checked version, that it is.
    pub fn cc_tab_version_tip(&self, tab: &Tab) -> Option<String> {
        let version = self.cc_tab_version(tab)?;
        Some(match self.cc_update.newest() {
            Some(newest) if version > *newest => format!("Claude Code {version}, newer than the checked {newest}"),
            _ => format!("Claude Code {version}"),
        })
    }

    /// The versions the open tabs run, most first: "2.1.333 ×3 · 2.1.334".
    pub fn cc_tab_versions_line(&self) -> Option<String> {
        let mut counts: Vec<(Version, usize)> = Vec::new();
        for v in self.tabs.list.iter().filter_map(|tab| self.cc_tab_version(tab)) {
            match counts.iter_mut().find(|(c, _)| *c == v) {
                Some((_, n)) => *n += 1,
                None => counts.push((v, 1)),
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        let parts: Vec<String> =
            counts.iter().map(|(v, n)| if *n > 1 { format!("{v} ×{n}") } else { v.to_string() }).collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}
