//! Broad tree-sitter script analysis for Bash and PowerShell.
//!
//! Used by broad folder grants (`all_tools` and `shell`) to take apart scripts containing
//! redirections, variables, substitutions, loops, wrappers, and heredocs/here-strings, while
//! failing closed on unanalyzable constructs (malformed syntax, `eval`, `iex`, dynamic command
//! names) and finding dangerous commands anywhere in the syntax tree.
//!
//! What counts as unanalyzable follows OpenCode's shell scanner (`packages/core/src/shell/scan.ts`,
//! commit `313e864b`, MIT License, Copyright (c) 2025 Anomaly Innovations).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tree_sitter::{Node, Parser};

use super::Shell;
use super::codex::bash::try_parse_shell;
use super::codex::is_dangerous_command::{
    DangerousCommandPlatform, dangerous_command_match_for_platform, dangerous_powershell_words_match,
};
use crate::path_policy::{self, EnvView};

const MAX_SCRIPT_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 48;
const MAX_NESTED_SHELL_DEPTH: usize = 4;
const MAX_WRAPPER_DEPTH: usize = 8;
const MAX_TRACKED_VAR_BYTES: usize = 4 * 1024;

/// Bounded, already-resolved working directory tracked across `cd` / `Set-Location` commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CwdState {
    /// Known resolved directory path (lexically normalized, O(1) to update).
    Known(PathBuf),
    /// Changed to a dynamic or unknown directory (`cd $unknown`, `cd -`, `popd`, or branch mismatch).
    Unknown,
}

impl CwdState {
    pub fn as_path(&self) -> Option<&Path> {
        match self {
            CwdState::Known(p) => Some(p.as_path()),
            CwdState::Unknown => None,
        }
    }
}

/// One command extracted from a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedCommand {
    /// Lowered/unquoted words (with tracked script-local variable values substituted).
    pub words: Vec<String>,
    /// Raw source text of each word as written in the script.
    pub raw_words: Vec<String>,
    /// Resolved working directory active where this command appears.
    pub cwd: CwdState,
}

/// A file redirection target found in a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectTarget {
    /// Discards output or duplicates a file descriptor (`/dev/null`, `$null`, `NUL`, `2>&1`).
    Discard,
    /// A statically extracted path token (with tracked script-local vars substituted; may still
    /// contain `~`, env vars, or an unknown suffix after a visible directory prefix).
    Path { text: String, cwd: CwdState },
    /// A redirection target whose path the script does not show (e.g. `> "$(mktemp)"`).
    Dynamic(String),
}

/// Result of analyzing a shell script with tree-sitter.
#[derive(Debug, Clone, Default)]
pub struct ScriptAnalysis {
    /// If `Some`, the script cannot be analyzed safely and must ask.
    pub unanalyzable: Option<String>,
    /// If `Some`, a command on Codex's dangerous list was found anywhere in the script.
    pub dangerous: Option<String>,
    /// Every command found anywhere in the script (including nested blocks, wrappers, and
    /// substitutions).
    pub commands: Vec<AnalyzedCommand>,
    /// Output redirections (`>`, `>>`, `>|`, `&>`, `2>`, `*>`, `<>`).
    pub write_redirects: Vec<RedirectTarget>,
    /// Input redirections (`<`, `<>`).
    pub read_redirects: Vec<RedirectTarget>,
}

/// Tracked plain variable assignments in execution order (`Some(val)` = known value; `None` =
/// explicitly invalidated / uncertain due to command substitution, loop, or conditional branch).
type VarMap = HashMap<String, Option<String>>;

/// Analyzes `script` for `shell` starting at `cwd` with `env`.
pub fn analyze_with_context(shell: Shell, script: &str, cwd: &Path, env: &EnvView) -> ScriptAnalysis {
    let initial_cwd = CwdState::Known(path_policy::normalize_lexical(cwd));
    analyze_inner(shell, script, 0, initial_cwd, env)
}

/// Analyzes `script` for `shell` with an empty cwd and the process environment.
pub fn analyze(shell: Shell, script: &str) -> ScriptAnalysis {
    analyze_with_context(shell, script, Path::new(""), &EnvView::process())
}

/// The names of the commands `script` runs directly and at most once: in no block, loop, function
/// or subshell. In Bash `None` when the script holds anything but such commands, as a test, a
/// negation or an assignment has an exit code of its own.
pub(crate) fn direct_commands(shell: Shell, script: &str) -> Option<Vec<String>> {
    let tree = match shell {
        Shell::Bash => try_parse_shell(script)?,
        Shell::PowerShell => {
            let mut parser = Parser::new();
            parser.set_language(&tree_sitter_powershell::LANGUAGE.into()).ok()?;
            parser.parse(mask_powershell_quirks(script), None)?
        }
    };
    let mut names = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        let mut children = node.named_children(&mut cursor);
        match (shell, node.kind()) {
            (Shell::Bash, "command") => {
                let name = children.next().filter(|c| c.kind() == "command_name")?;
                names.push(extract_bash_literal_command_name(name, script)?.0);
            }
            (Shell::PowerShell, "command") => {
                let name = children.find(|c| matches!(c.kind(), "command_name" | "command_name_expr"));
                names.extend(name.and_then(|c| extract_ps_literal_command_name(c, script)));
            }
            (_, "program" | "pipeline")
            | (Shell::Bash, "list" | "redirected_statement")
            | (
                Shell::PowerShell,
                "statement_list" | "pipeline_chain" | "pipeline_chain_tail" | "assignment_expression",
            ) => stack.extend(children),
            (Shell::Bash, "comment" | "file_redirect") | (Shell::PowerShell, _) => {}
            (Shell::Bash, _) => return None,
        }
    }
    Some(names)
}

fn analyze_inner(
    shell: Shell,
    script: &str,
    nested_depth: usize,
    initial_cwd: CwdState,
    env: &EnvView,
) -> ScriptAnalysis {
    let mut out = ScriptAnalysis::default();
    if nested_depth > MAX_NESTED_SHELL_DEPTH {
        out.unanalyzable = Some("Cannot analyze script: too many nested shell calls.".into());
        return out;
    }
    if script.trim().is_empty() {
        out.unanalyzable = Some("Cannot analyze script: empty command.".into());
        return out;
    }
    if script.len() > MAX_SCRIPT_BYTES {
        out.unanalyzable = Some("Cannot analyze script: script is too long.".into());
        return out;
    }

    // Whole-script Codex dangerous check (catches wrapper-level patterns too).
    let (invocation, platform) = match shell {
        Shell::Bash => (["bash", "-c", script], DangerousCommandPlatform::Posix),
        Shell::PowerShell => (["powershell", "-Command", script], DangerousCommandPlatform::Windows),
    };
    let invocation: Vec<String> = invocation.iter().map(|s| (*s).to_owned()).collect();
    if dangerous_command_match_for_platform(&invocation, platform).is_some() {
        out.dangerous = Some("Contains a dangerous command.".into());
    }

    let mut cwd = initial_cwd;
    let mut vars = VarMap::new();
    match shell {
        Shell::Bash => analyze_bash(script, nested_depth, &mut cwd, &mut vars, env, &mut out),
        Shell::PowerShell => analyze_powershell(script, nested_depth, &mut cwd, &mut vars, env, &mut out),
    }

    // Run Codex's dangerous-command check on every extracted command (including unwrapped ones).
    if out.dangerous.is_none() {
        for cmd in &out.commands {
            if is_command_dangerous(shell, &cmd.words) {
                out.dangerous = Some("Contains a dangerous command.".into());
                break;
            }
        }
    }

    out
}

