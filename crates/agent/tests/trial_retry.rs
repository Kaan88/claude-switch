//! `cache_trial` as its program runs it, with oi-kit's retries heard ([`claude_switch_agent::retry::listen`]):
//! a failed request the client would try again ends the trial at once. Its own test target, since
//! the listener is one for a process.

#[path = "../examples/cache_trial/trial.rs"]
mod trial;

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use trial::Options;

#[test]
fn a_request_that_would_be_tried_again_ends_the_trial() {
    assert!(claude_switch_agent::retry::listen(), "nothing else listens in this process");
    let says = || fake::openai_turn(&["No."], &[], Some(Tokens { input: 2_000, ..Tokens::default() }));
    let model = FakeModel::start(vec![says(), fake::error(false, 500, "server", "busy"), says(), says()]);
    let o = Options::parse(
        ["--base-url", model.url.as_str(), "--model", "neon", "--trials", "1", "--tokens", "2000"]
            .iter()
            .map(|a| a.to_string()),
        |_| None,
    )
    .unwrap();
    let (rows, failed) = trial::run(&o, &mut |_| ());
    assert_eq!(failed, Some("a request failed, and was not tried again".to_owned()));
    assert_eq!((rows.len(), model.model_requests().len()), (1, 2), "nothing after the failed request");
    assert!(trial::summary(&rows).contains("all requests (1)"), "what was measured to there is kept");
    assert!(!trial::root(&o).exists(), "its folder is gone");
}
