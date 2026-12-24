//! Where the window's data comes from: the core over the real folders of this computer, or the
//! made-up data of `--demo` ([`crate::demo`]). Every call the window makes into the core goes
//! through here, so the demo doesn't touch personal files. Its session-view fixture uses only temp.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use claude_switch_core::grouping::{Project, projects_for_scan};
use claude_switch_core::sessions::{self, ScanCache, Stamp, TailCheck};
use claude_switch_core::share::{self, ShareState};
use claude_switch_core::{
    Account, AccountStatus, App, Config, Launch, Refusal, Roots, Running, Session, accounts, config, launch, running,
};

use crate::demo;
use crate::list::grouping::RelatedIndex;

/// The real computer, or the demo.
#[derive(Clone, Debug)]
pub enum Source {
    Real(Roots),
    Demo,
}

/// What one full scan finds.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub sessions: Vec<Session>,
    pub running: Vec<Running>,
    pub statuses: Vec<(String, AccountStatus)>,
    pub launch_profiles: Vec<(PathBuf, accounts::LaunchProfile)>,
    pub known_logins: accounts::KnownLogins,
    pub projects: HashMap<String, Project>,
    pub transcript_stamps: HashMap<String, Stamp>,
    pub transcript_tails: HashMap<String, TailCheck>,
    pub related: Arc<RelatedIndex>,
    /// The scan could not read some folder it found: a session missing from it may still exist.
    pub partial: bool,
    /// Lowercase session ids seen at more than one distinct physical path before deduplication.
    pub ambiguous_ids: HashSet<String>,
    pub hidden_duplicates: Option<crate::duplicates::HiddenRows>,
    /// Native session ids whose `.lock` sidecar is currently held by a writer, with the owner hint.
    pub native_locked: HashMap<String, String>,
}

impl Scan {
    pub fn with_related(mut self) -> Self {
        self.related = Arc::new(RelatedIndex::new(&self.sessions, &self.projects));
        self
    }
}

pub struct ActivityScan {
    pub running: Vec<Running>,
    pub updates: Vec<ActivityUpdate>,
    /// Native session ids whose `.lock` sidecar is currently held by a writer, with the owner hint.
    pub native_locked: HashMap<String, String>,
    /// The process list, when the poll was asked to read it (`AppState::wants_processes`).
    pub processes: Option<crate::resume_tabs::process::Snapshot>,
}

pub struct ActivityUpdate {
    pub id: String,
    pub file: PathBuf,
    pub previous: Stamp,
    pub stamp: Stamp,
    pub prompt: String,
    pub ended: bool,
    pub code_mode: Option<bool>,
    pub owner: Option<Option<String>>,
    pub tail_check: TailCheck,
}

impl Source {
    /// The real folders; `None` in the demo.
    pub fn roots(&self) -> Option<&claude_switch_core::Roots> {
        match self {
            Source::Real(roots) => Some(roots),
            Source::Demo => None,
        }
    }

    pub fn is_demo(&self) -> bool {
        matches!(self, Source::Demo)
    }

    pub fn load_config(&self) -> (Config, bool) {
        match self {
            Source::Real(roots) => config::load_checked(roots),
            Source::Demo => (demo::config(), false),
        }
    }

    pub fn save_config(&self, baseline: &Config, c: &Config) -> Result<Config, Refusal> {
        match self {
            Source::Real(roots) => config::save_changes(roots, baseline, c),
            Source::Demo => Ok(c.clone()),
        }
    }

    /// The file's settings with the edits made since a save was sent carried over, and what
    /// another window's change kept out of them ([`config::carry_edits`]).
    pub fn carry_config_edits(
        &self,
        file: &Config,
        last: &Config,
        sent: &Config,
        now: &Config,
    ) -> (Config, Option<Refusal>) {
        match self {
            Source::Real(roots) => config::carry_edits(roots, file, last, sent, now),
            Source::Demo => (now.clone(), None),
        }
    }

