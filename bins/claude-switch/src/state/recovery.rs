use super::*;
use claude_switch_core::config::Remote;

type ConfigResult = Result<Config, Box<(claude_switch_core::Refusal, (Config, bool))>>;

/// A save of the settings on the writer thread (or a read of another window's,
/// [`AppState::follow_native_settings`]): the settings as handed over, and its result.
pub(crate) struct ConfigJob {
    sent: Config,
    ticket: crate::save_queue::Ticket<ConfigResult>,
}

impl AppState {
    pub fn apply_committed_usage(&mut self, enabled: bool) {
        self.config.show_usage = enabled;
        self.config_baseline.show_usage = enabled;
        if !enabled {
            self.disable_usage();
        }
    }

    /// The checked list follows the configured update address (read again when it changed).
    /// Whether the start-up update is on is read from the settings where it is used.
    pub(crate) fn cc_follow_base(&mut self) {
        self.cc_update_settings_changed();
        if self.cc_update.checked_base() != self.config.updates.base {
            self.cc_read_checked();
        }
        self.cc_follow_own();
    }

    /// Whether `claude` is Switch's own checked copy follows the setting at once (a tab started
    /// from now on requires it). It is installed at a start.
    pub(crate) fn cc_follow_own(&self) {
        crate::cc_update::own::follow_with_checked(
            self.source.roots().map(crate::cc_update::own::Own::at),
            self.config.updates.own_copy,
            self.cc_own_checked(),
        );
        if self.config.updates.own_copy && !cfg!(test) {
            crate::cc_update::own::warm_selection(Some(Box::new(self.wake_fn())));
        }
    }

    /// Saves the settings on the writer thread (`save_queue`): the result (the settings as saved,
    /// with another window's changes merged in, or a refusal) is applied at the wake its end
    /// sends ([`Self::collect_config`]). A change made meanwhile is saved right after, from what
    /// the first save wrote, with the changes made since it was sent on top.
    pub fn save_config(&mut self) {
        if self.config_damaged {
            return;
        }
        self.collect_config();
        if self.config_job.is_some() {
            // Saved again once that one has ended (`config_applied`).
            return;
        }
        let source = self.source.clone();
        let baseline = self.config_baseline.clone();
        let sent = self.config.clone();
        let saving = sent.clone();
        let ticket = crate::save_queue::submit(self.wake_fn(), move || {
            source.save_config(&baseline, &saving).map_err(|error| Box::new((error, source.load_config())))
        });
        self.config_job = Some(ConfigJob { sent, ticket });
        if crate::save_queue::inline() {
            self.collect_config();
        }
    }

    /// Takes in the native agent's settings (endpoints with their context windows, rules) when
    /// another Switch window has saved the file: without this a tab here kept the old windows until
    /// this window saved a setting of its own. Read on the writer thread and applied as a save's
    /// result is, so an edit made here meanwhile stays on top. It waits while an edit made here is
    /// still to be saved (that save brings the file's settings in) or the settings page is open.
    pub(crate) fn follow_native_settings(&mut self) {
        if self.config_damaged || self.config_job.is_some() || self.native_settings_open() {
            return;
        }
        let Source::Real(roots) = &self.source else { return };
        let stamp = crate::auto_handover::stamp(&roots.config_file());
        if stamp.is_none() || stamp == self.config_seen {
            return;
        }
        // `compact` is written at once and does not go through the baseline.
        let saved = Config { compact: self.config.compact.clone(), ..self.config_baseline.clone() };
        if self.config != saved {
            return;
        }
        self.config_seen = stamp;
        let source = self.source.clone();
        let sent = self.config.clone();
        let mut taken = sent.clone();
        let ticket = crate::save_queue::submit(self.wake_fn(), move || {
            let (file, damaged) = source.load_config();
            if !damaged {
                taken.native_agent = file.native_agent;
                taken.remote = file.remote;
            }
            Ok(taken)
        });
        self.config_job = Some(ConfigJob { sent, ticket });
        if crate::save_queue::inline() {
            self.collect_config();
        }
    }

    /// Applies a save of the settings that has ended. True when something changed.
    pub fn collect_config(&mut self) -> bool {
        let Some(job) = &self.config_job else { return false };
        let done = match job.ticket.poll() {
            crate::save_queue::Poll::Pending => return false,
            crate::save_queue::Poll::Done(done) => Some(done),
            crate::save_queue::Poll::Lost => None,
        };
        let job = self.config_job.take().expect("checked above");
        self.config_applied(&job.sent, done);
        true
    }

