//! A ChatGPT sign-in as Switch keeps it (roadmap M4 A9): the grant and the sign-in server's
//! addresses in the system's credential store under the endpoint's name, never in `config.json`,
//! a log or a saved tab row.

use std::sync::Arc;

use claude_switch_agent::chatgpt::{Grant, Signed};
use claude_switch_core::config::{Endpoint, chatgpt_secret};
use serde_json::{Value, json};

/// A sign-in: its grant and where to refresh and end it.
#[derive(Clone)]
pub(crate) struct Stored {
    pub grant: Grant,
    pub token_url: String,
    pub revoke_url: Option<String>,
}

impl Stored {
    fn to_json(&self) -> String {
        json!({"grant": self.grant.to_json(), "tokenUrl": self.token_url, "revokeUrl": self.revoke_url}).to_string()
    }

    fn from_json(text: &str) -> Option<Stored> {
        let v: Value = serde_json::from_str(text).ok()?;
        let url = |k: &str| v[k].as_str().filter(|u| u.starts_with("https://")).map(str::to_owned);
        Some(Stored {
            grant: Grant::from_json(v["grant"].as_str()?)?,
            token_url: url("tokenUrl")?,
            revoke_url: url("revokeUrl"),
        })
    }
}

pub(crate) fn read(roots: &claude_switch_core::Roots, endpoint: &str) -> Result<Option<Stored>, String> {
    let text = claude_switch_core::secret::read_long(roots, &chatgpt_secret(endpoint))
        .map_err(|e| format!("The ChatGPT sign-in could not be read: {e}"))?;
    Ok(text.as_deref().and_then(Stored::from_json))
}

pub(crate) fn write(roots: &claude_switch_core::Roots, endpoint: &str, stored: &Stored) -> Result<(), String> {
    claude_switch_core::secret::save_long(roots, &chatgpt_secret(endpoint), &stored.to_json())
        .map_err(|e| format!("The ChatGPT sign-in could not be kept: {e}"))
}

pub(crate) fn remove(roots: &claude_switch_core::Roots, endpoint: &str) -> Result<(), String> {
    claude_switch_core::secret::remove_long(roots, &chatgpt_secret(endpoint))
        .map_err(|e| format!("The ChatGPT sign-in could not be removed: {e}"))
}

/// The signed-in account of `e` as a request's credentials; each refresh is kept again.
pub(crate) fn signed(source: &crate::source::Source, e: &Endpoint) -> Result<Arc<Signed>, String> {
    let crate::source::Source::Real(roots) = source else {
        return Err("The demo has no ChatGPT sign-in.".into());
    };
    let stored = read(roots, &e.name)?
        .ok_or_else(|| format!("Sign in to ChatGPT for {} in Settings › Native agent first.", e.name))?;
    let (roots, name, keep) = (roots.clone(), e.name.clone(), stored.clone());
    Ok(Signed::new(stored.grant, stored.token_url, move |g| {
        let _ = write(&roots, &name, &Stored { grant: g.clone(), ..keep.clone() });
    }))
}
