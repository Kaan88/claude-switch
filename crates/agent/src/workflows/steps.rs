//! A workflow's steps that need no model: finding files, searching, reading, and working on the
//! lines of earlier steps. The three that touch the disk go through the tools' own Read, Grep and
//! Glob with their checks ([`crate::tools::plain`]); nothing here writes or starts anything.

use serde_json::{Map, Value, json};

use crate::tools::{Context, Until};

use super::plan::Kind;

/// What a step gave: a list of items. A text is a list of one.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Out {
    pub items: Vec<String>,
    /// For the replies of an agents step: what each was about.
    pub labels: Vec<String>,
    /// What was left out or could not be done, for the status and the result.
    pub notes: Vec<String>,
}

impl Out {
    pub(crate) fn text(text: String) -> Out {
        Out { items: if text.trim().is_empty() { Vec::new() } else { vec![text] }, ..Out::default() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.iter().all(|i| i.trim().is_empty())
    }

    /// The output as it goes into a prompt, a text or the result: the items one after another,
    /// each under its label when it has one.
    pub(crate) fn joined(&self) -> String {
        let mut out = String::new();
        for (i, item) in self.items.iter().enumerate() {
            if item.trim().is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push_str(if self.labels.is_empty() && !item.contains('\n') { "\n" } else { "\n\n" });
            }
            if let Some(label) = self.labels.get(i).filter(|l| !l.is_empty()) {
                out.push_str(&format!("[{label}]\n"));
            }
            out.push_str(item.trim_end());
        }
        out
    }

    pub(crate) fn chars(&self) -> usize {
        self.items.iter().map(String::len).sum()
    }
}

/// An item's name for a row and a label: its first line, cut short. Of a long path the end is
/// kept, which says what file it is; of anything else the start.
pub(crate) fn label(item: &str) -> String {
    const MOST: usize = 80;
    let first = item.lines().next().unwrap_or_default().trim();
    let length = first.chars().count();
    if length <= MOST {
        first.to_owned()
    } else if first.contains(char::is_whitespace) {
        first.chars().take(MOST).chain(std::iter::once('…')).collect()
    } else {
        std::iter::once('…').chain(first.chars().skip(length - MOST)).collect()
    }
}

/// A line of a search's answer as a step gives it: its path from the chat's folder (`cwd`, as the
/// tools show it) where the file is in there. That is shorter in every prompt the line goes into,
/// it names an agent's row by its file, and it is what Read takes.
fn local<'a>(cwd: &str, line: &'a str) -> &'a str {
    let cwd = cwd.trim_end_matches(['\\', '/']);
    if cwd.is_empty() {
        return line;
    }
    let Some(rest) = line.strip_prefix(cwd).and_then(|rest| rest.strip_prefix(['\\', '/'])) else { return line };
    // A search of the folder itself names it as `.`.
    rest.strip_prefix(".\\").or_else(|| rest.strip_prefix("./")).unwrap_or(rest)
}

/// The file an item names: its first line, without the `:line:text` a search puts after a path.
fn path_of(item: &str) -> &str {
    let line = item.lines().next().unwrap_or_default().trim();
    let mut from = 0;
    while let Some(at) = line[from..].find(':') {
        let colon = from + at;
        let rest = &line[colon + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if colon > 0 && digits > 0 && rest[digits..].starts_with(':') {
            return &line[..colon];
        }
        from = colon + 1;
    }
    line
}

/// `text` cut to `max` characters at most, saying so.
pub(crate) fn cut(mut text: String, max: usize) -> String {
    if text.len() > max {
        let whole = text.len();
        text.truncate(text.floor_char_boundary(max));
        text.push_str(&format!("\n[Cut here: {} of {whole} characters are shown.]", text.len()));
    }
    text
}

fn input(pairs: Value) -> Map<String, Value> {
    match pairs {
        Value::Object(map) => map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    }
}

/// A tool's answer as its results and its notes about them: a line in brackets says that the
/// answer is not all there is (entries left out, a search that ended early), and a step that
/// dropped it would pass part of the material on as the whole.
fn result_lines(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut lines, mut notes) = (Vec::new(), Vec::new());
    for line in text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()) {
        match line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            Some(note) => notes.push(note.to_owned()),
            None => lines.push(line.to_owned()),
        }
    }
    (lines, notes)
}

