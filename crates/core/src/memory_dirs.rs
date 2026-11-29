//! "Memory without asking": the folder linked accounts' `projects` point to, added once to Claude
//! Code's `permissions.additionalDirectories`.
//!
//! A further account's `projects` is a junction to the first account's. Claude Code resolves a
//! file's real path before it writes, so its auto-memory (`<config dir>/projects/<project>/memory/
//! *.md`) lands outside its working directory "via a symlink", and Claude Code 2.1.332 asks every
//! time, whatever `Write(…)` allow rules say. A folder in `additionalDirectories` is a working
//! directory for that check, so the question goes.
//!
//! The step is one-time and add-only. For each real `projects` folder a link points to, Switch
//! adds it once, the way a change on the Claude Code page is saved: to the master account's
//! `settings.json` when a linked account shares settings (then the ordinary sync shares it), and to
//! the account's own file when a linked account keeps its own. A file that already lists the folder
//! (in any spelling) is not written. Then the folder is noted in Switch's config
//! (`settingsShare.memoryDirsAdded`), and Switch never adds it again, never removes it, and never
//! looks at the files for it again: an entry the user takes out stays out.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::settings_sync::{backup_bytes, master_account};
use crate::util::{APP_FILE_LIMIT, io_refusal, json_bytes, read_bounded};
use crate::{Account, Config, Refusal, Roots};

/// A path as Claude Code shows it: `\\?\C:\x` as `C:\x`, `\\?\UNC\server\share` as `\\server\share`.
fn plain(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    Some(match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_owned(),
    })
}

/// Whether `path` itself is a link (a junction or symbolic link), not a plain folder.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || crate::util::reparse(&m))
}

/// A path for comparing: `~` expanded, either slash, no `\\?\` or trailing slash, case aside.
fn key(entry: &str, home: &Path) -> String {
    let entry = entry.trim();
    let expanded = match entry.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("{}{rest}", home.display()),
        _ => entry.to_owned(),
    };
    let mut text = expanded.replace('/', "\\");
    text = text.strip_prefix(r"\\?\UNC\").map_or(text.clone(), |rest| format!(r"\\{rest}"));
    text = text.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(text);
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// Why a target is refused as broader than a `projects` folder, if it is.
fn too_broad(target: &str, home: &Path, config_dirs: &[PathBuf]) -> Option<&'static str> {
    let path = Path::new(target);
    let k = key(target, home);
    let named = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("projects"));
    // Its parent must be a folder, not the root of a drive or share.
    let deep = path.parent().is_some_and(|p| p.file_name().is_some());
    if !named {
        Some("it is not a projects folder")
    } else if !deep {
        Some("it is too near the root of its drive or share")
    } else if k == key(&home.to_string_lossy(), home) {
        Some("it is the home folder")
    } else if config_dirs.iter().any(|dir| {
        let dir = key(&dir.to_string_lossy(), home);
        dir == k || dir.starts_with(&format!("{k}\\"))
    }) {
        Some("it holds an account's Claude Code folder")
    } else {
        None
    }
}

/// The real folder an account's `projects` link points to: only for a further account whose
/// `projects` is a link Switch made (state Linked), resolved to the end of the chain.
pub fn target(roots: &Roots, account: &Account) -> Option<String> {
    let path = account.cli_dir.join("projects");
    let linked = !account.primary
        && is_link(&path)
        && crate::share::state_of(&roots.primary_cli_dir().join("projects"), &path) == crate::share::LinkState::Linked;
    linked.then(|| std::fs::canonicalize(&path).ok()).flatten().as_deref().and_then(plain)
}

/// The value's `permissions.additionalDirectories` lists `dir` in any spelling.
fn listed(value: &Value, dir: &str, home: &Path) -> bool {
    value["permissions"]["additionalDirectories"]
        .as_array()
        .is_some_and(|items| items.iter().filter_map(Value::as_str).any(|item| key(item, home) == key(dir, home)))
}

/// What the step did for one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The folder, as Claude Code shows it.
    pub target: String,
    /// The `settings.json` files it was added to (none when every file already listed it).
    pub written: Vec<PathBuf>,
    /// Finished: note the folder in `settingsShare.memoryDirsAdded`, so it is never done again.
    /// False after a failure that may pass (a file busy or read-only): tried again next time.
    pub done: bool,
    /// What could not be done, for the window to say.
    pub notes: Vec<String>,
}

