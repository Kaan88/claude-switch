//! Grep: a regular expression searched for in files, in process (no `rg` to install), honouring
//! `.gitignore`.

use grep_matcher::{Match, Matcher, NoCaptures, NoError};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::Bytes;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use serde_json::{Value, json};

use super::read::Utf8;
use super::{Context, Handler, Output, SEARCH_LIMIT, Until, cap, flag, number, shown, string};

pub const MAX_OUTPUT: usize = 30_000;

pub struct Grep;

impl Handler for Grep {
    fn name(&self) -> &'static str {
        "Grep"
    }

    fn description(&self) -> &'static str {
        "Searches file contents with a regular expression (Rust regex syntax, like ripgrep). path is a file \
         or folder (default: the working folder); glob limits the files searched (e.g. *.rs). output_mode is \
         files_with_matches (default: the paths), content (the matching lines) or count. -i ignores case; \
         -n shows line numbers in content mode (on by default). head_limit keeps the first N entries. \
         Files ignored by .gitignore are left out."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "The regular expression to search for"},
                "path": {"type": "string", "description": "File or folder to search (default: the working folder)"},
                "glob": {"type": "string", "description": "Only files whose name matches this glob"},
                "output_mode": {"type": "string", "enum": ["content", "files_with_matches", "count"]},
                "-i": {"type": "boolean", "description": "Ignore case"},
                "-n": {"type": "boolean", "description": "Show line numbers (content mode)"},
                "head_limit": {"type": "integer", "description": "Keep only the first N entries"}
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        self.search(cx, input, None, &Until::within(SEARCH_LIMIT))
    }

    fn content_approved(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        approved_target: Option<&std::path::Path>,
    ) -> Result<Vec<rmcp::model::ContentBlock>, String> {
        self.search(cx, input, approved_target, &Until::within(SEARCH_LIMIT))
            .map(|text| vec![rmcp::model::ContentBlock::text(text)])
    }
}

/// A pattern looked for in each line without its `\r\n`, so that `$` stands before it.
struct Lines {
    regex: RegexMatcher,
    /// The pattern looks for a `\r` itself.
    names_cr: bool,
}

/// Whether a regular expression has a carriage return in it, and not only an `r` behind an escaped `\`.
fn names_cr(pattern: &str) -> bool {
    let mut rest = pattern;
    while let Some(at) = rest.find(['\r', '\\']) {
        let escaped = &rest[at + 1..];
        if rest[at..].starts_with('\r') || ["r", "x0d", "x0D"].iter().any(|cr| escaped.starts_with(cr)) {
            return true;
        }
        rest = escaped.char_indices().nth(1).map_or("", |(next, _)| &escaped[next..]);
    }
    false
}

impl Matcher for Lines {
    type Captures = NoCaptures;
    type Error = NoError;

    fn find_at(&self, line: &[u8], at: usize) -> Result<Option<Match>, NoError> {
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        let text = if self.names_cr { text } else { text.strip_suffix(b"\r").unwrap_or(text) };
        if at > text.len() { Ok(None) } else { self.regex.find_at(text, at) }
    }

    fn new_captures(&self) -> Result<NoCaptures, NoError> {
        Ok(NoCaptures::new())
    }
}

/// A file that reads as over once the search is: one may be larger than the time left.
struct Reading<'a> {
    file: std::fs::File,
    until: &'a Until,
    cut: &'a mut bool,
    seen: &'a mut Seen,
}

/// What a file was so far.
#[derive(Default)]
struct Seen {
    utf8: Utf8,
    binary: bool,
    whole: bool,
}

#[cfg(test)]
thread_local!(static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

impl std::io::Read for Reading<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.until.over() {
            *self.cut = true;
            return Ok(0);
        }
        let n = self.file.read(buf)?;
        #[cfg(test)]
        READ.set(READ.get() + n);
        self.seen.utf8.see(&buf[..n]);
        self.seen.binary |= buf[..n].contains(&0);
        self.seen.whole |= n == 0;
        Ok(n)
    }
}

