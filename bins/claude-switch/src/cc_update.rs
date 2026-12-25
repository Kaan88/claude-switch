//! Claude Code updated at Switch's start to the newest version the compatibility check passed,
//! before any tab opens (docs/DESIGN.md, "Claude Code updates at the start").
//!
//! The lookup starts with the window, while the sessions are read: the passed versions from the
//! configured base address (at most [`LOOKUP_LIMIT`]; an answer from the last three hours is used
//! without asking when there is nothing to install) and the installed version. Until it ends,
//! reopening the tabs and New session wait: a click meanwhile is queued and carried out after,
//! and a bar where the tabs appear says so with the seconds left. A newer passed version, while
//! no Claude Code of the native install runs anywhere, is installed with `claude install
//! <version>` in a progress window with "Skip this time"; then the tabs open. Any failure opens
//! them on the installed version and says why once. Switch never puts a program in place by
//! itself: a missing one is offered back (a notice's button), a broken one is only said.
//! Switch checks its own version first (`switch_update`).
//!
//! With the start-up update off (Settings › Claude Code › Updates) nothing is installed and
//! nothing waits: the same lookup runs in the background, only to know the installed version and
//! the passed ones, and a version the check has not passed is said once (remembered between
//! starts); nothing is blocked.
//!
//! With "Run the tabs on Switch's own copy" on (`own`), the install goes into Switch's own folder
//! instead, and the tabs run that copy; the system's Claude Code is left alone.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mdshared_app::job::Job;
use mdshared_app::update::Version;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::infobar::{InfoBar, Severity};

use crate::dialogs::{Dialog, Draw};
use crate::state::AppState;

mod install;
mod list;
mod lookup;
pub mod own;
mod signature;
#[cfg(test)]
mod tests;
mod versions;
mod workers;

pub use install::Outcome;
pub(crate) use workers::is_bridge;

/// How long the lookup may take; it covers only the lookup, not the version or the download.
pub const LOOKUP_LIMIT: Duration = Duration::from_secs(5);
/// The dialog's button: an id of its own, so neither Enter (OK) nor Escape (Cancel) skips.
const SKIP: u32 = 77;
/// The info bar's button that puts a missing program back (below the handover retries' ids).
pub const PUT_BACK: u32 = 0x4600_0001;
/// The info bar's button that copies the install line.
pub const COPY_INSTALL: u32 = 0x4600_0002;
/// The line that installs Claude Code (PowerShell on Windows, a shell elsewhere).
pub const INSTALL_LINE: &str = install::REINSTALL;

fn lookup_guard(version_limit: Duration, checks_hash: bool) -> Duration {
    let hash_limit = if checks_hash { own::HASH_LIMIT } else { Duration::ZERO };
    // The first list request runs beside the private check. Leave room to confirm a cached list
    // after the probe and for the worker to report its result.
    hash_limit + version_limit + LOOKUP_LIMIT + Duration::from_secs(1)
}

/// A notice of the update, shown in the info bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Note,
    Warn,
}

/// One notice waiting to be shown, with its button if it has one.
#[derive(Clone, Debug)]
struct Waiting {
    kind: Notice,
    title: String,
    text: String,
    action: Option<(u32, String)>,
}

/// What opens once the check has ended, asked for while it ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queued {
    Restore,
    NewSession,
}

/// Where the program, the list and the running check come from: the real ones, or a test's.
#[derive(Clone)]
pub struct Seams {
    /// The `claude.exe` first on the PATH.
    pub program: Option<PathBuf>,
    pub fetch: lookup::Fetch,
    pub running: install::Running,
    /// The remembered answer's file.
    pub remembered: Option<PathBuf>,
    /// The native install's program and kept versions (`lookup::Ask`).
    pub native: Option<PathBuf>,
    pub versions: Option<PathBuf>,
    /// `--version`'s limit.
    pub version_limit: Duration,
    /// Switch's own copy, with the source of its release bytes.
    pub own: Option<OwnSeam>,
}

/// Switch's own copy, for the start's check and its install.
#[derive(Clone)]
pub struct OwnSeam {
    pub target: own::Own,
    pub download: own::Download,
}

impl Seams {
    fn production(roots: &claude_switch_core::Roots, own_copy: bool) -> Seams {
        if own_copy {
            let target = own::Own::at(roots);
            let versions = target.versions();
            return Seams {
                program: None,
                fetch: lookup::fetch(),
                running: Arc::new(move || install::native_running(Vec::new(), versions.clone())),
                remembered: Some(roots.config_file().with_file_name("claude-code-ok.json")),
                native: None,
                versions: None,
                version_limit: lookup::VERSION_LIMIT,
                own: Some(OwnSeam { target, download: Arc::new(own::download) }),
            };
        }
        let local = roots.home.join(".local");
        let native = local.join("bin").join(install::PROGRAM);
        let program = crate::compact_runner::on_path("claude");
        let versions = local.join("share").join("claude").join("versions");
        let programs: Vec<PathBuf> = program.iter().cloned().chain([native.clone()]).collect();
        let for_running = versions.clone();
        Seams {
            program,
            fetch: lookup::fetch(),
            running: Arc::new(move || install::native_running(programs.clone(), for_running.clone())),
            remembered: Some(roots.config_file().with_file_name("claude-code-ok.json")),
            native: Some(native),
            versions: Some(versions),
            version_limit: lookup::VERSION_LIMIT,
            own: None,
        }
    }
}

struct Attempt {
    prefs: claude_switch_core::config::UpdatePrefs,
    seams: Seams,
    private: Option<Result<own::Snapshot, String>>,
    permit: Arc<Mutex<bool>>,
}

struct PutBack {
    job: Job<Result<Version, String>>,
    prefs: claude_switch_core::config::UpdatePrefs,
    permit: Arc<Mutex<bool>>,
}

impl Attempt {
    fn matches(&self, now: &claude_switch_core::config::UpdatePrefs) -> bool {
        same_update_settings(&self.prefs, now)
    }

