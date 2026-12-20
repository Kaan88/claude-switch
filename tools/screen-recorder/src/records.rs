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
pub fn transcripts(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    entries.filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "jsonl")).collect()
}

pub fn unclassified(files: &[PathBuf]) -> Unknown {
    let mut found = Unknown::new();
    for file in files {
        let Ok(open) = std::fs::File::open(file) else { continue };
        for line in BufReader::new(open).split(b'\n').map_while(Result::ok) {
            // A line cut short is a record still being written, not a type.
            let Ok(record) = serde_json::from_slice(&line) else { continue };
            if let Some(name) = claude_switch_core::records::unclassified(&record) {
                *found.entry(name).or_default() += 1;
            }
        }
    }
    found
}

pub fn main(args: &[String]) -> i32 {
    let files: Vec<PathBuf> = args
        .iter()
        .flat_map(|arg| if Path::new(arg).is_dir() { transcripts(Path::new(arg)) } else { vec![arg.into()] })
        .filter(|file| file.is_file())
        .collect();
    if files.is_empty() {
        eprintln!("recorder records <folder or transcript>...   (no transcript found)");
        return 2;
    }
    let found = unclassified(&files);
    for (name, count) in &found {
        println!("not classified: {name:?} ({count})");
    }
    if found.is_empty() {
        println!("Switch knows every record type in {} transcripts.", files.len());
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
        let known =
            "{\"type\":\"user\",\"message\":{}}\n{\"type\":\"call-started\",\"toolUseId\":\"t\"}\n{\"type\":\"cut";
        std::fs::write(dir.join("a.jsonl"), known).unwrap();
        std::fs::write(dir.join("s").join("subagents").join("agent-x.jsonl"), "{\"type\":\"agent-only\"}\n").unwrap();
        assert!(unclassified(&transcripts(&dir)).is_empty());
        let new = "{\"type\":\"new-kind\"}\n{\"type\":\"new-kind\"}\n{\"type\":\"system\",\"subtype\":\"new\"}\n";
        std::fs::write(dir.join("b.jsonl"), new).unwrap();
        let found = unclassified(&transcripts(&dir));
        assert_eq!(found, Unknown::from([("new-kind".to_owned(), 2), ("system/new".to_owned(), 1)]));
        std::fs::write(dir.join("b.jsonl"), "{\"type\":\"attachment\",\"attachment\":{\"type\":\"new_attachment\"}}\n")
            .unwrap();
        assert_eq!(unclassified(&transcripts(&dir)), Unknown::from([("attachment/new_attachment".to_owned(), 1)]));
        assert_eq!(main(&[dir.to_string_lossy().into_owned()]), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
