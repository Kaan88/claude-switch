//! The key of an endpoint of Settings › Native agent. One function answers "the key of this
//! endpoint at this address" for the window, the headless binary, a side question, a subagent, a
//! title, a fork and a summary ([`for_endpoint`]): nobody reads the credential itself. Nothing
//! looks an endpoint up by its name once the user's choice is made; the endpoint travels on with
//! its identity, and a key saved for another address is not given out.

use claude_switch_core::Roots;
use claude_switch_core::config::{Endpoint, NativeAgent, chatgpt_secret, search_secret};
use claude_switch_core::secret;

use crate::Secret;
use crate::redact::Redactor;

/// Key variables known before the providers of oi-kit's list were read here.
const KNOWN_KEY_VARIABLES: &[&str] =
    &["OPENAI_API_KEY", "OPENCODE_SERVER_PASSWORD", "BRAVE_API_KEY", "TAVILY_API_KEY", "EXA_API_KEY"];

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

/// Takes every key saved for `agent` out of a text: its endpoints', whatever address each is for,
/// its search providers' and its ChatGPT sign-ins' tokens. An error when one cannot be read: it
/// is then not known what to take out.
pub fn stored(roots: &Roots, agent: &NativeAgent) -> Result<Redactor, String> {
    let mut keys = Redactor::default();
    let named = agent.endpoints.iter().filter(|e| !e.chatgpt).map(|e| (e.secret(), &e.key_env));
    for (name, var) in named.chain(agent.search.iter().map(|p| (search_secret(&p.name), &p.key_env))) {
        let saved = secret::read_key(roots, &name).map_err(|e| format!("A saved key could not be read: {e}"))?;
        let set = var.as_ref().and_then(|var| std::env::var(var).ok());
        saved.into_iter().chain(set).for_each(|key| keys.add(&Secret::new(key)));
    }
    for e in agent.endpoints.iter().filter(|e| e.chatgpt) {
        let unread = || "The ChatGPT sign-in could not be read.".to_owned();
        let Some(text) = secret::read_long(roots, &chatgpt_secret(&e.name)).map_err(|_| unread())? else { continue };
        let saved: serde_json::Value = serde_json::from_str(&text).map_err(|_| unread())?;
        // Without a grant the user is signed out.
        if let Some(grant) = saved.get("grant") {
            let grant = grant.as_str().and_then(crate::chatgpt::Grant::from_json).ok_or_else(unread)?;
            let tokens = [Some(grant.access), Some(grant.refresh), grant.id_token];
            tokens.into_iter().flatten().for_each(|token| keys.add(&Secret::new(token)));
        }
    }
    Ok(keys)
}

