//! "Memory without asking": the folder linked accounts' `projects` point to, added once to Claude
//! Code's `permissions.additionalDirectories`.
//!
//! A further account's `projects` is a junction to the first account's. Claude Code resolves a
//! file's real path before it writes, so its auto-memory (`<config dir>/projects/<project>/memory/
//! *.md`) lands outside its working directory "via a symlink", and Claude Code 2.1.332 asks every
//! time, whatever `Write(…)` allow rules say. A folder in `additionalDirectories` is a working
//! directory for that check, so the question goes.
//!
//! The step is one-time and add-only, per settings file. A linked account that shares settings
//! needs the folder in the master account's `settings.json` (the ordinary sync shares it, after a
//! sync that first brings in any other account's change); one that keeps its own needs it in its
//! own file. Each such file and folder pair is written at most once and then recorded in Switch's
//! config ([`Mark`], `settingsShare.memoryDirsAdded`), so an account linked later still gets the
//! file it needs, and an entry the user takes out of a file stays out. A file that already lists
//! the folder (in any spelling) is recorded without a write. A file left as the user's to fix is
//! recorded as such until the setting is turned off and on; one that may pass (read-only, busy,
//! not valid JSON yet) is tried again at every start and said again only when it changed.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::settings_sync::{Part, Report, backup_bytes, master_account};
use crate::util::{APP_FILE_LIMIT, json_bytes, read_bounded};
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

/// Switch's record for one settings file and one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The `settings.json` file.
    pub file: String,
    /// The folder, as Claude Code shows it.
    pub dir: String,
    /// None: done (written, or listed already), and never written again.
    pub fault: Option<Fault>,
    /// The file was the shared settings (the master's, with another account sharing) when this
    /// was recorded.
    pub shared: bool,
}

/// Why a file has no entry yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The user's to fix (a link, `permissions` of another shape, a folder too broad): not tried
    /// again until the setting is turned off and on ([`clear_faults`]).
    Left,
    /// May pass (read-only, busy, not valid JSON yet): tried again at every run, and said again
    /// only when this description of the file changes.
    Again(String),
}

/// Two paths are the same, either slash, case and a trailing slash aside.
fn same(a: &str, b: &str) -> bool {
    key(a, Path::new("")) == key(b, Path::new(""))
}

impl Mark {
    fn is(&self, file: &str, dir: &str) -> bool {
        same(&self.file, file) && same(&self.dir, dir)
    }

    /// Settled: done or left, so the file is not looked at for the folder again.
    fn settled(&self) -> bool {
        !matches!(self.fault, Some(Fault::Again(_)))
    }

    /// A record as the config holds it; None for anything else, such as the folder names that
    /// earlier builds noted (those are read as nothing: see `add_once`).
    pub(crate) fn read(value: &Value) -> Option<Mark> {
        let file = value["file"].as_str()?.to_owned();
        let dir = value["dir"].as_str()?.to_owned();
        let fault = match (value["left"].as_bool(), value["seen"].as_str()) {
            (Some(true), _) => Some(Fault::Left),
            (_, Some(seen)) => Some(Fault::Again(seen.to_owned())),
            _ => None,
        };
        Some(Mark { file, dir, fault, shared: value["shared"].as_bool().unwrap_or(false) })
    }

    pub(crate) fn json(&self) -> Value {
        let mut value = serde_json::json!({"file": self.file, "dir": self.dir});
        if self.shared {
            value["shared"] = Value::Bool(true);
        }
        match &self.fault {
            None => {}
            Some(Fault::Left) => value["left"] = Value::Bool(true),
            Some(Fault::Again(seen)) => value["seen"] = Value::String(seen.clone()),
        }
        value
    }
}

/// Puts `mark` in `marks`, in place of any record for the same file and folder. A fault never
/// replaces a done record.
pub fn record(marks: &mut Vec<Mark>, mark: Mark) {
    if mark.fault.is_some() && marks.iter().any(|m| m.is(&mark.file, &mark.dir) && m.fault.is_none()) {
        return;
    }
    marks.retain(|m| !m.is(&mark.file, &mark.dir));
    marks.push(mark);
}

/// Forgets every fault, so each such file is tried and said again.
pub fn clear_faults(marks: &mut Vec<Mark>) {
    marks.retain(|m| m.fault.is_none());
}

/// The setting turned off and on: every fault is forgotten, and so is every folder noted as taken
/// out by hand (it is noted again if a file it was added to still lacks it).
pub fn retry(share: &mut crate::settings_sync::Share) {
    clear_faults(&mut share.memory_marks);
    share.memory_removed.clear();
}

/// Notes `dir` as taken out by hand, once.
pub fn note_removed(removed: &mut Vec<String>, dir: String) {
    if !removed.iter().any(|d| same(d, &dir)) {
        removed.push(dir);
    }
}

