//! The real folders Claude Code writes into through a link Switch made, listed in the account's
//! `settings.json` under `permissions.additionalDirectories`.
//!
//! A further account's `projects` is a junction to the first account's. Claude Code resolves a
//! file's real path before it writes, so its auto-memory (`<config dir>/projects/<project>/memory/
//! *.md`) lands outside its working directory "via a symlink", and Claude Code 2.1.332 asks every
//! time, whatever `Write(…)` allow rules say. A folder in `additionalDirectories` is a working
//! directory for that check, so the question goes. Only the link's real target is added, and only
//! for the folders Claude Code itself writes into ([`WRITTEN`]).
//!
//! The entry is added to the file's text: nothing else in it moves or changes, an entry already
//! there (in any spelling of the same path) is left as it is, the user's entries are never removed,
//! and a file that is not a JSON object is never replaced. [`crate::settings_sync::sync`] calls this
//! under its lock, so the sharing accounts keep identical files and the sync neither reverts nor
//! repeats the entry.
use std::path::Path;

use serde_json::{Map, Value};

use crate::util::{APP_FILE_LIMIT, io_refusal, publish_new, read_bounded};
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

/// The real folders `account`'s Claude Code reaches through a link for [`WRITTEN`]: a further
/// account's link Switch made to the first account's folder, and the first account's own folder when
/// that is a link too. Resolved to the end of the chain, as Claude Code resolves it.
pub fn targets(roots: &Roots, account: &Account) -> Vec<String> {
    let primary = roots.primary_cli_dir();
    let mut out: Vec<String> = Vec::new();
    for name in WRITTEN {
        let path = account.cli_dir.join(name);
        let ours =
            account.primary || crate::share::state_of(&primary.join(name), &path) == crate::share::LinkState::Linked;
        if !ours || !is_link(&path) && !is_link(&primary.join(name)) {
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

/// The targets of several accounts, each once.
pub(crate) fn union<'a>(roots: &Roots, accounts: impl IntoIterator<Item = &'a Account>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for dir in accounts.into_iter().flat_map(|a| targets(roots, a)) {
        if !out.iter().any(|known| key(known, &roots.home) == key(&dir, &roots.home)) {
            out.push(dir);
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

/// The entries of `dirs` that `value` (a settings object) does not list yet, each once. `None` when
/// they cannot be added without changing what the user wrote: `permissions` is not an object, or
/// `additionalDirectories` is not a list.
pub(crate) fn missing(value: &Value, dirs: &[String], home: &Path) -> Option<Vec<String>> {
    let permissions = match value.get("permissions") {
        None => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return None,
    };
    let listed: Vec<String> = match permissions.and_then(|p| p.get("additionalDirectories")) {
        None => Vec::new(),
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(|s| key(s, home)).collect(),
        Some(_) => return None,
    };
    let mut out: Vec<String> = Vec::new();
    for dir in dirs {
        let k = key(dir, home);
        if !listed.contains(&k) && !out.iter().any(|d| key(d, home) == k) {
            out.push(dir.clone());
        }
    }
    Some(out)
}

/// `value` with `add` appended to its `permissions.additionalDirectories` (made when missing).
pub(crate) fn with(value: &Value, add: &[String]) -> Value {
    let mut value = value.clone();
    if add.is_empty() || !value.is_object() {
        return value;
    }
    let root = value.as_object_mut().expect("an object");
    let permissions = root.entry("permissions").or_insert_with(|| Value::Object(Map::new()));
    let Some(permissions) = permissions.as_object_mut() else { return value };
    let list = permissions.entry("additionalDirectories").or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = list.as_array_mut() {
        list.extend(add.iter().cloned().map(Value::String));
    }
    value
}

/// `value` with every entry of `dirs` it lacks (unchanged when they cannot be added).
pub(crate) fn ensured(value: &Value, dirs: &[String], home: &Path) -> Value {
    match missing(value, dirs, home) {
        Some(add) => with(value, &add),
        None => value.clone(),
    }
}

/// The settings file holds nothing but what Switch would put in an empty one: it is no setting of
/// the user's (the sync treats it as a missing file).
pub(crate) fn only_ours(value: &Value, dirs: &[String], home: &Path) -> bool {
    !dirs.is_empty() && *value == ensured(&Value::Object(Map::new()), dirs, home)
}

/// What [`ensure`] did to one account's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// Every entry was there already, or there is nothing to add.
    None,
    /// Entries were added to the file.
    Added,
    /// There was no file; one was made.
    Created,
    /// The file is not a JSON object, or its entries cannot be added: left as it is.
    Left,
}

/// Adds the entries of `dirs` that `account`'s `settings.json` lacks. A missing file is made from
/// `base` (with the entries) when given, else left missing. The file as read is backed up, and it is
/// replaced only when it still holds those bytes just before the rename.
pub(crate) fn ensure(
    roots: &Roots,
    account: &Account,
    dirs: &[String],
    base: Option<&Value>,
) -> Result<Change, Refusal> {
    let path = account.cli_dir.join("settings.json");
    if dirs.is_empty() {
        return Ok(Change::None);
    }
    let bytes = match read_bounded(&path, APP_FILE_LIMIT) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let Some(base) = base.filter(|b| b.is_object()) else { return Ok(Change::None) };
            let value = ensured(base, dirs, &roots.home);
            let mut text = serde_json::to_string_pretty(&value).map_err(|e| io_refusal("encode", &path, &e))?;
            text.push('\n');
            // Never over a file made meanwhile.
            publish_new(&path, text.as_bytes())?;
            return Ok(Change::Created);
        }
        Err(e) => return Err(io_refusal("read", &path, &e)),
    };
    let Ok(value @ Value::Object(_)) = serde_json::from_slice::<Value>(&bytes) else { return Ok(Change::Left) };
    let Some(add) = missing(&value, dirs, &roots.home) else { return Ok(Change::Left) };
    if add.is_empty() {
        return Ok(Change::None);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else { return Ok(Change::Left) };
    let Some(new) = add_to_text(text, &add) else { return Ok(Change::Left) };
    // The edit must read back as exactly the file with the entries: else nothing is written.
    if serde_json::from_str::<Value>(&new).ok() != Some(with(&value, &add)) {
        return Ok(Change::Left);
    }
    crate::settings_sync::backup_bytes(roots, account, "settings.json", &bytes)?;
    crate::cc_config::replace_if_same(&path, Some(&bytes), new.as_bytes()).map_err(|e| {
        e.unwrap_or_else(|| {
            Refusal::Invalid(format!(
                "{} changed while it was being written; it was left as it is now.",
                path.display()
            ))
        })
    })?;
    Ok(Change::Added)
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
