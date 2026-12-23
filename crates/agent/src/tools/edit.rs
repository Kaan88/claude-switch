//! Edit: one exact text replaced by another. An exact match first; failing that, the same lines
//! with their outer whitespace ignored. The file's line endings and byte order mark are kept.

use std::collections::HashMap;
use std::ops::Range;

use serde_json::{Value, json};

use super::write::{check_read, not_utf8, other_names, read_now, real_file, replace_read};
use super::{Context, Handler, Output, flag, shown, string};
use crate::undo::{Place, There};

pub struct Edit;

impl Handler for Edit {
    fn name(&self) -> &'static str {
        "Edit"
    }

    fn description(&self) -> &'static str {
        "Replaces old_string with new_string in a file. old_string must match the file's text exactly \
         (indentation included) and be unique in it, unless replace_all is true; give more surrounding \
         lines to make it unique. Read the file first. Line endings and encoding are kept."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "The file to change"},
                "old_string": {"type": "string", "description": "The text to replace"},
                "new_string": {"type": "string", "description": "The text to put in its place"},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"}
            },
            "required": ["file_path", "old_string", "new_string"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        Self::call_checked(cx, input, false)
    }
}

impl Edit {
    pub(super) fn call_checked(cx: &Context, input: &serde_json::Map<String, Value>, rule_authorized: bool) -> Output {
        let raw_path = string(input, "file_path").ok_or("file_path is required.")?;
        let named = cx.resolve(raw_path);
        let old = string(input, "old_string").ok_or("old_string is required.")?;
        let new = string(input, "new_string").ok_or("new_string is required.")?;
        let all = flag(input, "replace_all").unwrap_or(false);
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        let path = real_file(&named)?;
        if old.is_empty() {
            return Err("old_string is empty. Use Write to make a new file.".into());
        }
        if old == new {
            return Err("old_string and new_string are the same: nothing to change.".into());
        }
        if !path.is_file() {
            return Err(format!("File does not exist: {}", shown(&path)));
        }
        check_read(cx, &path)?;
        let place = Place::of(&path);
        let now = read_now(cx, &path, &place)?;
        let There::File(bytes) = &now else { return Err(format!("File does not exist: {}", shown(&path))) };
        let (bom, body) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
            Some(rest) => (true, rest),
            None => (false, &bytes[..]),
        };
        let text = std::str::from_utf8(body).map_err(|_| not_utf8(&path))?;
        let (changed, count) = replace(text, old, new, all)?;
        let mut out = Vec::with_capacity(changed.len() + 3);
        if bom {
            out.extend_from_slice(b"\xEF\xBB\xBF");
        }
        out.extend_from_slice(changed.as_bytes());
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        let names = other_names(&path);
        cx.before_change(&path)?;
        replace_read(&named, &path, &place, &now, &out, || cx.check_write_boundary(rule_authorized, raw_path, &named))?;
        cx.after_change(&path, &out);
        cx.note_written(&path, &out);
        Ok(if count == 1 {
            format!("Edited {}.{names}", shown(&path))
        } else {
            format!("Edited {}: {count} places replaced.{names}", shown(&path))
        })
    }
}

/// A text as the model sees it (Read shows no `\r`), and which of its line ends are `\r\n`.
struct Lines {
    text: String,
    /// Where in `text` the line ends stand that are `\r\n` in the file.
    crlf: Vec<usize>,
}

impl Lines {
    fn of(file: &str) -> Lines {
        let mut lines = Lines { text: String::with_capacity(file.len()), crlf: Vec::new() };
        for (n, part) in file.split("\r\n").enumerate() {
            if n > 0 {
                lines.crlf.push(lines.text.len());
                lines.text.push('\n');
            }
            lines.text.push_str(part);
        }
        lines
    }

    fn is_crlf(&self, at: usize) -> bool {
        self.crlf.binary_search(&at).is_ok()
    }

