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
    pub status_stamps: HashMap<String, Stamp>,
    pub projects: HashMap<String, Project>,
    pub transcript_stamps: HashMap<String, Stamp>,
    pub transcript_tails: HashMap<String, TailCheck>,
    pub related: Arc<RelatedIndex>,
    /// The scan could not read some folder it found: a session missing from it may still exist.
    pub partial: bool,
    /// Lowercase session ids seen at more than one distinct physical path before deduplication.
    pub ambiguous_ids: HashSet<String>,
    pub hidden_duplicates: Option<crate::duplicates::HiddenRows>,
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

    /// The file's settings with the edits made since a failed save carried over
    /// ([`config::carry_edits`]).
    pub fn carry_config_edits(&self, file: &Config, sent: &Config, now: &Config) -> Config {
        match self {
            Source::Real(roots) => config::carry_edits(roots, file, sent, now),
            Source::Demo => now.clone(),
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
                let mut status_stamps = HashMap::new();
                for a in &c.accounts {
                    let (status, stamp) = accounts::status_with_stamp(roots, a);
                    statuses.push((a.slug.clone(), status));
                    if let Some(stamp) = stamp {
                        status_stamps.insert(a.slug.clone(), stamp);
                    }
                }
                Scan {
                    partial: cache.partial(),
                    ambiguous_ids: cache.ambiguous_ids().clone(),
                    sessions,
                    projects,
                    transcript_stamps,
                    transcript_tails,
                    running: running::scan(roots, c),
                    statuses,
                    status_stamps,
                    hidden_duplicates,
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

    pub fn activity(
        &self,
        c: &Config,
        mut files: HashMap<String, (PathBuf, Stamp, Option<TailCheck>)>,
        mut watch: HashSet<String>,
        processes: bool,
    ) -> ActivityScan {
        // Read before the records: a record names a process that ran when the list was read.
        let processes = processes.then(crate::resume_tabs::process::Snapshot::now);
        let running = self.running(c);
        let mut updates = Vec::new();
        if !self.is_demo() {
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
                        owner: a.owner,
                        tail_check: a.tail_check,
                    });
                }
            }
        }
        ActivityScan { running, updates, processes }
    }

    pub fn last_account(&self, c: &Config, s: &Session) -> Option<String> {
        match self {
            Source::Real(roots) => launch::last_account(roots, c, s),
            Source::Demo => Some(demo::last_account(s)),
        }
    }

    /// Checks the account's live CLI `oauthAccount.accountUuid` using the cached `.claude.json`
    /// stamp from the last scan (re-reading only if the stamp changed, capped at 32 MiB, never
    /// opening `.credentials.json`).
    pub fn live_account_uuid(
        &self,
        a: &Account,
        cached_stamp: Option<Stamp>,
        cached_uuid: Option<&str>,
    ) -> accounts::LiveUuid {
        match self {
            Source::Real(roots) => accounts::live_account_uuid(roots, a, cached_stamp, cached_uuid),
            Source::Demo => accounts::LiveUuid::Known(None),
        }
    }

    pub fn carry_warning(&self, c: &Config, s: &Session, account: &str) -> Option<String> {
        match self {
            Source::Real(roots) => launch::carry_warning(roots, c, s, account),
            Source::Demo => demo::carry_warning(s, account),
        }
    }

    pub fn resume_for_owner(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        app: App,
        run: &[Running],
        expected_owner: Option<&str>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::resume_for_owner(roots, c, s, account, app, run, expected_owner),
            Source::Demo => demo::resume(s, account, app, run),
        }
    }

    /// [`Source::resume_for_owner`] for a move between engines (`launch::resume_moved`).
    pub fn resume_moved(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        run: &[Running],
        expected_owner: Option<&str>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::resume_moved_for_owner(roots, c, s, account, run, expected_owner),
            Source::Demo => demo::resume(s, account, App::Cli, run),
        }
    }

    pub fn check_resume_owner(&self, c: &Config, account: &str, expected_owner: Option<&str>) -> Result<(), Refusal> {
        match self {
            Source::Real(roots) => {
                launch::check_cli_login(roots, claude_switch_core::account(c, account)?, expected_owner)
            }
            Source::Demo => Ok(()),
        }
    }

    pub fn fork_for_owner(
        &self,
        c: &Config,
        s: &Session,
        account: &str,
        new_id: &str,
        expected_owner: Option<&str>,
    ) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::fork_for_owner(roots, c, s, account, new_id, expected_owner),
            Source::Demo => Ok(demo::fork(s, account)),
        }
    }

    /// What resumes a branch of `s` under `new_id` once its transcript copy is written
    /// (`claude_switch_core::branch`; the demo has no transcripts to copy).
    pub fn branch(&self, c: &Config, s: &Session, account: &str, new_id: &str) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::branch(roots, c, s, account, new_id),
            Source::Demo => Ok(demo::branch(new_id, account)),
        }
    }

    pub fn new_session(&self, c: &Config, account: &str, app: App, cwd: &std::path::Path) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::new_session(roots, c, account, app, cwd),
            Source::Demo => Ok(demo::launch(account, "New session")),
        }
    }

    pub fn login(&self, c: &Config, account: &str) -> Result<Launch, Refusal> {
        match self {
            Source::Real(roots) => launch::login(roots, c, account),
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
