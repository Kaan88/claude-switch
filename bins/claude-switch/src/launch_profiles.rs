//! Stamped login and folder trust for the launch paths. Only the worker opens the profile body.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::accounts::{self, LaunchProfile, LiveUuid, ProfileStamp};
use claude_switch_core::{Account, Refusal};
use mdshared_app::job::Job;

use crate::state::{AppState, PollJob, poll_job};

type ReadProfiles = Vec<(PathBuf, LaunchProfile)>;
type Continue = Box<dyn FnOnce(&mut AppState, Instant)>;

struct ProfileWork {
    did_sync: bool,
    sync_account: Option<String>,
    synced_stamp: Option<claude_switch_core::settings_sync::SyncStamp>,
    profiles: ReadProfiles,
}

/// Identifies a deferred launch so a second launch of the same session, tab, or login does not
/// queue behind and race the first while settings sync or profile reading is in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LaunchKey {
    Session(String),
    Tab(u64),
    NewSession(String, PathBuf),
    Login(String),
}

struct Deferred {
    account: Option<String>,
    key: Option<LaunchKey>,
    sync: bool,
    run: Continue,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::{self, Dialog, Pending};
    use claude_switch_core::{App, config::ChatEngine};
    use std::sync::Arc;

    const ID: &str = "11111111-0000-0000-0000-000000000000";

    fn fixture(tag: &str) -> (crate::testing::Scratch, AppState, PathBuf, PathBuf) {
        let scratch = crate::testing::Scratch::created(tag);
        let (mut app, login) = crate::testing::owner_session(&scratch, ID);
        app.config.embedded_terminal = true;
        app.win_file.chat_default = true;
        app.config.chat.engine = Some(ChatEngine::Json);
        app.streams.fake = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
        let cwd = app.sessions[app.by_id[ID]].cwd.clone();
        (scratch, app, login, cwd)
    }

