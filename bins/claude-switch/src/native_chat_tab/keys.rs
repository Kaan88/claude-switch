//! How a native tab reads its endpoint's key: through the one function
//! (`claude_switch_agent::keys::for_endpoint`), for the endpoint the tab opened on.

use std::sync::Arc;

use claude_switch_agent::KeyLoader;
use claude_switch_core::Roots;
use claude_switch_core::config::Endpoint;

/// Reads the key of `endpoint` for every request of the tab that needs one: the endpoint as the
/// tab opened it, with its identity, never a new lookup of its name. When the saved key does not
/// fit it, nothing is sent and the error says what to do: the endpoint was replaced or moved in
/// Settings ([`crate::native_chat::ENDPOINT_CHANGED`]), or the key is to be entered again for its
/// address.
pub(crate) fn loader(roots: &Roots, endpoint: &Endpoint) -> KeyLoader {
    let (roots, saved_for) = (roots.clone(), endpoint.clone());
    #[cfg(test)]
    let probe = NEXT_LOADER.take();
    Arc::new(move || {
        #[cfg(test)]
        if let Some(check) = &probe {
            check()?;
        }
        claude_switch_agent::keys::for_endpoint(&roots, &saved_for).map_err(|why| {
            // Settings is read only when the key did not fit: whether the endpoint is still there
            // as this tab opened it.
            let still_there =
                claude_switch_core::config::load(&roots).native_agent.endpoints.iter().any(|e| e.fits(&saved_for));
            if still_there { why } else { crate::native_chat::ENDPOINT_CHANGED.to_owned() }
        })
    })
}

#[cfg(test)]
pub(super) type ReadProbe = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

#[cfg(test)]
thread_local! {
    pub(super) static NEXT_LOADER: std::cell::Cell<Option<ReadProbe>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests;
