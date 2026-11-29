//! The real folder Claude Code writes into through a link Switch made, listed in that account's
//! `settings.json` under `permissions.additionalDirectories`.
//!
//! A further account's `projects` is a junction to the first account's. Claude Code resolves a
//! file's real path before it writes, so its auto-memory (`<config dir>/projects/<project>/memory/
//! *.md`) lands outside its working directory "via a symlink", and Claude Code 2.1.332 asks every
//! time, whatever `Write(…)` allow rules say. A folder in `additionalDirectories` is a working
//! directory for that check, so the question goes.
//!
//! Only where Claude Code really goes through a link: an account whose own `projects` is a link to
//! the folder (never the account that holds the real folder, never one that keeps a `projects` of
//! its own), and only for a target that is a `projects` folder and nothing broader. Switch keeps
//! what it added (`link-access.json` in its folder) and takes exactly that out again when the
//! setting is turned off, the link goes or the account is removed. An entry the user took out is
//! not put back until the setting is turned off and on again.
//!
//! The file is edited as text: nothing else in it moves or changes, the result must read back as
//! exactly the expected value, the user's own entries are never touched, and a file that is not a
//! JSON object is never replaced. [`crate::settings_sync::sync`] runs this under its lock, and
//! compares the sharing accounts' files without Switch's entries, so that one account's entry is
//! never another's change.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::util::{APP_FILE_LIMIT, io_refusal, publish_new, read_bounded, read_json, write_json};
use crate::{Account, Refusal, Roots};

/// The shared folders Claude Code writes into by itself: `projects` (transcripts, and the
/// auto-memory its Write tool saves). `skills`, `agents` and `plugins` are written only when the
/// user asks, and ask as they do in the first account.
pub const WRITTEN: [&str; 1] = ["projects"];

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

/// A target refused as broader than a `projects` folder, and why.
fn too_broad(target: &str, roots: &Roots, config_dirs: &[PathBuf]) -> Option<&'static str> {
    let path = Path::new(target);
    let k = key(target, &roots.home);
    let named = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("projects"));
    // Its parent must be a folder, not the root of a drive or share.
    let deep = path.parent().is_some_and(|p| p.file_name().is_some());
    if !named {
        Some("it is not a projects folder")
    } else if !deep {
        Some("it is too near the root of its drive or share")
    } else if k == key(&roots.home.to_string_lossy(), &roots.home) {
        Some("it is the home folder")
    } else if config_dirs.iter().any(|dir| {
        let dir = key(&dir.to_string_lossy(), &roots.home);
        dir == k || dir.starts_with(&format!("{k}\\"))
    }) {
        Some("it holds an account's Claude Code folder")
    } else {
        None
    }
}

/// The real folders `account`'s Claude Code reaches through a link for [`WRITTEN`]: its own
/// `projects` when that is a link Switch made to the first account's (or, for the first account,
/// when its own `projects` is a link). Resolved to the end of the chain, as Claude Code resolves it.
pub fn targets(roots: &Roots, account: &Account) -> Vec<String> {
    let primary = roots.primary_cli_dir();
    let mut out: Vec<String> = Vec::new();
    for name in WRITTEN {
        let path = account.cli_dir.join(name);
        let ours =
            account.primary || crate::share::state_of(&primary.join(name), &path) == crate::share::LinkState::Linked;
        if !ours || !is_link(&path) {
            continue;
        }
        if let Some(real) = std::fs::canonicalize(&path).ok().as_deref().and_then(plain)
            && !out.iter().any(|known| key(known, &roots.home) == key(&real, &roots.home))
        {
            out.push(real);
        }
    }
    out
}

/// An entry's path for comparing: `~` expanded, either slash, no trailing slash, case aside.
fn key(entry: &str, home: &Path) -> String {
    let entry = entry.trim();
    let expanded = match entry.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("{}{rest}", home.display()),
        _ => entry.to_owned(),
    };
    let mut text = expanded.replace('/', "\\");
    text = text.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(text);
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// What Switch made when it added an entry, so that taking it out leaves the file as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Made {
    /// The whole `permissions` object.
    Permissions,
    /// The `additionalDirectories` list.
    List,
    /// Only the entry, in a list that was there.
    Item,
}