    /// Whether the settings hold no change that is still to be saved.
    pub(crate) fn config_is_saved(&self) -> bool {
        self.config == self.config_baseline
    }

    pub(crate) fn has_saved_native_provider(&self, name: &str) -> bool {
        self.config_baseline.native_agent.endpoints.iter().any(|e| e.secret() == name)
    }

    /// The settings as last read from the file or saved to it.
    pub(crate) fn saved_config(&self) -> &Config {
        &self.config_baseline
    }

    /// Settings › Remote as a read of its own found it. It becomes the settings here only when no
    /// change waits to be saved: what that one is compared with stays, so that a save meets another
    /// window's change in the file. True when Settings shows something else.
    pub(crate) fn saw_saved_remote(&mut self, saved: Remote) -> bool {
        let before = self.remote_shown();
        if self.config_job.is_none() && self.config.remote == self.config_baseline.remote {
            self.remote.meanwhile = None;
            self.config.remote = saved.clone();
            self.config_baseline.remote = saved;
        } else {
            self.remote.meanwhile = Some(saved);
        }
        self.remote_shown() != before
    }

    /// Settings › Remote with what was changed here and is not saved yet, and as it is saved.
    pub(crate) fn remote_shown(&self) -> (Remote, Remote) {
        let base = &self.config_baseline.remote;
        let saved = self.remote.meanwhile.as_ref().unwrap_or(base);
        let sent = self.config_job.as_ref().map_or(base, |job| &job.sent.remote);
        let here = &self.config.remote;
        fn one<T: PartialEq + Clone>(here: &T, sent: &T, base: &T, saved: &T) -> T {
            if here == base && sent == base { saved } else { here }.clone()
        }
        let shown = Remote {
            enabled: one(&here.enabled, &sent.enabled, &base.enabled, &saved.enabled),
            port: one(&here.port, &sent.port, &base.port, &saved.port),
            hostname: one(&here.hostname, &sent.hostname, &base.hostname, &saved.hostname),
            team_domain: one(&here.team_domain, &sent.team_domain, &base.team_domain, &saved.team_domain),
            audience: one(&here.audience, &sent.audience, &base.audience, &saved.audience),
            emails: one(&here.emails, &sent.emails, &base.emails, &saved.emails),
        };
        (shown, saved.clone())
    }

    /// Changes one `field` of Settings › Remote and saves it. The change is made to what was shown
    /// there, which can be another window's value that a save under way does not know.
    pub(crate) fn change_remote<T: PartialEq + Clone>(&mut self, field: impl Fn(&mut Remote) -> &mut T, value: T) {
        let seen = field(&mut self.remote_shown().0).clone();
        if *field(&mut self.config.remote) != seen {
            if let Some(job) = &mut self.config_job {
                field(&mut job.sent.remote).clone_from(&seen);
            }
            *field(&mut self.config_baseline.remote) = seen;
        }
        *field(&mut self.config.remote) = value;
        self.save_config();
    }

    /// Waits for a save of the settings still under way and applies it (the exit).
    pub fn drain_config(&mut self) {
        // A change made while one ran is saved after it: wait for that one too.
        while let Some(job) = self.config_job.take() {
            let done = job.ticket.wait();
            self.config_applied(&job.sent, done);
        }
    }