/// Variables a native session's commands and MCP servers run without: Claude Code's and
/// Anthropic's, every endpoint's and search provider's key variable, the known ones, and every key
/// variable a provider of oi-kit's list reads, so a command cannot print a key into the
/// conversation, whichever endpoint holds it. The window and the headless binary share this list.
pub fn scrubbed(agent: &NativeAgent) -> Vec<String> {
    let mut names = claude_switch_core::launch::scrubbed_names();
    names.extend(agent.endpoints.iter().filter_map(|e| e.key_env.clone()));
    names.extend(agent.search.iter().filter_map(|p| p.key_env.clone()));
    names.extend(KNOWN_KEY_VARIABLES.iter().map(|k| (*k).to_owned()));
    names.extend(crate::providers::all().iter().map(|p| p.key_env.clone()).filter(|name| !name.is_empty()));
    names.sort();
    names.dedup();
    names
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
        // Under names of the guard's own: on Windows and macOS the store is the user's own.
        let saved = claude_switch_core::secret::testing::Keys::new(&roots);
        let (a_name, b_name) = (saved.endpoint("A"), saved.endpoint("B"));
        let a = "sk-fixture-key-a-0001";
        saved.save_at("A", Some("http://a.invalid"), a).unwrap();
        assert_eq!(for_endpoint(&roots, &endpoint(&a_name, "http://a.invalid/v1")).unwrap().expose(), a);
        let moved = endpoint(&a_name, "http://b.invalid");
        let why = for_endpoint(&roots, &moved).unwrap_err();
        assert!(why.contains("again"), "{why}");
        assert!(for_endpoint(&roots, &endpoint(&b_name, "http://a.invalid")).unwrap().is_empty());
        let by_variable = Endpoint { key_env: Some("CS_FIXTURE_KEY_VARIABLE".into()), ..endpoint("A", "x") };
        assert!(for_endpoint(&roots, &by_variable).unwrap_err().contains("CS_FIXTURE_KEY_VARIABLE"));
        let first_save_pending = Endpoint {
            provider: Some(Provider { key_pending: true, ..Provider::default() }),
            ..endpoint("New", "http://new.invalid")
        };
        assert_eq!(for_endpoint(&roots, &first_save_pending).unwrap_err(), "Enter the API key again in Settings.");
        saved.queue_remove("A").unwrap();
        assert!(for_endpoint(&roots, &endpoint(&a_name, "http://a.invalid")).unwrap().is_empty());
        saved.remove_queued("A").unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_saved_key_is_taken_out_of_a_text_and_one_that_cannot_be_read_is_an_error() {
        use claude_switch_core::config::SearchProvider;
        let (roots, dir) = place("stored");
        let saved = secret::testing::Keys::new(&roots);
        // One saved for an address its endpoint no longer has, and one whose removal waits.
        saved.save_at("A", Some("http://old.invalid"), "fixture-key-of-a").unwrap();
        saved.save("B", "fixture-key-of-b").unwrap();
        saved.queue_remove("B").unwrap();
        // A search provider's and a sign-in's entries have names the guard does not make.
        let own = saved.endpoint("own");
        let agent = NativeAgent {
            endpoints: vec![
                endpoint(&saved.endpoint("A"), "http://new.invalid"),
                endpoint(&saved.endpoint("B"), "http://b.invalid"),
                endpoint(&saved.endpoint("None"), "http://c.invalid"),
                Endpoint { chatgpt: true, ..endpoint(&own, "http://d.invalid") },
            ],
            search: vec![SearchProvider { name: own.clone(), ..SearchProvider::default() }],
            ..NativeAgent::default()
        };
        secret::save(&roots, &search_secret(&own), "fixture-key-of-search").unwrap();
        let grant = serde_json::json!({"clientId": "c", "access": "fixture-access", "refresh": "fixture-refresh",
            "idToken": null, "expiresAt": 1});
        let grant = serde_json::json!({"grant": grant.to_string()}).to_string();
        secret::save_long(&roots, &chatgpt_secret(&own), &grant).unwrap();

        let keys = stored(&roots, &agent);
        secret::remove(&roots, &search_secret(&own)).unwrap();
        secret::remove_long(&roots, &chatgpt_secret(&own)).unwrap();
        let keys = keys.unwrap();
        for key in ["key-of-a", "key-of-b", "key-of-search", "access", "refresh"] {
            assert_eq!(keys.text(&format!("fixture-{key}")), "[key removed]", "{key}");
        }
        let failing = saved.unreliable_reads("A", false);
        assert!(stored(&roots, &agent).is_err());
        drop(failing);
        saved.remove_queued("B").unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every key variable a provider of the list reads is one a command runs without, with the
    /// endpoints' and the search providers' own.
    #[test]
    fn every_key_variable_is_scrubbed_whatever_endpoint_holds_it() {
        let mut agent = NativeAgent::default();
        agent.endpoints.push(Endpoint { key_env: Some("MY_OWN_KEY".into()), ..endpoint("Mine", "http://mine") });
        let names = scrubbed(&agent);
        assert!(names.contains(&"MY_OWN_KEY".to_owned()));
        for known in KNOWN_KEY_VARIABLES {
            assert!(names.contains(&(*known).to_owned()), "{known}");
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
