//! What depends on the endpoint's key in a session: the key in use, the client made for it, and
//! what keeps every key used out of the file and of what is shown. The three change together or
//! not at all: a key is taken through here and nowhere else, and each one taken is kept out
//! before the first request can carry it. A key used before stays out after it is replaced.

use std::sync::Arc;

use super::Inner;
use crate::compaction::Capture;
use crate::config::{Config, Secret};
use crate::provider::Client;
use crate::redact::Redactor;

#[derive(Default)]
pub(super) struct Keys {
    /// The key in use, once taken.
    pub(super) now: Option<Secret>,
    /// The client made for the key in use.
    pub(super) client: Option<Arc<Client>>,
    /// The same client as the request provider of its turns, which keeps each request for a
    /// summary. Made with the client, so a request is never kept for a client replaced since.
    pub(super) capture: Option<Arc<Capture>>,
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
        let key = self.take(&mut keys)?;
        let client =
            Arc::new(crate::provider::build_for_session(&self.config_with(key), &self.id).map_err(|e| e.to_string())?);
        keys.client = Some(client.clone());
        keys.capture = Some(Arc::new(Capture::new(client.clone(), self.used.clone())));
        Ok(client)
    }

    /// The request provider of the session's turns: its client, keeping the last request for a
    /// summary (`compaction::Capture`). The client is made here first when none is yet.
    pub(super) fn capture(&self) -> Result<Arc<Capture>, String> {
        self.summary_client().map(|(_, capture)| capture)
    }

    /// Read the capture and its destination under one lock, including after a key replacement.
    pub(super) fn summary_client(&self) -> Result<(Config, Arc<Capture>), String> {
        self.client()?;
        let keys = self.keys.lock().unwrap();
        let capture = keys.capture.clone().ok_or("The session key changed. Try again.")?;
        let config = self.config_with(keys.now.clone().unwrap_or_else(|| self.config.api_key.clone()));
        Ok((config, capture))
    }

    /// The session's destination as a request of it goes out: its settings with the key in use
    /// (the one its client was made for, else the one it was opened with). Nothing is read or
    /// rebuilt for it.
    pub(super) fn destination(&self) -> Config {
        let keys = self.keys.lock().unwrap();
        self.config_with(keys.now.clone().unwrap_or_else(|| self.config.api_key.clone()))
    }

    /// The settings of a request of its own (a title, a side question), with the key in use.
    pub(super) fn own_config(&self) -> Result<Config, String> {
        let mut keys = self.keys.lock().unwrap();
        self.settled(&mut keys);
        let key = match &keys.now {
            Some(now) => now.clone(),
            None => self.take(&mut keys)?,
        };
        Ok(self.config_with(key))
    }

    /// Everything that keeps the keys used out of what the session writes and shows.
    pub(super) fn redactor(&self) -> Redactor {
        self.used.lock().unwrap().clone()
    }

    /// A replaced key is taken as new: nothing made for the old one is used again.
    fn settled(&self, keys: &mut Keys) {
        if self.key_changed.get_or_init(Default::default).swap(false, std::sync::atomic::Ordering::AcqRel) {
            *keys = Keys::default();
        }
    }

    fn config_with(&self, key: Secret) -> Config {
        let mut config = self.config.clone();
        config.api_key = key;
        config
    }

    /// Reads the key (the saved one through the tab's loader) and keeps it out from here on,
    /// before any request can carry it.
    fn take(&self, keys: &mut Keys) -> Result<Secret, String> {
        let key = match &self.key_loader {
            Some(load) => load()?,
            None => self.config.api_key.clone(),
        };
        self.used.lock().unwrap().add(&key);
        keys.now = Some(key.clone());
        Ok(key)
    }
}
