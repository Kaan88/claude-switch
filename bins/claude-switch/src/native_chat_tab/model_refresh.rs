//! Background refresh of native agent endpoint model lists: once at app start, and again when a
//! native tab's model picker opens if an endpoint's list is older than [`STALE_AFTER`].
//!
//! Reuses the same read path (`config_for` + `probe::models_named`) and merge
//! (`dialogs::merge_native_models`) as Settings › Native agent › "Read models", so manual context
//! windows and typed models stay intact. Failures never raise a dialog: the saved list stays in
//! place and the model picker shows [`REFRESH_FAILED_NOTE`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use claude_switch_agent::probe::ModelRead;
use claude_switch_core::config::Endpoint;
use mdshared_app::job::Job;

use super::config_for;
use crate::source::Source;
use crate::state::AppState;

/// How long a read model list stays fresh before opening the model picker refreshes it again.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Small note shown in the model picker when a background refresh failed.
pub(crate) const REFRESH_FAILED_NOTE: &str = "Couldn't refresh models";

const SIGN_IN_NOTE: &str = "Sign in to ChatGPT";

pub(super) fn signed_out(endpoint: &Endpoint) -> bool {
    endpoint.chatgpt && crate::chatgpt_login::signed_out(&endpoint.name)
}

/// Structural identity of an endpoint for model-refresh generations. Any change to the address,
/// format, key variable, provider values, typed models, or env-origin verification status advances
/// the endpoint's generation automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EndpointStamp {
    fingerprint: String,
    typed: Vec<String>,
    env_origin_unverified: bool,
}

impl EndpointStamp {
    fn of(endpoint: &Endpoint) -> Self {
        Self {
            fingerprint: endpoint.identity_fingerprint(),
            typed: endpoint.provider.as_ref().map_or_else(Vec::new, |p| p.typed.clone()),
            env_origin_unverified: endpoint.env_origin_unverified,
        }
    }
}

struct InFlight {
    snapshot: Endpoint,
    generation: u64,
    job: Job<Result<ModelRead, String>>,
}

#[derive(Clone)]
struct FinishedRefresh {
    snapshot: Endpoint,
    generation: u64,
    at: Instant,
    result: Option<Result<ModelRead, String>>,
}

/// Per-endpoint model refresh state kept on [`AppState`].
#[derive(Default)]
pub(crate) struct State {
    // Different windows share the store, not their grant cache. Coalesce rapid
    // picker opens, remembering one more read after a check already in progress.
    accounts: Option<Job<Vec<Endpoint>>>,
    check_again: bool,
    next_generation: u64,
    /// Current generation per endpoint name, paired with its last observed stamp.
    generations: HashMap<String, (u64, EndpointStamp)>,
    /// Last successful live read per endpoint name, paired with its generation.
    last_read: HashMap<String, (Instant, u64)>,
    /// Endpoints whose latest background refresh failed (name -> generation).
    failed: HashMap<String, u64>,
    /// In-flight background refresh jobs, keyed by endpoint name.
    jobs: HashMap<String, InFlight>,
    /// Completed background refreshes waiting for an outstanding config save or the open Native
    /// agent Settings page to finish.
    pending: Vec<FinishedRefresh>,
    /// The refreshes the settings save under way holds, and nothing else: refused because another
    /// window changed the endpoints meanwhile, they are applied again to that window's settings.
    saving: Vec<FinishedRefresh>,
}

