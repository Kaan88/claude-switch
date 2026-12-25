//! The models of the native endpoints as a native tab's own picker has them, with their names,
//! backends, faster versions and hidden aliases, for the other lists of them: New session, the
//! handover review, an old chat whose endpoint is gone, the reviewers and the summary writers.

use claude_switch_core::config::{Endpoint, split_version};

use super::endpoint_models;
use crate::opencode_chat::types::{ModelInfo, ModelRef};

#[derive(Debug)]
pub(crate) struct NativeChoices {
    pub(crate) list: Vec<ModelInfo>,
    pub(crate) at: usize,
    /// The user took the one at `at`; otherwise it is only the first.
    picked: bool,
}

impl NativeChoices {
    pub(crate) fn new(endpoints: &[Endpoint]) -> Self {
        Self { list: offered(endpoints, None), at: 0, picked: false }
    }

    /// The settings changed: what the user picked stays selected while it can be used, also when it
    /// turns out to be a floating alias. False when it is gone and the first one took its place.
    pub(crate) fn refresh(&mut self, endpoints: &[Endpoint]) -> bool {
        let picked = self.current().filter(|_| self.picked);
        let picked = picked.map(|m| ModelRef { provider: m.provider.clone(), id: m.id.clone(), variant: None });
        self.list = offered(endpoints, picked.as_ref());
        let at = picked.and_then(|model| self.list.iter().position(|m| m.is(&model)));
        let stays = at.is_some() || !self.picked;
        self.picked = at.is_some();
        self.at = at.unwrap_or(0);
        stays
    }

    pub(crate) fn pick(&mut self, at: usize) {
        if at < self.list.len() {
            (self.at, self.picked) = (at, true);
        }
    }

    pub(crate) fn current(&self) -> Option<&ModelInfo> {
        self.list.get(self.at)
    }

    /// The endpoint and model id a session is started with.
    pub(crate) fn target(&self) -> Option<(String, String)> {
        self.current().map(|m| (m.provider.clone(), m.id.clone()))
    }
}

/// What an old chat on `model` can go on with: that model where it is still listed, otherwise all
/// that a new session is offered.
pub(crate) fn for_chat(endpoints: &[Endpoint], model: Option<&str>) -> Vec<ModelInfo> {
    let own = endpoint_models(endpoints).into_iter().map(|(_, _, info)| info).filter(|info| Some(&*info.id) == model);
    let own: Vec<_> = own.collect();
    if own.is_empty() { offered(endpoints, None) } else { own }
}

/// The models for Switch's own requests (a summary, a review): never a faster version. The one
/// `saved` for it, as `(endpoint, model)`, stays also when it is a floating alias.
pub(crate) fn for_requests(endpoints: &[Endpoint], saved: Option<(&str, &str)>) -> Vec<ModelInfo> {
    let saved = saved.map(|(endpoint, id)| ModelRef { provider: endpoint.into(), id: id.into(), variant: None });
    let mut models = offered(endpoints, saved.as_ref());
    models.retain(|m| split_version(&m.id).is_none());
    models
}

/// Endpoints that list nothing but floating aliases could start no session without them: only then
/// they are offered, and then all of them, whichever is picked.
fn offered(endpoints: &[Endpoint], picked: Option<&ModelRef>) -> Vec<ModelInfo> {
    let all: Vec<_> = endpoint_models(endpoints).into_iter().map(|(_, _, model)| model).collect();
    if all.iter().any(|m| !m.hidden_alias) { all.into_iter().filter(|m| m.offered(picked)).collect() } else { all }
}

/// Finding: on a gateway that lists only aliases, the one picked or saved hid all the others.
#[test]
fn a_picked_alias_does_not_hide_the_others_where_only_aliases_are_listed() {
    let mut endpoints = super::listed_endpoints();
    let all = endpoint_models(&endpoints);
    let alias = all.iter().find(|m| m.2.hidden_alias).expect("the fixture lists an alias").2.clone();
    endpoints.retain(|e| e.name == alias.provider);
    let mut second = endpoints[0].models.iter().find(|m| m.id == alias.id).unwrap().clone();
    second.id = "haiku".into();
    endpoints[0].models.retain(|m| m.id == alias.id);
    endpoints[0].models.push(second);
    let ids = |models: Vec<ModelInfo>| models.into_iter().map(|m| m.id).collect::<Vec<_>>();
    let both = ids(offered(&endpoints, None));
    assert_eq!(both.len(), 2, "{both:?}");
    assert_eq!(ids(for_requests(&endpoints, Some((&alias.provider, &alias.id)))), both);
    let mut choices = NativeChoices::new(&endpoints);
    choices.pick(1);
    let picked = choices.target();
    assert!(choices.refresh(&endpoints));
    assert_eq!((ids(choices.list.clone()), choices.target()), (both, picked));
}
