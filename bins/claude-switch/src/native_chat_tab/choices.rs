//! The models a new native session can start with, for New session and the handover review: the
//! names, backends, faster versions and hidden aliases of a native tab's own picker.

use claude_switch_core::config::Endpoint;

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
    /// turns out to be a floating alias.
    pub(crate) fn refresh(&mut self, endpoints: &[Endpoint]) {
        let picked = self.current().filter(|_| self.picked);
        let picked = picked.map(|m| ModelRef { provider: m.provider.clone(), id: m.id.clone(), variant: None });
        self.list = offered(endpoints, picked.as_ref());
        let at = picked.and_then(|model| self.list.iter().position(|m| m.is(&model)));
        self.picked = at.is_some();
        self.at = at.unwrap_or(0);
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

/// Endpoints that list nothing but floating aliases could start no session without them: only then
/// they are offered.
fn offered(endpoints: &[Endpoint], picked: Option<&ModelRef>) -> Vec<ModelInfo> {
    let all: Vec<_> = endpoint_models(endpoints).into_iter().map(|(_, _, model)| model).collect();
    if all.iter().any(|m| m.offered(picked)) { all.into_iter().filter(|m| m.offered(picked)).collect() } else { all }
}
