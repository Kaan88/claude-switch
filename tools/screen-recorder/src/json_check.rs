//! The JSON-mode compatibility check's two commands (docs/JSON-MODE.md, section 1; the code is the
//! app's own, `claude_switch_stream::compat`):
//!
//! recorder names <claude.exe> [sdk.d.ts]
//!     Every name Chat depends on (`crates/stream/used.txt`) is a string in claude.exe, and a public
//!     one is in sdk.d.ts of the Agent SDK package for that version. Exit 1 when one is missing.
//!
//! recorder stream-check <dir> [report.md]
//!     Every `recorder stream` recording in `dir` (`<script>.jsonl` with its `.stdin.jsonl`) read
//!     by the app's parser and state machine, and checked against its script's expectations.
//!     Also the transcripts copied beside them, for record types Switch has not classified
//!     (`records`). Exit 1 when one fails, 2 when there is nothing to check.

use claude_switch_stream::compat;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub fn names(args: &[String]) -> i32 {
    let Some(exe) = args.first() else {
        eprintln!("recorder names <claude.exe> [sdk.d.ts]");
        return 2;
    };
    let binary = match std::fs::read(exe) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{exe}: {e}");
            return 2;
        }
    };
    let sdk = match args.get(1).map(std::fs::read_to_string) {
        Some(Ok(text)) => Some(text),
        Some(Err(e)) => {
            eprintln!("{}: {e}", args[1]);
            return 2;
        }
        None => None,
    };
    let missing = compat::check_names(compat::USED, &binary, sdk.as_deref());
    let (public, internal) = compat::used_names(compat::USED);
    if sdk.is_none() {
        println!("No sdk.d.ts given: the public names were looked for in claude.exe only.");
    }
    if missing.is_empty() {
        println!("All {} names Chat depends on are there.", public.len() + internal.len());
        return 0;
    }
    for line in &missing {
        println!("missing: {line}");
    }
    1
}

pub fn stream_check(args: &[String]) -> i32 {
    let Some(dir) = args.first().map(Path::new) else {
        eprintln!("recorder stream-check <dir> [report.md]");
        return 2;
    };
    let listing = std::fs::read_dir(dir)
        .and_then(|entries| entries.map(|e| e.map(|entry| entry.file_name())).collect::<std::io::Result<Vec<_>>>());
    let entries = match listing {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("{}: could not list recordings ({e})", dir.display());
            return 2;
        }
    };
    let scripts: BTreeSet<_> = entries
        .iter()
        .filter_map(|name| {
            let name = name.to_str()?;
            name.strip_suffix(".jsonl")
                .or_else(|| name.strip_suffix(".transcripts.json"))
                .filter(|name| !name.contains('.'))
        })
        .collect();
    if scripts.is_empty() {
        eprintln!("{}: no recordings", dir.display());
        return 2;
    }
    let mut report = vec!["## JSON mode".to_owned(), String::new()];
    let mut failed = 0;
    let mut files: BTreeSet<PathBuf> = entries
        .iter()
        .filter(|name| name.to_string_lossy().ends_with(".transcript.jsonl"))
        .map(|name| dir.join(name))
        .collect();
    for name in &scripts {
        match expected_transcripts(dir, name) {
            Ok(expected) => files.extend(expected),
            Err(why) => {
                failed += 1;
                report.push(format!("- {why}"));
            }
        }
        let out = std::fs::read_to_string(dir.join(format!("{name}.jsonl"))).unwrap_or_default();
        let stdin = std::fs::read_to_string(dir.join(format!("{name}.stdin.jsonl"))).unwrap_or_default();
        let replay = compat::replay(&out, &stdin, None);
        let wrong = compat::check(name, &replay);
        if wrong.is_empty() {
            report.push(format!("- `{name}`: as expected"));
        } else {
            failed += 1;
            report.push(format!("- `{name}`: {}", wrong.join("; ")));
        }
        if !replay.unknown.is_empty() {
            let unknown: Vec<&str> = replay.unknown.iter().map(String::as_str).collect();
            report.push(format!("  - line types the parser does not know: {}", unknown.join(", ")));
        }
    }
    for file in files {
        match crate::records::unclassified(&[file]) {
            Ok(records) => {
                for (record, count) in records {
                    failed += 1;
                    report.push(format!(
                        "- transcript record type Switch does not know: `{}` ({count})",
                        record.replace('`', "'")
                    ));
                }
            }
            Err(why) => {
                failed += 1;
                report.push(format!("- {why}"));
            }
        }
    }
    let text = report.join("\n") + "\n";
    print!("{text}");
    if let Some(file) = args.get(1)
        && let Err(e) = std::fs::write(file, &text)
    {
        eprintln!("{file}: {e}");
    }
    i32::from(failed > 0)
}

fn expected_transcripts(dir: &Path, script: &str) -> Result<Vec<PathBuf>, String> {
    let manifest = dir.join(format!("{script}.transcripts.json"));
    let bytes = std::fs::read(&manifest)
        .map_err(|e| format!("{}: could not read expected transcripts ({e})", manifest.display()))?;
    let invalid = || format!("{}: invalid transcript manifest", manifest.display());
    let expected: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let copies = expected["copies"].as_array().ok_or_else(invalid)?;
    let paths = copies
        .iter()
        .map(|name| {
            name.as_str().and_then(crate::stream::transcript_name).map(|name| dir.join(name)).ok_or_else(invalid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if expected["complete"] != true {
        return Err(format!("{script}: recording stopped before all transcript copies were confirmed"));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_check_requires_the_transcript_named_by_the_recording() {
        let dir = std::env::temp_dir().join(format!("cs-expected-transcript-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe.jsonl"), concat!(
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"probe-init\",\"response\":{}}}\n",
            "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"11111111-1111-4111-8111-111111111111\"}\n",
        )).unwrap();
        std::fs::write(
            dir.join("probe.stdin.jsonl"),
            "{\"type\":\"control_request\",\"request_id\":\"probe-init\",\"request\":{\"subtype\":\"initialize\"}}\n",
        )
        .unwrap();
        std::fs::write(dir.join("probe.transcripts.json"), r#"{"copies":["probe"],"complete":true}"#).unwrap();
        let report = dir.join("report.md");
        let args = [dir.to_string_lossy().into_owned(), report.to_string_lossy().into_owned()];
        assert_eq!(stream_check(&args), 1);
        assert!(
            std::fs::read_to_string(&report).unwrap().contains("probe.transcript.jsonl: could not open transcript")
        );
        std::fs::write(dir.join("probe.transcript.jsonl"), "{\"type\":\"user\"}\n").unwrap();
        assert_eq!(stream_check(&args), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
