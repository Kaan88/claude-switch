//! Broad tree-sitter script analysis for Bash and PowerShell.
//!
//! Used by broad folder grants (`all_tools` and `shell`) to take apart scripts containing
//! redirections, variables, loops, pipelines, substitutions, and heredocs/here-strings, while
//! failing closed on unanalyzable constructs (malformed syntax, `eval`, `iex`, dynamic command
//! names) and finding dangerous commands anywhere in the syntax tree.
//!
//! What counts as unanalyzable follows OpenCode's shell scanner (`packages/core/src/shell/scan.ts`,
//! commit `313e864b`, MIT License, Copyright (c) 2025 Anomaly Innovations).

use tree_sitter::{Node, Parser};

use super::Shell;
use super::codex::bash::try_parse_shell;
use super::codex::is_dangerous_command::{
    DangerousCommandPlatform, dangerous_command_match_for_platform, dangerous_powershell_words_match,
};

const MAX_SCRIPT_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 48;
const MAX_NESTED_SHELL_DEPTH: usize = 4;

/// Effective directory hint tracked across linear `cd` / `Set-Location` commands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CwdHint {
    /// Still at the tool's original `cwd`.
    #[default]
    Original,
    /// Changed to a statically known path (relative to original `cwd` or absolute).
    Known(Vec<String>),
    /// Changed to a dynamic or unknown directory (`cd $var`, `cd -`, `popd`, etc.).
    Unknown,
}

/// One command extracted from a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedCommand {
    /// Lowered/unquoted words (best-effort for matching command names, flags, and paths).
    pub words: Vec<String>,
    /// Raw source text of each word as written in the script.
    pub raw_words: Vec<String>,
    /// Directory hint active where this command appears.
    pub cwd_hint: CwdHint,
}

/// A file redirection target found in a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectTarget {
    /// Discards output or duplicates a file descriptor (`/dev/null`, `$null`, `NUL`, `2>&1`).
    Discard,
    /// A statically extracted path token (may still contain `~` or known env vars).
    Path { text: String, cwd_hint: CwdHint },
    /// A redirection target whose path could not be determined statically.
    Dynamic(String),
}

/// Result of analyzing a shell script with tree-sitter.
#[derive(Debug, Clone, Default)]
pub struct ScriptAnalysis {
    /// If `Some`, the script cannot be analyzed safely and must ask.
    pub unanalyzable: Option<String>,
    /// If `Some`, a command on Codex's dangerous list was found anywhere in the script.
    pub dangerous: Option<String>,
    /// Every command found anywhere in the script (including nested blocks and substitutions).
    pub commands: Vec<AnalyzedCommand>,
    /// Output redirections (`>`, `>>`, `>|`, `&>`, `2>`, `*>`, `<>`).
    pub write_redirects: Vec<RedirectTarget>,
    /// Input redirections (`<`, `<>`).
    pub read_redirects: Vec<RedirectTarget>,
}

/// Analyzes `script` for `shell`, extracting every command and redirection and checking for
/// Codex dangerous commands and unanalyzable constructs.
pub fn analyze(shell: Shell, script: &str) -> ScriptAnalysis {
    analyze_inner(shell, script, 0)
}

