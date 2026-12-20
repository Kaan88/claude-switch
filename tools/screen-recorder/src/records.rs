//! Record types in Claude Code's transcripts that Switch has not classified (the app's own list,
//! `claude_switch_core::records`). Such a record counts as a change of the conversation there, so
//! handovers and cleanups stop working for the sessions that hold one, without a word.
//!
//! recorder records <folder or transcript>...
//!     Names them with how often each occurs, never what a record says. Exit 1 when there is one.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};

pub const WHAT_TO_DO: &str = "Find out what writes each and give it a kind in crates/core/src/records.rs.";

/// How often each unclassified type occurs.
pub type Unknown = BTreeMap<String, usize>;

/// The session transcripts directly in `dir`: not its agents' ones or a workflow's journal, which
/// the app's checks do not read.
pub fn transcripts(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(dir)
        .and_then(|entries| entries.map(|e| e.map(|entry| entry.path())).collect::<std::io::Result<Vec<_>>>())
        .map_err(|e| format!("{}: could not list transcripts ({e})", dir.display()))?;
    Ok(entries.into_iter().filter(|p| p.extension().is_some_and(|e| e == "jsonl")).collect())
}

pub fn unclassified(files: &[PathBuf]) -> Result<Unknown, String> {
    if files.is_empty() {
        return Err("No session transcripts were found.".into());
    }
    let mut found = Unknown::new();
    for file in files {
        let open =
            std::fs::File::open(file).map_err(|e| format!("{}: could not open transcript ({e})", file.display()))?;
        let mut reader = BufReader::new(open);
        let mut line = Vec::new();
        let mut line_no = 0;
        let mut saw_record = false;
        loop {
            line.clear();
            let n = reader
                .read_until(b'\n', &mut line)
                .map_err(|e| format!("{}: could not read transcript ({e})", file.display()))?;
            if n == 0 {
                break;
            }
            line_no += 1;
            if line.last() != Some(&b'\n') {
                return Err(format!("{}:{line_no}: unfinished transcript record", file.display()));
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(record) = serde_json::from_slice(&line) else { continue };
            saw_record = true;
            if let Some(name) = claude_switch_core::records::unclassified(&record) {
                *found.entry(name).or_default() += 1;
            }
        }
        if !saw_record {
            return Err(format!("{}: no transcript records", file.display()));
        }
    }
    Ok(found)
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("recorder records <folder or transcript>...");
        return 2;
    }
    let check = || {
        let mut files = Vec::new();
        for arg in args {
            if Path::new(arg).is_dir() {
                let listing = transcripts(Path::new(arg))?;
                if listing.is_empty() {
                    return Err(format!("{arg}: no session transcripts were found"));
                }
                files.extend(listing);
            } else {
                files.push(arg.into());
            }
        }
        Ok((unclassified(&files)?, files.len()))
    };
    let (found, count) = match check() {
        Ok(result) => result,
        Err(why) => {
            eprintln!("{why}");
            return 1;
        }
    };
    for (name, count) in &found {
        println!("not classified: {name:?} ({count})");
    }
    if found.is_empty() {
        println!("Switch knows every record type in {count} transcripts.");
        return 0;
    }
    println!("{WHAT_TO_DO}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unclassified_record_type_is_named_and_agents_files_are_left_out() {
        let dir = std::env::temp_dir().join(format!("cs-records-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("s").join("subagents")).unwrap();
        let known = "{\"type\":\"user\",\"message\":{}}\n{\"type\":\"call-started\",\"toolUseId\":\"t\"}\n";
        std::fs::write(dir.join("a.jsonl"), known).unwrap();
        std::fs::write(dir.join("s").join("subagents").join("agent-x.jsonl"), "{\"type\":\"agent-only\"}\n").unwrap();
        let check = || unclassified(&transcripts(&dir).unwrap()).unwrap();
        assert!(check().is_empty());
        let new = "{\"type\":\"new-kind\"}\n{\"type\":\"new-kind\"}\n{\"type\":\"system\",\"subtype\":\"new\"}\n";
        std::fs::write(dir.join("b.jsonl"), new).unwrap();
        let found = check();
        assert_eq!(found, Unknown::from([("new-kind".to_owned(), 2), ("system/new".to_owned(), 1)]));
        std::fs::write(dir.join("b.jsonl"), "{\"type\":\"attachment\",\"attachment\":{\"type\":\"new_attachment\"}}\n")
            .unwrap();
        assert_eq!(check(), Unknown::from([("attachment/new_attachment".to_owned(), 1)]));
        assert_eq!(main(&[dir.to_string_lossy().into_owned()]), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_unreadable_and_incomplete_transcripts_fail_the_check() {
        let dir = std::env::temp_dir().join(format!("cs-unreadable-records-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let known = dir.join("known.jsonl");
        std::fs::write(&known, "{\"type\":\"user\"}\n").unwrap();
        let extra = dir.join("extra.jsonl");
        let args = [known.to_string_lossy().into_owned(), extra.to_string_lossy().into_owned()];
        assert_eq!(main(&args), 1, "a named transcript is missing");
        std::fs::create_dir(&extra).unwrap();
        assert!(unclassified(&[known.clone(), extra.clone()]).unwrap_err().contains("transcript"));
        std::fs::remove_dir(&extra).unwrap();
        std::fs::write(&extra, "{\"type\":\"assistant\"}\n{\"type\":").unwrap();
        assert_eq!(main(&args), 1);
        assert!(unclassified(&[known, extra]).unwrap_err().contains("unfinished transcript record"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separated_torn_records_are_skipped_but_later_record_types_are_checked() {
        let dir = std::env::temp_dir().join(format!("cs-torn-records-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        std::fs::write(&path, b"{\"type\":\"user\"}\n{\"type\":\"part\xff\n{\"type\":\"new-kind\"}\n").unwrap();
        assert_eq!(unclassified(&[path]).unwrap(), Unknown::from([("new-kind".to_owned(), 1)]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
