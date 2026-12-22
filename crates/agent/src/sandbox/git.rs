//! What Git outside the sandbox takes commands from, for the policies that keep it read-only:
//! `.git` with its hooks, config, pointers and index, the hooks folder and included config files
//! the repository's own config names, and the same for each submodule.
//!
//! The index counts too. A submodule entry in it makes the next `git status` outside run Git in
//! that folder, with the config found there, and `core.fsmonitor` in a config is a command.

use std::path::{Component, Path, PathBuf};

const MAX_TEXT: u64 = 1024 * 1024;
const MAX_INDEX: u64 = 256 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_CONFIGS: usize = 64;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Places {
    /// Each `.git` (folder or pointer file), whether it exists or not, and where pointers lead.
    pub git: Vec<PathBuf>,
    /// Hooks folders outside `.git`, whether they exist or not.
    pub hooks: Vec<PathBuf>,
    /// Config files outside `.git` that a config includes.
    pub config: Vec<PathBuf>,
}

/// The places of the repository or linked worktree at `root`, submodules included, and of the one
/// that `root` is a folder of. Some may lie outside `root`.
pub(crate) fn places(root: &Path) -> Places {
    places_with(root, &global_configs())
}

fn places_with(root: &Path, globals: &[PathBuf]) -> Places {
    let mut out = Places::default();
    collect(root, globals, 0, &mut out);
    if let Some(around) = root.ancestors().skip(1).find(|a| a.join(".git").symlink_metadata().is_ok()) {
        collect(around, globals, 0, &mut out);
    }
    out
}

/// The config files of the user and the system.
fn global_configs() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let mut out: Vec<PathBuf> = var("GIT_CONFIG_GLOBAL").into_iter().chain(var("GIT_CONFIG_SYSTEM")).collect();
    out.extend(home.iter().map(|h| h.join(".gitconfig")));
    out.extend(var("XDG_CONFIG_HOME").or_else(|| home.map(|h| h.join(".config"))).map(|c| c.join("git/config")));
    let system: &[&str] = if cfg!(windows) {
        &["C:/Program Files/Git/etc/gitconfig", "C:/ProgramData/Git/config"]
    } else {
        &["/etc/gitconfig", "/usr/local/etc/gitconfig", "/opt/homebrew/etc/gitconfig"]
    };
    out.extend(system.iter().map(PathBuf::from));
    out
}

fn add(list: &mut Vec<PathBuf>, path: PathBuf) -> bool {
    let new = !list.contains(&path);
    if new {
        list.push(path);
    }
    new
}

/// The folder a `.git` pointer file leads to, and the common one of a linked worktree.
pub(crate) fn pointed(entry: &Path) -> Vec<PathBuf> {
    let base = entry.parent().unwrap_or(entry);
    let Some(dir) = pointer(entry, "gitdir:").map(|p| join(base, &p)) else { return Vec::new() };
    let common = common_of(&dir);
    std::iter::once(dir).chain(common).collect()
}

/// The common folder that a repository's own folder names.
pub(crate) fn common_of(dir: &Path) -> Option<PathBuf> {
    pointer(&dir.join("commondir"), "").map(|p| join(dir, &p))
}

fn collect(root: &Path, globals: &[PathBuf], depth: usize, out: &mut Places) {
    let entry = root.join(".git");
    if !add(&mut out.git, entry.clone()) || depth >= MAX_DEPTH {
        return;
    }
    let (dir, common) = if entry.is_dir() {
        let common = common_of(&entry).unwrap_or_else(|| entry.clone());
        (entry, common)
    } else {
        let found = pointed(&entry);
        let Some(dir) = found.first() else { return };
        let common = found.last().unwrap_or(dir).clone();
        (dir.clone(), common)
    };
    add(&mut out.git, dir.clone());
    add(&mut out.git, common.clone());
    let (named, sha256) = configs(root, &dir, &common, globals);
    for hooks in named.hooks {
        add(&mut out.hooks, hooks);
    }
    for config in named.config {
        add(&mut out.config, config);
    }
    let mut links = Vec::new();
    let shared = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("sharedindex.")));
    for index in std::iter::once(dir.join("index")).chain(shared) {
        if let Some(bytes) = read(&index, MAX_INDEX) {
            links.extend(submodules(&bytes, if sha256 { 32 } else { 20 }));
        }
    }
    for link in links {
        // Git keeps `..` and absolute names out of the index; so do we.
        if Path::new(&link).components().all(|c| matches!(c, Component::Normal(_))) {
            collect(&root.join(link), globals, depth + 1, out);
        }
    }
}

