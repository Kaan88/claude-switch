//! Measures what a provider's prompt cache saves a native session, over a long invented
//! conversation (docs/NATIVE-AGENT.md, "Prompt caching"):
//!
//! `cargo run -p claude-switch-agent --example cache_trial -- --base-url URL --model ID --key-env NAME`
//!
//! Each trial is a new session with other text, of at most three requests, one to a turn, and a
//! run makes at most three trials. Its 600,000 input-token budget combines reported input and
//! reservations for attempts without a count. The first estimate uses one token per two measured
//! bytes and later estimates use the last measured token rate plus 15%. A response without input
//! usage ends the run. The provider's client checks the budget on retries too. It starts no MCP server,
//! offers Read, Grep and Glob as a tab does but runs no tool at all (a call is refused before
//! anything happens, and the trial ends), and works in a temporary folder of its own. The key is
//! taken from the variable named, and never printed.

mod trial;

const USAGE: &str =
    "usage: cache_trial --base-url URL --model ID [--key-env NAME] [--format openai|anthropic|responses]
                   [--effort low|medium|high|xhigh|max] [--trials 3] [--tokens 60000] [--seed N]";

fn main() {
    // oi-kit tries a failed request again by itself and says so only in its log: with this the
    // trial hears of it and ends, instead of waiting for the limits to refuse the later tries.
    claude_switch_agent::retry::listen();
    let options = match trial::Options::parse(std::env::args().skip(1), |name| std::env::var(name).ok()) {
        Ok(o) => o,
        Err(why) => {
            eprintln!("{why}\n{USAGE}");
            std::process::exit(2);
        }
    };
    let (rows, failed) = trial::run(&options, &mut |line| println!("{line}"));
    println!("{}", trial::summary(&rows));
    if let Some(why) = failed {
        eprintln!("stopped: {why}");
        std::process::exit(1);
    }
}