    fn allowed(&self) -> std::sync::MutexGuard<'_, bool> {
        self.permit.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn same_update_settings(
    before: &claude_switch_core::config::UpdatePrefs,
    now: &claude_switch_core::config::UpdatePrefs,
) -> bool {
    before.own_copy == now.own_copy && before.claude_code == now.claude_code && before.base == now.base
}

fn saved_settings_current(
    saved: Option<&(claude_switch_core::Roots, claude_switch_core::config::UpdatePrefs)>,
) -> bool {
    saved.is_none_or(|(roots, expected)| {
        let (saved, damaged) = claude_switch_core::config::load_checked(roots);
        !damaged && same_update_settings(expected, &saved.updates)
    })
}

#[derive(Default)]
enum Phase {
    /// Nothing holds the tabs back.
    #[default]
    Idle,
    Looking {
        job: Job<lookup::Answer>,
        started: Instant,
        /// Once the list is known, the installed version may still be read.
        listed: bool,
        /// Overall backstop once the list is known, including private hashing when applicable.
        guard: Duration,
        /// Set when the window gives up: the lookup then writes nothing.
        cancel: Arc<AtomicBool>,
    },
    /// A version to install while a dialog is open: it starts once the dialog closes. `from`:
    /// the version installed (`None`: Switch's own copy is not there yet).
    Ready { version: Version, from: Option<Version>, base: String },
    Installing {
        job: Job<Outcome>,
        version: Version,
        from: Option<Version>,
        started: Instant,
        shared: Arc<install::Shared>,
        skipping: bool,
    },
}

#[derive(Default)]
pub struct CcUpdate {
    phase: Phase,
    queued: Vec<Queued>,
    seams: Option<Seams>,
    attempt: Option<Attempt>,
    /// The compatibility results known from the configured source, including earlier withdrawals.
    checked: list::List,
    /// The address `checked` belongs to, and the file it is remembered in (read again before a
    /// version is refused, since another window may have looked it up since).
    checked_base: String,
    remembered_path: Option<PathBuf>,
    /// The list an installer or put-back job actually used for its final check.
    rechecked: Option<(String, std::sync::mpsc::Receiver<list::List>)>,
    /// The installed version as read at the start, or after an install.
    pub installed: Option<Version>,
    /// The program the version was read from, and an install goes to, with its file's stamp then.
    program: Option<PathBuf>,
    stamp: Option<list::Stamp>,
    /// When the passed versions were read (ms since 1970).
    pub checked_ms: Option<u64>,
    /// The passed versions were looked up at this start (false: remembered from an earlier one).
    pub looked_up: bool,
    /// What the start's check came to, for Settings (a line).
    pub outcome: Option<String>,
    /// Settings' address as typed, until Save (`dialogs::settings::cc_updates`).
    pub typed_base: Option<String>,
    /// The version each tab's process runs, and the versions warned of (`versions`).
    seen: versions::Seen,
    /// The second the bar last showed, so a wake redraws it only when it changes.
    shown_seconds: Option<u64>,
    /// New session was asked for while the check ran: it opens once the tabs have opened and
    /// nothing is over the window (the restore's questions answered).
    new_session_after: bool,
    /// Notices waiting for the one shown to be closed, so none hides another unread.
    notices: VecDeque<Waiting>,
    /// The missing program that may be put back (the notice's button), and the put-back running.
    missing: Option<lookup::Missing>,
    putting_back: Option<PutBack>,
    /// Housekeeping deferred until this startup's install has finished.
    release_cleanup: Option<own::Own>,
    /// The start-up update off: the lookup that only reads, holding nothing back.
    kept: Option<Job<lookup::Answer>>,
    /// This start's check is of Switch's own copy (`own`), not of the system's Claude Code.
    pub own: bool,
}

impl CcUpdate {
    /// True while reopening tabs and New session wait.
    pub fn holds(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// True while the installer (with the checks right before and after it) or the put-back of a
    /// kept version changes the program: a tab started now would run `claude.exe` under it.
    /// Handover requests from another process wait for this alone (not for the lookup, nor for a
    /// dialog the install waits on), so they rarely outlast the caller's wait.
    /// The lookup at the start still runs.
    pub(crate) fn looking(&self) -> bool {
        matches!(self.phase, Phase::Looking { .. })
    }

    pub fn changes_program(&self) -> bool {
        matches!(self.phase, Phase::Installing { .. }) || self.putting_back.is_some()
    }

    /// The newest version the check passed, as far as known.
    /// The address the known list belongs to.
    pub(crate) fn checked_base(&self) -> &str {
        &self.checked_base
    }

    pub fn newest(&self) -> Option<&Version> {
        self.checked.passed.iter().max()
    }

    /// The initialize reply names the process this tab actually started. `keep`: the start-up
    /// update is off in the settings as they are now (`!config.updates.claude_code`).
    pub(crate) fn json_refusal(&self, reported: Option<&str>, keep: bool) -> Option<String> {
        let reopen = "Choose “Through the terminal” in Settings › Claude tabs › Chat and reopen the session.";
        let Some((word, version)) = reported
            .and_then(|s| s.split_whitespace().next())
            .and_then(|word| Version::parse(word).ok().map(|v| (word, v)))
        else {
            return Some(format!("Claude Code did not report a valid version for JSON mode. {reopen}"));
        };
        // The start-up update off: by the owner's wish nothing is refused; a version the check
        // has not passed (or withdrew) is said once instead (`cc_say_unchecked`).
        if keep {
            return None;
        }
        let withdrawn = || Some(format!("Claude Code {version} was withdrawn from the checked list. {reopen}"));
        if self.checked.withdrawn.contains(&version) {
            return withdrawn();
        }
        // Check the remembered list on disk before any positive decision: another window may have
        // recorded a withdrawal since this window read it, and a withdrawal in either list is final.
        let again =
            self.remembered_path.as_deref().and_then(list::Remembered::read).map(|c| c.known_for(&self.checked_base));
        if again.as_ref().is_some_and(|list| list.withdrawn.contains(&version)) {
            return withdrawn();
        }
        if self.checked.passed.contains(&version)
            || claude_switch_stream::caps::RECORDED.contains(&word)
            || again.as_ref().is_some_and(|list| list.passed.contains(&version))
        {
            return None;
        }
        Some(format!("JSON mode has not been checked with Claude Code {version} yet. {reopen}"))
    }

    /// For tests: the program, list and running check to use instead of the real ones.
    #[cfg(test)]
    pub fn with_seams(seams: Seams) -> CcUpdate {
        CcUpdate { seams: Some(seams), ..Default::default() }
    }
}

impl AppState {
    /// [`CcUpdate::json_refusal`] with the start-up update setting as it is now.
    #[cfg(test)]
    pub(crate) fn cc_json_refusal(&self, reported: Option<&str>) -> Option<String> {
        self.cc_update.json_refusal(reported, !self.config.updates.claude_code)
    }