/// Runs a step that needs no model. `files` are the items of the step a `read` names. Blocking:
/// it reads the disk.
pub(crate) fn run(cx: &Context, kind: &Kind, files: Option<&[String]>, until: &Until) -> Result<Out, String> {
    let cwd = crate::tools::shown(&cx.cwd);
    let found = |text: &str| -> Out {
        let (lines, notes) = result_lines(text);
        Out { items: lines.iter().map(|line| local(&cwd, line).to_owned()).collect(), labels: Vec::new(), notes }
    };
    match kind {
        Kind::Glob { pattern, path, limit } => {
            let text = crate::tools::plain(cx, "Glob", &input(json!({"pattern": pattern, "path": path})), until)?;
            let mut out = Out::default();
            if text.trim() != "No files found." {
                out = found(&text);
            }
            if out.items.len() > *limit {
                out.notes.push(format!(
                    "{} of {} files were left out (limit {limit}).",
                    out.items.len() - limit,
                    out.items.len()
                ));
                out.items.truncate(*limit);
            }
            Ok(out)
        }
        Kind::Grep { pattern, path, glob, limit } => {
            let call = input(json!({
                "pattern": pattern, "path": path, "glob": glob, "output_mode": "content", "-n": true, "head_limit": limit
            }));
            let text = crate::tools::plain(cx, "Grep", &call, until)?;
            let mut out = Out::default();
            if !text.trim_start().starts_with("No matches") {
                out = found(&text);
            }
            // The tool's own word for its cut names a key the plan does not have.
            let cut = out.notes.iter().any(|note| note.contains("head_limit")) || out.items.len() > *limit;
            out.notes.retain(|note| !note.contains("head_limit"));
            out.items.truncate(*limit);
            if cut {
                out.notes.push(format!("The search stopped at its limit of {limit} lines: there may be more."));
            }
            Ok(out)
        }
        Kind::Read { max_chars, .. } => {
            let mut out = Out::default();
            let mut seen = std::collections::HashSet::new();
            for (index, file) in files.unwrap_or_default().iter().enumerate() {
                // The run was stopped, or the step's time is over: a long list is not read to its end.
                if until.over() {
                    out.notes.push(format!(
                        "{} of the listed files were not looked at: the step was ended first.",
                        files.unwrap_or_default().len() - index
                    ));
                    break;
                }
                // An item of a search is `file:line:text`, and several of them name one file.
                let path = path_of(file);
                if path.is_empty() || !seen.insert(path) {
                    continue;
                }
                match crate::tools::plain(cx, "Read", &input(json!({"file_path": path})), until) {
                    Ok(text) => out.items.push(cut(format!("{path}\n{text}"), *max_chars)),
                    Err(why) => out.notes.push(format!("{path} was not read: {why}")),
                }
            }
            if out.items.is_empty()
                && let Some(why) = out.notes.first()
            {
                return Err(why.clone());
            }
            Ok(out)
        }
        _ => Err("This step needs a model.".into()),
    }
}