fn is_command_dangerous(shell: Shell, words: &[String]) -> bool {
    if words.is_empty() {
        return false;
    }
    let platform = match shell {
        Shell::Bash => DangerousCommandPlatform::Posix,
        Shell::PowerShell => DangerousCommandPlatform::Windows,
    };
    if dangerous_command_match_for_platform(words, platform).is_some() {
        return true;
    }
    if shell == Shell::PowerShell
        && dangerous_powershell_words_match(words, DangerousCommandPlatform::Windows).is_some()
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Bash analysis (tree-sitter-bash)
// ---------------------------------------------------------------------------

fn analyze_bash(
    script: &str,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    let Some(tree) = try_parse_shell(script) else {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    };
    let root = tree.root_node();
    if root.has_error() {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    }

    walk_bash(root, script, 0, nested_depth, cwd, vars, env, out);
}

#[allow(clippy::too_many_arguments)]
fn walk_bash(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    if depth > MAX_DEPTH {
        set_unanalyzable(out, "Cannot analyze script: nesting is too deep.");
        return;
    }

    match node.kind() {
        "subshell" | "command_substitution" | "process_substitution" => {
            // Directory and variable changes inside a subshell/substitution stay local.
            let mut inner_cwd = cwd.clone();
            let mut inner_vars = vars.clone();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            return;
        }
        "list" => {
            // Flatten left/right-recursive `&&` / `||` / `;` chains iteratively so long flat
            // scripts do not exhaust recursion depth.
            let mut items = Vec::new();
            let mut stack = vec![node];
            while let Some(cur) = stack.pop() {
                if cur.kind() == "list" {
                    let mut c = cur.walk();
                    let children: Vec<Node<'_>> = cur.named_children(&mut c).collect();
                    for child in children.into_iter().rev() {
                        stack.push(child);
                    }
                } else {
                    items.push(cur);
                }
            }
            for item in items {
                walk_bash(item, src, depth + 1, nested_depth, cwd, vars, env, out);
            }
            return;
        }
        "pipeline" => {
            handle_bash_pipeline(node, src, depth, nested_depth, cwd, vars, env, out, &[], None);
            return;
        }
        "redirected_statement" => {
            handle_bash_redirected_statement(node, src, depth, nested_depth, cwd, vars, env, out);
            return;
        }
        "variable_assignment" => {
            record_bash_assignment(node, src, depth, nested_depth, cwd, vars, env, out);
            return;
        }
        "declaration_command" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_assignment" {
                    record_bash_assignment(child, src, depth + 1, nested_depth, cwd, vars, env, out);
                } else {
                    let mut inner_cwd = cwd.clone();
                    let mut inner_vars = vars.clone();
                    walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
                }
            }
            return;
        }
        "unset_command" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_name" {
                    let name = node_text(child, src).trim();
                    if !name.is_empty() {
                        vars.insert(name.to_owned(), None);
                    }
                }
            }
            return;
        }
        "if_statement"
        | "for_statement"
        | "c_style_for_statement"
        | "while_statement"
        | "until_statement"
        | "case_statement"
        | "function_definition" => {
            let before_cwd = cwd.clone();
            let before_vars = vars.clone();
            let mut cwd_changed = false;
            let mut invalidated: Vec<String> = Vec::new();

            // A `for f in ...` loop binds `f` to varying values -> mark uncertain.
            if node.kind() == "for_statement"
                && let Some(var_node) = node.child_by_field_name("variable")
            {
                let name = node_text(var_node, src).trim().to_owned();
                if !name.is_empty() {
                    vars.insert(name.clone(), None);
                    invalidated.push(name);
                }
            }

            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut branch_cwd = before_cwd.clone();
                let mut branch_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut branch_cwd, &mut branch_vars, env, out);
                if branch_cwd != before_cwd {
                    cwd_changed = true;
                }
                for (k, v) in &branch_vars {
                    if before_vars.get(k) != Some(v) && !invalidated.contains(k) {
                        invalidated.push(k.clone());
                    }
                }
            }
            if node.kind() != "function_definition" {
                if cwd_changed {
                    *cwd = CwdState::Unknown;
                }
                for k in invalidated {
                    vars.insert(k, None);
                }
            } else {
                *vars = before_vars;
            }
            return;
        }
        "file_redirect" => {
            handle_bash_file_redirect(node, src, cwd, vars, out);
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            return;
        }
        "command" => {
            handle_bash_command(node, src, depth, nested_depth, cwd, vars, env, out, &[]);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_bash(child, src, depth + 1, nested_depth, cwd, vars, env, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_bash_assignment(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    // Walk RHS first for any nested `$(...)` dangerous commands.
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() != "variable_name" {
            let mut inner_cwd = cwd.clone();
            let mut inner_vars = vars.clone();
            walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
        }
    }
    let Some(name_node) = node.child_by_field_name("name") else { return };
    let name = node_text(name_node, src).trim().to_owned();
    if name.is_empty() {
        return;
    }
    let val = match node.child_by_field_name("value") {
        Some(v) => {
            let op = src.get(name_node.end_byte()..v.start_byte()).map(str::trim).unwrap_or("");
            let rhs = eval_bash_rhs(v, src, vars);
            apply_var_assignment(vars.get(&name), op, rhs)
        }
        None => {
            let op = src.get(name_node.end_byte()..node.end_byte()).map(str::trim).unwrap_or("");
            apply_var_assignment(vars.get(&name), op, Some(String::new()))
        }
    };
    vars.insert(name, val);
}

fn apply_var_assignment(old: Option<&Option<String>>, op: &str, rhs: Option<String>) -> Option<String> {
    match op {
        "=" => rhs.filter(|s| s.len() <= MAX_TRACKED_VAR_BYTES),
        "+=" => {
            let Some(Some(prev)) = old else { return None };
            let add = rhs?;
            if prev.len().saturating_add(add.len()) > MAX_TRACKED_VAR_BYTES {
                return None;
            }
            Some(format!("{prev}{add}"))
        }
        _ => None,
    }
}

fn eval_bash_rhs(value: Node<'_>, src: &str, vars: &VarMap) -> Option<String> {
    if contains_kind(value, &["command_substitution", "process_substitution", "arithmetic_expansion", "array"]) {
        return None;
    }
    match value.kind() {
        "raw_string" => {
            let text = node_text(value, src);
            Some(text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).unwrap_or(text).to_owned())
        }
        "string" => {
            let text = node_text(value, src);
            let inner = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(text);
            subst_bash_vars_strict(inner, vars)
        }
        "concatenation" => {
            let mut out = String::new();
            let mut cursor = value.walk();
            for part in value.named_children(&mut cursor) {
                out.push_str(&eval_bash_rhs(part, src, vars)?);
                if out.len() > MAX_TRACKED_VAR_BYTES {
                    return None;
                }
            }
            Some(out)
        }
        _ => subst_bash_vars_strict(node_text(value, src), vars),
    }
}

/// Substitutes tracked Bash script variables into `text`.
/// - Known `Some(val)` vars are replaced with `val`.
/// - Explicitly invalidated `None` vars return `None` (making the resulting assignment uncertain).
/// - Unassigned vars (e.g. `$HOME`, `$TMPDIR`, `$name`) stay as `$VAR` for env/prefix expansion.
fn subst_bash_vars_strict(text: &str, vars: &VarMap) -> Option<String> {
    subst_bash_vars_inner(text, vars, true)
}

fn subst_bash_vars_best_effort(text: &str, vars: &VarMap) -> String {
    subst_bash_vars_inner(text, vars, false).unwrap_or_else(|| text.to_owned())
}

