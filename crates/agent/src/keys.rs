//! The key of an endpoint of Settings › Native agent. One function answers "the key of this
//! endpoint at this address" for the window, the headless binary, a side question, a subagent, a
//! title, a fork and a summary ([`for_endpoint`]): nobody reads the credential itself. Nothing
//! looks an endpoint up by its name once the user's choice is made; the endpoint travels on with
//! its identity, and a key saved for another address is not given out.

use claude_switch_core::Roots;
use claude_switch_core::config::Endpoint;

use crate::Secret;

/// The key of `e`, as it was saved for the address `e` has now: its variable's value, else the
/// saved one, and empty when there is none (a server of one's own may want none; a ChatGPT
/// sign-in carries its token instead). An error says what to do, and nothing is sent then: the key
/// was saved for another address, the first save is still to come, or the variable is not set.
pub fn for_endpoint(roots: &Roots, e: &Endpoint) -> Result<Secret, String> {
    if e.chatgpt {
        return Ok(Secret::default());
    }
    if let Some(var) = &e.key_env {
        return std::env::var(var).map(Secret::new).map_err(|_| format!("{var} is not set."));
    }
    let origin = crate::providers::origin(&e.base_url).unwrap_or_default();
    let pending = e.provider.as_ref().is_some_and(|p| p.key_pending);
    match claude_switch_core::secret::read_at(roots, &e.secret(), &origin) {
        Ok(None) if pending => Err("Enter the API key again in Settings.".into()),
        Ok(key) => Ok(key.map(Secret::new).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Err(e.to_string()),
        Err(e) => Err(format!("The saved key could not be read: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_core::config::{NativeFormat as Format, Provider};

    fn place(name: &str) -> (Roots, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("cs-agent-keys-{name}-{}", uuid::Uuid::new_v4().simple()));
        let roots = Roots { home: dir.join("home"), appdata: dir.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        (roots, dir)
    }

    fn endpoint(name: &str, url: &str) -> Endpoint {
        Endpoint { name: name.into(), format: Format::Anthropic, base_url: url.into(), ..Endpoint::default() }
    }

    /// A key is given at the address it was saved for, and nowhere else: not at another address,
    /// not under a name it was not saved for, and not while its removal waits.
    #[test]
    fn a_key_is_given_only_at_its_address() {
        let (roots, dir) = place("address");
        let a = "sk-fixture-key-a-0001";
        claude_switch_core::secret::save_at(&roots, "A", Some("http://a.invalid"), a).unwrap();
        assert_eq!(for_endpoint(&roots, &endpoint("A", "http://a.invalid/v1")).unwrap().expose(), a);
        let moved = endpoint("A", "http://b.invalid");
        let why = for_endpoint(&roots, &moved).unwrap_err();
        assert!(why.contains("again"), "{why}");
        assert!(for_endpoint(&roots, &endpoint("B", "http://a.invalid")).unwrap().is_empty());
        let by_variable = Endpoint { key_env: Some("CS_FIXTURE_KEY_VARIABLE".into()), ..endpoint("A", "x") };
        assert!(for_endpoint(&roots, &by_variable).unwrap_err().contains("CS_FIXTURE_KEY_VARIABLE"));
        let first_save_pending = Endpoint {
            provider: Some(Provider { key_pending: true, ..Provider::default() }),
            ..endpoint("New", "http://new.invalid")
        };
        assert_eq!(for_endpoint(&roots, &first_save_pending).unwrap_err(), "Enter the API key again in Settings.");
        claude_switch_core::secret::queue_remove(&roots, "A").unwrap();
        assert!(for_endpoint(&roots, &endpoint("A", "http://a.invalid")).unwrap().is_empty());
        claude_switch_core::secret::remove_queued(&roots, "A").unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

}
        let providers: Vec<_> = crate::providers::all().iter().filter(|p| !p.key_env.is_empty()).collect();
        assert!(providers.len() > 10, "the list has providers with a key variable");
        for p in providers {
            assert!(names.contains(&p.key_env), "{}: {}", p.id, p.key_env);
        }
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names, sorted, "sorted, each once");
    }
}
