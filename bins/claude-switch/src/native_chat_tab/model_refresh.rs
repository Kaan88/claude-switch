//! Background refresh of native agent endpoint model lists: once at app start, and again when a
//! native tab's model picker opens if an endpoint's list is older than [`STALE_AFTER`].
//!
//! Reuses the same read path (`config_for` + `probe::models_named`) and merge
//! (`dialogs::merge_native_models`) as Settings › Native agent › "Read models", so manual context
//! windows and typed models stay intact. Failures never raise a dialog: the saved list stays in
//! place and the model picker shows [`REFRESH_FAILED_NOTE`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use claude_switch_agent::probe::Listed;
use claude_switch_core::config::Endpoint;
use mdshared_app::job::Job;

use super::config_for;
use crate::source::Source;
use crate::state::AppState;

/// How long a read model list stays fresh before opening the model picker refreshes it again.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Small note shown in the model picker when a background refresh failed.
pub(crate) const REFRESH_FAILED_NOTE: &str = "Couldn't refresh models";

struct InFlight {
    snapshot: Endpoint,
    job: Job<Result<Vec<Listed>, String>>,
}

/// Per-endpoint model refresh state kept on [`AppState`].
#[derive(Default)]
pub(crate) struct State {
    /// Last successful read per endpoint name, paired with its identity fingerprint.
    last_read: HashMap<String, (Instant, String)>,
    /// Endpoints whose latest background refresh failed (name -> identity fingerprint).
    failed: HashMap<String, String>,
    /// In-flight background refresh jobs, keyed by endpoint name.
    jobs: HashMap<String, InFlight>,
}

impl State {
    /// Whether `endpoint`'s model list has never been read or is older than [`STALE_AFTER`].
    pub(crate) fn is_stale(&self, endpoint: &Endpoint, now: Instant) -> bool {
        let fp = endpoint.identity_fingerprint();
        match self.last_read.get(&endpoint.name) {
            Some((at, saved_fp)) if *saved_fp == fp => now.saturating_duration_since(*at) >= STALE_AFTER,
            _ => true,
        }
    }

    pub(crate) fn note_read(&mut self, endpoint: &Endpoint, now: Instant) {
        self.last_read.insert(endpoint.name.clone(), (now, endpoint.identity_fingerprint()));
        self.failed.remove(&endpoint.name);
    }

    pub(crate) fn cancel(&mut self, name: &str) {
        self.jobs.remove(name);
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.jobs.len()
    }
}

/// Whether `endpoint` can be queried for its model list automatically.
fn refreshable(endpoint: &Endpoint) -> bool {
    if endpoint.base_url.trim().is_empty() {
        return false;
    }
    if let Some(p) = &endpoint.provider
        && (p.key_pending || claude_switch_agent::providers::find(&p.id).is_none())
    {
        return false;
    }
    true
}

/// Reads an endpoint's model list off the window thread using the same path as Settings › Native
/// agent › "Read models".
pub(crate) fn read_endpoint_models(source: &Source, endpoint: &Endpoint) -> Result<Vec<Listed>, String> {
    let model = endpoint.models.first().map(|m| m.id.as_str()).unwrap_or_default();
    let mut config = config_for(source, endpoint, model, None)?;
    config.effort = claude_switch_agent::Effort::Low;
    let named = endpoint.provider.as_ref().map_or(&[][..], |p| p.typed.as_slice());
    claude_switch_agent::probe::models_named(&config, named)
}

impl AppState {
    /// Starts a background refresh for every enabled endpoint once at app start.
    pub(crate) fn refresh_native_models_on_start(&mut self) {
        if self.source.is_demo() {
            return;
        }
        let endpoints = self.config.native_agent.endpoints.clone();
        for endpoint in endpoints {
            self.start_native_model_refresh(endpoint);
        }
    }

    /// Starts a background refresh for every enabled endpoint whose model list is stale at `now`.
    pub(crate) fn refresh_stale_native_models(&mut self, now: Instant) {
        if self.source.is_demo() {
            return;
        }
        let stale: Vec<Endpoint> = self
            .config
            .native_agent
            .endpoints
            .iter()
            .filter(|e| self.native_model_refresh.is_stale(e, now))
            .cloned()
            .collect();
        for endpoint in stale {
            self.start_native_model_refresh(endpoint);
        }
    }