/// A `lines` step: the lines of `from`, filtered, without doubles, sorted and cut as asked.
pub(crate) fn lines(
    from: &[&Out],
    matching: Option<&str>,
    not: Option<&str>,
    unique: bool,
    sort: bool,
    limit: usize,
) -> Result<Out, String> {
    let pattern = |p: Option<&str>| p.map(regex::Regex::new).transpose().map_err(|e| e.to_string());
    let (matching, not) = (pattern(matching)?, pattern(not)?);
    let mut lines: Vec<String> = from
        .iter()
        .flat_map(|out| out.items.iter())
        .flat_map(|item| item.lines())
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .filter(|l| matching.as_ref().is_none_or(|m| m.is_match(l)))
        .filter(|l| not.as_ref().is_none_or(|n| !n.is_match(l)))
        .map(str::to_owned)
        .collect();
    if unique {
        let mut seen = std::collections::HashSet::new();
        lines.retain(|l| seen.insert(l.trim().to_owned()));
    }
    if sort {
        lines.sort();
    }
    let mut out = Out::default();
    if lines.len() > limit {
        out.notes.push(format!("{} of {} lines were left out (limit {limit}).", lines.len() - limit, lines.len()));
        lines.truncate(limit);
    }
    out.items = lines;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(items: &[&str]) -> Out {
        Out { items: items.iter().map(|s| (*s).to_owned()).collect(), ..Out::default() }
    }

    #[test]
    fn lines_filters_drops_doubles_sorts_and_cuts_without_a_model() {
        let a = out(&["HIGH b.rs:2 - wrong\nLOW a.rs:1 - style\n\nHIGH a.rs:9 - inverted"]);
        let b = out(&["HIGH b.rs:2 - wrong", "HIGH c.rs:4 - maybe (unsure)"]);
        let high = lines(&[&a, &b], Some("^HIGH"), Some("unsure"), true, true, 10).unwrap();
        assert_eq!(high.items, ["HIGH a.rs:9 - inverted", "HIGH b.rs:2 - wrong"]);
        let cut = lines(&[&a, &b], None, None, false, false, 2).unwrap();
        assert_eq!(cut.items.len(), 2);
        assert_eq!(cut.notes, ["3 of 5 lines were left out (limit 2)."]);
        assert!(lines(&[&a], Some("^NONE"), None, false, false, 5).unwrap().is_empty());
    }

    #[test]
    fn a_search_line_is_given_from_the_chats_folder_and_names_its_file() {
        for (cwd, sep) in [(r"C:\work\proj", '\\'), ("/work/proj", '/')] {
            let hit = format!("{cwd}{sep}src{sep}a.rs:12:let a = 1;");
            assert_eq!(local(cwd, &hit), format!("src{sep}a.rs:12:let a = 1;"));
            // As a search of the folder itself names it, and with the folder's own separator at its end.
            assert_eq!(local(cwd, &format!("{cwd}{sep}.{sep}a.rs")), "a.rs");
            assert_eq!(local(&format!("{cwd}{sep}"), &format!("{cwd}{sep}a.rs")), "a.rs");
            // Another folder whose name only starts the same stays whole, as one elsewhere does.
            let beside = format!("{cwd}2{sep}a.rs");
            assert_eq!(local(cwd, &beside), beside);
        }
        assert_eq!(local("", "/etc/hosts"), "/etc/hosts");
        assert_eq!(path_of("src/a.rs:12:let a = 1;"), "src/a.rs");
        assert_eq!(path_of(r"C:\work\a.rs:7:x"), r"C:\work\a.rs");
        assert_eq!(path_of("src/a.rs\n     1\tfn main() {}"), "src/a.rs");
        assert_eq!(path_of(r"C:\work\a.rs"), r"C:\work\a.rs");
        assert_eq!(path_of(" a.rs "), "a.rs");
    }

    #[test]
    fn what_a_search_says_it_left_out_is_kept_as_a_note() {
        let answer = "src/a.rs:1:x\nsrc/b.rs:2:y\n\n[The search is incomplete: its 120 seconds were over before every \
                      file was looked at. Narrow the path or the pattern to search the rest.]";
        let (lines, notes) = result_lines(answer);
        assert_eq!(lines, ["src/a.rs:1:x", "src/b.rs:2:y"]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("The search is incomplete") && !notes[0].ends_with(']'), "{notes:?}");
        // A line that only starts like a note is a result.
        assert_eq!(result_lines("[a] b\nc").0, ["[a] b", "c"]);
    }

    #[test]
    fn an_output_joins_its_items_under_their_labels() {
        assert_eq!(out(&["a.rs", "b.rs"]).joined(), "a.rs\nb.rs");
        let replies = Out {
            items: vec!["one\ntwo".into(), String::new(), "three".into()],
            labels: vec!["a.rs".into(), "b.rs".into(), "c.rs".into()],
            notes: Vec::new(),
        };
        assert_eq!(replies.joined(), "[a.rs]\none\ntwo\n\n[c.rs]\nthree");
        assert!(Out::text("  \n".into()).is_empty());
        assert_eq!(label("src/a.rs\n     1\tfn main() {}"), "src/a.rs");
        // Of a long path the end says which file it is; of a sentence, the start.
        let deep = format!("{}deep.rs", "folder/".repeat(20));
        assert!(label(&deep).starts_with("…") && label(&deep).ends_with("folder/deep.rs"), "{}", label(&deep));
        assert_eq!(label(&deep).chars().count(), 81);
        assert!(label(&"word ".repeat(40)).ends_with("word …"));
        let long = cut("x".repeat(50), 10);
        assert!(long.starts_with("xxxxxxxxxx\n[Cut here: 10 of 50"), "{long}");
    }
}
