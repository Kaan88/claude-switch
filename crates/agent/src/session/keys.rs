//! What depends on the endpoint's key in a session: the key in use, the client made for it, and
//! what keeps every key used out of the file and of what is shown. The three change together or
//! not at all: a key is taken through here and nowhere else, and each one taken is kept out
//! before the first request can carry it. A key used before stays out after it is replaced.

use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

/// Shared by a tab and all its Task sessions, including paused runs.
#[derive(Default)]
pub(super) struct Family {
    pub(super) changed: OnceLock<Arc<AtomicBool>>,
    epoch: Mutex<u64>,
    members: Mutex<Vec<Weak<Mutex<Redactor>>>>,
}

impl Family {
    pub(super) fn join(&self, used: &Arc<Mutex<Redactor>>) {
        let mut members = self.members.lock().unwrap();
        for member in members.iter().filter_map(Weak::upgrade) {
            let earlier = member.lock().unwrap().clone();
            used.lock().unwrap().also(&earlier);
        }
        members.push(Arc::downgrade(used));
    }

    pub(super) fn protect(&self, key: &Secret) {
        self.members.lock().unwrap().retain(|member| {
            if let Some(used) = member.upgrade() {
                used.lock().unwrap().add(key);
                true
            } else {
                false
            }
        });
    }

    pub(super) fn current(&self, keys: &Keys) -> bool {
        let epoch = self.epoch.lock().unwrap();
        !self.changed.get().is_some_and(|f| f.load(Ordering::Acquire)) && keys.epoch == *epoch
    }
}

use super::Inner;
use crate::config::{Config, Secret};
use crate::provider::Client;
use crate::redact::Redactor;

#[derive(Default)]
pub(super) struct Keys {
    pub(super) epoch: u64,
    /// The key in use, once taken.
    pub(super) now: Option<Secret>,
    /// The client made for the key in use.
    pub(super) client: Option<Arc<Client>>,
}

impl Inner {
    /// The client every request of the session is made with. A tab's is built on its first turn's
    /// worker, with the saved key read there; after the saved key was replaced
    /// ([`super::Session::key_change_flag`]) the next request reads it again and makes a new one.
    pub(super) fn client(&self) -> Result<Arc<Client>, String> {
        let mut keys = self.keys.lock().unwrap();
        self.settled(&mut keys);
        if let Some(client) = &keys.client {
            return Ok(client.clone());
        }
        let key = self.resolve(&mut keys)?;
        let client =
            Arc::new(crate::provider::build_for_session(&self.config_with(key), &self.id).map_err(|e| e.to_string())?);
        keys.client = Some(client.clone());
        Ok(client)
    }

    /// Opening registers the key before publication. Revalidate the binding at
    /// dispatch too: Settings can remove and recreate an endpoint in between.
    pub(super) fn prepare(&self) -> Result<Config, String> {
        let key = self.resolve(&mut Keys::default())?;
        Ok(self.config_with(key))
    }

    /// The settings of a request of its own (a title, a side question), with the key in use.
    pub(super) fn own_config(&self) -> Result<Config, String> {
        let mut keys = self.keys.lock().unwrap();
        self.settled(&mut keys);
        let key = self.resolve(&mut keys)?;
        Ok(self.config_with(key))
    }

    /// Everything that keeps the keys used out of what the session writes and shows.
    pub(super) fn redactor(&self) -> Redactor {
        self.used.lock().unwrap().clone()
    }

    /// A replaced key is taken as new: nothing made for the old one is used again.
    fn settled(&self, keys: &mut Keys) {
        let family = &self.calls.credentials;
        // Consuming the notification and advancing the generation must be atomic to siblings.
        let mut generation = family.epoch.lock().unwrap();
        if family.changed.get_or_init(Default::default).swap(false, Ordering::AcqRel) {
            *generation += 1;
        }
        let epoch = *generation;
        if keys.epoch != epoch {
            *keys = Keys { epoch, ..Default::default() };
        }
    }

    fn config_with(&self, key: Secret) -> Config {
        let mut config = self.config.clone();
        config.api_key = key;
        config
    }

    /// Reads the key (the saved one through the tab's loader) and keeps it out from here on,
    /// before any request can carry it.
    fn resolve(&self, keys: &mut Keys) -> Result<Secret, String> {
        if let Some(now) = &keys.now {
            return Ok(now.clone());
        }
        let key = match &self.key_loader {
            Some(load) => load()?,
            None => self.config.api_key.clone(),
        };
        if !Redactor::can_hide(&key) {
            return Err(crate::redact::RESERVED_KEY.into());
        }
        self.calls.credentials.protect(&key);
        self.tools.context().command_output.remember_key(&key);
        keys.now = Some(key.clone());
        Ok(key)
    }
}
