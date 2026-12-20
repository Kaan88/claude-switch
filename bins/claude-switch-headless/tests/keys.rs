//! The headless binary's key: the saved one at its address, through the one function the window's
//! tabs use, never another address's and never as the record it is kept as.

mod common;

use claude_switch_agent::fake::FakeModel;
use claude_switch_core::Roots;
use claude_switch_core::secret;
use serde_json::json;

use common::{Job, Place, says};

const SAVED: &str = "sk-headless-saved-key-000001";

/// The folders the job reads, as the test process names them.
fn roots_of(place: &Place) -> Roots {
    #[cfg(target_os = "macos")]
    let appdata = place.home.join("Library").join("Application Support");
    #[cfg(not(target_os = "macos"))]
    let appdata = place.home.clone();
    Roots { home: place.home.clone(), appdata }
}

/// Settings with one endpoint of the user's own, `name`, at `url`.
fn settings_at(place: &Place, name: &str, url: &str) {
    let settings = json!({"nativeAgent": {"endpoints": [
        {"name": name, "format": "anthropic", "baseUrl": url, "models": [{"id": "big"}]}
    ]}})
    .to_string();
    for dir in [place.home.clone(), place.home.join("Library").join("Application Support")] {
        std::fs::create_dir_all(dir.join("claude-switch")).unwrap();
        std::fs::write(dir.join("claude-switch").join("config.json"), &settings).unwrap();
    }
}

fn job(place: &Place, name: &str, prompt: &str) -> common::Ended {
    let mut job = Job::start(place.bare(&["--model", "big", "--endpoint", name]));
    job.prompt("u1", prompt);
    job.close();
    job.end()
}

/// A saved key goes to the address it was saved for, as it was typed: not to another address the
/// endpoint is moved to, and not as the record a key saved before addresses were bound is.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_saved_key_is_used_at_its_own_address_only() {
    let place = Place::new("saved-key");
    let mine = FakeModel::start(vec![says("Hi.")]);
    let elsewhere = FakeModel::start(Vec::new());
    let roots = roots_of(&place);
    // Under a name of the guard's own (on Windows the store is the user's Credential Manager),
    // removed with it: also after a panic.
    let saved = secret::testing::Keys::new(&roots);
    let name = saved.endpoint("Keys headless fixture");
    settings_at(&place, &name, &mine.url);
    let origin = claude_switch_agent::providers::origin(&mine.url).unwrap();
    saved.save_at("Keys headless fixture", Some(&origin), SAVED).unwrap();
    let end = job(&place, &name, "hi");
    assert_eq!((end.code, end.last()["result"].as_str()), (Some(0), Some("Hi.")), "{}", end.stderr);
    assert_eq!(mine.model_requests()[0].header("x-api-key"), Some(SAVED), "the key as it was typed");

    // The same endpoint at another address: the key does not follow, and nothing is sent.
    settings_at(&place, &name, &elsewhere.url);
    let end = job(&place, &name, "hi");
    assert_eq!(end.code, Some(2));
    let said = end.last()["result"].as_str().unwrap();
    assert!(said.contains("again for this address"), "{said}");
    assert!(elsewhere.requests().is_empty() && mine.model_requests().len() == 1);

    // A key saved before addresses were bound is not sent as the record it is kept as.
    saved.remove_queued("Keys headless fixture").unwrap();
    saved.save("Keys headless fixture", SAVED).unwrap();
    settings_at(&place, &name, &mine.url);
    let end = job(&place, &name, "hi");
    assert_eq!(end.code, Some(2));
    assert!(mine.model_requests().len() == 1, "the record itself is never sent");
}