    #[test]
    fn a_new_json_session_starts_after_its_own_profile_sync_refreshes_the_same_login() {
        let (_scratch, mut app, login, cwd) = fixture("cs-new-session-profile-sync");
        app.config.settings_share.set_separate("work", false);
        let main = claude_switch_core::account(&app.config, "main").unwrap();
        let profile = accounts::claude_json(app.source.roots().unwrap(), main);
        std::fs::write(profile, r#"{"verbose":true}"#).unwrap();
        app.config.chat.trust(&cwd);
        let now = Instant::now();
        app.new_session_now(now, App::Cli, "work", &cwd, false);
        assert!(app.launch_profiles.busy(), "settings sync runs off the window thread");
        assert!(app.streams.spawned.is_none());
        app.settle_profile_jobs(now);
        let synced: serde_json::Value = serde_json::from_slice(&std::fs::read(login).unwrap()).unwrap();
        assert_eq!(synced["verbose"], true);
        assert!(app.streams.spawned.is_some());
        let approval = app.tabs.shown().unwrap().resume_approval.as_ref().unwrap();
        assert_eq!(approval.login, LiveUuid::Known(Some("u-work".into())));
    }

    #[test]
    fn a_profile_result_cannot_start_a_tab_after_its_stamp_changes_again() {
        let (_scratch, mut app, login, _) = fixture("cs-profile-result-stamp");
        let now = Instant::now();
        app.open_now(now, ID, "work", App::Cli, true, true);
        let tab = app.tabs.active.unwrap();
        assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(id), .. }) if id == tab));

        std::fs::write(&login, "{\"oauthAccount\":{\"accountUuid\":\"u-work\"}}\n").unwrap();
        dialogs::click(&mut app, now, dialogs::OK, 0.0);
        assert!(app.streams.spawned.is_none());
        let job = app.launch_profiles.job.as_ref().expect("a worker is reading the profile");
        let deadline = Instant::now() + std::time::Duration::from_secs(8);
        while job.running() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-different-login"}}"#).unwrap();
        app.take_launch_profiles(now);
        assert!(!app.start_stream_tab(tab, now), "old worker result cannot authorize the spawn");
        assert!(app.launch_profiles.busy());
        app.settle_profile_jobs(now);
        assert!(!app.start_stream_tab(tab, now));
        assert!(app.streams.spawned.is_none());
        assert!(app.info.as_ref().unwrap().message().contains("approved login"));
    }

    #[test]
    fn stream_folder_trust_uses_the_profile_cache_and_refreshes_after_a_stamp_change() {
        for revoke in [false, true] {
            let (_scratch, mut app, login, cwd) = fixture("cs-stamped-project-trust");
            std::fs::write(
                &login,
                serde_json::json!({"oauthAccount":{"accountUuid":"u-work"},
                "projects": {(cwd.to_str().unwrap()): {"hasTrustDialogAccepted": true}}})
                .to_string(),
            )
            .unwrap();
            app.refresh_launch_profiles_for_test();
            assert!(!app.config.chat.trusts(&cwd));
            if revoke {
                std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-work"},"projects":{}}"#).unwrap();
            }
            let now = Instant::now();
            app.open_now(now, ID, "work", App::Cli, true, true);
            assert_eq!(app.launch_profiles.busy(), revoke);
            assert_eq!(app.streams.spawned.is_none(), revoke);
            assert!(app.dialog.is_none());
            app.settle_profile_jobs(now);
            assert_eq!(app.streams.spawned.is_none(), revoke);
            if revoke {
                assert!(matches!(app.dialog, Some(Dialog::Confirm { then: Pending::TrustFolder(_), .. })));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_colored_non_claude_tab_does_not_need_a_launch_profile() {
        let (_scratch, mut app, login, cwd) = fixture("cs-shell-without-launch-profile");
        std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-new-login"}}"#).unwrap();
        let mut launch = claude_switch_core::launch::shell(&cwd);
        launch.program = "cmd.exe".into();
        crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
        let id = app.open_tab(&launch, None, Some("work")).unwrap();
        let tab = app.tabs.get(id).unwrap();
        assert!(tab.term.pty.is_some());
        assert!(tab.resume_approval.is_none());
        assert!(!app.launch_profiles.busy());
    }

    #[test]
    fn a_second_launch_of_the_same_session_while_settings_sync_runs_does_not_double_launch() {
        let (_scratch, mut app, login, cwd) = fixture("cs-no-double-launch-sync");
        app.config.settings_share.set_separate("work", false);
        let main = claude_switch_core::account(&app.config, "main").unwrap();
        let profile = accounts::claude_json(app.source.roots().unwrap(), main);
        std::fs::write(profile, r#"{"verbose":true}"#).unwrap();
        app.config.chat.trust(&cwd);
        let now = Instant::now();
        app.open_now(now, ID, "work", App::Cli, true, true);
        assert!(app.launch_profiles.busy(), "settings sync is running on the worker");
        assert_eq!(app.launch_profiles.openings.len(), 1);
        // A second launch of the same session while the first is waiting must not queue a duplicate.
        app.open_now(now, ID, "work", App::Cli, true, true);
        assert_eq!(app.launch_profiles.openings.len(), 1, "duplicate launch was dropped");
        app.settle_profile_jobs(now);
        assert_eq!(app.tabs.list.len(), 1, "only one tab was opened");
        let synced: serde_json::Value = serde_json::from_slice(&std::fs::read(login).unwrap()).unwrap();
        assert_eq!(synced["verbose"], true);
    }

    #[test]
    fn startup_sync_does_not_skip_first_launch_seeding_for_missing_secondary_profile() {
        let scratch = crate::testing::Scratch::created("cs-startup-seed-secondary");
        let (mut app, login) = crate::testing::owner_session(&scratch, ID);
        let roots = app.source.roots().unwrap().clone();
        app.config.settings_share.set_separate("work", false);
        let main = claude_switch_core::account(&app.config, "main").unwrap();
        std::fs::write(accounts::claude_json(&roots, main), r#"{"mcpServers":{"demo":{"command":"echo"}}}"#).unwrap();
        // Secondary account has never had a `.claude.json` yet.
        std::fs::remove_file(&login).unwrap();
        assert!(!login.exists());
        // Simulate startup's global settings sync and cached stamp.
        assert!(app.source.settings_sync(&app.config).is_ok());
        assert!(!login.exists(), "global startup sync does not create a missing secondary profile");
        app.launch_profiles =
            Profiles::with_synced_stamp(claude_switch_core::launch::settings_sync_stamp(&roots, &app.config));

        let now = Instant::now();
        assert!(!app.launch_ready(Some("work")), "missing secondary profile must trigger Intent::Seed");
        assert!(app.launch_profiles.busy());
        app.settle_profile_jobs(now);
        assert!(login.exists(), "first-launch seeding created the secondary profile");
        let seeded: serde_json::Value = serde_json::from_slice(&std::fs::read(&login).unwrap()).unwrap();
        assert_eq!(seeded["mcpServers"]["demo"]["command"], "echo");
        assert!(app.launch_ready(Some("work")), "once seeded, launch is ready without another sync");
    }
}

#[derive(Default)]
pub(crate) struct Profiles {
    cached: HashMap<PathBuf, LaunchProfile>,
    job: Option<Job<ProfileWork>>,
    openings: VecDeque<Deferred>,
    verifying: Vec<(crate::cc_update::own::VerificationPending, Continue)>,
    synced_stamp: Option<claude_switch_core::settings_sync::SyncStamp>,
    seeded_accounts: HashSet<String>,
    synced_accounts: HashSet<String>,
    synced_any: bool,
}

impl Profiles {
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some() || !self.verifying.is_empty()
    }

    pub(crate) fn with_synced_stamp(synced_stamp: Option<claude_switch_core::settings_sync::SyncStamp>) -> Self {
        Self { synced_stamp, ..Self::default() }
    }
}

impl AppState {
    pub(crate) fn install_launch_profiles(&mut self, profiles: ReadProfiles) {
        let Some(roots) = self.source.roots() else { return };
        let mut status_changed = false;
        for (path, profile) in profiles {
            if let Some(account) = self.config.accounts.iter().find(|a| accounts::claude_json(roots, a) == path)
                && accounts::profile_stamp(roots, account) == profile.stamp
            {
                self.known_logins.remember_status(&account.slug, &profile.status);
                if self.statuses.get(&account.slug) != Some(&profile.status) {
                    status_changed = true;
                }
                self.statuses.insert(account.slug.clone(), profile.status.clone());
                self.launch_profiles.cached.insert(path, profile);
            }
        }
        if status_changed {
            self.rebuild_accounts();
        }
    }

    #[cfg(test)]
    pub(crate) fn settle_profile_jobs(&mut self, now: Instant) {
        let deadline = Instant::now() + std::time::Duration::from_secs(8);
        loop {
            self.take_launch_profiles(now);
            if !self.launch_profiles.busy() {
                return;
            }
            assert!(Instant::now() < deadline, "the launch profile worker did not finish");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[cfg(test)]
    pub(crate) fn refresh_launch_profiles_for_test(&mut self) {
        self.launch_ready(None);
        self.settle_profile_jobs(Instant::now());
    }

    fn launch_profile(&self, account: &Account) -> Result<Option<&LaunchProfile>, Refusal> {
        let Some(roots) = self.source.roots() else { return Ok(None) };
        let profile = match accounts::profile_stamp(roots, account) {
            ProfileStamp::Missing => return Ok(None),
            ProfileStamp::Unreadable => {
                return Err(Refusal::Invalid(format!("Could not read the Claude Code profile for {}.", account.name)));
            }
            stamp => {
                self.launch_profiles.cached.get(&accounts::claude_json(roots, account)).filter(|p| p.stamp == stamp)
            }
        };
        profile.map(Some).ok_or_else(|| {
            Refusal::Invalid(format!(
                "The Claude Code profile for {} changed. Wait for its refresh and try again.",
                account.name
            ))
        })
    }

    pub(crate) fn profile_login(&self, account: &Account) -> Result<(bool, LiveUuid), Refusal> {
        Ok(self
            .launch_profile(account)?
            .map_or((false, LiveUuid::Known(None)), |profile| (profile.status.cli_logged_in, profile.login.clone())))
    }

    pub(crate) fn profile_trusts(&self, account: &Account, folder: &Path) -> Result<bool, Refusal> {
        Ok(self.launch_profile(account)?.is_some_and(|profile| profile.trusts(folder)))
    }

    pub(crate) fn launch_profile_stamp(&self, account: &Account) -> Result<ProfileStamp, Refusal> {
        Ok(self.launch_profile(account)?.map_or(ProfileStamp::Missing, |profile| profile.stamp))
    }

    pub(crate) fn check_launch_login(&self, account: &Account, owner: Option<&str>) -> Result<(), Refusal> {
        let (logged_in, login) = self.profile_login(account)?;
        claude_switch_core::launch::check_cli_status(account, owner, logged_in, &login)
    }

    fn sync_satisfied(&self, account: Option<&str>) -> bool {
        self.launch_profiles.synced_any
            || account.is_some_and(|slug| self.launch_profiles.synced_accounts.contains(slug))
    }

    fn consume_sync(&mut self, account: Option<&str>) {
        if let Some(slug) = account {
            if !self.launch_profiles.synced_accounts.remove(slug) {
                self.launch_profiles.synced_any = false;
            }
        } else {
            self.launch_profiles.synced_any = false;
        }
    }

    fn needs_seed(&self, roots: &claude_switch_core::Roots, account: Option<&str>) -> bool {
        let Some(slug) = account else { return false };
        if !self.config.settings_share.shares(slug) {
            return false;
        }
        self.config
            .accounts
            .iter()
            .find(|a| a.slug == slug)
            .is_some_and(|a| !a.primary && matches!(accounts::profile_stamp(roots, a), ProfileStamp::Missing))
    }

    /// Start one worker for the stale profiles (and, when `with_sync`, pre-launch settings sync)
    /// this action needs. The caller retains its request.
    fn prepare_ready(&mut self, account: Option<&str>, with_sync: bool, consume: bool) -> bool {
        let Some(roots) = self.source.roots() else { return true };
        let current_sync_stamp =
            if with_sync { claude_switch_core::launch::settings_sync_stamp(roots, &self.config) } else { None };
        let stamp_matches = current_sync_stamp.is_some() && self.launch_profiles.synced_stamp == current_sync_stamp;
        let need_seed = current_sync_stamp.is_some()
            && self.needs_seed(roots, account)
            && !account.is_some_and(|slug| stamp_matches && self.launch_profiles.seeded_accounts.contains(slug));
        let need_sync = current_sync_stamp.is_some() && (!stamp_matches || need_seed) && !self.sync_satisfied(account);
        let stale: Vec<_> = self
            .config
            .accounts
            .iter()
            .filter(|a| account.is_none_or(|slug| a.slug == slug))
            .filter(|a| {
                matches!(accounts::profile_stamp(roots, a), ProfileStamp::Present(..))
                    && self.launch_profile(a).is_err()
            })
            .cloned()
            .collect();
        if !need_sync && stale.is_empty() {
            if with_sync && consume {
                self.consume_sync(account);
            }
            return true;
        }
        if self.launch_profiles.job.is_none() {
            let roots = roots.clone();
            let config = self.config.clone();
            let sync_account = account.map(str::to_owned);
            let cached_stamps: HashMap<PathBuf, ProfileStamp> =
                self.launch_profiles.cached.iter().map(|(p, prof)| (p.clone(), prof.stamp)).collect();
            match Job::start(self.wake_fn(), move |_, _| {
                let synced_stamp = if need_sync {
                    let ok = claude_switch_core::launch::sync_settings_for(&roots, &config, sync_account.as_deref());
                    if ok { claude_switch_core::launch::settings_sync_stamp(&roots, &config) } else { None }
                } else {
                    None
                };
                let to_read: Vec<&Account> = if need_sync {
                    config
                        .accounts
                        .iter()
                        .filter(|a| sync_account.as_deref().is_none_or(|slug| a.slug == slug))
                        .filter(|a| {
                            let path = accounts::claude_json(&roots, a);
                            let stamp = accounts::profile_stamp(&roots, a);
                            matches!(stamp, ProfileStamp::Present(..)) && cached_stamps.get(&path) != Some(&stamp)
                        })
                        .collect()
                } else {
                    stale.iter().collect()
                };
                let mut known = accounts::KnownLogins::load(&roots);
                let mut logins_changed = false;
                let profiles: ReadProfiles = to_read
                    .into_iter()
                    .filter_map(|a| {
                        let profile = accounts::read_launch_profile(&roots, a)?;
                        logins_changed |= known.remember_status(&a.slug, &profile.status);
                        Some((accounts::claude_json(&roots, a), profile))
                    })
                    .collect();
                if logins_changed {
                    let _ = known.save(&roots);
                }
                ProfileWork { did_sync: need_sync, sync_account, synced_stamp, profiles }
            }) {
                Ok(job) => self.launch_profiles.job = Some(job),
                Err(error) => self.error("Could not refresh Claude Code profiles", error.to_string()),
            }
        }
        false
    }

    /// Start one worker for the stale profiles this action needs. The caller retains its request.
    pub(crate) fn profiles_ready(&mut self, account: Option<&str>) -> bool {
        self.prepare_ready(account, false, false)
    }

    /// Ensures pre-launch settings sync and profile reads have finished off the window thread.
    /// Consumes the one-shot sync token when returning `true`.
    pub(crate) fn launch_ready(&mut self, account: Option<&str>) -> bool {
        self.prepare_ready(account, true, true)
    }

    fn launch_ready_peek(&mut self, account: Option<&str>) -> bool {
        self.prepare_ready(account, true, false)
    }

    pub(crate) fn defer_for_profiles(
        &mut self,
        account: Option<&str>,
        run: impl FnOnce(&mut Self, Instant) + 'static,
    ) -> bool {
        if self.profiles_ready(account) {
            return false;
        }
        self.launch_profiles.openings.push_back(Deferred {
            account: account.map(str::to_owned),
            key: None,
            sync: false,
            run: Box::new(run),
        });
        true
    }

    /// Defers a launch until pre-launch settings sync and profile reads finish off the window
    /// thread. A second launch with the same `key` while the first is waiting is dropped rather
    /// than racing it.
    pub(crate) fn defer_for_launch(
        &mut self,
        account: Option<&str>,
        key: Option<LaunchKey>,
        run: impl FnOnce(&mut Self, Instant) + 'static,
    ) -> bool {
        if let Some(k) = &key
            && self.launch_profiles.openings.iter().any(|d| d.key.as_ref() == Some(k))
        {
            return true;
        }
        if self.launch_ready(account) {
            return false;
        }
        self.launch_profiles.openings.push_back(Deferred {
            account: account.map(str::to_owned),
            key,
            sync: true,
            run: Box::new(run),
        });
        true
    }

    /// Defers a launch until an in-flight private Claude Code verification finishes off-thread.
    pub(crate) fn defer_for_verification(
        &mut self,
        probe: crate::cc_update::own::VerificationPending,
        run: impl FnOnce(&mut Self, Instant) + 'static,
    ) {
        self.launch_profiles.verifying.push((probe, Box::new(run)));
    }

    pub(crate) fn take_launch_profiles(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(job) = &self.launch_profiles.job {
            match poll_job(job) {
                PollJob::Pending => {}
                PollJob::Done(work) => {
                    self.launch_profiles.job = None;
                    self.install_launch_profiles(work.profiles);
                    if work.did_sync {
                        if let Some(stamp) = work.synced_stamp {
                            if self.launch_profiles.synced_stamp.as_ref() != Some(&stamp) {
                                self.launch_profiles.synced_stamp = Some(stamp);
                                self.launch_profiles.seeded_accounts.clear();
                            }
                            if let Some(slug) = work.sync_account {
                                self.launch_profiles.seeded_accounts.insert(slug);
                            }
                        } else {
                            match work.sync_account {
                                Some(slug) => {
                                    self.launch_profiles.synced_accounts.insert(slug);
                                }
                                None => self.launch_profiles.synced_any = true,
                            }
                        }
                    }
                    changed = true;
                }
                PollJob::Panicked => {
                    self.launch_profiles.job = None;
                    self.launch_profiles.openings.clear();
                    self.error("Could not refresh Claude Code profiles", "Open the session again to retry.".into());
                    changed = true;
                }
            }
        }
        while !self.quit && self.nothing_over() {
            let Some(opening) = self.launch_profiles.openings.pop_front() else { break };
            let ready = if opening.sync {
                self.launch_ready_peek(opening.account.as_deref())
            } else {
                self.profiles_ready(opening.account.as_deref())
            };
            if !ready {
                self.launch_profiles.openings.push_front(opening);
                break;
            }
            (opening.run)(self, now);
            changed = true;
        }
        if !self.quit && !self.launch_profiles.verifying.is_empty() {
            let mut still = Vec::new();
            let mut ready = Vec::new();
            for (probe, run) in std::mem::take(&mut self.launch_profiles.verifying) {
                if probe.finished() {
                    ready.push(run);
                } else {
                    still.push((probe, run));
                }
            }
            self.launch_profiles.verifying = still;
            for run in ready {
                run(self, now);
                changed = true;
            }
        }
        changed | self.continue_profile_restore(now)
    }
}