fn analyze_inner(shell: Shell, script: &str, nested_depth: usize) -> ScriptAnalysis {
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

    match shell {
        Shell::Bash => analyze_bash(script, nested_depth, &mut out),
        Shell::PowerShell => analyze_powershell(script, nested_depth, &mut out),
    }

    // Run Codex's dangerous-command check on every extracted command.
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

fn analyze_bash(script: &str, nested_depth: usize, out: &mut ScriptAnalysis) {
    let Some(tree) = try_parse_shell(script) else {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    };
    let root = tree.root_node();
    if root.has_error() || has_error_or_missing(root) {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    }

    let mut cwd_hint = CwdHint::Original;
    walk_bash(root, script, 0, nested_depth, &mut cwd_hint, out);
}

fn walk_bash(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd_hint: &mut CwdHint,
    out: &mut ScriptAnalysis,
) {
    if depth > MAX_DEPTH {
        set_unanalyzable(out, "Cannot analyze script: nesting is too deep.");
        return;
    }

    match node.kind() {
        "subshell" | "command_substitution" | "process_substitution" | "pipeline" => {
            // Directory changes inside a subshell, substitution, or pipeline stay local to it.
            let mut inner_cwd = cwd_hint.clone();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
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
            let before = cwd_hint.clone();
            let mut cursor = node.walk();
            let mut changed = false;
            for child in node.named_children(&mut cursor) {
                let mut branch_cwd = before.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut branch_cwd, out);
                if branch_cwd != before {
                    changed = true;
                }
            }
            // A function definition does not execute `cd` immediately at definition time.
            if changed && node.kind() != "function_definition" {
                *cwd_hint = CwdHint::Unknown;
            }
            return;
        }
        "file_redirect" => {
            handle_bash_file_redirect(node, src, cwd_hint, out);
            // Still walk children in case a redirection destination contains `$(...)`.
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            return;
        }
        "command" => {
            handle_bash_command(node, src, depth, nested_depth, cwd_hint, out);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_bash(child, src, depth + 1, nested_depth, cwd_hint, out);
    }
}

fn handle_bash_command(
    cmd: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd_hint: &mut CwdHint,
    out: &mut ScriptAnalysis,
) {
    let mut words = Vec::new();
    let mut raw_words = Vec::new();
    let mut has_command_name = false;

    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "variable_assignment" | "variable_assignments" => {
                // Walk assignment values for any nested `$(...)`.
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            "file_redirect" => {
                handle_bash_file_redirect(child, src, cwd_hint, out);
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            "heredoc_redirect" | "herestring_redirect" => {
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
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
                // Also walk inside `command_name` in case it hides `$(rm -rf /)`.
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            _ => {
                if has_command_name {
                    let raw = node_text(child, src).to_owned();
                    let word = extract_bash_word(child, src);
                    words.push(word);
                    raw_words.push(raw);
                }
                // Walk arguments for nested `$(...)`, `<(...)`, etc.
                let mut inner_cwd = cwd_hint.clone();
                walk_bash(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
        }
    }

    if words.is_empty() {
        return;
    }

    // Check dynamic execution builtins (`eval`, `alias x=y`, wrapped `eval`).
    check_bash_dynamic_execution(&words, &raw_words, nested_depth, out);

    // Track `cd` / `pushd` / `popd` for subsequent redirection resolution.
    update_cwd_hint_bash(&words, &raw_words, cwd_hint);

    out.commands.push(AnalyzedCommand { words, raw_words, cwd_hint: cwd_hint.clone() });
}

fn check_bash_dynamic_execution(words: &[String], raw_words: &[String], nested_depth: usize, out: &mut ScriptAnalysis) {
    let mut idx = 0;
    while idx < words.len() {
        let base = bash_basename(&words[idx]);
        match base.as_str() {
            "builtin" | "command" | "exec" | "nohup" | "time" | "sudo" | "doas" | "nice" => {
                idx += 1;
                while idx < words.len() && words[idx].starts_with('-') {
                    if words[idx] == "--" {
                        idx += 1;
                        break;
                    }
                    idx += 1;
                }
            }
            "env" => {
                idx += 1;
                while idx < words.len() {
                    let w = &words[idx];
                    if w == "--" {
                        idx += 1;
                        break;
                    }
                    if w.starts_with('-') || w.contains('=') {
                        idx += 1;
                        continue;
                    }
                    break;
                }
            }
            _ => break,
        }
    }

    let Some(cmd) = words.get(idx) else { return };
    let base = bash_basename(cmd);
    if base == "eval" {
        set_unanalyzable(out, "Cannot analyze script: uses eval.");
        return;
    }
    if base == "alias" && words[idx + 1..].iter().any(|w| w.contains('=')) {
        set_unanalyzable(out, "Cannot analyze script: defines a shell alias.");
        return;
    }
    // Nested `bash -c ...` / `sh -c ...` / `zsh -c ...`: analyze literal body, ask if dynamic.
    if matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash")
        && let Some((flag_idx, _)) =
            words[idx + 1..].iter().enumerate().find(|(_, w)| matches!(w.as_str(), "-c" | "-lc" | "-ic"))
    {
        let script_idx = idx + 1 + flag_idx + 1;
        if let (Some(inner_script), Some(inner_raw)) = (words.get(script_idx), raw_words.get(script_idx)) {
            if is_bash_raw_literal(inner_raw) {
                let nested = analyze_inner(Shell::Bash, inner_script, nested_depth + 1);
                merge_analysis(out, nested);
            } else {
                set_unanalyzable(out, "Cannot analyze script: runs a dynamic shell string.");
            }
        }
    }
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
            // Reject globs, escapes, or expansion characters in a command name.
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

fn extract_bash_word(node: Node<'_>, src: &str) -> String {
    match node.kind() {
        "raw_string" => {
            let text = node_text(node, src);
            text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).unwrap_or(text).to_owned()
        }
        "string" => {
            let text = node_text(node, src);
            text.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(text).to_owned()
        }
        "concatenation" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                out.push_str(&extract_bash_word(part, src));
            }
            if out.is_empty() { node_text(node, src).to_owned() } else { out }
        }
        _ => node_text(node, src).to_owned(),
    }
}

fn handle_bash_file_redirect(node: Node<'_>, src: &str, cwd_hint: &CwdHint, out: &mut ScriptAnalysis) {
    // Identify the operator token among unnamed children.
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

    let dest = node.child_by_field_name("destination");
    let Some(dest) = dest else {
        // e.g. `2>&1` may not have a file destination or may have a descriptor.
        return;
    };

    // File descriptor duplication (`2>&1`, `1>&2`, `>&-`, `<&0`) is not a file path.
    if matches!(op.as_str(), ">&" | "<&") {
        let dest_text = node_text(dest, src).trim();
        if dest_text == "-" || dest_text.chars().all(|c| c.is_ascii_digit()) {
            out.write_redirects.push(RedirectTarget::Discard);
            return;
        }
    }

    let target = bash_redirect_target(dest, src, cwd_hint);
    match op.as_str() {
        "<" | "<&" => out.read_redirects.push(target),
        "<>" => {
            out.read_redirects.push(target.clone());
            out.write_redirects.push(target);
        }
        _ => out.write_redirects.push(target),
    }
}

fn bash_redirect_target(dest: Node<'_>, src: &str, cwd_hint: &CwdHint) -> RedirectTarget {
    if contains_kind(dest, &["command_substitution", "process_substitution", "arithmetic_expansion"]) {
        return RedirectTarget::Dynamic(node_text(dest, src).to_owned());
    }
    let text = extract_bash_word(dest, src);
    let trimmed = text.trim();
    if trimmed == "/dev/null" || trimmed.eq_ignore_ascii_case("NUL") {
        return RedirectTarget::Discard;
    }
    RedirectTarget::Path { text: trimmed.to_owned(), cwd_hint: cwd_hint.clone() }
}

fn update_cwd_hint_bash(words: &[String], raw_words: &[String], cwd_hint: &mut CwdHint) {
    let cmd = bash_basename(&words[0]);
    if cmd == "popd" {
        *cwd_hint = CwdHint::Unknown;
        return;
    }
    if cmd != "cd" && cmd != "pushd" {
        return;
    }
    // Find first non-option argument (skipping `-L`, `-P`, `--`).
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
    let Some(target) = words.get(arg_idx) else {
        // Bare `cd` goes to `$HOME`.
        *cwd_hint = CwdHint::Known(vec!["~".to_owned()]);
        return;
    };
    let raw = raw_words.get(arg_idx).map(String::as_str).unwrap_or(target.as_str());
    if target == "-" || raw.contains("$(") || raw.contains('`') {
        *cwd_hint = CwdHint::Unknown;
        return;
    }
    match cwd_hint {
        CwdHint::Original => *cwd_hint = CwdHint::Known(vec![target.clone()]),
        CwdHint::Known(steps) => steps.push(target.clone()),
        CwdHint::Unknown => {
            if target.starts_with('/') || target.starts_with('~') {
                *cwd_hint = CwdHint::Known(vec![target.clone()]);
            }
        }
    }
}

fn bash_basename(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_owned()
}

// ---------------------------------------------------------------------------
// PowerShell analysis (tree-sitter-powershell)
// ---------------------------------------------------------------------------

fn analyze_powershell(script: &str, nested_depth: usize, out: &mut ScriptAnalysis) {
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
    if root.has_error() || has_error_or_missing(root) {
        out.unanalyzable = Some("Cannot analyze script: syntax error.".into());
        return;
    }
    if has_ps_requires_directive(root, script) {
        out.unanalyzable = Some("Cannot analyze script: uses #requires.".into());
        return;
    }

    let mut cwd_hint = CwdHint::Original;
    walk_powershell(root, script, 0, nested_depth, &mut cwd_hint, out);
}

/// Masks a few harmless PowerShell syntax forms that `tree-sitter-powershell` v0.26.4 rejects
/// while preserving exact byte offsets into `script` (all text is still read from `script`):
/// - bare `--flag=value` tokens (`=` -> ` `)
/// - standalone `--` argument separator (`--` -> `-x`)
/// - all-stream merge redirection `*>&1` (`*` -> `2`)
/// - unquoted `$env:VAR\...` / `$VAR\...` path tokens (`$` / `:` -> `x`, and attached `"..."` segment)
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

        // Outside quotes/comments: check here-string header `@'` or `@"` followed by optional
        // horizontal whitespace and a newline.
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
        // All-stream merge redirect `*>&1` (tree-sitter-powershell supports `2>&1` but not `*>&1`).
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
            // If an unquoted variable-path token (e.g. `$env:LOCALAPPDATA\Google\Chrome\"User Data"`)
            // has a closed `"..."` segment attached directly to it on the same line, keep it part
            // of the same masked token in `parse_source`.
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
    // Bare comma-separated argument lists (e.g. `gh pr list --json number,title`):
    // tree-sitter-powershell rejects unquoted `a,b` in command arguments. Mask `,` to `_`
    // in `parse_source` while keeping exact byte offsets into `script`.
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

fn walk_powershell(
    node: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd_hint: &mut CwdHint,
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
            // Check for `[scriptblock]::Create(...)` / `CreateScriptBlock(...)` / dynamic `.Invoke(...)`
            let text_lc = node_text(node, src).to_ascii_lowercase();
            if text_lc.contains("createscriptblock")
                || (text_lc.contains("scriptblock") && text_lc.contains("::create"))
                || text_lc.contains("invokescript")
            {
                set_unanalyzable(out, "Cannot analyze script: builds and runs code dynamically.");
            }
        }
        "sub_expression" | "array_expression" | "script_block_expression" | "script_block" => {
            let mut inner_cwd = cwd_hint.clone();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            return;
        }
        "if_statement" | "foreach_statement" | "for_statement" | "while_statement" | "do_statement"
        | "switch_statement" | "try_statement" | "function_statement" => {
            let before = cwd_hint.clone();
            let mut changed = false;
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut branch_cwd = before.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut branch_cwd, out);
                if branch_cwd != before {
                    changed = true;
                }
            }
            if changed && node.kind() != "function_statement" {
                *cwd_hint = CwdHint::Unknown;
            }
            return;
        }
        "redirection" => {
            handle_powershell_redirection(node, src, cwd_hint, out);
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let mut inner_cwd = cwd_hint.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            return;
        }
        "command" => {
            handle_powershell_command(node, src, depth, nested_depth, cwd_hint, out);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_powershell(child, src, depth + 1, nested_depth, cwd_hint, out);
    }
}