impl Made {
    fn name(self) -> &'static str {
        match self {
            Made::Permissions => "permissions",
            Made::List => "list",
            Made::Item => "item",
        }
    }

    fn read(name: &str) -> Made {
        match name {
            "permissions" => Made::Permissions,
            "list" => Made::List,
            _ => Made::Item,
        }
    }
}

/// One entry Switch added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Added {
    pub dir: String,
    pub made: Made,
}

/// What Switch knows of one account's entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Kept {
    /// The entries Switch added and that are still there.
    pub added: Vec<Added>,
    /// Entries Switch added that the user took out: not added again while the setting stays on.
    pub declined: Vec<Added>,
    /// What went wrong last time (a refused target, a file that could not be written): said once.
    pub notes: Vec<String>,
}

/// What Switch knows of every account's entries, by slug (`link-access.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Track {
    pub accounts: BTreeMap<String, Kept>,
}

fn track_file(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("link-access.json")
}

impl Track {
    pub(crate) fn load(roots: &Roots) -> Track {
        let file = read_json(&track_file(roots)).unwrap_or(Value::Null);
        let list = |v: &Value| -> Vec<Added> {
            v.as_array().map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(Added { dir: item["dir"].as_str()?.to_owned(), made: Made::read(item["made"].as_str()?) })
                    })
                    .collect()
            })
        };
        let accounts = file["accounts"].as_object().map_or_else(BTreeMap::new, |map| {
            map.iter()
                .map(|(slug, kept)| {
                    let notes = kept["notes"]
                        .as_array()
                        .map_or_else(Vec::new, |n| n.iter().filter_map(Value::as_str).map(str::to_owned).collect());
                    (slug.clone(), Kept { added: list(&kept["added"]), declined: list(&kept["declined"]), notes })
                })
                .collect()
        });
        Track { accounts }
    }

    pub(crate) fn save(&self, roots: &Roots) -> Result<(), Refusal> {
        let list = |items: &[Added]| -> Value {
            items.iter().map(|a| json!({"dir": a.dir, "made": a.made.name()})).collect::<Vec<_>>().into()
        };
        let accounts: Map<String, Value> = self
            .accounts
            .iter()
            .filter(|(_, kept)| **kept != Kept::default())
            .map(|(slug, kept)| {
                (
                    slug.clone(),
                    json!({"added": list(&kept.added), "declined": list(&kept.declined), "notes": kept.notes}),
                )
            })
            .collect();
        let path = track_file(roots);
        if accounts.is_empty() && !path.exists() {
            return Ok(());
        }
        write_json(&path, &json!({ "accounts": accounts }))
    }
}

/// The value's `permissions.additionalDirectories`, when the file has the usual shape: `None` when
/// `permissions` is not an object or the list not a list.
fn listed(value: &Value) -> Option<Vec<&str>> {
    match value.get("permissions") {
        None => Some(Vec::new()),
        Some(Value::Object(p)) => match p.get("additionalDirectories") {
            None => Some(Vec::new()),
            Some(Value::Array(items)) => Some(items.iter().filter_map(Value::as_str).collect()),
            Some(_) => None,
        },
        Some(_) => None,
    }
}

fn present(value: &Value, dir: &str, home: &Path) -> bool {
    listed(value).is_some_and(|items| items.iter().any(|item| key(item, home) == key(dir, home)))
}

