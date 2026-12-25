//! Edit: one exact text replaced by another. An exact match first; failing that, the same lines
//! with their outer whitespace ignored. The file's line endings and byte order mark are kept.

use std::collections::HashMap;
use std::ops::Range;

use serde_json::{Value, json};

use super::write::{check_read, not_utf8, other_names, read_now, real_file, replace_read, where_it_is};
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
        Self::recorded(cx, input, rule_authorized, |_, _, _, _| {})
    }
    pub(super) fn recorded(
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        rule_authorized: bool,
        record: impl FnOnce(&str, &str, &str, &str),
    ) -> Output {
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
        if out == *bytes {
            return Err(format!("{} already reads like that: nothing to change.", shown(&path)));
        }
        cx.check_write_boundary(rule_authorized, raw_path, &named)?;
        let names = other_names(&path);
        cx.before_change(&path)?;
        replace_read(&named, &path, &place, &now, &out, || cx.check_write_boundary(rule_authorized, raw_path, &named))?;
        cx.after_change(&path, &out);
        cx.note_written(&path, &out);
        let link = where_it_is(&named, &path)?;
        record(text, &changed, old, new);
        Ok(if count == 1 {
            format!("Edited {}.{link}{names}", shown(&path))
        } else {
            format!("Edited {}: {count} places replaced.{link}{names}", shown(&path))
        })
    }
}

/// Only record lines that actually changed. In particular the whitespace-tolerant
/// matcher may have removed different bytes than the ones in the model's input.
pub(super) fn applied(before: &str, after: &str, old: &str, new: &str, keys: &crate::redact::Redactor) -> Value {
    // Match positions use the same newline normalization as replace(). Keep separate
    // replacements as separate hunks: unchanged lines between them do not belong here.
    let text = before.replace("\r\n", "\n");
    let old = old.replace("\r\n", "\n");
    let new = new.replace("\r\n", "\n");
    let lines = |s: &str| s.matches('\n').count();
    let mut spans: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut prev, mut row, mut next) = (0, 0, 0);
    for (at, _) in text.match_indices(&old) {
        let gap = lines(&text[prev..at]);
        row += gap;
        next += gap;
        let a = row..row + lines(&old) + 1;
        let b = next..next + lines(&new) + 1;
        row = a.end - 1;
        next = b.end - 1;
        prev = at + old.len();
        if let Some((last, to)) = spans.last_mut()
            && last.end >= a.start
        {
            last.end = a.end;
            to.end = b.end;
        } else {
            spans.push((a, b));
            if spans.len() > 60 {
                break;
            }
        }
    }
    let masked_before = keys.text(before);
    let masked_after = keys.text(after);
    let before = masked_before.lines().collect::<Vec<_>>();
    let after = masked_after.lines().collect::<Vec<_>>();
    if spans.is_empty() {
        // Whitespace-tolerant match: compare the bytes we really replaced.
        spans.push((0..before.len(), 0..after.len()));
    }
    let mut hunks = Vec::new();
    let mut room = 61;
    for (mut a, mut b) in spans {
        a.end = a.end.min(before.len());
        b.end = b.end.min(after.len());
        while !a.is_empty() && !b.is_empty() && before[a.start] == after[b.start] {
            a.start += 1;
            b.start += 1;
        }
        while !a.is_empty() && !b.is_empty() && before[a.end - 1] == after[b.end - 1] {
            a.end -= 1;
            b.end -= 1;
        }
        let mut lines = Vec::new();
        for (sign, part) in
            [('-', before.get(a.clone()).unwrap_or_default()), ('+', after.get(b.clone()).unwrap_or_default())]
        {
            for line in part.iter().take(room) {
                // Preserve an explicit truncation marker in the stored preview too.
                let mut chars = line.chars();
                let mut preview = format!("{sign}{}", chars.by_ref().take(238).collect::<String>());
                if chars.next().is_some() {
                    preview.push('…');
                }
                lines.push(preview);
                room -= 1;
            }
        }
        if !lines.is_empty() {
            hunks.push(json!({"oldStart":a.start+1,"newStart":b.start+1,"lines":lines}));
        }
        if room == 0 {
            break;
        }
    }
    Value::Array(hunks)
}

#[test]
fn applied_hunks_keep_matching_lines_and_exclude_untouched_text() {
    let long = "x".repeat(500);
    let clipped = applied(&long, "short", &long, "short", &Default::default());
    assert!(clipped[0]["lines"][0].as_str().unwrap().ends_with('…'));
    let patch = applied("a X\nuntouched\nb X", "a Y\nuntouched\nb Y", "X", "Y", &Default::default());
    assert_eq!(
        patch,
        json!([{"oldStart":1,"newStart":1,"lines":["-a X","+a Y"]},{"oldStart":3,"newStart":3,"lines":["-b X","+b Y"]}])
    );
    let patch = applied("header\n    line  \n", "header\nreplacement\n", "line", "replacement", &Default::default());
    assert_eq!(patch[0]["lines"], json!(["-    line  ", "+replacement"]));
}