fn handle_powershell_command(
    cmd: Node<'_>,
    src: &str,
    depth: usize,
    nested_depth: usize,
    cwd_hint: &mut CwdHint,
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
                // Walk inside the expression in case it contains a dangerous subexpression.
                let mut inner_cwd = cwd_hint.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            "command_elements" => {
                let mut el_cursor = child.walk();
                for el in child.named_children(&mut el_cursor) {
                    match el.kind() {
                        "redirection" => {
                            handle_powershell_redirection(el, src, cwd_hint, out);
                            let mut inner_cwd = cwd_hint.clone();
                            walk_powershell(el, src, depth + 1, nested_depth, &mut inner_cwd, out);
                        }
                        "command_argument_sep" => {}
                        _ => {
                            let raw = node_text(el, src).trim().to_owned();
                            if !raw.is_empty() {
                                let word = unquote_ps_word(&raw);
                                // If `mask_powershell_inline_equals` split `--flag=value` into two
                                // adjacent nodes separated by `=` in the original `src`, stitch them!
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
                            let mut inner_cwd = cwd_hint.clone();
                            walk_powershell(el, src, depth + 1, nested_depth, &mut inner_cwd, out);
                        }
                    }
                }
            }
            "redirection" => {
                handle_powershell_redirection(child, src, cwd_hint, out);
                let mut inner_cwd = cwd_hint.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
            _ => {
                let mut inner_cwd = cwd_hint.clone();
                walk_powershell(child, src, depth + 1, nested_depth, &mut inner_cwd, out);
            }
        }
    }

    if has_call_op && !name_ok {
        set_unanalyzable(out, "Cannot analyze script: command name comes from a variable or expression.");
    }

    if words.is_empty() {
        return;
    }

    check_powershell_dynamic_execution(&words, &raw_words, nested_depth, out);
    update_cwd_hint_powershell(&words, &raw_words, cwd_hint);
    out.commands.push(AnalyzedCommand { words, raw_words, cwd_hint: cwd_hint.clone() });
}

