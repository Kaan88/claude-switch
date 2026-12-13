use super::FocusKind;
use crate::{Refusal, Roots};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub model: String,
    pub consents: BTreeSet<String>,
    pub default_agent: Option<String>,
    /// Handover instead of Claude Code's own compaction, in Claude Switch's tabs only.
    pub auto: AutoHandover,
    /// Where it triggers at the next turn end (`auto.by` with `auto.tokens` or `auto.percent`):
    /// a token count (the default, [`DEFAULT_TOKENS`]), a percentage of the model's whole context
    /// window, or where Claude Code would compact. Never earlier (owner, 2026-12-07).
    pub auto_point: HardPoint,
    /// The notice that the percentage now counts from the model's whole context was shown.
    pub scale_told: bool,
    /// Who chooses the moment of an automatic rollover (`auto.trigger`): the threshold alone
    /// (the default) or the agent, inside the window around it (`rollover`).
    pub trigger: crate::rollover::Mode,
    /// Where a handover continues: false (the default) is in place, in the tab that runs the
    /// session (`/clear`, then the handover as the first message); true opens a new tab.
    pub new_tab: bool,
    /// Focus texts replacing the built-in ones, by [`FocusKind::index`]; `None` is built-in.
    pub focus: [Option<String>; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoHandover {
    #[default]
    Off,
    Ask,
    Automatic,
}

impl AutoHandover {
    pub const OPTIONS: [(Self, &'static str, &'static str); 3] =
        [(Self::Off, "off", "Off"), (Self::Ask, "ask", "Ask first"), (Self::Automatic, "automatic", "Automatic")];

    pub fn index(self) -> usize {
        Self::OPTIONS.iter().position(|(mode, _, _)| *mode == self).unwrap_or(0)
    }

    fn key(self) -> &'static str {
        Self::OPTIONS[self.index()].1
    }

    fn parse(key: &str) -> Self {
        Self::OPTIONS.iter().find(|(_, k, _)| *k == key).map_or(Self::Off, |(mode, _, _)| *mode)
    }
}

/// The range a set percentage may take: above it Claude Code may run out of room for the summary
/// turn. The floor is the owner's 25 % set by hand (2026-12-04): lower, a 200K model would hand
/// over at about the context a fresh session starts with, at its first turn end.
pub const AUTO_PERCENT: std::ops::RangeInclusive<u8> = 25..=95;
/// The range a set token count may take.
pub const AUTO_TOKENS: std::ops::RangeInclusive<u64> = 50_000..=950_000;
/// The default point: about 250k tokens (owner, 2026-12-07), whatever the window.
pub const DEFAULT_TOKENS: u64 = 250_000;

/// Where an automatic handover triggers (the hard point).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardPoint {
    /// This many tokens of context (capped below the model's window).
    Tokens(u64),
    /// This percentage of the model's whole context window.
    Percent(u8),
    /// Where Claude Code would compact (its compaction window and override).
    Claude,
}

impl Default for HardPoint {
    fn default() -> Self {
        Self::Tokens(DEFAULT_TOKENS)
    }
}

impl HardPoint {
    /// The set percentage, if the point is one.
    pub fn percent(self) -> Option<u8> {
        match self {
            Self::Percent(p) => Some(p),
            _ => None,
        }
    }

    fn read(auto: &Value) -> Self {
        let percent = auto["percent"].as_u64().and_then(|n| u8::try_from(n).ok()).filter(|n| AUTO_PERCENT.contains(n));
        let tokens = auto["tokens"].as_u64().filter(|n| AUTO_TOKENS.contains(n));
        match auto["by"].as_str() {
            Some("claude") => Self::Claude,
            Some("percent") => percent.map_or_else(Self::default, Self::Percent),
            Some("tokens") => Self::Tokens(tokens.unwrap_or(DEFAULT_TOKENS)),
            // A file from before the choice: a valid percentage it names stays; anything else
            // (none, or one out of range such as an older build dropped) is the default.
            _ => percent.map_or_else(Self::default, Self::Percent),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Tokens(_) => "tokens",
            Self::Percent(_) => "percent",
            Self::Claude => "claude",
        }
    }
}