impl State {
    /// A save of the settings ended. True when it was only of refreshes and another window's
    /// change refused it: they wait again, and there is nothing to tell the user.
    pub(crate) fn save_ended(&mut self, refused: bool) -> bool {
        let saving = std::mem::take(&mut self.saving);
        if !refused || saving.is_empty() {
            return false;
        }
        for finished in saving {
            if !self.pending.iter().any(|p| p.snapshot.name == finished.snapshot.name) {
                self.pending.push(finished);
            }
        }
        true
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    fn current_generation(&self, endpoint: &Endpoint) -> Option<u64> {
        let stamp = EndpointStamp::of(endpoint);
        self.generations.get(&endpoint.name).and_then(|(generation, saved)| (*saved == stamp).then_some(*generation))
    }

    pub(crate) fn generation_of(&mut self, endpoint: &Endpoint) -> u64 {
        let stamp = EndpointStamp::of(endpoint);
        if let Some((generation, saved)) = self.generations.get(&endpoint.name)
            && *saved == stamp
        {
            return *generation;
        }
        let generation = self.alloc_generation();
        self.generations.insert(endpoint.name.clone(), (generation, stamp));
        self.last_read.remove(&endpoint.name);
        self.failed.remove(&endpoint.name);
        generation
    }

    /// Bumps `name`'s generation (e.g. credential changed, endpoint removed/recreated, typed
    /// models edited) so any older in-flight read or freshness/failure record is ignored.
    pub(crate) fn bump(&mut self, name: &str) {
        let generation = self.alloc_generation();
        if let Some((slot, _)) = self.generations.get_mut(name) {
            *slot = generation;
        }
        self.last_read.remove(name);
        self.failed.remove(name);
        self.pending.retain(|p| p.snapshot.name != name);
    }

    /// Whether `endpoint`'s model list has never been read for its current generation or is older
    /// than [`STALE_AFTER`].
    pub(crate) fn is_stale(&self, endpoint: &Endpoint, now: Instant) -> bool {
        let Some(generation) = self.current_generation(endpoint) else {
            return true;
        };
        match self.last_read.get(&endpoint.name) {
            Some((at, saved_gen)) if *saved_gen == generation => now.saturating_duration_since(*at) >= STALE_AFTER,
            _ => true,
        }
    }

    pub(crate) fn note_read(&mut self, endpoint: &Endpoint, now: Instant) {
        let generation = self.generation_of(endpoint);
        self.last_read.insert(endpoint.name.clone(), (now, generation));
        self.failed.remove(&endpoint.name);
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.jobs.len()
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

/// Whether `endpoint` can be queried for its model list automatically.
pub(crate) fn refreshable(endpoint: &Endpoint) -> bool {
    if endpoint.base_url.trim().is_empty() || signed_out(endpoint) {
        return false;
    }
    // Never send an env-var API key automatically to an origin the user just changed until they
    // read models or test it by hand at that origin.
    if endpoint.env_origin_unverified {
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
/// agent › "Read models", reporting whether static fallback data was returned.
pub(crate) fn read_endpoint_models_checked(source: &Source, endpoint: &Endpoint) -> Result<ModelRead, String> {
    let model = endpoint.models.first().map(|m| m.id.as_str()).unwrap_or_default();
    let mut config = config_for(source, endpoint, model, None)?;
    config.effort = Some(claude_switch_agent::Effort::Low);
    let named = endpoint.provider.as_ref().map_or(&[][..], |p| p.typed.as_slice());
    claude_switch_agent::probe::models_named_checked(&config, named)
}

impl AppState {
    pub(crate) fn native_settings_open(&self) -> bool {
        matches!(
            &self.dialog,
            Some(crate::dialogs::Dialog::Settings(settings)) if crate::dialogs::is_native_settings_page(settings.category())
        )
    }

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
        self.check_picker_accounts();
        let stale: Vec<Endpoint> = self
            .config
            .native_agent
            .endpoints
            .iter()
            .filter(|e| !e.chatgpt && self.native_model_refresh.is_stale(e, now))
            .cloned()
            .collect();
        for endpoint in stale {
            self.start_native_model_refresh(endpoint);
        }
    }

    fn check_picker_accounts(&mut self) {
        let Source::Real(roots) = &self.source else { return };
        if self.native_model_refresh.accounts.is_some() {
            self.native_model_refresh.check_again = true;
            return;
        }
        let endpoints: Vec<_> = self.config.native_agent.endpoints.iter().filter(|e| e.chatgpt).cloned().collect();
        if endpoints.is_empty() {
            return;
        }
        let roots = roots.clone();
        self.native_model_refresh.accounts = Job::start(self.wake_fn(), move |_, _| {
            endpoints
                .into_iter()
                .filter(|e| matches!(crate::chatgpt_login::read(&roots, &e.name), Ok(Some(_))))
                .collect()
        })
        .ok();
    }

    fn take_picker_accounts(&mut self, now: Instant) -> bool {
        let Some(result) = self.native_model_refresh.accounts.as_ref().and_then(Job::finished) else { return false };
        self.native_model_refresh.accounts = None;
        if std::mem::take(&mut self.native_model_refresh.check_again) {
            self.check_picker_accounts();
        }
        for snapshot in result.into_iter().flatten() {
            if let Some(endpoint) = self.config.native_agent.endpoints.iter().find(|e| e.fits(&snapshot))
                && self.native_model_refresh.is_stale(endpoint, now)
            {
                self.start_native_model_refresh(endpoint.clone());
            }
        }
        self.sync_open_native_models()
    }

    // An open chat holds its own Arc to the ended grant. Reopen through the
    // normal history checkpoint and idle gates, preserving a pending user pick.
    pub(super) fn queue_chatgpt_rebind(&self, id: u64, live: &super::Live) {
        let Some(session) = live.meter.session() else { return };
        if !session.chatgpt_sign_in_ended()
            || live.meter.is_selection_invalid()
            || live.meter.change_refused().is_some()
        {
            return;
        }
        // The endpoint remains usable for local operations after sign-out. Only a
        // cached sign-in for the same account can replace the session automatically.
        let Ok(endpoint) = self.bound_endpoint(live) else { return };
        if !endpoint.chatgpt
            || !matches!(crate::chatgpt_login::cached(&endpoint.name), Ok(Some(next)) if session.same_chatgpt_account(&next))
        {
            return;
        }
        let Some(native) = self.tabs.get(id).and_then(|t| t.native.as_ref()) else { return };
        let mut pending = live.meter.switch.lock().unwrap();
        if pending.is_none() {
            *live.meter.picked_sign_in.lock().unwrap() = Default::default();
            *pending = Some(super::ModelRef {
                provider: endpoint.name.clone(),
                id: native.model.clone(),
                variant: native.effort.clone(),
            });
            session.switching(true);
        }
    }

    fn start_native_model_refresh(&mut self, endpoint: Endpoint) {
        if !refreshable(&endpoint)
            || self.native_page.key_is_changing(&endpoint.secret())
            || self.native_page.job_running_for(&endpoint.name)
        {
            return;
        }
        let generation = self.native_model_refresh.generation_of(&endpoint);
        if self
            .native_model_refresh
            .jobs
            .get(&endpoint.name)
            .is_some_and(|flight| flight.generation == generation && flight.snapshot.fits(&endpoint))
        {
            return;
        }
        let name = endpoint.name.clone();
        let snapshot = endpoint.clone();
        let source = self.source.clone();
        if let Ok(job) = Job::start(self.wake_fn(), move |_, _| read_endpoint_models_checked(&source, &endpoint)) {
            self.native_model_refresh.jobs.insert(name, InFlight { snapshot, generation, job });
        }
    }

    /// Collects finished background model refreshes and applies them when no config save is in
    /// flight and the Native agent Settings page is not open. Returns `true` when config or a
    /// tab's picker state changed.
    pub(crate) fn take_native_model_refreshes(&mut self, now: Instant) -> bool {
        let accounts_changed = self.take_picker_accounts(now);
        let done: Vec<_> = self
            .native_model_refresh
            .jobs
            .iter()
            .filter_map(|(name, flight)| flight.job.finished().map(|result| (name.clone(), result)))
            .collect();
        for (name, result) in done {
            let Some(flight) = self.native_model_refresh.jobs.remove(&name) else { continue };
            self.native_model_refresh.pending.retain(|p| p.snapshot.name != name);
            self.native_model_refresh.pending.push(FinishedRefresh {
                snapshot: flight.snapshot,
                generation: flight.generation,
                at: now,
                result,
            });
        }
        self.apply_pending_native_model_refreshes() || accounts_changed
    }

    /// Applies any held background model refreshes once no config save is outstanding and the
    /// Native agent Settings page is closed.
    pub(crate) fn apply_pending_native_model_refreshes(&mut self) -> bool {
        if self.native_model_refresh.pending.is_empty() || self.config_job.is_some() || self.native_settings_open() {
            return false;
        }
        let pending = std::mem::take(&mut self.native_model_refresh.pending);
        let before = self.config.native_agent.endpoints.clone();
        // With other changes still to be saved, the save is not only of the refreshes.
        let alone = if self.config_is_saved() { pending.clone() } else { Vec::new() };
        let mut config_changed = false;
        let mut state_changed = false;
        for finished in pending {
            let Some(index) = self
                .config
                .native_agent
                .endpoints
                .iter()
                .position(|e| e.name == finished.snapshot.name && e.fits(&finished.snapshot))
            else {
                self.native_model_refresh.failed.remove(&finished.snapshot.name);
                continue;
            };
            let current_gen = {
                let endpoint = &self.config.native_agent.endpoints[index];
                self.native_model_refresh.generation_of(endpoint)
            };
            if current_gen != finished.generation {
                // Drop stale-generation results without updating config, freshness, or failure state.
                continue;
            }
            let endpoint = &mut self.config.native_agent.endpoints[index];
            if signed_out(endpoint) {
                self.native_model_refresh.failed.remove(&endpoint.name);
                state_changed = true;
                continue;
            }
            match finished.result {
                Some(Ok(read)) if !read.fallback && !read.models.is_empty() => {
                    config_changed |= crate::dialogs::merge_native_models(&mut self.config.native_agent, index, read);
                    let endpoint = &self.config.native_agent.endpoints[index];
                    let cleared_fail = self.native_model_refresh.failed.remove(&endpoint.name).is_some();
                    self.native_model_refresh.last_read.insert(endpoint.name.clone(), (finished.at, current_gen));
                    state_changed |= cleared_fail;
                }
                // Static catalogue fallback, an empty list or any request error keeps the old
                // list, shows the picker note, and never marks the endpoint fresh.
                Some(Ok(_)) | Some(Err(_)) | None => {
                    let prev = self.native_model_refresh.failed.insert(endpoint.name.clone(), current_gen);
                    state_changed |= prev != Some(current_gen);
                }
            }
        }
        if config_changed {
            if !self.config_damaged {
                self.native_model_refresh.saving = alone;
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

    /// Reuses an identical in-flight background refresh for `endpoint` when the user clicks
    /// Settings › Native agent › "Read models", cancelling any older-generation read.
    pub(crate) fn take_matching_native_model_refresh(
        &mut self,
        endpoint: &Endpoint,
    ) -> Option<Job<Result<ModelRead, String>>> {
        let generation = self.native_model_refresh.generation_of(endpoint);
        let flight = self.native_model_refresh.jobs.remove(&endpoint.name)?;
        if flight.generation == generation && flight.snapshot.fits(endpoint) { Some(flight.job) } else { None }
    }

    /// Advances `name`'s generation so any older in-flight read or cached freshness is dropped.
    pub(crate) fn bump_native_endpoint_generation(&mut self, name: &str) {
        self.native_model_refresh.bump(name);
    }

    /// Records a successful live manual "Read models" from Settings so the picker treats it as fresh.
    pub(crate) fn note_native_models_read(&mut self, endpoint: &Endpoint, now: Instant) {
        self.native_model_refresh.note_read(endpoint, now);
    }

    /// Small note for the model picker when any current endpoint's latest refresh failed.
    pub(crate) fn native_model_refresh_note(&self) -> Option<String> {
        let endpoints = &self.config.native_agent.endpoints;
        let prompt = endpoints.iter().any(signed_out);
        let failed: Vec<&str> = endpoints
            .iter()
            .filter(|e| !signed_out(e))
            .filter(|e| {
                self.native_model_refresh
                    .current_generation(e)
                    .is_some_and(|generation| self.native_model_refresh.failed.get(&e.name) == Some(&generation))
            })
            .map(|e| e.name.as_str())
            .collect();
        let mut notes = Vec::new();
        if prompt {
            notes.push(SIGN_IN_NOTE.to_owned());
        }
        if !failed.is_empty() {
            notes.push(if failed.len() == endpoints.len() {
                REFRESH_FAILED_NOTE.to_owned()
            } else {
                format!("{REFRESH_FAILED_NOTE} ({})", failed.join(", "))
            });
        }
        (!notes.is_empty()).then(|| notes.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_agent::fake::{self, FakeModel, Reply, Tokens};
    use claude_switch_core::Roots;
    use claude_switch_core::config::{NativeFormat, NativeModel, Provider};
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    mod speed;

    /// Tiny HTTP server whose `/v1/models` and `/api/tags` responses can be held in flight on a
    /// channel gate for deterministic race-free tests, while `/v1/messages` answers immediately so
    /// Settings "Test" passes without blocking.
    struct GatedModelsServer {
        url: String,
        models_count: Arc<AtomicUsize>,
        arrived: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
    }

    impl GatedModelsServer {
        fn start(models_body: serde_json::Value) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind gated server");
            let url = format!("http://{}", listener.local_addr().unwrap());
            let models_count = Arc::new(AtomicUsize::new(0));
            let (arrived_tx, arrived_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let release_rx = Arc::new(Mutex::new(release_rx));
            let body = models_body.to_string();
            let count = models_count.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let count = count.clone();
                    let arrived_tx = arrived_tx.clone();
                    let release_rx = release_rx.clone();
                    let body = body.clone();
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut parts = line.split_whitespace();
                        let method = parts.next().unwrap_or_default().to_owned();
                        let path = parts.next().unwrap_or_default().to_owned();
                        let path = path.split('?').next().unwrap_or_default();
                        let mut content_len = 0usize;
                        loop {
                            let mut h = String::new();
                            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                                return;
                            }
                            let h = h.trim_end();
                            if h.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = h.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        if content_len > 0 {
                            let mut discard = vec![0u8; content_len];
                            let _ = reader.read_exact(&mut discard);
                        }
                        let resp_body = if method == "GET"
                            && (path.trim_end_matches('/').ends_with("/models")
                                || path.trim_end_matches('/').ends_with("/api/tags"))
                        {
                            count.fetch_add(1, Ordering::SeqCst);
                            let _ = arrived_tx.send(());
                            let _ = release_rx.lock().unwrap().recv();
                            body
                        } else if method == "POST" {
                            serde_json::json!({
                                "id": "msg_test",
                                "type": "message",
                                "role": "assistant",
                                "model": "test",
                                "content": [{"type": "text", "text": "ok"}],
                                "stop_reason": "end_turn",
                                "usage": {"input_tokens": 1, "output_tokens": 1}
                            })
                            .to_string()
                        } else {
                            serde_json::json!({"error": "not found"}).to_string()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    });
                }
            });
            Self { url, models_count, arrived: arrived_rx, release: release_tx }
        }

        fn models_count(&self) -> usize {
            self.models_count.load(Ordering::SeqCst)
        }
    }

    struct ThreadedSaveGuard;
    impl ThreadedSaveGuard {
        fn enter() -> Self {
            crate::save_queue::set_threaded(true);
            Self
        }
    }
    impl Drop for ThreadedSaveGuard {
        fn drop(&mut self) {
            crate::save_queue::set_threaded(false);
        }
    }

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
        while st.native_model_refresh.in_flight() > 0 || st.native_model_refresh.accounts.is_some() {
            changed |= st.take_native_model_refreshes(now);
            if st.native_model_refresh.in_flight() == 0 && st.native_model_refresh.accounts.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "background model refresh did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        changed |= st.take_native_model_refreshes(now);
        st.drain_config();
        changed
    }

    fn wait_native_page_job(st: &mut AppState) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while st.native_page.has_job() {
            if crate::dialogs::native_settings_take_job(st) {
                break;
            }
            assert!(Instant::now() < deadline, "native Settings job did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        st.drain_config();
    }

    fn wait_tab_ready(st: &mut AppState, id: u64) {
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
                return;
            }
            assert!(Instant::now() < deadline, "native tab did not become ready");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn open_tab(st: &mut AppState, folder: &std::path::Path) -> u64 {
        let id = st.open_native_agent_tab(folder, None, None).unwrap();
        wait_tab_ready(st, id);
        id
    }

    /// Submits text through the normal chat pane input path (paste + Enter + `finish_opencode_input`).
    fn submit_pane_input(st: &mut AppState, tab_id: u64, now: Instant, text: &str) {
        let out = {
            let pane = st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
            let _ = pane.paste(now, text, None);
            pane.key(now, &KeyPress { name: Some(KeyName::Enter), text: None, mods: Mods::default(), repeat: false })
        };
        st.finish_opencode_input(tab_id, now, out);
    }

    /// Opens the tab's model picker through the real `/model` + Enter input path so
    /// `HostAction::NativeModelPickerOpened` runs exactly as it does in the window.
    fn open_model_picker(st: &mut AppState, tab_id: u64, now: Instant) {
        submit_pane_input(st, tab_id, now, "/model");
    }

    fn picker_rows(st: &AppState, tab_id: u64) -> Vec<(String, bool)> {
        st.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap().model_picker_rows().expect("model picker open")
    }

    fn existing_env_var() -> String {
        for name in ["USERNAME", "USER", "HOME", "COMPUTERNAME", "PATH"] {
            if std::env::var(name).is_ok_and(|v| !v.is_empty()) {
                return name.to_owned();
            }
        }
        panic!("no standard environment variable present");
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
                    window: claude_switch_core::config::ModelWindow { typed: Some(123_456), ..Default::default() },
                    efforts: Vec::new(),
                    image_input: None,
                    gateway_provider: None,
                    default_effort: None,
                },
                NativeModel { id: "removed-model".into(), ..NativeModel::default() },
                NativeModel {
                    id: "away-model".into(),
                    window: claude_switch_core::config::ModelWindow { typed: Some(77_000), ..Default::default() },
                    ..NativeModel::default()
                },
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
                window: claude_switch_core::config::ModelWindow {
                    typed: Some(123_456),
                    reported: Some(999_000),
                    ..Default::default()
                },
                efforts: Vec::new(),
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            },
            NativeModel {
                id: "fresh-model".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(250_000), ..Default::default() },
                efforts: vec!["low".into(), "high".into()],
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            },
            NativeModel {
                id: "away-model".into(),
                window: claude_switch_core::config::ModelWindow { typed: Some(77_000), ..Default::default() },
                ..NativeModel::default()
            },
        ];
        assert_eq!(st.config.native_agent.endpoints[0].models, expected);
        assert_eq!(claude_switch_core::config::load(&roots).native_agent.endpoints[0].models, expected);
        assert!(st.info.is_none(), "no error dialog on startup refresh");
    }

    #[test]
    fn readding_a_catalogued_model_on_refresh_prefers_saved_then_live_sizes() {
        let fake = FakeModel::start(Vec::new());
        let id = "claude-opus-5-5";
        let ep = gateway(
            &unique_name("returning"),
            &fake.url,
            vec![NativeModel {
                id: id.into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(98_000), ..Default::default() },
                ..NativeModel::default()
            }],
        );
        let (mut st, _, _scratch) = real_app("returning", vec![ep]);
        for (reported, expected) in [(None, 98_000), (Some(64_000), 64_000)] {
            st.config.native_agent.replace_models(0, vec![NativeModel { id: "other".into(), ..Default::default() }]);
            fake.set_models(200, serde_json::json!({"data":[{"id":id, "context_window": reported}]}));
            st.refresh_native_models_on_start();
            assert_eq!(st.native_model_refresh.in_flight(), 1);
            wait_refreshes(&mut st, Instant::now());
            assert_eq!(st.config.native_agent.endpoints[0].window_of(id), Some(expected));
        }
    }

    #[test]
    fn an_empty_list_is_a_failed_refresh() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(200, serde_json::json!({"data": []}));
        let initial = vec![NativeModel { id: "saved-model".into(), ..NativeModel::default() }];
        let ep = gateway(&unique_name("empty"), &fake.url, initial.clone());
        let (mut st, roots, _scratch) = real_app("empty", vec![ep]);
        st.refresh_native_models_on_start();
        wait_refreshes(&mut st, Instant::now());
        assert_eq!(st.config.native_agent.endpoints[0].models, initial);
        assert_eq!(claude_switch_core::config::load(&roots).native_agent.endpoints[0].models, initial);
        assert_eq!(st.native_model_refresh_note().as_deref(), Some(REFRESH_FAILED_NOTE));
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

    fn active_plan(
        tag: &str,
        identity: (Option<&str>, Option<&str>),
    ) -> (AppState, claude_switch_core::Roots, crate::testing::Scratch, Endpoint, u64) {
        let (mut st, roots, scratch) = real_app(tag, Vec::new());
        let name = claude_switch_core::secret::testing::Keys::new(&roots).endpoint("plan");
        let ep = Endpoint {
            name: name.clone(),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            models: vec![NativeModel { id: "current-gpt".into(), ..Default::default() }],
            ..Default::default()
        };
        crate::chatgpt_login::tests::save_account_as(&roots, &name, identity.0, identity.1, "app_first");
        crate::chatgpt_login::signed(&st.source, &ep).unwrap();
        st.config.native_agent.add_endpoint(ep.clone());
        let tab = open_tab(&mut st, &roots.home);
        st.note_native_models_read(&ep, Instant::now());
        (st, roots, scratch, ep, tab)
    }

    #[test]
    fn picker_observes_another_process_signing_out_and_back_in() {
        use claude_switch_core::{config::chatgpt_secret, secret};
        let (mut st, roots, _scratch, ep, tab) = active_plan("picker-account", (None, None));
        let now = Instant::now();
        // Only change the store, as another process would. No shared cache updates.
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
        open_model_picker(&mut st, tab, now);
        wait_refreshes(&mut st, now);
        assert_eq!(picker_rows(&st, tab), vec![("Sign in to ChatGPT".into(), false)]);
        crate::chatgpt_login::tests::save_account(&roots, &ep.name);
        st.refresh_stale_native_models(now);
        wait_refreshes(&mut st, now);
        assert!(picker_rows(&st, tab).iter().any(|(name, _)| name == "current-gpt"));
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
    }

    const KNOWN: (Option<&str>, Option<&str>) = (Some("person"), Some("workspace"));

    #[test]
    fn sign_out_keeps_the_endpoint_without_queuing_a_switch() {
        use claude_switch_core::{config::chatgpt_secret, secret};
        let (mut st, roots, _scratch, ep, tab) = active_plan("signed-out", KNOWN);
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
        assert!(crate::chatgpt_login::read(&roots, &ep.name).unwrap().is_none());
        st.check_native_points(Instant::now());
        let live = &st.native_lives[&tab];
        assert!(live.meter.signed_out.load(std::sync::atomic::Ordering::Relaxed));
        assert!(st.bound_endpoint(live).is_ok());
        st.queue_chatgpt_rebind(tab, live);
        assert!(live.meter.switch.lock().unwrap().is_none());
    }

    #[test]
    fn signed_out_mcp_allow_refuses_before_approval_or_model_switch_and_keeps_the_goal() {
        check_mcp_refusal(false, "Signed out of ChatGPT");
    }

    #[test]
    fn mcp_allow_after_changing_accounts_requires_a_model_choice_before_approval() {
        check_mcp_refusal(true, "Choose a model in this tab");
    }

    fn check_mcp_refusal(other_account: bool, expected: &str) {
        use claude_switch_core::{config, secret};
        let tag = if other_account { "other-account-mcp" } else { "signed-out-mcp" };
        let (mut st, roots, _scratch, ep, tab) = active_plan(tag, KNOWN);
        let folder = st.tabs.get(tab).unwrap().folder.clone().unwrap();
        std::fs::write(folder.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
        let server = config::project_mcp(&folder).pop().unwrap();
        assert!(st.set_native_goal(tab, "Finish this task"));
        secret::remove_long(&roots, &config::chatgpt_secret(&ep.name)).unwrap();
        assert!(crate::chatgpt_login::read(&roots, &ep.name).unwrap().is_none());
        if other_account {
            crate::chatgpt_login::tests::save_account_as(&roots, &ep.name, Some("other"), KNOWN.1, "app_next");
            assert!(crate::chatgpt_login::read(&roots, &ep.name).unwrap().is_some());
        }
        st.native_lives[&tab].meter.allow_mcp.lock().unwrap().push((server.name.clone(), server.fingerprint()));

        st.allow_native_mcp();

        let meter = &st.native_lives[&tab].meter;
        assert!(meter.allow_mcp.lock().unwrap().is_empty());
        assert!(meter.switch.lock().unwrap().is_none());
        assert!(meter.switch_key.lock().unwrap().is_none());
        assert!(st.native_goal_active(tab));
        assert!(st.config.native_agent.mcp_allowed.is_empty());
        if other_account {
            secret::remove_long(&roots, &config::chatgpt_secret(&ep.name)).unwrap();
        }
        assert!(st.info.as_ref().is_some_and(|i| i.message().contains(expected)), "expected {expected}");
    }

    #[test]
    fn signing_in_again_rebinds_the_open_session_without_losing_its_draft() {
        check_rebind(KNOWN, KNOWN, true);
    }

    #[test]
    fn chatgpt_rebind_requires_a_pick_for_another_person() {
        check_rebind(KNOWN, (Some("other"), KNOWN.1), false);
    }

    #[test]
    fn chatgpt_rebind_requires_a_pick_for_another_workspace() {
        check_rebind(KNOWN, (KNOWN.0, Some("other")), false);
    }

    #[test]
    fn chatgpt_rebind_requires_a_pick_for_an_unknown_account() {
        check_rebind((None, None), KNOWN, false);
        check_rebind(KNOWN, (None, None), false);
        check_rebind((KNOWN.0, None), (KNOWN.0, None), false);
    }

    #[test]
    fn chatgpt_rebind_rechecks_the_account_after_waiting_for_idle() {
        use claude_switch_core::{config::chatgpt_secret, secret};
        let (mut st, roots, _scratch, ep, tab) = active_plan("rebind-wait", KNOWN);
        let old = st.native_session(tab).unwrap();
        let replace = |person, registration| {
            crate::chatgpt_login::tests::save_account_as(&roots, &ep.name, Some(person), KNOWN.1, registration);
            assert!(crate::chatgpt_login::read(&roots, &ep.name).unwrap().is_some());
        };
        replace("person", "app_next");
        st.sync_open_native_models();
        let meter = st.native_meter(tab).unwrap();
        assert!(meter.switch.lock().unwrap().is_some());
        // The ordinary rebind is queued, but before its checkpoint another window changes users.
        replace("other", "app_different");
        let until = Instant::now() + Duration::from_secs(10);
        while meter.switch.lock().unwrap().is_some() {
            st.drain_opencode_chats(Instant::now());
            st.check_native_points(Instant::now());
            assert!(Instant::now() < until, "the pending switch never settled");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(Arc::ptr_eq(&old, &st.native_session(tab).unwrap()));
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
    }

    fn check_rebind(before: (Option<&str>, Option<&str>), after: (Option<&str>, Option<&str>), automatic: bool) {
        use claude_switch_core::{config::chatgpt_secret, secret};
        let (mut st, roots, _scratch, ep, tab) = active_plan("rebind-account", before);
        let old = st.native_session(tab).unwrap();
        let path = old.history_path();
        let now = Instant::now();
        let _ = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().paste(now, "keep this draft", None);
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
        crate::chatgpt_login::logout(&roots, &ep.name).unwrap();
        crate::chatgpt_login::tests::save_account_as(&roots, &ep.name, after.0, after.1, "app_next");
        crate::chatgpt_login::signed(&st.source, &ep).unwrap();
        st.sync_open_native_models();
        if !automatic {
            assert!(
                st.native_meter(tab).unwrap().switch.lock().unwrap().is_none(),
                "the new sign-in must wait for a choice"
            );
            st.check_native_points(now);
            assert!(Arc::ptr_eq(&old, &st.native_session(tab).unwrap()));
            let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
            assert_eq!(pane.draft().unwrap().prompt.full, "keep this draft");
            pane.pick_native_model(super::super::ModelRef {
                provider: ep.name.clone(),
                id: "current-gpt".into(),
                variant: None,
            });
        }
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::ptr_eq(&old, &st.native_session(tab).unwrap()) {
            st.drain_opencode_chats(Instant::now());
            st.check_native_points(Instant::now());
            assert!(Instant::now() < until, "open tab kept its ended sign-in");
            std::thread::sleep(Duration::from_millis(10));
        }
        wait_tab_ready(&mut st, tab);
        assert_eq!(st.native_session(tab).unwrap().history_path(), path);
        assert_eq!(
            st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().draft().unwrap().prompt.full,
            "keep this draft"
        );
        secret::remove_long(&roots, &chatgpt_secret(&ep.name)).unwrap();
    }
    #[test]
    fn signed_out_chatgpt_replaces_saved_models_and_does_not_retry() {
        let fake = FakeModel::start(Vec::new());
        let gateway =
            gateway(&unique_name("other"), &fake.url, vec![NativeModel { id: "local".into(), ..Default::default() }]);
        let (mut st, roots, _scratch) = real_app("signed-out", vec![gateway.clone()]);
        let tab = open_tab(&mut st, &roots.home);
        let keys = claude_switch_core::secret::testing::Keys::new(&roots);
        let ep = Endpoint {
            name: keys.endpoint("plan"),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            models: vec![NativeModel { id: "saved-gpt".into(), ..Default::default() }],
            ..Default::default()
        };
        st.config.native_agent.add_endpoint(ep.clone());
        st.save_config();
        let now = Instant::now();
        st.start_native_model_refresh(ep.clone());
        wait_refreshes(&mut st, now);
        st.note_native_models_read(&gateway, now);
        open_model_picker(&mut st, tab, now);
        assert_eq!(picker_rows(&st, tab), vec![("local".into(), true), ("Sign in to ChatGPT".into(), false)]);
        assert_eq!(st.native_model_refresh.in_flight(), 0);
        assert!(st.config.native_agent.endpoints.contains(&ep));

        crate::chatgpt_login::tests::save_account(&roots, &ep.name);
        crate::chatgpt_login::signed(&st.source, &ep).unwrap();
        assert!(st.native_models().iter().any(|(_, _, m)| m.id == "saved-gpt"));
        assert!(st.native_model_refresh_note().is_none());
        claude_switch_core::secret::remove_long(&roots, &claude_switch_core::config::chatgpt_secret(&ep.name)).unwrap();
    }

    #[test]
    fn restoring_a_signed_out_chatgpt_tab_keeps_the_sign_in_prompt_alone() {
        use crate::native_chat::{Meter, Wake};
        use crate::native_chat_tab::preparing::Preparing;
        use crate::opencode_chat::types::{LinkState, ModelRef, Port, Update};
        let ep = Endpoint {
            name: unique_name("signed-out-at-restart"),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            models: vec![NativeModel { id: "saved-gpt".into(), ..Default::default() }],
            ..Default::default()
        };
        let (mut st, _roots, _scratch) = real_app("restore-plan", vec![ep.clone()]);
        st.refresh_native_models_on_start();
        wait_refreshes(&mut st, Instant::now());
        let (wake, woken) = mpsc::channel();
        let wake: Wake = Arc::new(move || {
            let _ = wake.send(());
        });
        let model = ModelRef { provider: ep.name.clone(), id: "saved-gpt".into(), variant: None };
        let source = st.source.clone();
        let port = Preparing::start(
            wake,
            Arc::new(Meter::default()),
            model,
            st.native_models().into_iter().map(|(_, _, m)| m).collect(),
            st.native_model_refresh_note(),
            Vec::new(),
            move || {
                config_for(&source, &ep, "saved-gpt", None)?;
                panic!("the signed-out account unexpectedly opened")
            },
        )
        .unwrap();
        woken.recv_timeout(Duration::from_secs(10)).unwrap();
        let updates = port.drain();
        let [Update::Status(status)] = updates.as_slice() else { panic!("expected the failed restore status") };
        assert!(matches!(status.link, LinkState::Unsupported { .. }));
        assert_eq!(status.native_models_note.as_deref(), Some("Sign in to ChatGPT"));
        assert!(status.models.is_empty() && !status.native_model_unlisted);
    }

    #[test]
    fn signed_out_chatgpt_does_not_reappear_as_the_current_unlisted_model() {
        use claude_switch_core::{config::chatgpt_secret, secret};
        let fake = FakeModel::start(Vec::new());
        let (mut st, roots, _scratch) = real_app("active-plan", Vec::new());
        let name = secret::testing::Keys::new(&roots).endpoint("plan");
        let ep = Endpoint {
            name: name.clone(),
            chatgpt: true,
            base_url: fake.url.clone(),
            format: NativeFormat::Responses,
            models: vec![NativeModel { id: "current-gpt".into(), ..Default::default() }],
            ..Default::default()
        };
        crate::chatgpt_login::tests::save_account(&roots, &name);
        crate::chatgpt_login::signed(&st.source, &ep).unwrap();
        st.config.native_agent.add_endpoint(ep);
        let tab = open_tab(&mut st, &roots.home);
        // Another window removed the record. Sign out here too, without a live revocation.
        secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
        crate::chatgpt_login::logout(&roots, &name).unwrap();
        st.sync_open_native_models();
        open_model_picker(&mut st, tab, Instant::now());
        assert_eq!(picker_rows(&st, tab), vec![("Sign in to ChatGPT".into(), false)]);
        assert_eq!(st.native_model_refresh.in_flight(), 0);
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
            vec![NativeModel {
                id: "vanished".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(64_000), ..Default::default() },
                ..NativeModel::default()
            }],
        );
        let (mut st, roots, _scratch) = real_app("vanished", vec![ep]);
        let tab = open_tab(&mut st, &roots.home);
        let session_id = st.tabs.get(tab).unwrap().native.as_ref().unwrap().session.clone();
        let t0 = Instant::now();

        st.refresh_native_models_on_start();
        assert!(wait_refreshes(&mut st, t0));
        st.drain_opencode_chats(t0);

        // Refreshed config on disk lists only the replacement, while the open tab stays on `vanished`.
        assert_eq!(
            st.config.native_agent.endpoints[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["replacement"]
        );
        assert_eq!(
            claude_switch_core::config::load(&roots).native_agent.endpoints[0]
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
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
        let esc = KeyPress { name: Some(KeyName::Escape), text: None, mods: Mods::default(), repeat: false };
        let close =
            st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().key(t0 + Duration::from_secs(2), &esc);
        st.finish_opencode_input(tab, t0 + Duration::from_secs(2), close);

        // Finding 12: submit through the normal pane input path (not `session.send_with_id`).
        submit_pane_input(&mut st, tab, t0 + Duration::from_secs(3), "Are you still there?");
        let session = st.native_session(tab).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while fake.model_requests().is_empty() || session.is_running() {
            st.drain_opencode_chats(Instant::now());
            assert!(Instant::now() < deadline, "turn on vanished model did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        st.drain_opencode_chats(Instant::now());
        assert_eq!(fake.model_requests().len(), 1);
        assert_eq!(fake.model_requests()[0].json()["model"], "vanished");

        // Finding 9 & 12: restart with a fresh AppState after the refreshed config was saved; the
        // saved session reopens on `vanished`, marked `(not listed)`, without silently switching.
        drop(session);
        drop(st);
        let mut restarted = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let restored = restarted
            .open_native_session_sync(&roots.home, session_id.clone(), None)
            .expect("saved session should reopen on vanished model when endpoint fingerprint matches");
        wait_tab_ready(&mut restarted, restored);
        assert_eq!(restarted.tabs.get(restored).unwrap().native.as_ref().unwrap().model, "vanished");
        let status = restarted.tabs.get(restored).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert_eq!(status.model.as_ref().map(|m| m.id.as_str()), Some("vanished"));
        assert!(status.native_model_unlisted);
        open_model_picker(&mut restarted, restored, Instant::now());
        assert_eq!(
            picker_rows(&restarted, restored),
            vec![("replacement".into(), true), ("vanished (not listed)".into(), true)]
        );

        // Switching to the replacement model clears the unlisted marker.
        restarted
            .switch_native_model(
                restored,
                crate::opencode_chat::types::ModelRef { provider: name, id: "replacement".into(), variant: None },
            )
            .unwrap();
        restarted.drain_opencode_chats(Instant::now());
        assert_eq!(restarted.tabs.get(restored).unwrap().native.as_ref().unwrap().model, "replacement");
        let status = restarted.tabs.get(restored).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert!(!status.native_model_unlisted);

        // Finding 9: repointing the endpoint to another host breaks the service fingerprint and
        // still refuses to reopen automatically.
        let other = FakeModel::start(Vec::new());
        let mut cfg = claude_switch_core::config::load(&roots);
        cfg.native_agent.endpoints[0].base_url = other.url;
        claude_switch_core::config::save(&roots, &cfg).unwrap();
        let mut repointed = AppState::new(Source::Real(roots), None, Default::default());
        assert!(
            repointed
                .open_native_session_sync(&repointed.source.roots().unwrap().home.clone(), session_id, None)
                .is_err(),
            "service fingerprint mismatch must not silently reopen"
        );
    }

    #[test]
    fn only_the_recorded_endpoint_opens_a_model_it_does_not_list() {
        let fake = FakeModel::start(vec![fake::anthropic_turn(&["Written."], &[], Tokens::default())]);
        let name = unique_name("listed-only");
        let listed = |id: &str| vec![NativeModel { id: id.into(), ..NativeModel::default() }];
        let (mut st, roots, _scratch) = real_app("listed-only", vec![gateway(&name, &fake.url, listed("written-on"))]);
        let tab = open_tab(&mut st, &roots.home);
        let session = st.tabs.get(tab).unwrap().native.as_ref().unwrap().session.clone();
        submit_pane_input(&mut st, tab, Instant::now(), "Hello");
        let live = st.native_session(tab).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while fake.model_requests().is_empty() || live.is_running() {
            st.drain_opencode_chats(Instant::now());
            assert!(Instant::now() < deadline, "the turn did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        drop(live);
        drop(st);
        let other = Endpoint { name: "Other".into(), ..gateway(&name, "http://127.0.0.1:9", listed("other-model")) };
        let resolve = |session: &str, picked: Option<&str>, unwritten: bool| {
            super::super::resolve_native_session_off_thread(super::super::NativeResolveInput {
                roots: Some(roots.clone()),
                session: session.to_owned(),
                explicit_file: None,
                requested_folder: roots.home.clone(),
                override_folder: false,
                marks_fallback: Default::default(),
                explicit_endpoint: picked.map(str::to_owned),
                model_hint: Some("written-on".into()),
                saved_grant_folder: None,
                saved_grant_folder_id: None,
                endpoints: vec![gateway(&name, &fake.url, listed("replacement")), other.clone()],
                ambiguous_hint: false,
                allow_unwritten: unwritten,
                verify_recorded_endpoint: picked.is_none(),
                demo_meta: None,
            })
        };
        let opened = resolve(&session, None, false).ok().expect("the recorded endpoint keeps its model");
        assert_eq!((opened.endpoint.as_str(), opened.model.as_str()), (name.as_str(), "written-on"));
        assert!(resolve(&session, Some("Other"), false).is_err(), "an endpoint picked by hand never had it");
        let unwritten = "11111111-2222-4333-8444-555555555555";
        assert!(resolve(unwritten, Some("Other"), true).is_err(), "nor has one of an unwritten session");
    }

    #[test]
    fn env_key_origin_change_skips_auto_refresh_across_restart_until_manual_read_or_test() {
        let env_var = existing_env_var();
        let server_a = FakeModel::start(Vec::new());
        server_a.set_models(200, serde_json::json!({"data": [{"id": "from-a"}]}));
        let server_b = FakeModel::start(Vec::new());
        server_b.set_models(200, serde_json::json!({"data": [{"id": "from-b"}]}));
        let server_c = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
        server_c.set_models(200, serde_json::json!({"data": [{"id": "from-c"}]}));

        // Existing unchanged env-key endpoint (loaded from old config without `envOriginUnverified`)
        // keeps refreshing automatically.
        let name = unique_name("env-origin");
        let mut ep = gateway(&name, &server_a.url, vec![NativeModel { id: "old".into(), ..NativeModel::default() }]);
        ep.key_env = Some(env_var.clone());
        let (mut st, roots, _scratch) = real_app("env-origin", vec![ep]);
        let raw = std::fs::read_to_string(roots.config_file()).unwrap();
        assert!(!raw.contains("envOriginUnverified"), "default false stays omitted for old-config compatibility");
        st.refresh_native_models_on_start();
        assert!(wait_refreshes(&mut st, Instant::now()));
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "from-a");
        assert!(!server_a.requests().is_empty());

        // Changing the origin marks it unverified and persists across restart.
        crate::dialogs::native_settings_url(&mut st, 0, &server_b.url);
        st.drain_config();
        assert!(st.config.native_agent.endpoints[0].env_origin_unverified);
        assert!(claude_switch_core::config::load(&roots).native_agent.endpoints[0].env_origin_unverified);

        let mut restarted = AppState::new(Source::Real(roots.clone()), None, Default::default());
        restarted.refresh_native_models_on_start();
        restarted.refresh_stale_native_models(Instant::now());
        assert_eq!(restarted.native_model_refresh.in_flight(), 0, "must skip auto-refresh after origin change");
        assert!(server_b.requests().is_empty(), "env key must never be sent automatically to the new origin");

        // Manual "Read models" clears the skip flag and restores automatic refreshes.
        crate::dialogs::native_settings_read_models(&mut restarted, 0);
        wait_native_page_job(&mut restarted);
        assert!(!restarted.config.native_agent.endpoints[0].env_origin_unverified);
        assert_eq!(restarted.config.native_agent.endpoints[0].models[0].id, "from-b");
        assert!(!claude_switch_core::config::load(&roots).native_agent.endpoints[0].env_origin_unverified);

        let mut after_read = AppState::new(Source::Real(roots.clone()), None, Default::default());
        after_read.refresh_native_models_on_start();
        assert_eq!(after_read.native_model_refresh.in_flight(), 1);
        wait_refreshes(&mut after_read, Instant::now());

        // Changing origin again skips auto-refresh until manual "Test" succeeds.
        crate::dialogs::native_settings_url(&mut after_read, 0, &server_c.url);
        after_read.drain_config();
        assert!(after_read.config.native_agent.endpoints[0].env_origin_unverified);
        after_read.refresh_stale_native_models(Instant::now());
        assert_eq!(after_read.native_model_refresh.in_flight(), 0);
        assert!(server_c.requests().is_empty());

        crate::dialogs::native_settings_test_endpoint(&mut after_read, 0);
        wait_native_page_job(&mut after_read);
        assert!(!after_read.config.native_agent.endpoints[0].env_origin_unverified);
        after_read.refresh_stale_native_models(Instant::now());
        assert_eq!(after_read.native_model_refresh.in_flight(), 1);
        assert!(wait_refreshes(&mut after_read, Instant::now()));
        assert_eq!(after_read.config.native_agent.endpoints[0].models[0].id, "from-c");
    }

    #[test]
    fn a_variable_named_after_the_address_changed_is_not_sent_by_itself() {
        let old = FakeModel::start(Vec::new());
        let edited = FakeModel::start(Vec::new());
        edited.set_models(200, serde_json::json!({"data": [{"id": "from-edited"}]}));
        let name = unique_name("env-later");
        let ep = gateway(&name, &old.url, vec![NativeModel { id: "old".into(), ..NativeModel::default() }]);
        let (mut st, roots, _scratch) = real_app("env-later", vec![ep]);
        // The address first, without a variable; the variable after it.
        crate::dialogs::native_settings_url(&mut st, 0, &edited.url);
        crate::dialogs::native_settings_key_env(&mut st, 0, &existing_env_var());
        st.drain_config();
        assert_eq!(claude_switch_core::config::load(&roots).native_agent.endpoints, st.config.native_agent.endpoints);
        let mut restarted = AppState::new(Source::Real(roots), None, Default::default());
        for st in [&mut st, &mut restarted] {
            st.refresh_native_models_on_start();
            st.refresh_stale_native_models(Instant::now());
            assert_eq!(st.native_model_refresh.in_flight(), 0);
        }
        assert!(edited.requests().is_empty(), "the variable's key went to an address nobody read by hand");
        crate::dialogs::native_settings_read_models(&mut st, 0);
        wait_native_page_job(&mut st);
        assert!(!st.config.native_agent.endpoints[0].env_origin_unverified);
    }

    #[test]
    fn a_refresh_refused_for_another_windows_change_is_applied_on_top_of_it() {
        let server = FakeModel::start(Vec::new());
        server.set_models(200, serde_json::json!({"data": [{"id": "fresh"}]}));
        let name = unique_name("two-windows");
        let old = vec![NativeModel { id: "old".into(), ..NativeModel::default() }];
        let ep = gateway(&name, &server.url, old.clone());
        let (mut st, roots, _scratch) = real_app("two-windows", vec![ep.clone()]);
        // Another window adds an endpoint; this one has not read the file since.
        let mut disk = claude_switch_core::config::load(&roots);
        let added = gateway("Added elsewhere", "http://127.0.0.1:9", old);
        disk.native_agent.endpoints.push(added.clone());
        claude_switch_core::config::save(&roots, &disk).unwrap();

        st.refresh_stale_native_models(Instant::now());
        wait_refreshes(&mut st, Instant::now());
        assert!(st.info.is_none(), "nobody asked for the refresh, so nothing is said");
        let saved = claude_switch_core::config::load(&roots).native_agent.endpoints;
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].models[0].id, "fresh");
        assert_eq!(saved[1], added);
        assert_eq!(st.config.native_agent.endpoints, saved);
    }

    #[test]
    fn remove_chatgpt_during_an_older_refused_save_reaches_disk() {
        use claude_switch_core::grouping::Mode;
        let plan = Endpoint {
            name: unique_name("plan"),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            ..Default::default()
        };
        let (mut st, roots, _scratch) = real_app("remove-after-refusal", vec![plan]);
        let mut other = AppState::new(Source::Real(roots.clone()), None, Default::default());
        other.config.sessions_mode = Mode::Topics;
        other.save_config();
        // The save of Projects will be refused. Remove happens after it was sent but
        // before its reply was collected, then the window closes without any more edits.
        let _threaded = ThreadedSaveGuard::enter();
        st.config.sessions_mode = Mode::Projects;
        st.save_config();
        st.config.native_agent.endpoints.clear();
        st.drain_config();
        assert!(st.info.is_some(), "the conflict must still be reported");
        let saved = claude_switch_core::config::load(&roots);
        assert_eq!(saved.sessions_mode, Mode::Topics);
        assert!(saved.native_agent.endpoints.is_empty());
        assert!(st.config_is_saved());
    }

    #[test]
    fn remove_chatgpt_reports_a_second_conflict_during_a_refused_save() {
        use claude_switch_core::grouping::Mode;
        let plan = Endpoint {
            name: unique_name("plan"),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            ..Default::default()
        };
        let (mut st, roots, _scratch) = real_app("remove-conflict", vec![plan]);
        let mut other = AppState::new(Source::Real(roots.clone()), None, Default::default());
        other.config.sessions_mode = Mode::Topics;
        other.config.native_agent.endpoints[0].cold_minutes = Some(45);
        other.save_config();
        let _threaded = ThreadedSaveGuard::enter();
        st.config.sessions_mode = Mode::Projects;
        st.save_config();
        st.config.native_agent.endpoints.clear();
        st.drain_config();
        let info = st.info.as_ref().unwrap();
        assert_eq!(info.title(), "The endpoint was not removed");
        assert_eq!(st.info_over_dialog.title, Some(info.title()));
        assert!(info.message().contains("sessionsMode") && info.message().contains("endpoints"));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(45));
        assert_eq!(st.config.native_agent.endpoints, claude_switch_core::config::load(&roots).native_agent.endpoints);
    }

    #[test]
    fn stale_model_refresh_cannot_restore_a_removed_chatgpt_endpoint() {
        let server = FakeModel::start(Vec::new());
        server.set_models(200, serde_json::json!({"data": [{"id": "fresh"}]}));
        let kept =
            gateway(&unique_name("kept"), &server.url, vec![NativeModel { id: "old".into(), ..Default::default() }]);
        let plan = Endpoint {
            name: unique_name("plan"),
            chatgpt: true,
            base_url: claude_switch_agent::chatgpt::API.into(),
            format: NativeFormat::Responses,
            ..Default::default()
        };
        let (mut st, roots, _scratch) = real_app("remove-refresh", vec![kept.clone(), plan]);
        let mut other = AppState::new(Source::Real(roots.clone()), None, Default::default());
        st.start_native_model_refresh(kept);
        other.config.native_agent.endpoints.pop();
        other.save_config();
        wait_refreshes(&mut st, Instant::now());
        let saved = claude_switch_core::config::load(&roots);
        assert_eq!(saved.native_agent.endpoints.len(), 1);
        assert_eq!(saved.native_agent.endpoints[0].models[0].id, "fresh");
        assert_eq!(st.config.native_agent.endpoints, saved.native_agent.endpoints);
    }

    #[test]
    fn an_edit_during_a_save_does_not_undo_another_windows_endpoint_change() {
        let models = vec![NativeModel { id: "m".into(), ..NativeModel::default() }];
        let kept = gateway("Kept", "http://127.0.0.1:9/a", models.clone());
        let removed = gateway("Removed elsewhere", "http://127.0.0.1:9/b", models);
        let (mut st, roots, _scratch) = real_app("carry-endpoints", vec![kept.clone(), removed]);
        let _threaded = ThreadedSaveGuard::enter();
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let blocker = {
            let gate = gate.clone();
            crate::save_queue::submit(|| {}, move || drop(gate.lock()))
        };
        st.config.show_archived = !st.config.show_archived;
        st.save_config();
        let mut disk = claude_switch_core::config::load(&roots);
        disk.native_agent.endpoints.pop();
        claude_switch_core::config::save(&roots, &disk).unwrap();
        st.config.native_agent.endpoints[0].cold_minutes = Some(45);
        drop(held);
        assert!(blocker.wait().is_some());
        st.drain_config();
        assert_eq!(claude_switch_core::config::load(&roots).native_agent.endpoints, vec![kept.clone()]);
        assert_eq!(st.config.native_agent.endpoints, vec![kept]);
        assert!(st.info.is_some(), "the edit that was not kept is said");
    }

    #[test]
    fn generation_bump_drops_inflight_refresh_after_key_change_and_invalidates_freshness() {
        let server = GatedModelsServer::start(serde_json::json!({"data": [{"id": "account-a-model"}]}));
        let name = unique_name("gen-key");
        let ep = gateway(&name, &server.url, vec![NativeModel { id: "initial".into(), ..NativeModel::default() }]);
        let (mut st, _roots, _scratch) = real_app("gen-key", vec![ep]);
        let t0 = Instant::now();

        st.refresh_native_models_on_start();
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        server.arrived.recv_timeout(Duration::from_secs(10)).expect("refresh request arrived");

        // Account B's key is saved while account A's read is still in flight.
        st.bump_native_endpoint_generation(&name);
        server.release.send(()).unwrap();
        wait_refreshes(&mut st, t0);

        let ep_now = st.config.native_agent.endpoints[0].clone();
        assert_eq!(
            ep_now.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["initial"],
            "stale-generation models must be dropped"
        );
        assert!(
            st.native_model_refresh.is_stale(&ep_now, t0 + Duration::from_secs(1)),
            "older generation must not mark the list fresh"
        );
        assert!(st.native_model_refresh_note().is_none());

        // Freshness recorded for the current generation is immediately invalidated by another bump.
        st.note_native_models_read(&ep_now, t0);
        assert!(!st.native_model_refresh.is_stale(&ep_now, t0 + Duration::from_secs(1)));
        st.bump_native_endpoint_generation(&name);
        assert!(st.native_model_refresh.is_stale(&ep_now, t0 + Duration::from_secs(1)));
    }

    #[test]
    fn background_refresh_waits_for_outstanding_config_save_then_merges_only_its_endpoint() {
        let server_a = FakeModel::start(Vec::new());
        server_a.set_models(200, serde_json::json!({"data": [{"id": "a-fresh"}]}));
        let server_b = FakeModel::start(Vec::new());
        server_b.set_models(200, serde_json::json!({"data": [{"id": "b-old"}]}));
        let name_a = unique_name("save-a");
        let name_b = unique_name("save-b");
        let ep_a = gateway(&name_a, &server_a.url, vec![NativeModel { id: "a-old".into(), ..NativeModel::default() }]);
        let ep_b = gateway(&name_b, &server_b.url, vec![NativeModel { id: "b-old".into(), ..NativeModel::default() }]);
        let (mut st, roots, _scratch) = real_app("save-wait", vec![ep_a, ep_b.clone()]);
        let now = Instant::now();
        // Keep endpoint B fresh so only endpoint A refreshes in the background.
        st.note_native_models_read(&ep_b, now);

        let _threaded = ThreadedSaveGuard::enter();
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let blocker = {
            let gate = gate.clone();
            crate::save_queue::submit(|| {}, move || drop(gate.lock()))
        };

        // Start an unrelated config save so `config_job` is outstanding.
        let archived = st.config.show_archived;
        st.config.show_archived = !archived;
        st.save_config();
        assert!(st.config_job.is_some());

        // Another window updates endpoint B on disk while our save is queued.
        let mut disk = claude_switch_core::config::load(&roots);
        disk.native_agent.endpoints[1].models =
            vec![NativeModel { id: "b-from-other-window".into(), ..NativeModel::default() }];
        claude_switch_core::config::save(&roots, &disk).unwrap();

        // Meanwhile endpoint A's background refresh finishes while `config_job` is still running.
        st.refresh_stale_native_models(now);
        let deadline = Instant::now() + Duration::from_secs(15);
        while st.native_model_refresh.in_flight() > 0 {
            let _ = st.take_native_model_refreshes(Instant::now());
            if st.native_model_refresh.in_flight() == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "background read did not complete");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(st.native_model_refresh.pending_count(), 1, "must hold refresh while save is in flight");
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "a-old");

        // Let the save complete; `config_applied` brings in endpoint B from disk and then merges
        // ONLY endpoint A's refreshed models into the latest config.
        drop(held);
        assert!(blocker.wait().is_some());
        st.drain_config();
        assert_eq!(st.native_model_refresh.pending_count(), 0);
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "a-fresh");
        assert_eq!(st.config.native_agent.endpoints[1].models[0].id, "b-from-other-window");
        let final_disk = claude_switch_core::config::load(&roots);
        assert_eq!(final_disk.native_agent.endpoints[0].models[0].id, "a-fresh");
        assert_eq!(final_disk.native_agent.endpoints[1].models[0].id, "b-from-other-window");
        assert_eq!(final_disk.show_archived, !archived);
    }

    #[test]
    fn background_refresh_held_while_native_settings_open_and_applied_on_close() {
        let fake = FakeModel::start(Vec::new());
        fake.set_models(200, serde_json::json!({"data": [{"id": "fresh-after-close"}]}));
        let name = unique_name("hold-settings");
        let ep = gateway(&name, &fake.url, vec![NativeModel { id: "old-model".into(), ..NativeModel::default() }]);
        let (mut st, _roots, _scratch) = real_app("hold-settings", vec![ep]);

        crate::dialogs::open_native_settings(&mut st);
        st.refresh_native_models_on_start();
        let deadline = Instant::now() + Duration::from_secs(15);
        while st.native_model_refresh.in_flight() > 0 {
            let _ = st.take_native_model_refreshes(Instant::now());
            if st.native_model_refresh.in_flight() == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "background read did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(st.native_model_refresh.pending_count(), 1, "must hold refresh while Native agent page is open");
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "old-model");

        crate::dialogs::close_settings(&mut st);
        st.drain_config();
        assert_eq!(st.native_model_refresh.pending_count(), 0);
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "fresh-after-close");
    }

