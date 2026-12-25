//! Settings credential I/O, in submission order and off the window thread.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::time::Instant;

use claude_switch_core::{Roots, secret};

use super::{AppState, Endpoint, HashMap, Job, SearchKind, native_providers, refresh, start};
use crate::source::Source;

enum Action {
    Recover(Vec<(String, String)>),
    Load { keys: Vec<(String, Option<String>)>, accounts: Vec<String> },
    Save { name: String, typed: String, origin: Option<String>, add: Option<Endpoint> },
    Remove { name: String, then: Option<Endpoint> },
}

impl Action {
    fn name(&self) -> Option<&str> {
        match self {
            Self::Save { name, .. } | Self::Remove { name, .. } => Some(name),
            Self::Load { .. } | Self::Recover(_) => None,
        }
    }
}

enum Update {
    Recovered(Vec<(String, String)>),
    Loaded {
        saved: HashMap<String, bool>,
        signed_in: Vec<(String, Option<super::AccountState>)>,
    },
    Changed {
        name: String,
        origin: Option<String>,
        typed: Option<String>,
        then: Option<Box<Endpoint>>,
        result: io::Result<()>,
    },
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Action>,
    job: Option<(Option<String>, Job<Update>)>,
    /// The running job saves a key.
    saving: bool,
    /// Why typed keys were not saved, by their name in the store, until they are saved, removed,
    /// their field is emptied or a second close gives them up. `None`: the key in the form of a
    /// provider that could not be added.
    refused: BTreeMap<Option<String>, String>,
    /// A close stopped for the keys not saved yet: the next one goes on without them.
    close_stopped: bool,
}

impl Queue {
    pub(super) fn changing(&self, name: &str) -> bool {
        self.job.as_ref().is_some_and(|(active, _)| active.as_deref() == Some(name))
            || self.pending.iter().any(|action| action.name() == Some(name))
    }

    /// The keys, by their name in the store, that have not reached it yet. A removal is finished
    /// at the next start.
    fn unsaved(&self) -> impl Iterator<Item = &str> {
        let running = self.job.as_ref().filter(|_| self.saving).and_then(|(name, _)| name.as_deref());
        let waiting = self.pending.iter().filter(|action| matches!(action, Action::Save { .. }));
        running.into_iter().chain(waiting.filter_map(Action::name))
    }

    pub(super) fn saves(&self) -> bool {
        self.unsaved().next().is_some()
    }

    /// Whether a new provider with a key waits for the settings to take it. Its form then keeps
    /// what was typed and takes nothing else: a second one could only be lost, or lose the first.
    pub(super) fn adds(&self) -> bool {
        self.pending.iter().any(|action| matches!(action, Action::Save { add: Some(_), .. }))
    }
}

/// Another provider was picked in the form: one that could not be added is given up.
pub(in super::super) fn form_changed(st: &mut AppState) {
    st.native_page.credentials.refused.remove(&None);
}

fn run(roots: &Roots, action: Action) -> Update {
    match action {
        Action::Recover(keys) => {
            secret::finish_removals(roots);
            Update::Recovered(
                keys.into_iter()
                    .filter(|(name, origin)| matches!(secret::read_at(roots, name, origin), Ok(Some(_))))
                    .collect(),
            )
        }
        Action::Load { keys, accounts } => Update::Loaded {
            saved: keys
                .into_iter()
                .map(|(name, origin)| {
                    let value = match origin {
                        Some(origin) => secret::read_at(roots, &name, &origin),
                        None => secret::read(roots, &name),
                    };
                    // A removal that failed can be tried again with Remove; until then a new key
                    // under the name is refused.
                    let saved = matches!(value, Ok(Some(_))) || secret::removal_pending(roots, &name);
                    (name, saved)
                })
                .collect(),
            signed_in: accounts
                .into_iter()
                .map(|name| {
                    let email = crate::chatgpt_login::read(roots, &name)
                        .map(|stored| stored.map(|s| s.grant.email))
                        .transpose();
                    (name, email)
                })
                .collect(),
        },
        Action::Save { name, typed, origin, add } => {
            let result = secret::save_at(roots, &name, origin.as_deref(), typed.trim());
            Update::Changed { name, typed: Some(typed), then: add.map(Box::new), origin, result }
        }
        Action::Remove { name, then } => {
            let result = secret::remove_queued(roots, &name);
            Update::Changed { name, typed: None, then: then.map(Box::new), origin: None, result }
        }
    }
}