    /// Sessions, running sessions and the accounts' login states. Runs on a worker thread.
    pub fn scan(&self, c: &Config, cache: &mut ScanCache) -> Scan {
        match self {
            Source::Real(roots) => {
                // Records Claude Code left behind when its process ended: they count as not running
                // anyway, and would otherwise collect.
                running::remove_ended(roots, c);
                let sessions = cache.scan(roots, c);
                claude_switch_core::duplicates::hidden::recover_removing(roots, c);
                let hidden_duplicates =
                    Some(claude_switch_core::duplicates::hidden::list(roots, c).map_err(|e| e.to_string()));
                let projects = projects_for_scan(sessions.iter().map(|s| s.cwd.as_path()));
                let transcript_stamps =
                    sessions.iter().filter_map(|s| Some((s.id.clone(), cache.transcript_stamp(&s.file)?))).collect();
                let transcript_tails = sessions
                    .iter()
                    .filter_map(|s| Some((s.id.clone(), cache.transcript_tail_check(&s.file)?)))
                    .collect();
                let mut statuses = Vec::with_capacity(c.accounts.len());
                let mut launch_profiles = Vec::new();
                let mut known_logins = accounts::KnownLogins::load(roots);
                let mut logins_changed = false;
                for a in &c.accounts {
                    if let Some(profile) = accounts::read_launch_profile(roots, a) {
                        logins_changed |= known_logins.remember_status(&a.slug, &profile.status);
                        statuses.push((a.slug.clone(), profile.status.clone()));
                        launch_profiles.push((accounts::claude_json(roots, a), profile));
                    }
                }
                let live_uuids: HashSet<&str> = statuses
                    .iter()
                    .filter(|(_, s)| s.cli_logged_in)
                    .filter_map(|(_, s)| s.account_uuid.as_deref())
                    .collect();
                let wanted_uuids: HashSet<&str> = sessions
                    .iter()
                    .filter_map(|s| s.owner_uuid.as_deref())
                    .filter(|u| !live_uuids.contains(u))
                    .collect();
                logins_changed |= known_logins.learn_from_backups(roots, &c.accounts, &wanted_uuids);
                if logins_changed {
                    let _ = known_logins.save(roots);
                }
                let native_locked: HashMap<String, String> = sessions
                    .iter()
                    .filter(|s| s.is_native())
                    .filter_map(|s| {
                        claude_switch_core::native_lock::lock_owner(&s.file).map(|owner| (s.id.clone(), owner))
                    })
                    .collect();
                Scan {
                    partial: cache.partial(),
                    ambiguous_ids: cache.ambiguous_ids().clone(),
                    sessions,
                    projects,
                    transcript_stamps,
                    transcript_tails,
                    running: running::scan(roots, c),
                    statuses,
                    launch_profiles,
                    known_logins,
                    hidden_duplicates,
                    native_locked,
                    ..Scan::default()
                }
                .with_related()
            }
            Source::Demo => demo::scan(c),
        }
    }

    pub fn running(&self, c: &Config) -> Vec<Running> {
        match self {
            Source::Real(roots) => running::scan(roots, c),
            Source::Demo => demo::running(),
        }
    }

    /// [`Source::running`] without waiting for a record being written (`running::scan_checked_now`),
    /// for a first look on the window's thread.
    pub fn running_now(&self, c: &Config) -> Vec<Running> {
        match self {
            Source::Real(roots) => running::scan_checked_now(roots, c).0,
            Source::Demo => demo::running(),
        }
    }

    #[cfg(test)]
    pub fn activity(
        &self,
        c: &Config,
        files: HashMap<String, (PathBuf, Stamp, Option<TailCheck>)>,
        watch: HashSet<String>,
        processes: bool,
    ) -> ActivityScan {
        self.activity_with_native(c, files, watch, Vec::new(), processes)
    }