    pub(crate) fn updates_hold_start(&self) -> bool {
        self.switch_update.holds_start() || self.cc_update.holds()
    }

    /// The seams in force: a test's, or the real ones (none in the demo).
    fn cc_seams(&self) -> Option<Seams> {
        match (&self.cc_update.seams, &self.source) {
            (Some(seams), _) => Some(seams.clone()),
            (None, crate::source::Source::Real(roots)) => Some(Seams::production(roots, self.config.updates.own_copy)),
            (None, crate::source::Source::Demo) => None,
        }
    }

    /// Read local compatibility results even in windows that skip the updater. Also whenever the
    /// configured address changes (Settings, or another window's save merged in `save_config`),
    /// so JSON tabs never trust another address's list.
    pub(crate) fn cc_read_checked(&mut self) {
        let path = match (&self.cc_update.seams, &self.source) {
            (Some(seams), _) => seams.remembered.clone(),
            (None, crate::source::Source::Real(roots)) => {
                Some(roots.config_file().with_file_name("claude-code-ok.json"))
            }
            _ => None,
        };
        let base = self.config.updates.base.clone();
        self.cc_update.checked = match path.as_deref().and_then(list::Remembered::read) {
            Some(cache) => cache.known_for(&base),
            None if self.cc_update.checked_base == base => std::mem::take(&mut self.cc_update.checked),
            None => list::List::default(),
        };
        self.cc_update.checked_base = base;
        self.cc_update.remembered_path = path;
        self.cc_sync_own_checked();
    }

    pub(crate) fn cc_own_checked(&self) -> own::CheckedContext {
        own::CheckedContext {
            base: self.cc_update.checked_base.clone(),
            remembered: self.cc_update.remembered_path.clone(),
            withdrawn: self.cc_update.checked.withdrawn.clone(),
        }
    }

    fn cc_sync_own_checked(&self) {
        own::set_checked(self.cc_own_checked());
    }

    /// Starts the lookup, at the window's start. Not in the demo or a second window. With the
    /// start-up update off it only reads, in the background: nothing waits for it.
    pub fn start_cc_update(&mut self, now: Instant) {
        self.cc_read_checked();
        if self.restore.second_window {
            return;
        }
        let Some(seams) = self.cc_seams() else { return };
        self.cc_update.release_cleanup = self.source.roots().map(own::Own::at);
        self.cc_update.own = seams.own.is_some();
        if self.cc_update.own && own::platform().is_none() {
            self.cc_update.outcome = Some(own::UNSUPPORTED.into());
            self.cc_clean_releases();
            return;
        }
        let install = self.config.updates.claude_code;
        let cancel = Arc::new(AtomicBool::new(false));
        let ask = lookup::Ask {
            base: self.config.updates.base.clone(),
            remembered: seams.remembered.clone(),
            program: if seams.own.is_some() { None } else { seams.program.clone() },
            own: seams.own.as_ref().map(|own| own.target.clone()),
            own_version: None,
            native: seams.native.clone(),
            versions: seams.versions.clone(),
            fetch: seams.fetch.clone(),
            running: seams.running.clone(),
            now_ms: claude_switch_core::usage::now_ms(),
            limit: LOOKUP_LIMIT,
            version_limit: seams.version_limit,
            cancel: cancel.clone(),
            install,
        };
        let guard = lookup_guard(seams.version_limit, seams.own.is_some());
        let wake = self.wake_fn();
        self.cc_update.attempt = Some(Attempt {
            prefs: self.config.updates.clone(),
            seams,
            private: None,
            permit: Arc::new(Mutex::new(true)),
        });
        let job = Job::start(wake, move |_, progress| lookup::run(&ask, || progress.report(1, 1)));
        if !install {
            self.cc_clean_releases();
            // Read only, nothing held: the tabs open on the installed version at once.
            match job {
                Ok(job) => self.cc_update.kept = Some(job),
                Err(e) => self.cc_update.outcome = Some(format!("Not looked up: the lookup could not start ({e}).")),
            }
            return;
        }
        match job {
            Ok(job) => self.cc_update.phase = Phase::Looking { job, started: now, listed: false, guard, cancel },
            Err(e) => {
                self.cc_clean_releases();
                self.cc_told(format!("the lookup could not start ({e})"));
            }
        }
    }

    fn cc_clean_releases(&mut self) {
        if let Some(target) = self.cc_update.release_cleanup.take() {
            let _ = std::thread::Builder::new()
                .name("claude-release-cleanup".into())
                .spawn(move || target.cleanup_at_start());
        }
    }

    pub(crate) fn cc_update_settings_changed(&mut self) {
        if let Some(restore) = &self.cc_update.putting_back
            && !same_update_settings(&restore.prefs, &self.config.updates)
        {
            *restore.permit.lock().unwrap_or_else(|e| e.into_inner()) = false;
            restore.job.cancel();
        }
        let Some(attempt) = &self.cc_update.attempt else { return };
        if attempt.matches(&self.config.updates) {
            return;
        }
        *attempt.allowed() = false;
        match &mut self.cc_update.phase {
            Phase::Looking { cancel, .. } => cancel.store(true, Ordering::Relaxed),
            Phase::Installing { job, skipping, .. } => {
                job.cancel();
                *skipping = true;
            }
            _ => {}
        }
    }

    /// Asks for `what` once the check has ended; true when it was queued (the caller does
    /// nothing now).
    pub fn cc_update_queue(&mut self, what: Queued) -> bool {
        if !self.updates_hold_start() {
            return false;
        }
        if !self.cc_update.queued.contains(&what) {
            self.cc_update.queued.push(what);
        }
        true
    }

