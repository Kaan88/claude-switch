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
use std::path::Path;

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
    let mut scripts: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter_map(|n| n.strip_suffix(".jsonl").map(str::to_owned))
        .filter(|n| !n.contains('.'))
        .collect();
    scripts.sort();
    if scripts.is_empty() {
        eprintln!("{}: no recordings", dir.display());
        return 2;
    }
    let mut report = vec!["## JSON mode".to_owned(), String::new()];
    let mut failed = 0;
    for name in &scripts {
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
    let files: Vec<_> = crate::records::transcripts(dir)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".transcript.jsonl"))
        .collect();
    for (record, count) in crate::records::unclassified(&files) {
        failed += 1;
        report.push(format!("- transcript record type Switch does not know: `{}` ({count})", record.replace('`', "'")));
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
