//! Converts the owner's OpenCode history into native agent sessions, once (roadmap M5 L4,
//! decision E6). Not a feature of Switch: run it on the PC that has the history.
//!
//! 1. Start OpenCode's server: `opencode serve --port 4096` (with `OPENCODE_SERVER_PASSWORD` set if
//!    the server asks for one, the same variable is read here).
//! 2. See what it would do: `cargo run -p claude-switch-agent --example convert_opencode`
//! 3. Write the sessions: the same with `-- --write`.
//!
//! Each top-level OpenCode session becomes `<settings folder>/native/<folder>/<id>.jsonl`, under the
//! same session id, so Switch lists it with the folder's native sessions. One already there is
//! left alone, so a second run writes only what is new. Subagents' sessions are not converted.
//! Options: `--server <url>` (default `http://127.0.0.1:4096`).

mod convert;

use claude_switch_agent::history::History;
use serde_json::Value;

const USAGE: &str = "usage: convert_opencode [--server http://127.0.0.1:4096] [--write]";

fn main() {
    let mut server = "http://127.0.0.1:4096".to_owned();
    let mut write = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--write" => write = true,
            "--server" => server = args.next().unwrap_or_else(|| fail(USAGE)),
            _ => fail(USAGE),
        }
    }
    let server = server.trim_end_matches('/').to_owned();
    let roots = claude_switch_core::Roots::from_env().unwrap_or_else(|| fail("The home folder is not known."));
    let password = std::env::var("OPENCODE_SERVER_PASSWORD").ok().filter(|p| !p.is_empty());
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
    let (mut done, mut skipped, mut empty) = (0, 0, 0);
    for s in &sessions {
        let (Some(id), Some(dir)) = (s["id"].as_str(), s["location"]["directory"].as_str()) else { continue };
        if !s["parentID"].is_null() && s["parentID"].as_str().is_some_and(|p| !p.is_empty()) {
            continue;
        }
        let title = s["title"].as_str().unwrap_or_default();
        let folder = std::path::Path::new(dir);
        let file = claude_switch_core::config::native_history(&roots, folder, id);
        if file.exists() {
            skipped += 1;
            continue;
        }
        let first = format!("/api/session/{}/message?order=desc&limit=100", encode(id));
        let rows = match pages(&get, &first, |c| format!("/api/session/{}/message?cursor={c}&limit=100", encode(id))) {
            Ok(mut rows) => {
                rows.reverse();
                rows
            }
            Err(e) => {
                eprintln!("{id} \"{title}\": not read ({e})");
                continue;
            }
        };
        let messages = convert::messages(&rows);
        if messages.is_empty() {
            empty += 1;
            continue;
        }
        println!("{id} \"{title}\" in {dir}: {} messages", messages.len());
        done += 1;
        if !write {
            continue;
        }
        // Written beside the final name first, then put in place only if nothing is there: a
        // run that stops part way leaves no half session that a second run would skip.
        let part = file.with_extension("jsonl.part");
        let _ = std::fs::remove_file(&part);
        let written = (|| -> Result<(), String> {
            let (history, _) =
                History::open(&part, id, folder, "opencode", Default::default()).map_err(|e| e.to_string())?;
            for m in &messages {
                history.message(m, None).map_err(|e| e.to_string())?;
            }
            if !title.trim().is_empty() {
                let _ = history.set_title(title);
            }
            drop(history);
            // A hard link fails when the name is taken, so nothing is ever replaced.
            std::fs::hard_link(&part, &file).map_err(|e| format!("not put in place ({e})"))?;
            let _ = std::fs::remove_file(&part);
            Ok(())
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&part);
            fail(&format!("{id} \"{title}\": {e}"));
        }
    }
    let verb = if write { "written" } else { "to write (run again with --write)" };
    println!("{done} {verb}; {skipped} already converted; {empty} with no messages.");
}

/// Every row of a listing, following its `cursor.next`.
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
