//! Fetches one https page through the agent's HTTP stack, to check TLS with ring (N0).
//! `cargo run -p claude-switch-agent --example tls_probe -- https://example.com`
fn main() {
    let url = std::env::args().nth(1).unwrap_or_else(|| "https://example.com".into());
    let rt = claude_switch_agent::runtime::get();
    rt.block_on(async {
        let client = reqwest::Client::builder().build().expect("client");
        match client.get(&url).send().await {
            Ok(r) => println!("{} {}", url, r.status()),
            Err(e) => println!("{url}: {e:?}"),
        }
    });
}
