//! What depends on the endpoint's key in a session: the key in use, the client made for it, and
//! what keeps every key used out of the file and of what is shown. The three change together or
//! not at all: a key is taken through here and nowhere else, and each one taken is kept out
//! before the first request can carry it. A key used before stays out after it is replaced.

use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

use crate::panics::{Held as _, Mutex};

/// Shared by a tab and all its Task sessions, including paused runs.
#[derive(Default)]
pub(super) struct Family {
    pub(super) changed: OnceLock<Arc<AtomicBool>>,
    epoch: Mutex<u64>,
    members: Mutex<Vec<Weak<std::sync::Mutex<Redactor>>>>,
}

impl Family {
    pub(super) fn join(&self, used: &Arc<std::sync::Mutex<Redactor>>) {
        let mut members = self.members.lock().unwrap();
        for member in members.iter().filter_map(Weak::upgrade) {
            let earlier = member.held().clone();
            used.held().also(&earlier);
        }
        members.push(Arc::downgrade(used));
    }

    pub(super) fn protect(&self, key: &Secret) {
        self.members.lock().unwrap().retain(|member| {
            if let Some(used) = member.upgrade() {
                used.held().add(key);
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
use crate::compaction::Capture;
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
    /// The same client as the request provider of its turns, which keeps each request for a
    /// summary. Made with the client, so a request is never kept for a client replaced since.
    pub(super) capture: Option<Arc<Capture>>,
}

impl Inner {
    /// The client every request of the session is made with. A tab's is built on its first turn's
    /// worker, with the saved key read there; after the saved key was replaced
    /// ([`super::Session::key_change_flag`]) the next request reads it again and makes a new one.
    pub(super) fn client(&self) -> Result<Arc<Client>, String> {
        self.summary_client().map(|(_, capture)| capture.client.clone())
    }

    /// Build from the verified key without settling a replacement into its place.
    /// Never holds `self.keys` across client construction.
    pub(super) fn handover_capture(&self, config: &Config) -> Result<Arc<Capture>, &'static str> {
        {
            let keys = self.keys.lock().unwrap();
            if !self.calls.credentials.current(&keys) || keys.now.as_ref() != Some(&config.api_key) {
                return Err("Handover held because the destination changed. Review it before sending.");
            }
            if let Some(capture) = &keys.capture {
                return Ok(capture.clone());
            }
        }
        let client = Arc::new(
            crate::provider::build_for_session(&self.config_with(config.api_key.clone()), &self.id)
                .map_err(|_| "Handover held. Could not create the model client. Check Settings and send again.")?,
        );
        let capture =
            Arc::new(Capture::new(client.clone(), self.used.clone(), self.tools.context().read_images.clone()));
        let mut keys = self.keys.lock().unwrap();
        if !self.calls.credentials.current(&keys) || keys.now.as_ref() != Some(&config.api_key) {
            return Err("Handover held because the destination changed. Review it before sending.");
        }
        if let Some(existing) = &keys.capture {
            return Ok(existing.clone());
        }
        keys.client = Some(client);
        keys.capture = Some(capture.clone());
        Ok(capture)
    }

    /// A summary still requires a live destination, even during a bound turn.
    pub(super) fn current_handover(&self, capture: &Arc<Capture>) -> Result<(Config, Arc<Capture>), String> {
        let keys = self.keys.lock().unwrap();
        if !self.calls.credentials.current(&keys) || !keys.capture.as_ref().is_some_and(|now| Arc::ptr_eq(now, capture))
        {
            return Err("The session key changed. Try again.".into());
        }
        Ok((self.config_with(keys.now.clone().expect("verified key")), capture.clone()))
    }

    /// The request provider of the session's turns: its client, keeping the last request for a
    /// summary (`compaction::Capture`). The client is made here first when none is yet.
    pub(super) fn capture(&self) -> Result<Arc<Capture>, String> {
        self.summary_client().map(|(_, capture)| capture)
    }

    /// Read the capture and its destination under one lock, including after a key replacement.
    /// Never holds `self.keys` across credential loading (`key_loader`) or client construction.
    pub(super) fn summary_client(&self) -> Result<(Config, Arc<Capture>), String> {
        loop {
            let (epoch, existing_key) = {
                let mut keys = self.keys.lock().unwrap();
                self.settled(&mut keys);
                if let Some(capture) = &keys.capture {
                    let config = self.config_with(keys.now.clone().unwrap_or_else(|| self.config.api_key.clone()));
                    return Ok((config, capture.clone()));
                }
                (keys.epoch, keys.now.clone())
            };
            let key = match existing_key {
                Some(key) => key,
                None => self.load_and_protect_key()?,
            };
            let client = Arc::new(
                crate::provider::build_for_session(&self.config_with(key.clone()), &self.id)
                    .map_err(|e| e.to_string())?,
            );
            let capture =
                Arc::new(Capture::new(client.clone(), self.used.clone(), self.tools.context().read_images.clone()));
            let mut keys = self.keys.lock().unwrap();
            self.settled(&mut keys);
            if keys.epoch != epoch {
                continue;
            }
            if keys.now.is_none() {
                keys.now = Some(key);
            }
            if keys.capture.is_none() {
                keys.client = Some(client);
                keys.capture = Some(capture);
            }
            let capture = keys.capture.clone().ok_or("The session key changed. Try again.")?;
            let config = self.config_with(keys.now.clone().unwrap_or_else(|| self.config.api_key.clone()));
            return Ok((config, capture));
        }
    }

    /// Opening registers the key before publication. Revalidate the binding at
    /// dispatch too: Settings can remove and recreate an endpoint in between.
    pub(super) fn prepare(&self) -> Result<Config, String> {
        let key = self.load_and_protect_key()?;
        Ok(self.config_with(key))
    }

    /// The settings of a request of its own (a title, a side question), with the key in use.
    /// Never holds `self.keys` across credential loading (`key_loader`).
    pub(super) fn own_config(&self) -> Result<Config, String> {
        loop {
            let epoch = {
                let mut keys = self.keys.lock().unwrap();
                self.settled(&mut keys);
                if let Some(now) = &keys.now {
                    return Ok(self.config_with(now.clone()));
                }
                keys.epoch
            };
            let key = self.load_and_protect_key()?;
            let mut keys = self.keys.lock().unwrap();
            self.settled(&mut keys);
            if keys.epoch != epoch {
                continue;
            }
            let key = keys.now.get_or_insert(key).clone();
            return Ok(self.config_with(key));
        }
    }

    /// Everything that keeps the keys used out of what the session writes and shows.
    pub(super) fn redactor(&self) -> Redactor {
        self.used.held().clone()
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

    pub(super) fn effective_window(&self) -> Option<u64> {
        self.effective_window.lock().unwrap().value
    }

    /// Drops a client made for another window than the session's, so that the next request's has the
    /// limits of this one. Not while a request of the client is out.
    pub(super) fn fit_client(&self) {
        let stale = {
            let mut window = self.effective_window.lock().unwrap();
            let stale = window.client != window.value;
            window.client = window.value;
            stale
        };
        if stale {
            let mut keys = self.keys.lock().unwrap();
            keys.client = None;
            keys.capture = None;
        }
    }

    fn config_with(&self, key: Secret) -> Config {
        let mut config = self.config.clone();
        config.api_key = key;
        config.context_window = self.effective_window();
        config
    }

    /// Reads the key (the saved one through the tab's loader) and keeps it out from here on,
    /// before any request can carry it. Runs outside `self.keys` so credential I/O never blocks
    /// notice checks or other readers of `self.keys`.
    fn load_and_protect_key(&self) -> Result<Secret, String> {
        let key = match &self.key_loader {
            Some(load) => crate::runtime::waiting(|| load())?,
            None => self.config.api_key.clone(),
        };
        if !Redactor::can_hide(&key) {
            return Err(crate::redact::RESERVED_KEY.into());
        }
        self.calls.credentials.protect(&key);
        self.tools.context().command_output.remember_key(&key);
        Ok(key)
    }
}