/// A text as the model sees it (Read shows no `\r`), and its line ends.
struct Lines {
    text: String,
    /// Where each line end stands in `text`, and whether it is `\r\n` in the file.
    ends: Vec<(usize, bool)>,
}

impl Lines {
    fn of(file: &str) -> Lines {
        let mut lines = Lines { text: String::with_capacity(file.len()), ends: Vec::new() };
        for part in file.split_inclusive('\n') {
            let line = part.strip_suffix('\n').unwrap_or(part);
            let text = line.strip_suffix('\r').filter(|_| line.len() < part.len()).unwrap_or(line);
            lines.text.push_str(text);
            if line.len() < part.len() {
                lines.ends.push((lines.text.len(), text.len() < line.len()));
                lines.text.push('\n');
            }
        }
        lines
    }

    /// The text within `place`: all that looks at a part of it does so here.
    fn part(&self, place: Range<usize>) -> &str {
        looked(place.len());
        &self.text[place]
    }

    /// Whether each line end within `place` is `\r\n`.
    fn ends(&self, place: &Range<usize>) -> Vec<bool> {
        let from = self.ends.partition_point(|(at, _)| *at < place.start);
        self.ends[from..].iter().take_while(|(at, _)| *at < place.end).map(|(_, crlf)| *crlf).collect()
    }

    /// The file's own text within `place`.
    fn push(&self, place: Range<usize>, out: &mut String) {
        push_lines(self.part(place.clone()), self.ends(&place), out);
    }

    /// `new` for the text within `place`: a line that stays keeps its own end, one that takes the place
    /// of another takes that one's, and one that comes in takes that of the line before it.
    fn put(&self, place: Range<usize>, new: &str, out: &mut String) {
        if !new.contains('\n') {
            out.push_str(new);
            return;
        }
        let ends = self.ends(&place);
        // The end of the line that the place stands in, or else of the one before it.
        let after = self.ends.partition_point(|(at, _)| *at < place.end);
        let around = self.ends.get(after).or_else(|| self.ends[..after].last()).is_some_and(|(_, crlf)| *crlf);
        let old: Vec<&str> = self.part(place).split('\n').collect();
        let lines: Vec<&str> = new.split('\n').collect();
        let stays = unchanged(&old, &lines);
        let mut before = ends.first().copied().unwrap_or(around);
        let mut kept = Vec::with_capacity(lines.len());
        // The line of the old text whose place the next one has, and the next that stays.
        let (mut at, mut next) = (0, stays.iter().flatten().copied().chain([old.len()]).peekable());
        for stays in &stays[..lines.len() - 1] {
            let own = if let Some(own) = *stays {
                next.next();
                at = own + 1;
                ends.get(own).copied()
            } else {
                let place = next.peek().is_some_and(|next| at < *next).then_some(at);
                at += usize::from(place.is_some());
                place.and_then(|place| ends.get(place).copied())
            };
            before = own.unwrap_or(before);
            kept.push(before);
        }
        push_lines(new, kept, out);
    }
}

/// For each line of `new`, the one of `old` that it is: those alike at both ends, those between them that
/// each text has once, in the same order, and those alike at both ends of each gap that these leave.
fn unchanged(old: &[&str], new: &[&str]) -> Vec<Option<usize>> {
    let mut same = vec![None; new.len()];
    let (o, n) = trimmed(old, new, 0..old.len(), 0..new.len(), &mut same);
    // How often each line is there, and where.
    let mut seen: HashMap<&str, [(usize, usize); 2]> = HashMap::new();
    looked(o.len() + n.len());
    for (side, (text, range)) in [(old, o.clone()), (new, n.clone())].into_iter().enumerate() {
        for at in range {
            let seen = &mut seen.entry(text[at]).or_default()[side];
            *seen = (seen.0 + 1, at);
        }
    }
    let once = |at| match seen[new[at]] {
        [(1, own), (1, _)] => Some((own, at)),
        _ => None,
    };
    let pairs: Vec<(usize, usize)> = n.clone().filter_map(once).collect();
    // The most of them that keep their order: `last[k]` ends a row of `k + 1`.
    let (mut last, mut before): (Vec<usize>, Vec<Option<usize>>) = (Vec::new(), Vec::new());
    for (at, pair) in pairs.iter().enumerate() {
        let row = last.partition_point(|&l| pairs[l].0 < pair.0);
        before.push(row.checked_sub(1).map(|row| last[row]));
        match last.get_mut(row) {
            Some(l) => *l = at,
            None => last.push(at),
        }
    }
    let (mut at, mut ends) = (last.last().copied(), (o.end, n.end));
    while let Some(pair) = at {
        let (own, line) = pairs[pair];
        same[line] = Some(own);
        trimmed(old, new, own + 1..ends.0, line + 1..ends.1, &mut same);
        (at, ends) = (before[pair], (own, line));
    }
    trimmed(old, new, o.start..ends.0, n.start..ends.1, &mut same);
    same
}

