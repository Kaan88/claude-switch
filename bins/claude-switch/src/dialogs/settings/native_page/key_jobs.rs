//! Settings credential I/O, in submission order and off the window thread.

use std::collections::VecDeque;
use std::io;
use std::time::Instant;

use claude_switch_core::{Roots, secret};

use super::{AppState, Endpoint, HashMap, Job, SearchKind, refresh, start};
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
        signed_in: Vec<(String, Option<Option<String>>)>,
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
    /// The last close stopped for a key that was still being saved.
    close_stopped: bool,
}

impl Queue {
    pub(super) fn changing(&self, name: &str) -> bool {
        self.job.as_ref().is_some_and(|(active, _)| active.as_deref() == Some(name))
            || self.pending.iter().any(|action| action.name() == Some(name))
    }

    /// Whether a typed key has not reached the store yet. A removal is finished at the next start.
    fn saves(&self) -> bool {
        (self.saving && self.job.is_some()) || self.pending.iter().any(|a| matches!(a, Action::Save { .. }))
    }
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
                    let email =
                        crate::chatgpt_login::read(roots, &name).ok().flatten().map(|stored| stored.grant.email);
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
        st.error("The key removal was not kept", e.to_string());
        return false;
    }
    enqueue(st, Action::Remove { name: name.to_owned(), then });
    true
}

fn enqueue(st: &mut AppState, action: Action) {
    if st.source.is_demo() {
        return;
    }
    if matches!(action, Action::Save { .. }) {
        st.native_page.credentials.close_stopped = false;
    }
    st.native_page.credentials.pending.push_back(action);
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
            st.native_page.credentials.pending.pop_front();
            continue;
        }
        let action = st.native_page.credentials.pending.pop_front().unwrap();
        let roots = roots.clone();
        let name = action.name().map(str::to_owned);
        st.native_page.credentials.saving = matches!(action, Action::Save { .. });
        match Job::start(st.wake_fn(), move |_, _| run(&roots, action)) {
            Ok(job) => st.native_page.credentials.job = Some((name, job)),
            Err(e) => st.error("The credential store could not be opened", e.to_string()),
        }
    }
}

pub(super) fn take(st: &mut AppState) -> bool {
    take_with(st, true, &mut None)
}

/// `refused`: why a key was not saved.
fn take_with(st: &mut AppState, refresh_page: bool, refused: &mut Option<String>) -> bool {
    next(st);
    let Some(result) = st.native_page.credentials.job.as_ref().and_then(|(_, job)| job.finished()) else {
        return false;
    };
    st.native_page.credentials.job = None;
    match result {
        Some(Update::Recovered(keys)) => {
            for (name, origin) in keys {
                confirm_saved(st, &name, &origin);
            }
        }
        Some(Update::Loaded { saved, signed_in }) => {
            st.native_page.saved.extend(saved);
            for (name, email) in signed_in {
                if let Some(email) = email {
                    st.native_page.signed_in.insert(name, email);
                } else {
                    st.native_page.signed_in.remove(&name);
                }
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
                    st.invalidate_search_key_cache();
                    st.sync_native_search();
                }
                st.toast("The key is saved.".into(), Instant::now());
            } else if origin.is_none() {
                st.invalidate_search_key_cache();
                st.sync_native_search();
            }
            if let Some(endpoint) = then {
                let i = st.config.native_agent.endpoints.iter().position(|e| e == endpoint.as_ref());
                if refresh_page && let Some(i) = i {
                    start(st, i, true);
                }
            }
        }
        Some(Update::Changed { typed, result: Err(e), .. }) => {
            let title = if typed.is_some() { "The key was not saved" } else { "The key was not removed" };
            if typed.is_some() {
                *refused = Some(e.to_string());
            }
            st.error(title, e.to_string());
        }
        None => {
            if st.native_page.credentials.saving {
                *refused = Some("The credential store did not answer.".into());
            }
            st.error("The credential store did not answer", "Try again.".into());
        }
    }
    next(st);
    if refresh_page {
        refresh(st);
    }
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

/// Waits for the changes under way before the window closes. An error says why it must stay: a
/// key that is still being saved is lost when the process ends, and one that was refused is only
/// in its field.
pub(crate) fn finish(st: &mut AppState) -> Result<(), String> {
    // A save may first wait for another window and for another process that change the store.
    finish_within(st, 2 * secret::LONGEST_WAIT + std::time::Duration::from_secs(1))
}

fn finish_within(st: &mut AppState, limit: std::time::Duration) -> Result<(), String> {
    next(st);
    let deadline = Instant::now() + limit;
    let mut refused = None;
    while st.native_page.credentials.job.is_some() && Instant::now() < deadline {
        if !take_with(st, false, &mut refused) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    if let Some(why) = refused {
        return Err(format!("{why} Save the key again in Settings › Native agent, or close again to exit without it."));
    }
    let credentials = &mut st.native_page.credentials;
    // Said once: the next close goes on without the key.
    credentials.close_stopped = credentials.saves() && !credentials.close_stopped;
    if credentials.close_stopped {
        return Err(
            "The system's key store is busy, so a key is still being saved. Wait for \"The key is saved.\", or \
                    close again to exit without it."
                .into(),
        );
    }
    Ok(())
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
mod tests {
    use super::*;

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
        finish(&mut st).unwrap();
        let job =
            Job::start(st.wake_fn(), move |_, _| Update::Recovered(vec![(name, "https://fixture.invalid".into())]))
                .unwrap();
        st.native_page.credentials.job = Some((None, job));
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
        let saving = |st: &mut AppState, result: io::Result<()>| {
            let (release, gate) = std::sync::mpsc::channel::<()>();
            let job = Job::start(st.wake_fn(), move |_, _| {
                let _ = gate.recv();
                Update::Changed { name: "A".into(), typed: Some("typed".into()), then: None, origin: None, result }
            })
            .unwrap();
            st.native_page.typed_keys.insert("A".into(), "typed".into());
            st.native_page.credentials.job = Some((Some("A".into()), job));
            st.native_page.credentials.saving = true;
            release
        };
        let release = saving(&mut st, Ok(()));
        let why = finish_within(&mut st, Duration::ZERO).unwrap_err();
        assert!(why.contains("still being saved") && why.contains("close again"), "{why}");
        assert!(st.native_page.credentials.changing("A"), "the save goes on");
        finish_within(&mut st, Duration::ZERO).expect("the second close exits");
        // The user waited instead: it is saved, and the window closes.
        finish_within(&mut st, Duration::ZERO).unwrap_err();
        release.send(()).unwrap();
        finish_within(&mut st, Duration::from_secs(60)).unwrap();
        assert!(st.toasts.current().any(|(_, t)| t == "The key is saved."));

        let release = saving(&mut st, Err(io::Error::other("Fixture refusal.")));
        release.send(()).unwrap();
        let why = finish_within(&mut st, Duration::from_secs(60)).unwrap_err();
        assert!(why.starts_with("Fixture refusal."), "{why}");
        assert_eq!(st.native_page.typed_keys.get("A").map(String::as_str), Some("typed"), "still in its field");
        finish_within(&mut st, Duration::from_secs(60)).expect("the second close exits");

        // A removal is kept on disk and finished at the next start: no reason to stay.
        let _release = saving(&mut st, Ok(()));
        st.native_page.credentials.saving = false;
        finish_within(&mut st, Duration::ZERO).unwrap();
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