/// A folder added to files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// The folder, as Claude Code shows it.
    pub dir: String,
    /// The `settings.json` files it was added to.
    pub files: Vec<PathBuf>,
}

/// What one run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    /// Where a folder was added.
    pub added: Vec<Added>,
    /// New records, for the caller to put in its config with [`record`].
    pub marks: Vec<Mark>,
    /// Folders found taken out of a file by hand, for the caller to note with [`note_removed`].
    pub removed: Vec<String>,
    /// What the window says, each naming the feature.
    pub notices: Vec<String>,
}

/// Which file each account reads its settings from, as the sync shares them.
struct Plan<'a> {
    master: Option<&'a Account>,
    members: Vec<&'a Account>,
}

impl<'a> Plan<'a> {
    fn of(config: &'a Config) -> Plan<'a> {
        let share = &config.settings_share;
        let master = master_account(config, share);
        // As the sync takes them: the master and every account not switched off.
        let members = config
            .accounts
            .iter()
            .filter(|a| master.is_some_and(|m| m.slug == a.slug) || share.shares(&a.slug))
            .collect();
        Plan { master, members }
    }

    fn sharing(&self) -> bool {
        self.members.len() >= 2
    }

    fn member(&self, account: &Account) -> bool {
        self.sharing() && self.members.iter().any(|m| m.slug == account.slug)
    }

    /// The account whose `settings.json` holds `account`'s settings: the master's when it shares
    /// them, else its own.
    fn owner(&self, account: &'a Account) -> &'a Account {
        match self.master {
            Some(master) if self.member(account) => master,
            _ => account,
        }
    }

    /// `owner`'s file is the one the sync shares.
    fn shared(&self, owner: &Account) -> bool {
        self.sharing() && self.master.is_some_and(|m| m.slug == owner.slug)
    }
}

fn file_of(account: &Account) -> PathBuf {
    account.cli_dir.join("settings.json")
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Whether the file lists `dir`; None when it is missing, empty or not a JSON object.
fn lists(path: &Path, dir: &str, home: &Path) -> Option<bool> {
    let bytes = read_bounded(path, APP_FILE_LIMIT).ok()?;
    let body = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    let value = serde_json::from_slice::<Value>(body).ok().filter(Value::is_object)?;
    Some(listed(&value, dir, home))
}

/// Adds each folder linked accounts point to, once per settings file that needs it (module docs).
/// Does nothing while the setting is off. With `quick` (at start), nothing on disk is looked at
/// when every further account's file is settled in `config` already. `stop` is asked before each
/// write: true (the master or the sharing changed meanwhile) ends the run there. The caller puts
/// [`Run::marks`] and [`Run::removed`] in its config.
///
/// Records from builds that noted a folder rather than a file are read as nothing, so their
/// files are looked at once more: one that lists the folder is recorded as done without a write,
/// one that does not is written.
pub fn add_once(roots: &Roots, config: &Config, quick: bool, stop: &dyn Fn() -> bool) -> Run {
    let share = &config.settings_share;
    let mut run = Run::default();
    if !share.memory_dirs {
        return run;
    }
    let plan = Plan::of(config);
    if quick
        && config.accounts.iter().filter(|a| !a.primary).all(|a| {
            let file = text(&file_of(plan.owner(a)));
            share.memory_marks.iter().any(|m| m.settled() && same(&m.file, &file))
        })
    {
        return run;
    }
    let home = &roots.home;
    // Another window's records count too.
    let disk = crate::config::load(roots).settings_share;
    let marks: Vec<&Mark> = share.memory_marks.iter().chain(&disk.memory_marks).collect();
    let config_dirs: Vec<PathBuf> = config
        .accounts
        .iter()
        .flat_map(|a| [a.cli_dir.clone(), std::fs::canonicalize(&a.cli_dir).unwrap_or_else(|_| a.cli_dir.clone())])
        .collect();
    // Each file a linked account needs the entry in, with the folder.
    let mut pairs: Vec<(&Account, String)> = Vec::new();
    for account in &config.accounts {
        let Some(dir) = target(roots, account) else { continue };
        let owner = plan.owner(account);
        if !pairs.iter().any(|(o, d)| o.slug == owner.slug && same(d, &dir)) {
            pairs.push((owner, dir));
        }
    }
    // A folder the user took out of a file it was added to is their choice: not added to further
    // files. A file counts while it still holds what it was recorded as: shared settings, or the
    // own settings of an account that still keeps its own (a file that joined the shared
    // settings since lost the entry to the sync, not to the user).
    let mut removed: Vec<String> = share.memory_removed.iter().chain(&disk.memory_removed).cloned().collect();
    for (_, dir) in &pairs {
        if removed.iter().any(|d| same(d, dir)) {
            continue;
        }
        let taken_out = marks.iter().filter(|m| m.fault.is_none() && same(&m.dir, dir)).any(|m| {
            let counts =
                m.shared || config.accounts.iter().any(|a| same(&text(&file_of(a)), &m.file) && !plan.member(a));
            counts && lists(Path::new(&m.file), dir, home) == Some(false)
        });
        if taken_out {
            removed.push(dir.clone());
            run.removed.push(dir.clone());
        }
    }
    // The syncs and writes below take this process's sync turn, so no other sync runs between the
    // sync before the master's file is written and the one after.
    let _turn = crate::settings_sync::turn();
    let mut first: Option<Report> = None;
    let mut then = None;
    let mut shared_dirs: Vec<String> = Vec::new();
    for (owner, dir) in pairs {
        let path = file_of(owner);
        let file = text(&path);
        let mut settled = false;
        let mut seen_before = None;
        for m in marks.iter().filter(|m| m.is(&file, &dir)) {
            settled |= m.settled();
            if let Some(Fault::Again(s)) = &m.fault {
                seen_before = Some(s.clone());
            }
        }
        if settled {
            continue;
        }
        if stop() {
            break;
        }
        let shared = plan.shared(owner);
        let left = |fault| Mark { file: file.clone(), dir: dir.clone(), fault, shared };
        if let Some(why) = too_broad(&dir, home, &config_dirs) {
            run.notices.push(format!("Memory without asking: {dir} was not added to Claude Code's settings: {why}."));
            run.marks.push(left(Some(Fault::Left)));
            continue;
        }
        if removed.iter().any(|d| same(d, &dir)) {
            run.notices.push(format!(
                "Memory without asking: {dir} was not added to {file}, because it was taken out of another \
                 settings file by hand. To have it added, put it back there, then turn the setting off and on."
            ));
            run.marks.push(left(Some(Fault::Left)));
            continue;
        }
        let outcome = if shared {
            // Bring in any other account's change first, so the sync after the write cannot undo
            // it (the master's file wins when several changed), and fill a missing or empty
            // master file with the shared settings rather than make one from nothing.
            let first = first.get_or_insert_with(|| crate::settings_sync::sync_in_turn(roots, config, share));
            match crate::settings_sync::unsafe_to_write(config, first, owner, Part::Settings) {
                Some(why) => Err(Failure::Again { seen: format!("unsafe {why}"), why }),
                None => add(roots, owner, &path, &dir),
            }
        } else {
            add(roots, owner, &path, &dir)
        };
        match outcome {
            Ok(wrote) => {
                if wrote {
                    match run.added.iter_mut().find(|a| same(&a.dir, &dir)) {
                        Some(added) => added.files.push(path),
                        None => run.added.push(Added { dir: dir.clone(), files: vec![path] }),
                    }
                    if shared {
                        shared_dirs.push(dir.clone());
                    }
                }
                run.marks.push(left(None));
            }
            Err(Failure::Left(why)) => {
                run.notices.push(format!(
                    "Memory without asking: {dir} was not added to {file}: {why}. Fix it, then turn the setting off \
                     and on to try again."
                ));
                run.marks.push(left(Some(Fault::Left)));
            }
            Err(Failure::Again { why, seen }) => {
                if seen_before.as_deref() != Some(seen.as_str()) {
                    run.notices.push(format!(
                        "Memory without asking: {dir} was not added to {file} yet: {why}. Switch tries again at the \
                         next start."
                    ));
                }
                run.marks.push(left(Some(Fault::Again(seen))));
            }
        }
    }
    if !shared_dirs.is_empty() {
        // Shared as any change of the master's is.
        then = Some(crate::settings_sync::sync_in_turn(roots, config, share));
    }
    run.notices.extend(said(config, first.as_ref(), then.as_ref(), &shared_dirs));
    run
}

/// What the syncs around a write did besides the entry: every account a sync wrote to, and every
/// account it could not. The sync before is said only when the entry was shared after it: while
/// it waits, that sync runs at every start and has nothing new to say after its first run.
fn said(config: &Config, first: Option<&Report>, then: Option<&Report>, shared_dirs: &[String]) -> Vec<String> {
    let name = |slug: &String| {
        config.accounts.iter().find(|a| &a.slug == slug).map_or_else(|| slug.clone(), |a| a.name.clone())
    };
    let names = |slugs: &[String]| slugs.iter().map(name).collect::<Vec<_>>().join(", ");
    let mut notices = Vec::new();
    let mut failed = Vec::new();
    for (report, first) in
        first.filter(|_| !shared_dirs.is_empty()).into_iter().map(|r| (r, true)).chain(then.map(|r| (r, false)))
    {
        if let Some((from, to)) = &report.settings {
            notices.push(if first {
                format!(
                    "Memory without asking: {}'s newer Claude Code settings went to {} first; the replaced files \
                     were backed up.",
                    name(from),
                    names(to)
                )
            } else {
                format!(
                    "Memory without asking: the shared Claude Code settings, now with {}, went to {}; the replaced \
                     files were backed up.",
                    shared_dirs.join(", "),
                    names(to)
                )
            });
        }
        if !report.filled.is_empty() {
            notices.push(format!(
                "Memory without asking: {} had no Claude Code settings (a missing or empty settings.json) and got the \
                 shared settings.",
                names(&report.filled)
            ));
        }
        if !first && !report.unreadable.is_empty() {
            notices.push(format!(
                "Memory without asking: the Claude Code settings of {} could not be read just now (Claude Code may \
                 have been saving them, or they are not valid JSON), so the shared settings reach them at a later \
                 sync.",
                names(&report.unreadable)
            ));
        }
        failed.extend(report.failed.iter().map(|f| f.why.trim_end_matches('.').to_owned()));
    }
    if !failed.is_empty() {
        notices.push(format!(
            "Memory without asking: not every account got the shared settings; they get them at the next sync: {}.",
            failed.join("; ")
        ));
    }
    notices
}

/// Why a file was not written.
enum Failure {
    /// The user's to fix: recorded, and not tried again until the setting is turned off and on.
    Left(&'static str),
    /// Something that may pass: tried again next time. `seen` describes the file as it was, so the
    /// same fault is said once.
    Again { why: String, seen: String },
}

/// The file as it is now, for saying a fault once: the fault, its size, write time and read-only
/// flag.
fn seen(kind: &str, path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(m) => {
            let at = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{kind} {} {at} {}", m.len(), m.permissions().readonly())
        }
        Err(_) => format!("{kind} none"),
    }
}

fn again(kind: &str, path: &Path, why: impl Into<String>) -> Failure {
    Failure::Again { why: why.into(), seen: seen(kind, path) }
}

fn refused(kind: &str, path: &Path, e: &Refusal) -> Failure {
    again(kind, path, e.to_string().trim_end_matches('.').to_owned())
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Adds `dir` to the file's list, as `settings_sync::set` saves a setting: the file read, only
/// the list changed, the old file backed up, the new one written beside it and renamed over it only
/// if the file still holds what was read. An empty file counts as `{}`, and a byte-order mark is
/// read past and written back. False when the file already lists it.
fn add(roots: &Roots, account: &Account, path: &Path, dir: &str) -> Result<bool, Failure> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || crate::util::reparse(&m) => {
            return Err(Failure::Left("it is a link, and Switch does not write through links"));
        }
        Ok(m) if !m.is_file() => return Err(Failure::Left("it is not a file")),
        _ => {}
    }
    let before = match read_bounded(path, APP_FILE_LIMIT) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(again("read", path, format!("it could not be read ({e})"))),
    };
    let bom = before.as_deref().is_some_and(|b| b.starts_with(BOM));
    let body = before.as_deref().map(|b| b.strip_prefix(BOM).unwrap_or(b));
    let mut value = match body {
        Some(bytes) if !bytes.trim_ascii().is_empty() => match serde_json::from_slice::<Value>(bytes) {
            Ok(v @ Value::Object(_)) => v,
            Ok(_) => return Err(Failure::Left("it does not hold a JSON object")),
            // Perhaps read while Claude Code was saving it: tried again, never settled.
            Err(_) => return Err(again("json", path, "it is not valid JSON")),
        },
        _ => Value::Object(Map::new()),
    };
    if listed(&value, dir, &roots.home) {
        return Ok(false);
    }
    let root = value.as_object_mut().expect("an object");
    let Some(permissions) = root.entry("permissions").or_insert_with(|| Value::Object(Map::new())).as_object_mut()
    else {
        return Err(Failure::Left("its permissions are not an object"));
    };
    let Some(list) =
        permissions.entry("additionalDirectories").or_insert_with(|| Value::Array(Vec::new())).as_array_mut()
    else {
        return Err(Failure::Left("its additionalDirectories is not a list"));
    };
    list.push(Value::String(dir.to_owned()));
    let mut bytes = json_bytes(path, &value).map_err(|e| refused("encode", path, &e))?;
    if bom {
        bytes.splice(0..0, BOM.iter().copied());
    }
    // A file that cannot be replaced costs no backup.
    crate::util::regular_target(path).map_err(|e| refused("inspect", path, &e))?;
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(again("read-only", path, "it is read-only"));
    }
    if let Some(before) = &before {
        backup_bytes(roots, account, "settings.json", before).map_err(|e| refused("backup", path, &e))?;
    }
    crate::util::ensure_parent(path).map_err(|e| refused("folder", path, &e))?;
    crate::cc_config::replace_if_same(path, before.as_deref(), &bytes).map_err(|e| match e {
        Some(e) => refused("write", path, &e),
        None => again("changed", path, "it changed while it was being written"),
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests;
