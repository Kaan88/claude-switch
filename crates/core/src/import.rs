//! Importing a session from elsewhere (docs/LINUX-PORT.md, "Import a session from elsewhere"): a
//! Claude folder copied from another machine or user is listed with the same scan as the main
//! window, and each picked session is compacted into a handover note whose old paths are moved to
//! their new form. Everything here only reads the picked folder; nothing is ever written there.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::{Account, Config, Roots, Session};

/// One old path prefix and what it is called on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub old: String,
    pub new: String,
}

/// The `.claude` folder of a picked folder: the folder itself when it holds `projects`, its
/// parent when it is a `projects` folder.
pub fn claude_dir(picked: &Path) -> Option<PathBuf> {
    if picked.join("projects").is_dir() {
        return Some(picked.to_path_buf());
    }
    let is_projects = picked.file_name().is_some_and(|n| n.eq_ignore_ascii_case("projects"));
    (is_projects && picked.is_dir()).then(|| picked.parent().map(Path::to_path_buf)).flatten()
}

/// The sessions of the picked Claude folder, newest first, read by the main window's scan with
/// that folder as the only account's root (its desktop records are not read).
pub fn scan_folder(picked: &Path, config: &Config) -> Result<Vec<Session>, String> {
    let dir = claude_dir(picked).ok_or("That folder is not a Claude folder: it has no projects folder.")?;
    let mut config = config.clone();
    let mut account = config.accounts.first().cloned().unwrap_or_else(|| Account {
        slug: "import".into(),
        name: "Import".into(),
        color: [0, 0, 0],
        primary: false,
        cli_dir: PathBuf::new(),
        desktop_dir: PathBuf::new(),
    });
    account.cli_dir = dir.clone();
    // No desktop data: a folder that does not exist under the picked one is never created.
    account.desktop_dir = dir.join("projects").join("\u{0}none");
    config.accounts = vec![account];
    let roots = Roots { home: dir.clone(), appdata: dir };
    Ok(crate::sessions::scan_without_owners(&roots, &config))
}

/// The folder the transcript ran in: the `cwd` most of its records name (the first seen wins a
/// tie). Reads the whole file, line by line.
pub fn old_folder(file: &Path) -> Option<String> {
    let reader = BufReader::new(std::fs::File::open(file).ok()?);
    let mut counts: HashMap<String, (usize, usize)> = HashMap::new();
    for (n, line) in reader.split(b'\n').map_while(Result::ok).enumerate() {
        let Some(cwd) = cwd_of(&line) else { continue };
        counts.entry(cwd).or_insert((0, n)).0 += 1;
    }
    counts.into_iter().max_by(|a, b| a.1.0.cmp(&b.1.0).then(b.1.1.cmp(&a.1.1))).map(|(cwd, _)| cwd)
}

/// The record's `cwd`, read without parsing the whole line.
fn cwd_of(line: &[u8]) -> Option<String> {
    const KEY: &[u8] = b"\"cwd\":";
    let at = line.windows(KEY.len()).position(|w| w == KEY)? + KEY.len();
    let rest = &line[at..];
    let start = rest.iter().position(|b| !b.is_ascii_whitespace())?;
    let rest = &rest[start..];
    if rest.first() != Some(&b'"') {
        return None;
    }
    let mut end = 1;
    while end < rest.len() {
        match rest[end] {
            b'\\' => end += 2,
            b'"' => break,
            _ => end += 1,
        }
    }
    let value: String = serde_json::from_slice(rest.get(..=end)?).ok()?;
    (!value.is_empty()).then_some(value)
}

/// A Windows path (`C:\...`, `C:/...` or `\\server\...`).
pub fn is_windows_path(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || path.starts_with("\\\\")
}

/// The home folder `path` lies in, without a trailing separator: `C:\Users\<name>`,
/// `/home/<name>`, `/Users/<name>` or `/root`.
pub fn home_of(path: &str) -> Option<String> {
    let windows = is_windows_path(path);
    let parts: Vec<&str> = path.split(if windows { ['\\', '/'] } else { ['/', '/'] }).collect();
    if windows {
        let ok = parts.len() >= 3 && parts[1].eq_ignore_ascii_case("users") && !parts[2].is_empty();
        return ok.then(|| parts[..3].join("\\"));
    }
    match parts.as_slice() {
        ["", "root", ..] => Some("/root".into()),
        ["", top @ ("home" | "Users"), name, ..] if !name.is_empty() => Some(format!("/{top}/{name}")),
        _ => None,
    }
}

/// What the import dialog offers for one old folder: the home pair (old home → `this_home`), and
/// the new folder (the old one moved by that pair, when it exists here; else `this_home`).
pub fn suggest(old_folder: &str, this_home: &Path) -> (Option<Pair>, PathBuf) {
    let home = home_of(old_folder).map(|old| Pair { old, new: this_home.to_string_lossy().into_owned() });
    let moved = home.as_ref().map(|pair| PathBuf::from(rewrite_paths(old_folder, std::slice::from_ref(pair))));
    let folder = moved.filter(|p| p.is_dir()).unwrap_or_else(|| this_home.to_path_buf());
    (home, folder)
}

/// Said to the compact: the pairs, and that every path is to be written in its new form.
pub fn prompt_note(pairs: &[Pair], target_windows: bool) -> String {
    let moves: Vec<String> = pairs.iter().map(|p| format!("`{}` is now `{}`", p.old, p.new)).collect();
    let sep = if target_windows { "`\\`" } else { "`/`" };
    format!(
        "This session was imported from another machine, so its paths have moved: {}. Write every path in the handover in its new form, with {sep} separators.",
        moves.join("; ")
    )
}