impl Preferences {
    pub fn read(value: &Value) -> Self {
        Self {
            model: value["model"].as_str().filter(|m| provider(m).is_some()).unwrap_or_default().into(),
            consents: value["consents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| valid_component(id))
                .map(str::to_owned)
                .collect(),
            default_agent: value["defaultAgent"]
                .as_str()
                .filter(|name| crate::launch::session_agent_args(name).is_ok())
                .map(str::to_owned),
            auto: value["auto"]["mode"].as_str().map_or(AutoHandover::Off, AutoHandover::parse),
            auto_point: HardPoint::read(&value["auto"]),
            scale_told: value["auto"]["scaleTold"] == true,
            trigger: value["auto"]["trigger"].as_str().map_or_else(Default::default, crate::rollover::Mode::parse),
            new_tab: value["continueIn"].as_str() == Some("newTab"),
            focus: FocusKind::ALL.map(|kind| {
                value["focus"][kind.key()].as_str().and_then(super::clean_focus).filter(|t| t != kind.built_in())
            }),
        }
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "model": self.model,
            "consents": self.consents,
            "defaultAgent": self.default_agent,
            "auto": {"mode": self.auto.key(), "by": self.auto_point.key(), "percent": self.auto_point.percent(),
                "tokens": match self.auto_point { HardPoint::Tokens(t) => Some(t), _ => None },
                "trigger": self.trigger.key(), "scaleTold": self.scale_told},
            "continueIn": if self.new_tab { "newTab" } else { "thisTab" },
            "focus": FocusKind::ALL
                .iter()
                .filter_map(|kind| Some((kind.key().to_owned(), Value::from(self.focus[kind.index()].clone()?))))
                .collect::<serde_json::Map<_, _>>(),
        })
    }

    /// The focus used for `kind` when the user gives none.
    pub fn focus_text(&self, kind: FocusKind) -> &str {
        self.focus[kind.index()].as_deref().unwrap_or(kind.built_in())
    }

    /// Saves `text` for `kind`; empty or the built-in text resets it.
    pub fn set_focus(&mut self, kind: FocusKind, text: &str) {
        self.focus[kind.index()] = super::clean_focus(text).filter(|t| t != kind.built_in());
    }

    pub fn set_default_agent(&mut self, name: &str) -> Result<(), Refusal> {
        let name = name.trim();
        if name.is_empty() {
            self.default_agent = None;
        } else {
            crate::launch::session_agent_args(name)?;
            self.default_agent = Some(name.to_owned());
        }
        Ok(())
    }

    pub fn agent_for<'a>(&'a self, explicit: Option<&'a str>) -> Option<&'a str> {
        explicit.or(self.default_agent.as_deref())
    }
}

fn valid_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn provider(model: &str) -> Option<&str> {
    let (id, model) = model.split_once('/')?;
    (valid_component(id) && !model.is_empty() && model.len() <= 250 && model.split(['/', '#']).all(valid_component))
        .then_some(id)
}