    /// Whether each line end within `place` is `\r\n`.
    fn ends(&self, place: &Range<usize>) -> Vec<bool> {
        self.text[place.clone()].match_indices('\n').map(|(at, _)| self.is_crlf(place.start + at)).collect()
    }

    /// The file's own text within `place`.
    fn push(&self, place: Range<usize>, out: &mut String) {
        push_lines(&self.text[place.clone()], self.ends(&place), out);
    }

    /// `new` for the text within `place`: a line that stays keeps its own end, and one that comes in
    /// takes that of the line before it.
    fn put(&self, place: Range<usize>, new: &str, out: &mut String) {
        let old: Vec<&str> = self.text[place.clone()].split('\n').collect();
        let ends = self.ends(&place);
        // The end of the line that the place stands in, or else of the one before it.
        let around = match self.text[place.end..].find('\n') {
            Some(at) => self.is_crlf(place.end + at),
            None => self.text[..place.start].rfind('\n').is_some_and(|at| self.is_crlf(at)),
        };
        let lines: Vec<&str> = new.split('\n').collect();
        let most = old.len().min(lines.len());
        let start = old.iter().zip(&lines).take_while(|(a, b)| a == b).count().min(most);
        let end = old.iter().rev().zip(lines.iter().rev()).take_while(|(a, b)| a == b).count().min(most - start);
        // Between them: a line whose text is there once, or always with the same end.
        let mut same: HashMap<&str, Option<bool>> = HashMap::new();
        for (line, crlf) in old.iter().zip(&ends) {
            same.entry(line).and_modify(|known| *known = known.filter(|known| known == crlf)).or_insert(Some(*crlf));
        }
        let mut before = ends.first().copied().unwrap_or(around);
        let mut kept = Vec::with_capacity(lines.len());
        for (n, line) in lines[..lines.len() - 1].iter().enumerate() {
            let own = if n < start {
                ends.get(n).copied()
            } else if lines.len() - n <= end {
                ends.get(old.len() - (lines.len() - n)).copied()
            } else if lines.len() == old.len() {
                ends.get(n).copied()
            } else {
                same.get(line).copied().flatten()
            };
            before = own.unwrap_or(before);
            kept.push(before);
        }
        push_lines(new, kept, out);
    }
}

fn push_lines(text: &str, crlf: Vec<bool>, out: &mut String) {
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push_str(if crlf[n - 1] { "\r\n" } else { "\n" });
        }
        out.push_str(line);
    }
}

/// A file's whole new text with the line ends of the old one, where that has any `\r\n`.
pub(super) fn with_line_ends_of(old: &str, new: &str) -> String {
    let lines = Lines::of(old);
    if lines.crlf.is_empty() {
        return new.to_owned();
    }
    let mut out = String::with_capacity(new.len());
    lines.put(0..lines.text.len(), &new.replace("\r\n", "\n"), &mut out);
    out
}