    fn config_applied(&mut self, sent: &Config, done: Option<ConfigResult>) {
        let showed_history = self.config.show_opencode_sessions;
        let (entered, before) = (self.config.remote.clone(), self.config_baseline.remote.clone());
        let endpoints = self.config.native_agent.endpoints.clone();
        let done = match done {
            Some(done) => done,
            None => Err(Box::new((
                claude_switch_core::Refusal::Io("The save ended without a result.".into()),
                self.source.load_config(),
            ))),
        };
        let (mut not_saved, mut save_again) = (None, false);
        match done {
            Ok(saved) => {
                // Changed here meanwhile: what was saved is the new baseline, and the edits made
                // since this save was sent go on top of it and are saved in turn. Saved again from
                // the old baseline, the merge would read this save as another window's change: a
                // setting turned back would stay as this save left it, and a second new value
                // would be refused.
                let edited = self.config != *sent;
                let (config, refused) = if edited {
                    self.source.carry_config_edits(&saved, sent, sent, &self.config)
                } else {
                    (saved.clone(), None)
                };
                self.native_model_refresh.save_ended(false);
                let workers_changed =
                    config.workers != self.config_baseline.workers || config.accounts != self.config_baseline.accounts;
                if !config.show_usage {
                    self.disable_usage();
                }
                self.config_baseline = saved;
                self.config = config;
                self.cc_follow_base();
                if workers_changed {
                    self.sync_worker_accounts();
                }
                if let Some(error) = refused {
                    not_saved = Some(error.to_string());
                    self.error("The settings were not saved", error.to_string());
                }
                save_again = edited;
            }
            Err(failed) => {
                let (error, (file, damaged)) = *failed;
                not_saved = Some(error.to_string());
                self.config_damaged = damaged;
                // A change made while the save ran is kept, on top of the file's settings, and
                // saved with the next change; the failed save's own change shows as not saved.
                // Not saved again at once, so a disk that keeps refusing does not loop.
                let edited = !damaged && self.config != *sent;
                let (config, refused) = if edited {
                    self.source.carry_config_edits(&file, &self.config_baseline, sent, &self.config)
                } else {
                    (file.clone(), None)
                };
                // Refreshed model lists that met another window's change go on top of it below.
                let other_window = !damaged
                    && matches!(error, claude_switch_core::Refusal::Invalid(_))
                    && file != self.config_baseline;
                let again = self.native_model_refresh.save_ended(other_window);
                self.config_baseline = file;
                self.config = config;
                self.cc_follow_base();
                if !self.config.show_usage {
                    self.disable_usage();
                }
                if again {
                    if let Some(error) = refused {
                        self.error("The settings were not saved", error.to_string());
                    }
                    save_again = edited;
                } else {
                    // Nothing entered there waits for a later change: it is saved, or it is said.
                    self.config.remote = self.config_baseline.remote.clone();
                    self.error("The settings were not saved", error.to_string());
                }
            }
        }
        crate::dialogs::say_remote_not_saved(self, &before, &entered, not_saved);
        if save_again {
            self.save_config();
        }
        // A save can bring in another window's endpoints: the native tabs' waits are judged again.
        crate::dialogs::refresh_native_endpoint_rows(self, &endpoints);
        self.native_endpoints_changed(&endpoints);
        self.remote_saved();
        if self.config_job.is_none() {
            self.apply_pending_native_model_refreshes();
        }
        if showed_history != self.config.show_opencode_sessions {
            self.set_opencode_sessions(self.config.show_opencode_sessions);
        }
    }

    pub fn reset_settings(&mut self, now: Instant) {
        self.drain_config();
        if !self.config_damaged {
            return;
        }
        let Source::Real(roots) = &self.source else { return };
        match claude_switch_core::config::reset(roots) {
            Ok(config) => {
                self.config_baseline = config.clone();
                self.config = config;
                self.cc_follow_base();
                self.config_damaged = false;
                self.configure_remote();
                self.disable_usage();
                self.info = None;
                self.retheme();
                self.rebuild_accounts();
                self.refresh(now);
                self.toast("Settings reset; the old file was backed up. Usage is off.".into(), now);
                // A reset puts the bridge's account keys it wrote before back to the defaults,
                // though the reset settings hold no yes; it creates no workers file.
                if self.source.roots().is_some_and(|r| r.workers_file().is_file()) {
                    self.sync_worker_accounts_now();
                }
            }
            Err(error) => self.toast(error.to_string(), now),
        }
    }

    pub fn sync_worker_accounts(&mut self) {
        // After a no to claude-workers Switch writes nothing of theirs.
        if self.config.helpers.workers {
            self.sync_worker_accounts_now();
        }
    }

    fn sync_worker_accounts_now(&mut self) {
        if let Source::Real(roots) = &self.source
            && let Err(error) = claude_switch_core::config::sync_workers(roots)
        {
            self.error(
                "Worker accounts were not synced",
                format!("{error} Use Settings → OpenCode → Sync bridge account settings to retry."),
            );
        }
    }
}

#[test]
fn ui_settings_publish_bridge_only_after_commit_and_after_reset() {
    use claude_switch_core::{Roots, WorkersUse, config};
    let scratch = crate::testing::Scratch::new("cs-w3-ui-bridge");
    let folder = scratch.to_path_buf();
    let roots = Roots { home: folder.clone(), appdata: folder };
    let mut initial = config::load(&roots);
    // Only a yes to claude-workers lets Switch write their settings.
    initial.helpers.workers = true;
    config::save(&roots, &initial).unwrap();
    config::sync_workers(&roots).unwrap();
    let bridge = || std::fs::read_to_string(roots.workers_file()).unwrap();
    let before = bridge();
    let mut app = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let lock = config::usage_permit(&roots, &initial.accounts[0].cli_dir).unwrap();
    app.config.workers = WorkersUse::Other;
    app.save_config();
    assert_eq!(app.config.workers, WorkersUse::Same);
    assert_eq!(bridge(), before);
    drop(lock);
    app.config.workers = WorkersUse::Other;
    app.save_config();
    assert!(bridge().contains("\"claudeWorkersUse\": \"other\""));

    std::fs::write(roots.config_file(), b"invalid").unwrap();
    app.save_config();
    assert!(app.config_damaged);
    assert_eq!(app.remote.deadline(), None);
    app.reset_settings(Instant::now());
    assert!(!app.config_damaged);
    assert!(app.remote.deadline().is_some(), "another window's Remote is looked for again");
    assert_eq!(bridge(), before);
}

