//! The Claude Code version each tab runs: Claude Code writes it into its record of the running
//! session (`<config folder>/sessions/<pid>.json`, `"version"`), read once per process. A tab that
//! runs a version newer than the newest one the compatibility check passed (Claude Code updated
//! itself, or was updated by hand) is said once per version: Chat may misread its screens. With
//! the start-up update off, any version the check has not passed is said instead, once per
//! version across starts (remembered in `claude-code-ok.json`).

use std::collections::HashMap;
use std::path::Path;

use mdshared_app::update::Version;

use crate::state::AppState;
use crate::tabs::Tab;

/// The version in a running session's record, if it names one.
pub fn session_version(cli_dir: &Path, pid: u32) -> Option<Version> {
    let file = cli_dir.join("sessions").join(format!("{pid}.json"));
    let bytes = claude_switch_core::read_bounded(&file, 256 * 1024).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    Version::parse(v.get("version")?.as_str()?).ok()
}

/// How many times a process's record is read before its version is taken as unknown: Claude Code
/// writes the record a moment after it starts, so a first read may find none.
const READS: u8 = 5;

/// What was read, by process (the version, or none yet with the reads made), and the versions
/// already warned of.
#[derive(Default)]
pub struct Seen {
    by_pid: HashMap<u32, (Option<Version>, u8)>,
    warned: Vec<Version>,
}

impl AppState {
    /// The running CLI process of a tab, with its account's config folder.
    fn cc_tab_process(&self, tab: &Tab) -> Option<(u32, std::path::PathBuf)> {
        let id = tab.resume_id.as_deref()?;
        let running = self.running.iter().find(|r| r.session_id == id && r.app == claude_switch_core::App::Cli)?;
        let account = claude_switch_core::account(&self.config, &running.account).ok()?;
        Some((running.pid, account.cli_dir.clone()))
    }

    /// Reads the version of each tab's process not read yet (at each look at the running
    /// sessions; a record not written yet is read again, up to [`READS`] times), forgets
    /// processes that ended, and warns of a version newer than the newest checked one.
    pub fn cc_note_versions(&mut self) {
        if self.source.is_demo() {
            return;
        }
        let processes: Vec<(u32, std::path::PathBuf)> =
            self.tabs.list.iter().filter_map(|tab| self.cc_tab_process(tab)).collect();
        let seen = &mut self.cc_update.seen;
        seen.by_pid.retain(|pid, _| self.running.iter().any(|r| r.pid == *pid));
        for (pid, cli_dir) in processes {
            let entry = seen.by_pid.entry(pid).or_insert((None, 0));
            if entry.0.is_none() && entry.1 < READS {
                *entry = (session_version(&cli_dir, pid), entry.1 + 1);
            }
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
                 passed: Chat may misread its screens. Settings › Claude Code › Updates can switch Claude Code's own \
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
            let mut remembered = super::list::Remembered::read(&path).unwrap_or_default();
            if remembered.unchecked_said.contains(version) {
                return false;
            }
            remembered.unchecked_said.push(version.clone());
            let _ = remembered.write(&path);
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
                 Claude Code › Updates. This is said once for this version."
            ),
        );
        true
    }

    /// The version a tab's process runs, when read.
    pub fn cc_tab_version(&self, tab: &Tab) -> Option<Version> {
        let id = tab.resume_id.as_deref()?;
        let pid = self.running.iter().find(|r| r.session_id == id)?.pid;
        self.cc_update.seen.by_pid.get(&pid).and_then(|(v, _)| v.clone())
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

#[cfg(test)]
impl Seen {
    pub fn put(&mut self, pid: u32, version: Option<Version>) {
        self.by_pid.insert(pid, (version, 1));
    }
}