impl Grep {
    pub(super) fn search(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        approved_target: Option<&std::path::Path>,
        until: &Until,
    ) -> Output {
        let pattern = string(input, "pattern").ok_or("pattern is required.")?;
        let raw = string(input, "path").unwrap_or(".");
        let root = cx.resolve(raw);
        if !super::glob::visible_root(cx, &root) {
            return Err("This command output belongs to another session.".into());
        }
        let is_log = |path: &std::path::Path| {
            let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
            super::capture_space::CaptureSpace::is_command_log(&real)
        };
        if root.is_file() && is_log(&root) {
            return Err("Use Read or BashOutput to read command logs with redaction.".into());
        }
        if !root.exists() {
            return Err(format!("{} does not exist.", shown(&root)));
        }
        // The walk leaves private files out, but not the one it starts at.
        if root.is_file() && cx.is_settings_private(&root) {
            return Err(format!("{} is in Claude Switch's settings folder; it is not searched.", shown(&root)));
        }
        let resolved = crate::path_policy::resolve_path(&cx.cwd, &root);
        let approved = approved_target.is_some_and(|t| crate::path_policy::paths_equal(t, &resolved));
        if !approved && root.is_file() {
            if let Some(label) =
                cx.private_location_label(&root).or_else(|| cx.private_location_label(std::path::Path::new(raw)))
            {
                return Err(format!(
                    "{} is in a private location ({label}); it is not searched without approval.",
                    shown(&root)
                ));
            }
            if crate::path_policy::is_dotenv_path(&cx.cwd, &root) {
                return Err(format!("{} is a .env file; it is not searched without approval.", shown(&root)));
            }
        }
        let mode = string(input, "output_mode").unwrap_or("files_with_matches");
        if !matches!(mode, "content" | "files_with_matches" | "count") {
            return Err(format!("output_mode {mode} is not one of content, files_with_matches, count."));
        }
        let numbers = flag(input, "-n").unwrap_or(true);
        let limit = number(input, "head_limit").map(|n| n as usize).filter(|n| *n > 0);
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(flag(input, "-i").unwrap_or(false))
            .build(pattern)
            .map_err(|e| format!("Not a valid regular expression: {e}"))?;
        let matcher = Lines { regex: matcher, names_cr: names_cr(pattern) };
        let only = match string(input, "glob") {
            Some(g) => Some(
                globset::GlobBuilder::new(&g.replace('\\', "/"))
                    .case_insensitive(cfg!(windows))
                    .build()
                    .map_err(|e| format!("Not a valid glob: {e}"))?
                    .compile_matcher(),
            ),
            None => None,
        };
        let mut searcher = SearcherBuilder::new().binary_detection(BinaryDetection::quit(0)).line_number(true).build();
        let mut entries: Vec<String> = Vec::new();
        let mut size = 0;
        let full = |entries: usize, size: usize| limit.is_some_and(|l| entries >= l) || size > MAX_OUTPUT;
        let walker =
            if approved { super::glob::walker_approved(cx, &root) } else { super::glob::walker_for(cx, &root) };
        let skip_dotenv = !approved && root.is_dir();
        let mut cut = false;
        // Where the first letter that is not shown right stands in the answer.
        let mut damaged: Option<usize> = None;
        let mut not_utf8: Vec<String> = Vec::new();
        for entry in walker.build() {
            if full(entries.len(), size) {
                break;
            }
            if until.over() {
                cut = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            if skip_dotenv && crate::path_policy::is_dotenv_path(&cx.cwd, path) {
                continue;
            }
            if path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("bash-")) && is_log(path) {
                continue;
            }
            if let Some(only) = &only {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let rel = path.strip_prefix(&root).unwrap_or(path).to_string_lossy().replace('\\', "/");
                if !only.is_match(&name) && !only.is_match(&rel) {
                    continue;
                }
            }
            let mut lines: Vec<String> = Vec::new();
            let (mut count, mut to, mut bad_at) = (0usize, size, None);
            let mut seen = Seen::default();
            let Ok(file) = std::fs::File::open(path) else { continue };
            let result = searcher.search_reader(
                &matcher,
                Reading { file, until, cut: &mut cut, seen: &mut seen },
                Bytes(|line_no, line| {
                    count += 1;
                    if mode == "content" {
                        let text = String::from_utf8_lossy(line);
                        let bad = if matches!(text, std::borrow::Cow::Owned(_)) { text.find('\u{FFFD}') } else { None };
                        let line = text.trim_end_matches(['\n', '\r']);
                        let before =
                            if numbers { format!("{}:{line_no}:", shown(path)) } else { format!("{}:", shown(path)) };
                        bad_at = bad_at.or(bad.map(|at| to + before.len() + at));
                        to += before.len() + line.len() + 1;
                        lines.push(before + line);
                        return Ok(!full(entries.len() + lines.len(), to));
                    }
                    // For the list of files one match is enough.
                    Ok(mode != "files_with_matches")
                }),
            );
            if !seen.binary && !seen.utf8.is_text(seen.whole) {
                not_utf8.push(shown(path));
            }
            if result.is_err() || count == 0 {
                continue;
            }
            match mode {
                "content" => {
                    size = to;
                    damaged = damaged.or(bad_at);
                    entries.append(&mut lines);
                }
                "count" => {
                    let l = format!("{}:{count}", shown(path));
                    size += l.len() + 1;
                    entries.push(l);
                }
                _ => {
                    let l = shown(path);
                    size += l.len() + 1;
                    entries.push(l);
                }
            }
        }
        let whole = |text: String| Ok(if cut { until.incomplete(text) } else { text });
        let other = match not_utf8.as_slice() {
            [] => String::new(),
            [first, rest @ ..] => format!(
                "\n[Searched files that are not UTF-8 text: {first}{}. A pattern with a letter outside ASCII, or with . \
                 in the place of one, finds nothing in them: search for a part of the word in ASCII letters.]",
                if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) }
            ),
        };
        if entries.is_empty() {
            return whole(format!("No matches found.{other}"));
        }
        let mut out = entries.join("\n");
        if limit.is_some_and(|l| entries.len() >= l) {
            out.push_str(&format!("\n[First {} entries shown (head_limit).]", entries.len()));
        }
        let mut out = cap(out, MAX_OUTPUT);
        if damaged.is_some_and(|at| at < MAX_OUTPUT) {
            out.push_str(
                "\n[Some of these lines are not UTF-8 text: \u{FFFD} stands for a letter that is not shown right.]",
            );
        }
        out.push_str(&other);
        whole(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_r_behind_an_escaped_backslash_is_no_carriage_return() {
        for (pattern, names) in [
            (r"end\r", true),
            ("end\r", true),
            (r"a\x0d", true),
            (r"\\\r$", true),
            (r"\\report$", false),
            (r"\\x0d", false),
            (r"\ş\\r\", false),
            ("r", false),
        ] {
            assert_eq!(names_cr(pattern), names, "{pattern}");
        }
    }

    #[test]
    fn a_file_is_not_read_on_once_the_limit_is_reached() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\n".repeat(1 << 20)).unwrap();
        let cx = Context::new(dir.path().to_path_buf());
        for limit in [json!(3), json!(null)] {
            READ.set(0);
            let input = json!({"pattern": "needle", "output_mode": "content", "head_limit": limit});
            let out = Grep.call(&cx, input.as_object().unwrap()).unwrap();
            assert!(out.contains(":3:needle"), "{out}");
            assert!(READ.get() < 1 << 20, "{limit}: read {} bytes", READ.get());
        }
    }
}
