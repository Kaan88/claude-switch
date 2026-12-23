//! Grep: a regular expression searched for in files, in process (no `rg` to install), honouring
//! `.gitignore`.

use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::Bytes;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use serde_json::{Value, json};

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

/// A file that reads as over once the search is: one may be larger than the time left.
struct Reading<'a> {
    file: std::fs::File,
    until: &'a Until,
    cut: &'a mut bool,
}

impl std::io::Read for Reading<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.until.over() {
            *self.cut = true;
            return Ok(0);
        }
        self.file.read(buf)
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
        let full = |entries: &Vec<String>, size: usize| limit.is_some_and(|l| entries.len() >= l) || size > MAX_OUTPUT;
        let walker =
            if approved { super::glob::walker_approved(cx, &root) } else { super::glob::walker_for(cx, &root) };
        let skip_dotenv = !approved && root.is_dir();
        let mut cut = false;
        let mut damaged = false;
        for entry in walker.build() {
            if full(&entries, size) {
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
            let mut count = 0usize;
            let Ok(file) = std::fs::File::open(path) else { continue };
            let result = searcher.search_reader(
                &matcher,
                Reading { file, until, cut: &mut cut },
                Bytes(|line_no, line| {
                    count += 1;
                    if mode == "content" {
                        let text = String::from_utf8_lossy(line);
                        damaged |= matches!(text, std::borrow::Cow::Owned(_));
                        let line = text.trim_end_matches(['\n', '\r']);
                        lines.push(if numbers {
                            format!("{}:{line_no}:{line}", shown(path))
                        } else {
                            format!("{}:{line}", shown(path))
                        });
                    }
                    // For the list of files one match is enough.
                    Ok(mode != "files_with_matches")
                }),
            );
            if result.is_err() || count == 0 {
                continue;
            }
            match mode {
                "content" => {
                    for l in lines {
                        if full(&entries, size) {
                            break;
                        }
                        size += l.len() + 1;
                        entries.push(l);
                    }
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
        if entries.is_empty() {
            return whole("No matches found.".into());
        }
        let mut out = entries.join("\n");
        if limit.is_some_and(|l| entries.len() >= l) {
            out.push_str(&format!("\n[First {} entries shown (head_limit).]", entries.len()));
        }
        let mut out = cap(out, MAX_OUTPUT);
        if damaged {
            out.push_str(
                "\n[Some of these lines are not UTF-8 text: \u{FFFD} stands for a letter that is not shown right.]",
            );
        }
        whole(out)
    }
}