/// `value` with `dir` added last to its list, and what had to be made for it. `None` when the
/// file's shape does not take it.
pub(crate) fn add_one(value: &Value, dir: &str) -> Option<(Value, Made)> {
    let mut value = value.clone();
    let root = value.as_object_mut()?;
    let made = match root.get("permissions") {
        None => Made::Permissions,
        Some(Value::Object(p)) if p.get("additionalDirectories").is_none() => Made::List,
        Some(Value::Object(p)) if p["additionalDirectories"].is_array() => Made::Item,
        Some(_) => return None,
    };
    let permissions = root.entry("permissions").or_insert_with(|| Value::Object(Map::new())).as_object_mut()?;
    let list = permissions.entry("additionalDirectories").or_insert_with(|| Value::Array(Vec::new()));
    list.as_array_mut()?.push(Value::String(dir.to_owned()));
    Some((value, made))
}

/// `value` without Switch's `dir` (its first spelling of that folder), and without the list or
/// `permissions` when Switch made them and nothing else is left in them.
pub(crate) fn remove_one(value: &Value, dir: &str, made: Made, home: &Path) -> Value {
    let mut value = value.clone();
    let Some(root) = value.as_object_mut() else { return value };
    let Some(Value::Object(permissions)) = root.get_mut("permissions") else { return value };
    if let Some(Value::Array(items)) = permissions.get_mut("additionalDirectories") {
        if let Some(at) = items.iter().position(|item| item.as_str().is_some_and(|s| key(s, home) == key(dir, home))) {
            items.remove(at);
        }
        if items.is_empty() && made != Made::Item {
            permissions.shift_remove("additionalDirectories");
        }
    }
    if permissions.is_empty() && made == Made::Permissions {
        root.shift_remove("permissions");
    }
    value
}

/// The account's file as the user's own settings: without the entries Switch keeps there (and
/// the containers it made for entries the user took out, when left empty). What the settings sync
/// compares and copies.
pub(crate) fn stripped(value: &Value, kept: Option<&Kept>, home: &Path) -> Value {
    let Some(kept) = kept else { return value.clone() };
    let mut value = value.clone();
    for added in &kept.added {
        value = remove_one(&value, &added.dir, added.made, home);
    }
    for declined in &kept.declined {
        // The entry is gone already; only an empty container Switch made goes.
        value = remove_one(&value, "\u{0}", declined.made, home);
    }
    value
}

/// `value` (the shared settings, without anyone's entries) with the entries of `kept` that
/// `now` (the account's file as it is) still holds: what the sync writes to that account. The
/// containers are noted again, as they may differ in the new value.
pub(crate) fn carried(value: &Value, now: &Value, kept: &mut Kept, home: &Path) -> Value {
    let mut value = value.clone();
    for added in &mut kept.added {
        if present(now, &added.dir, home)
            && !present(&value, &added.dir, home)
            && let Some((with, made)) = add_one(&value, &added.dir)
        {
            value = with;
            added.made = made;
        }
    }
    value
}

/// As [`carried`], for a file that holds only folders ([`only_dirs`]): the user's folders in it are
/// kept too, after Switch's.
pub(crate) fn merged(value: &Value, now: &Value, kept: &mut Kept, home: &Path) -> Value {
    let mut value = carried(value, now, kept, home);
    for item in listed(now).unwrap_or_default() {
        if !present(&value, item, home)
            && let Some((with, _)) = add_one(&value, item)
        {
            value = with;
        }
    }
    value
}

/// A file whose only content is a `permissions.additionalDirectories` list (or nothing): no
/// settings of the user's, so it never wins the settings sync over the shared ones.
pub(crate) fn only_dirs(value: &Value) -> bool {
    let Some(root) = value.as_object() else { return false };
    match root.get("permissions") {
        None => root.is_empty(),
        Some(Value::Object(p)) => {
            root.len() == 1 && p.keys().all(|k| k == "additionalDirectories") && listed(value).is_some()
        }
        Some(_) => false,
    }
}

/// What [`update`] did, for the sync's report.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// New notes (a refused target, a write that failed); one said before is not said again.
    pub notes: Vec<String>,
    /// The file is not a JSON object, or its shape does not take an entry.
    pub left: bool,
}