    fn start_native_model_refresh(&mut self, endpoint: Endpoint) {
        if !refreshable(&endpoint)
            || self.native_model_refresh.jobs.contains_key(&endpoint.name)
            || self.native_page.key_is_changing(&endpoint.secret())
            || self.native_page.job_running_for(&endpoint.name)
        {
            return;
        }
        let name = endpoint.name.clone();
        let snapshot = endpoint.clone();
        let source = self.source.clone();
        if let Ok(job) = Job::start(self.wake_fn(), move |_, _| read_endpoint_models(&source, &endpoint)) {
            self.native_model_refresh.jobs.insert(name, InFlight { snapshot, job });
        }
    }

    /// Collects finished background model refreshes, merging successful lists into config and
    /// syncing open native tabs. Returns `true` when config or a tab's picker state changed.
    pub(crate) fn take_native_model_refreshes(&mut self, now: Instant) -> bool {
        let done: Vec<_> = self
            .native_model_refresh
            .jobs
            .iter()
            .filter_map(|(name, flight)| flight.job.finished().map(|result| (name.clone(), result)))
            .collect();
        if done.is_empty() {
            return false;
        }
        let before = self.config.native_agent.endpoints.clone();
        let mut config_changed = false;
        let mut state_changed = false;
        for (name, result) in done {
            let Some(flight) = self.native_model_refresh.jobs.remove(&name) else { continue };
            let Some(endpoint) = self.config.native_agent.endpoints.iter_mut().find(|e| e.fits(&flight.snapshot))
            else {
                self.native_model_refresh.failed.remove(&name);
                continue;
            };
            match result {
                Some(Ok(listed)) => {
                    let merged = crate::dialogs::merge_native_models(endpoint, listed);
                    if endpoint.models != merged {
                        endpoint.models = merged;
                        config_changed = true;
                    }
                    let cleared_fail = self.native_model_refresh.failed.remove(&endpoint.name).is_some();
                    self.native_model_refresh
                        .last_read
                        .insert(endpoint.name.clone(), (now, endpoint.identity_fingerprint()));
                    state_changed |= cleared_fail;
                }
                Some(Err(_)) | None => {
                    let fp = endpoint.identity_fingerprint();
                    let prev = self.native_model_refresh.failed.insert(endpoint.name.clone(), fp.clone());
                    state_changed |= prev.as_deref() != Some(fp.as_str());
                }
            }
        }
        if config_changed {
            if !self.config_damaged {
                self.save_config();
            }
            crate::dialogs::refresh_native_endpoint_rows(self, &before);
            self.native_endpoints_changed(&before);
            state_changed = true;
        } else if state_changed {
            self.sync_open_native_models();
        }
        state_changed
    }

    /// Records a successful manual "Read models" from Settings so the picker treats it as fresh.
    pub(crate) fn note_native_models_read(&mut self, endpoint: &Endpoint, now: Instant) {
        self.native_model_refresh.note_read(endpoint, now);
    }

    /// Cancels an in-flight background refresh for `name` when Settings starts its own job for it.
    pub(crate) fn cancel_native_model_refresh(&mut self, name: &str) {
        self.native_model_refresh.cancel(name);
    }