fn check_powershell_dynamic_execution(
    words: &[String],
    raw_words: &[String],
    nested_depth: usize,
    out: &mut ScriptAnalysis,
) {
    let base = ps_basename(&words[0]);
    match base.as_str() {
        "invoke-expression" | "iex" => {
            set_unanalyzable(out, "Cannot analyze script: uses Invoke-Expression (iex).");
        }
        "set-alias" | "sal" | "new-alias" | "nal" => {
            set_unanalyzable(out, "Cannot analyze script: defines a shell alias.");
        }
        "using" => {
            set_unanalyzable(out, "Cannot analyze script: uses a PowerShell using directive.");
        }
        "invoke-command" | "icm" => {
            // Allow only when there is no remote target and the scriptblock is inline `{ ... }`
            // (whose AST is already walked). Any variable scriptblock or remote host asks.
            let has_remote = words[1..].iter().any(|w| {
                let l = w.to_ascii_lowercase();
                l.starts_with("-comp") || l.starts_with("-sess") || l.starts_with("-host") || l.starts_with("-uri")
            });
            let has_literal_block = raw_words[1..].iter().any(|w| w.trim_start().starts_with('{'));
            if has_remote || !has_literal_block {
                set_unanalyzable(out, "Cannot analyze script: uses dynamic Invoke-Command.");
            }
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
                        if is_ps_raw_literal(inner_raw) {
                            let nested = analyze_inner(Shell::PowerShell, inner, nested_depth + 1);
                            merge_analysis(out, nested);
                        } else {
                            set_unanalyzable(out, "Cannot analyze script: runs a dynamic PowerShell string.");
                        }
                    }
                    return;
                }
                i += 1;
            }
        }
        _ => {}
    }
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
    // Reject any variable, subexpression, or dynamic expression in command name position.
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