    pub fn activity_with_native(
        &self,
        c: &Config,
        mut files: HashMap<String, (PathBuf, Stamp, Option<TailCheck>)>,
        mut watch: HashSet<String>,
        native_files: Vec<(String, PathBuf)>,
        processes: bool,
    ) -> ActivityScan {
        // Read before the records: a record names a process that ran when the list was read.
        let processes = processes.then(crate::resume_tabs::process::Snapshot::now);
        let running = self.running(c);
        let mut updates = Vec::new();
        let mut native_locked = HashMap::new();
        if !self.is_demo() {
            for (id, file) in native_files {
                if let Some(owner) = claude_switch_core::native_lock::lock_owner(&file) {
                    watch.insert(id.clone());
                    native_locked.insert(id, owner);
                }
            }
            watch.extend(running.iter().map(|r| r.session_id.clone()));
            for id in watch {
                let Some((file, previous, previous_tail)) = files.remove(&id) else { continue };
                if let Some(a) = sessions::changed_row_activity_full(&file, previous, previous_tail) {
                    updates.push(ActivityUpdate {
                        id,
                        file,
                        previous,
                        stamp: a.stamp,
                        prompt: a.prompt,
                        ended: a.ended,
                        code_mode: a.code_mode,
                        owner: a.owner,
                        tail_check: a.tail_check,
                    });
                }
            }
        }
        ActivityScan { running, updates, native_locked, processes }
    }

    pub fn last_account(&self, c: &Config, s: &Session) -> Option<String> {
        match self {
            Source::Real(roots) => launch::last_account(roots, c, s),
            Source::Demo => Some(demo::last_account(s)),
        }
    }

    pub fn carry_warning(&self, c: &Config, s: &Session, account: &str) -> Option<String> {
        match self {
            Source::Real(roots) => launch::carry_warning(roots, c, s, account),
            Source::Demo => demo::carry_warning(s, account),
        }
    }