fn subst_bash_vars_inner(text: &str, vars: &VarMap, fail_on_invalidated: bool) -> Option<String> {
    if !text.contains('$') || vars.is_empty() {
        return Some(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if out.len() > MAX_TRACKED_VAR_BYTES {
            return None;
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push('\\');
            let ch = text[i + 1..].chars().next()?;
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{'
                && let Some(close) = text[i + 2..].find('}')
            {
                let name = &text[i + 2..i + 2 + close];
                if is_ident(name)
                    && let Some(entry) = vars.get(name)
                {
                    match entry {
                        Some(val) => out.push_str(val),
                        None if fail_on_invalidated => return None,
                        None => out.push_str(&text[i..i + 2 + close + 1]),
                    }
                    i = i + 2 + close + 1;
                    continue;
                }
            } else if is_ident_start(bytes[i + 1]) {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_ident_char(bytes[end]) {
                    end += 1;
                }
                let name = &text[start..end];
                if let Some(entry) = vars.get(name) {
                    match entry {
                        Some(val) => out.push_str(val),
                        None if fail_on_invalidated => return None,
                        None => out.push_str(&text[i..end]),
                    }
                    i = end;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    if out.len() > MAX_TRACKED_VAR_BYTES {
        return None;
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn handle_bash_redirected_statement(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    let mut stdin_bodies: Vec<String> = Vec::new();
    let mut body_node: Option<Node<'_>> = None;
    let mut other_redirects: Vec<Node<'_>> = Vec::new();
    let mut heredoc_pipelines: Vec<(Node<'_>, Option<String>)> = Vec::new();

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "heredoc_redirect" => {
                let body_text = extract_bash_heredoc_body(child, src);
                if let Some(body) = &body_text {
                    stdin_bodies.push(body.clone());
                }
                // In tree-sitter-bash, `cat <<'EOF' | sh\n...\nEOF` places the continuation
                // `pipeline` inside `heredoc_redirect`. Handle those pipelines with piped stdin
                // instead of walking them as an unpiped standalone pipeline.
                let mut hc = child.walk();
                for hchild in child.named_children(&mut hc) {
                    if hchild.kind() == "pipeline" {
                        heredoc_pipelines.push((hchild, body_text.clone()));
                    } else {
                        let mut inner_cwd = cwd.clone();
                        let mut inner_vars = vars.clone();
                        walk_bash(hchild, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
                    }
                }
            }
            "herestring_redirect" => {
                if let Some(body) = extract_bash_herestring_body(child, src, vars) {
                    stdin_bodies.push(body);
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "file_redirect" => other_redirects.push(child),
            _ if body_node.is_none() => body_node = Some(child),
            _ => other_redirects.push(child),
        }
    }

    let body_is_bare_cat = body_node.is_some_and(|b| bash_stage_is_bare_cat(b, src, vars));
    if let Some(body) = body_node {
        if body.kind() == "command" {
            handle_bash_command(body, src, depth + 1, nested_depth, cwd, vars, env, out, &stdin_bodies);
        } else if body.kind() == "pipeline" {
            handle_bash_pipeline(body, src, depth + 1, nested_depth, cwd, vars, env, out, &stdin_bodies, None);
        } else {
            walk_bash(body, src, depth + 1, nested_depth, cwd, vars, env, out);
        }
    }
    for (pipe, hbody) in heredoc_pipelines {
        let initial_piped = if body_is_bare_cat { Some(hbody) } else { Some(None) };
        handle_bash_pipeline(pipe, src, depth + 1, nested_depth, cwd, vars, env, out, &[], initial_piped);
    }
    for r in other_redirects {
        walk_bash(r, src, depth + 1, nested_depth, cwd, vars, env, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_bash_pipeline(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &CwdState,
    vars: &VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
    outer_stdin: &[String],
    initial_piped: Option<Option<String>>,
) {
    let mut cursor = node.walk();
    let stages: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
    let has_initial_pipe = initial_piped.is_some();
    let mut prev_literal: Option<String> = initial_piped.flatten();

    for (idx, stage) in stages.iter().enumerate() {
        let mut stage_cwd = cwd.clone();
        let mut stage_vars = vars.clone();
        let has_piped_input = idx > 0 || has_initial_pipe;
        let mut analyzed_stdin = false;

        // Check if this stage is a shell reading from piped stdin (e.g. `echo ... | sh` or `curl ... | bash`).
        if has_piped_input && bash_stage_reads_stdin(*stage, src, &stage_vars) {
            analyzed_stdin = true;
            if let Some(lit) = &prev_literal {
                let nested = analyze_inner(Shell::Bash, lit, nested_depth + 1, stage_cwd.clone(), env);
                merge_analysis(out, nested);
            } else {
                set_unanalyzable(out, "Cannot analyze script: shell reads a dynamic script from stdin.");
            }
        }

        let stage_stdin: &[String] = if idx == 0 && !analyzed_stdin { outer_stdin } else { &[] };
        if stage.kind() == "command" {
            handle_bash_command(
                *stage,
                src,
                depth + 1,
                nested_depth,
                &mut stage_cwd,
                &mut stage_vars,
                env,
                out,
                stage_stdin,
            );
        } else {
            walk_bash(*stage, src, depth + 1, nested_depth, &mut stage_cwd, &mut stage_vars, env, out);
        }

        prev_literal = extract_bash_stage_literal_stdout(*stage, src, &stage_vars).or_else(|| {
            (idx == 0 && bash_stage_is_bare_cat(*stage, src, &stage_vars))
                .then(|| outer_stdin.first().cloned())
                .flatten()
        });
    }
}

fn bash_stage_is_bare_cat(stage: Node<'_>, src: &str, vars: &VarMap) -> bool {
    stage.kind() == "command" && {
        let words = quick_bash_words(stage, src, vars);
        words.len() == 1 && bash_basename(&words[0]) == "cat"
    }
}

fn bash_stage_reads_stdin(stage: Node<'_>, src: &str, vars: &VarMap) -> bool {
    let cmd_node = match stage.kind() {
        "command" => stage,
        "redirected_statement" => {
            let Some(first) = stage.named_child(0) else { return false };
            if first.kind() != "command" {
                return false;
            }
            first
        }
        _ => return false,
    };
    let words = quick_bash_words(cmd_node, src, vars);
    is_bash_stdin_shell(&words)
}

fn extract_bash_stage_literal_stdout(stage: Node<'_>, src: &str, vars: &VarMap) -> Option<String> {
    if stage.kind() == "redirected_statement" {
        let cmd = stage.named_child(0)?;
        if cmd.kind() == "command" {
            let words = quick_bash_words(cmd, src, vars);
            if words.first().is_some_and(|w| bash_basename(w) == "cat") && words.len() == 1 {
                let mut cursor = stage.walk();
                for child in stage.named_children(&mut cursor) {
                    if child.kind() == "heredoc_redirect" {
                        return extract_bash_heredoc_body(child, src);
                    }
                    if child.kind() == "herestring_redirect" {
                        return extract_bash_herestring_body(child, src, vars);
                    }
                }
            }
        }
        return None;
    }
    if stage.kind() != "command" {
        return None;
    }
    let words = quick_bash_words(stage, src, vars);
    let base = bash_basename(words.first()?);
    match base.as_str() {
        "echo" => {
            let mut args = words[1..].iter().peekable();
            while args.peek().is_some_and(|a| matches!(a.as_str(), "-n" | "-e" | "-E")) {
                args.next();
            }
            // Only treat as literal if none of the raw arguments contain `$(...)` or unresolved vars.
            if contains_kind(stage, &["command_substitution", "process_substitution"]) {
                return None;
            }
            let joined: Vec<&str> = args.map(String::as_str).collect();
            Some(joined.join(" "))
        }
        "printf" => {
            if contains_kind(stage, &["command_substitution", "process_substitution"]) {
                return None;
            }
            if words.len() == 2 {
                Some(words[1].clone())
            } else if words.len() >= 3 && matches!(words[1].as_str(), "%s" | "%s\\n" | "%s\n") {
                Some(words[2..].join("\n"))
            } else {
                None
            }
        }
        "cat" if words.len() == 1 => {
            let mut cursor = stage.walk();
            for child in stage.named_children(&mut cursor) {
                if child.kind() == "heredoc_redirect" {
                    return extract_bash_heredoc_body(child, src);
                }
                if child.kind() == "herestring_redirect" {
                    return extract_bash_herestring_body(child, src, vars);
                }
            }
            None
        }
        _ => None,
    }
}

fn quick_bash_words(cmd: Node<'_>, src: &str, vars: &VarMap) -> Vec<String> {
    let mut words = Vec::new();
    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "variable_assignment"
            | "variable_assignments"
            | "file_redirect"
            | "heredoc_redirect"
            | "herestring_redirect" => {}
            "command_name" => {
                if let Some((w, _)) = extract_bash_literal_command_name(child, src) {
                    words.push(w);
                }
            }
            _ => words.push(extract_bash_word(child, src, vars)),
        }
    }
    words
}

fn extract_bash_heredoc_body(node: Node<'_>, src: &str) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "heredoc_body" {
            return Some(node_text(child, src).to_owned());
        }
    }
    None
}

fn extract_bash_herestring_body(node: Node<'_>, src: &str, vars: &VarMap) -> Option<String> {
    let mut cursor = node.walk();
    let child = node.named_children(&mut cursor).next()?;
    if contains_kind(child, &["command_substitution", "process_substitution"]) {
        return None;
    }
    Some(extract_bash_word(child, src, vars))
}

fn is_bash_stdin_shell(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let base = bash_basename(first);
    if !matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash") {
        return false;
    }
    let mut i = 1;
    let mut explicit_stdin = false;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            break;
        }
        if matches!(w.as_str(), "-c" | "-lc" | "-ic" | "-ec" | "-ce") {
            return false;
        }
        if w == "-s" || (w.starts_with('-') && !w.starts_with("--") && w.contains('s')) {
            explicit_stdin = true;
            i += 1;
            continue;
        }
        if matches!(w.as_str(), "-o" | "+o") {
            i += 2;
            continue;
        }
        if w.starts_with('-') || w.starts_with('+') {
            i += 1;
            continue;
        }
        // A non-option argument without `-s` is a script filename, not stdin.
        return explicit_stdin;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn handle_bash_command(
    cmd: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
    extra_stdin: &[String],
) {
    let mut words = Vec::new();
    let mut raw_words = Vec::new();
    let mut has_command_name = false;
    let mut local_stdin: Vec<String> = extra_stdin.to_vec();

    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "variable_assignment" | "variable_assignments" => {
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "file_redirect" => {
                handle_bash_file_redirect(child, src, cwd, vars, out);
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "heredoc_redirect" => {
                if let Some(body) = extract_bash_heredoc_body(child, src) {
                    local_stdin.push(body);
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "herestring_redirect" => {
                if let Some(body) = extract_bash_herestring_body(child, src, vars) {
                    local_stdin.push(body);
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "command_name" => {
                has_command_name = true;
                match extract_bash_literal_command_name(child, src) {
                    Some((word, raw)) => {
                        words.push(word);
                        raw_words.push(raw);
                    }
                    None => {
                        set_unanalyzable(
                            out,
                            "Cannot analyze script: command name comes from a variable or expression.",
                        );
                    }
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            _ => {
                if has_command_name {
                    let raw = node_text(child, src).to_owned();
                    let word = extract_bash_word(child, src, vars);
                    words.push(word);
                    raw_words.push(raw);
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
        }
    }

    if words.is_empty() {
        return;
    }

    let cmd_cwd = cwd.clone();
    inspect_bash_command_and_wrappers(&words, &raw_words, &cmd_cwd, &local_stdin, nested_depth, 0, env, out);

    // Track `cd` / `pushd` / `popd` in O(1) against the resolved `CwdState`.
    update_cwd_bash(&words, &raw_words, cwd, env);

    out.commands.push(AnalyzedCommand { words, raw_words, cwd: cmd_cwd });
}

#[allow(clippy::too_many_arguments)]
fn inspect_bash_command_and_wrappers(
    words: &[String],
    raw_words: &[String],
    cwd: &CwdState,
    stdin_bodies: &[String],
    nested_depth: usize,
    wrapper_depth: usize,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    if words.is_empty() {
        return;
    }
    if wrapper_depth > MAX_WRAPPER_DEPTH {
        set_unanalyzable(out, "Cannot analyze script: too many nested command wrappers.");
        return;
    }
    let base = bash_basename(&words[0]);
    if base == "eval" {
        set_unanalyzable(out, "Cannot analyze script: uses eval.");
        return;
    }
    if base == "alias" && words[1..].iter().any(|w| w.contains('=')) {
        set_unanalyzable(out, "Cannot analyze script: defines a shell alias.");
        return;
    }

    // Nested `bash -c ...` / `sh -c ...` / `zsh -c ...` inheriting parent `cwd`.
    if matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash") {
        if let Some((flag_idx, _)) =
            words[1..].iter().enumerate().find(|(_, w)| matches!(w.as_str(), "-c" | "-lc" | "-ic"))
        {
            let script_idx = 1 + flag_idx + 1;
            if let (Some(inner_script), Some(inner_raw)) = (words.get(script_idx), raw_words.get(script_idx)) {
                if is_bash_raw_literal(inner_raw) {
                    let nested = analyze_inner(Shell::Bash, inner_script, nested_depth + 1, cwd.clone(), env);
                    merge_analysis(out, nested);
                } else {
                    set_unanalyzable(out, "Cannot analyze script: runs a dynamic shell string.");
                }
            }
            return;
        }
        // Shell reading literal script from stdin (`bash <<'EOF'`, `sh -s <<'EOF'`, `sh <<< '...'`).
        if is_bash_stdin_shell(words) && !stdin_bodies.is_empty() {
            for body in stdin_bodies {
                let nested = analyze_inner(Shell::Bash, body, nested_depth + 1, cwd.clone(), env);
                merge_analysis(out, nested);
            }
            return;
        }
    }

    // Unwrap wrapper commands (`find -exec`, `xargs`, `timeout`, `sudo`, `env`, `nohup`, etc.).
    for (inner_words, inner_raws) in unwrap_bash_command(words, raw_words) {
        if inner_words.is_empty() {
            continue;
        }
        if is_dynamic_unwrapped_head(&inner_words[0], inner_raws.first().map(String::as_str).unwrap_or("")) {
            set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
            continue;
        }
        inspect_bash_command_and_wrappers(
            &inner_words,
            &inner_raws,
            cwd,
            stdin_bodies,
            nested_depth,
            wrapper_depth + 1,
            env,
            out,
        );
        out.commands.push(AnalyzedCommand { words: inner_words, raw_words: inner_raws, cwd: cwd.clone() });
    }
}

fn is_dynamic_unwrapped_head(word: &str, raw: &str) -> bool {
    word.starts_with('$') || word.contains("$(") || word.contains('`') || (raw.starts_with('$') && word == raw)
}

/// Extracts inner command(s) from common POSIX wrapper commands (`find -exec`, `xargs`, `timeout`,
/// `sudo`, `doas`, `env`, `nohup`, `time`, `nice`, `ionice`, `stdbuf`, `setsid`, `command`,
/// `builtin`, `exec`, `watch`, `chrt`, `taskset`).
fn unwrap_bash_command(words: &[String], raw_words: &[String]) -> Vec<(Vec<String>, Vec<String>)> {
    let Some(first) = words.first() else { return Vec::new() };
    let base = bash_basename(first);
    let raw_at = |i: usize| raw_words.get(i).cloned().unwrap_or_else(|| words[i].clone());

    if base == "find" {
        let mut found = Vec::new();
        let mut i = 1;
        while i < words.len() {
            if matches!(words[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                i += 1;
                let mut inner_w = Vec::new();
                let mut inner_r = Vec::new();
                while i < words.len() && !matches!(words[i].as_str(), ";" | "+") {
                    inner_w.push(words[i].clone());
                    inner_r.push(raw_at(i));
                    i += 1;
                }
                if !inner_w.is_empty() {
                    found.push((inner_w, inner_r));
                }
            }
            i += 1;
        }
        return found;
    }

    let inner_start = match base.as_str() {
        "xargs" => skip_xargs_options(words),
        "timeout" => skip_timeout_options(words),
        "env" => skip_env_options(words),
        "sudo" | "doas" => skip_prefix_options(words, &["-u", "-g", "-h", "-p", "-C", "-T", "-r", "-t"]),
        "nice" => skip_prefix_options(words, &["-n", "--adjustment"]),
        "ionice" => skip_prefix_options(words, &["-c", "-n", "-p", "-P", "-u"]),
        "stdbuf" => skip_prefix_options(words, &["-i", "-o", "-e"]),
        "watch" => skip_prefix_options(words, &["-n", "--interval", "-d"]),
        "exec" => skip_prefix_options(words, &["-a"]),
        "nohup" | "time" | "command" | "builtin" | "setsid" => skip_prefix_options(words, &[]),
        "chrt" | "taskset" => skip_chrt_or_taskset(words),
        _ => None,
    };

    match inner_start {
        Some(idx) if idx < words.len() => {
            let iw = words[idx..].to_vec();
            let ir = (idx..words.len()).map(raw_at).collect();
            vec![(iw, ir)]
        }
        _ => Vec::new(),
    }
}

fn skip_xargs_options(words: &[String]) -> Option<usize> {
    const VALUE_OPTS: &[&str] = &[
        "-a",
        "-d",
        "-E",
        "-e",
        "-I",
        "-i",
        "-L",
        "-l",
        "-n",
        "-P",
        "-s",
        "--arg-file",
        "--delimiter",
        "--eof",
        "--max-args",
        "--max-chars",
        "--max-lines",
        "--max-procs",
        "--replace",
        "--process-slot-var",
    ];
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            return Some(i + 1);
        }
        if !w.starts_with('-') || w == "-" {
            return Some(i);
        }
        if VALUE_OPTS.contains(&w.as_str()) {
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn skip_timeout_options(words: &[String]) -> Option<usize> {
    const VALUE_OPTS: &[&str] = &["-k", "-s", "--kill-after", "--signal"];
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if !w.starts_with('-') {
            break;
        }
        if VALUE_OPTS.contains(&w.as_str()) {
            i += 2;
            continue;
        }
        i += 1;
    }
    // Skip the duration argument (e.g. `10`, `30s`, `2m`).
    if i < words.len() {
        i += 1;
    }
    (i < words.len()).then_some(i)
}

fn skip_env_options(words: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            return Some(i + 1);
        }
        if matches!(w.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
            i += 2;
            continue;
        }
        if w.starts_with('-') || w.contains('=') {
            i += 1;
            continue;
        }
        return Some(i);
    }
    None
}

fn skip_prefix_options(words: &[String], value_opts: &[&str]) -> Option<usize> {
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            return Some(i + 1);
        }
        if !w.starts_with('-') {
            return Some(i);
        }
        if value_opts.contains(&w.as_str()) {
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn skip_chrt_or_taskset(words: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if !w.starts_with('-') {
            break;
        }
        i += 1;
    }
    // Skip priority / affinity mask operand.
    if i < words.len() {
        i += 1;
    }
    (i < words.len()).then_some(i)
}

fn is_bash_raw_literal(raw: &str) -> bool {
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return true;
    }
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        return !inner.contains('$') && !inner.contains('`');
    }
    !raw.contains('$') && !raw.contains('`')
}

fn extract_bash_literal_command_name(name_node: Node<'_>, src: &str) -> Option<(String, String)> {
    let inner = name_node.named_child(0)?;
    let raw = node_text(inner, src).to_owned();
    let word = extract_bash_literal_word(inner, src)?;
    if word.is_empty() {
        return None;
    }
    Some((word, raw))
}

fn extract_bash_literal_word(node: Node<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "word" | "number" => {
            let text = node_text(node, src);
            if text.contains(['*', '?', '[', ']', '\\', '$', '`', '{', '}']) {
                return None;
            }
            Some(text.to_owned())
        }
        "raw_string" => {
            let text = node_text(node, src);
            text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).map(str::to_owned)
        }
        "string" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() != "string_content" {
                    return None;
                }
            }
            let text = node_text(node, src);
            let inner = text.strip_prefix('"').and_then(|s| s.strip_suffix('"'))?;
            if inner.contains('\\') {
                return None;
            }
            Some(inner.to_owned())
        }
        "concatenation" => {
            let mut combined = String::new();
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                combined.push_str(&extract_bash_literal_word(part, src)?);
            }
            (!combined.is_empty()).then_some(combined)
        }
        _ => None,
    }
}

fn extract_bash_word(node: Node<'_>, src: &str, vars: &VarMap) -> String {
    match node.kind() {
        "raw_string" => {
            let text = node_text(node, src);
            text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).unwrap_or(text).to_owned()
        }
        "string" => {
            let text = node_text(node, src);
            let inner = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(text);
            subst_bash_vars_best_effort(inner, vars)
        }
        "concatenation" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                out.push_str(&extract_bash_word(part, src, vars));
            }
            if out.is_empty() { subst_bash_vars_best_effort(node_text(node, src), vars) } else { out }
        }
        _ => subst_bash_vars_best_effort(node_text(node, src), vars),
    }
}

fn handle_bash_file_redirect(node: Node<'_>, src: &str, cwd: &CwdState, vars: &VarMap, out: &mut ScriptAnalysis) {
    let mut op = String::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() {
            let t = node_text(child, src).trim();
            if matches!(t, ">" | ">>" | ">|" | "&>" | "&>>" | ">&" | "<" | "<&" | "<>") {
                op = t.to_owned();
                break;
            }
        }
    }

    let Some(dest) = node.child_by_field_name("destination") else {
        return;
    };

    if matches!(op.as_str(), ">&" | "<&") {
        let dest_text = node_text(dest, src).trim();
        if dest_text == "-" || dest_text.chars().all(|c| c.is_ascii_digit()) {
            out.write_redirects.push(RedirectTarget::Discard);
            return;
        }
    }

    let target = bash_redirect_target(dest, src, cwd, vars);
    match op.as_str() {
        "<" | "<&" => out.read_redirects.push(target),
        "<>" => {
            out.read_redirects.push(target.clone());
            out.write_redirects.push(target);
        }
        _ => out.write_redirects.push(target),
    }
}

fn bash_redirect_target(dest: Node<'_>, src: &str, cwd: &CwdState, vars: &VarMap) -> RedirectTarget {
    let text = extract_bash_word(dest, src, vars);
    let trimmed = text.trim();
    if trimmed == "/dev/null" || trimmed.eq_ignore_ascii_case("NUL") {
        return RedirectTarget::Discard;
    }
    RedirectTarget::Path { text: trimmed.to_owned(), cwd: cwd.clone() }
}

fn update_cwd_bash(words: &[String], raw_words: &[String], cwd: &mut CwdState, env: &EnvView) {
    let cmd = bash_basename(&words[0]);
    if cmd == "popd" {
        *cwd = CwdState::Unknown;
        return;
    }
    if cmd != "cd" && cmd != "pushd" {
        return;
    }
    let mut arg_idx = 1;
    while arg_idx < words.len() {
        if words[arg_idx] == "--" {
            arg_idx += 1;
            break;
        }
        if words[arg_idx].starts_with('-') && words[arg_idx] != "-" {
            arg_idx += 1;
            continue;
        }
        break;
    }
    let target = match words.get(arg_idx) {
        Some(t) => t.as_str(),
        None => "~",
    };
    let raw = raw_words.get(arg_idx).map(String::as_str).unwrap_or(target);
    if target == "-" || raw.contains("$(") || raw.contains('`') {
        *cwd = CwdState::Unknown;
        return;
    }
    advance_cwd(cwd, target, Shell::Bash, env);
}

fn advance_cwd(cwd: &mut CwdState, target: &str, shell: Shell, env: &EnvView) {
    if let CwdState::Known(cur) = cwd {
        if target == "." {
            return;
        }
        if target == ".." {
            cur.pop();
            return;
        }
        if !target.is_empty() && !target.starts_with('~') && !target.contains(['/', '\\', '$', '%', '.']) {
            cur.push(target);
            return;
        }
    }
    let base = cwd.as_path().unwrap_or_else(|| Path::new(""));
    let Some(expanded) = path_policy::expand_shell_path(target, shell, base, env) else {
        *cwd = CwdState::Unknown;
        return;
    };
    if expanded.is_absolute() {
        *cwd = CwdState::Known(path_policy::normalize_lexical(&expanded));
    } else if let CwdState::Known(cur) = cwd {
        *cur = path_policy::normalize_lexical(&cur.join(expanded));
    }
}

fn bash_basename(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_owned()
}

// ---------------------------------------------------------------------------
// PowerShell analysis (tree-sitter-powershell)
// ---------------------------------------------------------------------------

fn analyze_powershell(
    script: &str,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    if script
        .chars()
        .any(|ch| matches!(ch, '\0' | '\u{0085}' | '\u{feff}' | '‘' | '’' | '“' | '”' | '–' | '—' | '―' | '„' | '‚'))
    {
        out.unanalyzable = Some("Cannot analyze script: uses Unicode quote or dash aliases.".into());
        return;
    }

    let mut parser = Parser::new();
    if parser.set_language(&tree_sitter_powershell::LANGUAGE.into()).is_err() {
        out.unanalyzable = Some("Cannot analyze script: PowerShell parser unavailable.".into());
        return;
    }

    let parse_source = mask_powershell_quirks(script);
    let Some(tree) = parser.parse(&parse_source, None) else {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    };
    let root = tree.root_node();
    if root.has_error() {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    }
    if has_ps_requires_directive(root, script) {
        out.unanalyzable = Some("Cannot analyze script: uses #requires.".into());
        return;
    }

    walk_powershell(root, script, 0, nested_depth, cwd, vars, env, out);
}

/// Masks a few harmless PowerShell syntax forms that `tree-sitter-powershell` v0.26.4 rejects
/// while preserving exact byte offsets into `script` (all text is still read from `script`):
/// - bare `--flag=value` tokens (`=` -> ` `)
/// - standalone `--` argument separator (`--` -> `-x`)
/// - all-stream merge redirection `*>&1` (`*` -> `2`)
/// - unquoted `$env:VAR\...` / `$VAR\...` path tokens (`$` / `:` -> `x`, and attached `"..."` segment)
/// - bare comma-separated argument tokens (`number,title` -> `number_title`)
fn mask_powershell_quirks(script: &str) -> String {
    let mut bytes = script.as_bytes().to_vec();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_here_quote: Option<u8> = None;
    let mut at_line_start = true;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut token_start: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        if let Some(q) = in_here_quote {
            if at_line_start && b == q && bytes.get(i + 1) == Some(&b'@') {
                in_here_quote = None;
                at_line_start = false;
                i += 2;
                continue;
            }
            at_line_start = b == b'\n';
            i += 1;
            continue;
        }
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
                at_line_start = true;
            } else {
                at_line_start = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'#' && bytes.get(i + 1) == Some(&b'>') {
                in_block_comment = false;
                at_line_start = false;
                i += 2;
            } else {
                at_line_start = b == b'\n';
                i += 1;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            at_line_start = b == b'\n';
            i += 1;
            continue;
        }
        if in_double {
            if b == b'`' {
                at_line_start = bytes.get(i + 1) == Some(&b'\n');
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            at_line_start = b == b'\n';
            i += 1;
            continue;
        }

        if b == b'@' && matches!(bytes.get(i + 1), Some(b'\'' | b'"')) {
            let q = bytes[i + 1];
            let mut j = i + 2;
            while j < len && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\r') && bytes.get(j + 1) == Some(&b'\n') {
                if let Some(start) = token_start.take() {
                    mask_ps_token(&mut bytes, start, i);
                }
                in_here_quote = Some(q);
                at_line_start = true;
                i = j + 2;
                continue;
            }
            if bytes.get(j) == Some(&b'\n') {
                if let Some(start) = token_start.take() {
                    mask_ps_token(&mut bytes, start, i);
                }
                in_here_quote = Some(q);
                at_line_start = true;
                i = j + 1;
                continue;
            }
        }
        if b == b'*'
            && token_start.is_none()
            && bytes.get(i..i + 4) == Some(b"*>&1")
            && bytes
                .get(i + 4)
                .is_none_or(|&n| n.is_ascii_whitespace() || matches!(n, b'|' | b';' | b'&' | b')' | b'}'))
        {
            bytes[i] = b'2';
            at_line_start = false;
            i += 4;
            continue;
        }
        if b == b'<' && bytes.get(i + 1) == Some(&b'#') && token_start.is_none() {
            in_block_comment = true;
            at_line_start = false;
            i += 2;
            continue;
        }
        if b == b'#' && token_start.is_none() {
            in_line_comment = true;
            at_line_start = false;
            i += 1;
            continue;
        }
        if b == b'\'' {
            if let Some(start) = token_start.take() {
                mask_ps_token(&mut bytes, start, i);
            }
            in_single = true;
            at_line_start = false;
            i += 1;
            continue;
        }
        if b == b'"' {
            if let Some(start) = token_start
                && is_ps_var_path_prefix(&bytes[start..i])
                && let Some(close_rel) = find_same_line_close_quote(&bytes[i + 1..])
            {
                let close = i + 1 + close_rel;
                for slot in &mut bytes[i..=close] {
                    if *slot == b'"' || *slot == b' ' || *slot == b'\t' {
                        *slot = b'x';
                    }
                }
                at_line_start = false;
                i = close + 1;
                continue;
            }
            if let Some(start) = token_start.take() {
                mask_ps_token(&mut bytes, start, i);
            }
            in_double = true;
            at_line_start = false;
            i += 1;
            continue;
        }
        let is_sep =
            b.is_ascii_whitespace() || matches!(b, b'|' | b'&' | b';' | b'>' | b'<' | b'(' | b')' | b'{' | b'}');
        if is_sep {
            if let Some(start) = token_start.take() {
                mask_ps_token(&mut bytes, start, i);
            }
        } else if token_start.is_none() {
            token_start = Some(i);
        }
        at_line_start = b == b'\n';
        i += 1;
    }
    if let Some(start) = token_start {
        mask_ps_token(&mut bytes, start, len);
    }
    String::from_utf8(bytes).unwrap_or_else(|_| script.to_owned())
}

fn find_same_line_close_quote(rest: &[u8]) -> Option<usize> {
    let mut j = 0;
    while j < rest.len() {
        match rest[j] {
            b'\r' | b'\n' | b'$' | b'`' => return None,
            b'"' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

fn is_ps_var_path_prefix(tok: &[u8]) -> bool {
    if !tok.starts_with(b"$") || tok.len() < 3 {
        return false;
    }
    let mut j = 1;
    if tok.get(1..5).is_some_and(|p| p.eq_ignore_ascii_case(b"env:")) {
        j = 5;
    }
    let name_start = j;
    while j < tok.len() && (tok[j].is_ascii_alphanumeric() || tok[j] == b'_') {
        j += 1;
    }
    j > name_start && matches!(tok.get(j), Some(b'\\' | b'/'))
}

fn mask_ps_token(bytes: &mut [u8], start: usize, end: usize) {
    let tok = &bytes[start..end];
    if tok == b"--" {
        bytes[start + 1] = b'x';
        return;
    }
    // tree-sitter-powershell rejects a standalone `-` argument (e.g. `pwsh -Command -`,
    // `pwsh -File -`). Mask it to `x` when preceded by a `-Flag` while leaving arithmetic
    // `$a - $b` untouched; AST text lookups still read `-` from the original `src`.
    if tok == b"-" && preceded_by_ps_flag(&bytes[..start]) {
        bytes[start] = b'x';
        return;
    }
    if tok.starts_with(b"--")
        && let Some(rel_eq) = tok.iter().position(|&b| b == b'=')
        && rel_eq > 2
        && rel_eq + 1 < tok.len()
        && !tok[..rel_eq].iter().any(|&b| matches!(b, b'$' | b'`' | b'\'' | b'"'))
    {
        bytes[start + rel_eq] = b' ';
        return;
    }
    if is_ps_var_path_prefix(tok) {
        let has_env = tok.get(1..5).is_some_and(|p| p.eq_ignore_ascii_case(b"env:"));
        bytes[start] = b'x';
        if has_env {
            bytes[start + 4] = b'x';
        }
        return;
    }
    if start > 0
        && tok.contains(&b',')
        && tok.first().is_some_and(|&b| b.is_ascii_alphanumeric())
        && tok.last().is_some_and(|&b| b.is_ascii_alphanumeric())
        && tok.iter().all(|&b| b.is_ascii_alphanumeric() || matches!(b, b',' | b'_' | b'-' | b'.'))
    {
        for slot in &mut bytes[start..end] {
            if *slot == b',' {
                *slot = b'_';
            }
        }
    }
}

fn preceded_by_ps_flag(before: &[u8]) -> bool {
    let mut end = before.len();
    while end > 0 && matches!(before[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    let mut start = end;
    while start > 0
        && !matches!(before[start - 1], b' ' | b'\t' | b'\r' | b'\n' | b'|' | b';' | b'&' | b'(' | b')' | b'{' | b'}')
    {
        start -= 1;
    }
    let prev = &before[start..end];
    prev.len() >= 2 && (prev[0] == b'-' || prev[0] == b'/') && prev[1].is_ascii_alphabetic()
}

fn has_ps_requires_directive(root: Node<'_>, script: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "comment"
            && node_text(node, script).trim_start().to_ascii_lowercase().starts_with("#requires")
        {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn walk_powershell(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    if depth > MAX_DEPTH {
        set_unanalyzable(out, "Cannot analyze script: nesting is too deep.");
        return;
    }

    match node.kind() {
        "using_statement" => {
            set_unanalyzable(out, "Cannot analyze script: uses a PowerShell using directive.");
            return;
        }
        "invokation_expression" => {
            let text_lc = node_text(node, src).to_ascii_lowercase();
            if text_lc.contains("createscriptblock")
                || (text_lc.contains("scriptblock") && text_lc.contains("::create"))
                || text_lc.contains("invokescript")
            {
                set_unanalyzable(out, "Cannot analyze script: builds and runs code dynamically.");
            }
        }
        "assignment_expression" => {
            record_ps_assignment(node, src, depth, nested_depth, cwd, vars, env, out);
            return;
        }
        "pipeline" => {
            handle_ps_pipeline(node, src, depth, nested_depth, cwd, vars, env, out);
            return;
        }
        "sub_expression" | "array_expression" | "script_block_expression" | "script_block" => {
            let mut inner_cwd = cwd.clone();
            let mut inner_vars = vars.clone();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            return;
        }
        "if_statement" | "foreach_statement" | "for_statement" | "while_statement" | "do_statement"
        | "switch_statement" | "try_statement" | "function_statement" => {
            let before_cwd = cwd.clone();
            let before_vars = vars.clone();
            let mut cwd_changed = false;
            let mut invalidated: Vec<String> = Vec::new();

            // `foreach ($f in ...)` binds `$f` to varying values -> mark uncertain.
            if node.kind() == "foreach_statement"
                && let Some(var_node) = find_first_kind(node, "variable")
                && let Some(key) = ps_var_key(node_text(var_node, src))
            {
                vars.insert(key.clone(), None);
                invalidated.push(key);
            }

            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut branch_cwd = before_cwd.clone();
                let mut branch_vars = vars.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut branch_cwd, &mut branch_vars, env, out);
                if branch_cwd != before_cwd {
                    cwd_changed = true;
                }
                for (k, v) in &branch_vars {
                    if before_vars.get(k) != Some(v) && !invalidated.contains(k) {
                        invalidated.push(k.clone());
                    }
                }
            }
            if node.kind() != "function_statement" {
                if cwd_changed {
                    *cwd = CwdState::Unknown;
                }
                for k in invalidated {
                    vars.insert(k, None);
                }
            } else {
                *vars = before_vars;
            }
            return;
        }
        "redirection" => {
            handle_powershell_redirection(node, src, cwd, vars, out);
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            return;
        }
        "command" => {
            handle_powershell_command(node, src, depth, nested_depth, cwd, vars, env, out);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_powershell(child, src, depth + 1, nested_depth, cwd, vars, env, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_ps_pipeline(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    let mut children = Vec::new();
    collect_ps_pipeline_stages(node, src, &mut children);
    if children.len() <= 1 {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            walk_powershell(child, src, depth + 1, nested_depth, cwd, vars, env, out);
        }
        return;
    }

    // Multi-stage pipeline: e.g. `@'...'@ | pwsh -Command -` or `$s | pwsh -Command -`.
    let mut prev_literal: Option<String> = None;
    for (idx, child) in children.iter().enumerate() {
        if idx > 0 && ps_stage_reads_stdin(*child, src, vars) {
            if let Some(body) = &prev_literal {
                let nested = analyze_inner(Shell::PowerShell, body, nested_depth + 1, cwd.clone(), env);
                merge_analysis(out, nested);
            } else {
                set_unanalyzable(out, "Cannot analyze script: shell reads a dynamic script from stdin.");
            }
        }
        let mut stage_cwd = cwd.clone();
        let mut stage_vars = vars.clone();
        walk_powershell(*child, src, depth + 1, nested_depth, &mut stage_cwd, &mut stage_vars, env, out);
        prev_literal = extract_ps_stage_literal_stdout(*child, src, vars);
    }
}

fn has_ps_pipe_token(node: Node<'_>, src: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() && node_text(child, src).trim() == "|" {
            return true;
        }
    }
    false
}

fn has_ps_chain_op(node: Node<'_>, src: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() && matches!(node_text(child, src).trim(), "&&" | "||") {
            return true;
        }
    }
    false
}

fn collect_ps_pipeline_stages<'a>(node: Node<'a>, src: &str, out: &mut Vec<Node<'a>>) {
    if has_ps_chain_op(node, src) {
        return;
    }
    let parent_has_pipe = has_ps_pipe_token(node, src);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let k = child.kind();
        if k == "pipeline"
            || (matches!(k, "pipeline_tail" | "pipeline_chain" | "pipeline_chain_tail")
                && !has_ps_chain_op(child, src)
                && (parent_has_pipe || has_ps_pipe_token(child, src)))
        {
            collect_ps_pipeline_stages(child, src, out);
        } else {
            out.push(child);
        }
    }
}

fn ps_stage_reads_stdin(stage: Node<'_>, src: &str, vars: &VarMap) -> bool {
    let Some(cmd) = (if stage.kind() == "command" { Some(stage) } else { find_first_kind(stage, "command") }) else {
        return false;
    };
    let mut words = Vec::new();
    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "command_name" | "command_name_expr" => {
                if let Some(lit) = extract_ps_literal_command_name(child, src) {
                    words.push(lit);
                }
            }
            "command_elements" => {
                let mut ec = child.walk();
                for el in child.named_children(&mut ec) {
                    if !matches!(el.kind(), "redirection" | "command_argument_sep") {
                        let raw = node_text(el, src).trim();
                        if !raw.is_empty() {
                            words.push(extract_ps_word(raw, vars));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let Some(first) = words.first() else { return false };
    if !matches!(ps_basename(first).as_str(), "pwsh" | "powershell") {
        return false;
    }
    // `pwsh -Command -`, `pwsh -c -`, `pwsh -File -`, or bare `pwsh` with no command/file.
    let mut has_cmd_or_file = false;
    for (i, w) in words.iter().enumerate().skip(1) {
        let l = w.to_ascii_lowercase();
        if matches!(l.as_str(), "-c" | "-command" | "/command" | "-f" | "-file") {
            has_cmd_or_file = true;
            if words.get(i + 1).is_some_and(|next| next == "-") {
                return true;
            }
        }
    }
    !has_cmd_or_file
}

fn extract_ps_stage_literal_stdout(stage: Node<'_>, src: &str, vars: &VarMap) -> Option<String> {
    if contains_kind(stage, &["sub_expression", "array_expression", "invokation_expression"]) {
        return None;
    }
    if let Some(cmd) = if stage.kind() == "command" { Some(stage) } else { find_first_kind(stage, "command") } {
        let name = cmd
            .named_children(&mut cmd.walk())
            .find(|c| matches!(c.kind(), "command_name" | "command_name_expr"))
            .and_then(|c| extract_ps_literal_command_name(c, src))?;
        if !matches!(ps_basename(&name).as_str(), "write-output" | "echo" | "write") {
            return None;
        }
        let elements = cmd.named_children(&mut cmd.walk()).find(|c| c.kind() == "command_elements")?;
        let mut parts = Vec::new();
        let mut ec = elements.walk();
        for el in elements.named_children(&mut ec) {
            if matches!(el.kind(), "redirection" | "command_argument_sep") {
                continue;
            }
            let val = eval_ps_expr_literal(el, src, vars)?;
            parts.push(val);
        }
        return (!parts.is_empty()).then(|| parts.join("\n"));
    }
    eval_ps_expr_literal(stage, src, vars)
}

#[allow(clippy::too_many_arguments)]
fn record_ps_assignment(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
    // Walk RHS first for any nested commands / dangerous calls.
    for child in children.iter().skip(1) {
        let mut inner_cwd = cwd.clone();
        let mut inner_vars = vars.clone();
        walk_powershell(*child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
    }
    let Some(lhs) = children.first() else { return };
    let Some(var_node) = (if lhs.kind() == "variable" { Some(*lhs) } else { find_first_kind(*lhs, "variable") }) else {
        return;
    };
    let Some(key) = ps_var_key(node_text(var_node, src)) else { return };
    // tree-sitter-powershell emits `assignement_operator` as a named child between LHS and RHS.
    let op = children
        .iter()
        .skip(1)
        .find(|c| matches!(c.kind(), "assignement_operator" | "assignment_operator"))
        .map(|c| node_text(*c, src).trim())
        .unwrap_or("=");
    let rhs = children.iter().skip(1).find(|c| !matches!(c.kind(), "assignement_operator" | "assignment_operator"));
    let rhs_val = rhs.and_then(|rhs| eval_ps_expr_literal(*rhs, src, vars));
    let val = apply_var_assignment(vars.get(&key), op, rhs_val);
    vars.insert(key, val);
}

fn eval_ps_expr_literal(node: Node<'_>, src: &str, vars: &VarMap) -> Option<String> {
    if contains_kind(node, &["command", "sub_expression", "array_expression", "invokation_expression", "script_block"])
    {
        return None;
    }
    let raw = node_text(node, src).trim();
    if raw.is_empty() {
        return None;
    }
    // Verbatim here-string `@'\n...\n'@`
    if let Some(body) = strip_ps_here_string(raw, '\'') {
        return Some(body.to_owned());
    }
    // Expandable here-string `@"\n...\n"@`
    if let Some(body) = strip_ps_here_string(raw, '"') {
        return subst_ps_vars_strict(body, vars);
    }
    // Single-quoted string
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return Some(raw[1..raw.len() - 1].replace("''", "'"));
    }
    // Double-quoted string
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        return subst_ps_vars_strict(&raw[1..raw.len() - 1], vars);
    }
    // Plain variable reference `$p`
    if let Some(key) = ps_var_key(raw) {
        return match vars.get(&key) {
            Some(Some(val)) => Some(val.clone()),
            Some(None) => None,
            None => Some(raw.to_owned()),
        };
    }
    subst_ps_vars_strict(raw, vars)
}

fn strip_ps_here_string(raw: &str, quote: char) -> Option<&str> {
    let open = if quote == '\'' { "@'" } else { "@\"" };
    let close = if quote == '\'' { "'@" } else { "\"@" };
    let rest = raw.strip_prefix(open)?;
    let rest = rest.strip_suffix(close)?;
    let nl = rest.find('\n')?;
    if !rest[..nl].trim().is_empty() {
        return None;
    }
    let body = &rest[nl + 1..];
    Some(body.strip_suffix('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).unwrap_or(body))
}

fn ps_var_key(raw: &str) -> Option<String> {
    let t = raw.trim();
    let rest = t.strip_prefix('$')?;
    let name = rest.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or(rest);
    if name.contains(':') || !is_ident(name) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

fn subst_ps_vars_strict(text: &str, vars: &VarMap) -> Option<String> {
    subst_ps_vars_inner(text, vars, true)
}

fn subst_ps_vars_best_effort(text: &str, vars: &VarMap) -> String {
    subst_ps_vars_inner(text, vars, false).unwrap_or_else(|| text.to_owned())
}

fn subst_ps_vars_inner(text: &str, vars: &VarMap, fail_on_invalidated: bool) -> Option<String> {
    if !text.contains('$') || vars.is_empty() {
        return Some(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if out.len() > MAX_TRACKED_VAR_BYTES {
            return None;
        }
        if bytes[i] == b'`' && i + 1 < bytes.len() {
            out.push('`');
            let ch = text[i + 1..].chars().next()?;
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{'
                && let Some(close) = text[i + 2..].find('}')
            {
                let inner = &text[i + 2..i + 2 + close];
                if !inner.contains(':') && is_ident(inner) {
                    let key = inner.to_ascii_lowercase();
                    if let Some(entry) = vars.get(&key) {
                        match entry {
                            Some(val) => out.push_str(val),
                            None if fail_on_invalidated => return None,
                            None => out.push_str(&text[i..i + 2 + close + 1]),
                        }
                        i = i + 2 + close + 1;
                        continue;
                    }
                }
            } else if is_ident_start(bytes[i + 1]) {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_ident_char(bytes[end]) {
                    end += 1;
                }
                // Do not touch `$env:VAR` (followed by `:`).
                if bytes.get(end) != Some(&b':') {
                    let key = text[start..end].to_ascii_lowercase();
                    if let Some(entry) = vars.get(&key) {
                        match entry {
                            Some(val) => out.push_str(val),
                            None if fail_on_invalidated => return None,
                            None => out.push_str(&text[i..end]),
                        }
                        i = end;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    if out.len() > MAX_TRACKED_VAR_BYTES {
        return None;
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn handle_powershell_command(
    cmd: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd: &mut CwdState,
    vars: &mut VarMap,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    let mut words = Vec::new();
    let mut raw_words = Vec::new();
    let mut has_call_op = false;
    let mut name_ok = false;

    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "command_invokation_operator" => {
                has_call_op = true;
            }
            "command_name" => {
                let raw = node_text(child, src).trim().to_owned();
                if let Some(lit) = extract_ps_literal_command_name(child, src) {
                    words.push(lit);
                    raw_words.push(raw);
                    name_ok = true;
                } else {
                    set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
                }
            }
            "command_name_expr" => {
                let raw = node_text(child, src).trim().to_owned();
                if let Some(lit) = extract_ps_literal_command_name(child, src) {
                    words.push(lit);
                    raw_words.push(raw);
                    name_ok = true;
                } else {
                    set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
                }
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            "command_elements" => {
                let mut el_cursor = child.walk();
                for el in child.named_children(&mut el_cursor) {
                    match el.kind() {
                        "redirection" => {
                            handle_powershell_redirection(el, src, cwd, vars, out);
                            let mut inner_cwd = cwd.clone();
                            let mut inner_vars = vars.clone();
                            walk_powershell(
                                el,
                                src,
                                depth + 1,
                                nested_depth,
                                &mut inner_cwd,
                                &mut inner_vars,
                                env,
                                out,
                            );
                        }
                        "command_argument_sep" => {}
                        _ => {
                            let raw = node_text(el, src).trim().to_owned();
                            if !raw.is_empty() {
                                let word = extract_ps_word(&raw, vars);
                                if let Some(last_raw) = raw_words.last_mut()
                                    && last_raw.starts_with("--")
                                    && el.start_byte() > last_raw.len()
                                    && src.as_bytes().get(el.start_byte() - 1) == Some(&b'=')
                                    && src.as_bytes().get(el.start_byte() - 1 - last_raw.len()..el.start_byte() - 1)
                                        == Some(last_raw.as_bytes())
                                {
                                    last_raw.push('=');
                                    last_raw.push_str(&raw);
                                    if let Some(last_word) = words.last_mut() {
                                        last_word.push('=');
                                        last_word.push_str(&word);
                                    }
                                } else {
                                    words.push(word);
                                    raw_words.push(raw);
                                }
                            }
                            let mut inner_cwd = cwd.clone();
                            let mut inner_vars = vars.clone();
                            walk_powershell(
                                el,
                                src,
                                depth + 1,
                                nested_depth,
                                &mut inner_cwd,
                                &mut inner_vars,
                                env,
                                out,
                            );
                        }
                    }
                }
            }
            "redirection" => {
                handle_powershell_redirection(child, src, cwd, vars, out);
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
            _ => {
                let mut inner_cwd = cwd.clone();
                let mut inner_vars = vars.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, &mut inner_vars, env, out);
            }
        }
    }

    if has_call_op && !name_ok {
        set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
    }

    if words.is_empty() {
        return;
    }

    let cmd_cwd = cwd.clone();
    inspect_ps_command_and_wrappers(&words, &raw_words, &cmd_cwd, nested_depth, 0, env, out);
    update_cwd_powershell(&words, &raw_words, cwd, env);
    out.commands.push(AnalyzedCommand { words, raw_words, cwd: cmd_cwd });
}

fn inspect_ps_command_and_wrappers(
    words: &[String],
    raw_words: &[String],
    cwd: &CwdState,
    nested_depth: usize,
    wrapper_depth: usize,
    env: &EnvView,
    out: &mut ScriptAnalysis,
) {
    if words.is_empty() {
        return;
    }
    if wrapper_depth > MAX_WRAPPER_DEPTH {
        set_unanalyzable(out, "Cannot analyze script: too many nested command wrappers.");
        return;
    }
    let base = ps_basename(&words[0]);
    match base.as_str() {
        "invoke-expression" | "iex" => {
            set_unanalyzable(out, "Cannot analyze script: uses Invoke-Expression (iex).");
            return;
        }
        "set-alias" | "sal" | "new-alias" | "nal" => {
            set_unanalyzable(out, "Cannot analyze script: defines a shell alias.");
            return;
        }
        "using" => {
            set_unanalyzable(out, "Cannot analyze script: uses a PowerShell using directive.");
            return;
        }
        "invoke-command" | "icm" => {
            let has_remote = words[1..].iter().any(|w| {
                let l = w.to_ascii_lowercase();
                l.starts_with("-comp") || l.starts_with("-sess") || l.starts_with("-host") || l.starts_with("-uri")
            });
            let has_literal_block = raw_words[1..].iter().any(|w| w.trim_start().starts_with('{'));
            if has_remote || !has_literal_block {
                set_unanalyzable(out, "Cannot analyze script: uses dynamic Invoke-Command.");
            }
            return;
        }
        "powershell" | "pwsh" => {
            let mut i = 1;
            while i < words.len() {
                let l = words[i].to_ascii_lowercase();
                if l == "-enc" || l == "-ec" || l == "-e" || l.starts_with("-encoded") {
                    set_unanalyzable(out, "Cannot analyze script: uses an encoded PowerShell command.");
                    return;
                }
                if l == "-c" || l == "-command" || l == "/command" {
                    if let (Some(inner), Some(inner_raw)) = (words.get(i + 1), raw_words.get(i + 1)) {
                        if inner == "-" {
                            // Stdin command is handled at pipeline level.
                            return;
                        }
                        if is_ps_raw_literal(inner_raw) {
                            let nested = analyze_inner(Shell::PowerShell, inner, nested_depth + 1, cwd.clone(), env);
                            merge_analysis(out, nested);
                        } else {
                            set_unanalyzable(out, "Cannot analyze script: runs a dynamic PowerShell string.");
                        }
                    }
                    return;
                }
                i += 1;
            }
            return;
        }
        "start-process" | "start" | "saps" => {
            if let Some((iw, ir)) = unwrap_start_process(words, raw_words)
                && !iw.is_empty()
            {
                if is_dynamic_unwrapped_head(&iw[0], ir.first().map(String::as_str).unwrap_or("")) {
                    set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
                } else {
                    inspect_ps_command_and_wrappers(&iw, &ir, cwd, nested_depth, wrapper_depth + 1, env, out);
                    out.commands.push(AnalyzedCommand { words: iw, raw_words: ir, cwd: cwd.clone() });
                }
            }
            return;
        }
        _ => {}
    }

    // Also unwrap POSIX-style wrappers (`find -exec`, `xargs`, `env`, `sudo`, `timeout`, `nohup`)
    // when invoked from PowerShell.
    for (iw, ir) in unwrap_bash_command(words, raw_words) {
        if iw.is_empty() {
            continue;
        }
        if is_dynamic_unwrapped_head(&iw[0], ir.first().map(String::as_str).unwrap_or("")) {
            set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
            continue;
        }
        inspect_ps_command_and_wrappers(&iw, &ir, cwd, nested_depth, wrapper_depth + 1, env, out);
        out.commands.push(AnalyzedCommand { words: iw, raw_words: ir, cwd: cwd.clone() });
    }
}

fn unwrap_start_process(words: &[String], raw_words: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    let mut file_path: Option<(String, String)> = None;
    let mut arg_list: Vec<(String, String)> = Vec::new();
    let mut i = 1;
    let raw_at = |idx: usize| raw_words.get(idx).cloned().unwrap_or_else(|| words[idx].clone());

    while i < words.len() {
        let w = &words[i];
        let l = w.to_ascii_lowercase();
        if matches!(l.as_str(), "-filepath" | "-fp") && i + 1 < words.len() {
            file_path = Some((words[i + 1].clone(), raw_at(i + 1)));
            i += 2;
            continue;
        } else if matches!(l.as_str(), "-argumentlist" | "-args") && i + 1 < words.len() {
            arg_list.extend(split_ps_arg_list(&words[i + 1], &raw_at(i + 1)));
            i += 2;
            continue;
        } else if w.starts_with('-') {
            // Skip known value-bearing Start-Process flags; switches take 0 args.
            if matches!(
                l.as_str(),
                "-workingdirectory"
                    | "-verb"
                    | "-windowstyle"
                    | "-redirectstandardinput"
                    | "-redirectstandardoutput"
                    | "-redirectstandarderror"
                    | "-credential"
                    | "-environment"
            ) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        } else if file_path.is_none() {
            file_path = Some((w.clone(), raw_at(i)));
        } else {
            arg_list.extend(split_ps_arg_list(w, &raw_at(i)));
        }
        i += 1;
    }

    let (exe, exe_raw) = file_path?;
    let mut out_w = vec![exe];
    let mut out_r = vec![exe_raw];
    for (aw, ar) in arg_list {
        out_w.push(aw);
        out_r.push(ar);
    }
    Some((out_w, out_r))
}

fn split_ps_arg_list(word: &str, raw: &str) -> Vec<(String, String)> {
    // Handle comma-separated PowerShell array literals like `'-rf','build'` or `'-Command','Remove-Item -Force x'`.
    if raw.contains(',') && (raw.contains('\'') || raw.contains('"')) {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for ch in raw.chars() {
            match quote {
                Some(q) if ch == q => {
                    cur.push(ch);
                    quote = None;
                }
                Some(_) => cur.push(ch),
                None if ch == '\'' || ch == '"' => {
                    quote = Some(ch);
                    cur.push(ch);
                }
                None if ch == ',' => {
                    let piece = cur.trim();
                    if !piece.is_empty() {
                        out.push((unquote_ps_word(piece), piece.to_owned()));
                    }
                    cur.clear();
                }
                None => cur.push(ch),
            }
        }
        let piece = cur.trim();
        if !piece.is_empty() {
            out.push((unquote_ps_word(piece), piece.to_owned()));
        }
        if !out.is_empty() {
            return out;
        }
    }
    // Single string passed to `-ArgumentList "-rf build"` -> split with shlex if possible.
    if let Some(parts) = shlex::split(word)
        && parts.len() > 1
    {
        return parts.into_iter().map(|p| (p.clone(), p)).collect();
    }
    vec![(word.to_owned(), raw.to_owned())]
}

fn is_ps_raw_literal(raw: &str) -> bool {
    let t = raw.trim();
    if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        return true;
    }
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        let inner = &t[1..t.len() - 1];
        return !inner.contains('$') && !inner.contains('`');
    }
    !t.contains('$') && !t.contains('`')
}

fn extract_ps_literal_command_name(node: Node<'_>, src: &str) -> Option<String> {
    if contains_kind(
        node,
        &["variable", "sub_expression", "array_expression", "script_block_expression", "member_access"],
    ) {
        return None;
    }
    let raw = node_text(node, src).trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return Some(raw[1..raw.len() - 1].replace("''", "'"));
    }
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        if inner.contains('$') || inner.contains('`') {
            return None;
        }
        return Some(inner.to_owned());
    }
    if raw.contains(['$', '`', '(', ')', '{', '}']) {
        return None;
    }
    Some(raw.to_owned())
}

fn extract_ps_word(raw: &str, vars: &VarMap) -> String {
    let t = raw.trim();
    if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        return t[1..t.len() - 1].replace("''", "'");
    }
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        return subst_ps_vars_best_effort(&t[1..t.len() - 1], vars);
    }
    subst_ps_vars_best_effort(t, vars)
}

fn unquote_ps_word(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        return t[1..t.len() - 1].replace("''", "'");
    }
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        return t[1..t.len() - 1].to_owned();
    }
    t.to_owned()
}

fn handle_powershell_redirection(node: Node<'_>, src: &str, cwd: &CwdState, vars: &VarMap, out: &mut ScriptAnalysis) {
    let mut is_merge = false;
    let mut file_node: Option<Node<'_>> = None;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "merging_redirection_operator" => {
                is_merge = true;
            }
            "redirected_file_name" => {
                file_node = Some(child);
            }
            _ => {}
        }
    }
    if is_merge {
        out.write_redirects.push(RedirectTarget::Discard);
        return;
    }
    let Some(file_node) = file_node else {
        let raw = node_text(node, src).trim();
        if raw.contains(">&") {
            out.write_redirects.push(RedirectTarget::Discard);
        } else {
            out.write_redirects.push(RedirectTarget::Dynamic(raw.to_owned()));
        }
        return;
    };
    let text = extract_ps_word(node_text(file_node, src), vars);
    let lower = text.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "$null" | "nul" | "nul:" | "/dev/null") {
        out.write_redirects.push(RedirectTarget::Discard);
    } else {
        out.write_redirects.push(RedirectTarget::Path { text: text.trim().to_owned(), cwd: cwd.clone() });
    }
}

fn update_cwd_powershell(words: &[String], raw_words: &[String], cwd: &mut CwdState, env: &EnvView) {
    let cmd = ps_basename(&words[0]);
    if matches!(cmd.as_str(), "pop-location" | "popd") {
        *cwd = CwdState::Unknown;
        return;
    }
    if !matches!(cmd.as_str(), "cd" | "chdir" | "set-location" | "sl" | "push-location" | "pushd") {
        return;
    }
    let mut idx = 1;
    let mut target: Option<&str> = None;
    let mut raw_target: Option<&str> = None;
    while idx < words.len() {
        let w = &words[idx];
        let l = w.to_ascii_lowercase();
        if matches!(l.as_str(), "-path" | "-literalpath" | "-lp") {
            target = words.get(idx + 1).map(String::as_str);
            raw_target = raw_words.get(idx + 1).map(String::as_str);
            break;
        }
        if l.starts_with("-path:") || l.starts_with("-literalpath:") {
            target = w.split_once(':').map(|(_, v)| v);
            raw_target = target;
            break;
        }
        if w.starts_with('-') {
            idx += 1;
            continue;
        }
        target = Some(w.as_str());
        raw_target = raw_words.get(idx).map(String::as_str);
        break;
    }
    let target = target.unwrap_or("~");
    let raw = raw_target.unwrap_or(target);
    if target == "-" || raw.contains("$(") {
        *cwd = CwdState::Unknown;
        return;
    }
    advance_cwd(cwd, target, Shell::PowerShell, env);
}

fn ps_basename(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    name
}

// ---------------------------------------------------------------------------
// Shared AST & identifier helpers
// ---------------------------------------------------------------------------

fn set_unanalyzable(out: &mut ScriptAnalysis, msg: &str) {
    if out.unanalyzable.is_none() {
        out.unanalyzable = Some(msg.to_owned());
    }
}

fn merge_analysis(dst: &mut ScriptAnalysis, src: ScriptAnalysis) {
    if dst.dangerous.is_none() {
        dst.dangerous = src.dangerous;
    }
    if dst.unanalyzable.is_none() {
        dst.unanalyzable = src.unanalyzable;
    }
    dst.commands.extend(src.commands);
    dst.write_redirects.extend(src.write_redirects);
    dst.read_redirects.extend(src.read_redirects);
}

fn node_text<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn contains_kind(root: Node<'_>, kinds: &[&str]) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if kinds.contains(&node.kind()) {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn find_first_kind<'tree>(root: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == kind {
            return Some(node);
        }
        for i in (0..node.named_child_count()).rev() {
            if let Some(child) = node.named_child(i) {
                stack.push(child);
            }
        }
    }
    None
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_ident_start(b[0]) && b[1..].iter().copied().all(is_ident_char)
}
