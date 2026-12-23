//! Edit: one exact text replaced by another. An exact match first; failing that, the same lines
//! with their outer whitespace ignored. The file's line endings and byte order mark are kept.

use serde_json::{Value, json};

use super::write::{check_read, not_utf8, read_now, real_file, replace_read};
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
        cx.before_change(&path)?;
        replace_read(&named, &path, &place, &now, &out, || cx.check_write_boundary(rule_authorized, raw_path, &named))?;
        cx.after_change(&path, &out);
        cx.note_written(&path, &out);
        Ok(if count == 1 {
            format!("Edited {}.", shown(&path))
        } else {
            format!("Edited {}: {count} places replaced.", shown(&path))
        })
    }
}

/// The text with the replacement made, and how many places changed.
pub fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<(String, usize), String> {
    let crlf = text.contains("\r\n");
    // The model sees lines without their `\r` (Read shows them so); match and write in the file's own form.
    let (old, new) = if crlf && !old.contains("\r\n") {
        (old.replace('\n', "\r\n"), new.replace("\r\n", "\n").replace('\n', "\r\n"))
    } else {
        (old.to_string(), new.to_string())
    };
    let count = text.matches(old.as_str()).count();
    if count == 1 || (count > 1 && all) {
        return Ok((text.replace(old.as_str(), &new), count));
    }
    if count > 1 {
        return Err(format!(
            "old_string is found {count} times. Give more surrounding lines to make it unique, or set replace_all."
        ));
    }
    // No exact match: the same lines with outer whitespace ignored, found once.
    let ending = if crlf { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let wanted: Vec<&str> = old.trim_end_matches(['\r', '\n']).split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let starts = loose_matches(&lines, &wanted);
    match starts.as_slice() {
        [] => Err("old_string is not in the file. Read the file again and copy the text exactly.".into()),
        [start] => {
            let end = start + wanted.len();
            let last_had_ending = lines[end - 1].ends_with('\n');
            let mut replacement: String =
                new.trim_end_matches(['\r', '\n']).replace("\r\n", "\n").replace('\n', ending);
            if last_had_ending {
                replacement.push_str(ending);
            }
            let mut out = String::with_capacity(text.len());
            out.extend(lines[..*start].iter().copied());
            out.push_str(&replacement);
            out.extend(lines[end..].iter().copied());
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
}
