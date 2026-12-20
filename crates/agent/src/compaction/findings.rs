use oi_kit_provider_types::conversation::message::Message;
use std::collections::HashSet;
use std::fmt::Write;

const ARCHIVE_PREFIX: &str = "Earlier findings in this session's history: ";
const ARCHIVE_SUFFIX: &str = ". Search for them with SessionHistory.";

pub(super) fn split(text: &str) -> (String, Vec<&str>, usize) {
    let mut body = String::new();
    let mut lines = Vec::new();
    let mut in_findings = false;
    let mut omitted = 0usize;
    for line in text.lines() {
        if line.trim() == "## Findings" {
            in_findings = true;
            continue;
        }
        if line.starts_with("## ") {
            in_findings = false;
        }
        if in_findings {
            let fact = line.strip_prefix("> ").unwrap_or(line);
            if let Some(count) = fact
                .trim()
                .strip_prefix(ARCHIVE_PREFIX)
                .and_then(|s| s.strip_suffix(ARCHIVE_SUFFIX))
                .and_then(|s| s.parse::<usize>().ok())
            {
                omitted = omitted.saturating_add(count);
            } else if !fact.trim().is_empty() && !fact.trim().eq_ignore_ascii_case("unknown") {
                lines.push(fact);
            }
        } else {
            let _ = writeln!(body, "{line}");
        }
    }
    (body, lines, omitted)
}

pub(super) fn append(body: &mut String, lines: impl IntoIterator<Item = impl AsRef<str>>, omitted: usize) {
    append_for(body, lines, omitted, true);
}

fn append_for(body: &mut String, lines: impl IntoIterator<Item = impl AsRef<str>>, omitted: usize, same_session: bool) {
    let _ = writeln!(body, "\n## Findings\n");
    for line in lines {
        let _ = writeln!(body, "> {}", line.as_ref());
    }
    if omitted != 0 && !same_session {
        let _ = writeln!(body, "> Earlier findings in the source session's history: {omitted}.");
    } else if omitted != 0 {
        let _ = writeln!(body, "> {ARCHIVE_PREFIX}{omitted}{ARCHIVE_SUFFIX}");
    }
}

pub(crate) fn recall(note: &Message) -> String {
    let text = note.as_concat_text();
    let (_, mut facts, _) = split(&text);
    if let Some(archive) =
        note.metadata.operation_note("native", "archived_findings").and_then(serde_json::Value::as_array)
    {
        facts.extend(archive.iter().filter_map(serde_json::Value::as_str));
    }
    facts.join("\n")
}

pub(super) fn carry(text: &str, previous: &str, limit: usize, same_session: bool) -> (String, Vec<String>) {
    let (mut body, latest, _) = split(text);
    let (_, earlier, omitted) = split(previous);
    if latest.is_empty() && earlier.is_empty() && omitted == 0 {
        return (text.to_owned(), Vec::new());
    }
    let old: HashSet<_> = earlier.iter().map(|line| line.trim()).collect();
    let mut seen = HashSet::new();
    // Repeating an existing line does not make it newer.
    let mut lines: Vec<_> = latest
        .into_iter()
        .filter(|line| !old.contains(line.trim()))
        .chain(earlier)
        .filter(|line| seen.insert(line.trim()))
        .collect();
    let cost = |line: &str| super::text_weight(line).div_ceil(3) + 2;
    let mut size = lines.iter().map(|line| cost(line)).sum::<usize>() + 8;
    let mut dropped = 0usize;
    let mut archive = Vec::new();
    while size + if omitted != 0 || dropped != 0 { 48 } else { 0 } > limit {
        let Some(line) = lines.pop() else { break };
        size -= cost(line);
        dropped += 1;
        if !old.contains(line.trim()) {
            archive.push(line.to_owned());
        }
    }
    append_for(&mut body, lines, omitted.saturating_add(dropped), same_session);
    (body, archive)
}

#[cfg(test)]
mod tests {
    use super::carry;

    #[test]
    fn a_handover_points_to_the_source_archive() {
        let (previous, _) = carry("## Findings\n> a long finding", "", 8, true);
        let (text, _) = carry("Next", &previous, usize::MAX, false);
        assert!(text.contains("source session's history: 1."));
        assert!(!text.contains("this session") && !text.contains("SessionHistory"));
    }

    #[test]
    fn only_outer_whitespace_is_ignored_when_deduplicating() {
        let (text, _) = carry(
            "## Findings\n> src/MyFile.rs  \n> src/My File.rs",
            "## Findings\n>   src/MyFile.rs\n> src/My File.rs",
            256,
            true,
        );
        assert_eq!(text.matches("src/MyFile.rs").count(), 1);
        assert_eq!(text.matches("src/My File.rs").count(), 1);
    }

    #[test]
    fn newly_overflowed_lines_are_available_in_checkpoint_history() {
        let (text, archived_findings) = carry("## Findings\n> oversize-new-line", "", 8, true);
        assert!(!text.contains("oversize-new-line"));
        let mut written: super::super::Written = text.into();
        written.archived_findings = archived_findings;
        let config =
            crate::Config::new(crate::Format::Anthropic, "http://fixture", crate::Secret::default(), "fixture");
        let note = super::super::marker(&Default::default(), &written, &config);
        assert_eq!(super::recall(&note), "oversize-new-line");
    }
}