    /// Small note for the model picker when any current endpoint's latest refresh failed.
    pub(crate) fn native_model_refresh_note(&self) -> Option<String> {
        let endpoints = &self.config.native_agent.endpoints;
        let failed: Vec<&str> = endpoints
            .iter()
            .filter(|e| self.native_model_refresh.failed.get(&e.name).is_some_and(|fp| *fp == e.identity_fingerprint()))
            .map(|e| e.name.as_str())
            .collect();
        if failed.is_empty() {
            return None;
        }
        if endpoints.len() == 1 || failed.len() == endpoints.len() {
            Some(REFRESH_FAILED_NOTE.to_owned())
        } else {
            Some(format!("{REFRESH_FAILED_NOTE} ({})", failed.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_core::Roots;
    use claude_switch_core::config::{NativeFormat, NativeModel};
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    use std::sync::atomic::Ordering;

    fn real_app(name: &str, endpoints: Vec<Endpoint>) -> (AppState, Roots, crate::testing::Scratch) {
        let scratch = crate::testing::Scratch::new(&format!("cs-fresh-models-{name}"));
        let dir = scratch.to_path_buf();
        let roots = Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        std::fs::create_dir_all(&roots.home).unwrap();
        std::fs::create_dir_all(&roots.appdata).unwrap();
        let mut cfg = claude_switch_core::config::load(&roots);
        cfg.native_agent.endpoints = endpoints;
        claude_switch_core::config::save(&roots, &cfg).unwrap();
        let st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        (st, roots, scratch)
    }

    fn unique_name(tag: &str) -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        format!("cs-test-gw-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn gateway(name: &str, url: &str, models: Vec<NativeModel>) -> Endpoint {
        Endpoint {
            name: name.into(),
            format: NativeFormat::Anthropic,
            base_url: url.into(),
            models,
            ..Endpoint::default()
        }
    }

    fn wait_refreshes(st: &mut AppState, now: Instant) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut changed = false;
        while st.native_model_refresh.in_flight() > 0 {
            changed |= st.take_native_model_refreshes(now);
            if st.native_model_refresh.in_flight() == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "background model refresh did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        changed |= st.take_native_model_refreshes(now);
        st.drain_config();
        changed
    }

    fn open_tab(st: &mut AppState, folder: &std::path::Path) -> u64 {
        let id = st.open_native_agent_tab(folder, None, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            st.drain_opencode_chats(Instant::now());
            if let Some(crate::opencode_chat::types::LinkState::Unsupported { why, .. }) = st
                .tabs
                .get(id)
                .and_then(|t| t.opencode_chat.as_ref())
                .and_then(|p| p.attention_status())
                .map(|s| &s.link)
            {
                panic!("native tab failed to open: {why}");
            }
            if st.native_meter(id).is_some_and(|m| m.idle.load(Ordering::Relaxed)) {
                return id;
            }
            assert!(Instant::now() < deadline, "native tab did not become ready");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Opens the tab's model picker through the real `/model` + Enter input path so
    /// `HostAction::NativeModelPickerOpened` runs exactly as it does in the window.
    fn open_model_picker(st: &mut AppState, tab_id: u64, now: Instant) {
        let out = {
            let pane = st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
            let _ = pane.paste(now, "/model", None);
            pane.key(now, &KeyPress { name: Some(KeyName::Enter), text: None, mods: Mods::default(), repeat: false })
        };
        st.finish_opencode_input(tab_id, now, out);
    }

    fn picker_rows(st: &AppState, tab_id: u64) -> Vec<(String, bool)> {
        st.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap().model_picker_rows().expect("model picker open")
    }

    #[test]
    fn startup_refresh_updates_config_and_preserves_manual_windows() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(
            200,
            serde_json::json!({
                "data": [
                    {"id": "kept-model", "context_window": 999_000},
                    {
                        "id": "fresh-model",
                        "context_window": 250_000,
                        "capabilities": {"effort": {"low": {"supported": true}, "high": {"supported": true}}}
                    }
                ]
            }),
        );
        let name = unique_name("startup");
        let ep = gateway(
            &name,
            &fake.url,
            vec![
                NativeModel {
                    id: "kept-model".into(),
                    context_window: Some(123_456),
                    manual_window: true,
                    efforts: Vec::new(),
                },
                NativeModel { id: "removed-model".into(), ..NativeModel::default() },
            ],
        );
        let (mut st, roots, _scratch) = real_app("startup", vec![ep]);
        let now = Instant::now();
        st.refresh_native_models_on_start();
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        assert!(wait_refreshes(&mut st, now));

        let expected = vec![
            NativeModel {
                id: "kept-model".into(),
                context_window: Some(123_456),
                manual_window: true,
                efforts: Vec::new(),
            },
            NativeModel {
                id: "fresh-model".into(),
                context_window: Some(250_000),
                manual_window: false,
                efforts: vec!["low".into(), "high".into()],
            },
        ];
        assert_eq!(st.config.native_agent.endpoints[0].models, expected);
        assert_eq!(claude_switch_core::config::load(&roots).native_agent.endpoints[0].models, expected);
        assert!(st.info.is_none(), "no error dialog on startup refresh");
    }

    #[test]
    fn picker_reads_live_config_without_reopening_tab_and_updates_while_open() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(200, serde_json::json!({"data": [{"id": "alpha"}, {"id": "beta"}]}));
        let name = unique_name("live-picker");
        let ep = gateway(&name, &fake.url, vec![NativeModel { id: "alpha".into(), ..NativeModel::default() }]);
        let (mut st, roots, _scratch) = real_app("live-picker", vec![ep]);
        let tab = open_tab(&mut st, &roots.home);
        let t0 = Instant::now();
        // Mark fresh at t0, then mutate config directly (simulating another refresh/edit) without reopening tab.
        let snapshot = st.config.native_agent.endpoints[0].clone();
        st.note_native_models_read(&snapshot, t0);
        st.config.native_agent.endpoints[0]
            .models
            .push(NativeModel { id: "added-live".into(), ..NativeModel::default() });

        open_model_picker(&mut st, tab, t0 + Duration::from_secs(5));
        assert_eq!(st.native_model_refresh.in_flight(), 0, "fresh list does not re-fetch");
        let rows = picker_rows(&st, tab);
        assert_eq!(rows, vec![("alpha".into(), true), ("added-live".into(), true)]);

        // Close the picker, then advance past 10 minutes and update the gateway; reopening the
        // picker starts a background refresh and updates the open picker in place when it finishes.
        let esc = KeyPress { name: Some(KeyName::Escape), text: None, mods: Mods::default(), repeat: false };
        let close =
            st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().key(t0 + Duration::from_secs(6), &esc);
        st.finish_opencode_input(tab, t0 + Duration::from_secs(6), close);

        fake.set_models(200, serde_json::json!({"data": [{"id": "alpha"}, {"id": "gamma-fresh"}]}));
        let t_stale = t0 + STALE_AFTER;
        open_model_picker(&mut st, tab, t_stale);
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        assert!(wait_refreshes(&mut st, t_stale));
        let rows = picker_rows(&st, tab);
        assert_eq!(rows, vec![("alpha".into(), true), ("gamma-fresh".into(), true)]);
    }

    #[test]
    fn stale_time_logic_refreshes_only_when_older_than_ten_minutes_or_endpoint_changed() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(200, serde_json::json!({"data": [{"id": "m1"}]}));
        let name = unique_name("stale");
        let ep = gateway(&name, &fake.url, vec![NativeModel { id: "m1".into(), ..NativeModel::default() }]);
        let (mut st, _roots, _scratch) = real_app("stale", vec![ep.clone()]);
        let t0 = Instant::now();

        assert!(st.native_model_refresh.is_stale(&ep, t0), "never read is stale");
        st.refresh_stale_native_models(t0);
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        // Calling again while already in flight never spawns a duplicate job.
        st.refresh_stale_native_models(t0);
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        wait_refreshes(&mut st, t0);

        let before_ten = t0 + STALE_AFTER - Duration::from_secs(1);
        assert!(!st.native_model_refresh.is_stale(&ep, before_ten));
        st.refresh_stale_native_models(before_ten);
        assert_eq!(st.native_model_refresh.in_flight(), 0, "under 10m stays fresh");

        let at_ten = t0 + STALE_AFTER;
        assert!(st.native_model_refresh.is_stale(&ep, at_ten));
        st.refresh_stale_native_models(at_ten);
        assert_eq!(st.native_model_refresh.in_flight(), 1, "at 10m refreshes again");
        wait_refreshes(&mut st, at_ten);

        // Changing the endpoint address invalidates freshness immediately.
        st.config.native_agent.endpoints[0].base_url = format!("{}/other", fake.url);
        let moved = st.config.native_agent.endpoints[0].clone();
        assert!(st.native_model_refresh.is_stale(&moved, at_ten + Duration::from_secs(1)));
    }

    #[test]
    fn failure_keeps_old_list_without_error_dialog_and_shows_picker_note() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(500, serde_json::json!({"error": "gateway down"}));
        let initial = vec![NativeModel { id: "saved-model".into(), ..NativeModel::default() }];
        let name = unique_name("failure");
        let ep = gateway(&name, &fake.url, initial.clone());
        let (mut st, roots, _scratch) = real_app("failure", vec![ep]);
        let tab = open_tab(&mut st, &roots.home);
        let t0 = Instant::now();

        st.refresh_native_models_on_start();
        wait_refreshes(&mut st, t0);

        assert_eq!(st.config.native_agent.endpoints[0].models, initial, "old list kept on failure");
        assert!(st.info.is_none(), "no error dialog on background failure");
        assert_eq!(st.native_model_refresh_note().as_deref(), Some(REFRESH_FAILED_NOTE));

        open_model_picker(&mut st, tab, t0 + Duration::from_secs(1));
        let rows = picker_rows(&st, tab);
        assert_eq!(rows, vec![("saved-model".into(), true), (REFRESH_FAILED_NOTE.into(), false)]);
        // Drain the retry spawned by opening the picker on a stale/failed list while still offline.
        wait_refreshes(&mut st, t0 + Duration::from_secs(2));
        assert_eq!(st.config.native_agent.endpoints[0].models, initial);
        assert!(st.info.is_none());

        // Once the gateway recovers, the failure note clears and the fresh list appears.
        fake.set_models(200, serde_json::json!({"data": [{"id": "saved-model"}, {"id": "recovered"}]}));
        st.refresh_stale_native_models(t0 + Duration::from_secs(3));
        assert!(wait_refreshes(&mut st, t0 + Duration::from_secs(3)));
        assert!(st.native_model_refresh_note().is_none());
        let rows = picker_rows(&st, tab);
        assert_eq!(rows, vec![("saved-model".into(), true), ("recovered".into(), true)]);
    }

    #[test]
    fn vanished_current_model_stays_selected_marked_not_listed_and_keeps_working() {
        let fake = FakeModel::start(vec![fake::anthropic_turn(&["Still answering."], &[], Tokens::default())]);
        fake.set_models(200, serde_json::json!({"data": [{"id": "replacement"}]}));
        let name = unique_name("vanished");
        let ep = gateway(
            &name,
            &fake.url,
            vec![NativeModel { id: "vanished".into(), context_window: Some(64_000), ..NativeModel::default() }],
        );
        let (mut st, roots, _scratch) = real_app("vanished", vec![ep]);
        let tab = open_tab(&mut st, &roots.home);
        let t0 = Instant::now();

        st.refresh_native_models_on_start();
        assert!(wait_refreshes(&mut st, t0));
        st.drain_opencode_chats(t0);

        // Config now lists only the replacement, but the open tab stays on `vanished`.
        assert_eq!(
            st.config.native_agent.endpoints[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["replacement"]
        );
        assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().model, "vanished");
        assert!(!st.native_meter(tab).unwrap().endpoint_changed.load(Ordering::Acquire));

        let status = st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert_eq!(status.model.as_ref().map(|m| m.id.as_str()), Some("vanished"));
        assert!(status.native_model_unlisted);

        open_model_picker(&mut st, tab, t0 + Duration::from_secs(1));
        let rows = picker_rows(&st, tab);
        assert_eq!(rows, vec![("replacement".into(), true), ("vanished (not listed)".into(), true)]);

        // The vanished current model still works until the user switches away.
        let session = st.native_session(tab).unwrap();
        assert!(session.send_with_id("msg_vanished".into(), "Are you still there?"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while fake.model_requests().is_empty() || session.is_running() {
            st.drain_opencode_chats(Instant::now());
            assert!(Instant::now() < deadline, "turn on vanished model did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(fake.model_requests().len(), 1);
        assert_eq!(fake.model_requests()[0].json()["model"], "vanished");

        // Switching to the replacement model clears the unlisted marker.
        st.switch_native_model(
            tab,
            crate::opencode_chat::types::ModelRef { provider: name, id: "replacement".into(), variant: None },
        )
        .unwrap();
        st.drain_opencode_chats(Instant::now());
        assert_eq!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().model, "replacement");
        let status = st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert!(!status.native_model_unlisted);
    }
}