/// Global search can offer Sign out before Models has been opened.
pub(in super::super) fn load_accounts(st: &mut AppState) {
    let accounts: Vec<_> =
        st.config.native_agent.endpoints.iter().filter(|e| e.chatgpt).map(|e| e.name.clone()).collect();
    if !accounts.is_empty() {
        enqueue(st, Action::Load { keys: Vec::new(), accounts });
    }
}

pub(in super::super) fn load(st: &mut AppState) {
    let agent = &st.config.native_agent;
    let endpoints = agent.endpoints.iter().filter(|e| !e.chatgpt).map(|e| {
        let origin = e
            .provider
            .as_ref()
            .filter(|p| p.key_pending)
            .map(|_| claude_switch_agent::providers::origin(&e.base_url).unwrap_or_default());
        (e.secret(), origin)
    });
    let keys = endpoints.chain(
        agent
            .search
            .iter()
            .filter(|p| p.kind != SearchKind::SearXng)
            .map(|p| (claude_switch_core::config::search_secret(&p.name), None)),
    );
    let accounts = agent.endpoints.iter().filter(|e| e.chatgpt).map(|e| e.name.clone());
    enqueue(st, Action::Load { keys: keys.collect(), accounts: accounts.collect() });
}

pub(in super::super) fn save(st: &mut AppState, name: &str, add: Option<Endpoint>) {
    let typed = st.native_page.typed_keys.get(name).cloned().unwrap_or_default();
    if typed.trim().is_empty() {
        st.error("No key was saved", "Type the key into the API key field first.".into());
    } else if st.source.is_demo() {
        st.toast("The demo saves no keys.".into(), Instant::now());
    } else {
        let endpoint = add.as_ref().or_else(|| st.config.native_agent.endpoints.iter().find(|e| e.secret() == name));
        let origin = endpoint.and_then(|e| claude_switch_agent::providers::origin(&e.base_url));
        if endpoint.is_some() && origin.is_none() {
            st.error("The key was not saved", "Enter a valid endpoint address first.".into());
            return;
        }
        if let Some(mut endpoint) = add.clone() {
            endpoint.provider.as_mut().expect("new preset").key_pending = true;
            st.config.native_agent.add_endpoint(endpoint);
            super::save(st);
        }
        enqueue(st, Action::Save { name: name.to_owned(), typed, origin, add });
    }
}

pub(in super::super) fn remove(st: &mut AppState, name: &str, then: Option<Endpoint>) -> bool {
    if let Source::Real(roots) = &st.source
        && let Err(e) = secret::queue_remove(roots, name)
    {
        st.native_settings_error("The key removal was not kept", e.to_string());
        return false;
    }
    if name.starts_with("search/") {
        st.search_key_changed(name, None);
        st.sync_native_search();
    }
    enqueue(st, Action::Remove { name: name.to_owned(), then });
    true
}

fn enqueue(st: &mut AppState, action: Action) {
    if st.source.is_demo() {
        return;
    }
    let credentials = &mut st.native_page.credentials;
    if let Action::Save { add, .. } = &action {
        credentials.close_stopped = false;
        if add.is_some() {
            credentials.refused.remove(&None);
        }
    }
    if let Some(name) = action.name() {
        credentials.refused.remove(&Some(name.to_owned()));
    }
    credentials.pending.push_back(action);
    next(st);
}

fn next(st: &mut AppState) {
    let Source::Real(roots) = &st.source else { return };
    let roots = roots.clone();
    while st.native_page.credentials.job.is_none() {
        let Some(action) = st.native_page.credentials.pending.front() else { return };
        if let Action::Save { name, add: Some(_), .. } = action
            && !st.has_saved_native_provider(name)
        {
            // A new provider must reach disk before its key reaches the store.
            if st.config_job.is_some() {
                return;
            }
            // It did not: the error bar says why. Its form still has all of it, the key too.
            let Some(Action::Save { name, add: Some(endpoint), .. }) = st.native_page.credentials.pending.pop_front()
            else {
                unreachable!("looked at above")
            };
            st.native_page.typed_keys.remove(&name);
            let why = format!("{} could not be added to the settings.", endpoint.name);
            st.native_page.credentials.refused.insert(None, why);
            refresh(st);
            continue;
        }
        let action = st.native_page.credentials.pending.pop_front().unwrap();
        if matches!(action, Action::Save { add: Some(_), .. }) {
            native_providers::clear(st);
            refresh(st);
        }
        let roots = roots.clone();
        let name = action.name().map(str::to_owned);
        let saving = matches!(action, Action::Save { .. });
        match start_job(st, move || run(&roots, action)) {
            Ok(job) => {
                st.native_page.credentials.saving = saving;
                st.native_page.credentials.job = Some((name, job));
            }
            Err(e) => {
                if saving {
                    st.native_page.credentials.refused.insert(name, format!("The key could not be saved: {e}"));
                }
                st.native_settings_error("The credential store could not be opened", e.to_string());
            }
        }
    }
}