/// The hooks folders and included config files that the repository of the folder `tree` names in its
/// own config. `dirs`: its own folder and the common one.
pub(super) fn named_by(tree: &Path, dirs: &[PathBuf]) -> Places {
    let (Some(dir), Some(common)) = (dirs.first(), dirs.last()) else { return Places::default() };
    configs(tree, dir, common, &[]).0
}

/// What the config files name, and whether the repository uses SHA-256.
fn configs(root: &Path, dir: &Path, common: &Path, globals: &[PathBuf]) -> (Places, bool) {
    let (mut out, mut sha256) = (Places::default(), false);
    let mut files: Vec<PathBuf> = globals.to_vec();
    files.extend([common.join("config"), dir.join("config.worktree")]);
    // Included files are added while this goes on.
    let mut at = 0;
    while at < files.len() && at < MAX_CONFIGS {
        let file = files[at].clone();
        at += 1;
        let text = read(&file, MAX_TEXT).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        for (key, value, _) in settings(&text) {
            match key.as_str() {
                "core.hookspath" => {
                    add(&mut out.hooks, join(root, &value));
                }
                "include.path" => {
                    let included = join(file.parent().unwrap_or(root), &value);
                    add(&mut out.config, included.clone());
                    add(&mut files, included);
                }
                "extensions.objectformat" => sha256 |= value.eq_ignore_ascii_case("sha256"),
                _ => {}
            }
        }
    }
    (out, sha256)
}

pub(super) fn read(path: &Path, max: u64) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= max).then(|| std::fs::read(path).ok()).flatten()
}