#[test]
fn a_settings_save_runs_on_the_writer_thread_and_a_change_made_meanwhile_follows_it() {
    use claude_switch_core::{Roots, config};
    let scratch = crate::testing::Scratch::new("cs-config-soon");
    let folder = scratch.to_path_buf();
    let roots = Roots { home: folder.clone(), appdata: folder };
    config::save(&roots, &config::load(&roots)).unwrap();
    let mut app = AppState::new(Source::Real(roots.clone()), None, Default::default());
    crate::save_queue::set_threaded(true);
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let held = gate.lock().unwrap();
    let busy = {
        let gate = gate.clone();
        crate::save_queue::submit(|| {}, move || drop(gate.lock()))
    };
    let archived = app.config.show_archived;
    app.config.show_archived = !archived;
    app.save_config();
    assert!(app.config_job.is_some(), "handed to the writer thread");
    assert!(!app.collect_config());
    // Changed again before that save ran: saved right after it, from the same baseline.
    let embedded = app.config.embedded_terminal;
    app.config.embedded_terminal = !embedded;
    app.save_config();
    drop(held);
    assert!(busy.wait().is_some());
    app.drain_config();
    app.drain_config();
    assert!(app.config_job.is_none());
    let disk = config::load(&roots);
    assert_eq!((disk.show_archived, disk.embedded_terminal), (!archived, !embedded));
    assert_eq!((app.config.show_archived, app.config.embedded_terminal), (!archived, !embedded));
    crate::save_queue::set_threaded(false);
}

/// A reload of the native settings, or a save, that found Remote as it was, ends after a read that
/// found it changed.
#[test]
fn what_a_job_found_in_the_file_does_not_replace_a_later_read_of_remote() {
    use claude_switch_core::{Roots, config};
    let scratch = crate::testing::Scratch::new("cs-config-older");
    let folder = scratch.to_path_buf();
    let roots = Roots { home: folder.clone(), appdata: folder };
    let mut saved = config::load(&roots);
    saved.remote.enabled = true;
    saved.remote.hostname = "old.example.test".into();
    config::save(&roots, &saved).unwrap();
    for refused in [false, true] {
        let mut app = AppState::new(Source::Real(roots.clone()), None, Default::default());
        app.configure_remote();
        let sent = app.config.clone();
        let found = sent.clone();
        // It has read the file and has not ended.
        let (end, ended) = std::sync::mpsc::channel::<()>();
        crate::save_queue::set_threaded(true);
        let ticket = crate::save_queue::submit(
            || {},
            move || {
                _ = ended.recv();
                let refusal = claude_switch_core::Refusal::Invalid("Refused.".into());
                if refused { Err(Box::new((refusal, (found, false)))) } else { Ok(found) }
            },
        );
        crate::save_queue::set_threaded(false);
        app.config_job = Some(ConfigJob { sent, ticket });
        let mut other = AppState::new(app.source.clone(), None, Default::default());
        other.config.remote.enabled = false;
        other.config.remote.hostname = "new.example.test".into();
        other.save_config();
        app.remote_tick(Instant::now() + std::time::Duration::from_secs(60));
        assert!(app.remote.used().is_none(), "off");
        end.send(()).unwrap();
        // The read that follows it has a thread of its own: until it ends nothing counts anew.
        crate::save_queue::set_threaded(true);
        app.drain_config();
        assert!(app.remote.used().is_none(), "still off");
        crate::save_queue::set_threaded(false);
        let mut now = Instant::now() + std::time::Duration::from_secs(60);
        while app.config.remote != other.config.remote {
            now += std::time::Duration::from_secs(1);
            assert!(now < Instant::now() + std::time::Duration::from_secs(3600), "not read");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.remote_tick(now);
            assert!(app.remote.used().is_none(), "still off");
        }
        assert_eq!((&app.config.remote, &app.config_baseline.remote), (&other.config.remote, &other.config.remote));
        other.config.remote = saved.remote.clone();
        other.save_config();
    }
}