fn start_job(st: &AppState, work: impl FnOnce() -> Update + Send + 'static) -> io::Result<Job<Update>> {
    #[cfg(test)]
    if tests::NO_THREADS.get() {
        return Err(io::Error::other("Fixture has no threads."));
    }
    Job::start(st.wake_fn(), move |_, _| work())
}

pub(super) fn take(st: &mut AppState) -> bool {
    take_with(st, true)
}

/// `reads`: a new provider's models are read next.
fn take_with(st: &mut AppState, reads: bool) -> bool {
    next(st);
    let Some(result) = st.native_page.credentials.job.as_ref().and_then(|(_, job)| job.finished()) else {
        return false;
    };
    let name = st.native_page.credentials.job.take().and_then(|(name, _)| name);
    let accounts_loaded = matches!(&result, Some(Update::Loaded {signed_in, ..}) if !signed_in.is_empty());
    match result {
        Some(Update::Recovered(keys)) => {
            for (name, origin) in keys {
                confirm_saved(st, &name, &origin);
            }
        }
        Some(Update::Loaded { saved, signed_in }) => {
            st.native_page.saved.extend(saved);
            let checked_accounts = !signed_in.is_empty();
            for (name, email) in signed_in {
                if crate::chatgpt_login::signed_out(&name) {
                    st.native_page.signed_in.remove(&name);
                } else if let Some(email) = email {
                    st.native_page.signed_in.insert(name, email);
                } else {
                    st.native_page.signed_in.remove(&name);
                }
            }
            if checked_accounts {
                st.sync_open_native_models();
            }
        }
        Some(Update::Changed { name, typed, then, origin, result: Ok(()) }) => {
            st.native_page.saved.insert(name.clone(), typed.is_some());
            let affected: Vec<String> = st
                .config
                .native_agent
                .endpoints
                .iter()
                .filter(|e| e.secret() == name)
                .map(|e| e.name.clone())
                .collect();
            for ep_name in affected {
                st.bump_native_endpoint_generation(&ep_name);
            }
            if let Some(typed) = typed {
                if st.native_page.typed_keys.get(&name) == Some(&typed) {
                    st.native_page.typed_keys.remove(&name);
                }
                if let Some(origin) = origin {
                    confirm_saved(st, &name, &origin);
                    st.native_key_saved(&name, &origin, typed.trim());
                } else {
                    // A queued removal already revoked this key while the save was in flight.
                    if !st.native_page.credentials.changing(&name) {
                        st.search_key_changed(&name, Some(typed.trim()));
                    }
                    st.sync_native_search();
                }
                st.toast("The key is saved.".into(), Instant::now());
            } else if origin.is_none() {
                st.search_key_changed(&name, None);
                st.sync_native_search();
            }
            if let Some(endpoint) = then {
                let i = st.config.native_agent.endpoints.iter().position(|e| e == endpoint.as_ref());
                if reads && let Some(i) = i {
                    start(st, i, true);
                }
            }
        }
        Some(Update::Changed { typed, result: Err(e), .. }) => {
            let title = if typed.is_some() { "The key was not saved" } else { "The key was not removed" };
            if typed.is_some() {
                st.native_page.credentials.refused.insert(name, e.to_string());
            }
            st.native_settings_error(title, e.to_string());
        }
        None => {
            if st.native_page.credentials.saving {
                st.native_page.credentials.refused.insert(name, "The credential store did not answer.".into());
            }
            st.native_settings_error("The credential store did not answer", "Try again.".into());
        }
    }
    next(st);
    if accounts_loaded {
        super::super::refresh_search(st);
    }
    // Also when a close waits: it may stop, with Settings still open.
    refresh(st);
    true
}

