//! A subagent of a headless job on another model of the saved endpoint runs in that model's saved
//! context window.

mod common;

use claude_switch_agent::fake::FakeModel;
use claude_switch_core::Roots;
use serde_json::json;

use common::Place;

const NAME: &str = "Keys headless fixture";

/// The folders the job reads, as the test process names them.
fn roots_of(place: &Place) -> Roots {
    #[cfg(target_os = "macos")]
    let appdata = place.home.join("Library").join("Application Support");
    #[cfg(not(target_os = "macos"))]
    let appdata = place.home.clone();
    Roots { home: place.home.clone(), appdata }
}

/// A subagent on another model of the saved endpoint runs in that model's saved window.
#[test]
fn a_subagent_of_a_saved_endpoint_gets_its_models_saved_window() {
    use claude_switch_headless::{args, setup};
    let place = Place::new("subagent-window");
    let model = FakeModel::start(Vec::new());
    let settings = json!({"nativeAgent": {"endpoints": [
        {"name": NAME, "format": "anthropic", "baseUrl": model.url,
         "models": [{"id": "big", "contextWindow": 200000, "efforts": ["low", "high"]}, {"id": "small", "contextWindow": 8192},
                    {"id": "nowindow"}, {"id": "small-high"}, {"id": "nowindow-low"},
                    {"id": "big-xhigh", "contextWindow": 100000}]}
    ]}})
    .to_string();
    for dir in [place.home.clone(), place.home.join("Library").join("Application Support")] {
        std::fs::create_dir_all(dir.join("claude-switch")).unwrap();
        std::fs::write(dir.join("claude-switch").join("config.json"), &settings).unwrap();
    }
    let roots = roots_of(&place);
    let parsed =
        args::parse(["--model".to_owned(), "big".to_owned(), "--endpoint".to_owned(), NAME.to_owned()]).unwrap();
    let args::Parsed::Run(args) = parsed else { panic!("a job's settings") };
    let endpoint = setup::endpoint(&args, Some(&roots)).unwrap();
    assert_eq!(endpoint.models, ["big", "small", "nowindow", "small-high", "nowindow-low", "big-xhigh"]);
    let config = setup::config(&args, &endpoint, endpoint.key.clone().unwrap(), &place.work, Some(&roots)).unwrap();
    assert_eq!(config.context_window, Some(200_000), "the chosen model's");
    let known = [("small", 8_192), ("small-high", 8_192), ("big-xhigh", 100_000)];
    assert_eq!(config.subagent_windows, known.map(|(id, w)| (id.to_owned(), w)).into_iter().collect());
    let efforts = [("big".to_owned(), vec!["low".to_owned(), "high".to_owned()])];
    assert_eq!(config.subagent_efforts, efforts.into_iter().collect(), "what the Task tool may set");
    assert!(!config.subagent_windows.contains_key("nowindow"), "no window saved: none claimed");
}