/// Brings `account`'s `settings.json` in line with what Switch should keep there: the targets of
/// its links while `on`, none otherwise. An entry the user took out is noted and not put back; a
/// missing file is made from `base` (the shared settings, or nothing) when there is an entry to add.
pub(crate) fn update(
    roots: &Roots,
    account: &Account,
    on: bool,
    config_dirs: &[PathBuf],
    track: &mut Track,
    base: &Value,
) -> Done {
    let kept = track.accounts.entry(account.slug.clone()).or_default();
    let mut done = Done::default();
    let mut notes = Vec::new();
    let mut wanted = Vec::new();
    if on {
        for target in targets(roots, account) {
            match too_broad(&target, roots, config_dirs) {
                Some(why) => notes.push(format!("{target} was not added to Claude Code's settings: {why}.")),
                None => wanted.push(target),
            }
        }
    } else {
        // Off clears what the user declined: turning it on again is asking for the entries.
        kept.declined.clear();
    }
    let path = account.cli_dir.join("settings.json");
    let result = write(roots, account, &path, kept, &wanted, base, &mut done);
    if let Err(e) = result {
        notes.push(e.to_string());
    }
    done.notes = notes.iter().filter(|n| !kept.notes.contains(n)).cloned().collect();
    kept.notes = notes;
    done
}

fn write(
    roots: &Roots,
    account: &Account,
    path: &Path,
    kept: &mut Kept,
    wanted: &[String],
    base: &Value,
    done: &mut Done,
) -> Result<(), Refusal> {
    let home = &roots.home;
    let declined = |kept: &Kept, dir: &str| kept.declined.iter().any(|d| key(&d.dir, home) == key(dir, home));
    let bytes = match read_bounded(path, APP_FILE_LIMIT) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The file went, and Switch's entries with it.
            kept.added.clear();
            let add: Vec<&String> = wanted.iter().filter(|dir| !declined(kept, dir)).collect();
            if add.is_empty() || !base.is_object() {
                return Ok(());
            }
            let mut value = base.clone();
            let mut added = Vec::new();
            for dir in add {
                if !present(&value, dir, home)
                    && let Some((with, made)) = add_one(&value, dir)
                {
                    value = with;
                    added.push(Added { dir: dir.clone(), made });
                }
            }
            let mut text = serde_json::to_string_pretty(&value).map_err(|e| io_refusal("encode", path, &e))?;
            text.push('\n');
            // Never over a file made meanwhile.
            publish_new(path, text.as_bytes())?;
            done.added.extend(added.iter().map(|a| a.dir.clone()));
            kept.added = added;
            return Ok(());
        }
        Err(e) => return Err(io_refusal("read", path, &e)),
    };
    let Ok(value @ Value::Object(_)) = serde_json::from_slice::<Value>(&bytes) else {
        done.left = true;
        return Ok(());
    };
    // Entries the user took out by hand: noted, never put back while the setting stays on.
    let (still, gone): (Vec<Added>, Vec<Added>) =
        std::mem::take(&mut kept.added).into_iter().partition(|a| present(&value, &a.dir, home));
    kept.added = still;
    kept.declined.extend(gone);
    let remove: Vec<Added> =
        kept.added.iter().filter(|a| !wanted.iter().any(|w| key(w, home) == key(&a.dir, home))).cloned().collect();
    let add: Vec<&String> = wanted.iter().filter(|dir| !declined(kept, dir) && !present(&value, dir, home)).collect();
    if remove.is_empty() && add.is_empty() {
        return Ok(());
    }
    let Ok(mut text) = String::from_utf8(bytes.clone()) else {
        done.left = true;
        return Ok(());
    };
    let mut expected = value.clone();
    for gone in &remove {
        let Some(new) = remove_from_text(&text, &gone.dir, gone.made, home) else {
            done.left = true;
            return Ok(());
        };
        text = new;
        expected = remove_one(&expected, &gone.dir, gone.made, home);
    }
    let mut added = Vec::new();
    for dir in add {
        let Some((with, made)) = add_one(&expected, dir) else {
            done.left = true;
            return Ok(());
        };
        let Some(new) = add_to_text(&text, std::slice::from_ref(dir)) else {
            done.left = true;
            return Ok(());
        };
        text = new;
        expected = with;
        added.push(Added { dir: dir.clone(), made });
    }
    // The edit must read back as exactly the expected value: else nothing is written.
    if serde_json::from_str::<Value>(&text).ok() != Some(expected) {
        done.left = true;
        return Ok(());
    }
    // Checked before anything is written or backed up, so a file that cannot be replaced costs
    // no backup.
    crate::util::regular_target(path)?;
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(io_refusal("change", path, &"it is read-only"));
    }
    crate::cc_config::replace_if_same(path, Some(&bytes), text.as_bytes()).map_err(|e| {
        e.unwrap_or_else(|| {
            Refusal::Invalid(format!(
                "{} changed while it was being written; it was left as it is now.",
                path.display()
            ))
        })
    })?;
    // The file as it was, once it was really replaced.
    crate::settings_sync::backup_bytes(roots, account, "settings.json", &bytes)?;
    kept.added.retain(|a| !remove.iter().any(|r| r.dir == a.dir));
    done.removed.extend(remove.into_iter().map(|r| r.dir));
    done.added.extend(added.iter().map(|a| a.dir.clone()));
    kept.added.extend(added);
    Ok(())
}