    #[test]
    fn removed_typed_provider_model_does_not_return_from_inflight_read() {
        let server = GatedModelsServer::start(serde_json::json!({
            "models": [{"name": "server-live"}]
        }));
        let name = unique_name("typed-remove");
        let ep = Endpoint {
            name: name.clone(),
            format: NativeFormat::Provider,
            base_url: server.url.clone(),
            provider: Some(Provider {
                id: "ollama".into(),
                values: vec![("HOST".into(), server.url.clone())],
                typed: vec!["user-typed".into()],
                ..Provider::default()
            }),
            models: vec![
                NativeModel { id: "user-typed".into(), ..NativeModel::default() },
                NativeModel { id: "server-old".into(), ..NativeModel::default() },
            ],
            ..Endpoint::default()
        };
        let (mut st, _roots, _scratch) = real_app("typed-remove", vec![ep]);

        st.refresh_native_models_on_start();
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        server.arrived.recv_timeout(Duration::from_secs(10)).expect("ollama refresh arrived");

        // User removes the typed model while the read is still in flight.
        crate::dialogs::native_settings_typed_models(&mut st, 0, "");
        assert!(st.config.native_agent.endpoints[0].provider.as_ref().unwrap().typed.is_empty());
        assert!(!st.config.native_agent.endpoints[0].models.iter().any(|m| m.id == "user-typed"));

        server.release.send(()).unwrap();
        wait_refreshes(&mut st, Instant::now());
        assert!(
            !st.config.native_agent.endpoints[0].models.iter().any(|m| m.id == "user-typed"),
            "removed typed model must not come back from an in-flight read"
        );
    }