fn confirm_saved(st: &mut AppState, name: &str, origin: &str) {
    if let Some(e) =
        st.config.native_agent.endpoints.iter_mut().find(|e| {
            e.secret() == name && claude_switch_agent::providers::origin(&e.base_url).as_deref() == Some(origin)
        })
    {
        st.native_page.saved.insert(name.to_owned(), true);
        if let Some(p) = &mut e.provider
            && std::mem::take(&mut p.key_pending)
        {
            super::save(st);
        }
    }
}

/// Waits for the keys being saved before the window closes, or restarts for an update. An error
/// says why it must stay, once: a key that is still being saved is lost when the process ends,
/// and one that was refused is only in its field. The next close goes on without them, and
/// without waiting again. The other changes are finished at the next start.
pub(crate) fn finish(st: &mut AppState) -> Result<(), String> {
    // A save may first wait for another window and for another process that change the store.
    finish_within(st, 2 * secret::LONGEST_WAIT + std::time::Duration::from_secs(1))
}

fn finish_within(st: &mut AppState, limit: std::time::Duration) -> Result<(), String> {
    while take_with(st, false) {}
    if st.native_page.credentials.close_stopped {
        st.native_page.credentials.refused.clear();
        return Ok(());
    }
    let deadline = Instant::now() + limit;
    while st.native_page.credentials.saves() && Instant::now() < deadline {
        if !take_with(st, false) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let page = &mut st.native_page;
    // One whose field was emptied since is given up. The others stay recorded: when one of them
    // is saved after all, the rest is still unsaved.
    page.credentials.refused.retain(|name, _| match name {
        Some(name) => page.typed_keys.get(name).is_some_and(|key| !key.trim().is_empty()),
        None => page.new.has_key(),
    });
    let Some(why) = unsaved_keys(st) else { return Ok(()) };
    st.native_page.credentials.close_stopped = true;
    Err(why)
}

/// Which keys would be lost now, by their providers' names, and why.
fn unsaved_keys(st: &AppState) -> Option<String> {
    let queue = &st.native_page.credentials;
    let refused: Vec<String> = queue.refused.keys().map(|name| provider_of(st, name.as_deref())).collect();
    let saving: Vec<String> = queue.unsaved().map(|name| provider_of(st, Some(name))).collect();
    let mut say = Vec::new();
    // The store refuses several for one reason, as a rule.
    for why in queue.refused.values().map(|why| format!("{}.", why.trim_end_matches('.'))) {
        if !say.contains(&why) {
            say.push(why);
        }
    }
    let mut todo = Vec::new();
    if !refused.is_empty() {
        let key = if refused.len() == 1 { "key" } else { "keys" };
        say.push(format!("Not saved: the {key} of {}.", refused.join(", ")));
        todo.push(format!("Save the {key} again in Settings › Native tabs › Models"));
    }
    if !saving.is_empty() {
        let (key, are) = if saving.len() == 1 { ("key", "is") } else { ("keys", "are") };
        say.push(format!(
            "The system's key store is busy: the {key} of {} {are} still being saved.",
            saving.join(", ")
        ));
        let wait = if todo.is_empty() { "Wait" } else { "wait" };
        todo.push(format!("{wait} for \"The key is saved.\""));
    }
    if todo.is_empty() {
        return None;
    }
    let again = if st.switch_update.restarting { "restart again to go on" } else { "close again to exit" };
    let them = if refused.len() + saving.len() == 1 { "it" } else { "them" };
    Some(format!("{} {}, or {again} without {them}.", say.join(" "), todo.join(" and ")))
}

/// The endpoint or search provider a key is for, as Settings calls it; `None`: the one in the form.
fn provider_of(st: &AppState, secret: Option<&str>) -> String {
    let Some(secret) = secret else {
        let name = st.native_page.new_name.trim();
        return if name.is_empty() { "the new provider".into() } else { name.to_owned() };
    };
    let agent = &st.config.native_agent;
    let endpoint = agent.endpoints.iter().find(|e| !e.chatgpt && e.secret() == secret).map(|e| &e.name);
    let search = || agent.search.iter().find(|p| claude_switch_core::config::search_secret(&p.name) == secret);
    endpoint.or_else(|| Some(&search()?.name)).cloned().unwrap_or_else(|| secret.to_owned())
}

pub(crate) fn startup(st: &mut AppState) {
    let Source::Real(roots) = &st.source else { return };
    if st.config_damaged {
        return;
    }
    let keys = st
        .config
        .native_agent
        .endpoints
        .iter()
        .filter(|e| !e.chatgpt)
        .map(|e| (e.secret(), claude_switch_agent::providers::origin(&e.base_url).unwrap_or_default()));
    if let Err(e) = secret::bind_endpoints(roots, keys) {
        st.native_page.origin_binding_failed = true;
        st.error("Could not bind saved keys", format!("{e} Restart before changing an endpoint address."));
    }
    let pending = st
        .config
        .native_agent
        .endpoints
        .iter()
        .filter(|e| e.provider.as_ref().is_some_and(|p| p.key_pending))
        .filter_map(|e| Some((e.secret(), claude_switch_agent::providers::origin(&e.base_url)?)))
        .collect();
    enqueue(st, Action::Recover(pending));
}

#[cfg(test)]
pub(in super::super) mod tests {
    use super::*;

    thread_local! {
        /// No worker thread can be started.
        pub(in crate::dialogs::settings) static NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    const LONG: std::time::Duration = std::time::Duration::from_secs(60);

    /// What the open window does until the running change has ended.
    fn taken(st: &mut AppState) {
        let deadline = Instant::now() + LONG;
        while !take(st) {
            assert!(Instant::now() < deadline, "the change did not end");
            std::thread::yield_now();
        }
    }

    /// The store is at work on something else until the sender is gone: what is asked meanwhile
    /// waits.
    pub(in crate::dialogs::settings) fn hold(st: &mut AppState) -> std::sync::mpsc::Sender<()> {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let job = Job::start(st.wake_fn(), move |_, _| {
            let _ = gate.recv();
            Update::Recovered(vec![])
        });
        st.native_page.credentials.saving = false;
        st.native_page.credentials.job = Some((None, job.unwrap()));
        release
    }

    /// Saving the key typed for A, which ends with `result` once the sender says so or is gone.
    fn saving(st: &mut AppState, result: io::Result<()>) -> std::sync::mpsc::Sender<()> {
        saving_for(st, "A", result)
    }

    fn saving_for(st: &mut AppState, name: &str, result: io::Result<()>) -> std::sync::mpsc::Sender<()> {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let changed = name.to_owned();
        let job = Job::start(st.wake_fn(), move |_, _| {
            let _ = gate.recv();
            Update::Changed { name: changed, typed: Some("typed".into()), then: None, origin: None, result }
        })
        .unwrap();
        st.native_page.typed_keys.insert(name.into(), "typed".into());
        let credentials = &mut st.native_page.credentials;
        (credentials.job, credentials.saving) = (Some((Some(name.into()), job)), true);
        // As a new save does.
        credentials.close_stopped = false;
        credentials.refused.remove(&Some(name.into()));
        release
    }

    fn refusal() -> io::Result<()> {
        Err(io::Error::other("Fixture refusal."))
    }

    #[test]
    fn a_new_provider_is_durable_while_its_key_save_waits() {
        let scratch = crate::testing::Scratch::created("cs-pending-provider");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.source = Source::Real(roots.clone());
        let endpoint = Endpoint {
            name: "Fixture".into(),
            base_url: "https://fixture.invalid".into(),
            provider: Some(claude_switch_core::config::Provider { id: "groq".into(), ..Default::default() }),
            ..Default::default()
        };
        let name = endpoint.secret();
        let (release, gate) = std::sync::mpsc::channel();
        let job = Job::start(st.wake_fn(), move |_, _| {
            gate.recv().unwrap();
            Update::Recovered(vec![])
        })
        .unwrap();
        st.native_page.credentials.job = Some((None, job));
        st.native_page.typed_keys.insert(name.clone(), "fixture-value".into());
        save(&mut st, &name, Some(endpoint));
        st.drain_config();
        let (saved, _) = st.source.load_config();
        assert!(saved.native_agent.endpoints[0].provider.as_ref().unwrap().key_pending);
        assert!(!std::fs::read_to_string(roots.config_file()).unwrap().contains("fixture-value"));
        // Simulate the next start finding the credential, without using a real store.
        st.native_page.credentials.pending.clear();
        release.send(()).unwrap();
        taken(&mut st);
        finish(&mut st).unwrap();
        let job =
            Job::start(st.wake_fn(), move |_, _| Update::Recovered(vec![(name, "https://fixture.invalid".into())]))
                .unwrap();
        st.native_page.credentials.job = Some((None, job));
        taken(&mut st);
        finish(&mut st).unwrap();
        st.drain_config();
        let (saved, _) = st.source.load_config();
        assert!(!saved.native_agent.endpoints[0].provider.as_ref().unwrap().key_pending);
    }

    /// The store is busy for longer than closing waits, or refuses the key: the window stays and
    /// says so once. Closing again exits without the key.
    #[test]
    fn closing_never_drops_a_typed_key_without_a_word() {
        use std::time::Duration;
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let release = saving(&mut st, Ok(()));
        let why = finish_within(&mut st, Duration::ZERO).unwrap_err();
        assert!(why.contains("still being saved") && why.contains("close again"), "{why}");
        assert!(st.native_page.credentials.changing("A"), "the save goes on");
        finish_within(&mut st, Duration::ZERO).expect("the second close exits");
        // The user waited instead: it is saved, and the window closes.
        release.send(()).unwrap();
        taken(&mut st);
        finish_within(&mut st, LONG).unwrap();
        assert!(st.toasts.current().any(|(_, t)| t == "The key is saved."));

        let release = saving(&mut st, refusal());
        release.send(()).unwrap();
        let why = finish_within(&mut st, LONG).unwrap_err();
        assert!(why.starts_with("Fixture refusal."), "{why}");
        assert_eq!(st.native_page.typed_keys.get("A").map(String::as_str), Some("typed"), "still in its field");
        finish_within(&mut st, LONG).expect("the second close exits");

        // A removal is kept on disk and finished at the next start: no reason to stay.
        let _release = saving(&mut st, Ok(()));
        st.native_page.credentials.saving = false;
        finish_within(&mut st, Duration::ZERO).unwrap();
    }

    /// Whatever became of the save meanwhile; and nothing but a save is waited for.
    #[test]
    fn a_close_stops_once_and_waits_once() {
        use std::time::Duration;
        let mut st = AppState::new(Source::Demo, None, Default::default());
        // Still busy at the second close: it does not wait again.
        let _never = saving(&mut st, Ok(()));
        finish_within(&mut st, Duration::ZERO).unwrap_err();
        let asked = Instant::now();
        finish_within(&mut st, LONG).expect("the second close exits");
        assert!(asked.elapsed() < LONG / 2, "it waited again");
        // Refused between the two closes.
        let release = saving(&mut st, refusal());
        finish_within(&mut st, Duration::ZERO).unwrap_err();
        release.send(()).unwrap();
        taken(&mut st);
        finish_within(&mut st, LONG).expect("told once is enough");
        // A removal that hangs keeps no window.
        let _never = saving(&mut st, Ok(()));
        st.native_page.credentials.saving = false;
        let asked = Instant::now();
        finish_within(&mut st, LONG).unwrap();
        assert!(asked.elapsed() < LONG / 2, "it waited for a removal");
    }

    /// The refusal came while something else held the exit up, or no thread could be started: the
    /// close still says so. A key that was given up or saved since is no reason to stay.
    #[test]
    fn a_close_tells_of_a_key_refused_before_it() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        drop(saving(&mut st, refusal()));
        taken(&mut st);
        assert!(finish_within(&mut st, LONG).unwrap_err().starts_with("Fixture refusal."));
        finish_within(&mut st, LONG).expect("the second close exits");

        drop(saving(&mut st, refusal()));
        taken(&mut st);
        st.native_page.typed_keys.insert("A".into(), String::new());
        finish_within(&mut st, LONG).expect("the field was emptied");

        let scratch = crate::testing::Scratch::created("cs-key-no-thread");
        st.source = Source::Real(Roots { home: scratch.join("home"), appdata: scratch.join("appdata") });
        st.native_page.typed_keys.insert("A".into(), "typed".into());
        NO_THREADS.set(true);
        save(&mut st, "A", None);
        let why = finish_within(&mut st, LONG).unwrap_err();
        NO_THREADS.set(false);
        assert!(why.contains("Fixture has no threads.") && why.contains("Save the key again"), "{why}");
        assert_eq!(st.native_page.typed_keys.get("A").map(String::as_str), Some("typed"), "still in its field");
        finish_within(&mut st, LONG).expect("the second close exits");
    }

    /// The store takes no key: each is told of, by its provider's name, until it is saved, its
    /// field is emptied or the second close gives it up.
    #[test]
    fn every_refused_key_is_told_of_until_it_is_saved_or_given_up() {
        use claude_switch_core::config::{Provider, SearchProvider};
        let scratch = crate::testing::Scratch::created("cs-keys-refused");
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let provider = Provider { id: "groq".into(), key_name: Some("8f1c".into()), ..Default::default() };
        for (name, provider) in [("Gateway", None), ("My Groq", Some(provider))] {
            let base_url = "https://fixture.invalid".into();
            let endpoint = Endpoint { name: name.into(), base_url, provider, ..Default::default() };
            st.config.native_agent.endpoints.push(endpoint);
        }
        let brave = SearchProvider { name: "Brave".into(), kind: SearchKind::Brave, ..Default::default() };
        st.config.native_agent.search.push(brave);
        st.source = Source::Real(Roots { home: scratch.join("home"), appdata: scratch.join("appdata") });
        NO_THREADS.set(true);
        for name in ["Gateway", "provider/8f1c", "search/Brave"] {
            st.native_page.typed_keys.insert(name.into(), "typed".into());
            save(&mut st, name, None);
        }
        NO_THREADS.set(false);
        // From here on nothing could reach the store.
        st.source = Source::Demo;
        let why = finish_within(&mut st, LONG).unwrap_err();
        assert!(why.contains("Not saved: the keys of Gateway, My Groq, Brave."), "{why}");
        assert!(!why.contains("8f1c") && !why.contains("typed"), "{why}");
        assert_eq!(why.matches("Fixture has no threads.").count(), 1, "{why}");

        // One is saved after all: the others are still unsaved.
        drop(saving_for(&mut st, "search/Brave", Ok(())));
        taken(&mut st);
        let why = finish_within(&mut st, LONG).unwrap_err();
        assert!(why.contains("Not saved: the keys of Gateway, My Groq."), "{why}");

        // One is still being saved beside a refused one: both are named.
        let release = saving_for(&mut st, "provider/8f1c", refusal());
        let why = finish_within(&mut st, std::time::Duration::ZERO).unwrap_err();
        assert!(why.contains("Not saved: the key of Gateway."), "{why}");
        assert!(why.contains("the key of My Groq is still being saved.") && why.contains("without them"), "{why}");
        drop(release);
        taken(&mut st);

        // A field emptied is given up; the second close gives up the rest. (Another save in
        // between would let the next close stop again.)
        st.native_page.typed_keys.insert("Gateway".into(), " ".into());
        st.native_page.credentials.close_stopped = false;
        let why = finish_within(&mut st, LONG).unwrap_err();
        assert!(why.contains("Not saved: the key of My Groq.") && !why.contains("Gateway"), "{why}");
        finish_within(&mut st, LONG).expect("the second close exits");
        st.native_page.credentials.close_stopped = false;
        finish_within(&mut st, LONG).expect("given up");
    }

    #[test]
    fn a_restart_for_an_update_waits_for_a_key_and_tells_of_a_refused_one() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let release = saving(&mut st, refusal());
        assert!(st.switch_restart_allowed().unwrap_err().starts_with("An API key is still being saved."));
        release.send(()).unwrap();
        taken(&mut st);
        st.switch_restart_allowed().unwrap();
        st.switch_update.restarting = true;
        let why = finish_within(&mut st, LONG).unwrap_err();
        assert!(why.starts_with("Fixture refusal.") && why.contains("restart again to go on"), "{why}");
        finish_within(&mut st, LONG).expect("the second restart goes on");
    }
    #[test]
    fn settings_stays_responsive_while_the_credential_store_waits() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let (release, gate) = std::sync::mpsc::channel();
        let job = Job::start(st.wake_fn(), move |_, _| {
            gate.recv().unwrap();
            Update::Changed { name: "provider/Groq".into(), typed: None, then: None, origin: None, result: Ok(()) }
        })
        .unwrap();
        st.native_page.credentials.job = Some((Some("provider/Groq".into()), job));
        assert!(st.native_page.credentials.changing("provider/Groq"));
        assert!(!take(&mut st));
        assert!(!st.native_page.saved.contains_key("provider/Groq"));
        release.send(()).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !take(&mut st) {
            assert!(Instant::now() < deadline, "the credential result did not arrive");
            std::thread::yield_now();
        }
        assert_eq!(st.native_page.saved.get("provider/Groq"), Some(&false));
        assert!(!st.native_page.credentials.changing("provider/Groq"));
    }
}
