//! A command of a headless job runs without the key variable of every provider of oi-kit's list,
//! as a window's native tab does, not only the ones known before the list.

mod common;

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use serde_json::json;

use common::{Job, Place, says};

/// A command of the job runs without the key variable of every provider of oi-kit's list, as a
/// window's native tab does, not only the ones known before the list.
#[test]
fn a_command_gets_no_key_of_any_provider() {
    let print = if cfg!(windows) { "cmd /c set" } else { "printenv" };
    let rule = format!("Bash({print}:*)");
    let known = ["OPENAI_API_KEY", "OPENCODE_SERVER_PASSWORD", "BRAVE_API_KEY", "TAVILY_API_KEY", "EXA_API_KEY"];
    let variable = claude_switch_agent::providers::all()
        .iter()
        .map(|p| p.key_env.clone())
        .find(|name| !name.is_empty() && !known.contains(&name.as_str()))
        .expect("a provider with a key variable of its own");
    let place = Place::new("provider-key");
    let call = [Call("t1", "Bash", json!({"command": print}))];
    let model = FakeModel::start(vec![fake::anthropic_turn(&[], &call, Tokens::default()), says("Done.")]);
    let mut command = place.command(&model, &["--allowedTools", &rule]);
    command.env(&variable, "a-provider-secret").env("STAYS", "yes");
    let mut job = Job::start(command);
    job.prompt("u1", "go");
    job.close();
    let end = job.end();
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    let printed = end.blocks("tool_result")[0]["content"].as_str().unwrap().to_owned();
    assert!(printed.contains("STAYS=yes"), "{printed}");
    assert!(
        !printed.contains(&variable) && !printed.contains("a-provider-secret"),
        "{variable} reached a command: {printed}"
    );
}