    #[test]
    fn provider_static_fallback_keeps_old_list_and_shows_picker_note() {
        let fake = FakeModel::start(Vec::new());
        let name = unique_name("static-fallback");
        let initial = vec![NativeModel { id: "saved-model".into(), ..NativeModel::default() }];
        let ep = gateway(&name, &fake.url, initial.clone());
        let (mut st, roots, _scratch) = real_app("static-fallback", vec![ep]);
        let tab = open_tab(&mut st, &roots.home);
        let t0 = Instant::now();

        let snapshot = st.config.native_agent.endpoints[0].clone();
        let generation = st.native_model_refresh.generation_of(&snapshot);
        st.native_model_refresh.pending.push(FinishedRefresh {
            snapshot: snapshot.clone(),
            generation,
            at: t0,
            result: Some(Ok(ModelRead {
                kept: Vec::new(),
                base_windows: Default::default(),
                speed_tiers: Default::default(),
                models: vec![claude_switch_agent::probe::Listed {
                    id: "static-catalogue-model".into(),
                    window: Some(128_000),
                    live_window: false,
                    efforts: Vec::new(),
                    image_input: None,
                    gateway_provider: None,
                    default_effort: None,
                }],
                fallback: true,
            })),
        });
        assert!(st.apply_pending_native_model_refreshes());

        assert_eq!(st.config.native_agent.endpoints[0].models, initial, "fallback must keep saved list");
        assert!(st.native_model_refresh.is_stale(&snapshot, t0 + Duration::from_secs(1)), "fallback is not fresh");
        assert_eq!(st.native_model_refresh_note().as_deref(), Some(REFRESH_FAILED_NOTE));
        open_model_picker(&mut st, tab, t0 + Duration::from_secs(1));
        assert_eq!(picker_rows(&st, tab), vec![("saved-model".into(), true), (REFRESH_FAILED_NOTE.into(), false)]);
    }