/// An account taken off the list: Switch's entries go from its file, and Switch forgets it.
pub(crate) fn forget(roots: &Roots, track: &mut Track, account: &Account) -> Done {
    let done = update(roots, account, false, &[], track, &Value::Null);
    if track.accounts.get(&account.slug).is_some_and(|k| k.added.is_empty()) {
        track.accounts.remove(&account.slug);
    }
    done
}

/// `text` (a JSON object, already parsed) without Switch's `dir` in `permissions.
/// additionalDirectories`, and without the list or `permissions` when Switch made them and the
/// entry is all they hold. Nothing else in the text changes.
pub(crate) fn remove_from_text(text: &str, dir: &str, made: Made, home: &Path) -> Option<String> {
    let bytes = text.as_bytes();
    let mut scan = Scan { text: bytes, at: 0 };
    scan.space();
    let open = scan.at;
    let root = scan.object()?;
    let member = |object: &Object, name: &str| object.members.iter().rposition(|(k, ..)| k == name);
    let p_at = member(&root, "permissions")?;
    let p_span = root.members[p_at].2;
    let permissions = Scan { text: bytes, at: p_span.start }.object()?;
    let l_at = member(&permissions, "additionalDirectories")?;
    let l_span = permissions.members[l_at].2;
    let list = Scan { text: bytes, at: l_span.start }.list()?;
    let item = list.items.iter().position(|span| {
        serde_json::from_str::<String>(&text[span.start..span.end]).is_ok_and(|s| key(&s, home) == key(dir, home))
    })?;
    let spans = |object: &Object| {
        object.members.iter().map(|(_, at, v)| Span { start: *at, end: v.end }).collect::<Vec<Span>>()
    };
    let range = if list.items.len() == 1 && made != Made::Item {
        if permissions.members.len() == 1 && made == Made::Permissions {
            cut(open, root.close, &spans(&root), p_at)
        } else {
            cut(p_span.start, permissions.close, &spans(&permissions), l_at)
        }
    } else {
        cut(l_span.start, list.close, &list.items, item)
    };
    Some(format!("{}{}", &text[..range.start], &text[range.end..]))
}

/// The text to take out so that element `at` of a list or object (its bracket at `open`, its
/// closing one at `close`) goes with its comma and the white space before it.
fn cut(open: usize, close: usize, spans: &[Span], at: usize) -> std::ops::Range<usize> {
    match (spans.len(), at) {
        (1, _) => open + 1..close,
        (_, 0) => spans[0].start..spans[1].start,
        _ => spans[at - 1].end..spans[at].end,
    }
}