fn pointer(file: &Path, prefix: &str) -> Option<String> {
    let text = String::from_utf8(read(file, 4096)?).ok()?;
    let value = text.lines().next()?.strip_prefix(prefix)?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn join(base: &Path, value: &str) -> PathBuf {
    let path = match value.strip_prefix("~/") {
        Some(rest) => std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map_or_else(|| PathBuf::from(value), |home| Path::new(&home).join(rest)),
        None => PathBuf::from(value),
    };
    crate::path_policy::normalize_lexical(&if path.is_absolute() { path } else { base.join(path) })
}

/// A config's text without the lines a fetch, a push or a new branch writes, also from VS Code
/// and `gh`, none of which names a program.
pub(super) fn without_branches(text: &str) -> String {
    let harmless = |key: &str| {
        let (section, name) = key.split_once('.').unwrap_or((key, ""));
        matches!(
            (section, name),
            (
                "branch",
                "remote" | "merge" | "rebase" | "pushremote" | "description" | "vscode-merge-base" | "gh-merge-base"
            ) | ("remote", "url" | "pushurl" | "fetch" | "push" | "tagopt" | "prune" | "gh-resolved")
                | ("user", "name" | "email")
        )
    };
    settings(text)
        .into_iter()
        .filter(|(key, ..)| !harmless(key))
        .map(|(key, value, sub)| format!("{key} {sub}={value}\n"))
        .collect()
}

/// The settings of a config file with their section, in lower case (`core.hookspath`), and the
/// line of the section. A subsection is left out of the name, so `includeIf "…"` reads as
/// `include`.
fn settings(text: &str) -> Vec<(String, String, String)> {
    let (mut section, mut head) = (String::new(), String::new());
    let mut out = Vec::new();
    for line in text.lines() {
        let mut line = line.trim().trim_start_matches('\u{feff}');
        if let Some(rest) = line.strip_prefix('[') {
            // A subsection in quotes may hold a `]`.
            let mut quoted = false;
            let end = rest.char_indices().find(|(_, c)| {
                quoted ^= *c == '"';
                *c == ']' && !quoted
            });
            let end = end.map_or(rest.len(), |(end, _)| end);
            head = rest[..end].to_owned();
            let name = head.split([' ', '\t', '"', '.']).next().unwrap_or("").to_ascii_lowercase();
            section = if name == "includeif" { "include".into() } else { name };
            line = rest.get(end + 1..).unwrap_or("").trim();
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        out.push((format!("{section}.{}", key.trim().to_ascii_lowercase()), value_of(value.trim()), head.clone()));
    }
    out
}

fn value_of(raw: &str) -> String {
    let (mut out, mut quoted, mut chars) = (String::new(), false, raw.chars());
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(c) => out.push(c),
                None => {}
            },
            '#' | ';' if !quoted => break,
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

/// The paths of an index's submodule entries (mode 160000), of versions 2 to 4.
fn submodules(index: &[u8], hash: usize) -> Vec<String> {
    let word = |at: usize| index.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(b"DIRC"), Some(version @ 2..=4), Some(count)) = (index.get(..4), word(4), word(8)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut name: Vec<u8> = Vec::new();
    let mut at = 12;
    for _ in 0..count {
        let start = at;
        let Some(mode) = word(start + 24) else { break };
        at = start + 40 + hash;
        let Some(flags) = index.get(at..at + 2) else { break };
        at += if version >= 3 && flags[0] & 0x40 != 0 { 4 } else { 2 };
        if version == 4 {
            let Some(cut) = varint(index, &mut at) else { break };
            name.truncate(name.len().saturating_sub(cut));
        } else {
            name.clear();
        }
        let Some(len) = index.get(at..).and_then(|rest| rest.iter().position(|b| *b == 0)) else { break };
        name.extend_from_slice(&index[at..at + len]);
        at += len;
        // Padded with one to eight zeros to a multiple of eight; version 4 has the one.
        at = if version == 4 { at + 1 } else { start + (at - start + 8) / 8 * 8 };
        if mode & 0o170000 == 0o160000
            && let Ok(name) = std::str::from_utf8(&name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

/// Git's offset encoding of a number.
fn varint(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let mut value = 0usize;
    loop {
        let b = *bytes.get(*at)?;
        *at += 1;
        value = value.checked_shl(7)? | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            return Some(value);
        }
        value = value.checked_add(1)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(version: u32, entries: &[(u32, &str)]) -> Vec<u8> {
        let mut out = b"DIRC".to_vec();
        out.extend(version.to_be_bytes());
        out.extend((entries.len() as u32).to_be_bytes());
        let mut before = "";
        for (mode, name) in entries {
            let start = out.len();
            out.extend([0; 24]);
            out.extend(mode.to_be_bytes());
            out.extend([0; 12 + 20 + 2]);
            if version == 4 {
                out.push(before.len() as u8);
                out.extend(name.as_bytes());
                out.push(0);
            } else {
                out.extend(name.as_bytes());
                let len = out.len() - start;
                out.resize(start + (len + 8) / 8 * 8, 0);
            }
            before = name;
        }
        out
    }

    #[test]
    fn submodule_entries_are_found_in_every_index_version() {
        let entries = [(0o100644, "a.txt"), (0o160000, "lib/one"), (0o100755, "run12345"), (0o160000, "two")];
        for version in [2, 3, 4] {
            assert_eq!(submodules(&index(version, &entries), 20), ["lib/one", "two"], "version {version}");
        }
        assert!(submodules(b"DIRC", 20).is_empty());
        let mut cut = index(2, &entries);
        cut.truncate(100);
        assert!(submodules(&cut, 20).is_empty());
    }

    #[test]
    fn the_repositorys_own_hooks_folder_includes_and_submodules_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = root.join(".git");
        std::fs::create_dir_all(git.join("modules/lib")).unwrap();
        std::fs::write(
            git.join("config"),
            "[core]\n\thooksPath = \"tools/hooks\" ; ours\n[remote \"a]b\"]\n url = x\n[include] path = ../.gitconfig\n\
             [includeIf \"gitdir:~/x/\"]\n\tpath = ../team.inc\n",
        )
        .unwrap();
        std::fs::write(git.join("index"), index(2, &[(0o160000, "lib"), (0o160000, "../out")])).unwrap();
        std::fs::create_dir(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/.git"), "gitdir: ../.git/modules/lib\n").unwrap();
        std::fs::write(git.join("modules/lib/config"), "[core]\nhookspath=hooks\n").unwrap();
        let found = places_with(root, &[]);
        assert_eq!(found.git, [git.clone(), root.join("lib/.git"), git.join("modules/lib")]);
        assert_eq!(found.hooks, [root.join("tools/hooks"), root.join("lib/hooks")]);
        assert_eq!(found.config, [root.join(".gitconfig"), root.join("team.inc")]);

        // Named by an included file, by the user's own config, and by the repository around a folder.
        std::fs::write(root.join("team.inc"), "[core]\nhooksPath = included\n").unwrap();
        let global = dir.path().join("global");
        std::fs::write(&global, "[core]\nhooksPath = tools/mine\n").unwrap();
        let hooks = places_with(&root.join("tools"), &[global]).hooks;
        for hook in ["included", "tools/mine", "tools/hooks"] {
            assert!(hooks.contains(&root.join(hook)), "{hook}: {hooks:?}");
        }
    }

    #[test]
    fn a_linked_worktree_leads_to_its_own_folder_and_the_common_one() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("main/.git/worktrees/w");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        std::fs::write(dir.path().join("main/.git/config"), "[core]\nhooksPath=.husky/_\n").unwrap();
        let tree = dir.path().join("w");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        let found = places_with(&tree, &[]);
        assert_eq!(found.git, [tree.join(".git"), own, dir.path().join("main/.git")]);
        assert_eq!(found.hooks, [tree.join(".husky/_")]);
    }
}