/// The text with the replacement made, and how many places changed. Line ends make no difference
/// between places, and each place keeps its own.
pub fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<(String, usize), String> {
    let (file, old, new) = (Lines::of(text), old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    if old == new {
        return Err("old_string and new_string differ only in line ends, which are kept: nothing to change.".into());
    }
    let places: Vec<Range<usize>> = file.text.match_indices(&old).map(|(at, _)| at..at + old.len()).collect();
    let count = places.len();
    if count == 1 || (count > 1 && all) {
        let (mut out, mut done) = (String::with_capacity(text.len()), 0);
        for place in places {
            file.push(done..place.start, &mut out);
            done = place.end;
            file.put(place, &new, &mut out);
        }
        file.push(done..file.text.len(), &mut out);
        return Ok((out, count));
    }
    if count > 1 {
        return Err(format!(
            "old_string is found {count} times. Give more surrounding lines to make it unique, or set replace_all."
        ));
    }
    // No exact match: the same lines with outer whitespace ignored, found once.
    let lines: Vec<&str> = file.text.split_inclusive('\n').collect();
    let wanted: Vec<&str> = old.trim_end_matches(['\r', '\n']).split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let starts = loose_matches(&lines, &wanted);
    match starts.as_slice() {
        [] => Err("old_string is not in the file. Read the file again and copy the text exactly.".into()),
        [start] => {
            let end = start + wanted.len();
            let from: usize = lines[..*start].iter().map(|l| l.len()).sum();
            let to = from + lines[*start..end].iter().map(|l| l.len()).sum::<usize>();
            let mut replacement = new.trim_end_matches(['\r', '\n']).to_owned();
            if lines[end - 1].ends_with('\n') {
                replacement.push('\n');
            }
            let mut out = String::with_capacity(text.len());
            file.push(0..from, &mut out);
            file.put(from..to, &replacement, &mut out);
            file.push(to..file.text.len(), &mut out);
            Ok((out, 1))
        }
        many => Err(format!(
            "old_string matches {} places when whitespace is ignored. Give more surrounding lines.",
            many.len()
        )),
    }
}

/// Where `wanted` stands in `lines`: first ignoring trailing whitespace, then all outer whitespace.
fn loose_matches(lines: &[&str], wanted: &[&str]) -> Vec<usize> {
    if wanted.is_empty() || wanted.len() > lines.len() {
        return Vec::new();
    }
    for trim in [str::trim_end as fn(&str) -> &str, str::trim] {
        let found: Vec<usize> = (0..=lines.len() - wanted.len())
            .filter(|&i| wanted.iter().enumerate().all(|(j, w)| trim(lines[i + j]) == trim(w)))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::replace;

    #[test]
    fn exact_then_loose() {
        assert_eq!(replace("a\nb\nc\n", "b", "B", false).unwrap(), ("a\nB\nc\n".into(), 1));
        assert!(replace("x x", "x", "y", false).is_err());
        assert_eq!(replace("x x", "x", "y", true).unwrap(), ("y y".into(), 2));
        let (out, _) = replace("fn a() {\n    let x = 1;   \n}\n", "let x = 1;\n", "let x = 2;\n", false).unwrap();
        assert_eq!(out, "fn a() {\nlet x = 2;\n}\n");
    }

    #[test]
    fn crlf_is_kept() {
        let (out, _) = replace("one\r\ntwo\r\nthree\r\n", "two\nthree", "2\n3", false).unwrap();
        assert_eq!(out, "one\r\n2\r\n3\r\n");
    }

    #[test]
    fn places_with_other_line_ends_count_too_and_keep_theirs() {
        let text = "a\r\nb\r\n--\na\nb\n";
        // The model sees both places alike, so it must say which one it means.
        assert!(replace(text, "a\nb", "x\ny", false).unwrap_err().contains("2 times"));
        assert_eq!(replace(text, "a\nb", "x\ny", true).unwrap(), ("x\r\ny\r\n--\nx\ny\n".into(), 2));
        assert_eq!(replace(text, "--\na\nb", "a\nb", false).unwrap().0, "a\r\nb\r\na\nb\n");
        assert_eq!(replace(text, "b\n--", "b\nc\n--", false).unwrap().0, "a\r\nb\r\nc\r\n--\na\nb\n");
        // A place without a line end takes that of its line.
        assert_eq!(replace(text, "--", "-\n-", false).unwrap().0, "a\r\nb\r\n-\n-\na\nb\n");
        // One that spans both kinds keeps each line's own.
        assert_eq!(replace("a\r\nb\nc\r\n", "a\nb\nc\n", "a\nB\nc\n", false).unwrap().0, "a\r\nB\nc\r\n");
        assert_eq!(replace("one\n  two\r\nthree\n", "two\nthree\n", "2\n3\n", false).unwrap().0, "one\n  2\r\n3\n");
        assert_eq!(replace("one\n  two \r\nthree\n", "two\nthree", "2\n3", false).unwrap().0, "one\n2\r\n3\n");
        assert!(replace("a\r\n", "a\r\n", "a\n", false).unwrap_err().contains("nothing to change"));
    }
}
