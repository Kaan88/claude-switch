//! Glob: files whose path matches a pattern, newest first, honouring `.gitignore`.

use std::time::SystemTime;

use globset::GlobBuilder;
use serde_json::{Value, json};

use super::{Context, Handler, Output, SEARCH_LIMIT, Until, shown, string};

pub const MAX_PATHS: usize = 200;

pub struct Glob;

impl Handler for Glob {
    fn name(&self) -> &'static str {
        "Glob"
    }

    fn description(&self) -> &'static str {
        "Finds files by name pattern (glob syntax such as **/*.rs or src/**/test_*.py), searching path \
         (default: the working folder). Files ignored by .gitignore are left out. Returns absolute paths, \
         newest first, at most 200."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "The glob pattern to match"},
                "path": {"type": "string", "description": "The folder to search in (default: the working folder)"}
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        self.find(cx, input, None, &Until::within(SEARCH_LIMIT))
    }

    fn content_approved(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        approved_target: Option<&std::path::Path>,
    ) -> Result<Vec<rmcp::model::ContentBlock>, String> {
        self.find(cx, input, approved_target, &Until::within(SEARCH_LIMIT))
            .map(|text| vec![rmcp::model::ContentBlock::text(text)])
    }
}

impl Glob {
    pub(super) fn find(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        approved_target: Option<&std::path::Path>,
        until: &Until,
    ) -> Output {
        let pattern = string(input, "pattern").ok_or("pattern is required.")?;
        let root = cx.resolve(string(input, "path").unwrap_or("."));
        if !visible_root(cx, &root) {
            return Err("This command output belongs to another session.".into());
        }
        if !root.is_dir() {
            return Err(format!("{} is not a folder.", shown(&root)));
        }
        let pattern = pattern.replace('\\', "/");
        let matcher = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .case_insensitive(cfg!(windows))
            .build()
            .map_err(|e| format!("Not a valid pattern: {e}"))?
            .compile_matcher();
        let mut found: Vec<(SystemTime, std::path::PathBuf)> = Vec::new();
        let resolved = crate::path_policy::resolve_path(&cx.cwd, &root);
        let approved = approved_target.is_some_and(|t| crate::path_policy::paths_equal(t, &resolved));
        let walker = if approved { walker_approved(cx, &root) } else { walker_for(cx, &root) };
        let mut cut = false;
        for entry in walker.build() {
            if until.over() {
                cut = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&root) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if matcher.is_match(&rel) {
                let modified = entry.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((modified, entry.into_path()));
            }
        }
        let whole = |text: String| Ok(if cut { until.incomplete(text) } else { text });
        if found.is_empty() {
            return whole("No files found.".into());
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = found.len();
        let mut out: Vec<String> = found.into_iter().take(MAX_PATHS).map(|(_, p)| shown(&p)).collect();
        if total > MAX_PATHS {
            out.push(format!("[{} more files not shown: narrow the pattern or the path.]", total - MAX_PATHS));
        }
        whole(out.join("\n"))
    }
}

/// A walk of the tree as Grep and Glob see it: `.gitignore` and `.ignore` honoured, hidden files
/// included (dotfiles are often what is asked for), `.git` left out, symlinks not followed.
pub fn walker(root: &std::path::Path) -> ignore::WalkBuilder {
    let mut w = ignore::WalkBuilder::new(root);
    w.hidden(false).follow_links(false).require_git(false).filter_entry(|e| e.file_name() != ".git");
    w
}

pub(super) fn visible_root(cx: &Context, root: &std::path::Path) -> bool {
    let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    cx.capture_space.resolved().allows(&real, true)
}

/// Walk the files visible to this session, including its own command output.
pub fn walker_for(cx: &Context, root: &std::path::Path) -> ignore::WalkBuilder {
    walker_with_privacy(cx, root, true)
}

/// Walk after explicit user approval: still protects Switch's own settings folder, while
/// allowing the approved private folder (`~/.ssh`, etc.) to be traversed.
pub(super) fn walker_approved(cx: &Context, root: &std::path::Path) -> ignore::WalkBuilder {
    walker_with_privacy(cx, root, false)
}

fn walker_with_privacy(cx: &Context, root: &std::path::Path, block_default_private: bool) -> ignore::WalkBuilder {
    let mut w = walker(root);
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut private = cx.private.clone();
    if block_default_private {
        for r in crate::path_policy::private_roots(&[], &crate::path_policy::EnvView::process()) {
            private.push(r.path);
        }
    }
    let (root, readable, capture_space) = (root.to_path_buf(), cx.readable.clone(), cx.capture_space.resolved());
    w.filter_entry(move |e| {
        let real =
            e.path().strip_prefix(&root).map(|rel| canon_root.join(rel)).unwrap_or_else(|_| e.path().to_path_buf());
        let stripped_real = crate::path_policy::strip_verbatim(real.clone());
        e.file_name() != ".git"
            && ![stripped_real.as_path(), real.as_path(), e.path()]
                .iter()
                .any(|p| super::barred(&private, &readable, p))
            && capture_space.allows(&real, true)
    });
    w
}