fn handle_powershell_redirection(node: Node<'_>, src: &str, cwd_hint: &CwdHint, out: &mut ScriptAnalysis) {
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
        // Fallback: inspect raw redirection text.
        let raw = node_text(node, src).trim();
        if raw.contains(">&") {
            out.write_redirects.push(RedirectTarget::Discard);
        } else {
            out.write_redirects.push(RedirectTarget::Dynamic(raw.to_owned()));
        }
        return;
    };
    if contains_kind(file_node, &["sub_expression", "array_expression", "script_block_expression"]) {
        out.write_redirects.push(RedirectTarget::Dynamic(node_text(file_node, src).trim().to_owned()));
        return;
    }
    let text = unquote_ps_word(node_text(file_node, src));
    let lower = text.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "$null" | "nul" | "nul:" | "/dev/null") {
        out.write_redirects.push(RedirectTarget::Discard);
    } else {
        out.write_redirects.push(RedirectTarget::Path { text: text.trim().to_owned(), cwd_hint: cwd_hint.clone() });
    }
}

fn update_cwd_hint_powershell(words: &[String], raw_words: &[String], cwd_hint: &mut CwdHint) {
    let cmd = ps_basename(&words[0]);
    if matches!(cmd.as_str(), "pop-location" | "popd") {
        *cwd_hint = CwdHint::Unknown;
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
    let Some(target) = target else {
        *cwd_hint = CwdHint::Known(vec!["~".to_owned()]);
        return;
    };
    let raw = raw_target.unwrap_or(target);
    if target == "-" || raw.contains("$(") {
        *cwd_hint = CwdHint::Unknown;
        return;
    }
    match cwd_hint {
        CwdHint::Original => *cwd_hint = CwdHint::Known(vec![target.to_owned()]),
        CwdHint::Known(steps) => steps.push(target.to_owned()),
        CwdHint::Unknown => {
            if is_ps_abs_or_tilde(target) {
                *cwd_hint = CwdHint::Known(vec![target.to_owned()]);
            }
        }
    }
}

fn is_ps_abs_or_tilde(p: &str) -> bool {
    p.starts_with('~')
        || p.starts_with('/')
        || p.starts_with('\\')
        || matches!(p.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic())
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
// Shared AST helpers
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

fn has_error_or_missing(root: Node<'_>) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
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
