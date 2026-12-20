//! Settings credential I/O, in submission order and off the window thread.

use std::collections::VecDeque;
use std::io;
use std::time::Instant;

use claude_switch_core::{Roots, secret};

use super::{AppState, Endpoint, HashMap, Job, SearchKind, refresh, start};
use crate::source::Source;

enum Action {
    Recover,
    Load { keys: Vec<String>, accounts: Vec<String> },
    Save { name: String, typed: String, origin: Option<String>, add: Option<Endpoint> },
    Remove { name: String, then: Option<Endpoint> },
}

impl Action {
    fn name(&self) -> Option<&str> {
        match self {
            Self::Save { name, .. } | Self::Remove { name, .. } => Some(name),
            Self::Load { .. } | Self::Recover => None,
        }
    }
}

enum Update {
    Recovered,
    Loaded { saved: HashMap<String, bool>, signed_in: Vec<(String, Option<Option<String>>)> },
    Changed { name: String, typed: Option<String>, then: Option<Endpoint>, result: io::Result<()> },
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Action>,
    job: Option<(Option<String>, Job<Update>)>,
}

impl Queue {
    pub(super) fn changing(&self, name: &str) -> bool {
        self.job.as_ref().is_some_and(|(active, _)| active.as_deref() == Some(name))
            || self.pending.iter().any(|action| action.name() == Some(name))
    }
}

fn run(roots: &Roots, action: Action) -> Update {
    match action {
        Action::Recover => {
            secret::finish_removals(roots);
            Update::Recovered
        }
        Action::Load { keys, accounts } => Update::Loaded {
            saved: keys
                .into_iter()
                .map(|name| {
                    let saved = matches!(secret::read(roots, &name), Ok(Some(_)));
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
            Update::Changed { name, typed: Some(typed), then: add, result }
        }
        Action::Remove { name, then } => {
            let result = secret::remove_queued(roots, &name);
            Update::Changed { name, typed: None, then, result }
        }
    }
}

pub(in super::super) fn load(st: &mut AppState) {
    let agent = &st.config.native_agent;
    let keys = agent.endpoints.iter().filter(|e| !e.chatgpt).map(Endpoint::secret).chain(
        agent
            .search
            .iter()
            .filter(|p| p.kind != SearchKind::SearXng)
            .map(|p| claude_switch_core::config::search_secret(&p.name)),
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
    st.native_page.credentials.pending.push_back(action);
    next(st);
}

fn next(st: &mut AppState) {
    let Source::Real(roots) = &st.source else { return };
    if st.native_page.credentials.job.is_none()
        && let Some(action) = st.native_page.credentials.pending.pop_front()
    {
        let roots = roots.clone();
        let name = action.name().map(str::to_owned);
        match Job::start(st.wake_fn(), move |_, _| run(&roots, action)) {
            Ok(job) => st.native_page.credentials.job = Some((name, job)),
            Err(e) => {
                st.error("The credential store could not be opened", e.to_string());
            }
        }
    }
}

pub(super) fn take(st: &mut AppState) -> bool {
    take_with(st, true)
}

fn take_with(st: &mut AppState, refresh_page: bool) -> bool {
    let Some(result) = st.native_page.credentials.job.as_ref().and_then(|(_, job)| job.finished()) else {
        return false;
    };
    st.native_page.credentials.job = None;
    match result {
        Some(Update::Recovered) => {}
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
        Some(Update::Changed { name, typed, then, result: Ok(()) }) => {
            st.native_page.saved.insert(name.clone(), typed.is_some());
            let added_with_key = typed.is_some();
            if let Some(typed) = typed {
                if st.native_page.typed_keys.get(&name) == Some(&typed) {
                    st.native_page.typed_keys.remove(&name);
                }
                st.toast("The key is saved.".into(), Instant::now());
            }
            if let Some(endpoint) = then {
                let i = if added_with_key && super::name_problem(st, &endpoint.name).is_none() {
                    let i = st.config.native_agent.add_endpoint(endpoint);
                    super::save(st);
                    Some(i)
                } else {
                    st.config.native_agent.endpoints.iter().position(|e| e == &endpoint)
                };
                if refresh_page && let Some(i) = i {
                    start(st, i, true);
                }
            }
        }
        Some(Update::Changed { typed, result: Err(e), .. }) => {
            let title = if typed.is_some() { "The key was not saved" } else { "The key was not removed" };
            st.error(title, e.to_string());
        }
        None => st.error("The credential store did not answer", "Try again.".into()),
    }
    next(st);
    if refresh_page {
        refresh(st);
    }
    true
}

pub(crate) fn finish(st: &mut AppState) {
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    while st.native_page.credentials.job.is_some() && Instant::now() < deadline {
        if !take_with(st, false) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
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
    enqueue(st, Action::Recover);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_applies_a_finished_key_save_before_adding_its_endpoint() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let endpoint = Endpoint { name: "Fixture".into(), ..Endpoint::default() };
        let name = endpoint.secret();
        let job = Job::start(st.wake_fn(), move |_, _| Update::Changed {
            name,
            typed: Some("fixture".into()),
            then: Some(endpoint),
            result: Ok(()),
        })
        .unwrap();
        st.native_page.credentials.job = Some((Some("Fixture".into()), job));
        assert!(st.config.native_agent.endpoints.is_empty());
        finish(&mut st);
        assert_eq!(st.config.native_agent.endpoints[0].name, "Fixture");
    }

    #[test]
    fn settings_stays_responsive_while_the_credential_store_waits() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let (release, gate) = std::sync::mpsc::channel();
        let job = Job::start(st.wake_fn(), move |_, _| {
            gate.recv().unwrap();
            Update::Changed { name: "provider/Groq".into(), typed: None, then: None, result: Ok(()) }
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