    #[allow(clippy::too_many_arguments)] // Mirrors the core resume preparation.
    pub fn resume_checked(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        app: App,
        run: &[Running],
        moved: bool,
        check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => {
                launch::resume_checked_without_sync(roots, c, s, account, app, run, moved, check_login)
            }
            Source::Demo => demo::resume(s, account, app, run),
        }
    }

    pub fn fork_checked(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        new_id: &str,
        check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::fork_checked_without_sync(roots, c, s, account, new_id, check_login),
            Source::Demo => Ok(demo::fork(s, account)),
        }
    }

    /// What resumes a branch of `s` under `new_id` once its transcript copy is written
    /// (`claude_switch_core::branch`; the demo has no transcripts to copy).
    pub fn branch_checked(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        new_id: &str,
        check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::branch_checked_without_sync(roots, c, s, account, new_id, check_login),
            Source::Demo => Ok(demo::branch(new_id, account)),
        }
    }

    pub fn new_session(&self, c: &Config, account: &str, app: App, cwd: &std::path::Path) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::new_session_without_sync(roots, c, account, app, cwd),
            Source::Demo => Ok(demo::launch(account, "New session")),
        }
    }

    pub fn login(&self, c: &Config, account: &str) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::login_without_sync(roots, c, account),
            Source::Demo => Ok(demo::launch(account, "Sign in")),
        }
    }

    pub fn open_desktop(&self, c: &Config, account: &str) -> Result<Launch, Refusal> {
        match self {
            Source::Real(_) => launch::open_desktop(c, account),
            Source::Demo => Ok(demo::launch(account, "Desktop")),
        }
    }

    pub fn reserve(
        &self,
        config: &Config,
        session_id: &str,
        account: &str,
    ) -> Result<Option<launch::Reservation>, Refusal> {
        match self {
            Source::Real(roots) => launch::reserve(roots, config, session_id, account).map(Some),
            Source::Demo => Ok(None),
        }
    }

    /// [`Source::reserve`] for the window's thread: refuses as unverified rather than wait for a
    /// record being written (`launch::reserve_now`).
    pub fn reserve_now(
        &self,
        config: &Config,
        session_id: &str,
        account: &str,
    ) -> Result<Option<launch::Reservation>, Refusal> {
        match self {
            Source::Real(roots) => launch::reserve_now(roots, config, session_id, account).map(Some),
            Source::Demo => Ok(None),
        }
    }

    pub fn share_status(&self, a: &Account) -> Vec<ShareState> {
        match self {
            Source::Real(roots) => share::status(roots, a),
            Source::Demo => demo::share_status(a),
        }
    }

    /// Brings the sharing accounts' Claude Code settings in line (`settings_sync`).
    pub fn settings_sync(&self, c: &Config) -> Result<claude_switch_core::settings_sync::Report, Refusal> {
        match self {
            Source::Real(roots) => claude_switch_core::settings_sync::sync(roots, c, &c.settings_share),
            Source::Demo => Ok(Default::default()),
        }
    }

    /// A Claude Code setting as the master account has it (`settings_sync::get`).
    pub fn claude_setting(
        &self,
        c: &Config,
        s: claude_switch_core::settings_sync::Setting,
    ) -> Option<serde_json::Value> {
        match self {
            Source::Real(roots) => claude_switch_core::settings_sync::get(roots, c, s),
            Source::Demo => None,
        }
    }

    /// Saves a Claude Code setting in the master account and shares it (`settings_sync::set`).
    pub fn set_claude_setting(
        &self,
        c: &Config,
        s: claude_switch_core::settings_sync::Setting,
        value: Option<serde_json::Value>,
    ) -> Result<claude_switch_core::settings_sync::Saved, Refusal> {
        match self {
            Source::Real(roots) => claude_switch_core::settings_sync::set(roots, c, s, value),
            Source::Demo => Ok(Default::default()),
        }
    }

    pub fn share_apply(&self, a: &Account) -> Result<Vec<ShareState>, Refusal> {
        match self {
            Source::Real(roots) => share::apply(roots, a),
            Source::Demo => Ok(demo::share_status(a)),
        }
    }

    /// Adds an account; with `share` false it is kept separate (no links, no settings sync).
    pub fn add_account(&self, c: &mut Config, name: &str, share: bool) -> Result<Account, Refusal> {
        match self {
            Source::Real(roots) => accounts::add_sharing(roots, c, name, share),
            Source::Demo => demo::add_account(c, name).inspect(|a| {
                if !share {
                    c.settings_share.set_separate(&a.slug, true);
                }
            }),
        }
    }

    pub fn rename(&self, c: &mut Config, slug: &str, name: &str) -> Result<(), Refusal> {
        match self {
            Source::Real(_) => accounts::rename(c, slug, name),
            Source::Demo => demo::rename(c, slug, name),
        }
    }

    pub fn remove(&self, c: &mut Config, slug: &str) -> Result<(), Refusal> {
        match self {
            Source::Real(_) => accounts::remove(c, slug),
            Source::Demo => demo::remove(c, slug),
        }
    }

    /// Starts what a launch says ([`crate::run::run`]); the demo starts nothing.
    pub fn run(&self, l: &Launch) -> io::Result<()> {
        match self {
            Source::Real(_) => crate::run::run(l),
            Source::Demo => Ok(()),
        }
    }

    /// The folder a new session starts in when nothing is selected.
    pub fn home(&self) -> PathBuf {
        match self {
            Source::Real(roots) => roots.home.clone(),
            Source::Demo => crate::demo::home(),
        }
    }

    /// The window's own settings file; none in the demo, which writes nothing.
    pub fn window_file(&self) -> Option<PathBuf> {
        match self {
            Source::Real(roots) => Some(roots.config_file().with_file_name("window.ini")),
            Source::Demo => None,
        }
    }
}
