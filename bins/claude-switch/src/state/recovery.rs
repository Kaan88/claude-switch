use super::*;

type ConfigResult = Result<Config, Box<(claude_switch_core::Refusal, (Config, bool))>>;

/// A save of the settings on the writer thread (or a read of another window's,
/// [`AppState::follow_native_settings`]): the settings as handed over, and its result.
pub(crate) struct ConfigJob {
    sent: Config,
    ticket: crate::save_queue::Ticket<ConfigResult>,
}

impl AppState {
    pub(crate) fn reviewer_saved(&self) -> bool {
        !self.config_damaged
            && self.config.native_agent.card_reviewer == self.config_baseline.native_agent.card_reviewer
    }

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
        // A local save merges external changes and supersedes an older consent read.
        self.reviewer_read = None;
        self.reviewer_seen = None;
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
        if self.config_damaged || self.config_job.is_some() {
            return;
        }
        let Source::Real(roots) = &self.source else { return };
        let stamp = crate::auto_handover::stamp(&roots.config_file());
        if stamp.is_none() || stamp == self.config_seen {
            return;
        }
        if self.native_settings_open() {
            // Follow only revocation while this page is being edited. Leave config_seen
            // untouched so closing the page still imports the other settings.
            if self.config.native_agent.card_reviewer.is_some() && self.reviewer_seen != stamp {
                self.reviewer_seen = stamp;
                let source = self.source.clone();
                self.reviewer_read = Some(crate::save_queue::submit(self.wake_fn(), move || {
                    let (file, damaged) = source.load_config();
                    damaged || file.native_agent.card_reviewer.is_none()
                }));
                if crate::save_queue::inline() {
                    self.collect_config();
                }
            }
            return;
        }
        // Closing the page must not discard an in-flight revocation.
        if self.reviewer_read.is_some() {
            return;
        }
        self.reviewer_seen = None;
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
                taken.terminal_default = file.terminal_default;
            } else {
                taken.native_agent.card_reviewer = None;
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
        if let Some(ticket) = &self.reviewer_read {
            let off = match ticket.poll() {
                crate::save_queue::Poll::Pending => return false,
                crate::save_queue::Poll::Done(off) => off,
                crate::save_queue::Poll::Lost => true,
            };
            self.reviewer_read = None;
            if off {
                self.config.native_agent.card_reviewer = None;
                self.config_baseline.native_agent.card_reviewer = None;
                self.sync_card_reviewers();
                self.show_reviewer_off();
            }
            return off;
        }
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

    /// Settings › Remote as another window saved it.
    pub(crate) fn adopt_saved_remote(&mut self, saved: claude_switch_core::config::Remote) {
        self.config.remote = saved.clone();
        self.config_baseline.remote = saved;
    }

    /// Waits for a save of the settings still under way and applies it (the exit).
    pub fn drain_config(&mut self) {
        // A change made while one ran is saved after it: wait for that one too.
        while let Some(job) = self.config_job.take() {
            let done = job.ticket.wait();
            self.config_applied(&job.sent, done);
        }
    }

    pub(crate) fn endpoint_removal_failed(&mut self, message: String) {
        self.native_settings_error("The endpoint was not removed", message);
    }

    pub(crate) fn native_settings_error(&mut self, title: &'static str, message: String) {
        self.error(title, message);
        // Settings covers the usual message bar, even at the smallest width.
        self.info_over_dialog.title = Some(title);
    }

    fn config_applied(&mut self, sent: &Config, done: Option<ConfigResult>) {
        let remote = self.config.remote.clone();
        let before = self.config.native_agent.clone();
        let removed: Vec<_> = self
            .config_baseline
            .native_agent
            .endpoints
            .iter()
            .filter(|old| !before.endpoints.iter().any(|e| e.name == old.name))
            .map(|old| old.name.clone())
            .collect();
        let report = |st: &mut Self, message| {
            if st.config.native_agent.endpoints.iter().any(|e| removed.contains(&e.name)) {
                st.endpoint_removal_failed(message);
            } else {
                st.error("The settings were not saved", message);
            }
        };
        let done = match done {
            Some(done) => done,
            None => Err(Box::new((
                claude_switch_core::Refusal::Io("The save ended without a result.".into()),
                self.source.load_config(),
            ))),
        };
        match done {
            Ok(mut saved) => {
                saved.native_agent.keep_speed_tiers(&sent.native_agent);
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
                    report(self, error.to_string());
                }
                if edited {
                    self.save_config();
                }
            }
            Err(failed) => {
                let (error, (mut file, damaged)) = *failed;
                file.native_agent.keep_speed_tiers(&self.config_baseline.native_agent);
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
                        report(self, error.to_string());
                    }
                    if edited {
                        self.save_config();
                    }
                } else {
                    let message = match refused {
                        Some(later) => format!("{later}\n{error}"),
                        None => error.to_string(),
                    };
                    report(self, message);
                    // Remove may already have signed out or queued key removal while the
                    // earlier save ran. Persist a removal that survived the three-way merge
                    // before exit, without repeating the refused change or looping on I/O.
                    if edited
                        && self
                            .config_baseline
                            .native_agent
                            .endpoints
                            .iter()
                            .any(|old| !self.config.native_agent.endpoints.iter().any(|e| e.name == old.name))
                    {
                        self.save_config();
                    }
                }
            }
        }
        self.sync_card_reviewers();
        // A save can bring in another window's endpoints: the native tabs' waits are judged again.
        crate::dialogs::refresh_native_rows_after_save(self, &before);
        self.native_endpoints_changed(&before.endpoints);
        if self.config_damaged {
            self.configure_remote();
        } else if self.config.remote != remote {
            self.remote_adopted(&remote, Instant::now());
            crate::dialogs::refresh_remote_rows(self);
        }
        if self.config_job.is_none() {
            self.apply_pending_native_model_refreshes();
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
                format!("{error} Use Settings › Workers › Sync bridge account settings to retry."),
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

#[test]
fn failed_save_of_disabled_broad_rule_does_not_schedule_another_save() {
    use claude_switch_core::{Refusal, config};
    let dir = crate::testing::Scratch::created("cs-broad-command-save");
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![config::Endpoint {
        name: "Claude".into(),
        base_url: "https://example.invalid".into(),
        format: config::NativeFormat::Anthropic,
        models: vec![config::NativeModel { id: "sonnet".into(), ..Default::default() }],
        ..Default::default()
    }];
    st.config.native_agent.rules = vec![config::NativeRule {
        folder: None,
        folder_id: None,
        kind: config::NativeRuleKind::Command,
        pattern: "python".into(),
        match_kind: config::NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    }];
    let disk = st.config.clone();
    st.config_baseline = disk.clone();
    let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_native_mode(tab, crate::native_chat_tab::NativeMode::Ask);
    assert!(st.config.native_agent.rules[0].disabled);
    let sent = st.config.clone();

    // Apply exactly one failed completion. A second save should be observable, not run inline.
    crate::save_queue::set_threaded(true);
    st.config_applied(&sent, Some(Err(Box::new((Refusal::Io("disk full".into()), (disk, false))))));
    crate::save_queue::set_threaded(false);
    assert!(st.config_job.is_none(), "a failed write must not enqueue another save");
    assert!(st.info.as_ref().is_some_and(|i| i.message().contains("disk full")));
    let rules = st.native_live_rules(tab).unwrap();
    assert!(!rules.read().unwrap().allows(
        &dir,
        claude_switch_agent::command_safety::Shell::here(),
        "Bash",
        &serde_json::json!({"command": "python script.py"}),
    ));
}