    #[test]
    fn context_window_updates_session_panel_compaction_and_subagents_when_idle_only() {
        use claude_switch_core::compact::{AutoHandover, HardPoint};

        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let turn =
            fake::anthropic_turn(&["Done."], &[], Tokens { input: 20_000, output: 100, cache_read: 0, cache_write: 0 });
        let fake = FakeModel::start(vec![Reply::Gate(gate_rx, Box::new(turn))]);
        let name = unique_name("ctx-window");
        let ep = gateway(
            &name,
            &fake.url,
            vec![
                NativeModel {
                    id: "main-model".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(100_000), ..Default::default() },
                    ..NativeModel::default()
                },
                NativeModel {
                    id: "helper-model".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(50_000), ..Default::default() },
                    ..NativeModel::default()
                },
                NativeModel { id: "helper-model-high".into(), ..NativeModel::default() },
            ],
        );
        let (mut st, roots, _scratch) = real_app("ctx-window", vec![ep]);
        st.config.compact = claude_switch_core::config::update_compact(&roots, |prefs| {
            prefs.auto = AutoHandover::Ask;
            prefs.auto_point = HardPoint::Percent(50);
            Ok(())
        })
        .unwrap();
        let tab = open_tab(&mut st, &roots.home);
        let session = st.native_session(tab).unwrap();
        assert_eq!(session.effective_window(), Some(100_000));
        assert_eq!(session.subagent_window("helper-model"), Some(50_000));
        assert_eq!(session.subagent_window("helper-model-high"), Some(50_000), "its model's, having none of its own");
        assert_eq!(
            st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context.limit,
            Some(100_000)
        );

        // Start a turn and wait until the session is actively running.
        submit_pane_input(&mut st, tab, Instant::now(), "Hold this turn.");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !session.is_running() {
            st.drain_opencode_chats(Instant::now());
            assert!(Instant::now() < deadline, "turn did not start");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Mid-turn: update context windows in config. The running session keeps its own; the
        // subagents it starts from now on have the new ones.
        st.config.native_agent.endpoints[0].models[0].window.reported = Some(40_000);
        st.config.native_agent.endpoints[0].models[1].window.reported = Some(120_000);
        st.check_native_points(Instant::now());
        assert_eq!(session.effective_window(), Some(100_000), "never change session window mid-turn");
        assert_eq!(session.subagent_window("helper-model"), Some(120_000));
        assert_eq!(session.subagent_window("main-model"), Some(40_000), "a subagent on the tab's own model");
        assert_eq!(
            st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context.limit,
            Some(100_000)
        );

        // Release the turn and wait until idle: session, panel %, compaction threshold, and
        // subagents must all agree on the new 40_000 / 120_000 windows.
        gate_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while session.is_running() || !st.native_meter(tab).unwrap().idle.load(Ordering::Relaxed) {
            st.drain_opencode_chats(Instant::now());
            assert!(Instant::now() < deadline, "turn did not finish");
            std::thread::sleep(Duration::from_millis(15));
        }
        st.drain_opencode_chats(Instant::now());
        st.check_native_points(Instant::now());
        assert_eq!(session.effective_window(), Some(40_000));
        assert_eq!(session.subagent_window("helper-model"), Some(120_000));
        assert_eq!(session.subagent_window("helper-model-high"), Some(120_000));
        let ctx = &st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context;
        assert_eq!(ctx.limit, Some(40_000));
        assert_eq!(ctx.percent, Some(50));
        assert!(
            st.info.as_ref().is_some_and(|i| i.title() == "This conversation is at its handover point"),
            "compaction threshold must use the updated 40_000 window (20_000 >= 50%): info={:?} tokens={} offered={} auto={:?} point={:?}",
            st.info,
            st.native_meter(tab).unwrap().tokens.load(Ordering::Relaxed),
            st.native_lives.get(&tab).unwrap().offered,
            st.config.compact.auto,
            st.config.compact.auto_point,
        );

        // Missing reports keep the most recent sizes, including after the model disappears.
        st.config.native_agent.endpoints[0].models[0].window.reported = None;
        st.check_native_points(Instant::now());
        assert_eq!(session.effective_window(), Some(40_000));
        let ctx = &st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context;
        assert_eq!(ctx.limit, Some(40_000));
        assert!(ctx.percent.is_some());

        st.config.native_agent.endpoints[0].models.retain(|m| m.id == "helper-model-high");
        st.check_native_points(Instant::now());
        assert_eq!(session.effective_window(), Some(40_000));
        assert_eq!(session.subagent_window("helper-model"), Some(120_000), "a subagent's model too");
        assert_eq!(
            st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context.limit,
            Some(40_000)
        );
    }

    /// A subagent on another model has the limit a refusal taught, from the start and later.
    #[test]
    fn a_learned_window_holds_for_subagents_on_that_model() {
        let fake = FakeModel::start(Vec::new());
        let model = |id: &str, window| NativeModel {
            id: id.into(),
            window: claude_switch_core::config::ModelWindow { reported: window, ..Default::default() },
            ..NativeModel::default()
        };
        let ep = gateway(
            &unique_name("learned-helper"),
            &fake.url,
            vec![
                model("main-model", Some(100_000)),
                model("helper-model", Some(200_000)),
                model("unknown-model", None),
                model("late-model", Some(200_000)),
            ],
        );
        let (mut st, roots, _scratch) = real_app("learned-helper", vec![ep.clone()]);
        st.config.native_agent.set_learned_window(&ep, "helper-model", 60_000);
        st.config.native_agent.set_learned_window(&ep, "unknown-model", 50_000);
        let tab = open_tab(&mut st, &roots.home);
        let session = st.native_session(tab).unwrap();
        let opened = session.reviewer().subagent_windows;
        assert_eq!(opened.get("helper-model"), Some(&60_000), "at the start");
        assert_eq!(opened.get("unknown-model"), Some(&50_000), "at the start");
        st.config.native_agent.set_learned_window(&ep, "late-model", 70_000);
        st.check_native_points(Instant::now());
        for (model, window) in [("helper-model", 60_000), ("unknown-model", 50_000), ("late-model", 70_000)] {
            assert_eq!(session.subagent_window(model), Some(window), "{model}");
        }
        // Also when the list leaves the model out for a while.
        st.config.native_agent.endpoints[0].models.retain(|m| m.id == "main-model");
        st.check_native_points(Instant::now());
        assert_eq!(session.subagent_window("helper-model"), Some(60_000));
    }

    #[test]
    fn reviewer_off_reaches_tabs_while_native_settings_are_being_edited() {
        let fake = FakeModel::start(Vec::new());
        let ep = gateway(
            &unique_name("review-off"),
            &fake.url,
            vec![NativeModel { id: "sonnet".into(), ..Default::default() }],
        );
        let (mut here, roots, _scratch) = real_app("review-off", vec![ep.clone()]);
        here.config.native_agent.card_reviewer = Some((ep.name.clone(), ep.identity_fingerprint(), "sonnet".into()));
        here.save_config();
        here.drain_config();
        let tab = open_tab(&mut here, &roots.home);
        let rules = here.native_live_rules(tab).unwrap();
        assert!(rules.read().unwrap().card_reviewer.is_some());
        crate::dialogs::open_native_settings(&mut here);
        here.config.native_agent.endpoints[0].base_url = "https://typing.invalid".into();
        let mut other = AppState::new(Source::Real(roots), None, Default::default());
        other.config.native_agent.card_reviewer = None;
        other.save_config();
        other.drain_config();
        here.follow_native_settings();
        here.drain_config();
        assert!(rules.read().unwrap().card_reviewer.is_none());
        assert!(here.native_settings_open());
        assert_eq!(here.config.native_agent.endpoints[0].base_url, "https://typing.invalid");
        assert!(!here.config_is_saved());
    }

    #[test]
    fn a_window_typed_in_another_switch_window_reaches_an_open_tab() {
        let fake = FakeModel::start(Vec::new());
        let ep = gateway(
            &unique_name("two-windows"),
            &fake.url,
            vec![
                NativeModel {
                    id: "main-model".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(100_000), ..Default::default() },
                    ..NativeModel::default()
                },
                NativeModel {
                    id: "helper-model".into(),
                    window: claude_switch_core::config::ModelWindow { reported: Some(64_000), ..Default::default() },
                    ..NativeModel::default()
                },
            ],
        );
        let (mut here, roots, _scratch) = real_app("two-windows", vec![ep]);
        let tab = open_tab(&mut here, &roots.home);
        let session = here.native_session(tab).unwrap();
        here.follow_native_settings();
        assert_eq!(session.subagent_window("helper-model"), Some(64_000));

        let mut other = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let mut type_window = |tokens| {
            let helper = &mut other.config.native_agent.endpoints[0].models[1];
            helper.window.edit(Some(tokens));
            other.save_config();
        };
        type_window(1_000_000);
        here.follow_native_settings();
        assert_eq!(session.subagent_window("helper-model"), Some(1_000_000));
        assert!(here.config_is_saved());

        // An edit made here and not saved yet is not taken for saved; its save brings the rest in.
        let shown = !here.config.show_opencode_sessions;
        here.config.show_opencode_sessions = shown;
        type_window(500_000);
        here.follow_native_settings();
        assert_eq!(here.config.show_opencode_sessions, shown);
        assert!(!here.config_is_saved());
        here.save_config();
        assert_eq!(session.subagent_window("helper-model"), Some(500_000));
        let file = claude_switch_core::config::load(&roots);
        assert_eq!(file.show_opencode_sessions, shown);
        assert_eq!(file.native_agent.endpoints[0].models[1].window.typed, Some(500_000));
    }

    #[test]
    fn manual_read_reuses_inflight_refresh_and_test_does_not_cancel_it() {
        let server = GatedModelsServer::start(serde_json::json!({"data": [{"id": "reused-model"}]}));
        let name = unique_name("reuse-read");
        let ep = gateway(&name, &server.url, vec![NativeModel { id: "initial".into(), ..NativeModel::default() }]);
        let (mut st, _roots, _scratch) = real_app("reuse-read", vec![ep]);

        st.refresh_native_models_on_start();
        assert_eq!(st.native_model_refresh.in_flight(), 1);
        server.arrived.recv_timeout(Duration::from_secs(10)).expect("initial models request arrived");
        assert_eq!(server.models_count(), 1);

        // Settings "Test" must not discard the in-flight background model refresh.
        crate::dialogs::native_settings_test_endpoint(&mut st, 0);
        wait_native_page_job(&mut st);
        assert_eq!(st.native_model_refresh.in_flight(), 1, "Settings Test must leave background refresh running");

        // Manual "Read models" adopts the identical in-flight refresh without starting a second HTTP call.
        crate::dialogs::native_settings_read_models(&mut st, 0);
        assert_eq!(st.native_model_refresh.in_flight(), 0, "background job adopted by manual read");
        assert!(st.native_page.has_job());
        assert_eq!(server.models_count(), 1, "no second /v1/models request fired");

        server.release.send(()).unwrap();
        wait_native_page_job(&mut st);
        assert_eq!(st.config.native_agent.endpoints[0].models[0].id, "reused-model");
        assert_eq!(server.models_count(), 1);
    }
}