/// Notes in `same` the lines alike at both ends of the two ranges, and gives what is left between them.
fn trimmed(
    old: &[&str],
    new: &[&str],
    mut o: Range<usize>,
    mut n: Range<usize>,
    same: &mut [Option<usize>],
) -> (Range<usize>, Range<usize>) {
    while !o.is_empty() && !n.is_empty() && old[o.start] == new[n.start] {
        looked(1);
        same[n.start] = Some(o.start);
        (o.start, n.start) = (o.start + 1, n.start + 1);
    }
    while !o.is_empty() && !n.is_empty() && old[o.end - 1] == new[n.end - 1] {
        looked(1);
        (o.end, n.end) = (o.end - 1, n.end - 1);
        same[n.end] = Some(o.end);
    }
    (o, n)
}

// For tests: how much of a text was looked at, in lines or bytes.
#[cfg(test)]
thread_local!(static LOOKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

fn looked(_at: usize) {
    #[cfg(test)]
    LOOKED.set(LOOKED.get() + _at);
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
    if !lines.ends.iter().any(|(_, crlf)| *crlf) {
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
    let count = file.text.matches(&old).count();
    if count == 1 || (count > 1 && all) {
        let (mut out, mut done) = (String::with_capacity(text.len()), 0);
        for (at, _) in file.text.match_indices(&old) {
            file.push(done..at, &mut out);
            done = at + old.len();
            file.put(at..done, &new, &mut out);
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

    /// A change that adds as many lines as it takes away leaves the others their ends.
    #[test]
    fn a_line_that_stays_keeps_its_end_when_others_come_and_go() {
        let text = "A\r\nB\nC\r\nD\n";
        for (new, out) in [
            ("A\nX\nB\nD\n", "A\r\nX\r\nB\nD\n"),
            ("B\nC\nD\nE\n", "B\nC\r\nD\nE\n"),
            // One that takes the place of another.
            ("A\nb\nC\nD\n", "A\r\nb\nC\r\nD\n"),
        ] {
            assert_eq!(super::with_line_ends_of(text, new), out, "{new:?}");
            assert_eq!(replace(text, "A\nB\nC\nD\n", new, false).unwrap().0, out, "{new:?}");
        }
        // Blank lines keep theirs, each its own, where all others change.
        let (text, new, out) = ("a\r\n\nb\r\n\r\nc\r\n", "A\n\nB\n\nC\n", "A\r\n\nB\r\n\r\nC\r\n");
        assert_eq!(super::with_line_ends_of(text, new), out);
        assert_eq!(replace(text, "a\n\nb\n\nc\n", new, false).unwrap().0, out);
        // Lines that are there more than once.
        let (text, new) = ("{\r\n}\n{\r\n\n}\r\nend\n", "{\n}\nnew\n{\n\nx\n}\n");
        assert_eq!(super::with_line_ends_of(text, new), "{\r\n}\nnew\n{\r\n\nx\n}\r\n");
    }

    fn steps(run: impl Fn()) -> usize {
        super::LOOKED.set(0);
        run();
        super::LOOKED.get()
    }

    /// A file of one long line, with a match in each few bytes: twice the size is twice the work.
    #[test]
    fn the_work_for_many_places_grows_with_the_file() {
        for new in ["\"b\"", "\"b\n\""] {
            let work = |places: usize| {
                steps(|| assert_eq!(replace(&"\"a\",".repeat(places), "\"a\"", new, true).unwrap().1, places))
            };
            let (small, large) = (work(1_000), work(2_000));
            assert!(small > 0 && large <= small * 21 / 10, "{new:?}: {small}, then {large}");
        }
        // What is not to be replaced is counted all the same.
        assert!(replace(&"ab".repeat(9), "a", "b", false).unwrap_err().contains("9 times"));
    }

    /// Lines of which each new match would make one more the only one of its kind.
    #[test]
    fn the_work_for_many_lines_grows_with_the_file() {
        let work = |groups: usize| {
            let text = |mark: &str| (0..groups).map(|n| format!("{mark}\n{}\n{n}\n", n + 1)).collect::<String>();
            let (old, new) = (text("X").replace('\n', "\r\n"), text("Y"));
            steps(|| assert_eq!(super::with_line_ends_of(&old, &new), new.replace('\n', "\r\n")))
        };
        let (small, large) = (work(300), work(600));
        assert!(small > 0 && large <= small * 21 / 10, "{small}, then {large}");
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