/// Whether `c` ends a path written in prose (a separator does not).
fn ends_path(c: char) -> bool {
    c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ')' | ']' | '>' | '<' | '|' | '*' | '?' | ',' | ';')
}

/// The length of `old` at the start of `text`, compared as `old`'s system does (Windows: any
/// case, either separator), when it ends there on a path boundary.
fn prefix_len(text: &str, old: &str) -> Option<usize> {
    let windows = is_windows_path(old);
    let old = old.trim_end_matches(['\\', '/']);
    let mut t = text.char_indices();
    for oc in old.chars() {
        let (_, tc) = t.next()?;
        let same = if windows {
            let sep = |c| c == '\\' || c == '/';
            (sep(oc) && sep(tc)) || oc.to_lowercase().eq(tc.to_lowercase())
        } else {
            oc == tc
        };
        if !same {
            return None;
        }
    }
    // `old` matched up to here; what follows must end the folder's name.
    let consumed = t.next().map_or(text.len(), |(i, _)| i);
    let rest = &text[consumed..];
    let mut next = rest.chars();
    let ok = match next.next() {
        None => true,
        Some('\\' | '/') => true,
        Some('.') => !next.next().is_some_and(|c| c.is_alphanumeric()),
        Some(c) => !(c.is_alphanumeric() || c == '_' || c == '-'),
    };
    ok.then_some(consumed)
}

/// `text` with every path under an old prefix moved to its new one, the longest prefix first;
/// the rest of each moved path takes the new prefix's separator.
pub fn rewrite_paths(text: &str, pairs: &[Pair]) -> String {
    let mut pairs: Vec<&Pair> = pairs.iter().filter(|p| !p.old.trim_end_matches(['\\', '/']).is_empty()).collect();
    pairs.sort_by_key(|p| std::cmp::Reverse(p.old.trim_end_matches(['\\', '/']).chars().count()));
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut boundary = true;
    while i < text.len() {
        let rest = &text[i..];
        let hit = if boundary { pairs.iter().find_map(|p| prefix_len(rest, &p.old).map(|n| (*p, n))) } else { None };
        // A path already in a new form that lies under an old prefix (the new folder inside the
        // old one) is left alone: its longer new prefix is what it names.
        let new_form = hit.is_some_and(|(_, n)| pairs.iter().any(|p| prefix_len(rest, &p.new).is_some_and(|m| m > n)));
        if let Some((pair, n)) = hit.filter(|_| !new_form) {
            let new = pair.new.trim_end_matches(['\\', '/']);
            let sep = if is_windows_path(new) { '\\' } else { '/' };
            out.push_str(new);
            i += n;
            // The rest of the path, its separators in the new form.
            for c in text[i..].chars() {
                if ends_path(c) {
                    break;
                }
                out.push(if c == '\\' || c == '/' { sep } else { c });
                i += c.len_utf8();
            }
            boundary = false;
            continue;
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
        boundary = !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '\\' || c == '/' || c == ':');
    }
    out
}

/// Whether `note` still names a path of the old machine no pair covered: a drive path on a Unix
/// target, a Unix home or system path on a Windows one, or a path under the old users' folder
/// that is not the new home.
fn foreign_left(
    note: &str,
    source_windows: bool,
    target_windows: bool,
    old_home: Option<&str>,
    new_home: &str,
) -> bool {
    let tokens = note.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | '[' | '<'));
    let users_root = old_home.and_then(|h| h.rfind(['\\', '/']).map(|at| &h[..=at]));
    tokens.filter(|t| !t.is_empty()).any(|t| {
        if source_windows && !target_windows {
            let b = t.as_bytes();
            return b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
        }
        if !source_windows && target_windows {
            return ["/home/", "/Users/", "/root/", "/mnt/", "/tmp/", "/opt/", "/usr/", "/var/", "/etc/"]
                .iter()
                .any(|p| t.starts_with(p));
        }
        let Some(root) = users_root else { return false };
        let lower = |s: &str| if source_windows { s.to_lowercase().replace('/', "\\") } else { s.to_owned() };
        let (t, root, home) = (lower(t), lower(root), lower(new_home));
        t.starts_with(&root) && !t.starts_with(home.trim_end_matches(['\\', '/']))
    })
}

/// The system an old path came from, as the note's first line names it.
fn system_name(path: &str) -> &'static str {
    if is_windows_path(path) {
        "Windows"
    } else if path.starts_with("/Users/") {
        "macOS"
    } else {
        "Linux"
    }
}

/// The handover note with its old paths moved (`rewrite_paths`). When an old path no pair covers
/// is left, one line at the top names the folder's move and says other old paths may not exist.
/// `pairs[0]` is the project folder's pair; the home pair, if any, follows.
pub fn check_note(note: &str, pairs: &[Pair], target_windows: bool) -> String {
    let moved = rewrite_paths(note, pairs);
    let Some(folder) = pairs.first() else { return moved };
    let source_windows = is_windows_path(&folder.old);
    let old_home = home_of(&folder.old);
    let new_home = pairs.get(1).map_or(folder.new.as_str(), |p| p.new.as_str());
    if !foreign_left(&moved, source_windows, target_windows, old_home.as_deref(), new_home) {
        return moved;
    }
    let from = system_name(&folder.old);
    let same = source_windows == target_windows;
    let source = if same { format!("another {from} account") } else { from.to_owned() };
    format!(
        "Imported from {source}: `{}` is now `{}`; other {from} paths may not exist here.\n\n{moved}",
        folder.old, folder.new
    )
}

#[cfg(test)]
#[path = "import/tests.rs"]
mod tests;
