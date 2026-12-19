//! Measures what a provider's prompt cache saves a native session, over a long invented
//! conversation (docs/NATIVE-AGENT.md, "Prompt caching"):
//!
//! `cargo run -p claude-switch-agent --example cache_trial -- --base-url URL --model ID --key-env NAME`
//!
//! Each trial is a new session with other text, of at most three requests: a turn that reads a file
//! (two requests) and the turn after it. It starts no MCP server, offers Read, Grep and Glob only
//! and works in a temporary folder of its own. The key is taken from the variable named, and never
//! printed.

mod trial;

const USAGE: &str =
    "usage: cache_trial --base-url URL --model ID [--key-env NAME] [--format openai|anthropic|responses]
                   [--effort low|medium|high|xhigh|max] [--trials 3] [--tokens 66000] [--seed N]";

fn main() {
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
