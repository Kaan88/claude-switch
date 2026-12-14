//! Stamped login and folder trust for the launch paths. Only the worker opens the profile body.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::accounts::{self, LaunchProfile, LiveUuid, ProfileStamp};
use claude_switch_core::{Account, Refusal};
use mdshared_app::job::Job;

use crate::state::{AppState, PollJob, poll_job};

type ReadProfiles = Vec<(PathBuf, LaunchProfile)>;
type Continue = Box<dyn FnOnce(&mut AppState, Instant)>;

struct Deferred {
    account: Option<String>,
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
        let synced: serde_json::Value = serde_json::from_slice(&std::fs::read(login).unwrap()).unwrap();
        assert_eq!(synced["verbose"], true);
        assert!(app.launch_profiles.busy());
        assert!(app.streams.spawned.is_none());
        app.settle_profile_jobs(now);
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
}

#[derive(Default)]
pub(crate) struct Profiles {
    cached: HashMap<PathBuf, LaunchProfile>,
    job: Option<Job<ReadProfiles>>,
    openings: VecDeque<Deferred>,
}

impl Profiles {
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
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
        self.profiles_ready(None);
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

    /// Start one worker for the stale profiles this action needs. The caller retains its request.
    pub(crate) fn profiles_ready(&mut self, account: Option<&str>) -> bool {
        let Some(roots) = self.source.roots() else { return true };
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
        if stale.is_empty() {
            return true;
        }
        if self.launch_profiles.job.is_none() {
            let roots = roots.clone();
            match Job::start(self.wake_fn(), move |_, _| {
                let mut known = accounts::KnownLogins::load(&roots);
                let mut logins_changed = false;
                let out: ReadProfiles = stale
                    .iter()
                    .filter_map(|a| {
                        let profile = accounts::read_launch_profile(&roots, a)?;
                        logins_changed |= known.remember_status(&a.slug, &profile.status);
                        Some((accounts::claude_json(&roots, a), profile))
                    })
                    .collect();
                if logins_changed {
                    let _ = known.save(&roots);
                }
                out
            }) {
                Ok(job) => self.launch_profiles.job = Some(job),
                Err(error) => self.error("Could not refresh Claude Code profiles", error.to_string()),
            }
        }
        false
    }

    pub(crate) fn defer_for_profiles(
        &mut self,
        account: Option<&str>,
        run: impl FnOnce(&mut Self, Instant) + 'static,
    ) -> bool {
        if self.profiles_ready(account) {
            return false;
        }
        self.launch_profiles.openings.push_back(Deferred { account: account.map(str::to_owned), run: Box::new(run) });
        true
    }

    pub(crate) fn take_launch_profiles(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(job) = &self.launch_profiles.job {
            match poll_job(job) {
                PollJob::Pending => {}
                PollJob::Done(profiles) => {
                    self.launch_profiles.job = None;
                    self.install_launch_profiles(profiles);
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
            if !self.profiles_ready(opening.account.as_deref()) {
                self.launch_profiles.openings.push_front(opening);
                break;
            }
            (opening.run)(self, now);
            changed = true;
        }
        changed | self.continue_profile_restore(now)
    }
}