    /// A finished lookup, install or put-back (on a wake); true when something changed.
    pub fn take_cc_update(&mut self, now: Instant) -> bool {
        self.cc_update_settings_changed();
        if let Some(result) = self.cc_update.putting_back.as_ref().and_then(|restore| restore.job.take()) {
            self.cc_update.putting_back = None;
            self.cc_put_back_done(result);
            return true;
        }
        if let Some(answer) = self.cc_update.kept.as_ref().and_then(Job::take) {
            self.cc_update.kept = None;
            if self.cc_update.attempt.take().is_some_and(|attempt| *attempt.allowed()) {
                self.cc_kept(answer);
            }
            return true;
        }
        match &self.cc_update.phase {
            Phase::Looking { job, .. } => match job.take() {
                Some(answer) => {
                    self.cc_answer(answer, now);
                    true
                }
                None => false,
            },
            Phase::Installing { job, .. } => match job.take() {
                Some(outcome) => {
                    self.cc_installed(outcome, now);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    /// The time limits and the bar's seconds (on a timer); true when the window should redraw.
    pub fn cc_update_tick(&mut self, now: Instant) -> bool {
        let mut changed = self.take_cc_update(now);
        match &mut self.cc_update.phase {
            Phase::Looking { job, started, listed, guard, cancel } => {
                *listed |= job.progress() == (1, 1);
                let waited = now.saturating_duration_since(*started);
                let gave_up = if !*listed && waited >= LOOKUP_LIMIT {
                    let base = self.config.updates.base.clone();
                    Some(format!("{base} did not answer within {} seconds", LOOKUP_LIMIT.as_secs()))
                } else if *listed && waited >= *guard {
                    Some("the installed Claude Code could not be checked in time".to_owned())
                } else {
                    None
                };
                if let Some(why) = gave_up {
                    cancel.store(true, Ordering::Relaxed);
                    self.cc_update.phase = Phase::Idle;
                    self.cc_told(why);
                    self.cc_release(now);
                    return true;
                }
            }
            Phase::Ready { .. } if self.dialog.is_none() => {
                let Phase::Ready { version, from, base } = std::mem::take(&mut self.cc_update.phase) else {
                    unreachable!()
                };
                self.cc_install(version, from, base, now);
                return true;
            }
            _ => {}
        }
        changed |= self.cc_after_check(now);
        let seconds = self.cc_bar_seconds(now);
        if seconds != self.cc_update.shown_seconds {
            self.cc_update.shown_seconds = seconds;
            changed = true;
        }
        changed || matches!(self.cc_update.phase, Phase::Installing { .. })
    }

    /// When [`AppState::cc_update_tick`] wants to run next.
    pub fn cc_update_deadline(&self, now: Instant) -> Option<Instant> {
        match &self.cc_update.phase {
            // A notice waits only for the info bar to be free (its closing shows the next one
            // at once, `cc_info_closed`); a New session asked for waits for the window.
            Phase::Idle if !self.cc_update.notices.is_empty() && self.info.is_none() => Some(now),
            Phase::Idle => None,
            Phase::Looking { started, .. } | Phase::Installing { started, .. } => {
                // The next whole second since the start, for the countdown and the elapsed time.
                let n = now.saturating_duration_since(*started).as_secs() + 1;
                Some(*started + Duration::from_secs(n))
            }
            Phase::Ready { .. } => Some(now + Duration::from_millis(250)),
        }
    }

    /// The info bar was closed: the next notice of the update, if one waits.
    pub(crate) fn cc_info_closed(&mut self, now: Instant) {
        self.cc_after_check(now);
    }

    /// After an input event or a finished job: a New session asked for during the check opens
    /// once what was over the window has closed (a dialog closes only on such an event, so
    /// nothing polls for it). Nothing but a flag is looked at when none waits.
    pub(crate) fn cc_after_event(&mut self, now: Instant) -> bool {
        // A version probe can finish while Settings or another dialog is open.
        let restored = self.continue_paused_restore(now);
        // The welcome of a first start comes before a New session asked for meanwhile.
        restored | (self.welcome_on_first_start() || (self.cc_update.new_session_after && self.cc_after_check(now)))
    }

    fn cc_bar_seconds(&self, now: Instant) -> Option<u64> {
        match &self.cc_update.phase {
            Phase::Looking { started, .. } | Phase::Installing { started, .. } => {
                Some(now.saturating_duration_since(*started).as_secs())
            }
            _ => None,
        }
    }

    fn cc_answer(&mut self, answer: lookup::Answer, now: Instant) {
        self.cc_update.phase = Phase::Idle;
        if self.cc_update.attempt.as_ref().is_some_and(|attempt| !*attempt.allowed()) {
            return self.cc_settings_cancelled(now);
        }
        if answer.cancelled {
            return self.cc_release(now);
        }
        if self.config.updates.base == answer.base {
            self.cc_update.checked = answer.known.clone();
            self.cc_update.checked_base = answer.base.clone();
            self.cc_sync_own_checked();
        }
        if let Some(attempt) = &mut self.cc_update.attempt {
            attempt.private = answer.private.clone();
        }
        self.cc_update.checked_ms = answer.checked_ms;
        self.cc_update.looked_up = answer.looked_up;
        self.cc_update.installed = answer.installed.as_ref().ok().cloned();
        self.cc_update.program = answer.program.clone();
        self.cc_update.stamp = answer.stamp.clone();
        if answer.hash_timed_out {
            self.cc_update.outcome = Some(own::HASH_TIMEOUT.into());
            self.cc_notice(Notice::Warn, "Claude Code verification timed out", own::HASH_TIMEOUT.into());
            return self.cc_release(now);
        }
        // A missing or broken private copy is installed again from the newest passed version.
        if self.cc_update.own {
            let installed = answer.installed.as_ref().ok().cloned();
            let passed = match answer.passed {
                Ok(passed) => passed,
                Err(why) => return self.cc_fail(why, now),
            };
            let due = match &installed {
                Some(v) => list::to_install(&passed, v),
                None => passed.iter().max().cloned(),
            };
            let Some(version) = due else {
                self.cc_update.outcome = Some(match (&installed, passed.iter().max()) {
                    (None, _) => {
                        format!("Switch's copy is unavailable: no checked version counts now. {}", own::REINSTALL)
                    }
                    (Some(_), None) => "No checked version counts now.".to_owned(),
                    (Some(v), Some(newest)) if v > newest => {
                        format!("Switch's copy is newer than the newest checked, {newest}.")
                    }
                    (Some(_), Some(_)) => "Switch's copy is the newest checked.".to_owned(),
                });
                return self.cc_release(now);
            };
            if let Some(v) = &installed
                && !answer.busy.is_empty()
            {
                return self.cc_busy(&version, Some(v), &answer.busy, now);
            }
            return self.cc_install(version, installed, answer.base, now);
        }
        // What concerns the program itself is said whatever the list came to.
        let said = self.cc_program_notices(&answer);
        let installed = match answer.installed {
            Ok(v) => v,
            Err(_) if said => return self.cc_release(now),
            Err(why) if why == lookup::NOT_FOUND => return self.cc_not_found(now),
            Err(why) => return self.cc_fail(format!("its version could not be read: {why}"), now),
        };
        let passed = match answer.passed {
            Ok(passed) => passed,
            Err(why) => return self.cc_fail(why, now),
        };
        let Some(version) = list::to_install(&passed, &installed) else {
            let newest = passed.iter().max().map_or_else(String::new, ToString::to_string);
            self.cc_update.outcome = Some(if passed.is_empty() {
                "No checked version counts now.".to_owned()
            } else if installed > *passed.iter().max().unwrap_or(&installed) {
                format!("Newer than the newest checked, {newest}.")
            } else {
                "The installed one is the newest checked.".to_owned()
            });
            return self.cc_release(now);
        };
        if let Some(program) = &answer.not_native {
            self.cc_update.outcome = Some("Not updated: not the native install.".to_owned());
            if answer.tell_not_native {
                self.cc_notice(
                    Notice::Warn,
                    "Claude Code is not updated by Switch",
                    format!(
                        "The {name} first on the PATH ({}) is not Claude Code's native install \
                         (~/.local/bin/{name}), so Switch does not install {version} into it. This is said once.",
                        program.display(),
                        name = install::PROGRAM,
                    ),
                );
            }
            return self.cc_release(now);
        }
        if !answer.busy.is_empty() {
            return self.cc_busy(&version, Some(&installed), &answer.busy, now);
        }
        self.cc_install(version, Some(installed), answer.base, now);
    }

    fn cc_launch_status(&self, from: Option<&Version>) -> String {
        match from {
            Some(v) if self.cc_update.own => format!("The tabs run Switch's copy of {v}."),
            Some(v) => format!("The tabs run {v}."),
            None if self.cc_update.own => {
                format!("Claude tabs cannot start without Switch's checked copy. {}", own::REINSTALL)
            }
            None => "The tabs use the installed Claude Code.".to_owned(),
        }
    }

    /// What concerns the program itself, whatever the list came to: missing, or its version not
    /// read. True when one was found (said now, or before).
    fn cc_program_notices(&mut self, answer: &lookup::Answer) -> bool {
        let mut said = false;
        if let Some(missing) = &answer.missing {
            self.cc_missing(missing.clone());
            said = true;
        }
        if let Some((why, tell)) = &answer.unreadable {
            if *tell {
                self.cc_notice(
                    Notice::Warn,
                    "Claude Code does not answer",
                    format!(
                        "Claude Code's version could not be read ({why}); nothing was changed. If Claude Code \
                         does not start, reinstall it: {}, run {}. This is said once.",
                        install::IN_SHELL,
                        install::REINSTALL
                    ),
                );
            }
            self.cc_update.outcome = Some("Not updated: its version could not be read.".to_owned());
            said = true;
        }
        said
    }

    /// The read-only lookup (the start-up update off) ended: what it found is kept for
    /// Settings, the tabs' tips and JSON mode, and a version the check has not passed is said
    /// once. Nothing is installed, and a failure to read the list is said in Settings only.
    fn cc_kept(&mut self, answer: lookup::Answer) {
        if self.config.updates.base == answer.base {
            self.cc_update.checked = answer.known.clone();
            self.cc_update.checked_base = answer.base.clone();
            self.cc_sync_own_checked();
        }
        self.cc_update.checked_ms = answer.checked_ms;
        self.cc_update.looked_up = answer.looked_up;
        self.cc_update.installed = answer.installed.as_ref().ok().cloned();
        self.cc_update.program = answer.program.clone();
        self.cc_update.stamp = answer.stamp.clone();
        if answer.hash_timed_out {
            self.cc_update.outcome = Some(own::HASH_TIMEOUT.into());
            return;
        }
        if self.cc_update.own && answer.installed.is_err() {
            self.cc_update.outcome = Some(format!("Switch's copy is missing or broken. {}", own::REINSTALL));
            return self.cc_warn_newer();
        }
        if self.cc_program_notices(&answer) {
            return;
        }
        match &answer.installed {
            Ok(v) => {
                let passed = self.cc_update.checked.passed.contains(v);
                self.cc_update.outcome = Some(match &answer.passed {
                    _ if passed => format!("Kept {v}, a version the check passed; not updated at the start."),
                    Ok(_) => format!("Kept {v}, not checked with this Switch; not updated at the start."),
                    Err(why) => format!("Kept {v}, not updated at the start; the checked versions: {why}."),
                });
                let v = v.clone();
                self.cc_say_unchecked(&v);
            }
            Err(why) if why == lookup::NOT_FOUND => {
                self.cc_update.outcome = Some("Claude Code was not found.".to_owned());
                self.cc_not_found_notice();
            }
            Err(_) => self.cc_update.outcome = Some("Its version could not be read.".to_owned()),
        }
        self.cc_warn_newer();
    }

    /// The native program is missing: said with what can be put back (a button), or only how to
    /// reinstall.
    fn cc_missing(&mut self, missing: lookup::Missing) {
        let reinstall = format!("To reinstall Claude Code instead, {} run: {}", install::IN_SHELL, install::REINSTALL);
        let at = missing.native.display().to_string();
        self.cc_update.outcome = Some("Not updated: its program is missing.".to_owned());
        match &missing.offer {
            Some(v) => {
                let text = format!(
                    "Claude Code's program ({at}) is missing. Its installer still keeps {v}, a version the \
                     compatibility check passed; Switch can put it back. {reinstall}"
                );
                let label = format!("Put back Claude Code {v}");
                self.cc_notice_with(Notice::Warn, "Claude Code is missing", text, Some((PUT_BACK, label)));
                self.cc_update.missing = Some(missing);
            }
            None => {
                let text = format!(
                    "Claude Code's program ({at}) is missing, and its installer keeps no version the \
                     compatibility check passes now. {reinstall}"
                );
                self.cc_notice(Notice::Warn, "Claude Code is missing", text);
            }
        }
    }

    /// Use the installer's final check for JSON tabs too, even if saving the cache failed.
    fn cc_counting(
        &mut self,
        base: String,
        fetch: lookup::Fetch,
        remembered: Option<PathBuf>,
        version: &Version,
    ) -> install::Counting {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.cc_update.rechecked = Some((base.clone(), receiver));
        let target = self.source.roots().map(|roots| {
            workers::Target::new(roots, &self.config.accounts, version.to_string())
                .with_native(&self.config.native_agent.mcp)
        });
        lookup::counting(base, fetch, remembered, self.cc_update.checked.withdrawn.clone(), sender, target)
    }

    fn cc_take_recheck(&mut self) {
        if let Some((base, receiver)) = self.cc_update.rechecked.take()
            && base == self.config.updates.base
            && let Ok(list) = receiver.try_recv()
        {
            self.cc_update.checked = list;
        }
    }

    /// "Put back Claude Code <v>" in the notice: on a job, after checking nothing runs.
    pub fn cc_put_back(&mut self) {
        self.info = None;
        if self.config.updates.own_copy {
            return;
        }
        let (Some(missing), None) = (self.cc_update.missing.clone(), &self.cc_update.putting_back) else { return };
        let (Some(version), Some(seams)) = (missing.offer.clone(), self.cc_seams()) else { return };
        let running = seams.running;
        // At the click, the list is read again: a version withdrawn since is not put back.
        let counting = self.cc_counting(self.config.updates.base.clone(), seams.fetch, seams.remembered, &version);
        let prefs = self.config.updates.clone();
        let permit = Arc::new(Mutex::new(true));
        let worker_permit = permit.clone();
        let saved = self.source.roots().cloned().map(|roots| (roots, prefs.clone()));
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            let settings_current = || !cancel.cancelled() && saved_settings_current(saved.as_ref());
            install::put_back(
                &missing.native,
                &missing.versions,
                &version,
                &running,
                &counting,
                (&worker_permit, &settings_current),
            )
        });
        match job {
            Ok(job) => self.cc_update.putting_back = Some(PutBack { job, prefs, permit }),
            Err(e) => {
                self.cc_notice(Notice::Warn, "Claude Code was not put back", format!("It could not start ({e})."))
            }
        }
    }

    fn cc_put_back_done(&mut self, result: Result<Version, String>) {
        self.cc_take_recheck();
        match result {
            Ok(v) => {
                self.cc_update.missing = None;
                self.cc_update.installed = Some(v.clone());
                self.cc_notice(
                    Notice::Note,
                    "Claude Code is back",
                    format!("Claude Code {v} is in place again. Tabs that could not start can be opened again."),
                );
            }
            Err(why) => self.cc_notice(
                Notice::Warn,
                "Claude Code was not put back",
                format!(
                    "Claude Code was not put back: {why}. To reinstall it, {} run: {}",
                    install::IN_SHELL,
                    install::REINSTALL
                ),
            ),
        }
    }

    /// Claude Code runs: nothing is installed, the notice says so and the tabs open.
    fn cc_busy(&mut self, version: &Version, installed: Option<&Version>, busy: &[String], now: Instant) {
        let launch_status = self.cc_launch_status(installed);
        let text = format!(
            "Claude Code {version} passed the compatibility check but was not installed: Claude Code runs \
             ({}). {launch_status} Switch retries at startup.",
            busy.join(", ")
        );
        self.cc_update.outcome = Some(format!("{version} waits: Claude Code was running."));
        self.cc_notice(Notice::Warn, "Claude Code was not updated", text);
        self.cc_release(now);
    }

    fn cc_install(&mut self, version: Version, from: Option<Version>, base: String, now: Instant) {
        let Some(attempt) = &self.cc_update.attempt else { return };
        if !attempt.matches(&self.config.updates) || !*attempt.allowed() {
            return self.cc_settings_cancelled(now);
        }
        if self.dialog.is_some() {
            self.cc_update.phase = Phase::Ready { version, from, base };
            return;
        }
        let seams = attempt.seams.clone();
        let permit = attempt.permit.clone();
        let saved = self.source.roots().cloned().map(|roots| (roots, attempt.prefs.clone()));
        let (program, own) = match (seams.own, attempt.private.clone()) {
            (Some(own), Some(Ok(before))) => (
                self.cc_update.program.clone().unwrap_or_default(),
                Some(install::OwnPlan {
                    target: own.target,
                    before,
                    good_current: from.is_some(),
                    download: own.download,
                }),
            ),
            (Some(_), Some(Err(why))) => return self.cc_fail(format!("Switch's copy could not be read ({why})"), now),
            (Some(_), None) => return self.cc_fail("the private install target could not be checked".into(), now),
            (None, _) => match self.cc_update.program.clone() {
                Some(program) => (program, None),
                None => return self.cc_not_found(now),
            },
        };
        let shared = Arc::new(install::Shared::default());
        // The installer looks at the running processes itself, right before it starts.
        let plan = install::Plan {
            program,
            version: version.clone(),
            running: seams.running,
            counting: self.cc_counting(base, seams.fetch, seams.remembered, &version),
            stamp: self.cc_update.stamp.clone(),
            own,
            permit,
            settings_current: Arc::new(move || saved_settings_current(saved.as_ref())),
        };
        let theirs = shared.clone();
        let job = Job::start(self.wake_fn(), move |cancel, progress| install::run(&plan, cancel, progress, &theirs));
        match job {
            Ok(job) => {
                self.cc_update.phase = Phase::Installing { job, version, from, started: now, shared, skipping: false };
                self.dialog = Some(Dialog::CcUpdate);
            }
            Err(e) => self.cc_fail(format!("the installer could not start ({e})"), now),
        }
    }

    fn cc_installed(&mut self, outcome: Outcome, now: Instant) {
        let Phase::Installing { version, from, .. } = std::mem::take(&mut self.cc_update.phase) else { return };
        if matches!(self.dialog, Some(Dialog::CcUpdate)) {
            self.dialog = None;
        }
        self.cc_take_recheck();
        let launch_status = self.cc_launch_status(from.as_ref());
        match outcome {
            Outcome::Installed(v) => {
                self.cc_update.installed = Some(v.clone());
                let (outcome, text) = match (&from, self.cc_update.own) {
                    (Some(from), false) => (
                        format!("Updated from {from} at this start."),
                        format!("Claude Code {v} is installed (was {from}): the compatibility check passed it."),
                    ),
                    (Some(from), true) => (
                        format!("Switch's copy updated from {from} at this start."),
                        format!(
                            "Switch's copy of Claude Code is now {v} (was {from}): the compatibility check passed \
                             it. The system's Claude Code was left alone."
                        ),
                    ),
                    (None, _) => (
                        "Switch's copy installed at this start.".to_owned(),
                        format!(
                            "Switch's copy of Claude Code {v} is installed in its settings folder: the compatibility \
                             check passed it. The tabs run it from now on; the system's Claude Code was left alone."
                        ),
                    ),
                };
                self.cc_update.outcome = Some(outcome);
                self.cc_notice(Notice::Note, "Claude Code updated", text);
            }
            Outcome::Busy(busy) => {
                if matches!(self.dialog, Some(Dialog::CcUpdate)) {
                    self.dialog = None;
                }
                return self.cc_busy(&version, from.as_ref(), &busy, now);
            }
            Outcome::Skipped if self.cc_update.attempt.as_ref().is_some_and(|attempt| !*attempt.allowed()) => {
                return self.cc_settings_cancelled(now);
            }
            Outcome::Skipped => {
                self.cc_update.outcome = Some(format!("{version} was skipped at this start."));
                self.toast(format!("Claude Code {version} was skipped. {launch_status}"), now);
            }
            Outcome::Failed(why) => {
                self.cc_update.outcome = Some(format!("{version} could not be installed."));
                self.cc_notice(
                    Notice::Warn,
                    "Claude Code was not updated",
                    format!("Claude Code {version} could not be installed: {why}. {launch_status}"),
                );
            }
        }
        self.cc_release(now);
    }

    /// The lookup or install failed: said once, then the tabs open on the installed version.
    fn cc_fail(&mut self, why: String, now: Instant) {
        self.cc_update.phase = Phase::Idle;
        self.cc_told(why);
        self.cc_release(now);
    }

    /// No native `claude.exe` anywhere: said with the install line and a Copy button.
    fn cc_not_found(&mut self, now: Instant) {
        self.cc_update.phase = Phase::Idle;
        self.cc_update.outcome = Some("Claude Code was not found.".to_owned());
        self.cc_not_found_notice();
        self.cc_release(now);
    }

    fn cc_not_found_notice(&mut self) {
        self.cc_notice_with(
            Notice::Warn,
            "Claude Code was not found",
            if cfg!(windows) {
                format!(
                    "Switch found no claude.exe. A copy installed with npm or a batch file does not count. To install it, in PowerShell run: {}",
                    install::REINSTALL
                )
            } else {
                format!("Switch found no claude program. To install it, in a terminal run: {}", install::REINSTALL)
            },
            Some((COPY_INSTALL, "Copy the install line".to_owned())),
        );
    }

    /// The Copy button of the "not found" notice.
    pub fn cc_copy_install(&mut self) {
        mdshared_ui::platform::set_clipboard_text(install::REINSTALL);
        self.toast("Copied".into(), Instant::now());
    }

    fn cc_told(&mut self, why: String) {
        let launch_status = self.cc_launch_status(self.cc_update.installed.as_ref());
        self.cc_update.outcome = Some("Not updated at this start: see its notice.".to_owned());
        self.cc_notice(
            Notice::Warn,
            "Claude Code was not updated",
            format!("Claude Code was not updated: {why}. {launch_status}"),
        );
    }

    fn cc_settings_cancelled(&mut self, now: Instant) {
        self.cc_update.phase = Phase::Idle;
        self.cc_update.outcome = Some("Not updated: the update settings changed.".into());
        self.cc_release(now);
    }

    /// The check has ended: the tabs open (by themselves, or as Reopen asked meanwhile), then a
    /// New session asked meanwhile opens over them.
    pub(crate) fn cc_release(&mut self, now: Instant) {
        self.cc_clean_releases();
        if self.cc_update.kept.is_none() {
            self.cc_update.attempt = None;
        }
        self.cc_update.shown_seconds = None;
        self.cc_warn_newer();
        let queued = std::mem::take(&mut self.cc_update.queued);
        if !self.restore_tabs_if_always(now) && queued.contains(&Queued::Restore) {
            self.begin_tab_restore(now);
        }
        self.cc_update.new_session_after |= queued.contains(&Queued::NewSession);
        self.cc_after_check(now);
    }

    /// What waits for the check's end and for the window: a notice once the one shown is closed,
    /// and New session once the tabs have opened and nothing is over the window. True when
    /// something was shown.
    fn cc_after_check(&mut self, now: Instant) -> bool {
        let mut shown = false;
        if self.info.is_none()
            && let Some(waiting) = self.cc_update.notices.pop_front()
        {
            self.cc_show(waiting);
            shown = true;
        }
        if !self.cc_update.new_session_after || self.updates_hold_start() {
            return shown;
        }
        // Tabs first: the ones that reopen by themselves go now if they can.
        self.restore_tabs_if_always(now);
        if self.restore.restoring() || !self.nothing_over() || self.picture_overlay() {
            return shown;
        }
        self.cc_update.new_session_after = false;
        self.ask_new_session();
        true
    }

    /// A notice of the update: shown now, or after the one shown is closed.
    pub(crate) fn cc_notice(&mut self, kind: Notice, title: &str, text: String) {
        self.cc_notice_with(kind, title, text, None);
    }

    pub(crate) fn cc_notice_with(&mut self, kind: Notice, title: &str, text: String, action: Option<(u32, String)>) {
        let waiting = Waiting { kind, title: title.to_owned(), text, action };
        if self.info.is_some() || !self.cc_update.notices.is_empty() {
            self.cc_update.notices.push_back(waiting);
        } else {
            self.cc_show(waiting);
        }
    }

    fn cc_show(&mut self, waiting: Waiting) {
        let severity = match waiting.kind {
            Notice::Note => Severity::Info,
            Notice::Warn => Severity::Warning,
        };
        let mut bar = InfoBar::new(severity, waiting.title, waiting.text).closable(true);
        if let Some((id, label)) = waiting.action {
            bar = bar.action(id, label);
        }
        self.info = Some(bar);
    }

    /// "Skip this time" in the progress window.
    pub fn cc_update_click(&mut self, id: u32) {
        if id == SKIP
            && let Phase::Installing { job, skipping, shared, .. } = &mut self.cc_update.phase
            && let Some(attempt) = &self.cc_update.attempt
        {
            let _permission = attempt.allowed();
            if !shared.writing.load(Ordering::Relaxed) {
                job.cancel();
                *skipping = true;
            }
        }
        self.dialog = Some(Dialog::CcUpdate);
    }

    /// The bar where the tabs appear while the check holds them; the top below it.
    pub fn draw_cc_update_bar(&mut self, p: &mut Painter, top: f32, w: f32, now: Instant) -> f32 {
        let Some(text) = self.cc_update_bar_text(now) else { return top };
        let pal = *self.pal();
        let r = Rect::new(0.0, top, w, 32.0);
        p.fill(r, pal.bar);
        p.fill(Rect::new(r.x, r.bottom() - p.px(), r.w, p.px()), pal.line);
        p.text(Face::Ui, 12.5, 14.0, r.cy(), &text, pal.muted, (w - 28.0).max(0.0));
        r.bottom()
    }

    fn cc_update_bar_text(&self, now: Instant) -> Option<String> {
        let update = match &self.cc_update.phase {
            _ if self.switch_update.holds_start() => Some("Checking for a Claude Switch update…".into()),
            Phase::Looking { started, .. } => {
                let left = LOOKUP_LIMIT.as_secs().saturating_sub(now.saturating_duration_since(*started).as_secs());
                Some(format!(
                    "Checking for a checked Claude Code update… {}",
                    if left > 0 { format!("{left} s") } else { "…".into() }
                ))
            }
            Phase::Ready { version, .. }
                if self
                    .cc_update
                    .attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.matches(&self.config.updates) && *attempt.allowed()) =>
            {
                Some(format!("Claude Code {version} passed the check and is installed once this dialog closes."))
            }
            Phase::Ready { .. } => None,
            _ => return None,
        };
        let waiting = match (
            self.cc_update.queued.contains(&Queued::Restore) || self.restore_waits_for_check(),
            self.cc_update.queued.contains(&Queued::NewSession),
        ) {
            (true, true) => "Your tabs and New session open",
            (true, false) => "Your tabs open",
            (false, true) => "New session opens",
            (false, false) => return update,
        };
        Some(match update {
            Some(update) => format!("{update} {waiting} after it."),
            None => format!("{waiting} after this dialog closes."),
        })
    }

    /// Tabs reopen by themselves (Always) once the check ends.
    fn restore_waits_for_check(&self) -> bool {
        (self.win_file.restore_tabs == crate::winfile::RestoreTabs::Always || self.restore.after_update)
            && self.restore.has_pending()
    }
}

/// The progress window of the install.
pub fn draw_dialog(
    cc: &CcUpdate,
    d: &mut Draw<'_>,
    p: &mut Painter,
    anim: &mut mdshared_ui::anim::Animator,
    now: Instant,
    (w, h): (f32, f32),
) -> bool {
    use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};
    let Phase::Installing { version, from, started, shared, skipping, .. } = &cc.phase else { return false };
    let writing = shared.writing.load(Ordering::Relaxed);
    let card = dialog_card(480.0, 210.0 + DIALOG_FOOTER, w, h);
    let footer = d.card(p, card);
    d.title(p, card, "Updating Claude Code");
    let x = card.x + DIALOG_PAD;
    let tw = card.w - 2.0 * DIALOG_PAD;
    let now_text = match (from, cc.own) {
        (Some(from), false) => format!("now {from}"),
        (Some(from), true) => format!("into Switch's own copy, now {from}"),
        (None, _) => "into Switch's own copy, for the first time".to_owned(),
    };
    let text = format!(
        "Installing Claude Code {version} ({now_text}), the newest version the compatibility check passed. \
         It is a download of about 400 MB; the tabs open when it is done."
    );
    let pal = d.pal;
    let th = p.paragraph_height_wrapped(Face::Ui, 13.0, tw, &text, Wrap::Words);
    p.paragraph_wrapped(Face::Ui, 13.0, x, card.y + 58.0, tw, &text, pal.text, Wrap::Words);
    let bar = Rect::new(x, card.y + 70.0 + th, tw, 4.0);
    mdshared_ui::slider::draw_progress_indeterminate(p, &pal, anim, "cc-update", bar);
    let elapsed = now.saturating_duration_since(*started).as_secs();
    let said = shared.line.lock().map(|l| l.clone()).unwrap_or_default();
    let status = if *skipping && !writing {
        "Cancelling the update…".to_owned()
    } else if writing {
        format!("{}:{:02} · Replacing Claude Code; this step cannot be skipped.", elapsed / 60, elapsed % 60)
    } else if said.is_empty() {
        format!("{}:{:02}", elapsed / 60, elapsed % 60)
    } else {
        format!("{}:{:02} · {said}", elapsed / 60, elapsed % 60)
    };
    p.text(Face::Ui, 12.0, x, bar.bottom() + 20.0, &status, pal.muted, tw);
    if !*skipping && !writing {
        d.footer(p, footer, &[("Skip this time", false, SKIP)]);
    }
    true
}