/// Where one JSON value is in the text.
#[derive(Clone, Copy, Debug)]
struct Span {
    start: usize,
    end: usize,
}

/// An object's members (key, where the key starts, the value) and where its `}` is.
struct Object {
    members: Vec<(String, usize, Span)>,
    close: usize,
}

/// A list's items and where its `]` is.
struct List {
    items: Vec<Span>,
    close: usize,
}

/// A reader of JSON text that only finds where things are; the text was parsed whole before.
struct Scan<'a> {
    text: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn space(&mut self) {
        while self.text.get(self.at).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
    }

    fn string(&mut self) -> Option<Span> {
        let start = self.at;
        (self.text.get(self.at) == Some(&b'"')).then_some(())?;
        self.at += 1;
        loop {
            match self.text.get(self.at)? {
                b'\\' => self.at += 2,
                b'"' => {
                    self.at += 1;
                    return Some(Span { start, end: self.at });
                }
                _ => self.at += 1,
            }
        }
    }

    fn value(&mut self) -> Option<Span> {
        self.space();
        let start = self.at;
        match self.text.get(self.at)? {
            b'{' => self.object().map(|o| Span { start, end: o.close + 1 }),
            b'[' => self.list().map(|l| Span { start, end: l.close + 1 }),
            b'"' => self.string(),
            _ => {
                while self
                    .text
                    .get(self.at)
                    .is_some_and(|b| !matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'))
                {
                    self.at += 1;
                }
                (self.at > start).then_some(Span { start, end: self.at })
            }
        }
    }

    fn object(&mut self) -> Option<Object> {
        (self.text.get(self.at) == Some(&b'{')).then_some(())?;
        self.at += 1;
        let mut members = Vec::new();
        loop {
            self.space();
            match self.text.get(self.at)? {
                b'}' => {
                    let close = self.at;
                    self.at += 1;
                    return Some(Object { members, close });
                }
                b',' => self.at += 1,
                _ => {
                    let key = self.string()?;
                    let name: String = serde_json::from_slice(&self.text[key.start..key.end]).ok()?;
                    self.space();
                    (self.text.get(self.at) == Some(&b':')).then_some(())?;
                    self.at += 1;
                    let value = self.value()?;
                    members.push((name, key.start, value));
                }
            }
        }
    }

    fn list(&mut self) -> Option<List> {
        (self.text.get(self.at) == Some(&b'[')).then_some(())?;
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.space();
            match self.text.get(self.at)? {
                b']' => {
                    let close = self.at;
                    self.at += 1;
                    return Some(List { items, close });
                }
                b',' => self.at += 1,
                _ => items.push(self.value()?),
            }
        }
    }
}

/// How the file lays itself out: its line ending, its indent step (`None` on one line) and how it
/// writes a key's colon.
struct Style {
    newline: &'static str,
    step: Option<String>,
    colon: &'static str,
}

impl Style {
    fn of(text: &str, root: &Object, open: usize) -> Style {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        // An empty object gets Claude Code's own layout: two spaces.
        let step = match root.members.first() {
            None => Some("  ".to_owned()),
            Some((_, key, _)) => {
                let gap = &text[open + 1..*key];
                gap.rfind('\n').map(|at| gap[at + 1..].to_owned()).filter(|s| !s.is_empty())
            }
        };
        let colon = if text.contains("\": ") || root.members.is_empty() { ": " } else { ":" };
        Style { newline, step, colon }
    }

    fn inner(&self, indent: &str) -> String {
        format!("{indent}{}", self.step.as_deref().unwrap_or(""))
    }

    /// A new list of `items` whose `[` is on a line indented `indent`.
    fn list(&self, items: &[String], indent: &str) -> String {
        if self.step.is_none() {
            return format!("[{}]", items.join(", "));
        }
        let inner = self.inner(indent);
        let sep = format!(",{}{inner}", self.newline);
        format!("[{nl}{inner}{}{nl}{indent}]", items.join(&sep), nl = self.newline)
    }

