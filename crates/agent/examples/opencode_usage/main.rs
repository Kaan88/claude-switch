//! Compares the owner's OpenCode sessions with and without Magic Context: model calls, input,
//! cache writes and reads, output, and Magic Context's own model runs. Read only, run once on the
//! PC that has the sessions; not a feature of Switch.
//!
//! 1. Start OpenCode's server: `opencode serve --port 4096` (with `OPENCODE_SERVER_PASSWORD` set if
//!    the server asks for one, the same variable is read here).
//! 2. `cargo run -p claude-switch-agent --example opencode_usage`
//!
//! Options: `--server <url>` (default `http://127.0.0.1:4096`), `--since YYYY-MM-DD` (only
//! sessions started that day or later), `--db <path>` (Magic Context's `context.db`, found by
//! itself otherwise), `--no-db` (do not read it).
//!
//! It only sends GET requests to OpenCode and opens `context.db` read only. It prints session ids,
//! dates, model names and counts; never a title, a message, a folder or a token.

mod mc_db;
mod report;

use std::collections::HashMap;

use report::{Row, SessionStats};
use serde_json::Value;

const USAGE: &str =
    "usage: opencode_usage [--server http://127.0.0.1:4096] [--since YYYY-MM-DD] [--db <context.db>] [--no-db]";

fn main() {
    let mut server = "http://127.0.0.1:4096".to_owned();
    let mut since = None;
    let mut db_path = None;
    let mut no_db = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--server" => server = args.next().unwrap_or_else(|| fail(USAGE)),
            "--since" => since = Some(args.next().and_then(|d| report::parse_date(&d)).unwrap_or_else(|| fail(USAGE))),
            "--db" => db_path = Some(std::path::PathBuf::from(args.next().unwrap_or_else(|| fail(USAGE)))),
            "--no-db" => no_db = true,
            _ => fail(USAGE),
        }
    }
    let server = server.trim_end_matches('/').to_owned();
    let password = std::env::var("OPENCODE_SERVER_PASSWORD").ok().filter(|p| !p.is_empty());

    let (store, db_note) = if no_db {
        (
            None,
            "Magic Context store not read (--no-db): sessions count as with it only from OpenCode's side.".to_owned(),
        )
    } else {
        match db_path.or_else(mc_db::default_path) {
            Some(p) if p.exists() => match mc_db::Store::open(&p) {
                Ok(s) => {
                    let note = s.found();
                    (Some(s), note)
                }
                Err(e) => fail(&format!("{} could not be opened read only: {e}", p.display())),
            },
            Some(p) => (
                None,
                format!(
                    "No Magic Context store at {}: sessions count as with it only from OpenCode's side (pass --db if it is elsewhere).",
                    p.display()
                ),
            ),
            None => (None, "The home folder is not known, so Magic Context's store was not read.".to_owned()),
        }
    };

    claude_switch_agent::runtime::install_crypto();
    let client = reqwest::Client::builder().build().unwrap_or_else(|e| fail(&e.to_string()));
    let get = |path: &str| -> Result<Value, String> {
        claude_switch_agent::runtime::get().block_on(async {
            let mut request = client.get(format!("{server}{path}"));
            if let Some(p) = &password {
                request = request.basic_auth("opencode", Some(p));
            }
            let response = request.send().await.map_err(|e| format!("{server} could not be reached: {e}"))?;
            let status = response.status();
            let body = response.text().await.map_err(|e| e.to_string())?;
            if !status.is_success() {
                return Err(format!("{path} answered {status}"));
            }
            serde_json::from_str(&body).map_err(|_| format!("{path} did not answer in JSON"))
        })
    };

    let sessions = pages(&get, "/api/session?limit=100", |c| format!("/api/session?cursor={c}&limit=100"))
        .unwrap_or_else(|e| fail(&e));
    // Magic Context's background runs are child sessions titled `magic-context-...`; most are
    // deleted when they finish, so its store is the main record, and these are only a sign.
    let mut mc_children: HashMap<String, u64> = HashMap::new();
    for s in &sessions {
        if let (Some(parent), Some(title)) = (parent(s), s["title"].as_str())
            && title.starts_with("magic-context")
        {
            *mc_children.entry(parent.to_owned()).or_default() += 1;
        }
    }
    let roots: Vec<&Value> =
        sessions.iter().filter(|s| parent(s).is_none()).filter(|s| since.is_none_or(|t| created(s) >= t)).collect();
    eprintln!("Reading {} sessions from {server}...", roots.len());
    let (mut rows, mut empty, mut unread) = (Vec::new(), 0, 0);
    for (n, s) in roots.iter().enumerate() {
        if n > 0 && n % 25 == 0 {
            eprintln!("  {n} of {}", roots.len());
        }
        let Some(id) = s["id"].as_str() else { continue };
        let first = format!("/api/session/{}/message?order=desc&limit=100", encode(id));
        let messages =
            match pages(&get, &first, |c| format!("/api/session/{}/message?cursor={c}&limit=100", encode(id))) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{id}: not read ({e})");
                    unread += 1;
                    continue;
                }
            };
        let stats = SessionStats::from_rows(&messages);
        if stats.calls == 0 {
            empty += 1;
            continue;
        }
        rows.push(Row {
            id: id.to_owned(),
            created_ms: created(s),
            mc: store.as_ref().map(|st| st.session(id)).unwrap_or_default(),
            mc_children: mc_children.get(id).copied().unwrap_or(0),
            stats,
        });
    }
    rows.sort_by_key(|r| r.created_ms);
    print!("{}", report::render(&rows, &db_note));
    println!("{} sessions counted; {empty} with no model calls; {unread} not read.", rows.len());
}

fn parent(s: &Value) -> Option<&str> {
    s["parentID"].as_str().filter(|p| !p.is_empty())
}

fn created(s: &Value) -> i64 {
    s["time"]["created"].as_i64().unwrap_or_default()
}

/// Every row of a listing, following its `cursor.next` (as `convert_opencode` does).
fn pages(
    get: &dyn Fn(&str) -> Result<Value, String>,
    first: &str,
    next: impl Fn(&str) -> String,
) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    let mut path = first.to_owned();
    for _ in 0..10_000 {
        let body = get(&path)?;
        rows.extend(body["data"].as_array().into_iter().flatten().cloned());
        match body["cursor"]["next"].as_str().filter(|c| !c.is_empty()) {
            Some(c) => path = next(&encode(c)),
            None => return Ok(rows),
        }
    }
    Err("too many pages".into())
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn fail(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(1)
}