fn directory(roots: &Roots, create: bool) -> io::Result<PathBuf> {
    let parent = roots.config_file().parent().expect("config parent").to_owned();
    let dir = parent.join("handover");
    if create {
        // The folders made here are the owner's alone on Unix, as `util::private_dir` makes them.
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&parent)?;
        let meta = fs::symlink_metadata(&parent)?;
        if !meta.is_dir() || reparse(&meta) {
            return Err(io::Error::other("The app data folder is not an ordinary directory"));
        }
        match crate::util::private_dir(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || reparse(&meta) {
        return Err(io::Error::other("The handover folder is not an ordinary directory"));
    }
    Ok(dir)
}

fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn list(roots: &Roots, id: &str) -> io::Result<Vec<PathBuf>> {
    if !valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
    }
    let dir = match directory(roots, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let prefix = format!("{id}-");
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stamp) = name.to_str().and_then(|s| s.strip_prefix(&prefix)).and_then(|s| s.strip_suffix(".md"))
        else {
            continue;
        };
        if stamp.len() == 20 && stamp.bytes().all(|b| b.is_ascii_digit()) {
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_file() && !reparse(&meta) {
                files.push(entry.path());
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

pub fn save(roots: &Roots, id: &str, text: &str) -> io::Result<PathBuf> {
    save_revision(roots, id, text, None, false)
}

fn save_revision(roots: &Roots, id: &str, text: &str, replaces: Option<&Path>, unopened: bool) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
    }
    let dir = directory(roots, true)?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(io::Error::other)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    for bump in 0..100 {
        let path = dir.join(format!("{id}-{:020}.md", stamp + bump));
        match fs::symlink_metadata(&path) {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // Publish the mark first. A crash can leave a mark without a file, never a
        // completed handover invisible to recovery. The orphan sweep shares this lock.
        if unopened {
            write_mark(&path, replaces)?;
        }
        crate::util::write_new_private(&path, text.as_bytes()).map_err(io::Error::other)?;
        crate::util::settle(&path);
        #[cfg(test)]
        if CHECK_PUBLISHED.with(|check| check.get()) {
            assert!(path.with_extension(UNOPENED).is_file(), "published handover has no recovery mark");
        }
        for old in list(roots, id)?
            .into_iter()
            .filter(|p| p != &path && matches!(p.with_extension(UNOPENED).try_exists(), Ok(false)))
            .skip(19)
        {
            if let Err(e) = fs::remove_file(&old)
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(e);
            }
        }
        return Ok(path);
    }
    Err(io::Error::other(format!("Could not allocate a handover in {}", Path::display(&dir))))
}

/// The extension of the empty file beside a kept handover that was written and not yet opened
/// (`<id>-<stamp>.unopened`): such a handover is offered again at the next start.
const UNOPENED: &str = "unopened";

#[cfg(test)]
thread_local! {
    pub(super) static CHECK_PUBLISHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The session id of a kept handover's file, when `path` is one in this app's handover folder.
fn kept_id(roots: &Roots, path: &Path) -> Option<String> {
    let dir = directory(roots, false).ok()?;
    if path.parent() != Some(dir.as_path()) {
        return None;
    }
    let name = path.file_name()?.to_str()?.strip_suffix(".md")?;
    let (id, stamp) = name.rsplit_once('-')?;
    (valid_id(id) && stamp.len() == 20 && stamp.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// A mark names the window that wrote it, by the lock file that window holds in the handover
/// folder for as long as it runs (`window-<process id>-<time>.lock`). A handover whose window
/// still runs is that window's to offer: it waits in its strip, or is being delivered in place
/// there ([`unopened_left`]). A mark without a name (an older build's) belongs to no window.
const OWNER_PREFIX: &str = "window-";
const OWNER_SUFFIX: &str = ".lock";

pub(super) fn owner_name(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(OWNER_PREFIX)
        .and_then(|rest| rest.strip_suffix(OWNER_SUFFIX))
        .and_then(|middle| middle.split_once('-'))
        .is_some_and(|(pid, time)| digits(pid) && digits(time))
}

/// The locks this process holds, one for each handover folder it marked in (tests use several).
static OWNERS: std::sync::Mutex<Vec<(PathBuf, String, crate::util::Held)>> = std::sync::Mutex::new(Vec::new());

/// The name of this process's lock in `dir`, made and taken at its first mark there.
fn owner(dir: &Path) -> Option<String> {
    let mut owners = OWNERS.lock().ok()?;
    if let Some((_, name, _)) = owners.iter().find(|(held, ..)| held == dir) {
        return Some(name.clone());
    }
    let time = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_millis();
    let name = format!("{OWNER_PREFIX}{}-{time}{OWNER_SUFFIX}", std::process::id());
    let lock = crate::util::hold_lock(&dir.join(&name))?;
    owners.push((dir.to_owned(), name.clone(), lock));
    Some(name)
}

/// The window closes (or, in a test, stands for one that ended): its lock goes, so the handovers
/// it left unopened are offered at the next start.
pub fn release_owner(roots: &Roots) {
    let Ok(dir) = directory(roots, false) else { return };
    let Ok(mut owners) = OWNERS.lock() else { return };
    if let Some(at) = owners.iter().position(|(held, ..)| *held == dir) {
        let (dir, name, lock) = owners.swap_remove(at);
        // Removed while still held, as `remove_free_lock` does.
        let _ = fs::remove_file(dir.join(name));
        drop(lock);
    }
}

/// Writes the mark beside the kept handover at `path`, naming this window. The mark counts even
/// when the name could not be written (it then belongs to no window).
/// With `replaces`, the mark also says which kept file this revision supersedes (a second line,
/// `supersedes: <file name>`), so settling this revision retires exactly that chain of marks.
fn write_mark(path: &Path, replaces: Option<&Path>) -> io::Result<()> {
    let name = path.parent().and_then(owner).ok_or_else(|| io::Error::other("Could not claim the handover lock"))?;
    let mut text = name;
    if let Some(file) = replaces.and_then(Path::file_name).and_then(|f| f.to_str()) {
        text.push_str(&format!("\n{SUPERSEDES}{file}"));
    }
    crate::util::write_recovery_file(&path.with_extension(UNOPENED), text.as_bytes()).map_err(io::Error::other)
}

const SUPERSEDES: &str = "supersedes: ";

/// The file name `file`'s mark says it supersedes. An absent mark or none named is `None`; a mark
/// that cannot be read is an error, never taken for "none".
fn marked_supersedes(file: &Path) -> io::Result<Option<String>> {
    match crate::read_bounded(&file.with_extension(UNOPENED), 512) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(io::Error::other)?;
            Ok(text.lines().find_map(|l| l.strip_prefix(SUPERSEDES)).map(|n| n.trim().to_owned()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// None for an absent or legacy mark. A sharing violation is not evidence that
/// the owner has gone away.
fn marked_owner(file: &Path) -> io::Result<Option<String>> {
    match crate::read_bounded(&file.with_extension(UNOPENED), 512) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(io::Error::other)?;
            let name = text.lines().next().unwrap_or("").trim();
            Ok(owner_name(name).then(|| name.to_owned()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether another live window delivers `file`. An unreadable mark is an error, not an answer.
fn held_by_other(dir: &Path, file: &Path) -> io::Result<bool> {
    let Some(name) = marked_owner(file)? else { return Ok(false) };
    Ok(crate::util::lock_held(&dir.join(&name))
        && !OWNERS
            .lock()
            .map_err(|_| io::Error::other("Could not check the handover owner"))?
            .iter()
            .any(|(held, mine, _)| held == dir && mine == &name))
}

fn check_mark_owner(dir: &Path, file: &Path) -> io::Result<()> {
    if held_by_other(dir, file)? {
        return Err(io::Error::other("Another window is delivering this handover"));
    }
    Ok(())
}

/// Saves a handover the moment it is written, marked as not yet opened, so a crash before it is
/// opened or kept loses nothing: [`unopened`] finds it again. Returns its file.
pub fn save_unopened(roots: &Roots, id: &str, text: &str) -> io::Result<PathBuf> {
    save_revision(roots, id, text, None, true)
}

/// [`save_unopened`] for an edit of the handover at `replaces`: its mark says so, so that
/// settling this revision retires the mark of what it replaced, also after a crash.
pub fn save_unopened_replacing(roots: &Roots, id: &str, text: &str, replaces: &Path) -> io::Result<PathBuf> {
    save_revision(roots, id, text, Some(replaces), true)
}

/// Marks the kept handover at `path` as not yet opened again: an in-place handover took it and
/// has not delivered it yet, so a crash before it does offers it at the next start.
pub fn mark_unopened(roots: &Roots, path: &Path) -> io::Result<()> {
    let dir = directory(roots, false)?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(io::Error::other)?;
    if kept_id(roots, path).is_none() {
        return Err(io::Error::other("Not a kept handover"));
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || reparse(&meta) {
        return Err(io::Error::other("The saved handover is not a regular file"));
    }
    check_mark_owner(&dir, path)?;
    write_mark(path, None)
}

/// The handover at `path` was opened or kept: it is no longer offered at the next start.
/// It never waits and does nothing when it cannot (for the window thread); the marks of what it
/// superseded go with it ([`settle_opened`]).
pub fn mark_opened(roots: &Roots, path: &Path) {
    let _ = settle(roots, path, false);
}

/// The kept handover at `path` stays on disk but is no longer offered at the next start (an
/// edited revision of the same review is). Never waits: with the retention lock busy it does
/// nothing, which is safe because settling a later revision retires every older mark
/// ([`settle_opened`]). For the window thread.
pub fn retire_unopened(roots: &Roots, path: &Path) -> io::Result<()> {
    if kept_id(roots, path).is_none() {
        return Ok(());
    }
    let dir = directory(roots, false)?;
    let Ok(_lock) = crate::util::lock_beside(&dir.join("retention")) else { return Ok(()) };
    check_mark_owner(&dir, path)?;
    match fs::remove_file(path.with_extension(UNOPENED)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The handover at `path` was opened: no longer offered, and the marks of exactly the files its
/// own mark says it supersedes (and theirs in turn, `save_unopened_replacing`) are retired, so a
/// leftover mark never outlives a successful open and an unrelated review's mark is never
/// touched. All under one retention lock, waiting out a busy one for a while (worker thread
/// only). The chain is read before anything is changed; a mark that cannot be read stops with the
/// error and the submitted mark kept. A missing link ends the walk quietly, and a file another
/// live window delivers is left alone.
pub fn settle_opened(roots: &Roots, path: &Path) -> io::Result<()> {
    settle(roots, path, true)
}

fn settle(roots: &Roots, path: &Path, wait: bool) -> io::Result<()> {
    if kept_id(roots, path).is_none() {
        return Err(io::Error::other("Not a kept handover"));
    }
    let dir = directory(roots, false)?;
    let mut tries = 0;
    let _lock = loop {
        match crate::util::lock_beside(&dir.join("retention")) {
            Ok(lock) => break lock,
            Err(_) if !wait => return Ok(()),
            Err(e) if tries >= 100 => return Err(io::Error::other(e)),
            Err(_) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    };
    check_mark_owner(&dir, path)?;
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut current = path.to_owned();
    while chain.len() < 100 {
        let Some(name) = marked_supersedes(&current)? else { break };
        let next = dir.join(&name);
        let plain = Path::new(&name).file_name().is_some_and(|f| f == name.as_str());
        if !plain || kept_id(roots, &next).is_none() || chain.contains(&next) || next == path {
            break;
        }
        if !next.with_extension(UNOPENED).try_exists()? || held_by_other(&dir, &next)? {
            break;
        }
        chain.push(next.clone());
        current = next;
    }
    let gone = |r: io::Result<()>| match r {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    // Oldest first, the submitted mark last: a failure in between leaves the newest as the
    // recovery candidate, never a stale copy.
    for older in chain.iter().rev() {
        gone(fs::remove_file(older.with_extension(UNOPENED)))?;
    }
    gone(fs::remove_file(path.with_extension(UNOPENED)))
}

/// Deletes a handover saved by [`save_unopened`] and never opened (its review was discarded).
/// Only a file of this app's handover folder that is still marked unopened is deleted.
pub fn discard_unopened(roots: &Roots, path: &Path) -> io::Result<()> {
    let marker = path.with_extension(UNOPENED);
    if kept_id(roots, path).is_none() {
        return Ok(());
    }
    let dir = directory(roots, false)?;
    let _lock = crate::util::lock_beside(&dir.join("retention")).map_err(io::Error::other)?;
    check_mark_owner(&dir, path)?;
    if !marker.try_exists()? {
        return Ok(());
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    match fs::remove_file(marker) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Handovers written and never opened or discarded (a crash, or a window closed with them
/// waiting): (session id, file), oldest first. A mark whose file is gone is removed.
pub fn unopened(roots: &Roots) -> io::Result<Vec<(String, PathBuf)>> {
    let dir = match directory(roots, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let marker = entry?.path();
        if marker.extension().and_then(|e| e.to_str()) != Some(UNOPENED) {
            continue;
        }
        let file = marker.with_extension("md");
        match kept_id(roots, &file) {
            Some(id) if fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && !reparse(&m)) => {
                found.push((id, file));
            }
            Some(_) => {
                if let Ok(_lock) = crate::util::lock_beside(&dir.join("retention"))
                    && matches!(file.try_exists(), Ok(false))
                {
                    let _ = fs::remove_file(&marker);
                }
            }
            None => {}
        }
    }
    let stamp = |file: &Path| file.file_stem().and_then(|s| s.to_str()?.rsplit_once('-')).map(|(_, s)| s.to_owned());
    found.sort_unstable_by_key(|(_, file)| stamp(file));
    Ok(found)
}

/// [`unopened`] without the handovers whose window still runs (this one's own included): what
/// windows that have ended left behind, for a starting window to offer. The locks of ended
/// windows are removed.
pub fn unopened_left(roots: &Roots) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = unopened(roots)?;
    let Ok(dir) = directory(roots, false) else { return Ok(found) };
    found.retain(|(_, file)| {
        marked_owner(file).is_ok_and(|name| name.is_none_or(|n| !crate::util::lock_held(&dir.join(n))))
    });
    for entry in fs::read_dir(&dir)?.flatten() {
        if entry.file_name().to_str().is_some_and(owner_name) {
            crate::util::remove_free_lock(&entry.path());
        }
    }
    Ok(found)
}

/// Publish a new Markdown file atomically; never replace any existing path.
pub fn export(path: &Path, text: &str) -> io::Result<()> {
    crate::util::write_new_atomic(path, text.as_bytes()).map_err(io::Error::other)
}