    /// A new object holding one member, whose `{` is on a line indented `indent`.
    fn object(&self, key: &str, value: impl Fn(&str) -> String, indent: &str) -> String {
        if self.step.is_none() {
            return format!("{{{key}{}{}}}", self.colon, value(""));
        }
        let inner = self.inner(indent);
        format!("{{{nl}{inner}{key}{}{}{nl}{indent}}}", self.colon, value(&inner), nl = self.newline)
    }
}

/// The white space at the start of the line `at` is on.
fn line_indent(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The white space before the item or member that starts at `at` (after the `,` or the opening
/// bracket), when it is only white space.
fn gap_before(text: &str, at: usize) -> &str {
    let before = &text[..at];
    let start = before.trim_end_matches([' ', '\t', '\r', '\n']).len();
    &text[start..at]
}

/// `text` (a JSON object, already parsed) with `add` appended to `permissions.additionalDirectories`,
/// made where missing in the file's own layout. Nothing else in the text changes.
pub(crate) fn add_to_text(text: &str, add: &[String]) -> Option<String> {
    let bytes = text.as_bytes();
    let mut scan = Scan { text: bytes, at: 0 };
    scan.space();
    let open = scan.at;
    let root = scan.object()?;
    let style = Style::of(text, &root, open);
    let items: Vec<String> = add.iter().map(|d| serde_json::to_string(d).ok()).collect::<Option<_>>()?;
    let key = |name: &str| serde_json::to_string(name).ok();
    // The last member of that name counts, as for the parser.
    let member = |object: &Object, name: &str| object.members.iter().rev().find(|(k, ..)| k == name).map(|m| m.2);
    let (range, insert) = match member(&root, "permissions") {
        Some(span) => {
            let permissions = Scan { text: bytes, at: span.start }.object()?;
            match member(&permissions, "additionalDirectories") {
                Some(list_span) => {
                    let list = Scan { text: bytes, at: list_span.start }.list()?;
                    match list.items.last() {
                        Some(last) => {
                            // After the same white space as the last item.
                            let gap = gap_before(text, last.start);
                            (last.end..last.end, items.iter().map(|item| format!(",{gap}{item}")).collect())
                        }
                        None => {
                            (list_span.start..list.close + 1, style.list(&items, line_indent(text, list_span.start)))
                        }
                    }
                }
                None => {
                    let name = key("additionalDirectories")?;
                    add_member(text, &style, &permissions, span.start, &name, |indent| style.list(&items, indent))
                }
            }
        }
        None => {
            let name = key("permissions")?;
            let inner = key("additionalDirectories")?;
            add_member(text, &style, &root, open, &name, |indent| {
                style.object(&inner, |indent| style.list(&items, indent), indent)
            })
        }
    };
    Some(format!("{}{insert}{}", &text[..range.start], &text[range.end..]))
}

/// What to put where so that `object` (its `{` at `open`) gets the member `name` last.
fn add_member(
    text: &str,
    style: &Style,
    object: &Object,
    open: usize,
    name: &str,
    value: impl Fn(&str) -> String,
) -> (std::ops::Range<usize>, String) {
    match object.members.last() {
        Some((_, key_at, span)) => {
            // After the same white space as the last member.
            let gap = gap_before(text, *key_at);
            let indent = line_indent(text, *key_at);
            (span.end..span.end, format!(",{gap}{name}{}{}", style.colon, value(indent)))
        }
        None => {
            // An empty object: the white space between its braces gives way to the member, on a
            // line of its own when the file has lines.
            let indent = line_indent(text, open);
            let inner = style.inner(indent);
            let member = format!("{name}{}{}", style.colon, value(&inner));
            let inside = match &style.step {
                Some(_) => format!("{nl}{inner}{member}{nl}{indent}", nl = style.newline),
                None => member,
            };
            (open + 1..object.close, inside)
        }
    }
}

#[cfg(test)]
mod tests;