/// Adds each folder linked accounts point to, once (module docs). Does nothing while the setting
/// is off, and nothing for a folder already noted in `config` or in the config on disk (another
/// window may have done it). The caller notes the steps that are `done` in its config.
pub fn add_once(roots: &Roots, config: &Config) -> Vec<Step> {
    let share = &config.settings_share;
    if !share.memory_dirs {
        return Vec::new();
    }
    let home = &roots.home;
    let on_disk = crate::config::load(roots).settings_share.memory_dirs_added;
    let noted = |dir: &str| share.memory_dirs_added.iter().chain(&on_disk).any(|d| key(d, home) == key(dir, home));
    let mut linked: Vec<(String, Vec<&Account>)> = Vec::new();
    for account in &config.accounts {
        let Some(dir) = target(roots, account) else { continue };
        match linked.iter_mut().find(|(d, _)| key(d, home) == key(&dir, home)) {
            Some((_, accounts)) => accounts.push(account),
            None => linked.push((dir, vec![account])),
        }
    }
    let config_dirs: Vec<PathBuf> = config
        .accounts
        .iter()
        .flat_map(|a| [a.cli_dir.clone(), std::fs::canonicalize(&a.cli_dir).unwrap_or_else(|_| a.cli_dir.clone())])
        .collect();
    let master = master_account(config, share);
    // As the sync takes them: the master and every account not switched off.
    let members: Vec<&Account> =
        config.accounts.iter().filter(|a| master.is_some_and(|m| m.slug == a.slug) || share.shares(&a.slug)).collect();
    let sharing = members.len() >= 2;
    let mut steps = Vec::new();
    for (dir, accounts) in linked.into_iter().filter(|(dir, _)| !noted(dir)) {
        let mut step = Step { target: dir.clone(), done: true, ..Step::default() };
        if let Some(why) = too_broad(&dir, home, &config_dirs) {
            step.notes.push(format!("{dir} was not added to Claude Code's settings: {why}."));
            steps.push(step);
            continue;
        }
        // The files to add it to: the shared settings (the master's) when a linked account shares
        // them, and the own file of each linked account that keeps its own.
        let mut files: Vec<&Account> = Vec::new();
        if sharing && accounts.iter().any(|a| members.iter().any(|m| m.slug == a.slug)) {
            files.extend(master);
        }
        for account in accounts.iter().filter(|a| !(sharing && members.iter().any(|m| m.slug == a.slug))) {
            files.push(account);
        }
        let mut shared = false;
        for account in files {
            let path = account.cli_dir.join("settings.json");
            match add(roots, account, &path, &dir) {
                Ok(true) => {
                    shared |= sharing && master.is_some_and(|m| m.slug == account.slug);
                    step.written.push(path);
                }
                Ok(false) => {}
                Err(Fault::Left(why)) => step.notes.push(format!("{dir} was not added to {}: {why}.", path.display())),
                Err(Fault::Again(e)) => {
                    step.notes.push(e.to_string());
                    step.done = false;
                }
            }
        }
        if shared {
            // Shared as any change of the master's is.
            if let Err(e) = crate::settings_sync::sync(roots, config, share) {
                step.notes.push(format!(
                    "Added to {}'s settings; sharing it waits for the next sync: {e}",
                    master.map_or("", |m| m.name.as_str())
                ));
            }
        }
        steps.push(step);
    }
    steps
}

/// Why a file was not written.
enum Fault {
    /// The file is the user's to fix (not JSON, or `permissions` of another shape): left as it
    /// is, and not tried again.
    Left(&'static str),
    /// Something that may pass: tried again next time.
    Again(Refusal),
}

/// Adds `dir` to the file's list, as `settings_sync::set` saves a setting: the file read, only
/// the list changed, the old file backed up, the new one written beside it and renamed over it
/// only if the file still holds what was read. False when the file already lists it.
fn add(roots: &Roots, account: &Account, path: &Path, dir: &str) -> Result<bool, Fault> {
    let before = match read_bounded(path, APP_FILE_LIMIT) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(Fault::Again(io_refusal("read", path, &e))),
    };
    let mut value = match &before {
        Some(bytes) => match serde_json::from_slice::<Value>(bytes) {
            Ok(v @ Value::Object(_)) => v,
            _ => return Err(Fault::Left("it is not valid JSON")),
        },
        None => Value::Object(Map::new()),
    };
    if listed(&value, dir, &roots.home) {
        return Ok(false);
    }
    let root = value.as_object_mut().expect("an object");
    let Some(permissions) = root.entry("permissions").or_insert_with(|| Value::Object(Map::new())).as_object_mut()
    else {
        return Err(Fault::Left("its permissions are not an object"));
    };
    let Some(list) =
        permissions.entry("additionalDirectories").or_insert_with(|| Value::Array(Vec::new())).as_array_mut()
    else {
        return Err(Fault::Left("its additionalDirectories is not a list"));
    };
    list.push(Value::String(dir.to_owned()));
    let bytes = json_bytes(path, &value).map_err(Fault::Again)?;
    // A file that cannot be replaced costs no backup.
    crate::util::regular_target(path).map_err(Fault::Again)?;
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(Fault::Again(io_refusal("change", path, &"it is read-only")));
    }
    if let Some(before) = &before {
        backup_bytes(roots, account, "settings.json", before).map_err(Fault::Again)?;
    }
    crate::util::ensure_parent(path).map_err(Fault::Again)?;
    crate::cc_config::replace_if_same(path, before.as_deref(), &bytes).map_err(|e| {
        Fault::Again(e.unwrap_or_else(|| {
            Refusal::Invalid(format!("{} changed while it was being written; try again later.", path.display()))
        }))
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests;
